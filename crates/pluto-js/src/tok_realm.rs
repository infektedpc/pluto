//! Stage-2 tok-js realm: [`JsEngine`] over tok-js, the JS engine +
//! baseline JIT written in Tok (see `TOK-JS-EMBEDDING.md`).
//!
//! Behind the `tok-js` cargo feature (off by default). QuickJS
//! ([`crate::TabRealm`]) remains the default engine and the deopt
//! path for everything tok-js cannot run yet: bytecode, the DOM
//! families past family 1, and the engine gaps in
//! `TOK-JS-EMBEDDING.md`.
//!
//! # Host ABI (stage 2)
//!
//! * **Errors return.** Parse errors, uncaught exceptions and
//!   budget interrupts come back as status codes from
//!   `tokjs_eval` (1 exception, 2 parse, 3 deadline, 4 memory,
//!   5 unhandled rejection); the realm survives all of them. A
//!   syntax error is [`JsError::Exception`] with a `SyntaxError:`
//!   message, matching QuickJS's shape.
//! * **Completion value** is the engine's: the last expression
//!   statement's value (undefined for declaration-only scripts).
//! * **Console** is captured through the `pluto_console` host
//!   extern ([`crate::tok_host`]) as `(level, message)` pairs,
//!   the QuickJS capture shape; see
//!   [`TokJsRealm::take_console_lines`].
//! * **Budgets** come from [`RealmConfig`]: `script_budget` arms
//!   tok-js's per-eval/drain deadline (VM tick checks + JIT
//!   back-edge counter; the interrupt is uncatchable and the
//!   realm survives), `memory_limit_bytes` caps its arena
//!   estimate. [`TokJsRealm::new`] uses the defaults (5 s /
//!   256 MiB — the arena's own pool caps bite first at that size).
//! * **DOM family 1** (C11): `tokjs_init` installs the JS
//!   prelude (`tok/dom_prelude.js`) defining `window` /
//!   `document` / `location` / `navigator` basics over the
//!   engine's `__tokHost` bridge to the `pluto_host_*` externs
//!   in [`crate::tok_host`], where the host state lives
//!   ([`TokDomState`]). Getters read host state fresh, setters
//!   and `location.assign/replace/reload` record requests the
//!   host observes ([`TokJsRealm::take_navigations`]), and
//!   [`TokJsRealm::dispatch_host_event`] fires host events into
//!   JS listeners. Identity is stable: `window === globalThis`,
//!   `window.document === document`,
//!   `window.location === document.location`. The node tree,
//!   constructors, timers and the rest of the binding surface
//!   are later families; QuickJS remains the deopt path.
//! * **Promise jobs**: `drain_jobs` runs tok-js's microtask
//!   queue. Note `eval` already drains after each script (one
//!   script = one task), so this is for jobs queued by a script
//!   that then threw, or by future host callbacks.
//! * **Modules + classic-await** (stage D):
//!   [`TokJsRealm::install_module_loader`] takes the same
//!   pre-fetched [`ModuleSources`] the QuickJS loader serves
//!   from; the realm syncs it into the engine
//!   (`jsModuleDefine` per source, `jsModuleAlias` per top-level
//!   import-map entry) whenever its generation changes, checked
//!   at every eval entry, so late inserts from the load task
//!   are picked up exactly as the QuickJS loader would serve
//!   them. `eval_module` / `eval(Module)` define + evaluate to
//!   settlement; [`TokJsRealm::start_module`] /
//!   [`TokJsRealm::poll_module`] are the loop-driven shape
//!   (top-level await on a host event) with `TabRealm`'s
//!   signatures. `eval(ClassicAwait)` is a sloppy global-scope
//!   script with top-level await, run to settlement draining
//!   microtasks, returning `undefined` like `TabRealm`'s
//!   `await_promise`. A module/classic-await script still
//!   pending on a host event after the microtask queue empties
//!   reports [`JsError::Internal`] with a `pending` message --
//!   deliberately not `WatchdogTimeout`: the realm is not
//!   poisoned, the script resumes when the host event settles
//!   it and the host drains jobs. Loop hosts should prefer
//!   start/poll. Import-map scopes and trailing-slash prefix
//!   mappings have no engine alias shape yet (exact top-level
//!   entries only); a bare specifier only a scope/prefix covers
//!   fails to link here and deopts to QuickJS.
//!
//! # Constraints (honest list)
//!
//! * **One realm per process.** tok-js keeps global state; Pluto's
//!   renderer-process-per-tab shape fits, but two live
//!   [`TokJsRealm`]s would share one JS global. Enforced: the
//!   second `new()` errors. Dropping and recreating reuses the
//!   same engine state (globals persist) — there is no reset yet.
//! * Arena exhaustion / internal invariants in tok-js still exit
//!   the process (`die()`); the memory limit is a coarse estimate
//!   checked on VM ticks, not an allocator cap.
//! * Not `Send`: the realm is entered only on its owning thread,
//!   like [`crate::TabRealm`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use std::time::Duration;

use crate::engine::{EvalKind, JsEngine, JsValue};
use crate::error::JsError;
use crate::module_loader::ModuleSources;
use crate::realm::RealmConfig;
use crate::tok_host::TokDomState;

// FFI to the Tok wrapper (tok/tokjs.tok.in, compiled by build.rs
// with tokc --lib). Slice parameters cross as (ptr, len) i64 pairs,
// matching Tok's export ABI exactly.
unsafe extern "C" {
    fn tokjs_init() -> i64;
    fn tokjs_eval(src: *const u8, len: i64) -> i64;
    fn tokjs_eval_expr(src: *const u8, len: i64) -> i64;
    fn tokjs_last_tag() -> i64;
    fn tokjs_last_num() -> f64;
    fn tokjs_last_obj() -> i64;
    fn tokjs_last_str(buf: *mut u8, cap: i64) -> i64;
    fn tokjs_last_error(buf: *mut u8, cap: i64) -> i64;
    fn tokjs_drain_jobs() -> i64;
    fn tokjs_set_deadline_ms(ms: i64);
    fn tokjs_set_memory_limit(bytes: i64);
    fn tokjs_memory_used() -> i64;
    fn tokjs_last_status() -> i64;
    fn tokjs_eval_await(src: *const u8, len: i64) -> i64;
    fn tokjs_module_define(spec: *const u8, spec_len: i64, src: *const u8, src_len: i64) -> i64;
    fn tokjs_module_alias(
        spec: *const u8,
        spec_len: i64,
        target: *const u8,
        target_len: i64,
    ) -> i64;
    fn tokjs_eval_module(spec: *const u8, spec_len: i64, src: *const u8, src_len: i64) -> i64;
    fn tokjs_module_start(entry: *const u8, len: i64) -> i64;
    fn tokjs_module_poll(entry: *const u8, len: i64) -> i64;
    fn tokjs_module_missing(buf: *mut u8, cap: i64) -> i64;
}

// tokjs_eval status codes (wrapper / jsLastErrorKind).
const STATUS_OK: i64 = 0;
const STATUS_EXCEPTION: i64 = 1;
const STATUS_PARSE: i64 = 2;
const STATUS_DEADLINE: i64 = 3;
const STATUS_MEMORY: i64 = 4;
const STATUS_UNHANDLED: i64 = 5;
const STATUS_PENDING: i64 = 6;

// tok-js value tags (js.tok T_* constants).
const T_UNDEF: i64 = 0;
const T_NULL: i64 = 1;
const T_BOOL: i64 = 2;
const T_NUM: i64 = 3;
const T_STR: i64 = 4;
const T_FN: i64 = 7;
const T_BUILTIN: i64 = 8;

static REALM_CLAIMED: AtomicBool = AtomicBool::new(false);

/// One tok-js realm (the process's only one; see module docs).
pub struct TokJsRealm {
    // !Send/!Sync: entered only on the owning thread.
    _thread: PhantomData<*mut c_void>,
    /// Per-eval/drain wall-clock budget (RealmConfig).
    script_budget: Duration,
    /// Arena-estimate cap in bytes (0 = no cap beyond pool caps).
    memory_limit_bytes: usize,
    /// Pre-fetched module graph handed in by the host (the
    /// `TabRealm::install_module_loader` contract), synced into
    /// the engine on generation change.
    module_sources: Option<ModuleSources>,
    /// Generation last synced into the engine.
    synced_generation: Option<u64>,
    /// Source hash last defined per specifier, so re-syncing an
    /// unchanged graph does not re-intern sources into the arena.
    synced_sources: HashMap<String, u64>,
    /// Import-map alias last installed per specifier.
    synced_aliases: HashMap<String, String>,
    /// Loop-driven modules started by id (`start_module`), for
    /// `poll_module`'s `&self` signature (TabRealm parity).
    started_modules: RefCell<HashMap<u64, String>>,
}

impl TokJsRealm {
    /// Claim the process's tok-js realm and initialise the engine.
    /// Errors if another live realm already holds it.
    pub fn new() -> Result<Self, JsError> {
        Self::with_config(&RealmConfig::default())
    }

    /// Claim the realm with explicit budgets. The rejection sink
    /// and interrupt flag in [`RealmConfig`] have no tok-js
    /// equivalent yet: unhandled rejections surface as the eval
    /// error, and interruption is budget-only.
    pub fn with_config(config: &RealmConfig) -> Result<Self, JsError> {
        if REALM_CLAIMED.swap(true, Ordering::SeqCst) {
            return Err(JsError::Internal(
                "tok-js: one realm per process (global engine state); \
                 a TokJsRealm is already live"
                    .into(),
            ));
        }
        // SAFETY: tokjs_init is idempotent; the claim above makes
        // this the only live realm entering the engine.
        let rc = unsafe { tokjs_init() };
        if rc != 0 {
            REALM_CLAIMED.store(false, Ordering::SeqCst);
            return Err(JsError::Internal(format!("tokjs_init returned {rc}")));
        }
        let realm = Self {
            _thread: PhantomData,
            script_budget: config.script_budget,
            memory_limit_bytes: config.memory_limit_bytes,
            module_sources: None,
            synced_generation: None,
            synced_sources: HashMap::new(),
            synced_aliases: HashMap::new(),
            started_modules: RefCell::new(HashMap::new()),
        };
        realm.apply_budgets();
        Ok(realm)
    }

    /// Push the configured budgets into the engine. Called before
    /// every entry so a dropped/recreated realm with different
    /// config never inherits stale limits.
    fn apply_budgets(&self) {
        // SAFETY: plain i64 setters on engine globals; the realm
        // claim guarantees no concurrent entry.
        unsafe {
            tokjs_set_deadline_ms(self.script_budget.as_millis() as i64);
            tokjs_set_memory_limit(self.memory_limit_bytes as i64);
        }
    }

    /// Override the per-eval/drain budget (tests, host policy).
    pub fn set_script_budget(&mut self, budget: Duration) {
        self.script_budget = budget;
        self.apply_budgets();
    }

    /// Override the memory cap in bytes (0 = no cap).
    pub fn set_memory_limit(&mut self, bytes: usize) {
        self.memory_limit_bytes = bytes;
        self.apply_budgets();
    }

    /// Captured `console` output as `(level, message)` pairs —
    /// the QuickJS `TabJs::console_lines` shape.
    pub fn console_lines(&self) -> Vec<(String, String)> {
        crate::tok_host::console_lines()
    }

    /// Drain captured console lines (each line crosses once).
    pub fn take_console_lines(&self) -> Vec<(String, String)> {
        crate::tok_host::take_console_lines()
    }

    /// Snapshot of the DOM family 1 host state (title, URL,
    /// language, online, readyState, window name, recorded
    /// navigations) the prelude's getters read.
    pub fn dom_state(&self) -> TokDomState {
        crate::tok_host::dom_state()
    }

    /// Replace the DOM family 1 host state. The production tab
    /// host will fill this from its `DomHost` on navigation;
    /// scripts see the new values on their next getter access
    /// (nothing is cached in the realm).
    pub fn set_dom_state(&mut self, state: TokDomState) {
        crate::tok_host::set_dom_state(state);
    }

    /// Reset the DOM family 1 host state to the no-document
    /// defaults (`about:blank`, empty title, `en-US`, online,
    /// `complete`).
    pub fn reset_dom_state(&mut self) {
        crate::tok_host::reset_dom_state();
    }

    /// Drain navigation requests recorded by
    /// `location.assign/replace/reload` and the `href`/part
    /// setters, as `(resolved_url, replace)` pairs. The shell
    /// performs them; `location.href` keeps reading the old
    /// document URL until the host updates the state.
    pub fn take_navigations(&mut self) -> Vec<(String, bool)> {
        crate::tok_host::take_navigations()
    }

    /// Fire a host event (`"window"` or `"document"` target) into
    /// JS listeners registered with `addEventListener` / `on*`
    /// handlers. Returns how many listeners ran. A throwing
    /// listener does not stop the others; its error surfaces
    /// here after dispatch, shaped like a script exception.
    pub fn dispatch_host_event(
        &mut self,
        target: &str,
        event_type: &str,
    ) -> Result<usize, JsError> {
        if target != "window" && target != "document" {
            return Err(JsError::Internal(format!(
                "tok-js: host event target must be window or document, got {target:?}"
            )));
        }
        // JSON string literals are valid JS string literals here
        // (serde_json escapes quotes/backslashes/control chars).
        let source = format!(
            "__plutoFireEvent({}, {})",
            serde_json::to_string(target).unwrap_or_else(|_| "\"window\"".into()),
            serde_json::to_string(event_type).unwrap_or_else(|_| "\"\"".into()),
        );
        match self.run(&source, false)? {
            JsValue::Number(n) if n >= 0.0 => Ok(n as usize),
            other => Err(JsError::Internal(format!(
                "tok-js: host event dispatch returned {other:?}"
            ))),
        }
    }

    /// Install the ES module loader: the same pre-fetched
    /// [`ModuleSources`] contract as
    /// `TabRealm::install_module_loader` (the browser load task
    /// pre-fetches the graph; the engine never fetches). The
    /// realm syncs sources + top-level import-map aliases into
    /// tok-js at the next eval entry and whenever the shared
    /// map's generation changes, so inserts after install are
    /// honoured. Re-installing (navigation) replaces the graph
    /// handed in; modules already evaluated in the engine stay
    /// deduplicated by resolved specifier -- there is no realm
    /// reset yet, so a navigated document that reuses a module
    /// URL with new source still gets the old module (the
    /// one-realm-per-process constraint, module docs).
    pub fn install_module_loader(&mut self, sources: ModuleSources) -> Result<(), JsError> {
        self.module_sources = Some(sources);
        self.synced_generation = None;
        self.sync_module_sources();
        Ok(())
    }

    /// Define one module source under a resolved specifier.
    /// False if that specifier is already instantiated or
    /// evaluated (dedup by resolved name, QuickJS parity).
    pub fn define_module(&mut self, specifier: &str, source: &str) -> bool {
        // SAFETY: valid UTF-8 slices for the call; the wrapper
        // copies them into tok-js's byte pool. Sole realm entry.
        unsafe {
            tokjs_module_define(
                specifier.as_ptr(),
                specifier.len() as i64,
                source.as_ptr(),
                source.len() as i64,
            ) != 0
        }
    }

    /// Alias a bare specifier to a resolved one (one import-map
    /// entry). False only if the alias table is full.
    pub fn alias_module(&mut self, specifier: &str, target: &str) -> bool {
        // SAFETY: as `define_module`.
        unsafe {
            tokjs_module_alias(
                specifier.as_ptr(),
                specifier.len() as i64,
                target.as_ptr(),
                target.len() as i64,
            ) != 0
        }
    }

    /// Resolved specifier the last module link failure could
    /// not find, for a host prefetch-retry loop (`None` if the
    /// last failure was not a missing module).
    pub fn missing_module_specifier(&self) -> Option<String> {
        let mut buf = vec![0u8; 4096];
        // SAFETY: buf is writable for cap bytes; reads engine
        // globals, no JS runs.
        let n = unsafe { tokjs_module_missing(buf.as_mut_ptr(), buf.len() as i64) };
        if n <= 0 {
            None
        } else {
            Some(String::from_utf8_lossy(&buf[..n as usize]).into_owned())
        }
    }

    /// Start a module evaluation WITHOUT awaiting it
    /// (`TabRealm::start_module` shape): link, instantiate and
    /// run up to the first top-level-await suspension. Poll
    /// with [`TokJsRealm::poll_module`] after draining jobs /
    /// firing host events. Synchronous failures (link errors,
    /// a throw before the first await) return `Err` here.
    pub fn start_module(&mut self, url: &str, source: &str, id: u64) -> Result<(), JsError> {
        self.apply_budgets();
        self.sync_module_sources();
        // Refused (already instantiated) is fine: start/poll
        // then report the existing module's state (dedup).
        self.define_module(url, source);
        // SAFETY: valid UTF-8 slice; sole realm entry.
        let r = unsafe { tokjs_module_start(url.as_ptr(), url.len() as i64) };
        if r < 0 {
            return Err(self.status_error(-r));
        }
        self.started_modules
            .borrow_mut()
            .insert(id, url.to_string());
        Ok(())
    }

    /// Poll one loop-driven module (`TabRealm::poll_module`
    /// shape): `None` while pending, `Some(Ok(()))` once
    /// evaluated, `Some(Err(reason))` once errored. The entry
    /// is removed on settlement. An unknown id is `None`.
    pub fn poll_module(&self, id: u64) -> Option<Result<(), String>> {
        let url = self.started_modules.borrow().get(&id)?.clone();
        // SAFETY: valid UTF-8 slice; sole realm entry (the
        // realm is !Send and entered only on its owning thread).
        let r = unsafe { tokjs_module_poll(url.as_ptr(), url.len() as i64) };
        match r {
            0 => {
                self.started_modules.borrow_mut().remove(&id);
                Some(Ok(()))
            }
            1 => None,
            neg => {
                self.started_modules.borrow_mut().remove(&id);
                Some(Err(self.status_error(-neg).to_string()))
            }
        }
    }

    /// Sync the handed-in module graph into the engine when it
    /// changed: define each new/changed source, alias each
    /// exact top-level import-map entry. Unchanged sources are
    /// skipped by hash -- defining interns a fresh copy into
    /// the arena byte pool, so re-sync must be cheap.
    fn sync_module_sources(&mut self) {
        let Some(sources) = self.module_sources.clone() else {
            return;
        };
        let generation = sources.generation();
        if self.synced_generation == Some(generation) {
            return;
        }
        self.synced_generation = Some(generation);
        for (url, source) in sources.snapshot() {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            source.hash(&mut hasher);
            let hash = hasher.finish();
            if self.synced_sources.get(&url) != Some(&hash) {
                self.define_module(&url, &source);
                self.synced_sources.insert(url, hash);
            }
        }
        for (specifier, target) in sources.import_map_entries() {
            // Trailing-slash keys are prefix mappings; the
            // engine alias table is exact-only (module docs).
            if specifier.ends_with('/') {
                continue;
            }
            if self.synced_aliases.get(&specifier) != Some(&target) {
                self.alias_module(&specifier, &target);
                self.synced_aliases.insert(specifier, target);
            }
        }
    }

    /// Classic-await eval (top-level await, sloppy global
    /// scope), run to settlement draining microtasks.
    /// Completion is `undefined`, matching `TabRealm`.
    fn eval_await(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.apply_budgets();
        self.sync_module_sources();
        // SAFETY: valid UTF-8 slice; sole realm entry.
        let status = unsafe { tokjs_eval_await(source.as_ptr(), source.len() as i64) };
        if status != STATUS_OK {
            return Err(self.status_error(status));
        }
        Ok(JsValue::Undefined)
    }

    /// Evaluate an expression source and return its value
    /// (stage-1 completion-value path; see module docs).
    pub fn eval_expr(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.run(source, true)
    }

    fn run(&mut self, source: &str, expr: bool) -> Result<JsValue, JsError> {
        self.apply_budgets();
        self.sync_module_sources();
        // SAFETY: source is a valid UTF-8 slice for the call; the
        // wrapper copies it into tok-js's byte pool. The realm
        // claim guarantees no concurrent entry.
        let status = unsafe {
            if expr {
                tokjs_eval_expr(source.as_ptr(), source.len() as i64)
            } else {
                tokjs_eval(source.as_ptr(), source.len() as i64)
            }
        };
        if status != STATUS_OK {
            return Err(self.status_error(status));
        }
        Ok(self.last_value())
    }

    fn last_value(&self) -> JsValue {
        // SAFETY: accessors read wrapper globals set by the last
        // eval; no JS runs during these calls.
        unsafe {
            match tokjs_last_tag() {
                T_UNDEF => JsValue::Undefined,
                T_NULL => JsValue::Null,
                T_BOOL => JsValue::Bool(tokjs_last_obj() != 0),
                T_NUM => JsValue::Number(tokjs_last_num()),
                T_STR => {
                    let mut buf = vec![0u8; 65536];
                    let n = tokjs_last_str(buf.as_mut_ptr(), buf.len() as i64);
                    JsValue::String(String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned())
                }
                T_FN | T_BUILTIN => JsValue::Function,
                _ => JsValue::Object,
            }
        }
    }

    fn last_error_message(&self) -> String {
        let mut buf = vec![0u8; 4096];
        // SAFETY: buf is writable for cap bytes; reads wrapper
        // globals set by the last eval/drain, no JS runs.
        let n = unsafe { tokjs_last_error(buf.as_mut_ptr(), buf.len() as i64) };
        String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
    }

    fn status_error(&self, status: i64) -> JsError {
        match status {
            STATUS_DEADLINE => JsError::Interrupted,
            STATUS_MEMORY => JsError::MemoryLimit,
            STATUS_PENDING => {
                // Not WatchdogTimeout: the realm is not poisoned
                // and the script resumes on host-event + drain
                // (module docs). Loop hosts use start/poll.
                let msg = self.last_error_message();
                JsError::Internal(if msg.is_empty() {
                    "tok-js: evaluation pending on a host event".into()
                } else {
                    format!("tok-js: {msg}")
                })
            }
            STATUS_EXCEPTION | STATUS_PARSE | STATUS_UNHANDLED => {
                let msg = self.last_error_message();
                JsError::Exception(if msg.is_empty() {
                    "tok-js exception (no message captured)".into()
                } else {
                    msg
                })
            }
            other => JsError::Internal(format!("tok-js: unknown status {other}")),
        }
    }

    fn unsupported(what: &str) -> JsError {
        JsError::Internal(format!("tok-js: {what} unsupported — deopt to QuickJS"))
    }
}

impl Drop for TokJsRealm {
    fn drop(&mut self) {
        // Engine state persists (no reset in tok-js yet); releasing
        // the claim lets a later realm reuse the same global.
        REALM_CLAIMED.store(false, Ordering::SeqCst);
    }
}

impl JsEngine for TokJsRealm {
    fn eval(&mut self, kind: EvalKind, source: &str, filename: &str) -> Result<JsValue, JsError> {
        match kind {
            EvalKind::Classic => self.run(source, false),
            EvalKind::ClassicAwait => self.eval_await(source),
            EvalKind::Module => self.eval_module(filename, source),
        }
    }

    fn eval_module(&mut self, url: &str, source: &str) -> Result<JsValue, JsError> {
        self.apply_budgets();
        self.sync_module_sources();
        // SAFETY: valid UTF-8 slices; sole realm entry. Define
        // + evaluate to settlement; an already-evaluated URL is
        // a no-op success (dedup by resolved specifier).
        let status = unsafe {
            tokjs_eval_module(
                url.as_ptr(),
                url.len() as i64,
                source.as_ptr(),
                source.len() as i64,
            )
        };
        if status != STATUS_OK {
            return Err(self.status_error(status));
        }
        Ok(JsValue::Undefined)
    }

    fn compile_module(&mut self, _url: &str, _source: &str) -> Result<Vec<u8>, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn compile_script(&mut self, _url: &str, _source: &str) -> Result<Vec<u8>, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn eval_script_bytecode(&mut self, _url: &str, _bytecode: &[u8]) -> Result<JsValue, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn eval_module_bytecode(&mut self, _url: &str, _bytecode: &[u8]) -> Result<JsValue, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn drain_jobs(&mut self) -> Result<usize, JsError> {
        self.apply_budgets();
        // SAFETY: realm claim guarantees sole entry; the wrapper
        // runs queued microtasks under the armed budget.
        let n = unsafe { tokjs_drain_jobs() };
        if n < 0 {
            return Err(self.status_error(-n));
        }
        // Unhandled rejections reported by this drain surface as
        // an exception (no rejection sink on this realm yet).
        // SAFETY: plain status read, no JS runs.
        if unsafe { tokjs_last_status() } == STATUS_UNHANDLED {
            return Err(self.status_error(STATUS_UNHANDLED));
        }
        Ok(n as usize)
    }

    fn memory_usage_bytes(&self) -> u64 {
        // SAFETY: plain counter read on engine globals.
        unsafe { tokjs_memory_used().max(0) as u64 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // One realm per process: serialise every test through one lock
    // and one realm (globals persist across tests by design).
    static LOCK: Mutex<()> = Mutex::new(());

    fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        (guard, TokJsRealm::new().expect("claim tok-js realm"))
    }

    #[test]
    fn eval_arithmetic_string_bool() {
        let (_g, mut r) = realm();
        assert_eq!(r.eval_expr("1 + 2 * 3").unwrap(), JsValue::Number(7.0));
        assert_eq!(
            r.eval_expr("'hel' + 'lo'").unwrap(),
            JsValue::String("hello".into())
        );
        assert_eq!(r.eval_expr("3 > 2").unwrap(), JsValue::Bool(true));
        assert_eq!(r.eval_expr("null").unwrap(), JsValue::Null);
        assert_eq!(r.eval_expr("undefined").unwrap(), JsValue::Undefined);
    }

    #[test]
    fn globals_persist_and_closures_classes_objects() {
        let (_g, mut r) = realm();
        r.eval(
            EvalKind::Classic,
            "var counter = 41; function bump() { return ++counter; }",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.eval_expr("bump()").unwrap(), JsValue::Number(42.0));
        assert_eq!(r.eval_expr("counter").unwrap(), JsValue::Number(42.0));
        // closure
        r.eval(
            EvalKind::Classic,
            "function adder(n) { return function(x) { return x + n; }; } var add5 = adder(5);",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.eval_expr("add5(37)").unwrap(), JsValue::Number(42.0));
        // class + object; assignment is an expression statement,
        // so its value is the script completion value
        let v = r
            .eval(
                EvalKind::Classic,
                "class P { constructor(x) { this.x = x; } get() { return this.x * 2; } } \
                 globalThis.__tokjs_result = new P(21).get();",
                "test.js",
            )
            .unwrap();
        assert_eq!(v, JsValue::Number(42.0));
        assert_eq!(
            r.eval_expr("({a: 1, b: [1,2,3]}).b.length").unwrap(),
            JsValue::Number(3.0)
        );
    }

    #[test]
    fn exception_returns_error_and_realm_survives() {
        let (_g, mut r) = realm();
        let err = r
            .eval(EvalKind::Classic, "throw new Error('boom')", "test.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("boom")),
            "got {err:?}"
        );
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
    }

    #[test]
    fn jit_hot_loop_correct_result() {
        // Hot numeric function: tok-js JIT-compiles it, emitting
        // code into tok_host memory, sealing W^X, calling through
        // tok_jit_call2 — all inside this process.
        let (_g, mut r) = realm();
        r.eval(
            EvalKind::Classic,
            "function tokSum(n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; }",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.eval_expr("tokSum(10000000)").unwrap(),
            JsValue::Number(49_999_995_000_000.0)
        );
        // second call: already-JIT'd path
        assert_eq!(r.eval_expr("tokSum(100)").unwrap(), JsValue::Number(4950.0));
    }

    #[test]
    fn bytecode_deopts_modules_and_await_run() {
        let (_g, mut r) = realm();
        // Bytecode stays an honest deopt (no serialisation).
        assert!(r.compile_script("s.js", "1").is_err());
        assert!(r.compile_module("m.js", "1").is_err());
        assert!(r.eval_script_bytecode("s.js", &[]).is_err());
        assert!(r.eval_module_bytecode("m.js", &[]).is_err());
        // Modules + classic-await run in-realm (stage D).
        assert_eq!(
            r.eval(
                EvalKind::Module,
                "globalThis.__deopt_mod = 42;",
                "https://tok.test/deopt.mjs",
            )
            .unwrap(),
            JsValue::Undefined
        );
        assert_eq!(r.eval_expr("__deopt_mod").unwrap(), JsValue::Number(42.0));
        assert_eq!(
            r.eval(EvalKind::ClassicAwait, "await Promise.resolve(1);", "a.js")
                .unwrap(),
            JsValue::Undefined
        );
        assert!(r.drain_jobs().is_ok());
    }

    #[test]
    fn module_graph_via_module_sources_and_import_map() {
        let (_g, mut r) = realm();
        let sources = ModuleSources::new();
        sources.add_import_map(
            crate::module_loader::ImportMap::parse(
                r#"{"imports":{"tok-lib":"https://tok.test/lib.mjs"}}"#,
                "https://tok.test/",
            )
            .unwrap(),
        );
        sources.insert(
            "https://tok.test/lib.mjs",
            "globalThis.__lib_runs = (globalThis.__lib_runs || 0) + 1;              export let n = 1; export function inc() { n++; }"
                .to_string(),
        );
        r.install_module_loader(sources.clone()).unwrap();
        // Bare specifier via import map + relative specifier,
        // live binding through both.
        r.eval_module(
            "https://tok.test/main.mjs",
            "import { n, inc } from 'tok-lib';              import * as ns from './lib.mjs';              inc(); globalThis.__mod_n = n; globalThis.__mod_ns_n = ns.n;",
        )
        .unwrap();
        assert_eq!(
            r.eval_expr("__mod_n === 2 && __mod_ns_n === 2 && __lib_runs === 1")
                .unwrap(),
            JsValue::Bool(true)
        );
        // Dedup: re-evaluating the entry is a no-op success.
        r.eval_module("https://tok.test/main.mjs", "globalThis.__reran = true;")
            .unwrap();
        assert_eq!(
            r.eval_expr("typeof __reran === 'undefined' && __lib_runs === 1")
                .unwrap(),
            JsValue::Bool(true)
        );
        // Late insert into the shared map is picked up at the
        // next eval entry (generation sync), like the QuickJS
        // loader serving a late prefetch.
        sources.insert(
            "https://tok.test/late.mjs",
            "export const late = 42;".to_string(),
        );
        r.eval_module(
            "https://tok.test/uses-late.mjs",
            "import { late } from './late.mjs'; globalThis.__late = late;",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__late").unwrap(), JsValue::Number(42.0));
        // Dynamic import() from a classic script sees the graph.
        r.eval(
            EvalKind::Classic,
            "import('tok-lib').then(ns => { globalThis.__dyn_n = ns.n; });",
            "dyn.js",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__dyn_n").unwrap(), JsValue::Number(2.0));
    }

    #[test]
    fn module_missing_link_error_and_retry() {
        let (_g, mut r) = realm();
        let sources = ModuleSources::new();
        r.install_module_loader(sources.clone()).unwrap();
        let err = r
            .eval_module(
                "https://tok.test/needs.mjs",
                "import './absent.mjs'; globalThis.__needs_ran = true;",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("absent.mjs")),
            "got {err:?}"
        );
        assert_eq!(
            r.missing_module_specifier().as_deref(),
            Some("https://tok.test/absent.mjs")
        );
        // Link error: nothing evaluated.
        assert_eq!(
            r.eval_expr("typeof __needs_ran === 'undefined'").unwrap(),
            JsValue::Bool(true)
        );
        // Host prefetches the missing module and retries.
        sources.insert(
            "https://tok.test/absent.mjs",
            "export const here = 1;".to_string(),
        );
        r.eval_module(
            "https://tok.test/needs.mjs",
            "import './absent.mjs'; globalThis.__needs_ran = true;",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__needs_ran").unwrap(), JsValue::Bool(true));
        // Missing export is a link error too, no side effects.
        assert!(r.define_module(
            "https://tok.test/present.mjs",
            "globalThis.__present_ran = true; export const present = 1;",
        ));
        let err = r
            .eval_module(
                "https://tok.test/bad-import.mjs",
                "import { absent } from './present.mjs';",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("absent")),
            "got {err:?}"
        );
        assert_eq!(
            r.eval_expr("typeof __present_ran === 'undefined'").unwrap(),
            JsValue::Bool(true)
        );
    }

    #[test]
    fn module_tla_and_start_poll_host_event() {
        let (_g, mut r) = realm();
        // Top-level await to settlement through eval_module.
        r.eval_module(
            "https://tok.test/tla.mjs",
            "globalThis.__tla = await Promise.resolve(42);",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__tla").unwrap(), JsValue::Number(42.0));
        // Loop-driven: TLA on a host promise stays pending
        // across start/poll until the host settles it + drains.
        r.eval(
            EvalKind::Classic,
            "globalThis.__host_p = new Promise(res => { globalThis.__host_res = res; });",
            "host.js",
        )
        .unwrap();
        r.start_module(
            "https://tok.test/hostwait.mjs",
            "await globalThis.__host_p; globalThis.__host_waited = true;",
            7,
        )
        .unwrap();
        assert_eq!(r.poll_module(7), None);
        // The resolving classic eval drains its own microtasks
        // (one script = one task), so the module completes
        // during that eval; poll then reports settlement.
        r.eval(EvalKind::Classic, "__host_res(1);", "host.js")
            .unwrap();
        r.drain_jobs().unwrap();
        assert_eq!(r.poll_module(7), Some(Ok(())));
        assert_eq!(r.eval_expr("__host_waited").unwrap(), JsValue::Bool(true));
        assert_eq!(r.poll_module(7), None, "entry removed on settlement");
        // eval_module on a host-pending module reports pending
        // (Internal, realm not poisoned), then completes after
        // the event + drain via poll.
        r.eval(
            EvalKind::Classic,
            "globalThis.__host_p2 = new Promise(res => { globalThis.__host_res2 = res; });",
            "host.js",
        )
        .unwrap();
        let err = r
            .eval_module(
                "https://tok.test/hostwait2.mjs",
                "await globalThis.__host_p2; globalThis.__host_waited2 = true;",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Internal(m) if m.contains("pending")),
            "got {err:?}"
        );
        r.eval(EvalKind::Classic, "__host_res2(1);", "host.js")
            .unwrap();
        r.drain_jobs().unwrap();
        assert_eq!(r.eval_expr("__host_waited2").unwrap(), JsValue::Bool(true));
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
    }

    #[test]
    fn classic_await_semantics() {
        let (_g, mut r) = realm();
        // Sloppy global scope: var/function leak, this is global.
        r.eval(
            EvalKind::ClassicAwait,
            "var aw_var = await Promise.resolve(7);              function aw_fn() { return aw_var; }              globalThis.__aw_this = (this === globalThis);",
            "aw.js",
        )
        .unwrap();
        assert_eq!(
            r.eval_expr("aw_fn() === 7 && __aw_this === true").unwrap(),
            JsValue::Bool(true)
        );
        // Rejection + throw map to Exception; realm survives.
        let err = r
            .eval(
                EvalKind::ClassicAwait,
                "await Promise.reject(new Error('aw-boom'));",
                "aw.js",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("aw-boom")),
            "got {err:?}"
        );
        // import is a syntax error in classic-await.
        let err = r
            .eval(EvalKind::ClassicAwait, "import x from 'y';", "aw.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.starts_with("SyntaxError:")),
            "got {err:?}"
        );
        // Pending on a host event: Internal/pending, resumes
        // after resolve + drain, realm never poisoned.
        r.eval(
            EvalKind::Classic,
            "globalThis.__aw_p = new Promise(res => { globalThis.__aw_res = res; });",
            "aw.js",
        )
        .unwrap();
        let err = r
            .eval(
                EvalKind::ClassicAwait,
                "await globalThis.__aw_p; globalThis.__aw_waited = true;",
                "aw.js",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Internal(m) if m.contains("pending")),
            "got {err:?}"
        );
        r.eval(EvalKind::Classic, "__aw_res(1);", "aw.js").unwrap();
        r.drain_jobs().unwrap();
        assert_eq!(r.eval_expr("__aw_waited").unwrap(), JsValue::Bool(true));
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
    }

    #[test]
    fn syntax_error_returns_and_realm_survives() {
        let (_g, mut r) = realm();
        let err = r
            .eval(EvalKind::Classic, "var x = ;", "test.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.starts_with("SyntaxError:")),
            "got {err:?}"
        );
        // invalid regex literal is a parse error too, not an exit
        let err = r
            .eval(EvalKind::Classic, "var re = /(/;", "test.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("regular expression")),
            "got {err:?}"
        );
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
        // completion value without eval_expr / __tokjs_result
        assert_eq!(
            r.eval(EvalKind::Classic, "var cq = 5; cq + 1;", "test.js")
                .unwrap(),
            JsValue::Number(6.0)
        );
        assert_eq!(
            r.eval(EvalKind::Classic, "var cq2 = 5;", "test.js")
                .unwrap(),
            JsValue::Undefined
        );
    }

    #[test]
    fn console_captured_with_levels() {
        let (_g, mut r) = realm();
        let _ = r.take_console_lines();
        r.eval(
            EvalKind::Classic,
            "console.log('hello', 42, {a: [1, 2]});              console.warn('careful'); console.error('oops');              console.info('fyi'); console.debug('dbg');",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.take_console_lines(),
            vec![
                ("log".to_string(), "hello 42 { a: [ 1, 2 ] }".to_string()),
                ("warn".to_string(), "careful".to_string()),
                ("error".to_string(), "oops".to_string()),
                ("info".to_string(), "fyi".to_string()),
                ("debug".to_string(), "dbg".to_string()),
            ]
        );
        assert!(r.take_console_lines().is_empty());
    }

    #[test]
    fn drain_jobs_runs_queued_promise_jobs_in_order() {
        let (_g, mut r) = realm();
        // eval drains its own microtasks (one script = one task):
        // sync first, then reactions, in order.
        let _ = r.take_console_lines();
        r.eval(
            EvalKind::Classic,
            "Promise.resolve(1).then(v => console.log('job', v));              Promise.resolve(2).then(v => console.log('job', v));              console.log('sync');",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.take_console_lines(),
            vec![
                ("log".to_string(), "sync".to_string()),
                ("log".to_string(), "job 1".to_string()),
                ("log".to_string(), "job 2".to_string()),
            ]
        );
        assert_eq!(r.drain_jobs().unwrap(), 0);
        // a job queued by a script that then throws stays queued
        // for the host drain
        assert!(
            r.eval(
                EvalKind::Classic,
                "Promise.resolve(9).then(v => { globalThis.__drained = v; }); throw 1;",
                "test.js",
            )
            .is_err()
        );
        assert_eq!(r.drain_jobs().unwrap(), 1);
        assert_eq!(r.eval_expr("__drained").unwrap(), JsValue::Number(9.0));
    }

    #[test]
    fn deadline_interrupts_interp_and_jit_and_realm_survives() {
        let (_g, mut r) = realm();
        r.set_script_budget(Duration::from_millis(50));
        let t = std::time::Instant::now();
        let err = r
            .eval(EvalKind::Classic, "while (true) {}", "test.js")
            .unwrap_err();
        assert_eq!(err, JsError::Interrupted);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        // uncatchable: try/catch cannot swallow the interrupt
        let err = r
            .eval(
                EvalKind::Classic,
                "while (true) { try { while (true) {} } catch (e) {} }",
                "test.js",
            )
            .unwrap_err();
        assert_eq!(err, JsError::Interrupted);
        // JIT'd function loop (back-edge counter bail)
        r.eval(
            EvalKind::Classic,
            "function tokSpin() { var s = 0; for (var i = 0;; i++) s += i; return s; }",
            "test.js",
        )
        .unwrap();
        let t = std::time::Instant::now();
        let err = r.eval_expr("tokSpin()").unwrap_err();
        assert_eq!(err, JsError::Interrupted);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        // OSR top-level loop
        let err = r
            .eval(
                EvalKind::Classic,
                "var os = 0; for (var oi = 0;; oi++) os += oi;",
                "test.js",
            )
            .unwrap_err();
        assert_eq!(err, JsError::Interrupted);
        r.set_script_budget(crate::realm::DEFAULT_SCRIPT_BUDGET);
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
    }

    #[test]
    fn memory_limit_and_usage() {
        let (_g, mut r) = realm();
        let used = r.memory_usage_bytes();
        assert!(used > 0);
        r.set_memory_limit((used + 200_000) as usize);
        let err = r
            .eval(
                EvalKind::Classic,
                "var big = []; for (var i = 0; i < 200000; i++) big.push({x: i, y: i});",
                "test.js",
            )
            .unwrap_err();
        assert_eq!(err, JsError::MemoryLimit);
        r.set_memory_limit(crate::realm::DEFAULT_MEMORY_LIMIT_BYTES);
        assert_eq!(r.eval_expr("1 + 1").unwrap(), JsValue::Number(2.0));
    }

    #[test]
    fn second_live_realm_refused() {
        let (_g, _r) = realm();
        assert!(TokJsRealm::new().is_err());
    }

    // ---- DOM family 1 (C11) ----

    fn dom_realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
        let (guard, mut r) = realm();
        r.reset_dom_state();
        (guard, r)
    }

    #[test]
    fn dom_identity_is_stable() {
        let (_g, mut r) = dom_realm();
        for (expr, what) in [
            ("window === globalThis", "window is the global"),
            ("self === window && window.window === window", "self/window"),
            ("window.document === document", "window.document"),
            ("document.defaultView === window", "defaultView"),
            (
                "window.location === location && document.location === location",
                "location identity",
            ),
            ("window.navigator === navigator", "navigator identity"),
            ("typeof __tokHost === 'undefined'", "bridge not exposed"),
            (
                "Object.prototype.toString.call(document) === '[object HTMLDocument]'",
                "document tag",
            ),
            (
                "Object.prototype.toString.call(location) === '[object Location]'",
                "location tag",
            ),
            (
                "Object.prototype.toString.call(navigator) === '[object Navigator]'",
                "navigator tag",
            ),
        ] {
            assert_eq!(
                r.eval_expr(expr).unwrap(),
                JsValue::Bool(true),
                "{what}: {expr}"
            );
        }
        // Identity survives scripts and host-state changes.
        r.eval(
            EvalKind::Classic,
            "globalThis.__doc1 = document; globalThis.__loc1 = location;",
            "test.js",
        )
        .unwrap();
        let mut state = r.dom_state();
        state.url = "https://example.com/".into();
        r.set_dom_state(state);
        assert_eq!(
            r.eval_expr("__doc1 === document && __loc1 === location")
                .unwrap(),
            JsValue::Bool(true)
        );
        // The family globals are non-writable (location's setter
        // navigates instead of replacing the object).
        assert_eq!(
            r.eval_expr(
                "(() => { const d = document; document = {}; \
                   return document === d; })()"
            )
            .unwrap(),
            JsValue::Bool(true)
        );
    }

    #[test]
    fn dom_title_url_navigator_live() {
        let (_g, mut r) = dom_realm();
        // Defaults: the QuickJS bindings' no-document answers.
        assert_eq!(
            r.eval_expr("document.title").unwrap(),
            JsValue::String("".into())
        );
        assert_eq!(
            r.eval_expr("location.href").unwrap(),
            JsValue::String("about:blank".into())
        );
        assert_eq!(
            r.eval_expr("document.URL === location.href && document.readyState === 'complete'")
                .unwrap(),
            JsValue::Bool(true)
        );
        assert_eq!(
            r.eval_expr("navigator.language").unwrap(),
            JsValue::String("en-US".into())
        );
        assert_eq!(
            r.eval_expr("navigator.languages.join(',')").unwrap(),
            JsValue::String("en-US,en".into())
        );
        assert_eq!(
            r.eval_expr("navigator.onLine").unwrap(),
            JsValue::Bool(true)
        );
        assert_eq!(
            r.eval_expr("navigator.vendor === '' && navigator.platform === 'Linux x86_64'")
                .unwrap(),
            JsValue::Bool(true)
        );
        // UA is the wire string for the document URL (pluto-net).
        let ua = r.eval_expr("navigator.userAgent").unwrap();
        assert_eq!(
            ua,
            JsValue::String(pluto_net::user_agent_for_url("about:blank").to_string())
        );
        // Script writes, host observes.
        r.eval(
            EvalKind::Classic,
            "document.title = 'Hello Pluto';",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.dom_state().title, "Hello Pluto");
        assert_eq!(
            r.eval_expr("document.title").unwrap(),
            JsValue::String("Hello Pluto".into())
        );
        // Coercion: numbers/objects through String().
        r.eval(EvalKind::Classic, "document.title = 42;", "test.js")
            .unwrap();
        assert_eq!(r.dom_state().title, "42");
        // Host writes, script reads fresh (no caching in-realm).
        let mut state = r.dom_state();
        state.title = "From Host".into();
        state.url = "https://example.com:8443/a/b?x=1#frag".into();
        state.language = "fr-FR".into();
        state.online = false;
        state.ready_state = "loading".into();
        state.window_name = "tab-1".into();
        r.set_dom_state(state);
        assert_eq!(
            r.eval_expr(
                "[document.title, location.protocol, location.host, \
                  location.hostname, location.port, location.pathname, \
                  location.search, location.hash, location.origin, \
                  navigator.language, navigator.languages.join(','), \
                  navigator.onLine, document.readyState, window.name].join('|')"
            )
            .unwrap(),
            JsValue::String(
                "From Host|https:|example.com:8443|example.com|8443|/a/b|?x=1|#frag|\
                 https://example.com:8443|fr-FR|fr-FR,fr|false|loading|tab-1"
                    .into()
            )
        );
        // Default port is stripped, origin follows.
        let mut state = r.dom_state();
        state.url = "https://example.com:443/a".into();
        r.set_dom_state(state);
        assert_eq!(
            r.eval_expr("[location.host, location.port, location.origin].join('|')")
                .unwrap(),
            JsValue::String("example.com||https://example.com".into())
        );
        // window.name round-trips through the host.
        r.eval(EvalKind::Classic, "window.name = 'renamed';", "test.js")
            .unwrap();
        assert_eq!(r.dom_state().window_name, "renamed");
    }

    #[test]
    fn dom_location_navigation_recorded() {
        let (_g, mut r) = dom_realm();
        let mut state = r.dom_state();
        state.url = "https://example.com/a/b?x=1#old".into();
        r.set_dom_state(state);
        r.eval(
            EvalKind::Classic,
            "location.assign('/next'); location.replace('other'); \
             location.href = 'https://other.test/'; window.location = '/win';",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.take_navigations(),
            vec![
                ("https://example.com/next".to_string(), false),
                ("https://example.com/a/other".to_string(), true),
                ("https://other.test/".to_string(), false),
                ("https://example.com/win".to_string(), false),
            ]
        );
        // Realm never navigates itself: href still reads old URL.
        assert_eq!(
            r.eval_expr("location.href").unwrap(),
            JsValue::String("https://example.com/a/b?x=1#old".into())
        );
        // reload records the current URL.
        r.eval(EvalKind::Classic, "location.reload();", "test.js")
            .unwrap();
        assert_eq!(
            r.take_navigations(),
            vec![("https://example.com/a/b?x=1#old".to_string(), false)]
        );
        // Part setters: hash/search/pathname navigate on change,
        // no-op when unchanged (QuickJS binding semantics).
        r.eval(
            EvalKind::Classic,
            "location.hash = 'old'; location.hash = '#new'; \
             location.search = 'y=2'; location.pathname = '/c';",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.take_navigations(),
            vec![
                ("https://example.com/a/b?x=1#new".to_string(), false),
                ("https://example.com/a/b?y=2#old".to_string(), false),
                ("https://example.com/c?x=1#old".to_string(), false),
            ]
        );
        // Unparseable navigation is silently ignored (no throw,
        // nothing recorded), like navigate_to on QuickJS.
        r.eval(
            EvalKind::Classic,
            "location.assign('http://[::1');",
            "test.js",
        )
        .unwrap();
        assert!(r.take_navigations().is_empty());
        assert_eq!(
            r.eval_expr(
                "String(location) === location.href && location.toString() === location.href"
            )
            .unwrap(),
            JsValue::Bool(true)
        );
    }

    #[test]
    fn dom_host_callback_fires() {
        let (_g, mut r) = dom_realm();
        let _ = r.take_console_lines();
        r.eval(
            EvalKind::Classic,
            "globalThis.__events = []; \
             window.addEventListener('resize', e => __events.push('resize:' + (e.target === window))); \
             window.addEventListener('resize', () => __events.push('second')); \
             window.onresize = () => __events.push('handler'); \
             document.addEventListener('readystatechange', () => \
               __events.push('rs:' + document.readyState));",
            "test.js",
        )
        .unwrap();
        // Host fires: listeners run in registration order.
        assert_eq!(r.dispatch_host_event("window", "resize").unwrap(), 3);
        assert_eq!(
            r.eval_expr("__events.join(',')").unwrap(),
            JsValue::String("resize:true,second,handler".into())
        );
        // Host state change + document event (the readyState flow).
        let mut state = r.dom_state();
        state.ready_state = "interactive".into();
        r.set_dom_state(state);
        assert_eq!(
            r.dispatch_host_event("document", "readystatechange")
                .unwrap(),
            1
        );
        assert_eq!(
            r.eval_expr("__events[3]").unwrap(),
            JsValue::String("rs:interactive".into())
        );
        // once + removeEventListener + duplicate registration.
        r.eval(
            EvalKind::Classic,
            "globalThis.__once = 0; \
             const f = () => { __once++; }; \
             window.addEventListener('ping', f, { once: true }); \
             window.addEventListener('ping', f); \
             globalThis.__gone = 0; \
             const g = () => { __gone++; }; \
             window.addEventListener('pong', g); \
             window.removeEventListener('pong', g);",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.dispatch_host_event("window", "ping").unwrap(), 1);
        assert_eq!(r.dispatch_host_event("window", "ping").unwrap(), 0);
        assert_eq!(r.dispatch_host_event("window", "pong").unwrap(), 0);
        assert_eq!(
            r.eval_expr("__once === 1 && __gone === 0").unwrap(),
            JsValue::Bool(true)
        );
        // dispatchEvent from script: cancelable + preventDefault.
        assert_eq!(
            r.eval_expr(
                "(() => { let seen = 0; \
                   window.addEventListener('custom', e => { seen++; e.preventDefault(); }); \
                   const ok = window.dispatchEvent({ type: 'custom', cancelable: true }); \
                   return seen === 1 && ok === false; })()"
            )
            .unwrap(),
            JsValue::Bool(true)
        );
        // A throwing listener does not stop the others; the error
        // surfaces to the host shaped as a script exception.
        r.eval(
            EvalKind::Classic,
            "globalThis.__afterThrow = false; \
             window.addEventListener('boom', () => { throw new Error('listener-boom'); }); \
             window.addEventListener('boom', () => { __afterThrow = true; });",
            "test.js",
        )
        .unwrap();
        let err = r.dispatch_host_event("window", "boom").unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("listener-boom")),
            "got {err:?}"
        );
        assert_eq!(r.eval_expr("__afterThrow").unwrap(), JsValue::Bool(true));
        // Bad target is refused host-side.
        assert!(r.dispatch_host_event("body", "click").is_err());
    }

    #[test]
    fn dom_errors_shaped() {
        let (_g, mut r) = dom_realm();
        // Symbol through DOMString conversion: TypeError.
        assert_eq!(
            r.eval_expr(
                "(() => { try { document.title = Symbol('x'); return 'no-throw'; } \
                   catch (e) { return e.name; } })()"
            )
            .unwrap(),
            JsValue::String("TypeError".into())
        );
        assert_eq!(
            r.eval_expr(
                "(() => { try { location.href = Symbol('x'); return 'no-throw'; } \
                   catch (e) { return e.name; } })()"
            )
            .unwrap(),
            JsValue::String("TypeError".into())
        );
        // Throwing toString propagates unchanged.
        assert_eq!(
            r.eval_expr(
                "(() => { try { document.title = { toString() { throw new RangeError('nope'); } }; \
                     return 'no-throw'; } catch (e) { return e.name + ':' + e.message; } })()"
            )
            .unwrap(),
            JsValue::String("RangeError:nope".into())
        );
        // No head: the QuickJS binding's exact TypeError.
        let mut state = r.dom_state();
        state.has_head = false;
        r.set_dom_state(state);
        let err = r
            .eval(EvalKind::Classic, "document.title = 'x';", "test.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m)
                if m.contains("TypeError") && m.contains("the document has no head")),
            "got {err:?}"
        );
        // Realm survives; reads still work.
        assert_eq!(
            r.eval_expr("document.title").unwrap(),
            JsValue::String("".into())
        );
        // addEventListener / dispatchEvent argument shaping.
        assert_eq!(
            r.eval_expr(
                "(() => { try { window.addEventListener('x', 42); return 'no-throw'; } \
                   catch (e) { return e.name; } })()"
            )
            .unwrap(),
            JsValue::String("TypeError".into())
        );
        assert_eq!(
            r.eval_expr(
                "(() => { try { window.dispatchEvent({}); return 'no-throw'; } \
                   catch (e) { return e.name; } })()"
            )
            .unwrap(),
            JsValue::String("TypeError".into())
        );
        // null callback is a spec no-op, not an error.
        r.eval(
            EvalKind::Classic,
            "window.addEventListener('x', null);",
            "test.js",
        )
        .unwrap();
    }

    // ---- ES probe vs QuickJS (C12) ----

    #[test]
    fn probe_table_tok_vs_quickjs() {
        let (_g, mut r) = realm();
        let tok = crate::probe::probe_engine_with(&mut r);
        let quick = crate::probe::probe_engine();
        println!("probe results (tok-js vs QuickJS-NG):");
        assert_eq!(tok.len(), quick.len());
        for (t, q) in tok.iter().zip(quick.iter()) {
            assert_eq!(t.name, q.name);
            println!(
                "  {:<28} tok {:<4} quick {:<4} {}",
                t.name,
                if t.passed { "PASS" } else { "FAIL" },
                if q.passed { "PASS" } else { "FAIL" },
                t.detail
            );
        }
        let tok_passed = tok.iter().filter(|i| i.passed).count();
        let quick_passed = quick.iter().filter(|i| i.passed).count();
        println!(
            "  tok-js {tok_passed}/{}  quickjs {quick_passed}/{}",
            tok.len(),
            quick.len()
        );
        // QuickJS baseline the programme is measured against.
        assert_eq!((quick_passed, quick.len()), (14, 16));
        // tok-js realm score (stage D): modules / top-level
        // await / async rows run in-realm; only temporal /
        // fromAsync / decorators fail (temporal + decorators
        // absent in both engines, fromAsync QuickJS-only).
        let find = |name: &str| tok.iter().find(|i| i.name == name).unwrap();
        for name in [
            "modules",
            "top-level-await",
            "async-generators",
            "bigint",
            "proxy",
            "test262: promise-ordering",
            "test262: async-await",
            "test262: classes",
            "test262: generators",
            "test262: destructuring",
            "test262: optional-chaining",
            "test262: nullish-coalescing",
            "test262: promise-all",
        ] {
            assert!(find(name).passed, "{name}: {}", find(name).detail);
        }
        for name in ["temporal", "array-fromAsync", "decorators"] {
            assert!(!find(name).passed, "{name} unexpectedly passes");
        }
        assert_eq!(tok_passed, 13);
    }

    /// Curated Test262-style subset (C12): behaviour checks for
    /// the ES2020+ surface tok-js landed, each an expression that
    /// must evaluate to `true` (entries prefixed `await ` run
    /// inside an async IIFE and are read back after draining
    /// jobs). Run against both engines; the table is printed
    /// with `--nocapture` and the standings recorded in
    /// TOK-JS-EMBEDDING.md. Known-absent rows are included and
    /// expected to fail on tok-js -- they are the honest gap
    /// list, not hidden.
    #[test]
    fn test262_style_subset() {
        const SUBSET: &[(&str, &str)] = &[
            (
                "optional-call",
                "(() => { const o = { f: () => 7 }; return o.f?.() === 7 && o.g?.() === undefined; })()",
            ),
            (
                "logical-assign",
                "(() => { let a = null, b = 0, c = 1; a ??= 5; b ||= 6; c &&= 7; return a === 5 && b === 6 && c === 7; })()",
            ),
            (
                "numeric-separators",
                "1_000_000 === 1000000 && 0xFF_FF === 65535",
            ),
            (
                "bigint-ops",
                "10n * 10n === 100n && (2n ** 64n).toString() === '18446744073709551616'",
            ),
            (
                "bigint-mix-throws",
                "(() => { try { return 1n + 1 === 2; } catch (e) { return e.name === 'TypeError'; } })()",
            ),
            (
                "class-private",
                "(() => { class C { #x = 41; get() { return this.#x + 1; } } return new C().get() === 42; })()",
            ),
            (
                "class-static",
                "(() => { class C { static make() { return 42; } } return C.make() === 42; })()",
            ),
            (
                "string-replaceAll",
                "'a-b-a'.replaceAll('a', 'x') === 'x-b-x'",
            ),
            (
                "string-at",
                "'hello'.at(-1) === 'o' && 'hello'.at(9) === undefined",
            ),
            ("array-at", "[1,2,3].at(-2) === 2"),
            (
                "array-flatMap",
                "[1,2].flatMap(x => [x, x * 10]).join(',') === '1,10,2,20'",
            ),
            (
                "object-fromEntries",
                "Object.fromEntries([['a', 1], ['b', 2]]).b === 2",
            ),
            (
                "object-hasOwn",
                "Object.hasOwn({ a: 1 }, 'a') && !Object.hasOwn({ a: 1 }, 'b')",
            ),
            (
                "promise-allSettled",
                "await Promise.allSettled([Promise.resolve(1), Promise.reject(new Error('x'))]).then(r => r[0].status === 'fulfilled' && r[1].status === 'rejected')",
            ),
            (
                "promise-any",
                "await (Promise.any([Promise.reject(new Error('x')), Promise.resolve(42)]).then(v => v === 42))",
            ),
            (
                "promise-finally",
                "await Promise.resolve(42).finally(() => {}).then(v => v === 42)",
            ),
            (
                "async-await",
                "await (async () => { const v = await Promise.resolve(41); return v + 1 === 42; })()",
            ),
            (
                "async-generator",
                "await (async () => { async function* g() { yield 1; yield 2; } let s = 0; for await (const v of g()) s += v; return s === 3; })()",
            ),
            (
                "generator-yield-star",
                "(() => { function* a() { yield 1; yield 2; } function* b() { yield* a(); yield 3; } return [...b()].join(',') === '1,2,3'; })()",
            ),
            (
                "symbol-for",
                "Symbol.for('k') === Symbol.for('k') && Symbol.keyFor(Symbol.for('k')) === 'k'",
            ),
            (
                "symbol-iterator",
                "(() => { const o = { [Symbol.iterator]: function* () { yield 1; yield 2; } }; return [...o].join(',') === '1,2'; })()",
            ),
            (
                "proxy-traps",
                "(() => { const p = new Proxy({ x: 1 }, { get(t, k) { return k === 'x' ? 42 : t[k]; }, has(t, k) { return k === 'y'; } }); return p.x === 42 && 'y' in p; })()",
            ),
            (
                "proxy-revocable",
                "(() => { const r = Proxy.revocable({ x: 1 }, {}); r.revoke(); try { return r.proxy.x === 1; } catch (e) { return e.name === 'TypeError'; } })()",
            ),
            (
                "reflect",
                "(() => { const o = { x: 1 }; return Reflect.get(o, 'x') === 1 && Reflect.set(o, 'y', 2) && o.y === 2 && Reflect.ownKeys(o).length === 2; })()",
            ),
            (
                "map-set",
                "(() => { const m = new Map([['a', 1]]); const s = new Set([1, 1, 2]); return m.get('a') === 1 && s.size === 2 && s.has(2); })()",
            ),
            (
                "weakmap",
                "(() => { const k = {}; const w = new WeakMap(); w.set(k, 42); return w.get(k) === 42; })()",
            ),
            (
                "date-utc-iso",
                "new Date(Date.UTC(2026, 0, 2, 3, 4, 5)).toISOString() === '2026-01-02T03:04:05.000Z'",
            ),
            (
                "regexp-named-groups",
                "(() => { const m = /(?<y>\\d{4})-(?<m>\\d{2})/.exec('2026-12'); return m.groups.y === '2026' && m.groups.m === '12'; })()",
            ),
            (
                "regexp-dotall-sticky",
                "/a.b/s.test('a\\nb') && (() => { const r = /a/y; r.lastIndex = 1; return r.test('ba'); })()",
            ),
            (
                "string-matchAll",
                "[...'a1b2'.matchAll(/[a-z](\\d)/g)].map(m => m[1]).join(',') === '1,2'",
            ),
            (
                "destructuring-rest",
                "(() => { const { a = 5, ...rest } = { b: 1 }; return a === 5 && rest.b === 1; })()",
            ),
            ("spread-call", "Math.max(...[1, 9, 3]) === 9"),
            (
                "tagged-template",
                "(() => { const tag = (s, v) => s[0] + v + s[1]; return tag`x${42}y` === 'x42y'; })()",
            ),
            (
                "object-defineProperty-getter",
                "(() => { const o = {}; let n = 0; Object.defineProperty(o, 'x', { get() { return ++n; } }); return o.x === 1 && o.x === 2; })()",
            ),
            (
                "object-freeze",
                "(() => { const o = Object.freeze({ x: 1 }); try { o.x = 2; } catch (e) {} return o.x === 1 && Object.isFrozen(o); })()",
            ),
            (
                "array-from-mapfn",
                "Array.from({ length: 3 }, (_, i) => i * i).join(',') === '0,1,4'",
            ),
            (
                "string-codePoint",
                "'\\u{1F600}'.codePointAt(0) === 0x1F600 && String.fromCodePoint(0x1F600).length === 2",
            ),
            (
                "utf16-length",
                "'\\u{1F600}'.length === 2 && '\\u{1F600}'.charCodeAt(0) === 0xD83D",
            ),
            (
                "number-isSafeInteger",
                "Number.isSafeInteger(9007199254740991) && !Number.isSafeInteger(9007199254740992)",
            ),
            ("error-cause", "new Error('x', { cause: 42 }).cause === 42"),
            ("globalThis", "globalThis.globalThis === globalThis"),
            (
                "typed-array",
                "(() => { const a = new Uint8Array([1, 2, 3]); return a.length === 3 && a[1] === 2; })()",
            ),
            (
                "array-findLast",
                "[1, 2, 3, 2].findLast(x => x === 2) === 2",
            ),
            (
                "array-toSorted",
                "[3, 1, 2].toSorted().join(',') === '1,2,3'",
            ),
            (
                "string-normalize",
                "'e\\u0301'.normalize('NFC') === '\\u00e9'",
            ),
            (
                "weakref",
                "(() => { const r = new WeakRef({ x: 42 }); return r.deref().x === 42; })()",
            ),
            ("structuredClone", "structuredClone({ a: [1] }).a[0] === 1"),
            ("queueMicrotask", "typeof queueMicrotask === 'function'"),
        ];
        fn run<E: JsEngine>(realm: &mut E, source: &str) -> bool {
            if let Some(expr) = source.strip_prefix("await ") {
                let script = format!(
                    "globalThis.__subset_v = undefined; \
                     (async () => {{ globalThis.__subset_v = await ({expr}); }})();"
                );
                if realm.eval(EvalKind::Classic, &script, "subset.js").is_err() {
                    return false;
                }
                if realm.drain_jobs().is_err() {
                    return false;
                }
                matches!(
                    realm.eval(EvalKind::Classic, "globalThis.__subset_v", "subset.js"),
                    Ok(JsValue::Bool(true))
                )
            } else {
                matches!(
                    realm.eval(EvalKind::Classic, source, "subset.js"),
                    Ok(JsValue::Bool(true))
                )
            }
        }
        let (_g, mut tok) = realm();
        let mut quick =
            crate::TabRealm::new(&crate::RealmConfig::default()).expect("quickjs realm");
        let (mut tok_pass, mut quick_pass) = (0usize, 0usize);
        let mut tok_failures = Vec::new();
        println!("test262-style subset ({} rows):", SUBSET.len());
        for (name, source) in SUBSET {
            let t = run(&mut tok, source);
            let q = run(&mut quick, source);
            tok_pass += usize::from(t);
            quick_pass += usize::from(q);
            if !t {
                tok_failures.push(*name);
            }
            println!(
                "  {:<28} tok {:<4} quick {:<4}",
                name,
                if t { "PASS" } else { "FAIL" },
                if q { "PASS" } else { "FAIL" }
            );
        }
        println!(
            "  tok-js {tok_pass}/{}  quickjs {quick_pass}/{}  tok failures: {tok_failures:?}",
            SUBSET.len(),
            SUBSET.len()
        );
        // Every row is a landed-surface behaviour except the
        // known-absent tail; the exact failure list is asserted
        // so a regression (or a fix) updates the standings docs.
        assert_eq!(tok_failures, EXPECTED_TOK_SUBSET_FAILURES);
    }

    /// Subset rows tok-js does not pass yet (C12 standings;
    /// update with TOK-JS-EMBEDDING.md when one lands).
    const EXPECTED_TOK_SUBSET_FAILURES: &[&str] = &[
        "logical-assign",
        "class-private",
        "tagged-template",
        "typed-array",
        "string-normalize",
        "weakref",
        "structuredClone",
    ];
}

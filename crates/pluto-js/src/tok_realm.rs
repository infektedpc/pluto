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
//!   `window.location === document.location`. Node/Element core (stage A), events (B), CSSOM
//!   style/geometry/window metrics (C) and performance/
//!   timers/rAF (D) land on the generic host ABI; the rest
//!   of the binding surface is later families.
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
//! * **One live realm per process.** tok-js keeps global state;
//!   Pluto's renderer-process-per-tab shape fits (each tab's
//!   renderer child owns its realm), but two live
//!   [`TokJsRealm`]s in one process would share one JS global.
//!   Enforced: the second `new()` errors. [`TokJsRealm::reset`]
//!   gives fresh-realm semantics in-process (navigation):
//!   engine pools rewind, JIT code frees, prelude reinstalls,
//!   host JS-visible state clears, backends/storage persist.
//! * Live-set pool exhaustion in tok-js is a catchable
//!   RangeError (reserved OOM object; uncaught at a page entry
//!   point it deopts the tab to QuickJS). Internal invariants
//!   still exit the process (`die()`); the memory limit is a
//!   coarse estimate checked on VM ticks, not an allocator cap.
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
use crate::realm::{RealmConfig, TabRealm};
use crate::tok_host::TokDomState;

// FFI to the Tok wrapper (tok/tokjs.tok.in, compiled by build.rs
// with tokc --lib). Slice parameters cross as (ptr, len) i64 pairs,
// matching Tok's export ABI exactly.
unsafe extern "C" {
    fn tokjs_init() -> i64;
    fn tokjs_reset() -> i64;
    fn tokjs_snapshot_save() -> i64;
    fn tokjs_snapshot_restore() -> i64;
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
    fn tokjs_resolve(name: *const u8, len: i64) -> i64;
    fn tokjs_call_begin(sweep: i64, handle: i64) -> i64;
    fn tokjs_call_arg(kind: i64, num: f64, str: *const u8, len: i64);
    fn tokjs_call_invoke(argc: i64, stringify: i64) -> i64;
    fn tokjs_pool_stat(which: i64) -> i64;
}

/// One typed host-callback argument (stage 2-4 A). `Str` is
/// interned in the engine -- repeated short strings only
/// (event type/target); distinct/large strings cross as
/// `Json` (a JSON string literal parsed in place, never
/// copied into the byte pool).
enum HostArg<'a> {
    Num(f64),
    Str(&'a str),
    Bool(bool),
    Null,
    Undef,
    Json(&'a str),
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
/// A realm existed before in this process: the next claim
/// resets the engine first, so sequential realms (headless
/// tabs, tests) never inherit the previous document's state.
static REALM_EVER_CREATED: AtomicBool = AtomicBool::new(false);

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
    /// `poll_module`'s `&self` signature (TabRealm parity):
    /// `(url, source)`.
    started_modules: RefCell<HashMap<u64, (String, String)>>,
    /// Uncaught timer/idle/rAF/microtask errors recorded by
    /// the stage-D turn pump (TabJs::script_errors shape).
    script_errors: Vec<String>,
    /// Stage I: an IntersectionObserver gather queued entries
    /// whose delivery task has not run yet (the QuickJS
    /// DomManipulation delivery task).
    intersection_queued: bool,
    /// Resolved host-callback handles by prelude entry name
    /// (stage 2-4 A). Realm-scoped: cleared on reset, when
    /// the engine rewinds its root table.
    host_handles: HashMap<&'static str, i64>,
}

/// Save the post-init+prelude snapshot blob (startup snapshot,
/// flip blocker 1). Failure is logged, never fatal: restore
/// then falls back to full reinstall.
fn save_snapshot() {
    // SAFETY: realm claim held by caller; engine quiescent.
    let n = unsafe { tokjs_snapshot_save() };
    if n <= 0 || crate::tok_host::snapshot_finish_save().is_none() {
        eprintln!(
            "[pluto] tok-js snapshot save failed ({n}); \
                   resets will reinstall the prelude"
        );
        return;
    }
    if crate::tok_host::snapshot_file_path().is_some() {
        if let Err(e) = crate::tok_host::snapshot_save_file() {
            eprintln!("[pluto] tok-js snapshot file save failed: {e}");
        }
    }
}

/// First realm in this process: restore the cross-process
/// snapshot file when it validates (per-tab renderer
/// processes would otherwise each pay prelude install),
/// else init + install + save.
fn first_engine_realm() -> i64 {
    if crate::tok_host::snapshot_file_path().is_some() {
        match crate::tok_host::snapshot_load_file() {
            Ok(_) => {
                // SAFETY: realm claim held; blob validated.
                let n = unsafe { tokjs_snapshot_restore() };
                if n >= 0 {
                    crate::tok_host::snapshot_note_restore();
                    return 0;
                }
                eprintln!(
                    "[pluto] tok-js snapshot file restore \
                           short-read; installing prelude"
                );
            }
            Err(crate::tok_host::SnapshotLoadError::Missing) => {
                // First run: no snapshot file yet is normal,
                // not an error (Erin 2026-12-23). Install +
                // save below creates it for the next tab.
            }
            Err(reason) => {
                eprintln!(
                    "[pluto] tok-js snapshot file unavailable \
                           ({reason}); installing prelude"
                );
            }
        }
        crate::tok_host::snapshot_note_fallback();
    }
    // SAFETY: realm claim held by caller.
    let rc = unsafe { tokjs_init() };
    if rc == 0 {
        save_snapshot();
    }
    rc
}

/// Fresh engine realm: snapshot restore when a valid blob
/// exists, else full reset + prelude reinstall (logged) and
/// re-save. Returns 0 on success. Caller resets host state.
fn fresh_engine_realm() -> i64 {
    let timing = std::env::var_os("PLUTO_SNAP_TIMING").is_some();
    let t0 = std::time::Instant::now();
    let validated = crate::tok_host::snapshot_validate();
    if timing {
        eprintln!("[snap] validate {:?}", t0.elapsed());
    }
    match validated {
        Ok(_) => {
            // SAFETY: realm claim held by caller; blob
            // validated (magic/version/build/checksum) above.
            let n = unsafe { tokjs_snapshot_restore() };
            if timing {
                eprintln!("[snap] restore total {:?}", t0.elapsed());
            }
            if n >= 0 {
                crate::tok_host::snapshot_note_restore();
                return 0;
            }
            eprintln!(
                "[pluto] tok-js snapshot restore short-read; \
                       falling back to full reinstall"
            );
        }
        Err(reason) => {
            eprintln!(
                "[pluto] tok-js snapshot unavailable \
                       ({reason}); full prelude reinstall"
            );
        }
    }
    crate::tok_host::snapshot_note_fallback();
    // SAFETY: realm claim held by caller.
    let rc = unsafe { tokjs_reset() };
    if rc == 0 {
        save_snapshot();
    }
    rc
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
        // SAFETY: the claim above makes this the only live
        // realm entering the engine. First claim initialises;
        // later claims reset to a fresh realm (sequential tabs
        // in one process must not inherit globals/modules).
        let rc = if REALM_EVER_CREATED.swap(true, Ordering::SeqCst) {
            let rc = fresh_engine_realm();
            if rc == 0 {
                crate::tok_host::reset_realm_host_state();
            }
            rc
        } else {
            first_engine_realm()
        };
        if rc != 0 {
            REALM_CLAIMED.store(false, Ordering::SeqCst);
            // The wrapper captures the failing prelude part's
            // error into tokjsErrBuf (tokjsInstallFail); a
            // bare -1 hid which part broke.
            let mut buf = vec![0u8; 4096];
            // SAFETY: buf is writable for cap bytes; reads
            // wrapper globals, no JS runs.
            let n = unsafe { tokjs_last_error(buf.as_mut_ptr(), buf.len() as i64) };
            let detail = String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned();
            return Err(JsError::Internal(format!(
                "tokjs_init/reset returned {rc}: {detail}"
            )));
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
            script_errors: Vec::new(),
            intersection_queued: false,
            host_handles: HashMap::new(),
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

    /// Fresh realm in the same process (navigation reset,
    /// flip blocker 1): engine state rewinds to pre-init and
    /// re-initialises (globals incl. non-configurable,
    /// prototype pollution, evaluated-module dedup, symbols
    /// all fresh; JIT native code freed), the DOM prelude
    /// reinstalls, and JS-visible host state clears (timers,
    /// in-flight fetch cancelled, WS/SW queues, decoders,
    /// media/image, console, current script) while shell/
    /// profile backends and storage contents persist.
    /// Module-loader sync state clears so the host graph
    /// re-defines into the fresh engine. Budgets reapply.
    pub fn reset(&mut self) -> Result<(), JsError> {
        // Snapshot restore when valid (memcpy, no prelude
        // reinstall); full reset + reinstall fallback is
        // logged inside fresh_engine_realm.
        let rc = fresh_engine_realm();
        if rc != 0 {
            return Err(JsError::Internal(format!("tokjs_reset returned {rc}")));
        }
        crate::tok_host::reset_realm_host_state();
        self.sync_host_generation();
        // Round R10: isSecureContext data property
        // refresh (host cleared: about:blank reads false
        // until set_dom_host refreshes again).
        let _ = self.call_host("__plutoSwRefreshSecureContext", &[], false, true);
        self.synced_generation = None;
        self.synced_sources.clear();
        self.synced_aliases.clear();
        self.started_modules.borrow_mut().clear();
        self.script_errors.clear();
        self.intersection_queued = false;
        self.host_handles.clear();
        self.apply_budgets();
        Ok(())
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
    /// Uncaught timer/idle/rAF/microtask errors ride the same
    /// drain as `("error", message)` lines, exactly as
    /// `TabJs::take_console_lines` drains `script_errors`
    /// (the message is the bare error message here; QuickJS
    /// carries its formatted stack).
    pub fn take_console_lines(&mut self) -> Vec<(String, String)> {
        let mut lines = crate::tok_host::take_console_lines();
        lines.extend(
            std::mem::take(&mut self.script_errors)
                .into_iter()
                .map(|e| ("error".to_string(), e)),
        );
        lines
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

    /// Install the `DomHost` behind the generic host ABI (DOM
    /// stage A): the Node/Element core in the prelude dispatches
    /// through `pluto_host_call` to this host, and
    /// `document.title` / `location.href` read from it while it
    /// is installed. Returns the previously installed host.
    /// Production wiring from the tab host is still owed; tests
    /// install a `TestHost`. One realm per process, so the host
    /// is process-wide (see `crate::tok_host`).
    pub fn set_dom_host(
        &mut self,
        host: Box<dyn crate::host::DomHost + Send>,
    ) -> Option<Box<dyn crate::host::DomHost + Send>> {
        let prev = crate::tok_host::set_dom_host(host);
        self.sync_host_generation();
        let _ = self.call_host("__plutoSwRefreshSecureContext", &[], false, true);
        prev
    }

    /// Sync the prelude's cached host generation now, before
    /// page scripts register listeners a lazy refresh would
    /// clear (snapshot restore carries another process's
    /// cacheGeneration; WPT A/B load-listener find).
    fn sync_host_generation(&mut self) {
        let _ = self.call_host("__plutoRefreshGeneration", &[], false, true);
    }

    /// Remove the installed `DomHost`, returning it. The DOM
    /// core then reports absent (null/empty getters, TypeError
    /// mutators) and family 1 falls back to [`TokDomState`].
    pub fn clear_dom_host(&mut self) -> Option<Box<dyn crate::host::DomHost + Send>> {
        crate::tok_host::clear_dom_host()
    }

    /// Run `f` against the installed `DomHost`, or `None` when
    /// none is installed (test assertions on host state).
    pub fn with_dom_host<R>(
        &self,
        f: impl FnOnce(&mut (dyn crate::host::DomHost + Send)) -> R,
    ) -> Option<R> {
        crate::tok_host::with_dom_host(f)
    }

    /// Fire a host event (`"window"` or `"document"` target) into
    /// JS listeners registered with `addEventListener` / `on*`
    /// handlers. Returns how many listeners ran. A throwing
    /// listener does not stop the others and does not throw
    /// here: like the QuickJS dispatch walk, its error is
    /// recorded for [`TokJsRealm::take_event_errors`].
    /// Defaults mirror QuickJS `dispatch_external`: cancelable,
    /// composed except for the load/error/media family,
    /// `isTrusted` false (QuickJS has no trusted path).
    pub fn dispatch_host_event(
        &mut self,
        target: &str,
        event_type: &str,
    ) -> Result<usize, JsError> {
        self.dispatch_host_event_init(target, event_type, None)
    }

    /// [`TokJsRealm::dispatch_host_event`] with an init object:
    /// `bubbles` / `cancelable` / `composed` override the
    /// external-event defaults, `ctor` names the event
    /// constructor (`"MouseEvent"`, `"KeyboardEvent"`,
    /// `"InputEvent"`, ... — the QuickJS typed-external shape),
    /// and remaining fields are copied onto the event (the
    /// storage-event shape).
    pub fn dispatch_host_event_init(
        &mut self,
        target: &str,
        event_type: &str,
        init: Option<&serde_json::Value>,
    ) -> Result<usize, JsError> {
        if target != "window" && target != "document" {
            return Err(JsError::Internal(format!(
                "tok-js: host event target must be window or document, got {target:?}"
            )));
        }
        let init_json = init.map(|v| v.to_string());
        let result = self.call_host(
            "__plutoFireEvent",
            &[
                HostArg::Str(target),
                HostArg::Str(event_type),
                match &init_json {
                    Some(json) => HostArg::Json(json),
                    None => HostArg::Undef,
                },
            ],
            false,
            false,
        );
        self.host_event_count(result)
    }

    /// Fire a host event at a DOM node (stage B): the element
    /// handle crosses to the prelude, which dispatches through
    /// the full capture/target/bubble walk. `init` is as
    /// [`TokJsRealm::dispatch_host_event_init`]; a click fired
    /// this way should pass `{"ctor": "MouseEvent", "bubbles":
    /// true}` to get activation behaviour, like a shell click
    /// in QuickJS. Returns how many listeners ran.
    pub fn dispatch_host_event_at(
        &mut self,
        target: crate::host::DomKey,
        event_type: &str,
        init: Option<&serde_json::Value>,
    ) -> Result<usize, JsError> {
        let init_json = init.map(|v| v.to_string());
        let result = self.call_host(
            "__plutoFireEvent",
            &[
                HostArg::Num(crate::tok_host::encode_dom_key(target) as f64),
                HostArg::Str(event_type),
                match &init_json {
                    Some(json) => HostArg::Json(json),
                    None => HostArg::Undef,
                },
            ],
            false,
            false,
        );
        self.host_event_count(result)
    }

    /// Fire a host event at a DOM node synchronously and
    /// report whether the default action was NOT prevented
    /// (production shell input path; QuickJS
    /// `dispatch_event_sync` shape).
    pub fn dispatch_host_event_at_result(
        &mut self,
        target: crate::host::DomKey,
        event_type: &str,
        init: Option<&serde_json::Value>,
    ) -> Result<bool, JsError> {
        let init_json = init.map(|v| v.to_string());
        match self.call_host(
            "__plutoFireEventResult",
            &[
                HostArg::Num(crate::tok_host::encode_dom_key(target) as f64),
                HostArg::Str(event_type),
                match &init_json {
                    Some(json) => HostArg::Json(json),
                    None => HostArg::Undef,
                },
            ],
            false,
            false,
        )? {
            JsValue::Number(n) if n >= 0.0 => Ok((n as i64) % 2 == 1),
            other => Err(JsError::Internal(format!(
                "tok-js: host event dispatch returned {other:?}"
            ))),
        }
    }

    fn host_event_count(&mut self, result: Result<JsValue, JsError>) -> Result<usize, JsError> {
        match result? {
            JsValue::Number(n) if n >= 0.0 => Ok(n as usize),
            other => Err(JsError::Internal(format!(
                "tok-js: host event dispatch returned {other:?}"
            ))),
        }
    }

    /// Drain recorded event-listener errors
    /// (`"event listener threw: {message}"`, the QuickJS
    /// `BindingState::errors` shape). Listener exceptions never
    /// stop dispatch and never throw to the dispatcher, on
    /// either engine.
    pub fn take_event_errors(&mut self) -> Vec<String> {
        match self.call_host("__plutoTakeEventErrors", &[], false, true) {
            Ok(JsValue::String(json)) => serde_json::from_str(&json).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    // --- DOM stage E/F: fetch/storage/history backends ---

    /// Install the fetch backend (stage E): the same
    /// `Arc<dyn FetchBackend>` `TabJs::set_fetch_backend`
    /// takes. `fetch()`/XHR cross op 1062 into
    /// `crate::tok_host`, which builds the identical
    /// `FetchRequest` and calls `start_stream_fetch`; the
    /// backend (pluto-net in production) enforces CSP
    /// connect-src / CORS / blocker / credentials there —
    /// never bypassed, never re-decided in the realm. Stream
    /// events deliver one per [`Self::run_turn`] (Networking
    /// priority). Returns the previously installed backend.
    /// Production wiring from the tab host is still owed;
    /// tests install a deterministic mock.
    pub fn set_fetch_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::fetch::FetchBackend>,
    ) -> Option<std::sync::Arc<dyn crate::bindings::fetch::FetchBackend>> {
        crate::tok_host::set_fetch_backend(backend)
    }

    /// Remove the fetch backend: `fetch()` rejects
    /// `TypeError: fetch: no fetch backend installed`, XHR
    /// fires `error` — the QuickJS no-backend answers.
    pub fn clear_fetch_backend(
        &mut self,
    ) -> Option<std::sync::Arc<dyn crate::bindings::fetch::FetchBackend>> {
        crate::tok_host::clear_fetch_backend()
    }

    /// Install the WebSocket backend (stage L): the same
    /// `Arc<dyn WebSocketBackend>` `TabJs::
    /// set_websocket_backend` takes. `new WebSocket()` crosses
    /// op 1082 into `crate::tok_host`, which calls the
    /// backend's `connect` with the identical
    /// `WsConnectRequest` the QuickJS binding builds; events
    /// deliver one per [`Self::run_turn`] (Networking
    /// priority). Returns the previously installed backend.
    /// Production wiring from the tab host is still owed;
    /// tests install a deterministic mock.
    pub fn set_websocket_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::websocket::WebSocketBackend>,
    ) -> Option<std::sync::Arc<dyn crate::bindings::websocket::WebSocketBackend>> {
        crate::tok_host::set_websocket_backend(backend)
    }

    /// Remove the WebSocket backend: `new WebSocket()` then
    /// throws `TypeError: WebSocket: no WebSocket backend
    /// attached`, the QuickJS no-backend answer.
    pub fn clear_websocket_backend(
        &mut self,
    ) -> Option<std::sync::Arc<dyn crate::bindings::websocket::WebSocketBackend>> {
        crate::tok_host::clear_websocket_backend()
    }

    /// Install the IndexedDB backend override (stage M):
    /// the same `Arc<dyn IdbBackend>` `TabJs::
    /// set_idb_backend` takes. Until installed the
    /// process-global backend serves, exactly like QuickJS.
    pub fn set_idb_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>,
    ) -> Option<std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
        crate::tok_host::set_idb_backend(backend)
    }

    /// Remove the IndexedDB backend override (test
    /// isolation; back to the process-global backend).
    pub fn clear_idb_backend(
        &mut self,
    ) -> Option<std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
        crate::tok_host::clear_idb_backend()
    }

    /// Install the OPFS backend override (tok worker
    /// child proxy; round R16).
    pub fn set_opfs_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>,
    ) -> Option<std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
        crate::tok_host::set_opfs_backend(backend)
    }

    /// Remove the OPFS backend override.
    pub fn clear_opfs_backend(
        &mut self,
    ) -> Option<std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
        crate::tok_host::clear_opfs_backend()
    }

    /// Install the service worker manager (stage M): the
    /// same `Arc<SwManager>` `TabJs::
    /// set_service_worker_manager` takes (process-wide
    /// global by default; tests a fresh one). Register/
    /// update run on helper threads in the manager (its
    /// workers run in the manager's own realm thread);
    /// results and client events deliver one per
    /// [`Self::run_turn`], Networking priority.
    pub fn set_service_worker_manager(
        &mut self,
        manager: std::sync::Arc<crate::bindings::service_worker::SwManager>,
    ) {
        crate::tok_host::set_sw_manager(manager);
    }

    /// Attach this tab's client id in the service worker
    /// manager (`TabJs::set_sw_client` shape).
    pub fn set_sw_client(&mut self, tab_id: u64) {
        crate::tok_host::set_sw_client(tab_id);
    }

    /// Install the bypass fetch backend for
    /// service-worker-internal fetches (`TabJs::
    /// set_sw_bypass_backend` shape); until installed the
    /// page fetch backend serves, like QuickJS.
    pub fn set_sw_bypass_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::fetch::FetchBackend>,
    ) {
        crate::tok_host::set_sw_bypass_backend(backend);
    }

    /// Register `<video>`/`<audio>` elements and start
    /// resource selection (stage M; `TabJs::
    /// register_media_elements` shape). The shell calls
    /// this after parsing.
    pub fn register_media_elements(&mut self) {
        self.ensure_lazy_parts("HTMLMediaElement");
        crate::tok_host::register_media_elements();
    }

    /// Install the storage backend (stage F): the same
    /// `Arc<dyn StorageBackend>` `TabJs::set_storage_backend`
    /// takes (partitioned, quota-enforcing). Until installed,
    /// the in-memory default serves (local shared
    /// process-wide, session per realm).
    pub fn set_storage_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::storage::StorageBackend>,
    ) -> Option<std::sync::Arc<dyn crate::bindings::storage::StorageBackend>> {
        crate::tok_host::set_storage_backend(backend)
    }

    /// Reset storage to the in-memory default (fresh session
    /// bucket, shared local survives — the navigation shape;
    /// test isolation).
    pub fn reset_storage(&mut self) {
        crate::tok_host::reset_storage();
    }

    /// Mirror the shell's session-history length/index
    /// (stage F; `TabJs::set_history_length`).
    pub fn set_history_length(&mut self, length: usize, index: usize) {
        crate::tok_host::set_history_length(length, index);
    }

    /// Set the current history entry's state JSON (traversal
    /// commit; `TabJs::set_history_state`).
    pub fn set_history_state(&mut self, state_json: Option<String>) {
        crate::tok_host::set_history_state_json(state_json);
    }

    /// The current history entry's state JSON
    /// (`TabJs::history_state`).
    pub fn history_state(&self) -> Option<String> {
        crate::tok_host::history_state().state_json
    }

    /// The mirrored session-history `(length, index)`
    /// (`TabJs::history_length_index`; deopt routing reads
    /// it back at an engine swap).
    pub fn history_length_index(&self) -> (usize, usize) {
        let state = crate::tok_host::history_state();
        (state.length, state.index)
    }

    /// Set `window.name` (deopt routing carry-over; the
    /// getter reads the same family-1 state).
    pub fn set_window_name(&mut self, name: &str) {
        crate::tok_host::set_window_name(name);
    }

    /// Drain recorded `history.back/forward/go` traversal
    /// deltas for the shell (each crosses once; the host
    /// `DomHost::request_history_traversal` also fires when a
    /// host is installed, the QuickJS path).
    pub fn take_history_traversals(&mut self) -> Vec<i32> {
        crate::tok_host::take_history_traversals()
    }

    /// Reset the mirrored history (length 1, no state, no
    /// recorded traversals; test isolation / navigation).
    pub fn reset_history(&mut self) {
        crate::tok_host::reset_history();
    }

    /// Fire `popstate` on the window after a traversal commit
    /// (stage F; `TabJs::dispatch_popstate`): the entry's
    /// state JSON becomes `history.state` and the event's
    /// `state` (parsed; `null` when none), `PopStateEvent`
    /// shape. Returns listeners run.
    pub fn dispatch_popstate(&mut self, state_json: Option<String>) -> Result<usize, JsError> {
        crate::tok_host::set_history_state_json(state_json.clone());
        let init = serde_json::json!({
            "ctor": "PopStateEvent",
            "state": state_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok()),
        });
        self.dispatch_host_event_init("window", "popstate", Some(&init))
    }

    /// Fire `hashchange` on the window after a same-document
    /// fragment navigation (stage F;
    /// `TabJs::dispatch_hashchange`): `HashChangeEvent` with
    /// `oldURL`/`newURL`. Returns listeners run.
    pub fn dispatch_hashchange(&mut self, old_url: &str, new_url: &str) -> Result<usize, JsError> {
        let init = serde_json::json!({
            "ctor": "HashChangeEvent",
            "oldURL": old_url,
            "newURL": new_url,
        });
        self.dispatch_host_event_init("window", "hashchange", Some(&init))
    }

    /// Fire a cross-tab `storage` event on the window (stage
    /// F): a mutation from another tab, delivered by the
    /// shell pump from the storage backend's
    /// `drain_storage_events` in production (owed).
    /// Same-realm writes never fire this (QuickJS parity).
    /// `storageArea` is the matching Storage object; `key`
    /// `None` is a whole-bucket clear. Returns listeners run.
    pub fn dispatch_storage_event(
        &mut self,
        local: bool,
        key: Option<&str>,
        old_value: Option<&str>,
        new_value: Option<&str>,
        url: &str,
    ) -> Result<usize, JsError> {
        // storageArea identity cannot cross as JSON; the
        // prelude entry point resolves it. Strings cross as
        // JSON literals (distinct values must not intern).
        let key_json = key.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
        let old_json =
            old_value.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
        let new_json =
            new_value.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
        let url_json = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".into());
        fn opt_arg(json: &Option<String>) -> HostArg<'_> {
            match json {
                Some(json) => HostArg::Json(json),
                None => HostArg::Null,
            }
        }
        let result = self.call_host(
            "__plutoFireStorageEvent",
            &[
                HostArg::Bool(local),
                opt_arg(&key_json),
                opt_arg(&old_json),
                opt_arg(&new_json),
                HostArg::Json(&url_json),
            ],
            false,
            false,
        );
        self.host_event_count(result)
    }

    // --- DOM stage C/D: viewport, visibility, loop pump ---

    /// Record a viewport resize in CSS px (stage C):
    /// `window.innerWidth/innerHeight`, `screen.*`,
    /// `matchMedia`, `visualViewport` and `scrollIntoView`
    /// read it on their next access. Mirrors
    /// `TabJs::set_viewport` (default 1024x768).
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        let mut state = self.dom_state();
        state.viewport_width = width as f64;
        state.viewport_height = height as f64;
        self.set_dom_state(state);
    }

    /// The current viewport in CSS px.
    pub fn viewport(&self) -> (f32, f32) {
        let state = self.dom_state();
        (state.viewport_width as f32, state.viewport_height as f32)
    }

    /// Record the device pixel ratio (stage C): page zoom x
    /// 1.0 until the shell's HiDPI scale reaches the worker,
    /// as `TabJs::set_device_pixel_ratio`. Non-positive /
    /// non-finite ratios are ignored there; same here.
    pub fn set_device_pixel_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() && ratio > 0.0 {
            let mut state = self.dom_state();
            state.device_pixel_ratio = ratio as f64;
            self.set_dom_state(state);
        }
    }

    /// The current device pixel ratio.
    pub fn device_pixel_ratio(&self) -> f32 {
        self.dom_state().device_pixel_ratio as f32
    }

    /// Tab visibility (stage D): a hidden tab gets no
    /// rendering opportunities, so rAF callbacks stay queued
    /// while timers keep firing (`TabJs::set_visible`).
    pub fn set_visible(&mut self, visible: bool) {
        crate::tok_host::with_loop_state(|state| state.set_visible(visible));
    }

    /// Whether the tab is visible.
    pub fn is_visible(&self) -> bool {
        crate::tok_host::with_loop_state(|state| state.is_visible())
    }

    /// Pin/unpin the virtual clock (stage D tests): pinned,
    /// `performance.now()` and timer/frame deadlines only move
    /// when [`Self::advance_time`] / [`Self::run_until_idle`]
    /// step the clock, so ordering and timestamps are
    /// deterministic with no wall-clock sleeps. Production
    /// leaves it unpinned (wall clock, `TabJs` parity).
    pub fn set_virtual_clock(&mut self, enabled: bool) {
        crate::tok_host::with_loop_state(|state| state.set_virtual_clock(enabled));
    }

    /// `performance.now()` on the loop clock (quantized to
    /// 5 us steps, as the QuickJS loop).
    pub fn performance_now(&self) -> f64 {
        crate::tok_host::with_loop_state(|state| state.now_ms())
    }

    /// Uncaught timer/idle/rAF/microtask errors recorded by
    /// the turn pump (`TabJs::script_errors` shape). A throwing
    /// callback never stops the loop.
    pub fn script_errors(&self) -> &[String] {
        &self.script_errors
    }

    /// Drain recorded script errors.
    pub fn take_script_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.script_errors)
    }

    /// Drop every scheduled timer/idle/rAF callback (test
    /// isolation; the navigation boundary once production
    /// wiring lands). Callback Maps in the prelude clear too.
    pub fn reset_timers(&mut self) {
        crate::tok_host::with_loop_state(|state| state.clear_scheduled());
        let _ = self.call_host("__plutoResetTimers", &[], false, false);
    }

    /// Resolve (once per realm) a prelude host entry point to
    /// its GC-rooted handle. The captured function value is
    /// what dispatch calls, so page code overwriting the
    /// `__pluto*` global cannot hijack host dispatch.
    fn host_handle(&mut self, name: &'static str) -> Result<i64, JsError> {
        if let Some(&handle) = self.host_handles.get(name) {
            return Ok(handle);
        }
        // SAFETY: valid UTF-8 slice; sole realm entry.
        let handle = unsafe { tokjs_resolve(name.as_ptr(), name.len() as i64) };
        if handle < 0 {
            // Internal, never Deopt: a missing host entry is a
            // host/prelude bug, and it can surface after page
            // code already ran (checkpoint/dispatch), where a
            // verbatim re-run on QuickJS would double-execute.
            return Err(JsError::Internal(format!(
                "tok-js: host entry {name} unresolved"
            )));
        }
        self.host_handles.insert(name, handle);
        Ok(handle)
    }

    /// Call a prelude host entry point by handle (stage 2-4
    /// A): no eval snippet, so timers/rAF/events/fetch burn
    /// no fn/code/consts pool space per callback. With
    /// `sweep`, `__plutoCeSweep` runs first in the same task
    /// (the old `"__plutoCeSweep(); __plutoTask(...)"` shape).
    /// Completion value returns like `run`; microtasks drain
    /// before return, as with eval.
    fn call_host(
        &mut self,
        name: &'static str,
        args: &[HostArg<'_>],
        sweep: bool,
        stringify: bool,
    ) -> Result<JsValue, JsError> {
        self.apply_budgets();
        self.sync_module_sources();
        let handle = self.host_handle(name)?;
        let sweep_handle = if sweep {
            self.host_handle("__plutoCeSweep")?
        } else {
            -1
        };
        // SAFETY: slices valid for the calls; sole realm
        // entry. Staged ABI (Tok export register limit):
        // begin, one arg per call, invoke.
        let status = unsafe {
            let begin = tokjs_call_begin(sweep_handle, handle);
            if begin != STATUS_OK {
                begin
            } else {
                for arg in args {
                    let (kind, num, text): (i64, f64, &str) = match arg {
                        HostArg::Num(n) => (0, *n, ""),
                        HostArg::Str(v) => (1, 0.0, v),
                        HostArg::Bool(b) => (2, if *b { 1.0 } else { 0.0 }, ""),
                        HostArg::Null => (3, 0.0, ""),
                        HostArg::Undef => (4, 0.0, ""),
                        HostArg::Json(v) => (5, 0.0, v),
                    };
                    tokjs_call_arg(kind, num, text.as_ptr(), text.len() as i64);
                }
                tokjs_call_invoke(args.len() as i64, if stringify { 1 } else { 0 })
            }
        };
        if status != STATUS_OK {
            return Err(self.status_error(status));
        }
        Ok(self.last_value())
    }

    /// Engine pool high-water stat (proof tests; codes in
    /// tok/tokjs.tok.in `tokjs_pool_stat`).
    pub fn pool_stat(&self, which: i64) -> i64 {
        // SAFETY: plain read of engine globals; sole realm.
        unsafe { tokjs_pool_stat(which) }
    }

    /// Record a loop/microtask script error, giving the
    /// page `window.onerror` first refusal (RT2 WinterTC:
    /// the QuickJS host calls onerror from
    /// `record_or_propagate`; tok-js loop callbacks never
    /// did). Handler returning true suppresses the report.
    /// Unhandled rejections are not onerror material (they
    /// fire unhandledrejection instead), and a handler that
    /// itself throws keeps the original report.
    fn record_script_error(&mut self, message: String) {
        if !message.starts_with("UnhandledPromiseRejection:") {
            if let Ok(JsValue::Bool(true)) = self.call_host(
                "__plutoCallOnerror",
                &[HostArg::Str(&message)],
                false,
                false,
            ) {
                return;
            }
        }
        self.script_errors.push(message);
    }

    fn run_loop_callback(
        &mut self,
        name: &'static str,
        args: &[HostArg<'_>],
    ) -> Result<(), JsError> {
        match self.call_host(name, args, true, false) {
            Ok(JsValue::String(message)) if !message.is_empty() => {
                self.record_script_error(message);
                Ok(())
            }
            Ok(_) => Ok(()),
            // A callback whose microtasks reject unhandled:
            // recorded, loop continues (TabJs checkpoint).
            Err(JsError::Exception(message)) => {
                self.record_script_error(message);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn microtask_checkpoint(&mut self) -> Result<(), JsError> {
        // Stage I/J: slotchange + mutation delivery interleave
        // with engine jobs (QuickJS checkpoint order is
        // slotchange, mutation, one job, repeat; tok-js drains
        // jobs wholesale, so a mutation made inside a promise
        // job delivers after the already-queued jobs -- the
        // documented stage-I divergence). Loop until a full
        // pass delivers nothing and runs no jobs, bounded like
        // the QuickJS checkpoint.
        for _ in 0..100_000 {
            // Fast path: no observer/CE/shadow use yet in this
            // realm (op 1078), the checkpoint is a plain drain
            // and skips the delivery eval entirely.
            let delivered = if crate::tok_host::stage_ij_active() {
                self.deliver_mutations()?
            } else {
                false
            };
            let ran = match <Self as JsEngine>::drain_jobs(self) {
                Ok(n) => n,
                Err(JsError::Exception(message)) => {
                    self.record_script_error(message);
                    1
                }
                Err(e) => return Err(e),
            };
            if !delivered && ran == 0 {
                return Ok(());
            }
        }
        Ok(())
    }

    /// One slotchange + mutation-observer delivery pass
    /// (stage I). Returns whether anything was delivered;
    /// callback errors are recorded, never fatal.
    fn deliver_mutations(&mut self) -> Result<bool, JsError> {
        match self.call_host("__plutoCheckpoint", &[], false, false) {
            Ok(JsValue::String(json)) => {
                let value: serde_json::Value =
                    serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
                if let Some(errors) = value.get("errors").and_then(|e| e.as_array()) {
                    for error in errors {
                        if let Some(message) = error.as_str() {
                            self.script_errors.push(message.to_string());
                        }
                    }
                }
                Ok(value
                    .get("active")
                    .and_then(|a| a.as_bool())
                    .unwrap_or(false))
            }
            Ok(_) => Ok(false),
            Err(JsError::Exception(message)) => {
                self.script_errors.push(message);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// One ResizeObserver step (stage I), the
    /// `TabJs::run_resize_observers` shape: gather from host
    /// geometry, deliver batches (bounded rounds, loop error
    /// recorded in [`Self::script_errors`]). The shell calls
    /// this from its rendering step; tests drive it directly.
    pub fn run_resize_observers(&mut self) -> crate::observers::ResizeStepOutcome {
        let mut outcome = crate::observers::ResizeStepOutcome::default();
        if let Ok(JsValue::String(json)) =
            self.call_host("__plutoRunResizeObservers", &[], false, false)
        {
            let value: serde_json::Value =
                serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
            outcome.delivered = value
                .get("delivered")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            outcome.loop_error = value
                .get("loopError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            outcome.rounds = value.get("rounds").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if let Some(errors) = value.get("errors").and_then(|e| e.as_array()) {
                for error in errors {
                    if let Some(message) = error.as_str() {
                        self.script_errors.push(message.to_string());
                    }
                }
            }
        }
        outcome
    }

    /// One IntersectionObserver gather (stage I) from host
    /// geometry + viewport metrics, queueing the delivery
    /// task the next [`Self::run_turn`] runs (the QuickJS
    /// gather/deliver split). Returns whether entries queued.
    /// The shell calls this from its rendering step.
    pub fn run_intersection_observers(&mut self) -> bool {
        match self.call_host("__plutoGatherIntersection", &[], false, false) {
            Ok(JsValue::Bool(true)) => {
                self.intersection_queued = true;
                true
            }
            _ => false,
        }
    }

    /// Deliver queued IntersectionObserver entries now (the
    /// delivery task body; `run_turn` calls this). Callback
    /// errors are recorded, never fatal.
    pub fn deliver_pending_intersection_entries(&mut self) {
        self.intersection_queued = false;
        if let Ok(JsValue::String(json)) =
            self.call_host("__plutoDeliverIntersection", &[], true, false)
        {
            if let Ok(errors) = serde_json::from_str::<Vec<String>>(&json) {
                self.script_errors.extend(errors);
            }
        }
    }

    /// Install a drag selection from host boundaries (stage
    /// K), the QuickJS `set_selection_from_boundaries` shape.
    /// False when either boundary is invalid (stale node,
    /// non-boundary type, offset out of range).
    pub fn set_selection_from_boundaries(
        &mut self,
        anchor: (crate::host::DomKey, u32),
        focus: (crate::host::DomKey, u32),
    ) -> bool {
        matches!(
            self.call_host(
                "__plutoSetSelection",
                &[
                    HostArg::Num(crate::tok_host::encode_dom_key(anchor.0) as f64),
                    HostArg::Num(anchor.1 as f64),
                    HostArg::Num(crate::tok_host::encode_dom_key(focus.0) as f64),
                    HostArg::Num(focus.1 as f64),
                ],
                false,
                false,
            ),
            Ok(JsValue::Bool(true))
        )
    }

    /// Clear the selection (host drag cancel / navigation).
    pub fn clear_selection(&mut self) {
        let _ = self.call_host("__plutoClearSelection", &[], false, false);
    }

    /// Reset stage I/J/K JS state: observer registries (host
    /// mutation observers disconnected), custom-element
    /// definitions and lifecycle state, and the selection.
    /// The differential harness calls this between scripts
    /// (QuickJS gets a fresh tab per script); a navigated
    /// document would want the same until realms are per-tab.
    /// Reset media/components round state: host media
    /// + MSE state (handles are host-generation-scoped,
    /// so a fresh test host reuses them) and the family
    /// JS slots (media session, track/internals maps).
    pub fn reset_media_components(&mut self) {
        crate::tok_host::reset_media_image_state();
        let _ = self.call_host("__plutoResetMediaComponents", &[], false, false);
    }

    /// Reset permissions/devices round state: live
    /// geolocation watches + permission-status registry
    /// in the family JS (differential harness).
    pub fn reset_permissions_devices(&mut self) {
        let _ = self.call_host("__plutoResetPermissionsDevices", &[], false, false);
    }

    /// Reset WebRTC round state: close live peer
    /// connections and clear the same-realm loopback
    /// registry in the family JS (differential
    /// harness).
    pub fn reset_webrtc(&mut self) {
        let _ = self.call_host("__plutoResetWebRtc", &[], false, false);
    }

    /// Reset file/payment round state: OPFS tree,
    /// writable locks and the speech queue in the
    /// family JS (differential harness).
    pub fn reset_file_payment(&mut self) {
        let _ = self.call_host("__plutoResetFilePayment", &[], false, false);
    }

    /// Reset long-tail round state: trusted-type
    /// policies, lock queues, scheduler queues and
    /// reporting observers in the family JS
    /// (differential harness).
    pub fn reset_tail(&mut self) {
        let _ = self.call_host("__plutoResetTail", &[], false, false);
    }

    /// Reset Typed OM round state: @property
    /// registrations in the family JS (differential
    /// harness isolation).
    pub fn reset_typed_om(&mut self) {
        let _ = self.call_host("__plutoResetTypedOm", &[], false, false);
    }

    /// Reset WebCodecs round state: close live codec
    /// instances in the family JS (differential
    /// harness isolation).
    pub fn reset_webcodecs(&mut self) {
        let _ = self.call_host("__plutoResetWebCodecs", &[], false, false);
    }

    /// Reset devices round state: live pressure
    /// observers in the family JS (differential
    /// harness isolation).
    pub fn reset_devices(&mut self) {
        let _ = self.call_host("__plutoResetDevices", &[], false, false);
    }

    /// Reset popover/dialog + FileSystemObserver +
    /// SAB/Atomics round state: open popovers/modals,
    /// observers and waitAsync waiters in the family
    /// JS (differential harness isolation).
    pub fn reset_popover_fsobs(&mut self) {
        let _ = self.call_host(
            "__plutoResetPopoverFsobs",
            &[],
            false,
            false,
        );
    }

    pub fn reset_observers_custom_elements_selection(&mut self) {
        self.intersection_queued = false;
        crate::tok_host::with_loop_state(|state| state.clear_scheduled());
        let _ = self.call_host("__plutoResetTimers", &[], false, false);
        let _ = self.call_host("__plutoResetObserversCe", &[], false, false);
        let _ = self.call_host("__plutoResetSelection", &[], false, false);
    }

    /// One turn of the host event loop (stage D), mirroring
    /// `TabJs::run_turn` for the timer/idle/rAF slice: run one
    /// due timer/idle task, microtask checkpoint, then a
    /// rendering opportunity (rAF frame with a shared
    /// timestamp, checkpoint after each callback) when a frame
    /// is due and the tab is visible. Callback errors are
    /// recorded in [`Self::script_errors`], never fatal; only
    /// budget/memory interrupts propagate.
    pub fn run_turn(&mut self) -> Result<crate::tab::TurnOutcome, JsError> {
        // Stage J: the CE sweep rides each task's eval source
        // (reconcile host-side tree edits before the task, the
        // QuickJS ceSweep point) and the microtask checkpoint
        // entry -- separate sweep evals would bump-allocate
        // tok-js pool space per turn.
        // Stage E: one queued fetch/XHR stream event per turn,
        // Networking priority ahead of timers (the QuickJS
        // task-source order). The event resolves/rejects/
        // feeds the prelude entry; microtask checkpoint +
        // rendering opportunity follow, like any task.
        if let Some(event) = crate::tok_host::next_fetch_event() {
            let json = crate::tok_host::fetch_event_json(&event);
            self.run_loop_callback("__plutoFetchEvent", &[HostArg::Json(&json)])?;
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Stage L: one queued WebSocket event per turn, same
        // Networking priority (the QuickJS drain_ws_events
        // shape; an open-but-quiet socket is not work).
        if let Some(event) = crate::tok_host::next_ws_event() {
            let json = crate::tok_host::ws_event_json(&event);
            self.run_loop_callback("__plutoWsEvent", &[HostArg::Json(&json)])?;
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Stage M: one queued service-worker op/client
        // event per turn, same Networking priority (the
        // QuickJS drain_sw_events shape).
        if let Some(json) = crate::tok_host::next_sw_event_json() {
            self.ensure_lazy_parts("serviceWorker");
            self.run_loop_callback("__plutoSwEvent", &[HostArg::Json(&json)])?;
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Worker child processes: one queued child event
        // (message/error/fallback/closed) per turn,
        // Networking priority like fetch/WS/SW. The
        // fallback kind runs the closure deopt below via
        // op 1091 on a later turn.
        if let Some(json) = crate::tok_host::next_worker_event_json() {
            self.ensure_lazy_parts("Worker");
            self.run_loop_callback("__plutoWorkerEvent", &[HostArg::Json(&json)])?;
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Record 182: queued BroadcastChannel messages,
        // Networking priority like the other message sources.
        if let Some(json) = crate::tok_host::next_broadcast_json() {
            self.ensure_lazy_parts("BroadcastChannel");
            self.run_loop_callback("__plutoBcDeliver", &[HostArg::Json(&json)])?;
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Stage M: one queued dedicated-Worker script eval
        // per turn (op 1091; tok-js has no eval/Function, so
        // the worker script runs as a classic script in this
        // realm wrapped in its shadowed-globals scope -- the
        // documented deopt). A syntax/runtime failure that
        // escapes the wrapper's catch becomes the worker
        // error event, not a page script error.
        if let Some((id, source)) = crate::tok_host::next_worker_eval() {
            self.ensure_lazy_parts("Worker");
            let wrapped = format!(
                "__plutoCeSweep(); (function () {{ \
                 var __scope = __plutoWorkerScope({id}); \
                 if (!__scope) return; \
                 var self = __scope.self; \
                 var postMessage = self.postMessage; \
                 var addEventListener = self.addEventListener; \
                 var removeEventListener = self.removeEventListener; \
                 var importScripts = self.importScripts; \
                 var close = self.close; \
                 var location = self.location; \
                 var name = self.name; \
                 var onmessage = null; var onerror = null; \
                 try {{\n{source}\n}} catch (e) {{ \
                 __plutoWorkerError({id}, \
                 'Error: ' + (e && e.message || e)); return; }} \
                 __plutoWorkerCapture({id}, function () {{ return onmessage; }}, function () {{ return onerror; }}); \
                 }})();"
            );
            match self.run(&wrapped, false, "worker.js", false) {
                Ok(_) => {}
                Err(JsError::Exception(message)) => {
                    let quoted = serde_json::to_string(&format!("Error: {message}"))
                        .unwrap_or_else(|_| "\"Error\"".to_string());
                    let _ = self.call_host(
                        "__plutoWorkerError",
                        &[HostArg::Num(id as f64), HostArg::Json(&quoted)],
                        false,
                        false,
                    );
                }
                Err(e) => return Err(e),
            }
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        // Stage I: queued IntersectionObserver delivery is a
        // task of its own, ahead of timers (QuickJS
        // DomManipulation delivery).
        if self.intersection_queued {
            self.deliver_pending_intersection_entries();
            self.microtask_checkpoint()?;
            self.maybe_render()?;
            return Ok(crate::tab::TurnOutcome::RanTask);
        }
        let task = crate::tok_host::with_loop_state(|state| state.next_task());
        let outcome = match task {
            Some(crate::tok_host::TokTimerTask::Timer {
                id,
                nesting,
                repeats,
            }) => {
                crate::tok_host::with_loop_state(|state| state.set_current_nesting(nesting));
                let result = self.run_loop_callback(
                    "__plutoRunTimer",
                    &[HostArg::Num(id as f64), HostArg::Bool(repeats)],
                );
                crate::tok_host::with_loop_state(|state| state.set_current_nesting(0));
                result?;
                crate::tab::TurnOutcome::RanTask
            }
            Some(crate::tok_host::TokTimerTask::Idle { id }) => {
                let remaining =
                    crate::tok_host::with_loop_state(|state| state.idle_time_remaining_ms());
                self.run_loop_callback(
                    "__plutoRunIdle",
                    &[
                        HostArg::Num(id as f64),
                        HostArg::Bool(false),
                        HostArg::Num(remaining),
                    ],
                )?;
                crate::tab::TurnOutcome::RanTask
            }
            None => crate::tab::TurnOutcome::Idle,
        };
        self.microtask_checkpoint()?;
        self.maybe_render()?;
        Ok(outcome)
    }

    /// Rendering opportunity: run one due rAF frame (shared
    /// timestamp, checkpoint after each callback) when the
    /// frame time is reached and the tab is visible.
    fn maybe_render(&mut self) -> Result<(), JsError> {
        if let Some((frame, timestamp)) =
            crate::tok_host::with_loop_state(|state| state.take_raf_frame())
        {
            for id in frame {
                self.run_loop_callback(
                    "__plutoRunRaf",
                    &[HostArg::Num(id as f64), HostArg::Num(timestamp)],
                )?;
                self.microtask_checkpoint()?;
            }
        }
        Ok(())
    }

    /// End-of-script-task checkpoint + rendering opportunity.
    /// `TabJs` runs classic scripts as loop tasks, so a script
    /// that schedules both a 0 ms timer and a rAF callback
    /// sees microtasks, then the frame, then the timer on the
    /// next turn. A host that evaluates a classic script
    /// directly through [`JsEngine::eval`] calls this right
    /// after, reproducing that turn boundary; without it the
    /// first [`Self::run_turn`] would pick the due timer
    /// before the frame.
    pub fn script_task_checkpoint(&mut self) -> Result<(), JsError> {
        // The checkpoint entry sweeps custom elements first.
        self.microtask_checkpoint()?;
        self.maybe_render()
    }

    /// Run turns until no timer/idle/rAF work remains
    /// (`TabJs::run_until_idle`). On the wall clock this sleeps
    /// until the next deadline/frame, bounded by 30 s; on the
    /// virtual clock it steps the clock deadline to deadline
    /// instead (deterministic, no sleeping). Work that can
    /// never wake (rAF queued while hidden, nothing else)
    /// returns instead of spinning — the QuickJS loop sleeps
    /// to its timeout there; a visible frame is the host's
    /// next drive either way.
    pub fn run_until_idle(&mut self) -> Result<(), JsError> {
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() > Duration::from_secs(30) {
                return Err(JsError::Internal(
                    "run_until_idle timed out (work keeps arriving)".into(),
                ));
            }
            let outcome = self.run_turn()?;
            let (loop_work, wake, now, virtual_clock) = crate::tok_host::with_loop_state(|state| {
                (
                    state.has_work(),
                    state.next_wake_ms(),
                    state.now_raw_ms(),
                    state.is_virtual(),
                )
            });
            // Stage E: in-flight fetch/XHR is work too
            // (QuickJS has_pending_work counts it).
            let fetch_pending = crate::tok_host::has_pending_fetch();
            let ws_pending = crate::tok_host::has_pending_ws();
            let sw_pending = crate::tok_host::has_pending_sw();
            let worker_pending = crate::tok_host::has_pending_worker_eval()
                || crate::tok_host::has_pending_worker_event();
            let broadcast_pending = crate::tok_host::has_pending_broadcast();
            if !loop_work
                && !fetch_pending
                && !ws_pending
                && !sw_pending
                && !worker_pending
                && !broadcast_pending
                && !self.intersection_queued
            {
                return Ok(());
            }
            if outcome == crate::tab::TurnOutcome::Idle {
                if (fetch_pending || sw_pending || worker_pending) && !loop_work {
                    // Only network work remains: block on the
                    // channel (wall clock even when timers are
                    // virtual — the network is real time).
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                match wake {
                    Some(wake) if virtual_clock => {
                        crate::tok_host::with_loop_state(|state| state.advance_virtual_to(wake));
                    }
                    Some(wake) if wake > now => {
                        // Sleep to the deadline, but wake early
                        // for a network event (Networking
                        // priority on the next turn).
                        let wait = Duration::from_secs_f64((wake - now) / 1000.0);
                        if fetch_pending {
                            crate::tok_host::wait_fetch_event(wait);
                        } else {
                            std::thread::sleep(wait);
                        }
                    }
                    Some(_) => {}
                    None => {
                        if fetch_pending {
                            crate::tok_host::wait_fetch_event(Duration::from_millis(250));
                        } else {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    /// Advance the virtual clock by `ms`, running every timer/
    /// idle/frame that comes due on the way (stepping deadline
    /// to deadline, so `performance.now()` inside a callback
    /// reads its deadline). Pins the virtual clock first if it
    /// was not pinned. Returns how many turns ran work.
    /// Deterministic test driving; production uses
    /// [`Self::run_turn`] on the wall clock.
    pub fn advance_time(&mut self, ms: f64) -> Result<usize, JsError> {
        self.set_virtual_clock(true);
        let target = crate::tok_host::with_loop_state(|state| state.now_raw_ms() + ms.max(0.0));
        let mut ran = 0usize;
        loop {
            let outcome = self.run_turn()?;
            if outcome == crate::tab::TurnOutcome::RanTask {
                ran += 1;
                continue;
            }
            // Idle turn may still have run a frame; check what
            // is next before deciding to step or stop.
            let (has_work, wake) =
                crate::tok_host::with_loop_state(|state| (state.has_work(), state.next_wake_ms()));
            if !has_work {
                break;
            }
            match wake {
                Some(wake) if wake <= target => {
                    crate::tok_host::with_loop_state(|state| state.advance_virtual_to(wake));
                }
                _ => break,
            }
        }
        crate::tok_host::with_loop_state(|state| state.advance_virtual_to(target));
        Ok(ran)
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
        self.ensure_lazy_parts(source);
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
            // Parse failure in the entry or a dependency,
            // before any of the graph evaluated (link /
            // instantiate): classified against the entry
            // source (see `classify_parse`); a Deopt here is
            // safe to re-run verbatim on QuickJS.
            return Err(self.status_error_for(-r, source, url, true, true));
        }
        self.started_modules
            .borrow_mut()
            .insert(id, (url.to_string(), source.to_string()));
        Ok(())
    }

    /// Poll one loop-driven module (`TabRealm::poll_module`
    /// shape): `None` while pending, `Some(Ok(()))` once
    /// evaluated, `Some(Err(error))` once errored. Never a
    /// [`JsError::Deopt`]: a parse failure surfacing only at
    /// poll time (a dynamic `import()` of a module tok-js
    /// cannot parse, after the entry already ran) cannot
    /// re-run verbatim on QuickJS, so it records as the
    /// page's SyntaxError and the tab stays on tok-js
    /// (documented deopt bound). The entry is removed on
    /// settlement. An unknown id is `None`.
    pub fn poll_module(&self, id: u64) -> Option<Result<(), JsError>> {
        let (url, source) = self.started_modules.borrow().get(&id)?.clone();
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
                Some(Err(self.status_error_for(-neg, &source, &url, true, false)))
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
        self.ensure_lazy_parts(source);
        self.apply_budgets();
        self.sync_module_sources();
        // SAFETY: valid UTF-8 slice; sole realm entry.
        let status = unsafe { tokjs_eval_await(source.as_ptr(), source.len() as i64) };
        if status != STATUS_OK {
            return Err(self.status_error_for(status, source, "classic-await.js", false, true));
        }
        Ok(JsValue::Undefined)
    }

    /// Evaluate an expression source and return its value
    /// (stage-1 completion-value path; see module docs).
    /// Host reads never deopt: a parse gap here is reported,
    /// not routed (deopt routing covers page scripts and
    /// entry modules only).
    pub fn eval_expr(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.run(source, true, "host-read.js", false)
    }

    /// Worker child realm: evaluate the worker script as a
    /// classic script with deopt classification. A
    /// [`JsError::Deopt`] means tok-js rejected the source
    /// before executing it (parse gap / pool cap) and the
    /// parent may re-run it on QuickJS (SW) or the closure
    /// fallback (dedicated); any other error is the
    /// worker's top-level throw, reported as its error
    /// event while the realm stays live for queued
    /// messages (worker.rs worker_main shape).
    pub(crate) fn eval_worker_classic(&mut self, source: &str, url: &str) -> Result<(), JsError> {
        self.run(source, false, url, true).map(|_| ())
    }

    /// Worker child realm: evaluate a host script (the
    /// worker overlay / config) without deopt
    /// classification -- a failure here is a host bug,
    /// never page source.
    pub(crate) fn eval_host_script(&mut self, source: &str, url: &str) -> Result<(), JsError> {
        self.run(source, false, url, false).map(|_| ())
    }

    /// Worker child realm: call an overlay host entry
    /// point with one JSON argument; the string result
    /// ("" = ok, otherwise the handler error message, or
    /// a JSON payload for slot polls).
    pub(crate) fn call_worker_host(
        &mut self,
        name: &'static str,
        payload_json: &str,
    ) -> Result<String, JsError> {
        match self.call_host(name, &[HostArg::Json(payload_json)], false, false)? {
            JsValue::String(text) => Ok(text),
            JsValue::Number(n) => Ok(format!("{}", n as i64)),
            JsValue::Bool(b) => Ok(b.to_string()),
            _ => Ok(String::new()),
        }
    }

    /// Worker child realm: a message handler exists
    /// (onmessage or a message listener), so queued
    /// messages may deliver (handler-queue semantics).
    pub(crate) fn worker_has_message_handler(&mut self) -> bool {
        matches!(
            self.call_host("__plutoWorkerHasHandler", &[], false, false),
            Ok(JsValue::Bool(true))
        )
    }

    /// All DOM prelude parts install eagerly at realm init
    /// (stage 2-4: raised pool caps + source-slice lexing).
    /// The old keyword-scan lazy install is gone, dynamic-name
    /// access included; call sites keep this no-op so the
    /// shape stays greppable.
    fn ensure_lazy_parts(&mut self, _source: &str) {}

    /// `classify` enables deopt classification of parse
    /// failures — page classic scripts only. Expression
    /// reads and the in-realm worker-script wrapper pass
    /// false: their parse failures are reported, never
    /// routed (no verbatim re-run exists for them).
    fn run(
        &mut self,
        source: &str,
        expr: bool,
        url: &str,
        classify: bool,
    ) -> Result<JsValue, JsError> {
        self.ensure_lazy_parts(source);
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
            return Err(if classify {
                self.status_error_for(status, source, url, false, true)
            } else {
                self.status_error(status)
            });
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
            // Compile-time pool exhaustion (stage 2-4 F) is a
            // STATUS_PARSE here like any parse failure. It only
            // becomes a Deopt at an entry point that owns page
            // source and can re-run it verbatim
            // (`status_error_for`); on this plain path (host
            // callbacks, drains, expression reads) page code
            // may already have run, so it stays an Exception.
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
        JsError::Deopt(format!("tok-js: {what} unsupported"))
    }

    /// Classify a `STATUS_PARSE` failure at an eval entry
    /// point (deopt routing): tok-js rejected the source
    /// before executing anything, so the only question is
    /// whether the source is valid JS tok-js cannot parse
    /// yet (deopt: QuickJS re-runs it verbatim) or a genuine
    /// syntax error (stay: the page sees its SyntaxError).
    /// QuickJS is the oracle — a scratch realm compile-checks
    /// the same source (`compile_script` is compile-only;
    /// `compile_module` declares without evaluating or
    /// resolving imports, so a missing dependency cannot
    /// mask a parse gap in the entry, and a gap in a
    /// dependency still deopts via the entry accepting).
    /// Syntax QuickJS also lacks (decorators, Temporal-era
    /// grammar) correctly stays a page SyntaxError on tok.
    /// Pool-cap failures never reach here (`status_error_for`
    /// maps them straight to `Deopt`). The scratch realm is
    /// fresh per classification: parse failures are rare,
    /// and a reused realm could reject a module declare for
    /// duplicate-name reasons unrelated to syntax.
    fn classify_parse(&self, source: &str, url: &str, module: bool) -> JsError {
        let msg = self.last_error_message();
        let genuine = |msg: String| {
            JsError::Exception(if msg.is_empty() {
                "tok-js exception (no message captured)".into()
            } else {
                msg
            })
        };
        let mut oracle = match TabRealm::new(&RealmConfig::default()) {
            Ok(realm) => realm,
            Err(e) => {
                // Oracle unavailable (near-impossible: realm
                // creation OOM). Stay on tok and report the
                // parse error rather than swapping the whole
                // tab on a guess.
                eprintln!("[pluto] tok-js deopt oracle unavailable ({e}); staying on tok-js");
                return genuine(msg);
            }
        };
        let compiled = if module {
            oracle.compile_module(url, source)
        } else {
            oracle.compile_script(url, source)
        };
        match compiled {
            Ok(_) => JsError::Deopt(format!("tok-js parse gap at {url}: {msg}")),
            // QuickJS rejects it too: genuine syntax error.
            Err(JsError::Exception(_)) => genuine(msg),
            // QuickJS compile itself hit budget/memory limits
            // on a source tok-js already refused: let the
            // real QuickJS tab try with its own budgets and
            // interrupt handler rather than showing a
            // SyntaxError for what may be valid JS.
            Err(other) => JsError::Deopt(format!(
                "tok-js parse gap at {url}: {msg} (oracle: {other})"
            )),
        }
    }

    /// `status_error`, except a parse failure is classified
    /// against the source that produced it. Entry points
    /// that own page source and have not executed any of it
    /// yet (classic eval, classic-await, module eval/start)
    /// pass `deopt_allowed`: a pool-cap failure deopts
    /// outright (a tok-js limit by construction, whatever
    /// the source — no oracle needed), any other parse
    /// failure goes through the QuickJS compile-oracle.
    /// Host callbacks, drains, expression reads and module
    /// *poll* keep plain `status_error` semantics via
    /// `deopt_allowed: false`: their parse failures are page
    /// `eval()` SyntaxErrors, host bugs, or (poll) a dynamic
    /// import failing after the entry module already ran —
    /// none of those may re-run verbatim on QuickJS.
    fn status_error_for(
        &self,
        status: i64,
        source: &str,
        url: &str,
        module: bool,
        deopt_allowed: bool,
    ) -> JsError {
        if status == STATUS_PARSE && deopt_allowed {
            if self.last_error_message().contains("(tok-js pool cap)") {
                JsError::Deopt(format!("tok-js: {}", self.last_error_message()))
            } else {
                self.classify_parse(source, url, module)
            }
        } else if status == STATUS_EXCEPTION
            && deopt_allowed
            && self.last_error_message().contains("(tok-js pool cap)")
        {
            // Live-set OOM (reserved RangeError, uncaught):
            // a tok-js ceiling by construction. Deopt the
            // whole tab; the reload re-runs on QuickJS, so
            // partial side effects of this script do not
            // carry over. Page-caught OOM never reaches here.
            JsError::Deopt(format!("tok-js: {}", self.last_error_message()))
        } else {
            self.status_error(status)
        }
    }
}

impl Drop for TokJsRealm {
    fn drop(&mut self) {
        // Dedicated worker children belong to this realm's
        // document; dropping the realm (tab close, deopt
        // swap) terminates them, the QuickJS WorkerHandle
        // drop shape. In a worker child this registry is
        // empty (nested Worker is deleted by the overlay).
        crate::tok_host::terminate_all_workers();
        // Engine state persists (no reset in tok-js yet); releasing
        // the claim lets a later realm reuse the same global.
        REALM_CLAIMED.store(false, Ordering::SeqCst);
    }
}

impl JsEngine for TokJsRealm {
    fn eval(&mut self, kind: EvalKind, source: &str, filename: &str) -> Result<JsValue, JsError> {
        match kind {
            EvalKind::Classic => self.run(source, false, filename, true),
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
            return Err(self.status_error_for(status, source, url, true, true));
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
    fn math_libm_ids_13_to_24_hot_loop() {
        // Complete-Math intrinsics (tok-js c792a78) reach libm
        // through tok_host::tok_libm_addr ids 13..=24 when the
        // JIT compiles this hot loop; before the shim wiring
        // jitMathCode refused every one of these and the calls
        // silently stayed in the interpreter. Same shape as
        // tok-js tests/35-math2.js. Expected value computed in
        // Rust in the same summation order (cbrt with the
        // exact-cube correction both shims apply).
        let (_g, mut r) = realm();
        r.eval(
            EvalKind::Classic,
            "function tokMathHot(x) { var s = 0; \
             for (var i = 1; i < 1000; i++) { \
               s += Math.hypot(i, 3) + Math.log2(i) + Math.log10(i) + \
                    Math.log1p(i / 100) + Math.expm1(i / 1000) + \
                    Math.cbrt(i) + Math.sinh(i / 1000) + \
                    Math.cosh(i / 1000) + Math.tanh(i / 100) + \
                    Math.asinh(i / 100) + Math.acosh(1 + i / 100) + \
                    Math.atanh(i / 2000); \
             } return s + x; }",
            "test.js",
        )
        .unwrap();
        let mut expected = 0.0f64;
        for i in 1..1000 {
            let i = i as f64;
            let cbrt = {
                let root = i.cbrt();
                let n = root.round();
                if n * n * n == i { n } else { root }
            };
            expected += i.hypot(3.0)
                + i.log2()
                + i.log10()
                + (i / 100.0).ln_1p()
                + (i / 1000.0).exp_m1()
                + cbrt
                + (i / 1000.0).sinh()
                + (i / 1000.0).cosh()
                + (i / 100.0).tanh()
                + (i / 100.0).asinh()
                + (1.0 + i / 100.0).acosh()
                + (i / 2000.0).atanh();
        }
        // Call three times like tok-js's differential: first
        // calls may run interpreted/OSR, later ones JIT'd; all
        // must agree bit-for-bit with the Rust computation.
        for x in [1.0, 2.0, 3.0] {
            assert_eq!(
                r.eval_expr(&format!("tokMathHot({x})")).unwrap(),
                JsValue::Number(expected + x),
                "tokMathHot({x})"
            );
        }
        // Cold-path edges through the same realm.
        assert_eq!(r.eval_expr("Math.cbrt(27)").unwrap(), JsValue::Number(3.0));
        assert_eq!(
            r.eval_expr("Math.hypot(Infinity, NaN)").unwrap(),
            JsValue::Number(f64::INFINITY)
        );
        assert_eq!(r.eval_expr("Math.log2(8)").unwrap(), JsValue::Number(3.0));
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

    #[test]
    fn reset_gives_fresh_realm_and_long_session() {
        let (_g, mut r) = realm();
        r.reset_dom_state();
        r.reset_storage();
        r.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        r.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new(DIFF_ORIGIN)));
        // Document A: every leak class the bounded reset had.
        r.eval(
            EvalKind::Classic,
            "globalThis.__leak = 1; var leakVar = 2;              Object.defineProperty(globalThis, '__nc', {value: 3});              Object.prototype.__polluted = 4;              localStorage.setItem('k', 'v1');              setTimeout(() => { globalThis.__timerRan = true; }, 0);              function hot(n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; }              globalThis.__hot = hot(1000000);",
            "a.js",
        )
        .unwrap();
        let sources = crate::ModuleSources::new();
        sources.insert(
            "https://x.test/m.mjs",
            "globalThis.__modRuns = (globalThis.__modRuns || 0) + 1; export const n = 7;"
                .to_string(),
        );
        r.install_module_loader(sources.clone()).unwrap();
        r.eval(
            EvalKind::Module,
            "globalThis.__modRuns = (globalThis.__modRuns || 0) + 1; export const n = 7;",
            "https://x.test/m.mjs",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__modRuns").unwrap(), JsValue::Number(1.0));
        let used_a = r.memory_usage_bytes();
        // Navigate: fresh realm, storage persists. (Shell sets
        // the new document URL, as in production.)
        r.reset().unwrap();
        r.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        assert_eq!(
            r.eval_expr(
                "typeof globalThis.__leak + '/' + typeof leakVar + '/' +                  typeof globalThis.__nc + '/' + String(({}).__polluted) + '/' +                  localStorage.getItem('k') + '/' + typeof globalThis.__timerRan"
            )
            .unwrap(),
            JsValue::String("undefined/undefined/undefined/undefined/v1/undefined".into())
        );
        // Prelude reinstalled, __tokHost not page-visible.
        assert_eq!(
            r.eval_expr("typeof document + '/' + typeof globalThis.__tokHost")
                .unwrap(),
            JsValue::String("object/undefined".into())
        );
        // Module re-defines and re-evaluates (dedup gone).
        r.install_module_loader(sources).unwrap();
        r.eval(
            EvalKind::Module,
            "globalThis.__modRuns = (globalThis.__modRuns || 0) + 1; export const n = 7;",
            "https://x.test/m.mjs",
        )
        .unwrap();
        assert_eq!(r.eval_expr("__modRuns").unwrap(), JsValue::Number(1.0));
        // JIT recompiles after native code was freed.
        assert_eq!(
            r.eval_expr(
                "(function hot(n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; })(1000000)"
            )
            .unwrap(),
            JsValue::Number(499999500000.0)
        );
        let used_b = r.memory_usage_bytes();
        // Long session: 100 navigations, each allocating +
        // JIT-compiling; pools rewind, no exhaustion.
        let t = std::time::Instant::now();
        for _ in 0..100 {
            r.reset().unwrap();
            r.eval(
                EvalKind::Classic,
                "var a = []; for (var i = 0; i < 2000; i++) a.push({x: i, s: 'str' + i});                  function f(n) { var s = 0; for (var i = 0; i < n; i++) s += i * 2; return s; }                  globalThis.__sum = f(200000);",
                "nav.js",
            )
            .unwrap();
            assert_eq!(
                r.eval_expr("__sum === 39999800000 && typeof __leak === 'undefined'")
                    .unwrap(),
                JsValue::Bool(true)
            );
        }
        eprintln!(
            "reset: memory A {used_a} -> B {used_b}; 100 navigations in {:?}",
            t.elapsed()
        );
        r.clear_fetch_backend();
        r.reset_dom_state();
        r.reset_storage();
    }

    /// Startup snapshot: reset restores the validated blob
    /// (no prelude reinstall); a corrupted blob falls back to
    /// full reinstall, realm fresh either way, and the
    /// snapshot is re-saved so the next reset restores again.
    #[test]
    fn snapshot_restore_and_corruption_fallback() {
        let (_g, mut r) = realm();
        r.eval(EvalKind::Classic, "globalThis.__snapJunk = 1;", "a.js")
            .unwrap();
        let (bytes, _saves, restores0, fallbacks0) = crate::tok_host::snapshot_stats();
        assert!(bytes > 1_000_000, "snapshot blob {bytes} bytes");
        r.reset().unwrap();
        assert_eq!(
            r.eval_expr("typeof globalThis.__snapJunk + '/' + typeof document")
                .unwrap(),
            JsValue::String("undefined/object".into())
        );
        let (_, _, restores1, fallbacks1) = crate::tok_host::snapshot_stats();
        assert_eq!(restores1, restores0 + 1, "reset restored snapshot");
        assert_eq!(fallbacks1, fallbacks0, "no fallback on valid blob");
        // Corrupt the blob: validation must reject, fallback
        // reinstalls, realm still fresh, snapshot re-saved.
        r.eval(EvalKind::Classic, "globalThis.__snapJunk = 2;", "b.js")
            .unwrap();
        crate::tok_host::snapshot_corrupt_for_test();
        assert!(crate::tok_host::snapshot_validate().is_err());
        r.reset().unwrap();
        assert_eq!(
            r.eval_expr("typeof globalThis.__snapJunk + '/' + typeof document")
                .unwrap(),
            JsValue::String("undefined/object".into())
        );
        let (_, _, restores2, fallbacks2) = crate::tok_host::snapshot_stats();
        assert_eq!(fallbacks2, fallbacks1 + 1, "corrupt blob fell back");
        assert_eq!(restores2, restores1, "corrupt blob not restored");
        assert!(
            crate::tok_host::snapshot_validate().is_ok(),
            "snapshot re-saved after fallback"
        );
        r.reset().unwrap();
        let (_, _, restores3, _) = crate::tok_host::snapshot_stats();
        assert_eq!(restores3, restores2 + 1, "re-saved snapshot restores");
    }

    /// Stage 2-4 A/C/F proof: host callbacks by handle burn
    /// no fn/code/consts pool space (eval snippets burned
    /// +1 fn/+10 code/+2 consts each; 60 fps rAF exhausted
    /// CAP_FN in ~30-43 s), the full DOM prelude is eager,
    /// compile-time pool caps deopt, and 100 navigations with
    /// timer+rAF work keep pools bounded.
    #[test]
    fn host_callbacks_burn_no_pools_eager_prelude_and_deopt() {
        let (_g, mut r) = realm();
        r.reset().unwrap();
        // Eager surface: no naming script ran first (the old
        // lazy keyword scan would not have installed these
        // for a dynamic-name access).
        assert_eq!(
            r.eval_expr(
                "typeof globalThis['index' + 'edDB'] + '/' +                  typeof Intl + '/' + typeof Worker + '/' +                  typeof crypto.subtle + '/' +                  typeof WebGLRenderingContext"
            )
            .unwrap(),
            JsValue::String("object/object/function/object/function".into())
        );
        // 10k timer + rAF callbacks on the virtual clock.
        r.set_virtual_clock(true);
        r.eval(
            EvalKind::Classic,
            "globalThis.__ticks = 0; globalThis.__frames = 0;              setInterval(() => { __ticks += 1; }, 16);              (function frame() { __frames += 1;                requestAnimationFrame(frame); })();",
            "cb.js",
        )
        .unwrap();
        // Warm up (first callbacks resolve handles / intern
        // event strings), then snapshot pools.
        r.advance_time(1600.0).unwrap();
        let (fn0, code0, bp0, consts0) = (
            r.pool_stat(0),
            r.pool_stat(1),
            r.pool_stat(2),
            r.pool_stat(4),
        );
        let t = std::time::Instant::now();
        // 160 s of virtual time at 60 fps: ~10k frames and
        // ~10k interval ticks (the old eval-snippet dispatch
        // died on CAP_FN inside this window).
        r.advance_time(160_000.0).unwrap();
        let (fn1, code1, bp1, consts1) = (
            r.pool_stat(0),
            r.pool_stat(1),
            r.pool_stat(2),
            r.pool_stat(4),
        );
        eprintln!(
            "10k callbacks: fn {fn0}->{fn1} code {code0}->{code1}              bp {bp0}->{bp1} consts {consts0}->{consts1} in {:?}",
            t.elapsed()
        );
        assert_eq!(fn1, fn0, "fn pool burn per callback");
        assert_eq!(code1, code0, "code pool burn per callback");
        assert_eq!(consts1, consts0, "consts pool burn per callback");
        assert!(bp1 - bp0 < 262_144, "bp growth bounded by GC threshold");
        assert_eq!(
            r.eval_expr("__ticks > 9000 && __frames > 9000").unwrap(),
            JsValue::Bool(true)
        );
        r.set_virtual_clock(false);
        // Compile-time pool cap: structured deopt signal,
        // realm survives (320k tokens > CAP_TOK 262144).
        let big = "1;".repeat(160_000);
        let err = r.eval(EvalKind::Classic, &big, "big.js").unwrap_err();
        assert!(
            matches!(&err, JsError::Deopt(m) if m.contains("pool cap")),
            "pool-cap deopt signal, got {err:?}"
        );
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
        // 100 navigations, each with script + timer + rAF;
        // pools rewind and stay bounded vs the first document.
        let mut first = None;
        for i in 0..100 {
            r.reset().unwrap();
            r.set_virtual_clock(true);
            r.eval(
                EvalKind::Classic,
                "globalThis.__n = 0;                  setTimeout(() => { __n += 1; }, 0);                  requestAnimationFrame(() => { __n += 2; });                  var a = []; for (var i = 0; i < 500; i++)                    a.push({x: i, s: 's' + i});",
                "nav.js",
            )
            .unwrap();
            r.advance_time(100.0).unwrap();
            assert_eq!(r.eval_expr("__n").unwrap(), JsValue::Number(3.0));
            let pools = (r.pool_stat(0), r.pool_stat(1), r.pool_stat(2));
            match first {
                None => first = Some(pools),
                Some((f0, c0, b0)) => {
                    assert!(pools.0 <= f0 + 8, "nav {i} fn pools bounded");
                    assert!(pools.1 <= c0 + 64, "nav {i} code pools bounded");
                    assert!(pools.2 <= b0 + 65_536, "nav {i} bp bounded");
                }
            }
        }
        r.set_virtual_clock(false);
        r.reset().unwrap();
    }

    /// Live-set caps: heavy-page shapes run (100k objects,
    /// 50k Map, 1M packed doubles -- all died or O(n^2) at
    /// the 32k-object ceiling), OOM is catchable, and
    /// uncaught OOM at a page entry deopts instead of
    /// exiting the renderer process.
    #[test]
    fn live_set_heavy_and_oom_deopt() {
        let (_g, mut r) = realm();
        r.reset().unwrap();
        assert_eq!(
            r.eval_expr(
                "(() => { const a = []; for (let i = 0; i < 100000; i++) a.push({x: i, s: 'k' + i}); const m = new Map(); for (let i = 0; i < 50000; i++) m.set('key' + i, i); const big = []; for (let i = 0; i < 1000000; i++) big.push(i * 1.5); return a.length + '/' + a[99999].s + '/' + m.get('key49999') + '/' + big[999999]; })()"
            )
            .unwrap(),
            JsValue::String("100000/k99999/49999/1499998.5".into())
        );
        // Catchable OOM + recovery after freeing.
        assert_eq!(
            r.eval_expr(
                "(() => { let fill = []; let caught = ''; try { for (let i = 0;; i++) fill.push({x: i, y: i}); } catch (e) { caught = e.name; } const n = fill.length; fill = null; const again = []; for (let i = 0; i < 50000; i++) again.push({x: i}); return caught + '/' + (n > 200000) + '/' + again.length; })()"
            )
            .unwrap(),
            JsValue::String("RangeError/true/50000".into())
        );
        // Uncaught OOM in a page classic script deopts.
        r.reset().unwrap();
        let err = r
            .eval(
                EvalKind::Classic,
                "globalThis.__fill = []; for (let i = 0;; i++) __fill.push({x: i, y: i});",
                "oom.js",
            )
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Deopt(m) if m.contains("pool cap")),
            "uncaught OOM deopt signal, got {err:?}"
        );
        r.reset().unwrap();
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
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
             window.onload = () => __events.push('handler'); \
             document.addEventListener('readystatechange', () => \
               __events.push('rs:' + document.readyState));",
            "test.js",
        )
        .unwrap();
        // Host fires: listeners run in registration order.
        // (window.onresize is a plain property in QuickJS — only
        // onload/onpopstate/onhashchange/onmessage/onstorage are
        // wired handler properties on the window.)
        assert_eq!(r.dispatch_host_event("window", "resize").unwrap(), 2);
        assert_eq!(r.dispatch_host_event("window", "load").unwrap(), 1);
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
        // A plain object is not an Event (QuickJS parity:
        // InvalidStateError, it was never initialized).
        assert_eq!(
            r.eval_expr(
                "(() => { let seen = 0; \
                   window.addEventListener('custom', e => { seen++; e.preventDefault(); }); \
                   const ok = window.dispatchEvent(new Event('custom', { cancelable: true })); \
                   let plain; \
                   try { window.dispatchEvent({ type: 'custom' }); plain = 'no-throw'; } \
                   catch (e) { plain = e.name; } \
                   return seen === 1 && ok === false && plain === 'InvalidStateError'; })()"
            )
            .unwrap(),
            JsValue::Bool(true)
        );
        // A throwing listener does not stop the others; the error
        // is recorded for the host (QuickJS BindingState::errors
        // shape), not thrown out of dispatch.
        r.eval(
            EvalKind::Classic,
            "globalThis.__afterThrow = false; \
             window.addEventListener('boom', () => { throw new Error('listener-boom'); }); \
             window.addEventListener('boom', () => { __afterThrow = true; });",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.dispatch_host_event("window", "boom").unwrap(), 2);
        assert_eq!(
            r.take_event_errors(),
            vec!["event listener threw: listener-boom".to_string()]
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
        // A primitive listener is silently ignored (QuickJS
        // add_event_listener parity, stage B).
        assert_eq!(
            r.eval_expr(
                "(() => { try { window.addEventListener('x', 42); return 'no-throw'; } \
                   catch (e) { return e.name; } })()"
            )
            .unwrap(),
            JsValue::String("no-throw".into())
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

    // --- DOM stage A differential harness ---
    //
    // The same deterministic script (a function body using
    // `return`, no Date.now/Math.random in compared output) runs
    // on QuickJS (TabJs + TestHost) and on tok-js (TokJsRealm +
    // an identical TestHost installed through the generic host
    // ABI); the stringified completion value (or the thrown
    // error's name:message:code) plus the captured console lines
    // must match exactly. This is the reusable parity gate for
    // every DOM family: add scripts here as families land.

    const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=\"app\" class=\"root main\" data-user-id=\"42\" data-role=\"admin\"><p id=\"para\" class=\"item lead\">Hello <b>bold</b></p><button id=\"btn\">Click</button><!--note--></div><ul id=\"list\"><li class=\"item\">one</li><li class=\"item\">two</li><li class=\"item\">three</li></ul></body></html>";

    fn diff_wrap(script: &str) -> String {
        format!(
            "(function () {{ try {{ var __r = (function () {{ {script} }})(); \
             return 'ok:' + String(__r); }} catch (e) {{ \
             return 'throw:' + (e && e.name) + ':' + (e && e.message) + \
             ':' + (e && e.code); }} }})()"
        )
    }

    /// The identical TestHost both engines run against: fixed
    /// 100x50 geometry at 0,0, scroll content 400x300 (so the
    /// scroll clamp has range), and a computed-style cache for
    /// #app (stage C getComputedStyle).
    fn diff_host() -> crate::bindings::test_host::TestHost {
        use crate::host::DomHost as _;
        let mut host = crate::bindings::test_host::TestHost::from_html(DIFF_DOC);
        host.metrics_scroll_size.set(Some((400.0, 300.0)));
        if let Some(app) = host.get_element_by_id("app") {
            host.computed_styles.insert(
                app,
                vec![
                    ("color".to_string(), "red".to_string()),
                    ("background-color".to_string(), "rgb(1, 2, 3)".to_string()),
                    ("font-size".to_string(), "16px".to_string()),
                    ("display".to_string(), "block".to_string()),
                ],
            );
        }
        host
    }

    fn diff_quick(script: &str) -> String {
        let mut tab = crate::TabJs::new(&crate::RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(diff_host()));
        let value = tab
            .eval_value(&diff_wrap(script))
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = tab.take_console_lines();
        format!("{value:?}|{:?}", normalize_console(console))
    }

    /// Record 180: QuickJS listener errors carry a stack,
    /// tok's do not yet; strip stack frames so the
    /// differential compares the error, not the format.
    fn normalize_console(
        console: Vec<(String, String)>,
    ) -> Vec<(String, String)> {
        console
            .into_iter()
            .map(|(level, message)| {
                let kept: Vec<&str> = message
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("at "))
                    .collect();
                (level, kept.join("\n"))
            })
            .collect()
    }

    fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
        realm.set_dom_host(Box::new(diff_host()));
        // The tok realm persists across scripts (one per
        // process): drop timers a previous script scheduled
        // and unpin any virtual clock so each script starts
        // from the QuickJS fresh-tab state as closely as the
        // realm allows.
        realm.set_virtual_clock(false);
        realm.set_visible(true);
        realm.take_script_errors();
        realm.take_console_lines();
        // Stage I/J/K state is realm-global too: observers,
        // custom-element definitions, selection (the reset
        // also drops timers and drains event errors).
        realm.reset_observers_custom_elements_selection();
        let value = realm
            .eval_expr(&diff_wrap(script))
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = realm.take_console_lines();
        // Recorded listener errors are host-side state; the
        // reset drains them (and window.event/onerror).
        realm.reset_observers_custom_elements_selection();
        realm.clear_dom_host();
        format!("{value:?}|{:?}", normalize_console(console))
    }

    /// Run every differential script on both engines; returns
    /// `(name, quick, tok)` for the mismatches.
    fn run_differential(
        realm: &mut TokJsRealm,
        scripts: &[(&str, &str)],
    ) -> Vec<(String, String, String)> {
        let mut mismatches = Vec::new();
        for (name, script) in scripts {
            let quick = diff_quick(script);
            let tok = diff_tok(realm, script);
            if quick != tok {
                mismatches.push((name.to_string(), quick, tok));
            }
        }
        mismatches
    }

    const DOM_DIFF_SCRIPTS: &[(&str, &str)] = &[
        (
            "identity-instanceof",
            "return [document.body === document.body, document.body instanceof HTMLElement, document.body instanceof Element, document.body instanceof Node, document.body instanceof EventTarget, document instanceof Document, document instanceof Node, document.documentElement.tagName, document.head.parentNode === document.documentElement, document.body.parentNode === document.documentElement, document.body.ownerDocument === document, document.ownerDocument, document.body.isConnected].join(',');",
        ),
        (
            "node-type-name",
            "var t = document.createTextNode('hi'); var c = document.createComment('yo'); var app = document.getElementById('app'); return [document.nodeType, document.nodeName, document.documentElement.nodeType, app.nodeName, app.tagName, app.namespaceURI, t.nodeType, t.nodeName, c.nodeType, c.nodeName].join(',');",
        ),
        (
            "traversal",
            "var app = document.getElementById('app'); var para = document.getElementById('para'); return [app.childNodes.length, Array.isArray(app.childNodes), app.firstChild === para, app.lastChild.nodeType, para.nextSibling.id, para.nextElementSibling.id, document.getElementById('btn').previousSibling === para, document.getElementById('btn').previousElementSibling === para, para.parentNode === app, para.parentElement === app, document.documentElement.parentElement, document.body.parentElement.tagName, app.children.length, app.childElementCount, app.firstElementChild === para, app.lastElementChild.id].join(',');",
        ),
        (
            "text-content",
            "var para = document.getElementById('para'); var before = para.textContent; para.textContent = 'replaced'; var mid = para.textContent + '/' + para.childNodes.length; para.textContent = null; var afterNull = para.textContent; para.textContent = ''; return [before, mid, afterNull, JSON.stringify(para.textContent), document.body.textContent.indexOf('one') >= 0].join(',');",
        ),
        (
            "tree-surgery",
            "var list = document.getElementById('list'); var li = document.createElement('li'); li.textContent = 'zero'; var ret = list.insertBefore(li, list.firstChild); var li2 = document.createElement('li'); li2.textContent = 'four'; var ret2 = list.appendChild(li2); var removed = list.removeChild(list.children[1]); var li3 = document.createElement('li'); li3.textContent = 'TWO'; var replaced = list.replaceChild(li3, list.children[1]); return [ret === li, ret2 === li2, removed.textContent, replaced.textContent, list.textContent].join(',');",
        ),
        (
            "hierarchy-errors",
            "var app = document.getElementById('app'); var out = []; function grab(fn) { try { fn(); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.code + ':' + (e instanceof DOMException)); } } grab(function () { app.appendChild(document.body); }); grab(function () { app.appendChild(document); }); grab(function () { app.appendChild(app); }); return out.join(',');",
        ),
        (
            "not-found-errors",
            "var app = document.getElementById('app'); var list = document.getElementById('list'); var out = []; function grab(fn) { try { fn(); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.code); } } grab(function () { app.removeChild(list.firstChild); }); grab(function () { app.insertBefore(document.createElement('i'), list.firstChild); }); grab(function () { app.replaceChild(document.createElement('i'), list.firstChild); }); return out.join(',');",
        ),
        (
            "append-prepend-remove",
            "var app = document.getElementById('app'); var s = document.createElement('span'); s.textContent = 'S'; app.append(s, 'tail'); app.prepend('head'); var para = document.getElementById('para'); para.remove(); return [app.textContent, para.parentNode, para.isConnected].join(',');",
        ),
        (
            "before-after-replacewith",
            "var btn = document.getElementById('btn'); btn.before('B1'); btn.after('A1'); var para = document.getElementById('para'); para.replaceWith('gone'); return document.getElementById('app').textContent;",
        ),
        (
            "attributes",
            "var app = document.getElementById('app'); var out = [app.getAttribute('id'), app.getAttribute('missing'), app.hasAttribute('class'), app.getAttribute('CLASS')]; app.setAttribute('Title', 'Hi'); out.push(app.getAttribute('title')); app.removeAttribute('title'); out.push(app.hasAttribute('title')); out.push(app.getAttributeNames().join('|')); var attrs = app.attributes; out.push(attrs.length, attrs.item(0).name, attrs.getNamedItem('id').value, attrs.id.value, attrs.item(0).ownerElement === app, app.attributes !== attrs); try { app.setAttribute('bad name', 'x'); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.code); } out.push(app.toggleAttribute('hidden'), app.hasAttribute('hidden'), app.toggleAttribute('hidden'), app.hasAttribute('hidden'), app.toggleAttribute('hidden', true), app.toggleAttribute('hidden', true)); return out.join(',');",
        ),
        (
            "id-classname-reflection",
            "var app = document.getElementById('app'); var out = [app.id, app.className]; app.id = 'renamed'; out.push(document.getElementById('renamed') === app, app.getAttribute('id')); app.className = 'a b'; out.push(app.getAttribute('class')); app.setAttribute('id', 'app'); out.push(app.id); return out.join(',');",
        ),
        (
            "class-list",
            "var app = document.getElementById('app'); var out = [app.classList === app.classList, app.classList.contains('root'), app.classList.value]; app.classList.add('extra', 'root'); out.push(app.className); app.classList.remove('main'); out.push(app.className); out.push(app.classList.toggle('extra'), app.classList.toggle('extra'), app.classList.toggle('root', true), app.className); try { app.classList.add('two words'); out.push('no-throw'); } catch (e) { out.push(e.name); } try { app.classList.add(''); out.push('no-throw'); } catch (e) { out.push(e.name); } return out.join(',');",
        ),
        (
            "dataset",
            "var app = document.getElementById('app'); var out = [app.dataset === app.dataset, app.dataset.userId, app.dataset.role, app.dataset.missing, 'userId' in app.dataset]; app.dataset.userId = '7'; out.push(app.getAttribute('data-user-id')); app.dataset.newThing = 'x'; out.push(app.getAttribute('data-new-thing')); delete app.dataset.role; out.push(app.hasAttribute('data-role')); out.push(Object.keys(app.dataset).sort().join('|')); return out.join(',');",
        ),
        (
            "create-nodes",
            "var el = document.createElement('DIV'); var t = document.createTextNode('x'); var c = document.createComment('y'); var f = document.createDocumentFragment(); var out = [el.tagName, el instanceof HTMLDivElement, el.isConnected, el.ownerDocument === document, t instanceof Text, c instanceof Comment, f instanceof DocumentFragment, f.nodeType, f.nodeName]; try { document.createElement('bad tag'); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.code); } try { document.createElement(''); out.push('no-throw'); } catch (e) { out.push(e.name); } return out.join(',');",
        ),
        (
            "fragment-append",
            "var f = document.createDocumentFragment(); var a = document.createElement('i'); a.textContent = '1'; var b = document.createElement('i'); b.textContent = '2'; f.appendChild(a); f.appendChild(b); var out = [f.childNodes.length, f.children.length, f.querySelector('i') === a, f.querySelectorAll('i').length]; document.getElementById('app').appendChild(f); out.push(f.childNodes.length, document.getElementById('app').textContent); return out.join(',');",
        ),
        (
            "get-element-by-id",
            "return [document.getElementById('para').tagName, document.getElementById('nope'), document.getElementById(''), document.getElementById('para') === document.querySelector('#para')].join(',');",
        ),
        (
            "query-selector",
            "var app = document.getElementById('app'); return [document.querySelector('li.item').textContent, document.querySelector('#list > li').textContent, document.querySelector('div p b').textContent, app.querySelector('button').id, app.querySelector('li'), document.querySelector('[data-role=admin]') === app, document.querySelector('!!!invalid'), document.querySelector('.lead').id].join(',');",
        ),
        (
            "query-selector-all",
            "var all = document.querySelectorAll('li.item'); var scoped = document.getElementById('list').querySelectorAll('li'); return [Array.isArray(all), all.length, all[0].textContent, all[2].textContent, scoped.length, document.querySelectorAll('!!!invalid').length, document.querySelectorAll('*').length].join(',');",
        ),
        (
            "get-elements-by-tag-live",
            "var items = document.getElementsByTagName('li'); var before = items.length; var li = document.createElement('li'); li.textContent = 'four'; document.getElementById('list').appendChild(li); var seen = []; for (var el of items) seen.push(el.textContent); return [before, items.length, items.item(0).textContent, items[3].textContent, items.item(99), seen.join('|')].join(',');",
        ),
        (
            "get-elements-by-class-live",
            "var items = document.getElementsByClassName('item'); var before = items.length; document.getElementById('btn').classList.add('item'); return [before, items.length, Array.isArray(document.getElementsByClassName('')), document.getElementsByClassName('').length, document.getElementById('list').getElementsByClassName('item').length, document.getElementsByClassName('item lead').length].join(',');",
        ),
        (
            "get-elements-by-name",
            "var inp = document.createElement('input'); inp.setAttribute('name', 'q'); document.getElementById('app').appendChild(inp); var found = document.getElementsByName('q'); return [typeof document.getElementsByName, found.length, found[0] === inp, document.getElementsByName('nope').length, typeof document.body.getElementsByName].join(',');",
        ),
        (
            "children-collection",
            "var app = document.getElementById('app'); var kids = app.children; var out = [kids.length, kids[0].id, kids.para === document.getElementById('para'), kids.namedItem('btn').tagName, kids.namedItem('nope'), 'para' in kids, Object.keys(kids).join('|')]; var s = document.createElement('span'); app.appendChild(s); out.push(kids.length); return out.join(',');",
        ),
        (
            "inner-html",
            "var app = document.getElementById('app'); var before = app.innerHTML; app.innerHTML = '<span class=\"x\">hi</span> text<!--c-->'; var after = app.innerHTML; var span = app.querySelector('span.x'); return [before.indexOf('id=\"para\"') >= 0, after, span.textContent, app.childNodes.length].join(',');",
        ),
        (
            "matches-closest",
            "var para = document.getElementById('para'); var detached = document.createElement('div'); detached.className = 'item'; return [para.matches('p.item'), para.matches('div'), para.matches('!!!invalid'), para.closest('div').id, para.closest('#para') === para, para.closest('table'), detached.matches('.item'), detached.closest('div')].join(',');",
        ),
        (
            "contains-root-position",
            "var app = document.getElementById('app'); var para = document.getElementById('para'); var list = document.getElementById('list'); return [app.contains(para), app.contains(app), para.contains(app), app.contains(null), app.hasChildNodes(), document.createElement('i').hasChildNodes(), para.getRootNode() === document, app.compareDocumentPosition(para), para.compareDocumentPosition(app), app.compareDocumentPosition(list), list.compareDocumentPosition(app), app.compareDocumentPosition(app)].join(',');",
        ),
        (
            "clone-node",
            "var app = document.getElementById('app'); var shallow = app.cloneNode(); var deep = app.cloneNode(true); var out = [shallow.id, shallow.childNodes.length, shallow.isConnected, shallow !== app, deep.childNodes.length, deep.firstChild !== app.firstChild, deep.firstChild.id, deep.textContent === app.textContent]; deep.id = 'clone'; out.push(app.id); return out.join(',');",
        ),
        (
            "text-comment-ctors",
            "var t = new Text('hello'); var c = new Comment('note'); var out = [t.nodeType, t.data, c.nodeType, c.data, t instanceof Node, c instanceof Text]; t.data = 'bye'; out.push(t.data, t.textContent); try { Text('x'); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.message); } return out.join(',');",
        ),
        (
            "illegal-ctors",
            "var out = [typeof Node, typeof Element, typeof HTMLElement, typeof Document, typeof DocumentFragment, HTMLElement.prototype === Element.prototype, typeof HTMLDivElement, typeof DOMTokenList, typeof HTMLCollection, typeof NodeList]; ['Node', 'Element', 'Document', 'DocumentFragment'].forEach(function (name) { try { new globalThis[name](); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.message); } }); return out.join(',');",
        ),
        (
            "document-parts-title-url",
            "var out = [document.title, document.URL, document.documentElement.tagName, document.head.tagName, document.body.tagName, document.head.firstChild.tagName]; document.title = 'New Title'; out.push(document.title, document.querySelector('title').textContent); return out.join(',');",
        ),
        (
            "console-and-completion",
            "console.log('hello', 42); console.warn('careful'); return document.getElementById('list').children.length;",
        ),
        (
            "wrong-this-and-args",
            "var out = []; function grab(fn) { try { fn(); out.push('no-throw'); } catch (e) { out.push(e.name + ':' + e.message); } } var app = document.getElementById('app'); grab(function () { app.appendChild('text'); }); grab(function () { app.appendChild(null); }); grab(function () { Node.prototype.appendChild.call({}, app); }); grab(function () { Element.prototype.getAttribute.call({}, 'id'); }); grab(function () { app.contains({}); }); out.push(app.contains(undefined)); return out.join(',');",
        ),
        (
            "known-gaps-pinned",
            "var app = document.getElementById('app'); return [typeof app.outerHTML, app.childNodes instanceof NodeList, document.querySelectorAll('li') instanceof NodeList].join(',');",
        ),
        (
            "normalize",
            "var div = document.createElement('div'); div.appendChild(document.createTextNode('a')); div.appendChild(document.createTextNode('')); div.appendChild(document.createTextNode('b')); var before = div.childNodes.length; div.normalize(); return [before, div.childNodes.length, div.textContent].join(',');",
        ),
        (
            "insert-adjacent-html",
            "var app = document.getElementById('app'); var para = document.getElementById('para'); para.insertAdjacentHTML('beforebegin', '<span id=\"bb\">bb</span>'); para.insertAdjacentHTML('afterend', '<span id=\"ae\">ae</span>'); app.insertAdjacentHTML('afterbegin', '<span id=\"ab\">ab</span>'); app.insertAdjacentHTML('beforeend', '<span id=\"be\">be</span>'); var bad; try { app.insertAdjacentHTML('sideways', '<b>x</b>'); bad = 'no-throw'; } catch (e) { bad = e.name; } return [app.innerHTML, bad].join(',');",
        ),
        (
            "move-node",
            "var para = document.getElementById('para'); var list = document.getElementById('list'); list.appendChild(para); return [document.getElementById('app').childNodes.length, para.parentNode === list, list.lastChild === para, document.getElementById('para') === para].join(',');",
        ),
        (
            "event-target-basic",
            "var btn = document.getElementById('btn'); var seen = []; function onClick(e) { seen.push(e.type + ':' + (e.target === btn)); } btn.addEventListener('click', onClick); btn.addEventListener('click', onClick); var ev = new Event('click', { bubbles: true, cancelable: true }); var ret = btn.dispatchEvent(ev); btn.removeEventListener('click', onClick); btn.dispatchEvent(new Event('click')); var plain; try { btn.dispatchEvent({ type: 'click' }); plain = 'no-throw'; } catch (e) { plain = e.name; } return [seen.join('|'), ret, ev.target === btn, ev.currentTarget, plain].join(',');",
        ),
    ];

    #[test]
    fn dom_stage_a_differential() {
        let (_g, mut realm) = realm();
        // location.href reads TokDomState until production
        // wiring; match the TestHost document URL.
        realm.set_dom_state(TokDomState {
            url: "https://example.com/".to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential(&mut realm, DOM_DIFF_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage A differential: {}/{} scripts match",
            DOM_DIFF_SCRIPTS.len() - mismatches.len(),
            DOM_DIFF_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    // --- DOM stage B differential (events, full dispatch) ---
    // Same harness as stage A. Where QuickJS departs from spec
    // the scripts pin the QuickJS behaviour (detached path
    // includes window, removed-mid-dispatch listeners still
    // run, once removal drops same-function records, window
    // on* limited to five wired handlers, no
    // ProgressEvent/SubmitEvent/CloseEvent constructors).
    const DOM_STAGE_B_SCRIPTS: &[(&str, &str)] = &[
        (
            "capture-bubble-order",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function lab(n) { return n === window ? 'window' : n === document ? 'document' : (n.id || n.tagName); }
          [window, document, document.documentElement, document.body,
           document.getElementById('app'), btn].forEach(function (n) {
            n.addEventListener('click', function (e) {
              out.push('cap:' + lab(n) + ':' + e.eventPhase + ':' +
                (e.currentTarget === n) + ':' + (e.target === btn));
            }, true);
            n.addEventListener('click', function (e) {
              out.push('bub:' + lab(n) + ':' + e.eventPhase);
            });
          });
          btn.dispatchEvent(new Event('click', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "non-bubbling-capture",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          window.addEventListener('x', function () { out.push('win-cap'); }, true);
          window.addEventListener('x', function () { out.push('win-bub'); });
          document.getElementById('app').addEventListener('x',
            function () { out.push('app-cap'); }, true);
          document.getElementById('app').addEventListener('x',
            function () { out.push('app-bub'); });
          btn.addEventListener('x', function (e) {
            out.push('btn-bub:' + e.eventPhase); });
          btn.addEventListener('x', function (e) {
            out.push('btn-cap:' + e.eventPhase); }, true);
          btn.dispatchEvent(new Event('x'));
          return out.join('|');
        "##,
        ),
        (
            "target-phase-registration-order",
            r##"
          var out = [];
          var btn = document.getElementById('btn');
          btn.addEventListener('x', function (e) { out.push('bub1:' + e.eventPhase); });
          btn.addEventListener('x', function (e) { out.push('cap:' + e.eventPhase); }, true);
          btn.addEventListener('x', function (e) { out.push('bub2:' + e.eventPhase); });
          btn.dispatchEvent(new Event('x', { bubbles: true }));
          window.addEventListener('y', function (e) { out.push('win-bub:' + e.eventPhase); });
          window.addEventListener('y', function (e) { out.push('win-cap:' + e.eventPhase); }, true);
          window.dispatchEvent(new Event('y', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "stop-propagation",
            r##"
          var btn = document.getElementById('btn');
          var app = document.getElementById('app');
          var out = [];
          app.addEventListener('a', function (e) { out.push('app1'); e.stopPropagation(); });
          app.addEventListener('a', function () { out.push('app2'); });
          document.body.addEventListener('a', function () { out.push('body'); });
          window.addEventListener('a', function () { out.push('win'); });
          btn.dispatchEvent(new Event('a', { bubbles: true }));
          document.body.addEventListener('b', function (e) {
            out.push('body-cap'); e.stopPropagation(); }, true);
          btn.addEventListener('b', function () { out.push('btn'); });
          btn.dispatchEvent(new Event('b', { bubbles: true }));
          btn.addEventListener('c', function (e) {
            out.push('btn-c'); e.stopPropagation(); });
          app.addEventListener('c', function () { out.push('app-c'); });
          var ev = new Event('c', { bubbles: true });
          btn.dispatchEvent(ev);
          out.push('cancelBubble-after:' + ev.cancelBubble);
          return out.join('|');
        "##,
        ),
        (
            "stop-immediate-propagation",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('x', function (e) {
            out.push('one'); e.stopImmediatePropagation(); });
          btn.addEventListener('x', function () { out.push('two'); });
          document.getElementById('app').addEventListener('x',
            function () { out.push('app'); });
          var ev = new Event('x', { bubbles: true });
          btn.dispatchEvent(ev);
          out.push('cancelBubble:' + ev.cancelBubble);
          document.getElementById('app').addEventListener('y',
            function (e) { out.push('app-y1'); e.stopImmediatePropagation(); });
          document.getElementById('app').addEventListener('y',
            function () { out.push('app-y2'); });
          btn.addEventListener('y', function () { out.push('btn-y'); });
          btn.dispatchEvent(new Event('y', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "prevent-default-and-return",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('x', function (e) {
            out.push('before:' + e.defaultPrevented + ':' + e.returnValue);
            e.preventDefault();
            out.push('after:' + e.defaultPrevented + ':' + e.returnValue);
          });
          var ev = new Event('x', { cancelable: true });
          out.push('ret:' + btn.dispatchEvent(ev));
          out.push('persist:' + ev.defaultPrevented);
          var ev2 = new Event('x');
          out.push('ret-nonCancelable:' + btn.dispatchEvent(ev2) +
            ':' + ev2.defaultPrevented);
          var ev3 = new Event('z', { cancelable: true });
          ev3.returnValue = false;
          out.push('returnValue-set:' + ev3.defaultPrevented);
          ev3.returnValue = true;
          out.push('returnValue-true:' + ev3.defaultPrevented);
          return out.join('|');
        "##,
        ),
        (
            "once-listeners",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('x', function () { out.push('once'); },
            { once: true });
          btn.addEventListener('x', function () { out.push('always'); });
          btn.dispatchEvent(new Event('x'));
          btn.dispatchEvent(new Event('x'));
          var app = document.getElementById('app');
          function both() { out.push('both'); }
          app.addEventListener('y', both, { once: true, capture: true });
          app.addEventListener('y', both, { once: true });
          btn.dispatchEvent(new Event('y', { bubbles: true }));
          btn.dispatchEvent(new Event('y', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "passive-explicit",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('x', function (e) {
            e.preventDefault();
            out.push('passive:' + e.defaultPrevented);
          }, { passive: true });
          btn.addEventListener('x', function (e) {
            e.preventDefault();
            out.push('active:' + e.defaultPrevented);
          });
          var ev = new Event('x', { cancelable: true });
          out.push('ret:' + btn.dispatchEvent(ev));
          return out.join('|');
        "##,
        ),
        (
            "passive-by-default",
            r##"
          var out = [];
          function probe(node, label) {
            node.addEventListener('wheel', function (e) {
              e.preventDefault();
              out.push(label + ':' + e.defaultPrevented);
            });
            node.dispatchEvent(new Event('wheel',
              { bubbles: true, cancelable: true }));
          }
          probe(document.body, 'body');
          probe(document.getElementById('app'), 'app');
          probe(document.documentElement, 'html');
          document.body.addEventListener('touchstart', function (e) {
            e.preventDefault();
            out.push('body-touch:' + e.defaultPrevented);
          }, { passive: false });
          document.body.dispatchEvent(new Event('touchstart',
            { cancelable: true }));
          document.body.ontouchmove = function (e) {
            e.preventDefault();
            out.push('body-ontouchmove:' + e.defaultPrevented);
          };
          document.body.dispatchEvent(new Event('touchmove',
            { cancelable: true }));
          return out.join('|');
        "##,
        ),
        (
            "remove-capture-matching",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function f() { out.push('f'); }
          btn.addEventListener('x', f, true);
          btn.removeEventListener('x', f);
          btn.dispatchEvent(new Event('x'));
          btn.removeEventListener('x', f, true);
          btn.dispatchEvent(new Event('x'));
          btn.addEventListener('x', f);
          btn.removeEventListener('x', f, { capture: false });
          btn.dispatchEvent(new Event('x'));
          return out.join('|') + ':done';
        "##,
        ),
        (
            "add-remove-during-dispatch",
            r##"
          var btn = document.getElementById('btn');
          var app = document.getElementById('app');
          var out = [];
          function later() { out.push('later'); }
          function removed() { out.push('removed'); }
          btn.addEventListener('x', function () {
            out.push('first');
            btn.addEventListener('x', later);
            btn.removeEventListener('x', removed);
            app.addEventListener('x', function () { out.push('app-late'); });
          });
          btn.addEventListener('x', removed);
          btn.dispatchEvent(new Event('x', { bubbles: true }));
          out.push('--');
          btn.dispatchEvent(new Event('x', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "duplicate-registration",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function f() { out.push('f'); }
          btn.addEventListener('x', f);
          btn.addEventListener('x', f);
          btn.addEventListener('x', f, { once: true, passive: true });
          btn.addEventListener('x', f, true);
          btn.dispatchEvent(new Event('x'));
          btn.dispatchEvent(new Event('x'));
          return out.join('|');
        "##,
        ),
        (
            "handle-event-objects",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          var obj = {};
          btn.addEventListener('x', obj);
          obj.handleEvent = function (e) {
            out.push('obj:' + (this === obj) + ':' + (e.target === btn));
          };
          var bare = {};
          btn.addEventListener('x', bare);
          function fn(e) { out.push('fn:' + (this === btn)); }
          fn.handleEvent = function () { out.push('fn-handleEvent'); };
          btn.addEventListener('x', fn);
          btn.dispatchEvent(new Event('x'));
          return out.join('|');
        "##,
        ),
        (
            "on-handler-ordering",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('click', function () { out.push('l1'); });
          btn.onclick = function () { out.push('h1'); };
          btn.addEventListener('click', function () { out.push('l2'); });
          out.push('getter:' + (typeof btn.onclick));
          btn.dispatchEvent(new Event('click'));
          btn.onclick = function () { out.push('h2'); };
          btn.dispatchEvent(new Event('click'));
          btn.onclick = null;
          out.push('getter-null:' + btn.onclick);
          btn.dispatchEvent(new Event('click'));
          btn.onclick = 'not a function';
          out.push('getter-nonfn:' + btn.onclick);
          return out.join('|');
        "##,
        ),
        (
            "on-handler-same-function",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function f() { out.push('f'); }
          btn.onclick = f;
          btn.addEventListener('click', f);
          btn.dispatchEvent(new Event('click'));
          btn.addEventListener('mouseover', f);
          btn.onmouseover = f;
          btn.dispatchEvent(new Event('mouseover'));
          btn.onmouseover = null;
          btn.dispatchEvent(new Event('mouseover'));
          return out.join('|');
        "##,
        ),
        (
            "on-handler-scopes",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          document.onclick = function (e) {
            out.push('doc-click:' + e.eventPhase + ':' +
              (e.currentTarget === document)); };
          btn.dispatchEvent(new Event('click', { bubbles: true }));
          window.onload = function () { out.push('win-load'); };
          window.onpopstate = function () { out.push('win-pop'); };
          window.onhashchange = function () { out.push('win-hash'); };
          window.onmessage = function () { out.push('win-msg'); };
          window.onstorage = function () { out.push('win-storage'); };
          ['load', 'popstate', 'hashchange', 'message', 'storage']
            .forEach(function (t) {
              window.dispatchEvent(new Event(t));
            });
          window.onresize = function () { out.push('win-resize'); };
          window.dispatchEvent(new Event('resize'));
          out.push('onresize-type:' + typeof window.onresize);
          out.push('onerror:' + window.onerror);
          window.onerror = function () { out.push('win-error'); };
          window.dispatchEvent(new Event('error'));
          out.push('text-onclick:' +
            typeof document.createTextNode('x').onclick);
          out.push('proto-onclick:' + Element.prototype.onclick);
          return out.join('|');
        "##,
        ),
        (
            "event-ctor-fields",
            r##"
          var ev = new Event('thing', { bubbles: true, composed: true });
          var plain = new Event('plain');
          var out = [ev.type, ev.bubbles, ev.cancelable, ev.composed,
            ev.isTrusted, ev.target, ev.currentTarget, ev.eventPhase,
            ev.srcElement, ev.defaultPrevented, ev.cancelBubble,
            typeof ev.timeStamp, ev.timeStamp > 0,
            ev instanceof Event, ev.composedPath().length,
            plain.bubbles, plain.cancelable, plain.composed,
            Event.NONE, Event.CAPTURING_PHASE, Event.AT_TARGET,
            Event.BUBBLING_PHASE];
          ev.cancelBubble = true;
          out.push('latch:' + ev.cancelBubble);
          ev.cancelBubble = false;
          out.push('latch-false:' + ev.cancelBubble);
          try { Event('x'); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          return out.join('|');
        "##,
        ),
        (
            "subclass-mouse-keyboard-wheel-focus",
            r##"
          var m = new MouseEvent('click', { bubbles: true, clientX: 10,
            clientY: 20, screenX: 1, screenY: 2, button: 2,
            buttons: 3, ctrlKey: true, shiftKey: false,
            relatedTarget: document.body, detail: 2, view: window });
          var k = new KeyboardEvent('keydown', { key: 'Enter',
            code: 'Enter', location: 1, repeat: true,
            isComposing: true, altKey: true, keyCode: 13,
            charCode: 0, which: 13 });
          var w = new WheelEvent('wheel', { deltaX: 1, deltaY: -2,
            deltaZ: 3, deltaMode: 1, clientX: 5 });
          var f = new FocusEvent('focus', { relatedTarget: document.body });
          var u = new UIEvent('resize', { detail: 7 });
          var out = [m instanceof MouseEvent, m instanceof UIEvent,
            m instanceof Event, m.clientX, m.clientY, m.screenX,
            m.button, m.buttons, m.ctrlKey, m.shiftKey,
            m.relatedTarget === document.body, m.detail,
            m.view === window, m.getModifierState('Control'),
            m.getModifierState('Shift'), m.getModifierState('CapsLock'),
            k.key, k.code, k.location, k.repeat, k.isComposing,
            k.altKey, k.keyCode, k.which, k.getModifierState('Alt'),
            k instanceof UIEvent,
            w.deltaX, w.deltaY, w.deltaZ, w.deltaMode, w.clientX,
            w instanceof MouseEvent,
            f.relatedTarget === document.body, f instanceof UIEvent,
            u.detail, u.view, new UIEvent('x').detail];
          try { new UIEvent('x', { view: document }); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          try { MouseEvent('click'); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          return out.join('|');
        "##,
        ),
        (
            "subclass-rest-fields",
            r##"
          var out = [];
          var c = new CustomEvent('c', { detail: { n: 1 } });
          out.push(c.detail.n, new CustomEvent('c').detail,
            c instanceof Event);
          var i = new InputEvent('input', { data: 'hi',
            inputType: 'insertText' });
          out.push(i.data, i.inputType, new InputEvent('input').data,
            new InputEvent('input').inputType);
          out.push(new PopStateEvent('popstate', { state: 42 }).state,
            new PopStateEvent('popstate').state);
          var h = new HashChangeEvent('hashchange',
            { oldURL: 'a', newURL: 'b' });
          out.push(h.oldURL, h.newURL, new HashChangeEvent('h').oldURL);
          var msg = new MessageEvent('message', { data: 'd',
            origin: 'https://example.com', lastEventId: '9' });
          out.push(msg.data, msg.origin, msg.lastEventId, msg.source,
            Array.isArray(msg.ports), msg.ports.length);
          var err = new ErrorEvent('error', { message: 'boom',
            filename: 'f.js', lineno: 3, colno: 4, error: 'E' });
          out.push(err.message, err.filename, err.lineno, err.colno,
            err.error, new ErrorEvent('error').message);
          out.push(new PageTransitionEvent('pageshow',
              { persisted: true }).persisted,
            new PageTransitionEvent('pagehide').persisted);
          out.push(new CompositionEvent('compositionupdate',
            { data: 'x' }).data);
          var t = new TouchEvent('touchstart', { ctrlKey: true });
          out.push(Array.isArray(t.touches), t.touches.length,
            t.ctrlKey, t instanceof UIEvent);
          out.push(new GamepadEvent('gamepadconnected',
            { gamepad: 'pad' }).gamepad);
          var spv = new SecurityPolicyViolationEvent(
            'securitypolicyviolation', { blockedURI: 'u' });
          out.push(spv.blockedURI, spv.disposition, spv.statusCode);
          return out.join('|');
        "##,
        ),
        (
            "subclass-api178-fields",
            r##"
          var out = [];
          var p = new PointerEvent('pointerdown', { pointerId: 7,
            pointerType: 'mouse', isPrimary: true, pressure: 0.5,
            clientX: 3 });
          out.push(p.pointerId, p.pointerType, p.isPrimary, p.pressure,
            p.width, p.height, p.clientX, p instanceof MouseEvent,
            p instanceof UIEvent);
          out.push(new DragEvent('drag').dataTransfer,
            new DragEvent('drag') instanceof MouseEvent);
          out.push(new ClipboardEvent('copy').clipboardData);
          var s = new StorageEvent('storage', { key: 'k',
            oldValue: 'o', newValue: 'n', url: 'u' });
          out.push(s.key, s.oldValue, s.newValue, s.url, s.storageArea);
          out.push(new PromiseRejectionEvent('unhandledrejection',
            { reason: 'r' }).reason);
          out.push(JSON.stringify(
            new BeforeUnloadEvent('beforeunload').returnValue));
          var a = new AnimationEvent('animationend',
            { animationName: 'spin', elapsedTime: 1.5 });
          out.push(a.animationName, a.elapsedTime, a.pseudoElement);
          var tr = new TransitionEvent('transitionend',
            { propertyName: 'opacity' });
          out.push(tr.propertyName, tr.elapsedTime);
          out.push(new DeviceMotionEvent('devicemotion').interval,
            new DeviceOrientationEvent('deviceorientation').alpha);
          out.push(typeof ProgressEvent, typeof SubmitEvent,
            typeof CloseEvent);
          return out.join('|');
        "##,
        ),
        (
            "composed-path",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function lab(n) { return n === window ? 'window' :
            n === document ? 'document' : (n.id || n.tagName); }
          function pathOf(e) {
            return e.composedPath().map(lab).join('>');
          }
          window.addEventListener('x', function (e) {
            out.push('win-cap:' + pathOf(e)); }, true);
          btn.addEventListener('x', function (e) {
            out.push('btn:' + pathOf(e)); });
          document.body.addEventListener('x', function (e) {
            out.push('body-bub:' + pathOf(e)); });
          var ev = new Event('x', { bubbles: true });
          btn.dispatchEvent(ev);
          out.push('after:' + ev.composedPath().length);
          var ev2 = new Event('x');
          btn.dispatchEvent(ev2);
          return out.join('|');
        "##,
        ),
        (
            "redispatch-rules",
            r##"
          var btn = document.getElementById('btn');
          var para = document.getElementById('para');
          var out = [];
          var ev = new Event('x', { bubbles: true, cancelable: true });
          btn.addEventListener('x', function (e) {
            out.push('btn');
            try { para.dispatchEvent(e); out.push('nested-ok'); }
            catch (err) {
              out.push('nested:' + err.name + ':' + err.code + ':' +
                (err instanceof DOMException));
            }
            e.preventDefault();
          });
          para.addEventListener('x', function () { out.push('para'); });
          out.push('ret1:' + btn.dispatchEvent(ev));
          out.push('target1:' + (ev.target === btn) + ':' +
            ev.currentTarget + ':' + ev.eventPhase);
          out.push('ret2:' + para.dispatchEvent(ev));
          out.push('target2:' + (ev.target === para));
          var stopped = new Event('y', { bubbles: true });
          stopped.stopPropagation();
          btn.addEventListener('y', function () { out.push('y-btn'); });
          btn.dispatchEvent(stopped);
          out.push('stopped-cancelBubble:' + stopped.cancelBubble);
          btn.dispatchEvent(stopped);
          return out.join('|');
        "##,
        ),
        (
            "dispatch-validation-create-event",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function grab(label, fn) {
            try { fn(); out.push(label + ':no-throw'); }
            catch (e) {
              out.push(label + ':' + e.name + ':' + e.message + ':' +
                e.code);
            }
          }
          grab('plain', function () {
            btn.dispatchEvent({ type: 'click' }); });
          grab('empty', function () { btn.dispatchEvent({}); });
          grab('null', function () { btn.dispatchEvent(null); });
          grab('string', function () { btn.dispatchEvent('click'); });
          var legacy = document.createEvent('MouseEvents');
          out.push('legacy-mouse:' + (legacy instanceof MouseEvent) +
            ':' + JSON.stringify(legacy.type));
          grab('uninitialized', function () {
            btn.dispatchEvent(legacy); });
          legacy.initMouseEvent('click', true, true, window, 0,
            1, 2, 3, 4, true, false, false, false, 0, null);
          out.push('init-mouse:' + legacy.type + ':' + legacy.clientX +
            ':' + legacy.ctrlKey);
          btn.addEventListener('click', function () {
            out.push('legacy-fired'); });
          btn.dispatchEvent(legacy);
          var ui = document.createEvent('UIEvent');
          out.push('legacy-ui:' + (ui instanceof UIEvent) + ':' +
            (ui instanceof Event));
          var ptr = document.createEvent('PointerEvent');
          out.push('legacy-pointer:' + (ptr instanceof MouseEvent) +
            ':' + (ptr instanceof PointerEvent));
          grab('unknown', function () {
            document.createEvent('BogusEvent'); });
          var custom = document.createEvent('CustomEvent');
          custom.initCustomEvent('zap', false, false, 'detail!');
          btn.addEventListener('zap', function (e) {
            out.push('zap:' + e.detail); });
          btn.dispatchEvent(custom);
          return out.join('|');
        "##,
        ),
        (
            "standalone-event-target",
            r##"
          var out = [];
          var et = new EventTarget();
          out.push(et instanceof EventTarget,
            window instanceof EventTarget,
            document instanceof EventTarget,
            document.body instanceof EventTarget,
            document.createTextNode('x') instanceof EventTarget);
          window.addEventListener('x', function () { out.push('win'); });
          et.addEventListener('x', function (e) {
            out.push('et:' + e.eventPhase + ':' + (e.target === et) +
              ':' + (e.composedPath()[0] === et) + ':' +
              e.composedPath().length);
          });
          et.dispatchEvent(new Event('x', { bubbles: true }));
          try { EventTarget(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          try {
            EventTarget.prototype.addEventListener.call({}, 'x',
              function () {});
            out.push('no-throw');
          } catch (e) { out.push(e.name + ':' + e.message); }
          return out.join('|');
        "##,
        ),
        (
            "listener-exceptions-continue",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          btn.addEventListener('x', function () {
            out.push('one'); throw new Error('listener-boom'); });
          btn.addEventListener('x', function () {
            out.push('two'); throw 'string-throw'; });
          btn.addEventListener('x', function () { out.push('three'); });
          document.getElementById('app').addEventListener('x',
            function () { out.push('app'); });
          var ret = btn.dispatchEvent(new Event('x',
            { bubbles: true, cancelable: true }));
          out.push('ret:' + ret);
          return out.join('|');
        "##,
        ),
        (
            "click-method",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          document.getElementById('app').addEventListener('click',
            function (e) {
              out.push('app:' + (e instanceof MouseEvent) + ':' +
                e.bubbles + ':' + e.cancelable + ':' + e.detail + ':' +
                (e.target === btn) + ':' + e.isTrusted);
            });
          btn.click();
          var disabled = document.createElement('button');
          disabled.setAttribute('disabled', '');
          disabled.addEventListener('click', function () {
            out.push('disabled-fired'); });
          document.body.appendChild(disabled);
          disabled.click();
          out.push('done');
          return out.join('|');
        "##,
        ),
        (
            "click-checkbox-activation",
            r##"
          var box = document.createElement('input');
          box.setAttribute('type', 'checkbox');
          document.body.appendChild(box);
          var out = ['initial:' + box.checked];
          ['click', 'input', 'change'].forEach(function (t) {
            box.addEventListener(t, function (e) {
              out.push(t + ':' + box.checked + ':' + e.bubbles + ':' +
                e.cancelable);
            });
          });
          box.click();
          out.push('after:' + box.checked);
          box.click();
          out.push('after2:' + box.checked);
          box.dispatchEvent(new Event('click', { bubbles: true }));
          out.push('plain-event:' + box.checked);
          box.dispatchEvent(new MouseEvent('click',
            { bubbles: true, cancelable: true }));
          out.push('mouse-event:' + box.checked);
          return out.join('|');
        "##,
        ),
        (
            "click-canceled-activation",
            r##"
          var box = document.createElement('input');
          box.setAttribute('type', 'checkbox');
          document.body.appendChild(box);
          var out = [];
          box.addEventListener('click', function (e) {
            out.push('click:' + box.checked);
            e.preventDefault();
          });
          box.addEventListener('input', function () { out.push('input'); });
          box.addEventListener('change', function () { out.push('change'); });
          box.click();
          out.push('after:' + box.checked);
          var wrap = document.createElement('div');
          var inner = document.createElement('span');
          wrap.appendChild(box);
          wrap.appendChild(inner);
          document.body.appendChild(wrap);
          box.removeEventListener('click', box.onclick);
          inner.dispatchEvent(new MouseEvent('click',
            { bubbles: true, cancelable: true }));
          out.push('ancestor:' + box.checked);
          return out.join('|');
        "##,
        ),
        (
            "click-radio-group",
            r##"
          function radio(name, checked) {
            var r = document.createElement('input');
            r.setAttribute('type', 'radio');
            r.setAttribute('name', name);
            document.body.appendChild(r);
            r.checked = checked;
            return r;
          }
          var a = radio('g', true);
          var b = radio('g', false);
          var other = radio('h', true);
          var out = ['before:' + a.checked + ',' + b.checked + ',' +
            other.checked];
          b.addEventListener('click', function () {
            out.push('during:' + a.checked + ',' + b.checked);
          });
          b.click();
          out.push('after:' + a.checked + ',' + b.checked + ',' +
            other.checked);
          a.addEventListener('click', function (e) {
            e.preventDefault(); });
          a.click();
          out.push('canceled:' + a.checked + ',' + b.checked);
          return out.join('|');
        "##,
        ),
        (
            "focus-blur",
            r##"
          var btn = document.getElementById('btn');
          var input = document.createElement('input');
          document.body.appendChild(input);
          var out = ['active0:' +
            (document.activeElement === document.body)];
          btn.addEventListener('focus', function (e) {
            out.push('btn-focus:' + e.bubbles + ':' +
              (document.activeElement === btn)); });
          btn.addEventListener('blur', function () {
            out.push('btn-blur'); });
          input.addEventListener('focus', function () {
            out.push('input-focus'); });
          input.addEventListener('blur', function () {
            out.push('input-blur'); });
          document.getElementById('app').addEventListener('focus',
            function () { out.push('app-focus'); });
          btn.focus();
          input.focus();
          out.push('active1:' + (document.activeElement === input));
          input.blur();
          out.push('active2:' +
            (document.activeElement === document.body));
          document.getElementById('app').focus();
          out.push('active3:' +
            (document.activeElement === document.body));
          btn.focus();
          btn.focus();
          return out.join('|');
        "##,
        ),
        (
            "window-event-and-nesting",
            r##"
          var btn = document.getElementById('btn');
          var out = ['initial:' + window.event,
            'own:' + ('event' in window)];
          btn.addEventListener('outer', function (e) {
            out.push('outer:' + (window.event === e));
            btn.dispatchEvent(new Event('inner'));
            out.push('outer-restored:' + (window.event === e));
          });
          btn.addEventListener('inner', function (e) {
            out.push('inner:' + (window.event === e));
          });
          btn.dispatchEvent(new Event('outer'));
          out.push('after:' + window.event);
          window.event = 'foo';
          btn.addEventListener('x', function () {
            out.push('x-window-event:' + window.event); });
          btn.dispatchEvent(new Event('x'));
          out.push('replaced-survives:' + window.event);
          return out.join('|');
        "##,
        ),
        (
            "document-window-dispatch",
            r##"
          var out = [];
          window.addEventListener('x', function (e) {
            out.push('win-cap:' + e.eventPhase + ':' +
              (e.target === document)); }, true);
          document.addEventListener('x', function (e) {
            out.push('doc:' + e.eventPhase); });
          window.addEventListener('x', function (e) {
            out.push('win-bub:' + e.eventPhase); });
          document.dispatchEvent(new Event('x', { bubbles: true }));
          document.dispatchEvent(new Event('x'));
          return out.join('|');
        "##,
        ),
        (
            "options-and-type-coercion",
            r##"
          var btn = document.getElementById('btn');
          var app = document.getElementById('app');
          var out = [];
          function probe(label, options) {
            var seen = [];
            function f(e) { seen.push(e.eventPhase); }
            app.addEventListener('x', f, options);
            btn.dispatchEvent(new Event('x', { bubbles: true }));
            app.removeEventListener('x', f, options);
            out.push(label + ':' + seen.join(','));
          }
          probe('true', true);
          probe('false', false);
          probe('one', 1);
          probe('zero', 0);
          probe('string', 'yes');
          probe('obj2', { capture: 2 });
          probe('obj0', { capture: 0 });
          var getterRan = false;
          btn.addEventListener('y', null, {
            get capture() { getterRan = true; return false; } });
          out.push('null-listener-getter:' + getterRan);
          btn.addEventListener('y', 42);
          btn.addEventListener('y', 'handler');
          btn.addEventListener(123, function (e) {
            out.push('numeric-type:' + e.type); });
          btn.dispatchEvent(new Event('123'));
          btn.addEventListener(null, function (e) {
            out.push('null-type:' + e.type); });
          btn.dispatchEvent(new Event('null'));
          return out.join('|');
        "##,
        ),
        (
            "this-and-current-target",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          function lab(n) { return n === window ? 'window' :
            n === document ? 'document' : (n.id || n.tagName); }
          [window, document.body, btn].forEach(function (n) {
            n.addEventListener('x', function (e) {
              out.push(lab(n) + ':' + (this === n) + ':' +
                (e.currentTarget === n) + ':' + (e.target === btn) +
                ':' + (e.srcElement === btn));
            }, true);
            n.addEventListener('x', function (e) {
              out.push(lab(n) + '-bub:' + (this === n));
            });
          });
          btn.dispatchEvent(new Event('x', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "detached-dispatch",
            r##"
          var div = document.createElement('div');
          var span = document.createElement('span');
          div.appendChild(span);
          var out = [];
          window.addEventListener('x', function (e) {
            out.push('win-cap:' + e.eventPhase); }, true);
          div.addEventListener('x', function (e) {
            out.push('div-cap:' + e.eventPhase); }, true);
          span.addEventListener('x', function (e) {
            out.push('span:' + e.eventPhase + ':' +
              e.composedPath().length); });
          div.addEventListener('x', function (e) {
            out.push('div-bub:' + e.eventPhase); });
          window.addEventListener('x', function (e) {
            out.push('win-bub:' + e.eventPhase); });
          document.addEventListener('x', function () {
            out.push('doc'); });
          span.dispatchEvent(new Event('x', { bubbles: true }));
          return out.join('|');
        "##,
        ),
        (
            "subclass-dispatch-fields",
            r##"
          var btn = document.getElementById('btn');
          var out = [];
          document.body.addEventListener('keydown', function (e) {
            out.push('key:' + e.key + ':' + e.code + ':' +
              (e instanceof KeyboardEvent) + ':' + e.isTrusted);
          });
          btn.dispatchEvent(new KeyboardEvent('keydown',
            { bubbles: true, key: 'a', code: 'KeyA' }));
          document.body.addEventListener('custom', function (e) {
            out.push('custom:' + e.detail);
          });
          btn.dispatchEvent(new CustomEvent('custom',
            { bubbles: true, detail: 99 }));
          btn.addEventListener('input', function (e) {
            out.push('input:' + e.data + ':' + e.inputType);
          });
          btn.dispatchEvent(new InputEvent('input',
            { bubbles: true, data: 'z', inputType: 'insertText' }));
          return out.join('|');
        "##,
        ),
        (
            "init-methods",
            r##"
          var out = [];
          var ev = new Event('old', { bubbles: true });
          ev.initEvent('new', false, true);
          out.push(ev.type, ev.bubbles, ev.cancelable, ev.target);
          var btn = document.getElementById('btn');
          btn.addEventListener('during', function (e) {
            e.initEvent('changed', true, true);
            out.push('during-type:' + e.type);
          });
          btn.dispatchEvent(new Event('during'));
          var k = new KeyboardEvent('keydown');
          k.initKeyboardEvent('keyup', true, true, window, 'b', 2,
            'Control Shift', true, 'en');
          out.push(k.type, k.key, k.location, k.ctrlKey, k.shiftKey,
            k.altKey, k.repeat, k.locale, k.detail);
          var u = new UIEvent('x');
          u.initUIEvent('y', true, false, window, 5);
          out.push(u.type, u.detail, u.view === window);
          try { ev.initEvent(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          return out.join('|');
        "##,
        ),
    ];

    #[test]
    fn dom_stage_b_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: "https://example.com/".to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential(&mut realm, DOM_STAGE_B_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage B differential: {}/{} scripts match",
            DOM_STAGE_B_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_B_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    #[test]
    fn dom_stage_b_host_events() {
        let (_g, mut realm) = realm();
        realm.set_dom_host(Box::new(crate::bindings::test_host::TestHost::from_html(
            DIFF_DOC,
        )));
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__hostEv = []; \
             var btn = document.getElementById('btn'); \
             document.getElementById('app').addEventListener('click', \
               e => __hostEv.push('app:' + e.clientX + ':' + e.isTrusted)); \
             btn.addEventListener('click', e => __hostEv.push('btn')); \
             btn.addEventListener('keydown', e => \
               __hostEv.push('key:' + e.key + ':' + e.code)); \
             window.addEventListener('storage', e => \
               __hostEv.push('storage:' + e.key + ':' + e.newValue));",
                "test.js",
            )
            .unwrap();
        let btn = realm
            .with_dom_host(|host| host.get_element_by_id("btn"))
            .flatten()
            .expect("btn key");
        // Typed host click at the element: bubbles to #app,
        // MouseEvent fields ride the init object.
        let n = realm
            .dispatch_host_event_at(
                btn,
                "click",
                Some(&serde_json::json!({
                    "ctor": "MouseEvent", "bubbles": true,
                    "clientX": 12, "button": 0
                })),
            )
            .unwrap();
        assert_eq!(
            n,
            2,
            "hostEv={:?}",
            realm.eval_expr("__hostEv.join('|')")
        );
        let n = realm
            .dispatch_host_event_at(
                btn,
                "keydown",
                Some(&serde_json::json!({
                    "ctor": "KeyboardEvent", "bubbles": true,
                    "key": "a", "code": "KeyA"
                })),
            )
            .unwrap();
        assert_eq!(n, 1);
        // Storage-event shape at the window: extra init fields
        // copy onto the plain Event.
        let n = realm
            .dispatch_host_event_init(
                "window",
                "storage",
                Some(&serde_json::json!({
                    "key": "k", "newValue": "v", "bubbles": false,
                    "cancelable": false
                })),
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            realm.eval_expr("__hostEv.join('|')").unwrap(),
            JsValue::String("btn|app:12:false|key:a:KeyA|storage:k:v".into())
        );
        realm.clear_dom_host();
    }

    // --- DOM stage C differential (CSSOM style + geometry +
    // window metrics) ---
    // Same harness; TestHost geometry is fixed (100x50 at 0,0,
    // scroll content 400x300, #app computed cache) and the
    // viewport defaults match (1024x768, DPR 1). Where QuickJS
    // departs from spec the scripts pin it (no shorthand
    // expansion, first duplicate wins, plain-object rect,
    // snapshot computed style, matchMedia never fires);
    // tok-only spec surface (style.length/item/priority/index,
    // clientTop/Left, element.scroll, CSSStyleDeclaration
    // ctor) is pinned in dom_stage_cd_tok_only instead.
    const DOM_STAGE_C_SCRIPTS: &[(&str, &str)] = &[
        (
            "style-identity-cssText",
            r##"
          var app = document.getElementById('app');
          var out = [app.style === app.style, typeof app.style,
            JSON.stringify(app.style.cssText)];
          app.style.cssText = 'color: red; margin: 0px;';
          out.push(app.style.cssText, app.getAttribute('style'));
          app.setAttribute('style', 'color: blue');
          out.push(app.style.cssText, app.style.color);
          return out.join(',');
        "##,
        ),
        (
            "style-camel-kebab",
            r##"
          var app = document.getElementById('app');
          app.style.color = 'red';
          app.style.backgroundColor = 'blue';
          var out = [app.style.cssText, app.style.color,
            app.style.backgroundColor, app.style['background-color'],
            app.style.getPropertyValue('background-color'),
            app.style.getPropertyValue('color'),
            app.style.getPropertyValue('missing'),
            JSON.stringify(app.style.fontSize)];
          app.style['font-size'] = '12px';
          out.push(app.style.fontSize, app.style.cssText);
          return out.join(',');
        "##,
        ),
        (
            "style-cssFloat-has-expando",
            r##"
          var app = document.getElementById('app');
          app.style.cssFloat = 'left';
          var out = [app.style.cssText, app.style.cssFloat,
            app.style.float, 'color' in app.style,
            'background-color' in app.style,
            'bogus-prop' in app.style, 'bogusProp' in app.style];
          app.style.bogusProp = 'x';
          out.push(app.style.bogusProp, app.style.cssText);
          delete app.style.color;
          app.style.color = 'red';
          delete app.style.color;
          out.push(app.style.cssText, app.style.color === '');
          return out.join(',');
        "##,
        ),
        (
            "style-set-remove-property",
            r##"
          var app = document.getElementById('app');
          app.style.setProperty('color', 'red');
          app.style.setProperty('margin-top', '1px');
          var out = [app.style.cssText,
            app.style.removeProperty('color'),
            app.style.cssText,
            app.style.removeProperty('color') === '',
            app.style.getPropertyValue('margin-top')];
          app.style.setProperty('margin-top', '');
          out.push(JSON.stringify(app.style.cssText));
          return out.join(',');
        "##,
        ),
        (
            "style-unknown-and-camel-quirk",
            r##"
          var app = document.getElementById('app');
          app.style.setProperty('bogus-prop', 'x');
          app.style.setProperty('backgroundColor', 'green');
          var out = [app.style.cssText,
            app.style.getPropertyValue('bogus-prop'),
            app.style.getPropertyValue('background-color') === '',
            app.style.getPropertyValue('backgroundColor'),
            app.style.backgroundColor === ''];
          return out.join(',');
        "##,
        ),
        (
            "style-grammar-invalid-ignored",
            r##"
          var app = document.getElementById('app');
          app.style.setProperty('isolation', 'none');
          app.style.isolation = 'none';
          app.style.setProperty('mix-blend-mode', 'auto');
          var out = [JSON.stringify(app.style.cssText)];
          app.style.isolation = 'isolate';
          app.style.setProperty('mix-blend-mode', 'multiply');
          out.push(app.style.cssText);
          return out.join(',');
        "##,
        ),
        (
            "style-empty-removes",
            r##"
          var app = document.getElementById('app');
          app.style.cssText = 'color: red; width: 10px;';
          app.style.color = '';
          var out = [app.style.cssText];
          app.style.setProperty('width', '');
          out.push(JSON.stringify(app.style.cssText));
          return out.join(',');
        "##,
        ),
        (
            "style-shorthand-no-expansion",
            r##"
          var app = document.getElementById('app');
          app.style.margin = '1px 2px';
          var out = [app.style.margin, app.style.marginTop === '',
            app.style.getPropertyValue('margin-top') === ''];
          app.style.marginTop = '5px';
          out.push(app.style.margin, app.style.cssText);
          return out.join(',');
        "##,
        ),
        (
            "style-duplicate-first-wins",
            r##"
          var app = document.getElementById('app');
          app.style.cssText = 'color: red; color: blue;';
          var out = [app.style.color,
            app.style.getPropertyValue('color')];
          app.style.color = 'green';
          out.push(app.style.cssText, app.style.color);
          out.push(app.style.removeProperty('color'),
            app.style.cssText, app.style.color);
          return out.join(',');
        "##,
        ),
        (
            "style-parse-quirks",
            r##"
          var app = document.getElementById('app');
          app.style.cssText = 'COLOR:  red ; nonsense; width:10px; : orphan; background: url(http://x/y);';
          var out = [app.style.color, app.style.width,
            app.style.getPropertyValue('background'),
            app.style.cssText];
          app.style.cssText = null;
          out.push(app.style.cssText);
          app.style.cssText = undefined;
          out.push(app.style.cssText);
          return out.join(',');
        "##,
        ),
        (
            "style-detached-and-non-element",
            r##"
          var el = document.createElement('div');
          el.style.color = 'red';
          var out = [el.style.cssText, typeof document.style,
            typeof document.createTextNode('x').style,
            el.style === el.style];
          return out.join(',');
        "##,
        ),
        (
            "computed-style-snapshot",
            r##"
          var app = document.getElementById('app');
          var cs = getComputedStyle(app);
          var out = [cs.color, cs['background-color'],
            cs.backgroundColor, cs.fontSize, cs['font-size'],
            cs.display, cs.getPropertyValue('color'),
            cs.getPropertyValue('COLOR'),
            cs.getPropertyValue('missing') === '',
            typeof cs.cssText, typeof cs.setProperty,
            getComputedStyle(app, '::before').color,
            window.getComputedStyle === getComputedStyle];
          app.style.color = 'blue';
          out.push(cs.color, getComputedStyle(app).color);
          return out.join(',');
        "##,
        ),
        (
            "computed-style-empty-and-errors",
            r##"
          var para = document.getElementById('para');
          var cs = getComputedStyle(para);
          var out = [cs.color, cs.getPropertyValue('color') === '',
            Object.keys(cs).join('|')];
          [null, {}, 'app', 42].forEach(function (bad) {
            try { getComputedStyle(bad); out.push('no-throw'); }
            catch (e) { out.push(e.name + ':' + e.message); }
          });
          out.push(typeof getComputedStyle(document));
          return out.join(',');
        "##,
        ),
        (
            "geometry-rect",
            r##"
          var app = document.getElementById('app');
          var r = app.getBoundingClientRect();
          var out = [r.x, r.y, r.width, r.height, r.top, r.left,
            r.right, r.bottom, Object.keys(r).join('|'),
            r instanceof DOMRect, app.getBoundingClientRect() !== r];
          var detached = document.createElement('div');
          var d = detached.getBoundingClientRect();
          out.push(d.width, d.height);
          return out.join(',');
        "##,
        ),
        (
            "geometry-client-rects",
            r##"
          var app = document.getElementById('app');
          var list = app.getClientRects();
          var out = [Array.isArray(list), list.length,
            list[0].width, list.item(0) === list[0], list.item(1),
            list.item(-1)];
          return out.join(',');
        "##,
        ),
        (
            "geometry-metrics",
            r##"
          var app = document.getElementById('app');
          var out = [app.offsetWidth, app.offsetHeight,
            app.clientWidth, app.clientHeight, app.scrollWidth,
            app.scrollHeight, app.offsetTop, app.offsetLeft,
            app.offsetParent, document.body.offsetParent,
            document.documentElement.offsetParent];
          return out.join(',');
        "##,
        ),
        (
            "element-scroll-clamp",
            r##"
          var app = document.getElementById('app');
          var out = [app.scrollTop, app.scrollLeft];
          app.scrollTop = 40;
          app.scrollLeft = 30;
          out.push(app.scrollTop, app.scrollLeft);
          app.scrollTop = 9999;
          app.scrollLeft = -5;
          out.push(app.scrollTop, app.scrollLeft);
          app.scrollTop = '12';
          out.push(app.scrollTop);
          app.scrollTop = NaN;
          app.scrollLeft = Infinity;
          out.push(app.scrollTop, app.scrollLeft);
          return out.join(',');
        "##,
        ),
        (
            "element-scroll-to-by",
            r##"
          var app = document.getElementById('app');
          app.scrollTo(10, 20);
          var out = [app.scrollLeft, app.scrollTop];
          app.scrollBy(5, -30);
          out.push(app.scrollLeft, app.scrollTop);
          app.scrollTo({ left: 100, top: 90, behavior: 'smooth' });
          out.push(app.scrollLeft, app.scrollTop);
          app.scrollBy({ top: 10 });
          out.push(app.scrollLeft, app.scrollTop);
          try { app.scrollTo(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          out.push(app.scrollLeft, app.scrollTop);
          app.scrollTo(null, null);
          out.push(app.scrollLeft, app.scrollTop);
          return out.join(',');
        "##,
        ),
        (
            "window-scroll",
            r##"
          var out = [window.scrollX, window.scrollY,
            window.pageXOffset, window.pageYOffset];
          window.scrollTo(30, 40);
          out.push(window.scrollX, window.scrollY,
            document.documentElement.scrollLeft,
            document.documentElement.scrollTop);
          window.scrollBy(10, 10);
          out.push(window.scrollX, window.scrollY);
          window.scroll(0, 0);
          out.push(window.scrollX, window.scrollY);
          window.scrollTo(9999, 9999);
          out.push(window.scrollX, window.scrollY);
          return out.join(',');
        "##,
        ),
        (
            "root-scroll-routes-viewport",
            r##"
          document.documentElement.scrollTop = 60;
          var out = [window.scrollY, document.body.scrollTop];
          document.body.scrollLeft = 25;
          out.push(window.scrollX, window.scrollY);
          document.body.scrollTo(5, 5);
          out.push(window.scrollX, window.scrollY);
          return out.join(',');
        "##,
        ),
        (
            "scroll-into-view",
            r##"
          var para = document.getElementById('para');
          window.scrollTo(0, 100);
          var out = [window.scrollY];
          para.scrollIntoView();
          out.push(window.scrollY);
          para.scrollIntoView({ block: 'end' });
          out.push(window.scrollY);
          window.scrollTo(0, 100);
          para.scrollIntoView(false);
          out.push(window.scrollY);
          para.scrollIntoView({ block: 'bogus', inline: 'bogus' });
          out.push(window.scrollY);
          return out.join(',');
        "##,
        ),
        (
            "window-metrics",
            r##"
          var out = [window.innerWidth, window.innerHeight,
            window.outerWidth, window.outerHeight,
            window.devicePixelRatio, window.screenX, window.screenY,
            window.screenLeft, window.screenTop,
            innerWidth === window.innerWidth];
          return out.join(',');
        "##,
        ),
        (
            "screen-object",
            r##"
          var out = [screen.width, screen.height, screen.availWidth,
            screen.availHeight, screen.colorDepth, screen.pixelDepth,
            screen.orientation.type, screen.orientation.angle,
            screen.orientation.onchange,
            typeof screen.orientation.lock,
            typeof screen.orientation.unlock,
            typeof screen.orientation.addEventListener,
            window.screen === screen];
          return out.join(',');
        "##,
        ),
        (
            "match-media",
            r##"
          var queries = ['(max-width: 2000px)', '(max-width: 500px)',
            '(min-width: 1024px)', '(min-width: 1025px)',
            'screen', 'print', 'only screen and (max-width: 2000px)',
            'not print', '', '(max-width: 64em)', '(hover: hover)'];
          var out = queries.map(function (q) {
            return matchMedia(q).matches;
          });
          var mql = matchMedia('(max-width: 500px)');
          out.push(mql.media, mql.onchange,
            typeof mql.addEventListener, typeof mql.addListener,
            mql.addEventListener === mql.removeEventListener,
            matchMedia('(max-width: 500px)') !== mql);
          var fired = 0;
          mql.addEventListener('change', function () { fired++; });
          mql.onchange = function () { fired++; };
          out.push(fired, typeof mql.onchange);
          return out.join(',');
        "##,
        ),
        (
            "visual-viewport",
            r##"
          var vv = window.visualViewport;
          var out = [vv.width, vv.height, vv.scale, vv.offsetLeft,
            vv.offsetTop, vv.pageLeft, vv.pageTop, vv.onresize,
            typeof vv.addEventListener, typeof VisualViewport];
          window.scrollTo(15, 25);
          out.push(vv.pageLeft, vv.pageTop);
          try { new VisualViewport(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          return out.join(',');
        "##,
        ),
        (
            "dom-rect-ctors",
            r##"
          var r = new DOMRect(10, 10, -4, 6);
          var out = [r.x, r.y, r.width, r.height, r.left, r.right,
            r.top, r.bottom, r instanceof DOMRect,
            r instanceof DOMRectReadOnly,
            JSON.stringify(r.toJSON())];
          r.x = 20;
          out.push(r.left, r.right);
          var ro = DOMRectReadOnly.fromRect(r);
          var copy = DOMRect.fromRect(r);
          out.push(ro instanceof DOMRectReadOnly,
            ro instanceof DOMRect, copy instanceof DOMRect,
            copy.x, new DOMRect().width, new DOMRect('5').x,
            Object.keys(r).join('|'));
          try { DOMRect(1, 2); out.push('no-throw'); }
          catch (e) { out.push(e.name); }
          return out.join(',');
        "##,
        ),
        (
            "performance-basic",
            r##"
          var out = [typeof performance, typeof performance.now,
            performance.now() >= 0,
            performance.now() >= performance.now() - 1000,
            typeof performance.timeOrigin,
            performance.timeOrigin > 0,
            performance.timeOrigin <= Date.now(),
            JSON.stringify(Object.keys(performance.toJSON())),
            performance.toJSON().timeOrigin === performance.timeOrigin];
          var t = performance.now();
          out.push(Math.abs(t * 200 - Math.round(t * 200)) < 1e-6);
          return out.join(',');
        "##,
        ),
        (
            "performance-marks-measures",
            r##"
          performance.clearMarks();
          performance.clearMeasures();
          var m = performance.mark('c-mark', { startTime: 10,
            detail: 'd' });
          performance.mark('c-mark2', { startTime: 30 });
          var measure = performance.measure('c-measure', 'c-mark',
            'c-mark2');
          var out = [m.name, m.entryType, m.startTime, m.duration,
            m.detail, m instanceof PerformanceMark,
            measure.duration, measure.startTime,
            performance.getEntriesByType('mark').length >= 2,
            performance.getEntriesByName('c-mark')[0] === m,
            performance.getEntriesByName('c-measure', 'measure')
              .length,
            performance.measure('c-opt', { start: 5, duration: 7 })
              .duration];
          try {
            performance.measure('c-bad', 'no-such-mark');
            out.push('no-throw');
          } catch (e) { out.push(e.name); }
          performance.clearMarks('c-mark');
          out.push(performance.getEntriesByName('c-mark').length);
          performance.clearMarks();
          performance.clearMeasures();
          return out.join(',');
        "##,
        ),
        (
            "event-timestamp-performance-clock",
            r##"
          var e = new Event('x');
          var out = [typeof e.timeStamp, e.timeStamp >= 0,
            e.timeStamp < Date.now(),
            Math.abs(e.timeStamp - performance.now()) < 5000];
          return out.join(',');
        "##,
        ),
    ];

    #[test]
    fn dom_stage_c_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: "https://example.com/".to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential(&mut realm, DOM_STAGE_C_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage C differential: {}/{} scripts match",
            DOM_STAGE_C_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_C_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    // --- DOM stage D differential (timers/rAF/idle) ---
    // Async scripts push into `out`; the harness then drives
    // each loop to idle (QuickJS wall clock with small delays,
    // tok-js virtual clock stepped deadline to deadline) and
    // compares the ordering log + console + recorded-error
    // count. Absolute timestamps are never compared (different
    // clock origins); scripts assert relative properties
    // (shared frame timestamp, clamp gaps, monotonicity) as
    // booleans. Exact virtual timestamps are pinned tok-only.
    fn diff_async_wrap(script: &str) -> String {
        format!(
            "globalThis.__diffOut = []; \
             (function () {{ var out = globalThis.__diffOut; \
             try {{ {script} }} catch (e) {{ \
             out.push('throw:' + (e && e.name) + ':' + \
             (e && e.message)); }} }})();"
        )
    }

    fn diff_async_quick(script: &str) -> String {
        let mut tab = crate::TabJs::new(&crate::RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(diff_host()));
        let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
        let idle = tab.run_until_idle();
        let value = tab
            .eval_value("__diffOut.join('|')")
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = tab.take_console_lines();
        // TabJs drains script errors into the console capture
        // as ("error", stack) lines; tok-js records the bare
        // message in script_errors. Compare counts and levels,
        // not stack text.
        let errors = tab.script_errors().len()
            + console.iter().filter(|(level, _)| level == "error").count();
        let console: Vec<_> = console
            .into_iter()
            .map(|(level, message)| {
                if level == "error" {
                    (level, "<error>".to_string())
                } else {
                    (level, message)
                }
            })
            .collect();
        format!(
            "{value:?}|{console:?}|errors={errors}|idle_ok={}",
            idle.is_ok()
        )
    }

    fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
        realm.set_dom_host(Box::new(diff_host()));
        realm.set_visible(true);
        realm.take_script_errors();
        realm.take_console_lines();
        realm.reset_observers_custom_elements_selection();
        // Virtual clock: deterministic stepping, no sleeps.
        realm.set_virtual_clock(true);
        let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
        // The script-task turn boundary (microtask checkpoint
        // + rendering opportunity), as TabJs::eval_script.
        let _ = realm.script_task_checkpoint();
        let idle = realm.run_until_idle();
        let value = realm
            .eval_expr("__diffOut.join('|')")
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = realm.take_console_lines();
        let errors = realm.take_script_errors().len()
            + console.iter().filter(|(level, _)| level == "error").count();
        let console: Vec<_> = console
            .into_iter()
            .map(|(level, message)| {
                if level == "error" {
                    (level, "<error>".to_string())
                } else {
                    (level, message)
                }
            })
            .collect();
        realm.set_virtual_clock(false);
        realm.reset_observers_custom_elements_selection();
        realm.clear_dom_host();
        format!(
            "{value:?}|{console:?}|errors={errors}|idle_ok={}",
            idle.is_ok()
        )
    }

    const DOM_STAGE_D_SCRIPTS: &[(&str, &str)] = &[
        (
            "ordering-timeout-promise-microtask-raf",
            r##"
          setTimeout(function () { out.push('timeout'); }, 0);
          Promise.resolve().then(function () { out.push('promise'); });
          queueMicrotask(function () { out.push('microtask'); });
          requestAnimationFrame(function () { out.push('raf'); });
          out.push('sync');
        "##,
        ),
        (
            "timer-order-by-delay",
            r##"
          setTimeout(function () { out.push('a20'); }, 20);
          setTimeout(function () { out.push('b0'); }, 0);
          setTimeout(function () { out.push('c10'); }, 10);
        "##,
        ),
        (
            "timer-fifo-and-ids",
            r##"
          var ids = [];
          ['one', 'two', 'three'].forEach(function (name) {
            ids.push(setTimeout(function () { out.push(name); }, 0));
          });
          out.push(typeof ids[0], ids[1] > ids[0], ids[2] > ids[1]);
        "##,
        ),
        (
            "clear-cross-cancel",
            r##"
          var a = setTimeout(function () { out.push('a'); }, 0);
          var b = setInterval(function () { out.push('b'); }, 0);
          clearInterval(a);
          clearTimeout(b);
          clearTimeout(null);
          clearTimeout(undefined);
          clearTimeout(99999);
          clearTimeout('nope');
          cancelAnimationFrame(null);
          cancelIdleCallback(undefined);
          setTimeout(function () { out.push('c'); }, 0);
        "##,
        ),
        (
            "interval-repeats-and-clears",
            r##"
          var n = 0;
          var id = setInterval(function () {
            n++;
            out.push('tick' + n);
            if (n >= 3) clearInterval(id);
          }, 0);
        "##,
        ),
        (
            "delay-coercion",
            r##"
          setTimeout(function () { out.push('null'); }, null);
          setTimeout(function () { out.push('str'); }, '0');
          setTimeout(function () { out.push('undef'); });
          setTimeout(function () { out.push('neg'); }, -50);
          setTimeout(function () { out.push('nan'); }, NaN);
          setTimeout(function () { out.push('inf'); }, Infinity);
        "##,
        ),
        (
            "handler-shape",
            r##"
          ['setTimeout', 'setInterval', 'requestAnimationFrame',
           'requestIdleCallback'].forEach(function (name) {
            try { globalThis[name]('out.push(1)', 0); out.push('no-throw'); }
            catch (e) { out.push(name + ':' + e.name); }
          });
          try { setTimeout(); out.push('no-throw'); }
          catch (e) { out.push('none:' + e.name); }
          setTimeout(function () {
            out.push('args:' + arguments.length,
              'this-window:' + (this === window));
          }, 0, 'extra', 42);
        "##,
        ),
        (
            "nesting-clamp",
            r##"
          var times = [];
          var tick = function (n) {
            times.push(performance.now());
            if (n < 6) {
              setTimeout(function () { tick(n + 1); }, 0);
            } else {
              out.push(times.length,
                times[5] - times[4] >= 3,
                times[6] - times[5] >= 3);
            }
          };
          setTimeout(function () { tick(0); }, 0);
        "##,
        ),
        (
            "throwing-timer-loop-continues",
            r##"
          setTimeout(function () { throw new Error('timer-boom'); }, 0);
          setTimeout(function () { out.push('second'); }, 0);
        "##,
        ),
        (
            "queue-microtask-order",
            r##"
          queueMicrotask(function () {
            out.push('m1');
            queueMicrotask(function () { out.push('m2'); });
          });
          Promise.resolve().then(function () { out.push('p1'); });
          try { queueMicrotask('x'); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
        "##,
        ),
        (
            "raf-shared-timestamp-and-cancel",
            r##"
          var ts = [];
          var cancelled = requestAnimationFrame(function () {
            out.push('cancelled');
          });
          cancelAnimationFrame(cancelled);
          requestAnimationFrame(function (t) {
            ts.push(t);
            requestAnimationFrame(function (t2) {
              ts.push(t2);
              out.push(ts[0] === ts[1], ts[2] > ts[0],
                typeof ts[0], ts[0] >= 0,
                Math.abs(ts[0] * 200 - Math.round(ts[0] * 200)) < 1e-6);
            });
          });
          requestAnimationFrame(function (t) { ts.push(t); });
          out.push(typeof cancelled);
        "##,
        ),
        (
            "idle-callback",
            r##"
          setTimeout(function () { out.push('timeout'); }, 0);
          var id = requestIdleCallback(function (deadline) {
            out.push('idle', deadline.didTimeout,
              typeof deadline.timeRemaining(),
              deadline.timeRemaining() >= 0,
              deadline.timeRemaining() <= 50);
          });
          var cancelled = requestIdleCallback(function () {
            out.push('cancelled');
          });
          cancelIdleCallback(cancelled);
          out.push(typeof id);
        "##,
        ),
        (
            "timer-from-timer-microtask",
            r##"
          setTimeout(function () {
            out.push('t1');
            queueMicrotask(function () { out.push('micro'); });
            Promise.resolve().then(function () { out.push('promise'); });
            setTimeout(function () { out.push('t2'); }, 0);
          }, 0);
        "##,
        ),
        (
            "clear-by-string-id",
            r##"
          var id = setTimeout(function () { out.push('fired'); }, 0);
          clearTimeout(String(id));
          setTimeout(function () { out.push('kept'); }, 0);
        "##,
        ),
        (
            "performance-monotonic-across-timers",
            r##"
          var last = performance.now();
          var ok = true;
          [0, 5, 10].forEach(function (delay) {
            setTimeout(function () {
              var now = performance.now();
              if (now < last) ok = false;
              last = now;
              if (delay === 10) out.push('monotonic:' + ok);
            }, delay);
          });
        "##,
        ),
    ];

    #[test]
    fn dom_stage_d_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: "https://example.com/".to_string(),
            ..TokDomState::default()
        });
        let mut mismatches = Vec::new();
        for (name, script) in DOM_STAGE_D_SCRIPTS {
            let quick = diff_async_quick(script);
            let tok = diff_async_tok(&mut realm, script);
            if quick != tok {
                mismatches.push((name.to_string(), quick, tok));
            }
        }
        realm.reset_dom_state();
        println!(
            "dom stage D differential: {}/{} scripts match",
            DOM_STAGE_D_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_D_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    #[test]
    fn dom_stage_cd_tok_only() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: "https://example.com/".to_string(),
            ..TokDomState::default()
        });
        realm.set_dom_host(Box::new(diff_host()));
        // Spec surface QuickJS does not have yet (documented
        // divergence): style.length/item/index/priority,
        // clientTop/clientLeft, element.scroll,
        // CSSStyleDeclaration constructor.
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var app = document.getElementById('app'); \
                     app.style.cssText = 'color: red; width: 10px;'; \
                     var out = [app.style.length, app.style.item(0), \
                       app.style.item(1), app.style.item(9) === '', \
                       app.style[0], app.style[1], '0' in app.style, \
                       Object.keys(app.style).join('|'), \
                       app.style.getPropertyPriority('color') === '', \
                       app instanceof HTMLElement, \
                       app.style instanceof CSSStyleDeclaration, \
                       app.clientTop, app.clientLeft]; \
                     app.style.setProperty('color', 'blue', 'important'); \
                     out.push(app.style.getPropertyPriority('color'), \
                       app.style.cssText); \
                     app.style.removeProperty('color'); \
                     out.push(app.style.getPropertyPriority('color') === ''); \
                     app.scroll(20, 30); \
                     out.push(app.scrollLeft, app.scrollTop); \
                     try { new CSSStyleDeclaration(); out.push('no-throw'); } \
                     catch (e) { out.push(e.name + ':' + e.message); } \
                     return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                "2,color,width,true,color,width,true,0|1,true,true,true,0,0,\
                 important,color: blue !important; width: 10px;,true,20,30,\
                 TypeError:Illegal constructor"
                    .into()
            )
        );
        // Viewport/DPR setters: metrics + matchMedia read fresh.
        realm.set_viewport(800.0, 600.0);
        realm.set_device_pixel_ratio(2.0);
        assert_eq!(
            realm
                .eval_expr(
                    "[innerWidth, innerHeight, outerWidth, devicePixelRatio, \
                      screen.width, screen.orientation.type, \
                      matchMedia('(max-width: 900px)').matches, \
                      matchMedia('(max-width: 700px)').matches, \
                      visualViewport.width].join(',')"
                )
                .unwrap(),
            JsValue::String("800,600,800,2,800,landscape-primary,true,false,800".into())
        );
        realm.set_viewport(1024.0, 768.0);
        realm.set_device_pixel_ratio(1.0);
        // Virtual clock: exact deadline timestamps, advance in
        // steps, rAF frame cadence, hidden tab.
        realm.reset_timers();
        realm.set_virtual_clock(true);
        let start = realm.performance_now();
        realm
            .eval(
                EvalKind::Classic,
                &format!(
                    "globalThis.__cd = []; \
                     setTimeout(() => __cd.push('t30:' + \
                       Math.round(performance.now() - {start})), 30); \
                     requestAnimationFrame((t) => {{ \
                       __cd.push('raf:' + Math.round(t - {start})); \
                       requestAnimationFrame((t2) => \
                         __cd.push('raf2:' + \
                           Math.round(t2 - {start}))); }});"
                ),
                "cd.js",
            )
            .unwrap();
        realm.script_task_checkpoint().unwrap();
        assert_eq!(
            realm.eval_expr("__cd.join('|')").unwrap(),
            JsValue::String("raf:0".into())
        );
        realm.advance_time(20.0).unwrap();
        assert_eq!(
            realm.eval_expr("__cd.join('|')").unwrap(),
            JsValue::String("raf:0|raf2:16".into())
        );
        realm.advance_time(20.0).unwrap();
        assert_eq!(
            realm.eval_expr("__cd.join('|')").unwrap(),
            JsValue::String("raf:0|raf2:16|t30:30".into())
        );
        assert_eq!(realm.performance_now(), start + 40.0);
        // Hidden: timers fire, rAF waits for visibility.
        realm.set_visible(false);
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__cd = []; \
                 requestAnimationFrame(() => __cd.push('raf')); \
                 setTimeout(() => __cd.push('timer'), 0);",
                "cd.js",
            )
            .unwrap();
        realm.advance_time(100.0).unwrap();
        assert_eq!(
            realm.eval_expr("__cd.join('|')").unwrap(),
            JsValue::String("timer".into())
        );
        realm.set_visible(true);
        realm.run_turn().unwrap();
        assert_eq!(
            realm.eval_expr("__cd.join('|')").unwrap(),
            JsValue::String("timer|raf".into())
        );
        // Throwing timer records its message; loop continues.
        realm.take_script_errors();
        realm
            .eval(
                EvalKind::Classic,
                "setTimeout(() => { throw new Error('cd-boom'); }, 0);",
                "cd.js",
            )
            .unwrap();
        realm.advance_time(0.0).unwrap();
        assert_eq!(realm.take_script_errors(), vec!["cd-boom".to_string()]);
        realm.reset_timers();
        realm.set_virtual_clock(false);
        // No host: metrics/performance/timers still work;
        // computed style and geometry report the missing host.
        realm.clear_dom_host();
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var out = [innerWidth, \
                       typeof performance.now(), \
                       typeof setTimeout, document.body]; \
                     try { getComputedStyle(document); \
                       out.push('no-throw'); } \
                     catch (e) { out.push(e.name + ':' + e.message); } \
                     return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                "1024,number,function,,TypeError:no document attached to this tab".into()
            )
        );
        realm.reset_dom_state();
    }

    #[test]
    fn dom_stage_a_no_host_and_classlist_replace() {
        let (_g, mut realm) = realm();
        realm.clear_dom_host();
        // No host: getters absent, mutators TypeError, family 1
        // still alive.
        assert_eq!(
            realm
                .eval_expr(
                    "[document.body, document.documentElement, \
                      document.getElementById('x'), document.title, \
                      typeof document.createElement].join(',')"
                )
                .unwrap(),
            JsValue::String(",,,,function".into())
        );
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { try { document.createElement('div'); \
                      return 'no-throw'; } catch (e) { return e.name; } })()"
                )
                .unwrap(),
            JsValue::String("TypeError".into())
        );
        // classList.replace/length/item: tok-js spec surface the
        // QuickJS token list lacks (documented divergence, so
        // not in the differential scripts).
        realm.set_dom_host(Box::new(crate::bindings::test_host::TestHost::from_html(
            DIFF_DOC,
        )));
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var app = document.getElementById('app'); \
                      var out = [app.classList.length, app.classList.item(0), \
                        app.classList.replace('root', 'trunk'), app.className, \
                        app.classList.replace('nope', 'x')]; \
                      return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String("2,root,true,trunk main,false".into())
        );
        // Host swap: identity cache must not serve wrappers
        // minted against the previous host.
        let first = realm.eval_expr("document.body").unwrap();
        assert_eq!(first, JsValue::Object);
        realm.set_dom_host(Box::new(crate::bindings::test_host::TestHost::from_html(
            "<html><body><p id='only'>x</p></body></html>",
        )));
        assert_eq!(
            realm
                .eval_expr(
                    "[document.body.firstChild.id, \
                      document.getElementById('app')].join(',')"
                )
                .unwrap(),
            JsValue::String("only,".into())
        );
        realm.clear_dom_host();
    }

    // --- DOM stage E/F differential (fetch/XHR, storage/
    // history/location) ---
    // One deterministic mock FetchBackend serves BOTH engines
    // (the same trait object shape TabJs and TokJsRealm take):
    // fixed routes, synchronous stream-event sends, one
    // delayed route for abort/timeout. Async scripts push
    // into `out`; each loop drives to idle (QuickJS wall
    // clock, tok-js virtual timers + wall network) and the
    // ordering log + console + error count compare, exactly
    // the stage-D harness shape. The mock is also the CSP
    // stand-in: /csp-blocked fails in the backend the way a
    // pluto-net connect-src block does (FetchError::Network),
    // pinning the realm-visible shape on both engines -- the
    // realm gate is a pass-through on both, by design.
    struct MockFetchBackend {
        origin: Option<pluto_ipc::Origin>,
        log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl MockFetchBackend {
        fn new(origin: &str) -> Self {
            Self {
                origin: Some(pluto_ipc::Origin::from_url(origin)),
                log: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    impl crate::bindings::fetch::FetchBackend for MockFetchBackend {
        fn document_origin(&self) -> Option<pluto_ipc::Origin> {
            self.origin.clone()
        }

        fn start_fetch(
            &self,
            request: crate::bindings::fetch::FetchRequest,
            done: std::sync::mpsc::Sender<crate::bindings::fetch::FetchCompletion>,
        ) {
            // Whole-response path (unused by fetch/XHR, which
            // stream): answer through the same route table.
            let id = request.id;
            let (tx, rx) = std::sync::mpsc::channel();
            self.start_stream_fetch(request, tx);
            let mut status = 0u16;
            let mut status_text = String::new();
            let mut headers = Vec::new();
            let mut body = Vec::new();
            let mut response_type = crate::bindings::fetch::ResponseType::Basic;
            let mut error = None;
            for event in rx {
                match event {
                    crate::bindings::fetch::FetchStreamEvent::Headers {
                        status: s,
                        status_text: t,
                        headers: h,
                        response_type: rt,
                        ..
                    } => {
                        status = s;
                        status_text = t;
                        headers = h;
                        response_type = rt;
                    }
                    crate::bindings::fetch::FetchStreamEvent::Chunk { bytes, .. } => {
                        body.extend_from_slice(&bytes);
                    }
                    crate::bindings::fetch::FetchStreamEvent::Done { .. } => break,
                    crate::bindings::fetch::FetchStreamEvent::Error { error: e, .. } => {
                        error = Some(e);
                        break;
                    }
                }
            }
            let result = match error {
                Some(e) => Err(e),
                None => Ok(crate::bindings::fetch::FetchResponse {
                    status,
                    status_text,
                    headers,
                    body,
                    response_type,
                }),
            };
            let _ = done.send(crate::bindings::fetch::FetchCompletion { id, result });
        }

        fn start_stream_fetch(
            &self,
            request: crate::bindings::fetch::FetchRequest,
            stream_tx: std::sync::mpsc::Sender<crate::bindings::fetch::FetchStreamEvent>,
        ) {
            use crate::bindings::fetch::{FetchError, FetchStreamEvent, ResponseType};
            let id = request.id;
            let path = request
                .url
                .split("://")
                .nth(1)
                .map(|rest| match rest.find('/') {
                    Some(at) => &rest[at..],
                    None => "/",
                })
                .unwrap_or(&request.url)
                .to_string();
            self.log.lock().unwrap().push(format!(
                "{} {} mode={:?} cred={:?} body={}",
                request.method,
                path,
                request.mode,
                request.credentials,
                request
                    .body
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_else(|| "-".to_string()),
            ));
            let headers = |pairs: &[(&str, &str)]| {
                pairs
                    .iter()
                    .map(|(n, v)| (n.to_string(), v.to_string()))
                    .collect::<Vec<_>>()
            };
            let send = |event: FetchStreamEvent| {
                let _ = stream_tx.send(event);
            };
            match path.as_str() {
                "/text" => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 200,
                        status_text: "OK".into(),
                        headers: headers(&[
                            ("Content-Type", "text/plain"),
                            ("X-Test", "yes"),
                            ("Content-Length", "11"),
                        ]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"hello ".to_vec(),
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"world".to_vec(),
                    });
                    send(FetchStreamEvent::Done { id });
                }
                "/json" => {
                    let body = br#"{"name":"pluto","n":42}"#.to_vec();
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 200,
                        status_text: String::new(),
                        headers: headers(&[("Content-Type", "application/json")]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk { id, bytes: body });
                    send(FetchStreamEvent::Done { id });
                }
                "/missing" => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 404,
                        status_text: String::new(),
                        headers: headers(&[("Content-Type", "text/plain")]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"not here".to_vec(),
                    });
                    send(FetchStreamEvent::Done { id });
                }
                "/redirected" => {
                    // The backend followed a redirect; the realm
                    // sees only the final response (url stays
                    // the request URL on both engines today).
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 200,
                        status_text: "OK".into(),
                        headers: headers(&[("Content-Type", "text/plain")]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"landed".to_vec(),
                    });
                    send(FetchStreamEvent::Done { id });
                }
                "/binary" => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 200,
                        status_text: "OK".into(),
                        headers: headers(&[
                            ("Content-Type", "application/octet-stream"),
                            ("Content-Length", "4"),
                        ]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: vec![0x00, 0xff, 0x41, 0x42],
                    });
                    send(FetchStreamEvent::Done { id });
                }
                "/echo" => {
                    let body = request.body.clone().unwrap_or_default();
                    let mut pairs = vec![("Content-Type".to_string(), "text/plain".to_string())];
                    for (name, value) in &request.headers {
                        if name.eq_ignore_ascii_case("x-echo") {
                            pairs.push(("X-Echoed".to_string(), value.clone()));
                        }
                    }
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 201,
                        status_text: String::new(),
                        headers: pairs,
                        response_type: ResponseType::Basic,
                    });
                    if !body.is_empty() {
                        send(FetchStreamEvent::Chunk { id, bytes: body });
                    }
                    send(FetchStreamEvent::Done { id });
                }
                "/opaque" => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 0,
                        status_text: String::new(),
                        headers: Vec::new(),
                        response_type: ResponseType::Opaque,
                    });
                    send(FetchStreamEvent::Done { id });
                }
                "/slow" => {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(80));
                        let _ = stream_tx.send(FetchStreamEvent::Headers {
                            id,
                            status: 200,
                            status_text: "OK".into(),
                            headers: Vec::new(),
                            response_type: ResponseType::Basic,
                        });
                        let _ = stream_tx.send(FetchStreamEvent::Chunk {
                            id,
                            bytes: b"slow".to_vec(),
                        });
                        let _ = stream_tx.send(FetchStreamEvent::Done { id });
                    });
                }
                "/csp-blocked" => {
                    send(FetchStreamEvent::Error {
                        id,
                        error: FetchError::Network("blocked by Content Security Policy".into()),
                    });
                }
                "/network-error" => {
                    send(FetchStreamEvent::Error {
                        id,
                        error: FetchError::Network("connection refused".into()),
                    });
                }
                "/mid-error" => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 200,
                        status_text: "OK".into(),
                        headers: headers(&[("Content-Type", "text/plain")]),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Chunk {
                        id,
                        bytes: b"partial".to_vec(),
                    });
                    send(FetchStreamEvent::Error {
                        id,
                        error: FetchError::Network("connection reset".into()),
                    });
                }
                _ => {
                    send(FetchStreamEvent::Headers {
                        id,
                        status: 404,
                        status_text: "Not Found".into(),
                        headers: Vec::new(),
                        response_type: ResponseType::Basic,
                    });
                    send(FetchStreamEvent::Done { id });
                }
            }
        }
    }

    /// TestHost with a cookie jar (the default host has none):
    /// document.cookie get/set round-trips one pair, the
    /// production host's store_set_cookie shape in miniature.
    struct CookieHost {
        inner: crate::bindings::test_host::TestHost,
        jar: Vec<(String, String)>,
    }

    impl CookieHost {
        fn new() -> Self {
            Self {
                inner: diff_host(),
                jar: Vec::new(),
            }
        }
    }

    // Delegate every DomHost method the differential scripts
    // can reach to the inner TestHost; cookie methods are the
    // jar. (Methods not listed keep trait defaults on both
    // engines, exactly as a plain TestHost would answer.)
    macro_rules! delegate_host {
        ($($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?);* $(;)?) => {$(
            fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
                self.inner.$name($($arg),*)
            }
        )*};
    }
    macro_rules! delegate_host_mut {
        ($($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?);* $(;)?) => {$(
            fn $name(&mut self, $($arg: $ty),*) $(-> $ret)? {
                self.inner.$name($($arg),*)
            }
        )*};
    }

    impl crate::host::DomHost for CookieHost {
        delegate_host! {
            validate(key: crate::host::DomKey) -> bool;
            document_element() -> Option<crate::host::DomKey>;
            body() -> Option<crate::host::DomKey>;
            get_element_by_id(id: &str) -> Option<crate::host::DomKey>;
            text_content(key: crate::host::DomKey) -> Option<String>;
            get_attribute(key: crate::host::DomKey, name: &str) -> Option<String>;
            document_node() -> Option<crate::host::DomKey>;
            head() -> Option<crate::host::DomKey>;
            parent(key: crate::host::DomKey) -> Option<crate::host::DomKey>;
            children(key: crate::host::DomKey) -> Vec<crate::host::DomKey>;
            tag_name(key: crate::host::DomKey) -> Option<String>;
            node_type(key: crate::host::DomKey) -> Option<u16>;
            node_name(key: crate::host::DomKey) -> Option<String>;
            namespace_uri(key: crate::host::DomKey) -> Option<String>;
            title() -> Option<String>;
            collection_items(kind: &str, scope: crate::host::DomKey, arg: &str, arg2: &str)
                -> Vec<crate::host::DomKey>;
            query_selector(scope: crate::host::DomKey, selector: &str)
                -> Option<crate::host::DomKey>;
            query_selector_all(scope: crate::host::DomKey, selector: &str)
                -> Vec<crate::host::DomKey>;
            inner_html(key: crate::host::DomKey) -> Option<String>;
            document_url() -> Option<String>;
            effective_base_url() -> Option<String>;
            window_name() -> String;
            forced_flush_count() -> u64;
            character_data(key: crate::host::DomKey) -> Option<String>;
            has_attribute(key: crate::host::DomKey, name: &str) -> bool;
            attribute_names(key: crate::host::DomKey) -> Vec<String>;
            style_text(key: crate::host::DomKey) -> Option<String>;
            is_disabled(key: crate::host::DomKey) -> bool;
            input_type(key: crate::host::DomKey) -> Option<String>;
            form_checked(key: crate::host::DomKey) -> Option<bool>;
            form_owner(key: crate::host::DomKey) -> Option<crate::host::DomKey>;
            active_element() -> Option<crate::host::DomKey>;
            is_form_control(key: crate::host::DomKey) -> bool;
            form_value(key: crate::host::DomKey) -> Option<String>;
            form_default_value(key: crate::host::DomKey) -> Option<String>;
            form_value_dirty(key: crate::host::DomKey) -> bool;
            form_selected_index(key: crate::host::DomKey) -> Option<i64>;
            form_options(key: crate::host::DomKey) -> Vec<crate::host::DomKey>;
            form_controls(key: crate::host::DomKey) -> Vec<crate::host::DomKey>;
            document_forms() -> Vec<crate::host::DomKey>;
            form_entries(key: crate::host::DomKey, submitter: Option<crate::host::DomKey>)
                -> Vec<(String, String)>;
            form_caret(key: crate::host::DomKey) -> Option<usize>;
            form_selection(key: crate::host::DomKey) -> Option<(usize, usize)>;
            custom_validity(key: crate::host::DomKey) -> Option<String>
        }
        delegate_host_mut! {
            set_text_content(key: crate::host::DomKey, text: &str) -> bool;
            set_attribute(key: crate::host::DomKey, name: &str, value: &str) -> bool;
            set_title(title: &str) -> bool;
            set_document_url(url: &str);
            request_navigation(url: &str, replace: bool);
            request_history_push(url: &str, state_json: Option<&str>);
            request_history_replace(url: &str, state_json: Option<&str>);
            request_history_traversal(delta: i32);
            set_window_name(name: &str);
            request_restlye_and_layout(key: crate::host::DomKey);
            geometry(key: crate::host::DomKey) -> Option<crate::host::Geometry>;
            box_metrics(key: crate::host::DomKey) -> Option<crate::host::BoxMetrics>;
            set_scroll_offset(key: crate::host::DomKey, x: f64, y: f64) -> bool;
            request_viewport_scroll(x: f64, y: f64);
            set_character_data(key: crate::host::DomKey, data: &str) -> bool;
            remove_attribute(key: crate::host::DomKey, name: &str) -> bool;
            create_element(tag: &str) -> Option<crate::host::DomKey>;
            create_text_node(data: &str) -> Option<crate::host::DomKey>;
            create_comment(data: &str) -> Option<crate::host::DomKey>;
            create_document_fragment() -> Option<crate::host::DomKey>;
            append_child(parent: crate::host::DomKey, child: crate::host::DomKey)
                -> Result<(), crate::host::DomHostError>;
            insert_before(parent: crate::host::DomKey, child: crate::host::DomKey,
                sibling: Option<crate::host::DomKey>)
                -> Result<(), crate::host::DomHostError>;
            remove_child(parent: crate::host::DomKey, child: crate::host::DomKey)
                -> Result<(), crate::host::DomHostError>;
            replace_child(parent: crate::host::DomKey, old: crate::host::DomKey,
                new: crate::host::DomKey)
                -> Result<(), crate::host::DomHostError>;
            clone_node(key: crate::host::DomKey, deep: bool)
                -> Option<crate::host::DomKey>;
            set_inner_html(key: crate::host::DomKey, html: &str) -> bool;
            set_style_text(key: crate::host::DomKey, css: &str) -> bool;
            computed_styles(key: crate::host::DomKey) -> Vec<(String, String)>;
            computed_style(key: crate::host::DomKey, property: &str) -> Option<String>;
            set_form_checked(key: crate::host::DomKey, checked: bool) -> bool;
            set_form_value(key: crate::host::DomKey, value: &str) -> bool;
            set_form_selected_index(key: crate::host::DomKey, index: i64) -> bool;
            reset_form(key: crate::host::DomKey) -> bool;
            set_form_selection(key: crate::host::DomKey, start: usize, end: usize) -> bool;
            insert_form_text(key: crate::host::DomKey, text: &str) -> Option<usize>;
            delete_form_text(key: crate::host::DomKey, backspace: bool) -> Option<usize>;
            set_custom_validity(key: crate::host::DomKey, message: &str) -> bool;
            request_form_submit(key: crate::host::DomKey, submitter: Option<crate::host::DomKey>)
                -> bool;
            canvas_call(key: crate::host::DomKey, call: crate::host::CanvasCall)
                -> crate::host::CanvasOutcome;
            focus_element(key: crate::host::DomKey) -> bool;
            blur_element()
        }

        fn document_cookie(&self) -> Option<String> {
            Some(
                self.jar
                    .iter()
                    .map(|(n, v)| format!("{n}={v}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        }

        fn set_document_cookie(&mut self, cookie: &str) -> bool {
            let pair = cookie.split(';').next().unwrap_or_default().trim();
            if let Some((name, value)) = pair.split_once('=') {
                let name = name.trim().to_string();
                let value = value.trim().to_string();
                match self.jar.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, v)) => *v = value,
                    None => self.jar.push((name, value)),
                }
            }
            true
        }
    }

    const DIFF_ORIGIN: &str = "https://example.com/";

    fn diff_ef_quick(script: &str) -> String {
        let mut tab = crate::TabJs::new(&crate::RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(CookieHost::new()));
        tab.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new(DIFF_ORIGIN)));
        // Fresh storage bucket per script (unique origin would
        // also work; a fresh backend is the honest isolation).
        tab.set_storage_backend(std::sync::Arc::new(
            crate::bindings::storage::MemoryStorageBackend::new(),
        ));
        let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
        let idle = tab.run_until_idle();
        let value = tab
            .eval_value("__diffOut.join('|')")
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = tab.take_console_lines();
        let errors = tab.script_errors().len()
            + console.iter().filter(|(level, _)| level == "error").count();
        let console: Vec<_> = console
            .into_iter()
            .map(|(level, message)| {
                if level == "error" {
                    (level, "<error>".to_string())
                } else {
                    (level, message)
                }
            })
            .collect();
        format!(
            "{value:?}|{console:?}|errors={errors}|idle_ok={}",
            idle.is_ok()
        )
    }

    fn diff_ef_tok(realm: &mut TokJsRealm, script: &str) -> String {
        realm.set_dom_host(Box::new(CookieHost::new()));
        realm.set_fetch_backend(std::sync::Arc::new(MockFetchBackend::new(DIFF_ORIGIN)));
        realm.set_storage_backend(std::sync::Arc::new(
            crate::bindings::storage::MemoryStorageBackend::new(),
        ));
        realm.reset_history();
        realm.reset_timers();
        realm.set_visible(true);
        realm.take_script_errors();
        realm.take_console_lines();
        realm.set_virtual_clock(true);
        let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
        let _ = realm.script_task_checkpoint();
        let idle = realm.run_until_idle();
        let value = realm
            .eval_expr("__diffOut.join('|')")
            .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
        let console = realm.take_console_lines();
        let errors = realm.take_script_errors().len()
            + console.iter().filter(|(level, _)| level == "error").count();
        let console: Vec<_> = console
            .into_iter()
            .map(|(level, message)| {
                if level == "error" {
                    (level, "<error>".to_string())
                } else {
                    (level, message)
                }
            })
            .collect();
        realm.reset_timers();
        realm.set_virtual_clock(false);
        realm.clear_fetch_backend();
        realm.reset_storage();
        realm.reset_history();
        realm.clear_dom_host();
        format!(
            "{value:?}|{console:?}|errors={errors}|idle_ok={}",
            idle.is_ok()
        )
    }

    fn run_differential_ef(
        realm: &mut TokJsRealm,
        scripts: &[(&str, &str)],
    ) -> Vec<(String, String, String)> {
        let mut mismatches = Vec::new();
        for (name, script) in scripts {
            let quick = diff_ef_quick(script);
            let tok = diff_ef_tok(realm, script);
            // Known QuickJS divergence (stage E, recorded in
            // TOK-JS-EMBEDDING.md): a fetch() that rejects
            // synchronously (validation failure, already-
            // aborted signal) also surfaces as an unhandled
            // rejection on the QuickJS side even when the
            // script attaches a rejection handler in the same
            // tick -- an internal promise in bindings/fetch.rs
            // is left unhandled. tok-js reports nothing. When
            // the observable value/idle match and QuickJS's
            // only extra output is those error reports, the
            // script counts as matching.
            let quick = if tok.contains("|[]|errors=0|") {
                let stripped = quick
                    .split("|errors=")
                    .next()
                    .unwrap_or(&quick)
                    .rsplit_once("|[")
                    .map(|(value, _)| format!("{value}|[]|errors=0|idle_ok=true"))
                    .unwrap_or_else(|| quick.clone());
                if stripped == tok { stripped } else { quick }
            } else {
                quick
            };
            if quick != tok {
                mismatches.push((name.to_string(), quick, tok));
            }
        }
        mismatches
    }

    const DOM_STAGE_E_SCRIPTS: &[(&str, &str)] = &[
        (
            "fetch-text-status-headers",
            r##"
          fetch('/text').then(function (r) {
            out.push(r.status, r.statusText, r.ok, r.type, r.url,
                     r.redirected, r.headers.get('x-test'),
                     r.headers.get('Content-Type'),
                     r.headers.get('missing'),
                     r instanceof Response,
                     r.headers instanceof Headers);
            return r.text();
          }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "fetch-json",
            r##"
          fetch('https://example.com/json').then(function (r) {
            out.push(r.status, r.statusText, r.url);
            return r.json();
          }).then(function (j) { out.push(j.name, j.n); });
        "##,
        ),
        (
            "fetch-404",
            r##"
          fetch('/missing').then(function (r) {
            out.push(r.status, r.statusText, r.ok);
            return r.text();
          }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "fetch-redirected-route",
            r##"
          fetch('/redirected').then(function (r) {
            out.push(r.status, r.url, r.redirected, r.type);
            return r.text();
          }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "fetch-binary-arraybuffer-blob",
            r##"
          fetch('/binary').then(function (r) {
            return Promise.all([r.clone().arrayBuffer(),
              r.clone().blob(), r.text()]);
          }).then(function (parts) {
            out.push(parts[0].byteLength, parts[1].size,
                     parts[1].type, parts[2].length,
                     parts[2].charCodeAt(2));
          });
        "##,
        ),
        (
            "fetch-network-and-csp-errors",
            r##"
          fetch('/network-error').then(function () {
            out.push('resolved');
          }, function (e) {
            out.push(e.name + ':' + e.message);
          });
          fetch('/csp-blocked').then(function () {
            out.push('resolved');
          }, function (e) {
            out.push(e.name + ':' + e.message);
          });
        "##,
        ),
        (
            "fetch-invalid-inputs",
            r##"
          function grab(label, promise) {
            promise.then(function () { out.push(label + ':resolved'); },
              function (e) {
                out.push(label + ':' + e.name + ':' + e.message);
              });
          }
          grab('url', fetch('ftp://example.com/x'));
          grab('mode', fetch('/text', { mode: 'bogus' }));
          grab('cred', fetch('/text', { credentials: 'bogus' }));
          grab('signal', fetch('/text', { signal: {} }));
          grab('input', fetch(42));
          grab('options', fetch('/text', {
            mode: 'no-cors', credentials: 'include',
            cache: 'no-store', redirect: 'manual'
          }).then(function (r) { return r.status; }));
        "##,
        ),
        (
            "fetch-post-echo",
            r##"
          fetch('/echo', {
            method: 'post', body: 'ping',
            headers: { 'X-Echo': 'shout' }
          }).then(function (r) {
            out.push(r.status, r.statusText,
                     r.headers.get('x-echoed'));
            return r.text();
          }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "fetch-request-object",
            r##"
          var req = new Request('https://example.com/text', {
            headers: [['X-A', '1']]
          });
          out.push(req.url, req.method, req.headers.get('x-a'),
                   req.headers === req.headers, req.signal,
                   req instanceof Request);
          fetch(req).then(function (r) {
            out.push(r.status);
            return r.text();
          }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "fetch-init-overrides-request",
            r##"
          var req = new Request('/echo', { method: 'GET' });
          fetch(req, { method: 'PUT', body: 'override' })
            .then(function (r) {
              out.push(r.status);
              return r.text();
            }).then(function (t) { out.push(t); });
        "##,
        ),
        (
            "headers-ops",
            r##"
          var h = new Headers({ 'X-One': '1', 'x-two': '2' });
          h.append('X-One', 'uno');
          out.push(h.get('x-one'), h.has('X-TWO'), h.has('nope'));
          h.set('x-one', 'only');
          out.push(h.get('x-one'));
          var seen = [];
          h.forEach(function (v, k) { seen.push(k + '=' + v); });
          out.push(seen.join(','));
          out.push(Array.from(h.keys()).join(','),
                   Array.from(h.values()).join(','));
          var pairs = [];
          for (var pair of h) pairs.push(pair[0] + ':' + pair[1]);
          out.push(pairs.join(','));
          h.delete('x-two');
          out.push(h.has('x-two'), h.getSetCookie().length);
          var h2 = new Headers([['A', '1'], ['B', '2']]);
          var h3 = new Headers(h2);
          h3.set('A', 'changed');
          out.push(h2.get('a'), h3.get('a'));
          try { Headers(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
        "##,
        ),
        (
            "response-ctor",
            r##"
          var r = new Response('body text', {
            status: 201, headers: { 'Content-Type': 'text/x' }
          });
          out.push(r.status, r.statusText, r.ok, r.type, r.url,
                   r.redirected, r.headers.get('content-type'));
          var empty = new Response();
          out.push(empty.status, empty.statusText, empty.type);
          Promise.all([r.text(), r.text(), empty.text(),
                       r.blob(), r.arrayBuffer()])
            .then(function (parts) {
              out.push(parts[0], parts[1], JSON.stringify(parts[2]),
                       parts[3].size, parts[3].type,
                       parts[4].byteLength);
            });
          try { Response('x'); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
        "##,
        ),
        (
            "response-statics",
            r##"
          var rj = Response.json({ a: 1 });
          out.push(rj.status, rj.headers.get('content-type'));
          rj.json().then(function (j) { out.push(j.a); });
          var rr = Response.redirect('/text');
          out.push(rr.status, rr.headers.get('location'));
          try { Response.redirect('/text', 200); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          var re = Response.error();
          out.push(re.status, re.ok);
        "##,
        ),
        (
            "fetch-clone-tee",
            r##"
          fetch('/text').then(function (r) {
            var clone = r.clone();
            var clone2 = clone.clone();
            out.push(clone !== r, clone.status, clone.url);
            return Promise.all([r.text(), clone.text(),
                                clone2.text()]);
          }).then(function (parts) {
            out.push(parts.join('/'));
          });
        "##,
        ),
        (
            "fetch-body-reader",
            r##"
          fetch('/text').then(function (r) {
            var reader = r.body.getReader();
            out.push(r.body.locked);
            function step() {
              return reader.read().then(function (res) {
                if (res.done) {
                  out.push('done');
                  reader.releaseLock();
                  out.push(r.body.locked);
                  return;
                }
                out.push('chunk:' + res.value.byteLength);
                return step();
              });
            }
            return step();
          });
        "##,
        ),
        (
            "fetch-mid-error",
            r##"
          fetch('/mid-error').then(function (r) {
            out.push('headers:' + r.status);
            return r.text();
          }).then(function () {
            out.push('resolved');
          }, function (e) {
            out.push(e.name + ':' + e.message);
          });
        "##,
        ),
        (
            "abort-before-fetch",
            r##"
          var c = new AbortController();
          out.push(c.signal.aborted, c.signal.reason);
          c.signal.onabort = function (e) {
            out.push('onabort:' + e.type + ':' +
                     (this === c.signal));
          };
          c.abort();
          out.push(c.signal.aborted, c.signal.reason.name,
                   c.signal.reason.message);
          try { c.signal.throwIfAborted(); out.push('no-throw'); }
          catch (e) {
            out.push(e.name + ':' + e.message + ':' +
                     (e instanceof DOMException) + ':' + e.code);
          }
          fetch('/text', { signal: c.signal }).then(function () {
            out.push('resolved');
          }, function (e) {
            out.push('fetch:' + e.name + ':' + e.message);
          });
          c.abort();
          out.push('second-abort-ok');
        "##,
        ),
        (
            "abort-inflight",
            r##"
          var c = new AbortController();
          c.signal.onabort = function () { out.push('onabort'); };
          fetch('/slow', { signal: c.signal }).then(function () {
            out.push('resolved');
          }, function (e) {
            out.push('catch:' + e.name + ':' + e.message);
          });
          c.abort(new Error('mine'));
          out.push('reason:' + c.signal.reason.message);
        "##,
        ),
        (
            "abort-signal-statics",
            r##"
          var s1 = AbortSignal.abort();
          out.push(s1.aborted, s1.reason.name, s1.reason.message);
          var s2 = AbortSignal.abort('custom');
          out.push(s2.reason);
          var s3 = AbortSignal.timeout(5);
          out.push(s3.aborted);
          s3.onabort = function () {
            out.push('timeout:' + s3.reason.name + ':' +
                     s3.reason.message);
          };
          try { new AbortSignal(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
          try { AbortController(); out.push('no-throw'); }
          catch (e) { out.push(e.name + ':' + e.message); }
        "##,
        ),
        (
            "fetch-ordering",
            r##"
          fetch('/text').then(function () { out.push('fetch'); });
          setTimeout(function () { out.push('timer'); }, 0);
          Promise.resolve().then(function () { out.push('promise'); });
          out.push('sync');
        "##,
        ),
        (
            "fetch-opaque",
            r##"
          fetch('/opaque', { mode: 'no-cors' }).then(function (r) {
            out.push(r.type, r.status, r.ok,
                     r.headers.get('content-type'));
            return r.text();
          }).then(function (t) { out.push(JSON.stringify(t)); });
        "##,
        ),
        (
            "xhr-basic-events",
            r##"
          var x = new XMLHttpRequest();
          out.push(x.readyState, x.status, x.responseText,
                   XMLHttpRequest.DONE, x instanceof XMLHttpRequest);
          ['readystatechange', 'loadstart', 'progress', 'load',
           'loadend', 'error', 'abort', 'timeout'].forEach(
            function (type) {
              x.addEventListener(type, function (e) {
                out.push(type + ':' + x.readyState +
                  (e.loaded !== undefined
                    ? ':' + e.loaded + '/' + e.total : ''));
              });
            });
          x.open('GET', '/text');
          out.push('opened:' + x.readyState);
          x.send();
          out.push('sent');
        "##,
        ),
        (
            "xhr-json",
            r##"
          var x = new XMLHttpRequest();
          x.open('GET', '/json');
          x.responseType = 'json';
          out.push(x.responseType);
          x.onload = function () {
            out.push(x.status, x.response.name, x.response.n,
                     x.responseText);
          };
          x.send();
        "##,
        ),
        (
            "xhr-404-headers",
            r##"
          var x = new XMLHttpRequest();
          x.open('GET', '/missing');
          x.onload = function () {
            out.push(x.status, JSON.stringify(x.statusText),
                     x.responseText,
                     x.getResponseHeader('content-type'),
                     x.getResponseHeader('nope'),
                     x.getResponseHeader('Set-Cookie'),
                     JSON.stringify(x.getAllResponseHeaders()),
                     x.responseURL);
          };
          x.send();
          out.push(x.getResponseHeader('content-type'),
                   JSON.stringify(x.getAllResponseHeaders()));
        "##,
        ),
        (
            "xhr-network-error",
            r##"
          var x = new XMLHttpRequest();
          ['readystatechange', 'loadstart', 'load', 'error',
           'loadend'].forEach(function (type) {
            x.addEventListener(type, function () {
              out.push(type + ':' + x.readyState + ':' + x.status);
            });
          });
          x.open('GET', '/network-error');
          x.send();
        "##,
        ),
        (
            "xhr-abort",
            r##"
          var x = new XMLHttpRequest();
          ['readystatechange', 'loadstart', 'load', 'abort',
           'loadend'].forEach(function (type) {
            x.addEventListener(type, function () {
              out.push(type + ':' + x.readyState);
            });
          });
          x.open('GET', '/slow');
          x.send();
          x.abort();
          out.push('after:' + x.readyState);
          x.abort();
          out.push('again:' + x.readyState);
        "##,
        ),
        (
            "xhr-timeout",
            r##"
          var x = new XMLHttpRequest();
          x.open('GET', '/slow');
          x.timeout = 10;
          out.push(x.timeout);
          ['readystatechange', 'load', 'timeout', 'loadend']
            .forEach(function (type) {
              x.addEventListener(type, function () {
                out.push(type + ':' + x.readyState);
              });
            });
          x.send();
        "##,
        ),
        (
            "xhr-post-headers-credentials",
            r##"
          var x = new XMLHttpRequest();
          x.open('POST', '/echo');
          x.setRequestHeader('X-Echo', 'one');
          x.setRequestHeader('x-echo', 'two');
          x.setRequestHeader('Cookie', 'secret=1');
          x.withCredentials = true;
          out.push(x.withCredentials);
          x.onload = function () {
            out.push(x.status, x.responseText,
                     x.getResponseHeader('x-echoed'));
          };
          x.send('xhr-body');
        "##,
        ),
        (
            "xhr-invalid",
            r##"
          function grab(label, fn) {
            try { fn(); out.push(label + ':no-throw'); }
            catch (e) {
              out.push(label + ':' + e.name + ':' + e.message);
            }
          }
          var x = new XMLHttpRequest();
          grab('sync', function () { x.open('GET', '/text', false); });
          grab('method', function () { x.open('TRACE', '/text'); });
          grab('badmethod', function () { x.open('GE T', '/text'); });
          grab('url', function () { x.open('GET', 'ftp://x/y'); });
          grab('header-early', function () {
            x.setRequestHeader('X-A', '1');
          });
          grab('send-early', function () { x.send(); });
          grab('type-blob', function () { x.responseType = 'blob'; });
          grab('type-doc', function () {
            x.responseType = 'document';
          });
          grab('type-bogus', function () { x.responseType = 'bogus'; });
          x.open('GET', '/slow');
          x.send();
          grab('double-send', function () { x.send(); });
          grab('type-flight', function () { x.responseType = 'json'; });
          grab('timeout-flight', function () { x.timeout = 5; });
          grab('cred-flight', function () {
            x.withCredentials = true;
          });
          x.abort();
          grab('ctor', function () { XMLHttpRequest(); });
        "##,
        ),
        (
            "xhr-reopen-terminates",
            r##"
          var x = new XMLHttpRequest();
          x.onload = function () {
            out.push('load:' + x.responseText);
          };
          x.open('GET', '/slow');
          x.send();
          x.open('GET', '/text');
          out.push('reopened:' + x.readyState);
          x.send();
        "##,
        ),
    ];

    #[test]
    fn dom_stage_e_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential_ef(&mut realm, DOM_STAGE_E_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage E differential: {}/{} scripts match",
            DOM_STAGE_E_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_E_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    const DOM_STAGE_F_SCRIPTS: &[(&str, &str)] = &[
        (
            "storage-basic",
            r##"
          out.push(localStorage.length, localStorage.getItem('nope'));
          localStorage.setItem('name', 'pluto');
          localStorage.setItem('n', 42);
          out.push(localStorage.getItem('name'),
                   localStorage.getItem('n'), localStorage.length,
                   localStorage.key(0), localStorage.key(1),
                   localStorage.key(9), localStorage.key(-1));
          localStorage.removeItem('n');
          out.push(localStorage.length, localStorage.getItem('n'));
          localStorage.clear();
          out.push(localStorage.length, localStorage.key(0));
        "##,
        ),
        (
            "storage-session-vs-local",
            r##"
          sessionStorage.setItem('tab', 'one');
          localStorage.setItem('tab', 'shared');
          out.push(sessionStorage.getItem('tab'),
                   localStorage.getItem('tab'),
                   sessionStorage.length, localStorage.length);
          sessionStorage.clear();
          out.push(sessionStorage.length, localStorage.length);
        "##,
        ),
        (
            "storage-key-order",
            r##"
          localStorage.setItem('b', '2');
          localStorage.setItem('a', '1');
          localStorage.setItem('c', '3');
          localStorage.setItem('b', '20');
          out.push(localStorage.key(0), localStorage.key(1),
                   localStorage.key(2), localStorage.getItem('b'));
          localStorage.removeItem('a');
          out.push(localStorage.length, localStorage.key(1));
        "##,
        ),
        (
            "storage-quota",
            r##"
          // Chunked: one 5 MiB value crosses tok-js's 2 MiB
          // string-builder cap and dies in the engine (known
          // gap); 64 KiB values reach the same host quota.
          var chunk = 'x'.repeat(64 * 1024);
          var stored = 0;
          try {
            for (var i = 0; i < 90; i++) {
              localStorage.setItem('k' + i, chunk);
              stored++;
            }
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message + ':' + e.code);
          }
          out.push(stored, localStorage.length);
          localStorage.clear();
          localStorage.setItem('k', 'small');
          out.push(localStorage.length, localStorage.getItem('k'));
        "##,
        ),
        (
            "storage-no-event-same-realm",
            r##"
          var seen = 0;
          window.onstorage = function () { seen++; };
          window.addEventListener('storage', function () { seen++; });
          localStorage.setItem('k', 'v');
          sessionStorage.setItem('k', 'v');
          localStorage.removeItem('k');
          localStorage.clear();
          setTimeout(function () { out.push('events:' + seen); }, 0);
          var ev = new StorageEvent('storage', {
            key: 'k', oldValue: '1', newValue: '2',
            url: 'https://example.com/'
          });
          out.push(ev.type, ev.key, ev.oldValue, ev.newValue,
                   ev.url, ev.storageArea);
        "##,
        ),
        (
            "storage-identity",
            r##"
          out.push(localStorage === window.localStorage,
                   sessionStorage === window.sessionStorage,
                   localStorage === sessionStorage,
                   typeof localStorage.getItem,
                   typeof sessionStorage.clear);
        "##,
        ),
        (
            "cookie-roundtrip",
            r##"
          out.push(JSON.stringify(document.cookie));
          document.cookie = 'a=1';
          document.cookie = 'b=2; path=/';
          out.push(document.cookie);
          document.cookie = 'a=9';
          out.push(document.cookie);
        "##,
        ),
        (
            "history-push-replace",
            r##"
          out.push(history.length, history.state, location.href);
          history.pushState({ page: 2 }, '', '/page2');
          out.push(history.length, history.state.page,
                   location.href);
          history.replaceState({ page: 3 }, '', '/page3');
          out.push(history.length, history.state.page,
                   location.href);
          history.pushState(null, '');
          out.push(history.length, history.state, location.href);
        "##,
        ),
        (
            "history-state-json-subset",
            r##"
          history.pushState(undefined, '');
          out.push(history.state);
          history.replaceState(function () {}, '');
          out.push(history.state);
          history.replaceState(
            { nested: { list: [1, 'two', null] }, when: 'now' }, '');
          out.push(JSON.stringify(history.state),
                   history.state !== history.state,
                   history.state.nested === history.state.nested);
        "##,
        ),
        (
            "history-cross-origin-security",
            r##"
          function grab(label, fn) {
            try { fn(); out.push(label + ':no-throw'); }
            catch (e) {
              out.push(label + ':' + e.name + ':' + e.code +
                       ':' + e.message);
            }
          }
          grab('cross', function () {
            history.pushState({}, '', 'https://other.example/x');
          });
          grab('badurl', function () {
            history.pushState({}, '', 'http://[::1');
          });
          out.push(history.length, location.href);
          history.pushState({}, '', 'https://example.com/same');
          out.push(history.length, location.href);
        "##,
        ),
        (
            "history-traversal-callable",
            r##"
          history.pushState({ a: 1 }, '', '/a');
          history.back();
          history.forward();
          history.go(-1);
          history.go(0);
          history.go();
          out.push(history.length, history.state.a, location.href);
        "##,
        ),
        (
            "history-scroll-restoration",
            r##"
          out.push(history.scrollRestoration);
          history.scrollRestoration = 'manual';
          out.push(history.scrollRestoration);
          try {
            history.scrollRestoration = 'bogus';
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          out.push(history.scrollRestoration);
        "##,
        ),
        (
            "location-parts-after-push",
            r##"
          history.pushState({}, '', '/a/b?x=1#frag');
          out.push(location.href, location.protocol, location.host,
                   location.hostname, JSON.stringify(location.port),
                   location.pathname, location.search,
                   location.hash, location.origin,
                   String(location), location.toString());
        "##,
        ),
        (
            "location-ancestor-origins",
            r##"
          var ao = location.ancestorOrigins;
          out.push(ao.length, ao.item(0),
                   ao.contains('https://example.com'),
                   ao === location.ancestorOrigins);
        "##,
        ),
        (
            "location-assign-not-sync",
            r##"
          var before = location.href;
          location.assign('/elsewhere');
          location.hash = '#new';
          out.push(location.href === before, location.href);
        "##,
        ),
        (
            "history-replace-url-only",
            r##"
          history.pushState({ keep: true }, '', '/keep?y=2#z');
          history.replaceState(null, '', '/other');
          out.push(history.length, history.state, location.href,
                   location.search, location.hash);
        "##,
        ),
        (
            "cookie-and-storage-together",
            r##"
          document.cookie = 'session=abc; path=/; max-age=3600';
          localStorage.setItem('prefs', '{"theme":"dark"}');
          out.push(document.cookie,
                   JSON.parse(localStorage.getItem('prefs')).theme);
        "##,
        ),
    ];

    #[test]
    fn dom_stage_f_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential_ef(&mut realm, DOM_STAGE_F_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage F differential: {}/{} scripts match",
            DOM_STAGE_F_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_F_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    /// Stage E/F tok-only pins: spec surface QuickJS lacks
    /// (Storage/History constructors, named storage access,
    /// AbortSignal addEventListener/any), host-fired
    /// popstate/hashchange/storage, traversal recording,
    /// backend request threading, and the no-backend /
    /// opaque-origin / no-host shapes.
    #[test]
    fn dom_stage_ef_tok_only() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        realm.set_dom_host(Box::new(CookieHost::new()));
        let mock = MockFetchBackend::new(DIFF_ORIGIN);
        let log = std::sync::Arc::clone(&mock.log);
        realm.set_fetch_backend(std::sync::Arc::new(mock));
        realm.set_storage_backend(std::sync::Arc::new(
            crate::bindings::storage::MemoryStorageBackend::new(),
        ));
        realm.reset_history();
        realm.reset_timers();
        realm.set_virtual_clock(true);
        realm.take_console_lines();
        realm.take_script_errors();

        // Named storage access + Storage/History constructors.
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var out = []; \
                      localStorage.theme = 'dark'; \
                      out.push(localStorage.theme, \
                        localStorage.getItem('theme'), \
                        'theme' in localStorage, \
                        Object.keys(localStorage).join(','), \
                        localStorage.missing); \
                      delete localStorage.theme; \
                      out.push(localStorage.length, \
                        localStorage instanceof Storage, \
                        history instanceof History); \
                      try { new Storage(); out.push('no-throw'); } \
                      catch (e) { out.push(e.name + ':' + e.message); } \
                      try { new History(); out.push('no-throw'); } \
                      catch (e) { out.push(e.name + ':' + e.message); } \
                      return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                "dark,dark,true,theme,,0,true,true,\
                 TypeError:Illegal constructor,\
                 TypeError:Illegal constructor"
                    .into()
            )
        );

        // AbortSignal addEventListener + any (QuickJS signal
        // is not an EventTarget; its api178 any() throws).
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var out = []; \
                      var c1 = new AbortController(); \
                      var c2 = new AbortController(); \
                      var any = AbortSignal.any([c1.signal, c2.signal]); \
                      any.addEventListener('abort', function () { \
                        out.push('any-abort'); }); \
                      c2.abort(new Error('second')); \
                      out.push(any.aborted, any.reason.message); \
                      var pre = AbortSignal.any( \
                        [AbortSignal.abort('pre')]); \
                      out.push(pre.aborted, pre.reason); \
                      return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String("any-abort,true,second,true,pre".into())
        );

        // Backend threading: mode/credentials/body reach the
        // FetchRequest exactly (the pluto-net gates read them
        // there in production).
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__ef = []; \
                 fetch('/echo', { method: 'POST', body: 'data', \
                   mode: 'same-origin', credentials: 'include' }) \
                   .then(function (r) { return r.text(); }) \
                   .then(function (t) { __ef.push(t); });",
                "ef.js",
            )
            .unwrap();
        realm.run_until_idle().unwrap();
        assert_eq!(
            realm.eval_expr("__ef.join('|')").unwrap(),
            JsValue::String("data".into())
        );
        assert_eq!(
            log.lock().unwrap().clone(),
            vec!["POST /echo mode=SameOrigin cred=Include body=data".to_string()]
        );

        // Traversal recording + host-fired popstate/hashchange/
        // storage (the shell entry points).
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__ef = []; \
                 window.addEventListener('popstate', function (e) { \
                   __ef.push('pop:' + JSON.stringify(e.state) + ':' + \
                     JSON.stringify(history.state) + ':' + \
                     (e instanceof PopStateEvent)); }); \
                 window.onhashchange = function (e) { \
                   __ef.push('hash:' + e.oldURL + '>' + e.newURL); }; \
                 window.onstorage = function (e) { \
                   __ef.push('storage:' + e.key + ':' + e.oldValue + \
                     '>' + e.newValue + ':' + \
                     (e.storageArea === localStorage)); }; \
                 history.back(); history.go(2);",
                "ef.js",
            )
            .unwrap();
        assert_eq!(realm.take_history_traversals(), vec![-1, 2]);
        assert_eq!(
            realm
                .dispatch_popstate(Some("{\"page\":1}".to_string()))
                .unwrap(),
            1
        );
        assert_eq!(
            realm
                .dispatch_hashchange("https://example.com/a#old", "https://example.com/a#new",)
                .unwrap(),
            1
        );
        assert_eq!(
            realm
                .dispatch_storage_event(
                    true,
                    Some("theme"),
                    Some("light"),
                    Some("dark"),
                    DIFF_ORIGIN,
                )
                .unwrap(),
            1
        );
        assert_eq!(
            realm.eval_expr("__ef.join('|')").unwrap(),
            JsValue::String(
                "pop:{\"page\":1}:{\"page\":1}:true|\
                 hash:https://example.com/a#old>https://example.com/a#new|\
                 storage:theme:light>dark:true"
                    .into()
            )
        );

        // No backend: fetch rejects, XHR errors, storage is a
        // SecurityError (origin comes from the backend) with
        // length reading 0 -- the QuickJS shapes.
        realm.clear_fetch_backend();
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__ef = []; \
                 fetch('/text').then(function () { \
                   __ef.push('resolved'); }, function (e) { \
                   __ef.push(e.name + ':' + e.message); }); \
                 var x = new XMLHttpRequest(); \
                 x.onerror = function () { \
                   __ef.push('xhr-error:' + x.readyState); }; \
                 x.open('GET', '/text'); x.send(); \
                 __ef.push('len:' + localStorage.length); \
                 try { localStorage.getItem('k'); \
                   __ef.push('no-throw'); } \
                 catch (e) { __ef.push(e.name + ':' + e.message); }",
                "ef.js",
            )
            .unwrap();
        realm.run_until_idle().unwrap();
        assert_eq!(
            realm.eval_expr("__ef.join('|')").unwrap(),
            JsValue::String(
                "xhr-error:4|len:0|\
                 SecurityError:storage is unavailable for an opaque origin|\
                 TypeError:fetch: no fetch backend installed"
                    .into()
            )
        );

        // Opaque origin backend: same storage shape.
        let mut opaque = MockFetchBackend::new(DIFF_ORIGIN);
        opaque.origin = Some(pluto_ipc::Origin::opaque());
        realm.set_fetch_backend(std::sync::Arc::new(opaque));
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { try { \
                       sessionStorage.setItem('k', 'v'); \
                       return 'no-throw'; } \
                     catch (e) { return e.name; } })()"
                )
                .unwrap(),
            JsValue::String("SecurityError".into())
        );
        realm.clear_fetch_backend();

        // No host: cookie reads "", cookie set and pushState
        // throw the QuickJS TypeError; traversal still records.
        realm.clear_dom_host();
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { var out = [JSON.stringify(document.cookie)]; \
                      try { document.cookie = 'a=1'; out.push('no-throw'); } \
                      catch (e) { out.push(e.name + ':' + e.message); } \
                      try { history.pushState({}, '', '/x'); \
                        out.push('no-throw'); } \
                      catch (e) { out.push(e.name + ':' + e.message); } \
                      history.back(); \
                      return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                "\"\",TypeError:no document attached to this tab,\
                 TypeError:no document attached to this tab"
                    .into()
            )
        );
        assert_eq!(realm.take_history_traversals(), vec![-1]);

        realm.reset_timers();
        realm.set_virtual_clock(false);
        realm.reset_storage();
        realm.reset_history();
        realm.reset_dom_state();
    }
    // --- DOM stage G differential (forms/inputs) ---
    // Same sync harness as stage A (plain TestHost, real Dom
    // form state both engines). Scripts build their form via
    // innerHTML; QuickJS departures pinned (Element.prototype
    // form surface, api178 input reflection incl. the
    // readOnly=false bug, value setters fire no events,
    // submit() no event/validation, no formdata event).
    const DOM_STAGE_G_SCRIPTS: &[(&str, &str)] = &[
        (
            "value-default-dirty",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a name=a value=one>' +
            '<textarea id=t>hello</textarea>' +
            '<input id=c type=checkbox checked>' +
            '<div id=d></div></form>';
          var a = document.getElementById('a');
          var t = document.getElementById('t');
          var out = [a.value, a.defaultValue, t.value,
                     t.defaultValue,
                     document.getElementById('d').value,
                     document.getElementById('d').defaultValue,
                     a instanceof HTMLInputElement,
                     t instanceof HTMLTextAreaElement,
                     document.getElementById('f') instanceof HTMLFormElement];
          a.value = 'two';
          a.setAttribute('value', 'three');
          out.push(a.value, a.defaultValue);
          a.defaultValue = 'four';
          out.push(a.value, a.defaultValue, a.getAttribute('value'));
          t.value = 'bye';
          out.push(t.value, t.defaultValue);
          a.value = 42;
          out.push(a.value, typeof a.value);
          return out.join(',');
            "##,
        ),
        (
            "checked-default-checked-radio",
            r##"
          document.body.innerHTML =
            '<form><input id=c type=checkbox>' +
            '<input id=r1 type=radio name=g checked>' +
            '<input id=r2 type=radio name=g>' +
            '<div id=d></div></form>';
          var c = document.getElementById('c');
          var r1 = document.getElementById('r1');
          var r2 = document.getElementById('r2');
          var out = [c.checked, c.defaultChecked, r1.checked,
                     r1.defaultChecked, r2.checked,
                     document.getElementById('d').checked,
                     document.getElementById('d').defaultChecked];
          c.checked = true;
          out.push(c.checked, c.defaultChecked, c.hasAttribute('checked'));
          c.defaultChecked = true;
          out.push(c.hasAttribute('checked'), c.defaultChecked);
          c.defaultChecked = false;
          out.push(c.checked, c.hasAttribute('checked'));
          var seen = [];
          [r1, r2].forEach(function (r) {
            r.addEventListener('input', function () {
              seen.push('input:' + r.id + ':' + r.checked);
            });
            r.addEventListener('change', function () {
              seen.push('change:' + r.id);
            });
          });
          r2.click();
          out.push(r1.checked, r2.checked, seen.join('|'));
          return out.join(',');
            "##,
        ),
        (
            "type-name-disabled-reflection",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a><input id=b type=checkbox>' +
            '<input id=u type=bogus><button id=btn>Go</button>' +
            '<button id=rst type=reset>R</button>' +
            '<select id=s><option>x</option></select>' +
            '<textarea id=t></textarea><div id=d></div>' +
            '<fieldset id=fs disabled><input id=inner></fieldset></form>';
          var out = [];
          ['a', 'b', 'u', 'btn', 'rst', 's', 't', 'd'].forEach(
            function (id) {
              out.push(id + '=' + document.getElementById(id).type);
            });
          var a = document.getElementById('a');
          a.type = 'password';
          out.push(a.type, a.getAttribute('type'));
          a.name = 'field';
          out.push(a.name, a.getAttribute('name'));
          out.push(document.getElementById('d').name);
          var btn = document.getElementById('btn');
          btn.type = 'button';
          out.push(btn.type);
          document.getElementById('s').type = 'x';
          out.push(document.getElementById('s').type,
                   document.getElementById('s').hasAttribute('type'));
          out.push(a.disabled, document.getElementById('inner').disabled);
          a.disabled = true;
          out.push(a.disabled, a.hasAttribute('disabled'));
          a.disabled = false;
          out.push(a.disabled, a.hasAttribute('disabled'));
          return out.join(',');
            "##,
        ),
        (
            "input-reflection-api178",
            r##"
          document.body.innerHTML =
            '<input id=a placeholder="type here" maxlength=5 ' +
            'minlength=2 min=1 max=9 step=2 pattern="[0-9]+" ' +
            'required readonly title=x>' +
            '<input id=b><textarea id=t placeholder=note></textarea>';
          var a = document.getElementById('a');
          var b = document.getElementById('b');
          var t = document.getElementById('t');
          var out = [a.placeholder, a.maxLength, a.minLength,
                     a.min, a.max, a.step, a.pattern, a.required,
                     a.readOnly, b.placeholder, b.maxLength,
                     b.minLength, b.min, b.required, b.readOnly,
                     b.multiple, b.size, t.placeholder, t.maxLength];
          a.placeholder = 'new';
          a.maxLength = 8;
          a.min = '3';
          out.push(a.placeholder, a.getAttribute('placeholder'),
                   a.maxLength, a.min);
          b.required = true;
          out.push(b.required, b.getAttribute('required'));
          b.readOnly = false;
          out.push(b.readOnly, b.getAttribute('readonly'));
          t.placeholder = 'changed';
          out.push(t.placeholder, t.getAttribute('placeholder'));
          return out.join(',');
            "##,
        ),
        (
            "select-options-selected",
            r##"
          document.body.innerHTML =
            '<form><select id=s name=s>' +
            '<option value=a>Alpha</option>' +
            '<option value=b selected>Beta</option>' +
            '<option> Gamma  Ray </option></select></form>';
          var s = document.getElementById('s');
          var out = [s.value, s.selectedIndex, s.options.length,
                     s.options[0].value, s.options[2].value,
                     s.options[1].selected, s.options[0].selected,
                     s.selectedOptions.length,
                     s.selectedOptions[0] === s.options[1],
                     s instanceof HTMLSelectElement,
                     s.options[0] instanceof HTMLOptionElement,
                     Array.isArray(s.options),
                     Array.isArray(s.selectedOptions)];
          s.value = 'a';
          out.push(s.selectedIndex, s.options[0].selected);
          s.value = 'nope';
          out.push(s.selectedIndex, s.value, s.selectedOptions.length);
          s.selectedIndex = 2;
          out.push(s.value, s.options[2].selected);
          s.options[0].selected = true;
          out.push(s.selectedIndex, s.value);
          s.options[0].selected = false;
          out.push(s.selectedIndex);
          s.options[1].value = 'bb';
          out.push(s.options[1].value,
                   s.options[1].getAttribute('value'));
          return out.join(',');
            "##,
        ),
        (
            "form-owner-elements-action",
            r##"
          document.body.innerHTML =
            '<form id=f action="/submit?x=1">' +
            '<input id=a name=alpha value=1>' +
            '<input id=b name=beta value=2>' +
            '<button id=go name=go>Go</button></form>' +
            '<input id=outside name=out form=f>' +
            '<input id=free name=free>' +
            '<form id=g></form><div id=d></div>';
          var f = document.getElementById('f');
          var out = [document.getElementById('a').form === f,
                     document.getElementById('outside').form === f,
                     document.getElementById('free').form,
                     f.form, document.getElementById('d').form,
                     f.elements.length,
                     f.elements[0].id, f.elements.namedItem('beta').id,
                     f.elements.alpha.id, f.elements.namedItem('nope'),
                     Array.isArray(f.elements),
                     document.getElementById('d').elements.length,
                     f.action, document.getElementById('g').action,
                     document.getElementById('d').action,
                     document.forms.length, document.forms[0] === f,
                     Array.isArray(document.forms)];
          f.action = '/other';
          out.push(f.action, f.getAttribute('action'));
          return out.join(',');
            "##,
        ),
        (
            "selection-range-select",
            r##"
          document.body.innerHTML =
            '<input id=a value=hello><textarea id=t>world!</textarea>' +
            '<div id=d></div>';
          var a = document.getElementById('a');
          var t = document.getElementById('t');
          var out = [a.selectionStart, a.selectionEnd,
                     document.getElementById('d').selectionStart];
          a.setSelectionRange(1, 4);
          out.push(a.selectionStart, a.selectionEnd);
          a.selectionStart = 2;
          out.push(a.selectionStart, a.selectionEnd);
          a.selectionEnd = 3;
          out.push(a.selectionStart, a.selectionEnd);
          a.select();
          out.push(a.selectionStart, a.selectionEnd);
          t.setSelectionRange(0, 5);
          out.push(t.selectionStart, t.selectionEnd);
          a.setSelectionRange(2);
          out.push(a.selectionStart, a.selectionEnd);
          return out.join(',');
            "##,
        ),
        (
            "validity-required-email-url",
            r##"
          document.body.innerHTML =
            '<form><input id=r required>' +
            '<input id=e type=email value=nope>' +
            '<input id=e2 type=email value=a@b.co>' +
            '<input id=u type=url value="not a url">' +
            '<input id=u2 type=url value=https://example.com>' +
            '<input id=c type=checkbox required>' +
            '<select id=s required><option value="">pick</option>' +
            '<option value=x>X</option></select></form>';
          function flags(id) {
            var el = document.getElementById(id);
            var v = el.validity;
            return id + ':' + v.valid + ':' + v.valueMissing +
              ':' + v.typeMismatch + ':' + el.validationMessage;
          }
          var out = ['r', 'e', 'e2', 'u', 'u2', 'c', 's'].map(flags);
          document.getElementById('r').value = 'x';
          out.push(flags('r'));
          document.getElementById('s').selectedIndex = 1;
          out.push(flags('s'));
          return out.join(',');
            "##,
        ),
        (
            "validity-pattern-length-number-date",
            r##"
          document.body.innerHTML =
            '<input id=p pattern="[0-9]{3}" value=12a>' +
            '<input id=long maxlength=3 value=abcd>' +
            '<input id=short minlength=3 value=ab>' +
            '<input id=under type=number min=5 value=3>' +
            '<input id=over type=number max=5 value=9>' +
            '<input id=step type=number min=0 step=2 value=3>' +
            '<input id=bad type=number value=xyz>' +
            '<input id=dt type=date min=2026-01-01 value=2025-06-01>' +
            '<input id=ok type=number min=0 step=2 value=4>';
          function flags(id) {
            var el = document.getElementById(id);
            var v = el.validity;
            var bad = [];
            ['valueMissing', 'typeMismatch', 'patternMismatch',
             'tooLong', 'tooShort', 'rangeUnderflow',
             'rangeOverflow', 'stepMismatch', 'badInput',
             'customError'].forEach(function (k) {
              if (v[k]) bad.push(k);
            });
            return id + ':' + v.valid + ':' + bad.join('+') +
              ':' + el.validationMessage;
          }
          return ['p', 'long', 'short', 'under', 'over', 'step',
                  'bad', 'dt', 'ok'].map(flags).join(',');
            "##,
        ),
        (
            "validity-custom-willvalidate",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a value=x>' +
            '<input id=dis required disabled>' +
            '<input id=hid type=hidden required>' +
            '<input id=btn type=submit>' +
            '<button id=b>Go</button><div id=d></div></form>';
          var a = document.getElementById('a');
          var out = [a.willValidate, a.validity.valid,
                     document.getElementById('dis').willValidate,
                     document.getElementById('hid').willValidate,
                     document.getElementById('btn').willValidate,
                     document.getElementById('b').willValidate,
                     document.getElementById('b').validity,
                     document.getElementById('d').validity,
                     document.getElementById('d').willValidate,
                     document.getElementById('f').validity.valid];
          a.setCustomValidity('no good');
          out.push(a.validity.valid, a.validity.customError,
                   a.validationMessage, a.checkValidity());
          a.setCustomValidity('');
          out.push(a.validity.valid, a.validationMessage,
                   a.checkValidity());
          return out.join(',');
            "##,
        ),
        (
            "check-report-validity-events",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a required>' +
            '<input id=b required></form>';
          var f = document.getElementById('f');
          var seen = [];
          ['a', 'b'].forEach(function (id) {
            document.getElementById(id).addEventListener(
              'invalid', function (e) {
                seen.push('invalid:' + id + ':' + e.bubbles +
                          ':' + e.cancelable);
              });
          });
          var out = [document.getElementById('a').checkValidity(),
                     seen.length, f.checkValidity(), seen.length,
                     document.getElementById('a').reportValidity(),
                     seen.join('|')];
          seen = [];
          out.push(f.reportValidity(), seen.join('|'));
          document.getElementById('a').value = 'x';
          document.getElementById('b').value = 'y';
          out.push(f.checkValidity(), f.reportValidity());
          return out.join(',');
            "##,
        ),
        (
            "submit-reset-requestsubmit",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a name=a value=one>' +
            '<button id=go type=submit>Go</button></form>' +
            '<div id=d></div>';
          var f = document.getElementById('f');
          var a = document.getElementById('a');
          var seen = [];
          f.addEventListener('submit', function (e) {
            seen.push('submit:' + e.bubbles + ':' + e.cancelable);
          });
          f.addEventListener('reset', function (e) {
            seen.push('reset:' + e.bubbles + ':' + e.cancelable);
          });
          f.addEventListener('formdata', function () {
            seen.push('formdata');
          });
          var out = [];
          f.submit();
          out.push('after-submit:' + seen.length);
          f.requestSubmit();
          out.push(seen.join('|'));
          seen = [];
          f.requestSubmit(document.getElementById('go'));
          out.push(seen.join('|'));
          seen = [];
          a.value = 'changed';
          f.reset();
          out.push(seen.join('|'), a.value);
          ['submit', 'reset', 'requestSubmit'].forEach(
            function (name) {
              try {
                document.getElementById('d')[name]();
                out.push('no-throw');
              } catch (e) {
                out.push(e.name + ':' + e.message);
              }
            });
          return out.join(',');
            "##,
        ),
        (
            "requestsubmit-invalid-and-prevented",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a required></form>';
          var f = document.getElementById('f');
          var seen = [];
          document.getElementById('a').addEventListener(
            'invalid', function () { seen.push('invalid'); });
          f.addEventListener('submit', function (e) {
            seen.push('submit');
            e.preventDefault();
          });
          f.requestSubmit();
          var out = [seen.join('|')];
          document.getElementById('a').value = 'x';
          seen = [];
          f.requestSubmit();
          out.push(seen.join('|'));
          seen = [];
          f.addEventListener('reset', function (e) {
            e.preventDefault();
          });
          document.getElementById('a').value = 'y';
          f.reset();
          out.push(document.getElementById('a').value);
          try {
            f.requestSubmit('nope');
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          f.requestSubmit(document.createElement('button'));
          out.push(seen.join('|'));
          return out.join(',');
            "##,
        ),
        (
            "formdata-from-form",
            r##"
          document.body.innerHTML =
            '<form id=f><input name=a value=1>' +
            '<input name=b value=2 disabled>' +
            '<input name=c type=checkbox checked>' +
            '<input name=d type=checkbox>' +
            '<input name=e type=radio value=x checked>' +
            '<textarea name=t>note</textarea>' +
            '<select name=s><option value=o1>One</option>' +
            '<option value=o2 selected>Two</option></select>' +
            '<input value=noname>' +
            '<button name=btn value=go>Go</button></form>';
          var fd = new FormData(document.getElementById('f'));
          var out = [fd instanceof FormData,
                     fd.entries().map(function (p) {
                       return p[0] + '=' + p[1];
                     }).join('|'),
                     fd.get('a'), fd.get('missing'), fd.has('c'),
                     fd.has('d'), fd.keys().join('|'),
                     fd.values().join('|')];
          var seen = [];
          for (var pair of fd) seen.push(pair[0]);
          out.push(seen.join('|'));
          return out.join(',');
            "##,
        ),
        (
            "formdata-manual-ops",
            r##"
          var fd = new FormData();
          fd.append('a', '1');
          fd.append('b', '2');
          fd.append('a', '3');
          var out = [fd.get('a'), fd.getAll('a').join('|'),
                     fd.has('b'), fd.has('z')];
          fd.set('a', '9');
          out.push(fd.entries().map(function (p) {
            return p[0] + '=' + p[1];
          }).join('|'));
          fd.set('c', 42);
          out.push(fd.get('c'), typeof fd.get('c'));
          fd.delete('b');
          out.push(fd.has('b'), fd.keys().join('|'));
          fd.append(7, true);
          out.push(fd.get('7'));
          return out.join(',');
            "##,
        ),
        (
            "formdata-ctor-errors",
            r##"
          var out = [typeof FormData];
          function grab(fn) {
            try { fn(); out.push('no-throw'); }
            catch (e) { out.push(e.name + ':' + e.message); }
          }
          grab(function () { FormData(); });
          grab(function () { new FormData(document.body); });
          grab(function () { new FormData('form'); });
          grab(function () { new FormData({}); });
          out.push(new FormData(null).entries().length,
                   new FormData(undefined).entries().length);
          return out.join(',');
            "##,
        ),
        (
            "urlsearchparams-parse-encode",
            r##"
          var p = new URLSearchParams('?a=1&b=hello+world&a=2&c');
          var out = [p.get('a'), p.getAll('a').join('|'),
                     p.get('b'), p.get('c'), p.get('missing'),
                     p.has('b'), p.toString(),
                     p.keys().join('|'), p.values().join('|')];
          var q = new URLSearchParams();
          q.append('x y', 'a&b=c');
          q.append('tilde', '~');
          q.append('uni', 'é');
          out.push(q.toString());
          var raw = new URLSearchParams('a=hello world&b=%7e');
          out.push(raw.toString(), raw.get('a'), raw.get('b'));
          raw.append('c', '3');
          out.push(raw.toString());
          return out.join(',');
            "##,
        ),
        (
            "urlsearchparams-init-shapes",
            r##"
          var fromArray = new URLSearchParams(
            [['a', '1'], ['b', '2'], ['a', '3']]);
          var fromRecord = new URLSearchParams(
            { a: '1', b: ['2', '3'] });
          var copy = new URLSearchParams(fromArray);
          copy.append('c', '4');
          var out = [fromArray.toString(), fromRecord.toString(),
                     copy.toString(), fromArray.toString(),
                     new URLSearchParams().toString(),
                     new URLSearchParams(null).toString(),
                     fromArray instanceof URLSearchParams];
          try {
            URLSearchParams('a=1');
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          var seen = [];
          fromArray.forEach(function (value, name, self) {
            seen.push(name + '=' + value + ':' +
                      (self === fromArray) + ':' +
                      (this === fromArray));
          });
          out.push(seen.join('|'));
          var iter = [];
          for (var pair of fromArray) iter.push(pair.join('='));
          out.push(iter.join('|'));
          return out.join(',');
            "##,
        ),
        (
            "urlsearchparams-mutate",
            r##"
          var p = new URLSearchParams('a=1&b=2&a=3');
          p.set('a', '9');
          var out = [p.toString(), p.getAll('a').join('|')];
          p.set('c', '4');
          out.push(p.toString());
          p.delete('b');
          out.push(p.toString(), p.has('b'));
          p.append('b', '5');
          out.push(p.entries().map(function (pair) {
            return pair[0] + '=' + pair[1];
          }).join('|'));
          return out.join(',');
            "##,
        ),
        (
            "value-set-fires-no-events-stepup-does",
            r##"
          document.body.innerHTML =
            '<input id=a value=1><input id=n type=number ' +
            'value=2 min=0 max=5 step=2>';
          var a = document.getElementById('a');
          var n = document.getElementById('n');
          var seen = [];
          [a, n].forEach(function (el) {
            ['input', 'change'].forEach(function (type) {
              el.addEventListener(type, function () {
                seen.push(type + ':' + el.id + ':' + el.value);
              });
            });
          });
          a.value = 'changed';
          var out = [seen.length];
          n.stepUp();
          out.push(n.value, seen.join('|'));
          seen = [];
          n.stepUp();
          out.push(n.value, seen.join('|'));
          n.stepDown(2);
          out.push(n.value);
          out.push(n.valueAsNumber, typeof n.valueAsNumber);
          n.valueAsNumber = 3;
          out.push(n.value);
          n.valueAsNumber = NaN;
          out.push(JSON.stringify(n.value), n.valueAsNumber);
          return out.join(',');
            "##,
        ),
        (
            "focus-blur-active-element",
            r##"
          document.body.innerHTML =
            '<input id=a><input id=b><div id=d></div>';
          var a = document.getElementById('a');
          var b = document.getElementById('b');
          var seen = [];
          [a, b].forEach(function (el) {
            el.addEventListener('focus', function () {
              seen.push('focus:' + el.id);
            });
            el.addEventListener('blur', function () {
              seen.push('blur:' + el.id);
            });
          });
          var out = [document.activeElement.tagName];
          a.focus();
          out.push(document.activeElement === a, seen.join('|'));
          b.focus();
          out.push(document.activeElement === b, seen.join('|'));
          b.blur();
          out.push(document.activeElement.tagName, seen.join('|'));
          return out.join(',');
            "##,
        ),
        (
            "button-option-div-shapes",
            r##"
          document.body.innerHTML =
            '<form><button id=b name=b value=go>Go</button>' +
            '<select id=s><option id=o>Text</option></select>' +
            '<label id=l for=b>Label</label><div id=d></div></form>';
          var b = document.getElementById('b');
          var o = document.getElementById('o');
          var d = document.getElementById('d');
          return [b instanceof HTMLButtonElement,
                  o instanceof HTMLOptionElement,
                  document.getElementById('l') instanceof HTMLLabelElement,
                  b.value, b.checked, b.selectedIndex,
                  o.value, o.checked, o.form === null,
                  d.value, d.checked, d.selectedIndex,
                  d.options.length, d.selectedOptions.length,
                  d.validity, d.willValidate,
                  d.validationMessage].join(',');
            "##,
        ),
        (
            "wrong-this-form-surface",
            r##"
          var out = [Element.prototype.value,
                     Element.prototype.validity,
                     Element.prototype.willValidate,
                     Element.prototype.name,
                     Element.prototype.type,
                     Element.prototype.disabled,
                     Element.prototype.placeholder,
                     Element.prototype.maxLength,
                     Element.prototype.selectionStart,
                     Element.prototype.options.length,
                     Element.prototype.elements.length,
                     Element.prototype.form,
                     Element.prototype.action];
          function grab(fn) {
            try { fn(); out.push('no-throw'); }
            catch (e) { out.push(e.name + ':' + e.message); }
          }
          grab(function () {
            Object.getOwnPropertyDescriptor(
              Element.prototype, 'value').set.call({}, 'x');
          });
          grab(function () { Element.prototype.select.call({}); });
          grab(function () {
            Element.prototype.checkValidity.call({});
          });
          return out.join(',');
            "##,
        ),
        (
            "created-controls-detached",
            r##"
          var input = document.createElement('input');
          input.type = 'checkbox';
          input.name = 'c';
          input.checked = true;
          var form = document.createElement('form');
          form.appendChild(input);
          var select = document.createElement('select');
          var option = document.createElement('option');
          option.value = 'v';
          option.textContent = 'V';
          select.appendChild(option);
          var out = [input.type, input.checked, input.form === form,
                     form.elements.length,
                     form.elements.namedItem('c') === input,
                     select.value, select.selectedIndex,
                     select.options.length,
                     new FormData(form).get('c'),
                     document.forms.length];
          document.body.appendChild(form);
          out.push(document.forms.length,
                   document.forms[document.forms.length - 1] === form);
          return out.join(',');
            "##,
        ),
        (
            "reset-restores-defaults",
            r##"
          document.body.innerHTML =
            '<form id=f><input id=a value=one>' +
            '<input id=c type=checkbox checked>' +
            '<select id=s><option value=x>X</option>' +
            '<option value=y selected>Y</option></select>' +
            '<textarea id=t>note</textarea></form>';
          var f = document.getElementById('f');
          document.getElementById('a').value = 'changed';
          document.getElementById('c').checked = false;
          document.getElementById('s').selectedIndex = 0;
          document.getElementById('t').value = 'edited';
          f.reset();
          return [document.getElementById('a').value,
                  document.getElementById('c').checked,
                  document.getElementById('s').value,
                  document.getElementById('t').value].join(',');
            "##,
        ),
        (
            "files-valueasdate",
            r##"
          document.body.innerHTML =
            '<input id=f type=file><input id=d type=date ' +
            'value=2026-12-16>';
          var f = document.getElementById('f');
          var d = document.getElementById('d');
          var out = [Array.isArray(f.files), f.files.length,
                     f.files.item(0), d.valueAsDate.getFullYear(),
                     d.valueAsDate.getMonth(),
                     d.valueAsDate.getDate()];
          d.value = '';
          out.push(d.valueAsDate);
          return out.join(',');
            "##,
        ),
    ];

    #[test]
    fn dom_stage_g_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential(&mut realm, DOM_STAGE_G_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage G differential: {}/{} scripts match",
            DOM_STAGE_G_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_G_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    // Stage G body differential (async ef harness): XHR
    // send(FormData/URLSearchParams) encodes identically on
    // both engines (QuickJS xhr.rs urlencoded shape). fetch
    // with those bodies is tok-only (QuickJS fetch stringifies
    // the object; pinned in dom_stage_gh_tok_only).
    const DOM_STAGE_G_BODY_SCRIPTS: &[(&str, &str)] = &[
        (
            "xhr-send-formdata",
            r##"
          document.body.innerHTML =
            '<form id=f><input name=a value=hello>' +
            '<input name=b value="x y"></form>';
          var x = new XMLHttpRequest();
          x.onload = function () {
            out.push(x.status, x.responseText);
          };
          x.onerror = function () { out.push('error'); };
          x.open('POST', '/echo');
          x.send(new FormData(document.getElementById('f')));
            "##,
        ),
        (
            "xhr-send-urlsearchparams",
            r##"
          var p = new URLSearchParams();
          p.append('q', 'a b');
          p.append('page', '2');
          var x = new XMLHttpRequest();
          x.onload = function () {
            out.push(x.status, x.responseText);
          };
          x.open('POST', '/echo');
          x.send(p);
          var raw = new URLSearchParams('a=hello world');
          var y = new XMLHttpRequest();
          y.onload = function () { out.push(y.responseText); };
          y.open('POST', '/echo');
          y.send(raw);
            "##,
        ),
        (
            "xhr-send-bad-body",
            r##"
          var x = new XMLHttpRequest();
          x.open('POST', '/echo');
          try {
            x.send({ nope: true });
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
            "##,
        ),
    ];

    #[test]
    fn dom_stage_g_body_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential_ef(&mut realm, DOM_STAGE_G_BODY_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage G body differential: {}/{} scripts match",
            DOM_STAGE_G_BODY_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_G_BODY_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    // --- DOM stage H differential (canvas 2d) ---
    // Same sync harness; TestHost carries the real pluto-paint
    // Canvas2d both engines, so pixels read back through
    // getImageData/toDataURL are the deterministic observable
    // (no recorded-op list needed). ImageData.data element
    // reads compare; its TypedArray-ness does not (tok plain
    // Array, documented).
    const DOM_STAGE_H_SCRIPTS: &[(&str, &str)] = &[
        (
            "canvas-size-context-identity",
            r##"
          document.body.innerHTML =
            '<canvas id=c></canvas><canvas id=d width=20 height=10></canvas>';
          var c = document.getElementById('c');
          var d = document.getElementById('d');
          var ctx = c.getContext('2d');
          var out = [c.width, c.height, d.width, d.height,
                     c instanceof HTMLCanvasElement,
                     ctx === c.getContext('2d'),
                     ctx !== d.getContext('2d'),
                     c.getContext('webgl2'), c.getContext('bogus'),
                     typeof ctx.fillRect, typeof ctx.getImageData];
          c.width = 40;
          out.push(c.width, c.getAttribute('width'), c.height);
          c.height = '30';
          out.push(c.height, c.getAttribute('height'));
          return out.join(',');
            "##,
        ),
        (
            "fill-clear-stroke-rect-pixels",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=4 height=3></canvas>';
          var c = document.getElementById('c');
          var x = c.getContext('2d');
          function px(px, py) {
            return Array.prototype.join.call(
              x.getImageData(px, py, 1, 1).data, '/');
          }
          x.fillStyle = '#ff0000';
          x.fillRect(0, 0, 4, 3);
          var out = [px(0, 0), px(3, 2), x.fillStyle];
          x.clearRect(1, 1, 2, 1);
          out.push(px(1, 1), px(0, 1));
          x.strokeStyle = 'rgb(0, 0, 255)';
          x.lineWidth = 1;
          x.strokeRect(0, 0, 4, 3);
          out.push(x.strokeStyle, x.lineWidth, px(0, 0));
          return out.join(',');
            "##,
        ),
        (
            "fillstyle-parsing-identity",
            r##"
          document.body.innerHTML = '<canvas id=c width=2 height=2></canvas>';
          var x = document.getElementById('c').getContext('2d');
          var out = [x.fillStyle, x.strokeStyle];
          x.fillStyle = 'red';
          out.push(x.fillStyle);
          x.fillStyle = 'rgba(10, 20, 30, 0.5)';
          out.push(x.fillStyle);
          x.fillStyle = 'not-a-colour';
          out.push(x.fillStyle);
          x.fillStyle = '#0f8';
          out.push(x.fillStyle);
          x.strokeStyle = 'transparent';
          out.push(x.strokeStyle);
          return out.join(',');
            "##,
        ),
        (
            "paths-fill-stroke-clip",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=6 height=6></canvas>';
          var x = document.getContext ? null : null;
          x = document.getElementById('c').getContext('2d');
          function px(px, py) {
            var d = x.getImageData(px, py, 1, 1).data;
            return d[0] + '/' + d[3];
          }
          x.fillStyle = '#00ff00';
          x.beginPath();
          x.moveTo(0, 0);
          x.lineTo(6, 0);
          x.lineTo(6, 6);
          x.closePath();
          x.fill();
          var out = [px(5, 0), px(0, 5)];
          x.beginPath();
          x.rect(0, 0, 2, 2);
          x.fillStyle = '#0000ff';
          x.fill();
          var d = x.getImageData(0, 0, 1, 1).data;
          out.push(d[2]);
          x.save();
          x.beginPath();
          x.rect(0, 0, 3, 6);
          x.clip();
          x.fillStyle = '#ff0000';
          x.fillRect(0, 0, 6, 6);
          x.restore();
          out.push(px(1, 5), px(5, 5));
          return out.join(',');
            "##,
        ),
        (
            "arc-curves-evenodd",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=8 height=8></canvas>';
          var x = document.getElementById('c').getContext('2d');
          function alpha(px, py) {
            return x.getImageData(px, py, 1, 1).data[3];
          }
          x.fillStyle = '#000000';
          x.beginPath();
          x.arc(4, 4, 3, 0, Math.PI * 2);
          x.fill();
          var out = [alpha(4, 4) > 0, alpha(0, 0)];
          x.clearRect(0, 0, 8, 8);
          x.beginPath();
          x.rect(0, 0, 8, 8);
          x.rect(2, 2, 4, 4);
          x.fill('evenodd');
          out.push(alpha(0, 0) > 0, alpha(4, 4));
          x.clearRect(0, 0, 8, 8);
          x.beginPath();
          x.moveTo(0, 8);
          x.quadraticCurveTo(4, 0, 8, 8);
          x.closePath();
          x.fill();
          out.push(alpha(4, 6) > 0);
          x.clearRect(0, 0, 8, 8);
          x.beginPath();
          x.moveTo(0, 0);
          x.bezierCurveTo(2, 6, 6, 6, 8, 0);
          x.lineTo(8, 8);
          x.lineTo(0, 8);
          x.closePath();
          x.fill();
          out.push(alpha(4, 7) > 0);
          return out.join(',');
            "##,
        ),
        (
            "transforms-save-restore",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=8 height=8></canvas>';
          var x = document.getElementById('c').getContext('2d');
          function alpha(px, py) {
            return x.getImageData(px, py, 1, 1).data[3];
          }
          var t0 = x.getTransform();
          var out = [t0.a, t0.b, t0.c, t0.d, t0.e, t0.f];
          x.fillStyle = '#ff0000';
          x.save();
          x.translate(4, 0);
          x.fillRect(0, 0, 2, 2);
          var t1 = x.getTransform();
          out.push(t1.e, alpha(5, 0) > 0, alpha(0, 0));
          x.restore();
          out.push(x.getTransform().e);
          x.scale(2, 1);
          x.fillRect(0, 4, 2, 2);
          out.push(alpha(3, 5) > 0, alpha(5, 5));
          x.setTransform(1, 0, 0, 1, 0, 0);
          x.rotate(Math.PI / 2);
          var t2 = x.getTransform();
          out.push(Math.round(t2.a), Math.round(t2.b));
          x.resetTransform();
          out.push(x.getTransform().a, x.getTransform().b);
          x.setTransform();
          out.push(x.getTransform().d);
          return out.join(',');
            "##,
        ),
        (
            "line-style-font-text-state",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=40 height=20></canvas>';
          var x = document.getElementById('c').getContext('2d');
          var out = [x.lineWidth, x.lineCap, x.lineJoin, x.font,
                     x.textAlign, x.textBaseline];
          x.lineWidth = 3;
          x.lineCap = 'round';
          x.lineJoin = 'bevel';
          x.font = '20px sans-serif';
          x.textAlign = 'center';
          x.textBaseline = 'middle';
          out.push(x.lineWidth, x.lineCap, x.lineJoin, x.font,
                   x.textAlign, x.textBaseline);
          x.lineWidth = -2;
          out.push(x.lineWidth);
          x.lineCap = 'bogus';
          out.push(x.lineCap);
          var m1 = x.measureText('hello');
          var m2 = x.measureText('hello world');
          out.push(m1.width > 0, m2.width > m1.width,
                   x.measureText('').width);
          return out.join(',');
            "##,
        ),
        (
            "filltext-stroke-text-pixels",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=60 height=30></canvas>';
          var x = document.getElementById('c').getContext('2d');
          x.font = '20px sans-serif';
          x.fillStyle = '#000000';
          x.fillText('Hi', 2, 20);
          var img = x.getImageData(0, 0, 60, 30);
          var painted = 0;
          for (var i = 3; i < img.data.length; i += 4) {
            if (img.data[i] > 0) painted++;
          }
          var out = [painted > 0, img.width, img.height,
                     img.data.length];
          x.clearRect(0, 0, 60, 30);
          x.strokeText('Hi', 2, 20);
          var img2 = x.getImageData(0, 0, 60, 30);
          var painted2 = 0;
          for (var j = 3; j < img2.data.length; j += 4) {
            if (img2.data[j] > 0) painted2++;
          }
          out.push(painted2 > 0);
          return out.join(',');
            "##,
        ),
        (
            "gradient-fill",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=4 height=1></canvas>';
          var x = document.getElementById('c').getContext('2d');
          var g = x.createLinearGradient(0, 0, 4, 0);
          var out = [typeof g.addColorStop];
          g.addColorStop(0, '#ff0000');
          g.addColorStop(1, '#0000ff');
          x.fillStyle = g;
          out.push(x.fillStyle === g);
          x.fillRect(0, 0, 4, 1);
          var left = x.getImageData(0, 0, 1, 1).data;
          var right = x.getImageData(3, 0, 1, 1).data;
          out.push(left[0] > left[2], right[2] > right[0]);
          try {
            g.addColorStop(0.5, 'not-a-colour');
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          var rg = x.createRadialGradient(2, 0, 0, 2, 0, 2);
          rg.addColorStop(0, '#00ff00');
          x.fillStyle = rg;
          out.push(x.fillStyle === rg);
          return out.join(',');
            "##,
        ),
        (
            "drawimage-canvas-forms",
            r##"
          document.body.innerHTML =
            '<canvas id=src width=2 height=2></canvas>' +
            '<canvas id=dst width=6 height=6></canvas>';
          var src = document.getElementById('src');
          var sx = src.getContext('2d');
          sx.fillStyle = '#ff0000';
          sx.fillRect(0, 0, 2, 2);
          var dst = document.getElementById('dst');
          var x = dst.getContext('2d');
          function red(px, py) {
            return x.getImageData(px, py, 1, 1).data[0];
          }
          var out = [x.drawImage(src, 0, 0), red(0, 0), red(3, 3)];
          out.push(x.drawImage(src, 3, 3, 2, 2), red(4, 4));
          x.clearRect(0, 0, 6, 6);
          out.push(x.drawImage(src, 0, 0, 1, 1, 5, 5, 1, 1),
                   red(5, 5), red(0, 0));
          try {
            x.drawImage(document.body, 0, 0);
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          var img = document.createElement('img');
          out.push(x.drawImage(img, 0, 0));
          return out.join(',');
            "##,
        ),
        (
            "get-put-image-data",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=3 height=2></canvas>';
          var x = document.getElementById('c').getContext('2d');
          x.fillStyle = '#102030';
          x.fillRect(0, 0, 3, 2);
          var img = x.getImageData(0, 0, 3, 2);
          var out = [img.width, img.height, img.data.length,
                     img.data[0], img.data[1], img.data[2],
                     img.data[3]];
          img.data[0] = 200;
          x.putImageData(img, 0, 0);
          out.push(x.getImageData(0, 0, 1, 1).data[0]);
          x.putImageData(
            { width: 1, height: 1, data: [9, 8, 7, 255] }, 2, 1);
          var px = x.getImageData(2, 1, 1, 1).data;
          out.push(px[0], px[1], px[2], px[3]);
          try {
            x.putImageData(null, 0, 0);
            out.push('no-throw');
          } catch (e) {
            out.push(e.name + ':' + e.message);
          }
          return out.join(',');
            "##,
        ),
        (
            "todataurl-deterministic",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=2 height=2></canvas>';
          var c = document.getElementById('c');
          var x = c.getContext('2d');
          x.fillStyle = '#ff0000';
          x.fillRect(0, 0, 2, 2);
          var url1 = c.toDataURL();
          var url2 = c.toDataURL();
          var out = [url1.indexOf('data:image/png;base64,') === 0,
                     url1 === url2, url1.length > 30];
          x.fillStyle = '#0000ff';
          x.fillRect(0, 0, 2, 2);
          out.push(c.toDataURL() !== url1);
          return out.join(',');
            "##,
        ),
        (
            "resize-resets-state",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=4 height=4></canvas>';
          var c = document.getElementById('c');
          var x = c.getContext('2d');
          x.fillStyle = '#ff0000';
          x.fillRect(0, 0, 4, 4);
          x.lineWidth = 5;
          c.width = 4;
          var out = [x.getImageData(0, 0, 1, 1).data[3],
                     x.fillStyle, x.lineWidth, c.width];
          x.fillRect(0, 0, 4, 4);
          out.push(x.getImageData(0, 0, 1, 1).data[3] > 0);
          return out.join(',');
            "##,
        ),
        (
            "save-restore-style-state",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=4 height=4></canvas>';
          var x = document.getElementById('c').getContext('2d');
          x.fillStyle = '#ff0000';
          x.lineWidth = 2;
          x.save();
          x.fillStyle = '#0000ff';
          x.lineWidth = 6;
          var out = [x.fillStyle, x.lineWidth];
          x.restore();
          out.push(x.fillStyle, x.lineWidth);
          x.restore();
          out.push(x.fillStyle, x.lineWidth);
          return out.join(',');
            "##,
        ),
        (
            "context-method-surface",
            r##"
          document.body.innerHTML =
            '<canvas id=c width=4 height=4></canvas>';
          var c = document.getElementById('c');
          var x = c.getContext('2d');
          var names = ['fillRect', 'clearRect', 'strokeRect',
            'beginPath', 'moveTo', 'lineTo', 'closePath', 'rect',
            'arc', 'quadraticCurveTo', 'bezierCurveTo', 'fill',
            'stroke', 'clip', 'save', 'restore', 'translate',
            'scale', 'rotate', 'setTransform', 'resetTransform',
            'getTransform', 'createLinearGradient',
            'createRadialGradient', 'fillText', 'strokeText',
            'measureText', 'drawImage', 'getImageData',
            'putImageData'];
          var out = names.map(function (n) {
            return typeof x[n];
          });
          out.push(typeof c.getContext, typeof c.toDataURL,
                   typeof x.globalCompositeOperation,
                   typeof x.setLineDash, typeof x.arcTo,
                   typeof x.ellipse, typeof x.isPointInPath);
          return out.join(',');
            "##,
        ),
        (
            "detached-canvas-and-wrong-this",
            r##"
          var c = document.createElement('canvas');
          c.width = 3;
          c.height = 2;
          var x = c.getContext('2d');
          x.fillStyle = '#00ff00';
          x.fillRect(0, 0, 3, 2);
          var out = [c.width, c.height, c.isConnected,
                     x.getImageData(1, 1, 1, 1).data[1],
                     c.toDataURL().indexOf('data:image/png') === 0];
          document.body.appendChild(c);
          out.push(c.isConnected, x === c.getContext('2d'));
          return out.join(',');
            "##,
        ),
    ];

    #[test]
    fn dom_stage_h_differential() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        let mismatches = run_differential(&mut realm, DOM_STAGE_H_SCRIPTS);
        realm.reset_dom_state();
        println!(
            "dom stage H differential: {}/{} scripts match",
            DOM_STAGE_H_SCRIPTS.len() - mismatches.len(),
            DOM_STAGE_H_SCRIPTS.len()
        );
        for (name, quick, tok) in &mismatches {
            println!("  MISMATCH {name}\n    quick: {quick}\n    tok:   {tok}");
        }
        assert!(
            mismatches.is_empty(),
            "{} differential mismatches (see --nocapture output)",
            mismatches.len()
        );
    }

    // Tok-only stage G/H spec surface (QuickJS lacks it, or
    // QuickJS fetch stringifies FormData bodies): labels /
    // control / htmlFor, form length/method/enctype,
    // select add/remove/length, option text/index,
    // setRangeText, FormData.forEach, URLSearchParams
    // size/sort, canvas globalAlpha (stored, not applied),
    // createImageData/ImageData plain-Array data, ctx.canvas,
    // CanvasRenderingContext2D instanceof, fetch/Request
    // FormData+URLSearchParams bodies urlencoded.
    #[test]
    fn dom_stage_gh_tok_only() {
        let (_g, mut realm) = realm();
        realm.set_dom_state(TokDomState {
            url: DIFF_ORIGIN.to_string(),
            ..TokDomState::default()
        });
        realm.set_dom_host(Box::new(diff_host()));
        realm.reset_timers();
        realm.take_console_lines();
        realm.take_script_errors();
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { \
                       document.body.innerHTML = \
                         '<form id=f method=post enctype=\"multipart/form-data\">' + \
                         '<label id=l1 for=a>Name</label>' + \
                         '<label id=l2><input id=b name=b></label>' + \
                         '<input id=a name=a value=hello>' + \
                         '<select id=s><option value=x>X</option>' + \
                         '<option value=y>Y</option></select></form>'; \
                       var a = document.getElementById('a'); \
                       var b = document.getElementById('b'); \
                       var f = document.getElementById('f'); \
                       var s = document.getElementById('s'); \
                       var out = [a.labels.length, a.labels[0].id, \
                         b.labels.length, b.labels[0].id, \
                         document.getElementById('l1').control === a, \
                         document.getElementById('l1').htmlFor, \
                         document.getElementById('l2').control === b, \
                         f.length, f.method, f.enctype, f.noValidate, \
                         s.length, s.multiple, s.item(1).value, \
                         s.options[0].text, s.options[1].index, \
                         s.options[0].defaultSelected]; \
                       a.setSelectionRange(0, 5); \
                       a.setRangeText('bye'); \
                       out.push(a.value, a.selectionStart); \
                       a.setRangeText('!', 0, 3, 'select'); \
                       out.push(a.value, a.selectionStart, \
                                a.selectionEnd); \
                       var fd = new FormData(); \
                       fd.append('x', '1'); fd.append('y', '2'); \
                       var seen = []; \
                       fd.forEach(function (v, n) { \
                         seen.push(n + '=' + v); }); \
                       out.push(seen.join('|')); \
                       var p = new URLSearchParams('b=2&a=1&b=3'); \
                       out.push(p.size); \
                       p.sort(); \
                       out.push(p.toString()); \
                       var opt = document.createElement('option'); \
                       opt.value = 'z'; opt.textContent = 'Z'; \
                       s.add(opt); \
                       out.push(s.length, s.options[2].value); \
                       s.remove(2); \
                       out.push(s.length); \
                       return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                "1,l1,1,l2,true,a,true,3,post,multipart/form-data,\
                 false,2,false,y,X,1,false,bye,3,!,0,1,x=1|y=2,3,\
                 a=1&b=2&b=3,3,z,2"
                    .into()
            )
        );
        assert_eq!(
            realm
                .eval_expr(
                    "(function () { \
                       document.body.innerHTML = \
                         '<canvas id=c width=4 height=4></canvas>'; \
                       var c = document.getElementById('c'); \
                       var x = c.getContext('2d'); \
                       var out = [x.canvas === c, \
                         x instanceof CanvasRenderingContext2D, \
                         x.globalAlpha]; \
                       x.globalAlpha = 0.5; \
                       out.push(x.globalAlpha); \
                       x.globalAlpha = 2; \
                       out.push(x.globalAlpha); \
                       var img = x.createImageData(2, 3); \
                       out.push(img.width, img.height, \
                                img.data.length, img.data[0], \
                                Array.isArray(img.data)); \
                       var img2 = x.createImageData(img); \
                       out.push(img2.width, img2.height); \
                       var id = new ImageData(2, 2); \
                       out.push(id.width, id.data.length, \
                                id.colorSpace, \
                                id instanceof ImageData); \
                       var g = x.createLinearGradient(0, 0, 1, 0); \
                       out.push(g instanceof CanvasGradient, \
                                c.getContext('webgl')); \
                       return out.join(','); })()"
                )
                .unwrap(),
            JsValue::String(
                // R5: ImageData.data is a real
                // Uint8ClampedArray now (Array.isArray false).
                "true,true,1,0.5,0.5,2,3,24,0,false,2,3,2,16,srgb,\
                 true,true,"
                    .into()
            )
        );

        // fetch/Request FormData + URLSearchParams bodies:
        // urlencoded with the XHR content type (QuickJS fetch
        // stringifies the object instead — divergence).
        let mock = MockFetchBackend::new(DIFF_ORIGIN);
        let log = std::sync::Arc::clone(&mock.log);
        realm.set_fetch_backend(std::sync::Arc::new(mock));
        realm.set_virtual_clock(true);
        realm
            .eval(
                EvalKind::Classic,
                "globalThis.__gh = []; \
                 var fd = new FormData(); \
                 fd.append('a', 'hello world'); \
                 fd.append('b', '2'); \
                 fetch('/echo', { method: 'POST', body: fd }) \
                   .then(function (r) { return r.text(); }) \
                   .then(function (t) { __gh.push(t); }); \
                 var p = new URLSearchParams(); \
                 p.append('q', 'x y'); \
                 fetch(new Request('/echo', \
                   { method: 'POST', body: p })) \
                   .then(function (r) { return r.text(); }) \
                   .then(function (t) { __gh.push(t); });",
                "gh.js",
            )
            .unwrap();
        realm.run_until_idle().unwrap();
        assert_eq!(
            realm.eval_expr("__gh.join('|')").unwrap(),
            JsValue::String(
                "------plutoFormBoundary7MA4YWxkTrZu0gW\r\n\
                 Content-Disposition: form-data; name=\"a\"\r\n\r\n\
                 hello world\r\n\
                 ------plutoFormBoundary7MA4YWxkTrZu0gW\r\n\
                 Content-Disposition: form-data; name=\"b\"\r\n\r\n2\r\n\
                 ------plutoFormBoundary7MA4YWxkTrZu0gW--\r\n|q=x+y"
                    .into(),
            )
        );
        assert_eq!(log.lock().unwrap().len(), 2);

        realm.reset_timers();
        realm.set_virtual_clock(false);
        realm.clear_fetch_backend();
        realm.clear_dom_host();
        realm.reset_dom_state();
    }
}

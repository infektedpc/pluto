//! Production engine selection (flip blocker 1, 2026-12-16):
//! one tab-facing type over QuickJS [`TabJs`] (the default)
//! and, behind the `tok-js` feature, [`TokTabJs`] over
//! [`TokJsRealm`]. The renderer drives this type exactly as it
//! drove `TabJs`; QuickJS stays default and deopt path, tok-js
//! is explicit opt-in (`EmbedConfig::js_engine` /
//! `PLUTO_JS_ENGINE=tok-js`) with logged fallback when the
//! feature is absent or the one-per-process realm is claimed.
//!
//! Deopt routing (2026-12-16): when a page classic script or
//! entry module fails on tok-js with [`JsError::Deopt`] — a
//! parse-level gap or compile-time pool exhaustion, classified
//! before anything executed — the whole tab swaps to QuickJS
//! for the rest of the document and the failing script/module
//! re-runs verbatim there. The shared `DomHost`, installed
//! backends, viewport/DPR/visibility, history mirror,
//! `window.name`, current script, module-source graph and
//! buffered console/errors/navigations carry over; the JS heap
//! (globals, listeners, timers, module registry) does not —
//! see TOK-JS-EMBEDDING.md "Deopt routing" for the bound. The
//! next navigation (or realm recreate) retries tok-js when it
//! is the preferred engine. A genuine syntax error (QuickJS
//! also rejects the source) never deopts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
#[cfg(feature = "tok-js")]
use std::time::Instant;

use crate::activation::AutoplayDecision;
#[cfg(feature = "tok-js")]
use crate::activation::{AutoplayPolicy, UserActivation};
use crate::bindings::events::TypedEventKind;
use crate::bindings::fetch::FetchBackend;
use crate::bindings::websocket::{WebSocketBackend, WsEvent};
use crate::bytecode::BytecodeCache;
use crate::engine::JsValue;
#[cfg(feature = "tok-js")]
use crate::engine::{EvalKind, JsEngine};
use crate::error::JsError;
use crate::host::{DomHost, DomKey};
use crate::module_loader::ModuleSources;
use crate::observers::{
    ComputedIntersection, ObservedSizes, ResizeBoxKind, ResizeStepOutcome, RootMargin,
};
use crate::realm::RealmConfig;
use crate::tab::{TabJs, TurnOutcome};

/// Which engine a tab runs. Mirrors `pluto_embed::JsEngineKind`
/// (pluto-js does not depend on pluto-embed; the engine crate
/// converts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabEngineKind {
    #[default]
    QuickJs,
    TokJs,
}

impl TabEngineKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::QuickJs => "quickjs",
            Self::TokJs => "tok-js",
        }
    }
    /// Whether this build can actually run the kind.
    pub fn available(self) -> bool {
        match self {
            Self::QuickJs => true,
            Self::TokJs => cfg!(feature = "tok-js"),
        }
    }
}

/// The tab's JS engine + event loop, either implementation,
/// plus the tab-scoped state an engine swap must carry: the
/// preferred kind (retried on navigation after a deopt), the
/// realm config both engines are created from, and the install
/// record (backends are `Arc`s, cloned into whichever engine
/// is live; the `DomHost` itself moves between engines).
pub struct TabEngine {
    inner: Inner,
    preferred: TabEngineKind,
    #[cfg_attr(not(feature = "tok-js"), allow(dead_code))]
    config: RealmConfig,
    installs: Installs,
    /// Navigations/recreates since creation (either engine).
    epoch: u64,
    /// tok-js navigation/traversal requests captured at a
    /// deopt swap, drained by the next `take_tok_*` call.
    buffered_navigations: Vec<(String, bool)>,
    buffered_traversals: Vec<i32>,
    /// Whole-tab deopts to QuickJS this tab's lifetime.
    deopt_count: u64,
}

enum Inner {
    Quick(Box<TabJs>),
    #[cfg(feature = "tok-js")]
    Tok(Box<TokTabJs>),
}

/// Everything the shell installs on the tab that must survive
/// an engine swap, recorded on the setters (cloning the
/// `Arc`s) and re-applied to the incoming engine.
struct Installs {
    fetch: Option<Arc<dyn FetchBackend>>,
    websocket: Option<Arc<dyn WebSocketBackend>>,
    storage: Option<Arc<dyn crate::bindings::storage::StorageBackend>>,
    idb: Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>>,
    permissions: Option<Arc<dyn crate::bindings::permissions::PermissionsBackend>>,
    sw_bypass: Option<Arc<dyn FetchBackend>>,
    sw_client: Option<u64>,
    current_script: Option<DomKey>,
    viewport: (f32, f32),
    dpr: f32,
    visible: bool,
    /// A `DomHost` was installed (and not since replaced by a
    /// dropped no-op install on tok).
    host_installed: bool,
    /// The installed host came through the `Send` path, so it
    /// can move into the tok realm on navigation.
    host_send: bool,
}

impl Default for Installs {
    fn default() -> Self {
        Self {
            fetch: None,
            websocket: None,
            storage: None,
            idb: None,
            permissions: None,
            sw_bypass: None,
            sw_client: None,
            current_script: None,
            viewport: (1024.0, 768.0),
            dpr: 1.0,
            visible: true,
            host_installed: false,
            host_send: false,
        }
    }
}

impl TabEngine {
    /// Create the selected engine. TokJs requested but
    /// unavailable (feature off, realm already claimed) falls
    /// back to QuickJS loudly — never silently, never a dead
    /// tab; the preference is remembered and retried on the
    /// next navigation. Returns the engine and the kind
    /// actually running.
    pub fn new(
        kind: TabEngineKind,
        config: &RealmConfig,
    ) -> Result<(Self, TabEngineKind), JsError> {
        #[cfg_attr(not(feature = "tok-js"), allow(unused_mut))]
        let mut inner = None;
        if kind == TabEngineKind::TokJs {
            #[cfg(feature = "tok-js")]
            match TokTabJs::new(config) {
                Ok(tok) => inner = Some(Inner::Tok(Box::new(tok))),
                Err(e) => {
                    eprintln!(
                        "[pluto] tok-js selected but realm unavailable ({e}); falling back to QuickJS"
                    );
                }
            }
            #[cfg(not(feature = "tok-js"))]
            eprintln!(
                "[pluto] tok-js selected but built without the tok-js feature; falling back to QuickJS"
            );
        }
        let inner = match inner {
            Some(inner) => inner,
            None => Inner::Quick(Box::new(TabJs::new(config)?)),
        };
        let engine = Self {
            inner,
            preferred: kind,
            config: config.clone(),
            installs: Installs::default(),
            epoch: 0,
            buffered_navigations: Vec::new(),
            buffered_traversals: Vec::new(),
            deopt_count: 0,
        };
        let actual = engine.kind();
        Ok((engine, actual))
    }

    pub fn kind(&self) -> TabEngineKind {
        match self.inner {
            Inner::Quick(_) => TabEngineKind::QuickJs,
            #[cfg(feature = "tok-js")]
            Inner::Tok(_) => TabEngineKind::TokJs,
        }
    }

    pub fn is_tok(&self) -> bool {
        self.kind() == TabEngineKind::TokJs
    }

    /// The engine this tab prefers: the selected kind,
    /// retried on navigation/recreate after a deopt or a
    /// fallback. Differs from [`TabEngine::kind`] exactly
    /// when the tab is running its fallback engine.
    pub fn preferred_kind(&self) -> TabEngineKind {
        self.preferred
    }

    /// Whole-tab deopts to QuickJS so far (observability;
    /// a deopted document stays QuickJS until navigation).
    pub fn deopt_count(&self) -> u64 {
        self.deopt_count
    }

    /// Navigations/recreates since creation, either engine
    /// (a deopt swap mid-document does not bump it).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

macro_rules! delegate {
    ($name:ident, $ret:ty, $($arg:ident : $ty:ty),*) => {
        pub fn $name(&mut self, $($arg: $ty),*) -> $ret {
            match &mut self.inner {
                Inner::Quick(t) => t.$name($($arg),*),
                #[cfg(feature = "tok-js")]
                Inner::Tok(t) => t.$name($($arg),*),
            }
        }
    };
    (ref $name:ident, $ret:ty, $($arg:ident : $ty:ty),*) => {
        pub fn $name(&self, $($arg: $ty),*) -> $ret {
            match &self.inner {
                Inner::Quick(t) => t.$name($($arg),*),
                #[cfg(feature = "tok-js")]
                Inner::Tok(t) => t.$name($($arg),*),
            }
        }
    };
}

impl TabEngine {
    delegate!(dispatch_window_load, (),);
    delegate!(dispatch_window_event, (), event_type: &str);
    delegate!(dispatch_popstate, (), state_json: Option<String>);
    delegate!(dispatch_hashchange, (), old_url: String, new_url: String);
    delegate!(deliver_ws_event, (), event: WsEvent);
    delegate!(set_history_state, (), state_json: Option<String>);
    delegate!(ref history_state, Option<String>,);
    delegate!(set_history_length, (), length: usize, index: usize);
    delegate!(ref work_pending, bool,);
    delegate!(ref realm_poisoned, bool,);
    delegate!(ref console_lines, Vec<(String, String)>,);
    delegate!(take_console_lines, Vec<(String, String)>,);
    delegate!(dispatch_event, (), target: DomKey, event_type: &str, bubbles: bool);
    delegate!(dispatch_security_policy_violation, (), target: DomKey, violation: pluto_net::csp::Violation);
    delegate!(dispatch_typed_event, (), target: DomKey, event_type: &str, bubbles: bool, kind: TypedEventKind);
    delegate!(dispatch_typed_event_sync, Result<bool, JsError>, target: DomKey, event_type: &str, bubbles: bool, kind: TypedEventKind);
    delegate!(dispatch_event_sync, Result<bool, JsError>, target: DomKey, event_type: &str, bubbles: bool);
    delegate!(dispatch_storage_event, Result<(), JsError>, key: Option<&str>, old_value: Option<&str>, new_value: Option<&str>, url: &str);
    delegate!(notify_image_loaded, (), target: DomKey, width: u32, height: u32);
    delegate!(notify_image_failed, (), target: DomKey);
    delegate!(register_media_elements, (),);
    delegate!(deliver_media, (), target: DomKey, bytes: Vec<u8>, mime: String, origin_clean: bool, cors_approved: bool);
    delegate!(notify_media_failed, (), target: DomKey, reason: String);
    delegate!(deliver_track, (), target: DomKey, track_idx: usize, bytes: Vec<u8>);
    delegate!(notify_track_failed, (), target: DomKey, track_idx: usize);
    delegate!(media_tick, Vec<(DomKey, pluto_ipc::VideoFrame)>,);
    delegate!(ref media_intrinsic_sizes, HashMap<DomKey, (u32, u32, bool)>,);
    delegate!(ref script_errors, Vec<String>,);
    delegate!(ref memory_usage_bytes, u64,);
    delegate!(ref module_sources, ModuleSources,);
    delegate!(eval_value, Result<JsValue, JsError>, source: &str);
    delegate!(eval_to_string, Result<String, String>, source: &str);
    delegate!(ref live_worker_count, usize,);
    delegate!(note_user_activation, (),);
    delegate!(set_selection_from_points, bool, anchor: (f32, f32), focus: (f32, f32));
    delegate!(clear_selection, (),);
    delegate!(ref viewport, (f32, f32),);
    delegate!(ref device_pixel_ratio, f32,);
    delegate!(ref user_activation_is_active, bool,);
    delegate!(ref user_activation_has_been_active, bool,);
    delegate!(ref autoplay_decision, AutoplayDecision, muted: bool);
    delegate!(ref is_visible, bool,);
    delegate!(
        ref resize_observation_targets,
        Vec<(u64, DomKey, ResizeBoxKind)>,
    );
    delegate!(run_resize_observers, ResizeStepOutcome,);
    delegate!(run_resize_observers_with_sizes, ResizeStepOutcome, sizes: &HashMap<DomKey, ObservedSizes>, depths: &HashMap<DomKey, usize>);
    delegate!(
        ref intersection_observation_targets,
        Vec<(u64, DomKey, Option<DomKey>, RootMargin)>,
    );
    delegate!(run_intersection_observers_with_geometry, (), geometry: &HashMap<(u64, DomKey), ComputedIntersection>, time_ms: f64, viewport_scroll: (f32, f32));
    delegate!(deliver_pending_intersection_entries, (),);
    delegate!(run_turn, Result<TurnOutcome, JsError>,);
    delegate!(run_until_idle, Result<(), JsError>,);
    delegate!(drive_until_idle_or_timeout, Result<(), JsError>, budget: Duration);

    // --- Installs: recorded, then delegated, so an engine
    // swap can re-apply them to the incoming engine. ---

    pub fn set_current_script(&mut self, key: Option<DomKey>) {
        self.installs.current_script = key;
        match &mut self.inner {
            Inner::Quick(t) => t.set_current_script(key),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_current_script(key),
        }
    }

    pub fn set_fetch_backend(&mut self, backend: Arc<dyn FetchBackend>) {
        self.installs.fetch = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_fetch_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_fetch_backend(backend),
        }
    }

    pub fn set_websocket_backend(&mut self, backend: Arc<dyn WebSocketBackend>) {
        self.installs.websocket = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_websocket_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_websocket_backend(backend),
        }
    }

    pub fn set_sw_client(&mut self, tab_id: u64) {
        self.installs.sw_client = Some(tab_id);
        match &mut self.inner {
            Inner::Quick(t) => t.set_sw_client(tab_id),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_sw_client(tab_id),
        }
    }

    pub fn set_sw_bypass_backend(&mut self, backend: Arc<dyn FetchBackend>) {
        self.installs.sw_bypass = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_sw_bypass_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_sw_bypass_backend(backend),
        }
    }

    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.installs.viewport = (width, height);
        match &mut self.inner {
            Inner::Quick(t) => t.set_viewport(width, height),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_viewport(width, height),
        }
    }

    pub fn set_device_pixel_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() && ratio > 0.0 {
            self.installs.dpr = ratio;
        }
        match &mut self.inner {
            Inner::Quick(t) => t.set_device_pixel_ratio(ratio),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_device_pixel_ratio(ratio),
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.installs.visible = visible;
        match &mut self.inner {
            Inner::Quick(t) => t.set_visible(visible),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_visible(visible),
        }
    }

    /// Install the tab DomHost. QuickJS takes any host;
    /// tok-js needs `Send` (process-wide host slot) — the
    /// renderer passes its shared host through
    /// [`Self::set_dom_host_send`] for tok and this for
    /// QuickJS. Calling this on tok is a logged no-op (the
    /// host is dropped; the previously installed host, if
    /// any, stays). A non-`Send` host on QuickJS cannot move
    /// into tok on navigation, so a tok-preferring tab then
    /// stays on QuickJS (logged, never hostless).
    pub fn set_dom_host(&mut self, host: Box<dyn DomHost>) {
        match &mut self.inner {
            Inner::Quick(t) => {
                self.installs.host_installed = true;
                self.installs.host_send = false;
                t.set_dom_host(host);
            }
            #[cfg(feature = "tok-js")]
            Inner::Tok(_) => {
                eprintln!("[pluto] tok-js tab: set_dom_host needs the Send host path; ignored");
            }
        }
    }

    /// Install a `Send` DomHost (tok-js production path;
    /// QuickJS accepts it too, and it can move between
    /// engines at a swap).
    pub fn set_dom_host_send(&mut self, host: Box<dyn DomHost + Send>) {
        self.installs.host_installed = true;
        self.installs.host_send = true;
        match &mut self.inner {
            Inner::Quick(t) => t.set_dom_host_send(host),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => {
                t.set_dom_host(host);
            }
        }
    }

    pub fn set_storage_backend(
        &mut self,
        backend: Arc<dyn crate::bindings::storage::StorageBackend>,
    ) {
        self.installs.storage = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_storage_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => {
                t.realm.set_storage_backend(backend);
            }
        }
    }

    pub fn set_permissions_backend(
        &mut self,
        backend: Arc<dyn crate::bindings::permissions::PermissionsBackend>,
    ) {
        self.installs.permissions = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_permissions_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.set_permissions_backend(backend),
        }
    }

    pub fn set_idb_backend(&mut self, backend: Arc<dyn crate::bindings::indexed_db::IdbBackend>) {
        self.installs.idb = Some(Arc::clone(&backend));
        match &mut self.inner {
            Inner::Quick(t) => t.set_idb_backend(backend),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => {
                t.realm.set_idb_backend(backend);
            }
        }
    }

    pub fn bytecode_cache(&mut self) -> &mut BytecodeCache {
        match &mut self.inner {
            Inner::Quick(t) => t.bytecode_cache(),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => &mut t.bytecode_cache,
        }
    }

    /// Drain tok-js navigation requests recorded by
    /// location.* (QuickJS records them on the DomHost
    /// instead; only requests buffered at a deopt swap
    /// remain there).
    pub fn take_tok_navigations(&mut self) -> Vec<(String, bool)> {
        #[cfg_attr(not(feature = "tok-js"), allow(unused_mut))]
        let mut out = std::mem::take(&mut self.buffered_navigations);
        #[cfg(feature = "tok-js")]
        if let Inner::Tok(t) = &mut self.inner {
            out.extend(t.realm.take_navigations());
        }
        out
    }

    /// Drain tok-js history traversal requests (QuickJS
    /// records them on the DomHost; only requests buffered
    /// at a deopt swap remain there).
    pub fn take_tok_history_traversals(&mut self) -> Vec<i32> {
        #[cfg_attr(not(feature = "tok-js"), allow(unused_mut))]
        let mut out = std::mem::take(&mut self.buffered_traversals);
        #[cfg(feature = "tok-js")]
        if let Inner::Tok(t) = &mut self.inner {
            out.extend(t.realm.take_history_traversals());
        }
        out
    }

    // --- Script/module entry: deopt routing. ---

    /// Evaluate a classic page script. On tok-js, a
    /// [`JsError::Deopt`] (parse gap / pool cap, nothing
    /// executed) swaps the whole tab to QuickJS for the
    /// rest of the document and re-runs the script verbatim
    /// there; a genuine syntax error stays on tok-js and is
    /// recorded as the page's script error. If the QuickJS
    /// tab cannot be created, the tab stays on tok-js, the
    /// failure is recorded, and the script does not run —
    /// never a dead tab.
    pub fn eval_script(&mut self, source: &str, url: &str) -> Result<(), JsError> {
        #[cfg(feature = "tok-js")]
        if let Inner::Tok(tok) = &mut self.inner {
            return match tok.eval_script(source, url) {
                Err(JsError::Deopt(reason)) => {
                    if self.deopt_to_quickjs(&reason) {
                        match &mut self.inner {
                            Inner::Quick(t) => t.eval_script(source, url),
                            Inner::Tok(_) => Ok(()),
                        }
                    } else {
                        Ok(())
                    }
                }
                other => other,
            };
        }
        match &mut self.inner {
            Inner::Quick(t) => t.eval_script(source, url),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.eval_script(source, url),
        }
    }

    /// Start an entry module. Same deopt routing as
    /// [`TabEngine::eval_script`]: a synchronous tok-js
    /// parse failure (entry or dependency, before any of
    /// the graph evaluated) swaps the tab to QuickJS and
    /// starts the module there against the same
    /// module-source graph. A parse failure surfacing only
    /// at poll time (dynamic `import()` after the entry
    /// ran) does not deopt — see `TokJsRealm::poll_module`.
    pub fn start_module_async(&mut self, url: &str, source: &str) -> Result<(), JsError> {
        #[cfg(feature = "tok-js")]
        if let Inner::Tok(tok) = &mut self.inner {
            return match tok.start_module_async(url, source) {
                Err(JsError::Deopt(reason)) => {
                    if self.deopt_to_quickjs(&reason) {
                        match &mut self.inner {
                            Inner::Quick(t) => t.start_module_async(url, source),
                            Inner::Tok(_) => Ok(()),
                        }
                    } else {
                        Ok(())
                    }
                }
                other => other,
            };
        }
        match &mut self.inner {
            Inner::Quick(t) => t.start_module_async(url, source),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.start_module_async(url, source),
        }
    }

    /// Navigate: fresh realm for the new document. A
    /// tok-preferring tab running QuickJS (deopted or
    /// fallen back) retries tok-js here; if the realm is
    /// still unavailable or the host cannot move, it stays
    /// on QuickJS with a fresh realm (logged).
    pub fn navigate(&mut self) -> Result<(), JsError> {
        self.epoch += 1;
        self.installs.current_script = None;
        self.buffered_navigations.clear();
        self.buffered_traversals.clear();
        self.fresh_realm()
    }

    /// Recreate the realm after a watchdog kill. Same
    /// engine retry as navigation.
    pub fn recreate_realm(&mut self) -> Result<(), JsError> {
        self.epoch += 1;
        self.installs.current_script = None;
        self.buffered_navigations.clear();
        self.buffered_traversals.clear();
        self.fresh_realm()
    }

    fn fresh_realm(&mut self) -> Result<(), JsError> {
        #[cfg(feature = "tok-js")]
        if self.preferred == TabEngineKind::TokJs {
            return match &mut self.inner {
                Inner::Tok(tok) => tok.navigate(),
                Inner::Quick(_) => self.swap_to_tok_for_navigation(),
            };
        }
        match &mut self.inner {
            Inner::Quick(t) => t.navigate(),
            #[cfg(feature = "tok-js")]
            Inner::Tok(t) => t.navigate(),
        }
    }

    /// Whole-tab deopt swap tok -> QuickJS, mid-document.
    /// Returns false (tab stays on tok-js, failure recorded)
    /// only when the QuickJS tab cannot be created; the
    /// caller then does not re-run the script. Carry-over:
    /// queued dispatches drain into tok first (its listeners
    /// are about to die), then the shared DomHost (with
    /// `window.name` written back to it), installed
    /// backends, viewport/DPR/visibility, history
    /// length/index/state, current script, the
    /// module-source graph handle, user activation, and
    /// buffered console/script-errors/navigations/
    /// traversals. The JS heap does not carry (globals,
    /// listeners, timers, pending modules/fetches, module
    /// registry) — fully correct when the gap is in the
    /// first/early script, a documented loss otherwise.
    /// Dropping the tok tab releases the process realm
    /// claim, so the next navigation can claim it again.
    #[cfg(feature = "tok-js")]
    fn deopt_to_quickjs(&mut self, reason: &str) -> bool {
        // Create the QuickJS tab before touching tok state:
        // on failure the tab stays exactly as it was.
        let mut quick = match TabJs::new(&self.config) {
            Ok(quick) => quick,
            Err(e) => {
                eprintln!(
                    "[pluto] tok-js deopt failed, QuickJS tab unavailable ({e}); staying on tok-js"
                );
                if let Inner::Tok(tok) = &mut self.inner {
                    tok.script_errors.push(format!(
                        "deopt to QuickJS failed ({e}); script did not run: {reason}"
                    ));
                }
                return false;
            }
        };
        let Inner::Tok(tok) = &mut self.inner else {
            return false;
        };
        tok.drain_queued();
        let console = tok.console_lines();
        let errors = tok.script_errors();
        let _ = tok.take_console_lines();
        let navigations = tok.realm.take_navigations();
        let traversals = tok.realm.take_history_traversals();
        let (history_length, history_index) = tok.realm.history_length_index();
        let history_state = tok.realm.history_state();
        let window_name = tok.realm.dom_state().window_name;
        let activation = tok.activation.clone();
        let module_sources = tok.module_sources.clone();
        let mut host = tok.realm.clear_dom_host();
        if let Some(host) = host.as_deref_mut() {
            // tok kept window.name in family-1 state; the
            // host is QuickJS's (and the shell's) copy.
            host.set_window_name(&window_name);
        }
        // Teardown tok host state: SW client unregisters
        // (QuickJS re-registers the same tab id below),
        // timers/fetches/queues clear, console clears
        // (captured above). Backends stay in the tok
        // globals for the next tok document; the install
        // record re-applies them either way.
        crate::tok_host::clear_sw_client();
        crate::tok_host::reset_realm_host_state();
        apply_installs_quick(&self.installs, &mut quick, host);
        if let Err(e) = quick.set_module_sources(module_sources) {
            eprintln!("[pluto] tok-js deopt: module-source adoption failed ({e})");
        }
        quick.set_history_length(history_length, history_index);
        quick.set_history_state(history_state);
        quick.set_user_activation(activation);
        quick.seed_console_and_errors(console, errors);
        self.buffered_navigations.extend(navigations);
        self.buffered_traversals.extend(traversals);
        // Dropping the tok tab releases the realm claim.
        self.inner = Inner::Quick(Box::new(quick));
        self.deopt_count += 1;
        eprintln!("[pluto] tok-js deopt to QuickJS for rest of document: {reason}");
        true
    }

    /// Navigation swap QuickJS -> tok-js (preferred engine
    /// retry after a deopt/fallback). The fresh tok tab is
    /// created first; any failure (realm claimed, host
    /// cannot move) stays on QuickJS with a fresh realm —
    /// logged, never a dead or hostless tab. Carry-over:
    /// DomHost (window.name syncs from it), installed
    /// backends, viewport/DPR/visibility, sticky user
    /// activation. History mirror resets (the shell
    /// restores entry state/length after navigate, as for
    /// QuickJS) and the module graph is fresh, so the
    /// renderer re-grabs `module_sources()` after navigate
    /// exactly as it does for a QuickJS navigation.
    #[cfg(feature = "tok-js")]
    fn swap_to_tok_for_navigation(&mut self) -> Result<(), JsError> {
        let tok = match TokTabJs::new(&self.config) {
            Ok(tok) => tok,
            Err(e) => {
                eprintln!(
                    "[pluto] tok-js preferred but realm unavailable on navigation ({e}); staying on QuickJS"
                );
                return match &mut self.inner {
                    Inner::Quick(t) => t.navigate(),
                    Inner::Tok(t) => t.navigate(),
                };
            }
        };
        let Inner::Quick(quick) = &mut self.inner else {
            return Ok(());
        };
        if self.installs.host_installed && !self.installs.host_send {
            eprintln!(
                "[pluto] tok-js preferred but DomHost was installed non-Send; staying on QuickJS"
            );
            drop(tok);
            return quick.navigate();
        }
        let host = quick.take_dom_host();
        if self.installs.host_installed && host.is_none() {
            eprintln!(
                "[pluto] tok-js preferred but DomHost is still shared outside the tab; staying on QuickJS"
            );
            drop(tok);
            return quick.navigate();
        }
        let mut activation = quick.user_activation();
        activation.clear_transient();
        // Replace first: dropping the QuickJS tab
        // unregisters its SW client, so the tok
        // re-registration below is not clobbered by it.
        self.inner = Inner::Tok(Box::new(tok));
        if let Inner::Tok(tok) = &mut self.inner {
            apply_installs_tok(&self.installs, tok, host);
            tok.activation = activation;
            tok.realm.reset_history();
        }
        eprintln!("[pluto] tab back on tok-js for new document");
        Ok(())
    }
}

/// Re-apply the install record to a fresh QuickJS tab
/// (deopt swap). The SW client registers here, after the
/// tok client unregistered.
#[cfg(feature = "tok-js")]
fn apply_installs_quick(
    installs: &Installs,
    quick: &mut TabJs,
    host: Option<Box<dyn DomHost + Send>>,
) {
    if let Some(host) = host {
        quick.set_dom_host_send(host);
    }
    if let Some(backend) = &installs.fetch {
        quick.set_fetch_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.websocket {
        quick.set_websocket_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.storage {
        quick.set_storage_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.idb {
        quick.set_idb_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.permissions {
        quick.set_permissions_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.sw_bypass {
        quick.set_sw_bypass_backend(Arc::clone(backend));
    }
    if let Some(tab_id) = installs.sw_client {
        quick.set_sw_client(tab_id);
    }
    quick.set_viewport(installs.viewport.0, installs.viewport.1);
    quick.set_device_pixel_ratio(installs.dpr);
    quick.set_visible(installs.visible);
    quick.set_current_script(installs.current_script);
}

/// Re-apply the install record to a fresh tok tab
/// (navigation retry). `set_dom_host` syncs `window.name`
/// from the host into the tok family-1 state.
#[cfg(feature = "tok-js")]
fn apply_installs_tok(
    installs: &Installs,
    tok: &mut TokTabJs,
    host: Option<Box<dyn DomHost + Send>>,
) {
    if let Some(host) = host {
        tok.set_dom_host(host);
    }
    if let Some(backend) = &installs.fetch {
        tok.set_fetch_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.websocket {
        tok.set_websocket_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.storage {
        tok.realm.set_storage_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.idb {
        tok.realm.set_idb_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.permissions {
        tok.set_permissions_backend(Arc::clone(backend));
    }
    if let Some(backend) = &installs.sw_bypass {
        tok.set_sw_bypass_backend(Arc::clone(backend));
    }
    if let Some(tab_id) = installs.sw_client {
        tok.set_sw_client(tab_id);
    }
    tok.set_viewport(installs.viewport.0, installs.viewport.1);
    tok.set_device_pixel_ratio(installs.dpr);
    tok.set_visible(installs.visible);
    tok.set_current_script(installs.current_script);
}

/// tok-js tab: `TokJsRealm` + the tab-loop state `TabJs`
/// carries around its realm (epoch, activation, viewport,
/// module graph, pending modules). Host tasks that QuickJS
/// queues (dispatch, image/media delivery) run through the
/// realm's own pump entries; queued dispatch here is a small
/// FIFO drained at the next turn, preserving order.
#[cfg(feature = "tok-js")]
pub struct TokTabJs {
    realm: crate::tok_realm::TokJsRealm,
    epoch: u64,
    activation: UserActivation,
    autoplay: AutoplayPolicy,
    viewport: (f32, f32),
    dpr: f32,
    visible: bool,
    module_sources: ModuleSources,
    next_module_id: u64,
    pending_modules: HashMap<u64, String>,
    script_errors: Vec<String>,
    current_script: Option<DomKey>,
    bytecode_cache: BytecodeCache,
    queued: std::collections::VecDeque<QueuedDispatch>,
    permissions: Option<Arc<dyn crate::bindings::permissions::PermissionsBackend>>,
}

#[cfg(feature = "tok-js")]
enum QueuedDispatch {
    Event {
        target: DomKey,
        ty: String,
        bubbles: bool,
    },
    Typed {
        target: DomKey,
        ty: String,
        bubbles: bool,
        kind: TypedEventKind,
    },
    Violation {
        target: DomKey,
        violation: pluto_net::csp::Violation,
    },
    ImageLoaded {
        target: DomKey,
        width: u32,
        height: u32,
    },
    ImageFailed {
        target: DomKey,
    },
    Media {
        target: DomKey,
        bytes: Vec<u8>,
        mime: String,
        origin_clean: bool,
        cors_approved: bool,
    },
    MediaFailed {
        target: DomKey,
        reason: String,
    },
    Track {
        target: DomKey,
        track_idx: usize,
        bytes: Vec<u8>,
    },
    TrackFailed {
        target: DomKey,
        track_idx: usize,
    },
    RegisterMedia,
    WindowEvent(String),
}

#[cfg(feature = "tok-js")]
impl TokTabJs {
    pub fn new(config: &RealmConfig) -> Result<Self, JsError> {
        let mut realm = crate::tok_realm::TokJsRealm::with_config(config)?;
        let module_sources = ModuleSources::new();
        realm.install_module_loader(module_sources.clone())?;
        Ok(Self {
            realm,
            epoch: 0,
            activation: UserActivation::new(),
            autoplay: AutoplayPolicy::new(),
            viewport: (1024.0, 768.0),
            dpr: 1.0,
            visible: true,
            module_sources,
            next_module_id: 1,
            pending_modules: HashMap::new(),
            script_errors: Vec::new(),
            current_script: None,
            bytecode_cache: BytecodeCache::new(crate::tab::DEFAULT_BYTECODE_CAPACITY_BYTES),
            queued: std::collections::VecDeque::new(),
            permissions: None,
        })
    }

    fn typed_init(bubbles: bool, kind: &TypedEventKind) -> serde_json::Value {
        match kind {
            TypedEventKind::Keyboard { key, code } => serde_json::json!({
                "ctor": "KeyboardEvent", "bubbles": bubbles,
                "key": key, "code": code,
            }),
            TypedEventKind::Mouse {
                client_x,
                client_y,
                button,
            } => serde_json::json!({
                "ctor": "MouseEvent", "bubbles": bubbles,
                "clientX": client_x, "clientY": client_y, "button": button,
            }),
            TypedEventKind::Input { data } => serde_json::json!({
                "ctor": "InputEvent", "bubbles": bubbles, "data": data,
            }),
        }
    }

    fn drain_queued(&mut self) {
        while let Some(item) = self.queued.pop_front() {
            match item {
                QueuedDispatch::Event {
                    target,
                    ty,
                    bubbles,
                } => {
                    let init = serde_json::json!({ "bubbles": bubbles });
                    let _ = self.realm.dispatch_host_event_at(target, &ty, Some(&init));
                }
                QueuedDispatch::Typed {
                    target,
                    ty,
                    bubbles,
                    kind,
                } => {
                    let init = Self::typed_init(bubbles, &kind);
                    let _ = self.realm.dispatch_host_event_at(target, &ty, Some(&init));
                }
                QueuedDispatch::Violation { target, violation } => {
                    let init = serde_json::json!({
                        "ctor": "SecurityPolicyViolationEvent", "bubbles": true,
                        "blockedURI": violation.blocked_url,
                        "violatedDirective": violation.effective_directive,
                        "effectiveDirective": violation.effective_directive,
                        "originalPolicy": violation.original_policy,
                        "disposition": format!("{:?}", violation.disposition).to_lowercase(),
                    });
                    let _ = self.realm.dispatch_host_event_at(
                        target,
                        "securitypolicyviolation",
                        Some(&init),
                    );
                }
                QueuedDispatch::ImageLoaded {
                    target,
                    width,
                    height,
                } => {
                    crate::tok_host::notify_image_loaded(target, width, height);
                    let _ = self.realm.dispatch_host_event_at(target, "load", None);
                }
                QueuedDispatch::ImageFailed { target } => {
                    crate::tok_host::notify_image_failed(target);
                    let _ = self.realm.dispatch_host_event_at(target, "error", None);
                }
                QueuedDispatch::Media {
                    target,
                    bytes,
                    mime,
                    origin_clean,
                    cors_approved,
                } => {
                    for ev in crate::tok_host::deliver_media(
                        target,
                        bytes,
                        mime,
                        origin_clean,
                        cors_approved,
                    ) {
                        let _ = self.realm.dispatch_host_event_at(target, &ev, None);
                    }
                }
                QueuedDispatch::MediaFailed { target, reason } => {
                    for ev in crate::tok_host::notify_media_failed(target, &reason) {
                        let _ = self.realm.dispatch_host_event_at(target, &ev, None);
                    }
                }
                QueuedDispatch::Track {
                    target,
                    track_idx,
                    bytes,
                } => {
                    crate::tok_host::deliver_track(target, track_idx, bytes);
                }
                QueuedDispatch::TrackFailed { target, track_idx } => {
                    crate::tok_host::notify_track_failed(target, track_idx);
                }
                QueuedDispatch::RegisterMedia => self.realm.register_media_elements(),
                QueuedDispatch::WindowEvent(ty) => {
                    let _ = self.realm.dispatch_host_event("window", &ty);
                }
            }
            self.script_errors.extend(self.realm.take_event_errors());
        }
    }

    pub fn set_dom_host(&mut self, host: Box<dyn DomHost + Send>) {
        // window.name lives in tok family-1 state, on the
        // host for QuickJS/the shell: sync host -> tok at
        // install (deopt writes it back tok -> host).
        let name = host.window_name();
        self.realm.set_dom_host(host);
        self.realm.set_window_name(&name);
    }

    pub fn set_permissions_backend(
        &mut self,
        backend: Arc<dyn crate::bindings::permissions::PermissionsBackend>,
    ) {
        crate::tok_host::set_permissions_backend(Arc::clone(&backend));
        self.permissions = Some(backend);
    }

    pub fn set_current_script(&mut self, key: Option<DomKey>) {
        self.current_script = key;
        crate::tok_host::set_current_script(key);
    }
    pub fn set_fetch_backend(&mut self, backend: Arc<dyn FetchBackend>) {
        self.realm.set_fetch_backend(backend);
    }
    pub fn set_websocket_backend(&mut self, backend: Arc<dyn WebSocketBackend>) {
        self.realm.set_websocket_backend(backend);
    }
    pub fn dispatch_window_load(&mut self) {
        // Queued like QuickJS host tasks, preserving order
        // against queued input dispatch.
        self.queued
            .push_back(QueuedDispatch::WindowEvent("load".to_string()));
    }
    pub fn dispatch_window_event(&mut self, event_type: &str) {
        self.queued
            .push_back(QueuedDispatch::WindowEvent(event_type.to_string()));
    }
    pub fn dispatch_popstate(&mut self, state_json: Option<String>) {
        let _ = self.realm.dispatch_popstate(state_json);
    }
    pub fn dispatch_hashchange(&mut self, old_url: String, new_url: String) {
        let _ = self.realm.dispatch_hashchange(&old_url, &new_url);
    }
    pub fn deliver_ws_event(&mut self, event: WsEvent) {
        crate::tok_host::queue_ws_event(event);
    }
    pub fn set_history_state(&mut self, state_json: Option<String>) {
        self.realm.set_history_state(state_json);
    }
    pub fn history_state(&self) -> Option<String> {
        self.realm.history_state()
    }
    pub fn set_history_length(&mut self, length: usize, index: usize) {
        self.realm.set_history_length(length, index);
    }
    pub fn set_sw_client(&mut self, tab_id: u64) {
        self.realm.set_sw_client(tab_id);
    }
    pub fn set_sw_bypass_backend(&mut self, backend: Arc<dyn FetchBackend>) {
        self.realm.set_sw_bypass_backend(backend);
    }
    pub fn work_pending(&self) -> bool {
        !self.queued.is_empty()
            || !self.pending_modules.is_empty()
            || crate::tok_host::has_pending_work()
    }
    pub fn realm_poisoned(&self) -> bool {
        false
    }
    pub fn start_module_async(&mut self, url: &str, source: &str) -> Result<(), JsError> {
        let id = self.next_module_id;
        self.next_module_id += 1;
        match self.realm.start_module(url, source, id) {
            Ok(()) => {
                self.pending_modules.insert(id, url.to_string());
                Ok(())
            }
            // QuickJS parity (`TabJs::start_module_async`): a
            // synchronous throw / genuine syntax error records
            // as a script error; only Deopt (consumed by
            // `TabEngine`'s swap) and realm-killing errors
            // return.
            Err(JsError::Exception(message)) => {
                self.script_errors.push(message);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
    pub fn console_lines(&self) -> Vec<(String, String)> {
        self.realm.console_lines()
    }
    pub fn take_console_lines(&mut self) -> Vec<(String, String)> {
        let mut lines = self.realm.take_console_lines();
        lines.extend(
            self.script_errors
                .drain(..)
                .map(|e| ("error".to_string(), e)),
        );
        lines
    }
    pub fn dispatch_event(&mut self, target: DomKey, event_type: &str, bubbles: bool) {
        self.queued.push_back(QueuedDispatch::Event {
            target,
            ty: event_type.to_string(),
            bubbles,
        });
    }
    pub fn dispatch_security_policy_violation(
        &mut self,
        target: DomKey,
        violation: pluto_net::csp::Violation,
    ) {
        self.queued
            .push_back(QueuedDispatch::Violation { target, violation });
    }
    pub fn dispatch_typed_event(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
        kind: TypedEventKind,
    ) {
        self.queued.push_back(QueuedDispatch::Typed {
            target,
            ty: event_type.to_string(),
            bubbles,
            kind,
        });
    }
    pub fn dispatch_typed_event_sync(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
        kind: TypedEventKind,
    ) -> Result<bool, JsError> {
        self.drain_queued();
        let init = Self::typed_init(bubbles, &kind);
        let not_prevented =
            self.realm
                .dispatch_host_event_at_result(target, event_type, Some(&init))?;
        self.script_errors.extend(self.realm.take_event_errors());
        Ok(not_prevented)
    }
    pub fn dispatch_event_sync(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
    ) -> Result<bool, JsError> {
        self.drain_queued();
        let init = serde_json::json!({ "bubbles": bubbles });
        let not_prevented =
            self.realm
                .dispatch_host_event_at_result(target, event_type, Some(&init))?;
        self.script_errors.extend(self.realm.take_event_errors());
        Ok(not_prevented)
    }
    pub fn dispatch_storage_event(
        &mut self,
        key: Option<&str>,
        old_value: Option<&str>,
        new_value: Option<&str>,
        url: &str,
    ) -> Result<(), JsError> {
        self.realm
            .dispatch_storage_event(true, key, old_value, new_value, url)
            .map(|_| ())
    }
    pub fn notify_image_loaded(&mut self, target: DomKey, width: u32, height: u32) {
        self.queued.push_back(QueuedDispatch::ImageLoaded {
            target,
            width,
            height,
        });
    }
    pub fn notify_image_failed(&mut self, target: DomKey) {
        self.queued
            .push_back(QueuedDispatch::ImageFailed { target });
    }
    pub fn register_media_elements(&mut self) {
        self.queued.push_back(QueuedDispatch::RegisterMedia);
    }
    pub fn deliver_media(
        &mut self,
        target: DomKey,
        bytes: Vec<u8>,
        mime: String,
        origin_clean: bool,
        cors_approved: bool,
    ) {
        self.queued.push_back(QueuedDispatch::Media {
            target,
            bytes,
            mime,
            origin_clean,
            cors_approved,
        });
    }
    pub fn notify_media_failed(&mut self, target: DomKey, reason: String) {
        self.queued
            .push_back(QueuedDispatch::MediaFailed { target, reason });
    }
    pub fn deliver_track(&mut self, target: DomKey, track_idx: usize, bytes: Vec<u8>) {
        self.queued.push_back(QueuedDispatch::Track {
            target,
            track_idx,
            bytes,
        });
    }
    pub fn notify_track_failed(&mut self, target: DomKey, track_idx: usize) {
        self.queued
            .push_back(QueuedDispatch::TrackFailed { target, track_idx });
    }
    pub fn media_tick(&mut self) -> Vec<(DomKey, pluto_ipc::VideoFrame)> {
        let (frames, events) = crate::tok_host::media_tick();
        for (target, ev) in events {
            let _ = self.realm.dispatch_host_event_at(target, &ev, None);
        }
        self.script_errors.extend(self.realm.take_event_errors());
        frames
    }
    pub fn media_intrinsic_sizes(&self) -> HashMap<DomKey, (u32, u32, bool)> {
        crate::tok_host::media_intrinsic_sizes()
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn script_errors(&self) -> Vec<String> {
        let mut errors = self.realm.script_errors().to_vec();
        errors.extend(self.script_errors.iter().cloned());
        errors
    }
    pub fn memory_usage_bytes(&self) -> u64 {
        self.realm.memory_usage_bytes()
    }
    pub fn module_sources(&self) -> ModuleSources {
        self.module_sources.clone()
    }
    pub fn eval_script(&mut self, source: &str, url: &str) -> Result<(), JsError> {
        self.drain_queued();
        match self.realm.eval(EvalKind::Classic, source, url) {
            Ok(_) => {}
            Err(JsError::Exception(message)) => self.script_errors.push(message),
            Err(e) => return Err(e),
        }
        // The script already ran: a Deopt surfacing from the
        // checkpoint must never trigger a verbatim re-run.
        // (Classification only happens at the eval entry
        // above; this is a belt-and-braces guard.)
        match self.realm.script_task_checkpoint() {
            Err(JsError::Deopt(message)) => {
                self.script_errors.push(message);
                Ok(())
            }
            other => other,
        }
    }
    pub fn eval_value(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.drain_queued();
        self.realm.eval_expr(source)
    }
    pub fn eval_to_string(&mut self, source: &str) -> Result<String, String> {
        self.drain_queued();
        match self.realm.eval_expr(source) {
            Ok(JsValue::String(s)) => Ok(s),
            Ok(JsValue::Number(n)) => Ok(format!("{n}")),
            Ok(JsValue::Bool(b)) => Ok(b.to_string()),
            Ok(JsValue::Null) => Ok("null".into()),
            Ok(JsValue::Undefined) => Ok("undefined".into()),
            Ok(other) => Ok(format!("{other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn live_worker_count(&self) -> usize {
        crate::tok_host::live_worker_count()
    }
    pub fn navigate(&mut self) -> Result<(), JsError> {
        self.epoch += 1;
        self.current_script = None;
        self.queued.clear();
        self.pending_modules.clear();
        self.script_errors.clear();
        self.activation.clear_transient();
        // Fresh realm (flip blocker 1): engine pools rewind,
        // JIT code frees, prelude reinstalls, JS-visible host
        // state clears; backends/storage/viewport/window.name
        // persist. History mirror resets (shell restores the
        // entry state/length after navigate, as for QuickJS).
        self.realm.reset()?;
        self.realm.reset_history();
        let _ = self.realm.take_navigations();
        let _ = self.realm.take_history_traversals();
        // Tab-scoped state the fresh realm must re-read:
        // viewport/DPR (host reset preserves them, reapply is
        // belt-and-braces) and visibility.
        self.realm.set_viewport(self.viewport.0, self.viewport.1);
        self.realm.set_device_pixel_ratio(self.dpr);
        self.realm.set_visible(self.visible);
        self.module_sources = ModuleSources::new();
        self.realm
            .install_module_loader(self.module_sources.clone())?;
        Ok(())
    }
    pub fn recreate_realm(&mut self) -> Result<(), JsError> {
        self.navigate()
    }
    pub fn note_user_activation(&mut self) {
        self.activation.note_gesture();
    }
    pub fn set_selection_from_points(&mut self, anchor: (f32, f32), focus: (f32, f32)) -> bool {
        crate::tok_host::set_selection_from_points(&mut self.realm, anchor, focus)
    }
    pub fn clear_selection(&mut self) {
        self.realm.clear_selection();
    }
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.viewport = (width, height);
        self.realm.set_viewport(width, height);
    }
    pub fn viewport(&self) -> (f32, f32) {
        self.viewport
    }
    pub fn set_device_pixel_ratio(&mut self, ratio: f32) {
        self.dpr = ratio;
        self.realm.set_device_pixel_ratio(ratio);
    }
    pub fn device_pixel_ratio(&self) -> f32 {
        self.dpr
    }
    pub fn user_activation_is_active(&self) -> bool {
        self.activation.is_active()
    }
    pub fn user_activation_has_been_active(&self) -> bool {
        self.activation.has_been_active()
    }
    pub fn autoplay_decision(&self, muted: bool) -> AutoplayDecision {
        self.autoplay.decide(muted, &self.activation)
    }
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.realm.set_visible(visible);
    }
    pub fn is_visible(&self) -> bool {
        self.visible
    }
    pub fn resize_observation_targets(&self) -> Vec<(u64, DomKey, ResizeBoxKind)> {
        crate::tok_host::resize_observation_targets()
    }
    pub fn run_resize_observers(&mut self) -> ResizeStepOutcome {
        self.realm.run_resize_observers()
    }
    pub fn run_resize_observers_with_sizes(
        &mut self,
        _sizes: &HashMap<DomKey, ObservedSizes>,
        _depths: &HashMap<DomKey, usize>,
    ) -> ResizeStepOutcome {
        // tok prelude gathers from DomHost geometry itself.
        self.realm.run_resize_observers()
    }
    pub fn intersection_observation_targets(
        &self,
    ) -> Vec<(u64, DomKey, Option<DomKey>, RootMargin)> {
        crate::tok_host::intersection_observation_targets()
    }
    pub fn run_intersection_observers_with_geometry(
        &mut self,
        _geometry: &HashMap<(u64, DomKey), ComputedIntersection>,
        _time_ms: f64,
        _viewport_scroll: (f32, f32),
    ) {
        self.realm.run_intersection_observers();
    }
    pub fn deliver_pending_intersection_entries(&mut self) {
        self.realm.deliver_pending_intersection_entries();
    }
    pub fn run_turn(&mut self) -> Result<TurnOutcome, JsError> {
        if !self.queued.is_empty() {
            self.drain_queued();
            self.realm.script_task_checkpoint()?;
            return Ok(TurnOutcome::RanTask);
        }
        self.poll_pending_modules();
        self.realm.run_turn()
    }
    fn poll_pending_modules(&mut self) {
        let ids: Vec<u64> = self.pending_modules.keys().copied().collect();
        for id in ids {
            if let Some(result) = self.realm.poll_module(id) {
                self.pending_modules.remove(&id);
                if let Err(e) = result {
                    // Poll-time failures record as script
                    // errors (never deopt: the entry module
                    // may already have run).
                    self.script_errors.push(match e {
                        JsError::Exception(message) => message,
                        other => other.to_string(),
                    });
                }
            }
        }
    }
    pub fn run_until_idle(&mut self) -> Result<(), JsError> {
        self.drain_queued();
        self.realm.run_until_idle()?;
        self.poll_pending_modules();
        Ok(())
    }
    pub fn drive_until_idle_or_timeout(&mut self, budget: Duration) -> Result<(), JsError> {
        let started = Instant::now();
        loop {
            if started.elapsed() >= budget {
                return Ok(());
            }
            let outcome = self.run_turn()?;
            if !self.work_pending() {
                return Ok(());
            }
            if outcome == TurnOutcome::Idle {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

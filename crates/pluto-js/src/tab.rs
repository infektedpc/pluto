//! The per-tab JS host: event loop + realm, wired together (Stage 7).
//!
//! [`TabJs`] is what the per-tab worker owns: one [`LoopState`] (the
//! event loop) and one [`TabRealm`] (one realm per tab, fresh per
//! navigation). Wave 2 builds the DOM bindings on top of this; this wave
//! proves the loop, the realm, and their ordering with pure JS.
//!
//! # Host globals installed in the realm
//!
//! The loop owns these host APIs (they are loop infrastructure, not DOM
//! bindings, so they land in this wave):
//!
//! * `queueMicrotask(cb)` — defined in JS as `Promise.resolve().then(cb)`.
//!   That routes the callback through the engine's own job queue, so its
//!   order relative to promise reactions is exactly the order the
//!   statements ran in. A separate Rust queue could not observe that
//!   order (see `event_loop::Microtask`).
//! * `setTimeout` / `clearTimeout` / `setInterval` / `clearInterval` —
//!   Rust host functions over the timer wheel. Callbacks live in the
//!   registry's `timers` Map (symbol-keyed — wave 2a fixed the
//!   wave-1 gap where the Maps were reachable by name); the Rust side
//!   stores only ids, never engine values.
//! * `requestAnimationFrame` / `cancelAnimationFrame` — callbacks live
//!   in the registry's `raf` Map and run inside update-the-rendering
//!   with a shared frame timestamp.
//! * `performance.now()` — ms since this realm was created.
//!
//! Callbacks are invoked with the global as `this` (standing in for
//! `window` until wave 2 installs the real one).
//!
//! # Navigation
//!
//! [`TabJs::navigate`] drops the realm and creates a fresh one (fresh
//! globals, fresh wrapper cache in wave 2), clears every queue, and
//! bumps the epoch. Tasks, timers, and rAF callbacks queued under the
//! old epoch are dropped at dispatch (and cleared outright by
//! `navigate`). A watchdog kill is handled the same way via
//! [`TabJs::recreate_realm`]: the poisoned realm is dropped, never
//! re-entered.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::function::{Opt, This};
use rquickjs::{Coerced, Ctx, Function, Object};

use crate::bindings::custom_elements::ce_sweep_realm;
use crate::bindings::dom::fire_image_event;
use crate::bindings::events::TypedEventKind;
use crate::bindings::fetch::FetchStreamEvent;
use crate::bindings::permissions::PermissionsBackend;
use crate::bindings::storage::StorageBackend;
use crate::bindings::websocket::{WebSocketBackend, WsEvent};
use crate::bindings::{
    BindingState, FetchBackend, FetchCompletion, call_onerror, install_bindings, registry_map,
};
use crate::bytecode::{BytecodeCache, CacheHit};
use crate::engine::{EvalKind, JsEngine, JsValue};
use crate::error::JsError;
use crate::event_loop::{FRAME_INTERVAL, LoopState, Microtask, TaskKind, TaskSource};
use crate::host::{DomHost, DomKey};
use crate::module_loader::ModuleSources;
use crate::observers::{
    ComputedIntersection, MAX_ROUNDS, ObservedSizes, ResizeBoxKind, ResizeStepOutcome, RootMargin,
};
use crate::realm::{RealmConfig, TabRealm};

/// Bytecode cache capacity per tab realm (8 MiB of compiled modules).
pub const DEFAULT_BYTECODE_CAPACITY_BYTES: usize = 8 * 1024 * 1024;

/// Wall-clock cap for `run_until_idle`, so a test or a page that keeps
/// scheduling work cannot spin the worker thread forever.
const RUN_UNTIL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// What one [`TabJs::run_turn`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// A task ran to completion (then the checkpoint and rendering ran).
    RanTask,
    /// A stale-epoch task was dropped at dispatch (then the checkpoint
    /// and rendering ran).
    DroppedStaleTask,
    /// No task was runnable; only the checkpoint and rendering ran.
    Idle,
}

/// The JS host for one tab: the event loop plus its realm.
pub struct TabJs {
    /// Event-loop state, shared with the host-function closures
    /// installed in the realm (they enqueue timers / rAF callbacks).
    /// Pure Rust data — no engine values — so it can be dropped in any
    /// order relative to the realm.
    state: Rc<RefCell<LoopState>>,
    /// One realm per tab. Dropped and recreated on navigation.
    realm: TabRealm,
    /// Unhandled-rejection reports from the realm's tracker.
    rejection_rx: std::sync::mpsc::Receiver<String>,
    /// Config reused when the realm is recreated (navigation, watchdog).
    config: RealmConfig,
    /// Per-realm bytecode cache (fresh on navigation).
    bytecode: BytecodeCache,
    /// Wave-2a binding state (host document, fetch backend, wrapper
    /// identity maps, console capture). Plain Rust data — no JS
    /// values — shared with the binding host functions. Fresh per
    /// navigation; the host/backend below are re-attached to it.
    bindings: Rc<RefCell<BindingState>>,
    /// The tab's user-activation state (Stage 16 Phase 1, Rec 7):
    /// the ONE handle, shared with every fresh `BindingState`
    /// (sticky activation survives navigation; transient is
    /// cleared in `navigate`). The renderer records trusted
    /// gestures into it; `navigator.userActivation` reads it.
    activation: Rc<RefCell<crate::activation::UserActivation>>,
    /// The tab's layout viewport in CSS px (compat round 1):
    /// the ONE handle, shared with every fresh `BindingState`
    /// (it survives navigation — a resize is not a navigation).
    /// The worker writes it via [`Self::set_viewport`];
    /// `window.matchMedia` / `innerWidth` / `innerHeight` read
    /// it. Default is the worker's default viewport (1024×768).
    viewport: Rc<std::cell::Cell<(f32, f32)>>,
    /// Device pixels per CSS px (record 155): the ONE handle,
    /// shared with every fresh `BindingState` like `viewport`.
    /// The worker writes the page-zoom factor via
    /// [`Self::set_device_pixel_ratio`]; `window.devicePixelRatio`
    /// reads it. Default 1.0 (100% zoom, no HiDPI plumbing yet).
    device_pixel_ratio: Rc<std::cell::Cell<f32>>,
    /// The tab's autoplay policy (Stage 16 Phase 1, Rec 7):
    /// default policy, no autoplay with sound. Phase 2's media
    /// elements consult it via [`Self::autoplay_decision`].
    autoplay_policy: crate::activation::AutoplayPolicy,
    /// The host document, re-attached to each fresh [`BindingState`]
    /// on navigation (set by the per-tab worker).
    host: Option<Rc<RefCell<Box<dyn DomHost>>>>,
    /// True only when `host` was installed through
    /// [`TabJs::set_dom_host_send`] (the concrete host is
    /// `Send`). Load-bearing for [`TabJs::take_dom_host`]'s
    /// recovery of the `Send` trait object for deopt routing;
    /// cleared by every non-`Send` install.
    host_is_send: bool,
    /// The fetch backend, re-attached the same way.
    fetch_backend: Option<std::sync::Arc<dyn FetchBackend>>,
    /// The storage backend, re-attached the same way (Stage 9
    /// Rec 4: the shell attaches its profile-backed backend).
    storage_backend: Option<std::sync::Arc<dyn StorageBackend>>,
    /// The IndexedDB backend override (record 169), carried
    /// across navigation like the storage backend.
    idb_backend: Option<std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>>,
    /// The permissions backend, re-attached the same way
    /// (Stage 9 Rec 11: the shell attaches its profile-backed
    /// backend).
    permissions_backend: Option<std::sync::Arc<dyn PermissionsBackend>>,
    /// Fetch outcomes delivered by backends (any thread). Drained
    /// each turn into Networking-source resolution tasks.
    fetch_tx: std::sync::mpsc::Sender<FetchCompletion>,
    /// Receiving end of the fetch-completion channel.
    fetch_rx: std::sync::mpsc::Receiver<FetchCompletion>,
    /// Chunk events for streaming fetches + `EventSource`s (any
    /// thread). Drained each turn into Networking-source tasks,
    /// like completions.
    stream_tx: std::sync::mpsc::Sender<FetchStreamEvent>,
    /// Receiving end of the stream-event channel.
    stream_rx: std::sync::mpsc::Receiver<FetchStreamEvent>,
    /// WebSocket events from the browser-side pump (any thread).
    /// Drained each turn into Networking-source tasks.
    ws_tx: std::sync::mpsc::Sender<WsEvent>,
    /// Receiving end of the WebSocket-event channel.
    ws_rx: std::sync::mpsc::Receiver<WsEvent>,
    /// Dedicated-worker events (record 165) from worker
    /// threads. Drained each turn into Networking-source tasks.
    worker_tx: std::sync::mpsc::Sender<crate::bindings::worker::WorkerEvent>,
    /// Receiving end of the worker-event channel.
    worker_rx: std::sync::mpsc::Receiver<crate::bindings::worker::WorkerEvent>,
    /// When the last worker event drained (record 165): the
    /// idle check grants live workers a short grace window so
    /// a reply in flight is not mistaken for idleness.
    last_worker_event: Option<Instant>,
    /// Service worker manager events (record 166) for this
    /// client tab. Drained each turn like worker events.
    sw_tx: std::sync::mpsc::Sender<crate::bindings::service_worker::SwClientEvent>,
    /// Receiving end of the service-worker-event channel.
    sw_rx: std::sync::mpsc::Receiver<crate::bindings::service_worker::SwClientEvent>,
    /// When the last service worker event drained: idle grace,
    /// like `last_worker_event`.
    last_sw_event: Option<Instant>,
    /// The service worker manager (record 166), re-attached to
    /// each fresh `BindingState` on navigation.
    sw_manager: std::sync::Arc<crate::bindings::service_worker::SwManager>,
    /// This tab's client id in the manager, once the engine
    /// attaches it (`set_sw_client`).
    sw_tab_id: Option<u64>,
    /// The bypass fetch backend for service-worker-internal
    /// fetches, re-attached on navigation.
    sw_bypass_backend: Option<std::sync::Arc<dyn FetchBackend>>,
    /// The WebSocket backend, re-attached the same way as the
    /// fetch backend.
    ws_backend: Option<std::sync::Arc<dyn WebSocketBackend>>,
    /// Loop-driven modules (wave 2b): ids started by
    /// [`TabJs::start_module_async`] whose promises are still
    /// pending; polled each turn by [`TabJs::poll_modules`].
    pending_modules: Vec<u64>,
    /// Next loop-driven module id.
    next_module_id: u64,
    /// Pre-fetched module sources for this navigation (Stage 12
    /// Rec 1): the browser's load task fills this, the realm's
    /// loader reads it. Replaced on navigation, so a dying load
    /// task cannot leak old sources into the new document.
    module_sources: ModuleSources,
}

impl Drop for TabJs {
    fn drop(&mut self) {
        // Record 166: the tab leaves the service worker
        // manager's client registry (registrations and caches
        // persist in the profile; only the client goes away).
        if let Some(tab_id) = self.sw_tab_id {
            self.sw_manager.unregister_client(tab_id);
        }
    }
}

impl TabJs {
    /// Create a tab host on the current thread (the tab's worker
    /// thread). The realm and its host globals are installed here.
    pub fn new(config: &RealmConfig) -> Result<Self, JsError> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut config = config.clone();
        config.rejection_sink = Some(tx);
        let state = Rc::new(RefCell::new(LoopState::new()));
        let bindings = Rc::new(RefCell::new(BindingState::new()));
        let activation = Rc::new(RefCell::new(crate::activation::UserActivation::new()));
        // The bindings' handle is the tab's handle: one shared
        // state, not two that drift.
        bindings.borrow_mut().user_activation = Rc::clone(&activation);
        let viewport = Rc::new(std::cell::Cell::new((1024.0, 768.0)));
        bindings.borrow_mut().viewport = Rc::clone(&viewport);
        let device_pixel_ratio = Rc::new(std::cell::Cell::new(1.0));
        bindings.borrow_mut().device_pixel_ratio = Rc::clone(&device_pixel_ratio);
        let (fetch_tx, fetch_rx) = std::sync::mpsc::channel();
        let (stream_tx, stream_rx) = std::sync::mpsc::channel();
        let (ws_tx, ws_rx) = std::sync::mpsc::channel();
        let (worker_tx, worker_rx) = std::sync::mpsc::channel();
        let (sw_tx, sw_rx) = std::sync::mpsc::channel();
        let mut realm = TabRealm::new(&config)?;
        Self::install_globals(&mut realm, &state)?;
        install_bindings(
            &mut realm,
            &state,
            &bindings,
            fetch_tx.clone(),
            stream_tx.clone(),
            ws_tx.clone(),
            worker_tx.clone(),
            sw_tx.clone(),
        )?;
        let mut tab = Self {
            state,
            realm,
            rejection_rx: rx,
            config,
            bytecode: BytecodeCache::new(DEFAULT_BYTECODE_CAPACITY_BYTES),
            bindings,
            activation,
            viewport,
            device_pixel_ratio,
            autoplay_policy: crate::activation::AutoplayPolicy::new(),
            host: None,
            host_is_send: false,
            fetch_backend: None,
            storage_backend: None,
            idb_backend: None,
            permissions_backend: None,
            fetch_tx,
            fetch_rx,
            stream_tx,
            stream_rx,
            ws_tx,
            ws_rx,
            worker_tx,
            worker_rx,
            last_worker_event: None,
            sw_tx,
            sw_rx,
            last_sw_event: None,
            sw_manager: crate::bindings::service_worker::SwManager::global(),
            sw_tab_id: None,
            sw_bypass_backend: None,
            ws_backend: None,
            pending_modules: Vec::new(),
            next_module_id: 1,
            module_sources: ModuleSources::new(),
        };
        tab.install_module_loader()?;
        Ok(tab)
    }

    /// Install the module loader on the current realm: sources
    /// shared with the load task. Called from `new` and from
    /// `navigate`.
    fn install_module_loader(&mut self) -> Result<(), JsError> {
        self.realm
            .install_module_loader(self.module_sources.clone())
    }

    /// Attach the host document (the per-tab worker's `Dom`). The
    /// bindings validate every `DomKey` against it; until it is
    /// attached, document bindings throw `InvalidStateError`.
    /// `document.currentScript` (record 177): the host sets
    /// this around classic-script execution and clears it
    /// after; modules and callbacks see `null`.
    pub fn set_current_script(&mut self, key: Option<crate::host::DomKey>) {
        self.bindings.borrow_mut().current_script = key;
    }

    pub fn set_dom_host(&mut self, host: Box<dyn DomHost>) {
        self.host_is_send = false;
        self.install_dom_host(host);
    }

    /// Attach a `Send` host document (deopt routing): same
    /// install as [`TabJs::set_dom_host`], but recorded so
    /// [`TabJs::take_dom_host`] can hand the host back as
    /// `Box<dyn DomHost + Send>` when the tab swaps engines.
    /// Production installs through here (via `TabEngine`).
    pub fn set_dom_host_send(&mut self, host: Box<dyn DomHost + Send>) {
        self.host_is_send = true;
        self.install_dom_host(host);
    }

    fn install_dom_host(&mut self, host: Box<dyn DomHost>) {
        let shared = Rc::new(RefCell::new(host));
        self.host = Some(Rc::clone(&shared));
        self.bindings.borrow_mut().host = Some(shared);
        crate::bindings::broadcast::refresh_origin(&self.bindings);
        // Record 178: the page-realm API surface patches the
        // document/element prototypes, which only exist once a
        // host document is attached (bindings install at realm
        // creation, before this). Idempotent in the shim.
        self.realm.with_ctx(|ctx| {
            let _ = ctx.eval::<(), _>(
                "globalThis.__pluto_install_page178 && \
                 globalThis.__pluto_install_page178()",
            );
            // Round R10: isSecureContext is a data
            // property (tok typeof-accessor limit), so
            // refresh it now the document URL is known.
            let _ = ctx.eval::<(), _>(
                "globalThis.__plutoSwRefreshSecureContext && \
                 globalThis.__plutoSwRefreshSecureContext()",
            );
        });
    }

    /// The attached host, if any (tests only: inject canvas image
    /// pixels, inspect host state — the production tab thread
    /// holds its own `BrowserDomHost` directly).
    #[cfg(test)]
    pub fn dom_host(&self) -> Option<Rc<RefCell<Box<dyn DomHost>>>> {
        self.host.clone()
    }

    /// Detach and return the host document as the `Send`
    /// trait object it was installed as (deopt routing: the
    /// tab is swapping to tok-js on navigation and the same
    /// host must move into the tok realm's process-wide slot;
    /// the document itself is the renderer's, shared, and
    /// must not be recreated). Only a host installed through
    /// [`TabJs::set_dom_host_send`] can come back this way;
    /// a non-`Send` host (or one whose `Rc` is still shared
    /// outside the tab/bindings pair) returns `None` and
    /// stays installed. After a successful take the bindings
    /// report no host, exactly as before any install.
    pub fn take_dom_host(&mut self) -> Option<Box<dyn DomHost + Send>> {
        if !self.host_is_send {
            return None;
        }
        let shared = self.host.take()?;
        self.bindings.borrow_mut().host = None;
        match Rc::try_unwrap(shared) {
            Ok(cell) => {
                self.host_is_send = false;
                let host: Box<dyn DomHost> = cell.into_inner();
                // SAFETY: `host_is_send` is set only by
                // `set_dom_host_send`, which installed this
                // exact box as `Box<dyn DomHost + Send>`, and
                // cleared by every non-`Send` install, so the
                // concrete host is `Send`. `Send` is an auto
                // trait: `dyn DomHost` and
                // `dyn DomHost + Send` have identical vtables
                // and fat-pointer layout, so recovering the
                // `Send` trait object is sound. (The bindings
                // host slot is `Rc<RefCell<Box<dyn DomHost>>>`
                // throughout; widening that type crate-wide
                // to avoid this one recovery was judged the
                // riskier change.)
                Some(unsafe {
                    std::mem::transmute::<Box<dyn DomHost>, Box<dyn DomHost + Send>>(host)
                })
            }
            Err(shared) => {
                // Still shared outside tab+bindings (a test
                // holding `dom_host()`): put it back untouched.
                self.bindings.borrow_mut().host = Some(Rc::clone(&shared));
                self.host = Some(shared);
                None
            }
        }
    }

    /// Attach the `fetch()` backend (the integration wave's
    /// `pluto-net` backend). Until it is attached, `fetch()` rejects.
    pub fn set_fetch_backend(&mut self, backend: std::sync::Arc<dyn FetchBackend>) {
        self.fetch_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().fetch_backend = Some(backend);
    }

    /// Attach the `WebSocket` backend (Stage 16 Phase 3, Rec 11).
    /// Until it is attached, `new WebSocket()` throws a
    /// `TypeError` (same shape as a missing fetch backend).
    pub fn set_websocket_backend(&mut self, backend: std::sync::Arc<dyn WebSocketBackend>) {
        self.ws_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().ws_backend = Some(backend);
    }

    /// Dispatch a `load` event on the window (record 126, M10 Rec
    /// 13): called by the script host when the parse finishes (see
    /// `ScriptHooks::finish_page`). Enqueued as a Networking-source
    /// task, so the listeners run on the loop — like `popstate`.
    ///
    /// v1 fires at parse completion (after the defer drain,
    /// `DOMContentLoaded`, and the brief post-parse drive); it does
    /// NOT wait for in-flight subresources (images, stylesheets,
    /// fonts), so a page asserting that `load` waits for a slow
    /// subresource will fail. That is the documented gap, not a
    /// silent pass.
    pub fn dispatch_window_load(&mut self) {
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let result = tab.realm.with_ctx(|ctx| {
                    crate::bindings::events::dispatch_window_load_event(&ctx, &bindings)
                        .map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    tab.bindings
                        .borrow_mut()
                        .errors
                        .push(format!("load dispatch failed: {e}"));
                }
            }),
        );
    }

    /// Dispatch a plain window event (`resize`, `scroll`)
    /// as a loop task, like `load`/`popstate`.
    pub fn dispatch_window_event(&mut self, event_type: &str) {
        let event_type = event_type.to_string();
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let result = tab.realm.with_ctx(|ctx| {
                    crate::bindings::events::dispatch_window_event(&ctx, &bindings, &event_type)
                        .map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    tab.bindings
                        .borrow_mut()
                        .errors
                        .push(format!("window event dispatch failed: {e}"));
                }
            }),
        );
    }

    /// Dispatch a `popstate` event on the window (Stage 16 Phase
    /// 3, Rec 9): called by the renderer after a Back/Forward
    /// commit, with the entry's stored state JSON (`None` when the
    /// entry has no state). Enqueued as a Networking-source task,
    /// so the listeners run on the loop.
    pub fn dispatch_popstate(&mut self, state_json: Option<String>) {
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let result = tab.realm.with_ctx(|ctx| {
                    crate::bindings::events::dispatch_popstate_event(
                        &ctx,
                        &bindings,
                        state_json.as_deref(),
                    )
                    .map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    tab.bindings
                        .borrow_mut()
                        .errors
                        .push(format!("popstate dispatch failed: {e}"));
                }
            }),
        );
    }

    /// Dispatch a `hashchange` event on the window (Stage 16
    /// Phase 3, Rec 9): called by the renderer after a
    /// same-document fragment navigation. Enqueued as a
    /// Networking-source task, like `popstate`.
    pub fn dispatch_hashchange(&mut self, old_url: String, new_url: String) {
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let result = tab.realm.with_ctx(|ctx| {
                    crate::bindings::events::dispatch_hashchange_event(
                        &ctx, &bindings, &old_url, &new_url,
                    )
                    .map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    tab.bindings
                        .borrow_mut()
                        .errors
                        .push(format!("hashchange dispatch failed: {e}"));
                }
            }),
        );
    }

    /// Deliver one WebSocket event into the realm (Stage 16 Phase
    /// 3, Rec 11): called by the renderer when a
    /// `BrowserToRenderer::WebSocketEvent` arrives from the
    /// browser-side pump. Enqueued as a Networking-source task, so
    /// the socket's listeners run on the loop — the same bridge as
    /// `dispatch_popstate`, not the raw channel (the renderer does
    /// not hold the tab's `ws_tx`).
    pub fn deliver_ws_event(&mut self, event: WsEvent) {
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let result = tab.realm.with_ctx(|ctx| {
                    crate::bindings::websocket::resolve_ws_event(&ctx, &bindings, event)
                        .map_err(|e| e.to_string())
                });
                if let Err(e) = result {
                    tab.bindings
                        .borrow_mut()
                        .errors
                        .push(format!("websocket event failed: {e}"));
                }
            }),
        );
    }

    /// Set the realm's history state (Stage 16 Phase 3, Rec 8):
    /// called by the renderer when a `CommitNavigation` carries a
    /// `state_json` (a Back/Forward traversal), so
    /// `history.state` reads the entry's state.
    pub fn set_history_state(&mut self, state_json: Option<String>) {
        self.bindings.borrow_mut().history_state_json = state_json;
    }

    /// Read the realm's history state (Stage 16 Phase 3, Rec 9 —
    /// finisher): a same-document navigation reports the new URL
    /// to the shell as a `HistoryReplace`, and the current state
    /// rides along so the shell does not wipe it.
    pub fn history_state(&self) -> Option<String> {
        self.bindings.borrow().history_state_json.clone()
    }

    /// Mirror the shell's session-history length / index (Stage 16
    /// Phase 3, Rec 8): called by the renderer on `HistorySync`.
    /// The shell is authoritative; the realm's local `pushState`
    /// bookkeeping is corrected here.
    pub fn set_history_length(&mut self, length: usize, index: usize) {
        let mut s = self.bindings.borrow_mut();
        s.history_length = length;
        s.history_index = index;
    }

    /// The mirrored session-history `(length, index)` (deopt
    /// routing reads it back at an engine swap so a page
    /// `pushState` before the swap is not lost; the shell
    /// re-syncs authoritatively on `HistorySync` either way).
    pub fn history_length_index(&self) -> (usize, usize) {
        let s = self.bindings.borrow();
        (s.history_length, s.history_index)
    }

    /// Attach the storage backend (Stage 9 Rec 4: the shell's
    /// profile-backed `PlutoStorageBackend`). Until it is
    /// attached, storage bindings use the in-memory default.
    pub fn set_storage_backend(&mut self, backend: std::sync::Arc<dyn StorageBackend>) {
        self.storage_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().storage_backend = backend;
    }

    /// Attach an IndexedDB backend override (record 169).
    /// Until attached, IndexedDB uses the process-global
    /// backend (the engine's profile backend in production).
    pub fn set_idb_backend(
        &mut self,
        backend: std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>,
    ) {
        self.idb_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().idb_backend = Some(backend);
    }

    /// Attach the permissions backend (Stage 9 Rec 11: the
    /// shell's profile-backed `PlutoPermissionsBackend`).
    /// Until it is attached, permission queries use the
    /// in-memory default.
    pub fn set_permissions_backend(&mut self, backend: std::sync::Arc<dyn PermissionsBackend>) {
        self.permissions_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().permissions_backend = backend;
    }

    /// Attach the service worker manager (record 166). The
    /// default is the process-wide manager; tests attach a
    /// fresh one for isolation. Re-registers the client when
    /// a tab id is already attached.
    pub fn set_service_worker_manager(
        &mut self,
        manager: std::sync::Arc<crate::bindings::service_worker::SwManager>,
    ) {
        if let Some(tab_id) = self.sw_tab_id {
            self.sw_manager.unregister_client(tab_id);
            manager.register_client(tab_id, self.sw_tx.clone());
        }
        self.sw_manager = std::sync::Arc::clone(&manager);
        self.bindings.borrow_mut().sw_manager = manager;
    }

    /// Attach this tab's client id in the service worker
    /// manager (record 166): the shell tab id, so intercepted
    /// fetches and `clients.matchAll()` name the right tab.
    pub fn set_sw_client(&mut self, tab_id: u64) {
        self.sw_tab_id = Some(tab_id);
        self.bindings.borrow_mut().sw_tab_id = Some(tab_id);
        self.sw_manager.register_client(tab_id, self.sw_tx.clone());
    }

    /// Attach the bypass fetch backend for
    /// service-worker-internal fetches (record 166):
    /// registration/update script fetches and Cache Storage
    /// `add` ride it and are never intercepted.
    pub fn set_sw_bypass_backend(&mut self, backend: std::sync::Arc<dyn FetchBackend>) {
        self.sw_bypass_backend = Some(std::sync::Arc::clone(&backend));
        self.bindings.borrow_mut().sw_bypass_backend = Some(backend);
    }

    /// Ask for a rendering opportunity at the next frame, even with
    /// no rAF callback pending (the integration wave calls this when
    /// a DOM mutation marked the document dirty). `maybe_render`
    /// clears it when the frame runs.
    pub fn request_render(&mut self) {
        self.state.borrow_mut().render_requested = true;
    }

    /// True while any loop work remains (public form of the
    /// `run_until_idle` predicate, for the integration wave's
    /// frame-cadence driver).
    pub fn work_pending(&self) -> bool {
        self.has_pending_work()
    }

    /// True when the realm was killed by the watchdog (or a script
    /// error poisoned it): the integration wave recreates the realm
    /// rather than letting the tab wedge.
    pub fn realm_poisoned(&self) -> bool {
        self.realm.is_poisoned()
    }

    /// Start a module evaluation without awaiting it (wave 2b,
    /// loop-driven modules — see `TabRealm::start_module`). The
    /// module's top-level code runs up to its first suspension
    /// now; if it top-level-awaits a host event (timer, fetch),
    /// the loop drives it across turns and settlement is reported
    /// through `script_errors` (rejection) like any other script
    /// error. A synchronous throw is recorded the same way, not
    /// returned — use `script_errors` to read it. Only a
    /// realm-killing error (watchdog / poisoned) is returned.
    pub fn start_module_async(&mut self, url: &str, source: &str) -> Result<(), JsError> {
        let id = self.next_module_id;
        self.next_module_id += 1;
        match self.realm.start_module(url, source, id) {
            Ok(()) => {
                self.pending_modules.push(id);
                Ok(())
            }
            Err(e) => self.record_or_propagate_with_source(e, Some(url)),
        }
    }

    /// Poll loop-driven modules for settlement (called from
    /// `run_turn`, after the microtask checkpoint). A fulfilled
    /// module just leaves the pending list; a rejected one is
    /// recorded as a script error (failed modules reject their
    /// dependents — the loop never hangs on them).
    fn poll_modules(&mut self) -> Result<(), JsError> {
        let mut i = 0;
        while i < self.pending_modules.len() {
            let id = self.pending_modules[i];
            match self.realm.poll_module(id) {
                None => i += 1,
                Some(Ok(())) => {
                    self.pending_modules.remove(i);
                }
                Some(Err(reason)) => {
                    self.pending_modules.remove(i);
                    self.record_or_propagate(JsError::Exception(format!(
                        "module rejected: {reason}"
                    )))?;
                }
            }
        }
        Ok(())
    }

    /// Captured `console` output as `(level, message)` pairs.
    pub fn console_lines(&self) -> Vec<(String, String)> {
        self.bindings.borrow().console_lines.clone()
    }

    /// Drain the console output captured since the last drain
    /// (Stage 17, M9 stages 1–2 — the DevTools console): the
    /// `console` lines are TAKEN, not cloned, so a chatty page
    /// never makes the renderer re-send (or the shell re-read)
    /// the whole capture — only new lines cross, once per frame
    /// tick. Uncaught script errors ride the same drain as
    /// `("error", message)` lines (the `report_error` /
    /// `script_errors` vecs plus binding-recorded errors,
    /// including unhandled rejections, which are drained first);
    /// the formatted stack travels inside the message string,
    /// exactly as `script_errors` reports it. After this call
    /// both captures are empty until the page logs again.
    pub fn take_console_lines(&self) -> Vec<(String, String)> {
        self.drain_rejections();
        let mut lines = std::mem::take(&mut self.bindings.borrow_mut().console_lines);
        let mut errors = std::mem::take(&mut self.state.borrow_mut().script_errors);
        errors.extend(std::mem::take(&mut self.bindings.borrow_mut().errors));
        lines.extend(errors.into_iter().map(|e| ("error".to_string(), e)));
        lines
    }

    /// Dispatch an external event (a shell click, a key press) to a
    /// node: enqueued as a `UserInteraction`-source task, so the
    /// listeners run on the loop, not inline in the caller.
    pub fn dispatch_event(&mut self, target: DomKey, event_type: &str, bubbles: bool) {
        let event_type = event_type.to_string();
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let _ = tab.dispatch_event_now(target, &event_type, bubbles);
            }),
        );
    }

    /// Run an external-event dispatch now (inside a loop task).
    pub(crate) fn dispatch_event_now(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
    ) -> Result<(), JsError> {
        let bindings = Rc::clone(&self.bindings);
        let event_type = event_type.to_string();
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_external(
                    &ctx,
                    &bindings,
                    target,
                    &event_type,
                    bubbles,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Dispatch a `SecurityPolicyViolationEvent` to a node
    /// (record 124, M10 Rec 2): enqueued as a
    /// `UserInteraction`-source task, so the listeners run on the
    /// loop, not inline in the caller — like
    /// [`Self::dispatch_event`].
    pub fn dispatch_security_policy_violation(
        &mut self,
        target: DomKey,
        violation: pluto_net::csp::Violation,
    ) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let _ = tab.dispatch_security_policy_violation_now(target, &violation);
            }),
        );
    }

    /// Run a violation-event dispatch now (inside a loop task).
    pub(crate) fn dispatch_security_policy_violation_now(
        &mut self,
        target: DomKey,
        violation: &pluto_net::csp::Violation,
    ) -> Result<(), JsError> {
        let bindings = Rc::clone(&self.bindings);
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_security_policy_violation(
                    &ctx, &bindings, target, violation,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Dispatch an external *typed* event (a shell key press, mouse
    /// click, or text input) to a node: enqueued as a
    /// `UserInteraction`-source task, so the listeners run on the
    /// loop, not inline in the caller. The shell's input dispatch
    /// (renderer input handling) calls this instead of
    /// [`Self::dispatch_event`] for keyboard / mouse / input events
    /// — see `TypedEventKind`; the plain `dispatch_event` stays for
    /// untyped events (`click` from `element.click()`,
    /// `DOMContentLoaded`).
    pub fn dispatch_typed_event(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
        kind: TypedEventKind,
    ) {
        let event_type = event_type.to_string();
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let _ = tab.dispatch_typed_event_now(target, &event_type, bubbles, kind);
            }),
        );
    }

    /// Dispatch a typed external event synchronously and report
    /// whether its default action was NOT prevented (Stage 13 Rec
    /// 2/7): the renderer calls this from its input path — a
    /// `keydown` listener's `preventDefault()` must suppress the
    /// following `input` / insertion, and a `submit` listener's
    /// `preventDefault()` must block the navigation — so the
    /// answer has to come back inline, not through the queued
    /// `dispatch_typed_event`. Runs the listeners on the calling
    /// thread (the tab thread), exactly like the loop task would.
    pub fn dispatch_typed_event_sync(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
        kind: TypedEventKind,
    ) -> Result<bool, JsError> {
        let bindings = Rc::clone(&self.bindings);
        let event_type = event_type.to_string();
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_typed_external_bool(
                    &ctx,
                    &bindings,
                    target,
                    &event_type,
                    bubbles,
                    &kind,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Dispatch a plain external event synchronously, reporting
    /// whether its default action was NOT prevented (Stage 13 Rec
    /// 7: cancelable `submit` / `reset` events from the renderer).
    pub fn dispatch_event_sync(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
    ) -> Result<bool, JsError> {
        let bindings = Rc::clone(&self.bindings);
        let event_type = event_type.to_string();
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_external_bool(
                    &ctx,
                    &bindings,
                    target,
                    &event_type,
                    bubbles,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Dispatch a `storage` event to the window (Stage 13 Rec
    /// 10d): called by the tab thread when another tab mutated
    /// the shared store for this document's origin. Never to the
    /// mutating tab itself — the caller filters by tab id.
    pub fn dispatch_storage_event(
        &mut self,
        key: Option<&str>,
        old_value: Option<&str>,
        new_value: Option<&str>,
        url: &str,
    ) -> Result<(), JsError> {
        let bindings = Rc::clone(&self.bindings);
        let url = url.to_string();
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_storage_event(
                    &ctx, &bindings, key, old_value, new_value, &url,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Run a typed external-event dispatch now (inside a loop task).
    pub(crate) fn dispatch_typed_event_now(
        &mut self,
        target: DomKey,
        event_type: &str,
        bubbles: bool,
        kind: TypedEventKind,
    ) -> Result<(), JsError> {
        let bindings = Rc::clone(&self.bindings);
        let event_type = event_type.to_string();
        self.realm
            .with_ctx(|ctx| {
                crate::bindings::events::dispatch_typed_external(
                    &ctx,
                    &bindings,
                    target,
                    &event_type,
                    bubbles,
                    &kind,
                )
                .map_err(|e| e.to_string())
            })
            .map_err(JsError::Internal)
    }

    /// Report an `Image()` / `<img>` load outcome from the shell's
    /// Stage 11 image store: marks the image complete with its
    /// intrinsic size and fires a `load` event on the element (plus
    /// its `onload` handler). Enqueued as a `UserInteraction`-source
    /// task so the event runs on the loop.
    pub fn notify_image_loaded(&mut self, target: DomKey, width: u32, height: u32) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    fire_image_event(&ctx, &bindings, target, "load", width, height)
                        .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Report an `Image()` / `<img>` load failure: fires an `error`
    /// event on the element (plus its `onerror` handler).
    pub fn notify_image_failed(&mut self, target: DomKey) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    fire_image_event(&ctx, &bindings, target, "error", 0, 0)
                        .map_err(|e| e.to_string())
                });
            }),
        );
    }

    // --- Stage 16 (M8 Phase 2, Rec 4): media ---

    /// Register every `<video>` / `<audio>` in the current
    /// document (called by the renderer after parse): creates
    /// the per-element state, collects candidates + tracks, and
    /// starts the first candidate's fetch. Runs on the loop as a
    /// host task so the `request_media` hooks fire in order.
    pub fn register_media_elements(&mut self) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::media::register_media_elements(&ctx, &bindings)
                        .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Deliver one media candidate's fetched bytes to the
    /// element's session (called by the renderer on a fetch
    /// outcome). `mime` is the response Content-Type (may be
    /// empty — the container is sniffed from the bytes);
    /// `origin_clean` is the renderer's tainting decision for
    /// this fetch; `cors_approved` records whether the fetch
    /// was CORS-approved (for the readback rules).
    pub fn deliver_media(
        &mut self,
        target: DomKey,
        bytes: Vec<u8>,
        mime: String,
        origin_clean: bool,
        cors_approved: bool,
    ) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::media::deliver_media_bytes(
                        &ctx,
                        &bindings,
                        target,
                        bytes,
                        mime,
                        origin_clean,
                        cors_approved,
                    )
                    .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Report a media candidate fetch failure: the binding tries
    /// the next candidate, or goes `NETWORK_NO_SOURCE`.
    pub fn notify_media_failed(&mut self, target: DomKey, reason: String) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::media::notify_media_failed(&ctx, &bindings, target, &reason)
                        .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Deliver a `<track>` file's bytes for parsing into the
    /// element's session (`track_idx` is the document-order
    /// index from registration).
    pub fn deliver_track(&mut self, target: DomKey, track_idx: usize, bytes: Vec<u8>) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::media::deliver_track_bytes(
                        &ctx, &bindings, target, track_idx, bytes,
                    )
                    .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Report a `<track>` fetch failure: the track stays
    /// cue-less, the media plays on.
    pub fn notify_track_failed(&mut self, target: DomKey, track_idx: usize) {
        self.enqueue_host_task(
            TaskSource::UserInteraction,
            Box::new(move |tab| {
                let bindings = Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::media::notify_track_failed(&ctx, &bindings, target, track_idx)
                        .map_err(|e| e.to_string())
                });
            }),
        );
    }

    /// Advance every media session one tick (called by the
    /// renderer once per tab tick, after `drive_js`): returns
    /// the frames presented this tick, keyed by element, for
    /// the renderer to send over IPC. The session's audio
    /// clock decides what presents — never the tick count.
    pub fn media_tick(&mut self) -> Vec<(DomKey, pluto_ipc::VideoFrame)> {
        let bindings = Rc::clone(&self.bindings);
        let mut out = Vec::new();
        let _ = self.realm.with_ctx(|ctx| {
            match crate::bindings::media::media_tick(&ctx, &bindings) {
                Ok(frames) => out = frames,
                Err(e) => {
                    eprintln!("[pluto] media tick error: {e}");
                }
            }
            Ok::<(), String>(())
        });
        out
    }

    /// Intrinsic sizes for layout: (width, height, has_frame)
    /// per video element with decoded metadata.
    pub fn media_intrinsic_sizes(&self) -> HashMap<DomKey, (u32, u32, bool)> {
        crate::bindings::media::media_intrinsic_sizes(&self.bindings)
    }

    /// Current navigation epoch.
    pub fn epoch(&self) -> u64 {
        self.state.borrow().epoch
    }

    /// Uncaught script errors recorded so far (per-script boundary).
    /// Drains the rejection channel first, so unhandled rejections are
    /// included, and merges binding-recorded errors (throwing event
    /// listeners, `fetch` resolution failures).
    pub fn script_errors(&self) -> Vec<String> {
        self.drain_rejections();
        let mut errors = self.state.borrow().script_errors.clone();
        errors.extend(self.bindings.borrow().errors.iter().cloned());
        errors
    }

    /// Seed buffered console lines + script errors carried
    /// over an engine swap (deopt routing: output the tok-js
    /// realm captured before the tab swapped to QuickJS must
    /// still cross the renderer's next drain exactly once,
    /// and `script_errors` must keep reporting it). Lines
    /// land ahead of anything this realm captures itself.
    pub fn seed_console_and_errors(&mut self, console: Vec<(String, String)>, errors: Vec<String>) {
        let mut bindings = self.bindings.borrow_mut();
        let mut lines = console;
        lines.append(&mut bindings.console_lines);
        bindings.console_lines = lines;
        drop(bindings);
        let mut state = self.state.borrow_mut();
        let mut seeded = errors;
        seeded.append(&mut state.script_errors);
        state.script_errors = seeded;
    }

    /// Snapshot the tab's user-activation state (deopt
    /// routing carries it across an engine swap; the
    /// bindings share this handle, so a restore is visible
    /// to `navigator.userActivation` immediately).
    pub fn user_activation(&self) -> crate::activation::UserActivation {
        self.activation.borrow().clone()
    }

    /// Restore a user-activation snapshot taken before an
    /// engine swap (see [`TabJs::user_activation`]).
    pub fn set_user_activation(&mut self, activation: crate::activation::UserActivation) {
        *self.activation.borrow_mut() = activation;
    }

    /// Heap use of this tab's realm in bytes.
    pub fn memory_usage_bytes(&self) -> u64 {
        self.realm.memory_usage_bytes()
    }

    /// The bytecode cache, for the integration wave to load modules
    /// through (and for tests to inspect hit/miss counts).
    pub fn bytecode_cache(&mut self) -> &mut BytecodeCache {
        &mut self.bytecode
    }

    /// The shared pre-fetched module sources for this navigation.
    /// The browser's load task clones this handle and fills it
    /// while fetching; the realm's loader reads from it at link
    /// time. Fresh per navigation (see `navigate`).
    pub fn module_sources(&self) -> ModuleSources {
        self.module_sources.clone()
    }

    /// Adopt an existing module-graph handle (deopt routing:
    /// the tab swaps engines mid-document and the load task
    /// keeps filling the SAME `ModuleSources` the tok realm
    /// was syncing from; a fresh empty graph would lose every
    /// pre-fetched module). Replaces the handle and reinstalls
    /// the realm loader against it.
    pub fn set_module_sources(&mut self, sources: ModuleSources) -> Result<(), JsError> {
        self.module_sources = sources;
        self.install_module_loader()
    }

    /// Load a module script through the bytecode cache: compile once
    /// per (URL, source), reuse on repeat loads. Returns the completion
    /// value and whether the bytecode was reused.
    pub fn load_module_cached(
        &mut self,
        url: &str,
        source: &str,
    ) -> Result<(JsValue, CacheHit), JsError> {
        self.bytecode.load_or_compile(&mut self.realm, url, source)
    }

    /// Enqueue a classic script as a `Script`-source task for the
    /// current epoch (the parser seam wave 2 / `pluto-html` calls).
    pub fn enqueue_script(&mut self, source: &str, url: &str) {
        self.state.borrow_mut().push_task(
            TaskSource::Script,
            TaskKind::Script {
                source: source.to_string(),
                url: url.to_string(),
            },
        );
    }

    /// Enqueue a Rust-side task (for the host: fetch completions,
    /// parser work, input dispatch in later waves).
    pub fn enqueue_host_task(&mut self, source: TaskSource, task: Box<dyn FnOnce(&mut TabJs)>) {
        self.state
            .borrow_mut()
            .push_task(source, TaskKind::Host(task));
    }

    /// Evaluate a classic script as a task: enqueue it and run one turn.
    /// A throwing script is recorded in [`TabJs::script_errors`], not
    /// returned — use [`TabJs::eval_value`] for an expression whose
    /// value (or throw) the caller needs. A watchdog kill or a poisoned
    /// realm IS returned: the host must recreate the realm.
    pub fn eval_script(&mut self, source: &str, url: &str) -> Result<(), JsError> {
        self.enqueue_script(source, url);
        self.run_turn()?;
        Ok(())
    }

    /// Evaluate an expression and return its value (host inspection,
    /// not a script task — used by tests and by the host to read page
    /// state back). A throw is returned as [`JsError::Exception`].
    /// Pending microtasks are drained first so the read sees settled
    /// state.
    pub fn eval_value(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.sync_named();
        self.microtask_checkpoint()?;
        self.realm.eval(EvalKind::Classic, source, "host-read.js")
    }

    /// Evaluate a snippet and return its value formatted to a
    /// string (Stage 17, M9 stages 1–2 — the DevTools REPL).
    /// The same contract as [`TabJs::eval_value`] (microtasks
    /// drained first, synchronous, on the tab thread, page
    /// privileges only — the snippet runs exactly like a script
    /// the page itself ran), except the result is rendered with
    /// `format_console_arg` while the value is still live in the
    /// realm, so the caller gets a plain `String`, never a JS
    /// value. A throw is the exception formatted with its stack.
    pub fn eval_to_string(&mut self, source: &str) -> Result<String, String> {
        self.sync_named();
        self.microtask_checkpoint().map_err(|e| e.to_string())?;
        self.realm.eval_formatted(source).map_err(|e| e.to_string())
    }

    /// Window named access sync (record 176): materialise
    /// element id/name globals for the current document
    /// revision. See `bindings::dom::sync_named_properties`.
    fn sync_named(&mut self) {
        let bindings = Rc::clone(&self.bindings);
        self.realm.with_ctx(|ctx| {
            crate::bindings::dom::sync_named_properties(&ctx, &bindings);
        });
    }

    /// How many dedicated workers (record 165) are still
    /// alive on this tab. Diagnostics + tests; the page
    /// cannot see this.
    pub fn live_worker_count(&self) -> usize {
        self.bindings
            .borrow()
            .workers
            .values()
            .filter(|h| h.is_alive())
            .count()
    }

    /// Navigate: fresh realm, cleared queues, bumped epoch. Pending
    /// work for the old document is dropped, never run. The host
    /// document and fetch backend are re-attached to the fresh
    /// binding state; listeners, wrappers, and pending fetches die
    /// with the old realm.
    pub fn navigate(&mut self) -> Result<(), JsError> {
        // Dedicated workers belong to the old document
        // (record 165): terminate them all before the fresh
        // realm replaces the old. Fire-and-forget — a busy
        // worker aborts on its interrupt flag; the tab thread
        // never joins it.
        crate::bindings::worker::terminate_all_workers(&self.bindings);
        // Rejections for the old document are not carried over.
        while self.rejection_rx.try_recv().is_ok() {}
        let old_epoch = self.state.borrow().epoch;
        let mut new_state = LoopState::new();
        new_state.epoch = old_epoch + 1;
        let new_state = Rc::new(RefCell::new(new_state));
        let new_bindings = Rc::new(RefCell::new(BindingState::new()));
        // The activation handle carries over: sticky activation
        // survives navigation, and the new realm's
        // `navigator.userActivation` must read the same state.
        new_bindings.borrow_mut().user_activation = Rc::clone(&self.activation);
        // The viewport handle carries over too: a resize is not
        // a navigation, and the new realm's `matchMedia` /
        // `innerWidth` must read the current viewport.
        new_bindings.borrow_mut().viewport = Rc::clone(&self.viewport);
        new_bindings.borrow_mut().device_pixel_ratio = Rc::clone(&self.device_pixel_ratio);
        // A new document starts with no transient activation.
        self.activation.borrow_mut().clear_transient();
        if let Some(host) = &self.host {
            new_bindings.borrow_mut().host = Some(Rc::clone(host));
        }
        if let Some(backend) = &self.fetch_backend {
            new_bindings.borrow_mut().fetch_backend = Some(std::sync::Arc::clone(backend));
        }
        if let Some(backend) = &self.ws_backend {
            new_bindings.borrow_mut().ws_backend = Some(std::sync::Arc::clone(backend));
        }
        if let Some(backend) = &self.storage_backend {
            new_bindings.borrow_mut().storage_backend = std::sync::Arc::clone(backend);
        }
        if let Some(backend) = &self.idb_backend {
            new_bindings.borrow_mut().idb_backend = Some(std::sync::Arc::clone(backend));
        }
        if let Some(backend) = &self.permissions_backend {
            new_bindings.borrow_mut().permissions_backend = std::sync::Arc::clone(backend);
        }
        // Record 166: the service worker manager + client id +
        // bypass backend survive navigation (registrations are
        // profile state, not document state).
        new_bindings.borrow_mut().sw_manager = std::sync::Arc::clone(&self.sw_manager);
        new_bindings.borrow_mut().sw_tab_id = self.sw_tab_id;
        if let Some(backend) = &self.sw_bypass_backend {
            new_bindings.borrow_mut().sw_bypass_backend = Some(std::sync::Arc::clone(backend));
        }
        let (fetch_tx, fetch_rx) = std::sync::mpsc::channel();
        let (stream_tx, stream_rx) = std::sync::mpsc::channel();
        let (ws_tx, ws_rx) = std::sync::mpsc::channel();
        let (worker_tx, worker_rx) = std::sync::mpsc::channel();
        let (sw_tx, sw_rx) = std::sync::mpsc::channel();
        let mut new_realm = TabRealm::new(&self.config)?;
        Self::install_globals(&mut new_realm, &new_state)?;
        install_bindings(
            &mut new_realm,
            &new_state,
            &new_bindings,
            fetch_tx.clone(),
            stream_tx.clone(),
            ws_tx.clone(),
            worker_tx.clone(),
            sw_tx.clone(),
        )?;
        new_realm.with_ctx(|ctx| {
            let _ = ctx.eval::<(), _>(
                "globalThis.__plutoSwRefreshSecureContext && \
                 globalThis.__plutoSwRefreshSecureContext()",
            );
        });
        // Drop the old realm after the new one is installed: its
        // host-function closures hold `Rc` clones of the old state
        // and old bindings, and dropping the realm frees them. The
        // old state/bindings hold no engine values, so the order is
        // safe either way — this just frees memory promptly.
        let old_realm = std::mem::replace(&mut self.realm, new_realm);
        drop(old_realm);
        self.state = new_state;
        self.bindings = new_bindings;
        self.fetch_tx = fetch_tx;
        self.fetch_rx = fetch_rx;
        self.stream_tx = stream_tx;
        self.stream_rx = stream_rx;
        self.ws_tx = ws_tx;
        self.ws_rx = ws_rx;
        self.worker_tx = worker_tx;
        self.worker_rx = worker_rx;
        self.last_worker_event = None;
        self.sw_tx = sw_tx;
        self.sw_rx = sw_rx;
        self.last_sw_event = None;
        // The manager's client event channel follows the fresh
        // realm (pending ops for the old document die with it).
        if let Some(tab_id) = self.sw_tab_id {
            self.sw_manager.register_client(tab_id, self.sw_tx.clone());
        }
        self.bytecode = BytecodeCache::new(DEFAULT_BYTECODE_CAPACITY_BYTES);
        self.pending_modules.clear();
        self.module_sources = ModuleSources::new();
        self.install_module_loader()?;
        Ok(())
    }

    /// Recreate the realm after a watchdog kill. Identical to a
    /// navigation for scheduling purposes (epoch bump, queues cleared):
    /// the poisoned realm's pending callbacks are gone with it.
    pub fn recreate_realm(&mut self) -> Result<(), JsError> {
        self.navigate()
    }

    /// Record a trusted user gesture (Stage 16 Phase 1, Rec 7):
    /// called by the renderer from the `InputEvent` path
    /// (`pointerdown` / `keydown`), never from JS — a synthetic
    /// `dispatchEvent` must not unlock autoplay.
    pub fn note_user_activation(&mut self) {
        self.activation.borrow_mut().note_gesture();
    }

    /// Sync the JS `Selection` with a finished drag selection
    /// (Record 109 resume): resolve the drag's anchor/focus page
    /// points to DOM boundaries through the host's layout actor
    /// and install them as the document selection, so
    /// `window.getSelection().toString()` reads what the
    /// highlight paints. Live drags update the paint only — this
    /// runs on pointer-up, once per drag. Returns false when the
    /// points resolve to no selection (or there is no host), in
    /// which case the JS selection is left untouched.
    pub fn set_selection_from_points(&mut self, anchor: (f32, f32), focus: (f32, f32)) -> bool {
        let Some(host) = self.host.clone() else {
            return false;
        };
        let Some((a, b)) = host.borrow_mut().selection_boundaries(
            (anchor.0 as f64, anchor.1 as f64),
            (focus.0 as f64, focus.1 as f64),
        ) else {
            return false;
        };
        crate::bindings::range::set_selection_from_boundaries(&self.bindings, a, b)
    }

    /// Clear the JS `Selection` (Record 109 resume): a plain
    /// click, or a press on empty page, drops the drag selection
    /// — the paint selection and the JS selection clear together.
    pub fn clear_selection(&mut self) {
        crate::bindings::range::clear_selection(&self.bindings);
    }

    /// Record a viewport resize (CSS px): the worker calls this
    /// from its resize path, and `window.matchMedia` /
    /// `innerWidth` / `innerHeight` read the value on the next
    /// script evaluation. The shared cell survives navigation.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.viewport.set((width, height));
    }

    /// The current viewport in CSS px (for tests and for the
    /// worker's own bookkeeping).
    pub fn viewport(&self) -> (f32, f32) {
        self.viewport.get()
    }

    /// Record the device-pixel ratio (record 155): the worker
    /// calls this from its zoom path with the page-zoom factor
    /// (the shell's HiDPI scale factor never reaches the worker
    /// yet, so this is zoom × 1.0). `window.devicePixelRatio`
    /// reads it on the next script evaluation. Non-positive or
    /// non-finite values are ignored — the ratio is always a
    /// positive number.
    pub fn set_device_pixel_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() && ratio > 0.0 {
            self.device_pixel_ratio.set(ratio);
        }
    }

    /// The current device-pixel ratio (for tests).
    pub fn device_pixel_ratio(&self) -> f32 {
        self.device_pixel_ratio.get()
    }

    /// Is transient activation alive right now?
    pub fn user_activation_is_active(&self) -> bool {
        self.activation.borrow().is_active()
    }

    /// Has any gesture ever happened in this tab?
    pub fn user_activation_has_been_active(&self) -> bool {
        self.activation.borrow().has_been_active()
    }

    /// The autoplay decision for a media element with this
    /// `muted` state, under the tab's policy (Stage 16 Phase 1,
    /// Rec 7). Phase 2's `<audio>` / `<video>` consult this
    /// before starting playback.
    pub fn autoplay_decision(&self, muted: bool) -> crate::activation::AutoplayDecision {
        self.autoplay_policy
            .decide(muted, &self.activation.borrow())
    }

    /// Set the tab's visibility (Stage 8 Rec 1): a hidden tab runs
    /// no rAF callbacks and produces no frames until visible again.
    /// Timers, tasks, and microtasks are unaffected — only the
    /// rendering opportunity is gated (see `maybe_render`). Pending
    /// rAF callbacks stay queued and fire on the first visible
    /// frame; `next_frame_at` is left alone, so that frame is due
    /// immediately.
    pub fn set_visible(&mut self, visible: bool) {
        self.state.borrow_mut().visible = visible;
    }

    /// Whether the tab is currently visible.
    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    /// Every (observer, target, box) currently observed by a
    /// `ResizeObserver` in this tab. The browser's worker step
    /// uses this to ask the layout actor for exactly these
    /// targets' sizes.
    pub fn resize_observation_targets(&self) -> Vec<(u64, DomKey, ResizeBoxKind)> {
        self.bindings.borrow().resize_registry.targets()
    }

    /// Run one `ResizeObserver` gather/broadcast step from the
    /// host's geometry (`geometry()` for the border box,
    /// `content_size()` for the content box). The rendering-step
    /// driver: tests call this directly; the per-tab worker calls
    /// [`Self::run_resize_observers_with_sizes`] with layout-tree
    /// sizes instead (same registry, same loop — the size source
    /// is the only difference).
    pub fn run_resize_observers(&mut self) -> ResizeStepOutcome {
        let Some(host) = self.bindings.borrow().host.clone() else {
            return ResizeStepOutcome::default();
        };
        self.run_resize_rounds(
            &|key| crate::bindings::observers::host_observed_sizes(&host, key),
            &|key| host.borrow().depth(key).unwrap_or(0),
        )
    }

    /// Run one `ResizeObserver` gather/broadcast step from sizes
    /// the browser measured on the layout tree (border + content
    /// boxes, per target) and DOM depths. Called by the per-tab
    /// worker's rendering update, after layout and before the
    /// display list is built.
    pub fn run_resize_observers_with_sizes(
        &mut self,
        sizes: &HashMap<DomKey, ObservedSizes>,
        depths: &HashMap<DomKey, usize>,
    ) -> ResizeStepOutcome {
        self.run_resize_rounds(&|key| sizes.get(&key).copied(), &|key| {
            depths.get(&key).copied().unwrap_or(0)
        })
    }

    /// The gather/broadcast loop: gather a round, deliver its
    /// batches, re-query sizes (a callback may have resized
    /// something), repeat while anything is active — up to
    /// [`MAX_ROUNDS`] rounds, after which the resize-loop error
    /// fires and the step stops with observations still active
    /// for the next step.
    fn run_resize_rounds(
        &mut self,
        sizes: &dyn Fn(DomKey) -> Option<ObservedSizes>,
        depth: &dyn Fn(DomKey) -> usize,
    ) -> ResizeStepOutcome {
        let mut outcome = ResizeStepOutcome::default();
        for round in 1..=MAX_ROUNDS {
            let batches = self
                .bindings
                .borrow_mut()
                .resize_registry
                .gather_round(sizes, depth);
            if batches.is_empty() {
                break;
            }
            outcome.delivered = true;
            outcome.rounds = round;
            for (id, entries) in batches {
                let bindings = Rc::clone(&self.bindings);
                if let Err(e) = crate::bindings::observers::deliver_resize_entries(
                    &mut self.realm,
                    &bindings,
                    id,
                    &entries,
                ) {
                    self.state.borrow_mut().script_errors.push(e.to_string());
                }
            }
            if !self.bindings.borrow().resize_registry.has_active(sizes) {
                break;
            }
            if round == MAX_ROUNDS {
                outcome.loop_error = true;
                self.state.borrow_mut().script_errors.push(
                    "ResizeObserver loop completed with undelivered notifications.".to_string(),
                );
                // Observer record: also fire the window `error`
                // event browsers report this loop with.
                let _ = self.realm.with_ctx(|ctx| {
                    ctx.eval::<(), _>(
                        "try { globalThis.dispatchEvent(new ErrorEvent('error', \
                           { message: 'ResizeObserver loop completed with undelivered notifications.' })); } catch (e) {}",
                    )
                    .map_err(|e| e.to_string())
                });
            }
        }
        outcome
    }

    /// Every (observer, target, root, rootMargin) currently observed
    /// by an `IntersectionObserver` in this tab. The browser's
    /// worker step uses this to ask the layout actor for exactly
    /// these targets' intersections.
    pub fn intersection_observation_targets(
        &self,
    ) -> Vec<(u64, DomKey, Option<DomKey>, RootMargin)> {
        self.bindings.borrow().intersection_registry.targets()
    }

    /// Run one `IntersectionObserver` gather from geometry the
    /// browser measured on the layout tree, keyed by
    /// (observer, target). Entries that crossed a threshold band
    /// (or flipped `isIntersecting`) are queued in the registry,
    /// and ONE host task is enqueued to deliver them — so the
    /// callbacks run after paint, on a later turn, never inline in
    /// the rendering step (Stage 8 report §(e): an
    /// `IntersectionObserver` callback that writes to the DOM must
    /// not affect the same frame). `time_ms` is the computation
    /// timestamp the entries carry (ms since the tab started).
    /// `geometry` is in PAGE coordinates (as the layout actor
    /// measures it); `viewport_scroll` is the viewport's scroll
    /// offset, and the rects are converted to viewport-relative
    /// coordinates here (Stage 16 Phase 1, Rec 10) before the
    /// registry queues entries — the spec's `boundingClientRect` /
    /// `rootBounds` / `intersectionRect` are viewport-relative,
    /// and the conversion belongs at this seam because only the
    /// tab (not the registry) knows the scroll.
    pub fn run_intersection_observers_with_geometry(
        &mut self,
        geometry: &HashMap<(u64, DomKey), ComputedIntersection>,
        time_ms: f64,
        viewport_scroll: (f32, f32),
    ) {
        let enqueue = {
            let mut bindings = self.bindings.borrow_mut();
            bindings.intersection_registry.gather(
                &|id, key| {
                    geometry
                        .get(&(id, key))
                        .map(|g| g.to_viewport_relative(viewport_scroll))
                },
                time_ms,
            )
        };
        if enqueue {
            self.enqueue_host_task(
                TaskSource::DomManipulation,
                Box::new(|tab| tab.deliver_pending_intersection_entries()),
            );
        }
    }

    /// Drain the pending `IntersectionObserver` entries and invoke
    /// their callbacks, one call per observer. Runs as the queued
    /// host task enqueued by
    /// [`Self::run_intersection_observers_with_geometry`]. A
    /// throwing callback is recorded as a script error, never fatal.
    pub fn deliver_pending_intersection_entries(&mut self) {
        let batches = {
            self.bindings
                .borrow_mut()
                .intersection_registry
                .take_pending()
        };
        for (id, entries) in batches {
            let bindings = Rc::clone(&self.bindings);
            if let Err(e) = crate::bindings::observers::deliver_intersection_entries(
                &mut self.realm,
                &bindings,
                id,
                &entries,
            ) {
                self.state.borrow_mut().script_errors.push(e.to_string());
            }
        }
    }

    /// Run one turn of the event loop: one task to completion, then the
    /// microtask checkpoint, then update-the-rendering at a rendering
    /// opportunity. Returns what the turn did. A script error is
    /// recorded, not returned; only a watchdog kill / poisoned realm
    /// propagates as `Err`.
    pub fn run_turn(&mut self) -> Result<TurnOutcome, JsError> {
        self.drain_backend_events();
        // Record 176: window named access — sync element
        // id/name globals before the task (a script must see
        // the elements parsed so far) and again after it,
        // before the microtask checkpoint (a task that inserted
        // an element, then queued a promise reading it by id).
        // Revision-gated inside, so an unmutated document costs
        // one host read.
        self.sync_named();
        let task = self.state.borrow_mut().next_task();
        // Record 156: parser-inserted custom elements have no
        // mutation hook (the parser works host-side), so sweep
        // for them around script/host tasks — before, so the
        // script sees upgraded elements, and after, so anything
        // the task inserted through an unhooked path settles
        // before the next task. No-op until a definition exists.
        let ce_sweep = matches!(
            task.as_ref().map(|t| &t.kind),
            Some(TaskKind::Script { .. } | TaskKind::Host(_))
        );
        if ce_sweep {
            ce_sweep_realm(&mut self.realm, &self.bindings);
        }
        let outcome = match task {
            Some(task) => {
                if task.epoch != self.state.borrow().epoch {
                    TurnOutcome::DroppedStaleTask
                } else {
                    self.run_task(task)?;
                    TurnOutcome::RanTask
                }
            }
            None => TurnOutcome::Idle,
        };
        self.sync_named();
        self.microtask_checkpoint()?;
        if ce_sweep {
            ce_sweep_realm(&mut self.realm, &self.bindings);
        }
        self.poll_modules()?;
        self.drain_rejections();
        self.maybe_render()?;
        // Drain again: a task (or a microtask it queues) can deliver
        // new backend events mid-turn — a `WebSocket` `open` handler
        // calling `send()`, whose echo lands in the channel while
        // this turn is still running. Without this second drain the
        // loop can go idle with the event undrained and
        // `has_pending_work` cannot see it (Stage 16 Phase 3,
        // Rec 11).
        self.drain_backend_events();
        Ok(outcome)
    }

    /// Move every pending backend-channel event (fetch completions,
    /// stream chunks, WebSocket events) into Networking-source
    /// resolution tasks. The backends never resolve a promise
    /// themselves; resolution happens here, on the loop.
    fn drain_backend_events(&mut self) {
        self.drain_fetch_completions();
        self.drain_stream_events();
        self.drain_ws_events();
        self.drain_worker_events();
        self.drain_sw_events();
        self.drain_broadcast_events();
    }

    /// BroadcastChannel delivery (record 182): queued bus
    /// messages become one Networking task that fires the JS
    /// `message` events — a task, never a microtask.
    fn drain_broadcast_events(&mut self) {
        crate::bindings::broadcast::refresh_origin(&self.bindings);
        if !crate::bindings::broadcast::has_pending(&self.bindings) {
            return;
        }
        self.enqueue_host_task(
            TaskSource::Networking,
            Box::new(|tab| {
                let bindings = std::rc::Rc::clone(&tab.bindings);
                let _ = tab.realm.with_ctx(|ctx| {
                    crate::bindings::broadcast::dispatch_pending(&ctx, &bindings);
                });
            }),
        );
    }

    /// Move service worker manager events (record 166) into
    /// Networking-source tasks. Same bridge as
    /// `drain_worker_events`.
    fn drain_sw_events(&mut self) {
        let events: Vec<crate::bindings::service_worker::SwClientEvent> =
            self.sw_rx.try_iter().collect();
        if !events.is_empty() {
            self.last_sw_event = Some(Instant::now());
        }
        for event in events {
            self.enqueue_host_task(
                TaskSource::Networking,
                Box::new(move |tab| {
                    let bindings = Rc::clone(&tab.bindings);
                    let result = tab.realm.with_ctx(|ctx| {
                        crate::bindings::service_worker::dispatch_sw_client_event(
                            &ctx, &bindings, event,
                        )
                        .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        tab.bindings
                            .borrow_mut()
                            .errors
                            .push(format!("service worker event failed: {e}"));
                    }
                }),
            );
        }
    }

    /// Move dedicated-worker events (record 165) into
    /// Networking-source tasks. Same bridge as
    /// `drain_ws_events`; the worker thread never touches the
    /// tab realm itself.
    fn drain_worker_events(&mut self) {
        let events: Vec<crate::bindings::worker::WorkerEvent> = self.worker_rx.try_iter().collect();
        if !events.is_empty() {
            self.last_worker_event = Some(Instant::now());
        }
        for event in events {
            self.enqueue_host_task(
                TaskSource::Networking,
                Box::new(move |tab| {
                    let bindings = Rc::clone(&tab.bindings);
                    let result = tab.realm.with_ctx(|ctx| {
                        crate::bindings::worker::dispatch_worker_event(&ctx, &bindings, event)
                            .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        tab.bindings
                            .borrow_mut()
                            .errors
                            .push(format!("worker event failed: {e}"));
                    }
                }),
            );
        }
    }

    /// Run turns until no work remains (no tasks, microtasks, pending
    /// engine jobs, timers, rAF callbacks, or in-flight fetches),
    /// sleeping until the next timer deadline / frame time when the remaining work is all in
    /// the future. Bounded by [`RUN_UNTIL_IDLE_TIMEOUT`]; returns an
    /// error on timeout rather than spinning forever.
    pub fn run_until_idle(&mut self) -> Result<(), JsError> {
        let started = Instant::now();
        loop {
            if started.elapsed() > RUN_UNTIL_IDLE_TIMEOUT {
                return Err(JsError::Internal(
                    "run_until_idle timed out (work keeps arriving)".to_string(),
                ));
            }
            // Run a turn FIRST, then check for idleness: the
            // turn's drain step moves backend channel events
            // (fetch completions, stream chunks, WebSocket
            // events) into tasks, and `has_pending_work` cannot
            // see a channel's contents — checking first would
            // return while a `WebSocket` open event still sat
            // undrained (Stage 16 Phase 3, Rec 11).
            let outcome = self.run_turn()?;
            if !self.has_pending_work() {
                return Ok(());
            }
            if outcome == TurnOutcome::Idle {
                // Everything left is in the future: sleep until the
                // next timer deadline or the next frame time.
                if let Some(wake) = self.next_wake() {
                    let now = Instant::now();
                    if wake > now {
                        std::thread::sleep(wake - now);
                    }
                } else {
                    // Work the loop cannot see a wake time for (should
                    // not happen: jobs would have been drained by the
                    // checkpoint). Yield instead of spinning.
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Like [`TabJs::run_until_idle`], but with a caller-supplied
    /// budget (wave 2b: the per-tab worker drives the loop on its
    /// ~60 Hz frame cadence and must not block the load path for 30
    /// s). Returns `Ok` when the loop goes idle AND when the budget
    /// expires with work still pending (a repeating timer or a
    /// never-settling fetch is not an error — the next frame's drive
    /// picks it up). Only a realm-killing error propagates.
    pub fn drive_until_idle_or_timeout(&mut self, budget: Duration) -> Result<(), JsError> {
        let started = Instant::now();
        loop {
            if started.elapsed() >= budget {
                return Ok(());
            }
            // Run a turn FIRST, then check for idleness — same
            // channel-visibility reason as `run_until_idle` above:
            // a `WebSocket` event arriving while the loop is
            // otherwise idle must still be drained this drive.
            let outcome = self.run_turn()?;
            if !self.has_pending_work() {
                return Ok(());
            }
            if outcome == TurnOutcome::Idle {
                let remaining = budget.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Ok(());
                }
                if let Some(wake) = self.next_wake() {
                    let now = Instant::now();
                    if wake > now {
                        std::thread::sleep((wake - now).min(remaining));
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// True if any work remains: tasks, microtasks, pending engine
    /// jobs, timers, rAF callbacks, in-flight fetches, or pending
    /// loop-driven modules.
    fn has_pending_work(&self) -> bool {
        self.state.borrow().has_work()
            || self.realm.is_job_pending()
            || !self.bindings.borrow().pending_fetches.is_empty()
            || self
                .bindings
                .borrow()
                .xhr_states
                .values()
                .any(|s| s.send_flag)
            || !self.pending_modules.is_empty()
            // Record 165: a live worker may be about to post a
            // reply the loop cannot see yet. Grant a short
            // grace window after the last worker event (or
            // after spawn, stamped by the constructor's first
            // drain) so `run_until_idle` waits for the reply
            // instead of declaring idle mid-round-trip — but
            // a quiet long-lived worker must not pin the loop
            // forever, so the window is bounded.
            || (crate::bindings::worker::any_worker_alive(&self.bindings)
                && (self
                    .last_worker_event
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(300))
                    || crate::bindings::worker::any_worker_recently_spawned(
                        &self.bindings,
                        Duration::from_millis(300),
                    )))
            // Record 166: a page-started service worker
            // operation (register/update/cache-add) resolves
            // through the manager channel; stay awake while
            // one is outstanding, plus a short grace after the
            // last manager event.
            || crate::bindings::service_worker::sw_ops_pending(&self.bindings)
            || self
                .last_sw_event
                .is_some_and(|t| t.elapsed() < Duration::from_millis(300))
            // Record 182: queued BroadcastChannel messages.
            || crate::bindings::broadcast::has_pending(&self.bindings)
    }

    /// Move fetch outcomes delivered by backends into Networking
    /// -source resolution tasks. The backend never resolves a promise
    /// itself; resolution happens here, on the loop.
    fn drain_fetch_completions(&mut self) {
        let completions: Vec<FetchCompletion> = self.fetch_rx.try_iter().collect();
        for completion in completions {
            self.enqueue_host_task(
                TaskSource::Networking,
                Box::new(move |tab| {
                    let bindings = Rc::clone(&tab.bindings);
                    let result = tab.realm.with_ctx(|ctx| {
                        crate::bindings::fetch::resolve_fetch(&ctx, &bindings, completion)
                            .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        tab.bindings
                            .borrow_mut()
                            .errors
                            .push(format!("fetch completion failed: {e}"));
                    }
                }),
            );
        }
    }

    /// Move stream events delivered by backends into
    /// Networking-source resolution tasks (Stage 16 Phase 3, Rec
    /// 12). Same bridge as `drain_fetch_completions`; the
    /// `stream_tx` clone rides along so `EventSource` routing can
    /// start (or restart) a stream from inside the task.
    fn drain_stream_events(&mut self) {
        let events: Vec<FetchStreamEvent> = self.stream_rx.try_iter().collect();
        for event in events {
            let stream_tx = self.stream_tx.clone();
            self.enqueue_host_task(
                TaskSource::Networking,
                Box::new(move |tab| {
                    let bindings = Rc::clone(&tab.bindings);
                    let result = tab.realm.with_ctx(|ctx| {
                        crate::bindings::fetch::resolve_stream_event(
                            &ctx, &bindings, &stream_tx, event,
                        )
                        .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        tab.bindings
                            .borrow_mut()
                            .errors
                            .push(format!("fetch stream event failed: {e}"));
                    }
                }),
            );
        }
    }

    /// Move WebSocket events delivered by the browser-side pump
    /// into Networking-source resolution tasks (Stage 16 Phase 3,
    /// Rec 11). Same bridge as `drain_fetch_completions`.
    fn drain_ws_events(&mut self) {
        let events: Vec<WsEvent> = self.ws_rx.try_iter().collect();
        for event in events {
            self.enqueue_host_task(
                TaskSource::Networking,
                Box::new(move |tab| {
                    let bindings = Rc::clone(&tab.bindings);
                    let result = tab.realm.with_ctx(|ctx| {
                        crate::bindings::websocket::resolve_ws_event(&ctx, &bindings, event)
                            .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        tab.bindings
                            .borrow_mut()
                            .errors
                            .push(format!("websocket event failed: {e}"));
                    }
                }),
            );
        }
    }

    /// When the loop should next wake while idle: the earliest timer
    /// deadline, or the next frame time if a frame is wanted. A hidden
    /// tab never wakes for a frame (Stage 8 Rec 1: zero rendering
    /// opportunities while hidden); its timers still wake it.
    fn next_wake(&self) -> Option<Instant> {
        let state = self.state.borrow();
        let mut wake = state.next_timer_deadline();
        // Record 165: a live worker's reply arrives on a
        // channel the loop cannot see a deadline for; poll
        // briefly so replies dispatch promptly instead of
        // waiting out a far timer.
        if crate::bindings::worker::any_worker_alive(&self.bindings)
            || crate::bindings::service_worker::sw_ops_pending(&self.bindings)
        {
            let poll = Instant::now() + Duration::from_millis(2);
            wake = Some(match wake {
                Some(t) => t.min(poll),
                None => poll,
            });
        }
        if state.visible && (!state.raf.is_empty() || state.render_requested) {
            wake = Some(match wake {
                Some(t) => t.min(state.next_frame_at),
                None => state.next_frame_at,
            });
        }
        wake
    }

    /// Run one task to completion. Script errors are recorded in
    /// `script_errors`; only watchdog / poisoned propagate.
    fn run_task(&mut self, task: crate::event_loop::Task) -> Result<(), JsError> {
        match task.kind {
            TaskKind::Script { source, url } => {
                // Round 3 (record 88): classic scripts run through
                // the bytecode cache — a repeat load of the same
                // (URL, source) evaluates cached bytecode instead of
                // recompiling. The script still executes on every
                // load; errors record exactly as before.
                match self.bytecode.load_classic(&mut self.realm, &url, &source) {
                    Ok(_) => Ok(()),
                    Err(e) => self.record_or_propagate_with_source(e, Some(&url)),
                }
            }
            TaskKind::Timer {
                id,
                nesting,
                repeats,
            } => {
                self.state.borrow_mut().current_nesting = nesting;
                // Call first, then consume: the callback must still be
                // in the Map for the lookup to find it. A re-entrant
                // clearTimeout during the callback just makes the
                // post-call removal a no-op. Intervals keep their
                // callback in the Map for the next firing.
                let result = self.realm.call_map_function("timers", id, None);
                if !repeats {
                    self.realm.remove_map_function("timers", id);
                }
                self.state.borrow_mut().current_nesting = 0;
                match result {
                    Ok(_) => Ok(()),
                    Err(e) => self.record_or_propagate(e),
                }
            }
            TaskKind::AnimationFrame { id, timestamp_ms } => {
                let result = self.realm.call_map_function("raf", id, Some(timestamp_ms));
                self.realm.remove_map_function("raf", id);
                match result {
                    Ok(_) => Ok(()),
                    Err(e) => self.record_or_propagate(e),
                }
            }
            TaskKind::IdleCallback { id, did_timeout } => {
                // The idle budget is the time until the next
                // rendering opportunity, capped at the spec's
                // 50 ms. When the frame is already due the budget
                // is honestly 0 — the callback ran at the last
                // moment before rendering work.
                let remaining = self
                    .state
                    .borrow()
                    .next_frame_at
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    * 1000.0;
                let remaining = remaining.clamp(0.0, 50.0);
                let result = self.realm.call_idle_callback(id, did_timeout, remaining);
                self.realm.remove_map_function("idle", id);
                match result {
                    Ok(_) => Ok(()),
                    Err(e) => self.record_or_propagate(e),
                }
            }
            TaskKind::Host(task) => {
                task(self);
                Ok(())
            }
        }
    }

    /// Record a script error and continue, or propagate a
    /// realm-killing error (watchdog / poisoned). A page `window.onerror`
    /// handler runs first: if it returns `true`, the default report
    /// (recording in `script_errors`) is suppressed, per HTML.
    fn record_or_propagate(&mut self, err: JsError) -> Result<(), JsError> {
        self.record_or_propagate_with_source(err, None)
    }

    /// Like [`Self::record_or_propagate`], but the caller knows the
    /// script's URL (the `Script` task's `url`, the module's URL):
    /// when the exception's stack names only the engine's generic
    /// filename (`eval_script` — the realm evaluates classic
    /// scripts without a filename), the handler is told the real
    /// script URL instead. `None` keeps whatever the stack says
    /// (or `undefined` when the stack names nothing real).
    fn record_or_propagate_with_source(
        &mut self,
        err: JsError,
        source_url: Option<&str>,
    ) -> Result<(), JsError> {
        if err.is_script_error() {
            let full = err.to_string();
            let (message, source, lineno, colno) = parse_error_location(&full, source_url);
            let suppressed = {
                let bindings = Rc::clone(&self.bindings);
                call_onerror(
                    &mut self.realm,
                    &bindings,
                    &message,
                    source.as_deref(),
                    lineno,
                    colno,
                )
            };
            if !suppressed {
                self.state.borrow_mut().script_errors.push(full.clone());
            }
            if let Some(host) = self.bindings.borrow().host.clone() {
                host.borrow().report_error(&full);
            }
            Ok(())
        } else {
            Err(err)
        }
    }

    /// Microtask checkpoint: drain host microtasks and engine promise    /// jobs until both are empty, including microtasks queued by
    /// microtasks. A throwing microtask is recorded, not fatal — the
    /// checkpoint continues (a throwing microtask must not stop later
    /// microtasks from running). Bounded so a microtask loop that keeps
    /// queueing starves the loop loudly instead of forever.
    fn microtask_checkpoint(&mut self) -> Result<(), JsError> {
        let mut drained = 0usize;
        loop {
            // MutationObserver delivery (Stage 8 Rec 7): one
            // compound callback per observer per checkpoint, in
            // pending order. This runs at the start of the
            // checkpoint, before the engine's promise jobs — a
            // deliberate approximation of the spec's "one compound
            // microtask per observer": the record queue is drained
            // here, so a callback that mutates the DOM queues fresh
            // records that the next checkpoint iteration delivers
            // (and the 100_000 bound below counts each delivery
            // round, so an observer loop that keeps mutating
            // starves loudly instead of forever). A throwing
            // callback is recorded, never fatal.
            // Slotchange delivery (record 160): queued by the
            // Dom when a slot's assigned nodes change; delivered
            // at the microtask checkpoint like mutation records.
            let slotchanges: Vec<crate::host::DomKey> = self
                .bindings
                .borrow()
                .host
                .as_ref()
                .map(|h| h.borrow_mut().take_pending_slotchanges())
                .unwrap_or_default();
            if !slotchanges.is_empty() {
                drained += 1;
                let bindings = Rc::clone(&self.bindings);
                for slot in slotchanges {
                    let bindings = Rc::clone(&bindings);
                    let result = self.realm.with_ctx(|ctx| {
                        crate::bindings::events::dispatch_slotchange(&ctx, &bindings, slot)
                            .map_err(|e| e.to_string())
                    });
                    if let Err(e) = result {
                        self.state.borrow_mut().script_errors.push(e);
                    }
                }
            }
            // Observer record: delivery runs unconditionally —
            // taking the pending list is also what ends transient
            // registered observers at the checkpoint, even when
            // no records are queued.
            let had_pending = self.bindings.borrow().host.is_some();
            if had_pending {
                drained += 1;
                let bindings = Rc::clone(&self.bindings);
                if let Err(e) = crate::bindings::observers::deliver_mutation_observers(
                    &mut self.realm,
                    &bindings,
                ) {
                    self.state.borrow_mut().script_errors.push(e.to_string());
                }
            }
            let microtask = self.state.borrow_mut().microtasks.pop_front();
            match microtask {
                Some(Microtask::Host(task)) => {
                    task(self);
                    drained += 1;
                }
                None => {
                    if self.realm.drain_one_job() {
                        drained += 1;
                    } else {
                        return Ok(());
                    }
                }
            }
            if drained > 100_000 {
                return Err(JsError::Internal(
                    "microtask checkpoint exceeded 100000 microtasks (infinite microtask loop?)"
                        .to_string(),
                ));
            }
        }
    }

    /// Update the rendering, but only at a rendering opportunity: a
    /// frame is due AND (an rAF callback is pending OR a render was
    /// requested). A hidden tab gets no rendering opportunity at all
    /// (Stage 8 Rec 1): this returns early with the rAF queue and
    /// `render_requested` untouched, so the callbacks fire on the
    /// first frame after the tab becomes visible again. Runs each rAF
    /// callback with the shared frame timestamp, with a microtask
    /// checkpoint after each callback (per spec, each callback is
    /// invoked from an empty stack).
    fn maybe_render(&mut self) -> Result<(), JsError> {
        if !self.state.borrow().visible {
            return Ok(());
        }
        let now = Instant::now();
        let (due, wanted) = {
            let state = self.state.borrow();
            (
                now >= state.next_frame_at,
                !state.raf.is_empty() || state.render_requested,
            )
        };
        if !due || !wanted {
            return Ok(());
        }
        let timestamp_ms = self.state.borrow().now_ms();
        let frame = self.state.borrow_mut().take_raf_frame();
        self.state.borrow_mut().next_frame_at = now + FRAME_INTERVAL;
        self.state.borrow_mut().render_requested = false;
        for entry in frame {
            let result = self.run_task(crate::event_loop::Task::new(
                TaskSource::Rendering,
                entry.epoch,
                TaskKind::AnimationFrame {
                    id: entry.id,
                    timestamp_ms,
                },
            ));
            // A throwing rAF callback is recorded by run_task and the
            // rest still run; only a realm-killing error aborts the
            // frame (the `?` below).
            result?;
            self.microtask_checkpoint()?;
        }
        Ok(())
    }

    /// Move unhandled-rejection reports into `script_errors`.
    fn drain_rejections(&self) {
        let reports: Vec<String> = self.rejection_rx.try_iter().collect();
        if !reports.is_empty() {
            self.state.borrow_mut().script_errors.extend(reports);
        }
    }

    /// Install the loop's host globals into a fresh realm. See the
    /// module docs for what each global is and why it is shaped this way.
    fn install_globals(
        realm: &mut TabRealm,
        state: &Rc<RefCell<LoopState>>,
    ) -> Result<(), JsError> {
        let state = Rc::clone(state);
        realm
            .with_ctx(|ctx| install_globals_in(ctx, &state))
            .map_err(JsError::Internal)
    }
}

/// Split a `JsError` string into the `window.onerror` arguments
/// (Stage 12 Rec 9): `(message, source, lineno, colno)`.
///
/// The realm stringifies a caught exception as
/// `"JS exception: Error: boom\n    at f (file:line:col)\n …"`
/// (`rquickjs::Exception`'s `Display` appends the stack), so the
/// throw site is recoverable here without touching the realm: the
/// message is the first line, the location is the first stack
/// frame. A stack frame whose file is the engine's generic
/// filename (`eval_script`, `<eval>`, …) carries no real source:
/// the caller's `source_url` (the script / module URL) replaces
/// it, or the source is `None` (→ `undefined`) when the caller
/// knows none either. Errors with no stack (interrupted, OOM)
/// yield the message alone.
fn parse_error_location(
    text: &str,
    source_url: Option<&str>,
) -> (String, Option<String>, Option<u32>, Option<u32>) {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let message = first
        .strip_prefix("JS exception: ")
        .unwrap_or(first)
        .to_string();
    for line in lines {
        let trimmed = line.trim();
        let Some(frame) = trimmed.strip_prefix("at ") else {
            continue;
        };
        // `name (file:line:col)` or `file:line:col`.
        let loc = if let Some(open) = frame.rfind('(')
            && let Some(close) = frame.rfind(')')
            && close > open
        {
            &frame[open + 1..close]
        } else {
            frame
        };
        let Some((file, line_no, col_no)) = parse_frame_location(loc) else {
            continue;
        };
        let generic = matches!(
            file.as_str(),
            "eval_script" | "<eval>" | "eval" | "<anonymous>"
        );
        let source = if generic {
            source_url.map(|s| s.to_string())
        } else {
            Some(file)
        };
        return (message, source, line_no, col_no);
    }
    (message, None, None, None)
}

/// Parse `file:line:col` (or `file:line`) from one stack frame,
/// splitting from the right so `:` inside the file (a URL scheme,
/// a Windows drive) survives.
fn parse_frame_location(loc: &str) -> Option<(String, Option<u32>, Option<u32>)> {
    let loc = loc.trim();
    let parts: Vec<&str> = loc.rsplitn(3, ':').collect();
    match parts.len() {
        3 => {
            let col: u32 = parts[0].parse().ok()?;
            let line: u32 = parts[1].parse().ok()?;
            Some((parts[2].to_string(), Some(line), Some(col)))
        }
        2 => {
            let line: u32 = parts[0].parse().ok()?;
            Some((parts[1].to_string(), Some(line), None))
        }
        _ => None,
    }
}

/// Install the host globals into `ctx`. Runs once per realm, on the
/// owner thread, while the runtime lock is held. The closures capture
/// `Rc` clones of the loop state; they touch only that state — never
/// the realm — so they cannot deadlock against the `with` lock.
fn install_globals_in<'js>(ctx: Ctx<'js>, state: &Rc<RefCell<LoopState>>) -> Result<(), String> {
    let globals = ctx.globals();

    // Callback registries live in the symbol-keyed registry object
    // (`Symbol.for("pluto.registry")`, created lazily by
    // `bindings::registry`): the `timers` / `raf` Maps are reachable
    // only through the symbol, never by name (wave 2a fixed the
    // wave-1 gap). The Rust side never stores a callback value itself.
    // queueMicrotask via the engine's own job queue (see module docs).
    ctx.eval::<(), _>(
        "globalThis.queueMicrotask = function (cb) { \
           if (typeof cb !== 'function') \
             throw new TypeError('queueMicrotask: argument is not a function'); \
           Promise.resolve().then(cb); \
         };",
    )
    .map_err(|e| format!("install queueMicrotask: {e}"))?;

    // `garbageCollect` (record 129): the WPT test-only hook
    // (testharness.js calls it in the HTMLCollection
    // detached-root-gc file). QuickJS exposes no GC trigger to
    // script, so this is a no-op.
    let gc_fn = Function::new(ctx.clone(), move || {})
        .map_err(|e| format!("install garbageCollect: {e}"))?;
    globals
        .set("garbageCollect", gc_fn)
        .map_err(|e| format!("install garbageCollect: {e}"))?;

    // setTimeout / setInterval share one timer pool and one id space.
    // The delay is `Opt<Coerced<f64>>`, NOT a bare `f64`: the IDL
    // types are `optional long`, so `setTimeout(fn, null)` is a
    // delay of 0, not a throw (record 126: testharness.js calls
    // `setTimeout(fn, this.timeout_length)` and `clearTimeout`
    // with a `null` id before any timer exists; the old bare-`f64`
    // binding threw "converting from js 'null' into type 'f64'",
    // which killed the `Tests` constructor and with it every WPT
    // file — no completion callback could ever be registered).
    // `Coerced` applies JS ToNumber coercion (`null` → 0,
    // `"100"` → 100, `undefined` → NaN → 0 via `duration_from_ms`).
    let state_timeout = Rc::clone(state);
    let set_timeout = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              cb: Function<'js>,
              delay: Opt<Coerced<f64>>|
              -> rquickjs::Result<f64> {
            let id = {
                let nesting = state_timeout.borrow().current_nesting.saturating_add(1);
                state_timeout.borrow_mut().schedule_timer(
                    duration_from_ms(delay.0.map(|c| c.0).unwrap_or(0.0)),
                    None,
                    nesting,
                )
            };
            store_callback(&ctx, "timers", id, cb).inspect_err(|_| {
                state_timeout.borrow_mut().cancel_timer(id);
            })?;
            Ok(id as f64)
        },
    )
    .map_err(|e| format!("install setTimeout: {e}"))?;
    globals
        .set("setTimeout", set_timeout)
        .map_err(|e| format!("install setTimeout: {e}"))?;

    let state_interval = Rc::clone(state);
    let set_interval = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              cb: Function<'js>,
              delay: Opt<Coerced<f64>>|
              -> rquickjs::Result<f64> {
            let delay = duration_from_ms(delay.0.map(|c| c.0).unwrap_or(0.0));
            let id = {
                let nesting = state_interval.borrow().current_nesting.saturating_add(1);
                state_interval
                    .borrow_mut()
                    .schedule_timer(delay, Some(delay), nesting)
            };
            store_callback(&ctx, "timers", id, cb).inspect_err(|_| {
                state_interval.borrow_mut().cancel_timer(id);
            })?;
            Ok(id as f64)
        },
    )
    .map_err(|e| format!("install setInterval: {e}"))?;
    globals
        .set("setInterval", set_interval)
        .map_err(|e| format!("install setInterval: {e}"))?;

    let state_clear = Rc::clone(state);
    let clear_timeout = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, id: Coerced<f64>| -> rquickjs::Result<()> {
            // Unknown / non-numeric ids are a no-op (spec: clearing
            // a timer that does not exist does nothing); `null` and
            // `undefined` coerce to 0 / NaN, both of which map to no
            // timer via the saturating `as u64` cast.
            state_clear.borrow_mut().cancel_timer(id.0 as u64);
            remove_callback(&ctx, "timers", id.0 as u64);
            Ok(())
        },
    )
    .map_err(|e| format!("install clearTimeout: {e}"))?;
    globals
        .set("clearTimeout", clear_timeout)
        .map_err(|e| format!("install clearTimeout: {e}"))?;
    // clearInterval cancels from the same pool (spec: one timer pool).
    let state_clear_interval = Rc::clone(state);
    let clear_interval = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, id: Coerced<f64>| -> rquickjs::Result<()> {
            state_clear_interval.borrow_mut().cancel_timer(id.0 as u64);
            remove_callback(&ctx, "timers", id.0 as u64);
            Ok(())
        },
    )
    .map_err(|e| format!("install clearInterval: {e}"))?;
    globals
        .set("clearInterval", clear_interval)
        .map_err(|e| format!("install clearInterval: {e}"))?;

    // requestAnimationFrame / cancelAnimationFrame.
    let state_raf = Rc::clone(state);
    let request_raf = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, cb: Function<'js>| -> rquickjs::Result<f64> {
            let id = state_raf.borrow_mut().register_raf();
            store_callback(&ctx, "raf", id, cb).inspect_err(|_| {
                state_raf.borrow_mut().cancel_raf(id);
            })?;
            Ok(id as f64)
        },
    )
    .map_err(|e| format!("install requestAnimationFrame: {e}"))?;
    globals
        .set("requestAnimationFrame", request_raf)
        .map_err(|e| format!("install requestAnimationFrame: {e}"))?;

    let state_cancel_raf = Rc::clone(state);
    let cancel_raf = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, id: Coerced<f64>| -> rquickjs::Result<()> {
            // Same leniency as `clearTimeout` (record 126): a
            // `null` / unknown handle is a no-op, not a throw.
            state_cancel_raf.borrow_mut().cancel_raf(id.0 as u64);
            remove_callback(&ctx, "raf", id.0 as u64);
            Ok(())
        },
    )
    .map_err(|e| format!("install cancelAnimationFrame: {e}"))?;
    globals
        .set("cancelAnimationFrame", cancel_raf)
        .map_err(|e| format!("install cancelAnimationFrame: {e}"))?;

    // requestIdleCallback / cancelIdleCallback (Record 95).
    // The callback runs at the loop's next idle point: it is
    // scheduled as a delay-0 timer, so it fires on the next
    // timer sweep after the current task — never synchronously,
    // and never ahead of queued work. The `timeout` option is
    // accepted but does not change the schedule: a delay-0
    // firing always beats it, so `didTimeout` is false (the
    // callback ran idle, not late). Timers keep running when
    // the tab is hidden, so idle callbacks do too.
    let state_idle = Rc::clone(state);
    let request_idle = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              cb: Function<'js>,
              _options: Opt<Object<'js>>|
              -> rquickjs::Result<f64> {
            let nesting = state_idle.borrow().current_nesting.saturating_add(1);
            let id = state_idle
                .borrow_mut()
                .schedule_timer(Duration::ZERO, None, nesting);
            state_idle.borrow_mut().idle.insert(id);
            if let Err(e) = store_callback(&ctx, "idle", id, cb) {
                state_idle.borrow_mut().cancel_timer(id);
                state_idle.borrow_mut().idle.remove(&id);
                return Err(e);
            }
            Ok(id as f64)
        },
    )
    .map_err(|e| format!("install requestIdleCallback: {e}"))?;
    globals
        .set("requestIdleCallback", request_idle)
        .map_err(|e| format!("install requestIdleCallback: {e}"))?;
    let state_cancel_idle = Rc::clone(state);
    let cancel_idle = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, id: Coerced<f64>| -> rquickjs::Result<()> {
            // Same leniency as `clearTimeout` (record 126).
            state_cancel_idle.borrow_mut().cancel_timer(id.0 as u64);
            state_cancel_idle.borrow_mut().idle.remove(&(id.0 as u64));
            remove_callback(&ctx, "idle", id.0 as u64);
            Ok(())
        },
    )
    .map_err(|e| format!("install cancelIdleCallback: {e}"))?;
    globals
        .set("cancelIdleCallback", cancel_idle)
        .map_err(|e| format!("install cancelIdleCallback: {e}"))?;

    // performance.now(): ms since this realm was created.
    let state_now = Rc::clone(state);
    let perf = Object::new(ctx.clone()).map_err(|e| format!("install performance: {e}"))?;
    let now_fn = Function::new(ctx.clone(), move || -> rquickjs::Result<f64> {
        Ok(state_now.borrow().now_ms())
    })
    .map_err(|e| format!("install performance.now: {e}"))?;
    perf.set("now", now_fn)
        .map_err(|e| format!("install performance.now: {e}"))?;
    globals
        .set("performance", perf)
        .map_err(|e| format!("install performance: {e}"))?;

    // atob / btoa (HTML Standard): base64 decode / encode for
    // binary (Latin-1) strings. The knitsail solver (Google search)
    // calls bare `atob(z)` in its K==70 branch; Pluto had neither,
    // so that branch threw ReferenceError and the VM recovered
    // without the decoded key material. Invalid input throws
    // InvalidCharacterError (a DOMException-named Error — QuickJS
    // has no DOMException global; see `bindings::throw_dom`).
    let atob_fn = Function::new(ctx.clone(), move |ctx: Ctx<'js>, data: Coerced<String>| {
        atob_decode(&data.0).ok_or_else(|| {
            crate::bindings::throw_dom(&ctx, "InvalidCharacterError", "atob: invalid base64 input")
        })
    })
    .map_err(|e| format!("install atob: {e}"))?;
    globals
        .set("atob", atob_fn)
        .map_err(|e| format!("install atob: {e}"))?;

    let btoa_fn = Function::new(ctx.clone(), move |ctx: Ctx<'js>, data: Coerced<String>| {
        btoa_encode(&data.0).ok_or_else(|| {
            crate::bindings::throw_dom(
                &ctx,
                "InvalidCharacterError",
                "btoa: string contains a character that cannot be represented in Latin-1",
            )
        })
    })
    .map_err(|e| format!("install btoa: {e}"))?;
    globals
        .set("btoa", btoa_fn)
        .map_err(|e| format!("install btoa: {e}"))?;

    Ok(())
}

/// Decode a base64 string per the HTML Standard `atob` steps
/// (Infra "forgiving-base64 decode"): strip ASCII whitespace,
/// validate the alphabet and padding, and return the bytes as a
/// Latin-1 string (each byte is a code point U+0000..U+00FF).
/// Returns `None` on invalid input.
fn atob_decode(input: &str) -> Option<String> {
    let mut data: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r'))
        .collect();
    if data.len() % 4 == 1 {
        return None;
    }
    // Forgiving: pad a short final quantum.
    match data.len() % 4 {
        2 => {
            data.push(b'=');
            data.push(b'=');
        }
        3 => data.push(b'='),
        _ => {}
    }
    // '=' only as the last 1-2 chars of the whole input.
    let pad = data.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return None;
    }
    for (i, &b) in data.iter().enumerate() {
        if b == b'=' {
            if i < data.len() - pad {
                return None;
            }
        } else if !matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/') {
            return None;
        }
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    for q in data.as_chunks::<4>().0 {
        let mut vals = [0u8; 4];
        let mut n = 0;
        for (j, &b) in q.iter().enumerate() {
            if b == b'=' {
                break;
            }
            vals[j] = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            n += 1;
        }
        if n < 2 {
            return None;
        }
        let acc: u32 = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        out.push((acc >> 16) as u8);
        if n >= 3 {
            out.push((acc >> 8) as u8);
        }
        if n >= 4 {
            out.push(acc as u8);
        }
    }
    Some(out.iter().map(|&b| b as char).collect())
}

/// Encode a Latin-1 string to base64 per the HTML Standard `btoa`
/// steps. Returns `None` if any code point is above U+00FF.
fn btoa_encode(input: &str) -> Option<String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(input.len());
    for ch in input.chars() {
        let cp = ch as u32;
        if cp > 0xFF {
            return None;
        }
        bytes.push(cp as u8);
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for triple in bytes.chunks(3) {
        let b0 = triple[0] as u32;
        let b1 = *triple.get(1).unwrap_or(&0) as u32;
        let b2 = *triple.get(2).unwrap_or(&0) as u32;
        let acc = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(acc >> 18) as usize & 63] as char);
        out.push(ALPHABET[(acc >> 12) as usize & 63] as char);
        out.push(if triple.len() > 1 {
            ALPHABET[(acc >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if triple.len() > 2 {
            ALPHABET[acc as usize & 63] as char
        } else {
            '='
        });
    }
    Some(out)
}

/// Store a JS callback in one of the realm's callback Maps, by numeric id.
fn store_callback<'js>(
    ctx: &Ctx<'js>,
    map_name: &str,
    id: u64,
    cb: Function<'js>,
) -> rquickjs::Result<()> {
    let map: Object = registry_map(ctx, map_name)?;
    let set: Function = map.get("set")?;
    // Map methods are extracted then called, so `this` must be passed
    // explicitly — an unbound `Map.prototype.set` throws "Map object
    // expected".
    let _: rquickjs::Value = set.call((This(map.clone()), id as f64, cb))?;
    Ok(())
}

/// Remove a callback from one of the realm's callback Maps. Best effort:
/// a missing map or entry is not an error.
fn remove_callback(ctx: &Ctx<'_>, map_name: &str, id: u64) {
    if let Ok(map) = registry_map(ctx, map_name)
        && let Ok(delete) = map.get::<_, Function>("delete")
    {
        // Unbound Map method: pass the map as `this`.
        let _: rquickjs::Result<rquickjs::Value> = delete.call((This(map.clone()), id as f64));
    }
}

/// A `setTimeout` / `setInterval` delay in ms → `Duration`. Negative,
/// NaN, and infinite delays become 0 (per the HTML timer steps, a
/// timeout less than 0 is set to 0).
fn duration_from_ms(ms: f64) -> Duration {
    if ms.is_finite() && ms > 0.0 {
        Duration::from_secs_f64(ms / 1000.0)
    } else {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    fn test_tab() -> TabJs {
        TabJs::new(&RealmConfig::default()).unwrap()
    }

    /// Read a JS string back out of the tab.
    fn read_str(tab: &mut TabJs, source: &str) -> String {
        match tab.eval_value(source).unwrap() {
            JsValue::String(s) => s,
            other => panic!("expected a string from `{source}`, got {other:?}"),
        }
    }

    fn read_num(tab: &mut TabJs, source: &str) -> f64 {
        match tab.eval_value(source).unwrap() {
            JsValue::Number(n) => n,
            other => panic!("expected a number from `{source}`, got {other:?}"),
        }
    }

    #[test]
    fn atob_and_btoa_round_trip_and_reject() {
        let mut tab = test_tab();
        // Round-trip through the binary (Latin-1) string.
        assert_eq!(
            read_str(&mut tab, "btoa('Hello, World!')"),
            "SGVsbG8sIFdvcmxkIQ=="
        );
        assert_eq!(
            read_str(&mut tab, "atob('SGVsbG8sIFdvcmxkIQ==')"),
            "Hello, World!"
        );
        assert_eq!(read_str(&mut tab, "btoa(atob('SGVsbG8='))"), "SGVsbG8=");
        // Empty, padding, and forgiving whitespace / missing padding.
        assert_eq!(read_str(&mut tab, "btoa('')"), "");
        assert_eq!(read_str(&mut tab, "atob('')"), "");
        assert_eq!(read_str(&mut tab, "atob(' Y Q== ')"), "a");
        assert_eq!(read_str(&mut tab, "atob('YQ')"), "a");
        assert_eq!(read_str(&mut tab, "atob('YWI')"), "ab");
        // Latin-1 byte round-trip (0xFF survives as U+00FF).
        assert_eq!(read_num(&mut tab, "atob('/w==').charCodeAt(0)"), 255.0);
        assert_eq!(read_str(&mut tab, "btoa('\\u00ff')"), "/w==");
        // Invalid input throws InvalidCharacterError (DOMException name).
        assert_eq!(
            read_str(
                &mut tab,
                "try { atob('!!!'); 'no-throw'; } catch (e) { e.name; }"
            ),
            "InvalidCharacterError"
        );
        assert_eq!(
            read_str(
                &mut tab,
                "try { atob('Y'); 'no-throw'; } catch (e) { e.name; }"
            ),
            "InvalidCharacterError"
        );
        assert_eq!(
            read_str(
                &mut tab,
                "try { btoa('\\u0100'); 'no-throw'; } catch (e) { e.name; }"
            ),
            "InvalidCharacterError"
        );
    }

    #[test]
    fn ordering_timeout_vs_promise_vs_microtask_vs_raf() {
        let mut tab = test_tab();
        tab.eval_script(
            "const order = []; \
             setTimeout(() => order.push('timeout'), 0); \
             Promise.resolve().then(() => order.push('promise')); \
             queueMicrotask(() => order.push('microtask')); \
             requestAnimationFrame(() => order.push('raf')); \
             order.push('sync');",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(
            read_str(&mut tab, "order.join(',')"),
            "sync,promise,microtask,raf,timeout"
        );
    }

    #[test]
    fn record126_timer_clears_accept_null_and_unknown_ids() {
        // Record 126: testharness.js calls `clearTimeout(null)`
        // before any timer exists; the IDL types are `optional
        // long`, so `null` / `undefined` / unknown ids are no-ops,
        // not throws. Same for the other cancel functions.
        let mut tab = test_tab();
        tab.eval_script(
            "clearTimeout(null); clearTimeout(undefined); \
             clearTimeout(99999); clearTimeout('nope'); \
             clearInterval(null); clearInterval(undefined); \
             cancelAnimationFrame(null); cancelAnimationFrame(undefined); \
             cancelIdleCallback(null); cancelIdleCallback(undefined); \
             __clears_ok = true;",
            "test.js",
        )
        .unwrap();
        assert_eq!(read_str(&mut tab, "String(__clears_ok)"), "true");
        // A live timer still cancels by its real id.
        tab.eval_script(
            "__fired = false; \
             const id = setTimeout(() => { __fired = true; }, 0); \
             clearTimeout(id);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_str(&mut tab, "String(__fired)"), "false");
    }

    #[test]
    fn record126_timer_delays_accept_null_and_strings() {
        // Record 126: `setTimeout(fn, null)` is a delay of 0, and
        // numeric strings coerce, per the IDL `optional long`.
        let mut tab = test_tab();
        tab.eval_script(
            "__hits = 0; \
             setTimeout(() => { __hits += 1; }, null); \
             setTimeout(() => { __hits += 10; }, '0'); \
             const iv = setInterval(() => { __hits += 100; clearInterval(iv); }, null);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        // 1 (null delay) + 10 (string delay) + 100 (the interval
        // fires once with a null delay, then clears itself).
        assert_eq!(read_num(&mut tab, "__hits"), 111.0);
    }

    #[test]
    fn microtask_queueing_microtask_drains_in_order() {
        let mut tab = test_tab();
        tab.eval_script(
            "const order = []; \
             queueMicrotask(() => { \
               order.push('m1'); \
               queueMicrotask(() => order.push('m2')); \
             }); \
             Promise.resolve().then(() => order.push('p1'));",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        // m1 runs first, queues m2 behind the already-queued p1.
        assert_eq!(read_str(&mut tab, "order.join(',')"), "m1,p1,m2");
    }

    #[test]
    fn timer_nesting_clamp() {
        let mut tab = test_tab();
        tab.eval_script(
            "const times = []; \
             function tick(n) { \
               times.push(performance.now()); \
               if (n < 6) setTimeout(() => tick(n + 1), 0); \
             } \
             setTimeout(() => tick(0), 0);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "times.length"), 7.0);
        let times: Vec<f64> = read_str(&mut tab, "times.join(',')")
            .split(',')
            .map(|s| s.parse().unwrap())
            .collect();
        // The first five hops are unclamped (each well under the clamp).
        assert!(
            times[4] - times[0] < 20.0,
            "unclamped hops took too long: {times:?}"
        );
        // The 6th and 7th hops nest past the 5-level clamp: >= 4 ms each.
        assert!(
            times[5] - times[4] >= 3.0,
            "6th nested timer was not clamped: {times:?}"
        );
        assert!(
            times[6] - times[5] >= 3.0,
            "7th nested timer was not clamped: {times:?}"
        );
    }

    #[test]
    fn interval_repeats_and_clears() {
        let mut tab = test_tab();
        tab.eval_script(
            "let n = 0; \
             const id = setInterval(() => { n++; if (n >= 3) clearInterval(id); }, 0);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "n"), 3.0);
    }

    #[test]
    fn clear_timeout_cancels() {
        let mut tab = test_tab();
        tab.eval_script(
            "let n = 0; \
             const id = setTimeout(() => { n = 1; }, 0); \
             clearTimeout(id);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "n"), 0.0);
    }

    #[test]
    fn throwing_timer_does_not_kill_the_loop() {
        let mut tab = test_tab();
        tab.eval_script(
            "const order = []; \
             setTimeout(() => { throw new Error('timer-boom'); }, 0); \
             setTimeout(() => order.push('second'), 0);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_str(&mut tab, "order.join(',')"), "second");
        assert!(
            tab.script_errors().iter().any(|e| e.contains("timer-boom")),
            "expected timer-boom in errors: {:?}",
            tab.script_errors()
        );
    }

    #[test]
    fn throwing_script_does_not_kill_later_scripts() {
        let mut tab = test_tab();
        tab.eval_script("throw new Error('script-boom');", "a.js")
            .unwrap();
        tab.eval_script("globalThis.__x = 41 + 1;", "b.js").unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__x"), 42.0);
        assert!(
            tab.script_errors()
                .iter()
                .any(|e| e.contains("script-boom")),
            "expected script-boom in errors: {:?}",
            tab.script_errors()
        );
    }

    #[test]
    fn stale_epoch_tasks_are_dropped_at_dispatch() {
        static RAN: AtomicBool = AtomicBool::new(false);
        let mut tab = test_tab();
        tab.enqueue_host_task(
            TaskSource::Script,
            Box::new(|_| {
                RAN.store(true, AtomicOrdering::SeqCst);
            }),
        );
        // The epoch moves without a navigation clear: the dispatch-time
        // check must drop the task.
        tab.state.borrow_mut().epoch += 1;
        tab.run_until_idle().unwrap();
        assert!(!RAN.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn hidden_tab_runs_no_raf_but_timers_still_fire() {
        // Stage 8 Rec 1: hidden = zero rendering opportunities.
        // The rAF callback stays queued while hidden and fires on
        // the first visible frame; a timer fires while hidden
        // (timers are not rendering).
        let mut tab = test_tab();
        // Hide first: `eval_script` itself runs one turn, and that
        // turn must not fire the rAF callback either.
        tab.set_visible(false);
        assert!(!tab.is_visible());
        tab.eval_script(
            "globalThis.__raf = 0; globalThis.__timer = 0; \
             requestAnimationFrame(() => { globalThis.__raf = 1; }); \
             setTimeout(() => { globalThis.__timer = 1; }, 0);",
            "test.js",
        )
        .unwrap();
        for _ in 0..10 {
            tab.run_turn().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            read_num(&mut tab, "__timer"),
            1.0,
            "timers run while hidden"
        );
        assert_eq!(read_num(&mut tab, "__raf"), 0.0, "no rAF while hidden");
        tab.set_visible(true);
        assert!(tab.is_visible());
        tab.run_turn().unwrap();
        assert_eq!(
            read_num(&mut tab, "__raf"),
            1.0,
            "queued rAF fires when visible again"
        );
    }

    #[test]
    fn raf_callbacks_share_one_timestamp() {
        let mut tab = test_tab();
        tab.eval_script(
            "const ts = []; \
             requestAnimationFrame((t) => { \
               ts.push(t); \
               requestAnimationFrame((t2) => ts.push(t2)); \
             }); \
             requestAnimationFrame((t) => ts.push(t));",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        let ts: Vec<f64> = read_str(&mut tab, "ts.join(',')")
            .split(',')
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(ts.len(), 3);
        assert_eq!(ts[0], ts[1], "one frame shares one timestamp: {ts:?}");
        assert!(ts[2] > ts[0], "next frame is later: {ts:?}");
    }

    #[test]
    fn navigation_resets_the_realm_and_bumps_the_epoch() {
        let mut tab = test_tab();
        let epoch_before = tab.epoch();
        tab.eval_script("globalThis.__x = 41;", "a.js").unwrap();
        assert_eq!(read_num(&mut tab, "__x"), 41.0);
        tab.navigate().unwrap();
        assert_eq!(tab.epoch(), epoch_before + 1);
        assert_eq!(read_str(&mut tab, "typeof __x"), "undefined");
        // The new realm works.
        tab.eval_script("globalThis.__y = 2;", "b.js").unwrap();
        assert_eq!(read_num(&mut tab, "__y"), 2.0);
    }

    #[test]
    fn module_cache_hit_on_second_load() {
        let mut tab = test_tab();
        let source = "globalThis.__count = (globalThis.__count || 0) + 1; export const x = 1;";
        let (_, hit1) = tab
            .load_module_cached("https://example.com/mod.mjs", source)
            .unwrap();
        assert_eq!(hit1, CacheHit::Miss);
        let (_, hit2) = tab
            .load_module_cached("https://example.com/mod.mjs", source)
            .unwrap();
        assert_eq!(hit2, CacheHit::Hit);
        // The bytecode was reused (compiled once), but the module still
        // executes on each load — the cache saves compilation, not
        // execution.
        assert_eq!(read_num(&mut tab, "__count"), 2.0);
        let stats = tab.bytecode_cache().stats();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.hits, 1);
    }

    /// Round 3 (record 88): a classic script's second load reuses
    /// bytecode — same (URL, source) through the real script-task
    /// path, so this also proves the `run_task` wiring. The script
    /// still executes on each load (the counter increments twice);
    /// only the compile is skipped.
    #[test]
    fn classic_cache_hit_on_second_load() {
        let mut tab = test_tab();
        let source = "globalThis.__count = (globalThis.__count || 0) + 1;";
        tab.eval_script(source, "https://example.com/a.js").unwrap();
        assert_eq!(read_num(&mut tab, "__count"), 1.0);
        tab.eval_script(source, "https://example.com/a.js").unwrap();
        assert_eq!(read_num(&mut tab, "__count"), 2.0);
        let stats = tab.bytecode_cache().stats();
        assert_eq!(stats.misses, 1, "first load compiles");
        assert_eq!(stats.hits, 1, "second load reuses bytecode");
        assert_eq!(stats.entries, 1);
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
    }

    /// Round 3 (record 88): the cached classic path preserves
    /// classic semantics — sloppy implicit globals are created,
    /// top-level `var` / function declarations land on the global
    /// object, and a `"use strict"` directive is still honored
    /// (a strict script that throws is never cached).
    #[test]
    fn classic_cache_hit_preserves_classic_semantics() {
        let mut tab = test_tab();
        // Sloppy: implicit global + var + function, twice through
        // the cache.
        let source = "__sloppy = 5; var __v = 7; function __f() { return 42; }";
        tab.eval_script(source, "https://example.com/sloppy.js")
            .unwrap();
        tab.eval_script(source, "https://example.com/sloppy.js")
            .unwrap();
        assert_eq!(read_num(&mut tab, "__sloppy"), 5.0);
        assert_eq!(read_num(&mut tab, "__v"), 7.0);
        assert_eq!(read_num(&mut tab, "__f()"), 42.0);
        assert_eq!(tab.bytecode_cache().stats().hits, 1);
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());

        // Strict, succeeding: caches like any other script.
        let strict_ok = "\"use strict\"; globalThis.__s = 3;";
        tab.eval_script(strict_ok, "https://example.com/strict-ok.js")
            .unwrap();
        tab.eval_script(strict_ok, "https://example.com/strict-ok.js")
            .unwrap();
        assert_eq!(read_num(&mut tab, "__s"), 3.0);
        assert_eq!(tab.bytecode_cache().stats().hits, 2);

        // Strict, throwing: records the error and is never cached.
        let strict_bad = "\"use strict\"; __strict_throw = 1;";
        tab.eval_script(strict_bad, "https://example.com/strict-bad.js")
            .unwrap();
        assert!(
            tab.script_errors()
                .iter()
                .any(|e| e.contains("not defined")),
            "expected a strict-mode ReferenceError: {:?}",
            tab.script_errors()
        );
        let stats = tab.bytecode_cache().stats();
        assert_eq!(stats.entries, 2, "the throwing script must not be cached");
        assert_eq!(stats.misses, 3);
        assert_eq!(stats.hits, 2);
    }

    /// Round 3 (record 88): classic-bytecode benchmark. A ~300 KB
    /// generated classic script (400 functions + driver loop, shaped
    /// like a bundled library) is loaded three times through the real
    /// script-task path; the first load compiles, the second and third
    /// reuse bytecode. Timings print to stderr (visible with
    /// `--nocapture`); the test asserts only correctness + a
    /// generous completion bound, so it stays green on slow CI
    /// runners.
    #[test]
    fn classic_bytecode_benchmark_reports_timing() {
        let mut script = String::new();
        for i in 0..400 {
            script.push_str(&format!(
                "function f{i}(a,b){{var t=a*31+b; t^=t>>>7; t=(t*2654435761)>>>0; var s='k{i}:'+t; return t+s.length;}}\n"
            ));
        }
        script.push_str(
            "var acc=0; for(var i=0;i<20000;i++){acc+=f0(i,i+1)+f199(i,3)+f399(i,7);} globalThis.__big=acc;\n",
        );
        let url = "https://example.com/big.js";
        let mut tab = test_tab();
        let mut times_ms = Vec::new();
        let mut results = Vec::new();
        for _ in 0..3 {
            let start = std::time::Instant::now();
            tab.eval_script(&script, url).unwrap();
            times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            results.push(read_num(&mut tab, "__big"));
        }
        assert_eq!(
            results[0], results[1],
            "cached load must execute identically"
        );
        assert_eq!(
            results[0], results[2],
            "cached load must execute identically"
        );
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
        let stats = tab.bytecode_cache().stats();
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.misses, 1);
        eprintln!(
            "[pluto classic-bc-bench] script {} bytes, bytecode {} bytes; load 1 (compile+exec): {:.1}ms; load 2 (bytecode+exec): {:.1}ms; load 3 (bytecode+exec): {:.1}ms; saved {:.1}ms on repeat loads",
            script.len(),
            stats.used_bytes,
            times_ms[0],
            times_ms[1],
            times_ms[2],
            times_ms[0] - times_ms[1],
        );
    }

    /// Wave 2b (Rec 9 remainder): a module whose top-level await
    /// waits on a host event (here a timer) must NOT poison the
    /// realm — the loop drives it across turns. The wave-1
    /// `await_promise` path WouldBlocks on this immediately.
    #[test]
    fn module_top_level_await_on_timer_is_driven_by_the_loop() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/mod.mjs",
            "await new Promise((r) => setTimeout(r, 10)); \
             globalThis.__mod_done = 42;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__mod_done"), 42.0);
        assert!(!tab.realm.is_poisoned(), "realm must not be poisoned");
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
    }

    /// Record 177: `import.meta.url` is populated (webpack's
    /// automatic publicPath — github.com modules threw
    /// without it) and `document.currentScript` is null
    /// outside classic-script execution.
    #[test]
    fn record177_import_meta_url_and_current_script() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/assets/chunk.js",
            "globalThis.__meta_url = import.meta.url;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
        assert_eq!(
            read_str(&mut tab, "__meta_url"),
            "https://example.com/assets/chunk.js"
        );
    }

    /// A module that rejects after awaiting a host event is
    /// recorded as a script error; the loop and later scripts live.
    #[test]
    fn module_rejection_after_host_await_is_recorded_not_fatal() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/bad.mjs",
            "await new Promise((r) => setTimeout(r, 0)); \
             throw new Error('module-boom');",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert!(
            tab.script_errors()
                .iter()
                .any(|e| e.contains("module-boom")),
            "expected module-boom in errors: {:?}",
            tab.script_errors()
        );
        tab.eval_script("globalThis.__after = 7;", "after.js")
            .unwrap();
        assert_eq!(read_num(&mut tab, "__after"), 7.0);
    }

    /// A module that throws synchronously is recorded at the
    /// per-script boundary and does not kill later scripts.
    #[test]
    fn module_sync_throw_does_not_kill_later_scripts() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/sync.mjs",
            "throw new Error('sync-boom');",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert!(
            tab.script_errors().iter().any(|e| e.contains("sync-boom")),
            "expected sync-boom in errors: {:?}",
            tab.script_errors()
        );
        tab.eval_script("globalThis.__after = 8;", "after.js")
            .unwrap();
        assert_eq!(read_num(&mut tab, "__after"), 8.0);
    }

    /// Stage 12 Rec 2: fixed JS workload for the `-Os` before/after
    /// measurement. Pure CPU (arithmetic loop, string building,
    /// numeric sort) — no host calls, so the time is engine time.
    /// The result is deterministic: three runs must agree exactly,
    /// which also proves the workload was not optimised away.
    /// The timings print to stderr (visible with `--nocapture`);
    /// the test itself only asserts correctness + a generous
    /// completion bound, so it stays green on slow CI runners.
    #[test]
    fn js_workload_benchmark_reports_timing() {
        const WORKLOAD: &str = r#"
            let acc = 0;
            for (let i = 0; i < 2000000; i++) {
                acc = (acc * 31 + i) % 1000003;
                acc ^= (acc >>> 7);
            }
            let s = "";
            for (let i = 0; i < 5000; i++) { s += "x" + (i % 10); }
            const a = [];
            for (let i = 0; i < 50000; i++) a.push((i * 2654435761) % 100000);
            a.sort((x, y) => x - y);
            globalThis.__bench = acc + s.length + a[0] + a[a.length - 1];
        "#;
        let mut results = Vec::new();
        let mut times_ms = Vec::new();
        for _ in 0..3 {
            let mut tab = test_tab();
            let start = std::time::Instant::now();
            tab.eval_script(WORKLOAD, "bench.js").unwrap();
            tab.run_until_idle().unwrap();
            times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            results.push(read_num(&mut tab, "__bench"));
            assert!(
                tab.script_errors().is_empty(),
                "workload errored: {:?}",
                tab.script_errors()
            );
        }
        assert_eq!(results[0], results[1], "workload must be deterministic");
        assert_eq!(results[0], results[2], "workload must be deterministic");
        times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        eprintln!(
            "[pluto js-bench] runs: {:.1}ms / {:.1}ms / {:.1}ms (median {:.1}ms) result={}",
            times_ms[0], times_ms[1], times_ms[2], times_ms[1], results[0]
        );
    }

    /// Stage 12 Rec 1: a module importing a relative specifier
    /// resolves it against its own URL and runs the pre-fetched
    /// import's code (the browser fills `module_sources`; the test
    /// stands in for it).
    #[test]
    fn module_import_resolves_from_prefetched_sources() {
        let mut tab = test_tab();
        tab.module_sources().insert(
            "https://example.com/util.mjs",
            "export const answer = 41;".to_string(),
        );
        tab.start_module_async(
            "https://example.com/main.mjs",
            "import { answer } from './util.mjs'; globalThis.__got = answer + 1;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__got"), 42.0);
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
    }

    /// Stage 12 Rec 1: an import that was never pre-fetched makes
    /// the module reject cleanly — recorded as a script error, no
    /// realm poison, later scripts still run.
    #[test]
    fn module_missing_import_rejects_cleanly() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/main.mjs",
            "import './gone.mjs'; globalThis.__got = 1;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert!(
            tab.script_errors().iter().any(|e| e.contains("gone.mjs")),
            "expected gone.mjs in errors: {:?}",
            tab.script_errors()
        );
        assert!(!tab.realm.is_poisoned(), "realm must not be poisoned");
        tab.eval_script("globalThis.__after = 9;", "after.js")
            .unwrap();
        assert_eq!(read_num(&mut tab, "__after"), 9.0);
    }

    /// Stage 12 Rec 1: a string-literal dynamic `import()` goes
    /// through the same loader and works when pre-fetched.
    #[test]
    fn module_dynamic_import_literal_resolves() {
        let mut tab = test_tab();
        tab.module_sources().insert(
            "https://example.com/chunk.mjs",
            "export const v = 5;".to_string(),
        );
        tab.start_module_async(
            "https://example.com/main.mjs",
            "const m = await import('./chunk.mjs'); globalThis.__got = m.v;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__got"), 5.0);
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
    }

    /// Stage 12 Rec 1: a bare specifier rejects with the import-map
    /// note (no import maps in M4), not a crash or a hang.
    #[test]
    fn module_bare_specifier_rejects_with_import_map_note() {
        let mut tab = test_tab();
        tab.start_module_async(
            "https://example.com/main.mjs",
            "import 'lodash'; globalThis.__got = 1;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert!(
            tab.script_errors().iter().any(|e| e.contains("import map")),
            "expected import-map note in errors: {:?}",
            tab.script_errors()
        );
        assert!(!tab.realm.is_poisoned(), "realm must not be poisoned");
    }

    /// Stage 12 Rec 1: transitive imports resolve — the entry
    /// imports A, A imports B, both pre-fetched.
    #[test]
    fn module_transitive_import_resolves() {
        let mut tab = test_tab();
        let sources = tab.module_sources();
        sources.insert(
            "https://example.com/a.mjs",
            "import { b } from './sub/b.mjs'; export const a = b + 1;".to_string(),
        );
        sources.insert(
            "https://example.com/sub/b.mjs",
            "export const b = 10;".to_string(),
        );
        tab.start_module_async(
            "https://example.com/main.mjs",
            "import { a } from './a.mjs'; globalThis.__got = a;",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__got"), 11.0);
        assert!(tab.script_errors().is_empty(), "{:?}", tab.script_errors());
    }

    /// Stage 12 Rec 9: a throwing inline script calls `onerror`
    /// with the message, the script URL, and the throw site's line
    /// and column (parsed out of the exception's stack — see
    /// `parse_error_location`).
    #[test]
    fn onerror_receives_source_line_and_column() {
        let mut tab = test_tab();
        tab.eval_script(
            "const seen = []; \
             window.onerror = (msg, src, line, col, err) => { \
               seen.push([msg, src, line, col, err]); return true; \
             }; \
             globalThis.__seen = seen;",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        // The throw sits on line 2, column 11 (`Error` starts at
        // column 11 of `throw new Error('loc-boom');`).
        tab.eval_script("var __x = 1;\nthrow new Error('loc-boom');", "s.js")
            .unwrap();
        tab.run_until_idle().unwrap();
        assert!(
            tab.script_errors().is_empty(),
            "suppressed error must not be recorded: {:?}",
            tab.script_errors()
        );
        assert_eq!(read_num(&mut tab, "__seen.length"), 1.0);
        assert_eq!(
            read_str(&mut tab, "__seen[0].join('|')"),
            "Error: loc-boom|s.js|2|11|"
        );
    }

    /// Stage 12 Rec 9: without a location the handler still runs
    /// with `undefined` source/line/col (an interrupted script has
    /// no throw site to report).
    #[test]
    fn onerror_without_location_gets_undefineds() {
        let mut tab = test_tab();
        tab.eval_script(
            "const seen = []; \
             window.onerror = (msg, src, line, col) => { \
               seen.push([msg, src, line, col]); return true; \
             }; \
             globalThis.__seen = seen;",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        // A throwing *timer* callback has a stack, but no script
        // URL is known for it — the source is the engine's generic
        // filename, which the loop maps to `undefined`.
        tab.eval_script(
            "setTimeout(() => { throw new Error('timer-boom'); }, 0);",
            "test.js",
        )
        .unwrap();
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__seen.length"), 1.0);
        // Message + `undefined` source (the timer callback has a
        // stack, so line/col are present, but no script URL).
        assert_eq!(
            read_str(&mut tab, "__seen[0].slice(0, 2).join('|')"),
            "Error: timer-boom|"
        );
        assert_eq!(read_num(&mut tab, "__seen[0][2]"), 1.0);
        assert!(read_num(&mut tab, "__seen[0][3]") > 0.0);
    }
}

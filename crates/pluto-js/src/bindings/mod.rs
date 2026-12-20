//! DOM / WebIDL bindings (Stage 7, wave 2a — Recommendation 5, §(f)
//! items 1–5, in that order).
//!
//! Hand-written bindings over the wave-1 engine boundary. No QuickJS
//! type appears in any public signature of `pluto-js`; everything in
//! this module is `pub(crate)` except the [`FetchBackend`] trait and
//! the [`FetchRequest`] / [`FetchResponse`] / [`FetchError`] types,
//! which the integration wave needs to implement the backend.
//!
//! # Safety model (report §(c), non-negotiable)
//!
//! * A JS wrapper holds only a small integer id. The id maps (in
//!   [`BindingState`], plain Rust data) to a generational [`DomKey`];
//!   the key is validated against the live `Dom` on every crossing.
//!   A stale key surfaces as `null` for getters and a no-op /
//!   `TypeError` for setters — never use-after-free.
//! * Wrapper identity is a per-realm cache: the registry's `wrappers`
//!   object (id → wrapper object, a null-prototype plain object —
//!   Round 3, record 88 — not a `Map`, so a cached lookup is one
//!   property get instead of a `Map.prototype.get` JS call),
//!   populated lazily, so `document.body === document.body`. Stale
//!   entries are evicted lazily on access.
//! * No Rust code in this module stores a JS value (`Persistent`,
//!   `Function`, `Object`) past one `with_ctx` entry. Listener
//!   functions, pending-fetch resolve/reject functions, and wrappers
//!   all live in JS-side `Map`s inside one registry object, reachable
//!   only through a symbol key (`Symbol.for("pluto.registry")`).
//!   Rust holds ids and keys only, so there is no Persistent
//!   drop-order hazard on navigation (wave 1's rule, kept).
//! * `this` is validated on every method; a wrong `this` throws
//!   `TypeError`. Argument conversion follows WebIDL where stated;
//!   departures are flagged `M4:` in code comments.
//! * Rust errors surface as JS exceptions with the right name
//!   (`TypeError`, `HierarchyRequestError`, `NotFoundError`,
//!   `InvalidStateError`, `SyntaxError` where noted).
//!
//! # Registry (symbol-keyed — wave-1 gap (a), fixed here)
//!
//! Wave 1 left the `__pluto_timers` / `__pluto_raf` Maps reachable by
//! name. They now live in the registry object, keyed by
//! `Symbol.for("pluto.registry")` on `globalThis` (non-enumerable via
//! string keys; a page that guesses the `Symbol.for` key can still
//! reach it — the symbol hides the registries from enumeration and
//! from name lookup, it is not a capability boundary). The same
//! registry holds `wrappers`, `listeners`, `fetches`, `responses`,
//! `headers`, and `prototypes`. `TabJs`'s timer/rAF code and this
//! module share [`registry`] / [`registry_map`].
//!
//! # What is NOT built here (Rec 11)
//!
//! Full WebIDL/codegen, workers, Shadow DOM, `IntersectionObserver`,
//! import maps, full fetch/CORS (CORS is M5 — see the `TODO(M5)` at
//! the fetch gate in `fetch.rs`), CSP (M10 — see the `TODO(M10)` at
//! the same gate). `MutationObserver` / `ResizeObserver` landed in
//! Stage 8 and were completed in the observer record
//! (v0.10.49: transient observers, move/coalesced records,
//! implied observe options, initial 0x0 resize entries — see
//! [`observers`]); storage (`localStorage` /
//! `sessionStorage`, Stage 9 Rec 4) and `navigator.permissions`
//! (Stage 9 Rec 11) landed in Stage 9 — see [`storage`] and
//! [`permissions`]. Each remaining item gets a one-line
//! `TODO(stage)` at its hook point.
//!
//! TODO(M5): WebIDL/codegen — the bindings in this module are
//! hand-written per interface; a generator would replace them when
//! the binding surface grows (forms, storage, workers).

pub mod api178;
pub mod blob;
pub mod broadcast;
pub mod custom_elements;
pub mod dom;
pub mod events;
pub mod eventsource;
pub mod fetch;
pub mod fonts;
pub mod host_completion;
pub mod forms;
pub mod history;
pub mod indexed_db;
pub mod media;
pub mod mse;
pub mod observers;
pub mod opfs;
pub mod performance;
pub mod permissions;
pub mod range;
pub mod service_worker;
pub mod storage;
pub mod streams;
pub mod subtle;
pub mod text_encoding;
pub mod webcodecs;
pub mod webgl;
pub mod websocket;
pub mod worker;
pub mod xhr;
// Also compiled for the stage I/J/K integration tests
// (tests/dom_stage_ijk.rs), which need a fresh process:
// tok-js pools are bump-allocated, one realm per process.
#[cfg(any(test, feature = "test-host"))]
pub mod test_host;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_canvas;
#[cfg(test)]
mod tests_media;
#[cfg(test)]
mod tests_webgl;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rquickjs::function::This;
use rquickjs::{Atom, Ctx, FromJs, Function, Object, Symbol, Value};

use crate::bindings::permissions::{MemoryPermissionsBackend, PermissionName, PermissionsBackend};
use crate::bindings::storage::{MemoryStorageBackend, StorageBackend};
use crate::error::JsError;
use crate::event_loop::LoopState;
use crate::host::{DomHost, DomKey};
use crate::observers::{IntersectionObserverRegistry, ResizeObserverRegistry};
use crate::realm::TabRealm;

pub use fetch::{
    FetchBackend, FetchCompletion, FetchError, FetchRequest, FetchResponse, ResponseType,
};

/// `Symbol.for("pluto.registry")` — the registry key. Reconstructed
/// on every entry (a global symbol), so Rust never has to store it.
pub const REGISTRY_SYMBOL: &str = "pluto.registry";

/// `Symbol.for("pluto.domkey")` — the per-wrapper DomKey-id property.
pub const DOMKEY_SYMBOL: &str = "pluto.domkey";

/// `Symbol.for("pluto.response")` — the per-Response body id property.
pub const RESPONSE_SYMBOL: &str = "pluto.response";

/// `Symbol.for("pluto.headers")` — the per-Headers id property.
pub const HEADERS_SYMBOL: &str = "pluto.headers";

/// `Symbol.for("pluto.request")` — the per-Request id property.
pub const REQUEST_SYMBOL: &str = "pluto.request";

/// `Symbol.for("pluto.abortSignal")` — the per-AbortSignal id property.
pub const ABORT_SIGNAL_SYMBOL: &str = "pluto.abortSignal";

/// `Symbol.for("pluto.targetId")` — the standalone-`EventTarget` id
/// property (Stage 16 Phase 3, Rec 11/12): a `WebSocket` /
/// `EventSource` object carries its registry target id under this
/// symbol, so `target_id_of_this` can resolve it without a `DomKey`.
pub const TARGET_ID_SYMBOL: &str = "pluto.targetId";

/// `Symbol.for("pluto.url")` — the per-URL / per-URLSearchParams id property.
pub const URL_SYMBOL: &str = "pluto.url";

/// `Symbol.for("pluto.canvasGradient")` — the host gradient id on
/// a `CanvasGradient` object (Stage 15, M7 Phase 3, Rec 8).
pub const CANVAS_GRADIENT_SYMBOL: &str = "pluto.canvasGradient";

/// `window`'s target id in the listener registry (the window has no
/// `DomKey`).
pub const WINDOW_TARGET_ID: u64 = u64::MAX;

/// Shared binding state. Plain Rust data only — no JS values — so it
/// can be dropped in any order relative to the realm. The JS values
/// (wrappers, listeners, pending fetches) live in the registry Maps.
pub struct BindingState {
    /// The tab's user-activation state (Stage 16 Phase 1, Rec 7),
    /// shared with `TabJs`: the same `Rc` survives navigation
    /// (sticky activation persists; transient is cleared by
    /// `TabJs::navigate`), and `navigator.userActivation` reads
    /// it through this handle. The renderer records gestures
    /// into it from the trusted `InputEvent` path.
    pub user_activation: Rc<RefCell<crate::activation::UserActivation>>,
    /// The layout viewport in CSS px, shared with `TabJs` (the
    /// same `Rc` survives navigation, like `user_activation`).
    /// `window.matchMedia` / `innerWidth` / `innerHeight` read
    /// it; the worker writes it on resize via
    /// [`crate::TabJs::set_viewport`]. Default is the worker's
    /// default viewport (1024×768) so the first realm agrees
    /// with the layout viewport before any resize arrives.
    pub viewport: Rc<Cell<(f32, f32)>>,
    /// Device pixels per CSS px (record 155):
    /// `window.devicePixelRatio` reads it. The worker writes the
    /// page-zoom factor here (the shell's HiDPI scale factor never
    /// reaches the worker yet, so at 100% zoom this is 1.0 and at
    /// 150% zoom 1.5, matching Chrome's zoom behaviour). Shared
    /// with `TabJs` and survives navigation, like `viewport`.
    pub device_pixel_ratio: Rc<Cell<f32>>,
    /// Node → owner document for nodes created through a detached
    /// document (`document.implementation.createHTMLDocument`,
    /// record 155) before they are appended anywhere: the parent
    /// chain cannot name their document yet, so
    /// `Node.ownerDocument` consults this map. Nodes in the main
    /// tree are not recorded (their owner is the main document).
    pub owner_documents: HashMap<DomKey, DomKey>,
    /// The host document, set by the per-tab worker via
    /// [`crate::TabJs::set_dom_host`]. `None` until then: bindings
    /// that need a document throw `InvalidStateError` (M4: the
    /// document is always attached before scripts run in the
    /// integration wave; tests attach a [`test_host::TestHost`]).
    pub host: Option<Rc<RefCell<Box<dyn DomHost>>>>,
    /// BroadcastChannel bus endpoint for this realm (record
    /// 182), registered at install; dropping the bindings
    /// (navigation / worker terminate) unregisters it.
    pub bc_endpoint: Option<crate::broadcast::BroadcastEndpoint>,
    /// Fixed broadcast origin for worker/SW realms; `None`
    /// on the page, where the live document URL rules.
    pub bc_fixed_origin: Option<String>,
    /// Window named access (record 176): the global properties
    /// the sync installed from element ids/names — `(name,
    /// element)` for a single match, `(name, None)` for a
    /// multi-match array — so a later sync can remove the ones
    /// that no longer exist and detect a page assignment
    /// shadowing one (the current value stops being our
    /// wrapper).
    pub named_installed: Vec<(String, Option<DomKey>)>,
    /// Names the page shadowed by assigning its own global:
    /// the sync never reinstalls these (named properties sit
    /// below own properties in the spec's lookup order).
    pub named_shadowed: Vec<String>,
    /// Document revision the named-access sync last ran at;
    /// `None` until the first sync. An unchanged revision
    /// skips the sync wholesale.
    pub named_revision: Option<u64>,
    /// The fetch backend, set via [`crate::TabJs::set_fetch_backend`].
    /// `None` until then: `fetch()` rejects with a `TypeError`.
    pub fetch_backend: Option<std::sync::Arc<dyn FetchBackend>>,
    /// Captured `console` output as `(level, message)` pairs, for
    /// tests and for the host log hook. `console` also writes through
    /// `tracing` (see `dom.rs`).
    pub console_lines: Vec<(String, String)>,
    /// Script/callback errors recorded by bindings (listener throws,
    /// `onerror` reports). Drained into `TabJs::script_errors`.
    pub errors: Vec<String>,
    /// Next wrapper id (sequential; exact in an f64 JS Map key).
    pub next_wrapper_id: u64,
    /// Wrapper id → `DomKey` (the identity cache's Rust half).
    pub wrapper_keys: HashMap<u64, DomKey>,
    /// `DomKey` → wrapper id (reverse lookup).
    pub wrapper_ids: HashMap<DomKey, u64>,
    /// Next pending-fetch id.
    pub next_fetch_id: u64,
    /// Next response / headers object id.
    pub next_body_id: u64,
    /// In-flight fetch requests, by id (the backend outcome arrives
    /// later, on the Networking task queue).
    pub pending_fetches: HashMap<u64, FetchRequest>,
    /// Record 177: fetch start instants, for the resource
    /// timing entry reported when the fetch settles.
    pub fetch_started: HashMap<u64, std::time::Instant>,
    /// Response status by fetch id, stashed at Headers so
    /// the resource entry at Done carries it (R4).
    pub fetch_status: HashMap<u64, u16>,
    /// `document.currentScript` (record 177): the classic
    /// script element currently executing, set by the host
    /// around script execution, `None` at all other times
    /// (modules, callbacks, eval). Webpack's automatic
    /// publicPath reads it.
    pub current_script: Option<crate::host::DomKey>,
    /// Response bodies, by body id (bytes are Rust data, not JS).
    pub response_bodies: HashMap<u64, Vec<u8>>,
    /// Response headers, by body id.
    pub response_headers: HashMap<u64, Vec<(String, String)>>,
    /// Next `MutationObserver` id (sequential; exact in an f64 JS
    /// Map key). The callback + instance live in the registry's
    /// `mutationObservers` / `mutationObserverInstances` Maps.
    pub next_mutation_observer_id: u64,
    /// Next `ResizeObserver` id. The callback + instance live in
    /// the registry's `resizeObservers` /
    /// `resizeObserverInstances` Maps.
    pub next_resize_observer_id: u64,
    /// The `ResizeObserver` registry: every observation of every
    /// observer in this tab, plus their `lastReportedSizes`. The
    /// `TabJs` rendering step drives its gather/broadcast loop.
    pub resize_registry: ResizeObserverRegistry,
    /// Next `IntersectionObserver` id. The callback + instance live
    /// in the registry's `intersectionObservers` /
    /// `intersectionObserverInstances` Maps.
    pub next_intersection_observer_id: u64,
    /// The `IntersectionObserver` registry: every observation of
    /// every observer in this tab, plus their `lastReported`
    /// ratios and the pending entries awaiting the queued delivery
    /// task. The `TabJs` rendering step drives its gather; the
    /// delivery task drains the pending queue after paint.
    pub intersection_registry: IntersectionObserverRegistry,
    /// The storage backend behind `localStorage` /
    /// `sessionStorage` (Stage 9 Rec 4). Default: the in-memory
    /// [`MemoryStorageBackend`] (process-shared local buckets,
    /// per-realm session buckets). The integration wave replaces
    /// this with its profile-backed backends once `TabJs` gains a
    /// setter (see the wiring note in
    /// `pluto-browser::js_host`); `TabJs::navigate` re-attaches
    /// whatever backend is set there, like the fetch backend.
    pub storage_backend: std::sync::Arc<dyn StorageBackend>,
    /// The permission store behind `navigator.permissions`
    /// (Stage 9 Rec 11). Default: the in-memory
    /// [`MemoryPermissionsBackend`]. Replaced by the
    /// profile-persisted store the same way as
    /// [`BindingState::storage_backend`].
    pub permissions_backend: std::sync::Arc<dyn PermissionsBackend>,
    /// Next `PermissionStatus` id (sequential; exact in an f64 JS
    /// Map key). The status objects live in the registry's
    /// `permissionStatuses` Map.
    pub next_permission_status_id: u64,
    /// `PermissionStatus` id → (feature, sysex), so a state
    /// change can dispatch `onchange` to the right statuses.
    pub permission_status_features: HashMap<u64, (PermissionName, bool)>,
    /// `console.count` counters, by label (Stage 12 Rec 10).
    pub console_counts: HashMap<String, u64>,
    /// `console.time` timers, by label: when the timer started.
    pub console_timers: HashMap<String, std::time::Instant>,
    /// `console.group` nesting depth: captured lines are indented
    /// by two spaces per level.
    pub console_group_depth: usize,
    /// Next `Request` id.
    pub next_request_id: u64,
    /// `Request` data, by id (url / method / headers / body /
    /// signal). The JS object holds only the id.
    pub requests: HashMap<u64, fetch::StoredRequest>,
    /// Pending-fetch id → `AbortSignal` id that can cancel it.
    pub fetch_signals: HashMap<u64, u64>,
    /// `AbortSignal` state, by id (aborted flag + the fetch ids
    /// registered on it).
    pub abort_signals: HashMap<u64, fetch::AbortSignalState>,
    /// Next `AbortSignal` id.
    pub next_signal_id: u64,
    /// Next `URL` / `URLSearchParams` id.
    pub next_url_id: u64,
    /// `URL` / `URLSearchParams` data, by id.
    pub url_entries: HashMap<u64, dom::UrlEntry>,
    /// Response URL + `redirected`, by body id (set by
    /// `make_response`; read by the `url` / `redirected` accessors
    /// and by `Response.clone()`).
    pub response_urls: HashMap<u64, (String, bool)>,
    /// Next `Blob` id (record 102).
    pub next_blob_id: u64,
    /// `Blob` data, by id (bytes + MIME type). The JS object
    /// holds only the id (see `blob.rs`).
    pub blobs: HashMap<u64, blob::BlobData>,
    /// Next `blob:` URL serial (record 102).
    pub next_blob_url_id: u64,
    /// `blob:` URL → `Blob` id, for `URL.createObjectURL` /
    /// `revokeObjectURL`. No fetch support yet — the mapping is
    /// the bookkeeping; `fetch(blob:…)` is a follow-up.
    pub blob_urls: HashMap<String, u64>,
    /// Next `MediaSource` id (MSE record).
    pub next_mse_id: u64,
    /// Live `MediaSource` states, by id — shared with the
    /// attached element's session (see `bindings/mse.rs`).
    pub media_sources: HashMap<u64, Rc<RefCell<pluto_media::MseState>>>,
    /// Next `SourceBuffer` id (unique across the realm).
    pub next_source_buffer_id: u64,
    /// `SourceBuffer` id → owning `MediaSource` id.
    pub source_buffer_owner: HashMap<u64, u64>,
    /// `blob:` URL → `MediaSource` id, for
    /// `URL.createObjectURL(mediaSource)`.
    pub mse_blob_urls: HashMap<String, u64>,
    /// `MediaSource` id → attached element key.
    pub mse_attached_element: HashMap<u64, DomKey>,
    /// Next `Range` id (record 108).
    pub next_range_id: u64,
    /// Live `Range` boundaries, by id (the JS wrapper holds
    /// only the id — see `range.rs` — and is `===`-stable
    /// through the registry's `ranges` Map).
    pub ranges: HashMap<u64, range::RangeData>,
    /// The document `Selection` (record 108): anchor/focus
    /// plus the primary range id and any extra ranges from
    /// `addRange`. The singleton wrapper lives in the
    /// registry's `selection` Map.
    pub selection: range::SelectionData,
    /// Next posted-message id (record 102, `window.postMessage`):
    /// the cloned payload waits in the `postedMessages` registry
    /// map until the async dispatch runs.
    pub next_posted_message_id: u64,
    /// `Image()` / `<img>` load state, by node key: whether the
    /// current `src` has loaded, and its intrinsic size.
    pub image_states: HashMap<DomKey, dom::ImageLoadState>,
    /// `<video>` / `<audio>` media state, by node key (Stage 16,
    /// M8 Phase 2, Rec 4): one [`media::MediaState`] per element,
    /// following the `image_states` pattern — the JS object holds
    /// only the key, the session + candidates live here.
    pub media_states: HashMap<DomKey, media::MediaState>,
    /// Next `Animation` registry id (M6 Phase 3, Rec 11).
    pub next_animation_id: u64,
    /// WAAPI animation object ids, by (element, host anim id) —
    /// `getAnimations()` returns the same object `animate()` did.
    pub animation_objects: HashMap<(DomKey, u64), u64>,
    /// CSS animation object ids, by (element, animation name).
    pub css_animation_objects: HashMap<(DomKey, String), u64>,
    /// Local play-state + clock for an `Animation` object, by
    /// registry id (the engine is the authority for sampled
    /// values; this is only the JS-visible `playState` /
    /// `currentTime` bookkeeping).
    pub animation_locals: HashMap<u64, dom::AnimationLocal>,
    /// The `AnimateSpec` behind a WAAPI `Animation` object, by
    /// registry id — `play()` after `finish()` re-requests the
    /// animation with the same spec (a finished engine entry is
    /// gone, so there is nothing to resume).
    pub animation_specs: HashMap<u64, crate::host::AnimateSpec>,
    /// Cancelled WAAPI animations, by (element, host anim id):
    /// `getAnimations` skips these until the host forgets them
    /// (host ids are monotonic, so a fresh `animate()` never
    /// collides with a tombstone).
    pub animation_tombstones: std::collections::HashSet<(DomKey, u64)>,
    /// The current session-history state (Stage 16 Phase 3, Rec 8):
    /// the JSON `pushState` / `replaceState` stored, or `None`
    /// (JS `null`). Restored from `CommitNavigation.state_json` on
    /// traversal / reload; cleared on a fresh navigation. Only
    /// JSON-serializable state survives — `JSON.stringify` at
    /// store time, `JSON.parse` at read time; a `Map` / `Date` /
    /// function degrades to its JSON shape (documented in
    /// `bindings/history.rs`).
    pub history_state_json: Option<String>,
    /// The session-history length mirrored from the shell (Stage 16
    /// Phase 3, Rec 8): `HistorySync` is authoritative; before the
    /// first sync after a navigation the realm reports 1 (its own
    /// entry). `pushState` bumps it locally (truncate-forward +
    /// push) so `history.length` is right even with no shell
    /// round-trip yet.
    pub history_length: usize,
    /// The session-history index mirrored from the shell (Stage 16
    /// Phase 3, Rec 8): the current entry's position, for the
    /// local `pushState` length bookkeeping above.
    pub history_index: usize,
    /// Next `ReadableStream` id (Stage 16 Phase 3, Rec 12).
    pub next_stream_id: u64,
    /// Live stream state, by stream id: the queued chunks + the
    /// closed / errored flags + the fetch feeding it (if any).
    pub stream_states: HashMap<u64, streams::StreamState>,
    /// Body ids whose stream finished (`Done` arrived — Stage 16
    /// Phase 3, Rec 12): `.text()` / `.json()` / `.blob()` /
    /// `.arrayBuffer()` read the buffer directly then; before that
    /// they wait via the registry's `bodyWaiters` Map.
    pub response_complete: std::collections::HashSet<u64>,
    /// Body ids disturbed by a read (REST round R1 bodyUsed).
    pub body_disturbed: std::collections::HashSet<u64>,
    /// Body id → the `ReadableStream` id behind `Response.body`
    /// (Stage 16 Phase 3, Rec 12): `abort()` errors the live
    /// stream through this, and `clone()` leaves the stream
    /// untouched (it copies the buffered bytes instead).
    pub response_streams: HashMap<u64, u64>,
    /// Stream-fetch id → the body id its `Headers` event created
    /// (Stage 16 Phase 3, Rec 12): the chunk / done / error router
    /// and `abort()` find the response through this.
    pub fetch_bodies: HashMap<u64, u64>,
    /// `Response.clone()` tees (Stage 16 Phase 3, Rec 12):
    /// source body id → clone body ids. A clone made while the
    /// source body is still streaming registers here, so later
    /// chunks fan out to the clone's buffer + stream as well as
    /// the source's (spec `clone()` tees the stream — a clone made
    /// immediately after `fetch()` resolves must still read the
    /// full body). `Done` / `Error` finish every body in the tree
    /// (transitively — a clone of a clone tees the clone).
    pub body_tees: HashMap<u64, Vec<u64>>,
    /// The WebSocket backend, set via
    /// [`crate::TabJs::set_websocket_backend`]. `None` until then:
    /// `new WebSocket()` throws a `TypeError` (same shape as a
    /// missing fetch backend).
    pub ws_backend: Option<std::sync::Arc<dyn websocket::WebSocketBackend>>,
    /// Next `WebSocket` id (Stage 16 Phase 3, Rec 11).
    pub next_ws_id: u64,
    /// `WebSocket` state, by socket id: readyState / binaryType /
    /// url — the JS object holds only the id, like `Response`.
    pub ws_states: HashMap<u64, websocket::WsState>,
    /// Next `EventSource` id (Stage 16 Phase 3, Rec 12).
    pub next_event_source_id: u64,
    /// `EventSource` state, by id: url / last-event-id / retry /
    /// readyState / the in-flight stream fetch id.
    pub event_sources: HashMap<u64, eventsource::EventSourceState>,
    /// Stream-fetch id → `EventSource` id (Stage 16 Phase 3, Rec
    /// 12): the stream-event router checks this first — an
    /// `EventSource` fetch feeds the SSE parser, anything else
    /// feeds a `fetch()` response stream.
    pub event_source_fetches: HashMap<u64, u64>,
    /// The SSE parser per `EventSource` id (Stage 16 Phase 3, Rec
    /// 12): line buffer + the in-progress event fields.
    pub sse_parsers: HashMap<u64, eventsource::SseParser>,
    /// Next `XMLHttpRequest` id (Record 101).
    pub next_xhr_id: u64,
    /// `XMLHttpRequest` state, by id: readyState / method / url /
    /// headers / status / accumulated body — the JS object holds
    /// only the id, like `Response`.
    pub xhr_states: HashMap<u64, xhr::XhrState>,
    /// Stream-fetch id → `XMLHttpRequest` id (Record 101): the
    /// stream-event router checks this after `EventSource` — an
    /// XHR fetch feeds the XHR state machine, anything else feeds
    /// a `fetch()` response stream.
    pub xhr_fetches: HashMap<u64, u64>,
    /// The tab's timer wheel (Record 101): `XMLHttpRequest`
    /// timeouts schedule on it and cancel from it. Set by
    /// `install_xhr`; `None` until then.
    pub loop_state: Option<Rc<RefCell<LoopState>>>,
    /// True once the page has defined a custom element
    /// (Record 156). The DOM mutation hooks check this first,
    /// so a page with no custom elements pays one bool read
    /// per mutation and never enters the registry shim.
    pub custom_elements_active: bool,
    /// Next dedicated-worker id (record 165).
    pub next_worker_id: u64,
    /// Live dedicated workers, by id: the tab-side handles
    /// (command channel + terminate flag). Dropping a handle
    /// terminates its worker thread, so a fresh `BindingState`
    /// on navigation tears every worker down.
    pub workers: HashMap<u64, worker::WorkerHandle>,
    /// The service worker manager (record 166): process-wide
    /// by default; tests attach a fresh one. Survives
    /// navigation (re-attached by `TabJs::navigate`).
    pub sw_manager: std::sync::Arc<service_worker::SwManager>,
    /// This tab's client id in the manager (the shell tab id),
    /// set by `TabJs::set_sw_client`.
    pub sw_tab_id: Option<u64>,
    /// The bypass fetch backend for service-worker-internal
    /// fetches (registration, cache add): never intercepted.
    /// `None` falls back to `fetch_backend` (tests).
    pub sw_bypass_backend: Option<std::sync::Arc<dyn FetchBackend>>,
    /// Next page-started service worker operation id.
    /// The IndexedDB backend override (record 169). `None`
    /// uses the process-global backend (in-memory until the
    /// engine attaches the profile backend); tests attach a
    /// fresh in-memory backend for isolation.
    pub idb_backend: Option<std::sync::Arc<dyn indexed_db::IdbBackend>>,
    pub next_sw_op_id: u64,
    /// Outstanding page-started service worker operations
    /// (register/update/unregister/cache-add): the tab loop
    /// stays awake while any are in flight.
    pub sw_ops_pending: usize,
}

impl BindingState {
    pub fn new() -> Self {
        Self {
            user_activation: Rc::new(RefCell::new(crate::activation::UserActivation::new())),
            viewport: Rc::new(Cell::new((1024.0, 768.0))),
            device_pixel_ratio: Rc::new(Cell::new(1.0)),
            owner_documents: HashMap::new(),
            host: None,
            bc_endpoint: None,
            bc_fixed_origin: None,
            named_installed: Vec::new(),
            named_shadowed: Vec::new(),
            named_revision: None,
            fetch_backend: None,
            console_lines: Vec::new(),
            errors: Vec::new(),
            next_wrapper_id: 1,
            wrapper_keys: HashMap::new(),
            wrapper_ids: HashMap::new(),
            next_fetch_id: 1,
            next_body_id: 1,
            pending_fetches: HashMap::new(),
            fetch_started: HashMap::new(),
            fetch_status: HashMap::new(),
            current_script: None,
            response_bodies: HashMap::new(),
            response_headers: HashMap::new(),
            next_mutation_observer_id: 1,
            next_resize_observer_id: 1,
            resize_registry: ResizeObserverRegistry::default(),
            next_intersection_observer_id: 1,
            intersection_registry: IntersectionObserverRegistry::default(),
            storage_backend: std::sync::Arc::new(MemoryStorageBackend::default_for_realm()),
            permissions_backend: std::sync::Arc::new(MemoryPermissionsBackend::new()),
            next_permission_status_id: 1,
            permission_status_features: HashMap::new(),
            console_counts: HashMap::new(),
            console_timers: HashMap::new(),
            console_group_depth: 0,
            next_request_id: 1,
            requests: HashMap::new(),
            fetch_signals: HashMap::new(),
            abort_signals: HashMap::new(),
            next_signal_id: 1,
            next_url_id: 1,
            url_entries: HashMap::new(),
            response_urls: HashMap::new(),
            next_blob_id: 1,
            blobs: HashMap::new(),
            next_range_id: 1,
            ranges: HashMap::new(),
            selection: range::SelectionData::default(),
            next_blob_url_id: 1,
            blob_urls: HashMap::new(),
            next_mse_id: 1,
            media_sources: HashMap::new(),
            next_source_buffer_id: 1,
            source_buffer_owner: HashMap::new(),
            mse_blob_urls: HashMap::new(),
            mse_attached_element: HashMap::new(),
            next_posted_message_id: 1,
            image_states: HashMap::new(),
            media_states: HashMap::new(),
            next_animation_id: 1,
            animation_objects: HashMap::new(),
            css_animation_objects: HashMap::new(),
            animation_locals: HashMap::new(),
            animation_specs: HashMap::new(),
            animation_tombstones: std::collections::HashSet::new(),
            history_state_json: None,
            history_length: 1,
            history_index: 0,
            next_stream_id: 1,
            stream_states: HashMap::new(),
            response_complete: std::collections::HashSet::new(),
            body_disturbed: std::collections::HashSet::new(),
            response_streams: HashMap::new(),
            fetch_bodies: HashMap::new(),
            body_tees: HashMap::new(),
            ws_backend: None,
            next_ws_id: 1,
            ws_states: HashMap::new(),
            next_event_source_id: 1,
            event_sources: HashMap::new(),
            event_source_fetches: HashMap::new(),
            sse_parsers: HashMap::new(),
            next_xhr_id: 1,
            xhr_states: HashMap::new(),
            xhr_fetches: HashMap::new(),
            loop_state: None,
            custom_elements_active: false,
            next_worker_id: 1,
            workers: HashMap::new(),
            sw_manager: service_worker::SwManager::global(),
            sw_tab_id: None,
            sw_bypass_backend: None,
            idb_backend: None,
            next_sw_op_id: 1,
            sw_ops_pending: 0,
        }
    }
}

impl Default for BindingState {
    fn default() -> Self {
        Self::new()
    }
}

/// The global registry symbol for this realm.
pub fn registry_symbol<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Symbol<'js>> {
    Symbol::new_global(ctx.clone(), REGISTRY_SYMBOL)
}

/// The registry object on `globalThis`, creating it (with its Maps)
/// if this is the first call for the realm.
pub fn registry<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    let globals = ctx.globals();
    let sym = registry_symbol(ctx)?;
    let atom: Atom = sym.as_atom();
    // Round 3 (record 88): one property get, not contains-key +
    // get — a missing key reads `undefined`, and the registry is
    // the only value ever stored under this symbol.
    let existing: Value = globals.get(atom.clone())?;
    if let Some(reg) = existing.as_object() {
        return Ok(reg.clone());
    }
    let reg = Object::new(ctx.clone())?;
    // One Map per registry use; timers/rAF are wave 1's, the rest are
    // wave 2a's. Created here so either install order works.
    // `wrappers` is NOT in this list: it is a null-prototype plain
    // object, not a Map (Round 3, record 88 — see `wrapper_get`).
    for name in [
        "timers",
        "raf",
        // Record 95: idle callbacks (`requestIdleCallback`),
        // alongside the timers they ride on.
        "idle",
        "listeners",
        "fetches",
        "responses",
        "headers",
        "prototypes",
        "classLists",
        "styles",
        "mutationObservers",
        "mutationObserverInstances",
        "resizeObservers",
        "resizeObserverInstances",
        "intersectionObservers",
        "intersectionObserverInstances",
        // Stage 15 (M7 Phase 3, Rec 8/9): cached 2D context
        // objects, by wrapper id (like `classLists` / `styles`
        // above — `getContext('2d')` is `===`-stable), and live
        // `CanvasGradient` objects, by host gradient id.
        "canvasContexts",
        // Record 170: live WebGLRenderingContext objects, by
        // canvas wrapper id (same identity rule as 2D above).
        "webglContexts",
        "canvasGradients",
        // Stage 5a2: live `CanvasPattern` objects, by host
        // pattern id (the gradient identity rule above).
        "canvasPatterns",
        // Stage 9 Rec 11: live `PermissionStatus` objects, by id,
        // so a state change can dispatch `onchange` to them.
        "permissionStatuses",
        // Loop-driven modules (wave 2b): the module promise lives
        // here while its top-level await waits on a host event; the
        // loop polls it by id (see `TabRealm::poll_module`).
        "modules",
        // Stage 12 Rec 7: cached per-element `dataset` objects, by
        // wrapper id (like `classLists` / `styles` above).
        "datasets",
        // M6 Phase 3 (Rec 11): live `Animation` objects, by
        // registry id — `animate()` and `getAnimations()` return
        // the same object for the same running animation.
        "animations",
        // Stage 12 Rec 7: the cached `searchParams` object per
        // `URL`, by URL id (`URL.searchParams` is `===`-stable).
        "urlSearchParams",
        // Stage 12 Rec 8: live `AbortSignal` objects, by id, so a
        // `Request.signal` read returns the same object.
        "abortSignals",
        // Stage 16 Phase 3 (Rec 12): live `ReadableStream` objects,
        // by stream id — `Response.body` and the `getReader()` queue
        // live here as bytes + flags; pending `read()` resolvers
        // live in the registry's `streamWaiters` Map (JS values
        // never live in this struct).
        "streams",
        // Stage 16 Phase 3 (Rec 12): pending `read()` resolvers
        // for a stream id — stream id → Array of
        // `{ resolve, reject }` — drained when a chunk lands or
        // the stream closes / errors.
        "streamWaiters",
        // Stage 16 Phase 3 (Rec 12): pending body-consumer
        // promises (`.text()` / `.json()` / `.blob()` /
        // `.arrayBuffer()` called before the body finished
        // streaming) — body id → Array of
        // `{ resolve, reject, method }`.
        "bodyWaiters",
        // Stage 16 Phase 3 (Rec 11): live `WebSocket` objects, by
        // socket id — `close()` / `send()` look the object up here.
        "webSockets",
        // Stage 16 Phase 3 (Rec 12): live `EventSource` objects,
        // by id — reconnect and `close()` look the object up here.
        "eventSources",
        // Record 101: live `XMLHttpRequest` objects, by XHR id —
        // `resolve_xhr_stream_event` / `fire_xhr_timeout` look the
        // object up here (same shape as `webSockets` above).
        "xmlHttpRequests",
        "xhrUploads",
        // Round R2: parsed XHR document responses
        // (responseXML / responseType=document), by XHR id,
        // so identity is stable across accesses.
        "xhrXmlDocs",
        "requestBodies",
        "responseBodyStreams",
        // Record 165: live dedicated `Worker` objects, by
        // worker id — message/error dispatch looks the object
        // up here (same shape as `webSockets` above).
        "workers",
        // Record 166: pending service worker operations
        // (register/update/unregister/cache-add promise halves).
        "swPending",
        // Record 108: live `Range` wrappers, by range id, so the
        // same Range reads `===` to itself (`getRangeAt` /
        // `cloneRange`); and the singleton `Selection` wrapper,
        // under key 0.
        "ranges",
        "selection",
        // Record 102: cloned `window.postMessage` payloads, by
        // posted-message id — the clone waits here until the
        // async dispatch task runs `__pluto_dispatch_posted`.
        "postedMessages",
        // Stage 16 Phase 3 (Rec 11/12): standalone `EventTarget`
        // objects (`WebSocket` / `EventSource` — no `DomKey`), by
        // registry id, so dispatch can find them; and the `on*`
        // handler-property values, by `"<target-id>:<type>"` key
        // (see `install_event_handler_property`).
        "standaloneTargets",
        "onhandlers",
        // Record 155: live `DOMImplementation` objects, by the
        // document's wrapper id (`document.implementation` is
        // `===`-stable per document).
        "implementations",
    ] {
        let map: Object = ctx.eval("new Map()")?;
        reg.set(name, map)?;
    }
    // The wrappers collection is a null-prototype plain object
    // keyed by decimal wrapper id (Round 3, record 88): reading a
    // wrapper is one C-level property get, where the Map version
    // paid a property get for `get` plus a full JS call into
    // `Map.prototype.get` with argument conversion. Null prototype
    // so no lookup ever walks `Object.prototype`, and numeric keys
    // cannot collide with a named property.
    let wrappers = Object::new_proto(ctx.clone(), None)?;
    reg.set("wrappers", wrappers)?;
    // Non-enumerable, non-writable, non-configurable: the Maps are
    // reachable only through the symbol, never by name.
    globals.prop(atom, rquickjs::object::Property::from(reg.clone()))?;
    Ok(reg)
}

/// One named `Map` out of the registry.
pub fn registry_map<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<Object<'js>> {
    let reg = registry(ctx)?;
    reg.get(name)
}

/// Get a value out of a registry `Map` by numeric id.
pub fn map_get<'js>(_ctx: &Ctx<'js>, map: &Object<'js>, id: u64) -> rquickjs::Result<Value<'js>> {
    let get: Function = map.get("get")?;
    get.call((This(map.clone()), id as f64))
}

/// Set a value in a registry `Map` by numeric id.
pub fn map_set<'js>(
    _ctx: &Ctx<'js>,
    map: &Object<'js>,
    id: u64,
    value: Value<'js>,
) -> rquickjs::Result<()> {
    let set: Function = map.get("set")?;
    let _: Value = set.call((This(map.clone()), id as f64, value))?;
    Ok(())
}

/// Delete an entry from a registry `Map` by numeric id.
pub fn map_delete<'js>(_ctx: &Ctx<'js>, map: &Object<'js>, id: u64) {
    if let Ok(delete) = map.get::<_, Function>("delete") {
        let _: rquickjs::Result<Value> = delete.call((This(map.clone()), id as f64));
    }
}

/// Get a value out of a registry `Map` by string key.
pub fn map_get_str<'js>(
    _ctx: &Ctx<'js>,
    map: &Object<'js>,
    key: &str,
) -> rquickjs::Result<Value<'js>> {
    let get: Function = map.get("get")?;
    get.call((This(map.clone()), key))
}

/// Set a value in a registry `Map` by string key.
pub fn map_set_str<'js>(
    _ctx: &Ctx<'js>,
    map: &Object<'js>,
    key: &str,
    value: Value<'js>,
) -> rquickjs::Result<()> {
    let set: Function = map.get("set")?;
    let _: Value = set.call((This(map.clone()), key, value))?;
    Ok(())
}

/// Delete an entry from a registry `Map` by string key.
pub fn map_delete_str<'js>(_ctx: &Ctx<'js>, map: &Object<'js>, key: &str) {
    if let Ok(delete) = map.get::<_, Function>("delete") {
        let _: rquickjs::Result<Value> = delete.call((This(map.clone()), key));
    }
}

/// Render a wrapper id as a decimal string into `buf` (no
/// allocation — this is the hottest lookup in the bindings).
/// Returns the used slice.
fn wrapper_key(id: u64, buf: &mut [u8; 20]) -> &str {
    let mut n = id;
    let mut i = buf.len();
    if n == 0 {
        i -= 1;
        buf[i] = b'0';
    } else {
        while n > 0 {
            i -= 1;
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
        }
    }
    // The bytes are ASCII digits by construction.
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}

/// Get a wrapper object out of the registry's `wrappers` object by
/// numeric id (Round 3, record 88). The wrappers collection is a
/// plain object, not a `Map`: `Map.prototype.get` through a JS call
/// (what `map_get` does — a property get for `get` plus argument
/// conversion plus a call frame) measured ~7 µs/call of extra
/// crossing cost on the cached `wrap_node` path in dev, while a
/// single C-level property get is a fraction of that (the JS-side
/// calibration in `host_boundary_benchmark_reports_timing` shows
/// `Map.get` and a property read cost the same *in* JS — the gap is
/// the Rust-side call machinery). A missing id reads `undefined`.
pub fn wrapper_get<'js>(
    _ctx: &Ctx<'js>,
    wrappers: &Object<'js>,
    id: u64,
) -> rquickjs::Result<Value<'js>> {
    let mut buf = [0u8; 20];
    wrappers.get(wrapper_key(id, &mut buf))
}

/// Store a wrapper object in the registry's `wrappers` object.
pub fn wrapper_set<'js>(
    _ctx: &Ctx<'js>,
    wrappers: &Object<'js>,
    id: u64,
    value: Value<'js>,
) -> rquickjs::Result<()> {
    let mut buf = [0u8; 20];
    wrappers.set(wrapper_key(id, &mut buf), value)
}

/// Delete a wrapper from the registry's `wrappers` object.
/// Deleting a missing id is a no-op; errors are swallowed like
/// `map_delete`.
pub fn wrapper_delete(_ctx: &Ctx<'_>, wrappers: &Object<'_>, id: u64) {
    let mut buf = [0u8; 20];
    let _ = wrappers.remove(wrapper_key(id, &mut buf));
}

/// The `DomKey` id stored on a wrapper object (under the domkey
/// symbol), or `None` if the object is not a wrapper.
pub fn wrapper_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Option<u64> {
    let sym = Symbol::new_global(ctx.clone(), DOMKEY_SYMBOL).ok()?;
    let atom: Atom = sym.as_atom();
    let value: Value = obj.get(atom).ok()?;
    value.as_number().map(|n| n as u64)
}

/// The `DomKey` for a `this` value, validating the wrapper shape.
/// `Err` is a `TypeError` for a wrong `this`.
pub fn dom_key_of_this<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
) -> rquickjs::Result<DomKey> {
    let id = wrapper_id_of(ctx, this)
        .ok_or_else(|| throw_type_error(ctx, "called on a non-Node object"))?;
    state
        .borrow()
        .wrapper_keys
        .get(&id)
        .copied()
        .ok_or_else(|| throw_type_error(ctx, "called on a detached wrapper"))
}

/// Like `dom_key_of_this`, but returns `Ok(None)` for a stale
/// wrapper instead of throwing. A wrapper whose id was evicted by an
/// earlier stale access stays stale: getters use this and return
/// `null`, setters/methods keep `dom_key_of_this` and throw
/// `TypeError` for stale keys.
pub fn dom_key_of_this_opt<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
) -> rquickjs::Result<Option<DomKey>> {
    let id = wrapper_id_of(ctx, this)
        .ok_or_else(|| throw_type_error(ctx, "called on a non-Node object"))?;
    let key = match state.borrow().wrapper_keys.get(&id).copied() {
        Some(k) => k,
        // Already evicted as stale by an earlier access: still stale.
        None => return Ok(None),
    };
    let host = dom::host_of(state).map_err(|e| throw_type_error(ctx, &e))?;
    if !host.borrow().validate(key) {
        dom::evict_wrapper(ctx, state, key);
        return Ok(None);
    }
    Ok(Some(key))
}

/// Convert a Rust value to a JS `Value` (primitives, strings, and
/// wrapper types alike, via `IntoJs`). The conversion cannot fail
/// for the types used here; a failure would be a host bug.
pub fn js<'js, T>(ctx: &Ctx<'js>, value: T) -> Value<'js>
where
    T: rquickjs::IntoJs<'js>,
{
    value.into_js(ctx).expect("Rust→JS conversion")
}

/// JS `null` as a `Value`.
pub fn js_null<'js>(ctx: &Ctx<'js>) -> Value<'js> {
    js(ctx, rquickjs::Null)
}

/// Throw a JS exception of the given constructor name with `msg`.
/// Returns the `rquickjs::Error` to return from the host function.
pub fn throw_named(ctx: &Ctx<'_>, name: &str, msg: &str) -> rquickjs::Error {
    // Rust `{:?}` on a String yields a double-quoted literal whose
    // escapes (`\"`, `\\`, `\n`, `\u{...}`) are all valid JS string
    // escapes, so the message survives the round-trip verbatim for
    // the ASCII messages used here.
    let value: Value = match ctx.eval::<Value, _>(format!("new {name}({msg:?})")) {
        Ok(v) => v,
        Err(e) => return e,
    };
    ctx.throw(value)
}

/// `throw_named` for `TypeError`.
pub fn throw_type_error(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    throw_named(ctx, "TypeError", msg)
}

/// `throw_named` for a DOMException name (`HierarchyRequestError`,
/// `NotFoundError`, `InvalidStateError`, `SyntaxError`, …).
/// Record 130: a real `DOMException` (installed by
/// `install_events` as a JS shim, since QuickJS ships none) —
/// `e.name`, `e.code`, and `e.constructor === DOMException`
/// all read correctly in page JS, which is what WPT's
/// `assert_throws_dom` checks. (Before record 130 this was a
/// plain `Error` with `name` set, which failed the `code` and
/// `constructor` checks.)
pub fn throw_dom(ctx: &Ctx<'_>, name: &str, msg: &str) -> rquickjs::Error {
    // Record 130: throw a real `DOMException` (installed by
    // `install_events`) — WPT's `assert_throws_dom` checks
    // `e.code` (the legacy code table), `e.name`, and
    // `e.constructor === DOMException`. A realm without the
    // global (none today) falls back to the old plain-`Error`
    // shape instead of failing the throw itself.
    let value: Value = match ctx.eval::<Value, _>(format!(
        "(() => {{ return new DOMException({msg:?}, {name:?}); }})()"
    )) {
        Ok(v) => v,
        Err(_) => match ctx.eval::<Value, _>(format!(
            "(() => {{ const e = new Error({msg:?}); e.name = {name:?}; return e; }})()"
        )) {
            Ok(v) => v,
            Err(e) => return e,
        },
    };
    ctx.throw(value)
}

/// Map a [`crate::host::DomHostError`] to the DOMException it raises.
pub fn throw_host_error(ctx: &Ctx<'_>, err: crate::host::DomHostError) -> rquickjs::Error {
    use crate::host::DomHostError;
    match err {
        DomHostError::StaleKey => throw_type_error(ctx, "the node is no longer in the document"),
        DomHostError::Hierarchy => throw_dom(
            ctx,
            "HierarchyRequestError",
            "the node cannot be inserted at the specified point in the hierarchy",
        ),
        DomHostError::NotFound => throw_dom(ctx, "NotFoundError", "the node was not found"),
        DomHostError::InvalidState => throw_dom(
            ctx,
            "InvalidStateError",
            "the document is in an invalid state",
        ),
        DomHostError::NotSupported => {
            throw_dom(ctx, "NotSupportedError", "the operation is not supported")
        }
    }
}

/// Coerce a JS value to a Rust `String` per WebIDL `DOMString`
/// (via the `String()` constructor, so numbers/booleans convert
/// instead of throwing).
pub fn to_dom_string<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> rquickjs::Result<String> {
    if let Some(s) = value.as_string() {
        return Ok(s.to_string().unwrap_or_default());
    }
    let string_ctor: Function = ctx.globals().get("String")?;
    let coerced: Value = string_ctor.call((value.clone(),))?;
    Ok(coerced
        .as_string()
        .and_then(|s| s.to_string().ok())
        .unwrap_or_default())
}

/// Format a `console` argument for the host log (like `String(arg)`).
pub fn format_console_arg<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    to_dom_string(ctx, value).unwrap_or_else(|_| format!("{value:?}"))
}

/// Format a thrown/rejected value for error reporting (record
/// 177): like [`format_console_arg`], but an `Error` keeps its
/// stack. Module rejections used to report a bare
/// `TypeError: not a function` with no frame — github.com
/// threw five of those and there was no way to tell which API
/// was missing. QuickJS stacks are frames only, so the error
/// text is prepended.
pub fn format_error_value<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    let text = format_console_arg(ctx, value);
    if let Some(obj) = value.as_object()
        && let Ok(stack) = obj.get::<_, String>("stack")
        && stack.contains('\n')
    {
        return format!("{text}\n{stack}");
    }
    text
}

/// Install all wave-2a bindings into a fresh realm. Called from
/// `TabJs::install_globals` (after the wave-1 loop globals) and on
/// every navigation, with a fresh [`BindingState`].
///
/// Installs, in order: the registry + prototypes, `window`/`self`,
/// `document`, `console`, `fetch`/`Response`/`Headers`,
/// `localStorage`/`sessionStorage` (Stage 9 Rec 4),
/// `navigator.permissions` + `navigator.storage` + the
/// deferred-device stubs (Stage 9 Rec 11), `Event`/`CustomEvent`,
/// and the `window.onerror` property.
#[allow(clippy::too_many_arguments)]
pub fn install_bindings(
    realm: &mut TabRealm,
    state: &Rc<RefCell<LoopState>>,
    bindings: &Rc<RefCell<BindingState>>,
    fetch_tx: std::sync::mpsc::Sender<fetch::FetchCompletion>,
    stream_tx: std::sync::mpsc::Sender<fetch::FetchStreamEvent>,
    ws_tx: std::sync::mpsc::Sender<websocket::WsEvent>,
    worker_tx: std::sync::mpsc::Sender<worker::WorkerEvent>,
    sw_tx: std::sync::mpsc::Sender<service_worker::SwClientEvent>,
) -> Result<(), JsError> {
    let bindings = Rc::clone(bindings);
    let state = Rc::clone(state);
    realm
        .with_ctx(|ctx| {
            install_bindings_in(
                ctx, &state, &bindings, fetch_tx, stream_tx, ws_tx, worker_tx, sw_tx,
            )
        })
        .map_err(JsError::Internal)
}

#[allow(clippy::too_many_arguments)]
fn install_bindings_in<'js>(
    ctx: Ctx<'js>,
    state: &Rc<RefCell<LoopState>>,
    bindings: &Rc<RefCell<BindingState>>,
    fetch_tx: std::sync::mpsc::Sender<fetch::FetchCompletion>,
    stream_tx: std::sync::mpsc::Sender<fetch::FetchStreamEvent>,
    ws_tx: std::sync::mpsc::Sender<websocket::WsEvent>,
    worker_tx: std::sync::mpsc::Sender<worker::WorkerEvent>,
    sw_tx: std::sync::mpsc::Sender<service_worker::SwClientEvent>,
) -> Result<(), String> {
    // The registry first: everything else stores into it.
    let _ = registry(&ctx).map_err(|e| format!("install registry: {e}"))?;
    events::install_events(&ctx, bindings).map_err(|e| format!("install events: {e}"))?;
    blob::install_blob(&ctx, bindings).map_err(|e| format!("install Blob: {e}"))?;
    mse::install_mse(&ctx, bindings).map_err(|e| format!("install MediaSource: {e}"))?;
    dom::install_prototypes(&ctx, bindings).map_err(|e| format!("install prototypes: {e}"))?;
    dom::install_dom_constructors(&ctx, bindings)
        .map_err(|e| format!("install DOM constructors: {e}"))?;
    dom::install_window(&ctx, bindings).map_err(|e| format!("install window: {e}"))?;
    custom_elements::install_custom_elements(&ctx, bindings)
        .map_err(|e| format!("install customElements: {e}"))?;
    fonts::install_fonts(&ctx, bindings).map_err(|e| format!("install document.fonts: {e}"))?;
    dom::install_console(&ctx, bindings).map_err(|e| format!("install console: {e}"))?;
    dom::install_url(&ctx, bindings).map_err(|e| format!("install URL: {e}"))?;
    dom::install_clone_helpers(&ctx, bindings)
        .map_err(|e| format!("install structuredClone: {e}"))?;
    dom::install_dataset_helpers(&ctx, bindings)
        .map_err(|e| format!("install dataset helpers: {e}"))?;
    dom::install_style_helpers(&ctx, bindings)
        .map_err(|e| format!("install style helpers: {e}"))?;
    dom::install_collection_helpers(&ctx, bindings)
        .map_err(|e| format!("install collection helpers: {e}"))?;
    fetch::install_fetch(&ctx, state, bindings, fetch_tx, stream_tx.clone())
        .map_err(|e| format!("install fetch: {e}"))?;
    streams::install_streams(&ctx, bindings).map_err(|e| format!("install streams: {e}"))?;
    history::install_history(&ctx, bindings).map_err(|e| format!("install history: {e}"))?;
    websocket::install_websocket(&ctx, bindings, ws_tx)
        .map_err(|e| format!("install websocket: {e}"))?;
    eventsource::install_event_source(&ctx, bindings, stream_tx.clone())
        .map_err(|e| format!("install eventsource: {e}"))?;
    xhr::install_xhr(&ctx, state, bindings, stream_tx).map_err(|e| format!("install xhr: {e}"))?;
    forms::install_form_data(&ctx, bindings).map_err(|e| format!("install FormData: {e}"))?;
    storage::install_storage(&ctx, bindings).map_err(|e| format!("install storage: {e}"))?;
    permissions::install_permissions(&ctx, bindings)
        .map_err(|e| format!("install permissions: {e}"))?;
    observers::install_observers(&ctx, bindings).map_err(|e| format!("install observers: {e}"))?;
    performance::install_performance(&ctx)
        .map_err(|e| format!("install performance timeline: {e}"))?;
    worker::install_worker(&ctx, bindings, worker_tx)
        .map_err(|e| format!("install Worker: {e}"))?;
    service_worker::install_service_worker(&ctx, bindings, sw_tx)
        .map_err(|e| format!("install serviceWorker: {e}"))?;
    indexed_db::install_indexed_db(&ctx, bindings, indexed_db::IdbOrigin::Document)
        .map_err(|e| format!("install indexedDB: {e}"))?;
    // Round R16: OPFS host object (registry.opfsHost),
    // same origin authority as IndexedDB.
    opfs::install_opfs_host(&ctx, bindings, indexed_db::IdbOrigin::Document)
        .map_err(|e| format!("install OPFS host: {e}"))?;
    webgl::install_webgl(&ctx, bindings).map_err(|e| format!("install WebGL: {e}"))?;
    // Round R19: WebCodecs host (registry.webCodecsHost,
    // openh264 avc1 encode/decode in pluto-media).
    webcodecs::install_webcodecs_host(&ctx).map_err(|e| format!("install WebCodecs host: {e}"))?;
    // Stage 5b: clipboard / realtime-audio sink / image
    // decode host (registry.hostCompletion).
    host_completion::install_host_completion(&ctx, bindings)
        .map_err(|e| format!("install host completion: {e}"))?;
    text_encoding::install_text_encoding(&ctx)
        .map_err(|e| format!("install TextEncoder/TextDecoder: {e}"))?;
    broadcast::install_broadcast(&ctx, bindings)
        .map_err(|e| format!("install BroadcastChannel bridge: {e}"))?;
    api178::install_api178(&ctx, "page")
        .map_err(|e| format!("install record-178 API surface: {e}"))?;
    Ok(())
}

/// Install `Symbol.iterator` on `proto` as a function returning a
/// plain `{ next() }` iterator over `this.entries()`.
///
/// The `entries` method itself returns an Array, which is iterable
/// but not an iterator: `for..of` calls `.next()` on the value the
/// `@@iterator` method returns, so wiring `@@iterator` straight to
/// `entries` throws `TypeError: not a function` on the first step.
/// This wrapper closes over the entries array and hands out one
/// `{ value, done }` pair per step.
pub fn install_entries_iterator<'js>(ctx: &Ctx<'js>, proto: &Object<'js>) -> rquickjs::Result<()> {
    // Pure-JS install (no Rust closure capturing a JS value):
    // a Rust `Function::new` closure holding a `Function<'js>` is a
    // GC-invisible root — the captured object survives to
    // `JS_FreeRuntime` and aborts the process. The JS closure below
    // captures only the entries array, which the GC can trace.
    let install: Function = ctx.eval(
        "(proto) => { proto[Symbol.iterator] = function() { const entries = this.entries(); let i = 0; return { next() { return i < entries.length ? { value: entries[i++], done: false } : { value: undefined, done: true }; } }; }; }",
    )?;
    let _: Value = install.call((proto.clone(),))?;
    Ok(())
}

/// Build an `Error` value with `name` / `message` without throwing
/// it (for promise rejections such as `AbortError`, where the error
/// is a value, not a throw).
pub fn make_dom_error<'js>(ctx: &Ctx<'js>, name: &str, msg: &str) -> rquickjs::Result<Value<'js>> {
    ctx.eval(format!(
        "(() => {{ const e = new Error({msg:?}); e.name = {name:?}; return e; }})()"
    ))
}

/// Call `window.onerror` (if the page set one) with
/// `(message, source, lineno, colno, error)`.
/// Returns `true` when the handler returned `true` (suppress the
/// default report). Called from `TabJs::record_or_propagate`.
/// A throwing `onerror` is reported, never fatal.
///
/// Stage 12 Rec 9: `source` / `lineno` / `colno` come from the
/// throwing script's stack (parsed by the loop out of the
/// `JsError` string — the realm stringifies the caught exception
/// with its stack attached); they are `None` (→ `undefined`) when
/// the error carries no location (interrupted / OOM / module
/// rejection). The `error` argument is still `undefined`: the
/// error object itself does not survive the realm boundary (the
/// realm keeps only its string form), so there is no value to
/// pass — a later wave that keeps the caught value in the realm
/// can fill it in.
pub fn call_onerror(
    realm: &mut TabRealm,
    bindings: &Rc<RefCell<BindingState>>,
    message: &str,
    source: Option<&str>,
    lineno: Option<u32>,
    colno: Option<u32>,
) -> bool {
    let message = message.to_string();
    let source = source.map(|s| s.to_string());
    let bindings = Rc::clone(bindings);
    realm.with_ctx(|ctx| {
        let globals = ctx.globals();
        let handler: Value = match globals.get("onerror") {
            Ok(v) => v,
            Err(_) => return false,
        };
        if !handler.is_function() {
            return false;
        }
        let func = match rquickjs::Function::from_js(&ctx, handler) {
            Ok(f) => f,
            Err(_) => return false,
        };
        // onerror(message, source, lineno, colno, error).
        let source_value: Value = match &source {
            Some(s) => js(&ctx, s.clone()),
            None => js(&ctx, rquickjs::Undefined),
        };
        let lineno_value: Value = match lineno {
            Some(n) => js(&ctx, n as f64),
            None => js(&ctx, rquickjs::Undefined),
        };
        let colno_value: Value = match colno {
            Some(n) => js(&ctx, n as f64),
            None => js(&ctx, rquickjs::Undefined),
        };
        let result: rquickjs::Result<Value> = func.call((
            This(globals),
            message,
            source_value,
            lineno_value,
            colno_value,
            rquickjs::Undefined,
        ));
        match result {
            Ok(v) => v.as_bool().unwrap_or(false),
            Err(e) => {
                bindings
                    .borrow_mut()
                    .errors
                    .push(format!("window.onerror threw: {e}"));
                false
            }
        }
    })
}

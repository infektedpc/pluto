//! Wave 2b integration (Stage 7, Recommendations 7–10): the real
//! [`DomHost`] for the per-tab worker, the `fetch()` backend over
//! `pluto-net`, and the [`LoadHooks`] / [`ScriptExecutor`] pair that drives
//! the parser seams from `pluto-html`.
//!
//! This module lives in `pluto-browser` (never in `pluto-js`):
//! `pluto-js` must not depend on `pluto-layout`, and the host is the
//! piece that knows about the layout actor, the parser, and the
//! network — so it lives on the browser side of the boundary and
//! talks to layout only through the actor channel
//! ([`crate::renderer::LayoutJob`]).
//!
//! # Threading
//!
//! Everything here runs on the tab's worker thread (the persistent
//! tab thread in `renderer.rs`), which owns the `Dom`, the `Parser`
//! (while parsing), and the [`TabJs`]. The layout actor owns the
//! `LayoutTree` on its own thread; the only synchronous cross-thread
//! call is a geometry read, which blocks on a one-shot reply from
//! the actor (see [`BrowserDomHost::geometry`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use pluto_css::{CalcCtx, Easing, Selector, SimpleSelector, Stylesheet, Transition, parse_value};
use pluto_html::observers::{MutationObserverOptions, ObserverMutationRecord};
use pluto_html::{
    Dom, NodeId, NodeKind, Parser, QueuedScript, ScriptPaused, SeedKey, parse_fragment, resolve_url,
};
use pluto_ipc::{Destination, Origin, Priority, RequestMode, ResourceEvent, ResourceRequest};
use pluto_js::bindings::fetch::FetchStreamEvent;
use pluto_js::bindings::websocket::{WebSocketBackend, WsConnectRequest, WsEvent};
use pluto_js::host::{
    AnimateSpec, AnimationInfo, CanvasCall, CanvasGradientKindSpec, CanvasImageData, CanvasOutcome,
    CanvasPaintSpec, QueryCache, ShadowInit, WaapiOp, WebGlArg, WebGlRet, WindowOpenRequest,
    build_html_document,
};
use pluto_js::{
    BoxMetrics, DomHost, DomHostError, DomKey, FetchBackend, FetchCompletion, FetchError,
    FetchRequest, FetchResponse, Geometry, JsError, RealmConfig, ResponseType, TabEngine,
    TabEngineKind,
};
use pluto_layout::animation::{
    AnimTiming, AnimatedValue, AnimationDirection, AnimationEngine, FillMode, IterationCount,
};
use pluto_layout::{ElementState, RelayoutOutcome, selector_matches};
use pluto_paint::perf;
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use tokio_util::sync::CancellationToken;

use crate::page::{Document, ScriptHooks, script_text};
use crate::renderer::LayoutJob;
/// `ShadowInit` (host seam) -> `pluto_html` options.
fn shadow_options_of(init: &ShadowInit) -> pluto_html::ShadowRootOptions {
    pluto_html::ShadowRootOptions {
        mode: if init.mode == "closed" {
            pluto_html::ShadowMode::Closed
        } else {
            pluto_html::ShadowMode::Open
        },
        delegates_focus: init.delegates_focus,
        clonable: init.clonable,
        serializable: init.serializable,
        slot_assignment: if init.slot_assignment == "manual" {
            pluto_html::SlotAssignmentMode::Manual
        } else {
            pluto_html::SlotAssignmentMode::Named
        },
    }
}

/// `pluto_html` options -> `ShadowInit` (host seam).
fn shadow_init_of(options: pluto_html::ShadowRootOptions) -> ShadowInit {
    ShadowInit {
        mode: options.mode.as_str().to_string(),
        delegates_focus: options.delegates_focus,
        clonable: options.clonable,
        serializable: options.serializable,
        slot_assignment: options.slot_assignment.as_str().to_string(),
    }
}


// TODO(M5): workers (dedicated/shared/service) — each needs its own
// agent/loop/realm; the per-tab `TabJs` here is the window agent only.
// TODO(M5): Shadow DOM — no shadow-root host methods exist yet; the
// `DomHost` surface would gain `attach_shadow` / `shadow_root` here.
// (IntersectionObserver landed as Stage 8 Rec 10 — see
// `crate::renderer::run_intersection_observer_step` and
// `pluto-js::observers::IntersectionObserverRegistry`.)
// TODO(M5): import maps — module `import` specifiers resolve as
// relative/absolute URLs only in M4; an import-map layer would land
// in the module loader the runner uses.
// TODO(M5): storage APIs (`localStorage` / `IndexedDB` / cookies) —
// no storage host methods exist; they belong to a later stage, not
// to this host.

/// How long a forced geometry flush waits for the layout actor
/// before giving up (a dead actor must not hang the JS thread).
const GEOMETRY_TIMEOUT: Duration = Duration::from_secs(5);

/// One media candidate fetch requested by JS (Stage 16, M8
/// Phase 2, Rec 4): the element `key` whose session is waiting,
/// the resolved candidate `url` against `base_url`, and the
/// `<source type>` hint ("" for the element's own `src`).
#[derive(Debug, Clone)]
pub struct MediaRequest {
    pub key: DomKey,
    pub url: String,
    pub base_url: String,
    pub mime_hint: String,
}

/// One `<track>` file fetch requested by JS (Stage 16, M8
/// Phase 2, Rec 4): the element `key` and the document-order
/// `track_idx` the bytes parse into.
#[derive(Debug, Clone)]
pub struct TrackRequest {
    pub key: DomKey,
    pub track_idx: usize,
    pub url: String,
    pub base_url: String,
}

/// One dynamically inserted `<script>` awaiting fetch/execution
/// (CSP strict-dynamic record): the element, and whether the
/// script that inserted it was `'strict-dynamic'`-trusted
/// (nonce/hash-matched, or itself trusted) at insertion time —
/// trust propagates to the child. The tab thread drains these
/// (`take_pending_dynamic_scripts`) and routes them through the
/// same script fetch/execute path as late async scripts.
/// Before this record dynamically inserted scripts were inert:
/// never fetched, never executed, so a nonce'd boot script's
/// dynamically inserted chunks could not run even once the
/// nonce reached the fetch gate.
#[derive(Debug, Clone)]
pub struct DynamicScriptRequest {
    pub node: DomKey,
    pub trusted: bool,
}

/// The production [`DomHost`]: a [`Dom`] shared with the parser
/// (during a parse) or owned by the tab thread (after it), plus the
/// handles the host needs to reach the layout actor, the parser's
/// `document.write` state machine, and the document's stylesheet /
/// base URL for forced-flush rebuilds.
///
/// The `Dom` mutators already set the Double Dirty Bit flags
/// (`pluto-html` `note_mutation`), except while the parser's
/// `suppress_records` privilege is on — so every mutating method
/// here also calls [`Dom::mark_dirty`] explicitly. A mutation made
/// by a parser-blocking script mid-parse therefore still reaches
/// the layout pass.
pub struct BrowserDomHost {
    /// Live document. During a parse this is the parser's shared
    /// `Dom` (`Parser::shared_dom`); after the parse it stays the
    /// tab thread's live `Dom` (the finished `Document`'s arena is
    /// a clone of it at finish time, and the tab thread re-syncs
    /// from here on every re-layout).
    dom: Arc<Mutex<Dom>>,
    /// Round 2 (record 87): memoised `querySelector(All)` results,
    /// validated against the `Dom`'s revision. The host owns the
    /// cache (not the `Dom`, which must stay `Send + Sync` and
    /// `Clone`) — and it is cleared whenever the live `Dom` is
    /// swapped (see `set_dom`): a fresh arena reuses slot indices
    /// from generation 0, so old keys could validate against new
    /// nodes.
    query_cache: Mutex<QueryCache>,
    /// The active parser, while one exists. `document.write` /
    /// `open` / `close` drive its `DocumentWriter` through this
    /// handle; `None` after the parse (the post-parse implicit-`open`
    /// path applies instead).
    parser: Option<Rc<RefCell<Parser>>>,
    /// Layout actor channel (owned by the tab thread).
    layout_tx: mpsc::Sender<LayoutJob>,
    /// Current layout viewport (CSS px), for forced-flush rebuilds.
    viewport: (f32, f32),
    /// Dynamic pseudo-class state, for forced-flush rebuilds.
    element_state: ElementState,
    /// The finished document as a template (record 175):
    /// `current_document` re-syncs it from the live `Dom` and
    /// refreshes its style sources, so a `<style>` JS inserted
    /// or edited after the parse reaches the merged sheet.
    /// `None` during a parse (the refresh then merges inline
    /// sources only) and dropped at navigation start.
    document_template: Option<Document>,
    /// Document base URL (final URL after redirects).
    base_url: String,
    /// Forced synchronous layout flushes so far (debug counter —
    /// layout thrash is measurable through this).
    forced_flushes: u64,
    /// `window.onerror` / host error reports, shared with the tab
    /// thread (which logs them to the shell).
    errors: Rc<std::sync::Mutex<Vec<String>>>,
    /// Font loading state for `document.fonts` (record 176),
    /// published by the tab thread (it owns the `@font-face`
    /// fetch pipeline): `(settled, [(family, status)])`. See
    /// `DomHost::fonts_state`.
    pub fonts_state: (bool, Vec<(String, String)>),
    /// Dom revision at the last forced geometry flush (record
    /// 176): a clean geometry/hit-test read that comes back
    /// empty may mean the actor's retained tree predates the
    /// parse (parser insertions mark nothing dirty, so the
    /// dirty check alone never flushes) — flush once per
    /// revision and retry, instead of answering the zero rect
    /// / null hit for a laid-out page.
    geometry_flush_revision: Option<u64>,
    /// Last `(target, revision)` a computed-style read
    /// flushed for solely because the target was uncached
    /// (record 176): one attempt per target per revision —
    /// a fresh interpolation target whose style never lands
    /// in the cache must not re-flush on every read.
    target_flush_attempt: Option<(DomKey, u64)>,
    /// Set when a mutation marks the document dirty; the tab
    /// thread's frame tick reads and clears it, then asks the loop
    /// for a rendering opportunity.
    render_requested: Rc<Cell<bool>>,
    /// A post-parse `document.write` already took the implicit-`open`
    /// path once: later writes append to `<body>` instead of
    /// clearing the document again (M4 approximation of the
    /// script-created parser stream — see `document_write`).
    implicit_open_done: bool,
    /// Navigation requested by JS (`location.assign` / `replace` /
    /// `reload`, `location.href = ...`): the tab thread drains it
    /// after each JS run and performs the navigation. Last
    /// request wins — a script that assigns twice in one turn
    /// navigates to the last URL only.
    pending_navigation: Option<(String, bool)>,
    /// History API requests queued by JS (`history.pushState` /
    /// `replaceState` / `back` / `forward` / `go` — Stage 16 Phase
    /// 3, Rec 8): the tab thread drains these and forwards them to
    /// the shell as `HistoryPush` / `HistoryReplace` / `HistoryGo`
    /// (the shell owns the session history). Push / replace carry
    /// `(url, state_json)`; traversals carry the delta.
    pending_history_push: Vec<(String, Option<String>)>,
    pending_history_replace: Vec<(String, Option<String>)>,
    pending_history_traversal: Vec<i32>,
    /// Image loads requested by JS (`Image().src` / an `<img>`
    /// `src` set from JS): the tab thread drains these and routes
    /// them through the Stage 11 store, which reports back via
    /// `TabJs::notify_image_loaded` / `notify_image_failed`.
    pending_images: Vec<crate::images::ImageRequest>,
    /// Media candidate fetches requested by JS (Stage 16, M8
    /// Phase 2, Rec 4): the tab thread drains these and routes
    /// them through the broker, which reports back via
    /// `TabJs::deliver_media` / `notify_media_failed`.
    pending_media: Vec<MediaRequest>,
    /// `<track>` file fetches requested by JS (Stage 16, M8
    /// Phase 2, Rec 4): drained the same way, reported back via
    /// `TabJs::deliver_track` / `notify_track_failed`.
    pending_tracks: Vec<TrackRequest>,
    /// `setCustomValidity` messages by node (Stage 13 Rec 8).
    custom_validity: std::collections::HashMap<DomKey, String>,
    /// Form submissions queued by JS (`form.submit()` /
    /// `requestSubmit()`): the tab thread drains these and
    /// navigates through the loader (Stage 13 Rec 6/7).
    pending_form_submits: Vec<(DomKey, Option<DomKey>)>,
    /// CSP violations the tab thread recorded itself (record 124,
    /// M10 Rec 2): a blocked inline script, a refused `data:`
    /// script. The tab thread drains these once per tick and
    /// records them into its loader (in-process) or forwards them
    /// to the shell (broker mode), so they flow through the same
    /// drain as fetch-gate violations (console line, violation
    /// event, report send).
    pending_csp_violations: Vec<pluto_net::csp::Violation>,
    /// Focus change queued by JS (`el.focus()` / `el.blur()`):
    /// `None` = no pending change, `Some(Some(k))` = focus `k`,
    /// `Some(None)` = blur (Stage 13 Rec 3). The tab thread
    /// drains it after each JS run and moves `state.focused`.
    pending_focus: Option<Option<DomKey>>,
    /// Focused node mirror (kept in sync with the tab thread's
    /// `state.focused` via `set_focused`): `activeElement`
    /// reads this.
    focused: Option<DomKey>,
    /// Shared cookie jar for `document.cookie` (Stage 13 Rec
    /// 10c). `None` until the tab thread attaches the loader's
    /// jar with `set_cookie_jar`.
    cookie_jar: Option<Arc<std::sync::Mutex<pluto_net::CookieJar>>>,
    /// Computed-style cache for JS (M6 Phase 3, Rec 11): the tab
    /// thread merges the actor's `changed_styles` (underlying
    /// values) and the engine's in-flight samples here, so
    /// `getComputedStyle` reads current values without a layout
    /// round trip. Cleared on navigation.
    computed_styles: std::collections::HashMap<DomKey, Vec<(String, String)>>,
    /// WAAPI animation ids that finished on an element (M6 Phase
    /// 3, Rec 11): the tab thread records engine finishes here so
    /// `getAnimations` can report their `playState`. Cleared on
    /// navigation.
    waapi_finished: std::collections::HashSet<(DomKey, u64)>,
    /// The CSS transition / keyframe / WAAPI engine (record
    /// 175: moved here from the tab state so a
    /// `getComputedStyle` read can flush pending style
    /// changes, start the transitions/animations they imply,
    /// and sample the engine synchronously — the tab tick
    /// still samples it every frame through
    /// [`BrowserDomHost::advance_animations_tick`]).
    animation_engine: AnimationEngine,
    /// Currently sampled animated values per element, keyed by
    /// property: the transition `from` source, and the values
    /// the actor applies as overrides on the next layout.
    current_animated:
        std::collections::HashMap<DomKey, std::collections::HashMap<String, AnimatedValue>>,
    /// `transitionend` / `animationend` events sampled outside
    /// the tick (a `getComputedStyle` flush): the tab thread
    /// drains and dispatches them each tick.
    pending_animation_events: Vec<(DomKey, &'static str)>,
    /// The last transition started per (element, property)
    /// (record 175): the style flush and the frame tick both
    /// report the same style change (the flush does not clear
    /// the dirty bits), so an identical start while the
    /// transition is still running is a duplicate, not a
    /// restart.
    last_transition_start:
        std::collections::HashMap<(DomKey, String), (Transition, AnimatedValue, AnimatedValue)>,
    /// The last CSS animation started per (element, name),
    /// same dedupe as `last_transition_start`.
    last_css_animation_start: std::collections::HashMap<(DomKey, String), pluto_css::Animation>,
    /// The `Dom` revision the last style flush consumed
    /// (record 175): a read at the same revision only
    /// re-samples the engine, it does not re-flush layout.
    last_flush_revision: Option<u64>,
    /// A style flush consumed dirty bits without laying out
    /// (record 175): the tick's next relayout must rebuild in
    /// full, since the incremental dirty set no longer names
    /// what changed.
    layout_pending_after_flush: bool,
    /// The actor holds a sheet from an earlier flush of this
    /// document (record 175 sheet-on-change sending).
    flush_sheet_sent: bool,
    /// `window.open` requests queued by JS (record 107): the tab
    /// thread drains these and forwards them to the shell as
    /// `RendererToBrowser::WindowOpen`.
    pending_window_opens: Vec<pluto_js::host::WindowOpenRequest>,
    /// Close requests queued by JS (`window.close()` /
    /// `WindowProxy.close()`, record 107): `None` = this tab,
    /// `Some(id)` = that tab. Drained per tick.
    pending_window_closes: Vec<Option<u64>>,
    /// `window.name` set from JS since the last drain (record
    /// 107): forwarded to the shell as
    /// `RendererToBrowser::WindowName`.
    pending_window_name: Option<String>,
    /// Cross-tab `postMessage` requests queued by JS (record
    /// 107): `(target_tab_id, data_json, target_origin,
    /// source_origin)`. Drained per tick.
    pending_cross_tab: Vec<(u64, String, String, String)>,
    /// Stage 4 frame queues: `contentWindow.postMessage`
    /// asks `(iframe key, data_json, target_origin,
    /// source_origin)`, `window.parent/top.postMessage`
    /// asks, and `contentWindow.location` navigations.
    /// The tab thread drains all three per tick.
    pending_frame_messages: Vec<(DomKey, String, String, String)>,
    pending_parent_messages: Vec<(String, String, String, bool)>,
    pending_frame_navigations: Vec<(DomKey, String)>,
    pending_top_navigations: Vec<String>,
    /// Live frame state by iframe element, refreshed by
    /// the tab thread's frame manager.
    frame_windows:
        std::collections::HashMap<DomKey, pluto_js::host::FrameWindowInfo>,
    /// This context's frame-tree place when it is itself
    /// a frame (Stage 4).
    frame_tree: Option<pluto_js::host::FrameTreeInfo>,
    document_origin_override: Option<String>,
    resolution_base_url: Option<String>,
    frame_sandboxed: bool,
    frame_sandbox_tokens: Vec<String>,
    /// Next worker-local open id for `request_window_open`
    /// (record 107).
    next_open_id: u64,
    /// Resolved open ids → real tab ids (record 107): the
    /// shell's `WindowOpened` answer lands here.
    open_resolutions: std::collections::HashMap<u64, u64>,
    /// `close()` calls on not-yet-resolved opens (record 107):
    /// flushed into `pending_window_closes` on
    /// `resolve_window_open`.
    open_close_pending: std::collections::HashSet<u64>,
    /// `postMessage()` calls on not-yet-resolved opens (record
    /// 107): flushed into `pending_cross_tab` on
    /// `resolve_window_open`.
    open_message_pending: Vec<(u64, String, String, String)>,
    /// Tab ids known-closed (record 107): the shell's
    /// `TabClosed` broadcast lands here, so a `WindowProxy`
    /// held by this tab reads `closed === true`.
    closed_tabs: std::collections::HashSet<u64>,
    /// This tab's opener tab id (record 107): set from
    /// `BrowserToRenderer::SetOpener` at tab creation.
    opener_tab_id: Option<u64>,
    /// Whether the opener is severed (record 107): `noopener` /
    /// `noreferrer` on the open — `opener_tab_id` then reads
    /// `None` even when an id was supplied.
    opener_noopener: bool,
    /// This browsing context's name (`window.name`, record 107).
    window_name: String,
    /// This tab's shell-assigned id (record 107): the `_self`
    /// `window.open` proxy addresses this tab through it.
    tab_id: u64,
    /// Next WAAPI animation id (host-allocated, monotonic across
    /// navigations — a stale id can never address a new animation).
    next_waapi_id: u64,
    /// WAAPI animations the tab thread has started, by (element,
    /// id) — the spec is kept so `getAnimations` can report them.
    waapi_known: std::collections::HashMap<(DomKey, u64), AnimateSpec>,
    /// CSS animations currently running per element, by name —
    /// the tab thread refreshes this from the engine (starts on
    /// `process_animation_outcome`, ends on `animationend`).
    css_animations: std::collections::HashMap<DomKey, Vec<String>>,
    /// The current document's CSP policies (Stage 15, M7 Phase 1,
    /// Rec 11): the load task replaces this from the document
    /// response's `content-security-policy` headers before the
    /// parse starts, so the tab thread's script gate and the
    /// style gate read the CURRENT document's policies in both
    /// fetch modes — the worker-side loader only holds them in
    /// Direct mode (in Broker mode the browser process owns the
    /// fetch). Empty until a navigation stores one (allow-all).
    csp: std::sync::Arc<std::sync::Mutex<pluto_net::csp::PolicySet>>,
    /// 2D canvas backing stores by element (Stage 15, M7 Phase
    /// 3, Rec 8/9): the real `pluto-paint` rasteriser, host-owned;
    /// the tab thread drains dirty bitmaps into `ResourceReady` +
    /// `Blob` frames (the same path as the Phase 2 SVG rasteriser).
    canvases: std::collections::HashMap<DomKey, pluto_paint::canvas::Canvas2d>,
    /// WebGL contexts by element (record 170): host-owned like
    /// the 2D stores, mutually exclusive with them, and drained
    /// through the same dirty-bitmap path.
    webgl: std::collections::HashMap<DomKey, pluto_paint::webgl::WebGlContext>,
    /// Canvas gradients by host id (allocated by
    /// `CreateGradient`).
    canvas_gradients: std::collections::HashMap<u64, pluto_paint::canvas::CanvasGradient>,
    /// Next canvas gradient id.
    next_canvas_gradient_id: u64,
    /// Canvas patterns by host id (allocated by
    /// `CreatePattern`, Stage 5a2): the pattern + whether its
    /// source was origin-clean (a dirty source taints a canvas
    /// the pattern is set on).
    canvas_patterns: std::collections::HashMap<u64, (pluto_paint::canvas::CanvasPattern, bool)>,
    /// Next canvas pattern id.
    next_canvas_pattern_id: u64,
    /// Decoded pixels for `<img>` elements, by element
    /// (`(width, height, rgba, origin_clean)`): the tab thread
    /// feeds these when an image load lands (see
    /// `set_image_pixels`). A copy of the decoded bytes — bounded
    /// by the image cache's 64 MiB cap, so the host copy is at
    /// most another 64 MiB in the pathological all-images-drawn
    /// case.
    canvas_image_pixels: std::collections::HashMap<DomKey, (u32, u32, Vec<u8>, bool)>,
    /// Scroll offsets queued by JS (`scrollTop` / `scrollLeft`
    /// setters, `Element.scrollTo` — record 102): the tab thread
    /// drains these and applies them through `apply_scrolls`
    /// (clamped to each container's maximum). Last write per
    /// element wins — a script that scrolls twice in one turn
    /// applies the last offset only.
    pending_scrolls: Vec<(DomKey, f32, f32)>,
    /// Viewport scroll queued by JS (`window.scrollTo` /
    /// `scrollBy`, `scrollIntoView` reaching the viewport —
    /// record 102): drained by the tab thread, clamped to the
    /// page maximum. Last request wins.
    pending_viewport_scroll: Option<(f32, f32)>,
    /// Read-your-writes overlay for scroll offsets (record 102):
    /// a `scrollTop` getter in the same script turn as the setter
    /// reads the queued offset, not the stale retained one. Keyed
    /// entries clear when the tab thread drains them.
    scroll_overlay: std::collections::HashMap<DomKey, (f32, f32)>,
    /// Read-your-writes overlay for the viewport scroll (record
    /// 102): `documentElement.scrollTop` after a `window.scrollTo`
    /// in the same turn reads the queued value.
    viewport_scroll_overlay: Option<(f32, f32)>,
    /// Dynamically inserted scripts awaiting the tab thread's
    /// drain (CSP strict-dynamic record), in insertion order.
    pending_dynamic_scripts: Vec<DynamicScriptRequest>,
    /// `<script>` elements JS created (`createElement`): only
    /// these prepare on insertion. Parser-inserted scripts are
    /// the parser queues' business, and fragment/clone scripts
    /// are inert — neither may enter the dynamic queue when JS
    /// moves them around the tree.
    js_created_scripts: std::collections::HashSet<DomKey>,
    /// Scripts that already started (the HTML "already started"
    /// flag): executed, queued, or inert-by-construction. A
    /// started script never prepares again on re-insertion.
    started_scripts: std::collections::HashSet<DomKey>,
    /// Scripts known `'strict-dynamic'`-trusted: nonce/hash-
    /// matched at execution, or dynamically inserted by a
    /// trusted script. While one executes, scripts it inserts
    /// inherit trust.
    trusted_scripts: std::collections::HashSet<DomKey>,
    /// Stack of scripts currently executing (the executor pushes
    /// around each eval): the top is the inserter whose trust
    /// a dynamically inserted script inherits. Empty between
    /// script turns — async-callback insertions are attributed
    /// as documented in `queue_dynamic_scripts_in_subtree`.
    executing_scripts: Vec<DomKey>,
    /// Scripts that must NOT inherit strict-dynamic trust even
    /// though they queue through the dynamic path (record
    /// 180): post-parse `document.write` scripts are
    /// parser-inserted by spec, so their own nonce/hash is
    /// the only way in — the writer's trust does not transfer.
    force_untrusted_scripts: std::collections::HashSet<DomKey>,
}

/// Pending JS history requests (Stage 16 Phase 3, Rec 8):
/// `(pushes, replaces, traversals)`.
type PendingHistory = (
    Vec<(String, Option<String>)>,
    Vec<(String, Option<String>)>,
    Vec<i32>,
);

impl BrowserDomHost {
    /// Create a host over `dom` (the parser's shared `Dom` at
    /// navigation start).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dom: Arc<Mutex<Dom>>,
        layout_tx: mpsc::Sender<LayoutJob>,
        viewport: (f32, f32),
        element_state: ElementState,
        base_url: &str,
        errors: Rc<std::sync::Mutex<Vec<String>>>,
        render_requested: Rc<Cell<bool>>,
        tab_id: u64,
    ) -> Self {
        Self {
            dom,
            query_cache: Mutex::new(QueryCache::default()),
            parser: None,
            layout_tx,
            viewport,
            element_state,
            document_template: None,
            base_url: base_url.to_string(),
            forced_flushes: 0,
            errors,
            fonts_state: (true, Vec::new()),
            geometry_flush_revision: None,
            target_flush_attempt: None,
            render_requested,
            implicit_open_done: false,
            pending_navigation: None,
            pending_history_push: Vec::new(),
            pending_history_replace: Vec::new(),
            pending_history_traversal: Vec::new(),
            pending_images: Vec::new(),
            pending_media: Vec::new(),
            pending_tracks: Vec::new(),
            custom_validity: std::collections::HashMap::new(),
            pending_form_submits: Vec::new(),
            pending_csp_violations: Vec::new(),
            pending_focus: None,
            focused: None,
            cookie_jar: None,
            computed_styles: std::collections::HashMap::new(),
            waapi_finished: std::collections::HashSet::new(),
            animation_engine: AnimationEngine::new(),
            current_animated: std::collections::HashMap::new(),
            pending_animation_events: Vec::new(),
            last_transition_start: std::collections::HashMap::new(),
            last_css_animation_start: std::collections::HashMap::new(),
            last_flush_revision: None,
            layout_pending_after_flush: false,
            flush_sheet_sent: false,
            pending_window_opens: Vec::new(),
            pending_window_closes: Vec::new(),
            pending_window_name: None,
            pending_cross_tab: Vec::new(),
            pending_frame_messages: Vec::new(),
            pending_parent_messages: Vec::new(),
            pending_frame_navigations: Vec::new(),
            pending_top_navigations: Vec::new(),
            frame_windows: std::collections::HashMap::new(),
            frame_tree: None,
            document_origin_override: None,
            resolution_base_url: None,
            frame_sandboxed: false,
            frame_sandbox_tokens: Vec::new(),
            next_open_id: 1,
            open_resolutions: std::collections::HashMap::new(),
            open_close_pending: std::collections::HashSet::new(),
            open_message_pending: Vec::new(),
            closed_tabs: std::collections::HashSet::new(),
            opener_tab_id: None,
            opener_noopener: false,
            window_name: String::new(),
            tab_id,
            next_waapi_id: 1,
            waapi_known: std::collections::HashMap::new(),
            css_animations: std::collections::HashMap::new(),
            csp: std::sync::Arc::new(std::sync::Mutex::new(pluto_net::csp::PolicySet::new())),
            canvases: std::collections::HashMap::new(),
            webgl: std::collections::HashMap::new(),
            canvas_gradients: std::collections::HashMap::new(),
            next_canvas_gradient_id: 1,
            canvas_patterns: std::collections::HashMap::new(),
            next_canvas_pattern_id: 1,
            canvas_image_pixels: std::collections::HashMap::new(),
            pending_scrolls: Vec::new(),
            pending_viewport_scroll: None,
            scroll_overlay: std::collections::HashMap::new(),
            viewport_scroll_overlay: None,
            pending_dynamic_scripts: Vec::new(),
            js_created_scripts: std::collections::HashSet::new(),
            started_scripts: std::collections::HashSet::new(),
            trusted_scripts: std::collections::HashSet::new(),
            executing_scripts: Vec::new(),
            force_untrusted_scripts: std::collections::HashSet::new(),
        }
    }

    /// Attach / detach the active parser (the runner sets this at
    /// navigation start and clears it when the parse finishes).
    pub fn set_parser(&mut self, parser: Option<Rc<RefCell<Parser>>>) {
        self.parser = parser;
    }

    /// Replace the current document's CSP policies (Stage 15, M7
    /// Phase 1, Rec 11): the load task calls this from the
    /// document response's headers before the parse starts. The
    /// replacement is unconditional — a document with no CSP
    /// headers clears the previous document's policies, so a
    /// navigation off a CSP page never keeps gating under them.
    pub fn set_csp_policies(&self, policies: pluto_net::csp::PolicySet) {
        *self.csp.lock().unwrap() = policies;
    }

    /// The current document's CSP policy container (shared with
    /// the tab thread's script gate).
    pub fn csp_policies(&self) -> std::sync::Arc<std::sync::Mutex<pluto_net::csp::PolicySet>> {
        std::sync::Arc::clone(&self.csp)
    }

    /// Re-point the live `Dom` (an encoding restart swaps the
    /// parser — and its arena — for a fresh one).
    pub fn set_dom(&mut self, dom: Arc<Mutex<Dom>>) {
        self.dom = dom;
        // A new arena means new keys: drop every cached result,
        // or an old key could validate against a new node.
        self.query_cache.lock().unwrap().clear();
        self.geometry_flush_revision = None;
        // Same for the script-trust bookkeeping (CSP
        // strict-dynamic record): keys from the old arena must
        // never validate against new nodes.
        self.pending_dynamic_scripts.clear();
        self.js_created_scripts.clear();
        self.started_scripts.clear();
        self.trusted_scripts.clear();
        self.executing_scripts.clear();
        self.force_untrusted_scripts.clear();
        self.pending_frame_messages.clear(); self.pending_parent_messages.clear();
        self.pending_frame_navigations.clear(); self.pending_top_navigations.clear();
        self.frame_windows.clear();
        // Document origin/resolution base are navigation state set before parser creation; set_dom must not clear them (srcdoc/blank creator origin).
    }

    /// Update the viewport the forced-flush rebuilds use.
    pub fn set_viewport(&mut self, viewport: (f32, f32)) {
        self.viewport = viewport;
    }

    /// Update the element state the forced-flush rebuilds use.
    pub fn set_element_state(&mut self, state: ElementState) {
        self.element_state = state;
    }

    /// Take the finished document as the re-sync template
    /// (the sheet is only known once the parse has merged it;
    /// a late stylesheet landing re-sets it with the updated
    /// cache). The next style read flushes afresh — the sheet
    /// changed under the same `Dom` revision.
    pub fn set_document(&mut self, document: &Document) {
        self.document_template = Some(document.clone());
        self.base_url = document.base_url().to_string();
        self.last_flush_revision = None;
        self.flush_sheet_sent = false;
        // CSP strict-dynamic record: every script in the
        // finished parse is parser-inserted and already
        // started (executed, queued, or settled) — JS moving
        // one must not re-prepare it as a dynamic script.
        let dom = document.dom();
        for id in dom.all_node_ids() {
            if dom.tag(id) == Some("script") {
                self.started_scripts.insert(id);
            }
        }
    }

    /// A new navigation starts (record 175): point the base
    /// URL at the requested URL and drop the previous
    /// document's template, so a mid-parse style flush merges
    /// the new document's inline sources, never the old
    /// page's sheet. Same-document navigations keep using
    /// [`Self::set_base_url`] (the template stays valid).
    pub fn begin_navigation(&mut self, url: &str) {
        self.base_url = url.to_string();
        self.document_template = None;
        self.last_flush_revision = None;
        self.flush_sheet_sent = false;
        // CSP strict-dynamic record: trust/started state is
        // per-document; the new document's arena also reuses
        // slot indices, so nothing may carry over.
        self.pending_dynamic_scripts.clear();
        self.js_created_scripts.clear();
        self.started_scripts.clear();
        self.trusted_scripts.clear();
        self.executing_scripts.clear();
        self.force_untrusted_scripts.clear();
    }

    /// Point the base URL at a navigation's requested URL (the
    /// tab thread calls this in `start_navigation`, before the
    /// load runs): `location` reads the requested URL while the
    /// parse is still running, and `set_document` corrects it to
    /// the final URL after redirects when the parse finishes.
    pub fn set_base_url(&mut self, url: &str) {
        self.base_url = url.to_string();
    }

    /// Attach the shared cookie jar (called by the tab thread
    /// once the loader exists — Stage 13 Rec 10c).
    pub fn set_cookie_jar(&mut self, jar: Arc<std::sync::Mutex<pluto_net::CookieJar>>) {
        self.cookie_jar = Some(jar);
    }

    /// Record decoded pixels for an `<img>` element (Stage 15,
    /// M7 Phase 3, Rec 8/9): the tab thread calls this when an
    /// image load lands, so a later `drawImage(img)` has the
    /// bitmap synchronously (the JS host cannot reach the image
    /// store). `origin_clean` is decided by the caller from the
    /// document base URL: same-origin or `data:` is clean, any
    /// other cross-origin image taints a canvas it is drawn
    /// into (Rec 9; the pipeline records no CORS approval for
    /// `<img>`, so cross-origin always taints).
    pub fn set_image_pixels(
        &mut self,
        key: DomKey,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        origin_clean: bool,
    ) {
        self.canvas_image_pixels
            .insert(key, (width, height, rgba, origin_clean));
    }

    /// A canvas's size from its `width` / `height` attributes
    /// (300×150 default).
    fn canvas_attr_size(&self, key: DomKey) -> (u32, u32) {
        let dom = self.dom.lock().unwrap();
        let n = |name: &str, default: u32| {
            dom.attr(key, name)
                .and_then(|v| v.trim().parse::<f64>().ok())
                .map(|v| v.max(0.0) as u32)
                .unwrap_or(default)
        };
        (n("width", 300), n("height", 150))
    }

    /// Ensure a backing store exists for `key`, sized from the
    /// attributes (re-created — state reset — when the attributes
    /// moved since the store was made, e.g. via `setAttribute`).
    /// An oversize attribute pair falls back to 300×150 (the
    /// `Resize` path refuses oversize explicitly instead).
    fn canvas_ensure(&mut self, key: DomKey) -> &mut pluto_paint::canvas::Canvas2d {
        let (w, h) = self.canvas_attr_size(key);
        let needs_new = match self.canvases.get(&key) {
            Some(c) => c.width() != w || c.height() != h,
            None => true,
        };
        if needs_new {
            let canvas = pluto_paint::canvas::Canvas2d::new(w, h).unwrap_or_else(|| {
                pluto_paint::canvas::Canvas2d::new(300, 150)
                    .expect("300x150 is under the raster cap")
            });
            self.canvases.insert(key, canvas);
        }
        self.canvases.get_mut(&key).expect("just ensured")
    }

    /// Resolve pixels for a WebGL texture source or a canvas
    /// `drawImage` source: a WebGL canvas, a 2D canvas, decoded
    /// `<img>` pixels, or a blank canvas that has no context yet.
    /// Returns `(width, height, rgba, origin_clean)`. Video and
    /// other unsupported sources return `None`.
    fn webgl_source_pixels(&mut self, src: DomKey) -> Option<(u32, u32, Vec<u8>, bool)> {
        if let Some(gl) = self.webgl.get_mut(&src) {
            let img = gl.bitmap();
            return Some((img.width, img.height, img.rgba, gl.origin_clean()));
        }
        if let Some(canvas) = self.canvases.get(&src) {
            let img = canvas.bitmap();
            return Some((img.width, img.height, img.rgba, canvas.origin_clean()));
        }
        if let Some(pixels) = self.canvas_image_pixels.get(&src) {
            return Some(pixels.clone());
        }
        if self.dom.lock().unwrap().tag(src) == Some("canvas") {
            let (mut w, mut h) = self.canvas_attr_size(src);
            if (w as usize).saturating_mul(h as usize) > pluto_paint::svg::MAX_RASTER_PIXELS {
                (w, h) = (300, 150);
            }
            let len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
            return Some((w, h, vec![0; len], true));
        }
        None
    }

    fn webgl_arg(arg: &WebGlArg) -> pluto_paint::webgl::GlArg {
        use pluto_paint::webgl::GlArg;
        match arg {
            WebGlArg::Null => GlArg::Null,
            WebGlArg::Bool(v) => GlArg::Bool(*v),
            WebGlArg::Num(v) => GlArg::Num(*v),
            WebGlArg::Str(v) => GlArg::Str(v.clone()),
            WebGlArg::Bytes(v) => GlArg::Bytes(v.clone()),
            WebGlArg::Nums(v) => GlArg::Nums(v.clone()),
            WebGlArg::Ints(v) => GlArg::Ints(v.clone()),
        }
    }

    fn webgl_ret(ret: pluto_paint::webgl::GlRet) -> WebGlRet {
        use pluto_paint::webgl::GlRet;
        match ret {
            GlRet::Null => WebGlRet::Null,
            GlRet::Bool(v) => WebGlRet::Bool(v),
            GlRet::Num(v) => WebGlRet::Num(v),
            GlRet::Str(v) => WebGlRet::Str(v),
            GlRet::Bytes(v) => WebGlRet::Bytes(v),
            GlRet::Nums(v) => WebGlRet::Nums(v),
            GlRet::Ints(v) => WebGlRet::Ints(v),
            GlRet::Strs(v) => WebGlRet::Strs(v),
            GlRet::Obj(v) => WebGlRet::Obj(
                v.into_iter()
                    .map(|(name, value)| (name, Self::webgl_ret(value)))
                    .collect(),
            ),
        }
    }

    /// Host side of `DomHost::webgl_call` (record 170): context
    /// creation and texture-source resolution live here because
    /// they need the canvas maps; every other op forwards to the
    /// paint context.
    fn webgl_dispatch(&mut self, key: DomKey, op: &str, args: &[WebGlArg]) -> WebGlRet {
        use pluto_paint::webgl::{GlArg, GlContextAttrs, WebGlContext};

        if op == "createContext" {
            // Arg 8 is the requested version (1 or 2).
            // Returns Bool(true) created/already this mode,
            // Str("mode") when another context mode owns
            // the canvas (getContext returns null silently),
            // Bool(false) on creation failure (null +
            // webglcontextcreationerror). There is no
            // WebGL2 host, so version 2 always fails
            // creation on a fresh canvas (round R15).
            let version = match args.get(8) {
                Some(WebGlArg::Num(v)) => *v as u32,
                _ => 1,
            };
            if self.webgl.contains_key(&key) {
                return if version == 1 {
                    WebGlRet::Bool(true)
                } else {
                    WebGlRet::Str("mode".to_string())
                };
            }
            if self.canvases.contains_key(&key) {
                return WebGlRet::Str("mode".to_string());
            }
            if version != 1 {
                return WebGlRet::Bool(false);
            }
            let bool_arg = |index: usize, default: bool| match args.get(index) {
                Some(WebGlArg::Bool(v)) => *v,
                Some(WebGlArg::Num(v)) => *v != 0.0,
                _ => default,
            };
            let attrs = GlContextAttrs {
                alpha: bool_arg(0, true),
                depth: bool_arg(1, true),
                stencil: bool_arg(2, false),
                antialias: bool_arg(3, true),
                premultiplied_alpha: bool_arg(4, true),
                preserve_drawing_buffer: bool_arg(5, false),
                power_preference: match args.get(6) {
                    Some(WebGlArg::Str(v)) => v.clone(),
                    _ => "default".to_string(),
                },
                fail_if_major_performance_caveat: bool_arg(7, false),
            };
            let (mut w, mut h) = self.canvas_attr_size(key);
            if (w as usize).saturating_mul(h as usize) > pluto_paint::svg::MAX_RASTER_PIXELS {
                (w, h) = (300, 150);
            }
            return match WebGlContext::new(w, h, attrs) {
                Some(context) => {
                    self.webgl.insert(key, context);
                    WebGlRet::Bool(true)
                }
                None => WebGlRet::Bool(false),
            };
        }

        if op == "texImage2DSource" || op == "texSubImage2DSource" {
            let Some(WebGlArg::Num(source_value)) = args.last() else {
                return WebGlRet::Null;
            };
            if !source_value.is_finite()
                || *source_value < 0.0
                || *source_value > u64::MAX as f64
                || source_value.fract() != 0.0
            {
                return WebGlRet::Null;
            }
            let src = NodeId::from(slotmap::KeyData::from_ffi(*source_value as u64));
            let Some((w, h, rgba, origin_clean)) = self.webgl_source_pixels(src) else {
                return WebGlRet::Null;
            };
            let Some(context) = self.webgl.get_mut(&key) else {
                return WebGlRet::Null;
            };
            if !origin_clean {
                context.taint();
            }
            let converted: Vec<GlArg> =
                args[..args.len() - 1].iter().map(Self::webgl_arg).collect();
            let (paint_op, paint_args) = if op == "texImage2DSource" {
                if converted.len() != 5 {
                    return WebGlRet::Null;
                }
                (
                    "texImage2D",
                    vec![
                        converted[0].clone(),
                        converted[1].clone(),
                        converted[2].clone(),
                        GlArg::Num(w as f64),
                        GlArg::Num(h as f64),
                        GlArg::Num(0.0),
                        converted[3].clone(),
                        converted[4].clone(),
                        GlArg::Bytes(rgba),
                    ],
                )
            } else {
                if converted.len() != 6 {
                    return WebGlRet::Null;
                }
                (
                    "texSubImage2D",
                    vec![
                        converted[0].clone(),
                        converted[1].clone(),
                        converted[2].clone(),
                        converted[3].clone(),
                        GlArg::Num(w as f64),
                        GlArg::Num(h as f64),
                        converted[4].clone(),
                        converted[5].clone(),
                        GlArg::Bytes(rgba),
                    ],
                )
            };
            return Self::webgl_ret(context.call(paint_op, &paint_args));
        }

        let Some(context) = self.webgl.get_mut(&key) else {
            return WebGlRet::Null;
        };
        let converted: Vec<GlArg> = args.iter().map(Self::webgl_arg).collect();
        Self::webgl_ret(context.call(op, &converted))
    }

    /// A [`CanvasPaintSpec`] as a paint (a gradient id resolves
    /// through the gradient table; an unknown id is `None` and
    /// the caller keeps the old paint).
    fn paint_spec_to_paint(
        &self,
        spec: &CanvasPaintSpec,
    ) -> Option<pluto_paint::canvas::CanvasPaint> {
        use pluto_paint::canvas::CanvasPaint;
        match spec {
            CanvasPaintSpec::Color(c) => Some(CanvasPaint::Solid(*c)),
            CanvasPaintSpec::Gradient(id) => self
                .canvas_gradients
                .get(id)
                .cloned()
                .map(CanvasPaint::Gradient),
            // Patterns ride beside the paint in the raster;
            // the `SetFill` / `SetStroke` arms resolve them.
            CanvasPaintSpec::Pattern(_) => None,
        }
    }

    /// A paint as a [`CanvasPaintSpec`] (a gradient resolves back
    /// to its host id by value).
    fn paint_to_spec(&self, paint: &pluto_paint::canvas::CanvasPaint) -> CanvasPaintSpec {
        use pluto_paint::canvas::CanvasPaint;
        match paint {
            CanvasPaint::Solid(c) => CanvasPaintSpec::Color(*c),
            CanvasPaint::Gradient(g) => {
                let id = self
                    .canvas_gradients
                    .iter()
                    .find(|(_, v)| **v == *g)
                    .map(|(id, _)| *id)
                    .unwrap_or(0);
                CanvasPaintSpec::Gradient(id)
            }
        }
    }

    /// The effective `fillStyle` spec for `key`: a set pattern
    /// overrides the solid/gradient paint (Stage 5a2). The
    /// pattern resolves back to its host id by value, like
    /// gradients in [`Self::paint_to_spec`].
    fn canvas_fill_spec(&mut self, key: DomKey) -> CanvasPaintSpec {
        let pattern = self.canvas_ensure(key).fill_pattern().cloned();
        if let Some(pattern) = pattern {
            let id = self
                .canvas_patterns
                .iter()
                .find(|(_, (p, _))| *p == pattern)
                .map(|(id, _)| *id)
                .unwrap_or(0);
            return CanvasPaintSpec::Pattern(id);
        }
        let paint = self.canvas_ensure(key).fill_paint().clone();
        self.paint_to_spec(&paint)
    }

    /// The effective `strokeStyle` spec for `key` (see
    /// [`Self::canvas_fill_spec`]).
    fn canvas_stroke_spec(&mut self, key: DomKey) -> CanvasPaintSpec {
        let pattern = self.canvas_ensure(key).stroke_pattern().cloned();
        if let Some(pattern) = pattern {
            let id = self
                .canvas_patterns
                .iter()
                .find(|(_, (p, _))| *p == pattern)
                .map(|(id, _)| *id)
                .unwrap_or(0);
            return CanvasPaintSpec::Pattern(id);
        }
        let paint = self.canvas_ensure(key).stroke_paint().clone();
        self.paint_to_spec(&paint)
    }

    /// Take a JS-queued focus change for the tab thread to apply
    /// (Stage 13 Rec 3).
    pub fn take_pending_focus(&mut self) -> Option<Option<DomKey>> {
        self.pending_focus.take()
    }

    /// Take JS-queued container scrolls for the tab thread to
    /// apply (record 102): also clears the read-your-writes
    /// overlay entries for the drained keys — the retained tree
    /// now holds the applied offsets.
    pub fn take_pending_scrolls(&mut self) -> Vec<(DomKey, f32, f32)> {
        let scrolls = std::mem::take(&mut self.pending_scrolls);
        for (key, _, _) in &scrolls {
            self.scroll_overlay.remove(key);
        }
        scrolls
    }

    /// Take a JS-queued viewport scroll for the tab thread to
    /// apply (record 102): also clears the viewport overlay.
    pub fn take_pending_viewport_scroll(&mut self) -> Option<(f32, f32)> {
        self.viewport_scroll_overlay = None;
        self.pending_viewport_scroll.take()
    }

    /// Mirror a tab-thread focus change (pointer-down / Tab key)
    /// into the host, so `activeElement` stays true.
    pub fn set_focused(&mut self, focused: Option<DomKey>) {
        self.focused = focused;
    }

    /// Merge computed-style pairs for one element into the JS
    /// cache (M6 Phase 3, Rec 11): the tab thread feeds the
    /// actor's `changed_styles` and the engine's in-flight
    /// samples here; same-name properties replace, others keep
    /// their last value.
    pub fn set_computed_styles(&mut self, id: DomKey, pairs: Vec<(String, String)>) {
        // Record 175: a full `to_pairs` readout replaces the
        // entry outright — the linear merge below is quadratic
        // in the pair count and ran per style flush.
        if pairs.len() >= 50 {
            self.computed_styles.insert(id, pairs);
            return;
        }
        let entry = self.computed_styles.entry(id).or_default();
        for (prop, value) in pairs {
            if let Some((_, old)) = entry.iter_mut().find(|(p, _)| *p == prop) {
                *old = value;
            } else {
                entry.push((prop, value));
            }
        }
    }

    /// Restore an element's underlying values after a cancel
    /// (record 175): the sampled cache snaps back at once,
    /// without waiting for a layout pass.
    fn restore_animation_base(
        &mut self,
        id: DomKey,
        base: std::collections::HashMap<String, AnimatedValue>,
    ) {
        let vals: Vec<(String, AnimatedValue)> = base.into_iter().collect();
        let entry = self.current_animated.entry(id).or_default();
        for (prop, val) in &vals {
            entry.insert(prop.clone(), val.clone());
        }
        let pairs: Vec<(String, String)> =
            vals.iter().map(|(p, v)| (p.clone(), v.to_css())).collect();
        self.set_computed_styles(id, pairs);
        self.render_requested.set(true);
    }

    /// Drop the whole computed-style cache + WAAPI finish records
    /// (navigation boundary).
    pub fn clear_computed_style_cache(&mut self) {
        self.computed_styles.clear();
        self.waapi_finished.clear();
    }

    /// Record that a WAAPI animation finished on an element (the
    /// tab thread calls this from the engine outcome, so
    /// `getAnimations` can report `finished`).
    pub fn mark_waapi_finished(&mut self, id: DomKey, anim_id: u64) {
        self.waapi_finished.insert((id, anim_id));
    }

    /// Whether a WAAPI animation on an element has finished.
    // Reader for `mark_waapi_finished`; `getAnimations` does not
    // consult it yet.
    #[allow(dead_code)]
    pub fn waapi_is_finished(&self, id: DomKey, anim_id: u64) -> bool {
        self.waapi_finished.contains(&(id, anim_id))
    }

    /// Take the pending JS navigation request, if any (last
    /// request wins; see the field docs).
    pub fn take_pending_navigation(&mut self) -> Option<(String, bool)> {
        self.pending_navigation.take()
    }

    /// Take the pending JS history requests, if any (Stage 16
    /// Phase 3, Rec 8): `(pushes, replaces, traversals)`.
    pub fn take_pending_history(&mut self) -> PendingHistory {
        (
            std::mem::take(&mut self.pending_history_push),
            std::mem::take(&mut self.pending_history_replace),
            std::mem::take(&mut self.pending_history_traversal),
        )
    }

    /// The element a same-document navigation should scroll to
    /// (Stage 16 Phase 3, Rec 9): the element whose `id` is
    /// `fragment`, else the first `<a name="fragment">` (spec
    /// fallback). `None` when neither exists — the navigation
    /// still updates the URL and fires `hashchange`, it just does
    /// not scroll.
    // Anchor lookup for same-document navigation; the scroll step
    // uses `get_element_by_id` directly for now.
    #[allow(dead_code)]
    pub fn anchor_element(&self, fragment: &str) -> Option<DomKey> {
        let dom = self.dom.lock().unwrap();
        let root = dom.root()?;
        let mut stack = vec![root];
        let mut named: Option<DomKey> = None;
        while let Some(node) = stack.pop() {
            if dom.attr(node, "id") == Some(fragment) {
                return Some(node);
            }
            if named.is_none()
                && dom.tag(node) == Some("a")
                && dom.attr(node, "name") == Some(fragment)
            {
                named = Some(node);
            }
            stack.extend(dom.children(node).iter().rev());
        }
        named
    }

    /// Take the pending JS image requests, if any.
    pub fn take_pending_images(&mut self) -> Vec<crate::images::ImageRequest> {
        std::mem::take(&mut self.pending_images)
    }

    /// Take the pending dynamically inserted scripts, if any
    /// (CSP strict-dynamic record), in insertion order.
    pub fn take_pending_dynamic_scripts(&mut self) -> Vec<DynamicScriptRequest> {
        std::mem::take(&mut self.pending_dynamic_scripts)
    }

    /// Whether `node` is a known `'strict-dynamic'`-trusted
    /// script (CSP strict-dynamic record).
    pub fn script_is_trusted(&self, node: DomKey) -> bool {
        self.trusted_scripts.contains(&node)
    }

    /// The executor is about to run script `node` (CSP
    /// strict-dynamic record): mark it started, record its
    /// trust (`trusted` = nonce/hash-matched or inherited, as
    /// decided by the executor), and push it as the current
    /// inserter whose trust dynamically inserted scripts
    /// inherit. Pair with [`Self::script_finished_executing`].
    pub fn note_script_executing(&mut self, node: DomKey, trusted: bool) {
        self.started_scripts.insert(node);
        if trusted {
            self.trusted_scripts.insert(node);
        }
        self.executing_scripts.push(node);
    }

    /// Script `node` finished executing (CSP strict-dynamic
    /// record): pop it from the inserter stack.
    pub fn script_finished_executing(&mut self, node: DomKey) {
        if let Some(pos) = self.executing_scripts.iter().rposition(|n| *n == node) {
            self.executing_scripts.remove(pos);
        }
    }

    /// Prepare any JS-created `<script>` in `root`'s subtree
    /// that this insertion just connected to the document (CSP
    /// strict-dynamic record; HTML "prepare the script
    /// element", the dynamic-insertion half). Called after
    /// `append_child` / `insert_before` / `replace_child`, and
    /// after a `src` / text set on a script element. A script
    /// prepares only when it is JS-created, not already
    /// started, connected (ancestor chain reaches the
    /// document), a classic/module type, and has a `src` or
    /// inline text — an empty script stays unstarted so a
    /// later `src` set still prepares it. Trust is inherited
    /// from the currently executing script, if it is trusted.
    fn queue_dynamic_scripts_in_subtree(&mut self, root: DomKey) {
        if self.js_created_scripts.is_empty() {
            return;
        }
        let mut stack = vec![root];
        let mut found: Vec<DomKey> = Vec::new();
        {
            let dom = self.dom.lock().unwrap();
            while let Some(node) = stack.pop() {
                if dom.tag(node) == Some("script")
                    && self.js_created_scripts.contains(&node)
                    && !self.started_scripts.contains(&node)
                {
                    // Connected? Walk to the root of the tree.
                    let mut cur = node;
                    let connected = loop {
                        match dom.get(cur).and_then(|n| n.parent) {
                            Some(parent) => cur = parent,
                            None => {
                                break matches!(
                                    dom.get(cur).map(|n| &n.kind),
                                    Some(NodeKind::Document)
                                );
                            }
                        }
                    };
                    let kind = pluto_html::scripts::classify_script_type(
                        dom.attr(node, "type"),
                    );
                    let has_src = dom
                        .attr(node, "src")
                        .is_some_and(|src| !src.trim().is_empty());
                    let has_text = !script_text(&dom, node).trim().is_empty();
                    if connected
                        && matches!(
                            kind,
                            pluto_html::scripts::ScriptTypeKind::Classic
                                | pluto_html::scripts::ScriptTypeKind::Module
                        )
                        && (has_src || has_text)
                    {
                        found.push(node);
                    }
                }
                stack.extend(dom.children(node).iter().rev());
            }
        }
        // Document order (the stack walk above is pre-order, so
        // `found` is already insertion order).
        // Trust attribution: synchronous insertion is exact —
        // the executing script is the inserter, trusted only if
        // it is in the trusted set (a child of an untrusted
        // script is blocked). Insertion from an async callback
        // (timer / promise / event) has no executing script to
        // attribute: under a 'strict-dynamic' policy only
        // trusted code can have run at all, so once a trusted
        // script has run in this document, async insertions
        // are attributed to it. Before any trusted script runs,
        // async insertions are untrusted. (The spec model is
        // the limiting case: parser-inserted=false is trusted,
        // full stop, because untrusted code cannot run under
        // strict-dynamic to insert anything.)
        let inherited = match self.executing_scripts.last() {
            Some(node) => self.trusted_scripts.contains(node),
            None => !self.trusted_scripts.is_empty(),
        };
        for node in found {
            self.started_scripts.insert(node);
            // Record 180: parser-inserted scripts queued here
            // (post-parse document.write) never inherit trust.
            let trusted = inherited && !self.force_untrusted_scripts.contains(&node);
            if trusted {
                self.trusted_scripts.insert(node);
            }
            self.pending_dynamic_scripts
                .push(DynamicScriptRequest { node, trusted });
        }
    }

    /// Take the pending JS media candidate requests, if any
    /// (Stage 16, M8 Phase 2, Rec 4).
    pub fn take_pending_media(&mut self) -> Vec<MediaRequest> {
        std::mem::take(&mut self.pending_media)
    }

    /// Take the pending JS `<track>` file requests, if any
    /// (Stage 16, M8 Phase 2, Rec 4).
    pub fn take_pending_tracks(&mut self) -> Vec<TrackRequest> {
        std::mem::take(&mut self.pending_tracks)
    }

    /// The in-flight sampled values as layout overrides
    /// (record 175: the tab thread feeds these to the layout
    /// actor on every layout job, as it did from its own
    /// `current_animated` before the engine moved here).
    pub fn animation_overrides(&self) -> Vec<(DomKey, Vec<(String, AnimatedValue)>)> {
        self.current_animated
            .iter()
            .map(|(id, vals)| {
                (
                    *id,
                    vals.iter().map(|(p, v)| (p.clone(), v.clone())).collect(),
                )
            })
            .collect()
    }

    /// Refresh the engine's resolution context (viewport
    /// resize / zoom — the tab thread calls this where it
    /// used to call `animation_engine.set_ctx`).
    pub fn set_animation_viewport(&mut self, viewport: (f32, f32)) {
        self.animation_engine.set_ctx(CalcCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport,
            pct_basis: None,
        });
    }

    /// Fold one layout outcome into the animation state
    /// (record 175: formerly the tab thread's
    /// `process_animation_outcome`): merge `changed_styles`
    /// into the computed-style cache, start the pending
    /// transitions (from the currently sampled value when one
    /// is already running on that property) and keyframe
    /// animations. An identical start the style flush already
    /// reported is deduped while it is still running — the
    /// flush does not clear the dirty bits, so the frame tick
    /// reports the same change a second time.
    pub fn process_style_outcome(&mut self, outcome: &RelayoutOutcome, now: std::time::Instant) {
        for (id, pairs) in &outcome.changed_styles {
            self.set_computed_styles(*id, pairs.clone());
        }
        for pt in &outcome.pending_transitions {
            let key = (pt.id, pt.property.clone());
            let fingerprint = (pt.spec.clone(), pt.from.clone(), pt.to.clone());
            if self.animation_engine.has_transition(pt.id, &pt.property)
                && self.last_transition_start.get(&key) == Some(&fingerprint)
            {
                continue;
            }
            self.last_transition_start.insert(key, fingerprint);
            let from = self
                .current_animated
                .get(&pt.id)
                .and_then(|m| m.get(&pt.property))
                .cloned()
                .unwrap_or_else(|| pt.from.clone());
            let mut spec = pt.spec.clone();
            spec.property = pt.property.clone();
            self.animation_engine
                .start_transition(pt.id, spec, from, pt.to.clone(), now);
        }
        let ctx = CalcCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport: self.viewport,
            pct_basis: None,
        };
        for pa in &outcome.pending_animations {
            let key = (pa.id, pa.spec.name.clone());
            if self
                .animation_engine
                .has_css_animation(pa.id, &pa.spec.name)
                && self.last_css_animation_start.get(&key) == Some(&pa.spec)
            {
                continue;
            }
            self.last_css_animation_start.insert(key, pa.spec.clone());
            let base: std::collections::HashMap<String, AnimatedValue> =
                pa.base.iter().cloned().collect();
            self.animation_engine.start_animation(
                pa.id,
                pa.spec.clone(),
                &pa.keyframes,
                base,
                &ctx,
                now,
            );
            self.note_css_animation_started(pa.id, pa.spec.name.clone());
        }
    }

    /// Sample the engine at `now` (record 175): changed values
    /// merge into `current_animated` + the computed-style
    /// cache and mark the frame dirty; finished events queue
    /// for the tab thread to dispatch (a flush runs inside a
    /// JS call — dispatching from here would re-enter the
    /// realm).
    fn sample_animations(&mut self, now: std::time::Instant) {
        self.sample_animations_for(now, None);
    }

    fn sample_animations_for(&mut self, now: std::time::Instant, only: Option<DomKey>) {
        if self.animation_engine.is_empty() {
            return;
        }
        let outcome = match only {
            Some(id) => self.animation_engine.advance_element(id, now),
            None => self.animation_engine.advance(now),
        };
        // Record 175: a running discrete transition reports the
        // same value every sample until its flip; only a value
        // that actually moved needs a frame. (Without this, 168
        // parked WPT transitions spun the tick layout for the
        // whole per-test timeout and starved completion.)
        let mut moved = false;
        for (id, vals) in &outcome.changed {
            let entry = self.current_animated.entry(*id).or_default();
            // Always rewrite the cache pairs: a layout outcome
            // may have overwritten them with underlying values
            // since the last sample (the tick's changed_styles
            // merge), even when the sampled value itself did
            // not move.
            let mut pairs: Vec<(String, String)> = Vec::new();
            for (prop, val) in vals {
                if entry.get(prop) != Some(val) {
                    moved = true;
                }
                pairs.push((prop.clone(), val.to_css()));
                entry.insert(prop.clone(), val.clone());
            }
            if !pairs.is_empty() {
                self.set_computed_styles(*id, pairs);
            }
        }
        for (id, wid) in &outcome.waapi_finished {
            self.mark_waapi_finished(*id, *wid);
        }
        for (id, ev) in &outcome.finished_events {
            if *ev == "animationend" {
                let names = self.animation_engine.running_css_animations(*id);
                self.set_css_animations(*id, names);
            }
            self.pending_animation_events.push((*id, ev));
        }
        if moved {
            self.render_requested.set(true);
        }
    }

    /// The frame tick's animation advance (record 175):
    /// pause while hidden (the clock freezes; no jump on
    /// return), otherwise resume + sample. Returns the
    /// finished events for the tab thread to dispatch.
    pub fn advance_animations_tick(
        &mut self,
        now: std::time::Instant,
        visible: bool,
    ) -> Vec<(DomKey, &'static str)> {
        if self.animation_engine.is_empty() {
            return std::mem::take(&mut self.pending_animation_events);
        }
        if !visible {
            self.animation_engine.pause(now);
            return std::mem::take(&mut self.pending_animation_events);
        }
        self.animation_engine.resume(now);
        self.sample_animations(now);
        std::mem::take(&mut self.pending_animation_events)
    }

    /// Flush pending style changes synchronously (record
    /// 175): if the `Dom` moved since the last flush, run an
    /// incremental relayout on the layout actor, start the
    /// transitions/animations the change implies, then sample
    /// the engine at `now`. This is what makes a same-task
    /// mutation + `getComputedStyle` read the animated value
    /// (the WPT interpolation harness's whole shape) instead
    /// of the stale cache. The dirty bits stay set — the
    /// frame tick still re-lays out and submits a display
    /// list; the duplicate start report is deduped in
    /// [`Self::process_style_outcome`].
    fn flush_styles(&mut self, sample_id: Option<DomKey>) {
        let now = std::time::Instant::now();
        let revision = self.dom.lock().unwrap().revision();
        // Record 176: also flush when the read target has no
        // full computed-style cache entry yet (a
        // `display:none` element never lands in a layout
        // outcome, so revision alone would skip forever and
        // `getComputedStyle(el).float` read `undefined`).
        let target_uncached = sample_id.is_some_and(|id| {
            self.target_flush_attempt != Some((id, revision))
                && self
                    .computed_styles
                    .get(&id)
                    .is_none_or(|pairs| !pairs.iter().any(|(p, _)| p == "float"))
        });
        if target_uncached {
            self.target_flush_attempt = sample_id.map(|id| (id, revision));
        }
        if self.last_flush_revision != Some(revision) || target_uncached {
            // Not counted in `forced_flushes`: that counter is
            // the geometry-flush (layout thrash) metric, and a
            // style-only flush is not a layout.
            let (reply_tx, reply_rx) = mpsc::channel();
            let sheet = self.flush_sheet().map(Box::new);
            // Overrides only for the elements this flush can
            // restyle (dirty + the read target): cloning every
            // animated element's values per read was quadratic
            // on the WPT harness.
            let overrides: Vec<(DomKey, Vec<(String, AnimatedValue)>)> = {
                let dom = self.dom.lock().unwrap();
                let dirty = dom.dirty_set();
                self.current_animated
                    .iter()
                    .filter(|(id, _)| {
                        Some(**id) == sample_id
                            || dirty.style.contains(id)
                            || dirty.layout.contains(id)
                    })
                    .map(|(id, vals)| {
                        (
                            *id,
                            vals.iter().map(|(p, v)| (p.clone(), v.clone())).collect(),
                        )
                    })
                    .collect()
            };
            let sent = self
                .layout_tx
                .send(LayoutJob::FlushStyles {
                    dom: Arc::clone(&self.dom),
                    sheet,
                    viewport: self.viewport,
                    state: self.element_state.clone(),
                    animation_overrides: overrides,
                    target: sample_id,
                    reply: reply_tx,
                })
                .is_ok();
            if sent && let Ok(outcome) = reply_rx.recv_timeout(GEOMETRY_TIMEOUT) {
                self.process_style_outcome(&outcome, now);
                // The flush consumed the dirty bits (the actor's
                // retained tree is current): clear them on the
                // live `Dom`, or every later flush re-dirties
                // everything mutated since the last frame tick
                // (the WPT harness reads after each of 168
                // targets — quadratic, and it timed the file
                // out). `render_requested` keeps the tick
                // submitting the updated tree.
                self.dom.lock().unwrap().clear_dirty();
                self.layout_pending_after_flush = true;
                self.render_requested.set(true);
            }
            self.last_flush_revision = Some(revision);
        }
        self.sample_animations_for(now, sample_id);
    }

    /// Record that the tab thread started a WAAPI animation (so
    /// `getAnimations` reports it from then on).
    pub fn note_waapi_started(&mut self, id: DomKey, anim_id: u64, spec: AnimateSpec) {
        self.waapi_known.insert((id, anim_id), spec);
    }

    /// Record that a CSS animation started on an element (called
    /// from `process_animation_outcome` for each pending animation).
    pub fn note_css_animation_started(&mut self, id: DomKey, name: String) {
        let names = self.css_animations.entry(id).or_default();
        if !names.contains(&name) {
            names.push(name);
        }
    }

    /// Forget a WAAPI animation entirely (cancel): it drops
    /// out of `getAnimations` (and its finish record, if any).
    pub fn waapi_forget(&mut self, id: DomKey, anim_id: u64) {
        self.waapi_known.remove(&(id, anim_id));
        self.waapi_finished.remove(&(id, anim_id));
    }

    /// Forget a CSS animation by name (cancel): it drops out of
    /// `getAnimations`.
    pub fn css_forget(&mut self, id: DomKey, name: &str) {
        if let Some(names) = self.css_animations.get_mut(&id) {
            names.retain(|n| n != name);
            if names.is_empty() {
                self.css_animations.remove(&id);
            }
        }
    }

    /// Replace the running CSS animation names for an element
    /// (called after an `animationend` — the engine is the
    /// authority, so the finished name drops out here).
    pub fn set_css_animations(&mut self, id: DomKey, names: Vec<String>) {
        if names.is_empty() {
            self.css_animations.remove(&id);
        } else {
            self.css_animations.insert(id, names);
        }
    }

    /// The `<img>` nodes whose resolved `src` is `url`: the
    /// notify targets for an image outcome on that URL. Attached
    /// and detached alike — a `new Image()` element lives in the
    /// arena with no parent until it is inserted, so this scans
    /// the whole arena, not just the tree from the root. Two
    /// elements sharing one URL both report (each has its own
    /// `load` / `error`); an element whose `src` moved on since
    /// the fetch started no longer matches, so it hears nothing
    /// about the stale load.
    pub fn image_targets(&self, url: &str) -> Vec<DomKey> {
        let dom = self.dom.lock().unwrap();
        // Record 106: an <img> src resolves against the effective
        // base (the `<base>` URL), like the fetch did.
        let base = pluto_html::effective_base_url(&dom, &self.base_url);
        dom.all_node_ids()
            .into_iter()
            .filter(|&id| {
                dom.tag(id) == Some("img")
                    && dom
                        .attr(id, "src")
                        .is_some_and(|src| resolve_url(&base, src) == url)
            })
            .collect()
    }

    /// Deep- (`deep` = true) or shallow-clone `key` inside the
    /// live `Dom`, returning the detached clone's key. Same
    /// shape as the test host's `clone_within` (kind + attributes
    /// copied, children only when `deep`); `<script>` elements
    /// clone like any other element — they are inert, never
    /// executed. Unlike `clone_from` (fragment `Dom` → live
    /// `Dom`), both sides here are the one live arena.
    fn clone_within(&mut self, dom: &mut Dom, key: DomKey, deep: bool) -> Option<DomKey> {
        let (kind, attrs, ns) = {
            let n = dom.get(key)?;
            (n.kind.clone(), n.attrs.clone(), n.ns.clone())
        };
        let new_key = match &kind {
            // Stage 15 (M7 Phase 1, Rec 1): a clone keeps its
            // namespace — a cloned `<svg><path>` stays SVG.
            NodeKind::Element { tag } => dom.create_element_with_attrs_ns(tag, attrs, &ns),
            NodeKind::Text(data) => dom.create_text(data),
            NodeKind::Comment(data) => dom.create_comment(data),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => dom.create_doctype(name, public_id, system_id),
            NodeKind::ProcessingInstruction { target, data } => dom.create_pi(target, data),
            NodeKind::Document => dom.create_document(),
            NodeKind::DocumentFragment => dom.create_document_fragment(),
        };
        // Record 180: cloneNode copies the script flags
        // (HTML cloning steps: already-started and
        // parser-inserted carry over). A clone of a
        // JS-created, not-yet-started script prepares on
        // insertion like the original would; a clone of a
        // started/parser/fragment script stays inert. Trust
        // does not copy — insertion-time attribution decides.
        if dom.tag(new_key) == Some("script") {
            if self.js_created_scripts.contains(&key)
                && !self.started_scripts.contains(&key)
            {
                self.js_created_scripts.insert(new_key);
                if self.force_untrusted_scripts.contains(&key) {
                    self.force_untrusted_scripts.insert(new_key);
                }
            } else {
                self.started_scripts.insert(new_key);
            }
        }
        if deep {
            let kids: Vec<NodeId> = dom.children(key).to_vec();
            for kid in kids {
                if let Some(cloned) = self.clone_within(dom, kid, true) {
                    dom.append_child(new_key, cloned);
                }
            }
        }
        // WHATWG fix round 3: a cloned template always gets a
        // content fragment — the cloned contents on a deep clone,
        // an empty fragment on a shallow one — so
        // `template.content` is never null on a clone.
        if dom.tag(new_key) == Some("template") {
            let contents = if deep {
                dom.template_content(key)
                    .and_then(|c| self.clone_within(dom, c, true))
            } else {
                None
            };
            let contents = contents.unwrap_or_else(|| dom.create_document_fragment());
            dom.set_template_content(new_key, contents);
        }
        // Clonable shadow roots clone with the host (deep or
        // shallow — the shadow tree is part of the node);
        // non-clonable roots do not, per spec.
        if let Some(root) = dom.shadow_root(key)
            && let Some(options) = dom.shadow_options(root)
            && options.clonable
            && let Ok(new_root) = dom.attach_shadow_with_options(new_key, options)
        {
            for kid in dom.children(root).to_vec() {
                if let Some(cloned) = self.clone_within(dom, kid, true) {
                    dom.append_child(new_root, cloned);
                }
            }
        }
        Some(new_key)
    }

    /// Snapshot the live `Dom` (the tab thread re-syncs the
    /// `Document` it hands to the layout actor from this).
    pub fn dom_snapshot(&self) -> Dom {
        self.dom.lock().unwrap().clone()
    }

    /// The document base URL (final URL after redirects): an
    /// inline module's imports resolve against this (Stage 12
    /// Rec 1 — "inline.js" is not a URL).
    pub fn base_url(&self) -> &str { &self.base_url }
    pub fn origin(&self) -> Origin {
        match &self.document_origin_override {
            Some(o) if o == "null" || o.is_empty() => Origin::opaque(),
            Some(o) => Origin::from_url(o),
            None => Origin::from_url(&self.base_url),
        }
    }
    pub fn set_document_origin_override(&mut self, origin: Option<String>) { self.document_origin_override = origin; }
    pub fn set_resolution_base(&mut self, url: Option<String>) { self.resolution_base_url = url; }
    pub fn set_window_name_from_frame(&mut self, name: &str) { self.window_name = name.to_string(); self.pending_window_name = None; }
    pub fn set_frame_sandbox_tokens(&mut self, sandboxed: bool, tokens: Vec<String>) { self.frame_sandboxed = sandboxed; self.frame_sandbox_tokens = tokens; }

    /// The inline source text of a `<script>` element in the live
    /// `Dom` (its child text nodes concatenated).
    pub fn inline_script_text(&self, node: NodeId) -> String {
        let dom = self.dom.lock().unwrap();
        script_text(&dom, node)
    }

    /// One attribute of a node in the live `Dom` (Stage 15, M7
    /// Phase 1, Rec 11): the CSP gate reads a script element's
    /// `nonce` before deciding whether its inline text may run.
    pub fn node_attr(&self, node: NodeId, name: &str) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        dom.attr(node, name).map(str::to_string)
    }

    /// Build the `Document` the layout actor should lay out right
    /// now: the finished document re-synced from the live `Dom`
    /// (or, mid-parse, a from-parts document), with its style
    /// sources refreshed from the live DOM (record 175 — a
    /// JS-inserted or JS-edited `<style>` reaches the merged
    /// sheet; external sheets re-merge from the fetched-text
    /// cache the template carries).
    /// The author sheet for a style flush (record 175):
    /// refresh the template's sources from the live `Dom`
    /// (dynamic `<style>` rules/keyframes) and clone the
    /// merged sheet — no whole-document snapshot clone.
    fn flush_sheet(&mut self) -> Option<Stylesheet> {
        if self.document_template.is_none() {
            self.document_template = Some(Document::from_parts(
                pluto_html::Dom::new(),
                Stylesheet::default(),
                &self.base_url,
            ));
        }
        let origin = self.origin();
        let csp = self.csp.lock().unwrap();
        let dom = self.dom.lock().unwrap();
        let template = self.document_template.as_mut().unwrap();
        let changed = template.refresh_style_sources_from(&dom, Some((&csp, &origin)));
        // The actor keeps the last sheet it was sent; only a
        // changed sheet crosses (cloning the merged sheet per
        // read was a measurable slice of the flush cost).
        if changed || !self.flush_sheet_sent {
            self.flush_sheet_sent = true;
            Some(template.sheet().clone())
        } else {
            None
        }
    }

    pub fn current_document(&mut self) -> Document {
        let snapshot = self.dom_snapshot();
        let mut document = match &self.document_template {
            Some(template) => template.with_dom(snapshot),
            None => Document::from_parts(snapshot, Stylesheet::default(), &self.base_url),
        };
        let origin = self.origin();
        let csp = self.csp.lock().unwrap();
        document.refresh_style_sources(Some((&csp, &origin)));
        document
    }

    /// True while any node carries dirty bits (the tab thread's
    /// frame tick uses this to decide whether to re-layout).
    pub fn dom_is_dirty(&self) -> bool {
        !self.dom.lock().unwrap().dirty_set().is_empty()
    }

    /// Flush a dirty DOM into the layout actor's retained tree
    /// (record 129): the shared preamble for hit-testing — a
    /// `FlushGeometry` on the document node whose reply is
    /// dropped (only the rebuild side effect is used). Returns
    /// `None` when there is no document or the flush send
    /// failed, so the caller answers empty.
    fn flush_for_hit_test(&mut self) -> Option<()> {
        self.flush_geometry_tree(false)
    }

    /// Force the actor's retained tree current (record 176):
    /// `force` flushes even when nothing is dirty — the
    /// retained tree can predate the parse (parser insertions
    /// mark nothing dirty), so a clean read that answers
    /// empty is retried after one flush per Dom revision.
    fn flush_geometry_tree(&mut self, force: bool) -> Option<()> {
        if !force && !self.dom_is_dirty() {
            return Some(());
        }
        self.forced_flushes += 1;
        if let Ok(mut counters) = perf::global().lock() {
            counters.forced_flushes += 1;
        }
        let doc_id = self.document_node()?;
        let (flush_tx, flush_rx) = mpsc::channel();
        let document = Box::new(self.current_document());
        if self
            .layout_tx
            .send(LayoutJob::FlushGeometry {
                document,
                viewport: self.viewport,
                state: self.element_state.clone(),
                id: doc_id,
                reply: flush_tx,
            })
            .is_err()
        {
            return None;
        }
        let _ = flush_rx.recv_timeout(GEOMETRY_TIMEOUT);
        self.geometry_flush_revision = Some(self.dom.lock().unwrap().revision());
        Some(())
    }

    /// One hit-test against the actor's retained tree, no
    /// flushing (record 176 split for the stale-tree retry).
    fn hit_test_once(&mut self, x: f32, y: f32) -> Option<DomKey> {
        let (tx, rx) = mpsc::channel();
        if self
            .layout_tx
            .send(LayoutJob::HitTestSync { x, y, reply: tx })
            .is_err()
        {
            return None;
        }
        // `std` channel + `recv_timeout`, like `geometry`: the
        // tab thread runs inside a tokio runtime on the
        // headless path, where `oneshot::blocking_recv` panics.
        rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten()
    }

    /// True when a forced flush at the current Dom revision
    /// has not happened yet (record 176 stale-tree retry).
    fn geometry_flush_stale(&self) -> bool {
        self.geometry_flush_revision != Some(self.dom.lock().unwrap().revision())
    }

    /// Clear every dirty flag (called by the tab thread after a
    /// re-layout has consumed them).
    pub fn clear_dirty(&mut self) {
        self.dom.lock().unwrap().clear_dirty();
    }

    /// Take the style-flush layout-pending flag (record 175):
    /// true when a flush consumed dirty bits style-only, so
    /// the tick relayout must rebuild in full.
    pub fn take_layout_pending_after_flush(&mut self) -> bool {
        std::mem::take(&mut self.layout_pending_after_flush)
    }

    /// Mark nodes dirty on the live `Dom` (Stage 8 Rec 9): a
    /// `:hover`/`:active`/`:focus` restyle marks the changed
    /// elements, so the next re-layout re-resolves their styles
    /// (the incremental path reads the dirty set from the
    /// snapshot). The tab thread owns this host; JS mutators mark
    /// dirty through their own path.
    pub fn mark_dirty(&mut self, ids: &[NodeId]) {
        let mut dom = self.dom.lock().unwrap();
        for &id in ids {
            dom.mark_dirty(id);
        }
    }

    /// First descendant element of `id` (inclusive) with this tag.
    fn find_tag(&self, dom: &Dom, id: DomKey, tag: &str) -> Option<DomKey> {
        if dom.tag(id) == Some(tag) {
            return Some(id);
        }
        for &child in dom.children(id) {
            if let Some(found) = self.find_tag(dom, child, tag) {
                return Some(found);
            }
        }
        None
    }

    /// True when `ancestor` is an ancestor of `node` (or `node`
    /// itself).
    fn is_ancestor_or_self(&self, dom: &Dom, ancestor: DomKey, node: DomKey) -> bool {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = dom.get(id).and_then(|n| n.parent);
        }
        false
    }

    /// Concatenated text of a subtree.
    fn subtree_text(&self, dom: &Dom, id: DomKey, out: &mut String) {
        if let Some(t) = dom.text(id) {
            out.push_str(t);
        }
        for &child in dom.children(id) {
            self.subtree_text(dom, child, out);
        }
    }

    /// Serialise one node (and its subtree) as HTML.
    fn serialise_node(&self, dom: &Dom, id: DomKey, out: &mut String) {
        let Some(node) = dom.get(id) else {
            return;
        };
        match &node.kind {
            // WHATWG §13.3: non-breaking spaces serialize as
            // `&nbsp;` in text. (Attribute values keep NBSP
            // literal — see `escape_attr` — so the replacement
            // lives here, not in `escape_text`.) Text inside a
            // raw-text element serializes verbatim — this is the
            // `innerHTML` path, where the text node is serialized
            // directly without going through the element arm
            // below.
            NodeKind::Text(data) => {
                let raw_parent = node
                    .parent
                    .and_then(|p| dom.tag(p))
                    .is_some_and(is_raw_text);
                if raw_parent {
                    out.push_str(data);
                } else {
                    out.push_str(&escape_text(data).replace('\u{a0}', "&nbsp;"));
                }
            }
            NodeKind::Comment(data) => {
                out.push_str("<!--");
                out.push_str(data);
                out.push_str("-->");
            }
            NodeKind::Element { tag } => {
                out.push('<');
                out.push_str(tag);
                for (name, value) in &node.attrs {
                    out.push(' ');
                    out.push_str(name);
                    out.push_str("=\"");
                    out.push_str(&escape_attr(value));
                    out.push('"');
                }
                if is_void(tag) {
                    out.push('>');
                } else {
                    out.push('>');
                    if is_raw_text(tag) {
                        // WHATWG §13.3: a raw-text element
                        // serializes as the raw text of the
                        // element — its descendant text nodes,
                        // concatenated verbatim. Escaping here
                        // would corrupt the round-trip
                        // (`<script>a<b</script>` would come back
                        // as the literal text `a&lt;b`).
                        self.subtree_text(dom, id, out);
                    } else {
                        for &child in dom.children(id) {
                            self.serialise_node(dom, child, out);
                        }
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
            }
            NodeKind::Document => {
                for &child in dom.children(id) {
                    self.serialise_node(dom, child, out);
                }
            }
            // WHATWG fix round 3: a template's `content` fragment
            // serialises as its children, exactly like a document
            // (no wrapper) — this is what `template.innerHTML`
            // reads.
            NodeKind::DocumentFragment => {
                for &child in dom.children(id) {
                    self.serialise_node(dom, child, out);
                }
            }
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => {
                // WHATWG §13.3: `PUBLIC "…"`, then ` "…"` for
                // the system id when a public id is present, or
                // `SYSTEM "…"` when only a system id is present.
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                if !public_id.is_empty() {
                    out.push_str(" PUBLIC \"");
                    out.push_str(public_id);
                    out.push('"');
                }
                if !system_id.is_empty() {
                    if public_id.is_empty() {
                        out.push_str(" SYSTEM \"");
                    } else {
                        out.push_str(" \"");
                    }
                    out.push_str(system_id);
                    out.push('"');
                }
                out.push('>');
            }
            NodeKind::ProcessingInstruction { target, data } => {
                out.push_str("<?");
                out.push_str(target);
                out.push(' ');
                out.push_str(data);
                out.push_str("?>");
            }
        }
    }

    /// Deep-clone a node from a fragment `Dom` into the live `Dom`,
    /// returning the new key. `<script>` elements are cloned like
    /// any other element — they are inert (never executed).
    /// The clone keeps its namespace — a fragment `<svg>` stays
    /// SVG, exactly like `clone_within` (live-DOM `cloneNode`):
    /// dropping it made an `insertAdjacentHTML`-injected svg an
    /// XHTML-namespace element, so layout took the generic block
    /// path and it laid out 416x0 instead of its 44x44
    /// width/height attributes (example.com's book icon never
    /// painted).
    fn clone_from(&mut self, dom: &mut Dom, frag: &Dom, id: NodeId) -> Option<DomKey> {
        let node = frag.get(id)?;
        let new_key = match &node.kind {
            NodeKind::Element { tag } => {
                dom.create_element_with_attrs_ns(tag, node.attrs.clone(), &node.ns)
            }
            NodeKind::Text(data) => dom.create_text(data),
            NodeKind::Comment(data) => dom.create_comment(data),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => dom.create_doctype(name, public_id, system_id),
            NodeKind::ProcessingInstruction { target, data } => dom.create_pi(target, data),
            NodeKind::Document => dom.create_document(),
            // WHATWG fix round 3: a template's `content` fragment
            // clones as a fragment, not a document.
            NodeKind::DocumentFragment => dom.create_document_fragment(),
        };
        // Record 180: fragment-parsed scripts are
        // already-started (HTML fragment parsing algorithm) —
        // innerHTML/insertAdjacentHTML scripts never execute,
        // even if JS later moves them or sets src/text.
        // createContextualFragment and post-parse
        // document.write explicitly un-mark theirs (their
        // spec paths reset already-started / are
        // parser-inserted into a live parse).
        if dom.tag(new_key) == Some("script") {
            self.started_scripts.insert(new_key);
        }
        let kids: Vec<NodeId> = frag.children(id).to_vec();
        for kid in kids {
            if let Some(cloned) = self.clone_from(dom, frag, kid) {
                dom.append_child(new_key, cloned);
            }
        }
        // WHATWG fix round 3: a template cloned from a fragment
        // keeps its contents — clone the fragment too and register
        // it on the new element, so `template.content` survives
        // `innerHTML` / `insertAdjacentHTML` round-trips.
        if let Some(contents) = frag.template_content(id)
            && let Some(cloned) = self.clone_from(dom, frag, contents)
        {
            dom.set_template_content(new_key, cloned);
        }
        // Declarative shadow roots parsed in the fragment move
        // with their host (this is adoption of the parsed tree,
        // not cloneNode — `clonable` does not gate it).
        if let Some(root) = frag.shadow_root(id)
            && let Some(options) = frag.shadow_options(root)
            && let Ok(new_root) = dom.attach_shadow_with_options(new_key, options)
        {
            for kid in frag.children(root).to_vec() {
                if let Some(cloned) = self.clone_from(dom, frag, kid) {
                    dom.append_child(new_root, cloned);
                }
            }
        }
        Some(new_key)
    }

    /// Replace (`replace = true`, `innerHTML`) or append
    /// (`replace = false`, post-parse `document.write`) `key`'s
    /// children with the fragment parsed from `html` in `key`'s
    /// context. Fragment `<script>` elements are inert.
    fn set_fragment(&mut self, dom: &mut Dom, key: DomKey, html: &str, replace: bool) -> bool {
        let context_tag = dom.tag(key).unwrap_or("div").to_string();
        self.set_fragment_ctx(dom, key, html, replace, &context_tag)
    }

    /// Like [`set_fragment`](Self::set_fragment), but with an
    /// explicit fragment context (the `template.innerHTML` setter
    /// parses in "template" context — the contents fragment has
    /// no tag of its own, so the context cannot be derived from
    /// the key).
    fn set_fragment_ctx(
        &mut self,
        dom: &mut Dom,
        key: DomKey,
        html: &str,
        replace: bool,
        context_tag: &str,
    ) -> bool {
        if dom.get(key).is_none() {
            return false;
        }
        let (frag, ctx) = parse_fragment(html, context_tag, None);
        let kids: Vec<NodeId> = frag.children(ctx).to_vec();
        // Observer record: clone first (detached — no records),
        // then land the whole run as one insertion / replace-all
        // record instead of one record per node.
        let cloned: Vec<NodeId> = kids
            .iter()
            .filter_map(|&kid| self.clone_from(dom, &frag, kid))
            .collect();
        if replace {
            dom.replace_all_children(key, &cloned);
        } else {
            dom.insert_nodes(key, None, &cloned);
        }
        dom.mark_dirty(key);
        true
    }

    /// Insert the fragment parsed from `html` (in the context of
    /// `context_key`) under `parent`, before `before` — or appended
    /// when `before` is `None`. The `insertAdjacentHTML` seam;
    /// shares the parse+clone path with `set_fragment`.
    fn insert_fragment(
        &mut self,
        dom: &mut Dom,
        context_key: DomKey,
        parent: DomKey,
        before: Option<DomKey>,
        html: &str,
    ) -> bool {
        if dom.get(context_key).is_none() || dom.get(parent).is_none() {
            return false;
        }
        let context_tag = dom.tag(context_key).unwrap_or("div").to_string();
        let (frag, ctx) = parse_fragment(html, &context_tag, None);
        let kids: Vec<NodeId> = frag.children(ctx).to_vec();
        let cloned: Vec<NodeId> = kids
            .iter()
            .filter_map(|&kid| self.clone_from(dom, &frag, kid))
            .collect();
        dom.insert_nodes(parent, before, &cloned);
        dom.mark_dirty(parent);
        true
    }

    /// Split a selector list on top-level commas (commas inside
    /// `:not(...)` / attribute values do not split).
    fn parse_selector_list(raw: &str) -> Vec<Selector> {
        // The stylesheet's own parser (one invalid complex
        // selector drops the whole list, per CSS Syntax L3).
        pluto_css::parse_selectors(raw)
    }
}

/// Round 2 (record 87): the index seed for one selector — its key
/// selector's id / class / type part, if it has one. Attribute,
/// pseudo-class, universal and pseudo-element keys have no index
/// and force a full walk (`None`).
fn seed_key_for(sel: &Selector) -> Option<SeedKey> {
    match sel.key_selector()? {
        SimpleSelector::Id(v) => Some(SeedKey::Id(v.clone())),
        SimpleSelector::Class(v) => Some(SeedKey::Class(v.clone())),
        SimpleSelector::Type(v) => Some(SeedKey::Tag(v.clone())),
        _ => None,
    }
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(s: &str) -> String {
    escape_text(s).replace('"', "&quot;")
}

fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Raw-text elements per WHATWG HTML §13.3 (fragment
/// serialization): their content serialises verbatim, never
/// escaped. Note `title` and `textarea` are RCDATA, not raw text
/// — their text is escaped like any other text node.
fn is_raw_text(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "plaintext"
    )
}

impl DomHost for BrowserDomHost {
    fn validate(&self, key: DomKey) -> bool {
        self.dom.lock().unwrap().get(key).is_some()
    }

    fn document_node(&self) -> Option<DomKey> {
        self.dom.lock().unwrap().root()
    }

    fn document_element(&self) -> Option<DomKey> {
        let dom = self.dom.lock().unwrap();
        let root = dom.root()?;
        self.find_tag(&dom, root, "html")
    }

    fn body(&self) -> Option<DomKey> {
        let dom = self.dom.lock().unwrap();
        let html = {
            let root = dom.root()?;
            self.find_tag(&dom, root, "html")?
        };
        self.find_tag(&dom, html, "body")
    }

    fn head(&self) -> Option<DomKey> {
        let dom = self.dom.lock().unwrap();
        let html = {
            let root = dom.root()?;
            self.find_tag(&dom, root, "html")?
        };
        self.find_tag(&dom, html, "head")
    }

    fn parent(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().get(key).and_then(|n| n.parent)
    }

    fn children(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.lock().unwrap().children(key).to_vec()
    }

    fn template_content(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().template_content(key)
    }

    fn attach_shadow(
        &mut self,
        key: DomKey,
        init: &ShadowInit,
    ) -> Result<DomKey, DomHostError> {
        let root = self
            .dom
            .lock()
            .unwrap()
            .attach_shadow_with_options(key, shadow_options_of(init))
            .map_err(|_| DomHostError::NotSupported)?;
        self.render_requested.set(true);
        Ok(root)
    }
    fn shadow_options(&self, key: DomKey) -> Option<ShadowInit> {
        self.dom
            .lock()
            .unwrap()
            .shadow_options(key)
            .map(|o| shadow_init_of(o))
    }
    fn assign_slot(
        &mut self,
        key: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        let result = self
            .dom
            .lock()
            .unwrap()
            .assign_slot(key, nodes)
            .map_err(|e| match e {
                pluto_html::AssignSlotError::NotSupported => {
                    DomHostError::NotSupported
                }
                pluto_html::AssignSlotError::NotFound => DomHostError::NotFound,
            });
        if result.is_ok() {
            self.render_requested.set(true);
        }
        result
    }
    fn shadow_root(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().shadow_root(key)
    }
    fn shadow_host(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().shadow_host(key)
    }
    fn shadow_mode(&self, key: DomKey) -> Option<String> {
        self.dom
            .lock()
            .unwrap()
            .shadow_mode(key)
            .map(|m| m.as_str().to_string())
    }
    fn is_shadow_root(&self, key: DomKey) -> bool {
        self.dom.lock().unwrap().is_shadow_root(key)
    }
    fn assigned_nodes(&self, key: DomKey, flatten: bool) -> Vec<DomKey> {
        self.dom
            .lock()
            .unwrap()
            .assigned_nodes_flattened(key, flatten)
    }
    fn assigned_slot(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().assigned_slot(key)
    }

    fn tag_name(&self, key: DomKey) -> Option<String> {
        self.dom.lock().unwrap().tag(key).map(|t| t.to_string())
    }

    fn node_type(&self, key: DomKey) -> Option<u16> {
        self.dom.lock().unwrap().get(key).map(|n| match &n.kind {
            NodeKind::Document => 9,
            // WHATWG fix round 3: a template's `content` fragment.
            NodeKind::DocumentFragment => 11,
            NodeKind::Element { .. } => 1,
            NodeKind::Text(_) => 3,
            NodeKind::Comment(_) => 8,
            NodeKind::Doctype { .. } => 10,
            NodeKind::ProcessingInstruction { .. } => 7,
        })
    }

    fn node_name(&self, key: DomKey) -> Option<String> {
        self.dom.lock().unwrap().get(key).map(|n| match &n.kind {
            NodeKind::Document => "#document".to_string(),
            // WHATWG fix round 3.
            NodeKind::DocumentFragment => "#document-fragment".to_string(),
            // Stage 15 (M7 Phase 1, Rec 1): nodeName is the
            // uppercase tag for HTML elements, but the qualified
            // name as-is for foreign elements (case matters in
            // SVG: `foreignObject`, not `FOREIGNOBJECT`).
            NodeKind::Element { tag } => {
                if n.ns.is_empty() {
                    tag.to_ascii_uppercase()
                } else {
                    tag.clone()
                }
            }
            NodeKind::Text(_) => "#text".to_string(),
            NodeKind::Comment(_) => "#comment".to_string(),
            NodeKind::Doctype { name, .. } => name.clone(),
            NodeKind::ProcessingInstruction { target, .. } => target.clone(),
        })
    }

    fn namespace_uri(&self, key: DomKey) -> Option<String> {
        self.dom
            .lock()
            .unwrap()
            .namespace(key)
            .map(|ns| ns.to_string())
    }

    fn get_element_by_id(&self, id: &str) -> Option<DomKey> {
        // Round 2 (record 87): the Dom's id index — O(1) instead
        // of a full-tree walk per call.
        self.dom.lock().unwrap().get_element_by_id(id)
    }

    fn named_elements(&self, known_revision: Option<u64>) -> (u64, Vec<(String, DomKey)>) {
        // Record 176: window named access, read off the Dom's
        // id/tag indexes and stamped with the revision. An
        // unchanged revision answers empty pairs — cloning
        // every id on every task sync was the slow path.
        let dom = self.dom.lock().unwrap();
        let revision = dom.revision();
        if known_revision == Some(revision) {
            return (revision, Vec::new());
        }
        (revision, dom.named_elements())
    }

    fn fonts_state(&self) -> (bool, Vec<(String, String)>) {
        self.fonts_state.clone()
    }

    fn text_content(&self, key: DomKey) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        dom.get(key)?;
        let mut out = String::new();
        self.subtree_text(&dom, key, &mut out);
        Some(out)
    }

    fn set_text_content(&mut self, key: DomKey, text: &str) -> bool {
        {
            let mut dom = self.dom.lock().unwrap();
            if dom.get(key).is_none() {
                return false;
            }
            // Observer record: textContent is the spec's
            // "replace all" — one childList record for the whole
            // swap, and an empty string leaves no text node.
            if text.is_empty() {
                dom.replace_all_children(key, &[]);
            } else {
                let text_node = dom.create_text(text);
                dom.replace_all_children(key, &[text_node]);
            }
            dom.mark_dirty(key);
        }
        self.render_requested.set(true);
        // CSP strict-dynamic record: inline text set on an
        // already-connected, not-yet-started JS-created script
        // prepares it.
        self.queue_dynamic_scripts_in_subtree(key);
        true
    }

    fn character_data(&self, key: DomKey) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        let node = dom.get(key)?;
        node.text()
            .or_else(|| node.comment())
            .map(|s| s.to_string())
    }

    fn set_character_data(&mut self, key: DomKey, data: &str) -> bool {
        let mut dom = self.dom.lock().unwrap();
        if !matches!(
            dom.get(key).map(|n| &n.kind),
            Some(NodeKind::Text(_)) | Some(NodeKind::Comment(_))
        ) {
            return false;
        }
        dom.set_text(key, data);
        dom.mark_dirty(key);
        self.render_requested.set(true);
        true
    }

    fn get_attribute(&self, key: DomKey, name: &str) -> Option<String> {
        self.dom
            .lock()
            .unwrap()
            .attr(key, name)
            .map(|s| s.to_string())
    }

    fn set_attribute(&mut self, key: DomKey, name: &str, value: &str) -> bool {
        {
            let mut dom = self.dom.lock().unwrap();
            if dom.get(key).is_none() {
                return false;
            }
            dom.set_attribute(key, name, value);
            dom.mark_dirty(key);
        }
        self.render_requested.set(true);
        // CSP strict-dynamic record: `script.src = …` on an
        // already-connected, not-yet-started JS-created script
        // prepares it (the append-then-src pattern).
        if name.eq_ignore_ascii_case("src") {
            self.queue_dynamic_scripts_in_subtree(key);
        }
        true
    }

    fn remove_attribute(&mut self, key: DomKey, name: &str) -> bool {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(key).is_none() {
            return false;
        }
        dom.remove_attribute(key, name);
        dom.mark_dirty(key);
        self.render_requested.set(true);
        true
    }

    fn has_attribute(&self, key: DomKey, name: &str) -> bool {
        self.dom.lock().unwrap().attr(key, name).is_some()
    }

    fn title(&self) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        let head = {
            let root = dom.root()?;
            let html = self.find_tag(&dom, root, "html")?;
            self.find_tag(&dom, html, "head")?
        };
        let title = self.find_tag(&dom, head, "title")?;
        let mut out = String::new();
        self.subtree_text(&dom, title, &mut out);
        Some(out)
    }

    fn set_title(&mut self, title: &str) -> bool {
        let mut dom = self.dom.lock().unwrap();
        let head = {
            let Some(root) = dom.root() else {
                return false;
            };
            let Some(html) = self.find_tag(&dom, root, "html") else {
                return false;
            };
            let Some(head) = self.find_tag(&dom, html, "head") else {
                return false;
            };
            head
        };
        let title_el = match self.find_tag(&dom, head, "title") {
            Some(t) => t,
            None => {
                let t = dom.create_element("title");
                dom.append_child(head, t);
                t
            }
        };
        let old: Vec<NodeId> = dom.children(title_el).to_vec();
        for child in old {
            dom.remove_from_parent(child);
        }
        let text_node = dom.create_text(title);
        dom.append_child(title_el, text_node);
        dom.mark_dirty(title_el);
        self.render_requested.set(true);
        true
    }

    fn create_element(&mut self, tag: &str) -> Option<DomKey> {
        let mut dom = self.dom.lock().unwrap();
        let key = dom.create_element(tag);
        // CSP strict-dynamic record: a JS-created <script>
        // prepares when inserted into the document.
        if tag.eq_ignore_ascii_case("script") {
            self.js_created_scripts.insert(key);
        }
        // WHATWG fix round 3: a script-created <template> gets
        // an (empty) content fragment at birth, like a parsed one,
        // so `template.content` is never null on it.
        if tag.eq_ignore_ascii_case("template") {
            let contents = dom.create_document_fragment();
            dom.set_template_content(key, contents);
        }
        Some(key)
    }

    fn create_element_ns(&mut self, namespace: &str, tag: &str) -> Option<DomKey> {
        let mut dom = self.dom.lock().unwrap();
        let key = dom.create_element_ns(namespace, tag);
        // CSP strict-dynamic record: only an HTML <script>
        // prepares on insertion (an SVG script is inert).
        if tag.eq_ignore_ascii_case("script")
            && (namespace.is_empty()
                || namespace == "http://www.w3.org/1999/xhtml")
        {
            self.js_created_scripts.insert(key);
        }
        // As above — but only for a real HTML <template>: a
        // foreign element merely named "template" is not one.
        if tag.eq_ignore_ascii_case("template") && namespace.is_empty() {
            let contents = dom.create_document_fragment();
            dom.set_template_content(key, contents);
        }
        Some(key)
    }

    fn create_document_fragment(&mut self) -> Option<DomKey> {
        Some(self.dom.lock().unwrap().create_document_fragment())
    }

    fn create_html_document(&mut self, title: Option<&str>) -> Option<DomKey> {
        Some(build_html_document(&mut self.dom.lock().unwrap(), title))
    }

    fn eval_allowed(&self) -> bool {
        // Record 124 (M10 Rec 2): a sandboxed document without
        // `allow-scripts` cannot `eval()` either — `eval()` is
        // script execution, and the sandbox blocks all of it.
        if !self.sandbox_allows("allow-scripts") {
            return false;
        }
        let policies = self.csp.lock().unwrap();
        pluto_net::csp::eval_allowed(&policies, &Origin::from_url(&self.base_url))
    }

    fn create_text_node(&mut self, data: &str) -> Option<DomKey> {
        Some(self.dom.lock().unwrap().create_text(data))
    }

    fn create_comment(&mut self, data: &str) -> Option<DomKey> {
        Some(self.dom.lock().unwrap().create_comment(data))
    }

    fn create_processing_instruction(&mut self, target: &str, data: &str) -> Option<DomKey> {
        Some(self.dom.lock().unwrap().create_pi(target, data))
    }

    fn append_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if child == parent || self.is_ancestor_or_self(&dom, child, parent) {
            return Err(DomHostError::Hierarchy);
        }
        if matches!(
            dom.get(child).map(|n| &n.kind),
            Some(NodeKind::Document) | Some(NodeKind::Doctype { .. })
        ) {
            return Err(DomHostError::Hierarchy);
        }
        // WHATWG fix round 3 (DOM "insert" steps): appending a
        // DocumentFragment moves its children in order — the
        // fragment itself is never a child of anything. This is
        // the template stamp-out path (`out.appendChild(
        // template.content.cloneNode(true))`).
        if matches!(
            dom.get(child).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            let kids: Vec<NodeId> = dom.children(child).to_vec();
            // Record 179: fragment children bypassed the
            // hierarchy check — a fragment holding an ancestor
            // of `parent` created a DOM cycle and layout
            // recursed until the stack overflowed.
            for &kid in &kids {
                if kid == parent || self.is_ancestor_or_self(&dom, kid, parent) {
                    return Err(DomHostError::Hierarchy);
                }
            }
            dom.insert_nodes(parent, None, &kids);
            dom.mark_dirty(parent);
            self.render_requested.set(true);
            drop(dom);
            // CSP strict-dynamic record: JS-created scripts in
            // the inserted fragment prepare now.
            for kid in kids {
                self.queue_dynamic_scripts_in_subtree(kid);
            }
            return Ok(());
        }
        dom.append_child(parent, child);
        dom.mark_dirty(parent);
        self.render_requested.set(true);
        drop(dom);
        self.queue_dynamic_scripts_in_subtree(child);
        Ok(())
    }

    fn insert_before(
        &mut self,
        parent: DomKey,
        child: DomKey,
        sibling: Option<DomKey>,
    ) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if child == parent || self.is_ancestor_or_self(&dom, child, parent) {
            return Err(DomHostError::Hierarchy);
        }
        // WHATWG fix round 3: as in `append_child`, inserting a
        // fragment inserts its children, in order.
        let is_fragment = matches!(
            dom.get(child).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        );
        let inserted: Vec<DomKey> = match sibling {
            None => {
                let inserted = if is_fragment {
                    let kids: Vec<NodeId> = dom.children(child).to_vec();
                    for &kid in &kids {
                        if kid == parent || self.is_ancestor_or_self(&dom, kid, parent) {
                            return Err(DomHostError::Hierarchy);
                        }
                    }
                    dom.insert_nodes(parent, None, &kids);
                    kids
                } else {
                    dom.append_child(parent, child);
                    vec![child]
                };
                dom.mark_dirty(parent);
                self.render_requested.set(true);
                inserted
            }
            Some(sib) => {
                if dom.get(sib).is_none() {
                    return Err(DomHostError::StaleKey);
                }
                if !dom.children(parent).contains(&sib) {
                    return Err(DomHostError::NotFound);
                }
                let inserted = if is_fragment {
                    let kids: Vec<NodeId> = dom.children(child).to_vec();
                    for &kid in &kids {
                        if kid == parent || self.is_ancestor_or_self(&dom, kid, parent) {
                            return Err(DomHostError::Hierarchy);
                        }
                    }
                    dom.insert_nodes(parent, Some(sib), &kids);
                    kids
                } else {
                    dom.insert_before(parent, sib, child);
                    vec![child]
                };
                dom.mark_dirty(parent);
                self.render_requested.set(true);
                inserted
            }
        };
        drop(dom);
        // CSP strict-dynamic record: JS-created scripts in the
        // inserted subtree prepare now.
        for node in inserted {
            self.queue_dynamic_scripts_in_subtree(node);
        }
        Ok(())
    }

    fn remove_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if dom.get(child).and_then(|n| n.parent) != Some(parent) {
            return Err(DomHostError::NotFound);
        }
        dom.remove_child(parent, child);
        dom.mark_dirty(parent);
        self.render_requested.set(true);
        Ok(())
    }

    fn replace_child(
        &mut self,
        parent: DomKey,
        old: DomKey,
        new: DomKey,
    ) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || dom.get(old).is_none() || dom.get(new).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if dom.get(old).and_then(|n| n.parent) != Some(parent) {
            return Err(DomHostError::NotFound);
        }
        if new == parent || self.is_ancestor_or_self(&dom, new, parent) {
            return Err(DomHostError::Hierarchy);
        }
        dom.replace_child(parent, old, new);
        dom.mark_dirty(parent);
        self.render_requested.set(true);
        drop(dom);
        // CSP strict-dynamic record: JS-created scripts in the
        // inserted subtree prepare now.
        self.queue_dynamic_scripts_in_subtree(new);
        Ok(())
    }

    fn insert_nodes(
        &mut self,
        parent: DomKey,
        before: Option<DomKey>,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || nodes.iter().any(|&n| dom.get(n).is_none()) {
            return Err(DomHostError::StaleKey);
        }
        if let Some(sib) = before
            && !dom.children(parent).contains(&sib)
        {
            return Err(DomHostError::NotFound);
        }
        // Expand fragments, validating the whole run before any
        // mutation (observer record: one coalesced insertion).
        let mut expanded: Vec<NodeId> = Vec::new();
        for &node in nodes {
            if matches!(
                dom.get(node).map(|n| &n.kind),
                Some(NodeKind::DocumentFragment)
            ) {
                expanded.extend(dom.children(node).iter().copied());
            } else {
                expanded.push(node);
            }
        }
        for &node in &expanded {
            if node == parent
                || self.is_ancestor_or_self(&dom, node, parent)
                || matches!(
                    dom.get(node).map(|n| &n.kind),
                    Some(NodeKind::Document) | Some(NodeKind::Doctype { .. })
                )
            {
                return Err(DomHostError::Hierarchy);
            }
        }
        dom.insert_nodes(parent, before, &expanded);
        dom.mark_dirty(parent);
        self.render_requested.set(true);
        drop(dom);
        for node in expanded {
            self.queue_dynamic_scripts_in_subtree(node);
        }
        Ok(())
    }

    fn replace_all_children(
        &mut self,
        parent: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(parent).is_none() || nodes.iter().any(|&n| dom.get(n).is_none()) {
            return Err(DomHostError::StaleKey);
        }
        let mut expanded: Vec<NodeId> = Vec::new();
        for &node in nodes {
            if matches!(
                dom.get(node).map(|n| &n.kind),
                Some(NodeKind::DocumentFragment)
            ) {
                expanded.extend(dom.children(node).iter().copied());
            } else {
                expanded.push(node);
            }
        }
        for &node in &expanded {
            if node == parent
                || self.is_ancestor_or_self(&dom, node, parent)
                || matches!(
                    dom.get(node).map(|n| &n.kind),
                    Some(NodeKind::Document) | Some(NodeKind::Doctype { .. })
                )
            {
                return Err(DomHostError::Hierarchy);
            }
        }
        dom.replace_all_children(parent, &expanded);
        dom.mark_dirty(parent);
        self.render_requested.set(true);
        drop(dom);
        for node in expanded {
            self.queue_dynamic_scripts_in_subtree(node);
        }
        Ok(())
    }

    fn request_restlye_and_layout(&mut self, key: DomKey) {
        // The `Dom` mutators already set the Double Dirty Bits; this
        // call is the explicit render request (plus a belt-and-braces
        // `mark_dirty`, which also covers mutations made while the
        // parser's `suppress_records` privilege was on).
        self.dom.lock().unwrap().mark_dirty(key);
        self.render_requested.set(true);
    }

    fn query_selector(&self, scope: DomKey, selector: &str) -> Option<DomKey> {
        self.query_selector_all(scope, selector).into_iter().next()
    }

    fn query_selector_all(&self, scope: DomKey, selector: &str) -> Vec<DomKey> {
        let dom = self.dom.lock().unwrap();
        if dom.get(scope).is_none() {
            return Vec::new();
        }
        // Round 2 (record 87): a repeat query at the same tree
        // revision is a cache hit — no walk, no matching.
        let revision = dom.revision();
        if let Some(cached) = self
            .query_cache
            .lock()
            .unwrap()
            .get(scope, selector, revision)
        {
            return cached;
        }
        let selectors = Self::parse_selector_list(selector);
        let mut out = Vec::new();
        if selectors.is_empty() {
            return out;
        }
        let state = ElementState::default();
        // Seed from the Dom's indexes when every selector in the
        // list has a seedable key (id / class / type) and the
        // union stays under the cap; otherwise walk the scope
        // subtree as before. Seeding only narrows the candidate
        // set — the full matcher still decides every node.
        let keys: Option<Vec<SeedKey>> = selectors.iter().map(seed_key_for).collect();
        let seeded = keys
            .as_ref()
            .and_then(|keys| dom.seed_candidates(scope, keys));
        let candidates: Vec<DomKey> = match seeded {
            Some(cands) => cands,
            None => {
                let mut stack = vec![scope];
                let mut order: Vec<DomKey> = Vec::new();
                while let Some(node) = stack.pop() {
                    order.push(node);
                    stack.extend(dom.children(node).iter().rev());
                }
                order
            }
        };
        for node in candidates {
            if !matches!(
                dom.get(node).map(|n| &n.kind),
                Some(NodeKind::Element { .. })
            ) {
                continue;
            }
            if selectors
                .iter()
                .any(|s| selector_matches(&dom, node, s, &state))
            {
                out.push(node);
            }
        }
        self.query_cache
            .lock()
            .unwrap()
            .put(scope, selector, revision, out.clone());
        out
    }

    fn inner_html(&self, key: DomKey) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        dom.get(key)?;
        // WHATWG fix round 3 (HTML §4.12.3): a <template>'s
        // innerHTML is its *contents'* markup — the element
        // itself has no children in the main tree.
        let target = if dom
            .tag(key)
            .is_some_and(|t| t.eq_ignore_ascii_case("template"))
        {
            dom.template_content(key).unwrap_or(key)
        } else {
            key
        };
        let mut out = String::new();
        for &child in dom.children(target) {
            self.serialise_node(&dom, child, &mut out);
        }
        Some(out)
    }

    fn set_inner_html(&mut self, key: DomKey, html: &str) -> bool {
        // WHATWG fix round 3 (HTML §4.12.3): setting a
        // <template>'s innerHTML replaces its *contents'* children
        // (parsed in template context), not the element's.
        let target_is_template = {
            let dom = self.dom.lock().unwrap();
            dom.tag(key)
                .is_some_and(|t| t.eq_ignore_ascii_case("template"))
                && dom.template_content(key).is_some()
        };
        let dom_arc = Arc::clone(&self.dom);
        let mut dom = dom_arc.lock().unwrap();
        let ok = if target_is_template {
            let contents = dom.template_content(key).unwrap();
            self.set_fragment_ctx(&mut dom, contents, html, true, "template")
        } else {
            self.set_fragment(&mut dom, key, html, true)
        };
        if ok {
            self.render_requested.set(true);
        }
        ok
    }

    fn insert_adjacent_html(&mut self, key: DomKey, position: &str, html: &str) -> bool {
        let dom_arc = Arc::clone(&self.dom);
        let mut dom = dom_arc.lock().unwrap();
        if dom.get(key).is_none() {
            return false;
        }
        // Resolve (parent, before, context) — same geometry as the
        // test host: `beforebegin` / `afterend` anchor on the
        // parent, `afterbegin` / `beforeend` on `key` itself. A
        // `beforebegin` / `afterend` on an element with no parent
        // is a spec no-op (returns true).
        let (parent, before, context) = match position {
            "beforebegin" => match dom.get(key).and_then(|n| n.parent) {
                Some(p) => (p, Some(key), p),
                None => return true,
            },
            "afterbegin" => {
                let first = dom.children(key).first().copied();
                (key, first, key)
            }
            "beforeend" => (key, None, key),
            "afterend" => match dom.get(key).and_then(|n| n.parent) {
                Some(p) => {
                    let sibs = dom.children(p);
                    let next = sibs
                        .iter()
                        .position(|&c| c == key)
                        .and_then(|i| sibs.get(i + 1).copied());
                    (p, next, p)
                }
                None => return true,
            },
            _ => return false,
        };
        let ok = self.insert_fragment(&mut dom, context, parent, before, html);
        if ok {
            self.render_requested.set(true);
        }
        ok
    }

    fn parse_contextual_fragment(&mut self, context: DomKey, html: &str) -> Option<DomKey> {
        let dom_arc = Arc::clone(&self.dom);
        let mut dom = dom_arc.lock().unwrap();
        dom.get(context)?;
        let context_key = if dom.tag(context).is_some() {
            context
        } else {
            dom.get(context).and_then(|n| n.parent).unwrap_or(context)
        };
        let context_tag = dom.tag(context_key).unwrap_or("div").to_string();
        let (frag_dom, ctx) = parse_fragment(html, &context_tag, None);
        let kids: Vec<NodeId> = frag_dom.children(ctx).to_vec();
        let cloned: Vec<NodeId> = kids
            .iter()
            .filter_map(|&kid| self.clone_from(&mut dom, &frag_dom, kid))
            .collect();
        let fragment = dom.create_document_fragment();
        for kid in &cloned {
            dom.append_child(fragment, *kid);
        }
        // Record 180: createContextualFragment resets
        // already-started on its scripts and they are
        // non-parser-inserted — insertion prepares them with
        // the inserter's strict-dynamic trust, unlike
        // innerHTML scripts which stay inert forever.
        let mut stack: Vec<NodeId> = cloned;
        while let Some(node) = stack.pop() {
            if dom.tag(node) == Some("script") {
                self.started_scripts.remove(&node);
                self.js_created_scripts.insert(node);
            }
            stack.extend(dom.children(node).iter().copied());
        }
        Some(fragment)
    }

    fn document_write(&mut self, text: &str) -> bool {
        // While a parser is active, the markup goes through its
        // insertion point (the parser agent's `DocumentWriter` +
        // tokenizer splice) — never appended to the finished
        // document.
        if let Some(parser) = self.parser.clone() {
            let outcome = parser.borrow_mut().document_write(text);
            return match outcome {
                Ok(pluto_html::WriteOutcome::Inserted) => {
                    self.render_requested.set(true);
                    true
                }
                // No active parser / implicit-open: fall through to
                // the post-parse path below.
                Ok(pluto_html::WriteOutcome::ImplicitOpen) => self.write_after_parse(text),
                Ok(pluto_html::WriteOutcome::IgnoredAborted) => false,
                Err(_) => false,
            };
        }
        self.write_after_parse(text)
    }

    fn document_open(&mut self) -> bool {
        if let Some(parser) = self.parser.clone() {
            return match parser.borrow_mut().document_open() {
                Ok(pluto_html::OpenOutcome::Opened) => {
                    // The document is replaced: clear it; later
                    // writes take the post-parse path.
                    self.clear_document();
                    self.implicit_open_done = true;
                    self.render_requested.set(true);
                    true
                }
                Ok(pluto_html::OpenOutcome::IgnoredDuringParse) => false,
                Err(_) => false,
            };
        }
        self.clear_document();
        self.implicit_open_done = true;
        self.render_requested.set(true);
        true
    }

    fn document_close(&mut self) -> bool {
        if let Some(parser) = self.parser.clone() {
            return match parser.borrow_mut().document_close() {
                Ok(pluto_html::CloseOutcome::Closed) => {
                    // The script-created parser is done; later
                    // writes take the post-parse path.
                    self.parser = None;
                    true
                }
                Ok(_) => false,
                Err(_) => false,
            };
        }
        true
    }

    fn style_text(&self, key: DomKey) -> Option<String> {
        self.dom
            .lock()
            .unwrap()
            .attr(key, "style")
            .map(|s| s.to_string())
    }

    fn set_style_text(&mut self, key: DomKey, css: &str) -> bool {
        let mut dom = self.dom.lock().unwrap();
        if dom.get(key).is_none() {
            return false;
        }
        dom.set_attribute(key, "style", css);
        dom.mark_dirty(key);
        self.render_requested.set(true);
        true
    }

    fn svg_geometry(
        &mut self,
        key: DomKey,
    ) -> Option<(Geometry, Option<f64>)> {
        if !self.validate(key) {
            return None;
        }
        // Record 182: computed from the live DOM with
        // presentation-attribute fallbacks (the layout actor
        // owns resolved styles; CSS-styled SVG text lengths
        // here use attribute/default fonts — documented).
        let dom = self.dom.lock().unwrap();
        let styles = Default::default();
        let bbox =
            pluto_paint::svg::svg_element_bbox(&dom, key, &styles, self.viewport)?;
        let length =
            pluto_paint::svg::svg_text_length(&dom, key, &styles, self.viewport)
                .map(|v| v as f64);
        Some((
            Geometry {
                x: bbox[0] as f64,
                y: bbox[1] as f64,
                width: bbox[2] as f64,
                height: bbox[3] as f64,
            },
            length,
        ))
    }

    fn geometry(&mut self, key: DomKey) -> Option<Geometry> {
        if !self.validate(key) {
            return None;
        }
        // Write path is lazy (dirty bits only); a geometry read is
        // the sanctioned forced flush. If anything is dirty, the
        // actor rebuilds from the live document first (full
        // re-layout in M4 — dirty-subtree layout is Stage 8; the
        // dirty bits are populated correctly so Stage 8 can trust
        // them). Otherwise the actor answers from its retained tree.
        let dirty = self.dom_is_dirty();
        let (tx, rx) = mpsc::channel();
        if dirty {
            self.forced_flushes += 1;
            // Stage 12 Rec 11: the host count routes into the
            // process-wide perf counters too, so the perf summary
            // prints the flush count (the field existed, but
            // nothing outside perf.rs ever wrote it). The clean
            // path below never flushes — it is answered from the
            // retained tree — so `flushes_found_nothing_dirty`
            // stays 0 by design: a flush that found nothing dirty
            // cannot happen through this host.
            if let Ok(mut counters) = perf::global().lock() {
                counters.forced_flushes += 1;
            }
            let document = self.current_document();
            if self
                .layout_tx
                .send(LayoutJob::FlushGeometry {
                    document: Box::new(document),
                    viewport: self.viewport,
                    state: self.element_state.clone(),
                    id: key,
                    reply: tx,
                })
                .is_err()
            {
                return None;
            }
        } else if self
            .layout_tx
            .send(LayoutJob::Geometry { id: key, reply: tx })
            .is_err()
        {
            return None;
        }
        // The dirty bits stay set: the flush only answers the
        // geometry question — the tab thread's frame tick still
        // re-lays out and submits a fresh display list, and clears
        // the bits then.
        let answer = rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten();
        if answer.is_some() || dirty {
            if dirty {
                self.geometry_flush_revision = Some(self.dom.lock().unwrap().revision());
            }
            return answer;
        }
        // Record 176: a clean read with no box may be a stale
        // retained tree (it can predate the parse — parser
        // insertions mark nothing dirty), not a boxless
        // element. Flush once per revision and retry; a
        // genuinely boxless element (`display: none`) still
        // answers `None`, just after one flush.
        if !self.geometry_flush_stale() {
            return None;
        }
        self.flush_geometry_tree(true)?;
        let (tx, rx) = mpsc::channel();
        if self
            .layout_tx
            .send(LayoutJob::Geometry { id: key, reply: tx })
            .is_err()
        {
            return None;
        }
        rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten()
    }

    /// Hit-test a point in page coordinates (record 129):
    /// same forced-flush contract as [`DomHost::geometry`] — a
    /// dirty DOM flushes first (a `FlushGeometry` on the
    /// document node; only the flush side effect is used, the
    /// geometry reply is dropped) — then the actor answers from
    /// its retained tree.
    fn hit_test(&mut self, x: f32, y: f32) -> Option<DomKey> {
        self.flush_for_hit_test()?;
        let answer = self.hit_test_once(x, y);
        if answer.is_some() || !self.geometry_flush_stale() {
            return answer;
        }
        // Record 176: same stale-retained-tree retry as
        // `geometry` — a null hit on a laid-out page is the
        // tree predating the parse, not empty space.
        self.flush_geometry_tree(true)?;
        self.hit_test_once(x, y)
    }

    /// Every element at the point, topmost-first (record 129):
    /// same forced-flush contract as [`DomHost::hit_test`].
    fn hit_test_all(&mut self, x: f32, y: f32) -> Vec<DomKey> {
        if self.flush_for_hit_test().is_none() {
            return Vec::new();
        }
        let (tx, rx) = mpsc::channel();
        if self
            .layout_tx
            .send(LayoutJob::HitTestAllSync { x, y, reply: tx })
            .is_err()
        {
            return Vec::new();
        }
        rx.recv_timeout(GEOMETRY_TIMEOUT).ok().unwrap_or_default()
    }

    /// Resolve a drag selection's anchor/focus page points to DOM
    /// boundaries (Record 109 resume): the same forced-flush
    /// contract as [`DomHost::geometry`] — a dirty DOM flushes
    /// first (a `FlushGeometry` on the document node; only the
    /// flush side effect is used, the geometry reply is dropped),
    /// then the actor answers from its retained tree. The tab
    /// installs the result as the JS `Selection` on pointer-up.
    fn selection_boundaries(
        &mut self,
        anchor: (f64, f64),
        focus: (f64, f64),
    ) -> Option<((DomKey, u32), (DomKey, u32))> {
        if self.dom_is_dirty() {
            self.forced_flushes += 1;
            if let Ok(mut counters) = perf::global().lock() {
                counters.forced_flushes += 1;
            }
            let doc_id = self.document_node()?;
            let (flush_tx, flush_rx) = mpsc::channel();
            let document = Box::new(self.current_document());
            if self
                .layout_tx
                .send(LayoutJob::FlushGeometry {
                    document,
                    viewport: self.viewport,
                    state: self.element_state.clone(),
                    id: doc_id,
                    reply: flush_tx,
                })
                .is_err()
            {
                return None;
            }
            // Wait for the flush to land (the reply itself is
            // dropped — the boundaries come from the fresh
            // retained tree below).
            let _ = flush_rx.recv_timeout(GEOMETRY_TIMEOUT);
        }
        let (tx, rx) = mpsc::channel();
        if self
            .layout_tx
            .send(LayoutJob::SelectionBoundaries {
                anchor: (anchor.0 as f32, anchor.1 as f32),
                focus: (focus.0 as f32, focus.1 as f32),
                reply: tx,
            })
            .is_err()
        {
            return None;
        }
        rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten()
    }

    /// Full CSSOM layout metrics (record 102): the same forced-flush
    /// contract as [`DomHost::geometry`], answered by the layout
    /// actor's retained tree (`LayoutTree::box_metrics`). A scroll
    /// offset queued earlier in this script turn (see
    /// [`BrowserDomHost::set_scroll_offset`]) overlays the retained
    /// value, so a getter after a setter reads the new value.
    fn box_metrics(&mut self, key: DomKey) -> Option<BoxMetrics> {
        if !self.validate(key) {
            return None;
        }
        let dirty = self.dom_is_dirty();
        let (tx, rx) = mpsc::channel();
        if dirty {
            self.forced_flushes += 1;
            if let Ok(mut counters) = perf::global().lock() {
                counters.forced_flushes += 1;
            }
            let document = self.current_document();
            if self
                .layout_tx
                .send(LayoutJob::FlushBoxMetrics {
                    document: Box::new(document),
                    viewport: self.viewport,
                    state: self.element_state.clone(),
                    id: key,
                    reply: tx,
                })
                .is_err()
            {
                return None;
            }
        } else if self
            .layout_tx
            .send(LayoutJob::BoxMetrics { id: key, reply: tx })
            .is_err()
        {
            return None;
        }
        let answer = rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten();
        let mut m = match answer {
            Some(m) => {
                if dirty {
                    self.geometry_flush_revision = Some(self.dom.lock().unwrap().revision());
                }
                m
            }
            None if !dirty && self.geometry_flush_stale() => {
                // Record 176 stale-retained-tree retry, as in
                // `geometry`.
                self.flush_geometry_tree(true)?;
                let (tx, rx) = mpsc::channel();
                if self
                    .layout_tx
                    .send(LayoutJob::BoxMetrics { id: key, reply: tx })
                    .is_err()
                {
                    return None;
                }
                rx.recv_timeout(GEOMETRY_TIMEOUT).ok().flatten()?
            }
            None => return None,
        };
        if self.document_element() == Some(key) {
            if let Some((x, y)) = self.viewport_scroll_overlay {
                m.scroll_left = x as f64;
                m.scroll_top = y as f64;
            }
        } else if let Some((x, y)) = self.scroll_overlay.get(&key) {
            m.scroll_left = *x as f64;
            m.scroll_top = *y as f64;
        }
        Some(m)
    }

    /// Record a container scroll for the tab thread (record 102):
    /// `scrollTop` / `scrollLeft` setters and `Element.scrollTo`.
    /// Last write per element wins; the overlay makes the getter
    /// read the queued value until the drain applies it.
    fn set_scroll_offset(&mut self, key: DomKey, x: f64, y: f64) -> bool {
        if !self.validate(key) {
            return false;
        }
        self.pending_scrolls.retain(|(k, _, _)| *k != key);
        self.pending_scrolls.push((key, x as f32, y as f32));
        self.scroll_overlay.insert(key, (x as f32, y as f32));
        true
    }

    /// Record a viewport scroll for the tab thread (record 102):
    /// `window.scrollTo` / `scrollBy`, `scrollIntoView` reaching
    /// the viewport. Last request wins; the overlay makes
    /// `documentElement.scrollTop` read the queued value.
    fn request_viewport_scroll(&mut self, x: f64, y: f64) {
        self.pending_viewport_scroll = Some((x as f32, y as f32));
        self.viewport_scroll_overlay = Some((x as f32, y as f32));
    }

    fn forced_flush_count(&self) -> u64 {
        self.forced_flushes
    }

    fn report_error(&self, message: &str) {
        if let Ok(mut errors) = self.errors.lock() {
            errors.push(message.to_string());
        }
        eprintln!("[pluto] js error: {message}");
    }

    // Stage 12 Rec 7: the binding-batch host hooks. The defaults
    // ("not present") are a missing feature here, so the
    // production host overrides all five.
    fn document_url(&self) -> Option<String> {
        if self.base_url.is_empty() {
            None
        } else {
            Some(self.base_url.clone())
        }
    }

    /// Record 106: the effective base URL, computed from the live
    /// DOM on every call — the first `<base href>` in tree order,
    /// resolved against the document URL. Lazy on purpose: a
    /// fragment navigation keeps the DOM (and its base), a
    /// `pushState` moves the document URL the base resolves
    /// against, and a script-inserted `<base>` takes effect on
    /// the next resolution — none of which a stored value would
    /// track without an update at every one of those sites.
    fn effective_base_url(&self) -> Option<String> {
        if self.base_url.is_empty() {
            return None;
        }
        let fallback = self.resolution_base_url.as_deref().unwrap_or(&self.base_url);
        let dom = self.dom.lock().unwrap();
        Some(pluto_html::effective_base_url(&dom, fallback))
    }

    fn request_navigation(&mut self, url: &str, replace: bool) {
        // Recorded, not performed: the realm never navigates
        // itself — the tab thread drains this after the JS run
        // and drives `start_navigation` (which also resets the
        // realm, so a navigation requested mid-script cannot
        // re-enter the running realm).
        self.pending_navigation = Some((url.to_string(), replace));
    }

    fn set_document_url(&mut self, url: &str) {
        // `pushState` / `replaceState` (Stage 16 Phase 3, Rec 8):
        // the realm updates its document URL in place — no fetch,
        // no navigation — and the shell-side half goes out as
        // `HistoryPush` / `HistoryReplace` on the next tick drain.
        self.base_url = url.to_string();
    }
    fn document_origin(&self) -> Option<String> { Some(self.origin().serialize()) }
    fn set_document_origin(&mut self, origin: Option<String>) { self.document_origin_override = origin; }
    fn set_resolution_base_url(&mut self, url: Option<String>) { self.resolution_base_url = url; }
    fn set_frame_sandbox(&mut self, sandboxed: bool, tokens: Vec<String>) { self.set_frame_sandbox_tokens(sandboxed, tokens); }
    fn frame_sandbox_allows(&self, token: &str) -> bool { !self.frame_sandboxed || self.frame_sandbox_tokens.iter().any(|t| t == token) }

    fn request_history_push(&mut self, url: &str, state_json: Option<&str>) {
        self.pending_history_push
            .push((url.to_string(), state_json.map(|s| s.to_string())));
    }

    fn request_history_replace(&mut self, url: &str, state_json: Option<&str>) {
        self.pending_history_replace
            .push((url.to_string(), state_json.map(|s| s.to_string())));
    }

    fn request_history_traversal(&mut self, delta: i32) {
        self.pending_history_traversal.push(delta);
    }

    // --- Record 107: `window.open` / `window.close` /
    // --- `window.name` / `window.opener` / cross-tab `postMessage` ---

    fn request_window_open(
        &mut self,
        url: &str,
        target: &str,
        noopener: bool,
        noreferrer: bool,
    ) -> u64 {
        let open_id = self.next_open_id;
        self.next_open_id += 1;
        self.pending_window_opens.push(WindowOpenRequest {
            open_id,
            url: url.to_string(),
            target: target.to_string(),
            noopener,
            noreferrer,
        });
        open_id
    }

    fn take_pending_window_opens(&mut self) -> Vec<WindowOpenRequest> {
        std::mem::take(&mut self.pending_window_opens)
    }

    fn resolve_window_open(&mut self, open_id: u64, tab_id: u64) {
        self.open_resolutions.insert(open_id, tab_id);
        // Flush anything the page did on the proxy before the
        // shell answered: a queued close, then queued messages,
        // in call order. They join the regular pending queues,
        // so the next tick drain forwards them.
        if self.open_close_pending.remove(&open_id) {
            self.pending_window_closes.push(Some(tab_id));
        }
        let mut kept = Vec::new();
        for (oid, data_json, target_origin, source_origin) in
            std::mem::take(&mut self.open_message_pending)
        {
            if oid == open_id {
                self.pending_cross_tab
                    .push((tab_id, data_json, target_origin, source_origin));
            } else {
                kept.push((oid, data_json, target_origin, source_origin));
            }
        }
        self.open_message_pending = kept;
    }

    fn open_tab_id(&self, open_id: u64) -> Option<u64> {
        self.open_resolutions.get(&open_id).copied()
    }

    fn is_open_closed(&self, open_id: u64) -> bool {
        self.open_tab_id(open_id)
            .map(|id| self.closed_tabs.contains(&id))
            .unwrap_or(false)
    }

    fn request_open_close(&mut self, open_id: u64) {
        match self.open_tab_id(open_id) {
            Some(tab_id) => {
                self.pending_window_closes.push(Some(tab_id));
            }
            None => {
                self.open_close_pending.insert(open_id);
            }
        }
    }

    fn request_open_message(
        &mut self,
        open_id: u64,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        match self.open_tab_id(open_id) {
            Some(tab_id) => {
                self.pending_cross_tab
                    .push((tab_id, data_json, target_origin, source_origin));
            }
            None => {
                self.open_message_pending
                    .push((open_id, data_json, target_origin, source_origin));
            }
        }
    }

    fn request_window_close(&mut self, target_tab_id: Option<u64>) {
        self.pending_window_closes.push(target_tab_id);
    }

    fn take_pending_window_closes(&mut self) -> Vec<Option<u64>> {
        std::mem::take(&mut self.pending_window_closes)
    }

    fn window_name(&self) -> String {
        self.window_name.clone()
    }

    fn set_window_name(&mut self, name: &str) {
        self.window_name = name.to_string();
        self.pending_window_name = Some(name.to_string());
    }

    fn take_pending_window_name(&mut self) -> Option<String> {
        self.pending_window_name.take()
    }

    fn opener_tab_id(&self) -> Option<u64> {
        if self.opener_noopener {
            None
        } else {
            self.opener_tab_id
        }
    }

    fn set_opener(&mut self, opener_tab_id: Option<u64>, noopener: bool) {
        self.opener_tab_id = opener_tab_id;
        self.opener_noopener = noopener;
    }

    fn is_tab_closed(&self, tab_id: u64) -> bool {
        self.closed_tabs.contains(&tab_id)
    }

    fn is_window_closed(&self) -> bool {
        self.closed_tabs.contains(&self.tab_id)
    }

    fn mark_tab_closed(&mut self, tab_id: u64) {
        self.closed_tabs.insert(tab_id);
    }

    fn request_cross_tab_message(
        &mut self,
        target_tab_id: u64,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        self.pending_cross_tab
            .push((target_tab_id, data_json, target_origin, source_origin));
    }

    fn take_pending_cross_tab_messages(&mut self) -> Vec<(u64, String, String, String)> {
        std::mem::take(&mut self.pending_cross_tab)
    }
    // --- Stage 4: nested browsing contexts ---

    fn request_frame_message(
        &mut self,
        key: DomKey,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        self.pending_frame_messages
            .push((key, data_json, target_origin, source_origin));
    }

    fn take_pending_frame_messages(
        &mut self,
    ) -> Vec<(DomKey, String, String, String)> {
        std::mem::take(&mut self.pending_frame_messages)
    }

    fn request_parent_message(
        &mut self,
        data_json: String,
        target_origin: String,
        source_origin: String,
        to_top: bool,
    ) {
        self.pending_parent_messages
            .push((data_json, target_origin, source_origin, to_top));
    }

    fn take_pending_parent_messages(
        &mut self,
    ) -> Vec<(String, String, String, bool)> {
        std::mem::take(&mut self.pending_parent_messages)
    }

    fn frame_window_info(
        &self,
        key: DomKey,
    ) -> Option<pluto_js::host::FrameWindowInfo> {
        self.frame_windows.get(&key).cloned()
    }

    fn set_frame_window_info(
        &mut self,
        key: DomKey,
        info: Option<pluto_js::host::FrameWindowInfo>,
    ) {
        match info {
            Some(info) => {
                self.frame_windows.insert(key, info);
            }
            None => {
                self.frame_windows.remove(&key);
            }
        }
    }

    fn request_frame_navigate(&mut self, key: DomKey, url: String) {
        self.pending_frame_navigations.push((key, url));
    }

    fn take_pending_frame_navigations(&mut self) -> Vec<(DomKey, String)> {
        std::mem::take(&mut self.pending_frame_navigations)
    }

    fn frame_tree_info(&self) -> Option<pluto_js::host::FrameTreeInfo> {
        self.frame_tree.clone()
    }

    fn set_frame_tree_info(
        &mut self,
        info: Option<pluto_js::host::FrameTreeInfo>,
    ) {
        self.frame_tree = info;
    }

    fn request_top_navigation(&mut self, url: String) {
        self.pending_top_navigations.push(url);
    }

    fn take_pending_top_navigations(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_top_navigations)
    }


    fn own_tab_id(&self) -> Option<u64> {
        Some(self.tab_id)
    }

    fn attribute_names(&self, key: DomKey) -> Vec<String> {
        self.dom
            .lock()
            .unwrap()
            .get(key)
            .map(|n| n.attrs.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default()
    }

    fn clone_node(&mut self, key: DomKey, deep: bool) -> Option<DomKey> {
        let dom_arc = Arc::clone(&self.dom);
        let mut dom = dom_arc.lock().unwrap();
        dom.get(key)?;
        // The clone is detached: no dirty bits, no render
        // request — nothing lays out until it is inserted.
        self.clone_within(&mut dom, key, deep)
    }

    fn request_image(&mut self, url: &str, base_url: &str) {
        // Recorded, not fetched: the tab thread drains this and
        // routes it through the Stage 11 store (same gates as
        // the preload scanner), which reports back via
        // `TabJs::notify_image_loaded` / `notify_image_failed`.
        self.pending_images.push(crate::images::ImageRequest {
            url: url.to_string(),
            base_url: base_url.to_string(),
            is_imageset: false,
            integrity: None,
        });
    }

    fn decode_image_rgba(&mut self, bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        // Stage 5b createImageBitmap: same decoder as the
        // <img> pipeline (pluto-paint: image crate formats +
        // Pluto SVG rasteriser + EXIF orientation).
        pluto_paint::decode_image(bytes)
            .ok()
            .map(|img| (img.width, img.height, img.rgba))
    }

    fn request_media(&mut self, key: DomKey, url: &str, base_url: &str, mime_hint: &str) {
        // Recorded, not fetched: the tab thread drains this and
        // routes it through the broker (same gates as the
        // preload scanner), which reports back via
        // `TabJs::deliver_media` / `notify_media_failed`.
        self.pending_media.push(MediaRequest {
            key,
            url: url.to_string(),
            base_url: base_url.to_string(),
            mime_hint: mime_hint.to_string(),
        });
    }

    fn request_track(&mut self, key: DomKey, track_idx: usize, url: &str, base_url: &str) {
        // Recorded, not fetched: the tab thread drains this and
        // routes it through the broker, which reports back via
        // `TabJs::deliver_track` / `notify_track_failed`.
        self.pending_tracks.push(TrackRequest {
            key,
            track_idx,
            url: url.to_string(),
            base_url: base_url.to_string(),
        });
    }

    // M6 Phase 3 (Rec 11) + record 175: computed style + WAAPI.
    // The host owns the engine; a read flushes pending style
    // changes and samples it synchronously first.
    fn computed_style(&mut self, key: DomKey, property: &str) -> Option<String> {
        self.flush_styles(Some(key));
        if let Some(v) = self
            .computed_styles
            .get(&key)
            .and_then(|pairs| pairs.iter().find(|(p, _)| p == property))
            .map(|(_, v)| v.clone())
        {
            return Some(v);
        }
        // Inline-style fallback (record 102): the cache only holds
        // properties a restyle actually changed, so an element
        // hidden from the start (`style="display:none"`) would
        // otherwise read as displayed. The cache wins when it has
        // the property (it already reflects the inline style).
        self.inline_style_declarations(key)
            .into_iter()
            .find(|(p, _)| p == property)
            .map(|(_, v)| v)
    }

    fn computed_styles(&mut self, key: DomKey) -> Vec<(String, String)> {
        self.flush_styles(Some(key));
        let mut out = self.computed_styles.get(&key).cloned().unwrap_or_default();
        for (p, v) in self.inline_style_declarations(key) {
            if !out.iter().any(|(op, _)| op == &p) {
                out.push((p, v));
            }
        }
        out
    }

    fn request_animate(&mut self, key: DomKey, spec: AnimateSpec) -> Option<u64> {
        // Record 175: start immediately in the host engine
        // (formerly queued for the tab tick — a same-task
        // `animate()` + `getComputedStyle` read nothing). The
        // style flush first populates the computed cache the
        // base values resolve from.
        self.flush_styles(Some(key));
        let id = self.next_waapi_id;
        self.next_waapi_id += 1;
        let now = std::time::Instant::now();
        let ctx = CalcCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport: self.viewport,
            pct_basis: None,
        };
        // Keyframe declaration text → sampled values (lengths
        // resolve to px here; unresolvable declarations — e.g.
        // `display` — drop out of their step).
        let mut steps: Vec<(f32, Vec<(String, AnimatedValue)>)> = Vec::new();
        for (offset, decls) in &spec.steps {
            let mut vals = Vec::new();
            for (prop, text) in decls {
                let value = parse_value(text);
                if let Some(v) = AnimatedValue::from_value(&value, &ctx) {
                    vals.push((prop.clone(), v));
                }
            }
            if !vals.is_empty() {
                steps.push((*offset, vals));
            }
        }
        if steps.is_empty() {
            // Nothing animatable: report it finished at once
            // rather than leaving a "running" object that never
            // samples.
            self.mark_waapi_finished(key, id);
            return Some(id);
        }
        let timing = AnimTiming {
            duration: spec.duration_ms.max(0.0) / 1000.0,
            // Record 175: a negative delay is legal WAAPI (the
            // animation starts partway through); the old drain
            // clamped it to 0.
            delay: spec.delay_ms / 1000.0,
            timing: Easing::parse(&spec.easing).unwrap_or(Easing::Linear),
            iteration_count: match spec.iterations {
                None => IterationCount::Infinite,
                Some(n) => IterationCount::Finite(n.max(0.0)),
            },
            direction: match spec.direction.as_str() {
                "reverse" => AnimationDirection::Reverse,
                "alternate" => AnimationDirection::Alternate,
                "alternate-reverse" => AnimationDirection::AlternateReverse,
                _ => AnimationDirection::Normal,
            },
            fill_mode: match spec.fill.as_str() {
                "forwards" => FillMode::Forwards,
                "backwards" => FillMode::Backwards,
                "both" => FillMode::Both,
                _ => FillMode::None,
            },
        };
        // Base values for a fill-`none` return and CSS-wide
        // keyword resolution: in-flight samples first, then
        // the computed cache.
        let mut base: std::collections::HashMap<String, AnimatedValue> =
            std::collections::HashMap::new();
        if let Some(pairs) = self.computed_styles.get(&key) {
            for (prop, css) in pairs {
                let value = parse_value(css);
                if let Some(v) = AnimatedValue::from_value(&value, &ctx) {
                    base.insert(prop.clone(), v);
                }
            }
        }
        if let Some(current) = self.current_animated.get(&key) {
            for (prop, val) in current {
                base.insert(prop.clone(), val.clone());
            }
        }
        self.animation_engine
            .start_waapi(key, id, timing, steps, base, now);
        self.note_waapi_started(key, id, spec);
        self.sample_animations_for(now, Some(key));
        Some(id)
    }

    fn get_animations(&self, key: DomKey) -> Vec<AnimationInfo> {
        let mut out: Vec<AnimationInfo> = self
            .waapi_known
            .keys()
            .filter(|(k, _)| *k == key)
            .map(|(_, id)| AnimationInfo {
                id: Some(*id),
                name: None,
                finished: self.waapi_finished.contains(&(key, *id)),
            })
            .collect();
        out.sort_by_key(|info| info.id);
        if let Some(names) = self.css_animations.get(&key) {
            for name in names {
                out.push(AnimationInfo {
                    id: None,
                    name: Some(name.clone()),
                    finished: false,
                });
            }
        }
        out
    }

    fn waapi_control(&mut self, key: DomKey, anim_id: u64, op: WaapiOp) {
        // Record 175: applied immediately in the host engine
        // (formerly queued for the tab tick), then sampled so
        // a same-task read sees the result — `pause()` +
        // `currentTime = t` + `getComputedStyle` is the WPT
        // harness's sampling shape.
        let now = std::time::Instant::now();
        match op {
            WaapiOp::Pause => {
                self.animation_engine.pause_waapi(key, anim_id, now);
            }
            WaapiOp::Play => {
                self.animation_engine.resume_waapi(key, anim_id, now);
            }
            WaapiOp::Cancel => {
                if let Some(base) = self.animation_engine.cancel_waapi(key, anim_id) {
                    self.restore_animation_base(key, base);
                }
                self.waapi_forget(key, anim_id);
            }
            WaapiOp::Finish => {
                self.animation_engine.finish_waapi(key, anim_id, now);
            }
            WaapiOp::Seek(ms) => {
                self.animation_engine.seek_waapi(key, anim_id, ms, now);
            }
        }
        self.sample_animations_for(now, Some(key));
    }

    fn css_animation_control(&mut self, key: DomKey, name: &str, op: WaapiOp) {
        let now = std::time::Instant::now();
        match op {
            WaapiOp::Pause => {
                self.animation_engine.pause_css(key, name, now);
            }
            WaapiOp::Play => {
                self.animation_engine.resume_css(key, name, now);
            }
            WaapiOp::Cancel => {
                if let Some(base) = self.animation_engine.cancel_css(key, name) {
                    self.restore_animation_base(key, base);
                }
                self.css_forget(key, name);
            }
            WaapiOp::Finish => {
                self.animation_engine.finish_css(key, name, now);
            }
            // CSS animations have no seek surface in the
            // bindings; accept and ignore.
            WaapiOp::Seek(_) => {}
        }
        self.sample_animations_for(now, Some(key));
    }

    fn clear_animations(&mut self) {
        self.clear_computed_style_cache();
        self.animation_engine.clear();
        self.current_animated.clear();
        self.pending_animation_events.clear();
        self.last_transition_start.clear();
        self.last_css_animation_start.clear();
        self.last_flush_revision = None;
        self.waapi_known.clear();
        self.css_animations.clear();
    }

    // Stage 8 Rec 7: the mutation-observer registry lives in the
    // `Dom` (see `pluto-html::observers`); this host only locks
    // the arena and delegates.
    fn observe_mutation(
        &mut self,
        observer_id: u64,
        target: DomKey,
        options: MutationObserverOptions,
    ) -> bool {
        self.dom
            .lock()
            .unwrap()
            .observe_mutation(observer_id, target, options)
    }

    fn disconnect_mutation_observer(&mut self, observer_id: u64) {
        self.dom
            .lock()
            .unwrap()
            .disconnect_mutation_observer(observer_id);
    }

    fn take_mutation_records(&mut self, observer_id: u64) -> Vec<ObserverMutationRecord> {
        self.dom.lock().unwrap().take_mutation_records(observer_id)
    }

    fn pending_mutation_observers(&self) -> Vec<u64> {
        self.dom.lock().unwrap().pending_mutation_observers()
    }

    fn take_pending_mutation_observers(&mut self) -> Vec<u64> {
        self.dom.lock().unwrap().take_pending_mutation_observers()
    }

    fn take_pending_slotchanges(&mut self) -> Vec<DomKey> {
        self.dom.lock().unwrap().take_pending_slotchanges()
    }

    // Stage 8 Rec 8: the host-path content size is the border box
    // (no padding data at this layer — the worker's rendering
    // step supplies real content sizes from the layout tree).
    fn content_size(&mut self, key: DomKey) -> Option<(f64, f64)> {
        self.geometry(key).map(|g| (g.width, g.height))
    }

    /// Observer record: real border/content split from the
    /// layout actor's retained tree (the same measurement the
    /// QuickJS worker step uses), so tok-js `ResizeObserver`
    /// entries carry true `contentRect`/`contentBoxSize` values
    /// instead of border-box copies. A dirty DOM flushes through
    /// `geometry()` first, rebuilding the retained tree, so a
    /// callback that resized its target is re-measured fresh.
    fn observed_sizes(&mut self, key: DomKey) -> Option<pluto_js::ObservedSizes> {
        if !self.validate(key) {
            return None;
        }
        if self.dom_is_dirty() {
            // Forced flush; also answers None for unrendered.
            self.geometry(key)?;
        }
        let (tx, rx) = mpsc::channel();
        if self
            .layout_tx
            .send(LayoutJob::ResizeSizesSync {
                ids: vec![key],
                reply: tx,
            })
            .is_err()
        {
            return None;
        }
        let rows = rx.recv_timeout(GEOMETRY_TIMEOUT).ok()?;
        rows.into_iter().next().and_then(|(_, size, _)| size)
    }

    fn depth(&self, key: DomKey) -> Option<usize> {
        let dom = self.dom.lock().unwrap();
        dom.get(key)?;
        let mut depth = 0;
        let mut cur = dom.get(key).and_then(|n| n.parent);
        while let Some(parent) = cur {
            depth += 1;
            cur = dom.get(parent).and_then(|n| n.parent);
        }
        Some(depth)
    }
    // ---- Stage 13 (M5 forms): delegate to the live `Dom` ----
    fn is_form_control(&self, key: DomKey) -> bool {
        self.dom.lock().unwrap().is_form_control(key)
    }

    fn input_type(&self, key: DomKey) -> Option<String> {
        let dom = self.dom.lock().unwrap();
        dom.get(key).map(|_| dom.input_type(key))
    }

    fn is_disabled(&self, key: DomKey) -> bool {
        self.dom.lock().unwrap().is_control_disabled(key)
    }

    fn form_value(&self, key: DomKey) -> Option<String> {
        self.dom.lock().unwrap().form_value(key)
    }

    fn form_default_value(&self, key: DomKey) -> Option<String> {
        self.dom.lock().unwrap().form_default_value(key)
    }

    fn form_value_dirty(&self, key: DomKey) -> bool {
        self.dom.lock().unwrap().form_value_dirty(key)
    }

    fn set_form_value(&mut self, key: DomKey, value: &str) -> bool {
        self.dom.lock().unwrap().set_form_value(key, value)
    }

    fn form_checked(&self, key: DomKey) -> Option<bool> {
        self.dom.lock().unwrap().form_checked(key)
    }

    fn set_form_checked(&mut self, key: DomKey, checked: bool) -> bool {
        self.dom.lock().unwrap().set_form_checked(key, checked)
    }

    fn form_selected_index(&self, key: DomKey) -> Option<i64> {
        self.dom.lock().unwrap().form_selected_index(key)
    }

    fn set_form_selected_index(&mut self, key: DomKey, index: i64) -> bool {
        self.dom.lock().unwrap().set_form_selected_index(key, index)
    }

    fn form_options(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.lock().unwrap().select_options(key)
    }

    fn form_owner(&self, key: DomKey) -> Option<DomKey> {
        self.dom.lock().unwrap().form_owner(key)
    }

    fn form_controls(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.lock().unwrap().form_controls(key)
    }

    fn document_forms(&self) -> Vec<DomKey> {
        let dom = self.dom.lock().unwrap();
        let Some(root) = dom.root() else {
            return Vec::new();
        };
        fn walk(dom: &Dom, id: DomKey, out: &mut Vec<DomKey>) {
            if dom.tag(id) == Some("form") {
                out.push(id);
            }
            for &c in dom.children(id) {
                walk(dom, c, out);
            }
        }
        let mut out = Vec::new();
        walk(&dom, root, &mut out);
        out
    }

    fn form_entries(&self, key: DomKey, submitter: Option<DomKey>) -> Vec<(String, String)> {
        self.dom.lock().unwrap().form_entries(key, submitter)
    }

    fn reset_form(&mut self, key: DomKey) -> bool {
        let mut dom = self.dom.lock().unwrap();
        if dom.tag(key) != Some("form") {
            return false;
        }
        dom.reset_form(key);
        true
    }

    fn form_caret(&self, key: DomKey) -> Option<usize> {
        self.dom.lock().unwrap().form_caret(key)
    }

    fn form_selection(&self, key: DomKey) -> Option<(usize, usize)> {
        self.dom.lock().unwrap().form_selection(key)
    }

    fn set_form_selection(&mut self, key: DomKey, start: usize, end: usize) -> bool {
        self.dom.lock().unwrap().set_form_selection(key, start, end)
    }

    fn insert_form_text(&mut self, key: DomKey, text: &str) -> Option<usize> {
        self.dom.lock().unwrap().insert_form_text(key, text)
    }

    fn delete_form_text(&mut self, key: DomKey, backspace: bool) -> Option<usize> {
        self.dom.lock().unwrap().delete_form_text(key, backspace)
    }

    fn custom_validity(&self, key: DomKey) -> Option<String> {
        self.custom_validity.get(&key).cloned()
    }

    fn set_custom_validity(&mut self, key: DomKey, message: &str) -> bool {
        if self.dom.lock().unwrap().get(key).is_none() {
            return false;
        }
        if message.is_empty() {
            self.custom_validity.remove(&key);
        } else {
            self.custom_validity.insert(key, message.to_string());
        }
        true
    }

    fn active_element(&self) -> Option<DomKey> {
        let dom = self.dom.lock().unwrap();
        self.focused.filter(|&k| dom.get(k).is_some())
    }

    fn take_pending_focus(&mut self) -> Option<Option<DomKey>> {
        self.pending_focus.take()
    }

    fn focus_element(&mut self, key: DomKey) -> bool {
        let dom = self.dom.lock().unwrap();
        if dom.get(key).is_none() || dom.is_control_disabled(key) {
            return false;
        }
        // delegatesFocus: focusing the host focuses the first
        // focusable element in its shadow tree instead.
        let key = dom.delegated_focus_target(key).unwrap_or(key);
        let focusable = dom.is_form_control(key)
            || matches!(dom.tag(key), Some("button"))
            || (dom.tag(key) == Some("a") && dom.attr(key, "href").is_some())
            || dom.attr(key, "tabindex").is_some();
        drop(dom);
        if !focusable {
            return false;
        }
        self.focused = Some(key);
        self.pending_focus = Some(Some(key));
        true
    }

    fn blur_element(&mut self) {
        self.focused = None;
        self.pending_focus = Some(None);
    }

    fn document_cookie(&self) -> Option<String> {
        let jar = self.cookie_jar.as_ref()?;
        let origin = self.origin();
        if origin.is_opaque() {
            return None;
        }
        let site = pluto_js::bindings::storage::top_level_site_of(&origin);
        let pairs = jar.lock().unwrap().document_cookies(&self.base_url, &site);
        Some(
            pairs
                .iter()
                .map(|(n, v)| format!("{n}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    fn set_document_cookie(&mut self, cookie: &str) -> bool {
        let Some(jar) = self.cookie_jar.as_ref() else {
            return false;
        };
        let origin = self.origin();
        if origin.is_opaque() {
            return false;
        }
        let site = pluto_js::bindings::storage::top_level_site_of(&origin);
        jar.lock()
            .unwrap()
            .store_set_cookie(&self.base_url, &site, &[cookie.to_string()]);
        true
    }

    fn request_form_submit(&mut self, form: DomKey, submitter: Option<DomKey>) -> bool {
        if self.dom.lock().unwrap().tag(form) != Some("form") {
            return false;
        }
        // Record 124 (M10 Rec 2): a sandboxed document without
        // `allow-forms` cannot submit a form — the submission is
        // refused here (no navigation), exactly as if the submit
        // never happened. (Sandbox blocks are not CSP violations:
        // nothing is recorded for them.)
        if !self.sandbox_allows("allow-forms") {
            return false;
        }
        self.pending_form_submits.push((form, submitter));
        true
    }

    fn take_pending_form_submits(&mut self) -> Vec<(DomKey, Option<DomKey>)> {
        std::mem::take(&mut self.pending_form_submits)
    }

    // --- Stage 15 (M7 Phase 3, Rec 8/9): 2D canvas ---

    fn canvas_call(&mut self, key: DomKey, call: CanvasCall) -> CanvasOutcome {
        use pluto_paint::DecodedImage;
        use pluto_paint::canvas::{
            Canvas2d, CanvasGradient, CanvasGradientKind, CanvasPaint, CanvasPattern,
            PatternRepetition, format_canvas_color, parse_canvas_color,
        };
        match call {
            CanvasCall::Ensure => {
                // A size query only: it must not establish 2D
                // mode on a canvas that may still ask for WebGL
                // (setting width/height before getContext is the
                // common page pattern).
                if self.webgl.contains_key(&key) {
                    let attr = self.canvas_attr_size(key);
                    let gl = self.webgl.get_mut(&key).expect("checked");
                    if (gl.width(), gl.height()) != attr {
                        gl.resize(attr.0, attr.1);
                    }
                    return CanvasOutcome::Size(gl.width(), gl.height());
                }
                if self.canvases.contains_key(&key) {
                    let c = self.canvas_ensure(key);
                    return CanvasOutcome::Size(c.width(), c.height());
                }
                let (w, h) = self.canvas_attr_size(key);
                if (w as usize).saturating_mul(h as usize) > pluto_paint::svg::MAX_RASTER_PIXELS {
                    CanvasOutcome::Size(300, 150)
                } else {
                    CanvasOutcome::Size(w, h)
                }
            }
            CanvasCall::Ensure2d => {
                if self.webgl.contains_key(&key) {
                    CanvasOutcome::Unsupported
                } else {
                    let c = self.canvas_ensure(key);
                    CanvasOutcome::Size(c.width(), c.height())
                }
            }
            CanvasCall::Resize(w, h) => {
                // Resizing a canvas with no context yet records
                // the size through the attributes (the binding
                // sets them first) without establishing a mode.
                let ok = if let Some(gl) = self.webgl.get_mut(&key) {
                    gl.resize(w, h)
                } else if let Some(c) = self.canvases.get_mut(&key) {
                    c.resize(w, h)
                } else {
                    Canvas2d::new(w, h).is_some()
                };
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::SetFill(spec) => {
                if let CanvasPaintSpec::Pattern(id) = spec {
                    if let Some((pattern, clean)) =
                        self.canvas_patterns.get(&id).cloned()
                    {
                        let canvas = self.canvas_ensure(key);
                        canvas.set_fill_pattern(Some(pattern));
                        if !clean {
                            canvas.taint();
                        }
                    }
                } else if let Some(paint) = self.paint_spec_to_paint(&spec) {
                    self.canvas_ensure(key).set_fill(paint);
                }
                CanvasOutcome::None
            }
            CanvasCall::FillStyle => CanvasOutcome::Paint(self.canvas_fill_spec(key)),
            CanvasCall::SetFillText(text) => {
                // An unparseable colour leaves the paint
                // unchanged, per spec, and the getter then reads
                // the old value back.
                if let Some(color) = parse_canvas_color(&text) {
                    self.canvas_ensure(key).set_fill(CanvasPaint::Solid(color));
                }
                CanvasOutcome::Paint(self.canvas_fill_spec(key))
            }
            CanvasCall::SetStroke(spec) => {
                if let CanvasPaintSpec::Pattern(id) = spec {
                    if let Some((pattern, clean)) =
                        self.canvas_patterns.get(&id).cloned()
                    {
                        let canvas = self.canvas_ensure(key);
                        canvas.set_stroke_pattern(Some(pattern));
                        if !clean {
                            canvas.taint();
                        }
                    }
                } else if let Some(paint) = self.paint_spec_to_paint(&spec) {
                    self.canvas_ensure(key).set_stroke(paint);
                }
                CanvasOutcome::None
            }
            CanvasCall::StrokeStyle => {
                CanvasOutcome::Paint(self.canvas_stroke_spec(key))
            }
            CanvasCall::SetStrokeText(text) => {
                if let Some(color) = parse_canvas_color(&text) {
                    self.canvas_ensure(key)
                        .set_stroke(CanvasPaint::Solid(color));
                }
                CanvasOutcome::Paint(self.canvas_stroke_spec(key))
            }
            CanvasCall::SetLineWidth(w) => {
                self.canvas_ensure(key).set_line_width(w as f32);
                CanvasOutcome::None
            }
            CanvasCall::LineWidth => {
                let w = self.canvas_ensure(key).line_width();
                CanvasOutcome::Number(w as f64)
            }
            CanvasCall::SetLineCap(cap) => {
                self.canvas_ensure(key).set_line_cap(&cap);
                CanvasOutcome::None
            }
            CanvasCall::LineCap => {
                let cap = self.canvas_ensure(key).line_cap().to_string();
                CanvasOutcome::Text(cap)
            }
            CanvasCall::SetLineJoin(join) => {
                self.canvas_ensure(key).set_line_join(&join);
                CanvasOutcome::None
            }
            CanvasCall::LineJoin => {
                let join = self.canvas_ensure(key).line_join().to_string();
                CanvasOutcome::Text(join)
            }
            CanvasCall::SetFont(font) => {
                self.canvas_ensure(key).set_font(&font);
                CanvasOutcome::None
            }
            CanvasCall::Font => {
                let font = self.canvas_ensure(key).font().to_string();
                CanvasOutcome::Text(font)
            }
            CanvasCall::SetTextAlign(align) => {
                self.canvas_ensure(key).set_text_align(&align);
                CanvasOutcome::None
            }
            CanvasCall::TextAlign => {
                let align = self.canvas_ensure(key).text_align().to_string();
                CanvasOutcome::Text(align)
            }
            CanvasCall::SetTextBaseline(baseline) => {
                self.canvas_ensure(key).set_text_baseline(&baseline);
                CanvasOutcome::None
            }
            CanvasCall::TextBaseline => {
                let baseline = self.canvas_ensure(key).text_baseline().to_string();
                CanvasOutcome::Text(baseline)
            }
            // --- Stage 5a2 drawing state ---
            CanvasCall::SetGlobalAlpha(alpha) => {
                self.canvas_ensure(key).set_global_alpha(alpha as f32);
                CanvasOutcome::None
            }
            CanvasCall::GlobalAlpha => {
                let alpha = self.canvas_ensure(key).global_alpha();
                CanvasOutcome::Number(alpha as f64)
            }
            CanvasCall::SetGlobalCompositeOperation(op) => {
                let ok = self
                    .canvas_ensure(key)
                    .set_composite_operation_text(&op);
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::GlobalCompositeOperation => {
                let op = self
                    .canvas_ensure(key)
                    .composite_operation()
                    .as_str()
                    .to_string();
                CanvasOutcome::Text(op)
            }
            CanvasCall::SetShadowColorText(text) => {
                let ok = self.canvas_ensure(key).set_shadow_color_text(&text);
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::ShadowColor => {
                let color = self.canvas_ensure(key).shadow_color();
                CanvasOutcome::Text(format_canvas_color(color))
            }
            CanvasCall::SetShadowBlur(blur) => {
                self.canvas_ensure(key).set_shadow_blur(blur as f32);
                CanvasOutcome::None
            }
            CanvasCall::ShadowBlur => {
                let blur = self.canvas_ensure(key).shadow_blur();
                CanvasOutcome::Number(blur as f64)
            }
            CanvasCall::SetShadowOffsetX(x) => {
                self.canvas_ensure(key).set_shadow_offset_x(x as f32);
                CanvasOutcome::None
            }
            CanvasCall::ShadowOffsetX => {
                let x = self.canvas_ensure(key).shadow_offset_x();
                CanvasOutcome::Number(x as f64)
            }
            CanvasCall::SetShadowOffsetY(y) => {
                self.canvas_ensure(key).set_shadow_offset_y(y as f32);
                CanvasOutcome::None
            }
            CanvasCall::ShadowOffsetY => {
                let y = self.canvas_ensure(key).shadow_offset_y();
                CanvasOutcome::Number(y as f64)
            }
            CanvasCall::SetLineDash(segments) => {
                let segments: Vec<f32> =
                    segments.iter().map(|v| *v as f32).collect();
                let ok = self.canvas_ensure(key).set_line_dash(segments);
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::LineDash => {
                let dash: Vec<f64> = self
                    .canvas_ensure(key)
                    .line_dash()
                    .iter()
                    .map(|v| *v as f64)
                    .collect();
                CanvasOutcome::Numbers(dash)
            }
            CanvasCall::SetLineDashOffset(offset) => {
                self.canvas_ensure(key)
                    .set_line_dash_offset(offset as f32);
                CanvasOutcome::None
            }
            CanvasCall::LineDashOffset => {
                let offset = self.canvas_ensure(key).line_dash_offset();
                CanvasOutcome::Number(offset as f64)
            }
            CanvasCall::SetMiterLimit(limit) => {
                self.canvas_ensure(key).set_miter_limit(limit as f32);
                CanvasOutcome::None
            }
            CanvasCall::MiterLimit => {
                let limit = self.canvas_ensure(key).miter_limit();
                CanvasOutcome::Number(limit as f64)
            }
            CanvasCall::SetFilter(text) => {
                let ok = self.canvas_ensure(key).set_filter(&text);
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::Filter => {
                let filter = self.canvas_ensure(key).filter().to_string();
                CanvasOutcome::Text(filter)
            }
            CanvasCall::SetImageSmoothingEnabled(enabled) => {
                self.canvas_ensure(key)
                    .set_image_smoothing_enabled(enabled);
                CanvasOutcome::None
            }
            CanvasCall::ImageSmoothingEnabled => {
                let enabled = self.canvas_ensure(key).image_smoothing_enabled();
                CanvasOutcome::Bool(enabled)
            }
            CanvasCall::SetImageSmoothingQuality(quality) => {
                let ok = self
                    .canvas_ensure(key)
                    .set_image_smoothing_quality(&quality);
                CanvasOutcome::Bool(ok)
            }
            CanvasCall::ImageSmoothingQuality => {
                let quality = self
                    .canvas_ensure(key)
                    .image_smoothing_quality()
                    .to_string();
                CanvasOutcome::Text(quality)
            }
            CanvasCall::FillRect(x, y, w, h) => {
                self.canvas_ensure(key)
                    .fill_rect(x as f32, y as f32, w as f32, h as f32);
                CanvasOutcome::None
            }
            CanvasCall::ClearRect(x, y, w, h) => {
                self.canvas_ensure(key)
                    .clear_rect(x as f32, y as f32, w as f32, h as f32);
                CanvasOutcome::None
            }
            CanvasCall::StrokeRect(x, y, w, h) => {
                self.canvas_ensure(key)
                    .stroke_rect(x as f32, y as f32, w as f32, h as f32);
                CanvasOutcome::None
            }
            CanvasCall::BeginPath => {
                self.canvas_ensure(key).begin_path();
                CanvasOutcome::None
            }
            CanvasCall::MoveTo(x, y) => {
                self.canvas_ensure(key).move_to(x as f32, y as f32);
                CanvasOutcome::None
            }
            CanvasCall::LineTo(x, y) => {
                self.canvas_ensure(key).line_to(x as f32, y as f32);
                CanvasOutcome::None
            }
            CanvasCall::ClosePath => {
                self.canvas_ensure(key).close_path();
                CanvasOutcome::None
            }
            CanvasCall::RectPath(x, y, w, h) => {
                self.canvas_ensure(key)
                    .rect_path(x as f32, y as f32, w as f32, h as f32);
                CanvasOutcome::None
            }
            CanvasCall::Arc(x, y, r, start, end, ccw) => {
                self.canvas_ensure(key).arc(
                    x as f32,
                    y as f32,
                    r as f32,
                    start as f32,
                    end as f32,
                    ccw,
                );
                CanvasOutcome::None
            }
            CanvasCall::QuadraticCurveTo(cpx, cpy, x, y) => {
                self.canvas_ensure(key)
                    .quadratic_curve_to(cpx as f32, cpy as f32, x as f32, y as f32);
                CanvasOutcome::None
            }
            CanvasCall::BezierCurveTo(cp1x, cp1y, cp2x, cp2y, x, y) => {
                self.canvas_ensure(key).bezier_curve_to(
                    cp1x as f32,
                    cp1y as f32,
                    cp2x as f32,
                    cp2y as f32,
                    x as f32,
                    y as f32,
                );
                CanvasOutcome::None
            }
            CanvasCall::Fill(evenodd) => {
                self.canvas_ensure(key).fill(evenodd);
                CanvasOutcome::None
            }
            CanvasCall::Stroke => {
                self.canvas_ensure(key).stroke();
                CanvasOutcome::None
            }
            CanvasCall::Clip => {
                self.canvas_ensure(key).clip();
                CanvasOutcome::None
            }
            CanvasCall::Save => {
                self.canvas_ensure(key).save();
                CanvasOutcome::None
            }
            CanvasCall::Restore => {
                self.canvas_ensure(key).restore();
                CanvasOutcome::None
            }
            CanvasCall::Translate(x, y) => {
                self.canvas_ensure(key).translate(x as f32, y as f32);
                CanvasOutcome::None
            }
            CanvasCall::Scale(x, y) => {
                self.canvas_ensure(key).scale(x as f32, y as f32);
                CanvasOutcome::None
            }
            CanvasCall::Rotate(rad) => {
                self.canvas_ensure(key).rotate(rad as f32);
                CanvasOutcome::None
            }
            CanvasCall::SetTransform(m) => {
                self.canvas_ensure(key).set_transform(pluto_css::Affine {
                    a: m[0] as f32,
                    b: m[1] as f32,
                    c: m[2] as f32,
                    d: m[3] as f32,
                    e: m[4] as f32,
                    f: m[5] as f32,
                });
                CanvasOutcome::None
            }
            CanvasCall::ResetTransform => {
                self.canvas_ensure(key).reset_transform();
                CanvasOutcome::None
            }
            CanvasCall::GetTransform => {
                let m = self.canvas_ensure(key).transform();
                CanvasOutcome::Transform([
                    m.a as f64, m.b as f64, m.c as f64, m.d as f64, m.e as f64, m.f as f64,
                ])
            }
            CanvasCall::CreateGradient(spec) => {
                let kind = match spec.kind {
                    CanvasGradientKindSpec::Linear(x1, y1, x2, y2) => CanvasGradientKind::Linear {
                        x1: x1 as f32,
                        y1: y1 as f32,
                        x2: x2 as f32,
                        y2: y2 as f32,
                    },
                    CanvasGradientKindSpec::Radial(x1, y1, r1, x2, y2, r2) => {
                        CanvasGradientKind::Radial {
                            x1: x1 as f32,
                            y1: y1 as f32,
                            r1: r1 as f32,
                            x2: x2 as f32,
                            y2: y2 as f32,
                            r2: r2 as f32,
                        }
                    }
                    CanvasGradientKindSpec::Conic(start_angle, x, y) => {
                        CanvasGradientKind::Conic {
                            start_angle: start_angle as f32,
                            x: x as f32,
                            y: y as f32,
                        }
                    }
                };
                let mut gradient = CanvasGradient::new(kind);
                for (offset, color) in spec.stops {
                    gradient.add_stop(offset, color);
                }
                let id = self.next_canvas_gradient_id;
                self.next_canvas_gradient_id += 1;
                self.canvas_gradients.insert(id, gradient);
                CanvasOutcome::GradientId(id)
            }
            CanvasCall::AddColorStop(id, offset, color) => {
                let updated = {
                    let old = self.canvas_gradients.get(&id).cloned();
                    match (parse_canvas_color(&color), self.canvas_gradients.get_mut(&id)) {
                        (Some(c), Some(g)) => {
                            g.add_stop(offset, c);
                            Some((old, g.clone()))
                        }
                        _ => None,
                    }
                };
                match updated {
                    Some((Some(old), new)) => {
                        // Live gradient: a canvas already painting
                        // with it (fillStyle assigned before the
                        // stop was added) sees the new stop.
                        if old != new {
                            for canvas in self.canvases.values_mut() {
                                if canvas.fill_paint()
                                    == &CanvasPaint::Gradient(old.clone())
                                {
                                    let pattern =
                                        canvas.fill_pattern().cloned();
                                    canvas.set_fill(CanvasPaint::Gradient(
                                        new.clone(),
                                    ));
                                    canvas.set_fill_pattern(pattern);
                                }
                                if canvas.stroke_paint()
                                    == &CanvasPaint::Gradient(old.clone())
                                {
                                    let pattern =
                                        canvas.stroke_pattern().cloned();
                                    canvas.set_stroke(CanvasPaint::Gradient(
                                        new.clone(),
                                    ));
                                    canvas.set_stroke_pattern(pattern);
                                }
                            }
                        }
                        CanvasOutcome::Bool(true)
                    }
                    Some(_) => CanvasOutcome::Bool(true),
                    None => CanvasOutcome::Bool(false),
                }
            }
            CanvasCall::CreatePattern { src, repetition } => {
                let Some(repetition) = PatternRepetition::parse(&repetition)
                else {
                    return CanvasOutcome::Bool(false);
                };
                let Some((width, height, rgba, origin_clean)) =
                    self.webgl_source_pixels(src)
                else {
                    return CanvasOutcome::Bool(false);
                };
                if width == 0 || height == 0 {
                    return CanvasOutcome::Bool(false);
                }
                let pattern = CanvasPattern::new(
                    DecodedImage {
                        width,
                        height,
                        rgba,
                    },
                    repetition,
                );
                let id = self.next_canvas_pattern_id;
                self.next_canvas_pattern_id += 1;
                self.canvas_patterns.insert(id, (pattern, origin_clean));
                CanvasOutcome::PatternId(id)
            }
            CanvasCall::SetPatternTransform(id, m) => {
                let transform = pluto_css::Affine {
                    a: m[0] as f32,
                    b: m[1] as f32,
                    c: m[2] as f32,
                    d: m[3] as f32,
                    e: m[4] as f32,
                    f: m[5] as f32,
                };
                let updated = self.canvas_patterns.get_mut(&id).map(|(p, _)| {
                    let old = p.clone();
                    p.set_transform(transform);
                    (old, p.clone())
                });
                if let Some((old, new)) = updated
                    && old != new
                {
                    // Live pattern: canvases already painting
                    // with it see the new transform.
                    for canvas in self.canvases.values_mut() {
                        if canvas.fill_pattern() == Some(&old) {
                            canvas.set_fill_pattern(Some(new.clone()));
                        }
                        if canvas.stroke_pattern() == Some(&old) {
                            canvas.set_stroke_pattern(Some(new.clone()));
                        }
                    }
                }
                CanvasOutcome::None
            }
            CanvasCall::FillText(text, x, y, _max_width) => {
                self.canvas_ensure(key)
                    .fill_text(&text, x as f32, y as f32, false);
                CanvasOutcome::None
            }
            CanvasCall::StrokeText(text, x, y, _max_width) => {
                self.canvas_ensure(key)
                    .fill_text(&text, x as f32, y as f32, true);
                CanvasOutcome::None
            }
            CanvasCall::MeasureText(text) => {
                let w = self.canvas_ensure(key).measure_text(&text);
                CanvasOutcome::Number(w as f64)
            }
            CanvasCall::DrawImageCanvas {
                src,
                sx,
                sy,
                sw,
                sh,
                dx,
                dy,
                dw,
                dh,
            } => {
                if self.webgl.contains_key(&key) {
                    return CanvasOutcome::Bool(false);
                }
                let Some((src_w, src_h, src_rgba, src_clean)) = self.webgl_source_pixels(src)
                else {
                    return CanvasOutcome::Bool(false);
                };
                let src_img = DecodedImage {
                    width: src_w,
                    height: src_h,
                    rgba: src_rgba,
                };
                let src_tainted = !src_clean;
                let drawn = self.canvas_ensure(key).draw_image(
                    &src_img,
                    (sx as f32, sy as f32, sw as f32, sh as f32),
                    (dx as f32, dy as f32, dw as f32, dh as f32),
                );
                if drawn && src_tainted {
                    self.canvas_ensure(key).taint();
                }
                CanvasOutcome::Bool(drawn)
            }
            CanvasCall::DrawImageElement {
                src,
                sx,
                sy,
                sw,
                sh,
                dx,
                dy,
                dw,
                dh,
            } => {
                if self.webgl.contains_key(&key) {
                    return CanvasOutcome::Bool(false);
                }
                let Some((w, h, rgba, origin_clean)) = self.canvas_image_pixels.get(&src).cloned()
                else {
                    return CanvasOutcome::Bool(false);
                };
                let src_img = DecodedImage {
                    width: w,
                    height: h,
                    rgba,
                };
                let drawn = self.canvas_ensure(key).draw_image(
                    &src_img,
                    (sx as f32, sy as f32, sw as f32, sh as f32),
                    (dx as f32, dy as f32, dw as f32, dh as f32),
                );
                if drawn && !origin_clean {
                    self.canvas_ensure(key).taint();
                }
                CanvasOutcome::Bool(drawn)
            }
            CanvasCall::GetImageData(x, y, w, h) => {
                let (w, h) = (w.max(0.0) as u32, h.max(0.0) as u32);
                match self
                    .canvas_ensure(key)
                    .get_image_data(x as i32, y as i32, w, h)
                {
                    Ok(img) => CanvasOutcome::ImageData(CanvasImageData {
                        width: img.width,
                        height: img.height,
                        data: img.rgba,
                    }),
                    Err(pluto_paint::canvas::CanvasError::Tainted) => CanvasOutcome::Tainted,
                    Err(_) => CanvasOutcome::ImageData(CanvasImageData {
                        width: w,
                        height: h,
                        data: vec![0u8; (w as usize) * (h as usize) * 4],
                    }),
                }
            }
            CanvasCall::PutImageData {
                width,
                height,
                data,
                dx,
                dy,
            } => {
                let mut data = data;
                data.resize((width as usize) * (height as usize) * 4, 0);
                self.canvas_ensure(key).put_image_data(
                    &DecodedImage {
                        width,
                        height,
                        rgba: data,
                    },
                    dx as i32,
                    dy as i32,
                );
                CanvasOutcome::None
            }
            CanvasCall::ToDataUrl => {
                if let Some(gl) = self.webgl.get_mut(&key) {
                    return match gl.to_data_url() {
                        Ok(url) => CanvasOutcome::Text(url),
                        Err(_) => CanvasOutcome::Tainted,
                    };
                }
                if self.canvases.contains_key(&key) {
                    return match self.canvas_ensure(key).to_data_url() {
                        Ok(url) => CanvasOutcome::Text(url),
                        Err(pluto_paint::canvas::CanvasError::Tainted) => CanvasOutcome::Tainted,
                        Err(_) => CanvasOutcome::Text("data:,".to_string()),
                    };
                }
                // No context yet: serialize a blank bitmap
                // without establishing 2D mode.
                let (w, h) = self.canvas_attr_size(key);
                let blank = Canvas2d::new(w, h).unwrap_or_else(|| {
                    Canvas2d::new(300, 150).expect("300x150 is under the raster cap")
                });
                match blank.to_data_url() {
                    Ok(url) => CanvasOutcome::Text(url),
                    Err(_) => CanvasOutcome::Text("data:,".to_string()),
                }
            }
            CanvasCall::OriginClean => {
                let clean = if let Some(gl) = self.webgl.get(&key) {
                    gl.origin_clean()
                } else if let Some(c) = self.canvases.get(&key) {
                    c.origin_clean()
                } else {
                    true
                };
                CanvasOutcome::Bool(clean)
            }
            CanvasCall::Bitmap => {
                let bmp = if let Some(gl) = self.webgl.get_mut(&key) {
                    let img = gl.bitmap();
                    Some((img.width, img.height, img.rgba))
                } else {
                    self.canvases.get(&key).map(|c| {
                        let img = c.bitmap();
                        (img.width, img.height, img.rgba)
                    })
                };
                CanvasOutcome::Bitmap(bmp)
            }
            CanvasCall::SetImagePixels {
                key: src,
                width,
                height,
                data,
                origin_clean,
            } => {
                self.canvas_image_pixels
                    .insert(src, (width, height, data, origin_clean));
                CanvasOutcome::None
            }
        }
    }

    fn canvas_live_keys(&self) -> Vec<DomKey> {
        self.dom
            .lock()
            .unwrap()
            .all_node_ids()
            .into_iter()
            .filter(|id| self.canvases.contains_key(id) || self.webgl.contains_key(id))
            .collect()
    }

    fn canvas_take_dirty(&mut self) -> Vec<(DomKey, u32, u32, Vec<u8>)> {
        let keys = self.canvas_live_keys();
        let mut out = Vec::new();
        for key in keys {
            if let Some(c) = self.canvases.get_mut(&key) {
                if c.dirty() {
                    let img = c.take_bitmap();
                    out.push((key, img.width, img.height, img.rgba));
                }
            } else if let Some(gl) = self.webgl.get_mut(&key)
                && gl.dirty()
            {
                let img = gl.take_bitmap();
                out.push((key, img.width, img.height, img.rgba));
            }
        }
        out
    }

    fn webgl_call(&mut self, key: DomKey, op: &str, args: &[WebGlArg]) -> WebGlRet {
        self.webgl_dispatch(key, op, args)
    }
}

impl BrowserDomHost {
    /// Queue a CSP violation the tab thread recorded itself
    /// (record 124, M10 Rec 2): drained once per tick by the tab
    /// thread into its loader / the shell.
    pub fn push_csp_violation(&mut self, violation: pluto_net::csp::Violation) {
        self.pending_csp_violations.push(violation);
    }

    /// Take the queued self-recorded CSP violations (record 124).
    pub fn take_pending_csp_violations(&mut self) -> Vec<pluto_net::csp::Violation> {
        std::mem::take(&mut self.pending_csp_violations)
    }

    /// Whether the document's `sandbox` directive (if any) allows
    /// `token` (record 124, M10 Rec 2): no `sandbox` directive →
    /// allowed; otherwise the token must be in the effective set
    /// (the intersection across enforced policies). Used for
    /// `allow-scripts`, `allow-forms`, and `eval()`.
    pub fn sandbox_allows(&self, token: &str) -> bool {
        if self.frame_sandboxed && !self.frame_sandbox_tokens.iter().any(|t| t == token) { return false; }
        let Some(tokens) = self.csp.lock().unwrap().sandbox_tokens() else { return true; };
        tokens.contains(token)
    }

    /// Post-parse `document.write`: the implicit-`open()` path.
    /// The first write clears the document; the markup is parsed
    /// as a fragment and appended to `<body>`. M4 departure: there
    /// is no streaming script-created parser behind this — a
    /// second write appends another fragment instead of streaming
    /// into one parse. `<script>` elements written this way
    /// execute as parser-inserted (record 180): queued after
    /// the turn, nonce/hash-gated, no trust inheritance.
    fn write_after_parse(&mut self, text: &str) -> bool {
        if !self.implicit_open_done {
            self.clear_document();
            self.implicit_open_done = true;
        }
        let body = self.body();
        let Some(body) = body else {
            return false;
        };
        let dom_arc = Arc::clone(&self.dom);
        let mut dom = dom_arc.lock().unwrap();
        let before: std::collections::HashSet<NodeId> =
            dom.children(body).iter().copied().collect();
        let ok = self.set_fragment(&mut dom, body, text, false);
        if ok {
            // Record 180: written scripts are parser-inserted
            // into the implicit-open parse — they execute, but
            // under their own nonce/hash only (no trust
            // inheritance from the writer). Queue them through
            // the dynamic path with force-untrusted marking;
            // execution drains after this turn rather than
            // synchronously mid-parse (known simplification,
            // same shape as dynamic scripts).
            let mut stack: Vec<NodeId> = dom
                .children(body)
                .iter()
                .copied()
                .filter(|kid| !before.contains(kid))
                .collect();
            let mut written = Vec::new();
            while let Some(node) = stack.pop() {
                if dom.tag(node) == Some("script")
                    && self.started_scripts.contains(&node)
                    && !self.js_created_scripts.contains(&node)
                {
                    written.push(node);
                }
                stack.extend(dom.children(node).iter().copied());
            }
            for node in &written {
                self.started_scripts.remove(node);
                self.js_created_scripts.insert(*node);
                self.force_untrusted_scripts.insert(*node);
            }
            drop(dom);
            self.queue_dynamic_scripts_in_subtree(body);
            self.render_requested.set(true);
        }
        ok
    }

    /// Remove every child of `<html>` (the `document.open()`
    /// replacement step). The document node itself survives, so
    /// existing `document` wrappers stay valid; element wrappers
    /// for removed nodes go stale, per the generational keys.
    fn clear_document(&mut self) {
        let mut dom = self.dom.lock().unwrap();
        let Some(html) = dom
            .root()
            .and_then(|root| self.find_tag(&dom, root, "html"))
        else {
            return;
        };
        let kids: Vec<NodeId> = dom.children(html).to_vec();
        for kid in kids {
            dom.remove_from_parent(kid);
        }
        // Record 180: implicit open replaces the document but
        // leaves the html/head/body skeleton — without a body
        // the post-parse write path had nowhere to append and
        // every post-parse document.write returned false.
        let head = dom.create_element("head");
        let body = dom.create_element("body");
        dom.append_child(html, head);
        dom.append_child(html, body);
        dom.mark_dirty(html);
    }

    /// Inline `style` declarations for `key`, parsed from the
    /// element's `style` attribute (record 102): property names
    /// lowercased, values trimmed (case preserved — a computed
    /// value like a font name is case-sensitive). `!important`
    /// is stripped: a stylesheet `!important` beating inline is
    /// the known gap of this fallback.
    fn inline_style_declarations(&self, key: DomKey) -> Vec<(String, String)> {
        let dom = self.dom.lock().unwrap();
        let Some(node) = dom.get(key) else {
            return Vec::new();
        };
        let Some(style) = node
            .attrs
            .iter()
            .find(|(k, _)| k == "style")
            .map(|(_, v)| v.clone())
        else {
            return Vec::new();
        };
        style
            .split(';')
            .filter_map(|decl| {
                let (prop, val) = decl.split_once(':')?;
                let prop = prop.trim().to_ascii_lowercase();
                let val = val.split('!').next().unwrap_or("").trim().to_string();
                if prop.is_empty() || val.is_empty() {
                    None
                } else {
                    Some((prop, val))
                }
            })
            .collect()
    }
}

/// A shareable handle to one [`BrowserDomHost`]: the tab thread
/// keeps the `Rc` (to update viewport / sheet / parser between
/// navigations) while [`TabJs`] holds this wrapper as its
/// `Box<dyn DomHost>`. Both sides see the same host.
#[derive(Clone)]
pub struct SharedHost(pub Rc<std::sync::Mutex<BrowserDomHost>>);

// SAFETY: `SharedHost` is only ever entered on the tab thread
// that created it. QuickJS holds it as `Box<dyn DomHost>` on
// that thread; tok-js stores it in its process-wide host slot
// typed `Box<dyn DomHost + Send>`, but the one-per-process tok
// realm is likewise only entered from the owning tab thread
// (every `TabEngine` call site is tab-thread code), and
// tok_host's global host mutex serialises host entry. The `Rc`
// clones all live and drop on the tab thread; the `Send` bound
// is never used to actually move host access to another
// thread. The inner `Mutex` guards the host state itself.
unsafe impl Send for SharedHost {}

impl DomHost for SharedHost {
    fn validate(&self, key: DomKey) -> bool {
        self.0.lock().unwrap().validate(key)
    }
    fn document_element(&self) -> Option<DomKey> {
        self.0.lock().unwrap().document_element()
    }
    fn body(&self) -> Option<DomKey> {
        self.0.lock().unwrap().body()
    }
    fn get_element_by_id(&self, id: &str) -> Option<DomKey> {
        self.0.lock().unwrap().get_element_by_id(id)
    }
    fn named_elements(&self, known_revision: Option<u64>) -> (u64, Vec<(String, DomKey)>) {
        self.0.lock().unwrap().named_elements(known_revision)
    }
    fn fonts_state(&self) -> (bool, Vec<(String, String)>) {
        self.0.lock().unwrap().fonts_state()
    }
    fn text_content(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().text_content(key)
    }
    fn character_data(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().character_data(key)
    }
    fn set_text_content(&mut self, key: DomKey, text: &str) -> bool {
        self.0.lock().unwrap().set_text_content(key, text)
    }
    fn set_character_data(&mut self, key: DomKey, data: &str) -> bool {
        self.0.lock().unwrap().set_character_data(key, data)
    }
    fn get_attribute(&self, key: DomKey, name: &str) -> Option<String> {
        self.0.lock().unwrap().get_attribute(key, name)
    }
    fn set_attribute(&mut self, key: DomKey, name: &str, value: &str) -> bool {
        self.0.lock().unwrap().set_attribute(key, name, value)
    }
    fn request_restlye_and_layout(&mut self, key: DomKey) {
        self.0.lock().unwrap().request_restlye_and_layout(key)
    }
    fn geometry(&mut self, key: DomKey) -> Option<Geometry> {
        self.0.lock().unwrap().geometry(key)
    }
    fn hit_test(&mut self, x: f32, y: f32) -> Option<DomKey> {
        self.0.lock().unwrap().hit_test(x, y)
    }
    fn hit_test_all(&mut self, x: f32, y: f32) -> Vec<DomKey> {
        self.0.lock().unwrap().hit_test_all(x, y)
    }
    fn selection_boundaries(
        &mut self,
        anchor: (f64, f64),
        focus: (f64, f64),
    ) -> Option<((DomKey, u32), (DomKey, u32))> {
        self.0.lock().unwrap().selection_boundaries(anchor, focus)
    }
    fn box_metrics(&mut self, key: DomKey) -> Option<BoxMetrics> {
        self.0.lock().unwrap().box_metrics(key)
    }
    // Record 102: these were missing — the tab holds a
    // `SharedHost`, so without the forward `getComputedStyle`
    // and `innerText`'s `display: none` check read the trait
    // default (`None`) even though `BrowserDomHost` knows.
    fn computed_style(&mut self, key: DomKey, property: &str) -> Option<String> {
        self.0.lock().unwrap().computed_style(key, property)
    }
    fn computed_styles(&mut self, key: DomKey) -> Vec<(String, String)> {
        self.0.lock().unwrap().computed_styles(key)
    }
    // Record 175: these forwards were missing too (same trap as
    // record 102 above) — `Element.animate` and its controls
    // hit the trait defaults (`None` / no-op), so WAAPI never
    // reached the engine in the real browser at all.
    fn request_animate(&mut self, key: DomKey, spec: AnimateSpec) -> Option<u64> {
        self.0.lock().unwrap().request_animate(key, spec)
    }
    fn get_animations(&self, key: DomKey) -> Vec<AnimationInfo> {
        self.0.lock().unwrap().get_animations(key)
    }
    fn waapi_control(&mut self, key: DomKey, anim_id: u64, op: WaapiOp) {
        self.0.lock().unwrap().waapi_control(key, anim_id, op)
    }
    fn css_animation_control(&mut self, key: DomKey, name: &str, op: WaapiOp) {
        self.0.lock().unwrap().css_animation_control(key, name, op)
    }
    fn clear_animations(&mut self) {
        self.0.lock().unwrap().clear_animations()
    }
    fn set_scroll_offset(&mut self, key: DomKey, x: f64, y: f64) -> bool {
        self.0.lock().unwrap().set_scroll_offset(key, x, y)
    }
    fn request_viewport_scroll(&mut self, x: f64, y: f64) {
        self.0.lock().unwrap().request_viewport_scroll(x, y)
    }
    fn forced_flush_count(&self) -> u64 {
        self.0.lock().unwrap().forced_flush_count()
    }
    fn document_node(&self) -> Option<DomKey> {
        self.0.lock().unwrap().document_node()
    }
    fn head(&self) -> Option<DomKey> {
        self.0.lock().unwrap().head()
    }
    fn parent(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().parent(key)
    }
    fn children(&self, key: DomKey) -> Vec<DomKey> {
        self.0.lock().unwrap().children(key)
    }
    fn template_content(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().template_content(key)
    }

    fn attach_shadow(
        &mut self,
        key: DomKey,
        init: &ShadowInit,
    ) -> Result<DomKey, DomHostError> {
        self.0.lock().unwrap().attach_shadow(key, init)
    }
    fn shadow_options(&self, key: DomKey) -> Option<ShadowInit> {
        self.0.lock().unwrap().shadow_options(key)
    }
    fn assign_slot(
        &mut self,
        key: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        self.0.lock().unwrap().assign_slot(key, nodes)
    }
    fn shadow_root(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().shadow_root(key)
    }
    fn shadow_host(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().shadow_host(key)
    }
    fn shadow_mode(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().shadow_mode(key)
    }
    fn is_shadow_root(&self, key: DomKey) -> bool {
        self.0.lock().unwrap().is_shadow_root(key)
    }
    fn assigned_nodes(&self, key: DomKey, flatten: bool) -> Vec<DomKey> {
        self.0.lock().unwrap().assigned_nodes(key, flatten)
    }
    fn assigned_slot(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().assigned_slot(key)
    }
    fn tag_name(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().tag_name(key)
    }
    fn node_type(&self, key: DomKey) -> Option<u16> {
        self.0.lock().unwrap().node_type(key)
    }
    fn node_name(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().node_name(key)
    }
    fn namespace_uri(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().namespace_uri(key)
    }
    fn title(&self) -> Option<String> {
        self.0.lock().unwrap().title()
    }
    fn set_title(&mut self, title: &str) -> bool {
        self.0.lock().unwrap().set_title(title)
    }
    fn create_element(&mut self, tag: &str) -> Option<DomKey> {
        self.0.lock().unwrap().create_element(tag)
    }
    fn create_element_ns(&mut self, namespace: &str, tag: &str) -> Option<DomKey> {
        self.0.lock().unwrap().create_element_ns(namespace, tag)
    }
    fn create_document_fragment(&mut self) -> Option<DomKey> {
        self.0.lock().unwrap().create_document_fragment()
    }
    fn create_html_document(&mut self, title: Option<&str>) -> Option<DomKey> {
        self.0.lock().unwrap().create_html_document(title)
    }
    fn eval_allowed(&self) -> bool {
        self.0.lock().unwrap().eval_allowed()
    }
    fn create_text_node(&mut self, data: &str) -> Option<DomKey> {
        self.0.lock().unwrap().create_text_node(data)
    }
    fn create_comment(&mut self, data: &str) -> Option<DomKey> {
        self.0.lock().unwrap().create_comment(data)
    }
    fn create_processing_instruction(&mut self, target: &str, data: &str) -> Option<DomKey> {
        self.0
            .lock()
            .unwrap()
            .create_processing_instruction(target, data)
    }
    fn append_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        self.0.lock().unwrap().append_child(parent, child)
    }
    fn insert_before(
        &mut self,
        parent: DomKey,
        child: DomKey,
        sibling: Option<DomKey>,
    ) -> Result<(), DomHostError> {
        self.0.lock().unwrap().insert_before(parent, child, sibling)
    }
    fn remove_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        self.0.lock().unwrap().remove_child(parent, child)
    }
    fn replace_child(
        &mut self,
        parent: DomKey,
        old: DomKey,
        new: DomKey,
    ) -> Result<(), DomHostError> {
        self.0.lock().unwrap().replace_child(parent, old, new)
    }
    fn insert_nodes(
        &mut self,
        parent: DomKey,
        before: Option<DomKey>,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        self.0.lock().unwrap().insert_nodes(parent, before, nodes)
    }
    fn replace_all_children(
        &mut self,
        parent: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        self.0.lock().unwrap().replace_all_children(parent, nodes)
    }
    fn remove_attribute(&mut self, key: DomKey, name: &str) -> bool {
        self.0.lock().unwrap().remove_attribute(key, name)
    }
    fn has_attribute(&self, key: DomKey, name: &str) -> bool {
        self.0.lock().unwrap().has_attribute(key, name)
    }
    fn query_selector(&self, scope: DomKey, selector: &str) -> Option<DomKey> {
        self.0.lock().unwrap().query_selector(scope, selector)
    }
    fn query_selector_all(&self, scope: DomKey, selector: &str) -> Vec<DomKey> {
        self.0.lock().unwrap().query_selector_all(scope, selector)
    }
    fn inner_html(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().inner_html(key)
    }
    fn set_inner_html(&mut self, key: DomKey, html: &str) -> bool {
        self.0.lock().unwrap().set_inner_html(key, html)
    }
    fn insert_adjacent_html(&mut self, key: DomKey, position: &str, html: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .insert_adjacent_html(key, position, html)
    }
    fn parse_contextual_fragment(&mut self, context: DomKey, html: &str) -> Option<DomKey> {
        self.0
            .lock()
            .unwrap()
            .parse_contextual_fragment(context, html)
    }
    fn document_write(&mut self, text: &str) -> bool {
        self.0.lock().unwrap().document_write(text)
    }
    fn document_open(&mut self) -> bool {
        self.0.lock().unwrap().document_open()
    }
    fn document_close(&mut self) -> bool {
        self.0.lock().unwrap().document_close()
    }
    fn style_text(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().style_text(key)
    }
    fn set_style_text(&mut self, key: DomKey, css: &str) -> bool {
        self.0.lock().unwrap().set_style_text(key, css)
    }
    fn report_error(&self, message: &str) {
        self.0.lock().unwrap().report_error(message)
    }
    fn document_url(&self) -> Option<String> {
        self.0.lock().unwrap().document_url()
    }
    fn effective_base_url(&self) -> Option<String> {
        self.0.lock().unwrap().effective_base_url()
    }
    fn request_navigation(&mut self, url: &str, replace: bool) {
        self.0.lock().unwrap().request_navigation(url, replace)
    }
    fn set_document_url(&mut self, url: &str) {
        // Stage 16 Phase 3, Rec 8/9 (finisher): without this
        // forward, `pushState` / `replaceState` / same-document
        // hash changes hit the trait's no-op default and the URL
        // never moves — the realm and the shell silently disagree.
        self.0.lock().unwrap().set_document_url(url)
    }
    fn request_history_push(&mut self, url: &str, state_json: Option<&str>) {
        // Stage 16 Phase 3, Rec 8 (finisher): the same missing
        // forward dropped every `pushState` — the shell never
        // heard about it, so no entry was ever pushed.
        self.0.lock().unwrap().request_history_push(url, state_json)
    }
    fn request_history_replace(&mut self, url: &str, state_json: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .request_history_replace(url, state_json)
    }
    fn request_history_traversal(&mut self, delta: i32) {
        self.0.lock().unwrap().request_history_traversal(delta)
    }
    fn request_window_open(
        &mut self,
        url: &str,
        target: &str,
        noopener: bool,
        noreferrer: bool,
    ) -> u64 {
        self.0
            .lock()
            .unwrap()
            .request_window_open(url, target, noopener, noreferrer)
    }
    fn take_pending_window_opens(&mut self) -> Vec<WindowOpenRequest> {
        self.0.lock().unwrap().take_pending_window_opens()
    }
    fn resolve_window_open(&mut self, open_id: u64, tab_id: u64) {
        self.0.lock().unwrap().resolve_window_open(open_id, tab_id)
    }
    fn open_tab_id(&self, open_id: u64) -> Option<u64> {
        self.0.lock().unwrap().open_tab_id(open_id)
    }
    fn is_open_closed(&self, open_id: u64) -> bool {
        self.0.lock().unwrap().is_open_closed(open_id)
    }
    fn request_open_close(&mut self, open_id: u64) {
        self.0.lock().unwrap().request_open_close(open_id)
    }
    fn request_open_message(
        &mut self,
        open_id: u64,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        self.0.lock().unwrap().request_open_message(
            open_id,
            data_json,
            target_origin,
            source_origin,
        )
    }
    fn request_window_close(&mut self, target_tab_id: Option<u64>) {
        self.0.lock().unwrap().request_window_close(target_tab_id)
    }
    fn take_pending_window_closes(&mut self) -> Vec<Option<u64>> {
        self.0.lock().unwrap().take_pending_window_closes()
    }
    fn window_name(&self) -> String {
        self.0.lock().unwrap().window_name()
    }
    fn set_window_name(&mut self, name: &str) {
        self.0.lock().unwrap().set_window_name(name)
    }
    fn take_pending_window_name(&mut self) -> Option<String> {
        self.0.lock().unwrap().take_pending_window_name()
    }
    fn opener_tab_id(&self) -> Option<u64> {
        self.0.lock().unwrap().opener_tab_id()
    }
    fn set_opener(&mut self, opener_tab_id: Option<u64>, noopener: bool) {
        self.0.lock().unwrap().set_opener(opener_tab_id, noopener)
    }
    fn is_tab_closed(&self, tab_id: u64) -> bool {
        self.0.lock().unwrap().is_tab_closed(tab_id)
    }
    fn is_window_closed(&self) -> bool {
        self.0.lock().unwrap().is_window_closed()
    }
    fn mark_tab_closed(&mut self, tab_id: u64) {
        self.0.lock().unwrap().mark_tab_closed(tab_id)
    }
    fn request_cross_tab_message(
        &mut self,
        target_tab_id: u64,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        self.0.lock().unwrap().request_cross_tab_message(
            target_tab_id,
            data_json,
            target_origin,
            source_origin,
        )
    }
    fn take_pending_cross_tab_messages(&mut self) -> Vec<(u64, String, String, String)> {
        self.0.lock().unwrap().take_pending_cross_tab_messages()
    }
    fn request_frame_message(
        &mut self,
        key: DomKey,
        data_json: String,
        target_origin: String,
        source_origin: String,
    ) {
        self.0.lock().unwrap().request_frame_message(
            key,
            data_json,
            target_origin,
            source_origin,
        )
    }
    fn take_pending_frame_messages(
        &mut self,
    ) -> Vec<(DomKey, String, String, String)> {
        self.0.lock().unwrap().take_pending_frame_messages()
    }
    fn request_parent_message(
        &mut self,
        data_json: String,
        target_origin: String,
        source_origin: String,
        to_top: bool,
    ) {
        self.0.lock().unwrap().request_parent_message(
            data_json,
            target_origin,
            source_origin,
            to_top,
        )
    }
    fn take_pending_parent_messages(
        &mut self,
    ) -> Vec<(String, String, String, bool)> {
        self.0.lock().unwrap().take_pending_parent_messages()
    }
    fn frame_window_info(
        &self,
        key: DomKey,
    ) -> Option<pluto_js::host::FrameWindowInfo> {
        self.0.lock().unwrap().frame_window_info(key)
    }
    fn set_frame_window_info(
        &mut self,
        key: DomKey,
        info: Option<pluto_js::host::FrameWindowInfo>,
    ) {
        self.0.lock().unwrap().set_frame_window_info(key, info)
    }
    fn request_frame_navigate(&mut self, key: DomKey, url: String) {
        self.0.lock().unwrap().request_frame_navigate(key, url)
    }
    fn take_pending_frame_navigations(&mut self) -> Vec<(DomKey, String)> {
        self.0.lock().unwrap().take_pending_frame_navigations()
    }
    fn frame_tree_info(&self) -> Option<pluto_js::host::FrameTreeInfo> {
        self.0.lock().unwrap().frame_tree_info()
    }
    fn set_frame_tree_info(
        &mut self,
        info: Option<pluto_js::host::FrameTreeInfo>,
    ) {
        self.0.lock().unwrap().set_frame_tree_info(info)
    }
    fn request_top_navigation(&mut self, url: String) {
        self.0.lock().unwrap().request_top_navigation(url)
    }
    fn take_pending_top_navigations(&mut self) -> Vec<String> {
        self.0.lock().unwrap().take_pending_top_navigations()
    }
    fn document_origin(&self) -> Option<String> { self.0.lock().unwrap().document_origin() }
    fn set_document_origin(&mut self, origin: Option<String>) { self.0.lock().unwrap().set_document_origin(origin) }
    fn set_resolution_base_url(&mut self, url: Option<String>) { self.0.lock().unwrap().set_resolution_base_url(url) }
    fn set_frame_sandbox(&mut self, sandboxed: bool, tokens: Vec<String>) { self.0.lock().unwrap().set_frame_sandbox(sandboxed, tokens) }
    fn frame_sandbox_allows(&self, token: &str) -> bool { self.0.lock().unwrap().frame_sandbox_allows(token) }
    fn own_tab_id(&self) -> Option<u64> {
        self.0.lock().unwrap().own_tab_id()
    }
    fn attribute_names(&self, key: DomKey) -> Vec<String> {
        self.0.lock().unwrap().attribute_names(key)
    }
    fn clone_node(&mut self, key: DomKey, deep: bool) -> Option<DomKey> {
        self.0.lock().unwrap().clone_node(key, deep)
    }
    fn request_image(&mut self, url: &str, base_url: &str) {
        self.0.lock().unwrap().request_image(url, base_url)
    }
    fn decode_image_rgba(&mut self, bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        self.0.lock().unwrap().decode_image_rgba(bytes)
    }
    fn request_media(&mut self, key: DomKey, url: &str, base_url: &str, mime_hint: &str) {
        self.0
            .lock()
            .unwrap()
            .request_media(key, url, base_url, mime_hint)
    }
    fn request_track(&mut self, key: DomKey, track_idx: usize, url: &str, base_url: &str) {
        self.0
            .lock()
            .unwrap()
            .request_track(key, track_idx, url, base_url)
    }
    fn observe_mutation(
        &mut self,
        observer_id: u64,
        target: DomKey,
        options: MutationObserverOptions,
    ) -> bool {
        self.0
            .lock()
            .unwrap()
            .observe_mutation(observer_id, target, options)
    }
    fn disconnect_mutation_observer(&mut self, observer_id: u64) {
        self.0
            .lock()
            .unwrap()
            .disconnect_mutation_observer(observer_id);
    }
    fn take_mutation_records(&mut self, observer_id: u64) -> Vec<ObserverMutationRecord> {
        self.0.lock().unwrap().take_mutation_records(observer_id)
    }
    fn pending_mutation_observers(&self) -> Vec<u64> {
        self.0.lock().unwrap().pending_mutation_observers()
    }
    fn take_pending_mutation_observers(&mut self) -> Vec<u64> {
        self.0.lock().unwrap().take_pending_mutation_observers()
    }

    fn take_pending_slotchanges(&mut self) -> Vec<DomKey> {
        self.0.lock().unwrap().take_pending_slotchanges()
    }
    fn content_size(&mut self, key: DomKey) -> Option<(f64, f64)> {
        self.0.lock().unwrap().content_size(key)
    }
    fn observed_sizes(&mut self, key: DomKey) -> Option<pluto_js::ObservedSizes> {
        self.0.lock().unwrap().observed_sizes(key)
    }
    fn depth(&self, key: DomKey) -> Option<usize> {
        self.0.lock().unwrap().depth(key)
    }
    // ---- Stage 13 (M5 forms): delegate to the inner host ----
    fn is_form_control(&self, key: DomKey) -> bool {
        self.0.lock().unwrap().is_form_control(key)
    }
    fn input_type(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().input_type(key)
    }
    fn is_disabled(&self, key: DomKey) -> bool {
        self.0.lock().unwrap().is_disabled(key)
    }
    fn form_value(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().form_value(key)
    }
    fn form_default_value(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().form_default_value(key)
    }
    fn form_value_dirty(&self, key: DomKey) -> bool {
        self.0.lock().unwrap().form_value_dirty(key)
    }
    fn set_form_value(&mut self, key: DomKey, value: &str) -> bool {
        self.0.lock().unwrap().set_form_value(key, value)
    }
    fn form_checked(&self, key: DomKey) -> Option<bool> {
        self.0.lock().unwrap().form_checked(key)
    }
    fn set_form_checked(&mut self, key: DomKey, checked: bool) -> bool {
        self.0.lock().unwrap().set_form_checked(key, checked)
    }
    fn form_selected_index(&self, key: DomKey) -> Option<i64> {
        self.0.lock().unwrap().form_selected_index(key)
    }
    fn set_form_selected_index(&mut self, key: DomKey, index: i64) -> bool {
        self.0.lock().unwrap().set_form_selected_index(key, index)
    }
    fn form_options(&self, key: DomKey) -> Vec<DomKey> {
        self.0.lock().unwrap().form_options(key)
    }
    fn form_owner(&self, key: DomKey) -> Option<DomKey> {
        self.0.lock().unwrap().form_owner(key)
    }
    fn form_controls(&self, key: DomKey) -> Vec<DomKey> {
        self.0.lock().unwrap().form_controls(key)
    }
    fn document_forms(&self) -> Vec<DomKey> {
        self.0.lock().unwrap().document_forms()
    }
    fn form_entries(&self, key: DomKey, submitter: Option<DomKey>) -> Vec<(String, String)> {
        self.0.lock().unwrap().form_entries(key, submitter)
    }
    fn reset_form(&mut self, key: DomKey) -> bool {
        self.0.lock().unwrap().reset_form(key)
    }
    fn form_caret(&self, key: DomKey) -> Option<usize> {
        self.0.lock().unwrap().form_caret(key)
    }
    fn form_selection(&self, key: DomKey) -> Option<(usize, usize)> {
        self.0.lock().unwrap().form_selection(key)
    }
    fn set_form_selection(&mut self, key: DomKey, start: usize, end: usize) -> bool {
        self.0.lock().unwrap().set_form_selection(key, start, end)
    }
    fn insert_form_text(&mut self, key: DomKey, text: &str) -> Option<usize> {
        self.0.lock().unwrap().insert_form_text(key, text)
    }
    fn delete_form_text(&mut self, key: DomKey, backspace: bool) -> Option<usize> {
        self.0.lock().unwrap().delete_form_text(key, backspace)
    }
    fn custom_validity(&self, key: DomKey) -> Option<String> {
        self.0.lock().unwrap().custom_validity(key)
    }
    fn set_custom_validity(&mut self, key: DomKey, message: &str) -> bool {
        self.0.lock().unwrap().set_custom_validity(key, message)
    }
    fn active_element(&self) -> Option<DomKey> {
        self.0.lock().unwrap().active_element()
    }
    fn take_pending_focus(&mut self) -> Option<Option<DomKey>> {
        self.0.lock().unwrap().take_pending_focus()
    }
    fn focus_element(&mut self, key: DomKey) -> bool {
        self.0.lock().unwrap().focus_element(key)
    }
    fn blur_element(&mut self) {
        self.0.lock().unwrap().blur_element()
    }
    fn document_cookie(&self) -> Option<String> {
        self.0.lock().unwrap().document_cookie()
    }
    fn set_document_cookie(&mut self, cookie: &str) -> bool {
        self.0.lock().unwrap().set_document_cookie(cookie)
    }
    fn request_form_submit(&mut self, form: DomKey, submitter: Option<DomKey>) -> bool {
        self.0.lock().unwrap().request_form_submit(form, submitter)
    }
    fn take_pending_form_submits(&mut self) -> Vec<(DomKey, Option<DomKey>)> {
        self.0.lock().unwrap().take_pending_form_submits()
    }

    // Stage 15 (M7 Phase 3, Rec 8/9): 2D canvas.
    fn canvas_call(&mut self, key: DomKey, call: CanvasCall) -> CanvasOutcome {
        self.0.lock().unwrap().canvas_call(key, call)
    }
    fn canvas_live_keys(&self) -> Vec<DomKey> {
        self.0.lock().unwrap().canvas_live_keys()
    }
    fn canvas_take_dirty(&mut self) -> Vec<(DomKey, u32, u32, Vec<u8>)> {
        self.0.lock().unwrap().canvas_take_dirty()
    }
    fn webgl_call(&mut self, key: DomKey, op: &str, args: &[WebGlArg]) -> WebGlRet {
        self.0.lock().unwrap().webgl_call(key, op, args)
    }
}

/// Create the tab's JS engine (one realm per tab, fresh per
/// navigation via `navigate`). QuickJS is the default;
/// tok-js is explicit opt-in with logged QuickJS fallback
/// (see `TabEngine::new`). Returns the engine and the kind
/// actually running.
pub fn new_tab_js(kind: TabEngineKind) -> Result<(TabEngine, TabEngineKind), JsError> {
    TabEngine::new(kind, &RealmConfig::default())
}

// ------------------------------------------------------------------ storage
// + permissions backends (Stage 9 Rec 4 + Rec 11)
//
// The browser-side stores live in `storage.rs` / `permissions.rs`
// next to this file. They are declared here (rather than in
// `main.rs`) so this wave touches no file outside its scope:
// `crate::js_host::storage` / `crate::js_host::permissions`.
// A later tidy-up may move the two `mod` lines into `main.rs` and
// drop the `#[path]` attributes; the module paths are the only
// thing that would change.
//
// `localStorage` is shared across tabs and persisted to the
// profile; `sessionStorage` is per tab (a fresh store per
// [`TabBackends`], dropped — hence cleared — when the tab
// closes); permissions are shared and persisted, with grants
// expiring after ~90 days without a visit.

#[path = "storage.rs"]
pub mod storage;

#[path = "permissions.rs"]
pub mod permissions;

/// The per-tab storage + permissions backends: the shared,
/// profile-backed local store and permission store, plus this
/// tab's own session store. Built once per tab (in
/// `renderer.rs`, next to the `PlutoFetchBackend`); the tab
/// thread owns it for the tab's lifetime.
pub struct TabBackends {
    /// Shared `localStorage` + this tab's `sessionStorage`.
    pub storage: Arc<storage::PlutoStorageBackend>,
    /// Shared permission store.
    pub permissions: Arc<permissions::PlutoPermissionsBackend>,
}

/// Build the backends for a new tab over the process-wide
/// shared `localStorage` store (Stage 13 Rec 10a): every tab
/// gets a clone of the same `Arc<Mutex<LocalStorageStore>>`,
/// so interleaved `setItem`s from two tabs both survive.
/// `sessionStorage` stays per-tab (fresh store per tab).
pub fn new_tab_backends() -> TabBackends {
    new_tab_backends_with_shared(storage::shared_local_storage())
}

/// Build the backends for a new tab over an explicit shared
/// local store (tests and the future broker inject theirs).
pub fn new_tab_backends_with_shared(local: Arc<Mutex<storage::LocalStorageStore>>) -> TabBackends {
    let perms = Arc::new(Mutex::new(permissions::load_permissions()));
    TabBackends {
        storage: Arc::new(storage::PlutoStorageBackend::new(local)),
        permissions: Arc::new(permissions::PlutoPermissionsBackend::new(perms)),
    }
}

/// Persist the shared stores to the profile now (called after a
/// permission change lands through the backend, and — once the
/// wiring below lands — when a tab closes; `localStorage`
/// writes already save themselves on every mutation).
pub fn save_tab_backends(backends: &TabBackends) {
    backends.storage.save_local();
    backends.permissions.save();
}

// WIRING LANDED (Stage 13 — the follow-up this comment
// described is done): `TabJs::set_storage_backend` /
// `set_permissions_backend` exist in `pluto-js/src/tab.rs` and
// `TabState::tab_js` (`renderer.rs`) attaches the backends on
// realm creation; `TabJs::navigate` re-attaches them to the
// fresh realm on every navigation, so `localStorage` is shared
// across tabs and on disk, and `sessionStorage` survives
// reloads. Tab close flushes via `save_tab_backends` (which
// calls `PlutoStorageBackend::save_local`, a flush that always
// writes when dirty).

// ------------------------------------------------------------------ fetch
//
// `fetch()` over `pluto-net` (Recommendation 8): the binding builds
// the request, this backend runs it, and the loop resolves the
// promise — never the backend, never inline on a network thread.

/// The `fetch()` backend for one tab: a [`ResourceLoader`] plus the
/// document origin / epoch the CORS gate checks against.
///
/// # CORS gate (Stage 9 Rec 2, replacing the M4 same-origin gate)
///
/// Relative URLs resolve against the document base; the gate
/// compares parsed [`Origin`]s structurally (default-port
/// normalized, so `https://example.com:443` is same origin as
/// `https://example.com`), never serialized strings — two different
/// opaque origins both serialize to `"null"` but are never same
/// origin. An absolute cross-origin URL is NO LONGER rejected here:
/// it goes to `pluto-net` as a CORS fetch (`RequestMode::Cors`),
/// where the preflight / CORS check / opaque filtering run — the
/// real check lives browser-side in `pluto-net`, never in the realm
/// (`check_fetch_allowed` in `pluto-js` stays a pass-through; this
/// backend's gate stays authoritative).
///
/// `init.mode` / `init.credentials` are parsed in `pluto-js`
/// and ride `FetchRequest` (Stage 9 Rec 2): the backend enforces
/// `same-origin` mode here and threads `mode` / `credentials` /
/// `method` / `headers` to `pluto-net`, which runs the preflight
/// / CORS check / opaque filtering and the credentials rules.
/// `CredentialsMode::Include` is fully honoured by `pluto-net`
/// for any request that carries it.
///
/// Gate order at this hook point: scheme check → mixed-content
/// check → CORS (in `pluto-net`) → network. CSP `connect-src`
/// (M10) slots in BEFORE the CORS decision when it lands; the
/// no-op hook for it is `csp_pre_request_check` in `pluto-net`.
pub struct PlutoFetchBackend {
    /// Where `fetch()` goes (Stage 13 Rec 11): the direct
    /// loader in-process, the browser-side broker out-of-process.
    fetch: crate::broker::FetchSource,
    /// The tab thread's tokio runtime handle: `start_fetch` spawns
    /// the network task on it (the tab thread drives the runtime
    /// on its frame tick).
    handle: tokio::runtime::Handle,
    /// Document base URL, updated by the tab thread on navigation.
    base_url: Arc<Mutex<String>>,
    /// Effective base URL for resolving `fetch()` URLs (record
    /// 106): the first `<base href>`, resolved against
    /// `base_url`. Reset to the document URL on navigation; the
    /// tab thread sets it from the committed document.
    effective_base_url: Arc<Mutex<String>>,
    /// Document origin, from `base_url` via
    /// [`Origin::for_document`] (top-level navigation, no creator):
    /// a top-level `about:blank` or `data:` document is opaque, a
    /// normal URL is its tuple origin.
    origin: Arc<Mutex<Origin>>,
    /// Navigation epoch; a completion for a stale epoch resolves
    /// as `Cancelled` (the loop drops it anyway — belt and braces).
    epoch: Arc<AtomicU64>,
    next_request_id: AtomicU64,
    /// In-flight fetch cancellation tokens, by JS fetch id (Stage
    /// 16 Phase 3, Rec 11): `cancel_fetch` cancels the token, so
    /// `controller.abort()` really stops the socket work instead
    /// of only rejecting the JS promise (before this, `start_fetch`
    /// spawned with a fresh, never-stored token and the trait
    /// default `cancel_fetch` was a no-op). Removed when the fetch
    /// task ends (completion, error, or cancellation).
    tokens: Arc<std::sync::Mutex<std::collections::HashMap<u64, CancellationToken>>>,
    /// The shell-assigned tab id (Stage 11 Rec 4).
    tab_id: u64,
    /// Record 166: service-worker-internal fetches (script
    /// registration/update, Cache Storage `add`, the worker's
    /// own `fetch`) ride a bypass backend whose requests are
    /// stamped with `SW_BYPASS_TAB_ID` so the fetch-event
    /// interception in `FetchSource` never sees them.
    bypass_sw: bool,
}

impl PlutoFetchBackend {
    pub fn new(
        fetch: crate::broker::FetchSource,
        handle: tokio::runtime::Handle,
        base_url: &str,
        tab_id: u64,
    ) -> Self {
        Self {
            fetch,
            handle,
            base_url: Arc::new(Mutex::new(base_url.to_string())),
            effective_base_url: Arc::new(Mutex::new(base_url.to_string())),
            origin: Arc::new(Mutex::new(Origin::from_url(base_url))),
            epoch: Arc::new(AtomicU64::new(0)),
            next_request_id: AtomicU64::new(1),
            tokens: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            // Stage 11 Rec 4: the shell-assigned tab id, echoed
            // in every `fetch()` request instead of the old
            // hardcoded 0.
            tab_id,
            bypass_sw: false,
        }
    }

    /// The bypass twin (record 166): same fetch source, but
    /// requests are stamped so service worker fetch-event
    /// interception skips them.
    pub fn new_bypass_sw(
        fetch: crate::broker::FetchSource,
        handle: tokio::runtime::Handle,
        base_url: &str,
        tab_id: u64,
    ) -> Self {
        let mut backend = Self::new(fetch, handle, base_url, tab_id);
        backend.bypass_sw = true;
        backend
    }

    /// Re-point the gate at a new document (top-level navigation):
    /// the origin is the document origin of `url` with no creator
    /// (see [`Origin::for_document`]). The effective base resets
    /// to the document URL — no `<base>` is known until the new
    /// document commits; the tab thread then calls
    /// [`PlutoFetchBackend::set_effective_base_url`].
    pub fn set_base_url(&self, url: &str) {
        *self.base_url.lock().unwrap() = url.to_string();
        *self.effective_base_url.lock().unwrap() = url.to_string();
        *self.origin.lock().unwrap() = Origin::for_document(url, None, false);
    }

    /// Point `fetch()` URL resolution at the committed document's
    /// effective base (record 106): the tab thread calls this at
    /// commit with `document.effective_base_url()`. The origin
    /// and the mixed-content scheme check keep using the document
    /// URL — only resolution moves.
    pub fn set_effective_base_url(&self, url: &str) {
        *self.effective_base_url.lock().unwrap() = url.to_string();
    }

    /// Re-point the gate at a new document created by another
    /// document (`creator`): an `about:blank` iframe / popup or a
    /// `srcdoc` document inherits the creator's origin, unless
    /// `sandboxed` (a sandboxed iframe always gets a fresh opaque
    /// origin). No caller yet — iframes render no nested browsing
    /// context — but the seam is here so the iframe work does not
    /// have to re-derive the rule.
    #[allow(dead_code)]
    pub fn set_base_url_with_creator(&self, url: &str, creator: Option<&Origin>, sandboxed: bool) {
        *self.base_url.lock().unwrap() = url.to_string();
        *self.effective_base_url.lock().unwrap() = url.to_string();
        *self.origin.lock().unwrap() = Origin::for_document(url, creator, sandboxed);
    }

    pub fn set_document_origin_serialized(&self, url: &str, effective_base: &str, origin: &str) {
        *self.base_url.lock().unwrap() = url.to_string();
        *self.effective_base_url.lock().unwrap() = effective_base.to_string();
        *self.origin.lock().unwrap() = if origin == "null" { Origin::opaque() } else { Origin::from_url(origin) };
    }
    /// The document origin the gate checks against.
    #[allow(dead_code)]
    pub fn document_origin(&self) -> Origin {
        self.origin.lock().unwrap().clone()
    }

    /// Bump the epoch (navigation): in-flight fetches for the old
    /// document complete as `Cancelled`.
    pub fn set_epoch(&self, epoch: u64) {
        self.epoch.store(epoch, Ordering::SeqCst);
    }
}

impl FetchBackend for PlutoFetchBackend {
    /// The document origin, for the realm-side gate's early
    /// same-origin check (`check_fetch_allowed` in `pluto-js`).
    /// That check is defense in depth only — this backend's own
    /// gate above stays authoritative.
    fn document_origin(&self) -> Option<Origin> {
        Some(self.origin.lock().unwrap().clone())
    }

    fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
        let id = request.id;
        let send = |result: Result<FetchResponse, FetchError>| {
            let _ = done.send(FetchCompletion { id, result });
        };
        let resource = match self.build_request(&request, Destination::Fetch) {
            Ok(resource) => resource,
            Err(e) => {
                send(Err(e));
                return;
            }
        };
        let token = CancellationToken::new();
        self.tokens.lock().unwrap().insert(id, token.clone());
        let fetch = self.fetch.clone();
        let epoch = Arc::clone(&self.epoch);
        let start_epoch = epoch.load(Ordering::SeqCst);
        // `Response.type` (Stage 9 Rec 2): the backend computes it
        // from the final URL's origin against the document origin —
        // `pluto-net` zeroed the response (status 0, no headers, no
        // body) for opaque tainting, so status 0 is the opaque
        // signal; anything else is basic (same-origin) or cors.
        let doc_origin = self.origin.lock().unwrap().clone();
        let tokens = Arc::clone(&self.tokens);
        self.handle.spawn(async move {
            let outcome = match fetch.fetch_with(resource, token).await {
                Ok(response) => {
                    let response_type = if response.status.as_u16() == 0 {
                        ResponseType::Opaque
                    } else if Origin::from_url(&response.final_url.to_string())
                        .is_same_origin(&doc_origin)
                    {
                        ResponseType::Basic
                    } else {
                        ResponseType::Cors
                    };
                    Ok(FetchResponse {
                        status: response.status.as_u16(),
                        status_text: String::new(),
                        headers: response
                            .headers
                            .iter()
                            .map(|(name, value)| {
                                (name.to_string(), value.to_str().unwrap_or("").to_string())
                            })
                            .collect(),
                        body: response.body,
                        response_type,
                    })
                }
                Err(e) => Err(FetchError::Network(e.to_string())),
            };
            // Navigation epoch: a completion for the old document
            // resolves as Cancelled, never as a stale success.
            let outcome = if epoch.load(Ordering::SeqCst) != start_epoch {
                Err(FetchError::Cancelled)
            } else {
                outcome
            };
            tokens.lock().unwrap().remove(&id);
            let _ = done.send(FetchCompletion {
                id,
                result: outcome,
            });
        });
    }

    /// Cancel an in-flight fetch (Stage 16 Phase 3, Rec 11): the
    /// stored token stops the socket work — `controller.abort()`
    /// used to only reject the JS promise while the fetch ran to
    /// completion underneath. No-op when the fetch already ended
    /// (its token was removed on completion).
    fn cancel_fetch(&self, id: u64) {
        if let Some(token) = self.tokens.lock().unwrap().remove(&id) {
            token.cancel();
        }
    }

    /// Stream a fetch (Stage 16 Phase 3, Rec 12): headers resolve
    /// the promise, then chunks flow as `FetchStreamEvent`s on the
    /// realm's channel — the same mpsc → Networking Host-task
    /// bridge as the completion path. `Destination::Stream` carries
    /// its own caps (1 GiB / 600 s), so a long-lived stream is not
    /// killed by the whole-response 20 s / 10 MiB limits.
    fn start_stream_fetch(&self, request: FetchRequest, stream_tx: mpsc::Sender<FetchStreamEvent>) {
        let id = request.id;
        let resource = match self.build_request(&request, Destination::Stream) {
            Ok(resource) => resource,
            Err(e) => {
                let _ = stream_tx.send(FetchStreamEvent::Error { id, error: e });
                return;
            }
        };
        let token = CancellationToken::new();
        self.tokens.lock().unwrap().insert(id, token.clone());
        let fetch = self.fetch.clone();
        let doc_origin = self.origin.lock().unwrap().clone();
        let tokens = Arc::clone(&self.tokens);
        self.handle.spawn(async move {
            // Record 166: through `FetchSource::fetch_stream`
            // (not the loader/broker directly) so service
            // worker fetch-event interception sees streaming
            // `fetch()` exactly like document/subresource loads.
            let (mut rx, stream_cancel) = fetch.fetch_stream(resource, token.clone()).await;
            tokio::select! {
                _ = token.cancelled() => {
                    stream_cancel.cancel().await;
                    let _ = stream_tx.send(FetchStreamEvent::Error {
                        id,
                        error: FetchError::Cancelled,
                    });
                }
                _ = forward_stream_events(id, &mut rx, &token, &stream_tx, &doc_origin) => {}
            }
            stream_cancel.finish().await;
            tokens.lock().unwrap().remove(&id);
        });
    }
}

impl PlutoFetchBackend {
    /// Resolve + gate a `fetch()` request into a `ResourceRequest`
    /// (Stage 16 Phase 3, Rec 12: shared by `start_fetch` and
    /// `start_stream_fetch` — the gates are identical, only the
    /// destination differs). The gates, in order: http(s) scheme,
    /// mixed content, opaque-origin fail-closed, `mode:
    /// "same-origin"`. CORS / CSP / the blocker run in `pluto-net`.
    fn build_request(
        &self,
        request: &FetchRequest,
        destination: Destination,
    ) -> Result<ResourceRequest, FetchError> {
        let base = self.base_url.lock().unwrap().clone();
        // Record 106: `fetch()` URLs resolve against the
        // effective base (the `<base>` URL); the mixed-content
        // scheme check below still uses the document URL's
        // scheme, and the origin checks use the document origin.
        let resolve_base = self.effective_base_url.lock().unwrap().clone();
        let absolute = resolve_url(&resolve_base, &request.url);
        if !absolute.starts_with("http://") && !absolute.starts_with("https://") {
            return Err(FetchError::InvalidUrl(format!(
                "fetch: unsupported URL scheme in {absolute}"
            )));
        }
        // Mixed-content gate (Stage 5 also gates in the scheduler;
        // this is the fetch-API gate): an https page may not fetch
        // http.
        if base.starts_with("https://") && absolute.starts_with("http://") {
            return Err(FetchError::Network(format!(
                "mixed content blocked: {absolute} on an https page"
            )));
        }
        let doc_origin = self.origin.lock().unwrap().clone();
        if doc_origin.is_opaque() && !Origin::from_url(&absolute).is_same_origin(&doc_origin) {
            return Err(FetchError::InvalidUrl(format!(
                "cross-origin fetch from an opaque origin is blocked: {absolute}"
            )));
        }
        // `mode: "same-origin"` is enforced here, before any
        // network access: a cross-origin URL with that mode is a
        // TypeError, not a CORS request (Fetch §4.2). `mode:
        // "no-cors"` and `"cors"` go to `pluto-net`, which runs the
        // preflight / CORS check / opaque filtering.
        if request.mode == RequestMode::SameOrigin
            && !Origin::from_url(&absolute).is_same_origin(&doc_origin)
        {
            return Err(FetchError::InvalidUrl(format!(
                "same-origin fetch to a cross-origin URL is blocked: {absolute}"
            )));
        }
        Ok(ResourceRequest {
            request_id: self.next_request_id.fetch_add(1, Ordering::Relaxed),
            tab_id: if self.bypass_sw {
                pluto_js::bindings::service_worker::SW_BYPASS_TAB_ID
            } else {
                self.tab_id
            },
            epoch: self.epoch.load(Ordering::SeqCst),
            url: absolute,
            destination,
            priority: Priority::Medium,
            // Stage 9 Rec 2: `init.method` / `init.headers` /
            // `init.mode` / `init.credentials` ride the wire —
            // `pluto-net` validates the method/headers (CORS
            // safelists, forbidden headers, preflight) and applies
            // the mode/credentials rules. Nothing here decides
            // CORS; this backend only enforces the same-origin
            // mode above and the opaque-origin fail-closed rule.
            method: request.method.clone(),
            headers: request.headers.clone(),
            // `fetch()` is never an imageset fetch.
            is_imageset: false,
            mode: request.mode,
            credentials: request.credentials,
            origin: doc_origin.serialize(),
            top_level_site: doc_origin.serialize(),
            upgrade_insecure_requests: false,
            integrity: None,
            nonce: None,
            csp_trusted: false,
            no_referrer: false,
            // Record 166: the request body rides the wire too
            // (it was dropped here, so `fetch(url, {method:
            // 'POST', body})` silently sent no body; service
            // worker fetch events also read it).
            body: request.body.clone(),
        })
    }
}

/// Forward `ResourceEvent`s from a streaming fetch into
/// `FetchStreamEvent`s on the realm's channel, until the terminal
/// event, the token fires, or the realm goes away (send fails).
/// Returns when the stream ends for any of those reasons.
async fn forward_stream_events(
    id: u64,
    rx: &mut tokio::sync::mpsc::Receiver<ResourceEvent>,
    token: &CancellationToken,
    stream_tx: &mpsc::Sender<FetchStreamEvent>,
    doc_origin: &Origin,
) {
    loop {
        tokio::select! {
            _ = token.cancelled() => {
                let _ = stream_tx.send(FetchStreamEvent::Error {
                    id,
                    error: FetchError::Cancelled,
                });
                return;
            }
            event = rx.recv() => {
                let Some(event) = event else {
                    let _ = stream_tx.send(FetchStreamEvent::Error {
                        id,
                        error: FetchError::Network("stream ended".to_string()),
                    });
                    return;
                };
                let terminal = matches!(
                    event,
                    ResourceEvent::Done { .. }
                        | ResourceEvent::Error { .. }
                        | ResourceEvent::Cancelled { .. }
                );
                let mapped = map_stream_event(id, event, doc_origin);
                if stream_tx.send(mapped).is_err() {
                    return;
                }
                if terminal {
                    return;
                }
            }
        }
    }
}

/// One `ResourceEvent` → one `FetchStreamEvent`. The response type
/// is computed from the final URL's origin against the document
/// origin (same rule as the whole-response path: status 0 is the
/// opaque signal).
fn map_stream_event(id: u64, event: ResourceEvent, doc_origin: &Origin) -> FetchStreamEvent {
    match event {
        ResourceEvent::ResponseHeaders {
            status,
            url,
            headers,
            ..
        } => {
            let response_type = if status == 0 {
                ResponseType::Opaque
            } else if Origin::from_url(&url).is_same_origin(doc_origin) {
                ResponseType::Basic
            } else {
                ResponseType::Cors
            };
            FetchStreamEvent::Headers {
                id,
                status,
                status_text: String::new(),
                headers,
                response_type,
            }
        }
        ResourceEvent::BodyChunk { bytes, .. } => FetchStreamEvent::Chunk { id, bytes },
        ResourceEvent::Done { .. } => FetchStreamEvent::Done { id },
        ResourceEvent::Error { code, reason, .. } => {
            let error = if code == "cancelled" {
                FetchError::Cancelled
            } else {
                FetchError::Network(format!("{code}: {reason}"))
            };
            FetchStreamEvent::Error { id, error }
        }
        ResourceEvent::Cancelled { .. } => FetchStreamEvent::Error {
            id,
            error: FetchError::Cancelled,
        },
    }
}

/// The browser-side `WebSocket` backend (Stage 16 Phase 3, Rec 11):
/// the renderer never opens a socket — `connect` asks the shell
/// (over the tab's event channel) to run
/// `NetworkBroker::serve_websocket` in the browser process, and
/// `send` / `close` forward to that pump. The `events` sender the
/// trait hands to `connect` is the realm's own `WsEvent` channel —
/// the production backend does not use it: socket events come back
/// over IPC (`BrowserToRenderer::WebSocketEvent`) and the renderer
/// forwards them into the realm. `send` / `close` spawn their
/// forward on the tab runtime handle instead of blocking the tab
/// thread on the channel.
pub struct PlutoWebSocketBackend {
    /// The tab's event sender (to the shell).
    events: tokio::sync::mpsc::Sender<pluto_ipc::RendererToBrowser>,
    /// The tab thread's tokio runtime handle.
    handle: tokio::runtime::Handle,
}

impl PlutoWebSocketBackend {
    pub fn new(
        events: tokio::sync::mpsc::Sender<pluto_ipc::RendererToBrowser>,
        handle: tokio::runtime::Handle,
    ) -> Self {
        Self { events, handle }
    }
}

impl WebSocketBackend for PlutoWebSocketBackend {
    fn connect(&self, request: WsConnectRequest, _events: mpsc::Sender<WsEvent>) {
        let out = self.events.clone();
        self.handle.spawn(async move {
            let _ = out
                .send(pluto_ipc::RendererToBrowser::WebSocketOpen {
                    socket_id: request.id,
                    url: request.url,
                    protocols: request.protocols,
                    origin: request.origin,
                })
                .await;
        });
    }

    fn send(&self, id: u64, data: Vec<u8>, is_binary: bool) {
        let out = self.events.clone();
        self.handle.spawn(async move {
            let _ = out
                .send(pluto_ipc::RendererToBrowser::WebSocketSend {
                    socket_id: id,
                    data,
                    is_binary,
                })
                .await;
        });
    }

    fn close(&self, id: u64, code: Option<u16>, reason: String) {
        let out = self.events.clone();
        self.handle.spawn(async move {
            let _ = out
                .send(pluto_ipc::RendererToBrowser::WebSocketClose {
                    socket_id: id,
                    code,
                    reason,
                })
                .await;
        });
    }
}

// ------------------------------------------------------------------ runner
//
// The parser-seam driver (Recommendation 6's integration half):
// `pluto-html` pauses, queues, and writes; this runner executes.

/// How long the load path drives the loop after parsing (defer
/// scripts, `DOMContentLoaded`, timers / fetches the scripts
/// started). Bounded on purpose: the tab thread keeps driving the
/// loop on its frame tick afterwards, so a slow fetch or a
/// repeating timer is not lost — it just settles after commit.
const POST_PARSE_DRIVE_BUDGET: Duration = Duration::from_secs(1);

/// A script-execution request from a load task to the tab thread's
/// main loop. Loads run as `spawn_local` tasks on the tab thread's
/// current-thread runtime (so a second navigation can cancel the
/// first mid-flight — the tab thread's command loop stays live), but
/// a spawned task cannot borrow the tab's `TabJs` (`spawn_local`
/// futures must be `'static`), so execution is delegated back here:
/// the load task sends the request and awaits the one-shot reply,
/// and the main loop runs the script on the `TabJs` it owns. The
/// `DocumentWriter` nesting guard is raised by the LOAD task around
/// the round trip (see `LoadHooks::paused_script`), because the
/// parser lives in the load task, not the main loop.
pub enum ExecMsg {
    /// A parser-blocking classic script: execute now, at the pause.
    Classic {
        /// Navigation epoch of the load that sent this: the main
        /// loop drops requests whose epoch is not current (a load
        /// cancelled after sending must not execute in the new
        /// document's realm).
        epoch: u64,
        /// The `<script>` element (Stage 15, M7 Phase 1, Rec 11):
        /// the CSP gate reads its `nonce` before an inline script
        /// runs.
        node: NodeId,
        /// True for an inline script (no `src`): only inline
        /// scripts are CSP-gated at execution time — external
        /// scripts were already gated by the fetch pipeline.
        inline: bool,
        source: String,
        url: String,
        reply: oneshot::Sender<()>,
    },
    /// One queued script (defer / async), in queue order.
    Queued {
        epoch: u64,
        node: NodeId,
        src: Option<String>,
        bytes: Vec<u8>,
        reply: oneshot::Sender<()>,
    },
    /// The parse finished: drain the defer queue, fire
    /// `DOMContentLoaded`, drive the loop briefly, and return the
    /// document re-synced from the host's live `Dom`.
    ParseFinished {
        epoch: u64,
        // Boxed: a `Document` is far larger than the other
        // variants' payloads (clippy `large_enum_variant`).
        document: Box<Document>,
        reply: oneshot::Sender<Document>,
    },
}

/// The load-task side of script execution: implements
/// [`ScriptHooks`] for one navigation's load task. It never touches
/// the `TabJs` itself — every execution is an [`ExecMsg`] round trip
/// to the tab thread's main loop. It DOES own the parser-facing
/// duties: the `DocumentWriter` nesting guard around each execution
/// (the parser lives in this task), and re-pointing the host at the
/// parser's shared `Dom` on creation / encoding restart.
pub struct LoadHooks {
    /// Navigation epoch of this load (stamped on every request so
    /// the main loop can drop stale ones).
    epoch: u64,
    exec_tx: UnboundedSender<ExecMsg>,
    host: Rc<std::sync::Mutex<BrowserDomHost>>,
    /// Record 171 (no-JS mode): when false, the execution seams
    /// (`paused_script` / `async_ready` / the defer drain inside
    /// `parse_finished`) are no-ops — no `ExecMsg` is ever sent,
    /// so no realm is created to receive one. The parser-facing
    /// duties stay: the host still follows the parser's shared
    /// `Dom`, so relayouts, hit-tests, and form editing read the
    /// live document exactly as they do with JS on.
    scripting: bool,
    /// Fetch backends to re-point at the final URL's origin when
    /// the document commits (redirects cross origins:
    /// `google.com` → `www.google.com`). Empty in tests.
    fetch_backends: Vec<std::sync::Arc<PlutoFetchBackend>>,
    /// Serialized origin that must NOT follow the final URL:
    /// a sandboxed frame (`"null"`) or an `about:blank`/`srcdoc`
    /// frame inheriting its creator's origin. `None` = the
    /// origin is the final URL's own.
    fixed_origin: Option<String>,
    /// Resolution base that must survive the commit (an
    /// `about:blank` frame resolves against its parent's base).
    resolution_base: Option<String>,
}

impl LoadHooks {
    pub fn new(
        epoch: u64,
        exec_tx: UnboundedSender<ExecMsg>,
        host: Rc<std::sync::Mutex<BrowserDomHost>>,
    ) -> Self {
        Self::with_scripting(epoch, exec_tx, host, true)
    }

    /// Like [`LoadHooks::new`], with the view's scripting flag
    /// (record 171).
    pub fn with_scripting(
        epoch: u64,
        exec_tx: UnboundedSender<ExecMsg>,
        host: Rc<std::sync::Mutex<BrowserDomHost>>,
        scripting: bool,
    ) -> Self {
        Self {
            epoch,
            exec_tx,
            host,
            scripting,
            fetch_backends: Vec::new(),
            fixed_origin: None,
            resolution_base: None,
        }
    }

    /// Attach the tab's fetch backends + origin policy so
    /// `document_url_committed` can move them to the final
    /// URL's origin before the first script runs.
    pub fn with_fetch_backends(
        mut self,
        backends: Vec<std::sync::Arc<PlutoFetchBackend>>,
        fixed_origin: Option<String>,
        resolution_base: Option<String>,
    ) -> Self {
        self.fetch_backends = backends;
        self.fixed_origin = fixed_origin;
        self.resolution_base = resolution_base;
        self
    }

    /// Send one execution request and await its reply. A dropped
    /// main loop (tab closing) closes the reply channel, so this
    /// never hangs — it just proceeds without the execution.
    /// (`ParseFinished` returns a `Document`, so it builds its own
    /// reply channel in `parse_finished` instead of using this.)
    async fn round_trip(&self, make: impl FnOnce(oneshot::Sender<()>) -> ExecMsg) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.exec_tx.send(make(reply_tx)).is_err() {
            return;
        }
        let _ = reply_rx.await;
    }
}

impl ScriptHooks for LoadHooks {
    fn paused_script<'a>(
        &'a mut self,
        parser: &'a Rc<RefCell<Parser>>,
        paused: &'a ScriptPaused,
        bytes: &'a [u8],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>> {
        Box::pin(async move { self.paused_script_inner(parser, paused, bytes).await })
    }

    fn async_ready<'a>(
        &'a mut self,
        parser: &'a Rc<RefCell<Parser>>,
        ready: Vec<QueuedScript>,
        bytes_by_src: &'a std::collections::HashMap<String, Vec<u8>>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>> {
        Box::pin(async move { self.async_ready_inner(parser, ready, bytes_by_src).await })
    }

    fn parse_finished<'a>(
        &'a mut self,
        document: Document,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Document> + 'a>> {
        Box::pin(async move { self.parse_finished_inner(document).await })
    }

    fn parser_created(&mut self, parser: &Rc<RefCell<Parser>>) {
        // The load built the parser for this navigation: the host
        // follows its shared `Dom` from the first token.
        self.host
            .lock()
            .unwrap()
            .set_dom(parser.borrow().shared_dom());
        self.host
            .lock()
            .unwrap()
            .set_parser(Some(Rc::clone(parser)));
    }

    fn document_url_committed(&mut self, final_url: &str) {
        // Redirects cross origins (google.com → www.google.com):
        // the origin navigation started with is the REQUESTED
        // url's, so same-origin fetch() looked cross-origin and
        // got preflighted/CORS-blocked. Move host + fetch
        // backends to the final URL before any script runs.
        // Sandboxed / inherited-origin frames keep their fixed
        // origin; only the URL moves.
        let origin = self
            .fixed_origin
            .clone()
            .unwrap_or_else(|| Origin::for_document(final_url, None, false).serialize());
        {
            let mut host = self.host.lock().unwrap();
            host.set_base_url(final_url);
            host.set_document_origin_override(Some(origin.clone()));
        }
        let effective = self
            .resolution_base
            .clone()
            .unwrap_or_else(|| final_url.to_string());
        for backend in &self.fetch_backends {
            backend.set_document_origin_serialized(final_url, &effective, &origin);
        }
    }

    fn set_document_csp(&mut self, policies: pluto_net::csp::PolicySet) {
        // Stage 15 (M7 Phase 1, Rec 11): stash the document's CSP
        // on the shared host before the first chunk is fed, so the
        // tab thread's script gate reads the CURRENT document's
        // policies in both fetch modes.
        self.host.lock().unwrap().set_csp_policies(policies);
    }

    fn extend_document_csp(&mut self, policy: &str, report_only: bool) {
        // Record 124 (M10 Rec 2): a `<meta http-equiv=
        // "Content-Security-Policy">` parsed mid-document extends
        // the host's policy set — the SAME Arc the script gate
        // (`ScriptExecutor`) and the host's own `eval_allowed` /
        // `sandbox_allows` read, so inline scripts parsed after
        // the meta are gated under it at once. The fetch-side
        // scheduler is extended by the load itself (in-process)
        // or via the shell (broker mode).
        self.host
            .lock()
            .unwrap()
            .csp_policies()
            .lock()
            .unwrap()
            .add_meta_policy(policy, report_only);
    }

    fn record_csp_violation(&mut self, violation: pluto_net::csp::Violation) {
        // Record 124 (M10 Rec 2): the load refused something
        // (a `data:` script) — queue the violation on the host;
        // the tab thread drains it once per tick into its loader
        // / the shell.
        self.host.lock().unwrap().push_csp_violation(violation);
    }

    fn parser_restarted(&mut self, parser: &Rc<RefCell<Parser>>) {
        // An encoding restart swaps the parser — and its arena —
        // for a fresh one: the host must follow it.
        self.host
            .lock()
            .unwrap()
            .set_dom(parser.borrow().shared_dom());
        self.host
            .lock()
            .unwrap()
            .set_parser(Some(Rc::clone(parser)));
    }
}

impl LoadHooks {
    async fn paused_script_inner(
        &mut self,
        parser: &Rc<RefCell<Parser>>,
        paused: &ScriptPaused,
        bytes: &[u8],
    ) {
        // Record 171: no-JS mode never executes (the load does
        // not even fetch the bytes; this is the belt).
        if !self.scripting {
            return;
        }
        // Parser-blocking scripts are always classic (the parser
        // never pauses for defer / async / module scripts). The
        // `DocumentWriter` nesting level is raised around the
        // execution, so a `document.open()` from this script is
        // ignored per spec (and a `document.write` lands at the
        // insertion point).
        let url = paused
            .src
            .clone()
            .unwrap_or_else(|| "inline.js".to_string());
        let source = String::from_utf8_lossy(bytes).into_owned();
        parser.borrow_mut().document_writer().enter_script();
        let epoch = self.epoch;
        self.round_trip(|reply| ExecMsg::Classic {
            epoch,
            node: paused.script,
            inline: paused.inline,
            source,
            url,
            reply,
        })
        .await;
        parser.borrow_mut().document_writer().exit_script();
    }

    async fn async_ready_inner(
        &mut self,
        parser: &Rc<RefCell<Parser>>,
        ready: Vec<QueuedScript>,
        bytes_by_src: &std::collections::HashMap<String, Vec<u8>>,
    ) {
        // Record 171: no-JS mode never executes.
        if !self.scripting {
            return;
        }
        // Arrival order only — the queue already ordered them. Each
        // async script also runs under the nesting guard (it
        // executes during the parse, so `document.write` from it
        // must land at the insertion point too).
        for script in ready {
            let bytes = script
                .src
                .as_ref()
                .and_then(|src| bytes_by_src.get(src))
                .cloned()
                .unwrap_or_default();
            parser.borrow_mut().document_writer().enter_script();
            let epoch = self.epoch;
            self.round_trip(|reply| ExecMsg::Queued {
                epoch,
                node: script.script,
                src: script.src,
                bytes,
                reply,
            })
            .await;
            parser.borrow_mut().document_writer().exit_script();
        }
    }

    async fn parse_finished_inner(&mut self, document: Document) -> Document {
        // Record 171 (no-JS mode): no defer drain, no
        // `DOMContentLoaded`, no realm round trip. The host
        // still takes the finished document's sheet/base (the
        // `finish_page` preamble), so relayouts re-sync from
        // the live `Dom` with the right styles.
        if !self.scripting {
            self.host.lock().unwrap().set_parser(None);
            self.host.lock().unwrap().set_document(&document);
            return document;
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .exec_tx
            .send(ExecMsg::ParseFinished {
                epoch: self.epoch,
                document: Box::new(document),
                reply: reply_tx,
            })
            .is_err()
        {
            // The main loop is gone; the caller cannot use the
            // document anyway. Return an empty one rather than
            // hanging on the reply.
            return Document::from_parts(Dom::new(), Stylesheet::default(), "");
        }
        match reply_rx.await {
            Ok(document) => document,
            Err(_) => Document::from_parts(Dom::new(), Stylesheet::default(), ""),
        }
    }
}

/// The main-loop side of script execution: runs scripts on the
/// `TabJs` the tab thread owns. One is created per [`ExecMsg`] (it
/// holds the shared host handle plus the CSP gate).
pub struct ScriptExecutor {
    host: Rc<std::sync::Mutex<BrowserDomHost>>,
    /// The CSP gate for inline scripts (Stage 15, M7 Phase 1,
    /// Rec 11): the tab loader's current document policies plus the
    /// document origin. `None` when the tab has no loader policies
    /// (tests) — then everything is allowed, as before.
    csp: Option<(
        std::sync::Arc<std::sync::Mutex<pluto_net::csp::PolicySet>>,
        Origin,
    )>,
}

impl ScriptExecutor {
    pub fn new(
        host: Rc<std::sync::Mutex<BrowserDomHost>>,
        csp: Option<(
            std::sync::Arc<std::sync::Mutex<pluto_net::csp::PolicySet>>,
            Origin,
        )>,
    ) -> Self {
        Self { host, csp }
    }

    /// The violation for a blocked inline script (record 124,
    /// M10 Rec 2): `None` when the script is allowed (or there
    /// are no policies). The document URL is the host's effective
    /// base URL. This subsumes the old boolean
    /// `inline_script_allowed` (Stage 15, Rec 11) — the caller
    /// records the violation instead of just skipping.
    fn inline_script_violation(
        &self,
        node: NodeId,
        source: &str,
    ) -> Option<pluto_net::csp::Violation> {
        let Some((policies, origin)) = &self.csp else {
            return None;
        };
        let (nonce, document_url, trusted) = {
            let host = self.host.lock().unwrap();
            (
                host.node_attr(node, "nonce"),
                host.effective_base_url().unwrap_or_default(),
                // CSP strict-dynamic record: inherited trust
                // (dynamically inserted by a trusted script)
                // passes a 'strict-dynamic' list inline too.
                host.script_is_trusted(node),
            )
        };
        let policies = policies.lock().unwrap();
        pluto_net::csp::inline_script_violation(
            &policies,
            origin,
            nonce.as_deref(),
            source.as_bytes(),
            &document_url,
            trusted,
        )
    }

    /// Whether script `node` is `'strict-dynamic'`-trusted
    /// while it runs (CSP strict-dynamic record): inherited
    /// trust recorded by the host, or its own nonce/integrity
    /// (external) / content hash (inline) matching the document
    /// policy. Scripts it dynamically inserts inherit this.
    fn script_trusted(&self, node: NodeId, source: &str, inline: bool) -> bool {
        let (nonce, integrity, inherited) = {
            let host = self.host.lock().unwrap();
            (
                host.node_attr(node, "nonce"),
                host.node_attr(node, "integrity"),
                host.script_is_trusted(node),
            )
        };
        if inherited {
            return true;
        }
        let Some((policies, _)) = &self.csp else {
            return false;
        };
        let policies = policies.lock().unwrap();
        pluto_net::csp::script_element_trusted(
            &policies,
            nonce.as_deref(),
            integrity.as_deref(),
            inline.then_some(source.as_bytes()),
        )
    }

    /// Whether the document's `sandbox` directive (if any) allows
    /// scripts (record 124, M10 Rec 2): no policies, or no
    /// `sandbox` directive, → allowed. A sandboxed document
    /// without `allow-scripts` runs no script at all.
    fn sandbox_allows_scripts(&self) -> bool {
        let Some((policies, _)) = &self.csp else {
            return true;
        };
        let Some(tokens) = policies.lock().unwrap().sandbox_tokens() else {
            return true;
        };
        tokens.contains("allow-scripts")
    }

    /// Execute one classic script. Errors are recorded at the
    /// per-script boundary inside `eval_script`; only a
    /// realm-killing error escapes it (the tab thread reads
    /// `TabJs::realm_poisoned`).
    pub fn exec_classic(
        &mut self,
        tab: &mut TabEngine,
        node: NodeId,
        source: &str,
        url: &str,
        inline: bool,
    ) {
        // Record 124 (M10 Rec 2): a sandboxed document without
        // `allow-scripts` runs NO script — inline or external.
        // (Sandbox blocks are not CSP violations: nothing is
        // recorded for them.)
        if !self.sandbox_allows_scripts() {
            eprintln!("[pluto] sandbox blocked script ({url})");
            return;
        }
        // Stage 15 (M7 Phase 1, Rec 11): a CSP-blocked inline
        // script never runs — it is skipped, not executed.
        // Record 124: the block is recorded as a violation now
        // (console drain / event / report), not just logged.
        if inline && let Some(violation) = self.inline_script_violation(node, source) {
            self.host.lock().unwrap().push_csp_violation(violation);
            eprintln!(
                "[pluto] CSP blocked inline script ({url}) nonce={:?}",
                self.host.lock().unwrap().node_attr(node, "nonce")
            );
            return;
        }
        // CSP strict-dynamic record: while this script runs it
        // is the inserter whose trust dynamically inserted
        // scripts inherit.
        let trusted = self.script_trusted(node, source, inline);
        self.host
            .lock()
            .unwrap()
            .note_script_executing(node, trusted);
        tab.set_current_script(Some(node));
        // Record 180 diagnostic: name slow scripts — a budget
        // kill with no script identity is undebuggable (the
        // YouTube skeleton hunt).
        let started = std::time::Instant::now();
        if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() {
            eprintln!(
                "[pluto] exec classic {url} ({} bytes) head={:?}",
                source.len(),
                &source.chars().take(80).collect::<String>()
            );
        }
        let result = tab.eval_script(source, url);
        let elapsed = started.elapsed();
        if elapsed > std::time::Duration::from_secs(1) {
            eprintln!(
                "[pluto] slow script {url} ({} bytes) took {:.1}s",
                source.len(),
                elapsed.as_secs_f64()
            );
        }
        tab.set_current_script(None);
        self.host.lock().unwrap().script_finished_executing(node);
        if let Err(e) = result {
            eprintln!("[pluto] script killed the realm ({url}): {e}");
        }
    }

    /// Execute one queued script (defer / async): classic scripts
    /// run now, modules run loop-driven (`start_module_async` —
    /// a module that top-level-awaits a host event is driven
    /// across turns, never through the watchdog-poisoning
    /// `await_promise` path). A failed external fetch (empty
    /// bytes under a `src`) is skipped — the script element fires
    /// an `error` event in a later wave; today it is logged.
    pub fn exec_queued(
        &mut self,
        tab: &mut TabEngine,
        node: NodeId,
        src: Option<String>,
        bytes: Vec<u8>,
    ) {
        if src.is_some() && bytes.is_empty() {
            eprintln!("[pluto] skipping script {node:?} (fetch failed)");
            return;
        }
        let source = if src.is_some() {
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            // Inline text comes from the host's live `Dom` — the
            // parser's arena is swapped for a dummy by
            // `finish_document`, so the parser must not be read
            // here (defer scripts run after the parse).
            self.host.lock().unwrap().inline_script_text(node)
        };
        let is_module = {
            let dom = self.host.lock().unwrap().dom_snapshot();
            dom.attr(node, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("module"))
        };
        // An inline module's imports resolve against the document
        // base URL (Stage 12 Rec 1) — "inline.js" is not a URL, so
        // the resolver could never join against it. A classic inline
        // script keeps the friendly name (it only labels errors).
        // Record 106: the document base URL is the *effective*
        // base (the `<base>` URL when one is present).
        let inline = src.is_none();
        let url = match src {
            Some(src) => src,
            None if is_module => self
                .host
                .lock()
                .unwrap()
                .effective_base_url()
                .unwrap_or_default(),
            None => "inline.js".to_string(),
        };
        if is_module {
            // Record 124 (M10 Rec 2): modules are gated like
            // classic scripts. The sandbox gate first (no
            // `allow-scripts` → no module runs, inline or
            // external), then the inline CSP gate — inline
            // modules bypassed `exec_classic`'s gate until now,
            // so a `script-src 'none'` page still ran them.
            // External modules were already fetch-gated; only
            // inline ones need the CSP check here.
            if !self.sandbox_allows_scripts() {
                eprintln!("[pluto] sandbox blocked module ({url})");
                return;
            }
            if inline && let Some(violation) = self.inline_script_violation(node, &source) {
                self.host.lock().unwrap().push_csp_violation(violation);
                eprintln!("[pluto] CSP blocked inline module ({url})");
                return;
            }
            // CSP strict-dynamic record: the module is the
            // inserter while it starts; its later async turns
            // (top-level await resumptions, timers) run outside
            // this bracket and inherit nothing — known
            // simplification, same as the host stack docs.
            let trusted = self.script_trusted(node, &source, inline);
            self.host
                .lock()
                .unwrap()
                .note_script_executing(node, trusted);
            if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() {
                eprintln!(
                    "[pluto] exec module {} ({} bytes) head={:?}",
                    &url.chars().take(120).collect::<String>(),
                    source.len(),
                    &source.chars().take(80).collect::<String>()
                );
            }
            let result = tab.start_module_async(&url, &source);
            self.host.lock().unwrap().script_finished_executing(node);
            if let Err(e) = result {
                eprintln!("[pluto] module killed the realm ({url}): {e}");
            }
        } else {
            self.exec_classic(tab, node, &source, &url, inline);
        }
    }

    /// The parse finished: drain the defer queue in document order,
    /// fire `DOMContentLoaded`, drive the loop briefly, and return
    /// the document re-synced from the host's live `Dom` (JS
    /// mutations made during the parse / defer drain live there).
    pub fn finish_page(&mut self, tab: &mut TabEngine, document: Document) -> Document {
        // The parser is done: the host's `document.write` takes the
        // post-parse implicit-`open()` path from here on.
        self.host.lock().unwrap().set_parser(None);
        self.host.lock().unwrap().set_document(&document);
        // Defer scripts (classic + module), in document order,
        // before `DOMContentLoaded`. A throwing defer script is
        // recorded at its own boundary and never blocks the rest.
        if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() { eprintln!("[pluto] finish_page defer={}", document.defer_scripts.len()); }
        let defer: Vec<NodeId> = document.defer_scripts.clone();
        for node in defer {
            let held = document
                .held_scripts
                .iter()
                .find(|h| h.node == node)
                .cloned();
            let Some(held) = held else {
                continue;
            };
            self.exec_queued(tab, node, held.src, held.bytes);
        }
        // `DOMContentLoaded`: dispatched on the document as a task,
        // so listeners registered by the defer scripts run on the
        // loop, not inline here.
        if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() { eprintln!("[pluto] finish_page DCL"); }
        if let Some(doc) = self.host.lock().unwrap().document_node() {
            tab.dispatch_event(doc, "DOMContentLoaded", false);
        }
        // Drive the loop briefly so timers / fetches / modules the
        // scripts started settle promptly; the tab thread keeps
        // driving afterwards on its frame tick.
        if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() { eprintln!("[pluto] finish_page drive1"); }
        if let Err(e) = tab.drive_until_idle_or_timeout(POST_PARSE_DRIVE_BUDGET) {
            eprintln!("[pluto] post-parse drive failed: {e}");
        }
        // `load`: dispatched on the window as a task, after
        // `DOMContentLoaded` and the brief drive — record 126 (M10
        // Rec 13). testharness.js (and real pages) wait for this
        // event; without it no testharness file ever completes.
        // v1 fires at parse completion and does not wait for
        // in-flight subresources — see `dispatch_window_load`.
        if std::env::var_os("PLUTO_SCRIPT_LOG").is_some() { eprintln!("[pluto] finish_page load"); }
        tab.dispatch_window_load();
        // Drive again so the queued load task (tok-js queues
        // window events) and load handlers' setTimeout(0) run
        // even when nothing else wakes the tab thread — a
        // static page otherwise never delivers load headless
        // (WPT A/B: testharness completion never fired).
        if let Err(e) = tab.drive_until_idle_or_timeout(POST_PARSE_DRIVE_BUDGET) {
            eprintln!("[pluto] post-load drive failed: {e}");
        }
        // JS mutations made during the parse / defer drain live in
        // the host's `Dom`; the `Document` handed to the layout
        // actor must be re-synced from it.
        let live = self.host.lock().unwrap().dom_snapshot();
        document.with_dom(live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Test-only: the top-level import was removed by `cargo clippy --fix`
    // (unused in lib code) but the fetch-gate tests below need it.
    use crate::renderer::{LayoutJob, layout_thread};
    use pluto_ipc::CredentialsMode;
    use pluto_js::{JsValue, RealmConfig, TabJs};
    use pluto_net::ResourceLoader;
    use std::sync::mpsc;

    /// Serialises the flush-driving tests (record 102): forced
    /// flushes bump the process-wide perf counter, so the thrash
    /// test's exact global delta (`== 6`) only holds when no
    /// other test flushes inside its window. Every test that
    /// drives a forced flush holds this guard for its whole body
    /// (poisoning-tolerant: a panicking holder must not wedge
    /// the rest of the suite).
    static FLUSH_TEST_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn flush_test_guard() -> std::sync::MutexGuard<'static, ()> {
        FLUSH_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A `TabJs` over a real layout actor thread, with the host's
    /// `Dom` holding `<div id="box">start</div>`.
    fn thrash_setup() -> (TabJs, Rc<std::sync::Mutex<BrowserDomHost>>) {
        let (layout_tx, layout_rx) = mpsc::channel::<LayoutJob>();
        std::thread::spawn(move || layout_thread(layout_rx));
        let html =
            "<!doctype html><html><head></head><body><div id=\"box\">start</div></body></html>";
        let host = BrowserDomHost::new(
            Arc::new(Mutex::new(pluto_html::parse(html))),
            layout_tx,
            (1024.0, 768.0),
            ElementState::default(),
            "http://127.0.0.1/",
            Rc::new(std::sync::Mutex::new(Vec::new())),
            Rc::new(Cell::new(false)),
            0,
        );
        let host_rc = Rc::new(std::sync::Mutex::new(host));
        let mut tab = TabJs::new(&RealmConfig::default()).expect("realm");
        tab.set_dom_host(Box::new(SharedHost(Rc::clone(&host_rc))));
        (tab, host_rc)
    }

    /// M4 (Rec 7): a read/write loop flushes once per iteration BY
    /// DESIGN — every `getBoundingClientRect` after a write forces
    /// a synchronous layout — while batched writes flush exactly
    /// once, on the single read at the end.
    #[test]
    fn layout_thrash_read_write_loop_flushes_per_iteration() {
        let _guard = flush_test_guard();
        let (mut tab, host) = thrash_setup();
        // Stage 12 Rec 11: the host count routes into the
        // process-wide perf counters too — the delta across these
        // scripts matches the host count exactly. (The global is
        // process-wide, so this test holds `FLUSH_TEST_GUARD`:
        // any other flush-driving test in this binary would
        // otherwise land inside the window and break the delta.)
        let perf_before = perf::global().lock().unwrap().forced_flushes;
        tab.eval_script(
            "const box = document.getElementById('box'); \
             for (let i = 0; i < 5; i++) { box.textContent = 'x' + i; box.getBoundingClientRect(); }",
            "thrash.js",
        )
        .expect("loop script runs");
        assert_eq!(
            host.lock().unwrap().forced_flush_count(),
            5,
            "one forced flush per read-after-write"
        );
        tab.eval_script(
            // `box` is the `const` the first script declared in this
            // realm; redeclaring it would throw, so reuse it.
            "for (let i = 0; i < 5; i++) { box.textContent = 'y' + i; } \
             globalThis.lastRect = box.getBoundingClientRect();",
            "thrash.js",
        )
        .expect("batched script runs");
        assert_eq!(
            host.lock().unwrap().forced_flush_count(),
            6,
            "batched writes flush once, on the single read"
        );
        // Stage 12 Rec 11: the perf global saw the same six
        // flushes the host counted.
        assert_eq!(
            perf::global().lock().unwrap().forced_flushes - perf_before,
            6,
            "perf global tracks the host's forced flushes"
        );
        // The flushed rect is real geometry, not the zero fallback:
        // the div holds text, so it has a positive width.
        let width = tab
            .eval_value("globalThis.lastRect.width")
            .expect("read the rect width")
            .as_number()
            .expect("width is a number");
        assert!(width > 0.0, "flushed rect has a positive width");
        // And the batched writes landed: the last one wins.
        let host = host.lock().unwrap();
        let key = host.get_element_by_id("box").expect("box still there");
        assert_eq!(host.text_content(key).as_deref(), Some("y4"));
    }

    // ------------------------------------------- Record 102 (APIs)
    //
    // The same bindings through the PRODUCTION host
    // (`BrowserDomHost` + the real layout actor): real boxes,
    // real computed styles, real scroll staging — the values the
    // test host can only fake.

    #[test]
    fn record102_metrics_through_the_production_host() {
        let _guard = flush_test_guard();
        let (mut tab, host) = thrash_setup();
        tab.eval_script(
            // The write dirties the DOM, so this read flushes and
            // builds the retained tree (the thrash test's pattern
            // — this harness runs no frame tick).
            "const box = document.getElementById('box'); \
             box.textContent = 'start!'; \
             box.getBoundingClientRect();",
            "record102.js",
        )
        .expect("setup script runs");
        // Consume the dirty bits: the assertions below read from
        // the retained tree (fast clean reads) instead of forcing
        // a full rebuild per read, which flakes under parallel
        // load on a small box (5 s geometry timeout).
        host.lock().unwrap().clear_dirty();
        tab.eval_script(
            "globalThis.__cw = box.clientWidth; \
             globalThis.__sw = box.scrollWidth; \
             globalThis.__ot = box.offsetTop; \
             globalThis.__op = box.offsetParent === document.body ? 1 : 0;",
            "record102.js",
        )
        .expect("metrics script runs");
        // Viewport 1024, UA body margin 8: the block div fills
        // 1024 - 2*8 = 1008 and has no overflow; it sits exactly
        // at <body>'s padding origin, so offsetTop is 0, and its
        // offset parent is <body>.
        assert_eq!(read_num(&mut tab, "__cw"), 1008.0);
        assert_eq!(read_num(&mut tab, "__sw"), 1008.0);
        assert_eq!(read_num(&mut tab, "__ot"), 0.0);
        assert_eq!(read_num(&mut tab, "__op"), 1.0, "offsetParent is body");
    }

    #[test]
    fn record102_scroll_setter_stages_a_pending_scroll() {
        let _guard = flush_test_guard();
        let (mut tab, host) = wiring_setup(
            "<!doctype html><html><head><style>*{margin:0} #outer{height:100px;overflow:auto} #inner{height:300px}</style></head><body><div id=\"outer\"><div id=\"inner\">x</div></div></body></html>",
            "http://127.0.0.1/",
        );
        tab.eval_script(
            // The write dirties the DOM, so the setter's metrics
            // read flushes and builds the retained tree.
            "const o = document.getElementById('outer'); \
             document.getElementById('inner').textContent = 'y'; \
             o.scrollTop = 50; \
             globalThis.__a = o.scrollTop;",
            "record102.js",
        )
        .expect("scroll script runs");
        // Read-your-writes through the overlay, clamped to the
        // 200px scrollable range (300 content - 100 client).
        assert_eq!(read_num(&mut tab, "__a"), 50.0);
        // Consume the dirty bits so the next reads are fast clean
        // reads from the retained tree (see the metrics test).
        host.lock().unwrap().clear_dirty();
        tab.eval_script(
            "o.scrollTo(0, 9999); \
             globalThis.__b = o.scrollTop;",
            "record102.js",
        )
        .expect("scrollTo script runs");
        assert_eq!(read_num(&mut tab, "__b"), 200.0);
        // Last write wins; the tab thread drains this list.
        let mut host = host.lock().unwrap();
        let pending = host.take_pending_scrolls();
        let outer = host.get_element_by_id("outer").expect("outer still there");
        assert_eq!(pending, vec![(outer, 0.0, 200.0)]);
    }

    #[test]
    fn record102_scroll_into_view_scrolls_the_container() {
        let _guard = flush_test_guard();
        let (mut tab, host) = wiring_setup(
            "<!doctype html><html><head><style>*{margin:0} #outer{height:100px;overflow:auto} #spacer{height:400px} #target{height:20px}</style></head><body><div id=\"outer\"><div id=\"spacer\"></div><div id=\"target\">hi</div></div></body></html>",
            "http://127.0.0.1/",
        );
        tab.eval_script(
            // The write dirties the DOM, so this read flushes and
            // builds the retained tree.
            "document.getElementById('target').textContent = 'hi!'; \
             document.getElementById('target').getBoundingClientRect();",
            "record102.js",
        )
        .expect("setup script runs");
        // Consume the dirty bits so the walk reads from the
        // retained tree (see the metrics test).
        host.lock().unwrap().clear_dirty();
        tab.eval_script(
            "document.getElementById('target').scrollIntoView();",
            "record102.js",
        )
        .expect("scrollIntoView script runs");
        // The target sits 400px into the container (content 420,
        // client 100): block 'start' wants 400, clamped to the
        // 320px maximum. The viewport needs nothing (the page is
        // shorter than the 768px viewport).
        let mut host = host.lock().unwrap();
        let pending = host.take_pending_scrolls();
        let outer = host.get_element_by_id("outer").expect("outer still there");
        assert_eq!(pending, vec![(outer, 0.0, 320.0)]);
    }

    #[test]
    fn record102_inner_text_through_the_production_host() {
        let (mut tab, _host) = wiring_setup(
            "<!doctype html><html><head></head><body><div id=\"app\"><p>One</p><p style=\"display:none\">Hidden</p><p>Two</p></div></body></html>",
            "http://127.0.0.1/",
        );
        tab.eval_script(
            "globalThis.__t = document.getElementById('app').innerText;",
            "record102.js",
        )
        .expect("innerText script runs");
        assert_eq!(read_str(&mut tab, "__t"), "One\nTwo");
    }

    #[test]
    fn record102_post_message_through_the_production_host() {
        let (mut tab, _host) = thrash_setup();
        tab.eval_script(
            "globalThis.__got = null; \
             window.addEventListener('message', (ev) => { globalThis.__got = ev.data; }); \
             window.postMessage('ping', '*');",
            "record102.js",
        )
        .expect("postMessage script runs");
        tab.run_until_idle().expect("loop drains the dispatch");
        assert_eq!(read_str(&mut tab, "__got"), "ping");
    }

    /// Record 106: the production host's effective base comes
    /// from the live DOM's `<base>` — `document_url()` stays the
    /// document URL, `image_targets` resolves against the base,
    /// `document.baseURI` reads the base, and a `pushState`
    /// re-resolves a relative base href against the new URL.
    #[test]
    fn record106_effective_base_through_the_production_host() {
        let (mut tab, host) = wiring_setup(
            "<!doctype html><html><head><base href=\"https://cdn.example/assets/\"></head>\
             <body><img id=\"pic\" src=\"pic.png\"></body></html>",
            "https://example.com/dir/page.html",
        );
        {
            let host = host.lock().unwrap();
            assert_eq!(
                host.document_url().as_deref(),
                Some("https://example.com/dir/page.html")
            );
            assert_eq!(
                host.effective_base_url().as_deref(),
                Some("https://cdn.example/assets/")
            );
            let targets = host.image_targets("https://cdn.example/assets/pic.png");
            assert_eq!(targets.len(), 1);
            assert!(
                host.image_targets("https://example.com/dir/pic.png")
                    .is_empty()
            );
        }
        tab.eval_script(
            "globalThis.__base = document.baseURI; \
             globalThis.__href = location.href;",
            "record106.js",
        )
        .expect("baseURI script runs");
        assert_eq!(read_str(&mut tab, "__base"), "https://cdn.example/assets/");
        assert_eq!(
            read_str(&mut tab, "__href"),
            "https://example.com/dir/page.html"
        );
        // A pushState moves the document URL; an absolute base
        // href is unaffected.
        {
            let mut host = host.lock().unwrap();
            host.set_document_url("https://example.com/other/page.html");
        }
        {
            let host = host.lock().unwrap();
            assert_eq!(
                host.document_url().as_deref(),
                Some("https://example.com/other/page.html")
            );
            assert_eq!(
                host.effective_base_url().as_deref(),
                Some("https://cdn.example/assets/")
            );
        }
        // A relative base href follows the document URL.
        let (_tab, host) = wiring_setup(
            "<!doctype html><html><head><base href=\"assets/\"></head><body></body></html>",
            "https://example.com/dir/page.html",
        );
        {
            let host = host.lock().unwrap();
            assert_eq!(
                host.effective_base_url().as_deref(),
                Some("https://example.com/dir/assets/")
            );
        }
        {
            let mut host = host.lock().unwrap();
            host.set_document_url("https://example.com/other/page.html");
        }
        {
            let host = host.lock().unwrap();
            assert_eq!(
                host.effective_base_url().as_deref(),
                Some("https://example.com/other/assets/")
            );
        }
    }

    // ------------------------------------------- Stage 12 Rec 7 wiring
    //
    // The binding batch (location, dataset, cloneNode, Image(),
    // typed events) is built and tested against the pluto-js test
    // host — these tests prove the same behaviour through the
    // PRODUCTION host (`BrowserDomHost` + `SharedHost`), where
    // the defaults used to answer "not present".

    /// A `TabJs` over a real layout actor thread, with the host's
    /// `Dom` holding `html` and its base URL set to `base_url`.
    fn wiring_setup(html: &str, base_url: &str) -> (TabJs, Rc<std::sync::Mutex<BrowserDomHost>>) {
        let (layout_tx, layout_rx) = mpsc::channel::<LayoutJob>();
        std::thread::spawn(move || layout_thread(layout_rx));
        let mut host = BrowserDomHost::new(
            Arc::new(Mutex::new(pluto_html::parse(html))),
            layout_tx,
            (1024.0, 768.0),
            ElementState::default(),
            base_url,
            Rc::new(std::sync::Mutex::new(Vec::new())),
            Rc::new(Cell::new(false)),
            0,
        );
        // Record 102: take the finished document's stylesheet, so
        // author `<style>` rules apply (a host built from a bare
        // `parse` carries an empty sheet — heights and overflows
        // from `<style>` would silently not exist).
        host.set_document(&crate::page::parse_document_with_base(html, base_url));
        let host_rc = Rc::new(std::sync::Mutex::new(host));
        let mut tab = TabJs::new(&RealmConfig::default()).expect("realm");
        tab.set_dom_host(Box::new(SharedHost(Rc::clone(&host_rc))));
        (tab, host_rc)
    }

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

    fn read_bool(tab: &mut TabJs, source: &str) -> bool {
        match tab.eval_value(source).unwrap() {
            JsValue::Bool(b) => b,
            other => panic!("expected a bool from `{source}`, got {other:?}"),
        }
    }

    const WIRING_DOC: &str = "<!doctype html><html><head></head><body>\
        <div id=\"app\" class=\"root\"><p id=\"para\">Hello</p><span>Click</span></div>\
        <button id=\"btn\">Go</button><img id=\"pic\" alt=\"x\"></body></html>";

    // WHATWG fix round 3: <template> contents in the live Dom.
    const TEMPLATE_DOC: &str = "<!doctype html><html><head></head><body>\
        <template id=\"t\"><p class=\"in\">Hello <b>world</b></p></template>\
        <div id=\"out\"></div></body></html>";

    #[test]
    fn template_content_and_inner_html_round_trip() {
        let (mut tab, _host) = wiring_setup(TEMPLATE_DOC, "http://127.0.0.1/");
        tab.eval_script(
            "const t = document.querySelector('template'); \
             globalThis.__contentType = t.content.nodeType; \
             globalThis.__contentName = t.content.nodeName; \
             globalThis.__isFragment = t.content instanceof DocumentFragment; \
             globalThis.__kids = t.content.children.length; \
             globalThis.__firstText = t.content.firstChild.textContent; \
             globalThis.__inner = t.innerHTML; \
             globalThis.__elKids = t.children.length; \
             globalThis.__qs = t.content.querySelector('b').textContent;",
            "template.js",
        )
        .expect("template script runs");
        assert_eq!(
            read_num(&mut tab, "__contentType"),
            11.0,
            "content is a DocumentFragment"
        );
        assert_eq!(read_str(&mut tab, "__contentName"), "#document-fragment");
        assert!(
            read_bool(&mut tab, "__isFragment"),
            "content instanceof DocumentFragment"
        );
        assert_eq!(read_num(&mut tab, "__kids"), 1.0);
        assert_eq!(read_str(&mut tab, "__firstText"), "Hello world");
        assert_eq!(
            read_str(&mut tab, "__inner"),
            "<p class=\"in\">Hello <b>world</b></p>"
        );
        assert_eq!(
            read_num(&mut tab, "__elKids"),
            0.0,
            "template element itself has no children"
        );
        assert_eq!(read_str(&mut tab, "__qs"), "world");
        // The write path: setting innerHTML replaces the contents,
        // and the stamp-out flow (cloneNode + appendChild) moves
        // the cloned children into the document.
        tab.eval_script(
            "t.innerHTML = '<span>new</span>'; \
             globalThis.__inner2 = t.innerHTML; \
             globalThis.__kids2 = t.content.children.length; \
             const clone = t.content.cloneNode(true); \
             document.getElementById('out').appendChild(clone); \
             globalThis.__out = document.getElementById('out').innerHTML; \
             globalThis.__outKids = document.getElementById('out').children.length; \
             globalThis.__cloneEmpty = clone.children.length; \
             const fresh = document.createElement('template'); \
             globalThis.__freshNull = fresh.content === null; \
             globalThis.__freshKids = fresh.content.children.length; \
             globalThis.__freshType = fresh.content.nodeType;",
            "template2.js",
        )
        .expect("template write script runs");
        assert_eq!(read_str(&mut tab, "__inner2"), "<span>new</span>");
        assert_eq!(read_num(&mut tab, "__kids2"), 1.0);
        assert_eq!(read_str(&mut tab, "__out"), "<span>new</span>");
        assert_eq!(
            read_num(&mut tab, "__outKids"),
            1.0,
            "fragment children moved, not the fragment"
        );
        assert_eq!(
            read_num(&mut tab, "__cloneEmpty"),
            0.0,
            "appended fragment is drained"
        );
        assert!(
            !read_bool(&mut tab, "__freshNull"),
            "script-created template has content"
        );
        assert_eq!(read_num(&mut tab, "__freshKids"), 0.0);
        assert_eq!(read_num(&mut tab, "__freshType"), 11.0);
    }

    // WHATWG fix round 4: §13.3 serialization — NBSP escapes in
    // text, raw-text elements serialize verbatim.
    const SERIALIZER_DOC: &str = "<!doctype html><html><head></head><body>\
        <p id=\"nbsp\" title=\"a\u{a0}b\">x\u{a0}y &amp; z</p>\
        <script id=\"s\">if (a<b && c>d) { t = \"a&b\"; }</script>\
        <style id=\"st\">a > b { content: \"x&y\"; }</style></body></html>";

    #[test]
    fn serializer_nbsp_and_raw_text_round_trip() {
        let (mut tab, _host) = wiring_setup(SERIALIZER_DOC, "http://127.0.0.1/");
        tab.eval_script(
            "globalThis.__p = document.getElementById('nbsp').innerHTML; \
             globalThis.__body = document.body.innerHTML; \
             globalThis.__script = document.getElementById('s').innerHTML; \
             globalThis.__style = document.getElementById('st').innerHTML;",
            "serializer.js",
        )
        .expect("serializer script runs");
        // NBSP in text serializes as `&nbsp;`; `&` as `&amp;`.
        assert_eq!(read_str(&mut tab, "__p"), "x&nbsp;y &amp; z");
        // NBSP in an attribute value stays literal per §13.3.
        let body = read_str(&mut tab, "__body");
        assert!(
            body.contains("title=\"a\u{a0}b\""),
            "attribute NBSP is literal, body: {body}"
        );
        // Raw-text elements serialize verbatim — `<`, `&`, `>`
        // unescaped — so the round-trip does not corrupt them.
        assert_eq!(
            read_str(&mut tab, "__script"),
            "if (a<b && c>d) { t = \"a&b\"; }"
        );
        assert_eq!(read_str(&mut tab, "__style"), "a > b { content: \"x&y\"; }");
        assert!(
            body.contains("<script id=\"s\">if (a<b && c>d) { t = \"a&b\"; }</script>"),
            "script element serializes verbatim in body: {body}"
        );
    }

    // WHATWG fix round 4: §13.3 serialization — doctype public
    // and system identifiers are preserved. No JS surface
    // serializes a whole document (no `outerHTML` on the
    // document element), so this drives `serialise_node`
    // directly on the document root.
    #[test]
    fn serializer_preserves_doctype_identifiers() {
        let cases = [
            (
                "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"http://www.w3.org/TR/html4/strict.dtd\"><html><head></head><body></body></html>",
                "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"http://www.w3.org/TR/html4/strict.dtd\">",
            ),
            (
                "<!DOCTYPE html SYSTEM \"about:legacy-compat\"><html><head></head><body></body></html>",
                "<!DOCTYPE html SYSTEM \"about:legacy-compat\">",
            ),
            (
                "<!doctype html><html><head></head><body></body></html>",
                "<!DOCTYPE html>",
            ),
        ];
        for (html, expected) in cases {
            let (_tab, host) = wiring_setup(html, "http://127.0.0.1/");
            let host = host.lock().unwrap();
            let dom = host.dom.lock().unwrap();
            let root = dom.root().expect("document root");
            let mut out = String::new();
            host.serialise_node(&dom, root, &mut out);
            assert!(
                out.starts_with(expected),
                "expected doctype `{expected}`, got: {out}"
            );
        }
    }

    #[test]
    fn production_host_location_reads_the_real_url() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/page?x=1#frag");
        tab.eval_script(
            "globalThis.__href = location.href; \
             globalThis.__host = location.hostname; \
             globalThis.__path = location.pathname; \
             globalThis.__search = location.search; \
             globalThis.__proto = location.protocol;",
            "loc.js",
        )
        .expect("location script runs");
        assert_eq!(
            read_str(&mut tab, "__href"),
            "https://example.com/page?x=1#frag"
        );
        assert_eq!(read_str(&mut tab, "__host"), "example.com");
        assert_eq!(read_str(&mut tab, "__path"), "/page");
        assert_eq!(read_str(&mut tab, "__search"), "?x=1");
        assert_eq!(read_str(&mut tab, "__proto"), "https:");
        // assign / replace / reload record a navigation with the
        // host (they do not navigate in the realm).
        tab.eval_script("location.assign('/other');", "loc.js")
            .expect("assign runs");
        assert_eq!(
            host.lock().unwrap().take_pending_navigation(),
            Some(("https://example.com/other".to_string(), false)),
            "assign resolves against the document URL, no replace"
        );
        tab.eval_script("location.replace('https://example.com/r');", "loc.js")
            .expect("replace runs");
        assert_eq!(
            host.lock().unwrap().take_pending_navigation(),
            Some(("https://example.com/r".to_string(), true)),
            "replace records the replace flag"
        );
        tab.eval_script("location.reload();", "loc.js")
            .expect("reload runs");
        assert_eq!(
            host.lock().unwrap().take_pending_navigation(),
            Some(("https://example.com/page?x=1#frag".to_string(), false)),
            "reload re-requests the current URL"
        );
        // And `location.href = ...` navigates like assign.
        tab.eval_script("location.href = '/via-href';", "loc.js")
            .expect("href set runs");
        assert_eq!(
            host.lock().unwrap().take_pending_navigation(),
            Some(("https://example.com/via-href".to_string(), false)),
            "setting href navigates like assign"
        );
    }

    #[test]
    fn production_host_clone_node_round_trips() {
        let (mut tab, _host) = wiring_setup(WIRING_DOC, "https://example.com/");
        tab.eval_script(
            "const app = document.getElementById('app'); \
             const deep = app.cloneNode(true); \
             const shallow = app.cloneNode(false); \
             globalThis.__r = [deep.tagName, deep.childNodes.length, deep.className, deep.textContent, deep.parentNode].join('|'); \
             globalThis.__s = [shallow.tagName, shallow.childNodes.length, shallow.className].join('|');",
            "clone.js",
        )
        .expect("clone script runs");
        assert_eq!(read_str(&mut tab, "__r"), "DIV|2|root|HelloClick|");
        assert_eq!(read_str(&mut tab, "__s"), "DIV|0|root");
    }

    #[test]
    fn production_host_dataset_reads_and_writes_real_attributes() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/");
        tab.eval_script(
            "const app = document.getElementById('app'); \
             app.dataset.fooBar = 'baz'; \
             globalThis.__r = app.dataset.fooBar; \
             app.dataset.userName = 'Jo'; \
             globalThis.__keys = Object.keys(app.dataset).join(','); \
             delete app.dataset.fooBar; \
             globalThis.__gone = app.hasAttribute('data-foo-bar');",
            "dataset.js",
        )
        .expect("dataset script runs");
        assert_eq!(read_str(&mut tab, "__r"), "baz");
        assert_eq!(read_str(&mut tab, "__keys"), "fooBar,userName");
        assert!(
            !read_bool(&mut tab, "__gone"),
            "delete removes the attribute"
        );
        // The writes landed as real content attributes on the
        // production host's live Dom, not a test-host copy.
        let host = host.lock().unwrap();
        let app = host.get_element_by_id("app").expect("app still there");
        assert_eq!(
            host.get_attribute(app, "data-user-name").as_deref(),
            Some("Jo"),
            "dataset write is a real data-* attribute"
        );
        assert_eq!(
            host.get_attribute(app, "data-foo-bar"),
            None,
            "dataset delete removed the real attribute"
        );
        assert_eq!(
            host.attribute_names(app),
            vec![
                "id".to_string(),
                "class".to_string(),
                "data-user-name".to_string()
            ],
            "attribute_names lists the live attributes in source order"
        );
    }

    #[test]
    fn production_host_image_load_event_fires_on_shell_report() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/page");
        tab.eval_script(
            "const pic = document.getElementById('pic'); \
             let loaded = 0, onloaded = 0, errored = 0; \
             pic.addEventListener('load', () => { loaded = 1; }); \
             pic.addEventListener('error', () => { errored = 1; }); \
             pic.onload = () => { onloaded = 1; }; \
             globalThis.__loaded = () => loaded; \
             globalThis.__onloaded = () => onloaded; \
             globalThis.__errored = () => errored; \
             globalThis.__pic = pic; \
             pic.src = '/pic.png';",
            "img.js",
        )
        .expect("image script runs");
        // The `src` set asked the host for a load (resolved
        // against the document URL), and the host knows the
        // element to report back to.
        let pending = host.lock().unwrap().take_pending_images();
        assert_eq!(pending.len(), 1, "one image requested");
        assert_eq!(pending[0].url, "https://example.com/pic.png");
        assert_eq!(pending[0].base_url, "https://example.com/page");
        let targets = host.lock().unwrap().image_targets(&pending[0].url);
        assert_eq!(targets.len(), 1, "one element has this src");
        assert_eq!(
            targets[0],
            host.lock().unwrap().get_element_by_id("pic").unwrap(),
            "the target is the document img"
        );
        tab.notify_image_loaded(targets[0], 640, 480);
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__loaded()"), 1.0);
        assert_eq!(read_num(&mut tab, "__onloaded()"), 1.0);
        assert!(read_bool(&mut tab, "__pic.complete"));
        assert_eq!(read_num(&mut tab, "__pic.naturalWidth"), 640.0);
        assert_eq!(read_num(&mut tab, "__pic.naturalHeight"), 480.0);
        // A later failure reports `error` on the same element.
        tab.eval_script("pic.src = '/gone.png';", "img.js")
            .expect("second src set runs");
        let pending = host.lock().unwrap().take_pending_images();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].url, "https://example.com/gone.png");
        let targets = host.lock().unwrap().image_targets(&pending[0].url);
        assert_eq!(targets.len(), 1);
        tab.notify_image_failed(targets[0]);
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__errored()"), 1.0);
        assert!(!read_bool(&mut tab, "__pic.complete"));
    }

    #[test]
    fn production_host_detached_image_is_found_by_url_scan() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/page");
        tab.eval_script(
            "const img = new Image(); \
             let loaded = 0; \
             img.addEventListener('load', () => { loaded = 1; }); \
             globalThis.__imgLoaded = () => loaded; \
             globalThis.__img = img; \
             img.src = 'https://example.com/detached.png';",
            "img.js",
        )
        .expect("detached image script runs");
        let pending = host.lock().unwrap().take_pending_images();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].url, "https://example.com/detached.png");
        // The element is detached (never inserted), so no tree
        // walk reaches it — only the arena scan finds it.
        let targets = host.lock().unwrap().image_targets(&pending[0].url);
        assert_eq!(targets.len(), 1, "detached Image() found by URL scan");
        assert_ne!(
            targets[0],
            host.lock().unwrap().get_element_by_id("pic").unwrap(),
            "the target is the detached image, not the document img"
        );
        tab.notify_image_loaded(targets[0], 320, 240);
        tab.run_until_idle().unwrap();
        assert_eq!(read_num(&mut tab, "__imgLoaded()"), 1.0);
        assert!(read_bool(&mut tab, "__img.complete"));
        assert_eq!(read_num(&mut tab, "__img.naturalWidth"), 320.0);
    }

    // ------------------------------------------- Stage 15 (M7 Phase 3, Rec 8/9)
    //
    // Canvas through the PRODUCTION host (`BrowserDomHost` +
    // `SharedHost`): the same dispatch the binding tests exercise
    // against `TestHost`, plus the dirty drain the tab thread
    // feeds into `ResourceReady` + `Blob` frames.

    #[test]
    fn production_host_canvas_fill_rect_and_dirty_drain() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/page");
        tab.eval_script(
            "const c = document.createElement('canvas'); \
             c.id = 'c'; c.width = 4; c.height = 2; \
             document.body.appendChild(c); \
             const x = c.getContext('2d'); \
             x.fillStyle = '#ff0000'; \
             x.fillRect(0, 0, 2, 2); \
             globalThis.__px = () => { \
               const d = x.getImageData(0, 0, 1, 1); \
               return [d.data[0], d.data[1], d.data[2], d.data[3]].join(','); \
             };",
            "canvas.js",
        )
        .expect("canvas script runs");
        assert_eq!(read_str(&mut tab, "__px()"), "255,0,0,255");
        let key = host.lock().unwrap().get_element_by_id("c").unwrap();
        assert_eq!(host.lock().unwrap().canvas_live_keys(), vec![key]);
        let dirty = host.lock().unwrap().canvas_take_dirty();
        assert_eq!(dirty.len(), 1, "one dirty canvas drains once");
        assert_eq!(dirty[0].0, key);
        assert_eq!((dirty[0].1, dirty[0].2), (4, 2));
        assert_eq!(&dirty[0].3[0..4], &[255, 0, 0, 255]);
        assert!(
            host.lock().unwrap().canvas_take_dirty().is_empty(),
            "the drain clears the dirty flag — no re-send while unchanged"
        );
    }

    #[test]
    fn production_host_canvas_taint_via_set_image_pixels() {
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/page");
        tab.eval_script(
            "const c = document.createElement('canvas'); \
             c.id = 'c'; c.width = 2; c.height = 2; \
             document.body.appendChild(c); \
             const x = c.getContext('2d'); \
             const pic = document.getElementById('pic'); \
             globalThis.__read = () => { \
               try { const d = x.getImageData(0, 0, 2, 2); return 'ok:' + d.data[0]; } \
               catch (e) { return 'err:' + e.name; } \
             };",
            "canvas.js",
        )
        .expect("canvas script runs");
        let pic = host.lock().unwrap().get_element_by_id("pic").unwrap();
        let red = vec![
            255u8, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
        ];
        tab.notify_image_loaded(pic, 2, 2);
        // The notify is a queued host task (`run_turn` runs one
        // task): drain it before drawing, or the draw script sits
        // behind it and `drawImage` sees an incomplete image.
        tab.run_until_idle().unwrap();
        host.lock()
            .unwrap()
            .set_image_pixels(pic, 2, 2, red.clone(), false);
        tab.eval_script("x.drawImage(pic, 0, 0);", "canvas.js")
            .expect("cross-origin draw runs");
        assert_eq!(read_str(&mut tab, "__read()"), "err:SecurityError");
        // Same pixels, same origin: a width reset clears the
        // taint (fresh backing store), then the draw reads back.
        host.lock().unwrap().set_image_pixels(pic, 2, 2, red, true);
        tab.eval_script("c.width = 2; x.drawImage(pic, 0, 0);", "canvas.js")
            .expect("same-origin draw runs");
        assert_eq!(read_str(&mut tab, "__read()"), "ok:255");
    }

    #[test]
    fn production_host_typed_events_reach_js_with_fields() {
        use pluto_js::bindings::events::TypedEventKind;
        let (mut tab, host) = wiring_setup(WIRING_DOC, "https://example.com/");
        let btn = host.lock().unwrap().get_element_by_id("btn").unwrap();
        let para = host.lock().unwrap().get_element_by_id("para").unwrap();
        tab.eval_script(
            "const seenKey = []; \
             const seenMouse = []; \
             const seenInput = []; \
             document.getElementById('btn').addEventListener('keydown', (e) => { seenKey.push([e.key, e.code, e instanceof KeyboardEvent, e instanceof Event]); }); \
             document.getElementById('btn').addEventListener('click', (e) => { seenMouse.push([e.clientX, e.clientY, e.button, e instanceof MouseEvent]); }); \
             document.getElementById('para').addEventListener('input', (e) => { seenInput.push([e.data, e instanceof InputEvent, e.target === document.getElementById('para')]); }); \
             globalThis.__seenKey = seenKey; \
             globalThis.__seenMouse = seenMouse; \
             globalThis.__seenInput = seenInput;",
            "typed.js",
        )
        .expect("listener script runs");
        tab.dispatch_typed_event(
            btn,
            "keydown",
            true,
            TypedEventKind::Keyboard {
                key: "Enter".to_string(),
                code: "Enter".to_string(),
            },
        );
        tab.run_until_idle().unwrap();
        assert_eq!(
            read_str(&mut tab, "__seenKey[0].join(',')"),
            "Enter,Enter,true,true"
        );
        tab.dispatch_typed_event(
            btn,
            "click",
            true,
            TypedEventKind::Mouse {
                client_x: 10.0,
                client_y: 20.0,
                button: 0,
            },
        );
        tab.run_until_idle().unwrap();
        assert_eq!(
            read_str(&mut tab, "__seenMouse[0].join(',')"),
            "10,20,0,true"
        );
        tab.dispatch_typed_event(
            para,
            "input",
            true,
            TypedEventKind::Input {
                data: Some("x".to_string()),
            },
        );
        tab.run_until_idle().unwrap();
        assert_eq!(
            read_str(&mut tab, "__seenInput[0].join(',')"),
            "x,true,true"
        );
    }

    // ------------------------------------------------------------ fetch gate
    //
    // Stage 9 Rec 1: the same-origin gate compares parsed `Origin`s.

    /// A fetch backend over a real (never used) loader: the gate
    /// rejects before any network access, so these tests need no
    /// network. The runtime is kept alive for the backend's handle.
    fn fetch_backend(base_url: &str) -> (PlutoFetchBackend, tokio::runtime::Runtime) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime builds");
        let backend = PlutoFetchBackend::new(
            crate::broker::FetchSource::Direct(Arc::new(ResourceLoader::new())),
            rt.handle().clone(),
            base_url,
            0,
        );
        (backend, rt)
    }

    fn fetch_request(url: &str) -> FetchRequest {
        FetchRequest {
            id: 1,
            url: url.to_string(),
            method: "GET".to_string(),
            headers: Vec::new(),
            body: None,
            // Stage 9 Rec 2: the `fetch()` defaults — mode `cors`,
            // credentials `same-origin`.
            mode: RequestMode::Cors,
            credentials: CredentialsMode::SameOrigin,
        }
    }

    /// The gate's synchronous answer to one `start_fetch`, if any
    /// (rejections answer synchronously; an allowed fetch spawns a
    /// network task and answers later, so these tests only assert
    /// rejections).
    fn gate_answer(
        backend: &PlutoFetchBackend,
        url: &str,
    ) -> Option<Result<FetchResponse, FetchError>> {
        let (tx, rx) = mpsc::channel();
        backend.start_fetch(fetch_request(url), tx);
        rx.try_recv().ok().map(|c| c.result)
    }

    #[test]
    fn fetch_gate_passes_cross_origin_to_the_cors_backend() {
        // Stage 9 Rec 2: the M4 hard reject is gone — a
        // cross-origin fetch goes to `pluto-net` as a CORS fetch,
        // so there is no synchronous rejection (the network task
        // decides: preflight / CORS check / opaque filtering).
        let (backend, _rt) = fetch_backend("https://example.com/page");
        assert!(gate_answer(&backend, "https://evil.example/x").is_none());
        // A different port is a different origin — same treatment.
        assert!(gate_answer(&backend, "https://example.com:8443/x").is_none());
        // ...but the default port is the SAME origin, so the gate
        // lets it through (no synchronous answer: it goes to the
        // network task, which this test never awaits).
        assert!(gate_answer(&backend, "https://example.com:443/x").is_none());
        // Relative URLs resolve against the document base and pass
        // the gate the same way.
        assert!(gate_answer(&backend, "/api/items").is_none());
        // An opaque document fetching cross-origin fails fast (fail
        // closed — an opaque origin can never pass a CORS check).
        let (opaque, _rt2) = fetch_backend("about:blank");
        assert!(matches!(
            gate_answer(&opaque, "https://example.com/x"),
            Some(Err(FetchError::InvalidUrl(_)))
        ));
    }

    #[test]
    fn fetch_gate_same_origin_mode_rejects_cross_origin() {
        // Stage 9 Rec 2: `mode: "same-origin"` is enforced here,
        // before any network access — a cross-origin URL with
        // that mode answers synchronously with a rejection, while
        // the same URL in default `cors` mode passes through to
        // the CORS backend (see the test above).
        let (backend, _rt) = fetch_backend("https://example.com/page");
        let answer_with_mode = |url: &str, mode: RequestMode| {
            let (tx, rx) = mpsc::channel();
            let mut request = fetch_request(url);
            request.mode = mode;
            backend.start_fetch(request, tx);
            rx.try_recv().ok().map(|c| c.result)
        };
        assert!(
            matches!(
                answer_with_mode("https://evil.example/x", RequestMode::SameOrigin),
                Some(Err(FetchError::InvalidUrl(_)))
            ),
            "same-origin mode rejects a cross-origin URL synchronously"
        );
        // Same mode, same origin: no synchronous rejection (the
        // network task runs; this test never awaits it).
        assert!(
            answer_with_mode("https://example.com/x", RequestMode::SameOrigin).is_none(),
            "same-origin mode allows a same-origin URL"
        );
        // A different port is a different origin here too.
        assert!(
            matches!(
                answer_with_mode("https://example.com:8443/x", RequestMode::SameOrigin),
                Some(Err(FetchError::InvalidUrl(_)))
            ),
            "same-origin mode rejects a cross-origin port"
        );
    }

    /// Record 106: `fetch()` URLs resolve against the effective
    /// base (the `<base>` URL), not the document URL. Proved
    /// through the same-origin gate, which answers synchronously:
    /// a relative URL that resolves cross-origin rejects at once,
    /// while the same URL without a base set passes the gate.
    #[test]
    fn record106_fetch_resolves_against_effective_base() {
        let (backend, _rt) = fetch_backend("https://example.com/dir/page.html");
        let answer_with_mode = |url: &str, mode: RequestMode| {
            let (tx, rx) = mpsc::channel();
            let mut request = fetch_request(url);
            request.mode = mode;
            backend.start_fetch(request, tx);
            rx.try_recv().ok().map(|c| c.result)
        };
        // No base set: `api.json` resolves against the document
        // URL (same origin — no synchronous rejection).
        assert!(
            answer_with_mode("api.json", RequestMode::SameOrigin).is_none(),
            "relative fetch resolves against the document URL with no base"
        );
        // With a cross-origin effective base, the same relative
        // URL resolves cross-origin and the same-origin gate
        // rejects it synchronously.
        backend.set_effective_base_url("https://cdn.example/assets/");
        assert!(
            matches!(
                answer_with_mode("api.json", RequestMode::SameOrigin),
                Some(Err(FetchError::InvalidUrl(_)))
            ),
            "relative fetch resolves against the effective base"
        );
        // An absolute same-origin URL still passes the gate.
        assert!(
            answer_with_mode("https://example.com/dir/api.json", RequestMode::SameOrigin).is_none(),
            "absolute same-origin fetch still passes"
        );
        // A navigation resets the effective base to the document
        // URL.
        backend.set_base_url("https://example.com/dir/page.html");
        assert!(
            answer_with_mode("api.json", RequestMode::SameOrigin).is_none(),
            "navigation resets the effective base"
        );
    }

    /// Tiny local server for the CORS round-trip test: `/data` is
    /// granted to any origin, `/no-cors` to none.
    async fn serve_cors(listener: tokio::net::TcpListener) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let response = match path {
                    "/data" => {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello-cors"
                            .to_string()
                    }
                    _ => {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\nno-cors"
                            .to_string()
                    }
                };
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    #[test]
    fn fetch_gate_cross_origin_cors_round_trip() {
        // Stage 9 Rec 2, end to end: a cross-origin `fetch()`
        // through the real loader resolves when the server grants
        // CORS, and rejects (network error) when it does not. The
        // document base is a different origin from the server (a
        // different port), so this is a genuine cross-origin fetch.
        let (backend, rt) = fetch_backend("http://127.0.0.1:1/page");
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(serve_cors(listener));
            let fetch = |url: String| {
                let (tx, rx) = mpsc::channel();
                backend.start_fetch(fetch_request(&url), tx);
                tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(10)))
            };
            // Granted: resolves with the body.
            let completion = fetch(format!("http://127.0.0.1:{port}/data"))
                .await
                .expect("spawn_blocking runs")
                .expect("a completion arrives");
            let response = completion.result.expect("CORS-granted fetch resolves");
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"hello-cors");
            // Refused: rejects with a network error.
            let completion = fetch(format!("http://127.0.0.1:{port}/no-cors"))
                .await
                .expect("spawn_blocking runs")
                .expect("a completion arrives");
            assert!(
                matches!(completion.result, Err(FetchError::Network(_))),
                "CORS-refused fetch must reject, got {:?}",
                completion.result
            );
        });
    }

    #[test]
    fn fetch_gate_still_rejects_mixed_content_and_bad_schemes() {
        let (backend, _rt) = fetch_backend("https://example.com/page");
        assert!(matches!(
            gate_answer(&backend, "http://example.com/x"),
            Some(Err(FetchError::Network(_)))
        ));
        assert!(matches!(
            gate_answer(&backend, "data:text/html,<p>x</p>"),
            Some(Err(FetchError::InvalidUrl(_)))
        ));
    }

    #[test]
    fn fetch_backend_tracks_document_origin_on_navigation() {
        let (backend, _rt) = fetch_backend("https://example.com:443/page");
        // Default-port normalization: the stored origin has no port.
        assert_eq!(
            backend.document_origin(),
            Origin::from_url("https://example.com")
        );
        backend.set_base_url("https://other.example:8443/x");
        assert_eq!(
            backend.document_origin().serialize(),
            "https://other.example:8443"
        );
        // A top-level `about:blank` is opaque...
        backend.set_base_url("about:blank");
        let blank = backend.document_origin();
        assert!(blank.is_opaque());
        // ...and a `data:` document is a *different* opaque origin.
        backend.set_base_url("data:text/html,<p>x</p>");
        let data = backend.document_origin();
        assert!(data.is_opaque());
        assert_ne!(data, blank);
        // `about:blank` created by a page inherits the creator.
        let creator = Origin::from_url("https://example.com/");
        backend.set_base_url_with_creator("about:blank", Some(&creator), false);
        assert_eq!(backend.document_origin(), creator);
        // A sandboxed document is opaque even with a creator.
        backend.set_base_url_with_creator("about:blank", Some(&creator), true);
        assert!(backend.document_origin().is_opaque());
    }

    #[test]
    fn document_url_committed_moves_fetch_origin_across_redirect() {
        // Erin's log 2026-12-24: navigation to google.com
        // redirects to www.google.com; the fetch backend kept
        // the requested origin, so same-origin md=2/client_204
        // fetches preflighted and CORS-blocked. The commit hook
        // must move backend + host origin to the final URL.
        let (backend, _rt) = fetch_backend("https://google.com/");
        let backend = std::sync::Arc::new(backend);
        let (layout_tx, _layout_rx) = mpsc::channel::<LayoutJob>();
        let host = Rc::new(std::sync::Mutex::new(BrowserDomHost::new(
            Arc::new(Mutex::new(pluto_html::parse("<p>x</p>"))),
            layout_tx,
            (1024.0, 768.0),
            ElementState::default(),
            "https://google.com/",
            Rc::new(std::sync::Mutex::new(Vec::new())),
            Rc::new(Cell::new(false)),
            0,
        )));
        let (exec_tx, _exec_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut hooks = LoadHooks::new(1, exec_tx, Rc::clone(&host))
            .with_fetch_backends(vec![std::sync::Arc::clone(&backend)], None, None);
        hooks.document_url_committed("https://www.google.com/");
        assert_eq!(
            backend.document_origin().serialize(),
            "https://www.google.com"
        );
        assert_eq!(host.lock().unwrap().origin().serialize(), "https://www.google.com");
        // A fixed (sandboxed/inherited) origin does not follow.
        let (exec_tx, _exec_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut hooks = LoadHooks::new(1, exec_tx, Rc::clone(&host)).with_fetch_backends(
            vec![std::sync::Arc::clone(&backend)],
            Some("null".to_string()),
            None,
        );
        hooks.document_url_committed("https://www.google.com/");
        assert!(backend.document_origin().is_opaque());
    }

    #[test]
    fn js_query_selector_cannot_observe_visited() {
        // Stage 10 Rec 3 (privacy): even when the host holds a
        // visited element state — the state the layout pass
        // styles with — JS selector matching must never see
        // `:visited`. The query path always matches against
        // `ElementState::default()`, so no binding, `matches()`,
        // or `querySelector` call can probe history.
        let (layout_tx, _layout_rx) = mpsc::channel::<LayoutJob>();
        let html = "<a href=\"https://example.com\">L</a><a href=\"https://example.org\">M</a>";
        let mut host = BrowserDomHost::new(
            Arc::new(Mutex::new(pluto_html::parse(html))),
            layout_tx,
            (1024.0, 768.0),
            ElementState::default(),
            "https://example.com/",
            Rc::new(std::sync::Mutex::new(Vec::new())),
            Rc::new(Cell::new(false)),
            0,
        );
        // Mark the first link visited in the host's element state.
        let snapshot = host.dom_snapshot();
        let root = snapshot.root().unwrap();
        let mut links = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if snapshot.tag(id) == Some("a") {
                links.push(id);
            }
            stack.extend(snapshot.children(id).iter().rev());
        }
        assert_eq!(links.len(), 2);
        host.set_element_state(ElementState::default().with_visited(links[0]));
        // Sanity: plain queries still work with a visited state held.
        assert_eq!(host.query_selector_all(root, "a").len(), 2);
        assert_eq!(host.query_selector(root, "a"), Some(links[0]));
        // `:visited` is invisible to JS — no match, even for the
        // link the host knows is visited.
        assert!(host.query_selector_all(root, "a:visited").is_empty());
        assert!(host.query_selector_all(root, ":visited").is_empty());
        assert_eq!(host.query_selector(root, "a:visited"), None);
        // `:not(:visited)` therefore matches every link here.
        assert_eq!(host.query_selector_all(root, "a:not(:visited)").len(), 2);
    }

    /// Stage 15 (M7 Phase 1, Rec 11): the `ScriptExecutor` CSP
    /// gate — an inline script blocked by `script-src 'none'`
    /// never runs; a nonce-listed script runs; with no policies
    /// everything runs, as before.
    #[test]
    fn script_executor_csp_gate_blocks_inline_script() {
        use std::sync::Arc;
        let html = "<!doctype html><html><head>\
            <script>globalThis.__a = 1;</script>\
            <script nonce=\"abc\">globalThis.__b = 2;</script>\
            </head><body></body></html>";
        let find_script = |host: &Rc<std::sync::Mutex<BrowserDomHost>>, nonce: bool| {
            let snapshot = host.lock().unwrap().dom_snapshot();
            let mut stack = vec![snapshot.root().unwrap()];
            while let Some(id) = stack.pop() {
                if snapshot.tag(id) == Some("script")
                    && snapshot.attr(id, "nonce").is_some() == nonce
                {
                    return id;
                }
                stack.extend(snapshot.children(id).iter().rev());
            }
            panic!("script node not found (nonce={nonce})")
        };
        let setup = || {
            let (layout_tx, layout_rx) = mpsc::channel::<LayoutJob>();
            std::thread::spawn(move || layout_thread(layout_rx));
            let host = BrowserDomHost::new(
                Arc::new(Mutex::new(pluto_html::parse(html))),
                layout_tx,
                (1024.0, 768.0),
                ElementState::default(),
                "http://127.0.0.1/",
                Rc::new(std::sync::Mutex::new(Vec::new())),
                Rc::new(Cell::new(false)),
                0,
            );
            let host_rc = Rc::new(std::sync::Mutex::new(host));
            let (mut tab, _) =
                TabEngine::new(TabEngineKind::QuickJs, &RealmConfig::default()).expect("realm");
            tab.set_dom_host_send(Box::new(SharedHost(Rc::clone(&host_rc))));
            (tab, host_rc)
        };
        // `script-src 'none'`: both scripts blocked.
        let (mut tab, host) = setup();
        let plain = find_script(&host, false);
        let nonced = find_script(&host, true);
        let policies = Arc::new(Mutex::new(pluto_net::csp::PolicySet::from_headers(
            &["script-src 'none'"],
            &[],
        )));
        let mut exec = ScriptExecutor::new(
            Rc::clone(&host),
            Some((Arc::clone(&policies), Origin::from_url("http://127.0.0.1/"))),
        );
        exec.exec_classic(&mut tab, plain, "globalThis.__a = 1;", "inline.js", true);
        exec.exec_classic(&mut tab, nonced, "globalThis.__b = 2;", "inline.js", true);
        assert_eq!(
            tab.eval_to_string("typeof globalThis.__a").unwrap(),
            "undefined"
        );
        assert_eq!(
            tab.eval_to_string("typeof globalThis.__b").unwrap(),
            "undefined"
        );
        // `script-src 'nonce-abc'`: only the nonce-listed script runs.
        let (mut tab, host) = setup();
        let plain = find_script(&host, false);
        let nonced = find_script(&host, true);
        let policies = Arc::new(Mutex::new(pluto_net::csp::PolicySet::from_headers(
            &["script-src 'nonce-abc'"],
            &[],
        )));
        let mut exec = ScriptExecutor::new(
            Rc::clone(&host),
            Some((Arc::clone(&policies), Origin::from_url("http://127.0.0.1/"))),
        );
        exec.exec_classic(&mut tab, plain, "globalThis.__a = 1;", "inline.js", true);
        exec.exec_classic(&mut tab, nonced, "globalThis.__b = 2;", "inline.js", true);
        assert_eq!(
            tab.eval_to_string("typeof globalThis.__a").unwrap(),
            "undefined"
        );
        assert_eq!(tab.eval_to_string("globalThis.__b").unwrap(), "2");
        // No policies: everything runs, as before.
        let (mut tab, host) = setup();
        let plain = find_script(&host, false);
        let mut exec = ScriptExecutor::new(Rc::clone(&host), None);
        exec.exec_classic(&mut tab, plain, "globalThis.__a = 1;", "inline.js", true);
        assert_eq!(tab.eval_to_string("globalThis.__a").unwrap(), "1");
    }

    /// Stage 15 (M7 Phase 1, Rec 11): the `DomHost::eval_allowed`
    /// seam — the host's document CSP decides: `script-src 'none'`
    /// forbids eval, `'unsafe-eval'` allows it, and no policies
    /// allow it. Not yet wired to execution (see the hook's doc).
    #[test]
    fn host_eval_allowed_follows_document_csp() {
        let (_tab, host) = thrash_setup();
        assert!(host.lock().unwrap().eval_allowed());
        host.lock()
            .unwrap()
            .set_csp_policies(pluto_net::csp::PolicySet::from_headers(
                &["script-src 'none'"],
                &[],
            ));
        assert!(!host.lock().unwrap().eval_allowed());
        host.lock()
            .unwrap()
            .set_csp_policies(pluto_net::csp::PolicySet::from_headers(
                &["script-src 'unsafe-eval'"],
                &[],
            ));
        assert!(host.lock().unwrap().eval_allowed());
        // A later document with no CSP clears the previous one.
        host.lock()
            .unwrap()
            .set_csp_policies(pluto_net::csp::PolicySet::from_headers(&[], &[]));
        assert!(host.lock().unwrap().eval_allowed());
    }

    /// Record 175: discrete properties flip at 50% — and a
    /// same-task mutation + `getComputedStyle` reads the
    /// animated value. This is the WPT
    /// `discrete-no-interpolation` harness shape in miniature:
    /// fresh elements, negative delays parking progress at
    /// 30% / 60%, measurement in the same script turn. Before
    /// the record the read hit the stale cache / inline
    /// fallback (allow-discrete read the target value at 30%,
    /// CSS/WAAPI animations read nothing at all).
    #[test]
    fn discrete_transitions_and_animations_flip_at_half_same_task() {
        let (mut tab, _host) = wiring_setup("<html><body></body></html>", "http://127.0.0.1/");
        let got = read_str(
            &mut tab,
            r#"
            var out = [];
            function mk() {
              var d = document.createElement('div');
              document.body.appendChild(d);
              return d;
            }
            function transitionAt(delay, behavior) {
              var d = mk();
              d.style.borderLeftStyle = 'initial';
              getComputedStyle(d).getPropertyValue('border-left-style');
              d.style.transitionDuration = '100s';
              d.style.transitionDelay = delay;
              d.style.transitionTimingFunction = 'linear';
              d.style.transitionProperty = 'border-left-style';
              if (behavior) d.style.transitionBehavior = behavior;
              d.style.borderLeftStyle = 'dotted';
              return getComputedStyle(d).getPropertyValue('border-left-style');
            }
out.push(transitionAt('-30s', 'allow-discrete')); // none
            out.push(transitionAt('-60s', 'allow-discrete')); // dotted
            out.push(transitionAt('-30s', null));             // dotted (normal: instant)
            var all = mk();
            all.style.borderLeftStyle = 'initial';
            getComputedStyle(all).getPropertyValue('border-left-style');
            all.style.transitionDuration = '100s';
            all.style.transitionDelay = '-30s';
            all.style.transitionTimingFunction = 'linear';
            all.style.transitionProperty = 'all';
            all.style.transitionBehavior = 'allow-discrete';
            all.style.borderLeftStyle = 'dotted';
            out.push(getComputedStyle(all).getPropertyValue('border-left-style')); // none
            var st = document.createElement('style');
            st.textContent = '@keyframes bs175 {' +
              'from { border-top-style: initial; }' +
              'to { border-top-style: dotted; } }';
            document.body.appendChild(st);
            function cssAnimAt(delay) {
              var d = mk();
              d.style.animationName = 'bs175';
              d.style.animationDuration = '100s';
              d.style.animationDelay = delay;
              d.style.animationTimingFunction = 'linear';
              return getComputedStyle(d).getPropertyValue('border-top-style');
            }
            out.push(cssAnimAt('-30s')); // none
            out.push(cssAnimAt('-60s')); // dotted
            var f = mk();
            var anim = f.animate(
              [{ borderLeftStyle: 'initial', offset: 0 },
               { borderLeftStyle: 'dotted', offset: 1 }],
              { fill: 'forwards', duration: 100000, easing: 'linear' });
            anim.pause();
            anim.currentTime = 30000;
            out.push(getComputedStyle(f).getPropertyValue('border-left-style')); // none
            anim.currentTime = 60000;
            out.push(getComputedStyle(f).getPropertyValue('border-left-style')); // dotted
            out.join(',');
            "#,
        );
        assert_eq!(got, "none,dotted,dotted,none,none,dotted,none,dotted");
    }
}

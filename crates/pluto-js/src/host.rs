//! The host side of the binding boundary: what `pluto-js` needs from the
//! DOM and the layout actor (Stage 7, Recommendation 5).
//!
//! Wave 2 implements [`DomHost`] against `pluto-html`'s `Dom` plus a
//! channel to the layout actor. Nothing here mentions the JS engine:
//! a binding holds a [`DomKey`], validates it on every crossing, and
//! never holds a pointer or a GC root into the arena.
//!
//! # Safety model (from the Stage 7 report, §(c))
//!
//! * A JS wrapper holds only a [`DomKey`] — a generational slotmap key
//!   into the arena. The arena owns the node; the key is just an index
//!   plus a generation.
//! * Every crossing validates the key against the live `Dom`. A removed
//!   node (or a reused slot from a later node) fails validation:
//!   getters return `None` (the binding surfaces `null`), setters are
//!   no-ops or throw `TypeError` per WebIDL, never use-after-free.
//! * Wrapper identity (`document.body === document.body`) is a
//!   per-realm cache keyed by `DomKey`, built in wave 2 on top of this
//!   trait — it is not needed to validate a key.

use pluto_html::NodeId;
use pluto_html::observers::{MutationObserverOptions, ObserverMutationRecord};
use std::collections::HashMap;

/// A handle to a DOM node, as held by JS wrappers. This is
/// `pluto-html`'s generational slotmap key: the index identifies the
/// arena slot, the generation identifies which occupant of that slot.
/// A key for a removed node never validates again, even if the slot is
/// later reused by a different node.
pub type DomKey = NodeId;

/// Build a detached HTML document in `dom`'s arena (record 155,
/// `document.implementation.createHTMLDocument`): a `Document`
/// node holding `<html><head>[<title>text</title>]</head>
/// <body></body></html>`. Shared by the production and test
/// hosts so both build the identical shape. The tree is
/// detached — layout/style walks from the tab's root never
/// reach it.
pub fn build_html_document(dom: &mut pluto_html::Dom, title: Option<&str>) -> DomKey {
    let doc = dom.create_document();
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let body = dom.create_element("body");
    if let Some(title) = title {
        let title_el = dom.create_element("title");
        let text = dom.create_text(title);
        dom.append_child(title_el, text);
        dom.append_child(head, title_el);
    }
    dom.append_child(html, head);
    dom.append_child(html, body);
    dom.append_child(doc, html);
    doc
}

/// Round 2 (record 87): a host-side memo for `querySelector(All)`
/// results, keyed by `(scope, selector text)` and validated against
/// the `Dom`'s revision ([`pluto_html::Dom::revision`]). Any
/// mutation bumps the revision, so a cached entry is either current
/// or stale — never wrong. The cache stores the raw selector text:
/// two spellings of the same selector are two entries, which costs
/// a repeat lookup, never a wrong answer.
///
/// One implementation shared by both hosts: the production host
/// holds it behind a `Mutex` (its `Dom` is behind one too), the
/// test host behind a `RefCell`. The cache itself is a plain
/// `HashMap` — it deliberately lives here, not in `Dom`, because
/// `Dom` must stay `Send + Sync` and `Clone`, and a cache would
/// need interior mutability.
#[derive(Debug, Default)]
pub struct QueryCache {
    map: HashMap<(DomKey, String), (u64, Vec<DomKey>)>,
}

impl QueryCache {
    /// Max entries; the map is cleared wholesale when full rather
    /// than evicting one entry, which keeps the code — and the
    /// invalidation story — trivial.
    pub const CAP: usize = 128;

    /// Cached result for `(scope, selector)` at `revision`, or
    /// `None` on a miss or a stale revision.
    pub fn get(&self, scope: DomKey, selector: &str, revision: u64) -> Option<Vec<DomKey>> {
        let (rev, results) = self.map.get(&(scope, selector.to_string()))?;
        if *rev != revision {
            return None;
        }
        Some(results.clone())
    }

    /// Store `results` at `revision`.
    pub fn put(&mut self, scope: DomKey, selector: &str, revision: u64, results: Vec<DomKey>) {
        if self.map.len() >= Self::CAP {
            self.map.clear();
        }
        self.map
            .insert((scope, selector.to_string()), (revision, results));
    }

    /// Drop every entry — used when the live `Dom` is swapped for
    /// a fresh arena (a new arena reuses slot indices from
    /// generation 0, so old keys could validate against new nodes).
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// A layout box, as returned by a forced synchronous layout flush.
/// All values are CSS pixels in the document's coordinate space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// X offset of the border box relative to the document origin.
    pub x: f64,
    /// Y offset of the border box relative to the document origin.
    pub y: f64,
    /// Border-box width.
    pub width: f64,
    /// Border-box height.
    pub height: f64,
}

/// CSSOM layout metrics for one element (record 102): the border
/// box plus the values `clientWidth` / `scrollWidth` / `offsetTop`
/// and friends read. All values are CSS px in page coordinates,
/// unrounded — the binding rounds the integer-valued ones, like
/// `offsetWidth` already does. `offset_parent` is `None` for
/// `<body>` / `<html>` / `position: fixed` / no box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxMetrics {
    /// Border-box origin and size (same as [`Geometry`]).
    pub x: f64,
    /// Border-box origin and size (same as [`Geometry`]).
    pub y: f64,
    /// Border-box origin and size (same as [`Geometry`]).
    pub width: f64,
    /// Border-box origin and size (same as [`Geometry`]).
    pub height: f64,
    /// Border widths, in CSS px (record 102: `scrollIntoView`
    /// aligns to the padding origin, so it needs these).
    pub border_top: f64,
    pub border_left: f64,
    pub border_right: f64,
    pub border_bottom: f64,
    /// Padding-box width (border box minus borders).
    pub client_width: f64,
    /// Padding-box height (border box minus borders).
    pub client_height: f64,
    /// Content width: max(client width, farthest descendant edge).
    pub scroll_width: f64,
    /// Content height: max(client height, farthest descendant edge).
    pub scroll_height: f64,
    /// Retained scroll offset (viewport scroll for `<html>`).
    pub scroll_top: f64,
    /// Retained scroll offset (viewport scroll for `<html>`).
    pub scroll_left: f64,
    /// Border-box origin relative to the offset parent's padding box.
    pub offset_top: f64,
    /// Border-box origin relative to the offset parent's padding box.
    pub offset_left: f64,
    /// Nearest positioned ancestor, `<body>` when none.
    pub offset_parent: Option<DomKey>,
}

/// The default `box_metrics` derivation (record 102): what can be
/// read from `geometry()` alone — the border box is the client and
/// scroll boxes, zero scroll offsets, no borders, and a null offset
/// parent. A free function (not a trait default body) so an
/// overriding host can build on it: calling
/// `DomHost::box_metrics(self, …)` from an override resolves to
/// the override itself and recurses forever.
pub(crate) fn box_metrics_from_geometry<H: DomHost + ?Sized>(
    host: &mut H,
    key: DomKey,
) -> Option<BoxMetrics> {
    let g = host.geometry(key)?;
    Some(BoxMetrics {
        x: g.x,
        y: g.y,
        width: g.width,
        height: g.height,
        border_top: 0.0,
        border_left: 0.0,
        border_right: 0.0,
        border_bottom: 0.0,
        client_width: g.width,
        client_height: g.height,
        scroll_width: g.width,
        scroll_height: g.height,
        scroll_top: 0.0,
        scroll_left: 0.0,
        offset_top: g.y,
        offset_left: g.x,
        offset_parent: None,
    })
}

/// Why a host tree operation failed, so the binding can raise the
/// right DOMException name (WebIDL: tree surgery throws
/// `HierarchyRequestError` / `NotFoundError`, never a bare bool).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomHostError {
    /// The key does not address a live node (stale / wrong document).
    StaleKey,
    /// The operation would break the tree (node into itself or one of
    /// its descendants, a Document node as a child, …).
    Hierarchy,
    /// A named child (`old`, `sibling`) is not a child of `parent`.
    NotFound,
    /// The document is in a state that forbids the call (e.g.
    /// `document.write` after the document was closed with no parser).
    InvalidState,
    /// The operation is not supported for this node (record 160:
    /// `attachShadow` on an invalid host or a host that already
    /// has a shadow root).
    NotSupported,
}

/// The `attachShadow` init as plain data (Shadow DOM
/// completion): mode plus the flags that used to be
/// accepted-and-ignored. `slot_assignment` is `"named"` or
/// `"manual"` (validated by the binding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowInit {
    pub mode: String,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub slot_assignment: String,
}

impl ShadowInit {
    pub fn new(mode: &str) -> Self {
        Self {
            mode: mode.to_string(),
            delegates_focus: false,
            clonable: false,
            serializable: false,
            slot_assignment: "named".to_string(),
        }
    }
}

// --- M6 Phase 3 (Rec 11): Web Animations API surface ---
//
// pluto-js does not depend on pluto-css, so the animate request is
// plain data: keyframe steps are (offset, declarations) with the
// declarations as (property, css-text) pairs, parsed browser-side
// into `AnimatedValue`s. Only `Element.animate` / `getAnimations`
// are in scope (report §12 boundary).

/// One `Element.animate` keyframe step: an offset in 0..=1 and the
/// declarations at that offset, as (property, css-text) pairs.
pub type WaapiStep = (f32, Vec<(String, String)>);

/// Options for `Element.animate`, as plain data.
#[derive(Debug, Clone)]
pub struct AnimateSpec {
    /// Keyframe steps, in author order (offsets need not be sorted;
    /// the tab thread normalises them like CSS `@keyframes`).
    pub steps: Vec<WaapiStep>,
    /// Duration in milliseconds (0 = instant).
    pub duration_ms: f32,
    /// Delay in milliseconds before the first iteration.
    pub delay_ms: f32,
    /// Timing function name (`"linear"`, `"ease"`, … — parsed
    /// browser-side with the CSS `Easing` parser).
    pub easing: String,
    /// Iteration count; `None` = infinite.
    pub iterations: Option<f32>,
    /// `"normal"` | `"reverse"` | `"alternate"` | `"alternate-reverse"`.
    pub direction: String,
    /// `"none"` | `"forwards"` | `"backwards"` | `"both"`.
    pub fill: String,
}

/// A play-state control for a running WAAPI animation (or, with a
/// name instead of an id, a CSS animation — see
/// [`DomHost::css_animation_control`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WaapiOp {
    /// Freeze at the current progress.
    Pause,
    /// Resume a paused animation.
    Play,
    /// Remove the animation; the element returns to its underlying
    /// values (fill `none` semantics).
    Cancel,
    /// Jump to the end of the active interval; the next tick emits
    /// the final values and the finish event.
    Finish,
    /// Seek to a local time in milliseconds (`currentTime = t`,
    /// record 175). WAAPI only — CSS animations have no seek
    /// surface in the bindings.
    Seek(f32),
}

/// One running animation as `getAnimations()` reports it.
#[derive(Debug, Clone)]
pub struct AnimationInfo {
    /// `Some(id)` for a WAAPI animation, `None` for a CSS one.
    pub id: Option<u64>,
    /// The CSS animation name (WAAPI animations have none).
    pub name: Option<String>,
    /// True once the engine has reported this animation finished.
    pub finished: bool,
}

/// A queued `window.open` request (record 107): the
/// worker-local open id plus the already-resolved URL, the raw
/// target string, and the opener flags from the features
/// string. The tab thread forwards it to the shell as
/// `RendererToBrowser::WindowOpen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowOpenRequest {
    /// Worker-local id: the opener's `WindowProxy` addresses
    /// the new tab by this until the shell answers with the
    /// real tab id.
    pub open_id: u64,
    /// The URL to load, resolved against the document base
    /// (`"about:blank"` when `window.open` got no URL).
    pub url: String,
    /// The raw target string (`""` / `"_blank"` = new tab,
    /// `"_self"` / `"_parent"` / `"_top"` = this tab, anything
    /// else = named target).
    pub target: String,
    /// `noopener` from the features string.
    pub noopener: bool,
    /// `noreferrer` from the features string (implies
    /// `noopener` shell-side).
    pub noreferrer: bool,
}

/// Live state of one nested browsing context, as the
/// embedder's realm may observe it (Stage 4):
/// `contentWindow` proxy identity/origin/location and
/// the `contentDocument` same-origin decision. The
/// renderer (which owns the frame child process)
/// refreshes this on the host; the binding never
/// invents it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameWindowInfo {
    /// The frame document's serialized origin
    /// (`"null"` when opaque / sandboxed).
    pub origin: String,
    /// The frame document's current URL.
    pub url: String,
    /// Whether the frame's current document finished
    /// its load (the `load` event fired).
    pub loaded: bool,
    /// Whether the frame document is same-origin with
    /// the embedder (decided renderer-side, where
    /// opaque origins are minted — never by comparing
    /// serialized strings in JS).
    pub same_origin: bool,
    /// The frame's `window.name`.
    pub name: String,
}

/// This browsing context's place in a frame tree
/// (Stage 4), when it is itself a frame: what
/// `window.parent` / `window.top` proxies report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameTreeInfo {
    pub parent_origin: String,
    pub top_origin: String,
    pub depth: u32,
}

/// What the JS engine needs from the host document. Implemented in wave
/// 2 by the per-tab worker (which owns the `Dom` and talks to the
/// layout actor). All methods are synchronous and run on the tab's
/// worker thread — the only thread that ever touches the `Dom`.
///
/// TODO(M5): when the worker moves across IPC, this trait's implementor
/// becomes a channel client; the trait itself does not change.
///
/// # Wave-2a extensions
///
/// The methods below the wave-1 block are additive (new methods only;
/// no wave-1 signature changed). They carry default implementations
/// that report "not present" so a minimal host still compiles; the
/// production host (per-tab worker over `pluto-html`'s `Dom`, with
/// `pluto-layout::selector_matches` for queries) must override them —
/// a default that returns `None` / empty is a missing feature, not a
/// correct answer, and the bindings document each one. The test host
/// in `pluto-js/src/bindings/test_host.rs` overrides all of them.
pub trait DomHost {
    /// True if `key` still addresses a live node in this document.
    /// Called on every crossing, before any other method.
    fn validate(&self, key: DomKey) -> bool;

    /// The document element (`<html>`), if the document has one.
    fn document_element(&self) -> Option<DomKey>;

    /// The `<body>` element, if the document has one.
    fn body(&self) -> Option<DomKey>;

    /// First element with this `id` in document order, or `None`.
    fn get_element_by_id(&self, id: &str) -> Option<DomKey>;

    /// Window named access (record 176): `(revision, pairs)` —
    /// every `(name, element)` the named-access rules expose
    /// (element `id`s, plus `name` on embed/form/frame/iframe/
    /// img/object), stamped with the document revision they
    /// were read at so the bindings can skip re-syncing the
    /// global object when nothing mutated. Default: no named
    /// elements (a host with no document).
    fn named_elements(&self, _known_revision: Option<u64>) -> (u64, Vec<(String, DomKey)>) {
        (0, Vec::new())
    }

    /// Font loading state (record 176, `document.fonts`):
    /// `(settled, faces)` — `settled` is true when the
    /// document has finished loading, every `@font-face` fetch
    /// has completed, and the landed faces have been applied
    /// by a layout; `faces` lists `(family, status)` per
    /// `@font-face` the host knows (`loading` / `loaded` /
    /// `error`). Default: settled, no faces (a host with no
    /// font pipeline — `document.fonts.ready` resolves at
    /// once, which is the truth for it).
    fn fonts_state(&self) -> (bool, Vec<(String, String)>) {
        (true, Vec::new())
    }

    /// The `textContent` of a node: for an element, the concatenation of
    /// its descendant text; for a text node, its data. `None` if the key
    /// is stale or the node has no text.
    fn text_content(&self, key: DomKey) -> Option<String>;

    /// Set `textContent` (replaces children with a single text node).
    /// Returns false if the key is stale, in which case the binding
    /// surfaces a `TypeError` or a no-op per WebIDL.
    fn set_text_content(&mut self, key: DomKey, text: &str) -> bool;

    /// The node's own character data: a text node's data or a
    /// comment node's data, `None` for other nodes / stale keys.
    /// Unlike [`DomHost::text_content`] this is NOT the subtree
    /// text — it is what `CharacterData.data` reads (and what
    /// React's flight loader reads when it flips a Suspense
    /// comment marker). Defaults to `None`; the production host
    /// and the test host override it.
    fn character_data(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Set a text node's data (`CharacterData.data`). Returns false
    /// if the key is stale or not a text or comment node. Stage 8
    /// Rec 7: this is the JS-visible character-data mutation (it
    /// queues a `characterData` record with the old text).
    fn set_character_data(&mut self, _key: DomKey, _data: &str) -> bool {
        false
    }

    /// A content attribute value, or `None` if absent / key stale.
    fn get_attribute(&self, key: DomKey, name: &str) -> Option<String>;

    /// Set a content attribute. Returns false if the key is stale.
    /// Setting an attribute marks the node's dirty bits (style and
    /// layout, self + subtree) — the write path is lazy, no layout
    /// happens here.
    fn set_attribute(&mut self, key: DomKey, name: &str, value: &str) -> bool;

    /// Mark the subtree rooted at `key` as needing restyle and layout
    /// (sets the Double Dirty Bit flags, self + subtree). This is the
    /// write path: it records the dirt and returns immediately. The
    /// actual restyle/layout happens at the next rendering opportunity.
    fn request_restlye_and_layout(&mut self, key: DomKey);

    /// Geometry of a node, forcing a synchronous layout flush first if
    /// the layout tree is dirty. This is the ONLY sanctioned synchronous
    /// cross-thread call in the design (worker thread blocks on the
    /// layout actor), and it is bounded: the host flushes only the dirty
    /// subtree needed for the query where it can, else the whole
    /// document (wave 2 documents which one it ships). Returns `None`
    /// if the key is stale.
    ///
    /// The host counts forced flushes; see
    /// [`DomHost::forced_flush_count`]. A read/write loop that flushes
    /// once per iteration is layout thrash by design — visible here,
    /// not hidden.
    fn geometry(&mut self, key: DomKey) -> Option<Geometry>;

    /// SVG geometry (record 182): `getBBox` box plus
    /// `getComputedTextLength` for text elements, in the
    /// element's user units. Default: unsupported (zero box
    /// / zero length at the JS surface).
    fn svg_geometry(&mut self, _key: DomKey) -> Option<(Geometry, Option<f64>)> {
        None
    }

    /// Hit-test a point in page coordinates (record 129:
    /// `document.elementFromPoint`): the topmost element's key,
    /// if any. Default: no layout tree, nothing hit.
    fn hit_test(&mut self, _x: f32, _y: f32) -> Option<DomKey> {
        None
    }

    /// Every element at the point, topmost-first (record 129:
    /// `document.elementsFromPoint`). Default: empty.
    fn hit_test_all(&mut self, _x: f32, _y: f32) -> Vec<DomKey> {
        Vec::new()
    }

    /// How many forced synchronous layout flushes this document has
    /// performed. A debug counter so layout thrash is measurable in
    /// tests (wave 2 wires it to the layout actor).
    fn forced_flush_count(&self) -> u64;

    /// Full CSSOM layout metrics for `key` (record 102): the border
    /// box plus client / scroll / offset values. Same forced-flush
    /// contract as [`DomHost::geometry`]. The default derives what
    /// it can from `geometry()` (a host with no layout tree reports
    /// the border box as the client and scroll boxes, zero scroll
    /// offsets, and a null offset parent); the production host
    /// asks the layout actor for the real values. `None` when the
    /// key is stale or the element has no box (`display: none`).
    fn box_metrics(&mut self, key: DomKey) -> Option<BoxMetrics> {
        box_metrics_from_geometry(self, key)
    }
    /// Set a scroll container's scroll offset (record 102):
    /// `scrollTop` / `scrollLeft` setters and `Element.scrollTo`.
    /// The production host records it for the tab thread, which
    /// applies it (clamped to the container's maximum) and
    /// re-collects the display list; a host that cannot scroll
    /// returns false and the binding leaves the offset unchanged.
    /// `x` / `y` are the desired offsets in CSS px.
    fn set_scroll_offset(&mut self, _key: DomKey, _x: f64, _y: f64) -> bool {
        false
    }

    /// Request a viewport scroll (record 102): `window.scrollTo` /
    /// `scrollBy` and `scrollIntoView` reaching the viewport. The
    /// production host records it for the tab thread, which clamps
    /// it to the page maximum and applies it; a host that cannot
    /// scroll ignores it.
    fn request_viewport_scroll(&mut self, _x: f64, _y: f64) {}

    /// Resolve a drag selection's anchor/focus page points to DOM
    /// boundaries (Record 109 resume): the layout actor maps each
    /// point to a `(text node, UTF-16 offset)` pair
    /// (`LayoutTree::selection_boundaries`). The production host
    /// asks the layout actor (same forced-flush contract as
    /// `geometry` — a dirty DOM flushes first, so the boundaries
    /// come from the current layout); other hosts report `None`.
    /// `None` when either end resolves to no boundary.
    fn selection_boundaries(
        &mut self,
        _anchor: (f64, f64),
        _focus: (f64, f64),
    ) -> Option<((DomKey, u32), (DomKey, u32))> {
        None
    }

    // --- Wave-2a extensions (additive; defaults report "not present") ---

    /// The `Document` node itself (the root of the arena), if any.
    /// The `document` wrapper holds this key.
    fn document_node(&self) -> Option<DomKey> {
        None
    }

    /// The `<head>` element, if the document has one.
    fn head(&self) -> Option<DomKey> {
        None
    }

    /// Parent of `key`, or `None` for the document root / stale key.
    fn parent(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    /// Children of `key` in document order (empty for stale keys).
    fn children(&self, _key: DomKey) -> Vec<DomKey> {
        Vec::new()
    }

    /// The `content` DocumentFragment of a `<template>` element
    /// (WHATWG HTML §4.12.3, fix round 3): the fragment holding
    /// the template's children. `None` when `key` is not a
    /// template with contents, or the key is stale. Defaults to
    /// `None`; the production host and the test host override it.
    fn template_content(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    // --- Record 160: Shadow DOM ---

    /// Attach a shadow root (init validated by the binding).
    /// `Err(NotSupported)` for an invalid host or a second
    /// attach.
    fn attach_shadow(&mut self, _key: DomKey, _init: &ShadowInit) -> Result<DomKey, DomHostError> {
        Err(DomHostError::NotSupported)
    }

    /// The stored init for shadow root `key` (`delegatesFocus` /
    /// `clonable` / `serializable` / `slotAssignment` read back
    /// from it).
    fn shadow_options(&self, _key: DomKey) -> Option<ShadowInit> {
        None
    }

    /// `slot.assign(...nodes)` (manual assignment).
    /// `Err(NotSupported)` outside a manual shadow tree,
    /// `Err(NotFound)` for a node that is not a host child.
    fn assign_slot(&mut self, _key: DomKey, _nodes: &[DomKey]) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported)
    }

    /// The shadow root attached to `key`, any mode (the binding
    /// hides closed roots from `element.shadowRoot`).
    fn shadow_root(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    /// The host of shadow root `key`.
    fn shadow_host(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    /// `"open"` / `"closed"` for shadow root `key`.
    fn shadow_mode(&self, _key: DomKey) -> Option<String> {
        None
    }

    fn is_shadow_root(&self, _key: DomKey) -> bool {
        false
    }

    /// Nodes assigned to `<slot>` `key` (flatten = assigned or
    /// fallback, slots expanded).
    fn assigned_nodes(&self, _key: DomKey, _flatten: bool) -> Vec<DomKey> {
        Vec::new()
    }

    /// The slot `key` is assigned to, if any.
    fn assigned_slot(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    /// Element tag name as stored (lowercase from the parser), or
    /// `None` for non-elements / stale keys. The binding uppercases
    /// it for `tagName` per HTML.
    fn tag_name(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// DOM `nodeType`: 1 element, 3 text, 8 comment, 9 document,
    /// 10 doctype. `None` for stale keys.
    fn node_type(&self, _key: DomKey) -> Option<u16> {
        None
    }

    /// DOM `nodeName`: uppercase tag for elements, `#text` /
    /// `#comment` / `#document`, doctype name. `None` for stale keys.
    fn node_name(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// DOM `namespaceURI` as stored (Stage 15, M7 Phase 1, Rec 1):
    /// the element's namespace URI, `""` for the HTML namespace
    /// (the parser's convention — the binding maps it to the HTML
    /// namespace URI). `None` for non-elements / stale keys.
    fn namespace_uri(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// The document title (text of the first `<title>` in `<head>`),
    /// or `None` if there is none.
    fn title(&self) -> Option<String> {
        None
    }

    /// Set the document title (creates/updates the `<title>` element).
    /// Returns false if the document has no `<head>` / key is stale.
    fn set_title(&mut self, _title: &str) -> bool {
        false
    }

    /// Create a detached element node. `None` only on allocation
    /// failure (never in practice); the tag is stored as given.
    fn create_element(&mut self, _tag: &str) -> Option<DomKey> {
        None
    }

    /// Create a detached element node in namespace `namespace`
    /// (`document.createElementNS`, Stage 15, M7 Phase 1, Rec 1):
    /// `""` (or null from JS) is the HTML namespace; the SVG
    /// namespace URI makes an SVG element. Plain `createElement`
    /// always creates an HTML-namespace element. The default impl
    /// is "not present" — hosts that own a `Dom` override it.
    fn create_element_ns(&mut self, _namespace: &str, _tag: &str) -> Option<DomKey> {
        None
    }

    /// Create a detached `DocumentFragment` node
    /// (`document.createDocumentFragment`, record 91): jQuery
    /// 1.9.1 calls it in its support-detection IIFE at load, so
    /// without it the init throws "not a function" and `$` is
    /// never defined. The default impl is "not present" — hosts
    /// that own a `Dom` override it.
    fn create_document_fragment(&mut self) -> Option<DomKey> {
        None
    }

    /// Create a detached HTML document
    /// (`document.implementation.createHTMLDocument`, record
    /// 155): a fresh `Document` node in the same arena holding
    /// `<html><head>[<title>]</head><body></body></html>`, with
    /// the title text set when `title` is `Some`. It is NOT the
    /// tab's document and is never laid out; scripts use it as a
    /// scratch tree (jQuery's support tests, HTML parsing into a
    /// throwaway body). Returns the document node's key. The
    /// default impl is "not present" — hosts that own a `Dom`
    /// override it.
    fn create_html_document(&mut self, _title: Option<&str>) -> Option<DomKey> {
        None
    }

    /// Whether `eval()` / the `Function` constructor may run under
    /// the document's CSP (Stage 15, M7 Phase 1, Rec 11): the seam
    /// for the later phase that installs a CSP-aware eval override
    /// in `install_globals`. Default `true` — a host with no
    /// policies known allows eval, as before. rquickjs's built-in
    /// `eval` has no host hook, so this is not yet wired to
    /// execution; replacing the global would turn direct eval into
    /// global-scope eval and break `eval("localVar")` inside
    /// functions on allowed pages.
    fn eval_allowed(&self) -> bool {
        true
    }

    /// Live collection items for `kind` under `scope` (record
    /// 129): the shared walk behind `getElementsByTagNameNS`
    /// and the `HTMLCollection` Proxy. `kind` is one of
    /// `"children"`, `"tag"` (`arg` = tag or `"*"`), `"class"`
    /// (`arg` = space-separated classes), `"tagNS"` (`arg` =
    /// local name, `arg2` = namespace URI or `"*"`), `"name"`
    /// (`arg` = the `name` attribute). Namespace matching uses
    /// the host's `namespace_uri` convention ("" = the HTML
    /// namespace, reported as
    /// `http://www.w3.org/1999/xhtml`).
    fn collection_items(&self, kind: &str, scope: DomKey, arg: &str, arg2: &str) -> Vec<DomKey> {
        if kind == "children" {
            return self.children(scope);
        }
        // Record 177: form collections are live HTMLCollections
        // like the rest — `form.elements` used to be a snapshot
        // Array with no `namedItem`/`item`, which broke
        // reddit.com's challenge shell
        // (`form.elements.namedItem("solution")` threw
        // "not a function", so the form never submitted).
        if kind == "form-controls" {
            return self.form_controls(scope);
        }
        if kind == "form-options" {
            return self.form_options(scope);
        }
        let mut out = Vec::new();
        // Pre-order DFS in document order: the stack holds
        // siblings in reverse, so each pop is the next node in
        // document order.
        let mut stack: Vec<DomKey> = self.children(scope);
        stack.reverse();
        while let Some(key) = stack.pop() {
            let kids = self.children(key);
            for kid in kids.iter().rev() {
                stack.push(*kid);
            }
            if self.node_type(key) != Some(1) {
                continue;
            }
            let matched = match kind {
                "tag" => {
                    arg == "*"
                        || self
                            .tag_name(key)
                            .is_some_and(|t| t.eq_ignore_ascii_case(arg))
                }
                "tagNS" => {
                    let ns_ok = arg2 == "*"
                        || match self.namespace_uri(key) {
                            Some(ns) if ns.is_empty() => arg2 == "http://www.w3.org/1999/xhtml",
                            Some(ns) => ns == arg2,
                            None => false,
                        };
                    let local_ok = arg == "*"
                        || self
                            .tag_name(key)
                            .is_some_and(|t| t.eq_ignore_ascii_case(arg));
                    ns_ok && local_ok
                }
                "class" => {
                    let classes = self.get_attribute(key, "class").unwrap_or_default();
                    let have: Vec<&str> = classes.split_ascii_whitespace().collect();
                    arg.split_ascii_whitespace().all(|tok| have.contains(&tok))
                }
                "name" => self.get_attribute(key, "name").as_deref() == Some(arg),
                _ => false,
            };
            if matched {
                out.push(key);
            }
        }
        out
    }

    /// Create a detached text node.
    fn create_text_node(&mut self, _data: &str) -> Option<DomKey> {
        None
    }

    /// Create a detached comment node (Record 101:
    /// `document.createComment`). Default: not present.
    fn create_comment(&mut self, _data: &str) -> Option<DomKey> {
        None
    }

    /// Create a detached processing-instruction node (record 129:
    /// `document.createProcessingInstruction`). Default: not
    /// present.
    fn create_processing_instruction(&mut self, _target: &str, _data: &str) -> Option<DomKey> {
        None
    }

    /// Append `child` under `parent` (detaching it first). The host
    /// enforces the hierarchy rules and reports why it refused, so
    /// the binding can raise the right DOMException.
    fn append_child(&mut self, _parent: DomKey, _child: DomKey) -> Result<(), DomHostError> {
        Err(DomHostError::StaleKey)
    }

    /// Insert `child` under `parent` before `sibling` (`None` =
    /// append). `sibling` must be a child of `parent`.
    fn insert_before(
        &mut self,
        _parent: DomKey,
        _child: DomKey,
        _sibling: Option<DomKey>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::StaleKey)
    }

    /// Detach `child` from `parent`. `child` must be a child of
    /// `parent` (else `NotFound`).
    fn remove_child(&mut self, _parent: DomKey, _child: DomKey) -> Result<(), DomHostError> {
        Err(DomHostError::StaleKey)
    }

    /// Replace `old` with `new` under `parent`, keeping position.
    fn replace_child(
        &mut self,
        _parent: DomKey,
        _old: DomKey,
        _new: DomKey,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::StaleKey)
    }

    /// Insert `nodes` under `parent` in order, before `before`
    /// (`None` = append), as ONE observer-visible insertion
    /// (observer record): `ParentNode.append`/`prepend` and
    /// fragment insertion queue a single `childList` record for
    /// the whole run. `DocumentFragment` arguments expand to
    /// their children. The default loops the single-node ops
    /// (one record per node); hosts over a real `Dom` override
    /// with the coalesced `Dom::insert_nodes`.
    fn insert_nodes(
        &mut self,
        parent: DomKey,
        before: Option<DomKey>,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        let expanded = self.expand_fragments(nodes);
        for node in expanded {
            self.insert_before(parent, node, before)?;
        }
        Ok(())
    }

    /// Replace every child of `parent` with `nodes`
    /// (`ParentNode.replaceChildren`, observer record): one
    /// `childList` record carrying all removed + added nodes.
    /// Fragments expand. Default loops; `Dom` hosts override.
    fn replace_all_children(
        &mut self,
        parent: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        let expanded = self.expand_fragments(nodes);
        for child in self.children(parent) {
            if !expanded.contains(&child) {
                self.remove_child(parent, child)?;
            }
        }
        for node in expanded {
            self.append_child(parent, node)?;
        }
        Ok(())
    }

    /// Expand `DocumentFragment` entries to their children, in
    /// order (the DOM "convert nodes into a node" step).
    fn expand_fragments(&self, nodes: &[DomKey]) -> Vec<DomKey> {
        let mut out = Vec::new();
        for &node in nodes {
            if self.node_type(node) == Some(11) {
                out.extend(self.children(node));
            } else {
                out.push(node);
            }
        }
        out
    }

    /// Remove a content attribute. Returns false if the key is stale
    /// (removing an absent attribute is a silent success).
    fn remove_attribute(&mut self, _key: DomKey, _name: &str) -> bool {
        false
    }

    /// True if the element has a content attribute of this name.
    fn has_attribute(&self, _key: DomKey, _name: &str) -> bool {
        false
    }

    // --- Stage 13 (M5 forms) extensions (additive; defaults report
    // "not a control" so hosts without form state keep compiling) ---

    /// Whether `key` is a form control (`input` / `textarea` /
    /// `select`).
    fn is_form_control(&self, _key: DomKey) -> bool {
        false
    }

    /// The `<input>` `type` IDL value (lowercased, `"text"` default).
    fn input_type(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Whether the control is disabled (own attribute or a disabled
    /// `<fieldset>` ancestor).
    fn is_disabled(&self, _key: DomKey) -> bool {
        false
    }

    /// Live `.value` of a control, or `None` for non-controls.
    fn form_value(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Default (parse-time) value of a control.
    fn form_default_value(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Whether the live value was set by typing / the IDL setter.
    fn form_value_dirty(&self, _key: DomKey) -> bool {
        false
    }

    /// Set the live value (IDL `.value` setter): marks it dirty.
    fn set_form_value(&mut self, _key: DomKey, _value: &str) -> bool {
        false
    }

    /// Live checkedness of a checkbox / radio.
    fn form_checked(&self, _key: DomKey) -> Option<bool> {
        None
    }

    /// Set the live checkedness (IDL `.checked` setter).
    fn set_form_checked(&mut self, _key: DomKey, _checked: bool) -> bool {
        false
    }

    /// Live selected index of a `<select>`.
    fn form_selected_index(&self, _key: DomKey) -> Option<i64> {
        None
    }

    /// Set the selected index of a `<select>`.
    fn set_form_selected_index(&mut self, _key: DomKey, _index: i64) -> bool {
        false
    }

    /// A `<select>`'s `<option>` keys in tree order.
    fn form_options(&self, _key: DomKey) -> Vec<DomKey> {
        Vec::new()
    }

    /// The `<form>` that owns a control, or `None`.
    fn form_owner(&self, _key: DomKey) -> Option<DomKey> {
        None
    }

    /// All controls owned by a form, in document order.
    fn form_controls(&self, _key: DomKey) -> Vec<DomKey> {
        Vec::new()
    }

    /// All `<form>` elements in the document, in document order.
    fn document_forms(&self) -> Vec<DomKey> {
        Vec::new()
    }

    /// The submission entry list of a form: successful controls
    /// only, `(name, value)` in document order. `submitter` is the
    /// button that submitted, if any.
    fn form_entries(&self, _key: DomKey, _submitter: Option<DomKey>) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Reset a form's controls to their seeded defaults.
    fn reset_form(&mut self, _key: DomKey) -> bool {
        false
    }

    /// Caret offset (chars) of a text control.
    fn form_caret(&self, _key: DomKey) -> Option<usize> {
        None
    }

    /// Selection range `[start, end)` of a text control.
    fn form_selection(&self, _key: DomKey) -> Option<(usize, usize)> {
        None
    }

    /// Set the caret / selection of a text control.
    /// Insert `text` at the caret (replacing the selection),
    /// honouring `maxlength` (Stage 13 Rec 4). Returns the new
    /// caret position, or `None` when the node is not an editable
    /// text control.
    fn insert_form_text(&mut self, _key: DomKey, _text: &str) -> Option<usize> {
        None
    }

    /// Delete one char before (`backspace`) or after the caret
    /// (or the whole selection) (Stage 13 Rec 4). Returns the new
    /// caret position, or `None` when the node is not editable.
    fn delete_form_text(&mut self, _key: DomKey, _backspace: bool) -> Option<usize> {
        None
    }

    fn set_form_selection(&mut self, _key: DomKey, _start: usize, _end: usize) -> bool {
        false
    }

    /// The custom validity message set by `setCustomValidity`
    /// (empty = no custom error).
    fn custom_validity(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Set the custom validity message (empty clears it).
    fn set_custom_validity(&mut self, _key: DomKey, _message: &str) -> bool {
        false
    }

    /// The currently focused element (`document.activeElement`),
    /// or `None` when nothing is focused.
    fn active_element(&self) -> Option<DomKey> {
        None
    }

    /// Focus `key` (the `focus()` IDL method): returns false when
    /// the node cannot take focus. The renderer moves its own
    /// focus state too; this only records the host-side focus the
    /// bindings read back.
    /// Take a focus change queued by `focus_element` /
    /// `blur_element` for the renderer to apply (Stage 13 Rec 3):
    /// the host cannot move the tab's focus itself — the tab
    /// thread owns `state.focused` — so JS-driven focus is a
    /// pending request the tab thread drains after each JS run
    /// (like `take_pending_navigation`). `None` = no pending
    /// change; `Some(Some(key))` = focus that node;
    /// `Some(None)` = blur.
    fn take_pending_focus(&mut self) -> Option<Option<DomKey>> {
        None
    }

    fn focus_element(&mut self, _key: DomKey) -> bool {
        false
    }

    /// Blur the focused element (the `blur()` IDL method).
    fn blur_element(&mut self) {}

    /// `document.cookie` for the document origin: non-HttpOnly
    /// cookies as `name=value; ...`, or `None` when the host has
    /// no jar.
    fn document_cookie(&self) -> Option<String> {
        None
    }

    /// Set one cookie from `document.cookie = "..."` (a single
    /// `name=value` pair plus attributes, `store_set_cookie`
    /// semantics). Returns false when the host has no jar.
    fn set_document_cookie(&mut self, _cookie: &str) -> bool {
        false
    }

    /// Queue a form submission for the renderer to perform
    /// (`form.submit()` / `requestSubmit()` after validation and
    /// the `submit` event): the tab thread drains the queue and
    /// navigates through the loader. Returns false when the host
    /// cannot submit (no renderer attached).
    fn request_form_submit(&mut self, _form: DomKey, _submitter: Option<DomKey>) -> bool {
        false
    }

    /// Drain queued form submissions, oldest first.
    fn take_pending_form_submits(&mut self) -> Vec<(DomKey, Option<DomKey>)> {
        Vec::new()
    }

    /// First element in `scope`'s subtree (including `scope` itself
    /// if it is an element) matching `selector`, in document order.
    /// The production host implements this with the Stage-6 selector
    /// matcher (`pluto-layout::selector_matches` over the parsed
    /// `pluto-css::Selector`); the binding never matches selectors
    /// itself. An invalid selector returns `None` (the binding
    /// surfaces `null` for `querySelector` — M4 departure: the spec
    /// throws `SyntaxError` for an invalid selector; see the binding).
    fn query_selector(&self, _scope: DomKey, _selector: &str) -> Option<DomKey> {
        None
    }

    /// All elements in `scope`'s subtree matching `selector`, in
    /// document order. Same matcher note as [`DomHost::query_selector`].
    fn query_selector_all(&self, _scope: DomKey, _selector: &str) -> Vec<DomKey> {
        Vec::new()
    }

    /// Serialised `innerHTML` of `key` (its children as markup).
    /// `None` for stale keys.
    fn inner_html(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Parse `html` as a fragment in the context of `key` and replace
    /// its children with the fragment's nodes. `<script>` elements the
    /// fragment creates are inert (they never execute). Returns false
    /// if the key is stale. The fragment parser is the parser-seams
    /// agent's `parse_fragment` in `pluto-html`; this trait only
    /// carries the call across the boundary.
    fn set_inner_html(&mut self, _key: DomKey, _html: &str) -> bool {
        false
    }

    /// Parse `html` as a fragment and insert its nodes adjacent to
    /// `key` at `position` (`beforebegin` / `afterbegin` /
    /// `beforeend` / `afterend`, per WHATWG `insertAdjacentHTML`).
    /// The fragment context is `key` for `afterbegin` / `beforeend`
    /// and `key`'s parent for `beforebegin` / `afterend`. `<script>`
    /// elements the fragment creates are inert. Returns false if
    /// the key is stale; a `beforebegin` / `afterend` on an element
    /// with no parent is a no-op that returns true (per spec).
    /// The binding validates the position first (an invalid
    /// position raises `SyntaxError` before this is called).
    fn insert_adjacent_html(&mut self, _key: DomKey, _position: &str, _html: &str) -> bool {
        false
    }

    /// `Range.createContextualFragment(html)` (record 180):
    /// parse `html` in `context`'s fragment context and return
    /// a detached `DocumentFragment` holding the nodes. Unlike
    /// `innerHTML`, scripts in the fragment are NOT
    /// already-started: the spec resets that flag, so they
    /// prepare (and execute, CSP-gated with inserter trust)
    /// when the fragment is inserted into the document.
    /// `None` = host cannot; the binding falls back to a
    /// scratch-element parse (scripts inert there).
    fn parse_contextual_fragment(&mut self, _context: DomKey, _html: &str) -> Option<DomKey> {
        None
    }

    /// `document.write(text)`: insert markup at the parser's insertion
    /// point (parser agent's stack), or — with no active parser — the
    /// implicit-`open()` path. Returns false when the document state
    /// forbids the write; the binding raises `InvalidStateError`.
    fn document_write(&mut self, _text: &str) -> bool {
        false
    }

    /// `document.open()`: replace the document in place. Returns false
    /// when called from a parser-inserted script (ignored per spec).
    fn document_open(&mut self) -> bool {
        false
    }

    /// `document.close()`: finish the document (emit EOF). Returns
    /// false when there is nothing to close.
    fn document_close(&mut self) -> bool {
        false
    }

    /// The raw `style` attribute text of `key` (the CSSOM
    /// `cssText`), or `None` for stale keys / no `style` attribute.
    fn style_text(&self, _key: DomKey) -> Option<String> {
        None
    }

    /// Set the raw `style` attribute text of `key`. Returns false if
    /// the key is stale.
    fn set_style_text(&mut self, _key: DomKey, _css: &str) -> bool {
        false
    }

    /// A script/callback error surfaced to the host (the integration
    /// wave wires this to `window.onerror` reporting / the shell log).
    /// Default: ignore — `TabJs::script_errors` already records it.
    fn report_error(&self, _message: &str) {}

    // --- Stage 12 Rec 7: binding-batch host hooks (defaults are
    // "not present"; the production host overrides them, the test
    // host implements them — a default here is a missing feature,
    // not a correct answer) ---

    /// The document's URL (the `window.location` base), if the host
    /// tracks one. `None` means the realm cannot know the URL and
    /// `location` reads as `about:blank`.
    fn document_url(&self) -> Option<String> {
        None
    }

    /// The effective base URL relative URLs resolve against (record
    /// 106): the first `<base href>` in tree order, resolved
    /// against [`DomHost::document_url`] — or the document URL
    /// itself when there is no usable base. The production host
    /// computes it from the live DOM, so a script-inserted
    /// `<base>` takes effect on the next resolution; the default
    /// is the document URL (correct for hosts with no DOM view).
    /// Origin, referrer, cookies, and `location` keep using
    /// `document_url`; only *resolution* uses this.
    fn effective_base_url(&self) -> Option<String> {
        self.document_url()
    }

    /// Ask the shell to navigate to `url` (`replace` = `location.replace`
    /// semantics, no new history entry). The realm never navigates
    /// itself: the shell performs the navigation and the next
    /// document's `document_url` reflects it. Default: ignore.
    fn request_navigation(&mut self, _url: &str, _replace: bool) {}

    /// Set the document URL without navigating (Stage 16 Phase 3,
    /// Rec 8/9): `history.pushState` / `replaceState` and
    /// same-document hash changes update the URL in place, so
    /// `location.href` reads the new URL immediately. The host
    /// records it; the shell learns the new URL from the
    /// `HistoryPush` / `HistoryReplace` message. Default: ignore.
    fn set_document_url(&mut self, _url: &str) {}
    /// Explicit serialized document origin (Stage 4): opaque sandbox / creator-inherited srcdoc-blank / data. None = derive URL.
    fn document_origin(&self) -> Option<String> { None }
    fn set_document_origin(&mut self, _origin: Option<String>) {}
    /// Resolution base distinct from document URL (srcdoc/blank embedder base).
    fn set_resolution_base_url(&mut self, _url: Option<String>) {}
    /// Iframe sandbox tokens for this document (empty vec + sandboxed flag distinguishes absent vs empty sandbox).
    fn set_frame_sandbox(&mut self, _sandboxed: bool, _tokens: Vec<String>) {}
    fn frame_sandbox_allows(&self, _token: &str) -> bool { true }

    /// Record a `history.pushState()` for the shell (Stage 16 Phase
    /// 3, Rec 8): the host forwards it as `HistoryPush` on the
    /// next tick drain. `state_json` is the serialized state, or
    /// `None` for `null`. Default: ignore.
    fn request_history_push(&mut self, _url: &str, _state_json: Option<&str>) {}

    /// Record a `history.replaceState()` for the shell (Stage 16
    /// Phase 3, Rec 8): like `request_history_push`, but the shell
    /// replaces the current entry instead of pushing. Default:
    /// ignore.
    fn request_history_replace(&mut self, _url: &str, _state_json: Option<&str>) {}

    /// Ask the shell to move the session-history index by `delta`
    /// (Stage 16 Phase 3, Rec 8): `history.back()` / `forward()` /
    /// `go(n)`. The shell navigates with `CommitNavigation {
    /// traversal: true }`; a delta that moves nowhere is a no-op.
    /// Default: ignore.
    fn request_history_traversal(&mut self, _delta: i32) {}

    // --- Record 107: `window.open` / `window.close` / `window.name`
    // --- / `window.opener` / cross-tab `postMessage` ---

    /// Ask the shell to open `url` in a new tab (or navigate /
    /// reuse one for a named / `_self` target — the shell decides
    /// from `target`). Returns a worker-local open id: the shell
    /// answers with the real tab id (`resolve_window_open`), and
    /// until then the opener's `WindowProxy` addresses the tab by
    /// this id. `noopener` / `noreferrer` come from the features
    /// string (`noreferrer` implies `noopener` shell-side). The
    /// URL is already resolved against the document base by the
    /// binding. Default: return 0 and ignore (the proxy never
    /// resolves — `closed` stays false, `close()` /
    /// `postMessage()` are dropped).
    fn request_window_open(
        &mut self,
        _url: &str,
        _target: &str,
        _noopener: bool,
        _noreferrer: bool,
    ) -> u64 {
        0
    }

    /// Drain the queued `window.open` requests, in call order.
    /// The tab thread forwards each to the shell as
    /// `RendererToBrowser::WindowOpen`.
    fn take_pending_window_opens(&mut self) -> Vec<WindowOpenRequest> {
        Vec::new()
    }

    /// Record the shell's answer for `open_id`: the tab it
    /// opened / navigated / reused. Any `close()` /
    /// `postMessage()` the page made on the proxy before the
    /// answer arrived flushes into the pending queues now.
    fn resolve_window_open(&mut self, _open_id: u64, _tab_id: u64) {}

    /// The real tab id for a resolved open id, or `None` while
    /// the shell has not answered yet.
    fn open_tab_id(&self, _open_id: u64) -> Option<u64> {
        None
    }

    /// Whether the tab behind `open_id` is known-closed
    /// (resolved and reported closed, or closed via this proxy).
    fn is_open_closed(&self, _open_id: u64) -> bool {
        false
    }

    /// Close the tab behind `open_id` (`WindowProxy.close()`):
    /// if the shell has not answered yet, the close is queued
    /// and fires on `resolve_window_open`.
    fn request_open_close(&mut self, _open_id: u64) {}

    /// Post a message to the tab behind `open_id`
    /// (`WindowProxy.postMessage()`): `data_json` is the JSON
    /// serialisation of the structured-cloned payload,
    /// `target_origin` the expected origin of the target
    /// document, `source_origin` this document's origin. If the
    /// shell has not answered yet, the message is queued and
    /// fires on `resolve_window_open`.
    fn request_open_message(
        &mut self,
        _open_id: u64,
        _data_json: String,
        _target_origin: String,
        _source_origin: String,
    ) {
    }

    /// Ask the shell to close a tab (record 107,
    /// `window.close()` / `WindowProxy.close()`): `None` closes
    /// this tab, `Some(id)` closes that tab. The shell only
    /// closes tabs opened by script — a close ask for a
    /// user-opened tab is a no-op there. Default: ignore.
    fn request_window_close(&mut self, _target_tab_id: Option<u64>) {}

    /// Drain the queued close requests, in call order. The tab
    /// thread forwards each to the shell as
    /// `RendererToBrowser::WindowClose`.
    fn take_pending_window_closes(&mut self) -> Vec<Option<u64>> {
        Vec::new()
    }

    /// This browsing context's name (`window.name`): "" when
    /// unnamed. Default: "".
    fn window_name(&self) -> String {
        String::new()
    }

    /// Set this browsing context's name (`window.name = ...`):
    /// the shell records it so a later `window.open(url, name)`
    /// can reuse this tab as a named target. Default: ignore.
    fn set_window_name(&mut self, _name: &str) {}

    /// Drain a pending name change, if `window.name` was set
    /// since the last drain. The tab thread forwards it to the
    /// shell as `RendererToBrowser::WindowName`.
    fn take_pending_window_name(&mut self) -> Option<String> {
        None
    }

    /// The tab id of this tab's opener (`window.opener`), or
    /// `None` when there is none (a user-opened tab, or
    /// `noopener` / `noreferrer` on the open). Set by the worker
    /// from `BrowserToRenderer::SetOpener`. Default: `None`.
    fn opener_tab_id(&self) -> Option<u64> {
        None
    }

    /// Record this tab's opener (worker-side, from
    /// `BrowserToRenderer::SetOpener`). `noopener` true means
    /// the opener is severed — `opener_tab_id` then reads
    /// `None` even when an id was supplied.
    fn set_opener(&mut self, _opener_tab_id: Option<u64>, _noopener: bool) {}

    /// Whether `tab_id` is known-closed (the shell broadcast
    /// `TabClosed`, or this tab closed it via a proxy).
    /// Default: false.
    fn is_tab_closed(&self, _tab_id: u64) -> bool {
        false
    }

    /// Whether THIS window is known-closed (record 116): the
    /// shell broadcast `TabClosed` for this tab, or this tab
    /// closed itself via `window.close()` (a script-opened
    /// tab — the shell only closes those). Read by the live
    /// `window.closed` accessor on the global window. Default:
    /// false.
    fn is_window_closed(&self) -> bool {
        false
    }

    /// Record `tab_id` as closed (worker-side, from
    /// `BrowserToRenderer::TabClosed`, or a proxy `close()`).
    fn mark_tab_closed(&mut self, _tab_id: u64) {}

    /// Post a message to another tab's window
    /// (`WindowProxy.postMessage()` to a resolved tab):
    /// `data_json` is the JSON serialisation of the
    /// structured-cloned payload, `target_origin` the expected
    /// origin of the target document, `source_origin` this
    /// document's origin. Default: ignore.
    fn request_cross_tab_message(
        &mut self,
        _target_tab_id: u64,
        _data_json: String,
        _target_origin: String,
        _source_origin: String,
    ) {
    }

    /// Drain the queued cross-tab messages, in call order. The
    /// tab thread forwards each to the shell as
    /// `RendererToBrowser::CrossTabMessage`.
    fn take_pending_cross_tab_messages(&mut self) -> Vec<(u64, String, String, String)> {
        Vec::new()
    }

    // --- Stage 4: nested browsing contexts (iframe) ---

    /// Queue a `postMessage` to the frame behind iframe
    /// element `key` (`contentWindow.postMessage`).
    /// `data_json` is the structured-clone JSON wire
    /// form, exactly like cross-tab messages; the frame
    /// child enforces `target_origin`. Default: ignore
    /// (a host with no frame processes).
    fn request_frame_message(
        &mut self,
        _key: DomKey,
        _data_json: String,
        _target_origin: String,
        _source_origin: String,
    ) {
    }

    /// Drain queued frame messages:
    /// `(iframe key, data_json, target_origin,
    /// source_origin)`, in call order.
    fn take_pending_frame_messages(
        &mut self,
    ) -> Vec<(DomKey, String, String, String)> {
        Vec::new()
    }

    /// Queue a `postMessage` to this frame's parent
    /// (`window.parent.postMessage`), or to the top
    /// (`window.top.postMessage`, `to_top: true` —
    /// relayed up the ancestor chain renderer-side).
    /// Default: ignore (a top-level host has no parent).
    fn request_parent_message(
        &mut self,
        _data_json: String,
        _target_origin: String,
        _source_origin: String,
        _to_top: bool,
    ) {
    }

    /// Drain queued parent messages:
    /// `(data_json, target_origin, source_origin,
    /// to_top)`, in call order.
    fn take_pending_parent_messages(
        &mut self,
    ) -> Vec<(String, String, String, bool)> {
        Vec::new()
    }

    /// Live state of the frame behind iframe `key`, or
    /// `None` when the element has no browsing context
    /// (not connected, depth-capped, spawn failed).
    fn frame_window_info(&self, _key: DomKey) -> Option<FrameWindowInfo> {
        None
    }

    /// Record live frame state (renderer-side refresh).
    fn set_frame_window_info(
        &mut self,
        _key: DomKey,
        _info: Option<FrameWindowInfo>,
    ) {
    }

    /// Queue a navigation of the frame behind iframe
    /// `key` (`contentWindow.location.href = ...`, a
    /// cross-origin-allowed write). The URL is already
    /// resolved against the embedder base.
    fn request_frame_navigate(&mut self, _key: DomKey, _url: String) {}

    /// Drain queued frame navigations, in call order.
    fn take_pending_frame_navigations(&mut self) -> Vec<(DomKey, String)> {
        Vec::new()
    }

    /// This context's place in a frame tree, when it is
    /// itself a frame (`None` at top level, where
    /// `window.parent === window.top === window`).
    fn frame_tree_info(&self) -> Option<FrameTreeInfo> {
        None
    }

    /// Record this context's frame-tree place
    /// (renderer-side, from `SetFrameContext`).
    fn set_frame_tree_info(&mut self, _info: Option<FrameTreeInfo>) {}

    /// Queue a top-level navigation ask from inside a
    /// frame (`window.top.location = ...`,
    /// `window.open(url, "_top")`). The renderer gates
    /// it on the sandbox flags and relays it to the
    /// parent; a top-level context navigates itself.
    fn request_top_navigation(&mut self, _url: String) {}

    /// Drain queued top-navigation asks, in call order.
    fn take_pending_top_navigations(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// This tab's shell-assigned id, when the host knows it
    /// (the production host does; the test host reports what
    /// the test set). Used for the `_self` / `_parent` /
    /// `_top` `window.open` proxy. Default: `None`.
    fn own_tab_id(&self) -> Option<u64> {
        None
    }

    /// Attribute names of `key`, in source order (empty for stale
    /// keys). Backs `dataset` (which needs the `data-*` subset) and
    /// `cloneNode` (which copies attributes).
    fn attribute_names(&self, _key: DomKey) -> Vec<String> {
        Vec::new()
    }

    /// Deep- (`deep` = true) or shallow-clone `key` into a detached
    /// node: same tag / text / attributes, children copied only
    /// when `deep`. `None` for stale keys. The binding wraps the
    /// result; the clone is not inserted anywhere.
    fn clone_node(&mut self, _key: DomKey, _deep: bool) -> Option<DomKey> {
        None
    }

    /// Ask the shell to fetch + decode an image at `url` (resolved
    /// against the document base `base_url`), for an `Image()`
    /// object or an `<img>` whose `src` was set from JS. The shell
    /// routes this through the Stage 11 image store (same gates as
    /// the preload scanner: mixed content, blocker, HTTP cache)
    /// and reports back via `TabJs::notify_image_loaded` /
    /// `notify_image_failed`, which fire `load` / `error` on the
    /// element. Default: ignore (the image never loads).
    fn request_image(&mut self, _url: &str, _base_url: &str) {}

    /// Decode image bytes to RGBA8 `(width, height, rgba)`
    /// synchronously (Stage 5b `createImageBitmap`): the
    /// engine implements this over `pluto_paint::decode_image`
    /// so JPEG/GIF/WebP/SVG match the `<img>` pipeline
    /// (EXIF orientation, SVG rasterisation). Default:
    /// `None` — the bindings fall back to the `image` crate
    /// (no SVG) and reject honestly when that fails too.
    fn decode_image_rgba(&mut self, _bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        None
    }

    // --- Stage 16 (M8 Phase 2, Rec 4): media + track fetches ---

    /// Ask the shell to fetch a media candidate for the element
    /// `key` (resolved `url` against `base_url`, `mime_hint` from
    /// the `<source type>` or ""). The shell routes it through
    /// the broker (same gates as preloads: mixed content, CSP
    /// media-src, blocker) and reports back via
    /// `TabJs::deliver_media` / `notify_media_failed`, which
    /// load the session or try the next candidate. Default:
    /// ignore (the media never loads).
    fn request_media(&mut self, _key: DomKey, _url: &str, _base_url: &str, _mime_hint: &str) {}

    /// Ask the shell to fetch a `<track>` file for the element
    /// `key` (`track_idx` is the index in the element's
    /// `track_elements`, in document order). The shell reports
    /// back via `TabJs::deliver_track` / `notify_track_failed`,
    /// which parse the WebVTT into the session. Default: ignore
    /// (the track stays cue-less).
    fn request_track(&mut self, _key: DomKey, _track_idx: usize, _url: &str, _base_url: &str) {}

    // --- Stage 8 Rec 7: MutationObserver (DOM-side registry) ---

    /// Register a mutation observer on `target`. Returns false when
    /// the target is not a live node. Default: no registry — the
    /// observer never fires (the production and test hosts override
    /// this by delegating to `pluto-html`'s `Dom`).
    fn observe_mutation(
        &mut self,
        _observer_id: u64,
        _target: DomKey,
        _options: MutationObserverOptions,
    ) -> bool {
        false
    }

    /// Drop a mutation observer: registrations and queued records
    /// are discarded.
    fn disconnect_mutation_observer(&mut self, _observer_id: u64) {}

    /// Drain one mutation observer's queued records.
    fn take_mutation_records(&mut self, _observer_id: u64) -> Vec<ObserverMutationRecord> {
        Vec::new()
    }

    /// Mutation observers with undelivered records, in
    /// first-record order (peek — does not drain).
    fn pending_mutation_observers(&self) -> Vec<u64> {
        Vec::new()
    }

    /// Mutation observers with undelivered records, in
    /// first-record order. Drained by the loop's microtask
    /// checkpoint before delivery.
    fn take_pending_mutation_observers(&mut self) -> Vec<u64> {
        Vec::new()
    }

    /// Record 160: `<slot>` keys with a queued `slotchange`.
    fn take_pending_slotchanges(&mut self) -> Vec<DomKey> {
        Vec::new()
    }

    // --- Stage 8 Rec 8: ResizeObserver (layout sizes) ---

    /// Content-box size of `key` in CSS px, or `None` when the key
    /// is stale / unrendered. Default: the border-box size from
    /// [`DomHost::geometry`] (no padding data at this layer — the
    /// browser's worker step supplies real content sizes from the
    /// layout tree instead).
    fn content_size(&mut self, key: DomKey) -> Option<(f64, f64)> {
        self.geometry(key).map(|g| (g.width, g.height))
    }

    /// DOM depth of `key` (document root = 0), or `None` when the
    /// key is stale. The resize gather orders entries
    /// shallowest-first; `None` is treated as depth 0.
    fn depth(&self, _key: DomKey) -> Option<usize> {
        None
    }

    /// Full `ResizeObserver` sizes for `key` (observer record):
    /// border box, content box, device-pixel content box, and
    /// the content offset — from the layout tree when the host
    /// has one, so the tok-js path (which gathers through the
    /// host) reports the same content/border split the QuickJS
    /// worker step measures. Default: border from `geometry()`,
    /// content from `content_size()`, offset (0,0), DPR 1.
    fn observed_sizes(&mut self, key: DomKey) -> Option<crate::observers::ObservedSizes> {
        let geometry = self.geometry(key)?;
        let content = self
            .content_size(key)
            .unwrap_or((geometry.width, geometry.height));
        Some(crate::observers::ObservedSizes {
            border: (geometry.width, geometry.height),
            content,
            device_pixel: content,
            content_offset: (0.0, 0.0),
        })
    }

    // --- M6 Phase 3 (Rec 11): computed style + WAAPI ---

    /// The computed value of one property for `key`, reflecting
    /// in-flight animated values. Record 175: `&mut self` —
    /// the production host flushes pending style changes and
    /// samples the animation engine synchronously on read, so
    /// a same-task mutation + `getComputedStyle` sees the
    /// transition/animation value, not the stale cache.
    /// `None` when the key is stale or the property is not
    /// cached.
    fn computed_style(&mut self, _key: DomKey, _property: &str) -> Option<String> {
        None
    }

    /// All cached computed (property, value) pairs for `key`
    /// (after the same flush as [`Self::computed_style`]).
    fn computed_styles(&mut self, _key: DomKey) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Queue a WAAPI animation on `key` and return its id (the
    /// tab thread drains the queue each tick and starts it in
    /// the animation engine). `None` when the host cannot start
    /// animations (the binding then returns a stillborn
    /// Animation whose `playState` is `"idle"`).
    fn request_animate(&mut self, _key: DomKey, _spec: AnimateSpec) -> Option<u64> {
        None
    }

    /// The animations currently running on `key`: WAAPI ones by
    /// id, CSS ones by name. `finished` is set once the engine
    /// has reported the animation finished.
    fn get_animations(&self, _key: DomKey) -> Vec<AnimationInfo> {
        Vec::new()
    }

    /// Apply a play-state control to a WAAPI animation (queued
    /// for the tab thread, like `request_animate`).
    fn waapi_control(&mut self, _key: DomKey, _anim_id: u64, _op: WaapiOp) {}

    /// Apply a play-state control to a CSS animation by name
    /// (queued for the tab thread).
    fn css_animation_control(&mut self, _key: DomKey, _name: &str, _op: WaapiOp) {}

    /// Drop all animation state for this document (navigation
    /// boundary): pending requests, known animations, CSS names.
    /// The tab thread also clears its engine.
    fn clear_animations(&mut self) {}

    // --- Stage 15 (M7 Phase 3, Rec 8/9): 2D canvas ---

    /// One canvas operation, as plain data across the host
    /// boundary (the binding never touches the bitmap — the host
    /// owns the `Canvas2d` in `pluto-paint`, the binding only
    /// forwards calls and formats results). The `key` argument
    /// of [`DomHost::canvas_call`] is the `<canvas>` element;
    /// `DrawImage*` names the source element separately.
    /// Coordinates are user-space (the CTM applies inside the
    /// host's canvas); `GetImageData` / `PutImageData` pixel
    /// coordinates are device pixels (bitmap space).
    fn canvas_call(&mut self, _key: DomKey, _call: CanvasCall) -> CanvasOutcome {
        CanvasOutcome::Unsupported
    }

    /// Every `<canvas>` element with a live bitmap, in document
    /// order (the tab thread's display-list pass names these, so
    /// a static canvas keeps painting its Blob). Default: none.
    fn canvas_live_keys(&self) -> Vec<DomKey> {
        Vec::new()
    }

    /// Drain every dirty canvas bitmap since the last call, as
    /// `(element, width, height, rgba)` — the tab thread
    /// announces each as a `ResourceReady` before the submit
    /// that names it. A canvas whose bitmap did not change is
    /// not returned (no 60 fps re-send — Rec 8). Default: none.
    fn canvas_take_dirty(&mut self) -> Vec<(DomKey, u32, u32, Vec<u8>)> {
        Vec::new()
    }

    // --- Record 170: WebGL ---

    /// One WebGL operation on the `<canvas>` element `key`, as
    /// plain data across the host boundary (the host owns the
    /// `WebGlContext` in `pluto-paint`; the JS shim in
    /// `bindings/webgl.js` owns the page-visible API shape and
    /// forwards through here). The special op `"createContext"`
    /// carries the requested context attributes as
    /// `[alpha, depth, stencil, antialias, premultipliedAlpha,
    /// preserveDrawingBuffer, powerPreference,
    /// failIfMajorPerformanceCaveat, version]` (version 1 or
    /// 2, round R15) and answers `Bool(true)` created,
    /// `Str("mode")` when another context mode owns the
    /// canvas (silent `null`), or `Bool(false)` on creation
    /// failure (`null` + `webglcontextcreationerror`; no GPU,
    /// or version 2 — there is no WebGL2 host).
    /// `"texImage2DSource"`
    /// / `"texSubImage2DSource"` carry a source element key in
    /// place of pixels; the host resolves its bitmap.
    /// Default: `Null` (no WebGL support).
    fn webgl_call(&mut self, _key: DomKey, _op: &str, _args: &[WebGlArg]) -> WebGlRet {
        WebGlRet::Null
    }
}

/// One WebGL argument (see [`DomHost::webgl_call`]). Mirrors
/// `pluto_paint::webgl::GlArg`; pluto-js never imports paint, so
/// the host translates.
#[derive(Debug, Clone, PartialEq)]
pub enum WebGlArg {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    Nums(Vec<f64>),
    Ints(Vec<i64>),
}

/// One WebGL return value. Mirrors `pluto_paint::webgl::GlRet`.
#[derive(Debug, Clone, PartialEq)]
pub enum WebGlRet {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    Nums(Vec<f64>),
    Ints(Vec<i64>),
    Strs(Vec<String>),
    Obj(Vec<(String, WebGlRet)>),
}

/// A canvas paint as plain data (Stage 15, M7 Phase 3, Rec 8):
/// a solid colour (straight-alpha RGBA bytes), a gradient id
/// allocated by [`CanvasCall::CreateGradient`], or a pattern id
/// allocated by [`CanvasCall::CreatePattern`] (Stage 5a2).
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasPaintSpec {
    Color([u8; 4]),
    Gradient(u64),
    Pattern(u64),
}

/// A canvas gradient's geometry, as plain data: linear (two
/// points), radial (two circles), or conic (`createConicGradient`:
/// start angle in radians + centre, Stage 5a2). Stops ride the
/// spec (added out of order, they sort at paint time).
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasGradientKindSpec {
    Linear(f64, f64, f64, f64),
    Radial(f64, f64, f64, f64, f64, f64),
    Conic(f64, f64, f64),
}

/// One `createLinearGradient` / `createRadialGradient` value:
/// geometry + stops (`offset` in 0..=1, colour RGBA bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasGradientSpec {
    pub kind: CanvasGradientKindSpec,
    pub stops: Vec<(f32, [u8; 4])>,
}

/// `getImageData` pixels: `width` × `height` RGBA bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasImageData {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// One canvas operation (see [`DomHost::canvas_call`]).
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasCall {
    /// Ensure the backing store exists (sized from the
    /// `width` / `height` attributes, 300×150 default).
    /// → [`CanvasOutcome::Size`].
    Ensure,
    /// Like `Ensure`, but for `getContext('2d')`: answers
    /// `Unsupported` when the canvas already has a WebGL context
    /// (record 170 — one context mode per canvas).
    /// → [`CanvasOutcome::Size`] / [`CanvasOutcome::Unsupported`].
    Ensure2d,
    /// Resize + reset (spec: setting `width` / `height` clears
    /// the bitmap and the whole context state). → `Bool`
    /// (false = refused: zero or over the raster cap).
    Resize(u32, u32),
    /// Set / read the fill paint. → `None` / `Paint`.
    SetFill(CanvasPaintSpec),
    FillStyle,
    /// Set the fill paint from a CSS colour string (`"red"`,
    /// `"#ff0000"`, `"rgb(…)"` — parsed by the host, which owns
    /// the colour parser). An unparseable string leaves the
    /// paint unchanged. → `Paint` (the effective paint).
    SetFillText(String),
    /// Set / read the stroke paint. → `None` / `Paint`.
    SetStroke(CanvasPaintSpec),
    StrokeStyle,
    /// Set the stroke paint from a CSS colour string.
    /// → `Paint` (the effective paint).
    SetStrokeText(String),
    /// `lineWidth` (ignored when ≤ 0 or non-finite). → `None` /
    /// `Number`.
    SetLineWidth(f64),
    LineWidth,
    /// `lineCap` (`"butt"` / `"round"` / `"square"`). → `None` /
    /// `Text`.
    SetLineCap(String),
    LineCap,
    /// `lineJoin` (`"miter"` / `"round"` / `"bevel"`). → `None` /
    /// `Text`.
    SetLineJoin(String),
    LineJoin,
    /// `font` (the size is parsed; the family is not honoured —
    /// system font). → `None` / `Text`.
    SetFont(String),
    Font,
    /// `textAlign`. → `None` / `Text`.
    SetTextAlign(String),
    TextAlign,
    /// `textBaseline`. → `None` / `Text`.
    SetTextBaseline(String),
    TextBaseline,
    /// Stage 5a2 drawing state (the raster implements all of
    /// it; these calls carry the JS state to it). Setters the
    /// raster can reject answer `Bool` (accepted); the rest
    /// answer `None`. Getters answer `Number` / `Text` /
    /// `Bool` / `Numbers` as noted.
    /// `globalAlpha` (outside 0..=1 / non-finite ignored).
    SetGlobalAlpha(f64),
    GlobalAlpha,
    /// `globalCompositeOperation` (unknown values ignored).
    /// → `Bool` / `Text`.
    SetGlobalCompositeOperation(String),
    GlobalCompositeOperation,
    /// `shadowColor` as a CSS colour string (unparseable
    /// ignored). → `Bool` / `Text` (serialised colour).
    SetShadowColorText(String),
    ShadowColor,
    /// `shadowBlur` (negative / non-finite ignored).
    SetShadowBlur(f64),
    ShadowBlur,
    SetShadowOffsetX(f64),
    ShadowOffsetX,
    SetShadowOffsetY(f64),
    ShadowOffsetY,
    /// `setLineDash(segments)` / `getLineDash()`. An odd-length
    /// list is duplicated by the raster. → `Bool` / `Numbers`.
    SetLineDash(Vec<f64>),
    LineDash,
    SetLineDashOffset(f64),
    LineDashOffset,
    /// `miterLimit` (≤ 0 / non-finite ignored).
    SetMiterLimit(f64),
    MiterLimit,
    /// `filter` (invalid values, incl. `url(…)` /
    /// `drop-shadow(…)`, ignored — previous filter stays).
    /// → `Bool` / `Text`.
    SetFilter(String),
    Filter,
    /// `imageSmoothingEnabled`. → `None` / `Bool`.
    SetImageSmoothingEnabled(bool),
    ImageSmoothingEnabled,
    /// `imageSmoothingQuality` (`"low"` / `"medium"` /
    /// `"high"`; anything else ignored). → `Bool` / `Text`.
    SetImageSmoothingQuality(String),
    ImageSmoothingQuality,
    FillRect(f64, f64, f64, f64),
    ClearRect(f64, f64, f64, f64),
    StrokeRect(f64, f64, f64, f64),
    BeginPath,
    MoveTo(f64, f64),
    LineTo(f64, f64),
    ClosePath,
    RectPath(f64, f64, f64, f64),
    Arc(f64, f64, f64, f64, f64, bool),
    QuadraticCurveTo(f64, f64, f64, f64),
    BezierCurveTo(f64, f64, f64, f64, f64, f64),
    /// Fill the current path (`true` = evenodd rule). → `None`.
    Fill(bool),
    Stroke,
    Clip,
    Save,
    Restore,
    Translate(f64, f64),
    Scale(f64, f64),
    /// `rotate` in radians. → `None`.
    Rotate(f64),
    /// `setTransform(a, b, c, d, e, f)`. → `None`.
    SetTransform([f64; 6]),
    ResetTransform,
    /// The current transform as `[a, b, c, d, e, f]`.
    /// → `Transform`.
    GetTransform,
    /// Allocate a gradient (empty stops; `AddColorStop` fills
    /// them). → `GradientId`.
    CreateGradient(CanvasGradientSpec),
    /// Add a stop to a gradient id (the colour is a CSS string,
    /// parsed by the host). → `Bool` (parsed; an invalid colour
    /// throws `SyntaxError` in the binding, per spec).
    AddColorStop(u64, f32, String),
    /// `createPattern(source, repetition)`: snapshot the source
    /// element's pixels (a `<canvas>` bitmap or a decoded
    /// `<img>`) into a host pattern. → `PatternId`, or
    /// `Bool(false)` when the source has no pixels / a zero
    /// size or the repetition is invalid (the binding then
    /// returns `null` / throws, per spec). A non-origin-clean
    /// source taints a canvas the pattern is set on.
    CreatePattern {
        src: DomKey,
        repetition: String,
    },
    /// `CanvasPattern.setTransform(a, b, c, d, e, f)` on a
    /// pattern id. → `None`.
    SetPatternTransform(u64, [f64; 6]),
    FillText(String, f64, f64, Option<f64>),
    StrokeText(String, f64, f64, Option<f64>),
    /// The advance width of `text` at the current font.
    /// → `Number`.
    MeasureText(String),
    /// `drawImage` from another canvas: `(src, sx, sy, sw, sh,
    /// dx, dy, dw, dh)` in user space. Taint propagates from a
    /// tainted source. → `Bool` (drawn).
    DrawImageCanvas {
        src: DomKey,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    },
    /// `drawImage` from an `<img>` / `Image()` element (the
    /// host looks the decoded pixels up in its image-pixel
    /// store). A cross-origin source without CORS approval
    /// taints the canvas (Rec 9). → `Bool` (drawn).
    DrawImageElement {
        src: DomKey,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    },
    /// `getImageData(x, y, w, h)`. → `ImageData`, or `Tainted`
    /// when the canvas is tainted (Rec 9 — the binding raises
    /// `SecurityError`).
    GetImageData(f64, f64, f64, f64),
    /// `putImageData(data, dx, dy)`: writes pixels ignoring the
    /// CTM; allowed on a tainted canvas (it exposes nothing).
    PutImageData {
        width: u32,
        height: u32,
        data: Vec<u8>,
        dx: f64,
        dy: f64,
    },
    /// `toDataURL()`. → `Text`, or `Tainted`.
    ToDataUrl,
    /// The Rec 9 origin-clean flag. → `Bool`.
    OriginClean,
    /// Peek at the bitmap without clearing the dirty flag.
    /// → `Bitmap`.
    Bitmap,
    /// Record decoded pixels for an `<img>` element (called by
    /// the tab thread when an image loads, so `drawImage` can
    /// read them; the host copies the bytes — see the
    /// production host). `origin_clean` is whether the image's
    /// origin is clean for this document (same-origin / `data:`).
    SetImagePixels {
        key: DomKey,
        width: u32,
        height: u32,
        data: Vec<u8>,
        origin_clean: bool,
    },
}

/// The result of a [`CanvasCall`]. `Unsupported` is the default
/// host's answer to every call (a host with no canvas support:
/// `getContext('2d')` then returns `null`).
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasOutcome {
    Unsupported,
    None,
    Bool(bool),
    Size(u32, u32),
    Number(f64),
    Text(String),
    Paint(CanvasPaintSpec),
    GradientId(u64),
    PatternId(u64),
    Numbers(Vec<f64>),
    ImageData(CanvasImageData),
    Bitmap(Option<(u32, u32, Vec<u8>)>),
    Transform([f64; 6]),
    /// The canvas is tainted: pixel readback is refused (Rec 9).
    Tainted,
}

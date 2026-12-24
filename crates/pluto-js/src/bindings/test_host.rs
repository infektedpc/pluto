//! Test host for the bindings: a [`DomHost`] over a real
//! `pluto-html` [`Dom`], so binding tests exercise the whole
//! crossing (JS → host → slotmap DOM → JS) without the renderer.
//!
//! The selector matcher here is TEST-ONLY code: it parses a selector
//! string into compounds/combinators and walks the `Dom`. The
//! production host implements `query_selector` /
//! `query_selector_all` with the Stage-6 matcher
//! (`pluto-layout::selector_matches` over the parsed
//! `pluto-css::Selector`); the binding itself never matches
//! selectors, in either case.
//!
//! `set_inner_html` / `document_write` parse fragments with
//! `pluto-html::parse_fragment` and deep-clone the fragment's nodes
//! into this `Dom` (a fragment lives in its own arena, so its nodes
//! cannot be adopted directly). Fragment `<script>` elements are
//! cloned but inert — nothing here ever executes them.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};

use pluto_html::observers::{MutationObserverOptions, ObserverMutationRecord};
use pluto_html::{Dom, NodeId, NodeKind, SeedKey, parse, parse_fragment};

use crate::host::{
    AnimateSpec, AnimationInfo, BoxMetrics, CanvasCall, CanvasGradientKindSpec, CanvasImageData,
    CanvasOutcome, CanvasPaintSpec, DomHost, DomHostError, DomKey, Geometry, QueryCache,
    FrameWindowInfo, ShadowInit, WaapiOp, WebGlArg, WebGlRet, WindowOpenRequest,
};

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

/// Host-visible side effects the test host records (navigation +
/// image requests), shared with the test through an `Arc` so the
/// test can read them after the host has moved into the tab.
#[derive(Debug, Default)]
pub struct TestHostLog {
    /// Navigation requests from `location.assign` / `replace` /
    /// `reload`, as `(url, replace)` in order.
    pub navigation_requests: Vec<(String, bool)>,
    /// History API requests (Stage 16 Phase 3, Rec 8): `pushState`
    /// / `replaceState` as `(url, state_json)` in order.
    pub history_pushes: Vec<(String, Option<String>)>,
    /// History API requests (Stage 16 Phase 3, Rec 8):
    /// `replaceState` as `(url, state_json)` in order.
    pub history_replaces: Vec<(String, Option<String>)>,
    /// History API requests (Stage 16 Phase 3, Rec 8):
    /// `back()` / `forward()` / `go()` as `delta` in order.
    pub history_traversals: Vec<i32>,
    /// Image requests from `Image()` / `<img>.src`, as
    /// `(url, base_url)` in order.
    pub image_requests: Vec<(String, String)>,
    /// WAAPI animation starts from `Element.animate`, as
    /// `(element, host anim id, spec)` in order (M6 Phase 3,
    /// Rec 11).
    pub animate_requests: Vec<(DomKey, u64, AnimateSpec)>,
    /// WAAPI play-state controls, as `(element, anim id, op)` in
    /// order.
    pub waapi_controls: Vec<(DomKey, u64, WaapiOp)>,
    /// CSS-animation play-state controls, as `(element, name, op)`.
    pub css_controls: Vec<(DomKey, String, WaapiOp)>,
    /// `window.open` requests (record 107), in order.
    /// `take_pending_window_opens` drains this same vec, so a
    /// test asserts from it OR drains it, not both.
    pub window_opens: Vec<WindowOpenRequest>,
    /// `window.close()` / `WindowProxy.close()` requests
    /// (record 107), as the target tab id (`None` = this tab),
    /// in order.
    pub window_closes: Vec<Option<u64>>,
    /// Cross-tab `postMessage` requests (record 107), as
    /// `(target_tab_id, data_json, target_origin,
    /// source_origin)` in order.
    pub cross_tab_messages: Vec<(u64, String, String, String)>,
    /// `window.name` assignments (record 107), in order.
    pub window_names: Vec<String>,
}

// ------------------------------------------------------------------ host

/// A `DomHost` backed by one `pluto-html::Dom`.
pub struct TestHost {
    /// The document. Tests may read it directly to assert DOM state.
    pub dom: Dom,
    /// Round 2 (record 87): memoised `querySelector(All)` results,
    /// validated against `dom.revision()` — the same `QueryCache`
    /// the production host holds behind a `Mutex`; here a `RefCell`
    /// (the test host is single-threaded, and `query_selector_all`
    /// takes `&self`).
    query_cache: RefCell<QueryCache>,
    /// `document.write` calls, in order (the text as written).
    pub writes: Vec<String>,
    /// Errors reported through [`DomHost::report_error`].
    pub errors: Vec<String>,
    /// Forced-flush counter (incremented by [`DomHost::geometry`]).
    pub flushes: u64,
    /// Per-geometry-call width growth (test-only): `geometry()`
    /// returns width `100 + growth * (calls - 1)`, so a
    /// `ResizeObserver` step can be made to never settle (the
    /// resize-loop-error test sets this). Default 0: geometry is
    /// a fixed 100×50.
    pub geometry_growth: Cell<f64>,
    /// The document's URL (Stage 12 Rec 7: `window.location` base).
    pub document_url: String,
    /// The effective base URL (record 106, test-only): when set,
    /// [`DomHost::effective_base_url`] returns it instead of the
    /// document URL, so binding tests can exercise the `<base>`
    /// path; `None` (the default) falls back to `document_url`.
    pub effective_base_url: Option<String>,
    /// Shared side-effect log (navigation + image requests).
    pub log: Arc<Mutex<TestHostLog>>,
    /// Custom validity messages set by `setCustomValidity`.
    pub custom_validity: std::collections::HashMap<DomKey, String>,
    /// Form submissions queued by `form.submit()` /
    /// `requestSubmit()` for the (test) renderer to drain.
    pub pending_form_submits: Vec<(DomKey, Option<DomKey>)>,
    /// The focused element (`document.activeElement`).
    pub focused: Option<DomKey>,
    /// Computed-style cache for `getComputedStyle` tests: tests
    /// set pairs here directly (M6 Phase 3, Rec 11).
    pub computed_styles: std::collections::HashMap<DomKey, Vec<(String, String)>>,
    /// Next WAAPI animation id for `request_animate`.
    pub next_waapi_id: u64,
    /// WAAPI animations started via `request_animate`, by
    /// (element, id) — `get_animations` reports these.
    pub waapi: std::collections::HashMap<(DomKey, u64), AnimateSpec>,
    /// Finished WAAPI animations, by (element, id).
    pub waapi_finished: std::collections::HashSet<(DomKey, u64)>,
    /// CSS animations "running" per element, by name — tests set
    /// these directly to exercise `getAnimations`.
    pub css_animations: std::collections::HashMap<DomKey, Vec<String>>,
    /// Play-state controls received, in order — tests assert the
    /// binding forwarded pause/cancel/finish here.
    pub waapi_controls: Vec<(DomKey, u64, WaapiOp)>,
    /// CSS play-state controls received, in order.
    pub css_controls: Vec<(DomKey, String, WaapiOp)>,
    /// 2D canvas backing stores by element (Stage 15, M7 Phase
    /// 3, Rec 8/9): the real `pluto-paint` rasteriser, so binding
    /// tests exercise the production drawing code.
    pub canvases: std::collections::HashMap<DomKey, pluto_paint::canvas::Canvas2d>,
    /// WebGL contexts by element (record 170): the real
    /// `pluto-paint` wgpu context, mutually exclusive with the
    /// 2D backing store above.
    pub webgl: std::collections::HashMap<DomKey, pluto_paint::webgl::WebGlContext>,
    /// Canvas gradients by host id (allocated by
    /// `CreateGradient`).
    pub canvas_gradients: std::collections::HashMap<u64, pluto_paint::canvas::CanvasGradient>,
    /// Next canvas gradient id.
    pub next_canvas_gradient_id: u64,
    /// Canvas patterns by host id (allocated by
    /// `CreatePattern`, Stage 5a2): the pattern + whether its
    /// source was origin-clean (a dirty source taints a canvas
    /// the pattern is set on).
    pub canvas_patterns: std::collections::HashMap<u64, (pluto_paint::canvas::CanvasPattern, bool)>,
    /// Next canvas pattern id.
    pub next_canvas_pattern_id: u64,
    /// Decoded pixels for `<img>` elements, by element
    /// (`(width, height, rgba, origin_clean)` — set via
    /// `SetImagePixels`, as the production host is fed by the
    /// tab thread when an image loads).
    pub canvas_image_pixels: std::collections::HashMap<DomKey, (u32, u32, Vec<u8>, bool)>,
    /// Scroll offsets recorded by `set_scroll_offset` (record 102):
    /// the binding's read-your-writes — a getter after a setter in
    /// the same script reads the new value back.
    pub scroll_offsets: std::collections::HashMap<DomKey, (f64, f64)>,
    /// Viewport scroll recorded by `request_viewport_scroll`
    /// (record 102), as `(x, y)`.
    pub viewport_scroll: (f64, f64),
    /// Scroll-content size override (record 102, test-only): when
    /// set, `box_metrics` reports these as `scroll_width` /
    /// `scroll_height` for every key, so the setter clamp has a
    /// real range to work against (the default geometry has no
    /// overflow — scroll size equals client size).
    pub metrics_scroll_size: Cell<Option<(f64, f64)>>,
    /// Next worker-local open id for `request_window_open`
    /// (record 107).
    pub next_open_id: u64,
    /// Resolved open ids → real tab ids (record 107): the
    /// test simulates the shell's `WindowOpened` answer by
    /// writing here through `resolve_window_open`.
    pub open_resolutions: std::collections::HashMap<u64, u64>,
    /// `close()` calls on not-yet-resolved opens (record 107):
    /// flushed into `window_closes` on `resolve_window_open`.
    pub open_close_pending: std::collections::HashSet<u64>,
    /// `postMessage()` calls on not-yet-resolved opens (record
    /// 107): flushed into `cross_tab_messages` on
    /// `resolve_window_open`.
    pub open_message_pending: Vec<(u64, String, String, String)>,
    /// Tab ids known-closed (record 107): the test writes here
    /// through `mark_tab_closed` to simulate the shell's
    /// `TabClosed` broadcast.
    pub closed_tabs: std::collections::HashSet<u64>,
    /// This tab's opener tab id (record 107): the test sets it
    /// directly to exercise `window.opener`.
    pub opener_tab_id: Option<u64>,
    /// Whether the opener is severed (record 107): the test
    /// sets it directly to exercise `noopener`.
    pub opener_noopener: bool,
    /// This tab's shell-assigned id (record 107): the test sets
    /// it directly to exercise the `_self` `window.open`
    /// proxy. `None` (the default) exercises the `Own` proxy.
    pub tab_id: Option<u64>,
    /// This browsing context's name (`window.name`, record 107).
    pub window_name: String,
    /// Pending name change for `take_pending_window_name`
    /// (record 107).
    pub pending_window_name: Option<String>,
    /// Live frame state by iframe element (Stage 4):
    /// tests insert here to exercise contentWindow realm.
    pub frame_windows: std::collections::HashMap<DomKey, FrameWindowInfo>,
}

impl TestHost {
    /// A host over a parsed document.
    pub fn from_html(html: &str) -> Self {
        Self::from_html_with_log(html, Arc::new(Mutex::new(TestHostLog::default())))
    }

    /// A host over a parsed document, recording side effects into
    /// `log` (shared with the test).
    pub fn from_html_with_log(html: &str, log: Arc<Mutex<TestHostLog>>) -> Self {
        Self {
            dom: parse(html),
            query_cache: RefCell::new(QueryCache::default()),
            writes: Vec::new(),
            errors: Vec::new(),
            flushes: 0,
            geometry_growth: Cell::new(0.0),
            document_url: "https://example.com/".to_string(),
            effective_base_url: None,
            log,
            custom_validity: std::collections::HashMap::new(),
            pending_form_submits: Vec::new(),
            focused: None,
            computed_styles: std::collections::HashMap::new(),
            next_waapi_id: 1,
            waapi: std::collections::HashMap::new(),
            waapi_finished: std::collections::HashSet::new(),
            css_animations: std::collections::HashMap::new(),
            waapi_controls: Vec::new(),
            css_controls: Vec::new(),
            canvases: std::collections::HashMap::new(),
            webgl: std::collections::HashMap::new(),
            canvas_gradients: std::collections::HashMap::new(),
            next_canvas_gradient_id: 1,
            canvas_patterns: std::collections::HashMap::new(),
            next_canvas_pattern_id: 1,
            canvas_image_pixels: std::collections::HashMap::new(),
            scroll_offsets: std::collections::HashMap::new(),
            viewport_scroll: (0.0, 0.0),
            metrics_scroll_size: Cell::new(None),
            next_open_id: 1,
            open_resolutions: std::collections::HashMap::new(),
            open_close_pending: std::collections::HashSet::new(),
            open_message_pending: Vec::new(),
            closed_tabs: std::collections::HashSet::new(),
            opener_tab_id: None,
            opener_noopener: false,
            tab_id: None,
            window_name: String::new(),
            pending_window_name: None,
            frame_windows: std::collections::HashMap::new(),
        }
    }

    /// First descendant element of `id` (inclusive) with this tag.
    pub fn find_tag(&self, id: DomKey, tag: &str) -> Option<DomKey> {
        if self.dom.tag(id) == Some(tag) {
            return Some(id);
        }
        for &child in self.dom.children(id) {
            if let Some(found) = self.find_tag(child, tag) {
                return Some(found);
            }
        }
        None
    }

    /// True when `ancestor` is an ancestor of `node` (or `node`
    /// itself).
    fn is_ancestor_or_self(&self, ancestor: DomKey, node: DomKey) -> bool {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = self.dom.get(id).and_then(|n| n.parent);
        }
        false
    }

    /// Concatenated text of a subtree.
    fn subtree_text(&self, id: DomKey, out: &mut String) {
        if let Some(t) = self.dom.text(id) {
            out.push_str(t);
        }
        for &child in self.dom.children(id) {
            self.subtree_text(child, out);
        }
    }

    /// Serialise one node (and its subtree) as HTML.
    fn serialise_node(&self, id: DomKey, out: &mut String) {
        let Some(node) = self.dom.get(id) else {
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
                    .and_then(|p| self.dom.tag(p))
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
                        // concatenated verbatim.
                        self.subtree_text(id, out);
                    } else {
                        for &child in self.dom.children(id) {
                            self.serialise_node(child, out);
                        }
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
            }
            NodeKind::Document => {
                for &child in self.dom.children(id) {
                    self.serialise_node(child, out);
                }
            }
            // WHATWG fix round 3: a template's `content` fragment
            // serialises as its children, like a document.
            NodeKind::DocumentFragment => {
                for &child in self.dom.children(id) {
                    self.serialise_node(child, out);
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

    /// Deep-clone a node from a fragment `Dom` into this `Dom`,
    /// returning the new key. `<script>` elements are cloned like any
    /// other element — they are inert (never executed).
    fn clone_from(&mut self, frag: &Dom, id: NodeId) -> Option<DomKey> {
        let node = frag.get(id)?;
        let new_key = match &node.kind {
            // Stage 15 (M7 Phase 1, Rec 1): a clone keeps its
            // namespace — a cloned `<svg><path>` stays SVG.
            NodeKind::Element { tag } => {
                self.dom
                    .create_element_with_attrs_ns(tag, node.attrs.clone(), &node.ns)
            }
            NodeKind::Text(data) => self.dom.create_text(data),
            NodeKind::Comment(data) => self.dom.create_comment(data),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => self.dom.create_doctype(name, public_id, system_id),
            NodeKind::ProcessingInstruction { target, data } => self.dom.create_pi(target, data),
            NodeKind::Document => self.dom.create_document(),
            // WHATWG fix round 3: a template's `content` fragment
            // clones as a fragment, not a document.
            NodeKind::DocumentFragment => self.dom.create_document_fragment(),
        };
        let kids: Vec<NodeId> = frag.children(id).to_vec();
        for kid in kids {
            if let Some(cloned) = self.clone_from(frag, kid) {
                self.dom.append_child(new_key, cloned);
            }
        }
        // WHATWG fix round 3: a template cloned from a fragment
        // keeps its contents.
        if let Some(contents) = frag.template_content(id)
            && let Some(cloned) = self.clone_from(frag, contents)
        {
            self.dom.set_template_content(new_key, cloned);
        }
        // Declarative shadow roots move with their host.
        if let Some(root) = frag.shadow_root(id)
            && let Some(options) = frag.shadow_options(root)
            && let Ok(new_root) = self.dom.attach_shadow_with_options(new_key, options)
        {
            for kid in frag.children(root).to_vec() {
                if let Some(cloned) = self.clone_from(frag, kid) {
                    self.dom.append_child(new_root, cloned);
                }
            }
        }
        Some(new_key)
    }

    /// Clone a node of *this* `Dom` (Stage 12 Rec 7 `cloneNode`):
    /// same kind / tag / attributes / text; children copied only
    /// when `deep`. The clone is detached (no parent).
    fn clone_within(&mut self, id: NodeId, deep: bool) -> Option<DomKey> {
        // Clone the kind + attributes first: creating the new node
        // mutates the arena, so no borrow of the old node may live
        // across the match.
        let (kind, attrs, ns) = {
            let n = self.dom.get(id)?;
            (n.kind.clone(), n.attrs.clone(), n.ns.clone())
        };
        let new_key = match &kind {
            // Stage 15 (M7 Phase 1, Rec 1): a clone keeps its
            // namespace — a cloned `<svg><path>` stays SVG.
            NodeKind::Element { tag } => self.dom.create_element_with_attrs_ns(tag, attrs, &ns),
            NodeKind::Text(data) => self.dom.create_text(data),
            NodeKind::Comment(data) => self.dom.create_comment(data),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => self.dom.create_doctype(name, public_id, system_id),
            NodeKind::ProcessingInstruction { target, data } => self.dom.create_pi(target, data),
            NodeKind::Document => self.dom.create_document(),
            NodeKind::DocumentFragment => self.dom.create_document_fragment(),
        };
        if deep {
            let kids: Vec<NodeId> = self.dom.children(id).to_vec();
            for kid in kids {
                if let Some(cloned) = self.clone_within(kid, true) {
                    self.dom.append_child(new_key, cloned);
                }
            }
        }
        // WHATWG fix round 3: a cloned template always gets a
        // content fragment — the cloned contents on a deep clone,
        // an empty fragment on a shallow one.
        if self
            .dom
            .tag(new_key)
            .is_some_and(|t| t.eq_ignore_ascii_case("template"))
        {
            let contents = if deep {
                self.dom
                    .template_content(id)
                    .and_then(|c| self.clone_within(c, true))
            } else {
                None
            };
            let contents = contents.unwrap_or_else(|| self.dom.create_document_fragment());
            self.dom.set_template_content(new_key, contents);
        }
        // Clonable shadow roots clone with the host.
        if let Some(root) = self.dom.shadow_root(id)
            && let Some(options) = self.dom.shadow_options(root)
            && options.clonable
            && let Ok(new_root) = self.dom.attach_shadow_with_options(new_key, options)
        {
            for kid in self.dom.children(root).to_vec() {
                if let Some(cloned) = self.clone_within(kid, true) {
                    self.dom.append_child(new_root, cloned);
                }
            }
        }
        Some(new_key)
    }

    /// Replace (`replace = true`, `innerHTML`) or append
    /// (`replace = false`, `document.write`) `key`'s children with
    /// the fragment parsed from `html` in `key`'s context.
    fn set_fragment(&mut self, key: DomKey, html: &str, replace: bool) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        let context_tag = self.dom.tag(key).unwrap_or("div").to_string();
        if replace {
            // Observer record: replace-all, one record (engine
            // parity — see js_host set_fragment_ctx).
            let cloned = self.clone_fragment_kids(&context_tag, html);
            self.dom.replace_all_children(key, &cloned);
        } else {
            self.insert_fragment(key, None, &context_tag, html);
        }
        true
    }

    /// Insert the fragment parsed from `html` (in the context of
    /// `context_tag`) under `parent`, before `before` — or appended
    /// when `before` is `None`. The shared parse+clone seam for
    /// `set_fragment` and `insert_adjacent_html`.
    fn insert_fragment(
        &mut self,
        parent: DomKey,
        before: Option<DomKey>,
        context_tag: &str,
        html: &str,
    ) {
        let cloned = self.clone_fragment_kids(context_tag, html);
        self.dom.insert_nodes(parent, before, &cloned);
    }

    /// Parse `html` in `context_tag` context and clone its
    /// top-level nodes into the live Dom (detached), in order.
    fn clone_fragment_kids(&mut self, context_tag: &str, html: &str) -> Vec<NodeId> {
        let (frag, ctx) = parse_fragment(html, context_tag, None);
        let kids: Vec<NodeId> = frag.children(ctx).to_vec();
        kids.iter()
            .filter_map(|&kid| self.clone_from(&frag, kid))
            .collect()
    }

    fn insert_adjacent_html_impl(&mut self, key: DomKey, position: &str, html: &str) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        // Resolve (parent, before, context): `beforebegin` /
        // `afterend` work on the parent with `key` (or its next
        // sibling) as the anchor; `afterbegin` / `beforeend` work
        // on `key` itself. A `beforebegin` / `afterend` on an
        // element with no parent is a spec no-op (returns true).
        let (parent, before, context) = match position {
            "beforebegin" => match self.dom.get(key).and_then(|n| n.parent) {
                Some(p) => (p, Some(key), p),
                None => return true,
            },
            "afterbegin" => {
                let first = self.dom.children(key).first().copied();
                (key, first, key)
            }
            "beforeend" => (key, None, key),
            "afterend" => match self.dom.get(key).and_then(|n| n.parent) {
                Some(p) => {
                    let sibs = self.dom.children(p);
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
        let context_tag = self.dom.tag(context).unwrap_or("div").to_string();
        self.insert_fragment(parent, before, &context_tag, html);
        true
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
/// escaped. Mirrors `pluto-browser`'s `is_raw_text` — the two
/// serializers must stay in sync. Note `title` and `textarea`
/// are RCDATA, not raw text.
fn is_raw_text(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "plaintext"
    )
}

impl TestHost {
    /// Test-only escape hatch for the Round 2 benchmark: run
    /// `query_selector_all` with seeding forced off, i.e. the
    /// pre-Round-2 algorithm (parse + full walk + match), for
    /// before/after numbers in the same binary.
    #[cfg(test)]
    pub(crate) fn query_selector_all_unseeded(&self, scope: DomKey, selector: &str) -> Vec<DomKey> {
        self.query_selector_all_impl(scope, selector, false)
    }

    fn query_selector_all_impl(&self, scope: DomKey, selector: &str, seed: bool) -> Vec<DomKey> {
        if self.dom.get(scope).is_none() {
            return Vec::new();
        }
        // Round 2 (record 87): repeat queries at the same tree
        // revision are a cache hit — no walk, no matching.
        let revision = self.dom.revision();
        if let Some(cached) = self.query_cache.borrow().get(scope, selector, revision) {
            return cached;
        }
        let selectors = parse_selector_list(selector);
        let mut out = Vec::new();
        if selectors.is_empty() {
            return out;
        }
        // Seed from the indexes when every selector in the list
        // has a seedable key (rightmost compound's id / class /
        // tag) and the union stays under the cap; otherwise walk
        // the scope subtree as before. Seeding only narrows the
        // candidate set — the matcher below still decides.
        let keys: Option<Vec<SeedKey>> = selectors.iter().map(test_seed_key).collect();
        let seeded = if seed {
            keys.as_ref()
                .and_then(|keys| self.dom.seed_candidates(scope, keys))
        } else {
            None
        };
        let candidates: Vec<DomKey> = match seeded {
            Some(cands) => cands,
            None => {
                let mut stack = vec![scope];
                let mut order: Vec<DomKey> = Vec::new();
                while let Some(node) = stack.pop() {
                    order.push(node);
                    stack.extend(self.dom.children(node).iter().rev());
                }
                order
            }
        };
        for node in candidates {
            if !matches!(
                self.dom.get(node).map(|n| &n.kind),
                Some(NodeKind::Element { .. })
            ) {
                continue;
            }
            if selectors.iter().any(|s| self.matches(s, node)) {
                out.push(node);
            }
        }
        self.query_cache
            .borrow_mut()
            .put(scope, selector, revision, out.clone());
        out
    }

    /// A canvas's size from its `width` / `height` attributes
    /// (300×150 default).
    fn canvas_attr_size(&self, key: DomKey) -> (u32, u32) {
        let n = |name: &str, default: u32| {
            self.dom
                .attr(key, name)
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
        if self.dom.tag(src) == Some("canvas") {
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
}

impl DomHost for TestHost {
    fn frame_window_info(&self, key: DomKey) -> Option<FrameWindowInfo> {
        self.frame_windows.get(&key).cloned()
    }
    fn set_frame_window_info(&mut self, key: DomKey, info: Option<FrameWindowInfo>) {
        match info { Some(i) => { self.frame_windows.insert(key, i); } None => { self.frame_windows.remove(&key); } }
    }
    fn validate(&self, key: DomKey) -> bool {
        self.dom.get(key).is_some()
    }

    // ---- Stage 13 (M5 forms): delegate to the real `Dom` ----
    fn is_form_control(&self, key: DomKey) -> bool {
        self.dom.is_form_control(key)
    }

    fn input_type(&self, key: DomKey) -> Option<String> {
        self.dom.get(key).map(|_| self.dom.input_type(key))
    }

    fn is_disabled(&self, key: DomKey) -> bool {
        self.dom.is_control_disabled(key)
    }

    fn form_value(&self, key: DomKey) -> Option<String> {
        self.dom.form_value(key)
    }

    fn form_default_value(&self, key: DomKey) -> Option<String> {
        self.dom.form_default_value(key)
    }

    fn form_value_dirty(&self, key: DomKey) -> bool {
        self.dom.form_value_dirty(key)
    }

    fn set_form_value(&mut self, key: DomKey, value: &str) -> bool {
        self.dom.set_form_value(key, value)
    }

    fn form_checked(&self, key: DomKey) -> Option<bool> {
        self.dom.form_checked(key)
    }

    fn set_form_checked(&mut self, key: DomKey, checked: bool) -> bool {
        self.dom.set_form_checked(key, checked)
    }

    fn form_selected_index(&self, key: DomKey) -> Option<i64> {
        self.dom.form_selected_index(key)
    }

    fn set_form_selected_index(&mut self, key: DomKey, index: i64) -> bool {
        self.dom.set_form_selected_index(key, index)
    }

    fn form_options(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.select_options(key)
    }

    fn form_owner(&self, key: DomKey) -> Option<DomKey> {
        self.dom.form_owner(key)
    }

    fn form_controls(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.form_controls(key)
    }

    fn document_forms(&self) -> Vec<DomKey> {
        let Some(root) = self.dom.root() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if self.dom.tag(n) == Some("form") {
                out.push(n);
            }
            let mut kids = self.dom.children(n).to_vec();
            kids.reverse();
            stack.extend(kids);
        }
        // The stack walk above is pre-order only if children are
        // pushed reversed and popped in order — re-collect in
        // document order via a recursive walk instead.
        out.clear();
        fn walk(dom: &Dom, id: DomKey, out: &mut Vec<DomKey>) {
            if dom.tag(id) == Some("form") {
                out.push(id);
            }
            for &c in dom.children(id) {
                walk(dom, c, out);
            }
        }
        walk(&self.dom, root, &mut out);
        out
    }

    fn form_entries(&self, key: DomKey, submitter: Option<DomKey>) -> Vec<(String, String)> {
        self.dom.form_entries(key, submitter)
    }

    fn reset_form(&mut self, key: DomKey) -> bool {
        if self.dom.tag(key) != Some("form") {
            return false;
        }
        self.dom.reset_form(key);
        true
    }

    fn form_caret(&self, key: DomKey) -> Option<usize> {
        self.dom.form_caret(key)
    }

    fn form_selection(&self, key: DomKey) -> Option<(usize, usize)> {
        self.dom.form_selection(key)
    }

    fn set_form_selection(&mut self, key: DomKey, start: usize, end: usize) -> bool {
        self.dom.set_form_selection(key, start, end)
    }

    fn insert_form_text(&mut self, key: DomKey, text: &str) -> Option<usize> {
        self.dom.insert_form_text(key, text)
    }

    fn delete_form_text(&mut self, key: DomKey, backspace: bool) -> Option<usize> {
        self.dom.delete_form_text(key, backspace)
    }

    fn custom_validity(&self, key: DomKey) -> Option<String> {
        self.custom_validity.get(&key).cloned()
    }

    fn set_custom_validity(&mut self, key: DomKey, message: &str) -> bool {
        if self.dom.get(key).is_none() {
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
        self.focused.filter(|&k| self.dom.get(k).is_some())
    }

    fn focus_element(&mut self, key: DomKey) -> bool {
        if self.dom.get(key).is_none() || self.dom.is_control_disabled(key) {
            return false;
        }
        let key = self.dom.delegated_focus_target(key).unwrap_or(key);
        let focusable = self.dom.is_form_control(key)
            || matches!(self.dom.tag(key), Some("button"))
            || (self.dom.tag(key) == Some("a") && self.dom.attr(key, "href").is_some())
            || self.dom.attr(key, "tabindex").is_some();
        if !focusable {
            return false;
        }
        self.focused = Some(key);
        true
    }

    fn blur_element(&mut self) {
        self.focused = None;
    }

    fn request_form_submit(&mut self, form: DomKey, submitter: Option<DomKey>) -> bool {
        if self.dom.tag(form) != Some("form") {
            return false;
        }
        self.pending_form_submits.push((form, submitter));
        true
    }

    fn take_pending_form_submits(&mut self) -> Vec<(DomKey, Option<DomKey>)> {
        std::mem::take(&mut self.pending_form_submits)
    }

    fn document_node(&self) -> Option<DomKey> {
        self.dom.root()
    }

    fn document_element(&self) -> Option<DomKey> {
        let root = self.dom.root()?;
        self.find_tag(root, "html")
    }

    fn body(&self) -> Option<DomKey> {
        let html = self.document_element()?;
        self.find_tag(html, "body")
    }

    fn head(&self) -> Option<DomKey> {
        let html = self.document_element()?;
        self.find_tag(html, "head")
    }

    fn parent(&self, key: DomKey) -> Option<DomKey> {
        self.dom.get(key).and_then(|n| n.parent)
    }

    fn children(&self, key: DomKey) -> Vec<DomKey> {
        self.dom.children(key).to_vec()
    }

    fn template_content(&self, key: DomKey) -> Option<DomKey> {
        self.dom.template_content(key)
    }

    fn attach_shadow(&mut self, key: DomKey, init: &ShadowInit) -> Result<DomKey, DomHostError> {
        self.dom
            .attach_shadow_with_options(key, shadow_options_of(init))
            .map_err(|_| DomHostError::NotSupported)
    }
    fn shadow_options(&self, key: DomKey) -> Option<ShadowInit> {
        self.dom.shadow_options(key).map(shadow_init_of)
    }
    fn assign_slot(&mut self, key: DomKey, nodes: &[DomKey]) -> Result<(), DomHostError> {
        self.dom.assign_slot(key, nodes).map_err(|e| match e {
            pluto_html::AssignSlotError::NotSupported => DomHostError::NotSupported,
            pluto_html::AssignSlotError::NotFound => DomHostError::NotFound,
        })
    }
    fn shadow_root(&self, key: DomKey) -> Option<DomKey> {
        self.dom.shadow_root(key)
    }
    fn shadow_host(&self, key: DomKey) -> Option<DomKey> {
        self.dom.shadow_host(key)
    }
    fn shadow_mode(&self, key: DomKey) -> Option<String> {
        self.dom.shadow_mode(key).map(|m| m.as_str().to_string())
    }
    fn is_shadow_root(&self, key: DomKey) -> bool {
        self.dom.is_shadow_root(key)
    }
    fn assigned_nodes(&self, key: DomKey, flatten: bool) -> Vec<DomKey> {
        self.dom.assigned_nodes_flattened(key, flatten)
    }
    fn assigned_slot(&self, key: DomKey) -> Option<DomKey> {
        self.dom.assigned_slot(key)
    }

    fn tag_name(&self, key: DomKey) -> Option<String> {
        self.dom.tag(key).map(|t| t.to_string())
    }

    fn namespace_uri(&self, key: DomKey) -> Option<String> {
        self.dom.namespace(key).map(|ns| ns.to_string())
    }

    fn node_type(&self, key: DomKey) -> Option<u16> {
        self.dom.get(key).map(|n| match &n.kind {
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
        self.dom.get(key).map(|n| match &n.kind {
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

    fn get_element_by_id(&self, id: &str) -> Option<DomKey> {
        // Round 2 (record 87): the Dom's id index.
        self.dom.get_element_by_id(id)
    }

    fn named_elements(&self, known_revision: Option<u64>) -> (u64, Vec<(String, DomKey)>) {
        let revision = self.dom.revision();
        if known_revision == Some(revision) {
            return (revision, Vec::new());
        }
        (revision, self.dom.named_elements())
    }

    fn text_content(&self, key: DomKey) -> Option<String> {
        self.dom.get(key)?;
        let mut out = String::new();
        self.subtree_text(key, &mut out);
        Some(out)
    }

    fn character_data(&self, key: DomKey) -> Option<String> {
        let node = self.dom.get(key)?;
        node.text()
            .or_else(|| node.comment())
            .map(|s| s.to_string())
    }

    fn set_text_content(&mut self, key: DomKey, text: &str) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        // Observer record: replace-all (engine parity).
        if text.is_empty() {
            self.dom.replace_all_children(key, &[]);
        } else {
            let text_node = self.dom.create_text(text);
            self.dom.replace_all_children(key, &[text_node]);
        }
        true
    }

    fn set_character_data(&mut self, key: DomKey, data: &str) -> bool {
        if !matches!(
            self.dom.get(key).map(|n| &n.kind),
            Some(NodeKind::Text(_)) | Some(NodeKind::Comment(_))
        ) {
            return false;
        }
        self.dom.set_text(key, data);
        true
    }

    fn get_attribute(&self, key: DomKey, name: &str) -> Option<String> {
        self.dom.attr(key, name).map(|s| s.to_string())
    }

    fn set_attribute(&mut self, key: DomKey, name: &str, value: &str) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        self.dom.set_attribute(key, name, value);
        true
    }

    fn remove_attribute(&mut self, key: DomKey, name: &str) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        self.dom.remove_attribute(key, name);
        true
    }

    fn has_attribute(&self, key: DomKey, name: &str) -> bool {
        self.dom.attr(key, name).is_some()
    }

    fn title(&self) -> Option<String> {
        let head = self.head()?;
        let title = self.find_tag(head, "title")?;
        self.text_content(title)
    }

    fn set_title(&mut self, title: &str) -> bool {
        let Some(head) = self.head() else {
            return false;
        };
        let title_el = match self.find_tag(head, "title") {
            Some(t) => t,
            None => {
                let t = self.dom.create_element("title");
                self.dom.append_child(head, t);
                t
            }
        };
        self.set_text_content(title_el, title)
    }

    fn create_element(&mut self, tag: &str) -> Option<DomKey> {
        let key = self.dom.create_element(tag);
        // WHATWG fix round 3: a script-created <template> gets an
        // (empty) content fragment at birth, like a parsed one.
        if tag.eq_ignore_ascii_case("template") {
            let contents = self.dom.create_document_fragment();
            self.dom.set_template_content(key, contents);
        }
        Some(key)
    }

    fn create_element_ns(&mut self, namespace: &str, tag: &str) -> Option<DomKey> {
        let key = self.dom.create_element_ns(namespace, tag);
        // As above — but only for a real HTML <template>.
        if tag.eq_ignore_ascii_case("template") && namespace.is_empty() {
            let contents = self.dom.create_document_fragment();
            self.dom.set_template_content(key, contents);
        }
        Some(key)
    }

    fn create_document_fragment(&mut self) -> Option<DomKey> {
        Some(self.dom.create_document_fragment())
    }

    fn create_html_document(&mut self, title: Option<&str>) -> Option<DomKey> {
        Some(crate::host::build_html_document(&mut self.dom, title))
    }

    fn create_text_node(&mut self, data: &str) -> Option<DomKey> {
        Some(self.dom.create_text(data))
    }

    fn create_comment(&mut self, data: &str) -> Option<DomKey> {
        Some(self.dom.create_comment(data))
    }

    fn create_processing_instruction(&mut self, target: &str, data: &str) -> Option<DomKey> {
        Some(self.dom.create_pi(target, data))
    }

    fn append_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none() || self.dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if child == parent || self.is_ancestor_or_self(child, parent) {
            return Err(DomHostError::Hierarchy);
        }
        if matches!(
            self.dom.get(child).map(|n| &n.kind),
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
            self.dom.get(child).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            let kids: Vec<NodeId> = self.dom.children(child).to_vec();
            self.dom.insert_nodes(parent, None, &kids);
            return Ok(());
        }
        self.dom.append_child(parent, child);
        Ok(())
    }

    fn insert_before(
        &mut self,
        parent: DomKey,
        child: DomKey,
        sibling: Option<DomKey>,
    ) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none() || self.dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if child == parent || self.is_ancestor_or_self(child, parent) {
            return Err(DomHostError::Hierarchy);
        }
        // WHATWG fix round 3: as in `append_child`, inserting a
        // fragment inserts its children, in order.
        let is_fragment = matches!(
            self.dom.get(child).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        );
        match sibling {
            None => self.append_child(parent, child),
            Some(sib) => {
                if self.dom.get(sib).is_none() {
                    return Err(DomHostError::StaleKey);
                }
                if !self.dom.children(parent).contains(&sib) {
                    return Err(DomHostError::NotFound);
                }
                if is_fragment {
                    let kids: Vec<NodeId> = self.dom.children(child).to_vec();
                    self.dom.insert_nodes(parent, Some(sib), &kids);
                } else {
                    self.dom.insert_before(parent, sib, child);
                }
                Ok(())
            }
        }
    }

    fn remove_child(&mut self, parent: DomKey, child: DomKey) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none() || self.dom.get(child).is_none() {
            return Err(DomHostError::StaleKey);
        }
        if self.dom.get(child).and_then(|n| n.parent) != Some(parent) {
            return Err(DomHostError::NotFound);
        }
        self.dom.remove_child(parent, child);
        Ok(())
    }

    fn replace_child(
        &mut self,
        parent: DomKey,
        old: DomKey,
        new: DomKey,
    ) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none()
            || self.dom.get(old).is_none()
            || self.dom.get(new).is_none()
        {
            return Err(DomHostError::StaleKey);
        }
        if self.dom.get(old).and_then(|n| n.parent) != Some(parent) {
            return Err(DomHostError::NotFound);
        }
        if new == parent || self.is_ancestor_or_self(new, parent) {
            return Err(DomHostError::Hierarchy);
        }
        self.dom.replace_child(parent, old, new);
        Ok(())
    }

    fn insert_nodes(
        &mut self,
        parent: DomKey,
        before: Option<DomKey>,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none() || nodes.iter().any(|&n| self.dom.get(n).is_none()) {
            return Err(DomHostError::StaleKey);
        }
        if let Some(sib) = before
            && !self.dom.children(parent).contains(&sib)
        {
            return Err(DomHostError::NotFound);
        }
        let expanded = self.expand_fragments(nodes);
        for &node in &expanded {
            if node == parent || self.is_ancestor_or_self(node, parent) {
                return Err(DomHostError::Hierarchy);
            }
        }
        self.dom.insert_nodes(parent, before, &expanded);
        Ok(())
    }

    fn replace_all_children(
        &mut self,
        parent: DomKey,
        nodes: &[DomKey],
    ) -> Result<(), DomHostError> {
        if self.dom.get(parent).is_none() || nodes.iter().any(|&n| self.dom.get(n).is_none()) {
            return Err(DomHostError::StaleKey);
        }
        let expanded = self.expand_fragments(nodes);
        for &node in &expanded {
            if node == parent || self.is_ancestor_or_self(node, parent) {
                return Err(DomHostError::Hierarchy);
            }
        }
        self.dom.replace_all_children(parent, &expanded);
        Ok(())
    }

    fn request_restlye_and_layout(&mut self, _key: DomKey) {
        // The Dom's own mutators already mark the Double Dirty Bits;
        // nothing extra to do in the test host.
    }

    fn query_selector(&self, scope: DomKey, selector: &str) -> Option<DomKey> {
        self.query_selector_all(scope, selector).into_iter().next()
    }

    fn query_selector_all(&self, scope: DomKey, selector: &str) -> Vec<DomKey> {
        self.query_selector_all_impl(scope, selector, true)
    }

    fn inner_html(&self, key: DomKey) -> Option<String> {
        self.dom.get(key)?;
        // WHATWG fix round 3 (HTML §4.12.3): a <template>'s
        // innerHTML is its *contents'* markup.
        let target = if self
            .dom
            .tag(key)
            .is_some_and(|t| t.eq_ignore_ascii_case("template"))
        {
            self.dom.template_content(key).unwrap_or(key)
        } else {
            key
        };
        let mut out = String::new();
        for &child in self.dom.children(target) {
            self.serialise_node(child, &mut out);
        }
        Some(out)
    }

    fn set_inner_html(&mut self, key: DomKey, html: &str) -> bool {
        // WHATWG fix round 3 (HTML §4.12.3): setting a
        // <template>'s innerHTML replaces its *contents'* children
        // (parsed in template context), not the element's.
        if self
            .dom
            .tag(key)
            .is_some_and(|t| t.eq_ignore_ascii_case("template"))
            && self.dom.template_content(key).is_some()
        {
            let contents = self.dom.template_content(key).unwrap();
            let cloned = self.clone_fragment_kids("template", html);
            self.dom.replace_all_children(contents, &cloned);
            return true;
        }
        self.set_fragment(key, html, true)
    }

    fn insert_adjacent_html(&mut self, key: DomKey, position: &str, html: &str) -> bool {
        self.insert_adjacent_html_impl(key, position, html)
    }

    fn document_write(&mut self, text: &str) -> bool {
        self.writes.push(text.to_string());
        // M4 test behaviour: the markup lands at the end of <body>
        // (the parser-side insertion point is the parser agent's
        // job; the binding/host seam is what is tested here).
        let Some(body) = self.body() else {
            return false;
        };
        self.set_fragment(body, text, false)
    }

    fn document_open(&mut self) -> bool {
        if let Some(html) = self.document_element() {
            let kids: Vec<NodeId> = self.dom.children(html).to_vec();
            for kid in kids {
                self.dom.remove_from_parent(kid);
            }
        }
        true
    }

    fn document_close(&mut self) -> bool {
        true
    }

    fn style_text(&self, key: DomKey) -> Option<String> {
        self.dom.attr(key, "style").map(|s| s.to_string())
    }

    fn set_style_text(&mut self, key: DomKey, css: &str) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        self.dom.set_attribute(key, "style", css);
        true
    }

    fn svg_geometry(&mut self, key: DomKey) -> Option<(Geometry, Option<f64>)> {
        self.dom.get(key)?;
        let styles = Default::default();
        let bbox = pluto_paint::svg::svg_element_bbox(&self.dom, key, &styles, (1024.0, 768.0))?;
        let length = pluto_paint::svg::svg_text_length(&self.dom, key, &styles, (1024.0, 768.0))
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
        self.dom.get(key)?;
        self.flushes += 1;
        let growth = self.geometry_growth.get();
        Some(Geometry {
            x: 0.0,
            y: 0.0,
            width: 100.0 + growth * (self.flushes as f64 - 1.0),
            height: 50.0,
        })
    }

    /// Record 102: the default (geometry-derived) metrics, with the
    /// recorded scroll offsets overlaid — a setter followed by a
    /// getter in the same script reads the new value back. The
    /// document element reads the recorded viewport scroll.
    fn box_metrics(&mut self, key: DomKey) -> Option<BoxMetrics> {
        let mut m = crate::host::box_metrics_from_geometry(self, key)?;
        if let Some((w, h)) = self.metrics_scroll_size.get() {
            m.scroll_width = w;
            m.scroll_height = h;
        }
        if self.document_element() == Some(key) {
            m.scroll_left = self.viewport_scroll.0;
            m.scroll_top = self.viewport_scroll.1;
        } else if let Some((x, y)) = self.scroll_offsets.get(&key) {
            m.scroll_left = *x;
            m.scroll_top = *y;
        }
        Some(m)
    }

    /// Record 102: record the offset (validated, unclamped — the
    /// binding clamps against the metrics before calling) and
    /// report success so the binding updates the JS-visible value.
    fn set_scroll_offset(&mut self, key: DomKey, x: f64, y: f64) -> bool {
        if self.dom.get(key).is_none() {
            return false;
        }
        self.scroll_offsets.insert(key, (x, y));
        true
    }

    /// Record 102: record the viewport scroll for the test to read.
    fn request_viewport_scroll(&mut self, x: f64, y: f64) {
        self.viewport_scroll = (x, y);
    }

    fn content_size(&mut self, key: DomKey) -> Option<(f64, f64)> {
        self.dom.get(key)?;
        let growth = self.geometry_growth.get();
        Some((100.0 + growth * (self.flushes as f64 - 1.0).max(0.0), 50.0))
    }

    fn depth(&self, key: DomKey) -> Option<usize> {
        self.dom.get(key)?;
        let mut depth = 0;
        let mut cur = self.dom.get(key).and_then(|n| n.parent);
        while let Some(parent) = cur {
            depth += 1;
            cur = self.dom.get(parent).and_then(|n| n.parent);
        }
        Some(depth)
    }

    fn observe_mutation(
        &mut self,
        observer_id: u64,
        target: DomKey,
        options: MutationObserverOptions,
    ) -> bool {
        self.dom.observe_mutation(observer_id, target, options)
    }

    fn disconnect_mutation_observer(&mut self, observer_id: u64) {
        self.dom.disconnect_mutation_observer(observer_id);
    }

    fn take_mutation_records(&mut self, observer_id: u64) -> Vec<ObserverMutationRecord> {
        self.dom.take_mutation_records(observer_id)
    }

    fn pending_mutation_observers(&self) -> Vec<u64> {
        self.dom.pending_mutation_observers()
    }

    fn take_pending_mutation_observers(&mut self) -> Vec<u64> {
        self.dom.take_pending_mutation_observers()
    }

    fn take_pending_slotchanges(&mut self) -> Vec<DomKey> {
        self.dom.take_pending_slotchanges()
    }

    fn forced_flush_count(&self) -> u64 {
        self.flushes
    }

    fn report_error(&self, message: &str) {
        // `&self` only — the test host cannot push without interior
        // mutability; errors are visible via `TabJs::script_errors`.
        let _ = message;
    }

    fn document_url(&self) -> Option<String> {
        Some(self.document_url.clone())
    }

    fn effective_base_url(&self) -> Option<String> {
        Some(
            self.effective_base_url
                .clone()
                .unwrap_or_else(|| self.document_url.clone()),
        )
    }

    fn request_navigation(&mut self, url: &str, replace: bool) {
        self.log
            .lock()
            .unwrap()
            .navigation_requests
            .push((url.to_string(), replace));
    }

    fn set_document_url(&mut self, url: &str) {
        self.document_url = url.to_string();
    }

    fn request_history_push(&mut self, url: &str, state_json: Option<&str>) {
        self.log
            .lock()
            .unwrap()
            .history_pushes
            .push((url.to_string(), state_json.map(|s| s.to_string())));
    }

    fn request_history_replace(&mut self, url: &str, state_json: Option<&str>) {
        self.log
            .lock()
            .unwrap()
            .history_replaces
            .push((url.to_string(), state_json.map(|s| s.to_string())));
    }

    fn request_history_traversal(&mut self, delta: i32) {
        self.log.lock().unwrap().history_traversals.push(delta);
    }

    // --- Record 107: `window.open` / `window.close` / `window.name`
    // --- / `window.opener` / cross-tab `postMessage` ---

    fn request_window_open(
        &mut self,
        url: &str,
        target: &str,
        noopener: bool,
        noreferrer: bool,
    ) -> u64 {
        let open_id = self.next_open_id;
        self.next_open_id += 1;
        self.log
            .lock()
            .unwrap()
            .window_opens
            .push(WindowOpenRequest {
                open_id,
                url: url.to_string(),
                target: target.to_string(),
                noopener,
                noreferrer,
            });
        open_id
    }

    fn take_pending_window_opens(&mut self) -> Vec<WindowOpenRequest> {
        std::mem::take(&mut self.log.lock().unwrap().window_opens)
    }

    fn resolve_window_open(&mut self, open_id: u64, tab_id: u64) {
        self.open_resolutions.insert(open_id, tab_id);
        // Flush anything the page did on the proxy before the
        // shell answered: a queued close, then queued messages,
        // in call order.
        if self.open_close_pending.remove(&open_id) {
            self.log.lock().unwrap().window_closes.push(Some(tab_id));
        }
        let mut kept = Vec::new();
        for (oid, data_json, target_origin, source_origin) in
            std::mem::take(&mut self.open_message_pending)
        {
            if oid == open_id {
                self.log.lock().unwrap().cross_tab_messages.push((
                    tab_id,
                    data_json,
                    target_origin,
                    source_origin,
                ));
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
                self.log.lock().unwrap().window_closes.push(Some(tab_id));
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
                self.log.lock().unwrap().cross_tab_messages.push((
                    tab_id,
                    data_json,
                    target_origin,
                    source_origin,
                ));
            }
            None => {
                self.open_message_pending
                    .push((open_id, data_json, target_origin, source_origin));
            }
        }
    }

    fn request_window_close(&mut self, target_tab_id: Option<u64>) {
        self.log.lock().unwrap().window_closes.push(target_tab_id);
    }

    fn take_pending_window_closes(&mut self) -> Vec<Option<u64>> {
        std::mem::take(&mut self.log.lock().unwrap().window_closes)
    }

    fn window_name(&self) -> String {
        self.window_name.clone()
    }

    fn set_window_name(&mut self, name: &str) {
        self.window_name = name.to_string();
        self.pending_window_name = Some(name.to_string());
        self.log.lock().unwrap().window_names.push(name.to_string());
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
        self.tab_id
            .map(|id| self.closed_tabs.contains(&id))
            .unwrap_or(false)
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
        self.log.lock().unwrap().cross_tab_messages.push((
            target_tab_id,
            data_json,
            target_origin,
            source_origin,
        ));
    }

    fn take_pending_cross_tab_messages(&mut self) -> Vec<(u64, String, String, String)> {
        std::mem::take(&mut self.log.lock().unwrap().cross_tab_messages)
    }

    fn own_tab_id(&self) -> Option<u64> {
        self.tab_id
    }

    fn attribute_names(&self, key: DomKey) -> Vec<String> {
        self.dom
            .get(key)
            .map(|n| n.attrs.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default()
    }

    fn clone_node(&mut self, key: DomKey, deep: bool) -> Option<DomKey> {
        self.dom.get(key)?;
        self.clone_within(key, deep)
    }

    // M6 Phase 3 (Rec 11): computed style + WAAPI. The test
    // host applies controls synchronously (no engine): pause /
    // cancel / finish update the records `get_animations` reads,
    // so binding tests can assert the round trip.
    fn computed_style(&mut self, key: DomKey, property: &str) -> Option<String> {
        self.computed_styles
            .get(&key)
            .and_then(|pairs| pairs.iter().find(|(p, _)| p == property))
            .map(|(_, v)| v.clone())
    }

    fn computed_styles(&mut self, key: DomKey) -> Vec<(String, String)> {
        self.computed_styles.get(&key).cloned().unwrap_or_default()
    }

    fn request_animate(&mut self, key: DomKey, spec: AnimateSpec) -> Option<u64> {
        let id = self.next_waapi_id;
        self.next_waapi_id += 1;
        self.waapi.insert((key, id), spec.clone());
        self.log
            .lock()
            .unwrap()
            .animate_requests
            .push((key, id, spec));
        Some(id)
    }

    fn get_animations(&self, key: DomKey) -> Vec<AnimationInfo> {
        let mut out: Vec<AnimationInfo> = self
            .waapi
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
        self.waapi_controls.push((key, anim_id, op));
        self.log
            .lock()
            .unwrap()
            .waapi_controls
            .push((key, anim_id, op));
        match op {
            WaapiOp::Cancel => {
                self.waapi.remove(&(key, anim_id));
                self.waapi_finished.remove(&(key, anim_id));
            }
            WaapiOp::Finish => {
                self.waapi_finished.insert((key, anim_id));
            }
            _ => {}
        }
    }

    fn css_animation_control(&mut self, key: DomKey, name: &str, op: WaapiOp) {
        self.css_controls.push((key, name.to_string(), op));
        self.log
            .lock()
            .unwrap()
            .css_controls
            .push((key, name.to_string(), op));
        if op == WaapiOp::Cancel
            && let Some(names) = self.css_animations.get_mut(&key)
        {
            names.retain(|n| n != name);
        }
    }

    fn request_image(&mut self, url: &str, base_url: &str) {
        self.log
            .lock()
            .unwrap()
            .image_requests
            .push((url.to_string(), base_url.to_string()));
    }

    fn decode_image_rgba(&mut self, bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        // Same decoder the engine host uses (Stage 5b).
        pluto_paint::decode_image(bytes)
            .ok()
            .map(|img| (img.width, img.height, img.rgba))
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

// ------------------------------------------------------------------ matcher
//
// Test-only selector matching (see the module docs). Supports type /
// universal / `#id` / `.class` / `[attr]` / `[attr=val]` (+ `~=`,
// `|=`, `^=`, `$=`, `*=`) / `:first-child` / `:last-child` /
// `:nth-child(an+b)` / `:not(<compound>)`, with descendant, child,
// adjacent-sibling, and general-sibling combinators, and comma lists.

#[derive(Debug, Clone, PartialEq)]
enum AttrOp {
    Exists,
    Eq,
    Includes,
    Dash,
    Prefix,
    Suffix,
    Substr,
}

#[derive(Debug, Clone, PartialEq)]
enum Pseudo {
    FirstChild,
    LastChild,
    NthChild(i32, i32),
    Not(Box<Compound>),
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, AttrOp, String)>,
    pseudos: Vec<Pseudo>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Debug, Clone, Default)]
struct ComplexSelector {
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
}

fn parse_selector_list(text: &str) -> Vec<ComplexSelector> {
    split_top_level(text, ',')
        .into_iter()
        .filter_map(|part| parse_complex(part.trim()))
        .collect()
}

/// Round 2 (record 87): the index seed for one test-host selector
/// — the rightmost compound's id, else its first class, else its
/// tag (the same id > class > type rank as `pluto-css`'s key
/// selector). A compound with only attribute / pseudo-class parts
/// has no seed and forces a full walk (`None`).
fn test_seed_key(sel: &ComplexSelector) -> Option<SeedKey> {
    let last = sel.compounds.last()?;
    if let Some(id) = &last.id {
        Some(SeedKey::Id(id.clone()))
    } else if let Some(class) = last.classes.first() {
        Some(SeedKey::Class(class.clone()))
    } else {
        last.tag.as_ref().map(|tag| SeedKey::Tag(tag.clone()))
    }
}

fn split_top_level(text: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in text.chars() {
        match c {
            '[' | '(' => {
                depth += 1;
                cur.push(c);
            }
            ']' | ')' => {
                depth -= 1;
                cur.push(c);
            }
            c if c == sep && depth == 0 => {
                out.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn parse_complex(text: &str) -> Option<ComplexSelector> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut sel = ComplexSelector::default();
    skip_ws(&chars, &mut i);
    if i >= chars.len() || matches!(chars[i], '>' | '+' | '~') {
        return None;
    }
    sel.compounds.push(parse_compound(&chars, &mut i)?);
    loop {
        let had_ws = skip_ws(&chars, &mut i);
        if i >= chars.len() {
            break;
        }
        let comb = match chars[i] {
            '>' => {
                i += 1;
                Combinator::Child
            }
            '+' => {
                i += 1;
                Combinator::NextSibling
            }
            '~' => {
                i += 1;
                Combinator::SubsequentSibling
            }
            _ if had_ws => Combinator::Descendant,
            _ => return None,
        };
        skip_ws(&chars, &mut i);
        sel.combinators.push(comb);
        sel.compounds.push(parse_compound(&chars, &mut i)?);
    }
    Some(sel)
}

fn skip_ws(chars: &[char], i: &mut usize) -> bool {
    let start = *i;
    while *i < chars.len() && chars[*i].is_whitespace() {
        *i += 1;
    }
    *i > start
}

fn parse_ident(chars: &[char], i: &mut usize) -> Option<String> {
    let start = *i;
    while *i < chars.len()
        && (chars[*i].is_ascii_alphanumeric() || matches!(chars[*i], '-' | '_' | '\\'))
    {
        *i += 1;
    }
    if *i == start {
        None
    } else {
        Some(chars[start..*i].iter().collect())
    }
}

fn parse_compound(chars: &[char], i: &mut usize) -> Option<Compound> {
    let mut compound = Compound::default();
    let mut any = false;
    loop {
        if *i >= chars.len() {
            break;
        }
        match chars[*i] {
            '*' => {
                *i += 1;
                any = true;
            }
            '#' => {
                *i += 1;
                compound.id = parse_ident(chars, i);
                any = true;
            }
            '.' => {
                *i += 1;
                if let Some(class) = parse_ident(chars, i) {
                    compound.classes.push(class);
                }
                any = true;
            }
            '[' => {
                *i += 1;
                skip_ws(chars, i);
                let name = parse_ident(chars, i)?;
                skip_ws(chars, i);
                let (op, value) = if *i < chars.len() && chars[*i] == ']' {
                    (AttrOp::Exists, String::new())
                } else {
                    let op = match chars.get(*i) {
                        Some('=') => AttrOp::Eq,
                        Some('~') => AttrOp::Includes,
                        Some('|') => AttrOp::Dash,
                        Some('^') => AttrOp::Prefix,
                        Some('$') => AttrOp::Suffix,
                        Some('*') => AttrOp::Substr,
                        _ => return None,
                    };
                    *i += 1;
                    if op != AttrOp::Eq {
                        if chars.get(*i) != Some(&'=') {
                            return None;
                        }
                        *i += 1;
                    }
                    skip_ws(chars, i);
                    let value = parse_attr_value(chars, i)?;
                    (op, value)
                };
                skip_ws(chars, i);
                if chars.get(*i) != Some(&']') {
                    return None;
                }
                *i += 1;
                compound.attrs.push((name, op, value));
                any = true;
            }
            ':' => {
                *i += 1;
                let name = parse_ident(chars, i)?;
                match name.as_str() {
                    "first-child" => compound.pseudos.push(Pseudo::FirstChild),
                    "last-child" => compound.pseudos.push(Pseudo::LastChild),
                    "nth-child" => {
                        if chars.get(*i) != Some(&'(') {
                            return None;
                        }
                        *i += 1;
                        let start = *i;
                        while *i < chars.len() && chars[*i] != ')' {
                            *i += 1;
                        }
                        let arg: String = chars[start..*i].iter().collect();
                        *i += 1; // ')'
                        let (a, b) = parse_an_plus_b(arg.trim())?;
                        compound.pseudos.push(Pseudo::NthChild(a, b));
                    }
                    "not" => {
                        if chars.get(*i) != Some(&'(') {
                            return None;
                        }
                        *i += 1;
                        let inner = parse_compound(chars, i)?;
                        if chars.get(*i) != Some(&')') {
                            return None;
                        }
                        *i += 1;
                        compound.pseudos.push(Pseudo::Not(Box::new(inner)));
                    }
                    _ => return None,
                }
                any = true;
            }
            c if c.is_ascii_alphabetic() => {
                compound.tag = parse_ident(chars, i).map(|t| t.to_ascii_lowercase());
                any = true;
            }
            _ => break,
        }
    }
    if any { Some(compound) } else { None }
}

fn parse_attr_value(chars: &[char], i: &mut usize) -> Option<String> {
    if *i < chars.len() && (chars[*i] == '"' || chars[*i] == '\'') {
        let quote = chars[*i];
        *i += 1;
        let start = *i;
        while *i < chars.len() && chars[*i] != quote {
            *i += 1;
        }
        let value: String = chars[start..*i].iter().collect();
        *i += 1;
        Some(value)
    } else {
        parse_ident(chars, i)
    }
}

fn parse_an_plus_b(arg: &str) -> Option<(i32, i32)> {
    let arg = arg.replace(' ', "");
    match arg.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Ok(n) = arg.parse::<i32>() {
        return Some((0, n));
    }
    let (a_part, b_part) = arg.split_once('n')?;
    let a: i32 = match a_part {
        "" | "+" => 1,
        "-" => -1,
        _ => a_part.parse().ok()?,
    };
    let b: i32 = match b_part {
        "" => 0,
        _ => b_part.parse().ok()?,
    };
    Some((a, b))
}

impl TestHost {
    fn matches(&self, sel: &ComplexSelector, node: DomKey) -> bool {
        if sel.compounds.is_empty() {
            return false;
        }
        self.match_from(sel, sel.compounds.len() - 1, node)
    }

    fn match_from(&self, sel: &ComplexSelector, idx: usize, node: DomKey) -> bool {
        if !self.match_compound(&sel.compounds[idx], node) {
            return false;
        }
        if idx == 0 {
            return true;
        }
        match sel.combinators[idx - 1] {
            Combinator::Child => match self.parent_element(node) {
                Some(p) => self.match_from(sel, idx - 1, p),
                None => false,
            },
            Combinator::Descendant => {
                let mut cur = self.parent_element(node);
                while let Some(p) = cur {
                    if self.match_from(sel, idx - 1, p) {
                        return true;
                    }
                    cur = self.parent_element(p);
                }
                false
            }
            Combinator::NextSibling => match self.prev_element_sibling(node) {
                Some(s) => self.match_from(sel, idx - 1, s),
                None => false,
            },
            Combinator::SubsequentSibling => {
                let mut cur = self.prev_element_sibling(node);
                while let Some(s) = cur {
                    if self.match_from(sel, idx - 1, s) {
                        return true;
                    }
                    cur = self.prev_element_sibling(s);
                }
                false
            }
        }
    }

    fn match_compound(&self, compound: &Compound, node: DomKey) -> bool {
        if let Some(tag) = &compound.tag
            && self.dom.tag(node) != Some(tag.as_str())
        {
            return false;
        }
        if let Some(id) = &compound.id
            && self.dom.attr(node, "id") != Some(id.as_str())
        {
            return false;
        }
        let classes = self
            .dom
            .attr(node, "class")
            .unwrap_or("")
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        for class in &compound.classes {
            if !classes.contains(&class.as_str()) {
                return false;
            }
        }
        for (name, op, want) in &compound.attrs {
            let got = self.dom.attr(node, name);
            let ok = match op {
                AttrOp::Exists => got.is_some(),
                AttrOp::Eq => got == Some(want.as_str()),
                AttrOp::Includes => got
                    .map(|v| v.split_ascii_whitespace().any(|t| t == want))
                    .unwrap_or(false),
                AttrOp::Dash => got
                    .map(|v| v == want || v.starts_with(&format!("{want}-")))
                    .unwrap_or(false),
                AttrOp::Prefix => got.map(|v| v.starts_with(want.as_str())).unwrap_or(false),
                AttrOp::Suffix => got.map(|v| v.ends_with(want.as_str())).unwrap_or(false),
                AttrOp::Substr => got.map(|v| v.contains(want.as_str())).unwrap_or(false),
            };
            if !ok {
                return false;
            }
        }
        for pseudo in &compound.pseudos {
            let ok = match pseudo {
                Pseudo::FirstChild => self.prev_element_sibling(node).is_none(),
                Pseudo::LastChild => self.next_element_sibling(node).is_none(),
                Pseudo::NthChild(a, b) => {
                    let n = self.element_index(node) as i32;
                    nth_matches(n, *a, *b)
                }
                Pseudo::Not(inner) => !self.match_compound(inner, node),
            };
            if !ok {
                return false;
            }
        }
        true
    }

    fn parent_element(&self, node: DomKey) -> Option<DomKey> {
        let mut cur = self.dom.get(node).and_then(|n| n.parent);
        while let Some(id) = cur {
            if matches!(
                self.dom.get(id).map(|n| &n.kind),
                Some(NodeKind::Element { .. })
            ) {
                return Some(id);
            }
            cur = self.dom.get(id).and_then(|n| n.parent);
        }
        None
    }

    fn element_siblings(&self, node: DomKey) -> Vec<DomKey> {
        let Some(parent) = self.dom.get(node).and_then(|n| n.parent) else {
            return vec![node];
        };
        self.dom
            .children(parent)
            .iter()
            .copied()
            .filter(|&c| {
                matches!(
                    self.dom.get(c).map(|n| &n.kind),
                    Some(NodeKind::Element { .. })
                )
            })
            .collect()
    }

    fn prev_element_sibling(&self, node: DomKey) -> Option<DomKey> {
        let sibs = self.element_siblings(node);
        sibs.iter()
            .position(|&s| s == node)
            .and_then(|i| if i > 0 { Some(sibs[i - 1]) } else { None })
    }

    fn next_element_sibling(&self, node: DomKey) -> Option<DomKey> {
        let sibs = self.element_siblings(node);
        sibs.iter()
            .position(|&s| s == node)
            .and_then(|i| sibs.get(i + 1).copied())
    }

    fn element_index(&self, node: DomKey) -> usize {
        let sibs = self.element_siblings(node);
        sibs.iter()
            .position(|&s| s == node)
            .map(|i| i + 1)
            .unwrap_or(0)
    }
}

fn nth_matches(n: i32, a: i32, b: i32) -> bool {
    if a == 0 {
        return n == b;
    }
    let d = n - b;
    d % a == 0 && d / a >= 0
}

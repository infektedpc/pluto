//! Nested browsing contexts (Stage 4): cross-origin
//! `<iframe>` as a child-process renderer.
//!
//! Architecture, and why it is shaped this way:
//!
//! * One realm per process is a hard constraint (tok-js),
//!   so a frame is a whole renderer child process — the
//!   same `--renderer` child a tab runs
//!   ([`crate::renderer_process::RendererProcess`]), driven
//!   by its parent renderer over the same
//!   [`pluto_ipc`] protocol the shell speaks to a tab.
//!   The parent renderer is the child's "browser": it
//!   spawns it (directly when in-process/headless, via
//!   the shell-side spawn helper when sandboxed — a
//!   sandboxed renderer cannot `execve`), serves its
//!   `RequestResource` asks through its own fetch source
//!   (so the shell broker, cookie jar, blocker and CSP
//!   fetch gate still see every byte, keyed to the tab),
//!   composites its display list into the iframe box
//!   ([`splice_frame_list`]), forwards input that lands
//!   in the box, and routes `postMessage` both ways.
//! * The child is told who it is before its first
//!   navigation ([`pluto_ipc::FrameContext`]): depth,
//!   parent/top/ancestor origins, sandbox tokens, the
//!   `allow` delegation list. It enforces
//!   `frame-ancestors` / `X-Frame-Options` on its own
//!   document response ([`framing_allowed`]), runs with
//!   scripting off when sandboxed without
//!   `allow-scripts`, and treats its origin as opaque
//!   when sandboxed without `allow-same-origin`.
//! * `srcdoc` / `about:blank` load in the child with the
//!   creator's origin (opaque when sandboxed); `data:`
//!   is opaque, per spec.
//!
//! Honest gaps in this stage (documented, not faked):
//!
//! * Synchronous same-origin access
//!   (`contentDocument`, `contentWindow.document`, …)
//!   is NOT provided: the child is another process, so
//!   `contentDocument` reads `null` even same-origin
//!   and `contentWindow` is a postMessage/location
//!   proxy. Cross-realm `instanceof` therefore cannot
//!   work through the proxy (there is no live object
//!   graph to test against); `Array.isArray` on values
//!   received via `postMessage` works because payloads
//!   are structured-cloned into the receiving realm.
//! * Compositing splices the child's display items at
//!   the iframe's paint-order marker
//!   (`DisplayItem::FrameMarker`, emitted by pluto-paint
//!   at the iframe box's stacking position), clipped to
//!   the iframe box: later siblings paint over the
//!   frame, earlier content under it. A frame with no
//!   marker in the parent list (hidden / `display:none`)
//!   does not composite. The splice inherits the
//!   marker's enclosing clip/opacity/transform scopes;
//!   child coordinates are absolute, so a transformed
//!   iframe ancestor can double-apply its transform
//!   (the rect the splice translates by is untransformed
//!   layout space) -- documented gap.
//! * The iframe box is a replaced/atomic leaf in
//!   pluto-layout: UA default 300x150, `width`/`height`
//   attributes are presentational hints per axis (no
//!   aspect scaling), author CSS wins, fallback children
//!   neither lay out nor paint.

use std::collections::HashMap;

use pluto_css::ResolvedClipShape;
use pluto_html::{Dom, NodeId};
use pluto_ipc::{FrameContext, Origin};
use pluto_paint::{DisplayItem, DisplayList, ResourceId};

/// Deepest nesting a frame tree may reach (a frame in a
/// top-level page is depth 1). Past this the parent
/// refuses to spawn and the iframe stays a blank box
/// with a console-visible log line — the recursive-
/// embed bomb bound. Browsers cap around here too.
pub const MAX_FRAME_DEPTH: u32 = 8;

/// Default iframe viewport (the replaced-element
/// default) when neither attributes nor CSS size it.
pub const DEFAULT_FRAME_SIZE: (f32, f32) = (300.0, 150.0);

/// Parsed `sandbox` attribute. `present: false` = no
/// attribute, no restrictions. Present with no tokens =
/// every restriction on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SandboxFlags {
    pub present: bool,
    pub allow_scripts: bool,
    pub allow_same_origin: bool,
    pub allow_forms: bool,
    pub allow_popups: bool,
    pub allow_popups_to_escape_sandbox: bool,
    pub allow_top_navigation: bool,
    pub allow_top_navigation_by_user_activation: bool,
    pub allow_modals: bool,
    pub allow_downloads: bool,
    pub allow_pointer_lock: bool,
    pub allow_presentation: bool,
    pub allow_orientation_lock: bool,
}

impl SandboxFlags {
    /// Parse the attribute value (`None` = absent).
    /// Unknown tokens are ignored, per spec.
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        let mut flags = SandboxFlags {
            present: true,
            ..Self::default()
        };
        for token in value.split_ascii_whitespace() {
            match token.to_ascii_lowercase().as_str() {
                "allow-scripts" => flags.allow_scripts = true,
                "allow-same-origin" => flags.allow_same_origin = true,
                "allow-forms" => flags.allow_forms = true,
                "allow-popups" => flags.allow_popups = true,
                "allow-popups-to-escape-sandbox" => {
                    flags.allow_popups_to_escape_sandbox = true
                }
                "allow-top-navigation" => flags.allow_top_navigation = true,
                "allow-top-navigation-by-user-activation" => {
                    flags.allow_top_navigation_by_user_activation = true
                }
                "allow-modals" => flags.allow_modals = true,
                "allow-downloads" => flags.allow_downloads = true,
                "allow-pointer-lock" => flags.allow_pointer_lock = true,
                "allow-presentation" => flags.allow_presentation = true,
                "allow-orientation-lock" => flags.allow_orientation_lock = true,
                _ => {}
            }
        }
        flags
    }

    /// Rebuild from a wire [`FrameContext`].
    pub fn from_context(context: &FrameContext) -> Self {
        if !context.sandboxed {
            return Self::default();
        }
        Self::parse(Some(&context.sandbox_tokens.join(" ")))
    }

    /// Scripting runs unless sandboxed without
    /// `allow-scripts`.
    pub fn scripts_allowed(&self) -> bool {
        !self.present || self.allow_scripts
    }

    /// The document keeps its real origin unless
    /// sandboxed without `allow-same-origin` (then it is
    /// opaque: storage, cookies-as-same-origin and
    /// same-origin checks all see `"null"`).
    pub fn same_origin_allowed(&self) -> bool {
        !self.present || self.allow_same_origin
    }

    pub fn forms_allowed(&self) -> bool {
        !self.present || self.allow_forms
    }

    pub fn popups_allowed(&self) -> bool {
        !self.present || self.allow_popups
    }

    /// Top navigation: unrestricted, explicitly allowed,
    /// or allowed-by-user-activation when `activated`.
    pub fn top_navigation_allowed(&self, activated: bool) -> bool {
        !self.present
            || self.allow_top_navigation
            || (activated && self.allow_top_navigation_by_user_activation)
    }

    /// Effective flags for a nested frame: restrictions
    /// accumulate down the tree. Absent at a layer allows
    /// all at that layer; present layers intersect.
    pub fn inherit(parent: &Self, child: &Self) -> Self {
        if !parent.present { return child.clone(); }
        if !child.present { return parent.clone(); }
        Self {
            present: true,
            allow_scripts: parent.allow_scripts && child.allow_scripts,
            allow_same_origin: parent.allow_same_origin && child.allow_same_origin,
            allow_forms: parent.allow_forms && child.allow_forms,
            allow_popups: parent.allow_popups && child.allow_popups,
            allow_popups_to_escape_sandbox: parent.allow_popups_to_escape_sandbox && child.allow_popups_to_escape_sandbox,
            allow_top_navigation: parent.allow_top_navigation && child.allow_top_navigation,
            allow_top_navigation_by_user_activation: parent.allow_top_navigation_by_user_activation && child.allow_top_navigation_by_user_activation,
            allow_modals: parent.allow_modals && child.allow_modals,
            allow_downloads: parent.allow_downloads && child.allow_downloads,
            allow_pointer_lock: parent.allow_pointer_lock && child.allow_pointer_lock,
            allow_presentation: parent.allow_presentation && child.allow_presentation,
            allow_orientation_lock: parent.allow_orientation_lock && child.allow_orientation_lock,
        }
    }

    pub fn tokens(&self) -> Vec<String> {
        if !self.present { return Vec::new(); }
        let mut out=Vec::new();
        for (on,name) in [(self.allow_scripts,"allow-scripts"),(self.allow_same_origin,"allow-same-origin"),(self.allow_forms,"allow-forms"),(self.allow_popups,"allow-popups"),(self.allow_popups_to_escape_sandbox,"allow-popups-to-escape-sandbox"),(self.allow_top_navigation,"allow-top-navigation"),(self.allow_top_navigation_by_user_activation,"allow-top-navigation-by-user-activation"),(self.allow_modals,"allow-modals"),(self.allow_downloads,"allow-downloads"),(self.allow_pointer_lock,"allow-pointer-lock"),(self.allow_presentation,"allow-presentation"),(self.allow_orientation_lock,"allow-orientation-lock")] { if on { out.push(name.to_string()); } }
        out
    }
}

/// One `allow` (Permissions-Policy delegation) entry:
/// a feature and who it is delegated to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowEntry {
    pub feature: String,
    /// Allowlist tokens: `*`, `'self'`, `'src'`,
    /// `'none'`, or serialized origins. Empty = the
    /// default for a bare feature name (`'src'`).
    pub allowlist: Vec<String>,
}

/// Parse an `allow` attribute value. Grammar (basic):
/// `feature [allowlist] (; feature [allowlist])*` where
/// an allowlist is space-separated `*` / `'self'` /
/// `'src'` / `'none'` / origins. Malformed entries are
/// dropped, never fatal.
pub fn parse_allow(value: &str) -> Vec<AllowEntry> {
    let mut out = Vec::new();
    for part in value.split(';') {
        let mut tokens = part.split_ascii_whitespace();
        let Some(feature) = tokens.next() else {
            continue;
        };
        let feature = feature.trim().to_ascii_lowercase();
        if feature.is_empty()
            || !feature
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            continue;
        }
        let allowlist: Vec<String> = tokens.map(|t| t.to_string()).collect();
        out.push(AllowEntry { feature, allowlist });
    }
    out
}

/// Whether `feature` is delegated to a frame whose own
/// origin is `frame_origin`, embedded by
/// `embedder_origin`, with `src_origin` the origin of
/// the `src` URL (for `'src'`). A feature not mentioned
/// in `allow` is not delegated (the basic policy: the
/// embedder must opt in). `allowfullscreen` is handled
/// by the caller as `fullscreen`.
pub fn allow_permits(
    entries: &[AllowEntry],
    feature: &str,
    frame_origin: &str,
    embedder_origin: &str,
    src_origin: &str,
) -> bool {
    let Some(entry) = entries.iter().find(|e| e.feature == feature) else {
        return false;
    };
    if entry.allowlist.is_empty() {
        // Bare feature name delegates to 'src'.
        return frame_origin == src_origin && frame_origin != "null";
    }
    entry.allowlist.iter().any(|token| match token.as_str() {
        "*" => true,
        "'none'" => false,
        "'self'" => frame_origin == embedder_origin && frame_origin != "null",
        "'src'" => frame_origin == src_origin && frame_origin != "null",
        origin => frame_origin == origin,
    })
}

/// `postMessage` targetOrigin enforcement, receiver
/// side: `"*"` always delivers, `"/"` was resolved to
/// the sender origin by the sender, anything else must
/// equal the receiver's serialized origin exactly. An
/// opaque receiver (`"null"`) only hears `"*"` (a
/// sender cannot name an opaque origin).
pub fn target_origin_allows(target_origin: &str, receiver_origin: &str) -> bool {
    target_origin == "*" || target_origin == receiver_origin
}

/// Whether a document response may be framed by
/// `ancestor_origins` (innermost parent first).
/// Enforces, in order:
///
/// * CSP `frame-ancestors` (every ancestor must match;
///   no `default-src` fallback) via
///   [`pluto_net::csp::PolicySet::frame_ancestors_allows`]
///   — the checker that existed with no call site
///   before this stage.
/// * `X-Frame-Options: DENY` / `SAMEORIGIN` (the legacy
///   header; `ALLOW-FROM` is ignored, as in modern
///   browsers). When a CSP `frame-ancestors` directive
///   is present it supersedes XFO, per spec.
///
/// `headers` is the response header list (name, value),
/// names case-insensitive. An empty ancestor chain
/// (top-level) always passes.
pub fn framing_allowed(
    headers: &[(String, String)],
    document_url: &str,
    ancestor_origins: &[String],
) -> Result<(), String> {
    if ancestor_origins.is_empty() {
        return Ok(());
    }
    let csp: Vec<&str> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-security-policy"))
        .map(|(_, value)| value.as_str())
        .collect();
    let has_frame_ancestors = csp.iter().any(|policy| {
        policy
            .split(';')
            .any(|d| d.trim_start().starts_with("frame-ancestors"))
    });
    if !csp.is_empty() {
        let policies = pluto_net::csp::PolicySet::from_headers(&csp, &[]);
        let document_origin = Origin::from_url(document_url);
        let ancestors: Vec<Origin> = ancestor_origins
            .iter()
            .map(|o| origin_from_serialized(o))
            .collect();
        if !policies.frame_ancestors_allows(&document_origin, &ancestors) {
            return Err(format!(
                "Refused to display '{document_url}' in a frame because an ancestor violates the following Content Security Policy directive: \"frame-ancestors\". ancestors={ancestor_origins:?} policies={csp:?}"
            ));
        }
    }
    if has_frame_ancestors {
        return Ok(());
    }
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("x-frame-options") {
            continue;
        }
        // Multiple XFO headers / comma lists: the most
        // restrictive wins (DENY beats SAMEORIGIN).
        for token in value.split(',') {
            match token.trim().to_ascii_uppercase().as_str() {
                "DENY" => {
                    return Err(format!(
                        "Refused to display '{document_url}' in a frame because it set 'X-Frame-Options' to 'deny'."
                    ));
                }
                "SAMEORIGIN" => {
                    let document_origin = pluto_ipc::origin_of(document_url);
                    if ancestor_origins
                        .iter()
                        .any(|ancestor| ancestor != &document_origin)
                    {
                        return Err(format!(
                            "Refused to display '{document_url}' in a frame because it set 'X-Frame-Options' to 'sameorigin'."
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Rebuild an [`Origin`] from its serialization.
/// `"null"` (opaque) mints a fresh opaque origin —
/// equality with any other opaque origin is false,
/// which is exactly the `frame-ancestors` semantics
/// wanted (an opaque ancestor matches only `*`).
pub fn origin_from_serialized(serialized: &str) -> Origin {
    if serialized == "null" || serialized.is_empty() {
        Origin::opaque()
    } else {
        Origin::from_url(serialized)
    }
}

/// What an iframe element asks to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameSource {
    /// `src` resolved against the embedder base.
    Url(String),
    /// `srcdoc` HTML (wins over `src`, per spec).
    Srcdoc(String),
    /// Neither: an `about:blank` frame.
    Blank,
}

/// One discovered `<iframe>` in a document.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSpec {
    pub node: NodeId,
    pub source: FrameSource,
    pub sandbox: SandboxFlags,
    pub sandbox_raw: Option<String>,
    pub allow: String,
    pub name: String,
    /// Attribute size (`width`/`height`), each axis
    /// independent; `None` = the 300x150 default axis.
    pub attr_size: (Option<f32>, Option<f32>),
    pub loading_lazy: bool,
    pub allowfullscreen: bool,
    pub referrer_policy: String,
}

impl FrameSpec {
    /// The child viewport size before layout geometry
    /// is known: attribute size over the default.
    pub fn initial_size(&self) -> (f32, f32) {
        (
            self.attr_size.0.unwrap_or(DEFAULT_FRAME_SIZE.0),
            self.attr_size.1.unwrap_or(DEFAULT_FRAME_SIZE.1),
        )
    }

    /// A stable identity for "did the load target
    /// change": source + sandbox + allow. Attribute
    /// mutation of any of these re-navigates the frame
    /// (sandbox/allow apply from the next navigation;
    /// this stage re-navigates immediately on change,
    /// which is the observable behaviour pages rely on
    /// when they set `src` — and a documented
    /// simplification for sandbox-only mutation).
    pub fn load_key(&self) -> String {
        let source = match &self.source {
            FrameSource::Url(url) => format!("url:{url}"),
            FrameSource::Srcdoc(html) => format!("srcdoc:{html}"),
            FrameSource::Blank => "blank".to_string(),
        };
        format!(
            "{source}|sandbox:{}|allow:{}",
            self.sandbox_raw.as_deref().unwrap_or("-"),
            self.allow
        )
    }
}

fn attr_length(value: Option<&str>) -> Option<f32> {
    let value = value?.trim();
    let value = value.strip_suffix("px").unwrap_or(value).trim();
    if value.ends_with('%') {
        return None;
    }
    value.parse::<f32>().ok().filter(|n| *n > 0.0)
}

/// Discover every `<iframe>` in `dom` (document order),
/// resolving `src` against `base_url`. This is the
/// builder-side discovery the frame manager runs on
/// commit and on DOM mutation ticks; the preload
/// scanner names the same loads `Destination::Iframe`
/// but never fetches them.
pub fn discover_frames(dom: &Dom, base_url: &str) -> Vec<FrameSpec> {
    let mut out = Vec::new();
    for node in dom.all_node_ids() {
        if dom.tag(node) != Some("iframe") {
            continue;
        }
        let source = if let Some(srcdoc) = dom.attr(node, "srcdoc") {
            FrameSource::Srcdoc(srcdoc.to_string())
        } else if let Some(src) = dom.attr(node, "src").filter(|s| !s.trim().is_empty()) {
            FrameSource::Url(pluto_html::resolve_url(base_url, src.trim()))
        } else {
            FrameSource::Blank
        };
        let sandbox_raw = dom.attr(node, "sandbox").map(|s| s.to_string());
        out.push(FrameSpec {
            node,
            source,
            sandbox: SandboxFlags::parse(sandbox_raw.as_deref()),
            sandbox_raw,
            allow: dom.attr(node, "allow").unwrap_or("").to_string(),
            name: dom.attr(node, "name").unwrap_or("").to_string(),
            attr_size: (
                attr_length(dom.attr(node, "width")),
                attr_length(dom.attr(node, "height")),
            ),
            loading_lazy: dom
                .attr(node, "loading")
                .is_some_and(|v| v.eq_ignore_ascii_case("lazy")),
            allowfullscreen: dom.attr(node, "allowfullscreen").is_some(),
            referrer_policy: dom.attr(node, "referrerpolicy").unwrap_or("").to_string(),
        });
    }
    out
}

/// The origin a frame document will have, serialized:
/// sandbox-opaque wins, then srcdoc/blank inherit the
/// creator, `data:` is opaque, else the URL origin.
pub fn frame_document_origin(
    source: &FrameSource,
    creator_origin: &str,
    sandbox: &SandboxFlags,
) -> String {
    if !sandbox.same_origin_allowed() {
        return "null".to_string();
    }
    match source {
        FrameSource::Srcdoc(_) | FrameSource::Blank => creator_origin.to_string(),
        FrameSource::Url(url) => {
            if url.len() >= 5 && url[..5].eq_ignore_ascii_case("data:") {
                "null".to_string()
            } else if url.eq_ignore_ascii_case("about:blank")
                || url.eq_ignore_ascii_case("about:srcdoc")
            {
                creator_origin.to_string()
            } else {
                pluto_ipc::origin_of(url)
            }
        }
    }
}

/// Translate one display item by `(dx, dy)`, remapping
/// resource ids through `remap` (child resource table
/// ids are meaningless in the parent; the parent
/// re-announces the pixels under fresh ids). Returns
/// `None` for items that must not cross the frame
/// boundary: `PushFixed`/`PopFixed` (the child's
/// viewport-fixed scope is the frame box, already
/// clipped by the splice), `Highlight` (DevTools, the
/// parent's inspector owns it) and `BackdropFilter`
/// (its backdrop is the child's page, not the
/// parent's — painting it against the parent backdrop
/// would be wrong; dropped and documented).
fn translate_item(
    item: &DisplayItem,
    dx: f32,
    dy: f32,
    remap: &HashMap<ResourceId, ResourceId>,
) -> Option<DisplayItem> {
    let id = |resource: &ResourceId| remap.get(resource).copied();
    Some(match item {
        DisplayItem::FillRect {
            x,
            y,
            width,
            height,
            color,
        } => DisplayItem::FillRect {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: *color,
        },
        DisplayItem::Glyphs { color, glyphs } => DisplayItem::Glyphs {
            color: *color,
            glyphs: glyphs
                .iter()
                .map(|g| pluto_paint::PaintGlyph {
                    key: g.key,
                    x: g.x + dx,
                    y: g.y + dy,
                })
                .collect(),
        },
        DisplayItem::Image {
            resource,
            x,
            y,
            width,
            height,
        } => DisplayItem::Image {
            resource: id(resource)?,
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
        },
        DisplayItem::Blob {
            resource,
            x,
            y,
            width,
            height,
        } => DisplayItem::Blob {
            resource: id(resource)?,
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
        },
        DisplayItem::MaskedImage {
            resource,
            x,
            y,
            width,
            height,
            color,
        } => DisplayItem::MaskedImage {
            resource: id(resource)?,
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: *color,
        },
        DisplayItem::RoundedRect {
            x,
            y,
            width,
            height,
            radii,
            color,
        } => DisplayItem::RoundedRect {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            radii: *radii,
            color: *color,
        },
        DisplayItem::BoxShadow {
            x,
            y,
            width,
            height,
            radii,
            offset_x,
            offset_y,
            blur,
            spread,
            color,
            inset,
        } => DisplayItem::BoxShadow {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            radii: *radii,
            offset_x: *offset_x,
            offset_y: *offset_y,
            blur: *blur,
            spread: *spread,
            color: *color,
            inset: *inset,
        },
        DisplayItem::Border {
            x,
            y,
            width,
            height,
            widths,
            radii,
            color,
        } => DisplayItem::Border {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            widths: *widths,
            radii: *radii,
            color: *color,
        },
        DisplayItem::PushClip {
            x,
            y,
            width,
            height,
            radii,
            shape,
        } => DisplayItem::PushClip {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            radii: *radii,
            shape: shape.as_ref().map(|shape| match shape {
                ResolvedClipShape::Polygon { points, even_odd } => {
                    ResolvedClipShape::Polygon {
                        points: points
                            .iter()
                            .map(|p| [p[0] + dx, p[1] + dy])
                            .collect(),
                        even_odd: *even_odd,
                    }
                }
                ResolvedClipShape::Ellipse { cx, cy, rx, ry } => {
                    ResolvedClipShape::Ellipse {
                        cx: cx + dx,
                        cy: cy + dy,
                        rx: *rx,
                        ry: *ry,
                    }
                }
                ResolvedClipShape::Path { d, even_odd } => ResolvedClipShape::Path {
                    d: d.clone(),
                    even_odd: *even_odd,
                },
            }),
        },
        DisplayItem::PopClip => DisplayItem::PopClip,
        DisplayItem::Caret {
            x,
            y,
            height,
            color,
        } => DisplayItem::Caret {
            x: x + dx,
            y: y + dy,
            height: *height,
            color: *color,
        },
        DisplayItem::SelectionRect {
            x,
            y,
            width,
            height,
            color,
        } => DisplayItem::SelectionRect {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: *color,
        },
        DisplayItem::PushTransform { id: key, matrix } => {
            // The child's matrix is absolute in child page
            // coordinates; composing the frame offset on
            // the left maps it into parent page
            // coordinates. The compositing id is salted
            // so a child update can never patch a parent
            // element's transform (updates from the child
            // are dropped by the driver this stage — the
            // next full list carries the truth).
            let mut matrix = *matrix;
            matrix.e += dx;
            matrix.f += dy;
            DisplayItem::PushTransform {
                id: key ^ 0xF12A_0000_0000_0000,
                matrix,
            }
        }
        DisplayItem::PopTransform => DisplayItem::PopTransform,
        DisplayItem::PushOpacity { id: key, opacity } => DisplayItem::PushOpacity {
            id: key ^ 0xF12A_0000_0000_0000,
            opacity: *opacity,
        },
        DisplayItem::PopOpacity => DisplayItem::PopOpacity,
        DisplayItem::PushFixed | DisplayItem::PopFixed => return None,
        DisplayItem::VectorPath { vertices, bounds } => DisplayItem::VectorPath {
            vertices: vertices
                .iter()
                .map(|v| pluto_paint::path::VectorVertex {
                    position: [v.position[0] + dx, v.position[1] + dy],
                    color: v.color,
                })
                .collect(),
            bounds: [bounds[0] + dx, bounds[1] + dy, bounds[2], bounds[3]],
        },
        DisplayItem::Highlight { .. } | DisplayItem::BackdropFilter { .. } => {
            return None;
        }
        // A nested frame's marker: the child process already
        // spliced its own frames into its list; a marker
        // reaching here names a frame with no live child in
        // that process and paints nothing.
        DisplayItem::FrameMarker { .. } => return None,
    })
}

/// Composite a frame child's display list into the
/// parent list at the iframe box `rect` (page
/// coordinates): a clip to the box, then every child
/// item translated by the box origin with resource ids
/// remapped. Appended at the end of the parent list;
/// production compositing uses
/// [`splice_frame_list_at_marker`] for correct stacking.
/// An empty/degenerate rect composites nothing.
pub fn splice_frame_list(
    parent: &mut DisplayList,
    child: &DisplayList,
    rect: [f32; 4],
    remap: &HashMap<ResourceId, ResourceId>,
) {
    splice_frame_list_at(parent, child, rect, (rect[0], rect[1]), remap)
}

/// Splice with clip rect separate from translation
/// origin: parent device-px clip, child list translated
/// by iframe origin minus child viewport scroll (both
/// already scaled by parent zoom by caller).
pub fn splice_frame_list_at(
    parent: &mut DisplayList,
    child: &DisplayList,
    rect: [f32; 4],
    origin: (f32, f32),
    remap: &HashMap<ResourceId, ResourceId>,
) {
    let [x, y, width, height] = rect;
    if width <= 0.0 || height <= 0.0 { return; }
    parent.bump_generation();
    parent.0.push(DisplayItem::PushClip { x, y, width, height, radii: None, shape: None });
    for item in &child.0 {
        if let Some(translated) = translate_item(item, origin.0, origin.1, remap) {
            parent.0.push(translated);
        }
    }
    parent.0.push(DisplayItem::PopClip);
}

/// Splice at the iframe's paint-order marker: replace
/// `DisplayItem::FrameMarker { id: marker_id }` in the
/// parent list with clip + translated child items + pop,
/// so the frame paints at its stacking position (later
/// siblings over it, earlier content under it) and
/// inherits the marker's enclosing clip/opacity/
/// transform scopes. Returns `false` when no marker is
/// present (hidden / `display:none` iframe, or a stale
/// list): the caller must NOT fall back to appending,
/// or a hidden frame would paint. An empty/degenerate
/// rect still consumes the marker and composites
/// nothing, returning `true`.
pub fn splice_frame_list_at_marker(
    parent: &mut DisplayList,
    child: &DisplayList,
    rect: [f32; 4],
    origin: (f32, f32),
    remap: &HashMap<ResourceId, ResourceId>,
    marker_id: u64,
) -> bool {
    let Some(pos) = parent.0.iter().position(|item| {
        matches!(item, DisplayItem::FrameMarker { id } if *id == marker_id)
    }) else {
        return false;
    };
    let [x, y, width, height] = rect;
    let mut spliced: Vec<DisplayItem> = Vec::new();
    if width > 0.0 && height > 0.0 {
        spliced.push(DisplayItem::PushClip {
            x,
            y,
            width,
            height,
            radii: None,
            shape: None,
        });
        for item in &child.0 {
            if let Some(translated) = translate_item(item, origin.0, origin.1, remap) {
                spliced.push(translated);
            }
        }
        spliced.push(DisplayItem::PopClip);
    }
    parent.bump_generation();
    parent.0.splice(pos..pos + 1, spliced);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_parse_and_gates() {
        let none = SandboxFlags::parse(None);
        assert!(none.scripts_allowed() && none.same_origin_allowed());
        let bare = SandboxFlags::parse(Some(""));
        assert!(bare.present);
        assert!(!bare.scripts_allowed());
        assert!(!bare.same_origin_allowed());
        assert!(!bare.forms_allowed());
        assert!(!bare.popups_allowed());
        assert!(!bare.top_navigation_allowed(true));
        let flags =
            SandboxFlags::parse(Some("allow-scripts allow-same-origin bogus-token"));
        assert!(flags.scripts_allowed() && flags.same_origin_allowed());
        assert!(!flags.forms_allowed());
        let nav = SandboxFlags::parse(Some("allow-top-navigation-by-user-activation"));
        assert!(!nav.top_navigation_allowed(false));
        assert!(nav.top_navigation_allowed(true));
    }

    #[test]
    fn allow_parse_and_permits() {
        let entries = parse_allow(
            "camera 'self' https://pay.example; autoplay; geolocation 'none'; payment *",
        );
        assert!(allow_permits(
            &entries,
            "camera",
            "https://embed.example",
            "https://embed.example",
            "https://frame.example"
        ));
        assert!(allow_permits(
            &entries,
            "camera",
            "https://pay.example",
            "https://embed.example",
            "https://frame.example"
        ));
        assert!(!allow_permits(
            &entries,
            "camera",
            "https://frame.example",
            "https://embed.example",
            "https://frame.example"
        ));
        // Bare feature = 'src'.
        assert!(allow_permits(
            &entries,
            "autoplay",
            "https://frame.example",
            "https://embed.example",
            "https://frame.example"
        ));
        assert!(!allow_permits(
            &entries,
            "geolocation",
            "https://frame.example",
            "https://embed.example",
            "https://frame.example"
        ));
        assert!(allow_permits(
            &entries,
            "payment",
            "https://anything.example",
            "https://embed.example",
            "https://frame.example"
        ));
        // Unmentioned feature is not delegated.
        assert!(!allow_permits(
            &entries,
            "microphone",
            "https://frame.example",
            "https://embed.example",
            "https://frame.example"
        ));
    }

    #[test]
    fn target_origin_rules() {
        assert!(target_origin_allows("*", "https://a.example"));
        assert!(target_origin_allows(
            "https://a.example",
            "https://a.example"
        ));
        assert!(!target_origin_allows(
            "https://b.example",
            "https://a.example"
        ));
        assert!(target_origin_allows("*", "null"));
        assert!(!target_origin_allows("https://a.example", "null"));
    }

    #[test]
    fn framing_xfo_and_ancestors() {
        let ancestors = vec!["https://embed.example".to_string()];
        // No headers: framing open.
        assert!(framing_allowed(&[], "https://frame.example/", &ancestors).is_ok());
        // DENY blocks anyone.
        let deny = vec![("X-Frame-Options".into(), "DENY".into())];
        assert!(framing_allowed(&deny, "https://frame.example/", &ancestors).is_err());
        // SAMEORIGIN: embedder must be same origin, every ancestor.
        let same = vec![("x-frame-options".into(), "SAMEORIGIN".into())];
        assert!(framing_allowed(&same, "https://frame.example/", &ancestors).is_err());
        assert!(framing_allowed(
            &same,
            "https://frame.example/",
            &["https://frame.example".to_string()]
        )
        .is_ok());
        assert!(framing_allowed(
            &same,
            "https://frame.example/",
            &[
                "https://frame.example".to_string(),
                "https://embed.example".to_string()
            ]
        )
        .is_err());
        // frame-ancestors 'self' and explicit origin.
        let csp_self = vec![(
            "Content-Security-Policy".into(),
            "frame-ancestors 'self'".into(),
        )];
        assert!(
            framing_allowed(&csp_self, "https://frame.example/", &ancestors).is_err()
        );
        let csp_embed = vec![(
            "Content-Security-Policy".into(),
            "frame-ancestors https://embed.example".into(),
        )];
        assert!(
            framing_allowed(&csp_embed, "https://frame.example/", &ancestors).is_ok()
        );
        // frame-ancestors supersedes XFO DENY.
        let both = vec![
            ("X-Frame-Options".into(), "DENY".into()),
            (
                "Content-Security-Policy".into(),
                "frame-ancestors https://embed.example".into(),
            ),
        ];
        assert!(framing_allowed(&both, "https://frame.example/", &ancestors).is_ok());
        // Top-level always passes.
        assert!(framing_allowed(&deny, "https://frame.example/", &[]).is_ok());
    }

    #[test]
    fn discover_and_origin_rules() {
        let dom = pluto_html::parse(
            "<body><iframe src='/f.html' width='400' sandbox='allow-scripts'></iframe>\
             <iframe srcdoc='<p>hi</p>' src='/ignored'></iframe><iframe></iframe></body>",
        );
        let frames = discover_frames(&dom, "https://embed.example/dir/page");
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0].source,
            FrameSource::Url("https://embed.example/f.html".to_string())
        );
        assert_eq!(frames[0].initial_size(), (400.0, 150.0));
        assert!(frames[0].sandbox.scripts_allowed());
        assert!(!frames[0].sandbox.same_origin_allowed());
        assert!(matches!(frames[1].source, FrameSource::Srcdoc(_)));
        assert_eq!(frames[2].source, FrameSource::Blank);
        // Origins: sandboxed src is opaque; srcdoc inherits.
        assert_eq!(
            frame_document_origin(
                &frames[0].source,
                "https://embed.example",
                &frames[0].sandbox
            ),
            "null"
        );
        assert_eq!(
            frame_document_origin(
                &frames[1].source,
                "https://embed.example",
                &frames[1].sandbox
            ),
            "https://embed.example"
        );
    }

    #[test]
    fn splice_translates_clips_and_remaps() {
        let mut parent = DisplayList::new();
        let child = DisplayList(
            vec![
                DisplayItem::FillRect {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 150.0,
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                DisplayItem::Image {
                    resource: ResourceId(7),
                    x: 10.0,
                    y: 20.0,
                    width: 30.0,
                    height: 40.0,
                },
                DisplayItem::PushFixed,
                DisplayItem::PopFixed,
            ],
            None,
            0,
        );
        let remap = HashMap::from([(ResourceId(7), ResourceId(99))]);
        splice_frame_list(&mut parent, &child, [50.0, 60.0, 300.0, 150.0], &remap);
        // Clip, fill, image, pop — fixed scope dropped.
        assert_eq!(parent.0.len(), 4);
        assert!(matches!(
            parent.0[0],
            DisplayItem::PushClip { x: 50.0, y: 60.0, .. }
        ));
        assert!(matches!(
            parent.0[2],
            DisplayItem::Image {
                resource: ResourceId(99),
                x: 60.0,
                y: 80.0,
                ..
            }
        ));
        assert!(matches!(parent.0[3], DisplayItem::PopClip));
    }

    #[test]
    fn splice_at_marker_keeps_stacking_order() {
        let fill = |color: [f32; 4]| DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            color,
        };
        let mut parent = DisplayList(
            vec![
                fill([1.0, 0.0, 0.0, 1.0]),
                DisplayItem::FrameMarker { id: 42 },
                fill([0.0, 1.0, 0.0, 1.0]),
            ],
            None,
            0,
        );
        let child = DisplayList(
            vec![
                fill([0.0, 0.0, 1.0, 1.0]),
                // Nested marker with no live child: dropped.
                DisplayItem::FrameMarker { id: 7 },
            ],
            None,
            0,
        );
        let remap = HashMap::new();
        assert!(splice_frame_list_at_marker(
            &mut parent,
            &child,
            [50.0, 60.0, 300.0, 150.0],
            (50.0, 60.0),
            &remap,
            42,
        ));
        // under, clip, child fill (translated), pop, over.
        assert_eq!(parent.0.len(), 5);
        assert!(matches!(parent.0[1], DisplayItem::PushClip { .. }));
        assert!(matches!(
            parent.0[2],
            DisplayItem::FillRect { x: 50.0, y: 60.0, color, .. } if color == [0.0, 0.0, 1.0, 1.0]
        ));
        assert!(matches!(parent.0[3], DisplayItem::PopClip));
        assert!(matches!(
            parent.0[4],
            DisplayItem::FillRect { color, .. } if color == [0.0, 1.0, 0.0, 1.0]
        ));
        // Missing marker: no splice, list untouched.
        let before = parent.clone();
        assert!(!splice_frame_list_at_marker(
            &mut parent,
            &child,
            [0.0, 0.0, 10.0, 10.0],
            (0.0, 0.0),
            &remap,
            99,
        ));
        assert_eq!(parent, before);
    }
}

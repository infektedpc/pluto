//! Inline SVG subtree → shapes → vector triangles or raster
//! bitmap (Stage 15, M7 Phase 2, Rec 3/5/7).
//!
//! [`collect_svg_content`] walks one `<svg>` element's subtree
//! (paths, rects, circles, ellipses, lines, polylines, polygons,
//! groups, nested `<svg>`) into [`SvgShape`]s in user units,
//! resolving `fill` / `stroke` from the computed style (Phase 1
//! folded presentation attributes into the cascade) and
//! `<linearGradient>` / `<radialGradient>` defs by id.
//!
//! Two display routes share this walk:
//! - **Vector** ([`tessellate_svg_shapes`]): lyon tessellates
//!   each shape's fill/stroke to coloured triangles. Only solid
//!   fills and two-stop linear gradients go this way (a two-stop
//!   linear gradient is exact under barycentric interpolation).
//! - **Raster** ([`rasterize_svg_content`]): the same triangles
//!   are filled into an RGBA bitmap by [`crate::raster`] — the
//!   route for radial gradients, multi-stop linear gradients, and
//!   any shape the tessellator refuses. Fixed raster resolution:
//!   the bitmap is the box's used size, re-rastered on resize
//!   (the display list rebuilds then); full-frame only.
//!
//! Record 182 adds `<text>`/`<tspan>` (x/y/dx/dy lists,
//! `text-anchor`, `dominant-baseline`, `textLength`, per-glyph
//! `rotate`, font properties from the computed style) shaped
//! through cosmic-text, and `<clipPath>` (`clipPathUnits`
//! userSpaceOnUse/objectBoundingBox, `clip-rule`, nested clips
//! intersect, `clip-path: url(#id)` + basic shapes on SVG
//! elements). Simple clips ride the display list as `PushClip`
//! polygons; complex clips (union of paths, >32 flattened
//! points, rotated text) force the raster route where the clip
//! is a per-pixel mask — exact either way.
//!
//! Deferred (documented, not silent): `<foreignObject>`
//! content in the raster route (layout paints its boxes — see
//! Rec 10), filters/masks, patterns, SMIL, `<textPath>`,
//! text stroke outlines (a stroke-only text paints in the
//! stroke colour as fill), `<text>` inside `<clipPath>`,
//! `gradient href` inheritance, `spreadMethod` other than `pad`,
//! `stroke-dasharray` (renders solid), `preserveAspectRatio`
//! `slice` alignment is honoured but the overflowing content is
//! clipped to the viewport (correct), external `<use>`
//! (same-document only — Rec 10).
//!
//! Standalone SVG images (`<img src=*.svg>`, CSS
//! `background-image: url(*.svg)`, SVG data URIs — all decoded by
//! [`decode_svg_image`]) have no document cascade, so the walk
//! resolves paint itself when an element has no computed style:
//! presentation attributes, the SVG's own `<style>` element
//! (compound / descendant / child selectors), inline `style=""`,
//! and inheritance from ancestors (`<g fill=...>`, `color` for
//! `currentColor`, group `opacity`, …) — in that cascade order.
//! Without this every shape painted with the initial fill
//! (black), which turned the Wikipedia portal's sister-project
//! logos and wordmark into black rectangles: their white /
//! coloured paths all came out black. Inline `<svg>` in a
//! document keeps using the real cascade's computed styles.

use crate::path::{
    FillRule, PathError, SvgPath, VectorVertex, flatten_path, parse_fill_rule, parse_line_cap,
    parse_line_join, parse_path_data, path_from_circle, path_from_ellipse, path_from_line,
    path_from_points, path_from_rect, tessellate_fill, tessellate_stroke,
};
use crate::raster::{rasterize_coverage, rasterize_triangles_into};
use crate::{DecodedImage, Resource, ResourceId};
use pluto_css::{
    Affine, ClipPath, Gradient, GradientKind, GradientStop, RadialExtent, RadialShape, Value,
};
use pluto_html::{Dom, NodeId as DomId};
use pluto_layout::{
    DisplayKind, DominantBaseline, FontStyle, NodeStyle, Paint, TextAnchor, Visibility,
};
use slotmap::Key as _;
use slotmap::SparseSecondaryMap;
use std::collections::HashMap;

/// Resource-id base for rasterised inline-SVG bitmaps. Ids are
/// deterministic per element (`BASE | slot-index`), never drawn
/// from [`ImageCache`](crate::ImageCache)'s sequential counter
/// (which starts at 1 and would need 2^30 inserts to collide) —
/// so a scroll re-collect names the same id the tab thread
/// already holds, and no `ResourceReady` re-send is needed. The
/// slot index is masked to 24 bits (16.7M nodes per document is
/// not a real bound to hit); a document with more nodes than
/// that would alias ids across elements — accepted, documented.
pub const SVG_BLOB_ID_BASE: u32 = 0x4000_0000;
/// Same, for rasterised CSS radial-gradient backgrounds (a
/// different base so an `<svg>` and a radial background on the
/// same element never share an id).
pub const BG_GRADIENT_BLOB_ID_BASE: u32 = 0x5000_0000;

/// Max rasterised SVG pixels (~16.7 Mpx): one 4K bitmap is
/// ~33 MB of RGBA, which fits a single 64 MiB IPC frame; anything
/// larger is refused and the SVG paints through the vector path
/// (or nothing, if it needs the rasteriser — the same refusal as
/// an oversize decoded image).
/// The largest raster bitmap, in pixels: (64 MiB - 4 KiB) / 4
/// bytes per pixel. The 64 MiB is the IPC frame cap
/// (`transport::MAX_FRAME_BYTES`) and the 4 KiB is the
/// `ResourceReady` frame overhead
/// (`ImageStore::FRAME_OVERHEAD_BYTES`) — so every bitmap this
/// layer produces fits in one `ResourceReady` frame, and the tab
/// thread never has to refuse a Blob the list already names.
pub const MAX_RASTER_PIXELS: usize = 16_776_192;

/// Deterministic blob id for an inline `<svg>` element.
pub fn svg_blob_id(id: DomId) -> ResourceId {
    ResourceId(SVG_BLOB_ID_BASE | (id.data().as_ffi() as u32 & 0x00FF_FFFF))
}

/// Deterministic blob id for a CSS radial-gradient background.
pub fn bg_gradient_blob_id(id: DomId) -> ResourceId {
    ResourceId(BG_GRADIENT_BLOB_ID_BASE | (id.data().as_ffi() as u32 & 0x00FF_FFFF))
}

/// A length in an SVG gradient definition: a fraction (of the
/// bounding box, or of the viewport when `userSpaceOnUse`) or an
/// absolute user-space value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgLength {
    Fraction(f32),
    User(f32),
}

/// Which coordinate system an SVG gradient is defined in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientUnits {
    ObjectBoundingBox,
    UserSpaceOnUse,
}

/// The geometry of an SVG gradient definition.
#[derive(Debug, Clone, PartialEq)]
pub enum GradientDefKind {
    Linear {
        x1: SvgLength,
        y1: SvgLength,
        x2: SvgLength,
        y2: SvgLength,
    },
    Radial {
        cx: SvgLength,
        cy: SvgLength,
        r: SvgLength,
    },
}

/// One parsed `<linearGradient>` / `<radialGradient>` element:
/// geometry + stops + `gradientTransform`. `spreadMethod` other
/// than `pad` is treated as `pad` (documented). A gradient
/// referencing another via `href` is not resolved (deferred) —
/// a def with no stops of its own paints nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientDef {
    pub kind: GradientDefKind,
    pub units: GradientUnits,
    pub transform: Affine,
    pub stops: Vec<GradientStop>,
}

/// A resolved SVG paint: none, a solid colour (straight-alpha
/// RGBA floats), or a gradient definition.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgPaint {
    None,
    Solid([f32; 4]),
    Gradient(GradientDef),
}

/// One paintable SVG shape, in user units (the viewBox transform
/// is applied by the emitter, not here — so the same shapes feed
/// the vector path and the rasteriser unchanged).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgShape {
    pub path: SvgPath,
    pub fill: SvgPaint,
    pub stroke: SvgPaint,
    /// `opacity` x `fill-opacity` (1.0 when unset): applied to
    /// gradient fills at tessellation time (solid fills bake it
    /// into their colour in [`resolve_paint`]).
    pub fill_opacity: f32,
    /// `opacity` x `stroke-opacity`, same for strokes.
    pub stroke_opacity: f32,
    pub stroke_width: f32,
    pub fill_rule: FillRule,
    pub cap: lyon::tessellation::LineCap,
    pub join: lyon::tessellation::LineJoin,
    pub miter_limit: f32,
    /// Clip levels (record 182): each level is a union of
    /// paths, levels intersect. Empty = unclipped.
    pub clips: Vec<SvgClip>,
    /// Document-order index across shapes+texts (paint order).
    pub order: usize,
}

/// One clip level (record 182): the union of its paths, each
/// with its own `clip-rule`. An empty path list clips to
/// nothing (an empty `<clipPath>`). Paths are in the same user
/// units as the shapes they clip.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgClip {
    pub paths: Vec<(SvgPath, FillRule)>,
}

impl SvgClip {
    /// Union bounds `[x, y, w, h]`, or `None` when empty.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let mut out: Option<[f32; 4]> = None;
        for (path, _) in &self.paths {
            if let Some(b) = path.bounds() {
                out = Some(match out {
                    None => b,
                    Some(o) => {
                        let x = o[0].min(b[0]);
                        let y = o[1].min(b[1]);
                        let x2 = (o[0] + o[2]).max(b[0] + b[2]);
                        let y2 = (o[1] + o[3]).max(b[1] + b[3]);
                        [x, y, x2 - x, y2 - y]
                    }
                });
            }
        }
        out
    }

    /// Point-in-clip test (user units): inside any path under
    /// its fill rule. Flattened-polygon ray/winding test — the
    /// raster mask and `getBBox`-adjacent checks share it.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.paths.iter().any(|(path, rule)| {
            let pts = flatten_path(path);
            point_in_polygon([x, y], &pts, *rule == FillRule::EvenOdd)
        })
    }

    /// True when this level can ride a display-list `PushClip`
    /// polygon exactly: one path flattening to 3..=32 points
    /// (the renderer's clip slot), or the empty clip.
    pub fn pushclip_polygon(&self) -> Option<Option<(Vec<[f32; 2]>, bool)>> {
        if self.paths.is_empty() {
            return Some(None);
        }
        if self.paths.len() != 1 {
            return None;
        }
        let (path, rule) = &self.paths[0];
        let pts = flatten_path(path);
        if pts.len() < 3 || pts.len() > 32 {
            return None;
        }
        Some(Some((pts, *rule == FillRule::EvenOdd)))
    }
}

/// Ray-crossing / winding point-in-polygon (record 182).
/// Subpaths are concatenated by `flatten_path`; the closing
/// edge of each subpath is implicit in the wrap — for disjoint
/// subpaths the connector edge can misclassify points between
/// them under nonzero, the same approximation the CSS
/// `clip-path: path()` flattening already ships (record 113).
pub fn point_in_polygon(p: [f32; 2], pts: &[[f32; 2]], even_odd: bool) -> bool {
    if pts.len() < 3 {
        return false;
    }
    let mut winding: i32 = 0;
    let mut crossings: i32 = 0;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        if (a[1] <= p[1]) != (b[1] <= p[1]) {
            let t = (p[1] - a[1]) / (b[1] - a[1]);
            let x = a[0] + t * (b[0] - a[0]);
            if x > p[0] {
                crossings += 1;
                winding += if b[1] > a[1] { 1 } else { -1 };
            }
        }
    }
    if even_odd { crossings % 2 == 1 } else { winding != 0 }
}

/// True when every clip level of an item can ride `PushClip`
/// polygons (record 182); otherwise the raster route masks it.
pub fn clips_pushclip_ok(clips: &[SvgClip]) -> bool {
    clips.iter().all(|c| c.pushclip_polygon().is_some())
}

/// One shaped glyph of an SVG text run (record 182), offsets
/// in user units from the run's baseline start (pre-anchor).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgTextGlyph {
    pub key: cosmic_text::CacheKey,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    /// Per-glyph `rotate` in degrees (0 = none).
    pub rotate: f32,
}

/// One SVG `<text>`/`<tspan>` run (record 182): a contiguous
/// segment shaped as one cosmic-text buffer. `x`/`y` are the
/// baseline start in user units BEFORE the anchor shift;
/// `chunk_width`/`chunk_start` locate the run inside its
/// anchor chunk (a chunk starts at an absolute `x`).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgTextRun {
    pub text: String,
    pub dom: DomId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub chunk_start: f32,
    pub chunk_width: f32,
    pub anchor: TextAnchor,
    pub font_size: f32,
    pub fill: SvgPaint,
    pub fill_opacity: f32,
    pub glyphs: Vec<SvgTextGlyph>,
    /// Group/element transform (user units); glyph positions
    /// map through it, font size already includes its scale.
    pub transform: Affine,
    pub clips: Vec<SvgClip>,
    pub order: usize,
}

impl SvgTextRun {
    /// The anchor shift for this run's chunk, in user units.
    pub fn anchor_shift(&self) -> f32 {
        match self.anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -self.chunk_width / 2.0,
            TextAnchor::End => -self.chunk_width,
        }
    }
    /// Baseline start after the anchor shift.
    pub fn anchored_x(&self) -> f32 {
        self.x + self.anchor_shift()
    }
    /// True when any glyph carries a rotation or the transform
    /// rotates/skews — the raster route draws those exactly.
    pub fn rotated(&self) -> bool {
        self.transform.b.abs() > 1e-6
            || self.transform.c.abs() > 1e-6
            || self.glyphs.iter().any(|g| g.rotate != 0.0)
    }
}

/// The collected content of one `<svg>` subtree: its shapes in
/// document order, plus the svg viewport size (the box's used
/// size — the basis for `userSpaceOnUse` percentages).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgContent {
    pub shapes: Vec<SvgShape>,
    /// `<text>` runs in document order (record 182); merged
    /// with `shapes` by `order` at paint time.
    pub texts: Vec<SvgTextRun>,
    pub viewport: (f32, f32),
    /// `<svg><image>` elements, in document order (user units):
    /// the display list resolves each `href` to a resource id
    /// through the image map the tab thread built (Stage 11
    /// gates already fetched + decoded them — Rec 10). Empty
    /// when the svg has no `<image>` children.
    pub images: Vec<SvgImage>,
}

/// One `<svg><image>` element: its rect (user units) and the
/// `href` / `xlink:href` as written (unresolved — the caller
/// resolves it against the document base, like `<img>`).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgImage {
    pub dom: DomId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub href: String,
    pub clips: Vec<SvgClip>,
    /// Document-order index across shapes+texts+images.
    pub order: usize,
}

/// Parse one SVG number-or-percentage attribute: `50%` is a
/// fraction of `basis`, a bare number is itself. `None` when the
/// value does not parse.
fn attr_number(value: &str, basis: f32) -> Option<f32> {
    let s = value.trim();
    if let Some(num) = s.strip_suffix('%') {
        num.trim().parse::<f32>().ok().map(|v| v / 100.0 * basis)
    } else {
        s.parse::<f32>().ok()
    }
}

/// Read a numeric attribute (`cx`, `width`, ...) as an `f32`,
/// defaulting to `default`. Percentages resolve against `basis`.
fn attr_f32(dom: &Dom, id: DomId, name: &str, default: f32, basis: f32) -> f32 {
    dom.attr(id, name)
        .and_then(|v| attr_number(v, basis))
        .unwrap_or(default)
}

/// Parse a gradient coordinate (`x1`, `r`, ...): a `%` is a
/// fraction; a bare number is a fraction in `objectBoundingBox`
/// mode and a user-space value in `userSpaceOnUse` mode.
fn parse_gradient_length(value: &str, units: GradientUnits) -> Option<SvgLength> {
    let s = value.trim();
    if let Some(num) = s.strip_suffix('%') {
        num.trim()
            .parse::<f32>()
            .ok()
            .map(|v| SvgLength::Fraction(v / 100.0))
    } else {
        s.parse::<f32>().ok().map(|v| match units {
            GradientUnits::ObjectBoundingBox => SvgLength::Fraction(v),
            GradientUnits::UserSpaceOnUse => SvgLength::User(v),
        })
    }
}

/// Parse a `viewBox` attribute (`min-x min-y width height`).
pub fn parse_view_box(value: &str) -> Option<[f32; 4]> {
    let mut nums = Vec::with_capacity(4);
    for tok in value.split(|c: char| c.is_whitespace() || c == ',') {
        if tok.is_empty() {
            continue;
        }
        nums.push(tok.parse::<f32>().ok()?);
    }
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

/// The user-space → box-pixel transform for an `<svg>` viewport:
/// `viewBox` + `preserveAspectRatio` (`xMidYMid meet` by
/// default). `None` viewBox (or a degenerate one) is the identity
/// — user units are pixels. Pure.
pub fn view_box_transform(
    box_w: f32,
    box_h: f32,
    view_box: Option<[f32; 4]>,
    preserve: Option<&str>,
) -> Affine {
    let Some([min_x, min_y, vb_w, vb_h]) = view_box else {
        return Affine::identity();
    };
    if vb_w <= 0.0 || vb_h <= 0.0 || box_w <= 0.0 || box_h <= 0.0 {
        return Affine::identity();
    }
    let (align, mode) = match preserve {
        Some(p) => {
            let mut parts = p.split_whitespace();
            (parts.next().unwrap_or("xMidYMid"), parts.next().unwrap_or("meet"))
        }
        None => ("xMidYMid", "meet"),
    };
    if align.eq_ignore_ascii_case("none") {
        let sx = box_w / vb_w;
        let sy = box_h / vb_h;
        return Affine {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: -min_x * sx,
            f: -min_y * sy,
        };
    }
    let s = if mode.eq_ignore_ascii_case("slice") {
        (box_w / vb_w).max(box_h / vb_h)
    } else {
        (box_w / vb_w).min(box_h / vb_h)
    };
    let align_x = if align.starts_with("xMin") {
        0.0
    } else if align.starts_with("xMax") {
        1.0
    } else {
        0.5
    };
    let align_y = if align.contains("YMin") {
        0.0
    } else if align.contains("YMax") {
        1.0
    } else {
        0.5
    };
    Affine {
        a: s,
        b: 0.0,
        c: 0.0,
        d: s,
        e: align_x * (box_w - vb_w * s) - min_x * s,
        f: align_y * (box_h - vb_h * s) - min_y * s,
    }
}

/// Invert a 2D affine, or `None` when it is singular (a
/// zero-scale gradient transform falls back to the identity at
/// the call site).
pub fn affine_inverse(m: Affine) -> Option<Affine> {
    let det = m.a * m.d - m.b * m.c;
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    Some(Affine {
        a: m.d / det,
        b: -m.b / det,
        c: -m.c / det,
        d: m.a / det,
        e: (m.c * m.f - m.d * m.e) / det,
        f: (m.b * m.e - m.a * m.f) / det,
    })
}

/// Parse an SVG `transform` attribute (`translate()`,
/// `scale()`, `rotate()`, `skewX()`, `skewY()`, `matrix()`) into
/// one [`Affine`]. Functions apply left-to-right (each one in
/// the coordinate system the previous ones established). An
/// unparseable list is the identity (never an error — a bad
/// transform must not take the whole icon down).
pub fn parse_svg_transform(value: &str) -> Affine {
    let bytes = value.as_bytes();
    let mut pos = 0usize;
    let mut acc = Affine::identity();
    while pos < bytes.len() {
        while pos < bytes.len() && !(bytes[pos] as char).is_ascii_alphabetic() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let start = pos;
        while pos < bytes.len() && (bytes[pos] as char).is_ascii_alphabetic() {
            pos += 1;
        }
        let name = &value[start..pos];
        while pos < bytes.len() && (bytes[pos] as char).is_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'(' {
            break;
        }
        pos += 1;
        let mut nums = Vec::new();
        let mut cur = String::new();
        while pos < bytes.len() && bytes[pos] != b')' {
            let c = bytes[pos] as char;
            if c == ',' || c.is_whitespace() {
                if !cur.is_empty() {
                    if let Ok(v) = cur.parse::<f32>() {
                        nums.push(v);
                    }
                    cur.clear();
                }
            } else {
                cur.push(c);
            }
            pos += 1;
        }
        if !cur.is_empty()
            && let Ok(v) = cur.parse::<f32>() {
                nums.push(v);
            }
        if pos < bytes.len() {
            pos += 1; // ')'
        }
        let f = match name {
            "matrix" if nums.len() == 6 => Some(Affine {
                a: nums[0],
                b: nums[1],
                c: nums[2],
                d: nums[3],
                e: nums[4],
                f: nums[5],
            }),
            "translate" => match nums.len() {
                1 => Some(Affine::translate(nums[0], 0.0)),
                2 => Some(Affine::translate(nums[0], nums[1])),
                _ => None,
            },
            "scale" => match nums.len() {
                1 => Some(Affine::scale(nums[0], nums[0])),
                2 => Some(Affine::scale(nums[0], nums[1])),
                _ => None,
            },
            "rotate" => match nums.len() {
                1 => Some(Affine::rotate(nums[0])),
                3 => Some(
                    Affine::translate(-nums[1], -nums[2])
                        .then(Affine::rotate(nums[0]))
                        .then(Affine::translate(nums[1], nums[2])),
                ),
                _ => None,
            },
            "skewX" if nums.len() == 1 => Some(Affine::skew_x(nums[0])),
            "skewY" if nums.len() == 1 => Some(Affine::skew_y(nums[0])),
            _ => None,
        };
        if let Some(f) = f {
            // `f.then(acc)`: the new function applies in the
            // coordinate system `acc` already established — the
            // SVG left-to-right order.
            acc = f.then(acc);
        }
    }
    acc
}

/// The colour at parameter `t` over a stop list (same algorithm
/// as [`pluto_css::Gradient::color_at`], over a bare slice).
/// Stops are clamped to the ends outside 0..=1; between stops the
/// colour interpolates linearly. Pure. Stop colors resolve
/// through [`pluto_css::value_to_rgba`] (record 114: stops hold
/// parsed `Value`s); an unresolvable stop reads transparent.
pub fn gradient_stops_color_at(stops: &[GradientStop], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    if stops.is_empty() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let at = |s: &GradientStop| {
        let (r, g, b, a) = pluto_css::value_to_rgba(&s.color)
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        [r, g, b, a]
    };
    if stops.len() == 1 || t <= stops[0].offset {
        return at(&stops[0]);
    }
    let last = stops.len() - 1;
    if t >= stops[last].offset {
        return at(&stops[last]);
    }
    for w in stops.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if t >= a.offset && t <= b.offset {
            let span = (b.offset - a.offset).max(f32::EPSILON);
            let f = (t - a.offset) / span;
            let ca = at(a);
            let cb = at(b);
            return [
                ca[0] + (cb[0] - ca[0]) * f,
                ca[1] + (cb[1] - ca[1]) * f,
                ca[2] + (cb[2] - ca[2]) * f,
                ca[3] + (cb[3] - ca[3]) * f,
            ];
        }
    }
    at(&stops[last])
}

/// Resolve a gradient length against a bounding box (for
/// `objectBoundingBox`) or the viewport (for `userSpaceOnUse`):
/// a fraction resolves against `object_min`/`object_size` in the
/// first case and against 0/`viewport_size` in the second; a user
/// value is itself.
fn resolve_gradient_length(
    len: SvgLength,
    units: GradientUnits,
    object_min: f32,
    object_size: f32,
    viewport_size: f32,
) -> f32 {
    match (len, units) {
        (SvgLength::Fraction(f), GradientUnits::ObjectBoundingBox) => object_min + f * object_size,
        (SvgLength::Fraction(f), GradientUnits::UserSpaceOnUse) => f * viewport_size,
        (SvgLength::User(u), _) => u,
    }
}

/// The colour of an SVG gradient at user-space point `p`, for a
/// shape whose bounding box (user units) is `bbox` and whose svg
/// viewport is `viewport`. `opacity` (the shape's fill/stroke
/// opacity product) scales the alpha. `gradientTransform` is
/// honoured (in the gradient's own space: normalised bbox space
/// for `objectBoundingBox`, user space for `userSpaceOnUse`).
/// Pure.
pub fn svg_gradient_color(
    def: &GradientDef,
    bbox: [f32; 4],
    viewport: (f32, f32),
    opacity: f32,
    p: [f32; 2],
) -> [f32; 4] {
    let inv = affine_inverse(def.transform).unwrap_or_else(Affine::identity);
    let t = match &def.kind {
        GradientDefKind::Linear { x1, y1, x2, y2 } => {
            let (p1, p2, pg) = match def.units {
                GradientUnits::ObjectBoundingBox => {
                    // gradientTransform lives in normalised bbox
                    // space: normalise the point first, then
                    // invert the transform, then measure against
                    // the (fraction) endpoints.
                    let pn = if bbox[2] > 0.0 && bbox[3] > 0.0 {
                        (
                            (p[0] - bbox[0]) / bbox[2],
                            (p[1] - bbox[1]) / bbox[3],
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    let pg = inv.apply(pn.0, pn.1);
                    let f1 = match *x1 {
                        SvgLength::Fraction(f) => f,
                        SvgLength::User(u) => u,
                    };
                    let f1y = match *y1 {
                        SvgLength::Fraction(f) => f,
                        SvgLength::User(u) => u,
                    };
                    let f2 = match *x2 {
                        SvgLength::Fraction(f) => f,
                        SvgLength::User(u) => u,
                    };
                    let f2y = match *y2 {
                        SvgLength::Fraction(f) => f,
                        SvgLength::User(u) => u,
                    };
                    ((f1, f1y), (f2, f2y), pg)
                }
                GradientUnits::UserSpaceOnUse => {
                    let p1 = (
                        resolve_gradient_length(*x1, def.units, 0.0, 0.0, viewport.0),
                        resolve_gradient_length(*y1, def.units, 0.0, 0.0, viewport.1),
                    );
                    let p2 = (
                        resolve_gradient_length(*x2, def.units, 0.0, 0.0, viewport.0),
                        resolve_gradient_length(*y2, def.units, 0.0, 0.0, viewport.1),
                    );
                    let pg = inv.apply(p[0], p[1]);
                    (p1, p2, pg)
                }
            };
            let dx = p2.0 - p1.0;
            let dy = p2.1 - p1.1;
            let len2 = dx * dx + dy * dy;
            if len2 <= 0.0 {
                0.0
            } else {
                ((pg.0 - p1.0) * dx + (pg.1 - p1.1) * dy) / len2
            }
        }
        GradientDefKind::Radial { cx, cy, r } => {
            let (c, pg, radius) = match def.units {
                GradientUnits::ObjectBoundingBox => {
                    let cf = |l: SvgLength| match l {
                        SvgLength::Fraction(f) => f,
                        SvgLength::User(u) => u,
                    };
                    let pn = if bbox[2] > 0.0 && bbox[3] > 0.0 {
                        (
                            (p[0] - bbox[0]) / bbox[2],
                            (p[1] - bbox[1]) / bbox[3],
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    let pg = inv.apply(pn.0, pn.1);
                    ((cf(*cx), cf(*cy)), pg, cf(*r))
                }
                GradientUnits::UserSpaceOnUse => {
                    let c = (
                        resolve_gradient_length(*cx, def.units, 0.0, 0.0, viewport.0),
                        resolve_gradient_length(*cy, def.units, 0.0, 0.0, viewport.1),
                    );
                    let radius = match *r {
                        SvgLength::Fraction(f) => {
                            // A % radius in userSpaceOnUse is a
                            // fraction of the viewport's normalised
                            // diagonal.
                            f * ((viewport.0 * viewport.0 + viewport.1 * viewport.1) / 2.0)
                                .sqrt()
                        }
                        SvgLength::User(u) => u,
                    };
                    (c, inv.apply(p[0], p[1]), radius)
                }
            };
            if radius <= 0.0 {
                0.0
            } else {
                let dx = pg.0 - c.0;
                let dy = pg.1 - c.1;
                (dx * dx + dy * dy).sqrt() / radius
            }
        }
    };
    let mut color = gradient_stops_color_at(&def.stops, t);
    color[3] *= opacity.clamp(0.0, 1.0);
    color
}

/// Parse one `<linearGradient>` / `<radialGradient>` element
/// into a [`GradientDef`]. Stops come from its `<stop>` children
/// (`offset`, `stop-color` attribute or computed `stop-color`,
/// `stop-opacity`); a def with no stops is `None`.
fn parse_gradient_def(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    sheet: &pluto_css::Stylesheet,
) -> Option<GradientDef> {
    parse_gradient_def_depth(dom, id, styles, sheet, 0)
}

fn parse_gradient_def_depth(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    sheet: &pluto_css::Stylesheet,
    depth: usize,
) -> Option<GradientDef> {
    let tag = dom.tag(id)?;
    let units = match dom.attr(id, "gradientUnits") {
        Some(u) if u.trim() == "userSpaceOnUse" => GradientUnits::UserSpaceOnUse,
        _ => GradientUnits::ObjectBoundingBox,
    };
    let transform = dom
        .attr(id, "gradientTransform")
        .map(parse_svg_transform)
        .unwrap_or_else(Affine::identity);
    let gl = |name: &str| dom.attr(id, name).and_then(|v| parse_gradient_length(v, units));
    let kind = match tag {
        "linearGradient" => GradientDefKind::Linear {
            x1: gl("x1").unwrap_or(SvgLength::Fraction(0.0)),
            y1: gl("y1").unwrap_or(SvgLength::Fraction(0.0)),
            x2: gl("x2").unwrap_or(SvgLength::Fraction(1.0)),
            y2: gl("y2").unwrap_or(SvgLength::Fraction(0.0)),
        },
        "radialGradient" => GradientDefKind::Radial {
            cx: gl("cx").unwrap_or(SvgLength::Fraction(0.5)),
            cy: gl("cy").unwrap_or(SvgLength::Fraction(0.5)),
            r: gl("r").unwrap_or(SvgLength::Fraction(0.5)),
        },
        _ => return None,
    };
    let mut stops: Vec<GradientStop> = Vec::new();
    for &child in dom.children(id) {
        if dom.tag(child) != Some("stop") {
            continue;
        }
        let offset = dom
            .attr(child, "offset")
            .and_then(|v| {
                let s = v.trim();
                if let Some(num) = s.strip_suffix('%') {
                    num.trim().parse::<f32>().ok().map(|n| n / 100.0)
                } else {
                    s.parse::<f32>().ok()
                }
            })
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        // `stop-color` / `stop-opacity`: with a computed style
        // the document cascade already resolved them; standalone
        // they come from the presentation attribute, the SVG's
        // `<style>` rules, or inline `style="stop-color:…"` (the
        // form Inkscape / Adobe exports use) via the mini-cascade.
        let (color, opacity) = if let Some(ns) = styles.get(child) {
            let c = ns.computed.stop_color;
            (
                [c[0], c[1], c[2], 255],
                standalone_decl_value(dom, child, "stop-opacity").unwrap_or(1.0),
            )
        } else {
            let mut color = [0, 0, 0, 255];
            let mut opacity = 1.0f32;
            for (property, value) in standalone_decls(dom, child, sheet) {
                match property.as_str() {
                    "stop-color" => {
                        if let Some((Paint::Color(rgb), alpha)) = value_paint(&value) {
                            color = [rgb[0], rgb[1], rgb[2], (alpha * 255.0) as u8];
                        }
                    }
                    "stop-opacity" => {
                        if let Some(n) = value_number(&value) {
                            opacity = n;
                        }
                    }
                    _ => {}
                }
            }
            (color, opacity)
        };
        let opacity = opacity.clamp(0.0, 1.0);
        stops.push(GradientStop {
            offset,
            // Record 114: stop colors are parsed `Value`s now;
            // SVG stops are concrete by construction (the alpha
            // folds `stop-opacity` in here, over the color's own
            // alpha).
            color: Value::ColorA(
                color[0],
                color[1],
                color[2],
                (color[3] as f32 / 255.0) * opacity,
            ),
        });
    }
    if stops.is_empty() {
        // `<linearGradient href="#other">` with no stops of its
        // own inherits the referenced gradient's stops (and its
        // transform when it sets none) — the sprite-sheet form.
        if depth < 8
            && let Some(frag) = svg_href(dom, id)
                .and_then(|h| h.strip_prefix('#').map(str::to_string))
            && let Some(target) = find_element_by_id(dom, &frag)
            && target != id
            && let Some(mut def) =
                parse_gradient_def_depth(dom, target, styles, sheet, depth + 1)
        {
            def.kind = kind;
            def.units = units;
            if dom.attr(id, "gradientTransform").is_some() {
                def.transform = transform;
            }
            return Some(def);
        }
        return None;
    }
    stops.sort_by(|a, b| a.offset.partial_cmp(&b.offset).unwrap_or(std::cmp::Ordering::Equal));
    Some(GradientDef {
        kind,
        units,
        transform,
        stops,
    })
}

/// Parse a CSS colour spelling (`#rgb`, `#rrggbb`, `red`, ...) as
/// used in `stop-color` / presentation attributes. Only the
/// spellings the style layer already understands are supported
/// here (hex + named colours via [`pluto_css::parse_value`]);
/// anything else is `None` and the caller falls back.
fn parse_css_color(value: &str) -> Option<[u8; 4]> {
    match pluto_css::parse_value(value) {
        pluto_css::Value::Color(r, g, b) => Some([r, g, b, 255]),
        pluto_css::Value::ColorA(r, g, b, a) => {
            Some([r, g, b, (a.clamp(0.0, 1.0) * 255.0) as u8])
        }
        _ => None,
    }
}

/// Apply an affine to every point of a path (group / element
/// `transform` attributes compose in user space).
fn transform_path(path: &SvgPath, m: Affine) -> SvgPath {
    use crate::path::PathSeg;
    let mut out = SvgPath::new();
    let pt = |p: [f32; 2]| -> [f32; 2] {
        let (x, y) = m.apply(p[0], p[1]);
        [x, y]
    };
    for seg in &path.segments {
        match *seg {
            PathSeg::MoveTo(p) => out.move_to(pt(p)),
            PathSeg::LineTo(p) => out.line_to(pt(p)),
            PathSeg::QuadTo(c, p) => out.quad_to(pt(c), pt(p)),
            PathSeg::CubicTo(c1, c2, p) => out.cubic_to(pt(c1), pt(c2), pt(p)),
            PathSeg::Close => out.close(),
        }
    }
    out
}

/// Resolve one `fill` / `stroke` computed paint to an
/// [`SvgPaint`], given the gradient defs. `opacity` is the
/// element's `opacity` × `fill-opacity` / `stroke-opacity`
/// product (already resolved by the caller).
fn resolve_paint(
    paint: &Paint,
    style_color: [u8; 3],
    opacity: f32,
    gradients: &HashMap<String, GradientDef>,
) -> SvgPaint {
    match paint {
        Paint::None => SvgPaint::None,
        Paint::Color(rgb) => SvgPaint::Solid([
            rgb[0] as f32 / 255.0,
            rgb[1] as f32 / 255.0,
            rgb[2] as f32 / 255.0,
            opacity.clamp(0.0, 1.0),
        ]),
        Paint::CurrentColor => SvgPaint::Solid([
            style_color[0] as f32 / 255.0,
            style_color[1] as f32 / 255.0,
            style_color[2] as f32 / 255.0,
            opacity.clamp(0.0, 1.0),
        ]),
        Paint::Url(url) => {
            let id = url.trim().strip_prefix('#').unwrap_or(url.as_str());
            match gradients.get(id) {
                Some(def) => SvgPaint::Gradient(def.clone()),
                None => SvgPaint::None,
            }
        }
    }
}


/// Inherited / resolved paint state for one SVG element: the
/// values the shape and text walks paint with. For inline SVG
/// these come from the computed style; for a standalone SVG
/// image (no document cascade — see the module docs) they are
/// resolved here from presentation attributes, the SVG's own
/// `<style>` element, inline `style=""`, and inheritance.
#[derive(Debug, Clone)]
struct SvgInherited {
    fill: Paint,
    stroke: Paint,
    /// Alpha carried by a `fill: rgba(...)` / `#rrggbbaa` value
    /// itself (`Paint` has no alpha channel); multiplies
    /// `fill_opacity` at paint time.
    fill_alpha: f32,
    stroke_alpha: f32,
    stroke_width: f32,
    /// The element's `color` — what `currentColor` resolves to.
    color: [u8; 3],
    fill_opacity: f32,
    stroke_opacity: f32,
    /// Accumulated `opacity` product from the root down to (and
    /// including) this element. Group opacity is really
    /// offscreen compositing; the per-shape product differs only
    /// where translucent siblings overlap (documented).
    opacity: f32,
    display_none: bool,
    visibility_hidden: bool,
    fill_rule_evenodd: bool,
    cap: lyon::tessellation::LineCap,
    join: lyon::tessellation::LineJoin,
    miter_limit: f32,
    font_size: f32,
    font_family: String,
    bold: bool,
    italic: bool,
    letter_spacing: f32,
    anchor: TextAnchor,
    baseline: DominantBaseline,
    /// True inside a `<use>` clone: inheritance there flows
    /// from the `<use>` element, not the target's document
    /// ancestors, so a computed style that merely carries the
    /// inherited/initial value must not override the use's
    /// paint (the sprite-icon `fill` on `<use>` pattern).
    from_use: bool,
}

impl Default for SvgInherited {
    fn default() -> Self {
        Self {
            // SVG initial values: fill black, stroke none.
            fill: Paint::Color([0, 0, 0]),
            stroke: Paint::None,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            stroke_width: 1.0,
            color: [0, 0, 0],
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            display_none: false,
            visibility_hidden: false,
            fill_rule_evenodd: false,
            cap: lyon::tessellation::LineCap::Butt,
            join: lyon::tessellation::LineJoin::Miter,
            miter_limit: 4.0,
            font_size: 16.0,
            font_family: "sans-serif".to_string(),
            bold: false,
            italic: false,
            letter_spacing: 0.0,
            anchor: TextAnchor::Start,
            baseline: DominantBaseline::Auto,
            from_use: false,
        }
    }
}

/// A bare number / percentage / px length from a CSS value
/// (`opacity: .5`, `fill-opacity: 50%`, `stroke-width: 2px`).
/// Percentages come back as fractions.
fn value_number(value: &Value) -> Option<f32> {
    match value {
        Value::Length(v) => Some(*v),
        Value::Percentage(v) => Some(v / 100.0),
        Value::Raw(raw) | Value::Keyword(raw) => {
            let raw = raw.trim();
            raw.parse::<f32>()
                .ok()
                .or_else(|| raw.strip_suffix('%')?.trim().parse::<f32>().ok().map(|v| v / 100.0))
                .or_else(|| raw.strip_suffix("px")?.trim().parse::<f32>().ok())
        }
        _ => None,
    }
}

/// A `fill` / `stroke` CSS value as a [`Paint`] plus the alpha
/// the value itself carries. `url(#id) <fallback>` keeps the
/// paint-server reference (the fallback only paints when the
/// reference is invalid, which `resolve_paint` already turns
/// into no paint — a documented gap).
fn value_paint(value: &Value) -> Option<(Paint, f32)> {
    match value {
        Value::Color(r, g, b) => Some((Paint::Color([*r, *g, *b]), 1.0)),
        Value::ColorA(r, g, b, a) => Some((Paint::Color([*r, *g, *b]), a.clamp(0.0, 1.0))),
        Value::Url(url) => Some((Paint::Url(url.clone()), 1.0)),
        Value::Keyword(k) if k.eq_ignore_ascii_case("none") => Some((Paint::None, 1.0)),
        Value::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
            Some((Paint::CurrentColor, 1.0))
        }
        Value::Keyword(k) if k.eq_ignore_ascii_case("transparent") => {
            Some((Paint::Color([0, 0, 0]), 0.0))
        }
        Value::Raw(raw) => {
            let raw = raw.trim();
            if let Some(rest) = raw.strip_prefix("url(")
                && let Some(end) = rest.find(')')
            {
                let url = rest[..end].trim().trim_matches(['"', '\'']);
                return Some((Paint::Url(url.to_string()), 1.0));
            }
            parse_css_color(raw).map(|c| {
                (
                    Paint::Color([c[0], c[1], c[2]]),
                    c[3] as f32 / 255.0,
                )
            })
        }
        _ => None,
    }
}

/// Apply one declaration to the resolved state. `parent` is the
/// inherited state (for `inherit` / relative font sizes);
/// `own_opacity` collects this element's own `opacity` (the
/// accumulated product is finished by the caller, so a later
/// cascade winner replaces rather than multiplies).
fn apply_svg_decl(
    state: &mut SvgInherited,
    parent: &SvgInherited,
    own_opacity: &mut f32,
    property: &str,
    value: &Value,
) {
    let keyword = match value {
        Value::Keyword(k) => Some(k.to_ascii_lowercase()),
        Value::Raw(r) => Some(r.trim().to_ascii_lowercase()),
        _ => None,
    };
    match property {
        "fill" => {
            if keyword.as_deref() == Some("inherit") {
                state.fill = parent.fill.clone();
                state.fill_alpha = parent.fill_alpha;
            } else if let Some((paint, alpha)) = value_paint(value) {
                state.fill = paint;
                state.fill_alpha = alpha;
            }
        }
        "stroke" => {
            if keyword.as_deref() == Some("inherit") {
                state.stroke = parent.stroke.clone();
                state.stroke_alpha = parent.stroke_alpha;
            } else if let Some((paint, alpha)) = value_paint(value) {
                state.stroke = paint;
                state.stroke_alpha = alpha;
            }
        }
        "color" => {
            if keyword.as_deref() == Some("inherit") {
                state.color = parent.color;
            } else if let Some((Paint::Color(rgb), _)) = value_paint(value) {
                state.color = rgb;
            }
        }
        "stroke-width" => {
            if let Some(n) = value_number(value) {
                state.stroke_width = n.max(0.0);
            }
        }
        "opacity" => {
            if let Some(n) = value_number(value) {
                *own_opacity = n.clamp(0.0, 1.0);
            }
        }
        "fill-opacity" => {
            if let Some(n) = value_number(value) {
                state.fill_opacity = n.clamp(0.0, 1.0);
            }
        }
        "stroke-opacity" => {
            if let Some(n) = value_number(value) {
                state.stroke_opacity = n.clamp(0.0, 1.0);
            }
        }
        "display" => {
            state.display_none = keyword.as_deref() == Some("none");
        }
        "visibility" => match keyword.as_deref() {
            Some("hidden" | "collapse") => state.visibility_hidden = true,
            Some("visible") => state.visibility_hidden = false,
            _ => {}
        },
        "fill-rule" => match keyword.as_deref() {
            Some("evenodd") => state.fill_rule_evenodd = true,
            Some("nonzero") => state.fill_rule_evenodd = false,
            _ => {}
        },
        "stroke-linecap" => {
            state.cap = parse_line_cap(keyword.as_deref());
        }
        "stroke-linejoin" => {
            state.join = parse_line_join(keyword.as_deref());
        }
        "stroke-miterlimit" => {
            if let Some(n) = value_number(value) {
                state.miter_limit = n.max(1.0);
            }
        }
        "font-size" => {
            let size = match value {
                Value::Length(v) => Some(*v),
                Value::Em(v) => Some(v * parent.font_size),
                Value::Rem(v) => Some(v * 16.0),
                Value::Percentage(v) => Some(v / 100.0 * parent.font_size),
                _ => value_number(value),
            };
            if let Some(size) = size.filter(|s| *s > 0.0) {
                state.font_size = size;
            }
        }
        "font-family" => {
            let family = match value {
                Value::Raw(r) => r.trim().trim_matches(['"', '\'']).to_string(),
                Value::Keyword(k) => k.clone(),
                _ => String::new(),
            };
            if !family.is_empty() {
                // First family of the stack, like the layout pass.
                state.font_family = family
                    .split(',')
                    .next()
                    .unwrap_or("sans-serif")
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string();
            }
        }
        "font-weight" => match keyword.as_deref() {
            Some("bold" | "bolder") => state.bold = true,
            Some("normal" | "lighter") => state.bold = false,
            Some(k) => {
                if let Ok(n) = k.parse::<u32>() {
                    state.bold = n >= 600;
                }
            }
            None => {}
        },
        "font-style" => match keyword.as_deref() {
            Some("italic" | "oblique") => state.italic = true,
            Some("normal") => state.italic = false,
            _ => {}
        },
        "letter-spacing" => {
            if let Some(n) = value_number(value) {
                state.letter_spacing = n;
            }
        }
        "text-anchor" => match keyword.as_deref() {
            Some("middle") => state.anchor = TextAnchor::Middle,
            Some("end") => state.anchor = TextAnchor::End,
            Some("start") => state.anchor = TextAnchor::Start,
            _ => {}
        },
        "dominant-baseline" => match keyword.as_deref() {
            Some("middle") => state.baseline = DominantBaseline::Middle,
            Some("central") => state.baseline = DominantBaseline::Central,
            Some("hanging") => state.baseline = DominantBaseline::Hanging,
            Some(_) => state.baseline = DominantBaseline::Auto,
            None => {}
        },
        _ => {}
    }
}

/// Does one compound selector match this element? Type / class /
/// id / universal / attribute selectors; pseudo-classes other
/// than `:root` do not match (a standalone image has no
/// interaction state).
fn compound_matches(dom: &Dom, id: DomId, compound: &pluto_css::CompoundSelector) -> bool {
    compound.parts.iter().all(|part| match part {
        pluto_css::SimpleSelector::Universal => true,
        pluto_css::SimpleSelector::Type(t) => {
            dom.tag(id).is_some_and(|tag| tag.eq_ignore_ascii_case(t))
        }
        pluto_css::SimpleSelector::Class(c) => dom
            .attr(id, "class")
            .is_some_and(|v| v.split_whitespace().any(|w| w == c)),
        pluto_css::SimpleSelector::Id(want) => dom.attr(id, "id") == Some(want.as_str()),
        pluto_css::SimpleSelector::Attribute {
            name,
            op,
            value,
            case_sensitive,
        } => {
            let Some(actual) = dom.attr(id, name) else {
                return false;
            };
            let Some(want) = value else { return true };
            let (actual, want) = if *case_sensitive == Some(false) {
                (actual.to_ascii_lowercase(), want.to_ascii_lowercase())
            } else {
                (actual.to_string(), want.clone())
            };
            match op {
                pluto_css::AttrOp::Exists => true,
                pluto_css::AttrOp::Equals => actual == want,
                pluto_css::AttrOp::Includes => {
                    actual.split_whitespace().any(|w| w == want)
                }
                pluto_css::AttrOp::Dash => {
                    actual == want || actual.starts_with(&format!("{want}-"))
                }
                pluto_css::AttrOp::Prefix => !want.is_empty() && actual.starts_with(&want),
                pluto_css::AttrOp::Suffix => !want.is_empty() && actual.ends_with(&want),
                pluto_css::AttrOp::Substring => {
                    !want.is_empty() && actual.contains(&want)
                }
            }
        }
        pluto_css::SimpleSelector::PseudoClass(pluto_css::PseudoClass::Root) => {
            dom.tag(id) == Some("svg")
        }
        _ => false,
    })
}

/// Does a complex selector match this element? Right-to-left
/// over descendant / child / sibling combinators.
fn svg_selector_matches(dom: &Dom, id: DomId, sel: &pluto_css::Selector) -> bool {
    if sel.pseudo_element.is_some() || sel.compounds.is_empty() {
        return false;
    }
    fn matches_from(dom: &Dom, id: DomId, sel: &pluto_css::Selector, idx: usize) -> bool {
        if !compound_matches(dom, id, &sel.compounds[idx]) {
            return false;
        }
        if idx == 0 {
            return true;
        }
        match sel.combinators[idx - 1] {
            pluto_css::Combinator::Child => dom
                .composed_parent(id)
                .is_some_and(|p| matches_from(dom, p, sel, idx - 1)),
            pluto_css::Combinator::Descendant => {
                let mut cur = dom.composed_parent(id);
                while let Some(p) = cur {
                    if matches_from(dom, p, sel, idx - 1) {
                        return true;
                    }
                    cur = dom.composed_parent(p);
                }
                false
            }
            pluto_css::Combinator::NextSibling
            | pluto_css::Combinator::SubsequentSibling => {
                let Some(parent) = dom.composed_parent(id) else {
                    return false;
                };
                let siblings = dom.children(parent);
                let Some(pos) = siblings.iter().position(|&s| s == id) else {
                    return false;
                };
                let next_only =
                    sel.combinators[idx - 1] == pluto_css::Combinator::NextSibling;
                siblings[..pos]
                    .iter()
                    .rev()
                    .take(if next_only { 1 } else { pos })
                    .any(|&s| dom.tag(s).is_some() && matches_from(dom, s, sel, idx - 1))
            }
        }
    }
    matches_from(dom, id, sel, sel.compounds.len() - 1)
}

/// Every declaration that applies to this element in a
/// standalone SVG, in ascending cascade order: presentation
/// attributes (specificity 0, below author rules), then the
/// SVG's own `<style>` rules (specificity, then source order),
/// then inline `style=""`. `!important` lifts a declaration
/// above non-important ones of every tier; inline important
/// beats rule important. `@media` / `@supports` rules are
/// skipped — a standalone image decodes with no viewport or
/// colour-scheme context (light defaults).
fn standalone_decls(
    dom: &Dom,
    id: DomId,
    sheet: &pluto_css::Stylesheet,
) -> Vec<(String, Value)> {
    // (important, tier, specificity, source order, property, value)
    let mut decls: Vec<(bool, u8, (u32, u32, u32), u32, String, Value)> = Vec::new();
    for property in [
        "fill",
        "stroke",
        "stroke-width",
        "color",
        "opacity",
        "fill-opacity",
        "stroke-opacity",
        "display",
        "visibility",
        "fill-rule",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "font-size",
        "font-family",
        "font-weight",
        "font-style",
        "letter-spacing",
        "text-anchor",
        "dominant-baseline",
        "stop-color",
        "stop-opacity",
    ] {
        if let Some(attr) = dom.attr(id, property)
            && !attr.trim().is_empty()
        {
            decls.push((
                false,
                0,
                (0, 0, 0),
                0,
                property.to_string(),
                pluto_css::parse_value(attr.trim()),
            ));
        }
    }
    for rule in &sheet.rules {
        if rule.media.is_some() || rule.supports.is_some() {
            continue;
        }
        let specificity = rule
            .selectors
            .iter()
            .filter(|sel| svg_selector_matches(dom, id, sel))
            .map(|sel| sel.specificity())
            .max();
        let Some(specificity) = specificity else {
            continue;
        };
        for decl in &rule.declarations {
            decls.push((
                decl.important,
                1,
                specificity,
                rule.source_order,
                decl.property.clone(),
                decl.value.clone(),
            ));
        }
    }
    if let Some(attr) = dom.attr(id, "style")
        && !attr.trim().is_empty()
    {
        let inline = pluto_css::Stylesheet::parse(&format!("* {{ {attr} }}"));
        for rule in &inline.rules {
            for decl in &rule.declarations {
                decls.push((
                    decl.important,
                    2,
                    (0, 0, 0),
                    u32::MAX,
                    decl.property.clone(),
                    decl.value.clone(),
                ));
            }
        }
    }
    decls.sort_by_key(|(important, tier, specificity, order, _, _)| {
        (*important, *tier, *specificity, *order)
    });
    decls
        .into_iter()
        .map(|(_, _, _, _, property, value)| (property, value))
        .collect()
}

/// The text of every `<style>` element in the subtree, in
/// document order — a standalone SVG's own stylesheet (the
/// `.st0 { fill: #fff }` classes Adobe / Inkscape exports and
/// Wikimedia logos carry). CDATA wrappers are stripped.
fn collect_style_text(dom: &Dom, id: DomId, out: &mut String) {
    if dom.tag(id) == Some("style") {
        for &child in dom.children(id) {
            if let Some(text) = dom.text(child) {
                let text = text.trim();
                let text = text
                    .strip_prefix("<![CDATA[")
                    .and_then(|t| t.strip_suffix("]]>"))
                    .unwrap_or(text);
                out.push_str(text);
                out.push('\n');
            }
        }
        return;
    }
    for &child in dom.children(id) {
        collect_style_text(dom, child, out);
    }
}

/// Resolve one element's paint state from its parent's: the
/// computed style when the document cascade ran (inline SVG),
/// the standalone mini-cascade when it did not (SVG image).
fn resolve_svg_inherited(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    sheet: &pluto_css::Stylesheet,
    parent: &SvgInherited,
) -> SvgInherited {
    let mut state = parent.clone();
    state.display_none = false;
    let mut own_opacity = 1.0f32;
    if let Some(ns) = styles.get(id) {
        let s = &ns.computed;
        // Inside a `<use>` clone, an element with no paint
        // declaration of its own (presentation attribute or
        // inline style) inherits from the `<use>`, so the
        // computed value — resolved against the target's
        // document ancestors — does not override the inherited
        // state. (A document stylesheet rule targeting the
        // cloned element itself is the accepted casualty; the
        // walk cannot see that sheet.)
        let own_decl = |property: &str| {
            dom.attr(id, property).is_some()
                || dom.attr(id, "style").is_some_and(|style| {
                    style
                        .split(';')
                        .any(|d| d.split(':').next().is_some_and(|p| p.trim() == property))
                })
        };
        if !(parent.from_use && !own_decl("fill")) {
            state.fill = s.fill.clone();
        }
        if !(parent.from_use && !own_decl("stroke")) {
            state.stroke = s.stroke.clone();
        }
        state.fill_alpha = 1.0;
        state.stroke_alpha = 1.0;
        state.stroke_width = s.stroke_width;
        if !(parent.from_use && !own_decl("color")) {
            state.color = s.color;
        }
        state.display_none = s.display == DisplayKind::None;
        if !(parent.from_use && !own_decl("visibility")) {
            state.visibility_hidden = s.visibility != Visibility::Visible;
        }
        state.font_size = s.font_size;
        state.font_family = s.font_family.clone();
        state.bold = s.bold;
        state.italic = s.font_style != FontStyle::Normal;
        state.letter_spacing = s.letter_spacing;
        state.anchor = s.text_anchor;
        state.baseline = s.dominant_baseline;
        // `fill-opacity` / `stroke-opacity` have no computed
        // field: the presentation attribute (or inline style)
        // on this element, else the inherited value.
        for (property, slot) in [
            ("fill-opacity", &mut state.fill_opacity),
            ("stroke-opacity", &mut state.stroke_opacity),
        ] {
            if let Some(v) = standalone_decl_value(dom, id, property) {
                *slot = v.clamp(0.0, 1.0);
            }
        }
        if let Some(v) = dom.attr(id, "fill-rule") {
            state.fill_rule_evenodd = v.trim() == "evenodd";
        }
        if dom.attr(id, "stroke-linecap").is_some() {
            state.cap = parse_line_cap(dom.attr(id, "stroke-linecap"));
        }
        if dom.attr(id, "stroke-linejoin").is_some() {
            state.join = parse_line_join(dom.attr(id, "stroke-linejoin"));
        }
        if let Some(v) = dom
            .attr(id, "stroke-miterlimit")
            .and_then(|v| v.trim().parse::<f32>().ok())
        {
            state.miter_limit = v.max(1.0);
        }
        // CSS `opacity` (computed) beats the presentation
        // attribute; the attribute applies when no CSS set it
        // (computed 1.0 — an explicit CSS `opacity: 1` over an
        // attribute is the accepted edge).
        own_opacity = if s.opacity != 1.0 {
            s.opacity
        } else {
            attr_f32(dom, id, "opacity", 1.0, 1.0)
        };
    } else {
        for (property, value) in standalone_decls(dom, id, sheet) {
            apply_svg_decl(&mut state, parent, &mut own_opacity, &property, &value);
        }
    }
    state.opacity = parent.opacity * own_opacity.clamp(0.0, 1.0);
    state
}

/// One numeric property from an element's presentation
/// attribute or inline style (inline wins), for the computed-
/// style path's properties the cascade does not model.
fn standalone_decl_value(dom: &Dom, id: DomId, property: &str) -> Option<f32> {
    if let Some(attr) = dom.attr(id, "style") {
        let inline = pluto_css::Stylesheet::parse(&format!("* {{ {attr} }}"));
        for rule in &inline.rules {
            for decl in &rule.declarations {
                if decl.property == property
                    && let Some(n) = value_number(&decl.value)
                {
                    return Some(n);
                }
            }
        }
    }
    dom.attr(id, property)
        .and_then(|v| value_number(&pluto_css::parse_value(v.trim())))
}

/// Collect one `<svg>` subtree's paintable content. `viewport`
/// is the svg box's used size (the basis for `userSpaceOnUse`
/// percentages and for `%` geometry). Shapes and text runs are
/// returned in document order (merged by `order`), in user
/// units.
pub fn collect_svg_content(
    dom: &Dom,
    svg_id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    viewport: (f32, f32),
) -> SvgContent {
    // First pass: gradient + clipPath defs by id (anywhere in
    // the subtree, including `<defs>`; a clipPath elsewhere in
    // the document resolves through the id fallback in
    // `resolve_clip`).
    // The SVG's own `<style>` element: the standalone-image
    // cascade's author sheet (unused where computed styles
    // exist — the document cascade already applied it).
    let mut style_text = String::new();
    collect_style_text(dom, svg_id, &mut style_text);
    let sheet = pluto_css::Stylesheet::parse(&style_text);
    let mut gradients: HashMap<String, GradientDef> = HashMap::new();
    collect_gradients(dom, svg_id, styles, &sheet, &mut gradients);
    let mut clip_defs: HashMap<String, DomId> = HashMap::new();
    collect_clip_defs(dom, svg_id, &mut clip_defs);
    let mut ctx = WalkCtx {
        dom,
        styles,
        sheet: &sheet,
        viewport,
        gradients: &gradients,
        clip_defs: &clip_defs,
        shapes: Vec::new(),
        texts: Vec::new(),
        images: Vec::new(),
        use_stack: Vec::new(),
        clip_stack: Vec::new(),
        order: 0,
    };
    // Second pass: content in document order, starting at the
    // root's children — the outermost <svg> is not a group (its
    // x/y/transform are layout concerns, not user-space offsets;
    // a nested <svg> is, and `walk_shapes` translates it). The
    // root's own `clip-path` still applies to its children.
    let root_clips = ctx.element_clips(svg_id, Affine::identity(), Some([0.0, 0.0, viewport.0, viewport.1]));
    // Paint set on the root `<svg>` itself (`fill`, `color`,
    // `style=""`, a `<style>` rule) inherits into its children.
    let root_state =
        resolve_svg_inherited(dom, svg_id, styles, &sheet, &SvgInherited::default());
    if !root_state.display_none {
        for &child in dom.children(svg_id) {
            ctx.walk(child, Affine::identity(), &root_clips, &root_state);
        }
    }
    SvgContent {
        shapes: ctx.shapes,
        texts: ctx.texts,
        viewport,
        images: ctx.images,
    }
}

/// The `href` / `xlink:href` of an SVG element (`<use>`,
/// `<image>`, `<a>`): plain `href` wins, legacy `xlink:href` is
/// the fallback (the parser stores it under that spelling —
/// see `page.rs::find_link_href`).
fn svg_href(dom: &Dom, id: DomId) -> Option<String> {
    dom.attr(id, "href")
        .or_else(|| dom.attr(id, "xlink:href"))
        .map(|s| s.to_string())
}

/// First element in the document whose `id` attribute is `name`,
/// in arena order (the same-document lookup `<use href="#id">`
/// and gradient `url(#id)` resolution use — the parser keeps no
/// id index, so this is a linear scan; SVGs are small).
fn find_element_by_id(dom: &Dom, name: &str) -> Option<DomId> {
    dom.all_node_ids()
        .into_iter()
        .find(|&id| dom.attr(id, "id").is_some_and(|v| v == name))
}

fn collect_gradients(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    sheet: &pluto_css::Stylesheet,
    out: &mut HashMap<String, GradientDef>,
) {
    if matches!(dom.tag(id), Some("linearGradient" | "radialGradient"))
        && let Some(name) = dom.attr(id, "id")
            && let Some(def) = parse_gradient_def(dom, id, styles, sheet) {
                out.entry(name.to_string()).or_insert(def);
            }
    for &child in dom.children(id) {
        collect_gradients(dom, child, styles, sheet, out);
    }
}

fn collect_clip_defs(dom: &Dom, id: DomId, out: &mut HashMap<String, DomId>) {
    if dom.tag(id) == Some("clipPath")
        && let Some(name) = dom.attr(id, "id")
    {
        out.entry(name.to_string()).or_insert(id);
    }
    for &child in dom.children(id) {
        collect_clip_defs(dom, child, out);
    }
}

/// Tags whose subtrees never paint (deferred work, or
/// non-rendering elements). `<foreignObject>` paints through
/// layout (its children get boxes — Rec 10), not through the
/// shape walk. `<text>` paints since record 182.
const NON_RENDERING: &[&str] = &[
    "defs",
    "title",
    "desc",
    "script",
    "style",
    "metadata",
    "linearGradient",
    "radialGradient",
    "clipPath",
    "mask",
    "pattern",
    "symbol",
    "foreignObject",
];

/// The shape geometry of one basic-shape element in user
/// units, or `None` for a non-shape / unparseable element.
/// Shared by the paint walk and the clipPath walk (record
/// 182) so clip children accept exactly the shapes paint does.
fn shape_path(dom: &Dom, id: DomId, viewport: (f32, f32)) -> Option<SvgPath> {
    let tag = dom.tag(id)?;
    let diag = ((viewport.0 * viewport.0 + viewport.1 * viewport.1) / 2.0).sqrt();
    let path = match tag {
        "path" => dom.attr(id, "d").and_then(|d| parse_path_data(d).ok())?,
        "rect" => {
            let x = attr_f32(dom, id, "x", 0.0, viewport.0);
            let y = attr_f32(dom, id, "y", 0.0, viewport.1);
            let w = attr_f32(dom, id, "width", 0.0, viewport.0);
            let h = attr_f32(dom, id, "height", 0.0, viewport.1);
            let rx = attr_f32(dom, id, "rx", 0.0, viewport.0);
            let ry = attr_f32(dom, id, "ry", rx, viewport.1);
            path_from_rect(x, y, w, h, rx, ry)
        }
        "circle" => {
            let cx = attr_f32(dom, id, "cx", 0.0, viewport.0);
            let cy = attr_f32(dom, id, "cy", 0.0, viewport.1);
            let r = attr_f32(dom, id, "r", 0.0, diag);
            path_from_circle(cx, cy, r)
        }
        "ellipse" => {
            let cx = attr_f32(dom, id, "cx", 0.0, viewport.0);
            let cy = attr_f32(dom, id, "cy", 0.0, viewport.1);
            let rx = attr_f32(dom, id, "rx", 0.0, viewport.0);
            let ry = attr_f32(dom, id, "ry", 0.0, viewport.1);
            path_from_ellipse(cx, cy, rx, ry)
        }
        "line" => {
            let x1 = attr_f32(dom, id, "x1", 0.0, viewport.0);
            let y1 = attr_f32(dom, id, "y1", 0.0, viewport.1);
            let x2 = attr_f32(dom, id, "x2", 0.0, viewport.0);
            let y2 = attr_f32(dom, id, "y2", 0.0, viewport.1);
            path_from_line(x1, y1, x2, y2)
        }
        "polyline" | "polygon" => dom
            .attr(id, "points")
            .and_then(|p| path_from_points(p, tag == "polygon").ok())?,
        _ => return None,
    };
    if path.is_empty() { None } else { Some(path) }
}

/// Parse an SVG number list attribute (`x="10 20"`, `dx="1,2"`,
/// `rotate="0 45"`): whitespace/comma separated, `%` against
/// `basis`. Unparseable entries drop.
fn number_list(value: Option<&str>, basis: f32) -> Vec<f32> {
    let Some(value) = value else { return Vec::new() };
    value
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| attr_number(t, basis))
        .collect()
}

/// The collect walk's shared state (record 182 refactor: the
/// old nine-argument `walk_shapes` grew clips/text/order).
struct WalkCtx<'a> {
    dom: &'a Dom,
    styles: &'a SparseSecondaryMap<DomId, NodeStyle>,
    /// The SVG's own `<style>` sheet (standalone cascade).
    sheet: &'a pluto_css::Stylesheet,
    viewport: (f32, f32),
    gradients: &'a HashMap<String, GradientDef>,
    clip_defs: &'a HashMap<String, DomId>,
    shapes: Vec<SvgShape>,
    texts: Vec<SvgTextRun>,
    images: Vec<SvgImage>,
    use_stack: Vec<DomId>,
    /// clipPath ids currently being resolved (cycle guard).
    clip_stack: Vec<DomId>,
    order: usize,
}

impl WalkCtx<'_> {
    fn next_order(&mut self) -> usize {
        let o = self.order;
        self.order += 1;
        o
    }

    /// This element's own clip levels (record 182): its
    /// `clip-path` (computed style first — CSS + presentation
    /// attribute already folded — then the raw attribute for
    /// style-less standalone SVG images). `transform` is the
    /// element's total user-space transform, `bbox` its local
    /// geometry bounds (the `objectBoundingBox` basis; `None`
    /// = a zero box, which clips to nothing under OBB).
    fn element_clips(
        &mut self,
        id: DomId,
        transform: Affine,
        bbox: Option<[f32; 4]>,
    ) -> Vec<SvgClip> {
        let from_style = self
            .styles
            .get(id)
            .and_then(|ns| ns.computed.clip_path.clone());
        let clip_path = from_style.or_else(|| {
            self.dom
                .attr(id, "clip-path")
                .and_then(|raw| match pluto_css::parse_clip_path_value(raw) {
                    Some(Value::ClipPath(cp)) => Some(cp),
                    _ => None,
                })
        });
        let Some(clip_path) = clip_path else {
            return Vec::new();
        };
        match clip_path {
            ClipPath::None => Vec::new(),
            ClipPath::Url(name) => self.resolve_clip_path_ref(&name, transform, bbox),
            basic => match basic_shape_clip(&basic, bbox, self.viewport) {
                Some(clip) => vec![SvgClip {
                    paths: clip
                        .paths
                        .into_iter()
                        .map(|(p, r)| (transform_path(&p, transform), r))
                        .collect(),
                }],
                None => Vec::new(),
            },
        }
    }

    /// Resolve `url(#name)` to clip levels: the referenced
    /// `<clipPath>`'s children as one union level, plus any
    /// clip on the clipPath element itself / its children as
    /// further intersect levels. A missing / non-clipPath
    /// reference clips nothing (no clip), per spec's invalid-
    /// reference rule; a cyclic reference clips to nothing.
    fn resolve_clip_path_ref(
        &mut self,
        name: &str,
        transform: Affine,
        bbox: Option<[f32; 4]>,
    ) -> Vec<SvgClip> {
        let def_id = self
            .clip_defs
            .get(name)
            .copied()
            .or_else(|| find_element_by_id(self.dom, name))
            .filter(|&id| self.dom.tag(id) == Some("clipPath"));
        let Some(def_id) = def_id else {
            return Vec::new();
        };
        if self.clip_stack.contains(&def_id) {
            return vec![SvgClip { paths: Vec::new() }];
        }
        // clipPathUnits initial value is userSpaceOnUse.
        let units_obb = matches!(self.dom.attr(def_id, "clipPathUnits"), Some(u) if u.trim() == "objectBoundingBox");
        let def_transform = self
            .dom
            .attr(def_id, "transform")
            .map(parse_svg_transform)
            .unwrap_or_else(Affine::identity);
        // Child space -> element user space: for OBB, fractions
        // of the bbox; then the clipPath transform; then the
        // element's total transform.
        let units_map = if units_obb {
            let b = bbox.unwrap_or([0.0, 0.0, 0.0, 0.0]);
            Affine {
                a: b[2],
                b: 0.0,
                c: 0.0,
                d: b[3],
                e: b[0],
                f: b[1],
            }
        } else {
            Affine::identity()
        };
        let child_to_user = units_map.then(def_transform).then(transform);
        self.clip_stack.push(def_id);
        let mut paths: Vec<(SvgPath, FillRule)> = Vec::new();
        let mut extra_levels: Vec<SvgClip> = Vec::new();
        for &child in self.dom.children(def_id) {
            self.collect_clip_child(child, child_to_user, &mut paths, &mut extra_levels);
        }
        // A clip-path on the clipPath element itself intersects.
        let own = self.element_clips(def_id, transform, bbox);
        self.clip_stack.pop();
        let mut levels = vec![SvgClip { paths }];
        levels.extend(extra_levels);
        levels.extend(own);
        levels
    }

    /// One `<clipPath>` child: a basic shape (its own
    /// `transform` + `clip-rule`), a `<use>` of one, or a group
    /// of them. `<text>` children are skipped (documented).
    /// A `clip-path` on the child becomes an intersect level
    /// for the whole clip (an approximation when the clip has
    /// several children — exact for the common single-child
    /// nested-clip form).
    fn collect_clip_child(
        &mut self,
        id: DomId,
        to_user: Affine,
        paths: &mut Vec<(SvgPath, FillRule)>,
        extra_levels: &mut Vec<SvgClip>,
    ) {
        let Some(tag) = self.dom.tag(id) else { return };
        if let Some(ns) = self.styles.get(id)
            && ns.computed.display == DisplayKind::None
        {
            return;
        }
        let mut t = to_user;
        if let Some(tr) = self.dom.attr(id, "transform") {
            // Child transform applies first, in child space.
            t = parse_svg_transform(tr).then(to_user);
        }
        match tag {
            "g" | "a" | "switch" => {
                for &child in self.dom.children(id) {
                    self.collect_clip_child(child, t, paths, extra_levels);
                }
            }
            "use" => {
                if let Some(target) = svg_href(self.dom, id)
                    .and_then(|h| h.strip_prefix('#').map(str::to_string))
                    .and_then(|frag| find_element_by_id(self.dom, &frag))
                    && target != id
                    && !self.use_stack.contains(&target)
                {
                    let x = attr_f32(self.dom, id, "x", 0.0, self.viewport.0);
                    let y = attr_f32(self.dom, id, "y", 0.0, self.viewport.1);
                    let t = Affine::translate(x, y).then(t);
                    self.use_stack.push(target);
                    self.collect_clip_child(target, t, paths, extra_levels);
                    self.use_stack.pop();
                }
            }
            _ => {
                if let Some(path) = shape_path(self.dom, id, self.viewport) {
                    let evenodd = self
                        .styles
                        .get(id)
                        .map(|ns| ns.computed.clip_rule_evenodd)
                        .unwrap_or(false)
                        || self.dom.attr(id, "clip-rule") == Some("evenodd");
                    let rule = if evenodd {
                        FillRule::EvenOdd
                    } else {
                        parse_fill_rule(self.dom.attr(id, "clip-rule"))
                    };
                    let bbox = path.bounds();
                    paths.push((transform_path(&path, t), rule));
                    extra_levels.extend(self.element_clips(id, t, bbox));
                }
            }
        }
    }

    fn walk(
        &mut self,
        id: DomId,
        transform: Affine,
        clips: &[SvgClip],
        inherited: &SvgInherited,
    ) {
        let Some(tag) = self.dom.tag(id) else {
            return;
        };
        // This element's resolved paint state: computed style
        // for inline SVG, the standalone mini-cascade (presentation
        // attributes + `<style>` + inline style + inheritance)
        // for an SVG image. `display: none` prunes the subtree.
        let state = resolve_svg_inherited(self.dom, id, self.styles, self.sheet, inherited);
        if state.display_none {
            return;
        }
        // `<use href="#id">` clones the referenced element
        // (same-document only; cycles refused).
        if tag == "use" {
            let Some(href) = svg_href(self.dom, id) else { return };
            let Some(frag) = href.strip_prefix('#') else { return };
            let Some(target) = find_element_by_id(self.dom, frag) else { return };
            if target == id || self.use_stack.contains(&target) {
                return;
            }
            let x = attr_f32(self.dom, id, "x", 0.0, self.viewport.0);
            let y = attr_f32(self.dom, id, "y", 0.0, self.viewport.1);
            let mut t = transform;
            if let Some(tr) = self.dom.attr(id, "transform") {
                t = parse_svg_transform(tr).then(t);
            }
            t = Affine::translate(x, y).then(t);
            let mut own = clips.to_vec();
            own.extend(self.element_clips(id, t, None));
            // `width`/`height` on `<use>` size a `<symbol>` /
            // `<svg>` target's viewport (default 100%).
            let use_w = attr_f32(self.dom, id, "width", self.viewport.0, self.viewport.0);
            let use_h = attr_f32(self.dom, id, "height", self.viewport.1, self.viewport.1);
            self.use_stack.push(target);
            // Paint set on the `<use>` inherits into the clone
            // where the target does not set its own.
            self.walk_use_target(target, t, &own, &state, (use_w, use_h));
            self.use_stack.pop();
            return;
        }
        // `<svg><image>`: rect + href; the display list resolves
        // the href (see `collect_svg_content`'s caller).
        if tag == "image" {
            if state.visibility_hidden {
                return;
            }
            let Some(href) = svg_href(self.dom, id) else { return };
            if href.trim().is_empty() {
                return;
            }
            let x = attr_f32(self.dom, id, "x", 0.0, self.viewport.0);
            let y = attr_f32(self.dom, id, "y", 0.0, self.viewport.1);
            let w = attr_f32(self.dom, id, "width", 0.0, self.viewport.0);
            let h = attr_f32(self.dom, id, "height", 0.0, self.viewport.1);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let (tx, ty) = transform.apply(x, y);
            let mut own = clips.to_vec();
            own.extend(self.element_clips(id, transform, Some([x, y, w, h])));
            let order = self.next_order();
            self.images.push(SvgImage {
                dom: id,
                x: tx,
                y: ty,
                width: w * transform.a.abs(),
                height: h * transform.d.abs(),
                href,
                clips: own,
                order,
            });
            return;
        }
        if NON_RENDERING.contains(&tag) {
            return;
        }
        // Grouping elements: compose transform + clip, recurse.
        if matches!(tag, "g" | "a" | "switch" | "svg") {
            let mut t = transform;
            let mut own = clips.to_vec();
            if tag == "svg" {
                // Nested `<svg>`: x/y place it, width/height size
                // its viewport, viewBox maps its user units into
                // that viewport, and overflow clips to it.
                let x = attr_f32(self.dom, id, "x", 0.0, self.viewport.0);
                let y = attr_f32(self.dom, id, "y", 0.0, self.viewport.1);
                let w = attr_f32(self.dom, id, "width", self.viewport.0, self.viewport.0);
                let h = attr_f32(self.dom, id, "height", self.viewport.1, self.viewport.1);
                if let Some(tr) = self.dom.attr(id, "transform") {
                    t = parse_svg_transform(tr).then(t);
                }
                t = Affine::translate(x, y).then(t);
                if self.dom.attr(id, "width").is_some()
                    || self.dom.attr(id, "height").is_some()
                {
                    own.push(SvgClip {
                        paths: vec![(
                            transform_path(&path_from_rect(0.0, 0.0, w, h, 0.0, 0.0), t),
                            FillRule::NonZero,
                        )],
                    });
                }
                if let Some(view_box) =
                    self.dom.attr(id, "viewBox").and_then(parse_view_box)
                {
                    let view = view_box_transform(
                        w,
                        h,
                        Some(view_box),
                        self.dom.attr(id, "preserveAspectRatio"),
                    );
                    t = view.then(t);
                }
            } else if let Some(tr) = self.dom.attr(id, "transform") {
                t = parse_svg_transform(tr).then(t);
            }
            own.extend(self.element_clips(id, t, None));
            for &child in self.dom.children(id) {
                self.walk(child, t, &own, &state);
            }
            return;
        }
        // `<text>` (record 182).
        if tag == "text" {
            let mut t = transform;
            if let Some(tr) = self.dom.attr(id, "transform") {
                t = parse_svg_transform(tr).then(t);
            }
            let mut own = clips.to_vec();
            // Bbox unknown until shaped; OBB clip on text uses
            // the shaped bounds via a second pass below.
            let start = self.texts.len();
            self.collect_text(id, t, &own, &state);
            let text_clips = {
                let bbox = text_runs_bbox(&self.texts[start..]);
                self.element_clips(id, t, bbox)
            };
            if !text_clips.is_empty() {
                for run in &mut self.texts[start..] {
                    run.clips.extend(text_clips.iter().cloned());
                }
            }
            let _ = &mut own;
            return;
        }
        // Basic shapes.
        let Some(mut path) = shape_path(self.dom, id, self.viewport) else {
            return;
        };
        let local_bbox = path.bounds();
        let mut t = transform;
        if let Some(tr) = self.dom.attr(id, "transform") {
            t = parse_svg_transform(tr).then(t);
        }
        if t != Affine::identity() {
            path = transform_path(&path, t);
        }
        if state.visibility_hidden {
            return;
        }
        let fill_opacity = state.opacity * state.fill_opacity * state.fill_alpha;
        let stroke_opacity = state.opacity * state.stroke_opacity * state.stroke_alpha;
        let fill = resolve_paint(&state.fill, state.color, fill_opacity, self.gradients);
        let stroke =
            resolve_paint(&state.stroke, state.color, stroke_opacity, self.gradients);
        if matches!(fill, SvgPaint::None) && matches!(stroke, SvgPaint::None) {
            return;
        }
        let mut own = clips.to_vec();
        own.extend(self.element_clips(id, t, local_bbox));
        let order = self.next_order();
        self.shapes.push(SvgShape {
            path,
            fill,
            stroke,
            fill_opacity,
            stroke_opacity,
            stroke_width: state.stroke_width,
            fill_rule: if state.fill_rule_evenodd {
                FillRule::EvenOdd
            } else {
                FillRule::NonZero
            },
            cap: state.cap,
            join: state.join,
            miter_limit: state.miter_limit,
            clips: own,
            order,
        });
    }

    /// Walk a `<use>` target as content: containers expand like
    /// groups; a shape/text/image goes through the main walk.
    fn walk_use_target(
        &mut self,
        id: DomId,
        transform: Affine,
        clips: &[SvgClip],
        inherited: &SvgInherited,
        use_size: (f32, f32),
    ) {
        let Some(tag) = self.dom.tag(id) else { return };
        if matches!(tag, "symbol" | "defs" | "g" | "a" | "switch" | "svg") {
            // The target's own paint state resolves over the
            // `<use>` element's (inheritance into the clone).
            let mut use_state = inherited.clone();
            use_state.from_use = true;
            let state =
                resolve_svg_inherited(self.dom, id, self.styles, self.sheet, &use_state);
            if state.display_none {
                return;
            }
            let mut t = transform;
            let mut own = clips.to_vec();
            if matches!(tag, "symbol" | "svg") {
                // A symbol / svg target establishes a viewport of
                // the `<use>` width/height; its viewBox maps into
                // it (the sprite-icon form: viewBox 0 0 24 24
                // used at 16x16). Without a viewBox the content
                // paints at its intrinsic user units.
                if tag == "svg" {
                    let x = attr_f32(self.dom, id, "x", 0.0, self.viewport.0);
                    let y = attr_f32(self.dom, id, "y", 0.0, self.viewport.1);
                    t = Affine::translate(x, y).then(t);
                }
                if let Some(view_box) =
                    self.dom.attr(id, "viewBox").and_then(parse_view_box)
                {
                    own.push(SvgClip {
                        paths: vec![(
                            transform_path(
                                &path_from_rect(0.0, 0.0, use_size.0, use_size.1, 0.0, 0.0),
                                t,
                            ),
                            FillRule::NonZero,
                        )],
                    });
                    let view = view_box_transform(
                        use_size.0,
                        use_size.1,
                        Some(view_box),
                        self.dom.attr(id, "preserveAspectRatio"),
                    );
                    t = view.then(t);
                }
            }
            if let Some(tr) = self.dom.attr(id, "transform") {
                t = parse_svg_transform(tr).then(t);
            }
            own.extend(self.element_clips(id, t, None));
            let mut state = state;
            state.from_use = true;
            for &child in self.dom.children(id) {
                self.walk(child, t, &own, &state);
            }
            return;
        }
        let mut inherited = inherited.clone();
        inherited.from_use = true;
        self.walk(id, transform, clips, &inherited);
    }

    /// Collect one `<text>` element's runs (record 182).
    /// Segments are the text element's own text and each
    /// `<tspan>` (nested tspans flatten in document order).
    /// Cursor state (current x/y) threads through segments; an
    /// absolute `x` starts a new anchor chunk.
    fn collect_text(
        &mut self,
        text_id: DomId,
        transform: Affine,
        clips: &[SvgClip],
        inherited: &SvgInherited,
    ) {
        // (element, text, is_first_segment_of_element)
        let mut segments: Vec<(DomId, String)> = Vec::new();
        fn gather(dom: &Dom, id: DomId, out: &mut Vec<(DomId, String)>) {
            for &child in dom.children(id) {
                if let Some(text) = dom.text(child) {
                    out.push((id, text.to_string()));
                } else if matches!(dom.tag(child), Some("tspan" | "a")) {
                    gather(dom, child, out);
                }
                // <textPath> and other children: skipped
                // (documented).
            }
        }
        gather(self.dom, text_id, &mut segments);
        // Whitespace: collapse runs to one space (xml:space
        // default); drop empty segments.
        let segments: Vec<(DomId, String)> = segments
            .into_iter()
            .map(|(el, text)| {
                let mut collapsed = String::with_capacity(text.len());
                let mut last_space = false;
                for c in text.chars() {
                    if c.is_whitespace() {
                        if !last_space {
                            collapsed.push(' ');
                        }
                        last_space = true;
                    } else {
                        collapsed.push(c);
                        last_space = false;
                    }
                }
                (el, collapsed)
            })
            .filter(|(_, t)| !t.is_empty())
            .collect();
        if segments.is_empty() {
            return;
        }
        let scale = (transform.a * transform.a + transform.b * transform.b)
            .sqrt()
            .max(0.01);
        let mut cursor_x: Option<f32> = None;
        let mut cursor_y: f32 = 0.0;
        let start = self.texts.len();
        // Which elements have already contributed a segment
        // (their x/y/dx/dy/rotate apply to the first only).
        let mut seen_elements: Vec<DomId> = Vec::new();
        for (el, text) in &segments {
            let first_of_el = !seen_elements.contains(el);
            if first_of_el {
                seen_elements.push(*el);
            }
            // Positioning attributes: the segment element's own,
            // falling back to the <text> element's for the first
            // segment overall.
            let attr_el = if first_of_el { Some(*el) } else { None };
            let xs = attr_el.map(|e| number_list(self.dom.attr(e, "x"), self.viewport.0)).unwrap_or_default();
            let ys = attr_el.map(|e| number_list(self.dom.attr(e, "y"), self.viewport.1)).unwrap_or_default();
            let dxs = attr_el.map(|e| number_list(self.dom.attr(e, "dx"), self.viewport.0)).unwrap_or_default();
            let dys = attr_el.map(|e| number_list(self.dom.attr(e, "dy"), self.viewport.1)).unwrap_or_default();
            let rotates = attr_el.map(|e| number_list(self.dom.attr(e, "rotate"), 1.0)).unwrap_or_default();
            let new_chunk = !xs.is_empty() || cursor_x.is_none();
            if let Some(&x) = xs.first() {
                cursor_x = Some(x);
            }
            if let Some(&y) = ys.first() {
                cursor_y = y;
            }
            let run_x = cursor_x.unwrap_or(0.0) + dxs.first().copied().unwrap_or(0.0);
            let run_y = cursor_y + dys.first().copied().unwrap_or(0.0);
            // Font + fill from the segment element's resolved
            // state: computed style inline, standalone cascade
            // (presentation attributes, `<style>`, inline style,
            // inheritance from the `<text>` element) in an image.
            let seg = if *el == text_id {
                inherited.clone()
            } else {
                resolve_svg_inherited(self.dom, *el, self.styles, self.sheet, inherited)
            };
            if seg.display_none || seg.visibility_hidden {
                cursor_x = Some(run_x);
                cursor_y = run_y;
                continue;
            }
            let (font_size, family, bold, italic, letter_spacing, anchor, baseline) = (
                seg.font_size,
                seg.font_family.clone(),
                seg.bold,
                seg.italic,
                seg.letter_spacing,
                seg.anchor,
                seg.baseline,
            );
            let font_size = font_size.max(0.1);
            let shaped_size = font_size * scale;
            let (shaped, width) = crate::canvas::shape_svg_text(
                text,
                &family,
                shaped_size,
                bold,
                italic,
                letter_spacing * scale,
            );
            // Glyph offsets back into user units (divide the
            // transform scale out; the transform re-applies it
            // at paint).
            let mut glyphs: Vec<SvgTextGlyph> = shaped
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    let mut gx = g.x / scale;
                    let mut gy = 0.0;
                    // Per-glyph x/y lists (absolute) and dx/dy
                    // lists (cumulative from the second entry).
                    if xs.len() > 1 {
                        gx = xs.get(i).copied().unwrap_or(*xs.last().unwrap()) - run_x;
                    }
                    if ys.len() > 1 {
                        gy = ys.get(i).copied().unwrap_or(*ys.last().unwrap()) - run_y;
                    }
                    if dxs.len() > 1 {
                        gx += dxs[1..=i.min(dxs.len() - 1)].iter().sum::<f32>();
                    }
                    if dys.len() > 1 {
                        gy += dys[1..=i.min(dys.len() - 1)].iter().sum::<f32>();
                    }
                    SvgTextGlyph {
                        key: g.key,
                        x: gx,
                        y: gy,
                        advance: g.advance / scale,
                        rotate: if rotates.is_empty() {
                            0.0
                        } else {
                            rotates.get(i).copied().unwrap_or(*rotates.last().unwrap())
                        },
                    }
                })
                .collect();
            let mut width = width / scale;
            // textLength / lengthAdjust on the segment element
            // (or the <text> for a single-segment text).
            let tl_el = if attr_el.is_some() { *el } else { text_id };
            if let Some(target) = self
                .dom
                .attr(tl_el, "textLength")
                .and_then(|v| attr_number(v, self.viewport.0))
                .filter(|v| *v > 0.0)
                && width > 0.0
            {
                let spacing_only = self.dom.attr(tl_el, "lengthAdjust") != Some("spacingAndGlyphs");
                if spacing_only && glyphs.len() > 1 {
                    let extra = (target - width) / (glyphs.len() - 1) as f32;
                    for (i, g) in glyphs.iter_mut().enumerate() {
                        g.x += extra * i as f32;
                    }
                } else {
                    let f = target / width;
                    for g in glyphs.iter_mut() {
                        g.x *= f;
                        g.advance *= f;
                    }
                }
                width = target;
            }
            // dominant-baseline shift (approximations of the
            // font metrics: middle = x-height/2, central =
            // cap-height/2, hanging = ascent).
            let baseline_shift = match baseline {
                DominantBaseline::Auto => 0.0,
                DominantBaseline::Middle => font_size * 0.25,
                DominantBaseline::Central => font_size * 0.35,
                DominantBaseline::Hanging => font_size * 0.8,
            };
            let fill_opacity = seg.opacity * seg.fill_opacity * seg.fill_alpha;
            let mut fill = resolve_paint(&seg.fill, seg.color, fill_opacity, self.gradients);
            if matches!(fill, SvgPaint::None) {
                // Stroke-only text: glyph outlines are not
                // available; paint in the stroke colour as fill
                // rather than dropping the text (documented).
                fill = resolve_paint(&seg.stroke, seg.color, fill_opacity, self.gradients);
            }
            if matches!(fill, SvgPaint::None) || glyphs.is_empty() {
                cursor_x = Some(run_x + width);
                cursor_y = run_y;
                continue;
            }
            let order = self.next_order();
            self.texts.push(SvgTextRun {
                text: text.clone(),
                dom: *el,
                x: run_x,
                y: run_y + baseline_shift,
                width,
                chunk_start: if new_chunk { run_x } else { f32::NAN },
                chunk_width: 0.0,
                anchor,
                font_size: shaped_size,
                fill,
                fill_opacity,
                glyphs,
                transform,
                clips: clips.to_vec(),
                order,
            });
            cursor_x = Some(run_x + width);
            cursor_y = run_y;
        }
        // Anchor chunks: a run with a finite chunk_start opens a
        // chunk; the chunk width is its total advance extent.
        let mut i = start;
        while i < self.texts.len() {
            let chunk_start = self.texts[i].chunk_start;
            let mut j = i + 1;
            let mut end = self.texts[i].x + self.texts[i].width;
            while j < self.texts.len() && self.texts[j].chunk_start.is_nan() {
                end = end.max(self.texts[j].x + self.texts[j].width);
                j += 1;
            }
            let chunk_width = (end - chunk_start).max(0.0);
            for run in &mut self.texts[i..j] {
                run.chunk_start = chunk_start;
                run.chunk_width = chunk_width;
            }
            i = j;
        }
    }
}

/// Bounds of shaped text runs in user units (baseline box:
/// ascent 0.8em above, descent 0.2em below — the layout
/// layer's approximation), or `None` when empty.
pub fn text_runs_bbox(runs: &[SvgTextRun]) -> Option<[f32; 4]> {
    let mut out: Option<[f32; 4]> = None;
    for run in runs {
        let x = run.anchored_x();
        let b = [
            x,
            run.y - run.font_size * 0.8,
            run.width,
            run.font_size,
        ];
        out = Some(match out {
            None => b,
            Some(o) => {
                let nx = o[0].min(b[0]);
                let ny = o[1].min(b[1]);
                let x2 = (o[0] + o[2]).max(b[0] + b[2]);
                let y2 = (o[1] + o[3]).max(b[1] + b[3]);
                [nx, ny, x2 - nx, y2 - ny]
            }
        });
    }
    out
}

/// A CSS basic-shape `clip-path` on an SVG element as a clip
/// level in local user units (record 182). Percentages resolve
/// against the element bbox (inset/polygon) or viewport;
/// `path()` data is user units verbatim.
fn basic_shape_clip(
    clip_path: &ClipPath,
    bbox: Option<[f32; 4]>,
    viewport: (f32, f32),
) -> Option<SvgClip> {
    let b = bbox.unwrap_or([0.0, 0.0, viewport.0, viewport.1]);
    let len = |l: &pluto_css::CssLength, basis: f32| l.resolve_px(16.0, 16.0, viewport, basis);
    let path = match clip_path {
        ClipPath::Inset { top, right, bottom, left, .. } => {
            let x = b[0] + len(left, b[2]);
            let y = b[1] + len(top, b[3]);
            let w = (b[2] - len(left, b[2]) - len(right, b[2])).max(0.0);
            let h = (b[3] - len(top, b[3]) - len(bottom, b[3])).max(0.0);
            path_from_rect(x, y, w, h, 0.0, 0.0)
        }
        ClipPath::Polygon { points, even_odd } => {
            let mut p = SvgPath::new();
            for (i, (px, py)) in points.iter().enumerate() {
                let pt = [b[0] + len(px, b[2]), b[1] + len(py, b[3])];
                if i == 0 {
                    p.move_to(pt);
                } else {
                    p.line_to(pt);
                }
            }
            p.close();
            return Some(SvgClip {
                paths: vec![(p, if *even_odd { FillRule::EvenOdd } else { FillRule::NonZero })],
            });
        }
        ClipPath::Circle { radius, position } => {
            let cx = b[0] + position.0.resolve_px(16.0, 16.0, viewport, b[2]);
            let cy = b[1] + position.1.resolve_px(16.0, 16.0, viewport, b[3]);
            let r = match radius {
                pluto_css::ShapeRadius::Length(l) => len(l, (b[2] * b[2] + b[3] * b[3]).sqrt() / std::f32::consts::SQRT_2),
                pluto_css::ShapeRadius::ClosestSide => (cx - b[0]).min(b[0] + b[2] - cx).min(cy - b[1]).min(b[1] + b[3] - cy),
                pluto_css::ShapeRadius::FarthestSide => (cx - b[0]).max(b[0] + b[2] - cx).max(cy - b[1]).max(b[1] + b[3] - cy),
            };
            path_from_circle(cx, cy, r.max(0.0))
        }
        ClipPath::Ellipse { rx, ry, position } => {
            let cx = b[0] + position.0.resolve_px(16.0, 16.0, viewport, b[2]);
            let cy = b[1] + position.1.resolve_px(16.0, 16.0, viewport, b[3]);
            let resolve = |r: &pluto_css::ShapeRadius, basis: f32, near: f32, far: f32| match r {
                pluto_css::ShapeRadius::Length(l) => len(l, basis),
                pluto_css::ShapeRadius::ClosestSide => near,
                pluto_css::ShapeRadius::FarthestSide => far,
            };
            let rx = resolve(rx, b[2], (cx - b[0]).min(b[0] + b[2] - cx), (cx - b[0]).max(b[0] + b[2] - cx));
            let ry = resolve(ry, b[3], (cy - b[1]).min(b[1] + b[3] - cy), (cy - b[1]).max(b[1] + b[3] - cy));
            path_from_ellipse(cx, cy, rx.max(0.0), ry.max(0.0))
        }
        ClipPath::Path { d, even_odd } => {
            let p = parse_path_data(d).ok()?;
            return Some(SvgClip {
                paths: vec![(p, if *even_odd { FillRule::EvenOdd } else { FillRule::NonZero })],
            });
        }
        ClipPath::None | ClipPath::Url(_) => return None,
    };
    Some(SvgClip {
        paths: vec![(path, FillRule::NonZero)],
    })
}

/// Geometry bounds of one SVG element in its local user units
/// (record 182, `getBBox`): basic shapes from their path,
/// `<text>` from shaped runs, groups/use from their children
/// (transforms applied). `None` for non-rendering / empty.
pub fn svg_element_bbox(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    viewport: (f32, f32),
) -> Option<[f32; 4]> {
    // Reuse the collect walk on a synthetic root: collect the
    // element as if it were the svg's only child, then union
    // shape/text bounds. The element's own transform is NOT
    // included (getBBox is in the element's local space —
    // actually the space established by its transform... spec:
    // bbox in the element's user space, i.e. before its own
    // transform). Collect includes it; strip by collecting
    // with the transform neutralised is not possible without
    // mutating the DOM, so document: bbox includes the
    // element's own transform.
    let mut gradients: HashMap<String, GradientDef> = HashMap::new();
    let sheet = pluto_css::Stylesheet::default();
    collect_gradients(dom, id, styles, &sheet, &mut gradients);
    let mut clip_defs: HashMap<String, DomId> = HashMap::new();
    collect_clip_defs(dom, id, &mut clip_defs);
    let mut ctx = WalkCtx {
        dom,
        styles,
        sheet: &sheet,
        viewport,
        gradients: &gradients,
        clip_defs: &clip_defs,
        shapes: Vec::new(),
        texts: Vec::new(),
        images: Vec::new(),
        use_stack: Vec::new(),
        clip_stack: Vec::new(),
        order: 0,
    };
    ctx.walk(id, Affine::identity(), &[], &SvgInherited::default());
    let mut out: Option<[f32; 4]> = None;
    let mut union = |b: [f32; 4]| {
        out = Some(match out {
            None => b,
            Some(o) => {
                let x = o[0].min(b[0]);
                let y = o[1].min(b[1]);
                let x2 = (o[0] + o[2]).max(b[0] + b[2]);
                let y2 = (o[1] + o[3]).max(b[1] + b[3]);
                [x, y, x2 - x, y2 - y]
            }
        });
    };
    for shape in &ctx.shapes {
        if let Some(b) = shape.path.bounds() {
            union(b);
        }
    }
    if let Some(b) = text_runs_bbox(&ctx.texts) {
        union(b);
    }
    for img in &ctx.images {
        union([img.x, img.y, img.width, img.height]);
    }
    out
}


/// `getComputedTextLength` for a `<text>`/`<tspan>` element
/// (record 182): total advance of its shaped runs in user
/// units (textLength spacing included via glyph extents).
/// `None` when the element contains no text runs.
pub fn svg_text_length(
    dom: &Dom,
    id: DomId,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    viewport: (f32, f32),
) -> Option<f32> {
    let mut gradients: HashMap<String, GradientDef> = HashMap::new();
    let sheet = pluto_css::Stylesheet::default();
    collect_gradients(dom, id, styles, &sheet, &mut gradients);
    let mut clip_defs: HashMap<String, DomId> = HashMap::new();
    collect_clip_defs(dom, id, &mut clip_defs);
    let mut ctx = WalkCtx {
        dom,
        styles,
        sheet: &sheet,
        viewport,
        gradients: &gradients,
        clip_defs: &clip_defs,
        shapes: Vec::new(),
        texts: Vec::new(),
        images: Vec::new(),
        use_stack: Vec::new(),
        clip_stack: Vec::new(),
        order: 0,
    };
    ctx.walk(id, Affine::identity(), &[], &SvgInherited::default());
    if ctx.texts.is_empty() {
        return None;
    }
    // Per chunk: extent from chunk start to last glyph end.
    let mut total = 0.0f32;
    let mut chunks: Vec<(f32, f32)> = Vec::new();
    for run in &ctx.texts {
        let end = run
            .glyphs
            .iter()
            .map(|g| run.x + g.x + g.advance)
            .fold(run.x, f32::max);
        match chunks.iter_mut().find(|(start, _)| *start == run.chunk_start) {
            Some((_, chunk_end)) => *chunk_end = chunk_end.max(end),
            None => chunks.push((run.chunk_start, end)),
        }
    }
    for (start, end) in chunks {
        total += (end - start).max(0.0);
    }
    Some(total)
}

/// True when any item needs the rasteriser: a radial gradient,
/// a linear gradient with more than two stops (per-vertex
/// colours are exact only for two stops), a clip that cannot
/// ride a `PushClip` polygon (record 182: union clips, >32
/// flattened points), rotated text, or gradient-filled text.
/// Everything else goes through the vector pipeline.
pub fn svg_needs_raster(content: &SvgContent) -> bool {
    fn needs(paint: &SvgPaint) -> bool {
        match paint {
            SvgPaint::Gradient(def) => match &def.kind {
                GradientDefKind::Radial { .. } => true,
                GradientDefKind::Linear { .. } => def.stops.len() > 2,
            },
            _ => false,
        }
    }
    content.shapes.iter().any(|s| {
        needs(&s.fill) || needs(&s.stroke) || !clips_pushclip_ok(&s.clips)
    }) || content.texts.iter().any(|t| {
        needs(&t.fill)
            || matches!(t.fill, SvgPaint::Gradient(_))
            || t.rotated()
            || !clips_pushclip_ok(&t.clips)
    }) || content
        .images
        .iter()
        .any(|i| !clips_pushclip_ok(&i.clips))
}

/// The colour function for one shape's gradient paint: `p` is in
/// user units (the tessellator's space). `opacity` is the shape's
/// fill/stroke opacity product. Only linear gradients reach here
/// from the vector path (the caller routes the rest to the
/// rasteriser); radial gradients evaluate through the same
/// function for the rasteriser.
fn shape_gradient_color(
    def: &GradientDef,
    bbox: [f32; 4],
    viewport: (f32, f32),
    opacity: f32,
) -> impl Fn([f32; 2]) -> [f32; 4] + '_ {
    move |p| svg_gradient_color(def, bbox, viewport, opacity, p)
}

/// Tessellate every shape's fill + stroke into flat coloured
/// triangles, in user units. Gradient fills use per-vertex
/// colours (exact for two-stop linear gradients). A shape whose
/// paint is a gradient the vector path cannot express (radial,
/// >2 stops) is skipped here — the caller rasterises those.
/// > Any tessellation error aborts the whole svg (the caller falls
/// > back to the rasteriser, which tessellates with the same cap).
pub fn tessellate_svg_shapes(content: &SvgContent) -> Result<Vec<VectorVertex>, PathError> {
    let mut out = Vec::new();
    for shape in &content.shapes {
        out.extend(tessellate_svg_shape(shape, content.viewport)?);
    }
    Ok(out)
}

/// Tessellate one shape's fill + stroke into flat coloured
/// triangles, in user units. The vector path's half of
/// [`tessellate_svg_shapes`]: gradient fills use per-vertex
/// colours (exact for two-stop linear gradients). A shape whose
/// paint is a gradient the vector path cannot express (radial,
/// >2 stops) contributes nothing here — the caller rasterises
/// > those. Any tessellation error aborts this shape (the caller
/// > skips it and keeps the rest).
pub fn tessellate_svg_shape(
    shape: &SvgShape,
    viewport: (f32, f32),
) -> Result<Vec<VectorVertex>, PathError> {
    let mut out = Vec::new();
    {
        let bbox = match shape.path.bounds() {
            Some(b) => b,
            None => return Ok(out),
        };
        match &shape.fill {
            SvgPaint::None => {}
            SvgPaint::Solid(color) => {
                let color = *color;
                out.extend(tessellate_fill(&shape.path, shape.fill_rule, move |_| color)?);
            }
            SvgPaint::Gradient(def) => {
                // The vector path only carries two-stop linear
                // gradients; anything else is the rasteriser's.
                if matches!(def.kind, GradientDefKind::Linear { .. }) && def.stops.len() <= 2 {
                    let f = shape_gradient_color(
                        def,
                        bbox,
                        viewport,
                        shape.fill_opacity,
                    );
                    out.extend(tessellate_fill(&shape.path, shape.fill_rule, f)?);
                }
            }
        }
        match &shape.stroke {
            SvgPaint::None => {}
            SvgPaint::Solid(color) => {
                let color = *color;
                out.extend(tessellate_stroke(
                    &shape.path,
                    shape.stroke_width,
                    shape.cap,
                    shape.join,
                    shape.miter_limit,
                    move |_| color,
                )?);
            }
            SvgPaint::Gradient(def) => {
                if matches!(def.kind, GradientDefKind::Linear { .. }) && def.stops.len() <= 2 {
                    let f = shape_gradient_color(
                        def,
                        bbox,
                        viewport,
                        shape.stroke_opacity,
                    );
                    out.extend(tessellate_stroke(
                        &shape.path,
                        shape.stroke_width,
                        shape.cap,
                        shape.join,
                        shape.miter_limit,
                        f,
                    )?);
                }
            }
        }
    }
    Ok(out)
}

/// Rasterise one svg's content into an RGBA bitmap of `width` ×
/// `height` (the box's used size, in whole pixels). `view` maps
/// user units to bitmap pixels (the viewBox transform). `None`
/// when the bitmap is empty, oversize (> [`MAX_RASTER_PIXELS`]
/// px), or a shape fails to tessellate. Shapes paint in document
/// order (later shapes over earlier ones).
pub fn rasterize_svg_content(
    content: &SvgContent,
    view: Affine,
    width: u32,
    height: u32,
) -> Option<DecodedImage> {
    if width == 0 || height == 0 {
        return None;
    }
    if (width as usize).checked_mul(height as usize)? > MAX_RASTER_PIXELS {
        return None;
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let inv_view = affine_inverse(view)?;
    // Shapes, text, and images merged in document order
    // (record 182). Images were silently dropped here: the
    // Google G logo SVG is a clipPath + a data-URI PNG
    // `<image>`, so `<img src=*.svg>` decoded fully
    // transparent (2026-12-23).
    enum Item<'a> {
        Shape(&'a SvgShape),
        Text(&'a SvgTextRun),
        Image(&'a SvgImage),
    }
    let mut items: Vec<(usize, Item)> = Vec::new();
    for shape in &content.shapes {
        items.push((shape.order, Item::Shape(shape)));
    }
    for run in &content.texts {
        items.push((run.order, Item::Text(run)));
    }
    for image in &content.images {
        items.push((image.order, Item::Image(image)));
    }
    items.sort_by_key(|(order, _)| *order);
    for (_, item) in items {
        let (shape, run) = match item {
            Item::Shape(s) => (Some(s), None),
            Item::Text(t) => (None, Some(t)),
            Item::Image(image) => {
                rasterize_svg_image(&mut rgba, image, view, inv_view, width, height);
                (None, None)
            }
        };
        if let Some(shape) = shape {
            // Clipped shapes paint into a temp bitmap, then
            // composite through the clip mask (record 182) —
            // exact for union/nested/evenodd clips.
            if shape.clips.is_empty() {
                rasterize_shape(&mut rgba, shape, content.viewport, view, inv_view, width, height)
                    .ok()?;
            } else {
                let mut temp = vec![0u8; rgba.len()];
                rasterize_shape(&mut temp, shape, content.viewport, view, inv_view, width, height)
                    .ok()?;
                let mask = clip_mask(&shape.clips, inv_view, width, height);
                composite_masked(&mut rgba, &temp, &mask);
            }
        }
        if let Some(run) = run {
            rasterize_text_run(&mut rgba, run, content.viewport, view, inv_view, width, height);
        }
    }
    Some(DecodedImage {
        width,
        height,
        rgba,
    })
}

/// Composite one `<svg><image>` into the bitmap. Only
/// `data:` hrefs resolve here (a standalone SVG image has no
/// base URL / fetch layer — external hrefs in an inline svg
/// go through the display-list resource route instead).
/// The image rect is in user units; the view transform maps
/// it to bitmap pixels. Clips apply as a per-pixel mask.
fn rasterize_svg_image(
    rgba: &mut [u8],
    image: &SvgImage,
    view: Affine,
    inv_view: Affine,
    width: u32,
    height: u32,
) {
    let Some(bytes) = decode_data_uri(&image.href) else {
        return;
    };
    let Ok(decoded) = crate::image::decode_image(&bytes) else {
        return;
    };
    if decoded.width == 0 || decoded.height == 0 {
        return;
    }
    let mask = if image.clips.is_empty() {
        None
    } else {
        Some(clip_mask(&image.clips, inv_view, width, height))
    };
    for py in 0..height {
        for px in 0..width {
            if let Some(mask) = &mask
                && mask[(py as usize) * (width as usize) + px as usize] == 0
            {
                continue;
            }
            let (ux, uy) = inv_view.apply(px as f32 + 0.5, py as f32 + 0.5);
            let fx = (ux - image.x) / image.width;
            let fy = (uy - image.y) / image.height;
            if !(0.0..1.0).contains(&fx) || !(0.0..1.0).contains(&fy) {
                continue;
            }
            let sx = ((fx * decoded.width as f32) as u32).min(decoded.width - 1);
            let sy = ((fy * decoded.height as f32) as u32).min(decoded.height - 1);
            let src = ((sy as usize) * (decoded.width as usize) + sx as usize) * 4;
            let dst = ((py as usize) * (width as usize) + px as usize) * 4;
            let sa = decoded.rgba[src + 3] as f32 / 255.0;
            if sa <= 0.0 {
                continue;
            }
            for c in 0..3 {
                let s = decoded.rgba[src + c] as f32;
                let d = rgba[dst + c] as f32;
                rgba[dst + c] = (s * sa + d * (1.0 - sa)).round() as u8;
            }
            let da = rgba[dst + 3] as f32 / 255.0;
            rgba[dst + 3] = ((sa + da * (1.0 - sa)) * 255.0).round() as u8;
        }
    }
    let _ = view;
}

/// Decode a `data:` URI (base64 or percent-encoded) to bytes.
fn decode_data_uri(href: &str) -> Option<Vec<u8>> {
    let rest = href.trim().strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.to_ascii_lowercase().contains(";base64") {
        let mut out = Vec::new();
        let (mut acc, mut nbits) = (0u32, 0u32);
        for c in data.chars() {
            if c.is_whitespace() {
                continue;
            }
            let v = match c {
                'A'..='Z' => c as u32 - 'A' as u32,
                'a'..='z' => c as u32 - 'a' as u32 + 26,
                '0'..='9' => c as u32 - '0' as u32 + 52,
                '+' => 62,
                '/' => 63,
                '=' => break,
                _ => return None,
            };
            acc = (acc << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
        Some(out)
    } else {
        let bytes = data.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let Ok(v) = u8::from_str_radix(&data[i + 1..i + 3], 16)
            {
                out.push(v);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Some(out)
    }
}

/// Rasterise one shape (fill then stroke) into the bitmap.
/// Solid paints composite directly from their tessellated
/// triangles; gradient paints rasterise to a coverage mask and
/// evaluate the gradient per covered pixel — per-vertex colours
/// cannot express a radial gradient (every corner of a rect is
/// at offset ~1, so the centre would come out the end-stop
/// colour), and a multi-stop linear gradient is only exact
/// per-pixel too.
fn rasterize_shape(
    rgba: &mut [u8],
    shape: &SvgShape,
    viewport: (f32, f32),
    view: Affine,
    inv_view: Affine,
    width: u32,
    height: u32,
) -> Result<(), PathError> {
    let Some(bbox) = shape.path.bounds() else {
        return Ok(());
    };
    let map_view = |tris: &mut Vec<VectorVertex>| {
        for v in tris.iter_mut() {
            let (x, y) = view.apply(v.position[0], v.position[1]);
            v.position = [x, y];
        }
    };
    let mut paint = |tris: Vec<VectorVertex>,
                     paint: &SvgPaint,
                     opacity: f32|
     -> Result<(), PathError> {
        match paint {
            SvgPaint::None => Ok(()),
            SvgPaint::Solid(_) => {
                let mut tris = tris;
                map_view(&mut tris);
                rasterize_triangles_into(rgba, &tris, width, height);
                Ok(())
            }
            SvgPaint::Gradient(def) => {
                let mut tris = tris;
                map_view(&mut tris);
                let mask = rasterize_coverage(&tris, width, height);
                composite_gradient(rgba, &mask, def, bbox, viewport, opacity, inv_view, width);
                Ok(())
            }
        }
    };
    match &shape.fill {
        SvgPaint::None => {}
        SvgPaint::Solid(color) => {
            let color = *color;
            let tris = tessellate_fill(&shape.path, shape.fill_rule, move |_| color)?;
            paint(tris, &shape.fill, shape.fill_opacity)?;
        }
        SvgPaint::Gradient(_) => {
            let tris =
                tessellate_fill(&shape.path, shape.fill_rule, |_| [1.0, 1.0, 1.0, 1.0])?;
            paint(tris, &shape.fill, shape.fill_opacity)?;
        }
    }
    match &shape.stroke {
        SvgPaint::None => {}
        SvgPaint::Solid(color) => {
            let color = *color;
            let tris = tessellate_stroke(
                &shape.path,
                shape.stroke_width,
                shape.cap,
                shape.join,
                shape.miter_limit,
                move |_| color,
            )?;
            paint(tris, &shape.stroke, shape.stroke_opacity)?;
        }
        SvgPaint::Gradient(_) => {
            let tris = tessellate_stroke(
                &shape.path,
                shape.stroke_width,
                shape.cap,
                shape.join,
                shape.miter_limit,
                |_| [1.0, 1.0, 1.0, 1.0],
            )?;
            paint(tris, &shape.stroke, shape.stroke_opacity)?;
        }
    }
    Ok(())
}

/// Per-pixel clip mask (record 182): 255 where the pixel
/// centre (mapped back to user units) is inside every clip
/// level, 0 elsewhere. No antialiasing on the clip edge —
/// the vector route's shader test has the 1px AA band; the
/// raster route's edge is hard (documented).
fn clip_mask(clips: &[SvgClip], inv_view: Affine, width: u32, height: u32) -> Vec<u8> {
    let mut mask = vec![0u8; (width as usize) * (height as usize)];
    // Flatten each level once.
    let levels: Vec<Vec<(Vec<[f32; 2]>, bool)>> = clips
        .iter()
        .map(|level| {
            level
                .paths
                .iter()
                .map(|(path, rule)| (flatten_path(path), *rule == FillRule::EvenOdd))
                .collect()
        })
        .collect();
    for y in 0..height {
        for x in 0..width {
            let (ux, uy) = inv_view.apply(x as f32 + 0.5, y as f32 + 0.5);
            let inside = levels.iter().all(|level| {
                level
                    .iter()
                    .any(|(pts, even_odd)| point_in_polygon([ux, uy], pts, *even_odd))
            });
            if inside {
                mask[(y as usize) * (width as usize) + (x as usize)] = 255;
            }
        }
    }
    mask
}

/// Source-over `temp` onto `rgba` where `mask` is set.
fn composite_masked(rgba: &mut [u8], temp: &[u8], mask: &[u8]) {
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let idx = i * 4;
        let sa = temp[idx + 3] as f32 / 255.0;
        if sa <= 0.0 {
            continue;
        }
        let da = rgba[idx + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            continue;
        }
        for j in 0..3 {
            let sc = temp[idx + j] as f32 / 255.0;
            let dc = rgba[idx + j] as f32 / 255.0;
            let out = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            rgba[idx + j] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        rgba[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// Rasterise one text run (record 182): glyphs at their
/// anchored, transformed baseline positions, rotated by the
/// transform's rotation plus per-glyph `rotate`. Gradient
/// fills evaluate at the run origin (solid approximation,
/// like canvas text). The view transform's scale is folded
/// into glyph positions; glyph bitmaps are shaped at
/// `font_size` (which includes the element transform scale)
/// — the glyph key's font size is rescaled by the view scale
/// so bitmaps rasterise at device size.
#[allow(clippy::too_many_arguments)]
fn rasterize_text_run(
    rgba: &mut [u8],
    run: &SvgTextRun,
    viewport: (f32, f32),
    view: Affine,
    inv_view: Affine,
    width: u32,
    height: u32,
) {
    let color = match &run.fill {
        SvgPaint::None => return,
        SvgPaint::Solid(c) => *c,
        SvgPaint::Gradient(def) => {
            let bbox = [run.anchored_x(), run.y - run.font_size, run.width, run.font_size];
            svg_gradient_color(def, bbox, viewport, run.fill_opacity, [run.anchored_x(), run.y])
        }
    };
    let mask = if run.clips.is_empty() {
        None
    } else {
        Some(clip_mask(&run.clips, inv_view, width, height))
    };
    let rotation = run.transform.b.atan2(run.transform.a).to_degrees();
    // Glyph bitmaps shaped at user-unit size; rescale the key
    // to device size under the viewBox transform.
    let view_scale = (view.a * view.a + view.b * view.b).sqrt().max(0.01);
    for glyph in &run.glyphs {
        let mut key = glyph.key;
        key.font_size_bits = (run.font_size * view_scale).to_bits();
        let (ux, uy) = run
            .transform
            .apply(run.anchored_x() + glyph.x, run.y + glyph.y);
        let (dx, dy) = view.apply(ux, uy);
        crate::canvas::rasterize_svg_glyph(
            rgba,
            width,
            height,
            key,
            dx,
            dy,
            rotation + glyph.rotate,
            color,
            mask.as_deref(),
        );
    }
}

/// Source-over a gradient onto the bitmap wherever `mask` is
/// covered, evaluating the gradient at each pixel's user-space
/// position (the pixel centre mapped back through `inv_view`).
/// `opacity` is the shape's fill/stroke opacity product.
#[allow(clippy::too_many_arguments)]
fn composite_gradient(
    rgba: &mut [u8],
    mask: &[u8],
    def: &GradientDef,
    bbox: [f32; 4],
    viewport: (f32, f32),
    opacity: f32,
    inv_view: Affine,
    width: u32,
) {
    let w = width as usize;
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let x = (i % w) as f32 + 0.5;
        let y = (i / w) as f32 + 0.5;
        let (ux, uy) = inv_view.apply(x, y);
        let c = svg_gradient_color(def, bbox, viewport, opacity, [ux, uy]);
        let sa = (c[3] * m as f32 / 255.0).clamp(0.0, 1.0);
        if sa <= 0.0 {
            continue;
        }
        let idx = i * 4;
        let da = rgba[idx + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            continue;
        }
        for j in 0..3 {
            let sc = c[j].clamp(0.0, 1.0);
            let dc = rgba[idx + j] as f32 / 255.0;
            let out = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            rgba[idx + j] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        rgba[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// True when `bytes` look like an SVG document (Stage 15, M7
/// Phase 3, Rec 12): after a UTF-8 BOM / whitespace / XML
/// declaration / comments, the first element is `<svg`. The
/// `image` crate has no SVG decoder, so [`crate::image::
/// decode_image`] sniffs with this first and routes SVG bytes
/// to [`decode_svg_image`].
pub fn looks_like_svg(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let mut rest = text.trim_start();
    if let Some(stripped) = rest.strip_prefix('\u{feff}') {
        rest = stripped.trim_start();
    }
    // Skip an XML declaration and comments/doctype before the root.
    loop {
        if rest.starts_with("<?") {
            // XML declaration / `xml-stylesheet` PI.
            match rest.find("?>") {
                Some(end) => rest = rest[end + 2..].trim_start(),
                None => return false,
            }
        } else if rest.starts_with("<!--") {
            match rest.find("-->") {
                Some(end) => rest = rest[end + 3..].trim_start(),
                None => return false,
            }
        } else if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
            // Skip to the closing `>`, honouring an internal
            // subset (`[ <!ENTITY …> ]`) whose `>`s are not it.
            let mut depth = 0i32;
            let mut end = None;
            for (i, c) in rest.char_indices() {
                match c {
                    '[' => depth += 1,
                    ']' => depth -= 1,
                    '>' if depth <= 0 => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            match end {
                Some(end) => rest = rest[end + 1..].trim_start(),
                None => return false,
            }
        } else {
            break;
        }
    }
    rest.starts_with("<svg") && rest[4..].starts_with(|c: char| c.is_whitespace() || c == '>')
}

/// Decode standalone SVG bytes (an `<img src=*.svg>`, CSS
/// `background-image` / data-URI SVG, Rec 12) into an RGBA
/// bitmap at the SVG's intrinsic size: `width` / `height`
/// attributes when present (CSS units converted at 96dpi,
/// percentages fall back to the viewBox), else the `viewBox`
/// size, else the 300×150 default; one dimension plus a
/// viewBox keeps the aspect ratio. The bytes go through the
/// same `collect_svg_content` + rasteriser as inline SVG, with
/// the SVG document's OWN cascade resolved by the standalone
/// mini-cascade in `collect_svg_content` (presentation
/// attributes, its `<style>` elements, inline `style=""`,
/// inheritance). The page's stylesheet never reaches in,
/// exactly as in a browser — but the SVG's own paint
/// declarations absolutely apply: an empty style map with no
/// mini-cascade (the old code) made every shape fall back to
/// the initial black fill / no stroke, so coloured/white
/// artwork painted as black rectangles (Wikipedia wordmark +
/// sister icons, on-box 2026-12-20). `<foreignObject>`
/// content is skipped in this route (its boxes belong to a
/// document layout, which an external image has none of). The
/// full Stage 9 fetch gates already ran before the bytes
/// reached here — this is decode only, never a fetch
/// bypass.
pub fn decode_svg_image(bytes: &[u8]) -> Result<DecodedImage, crate::image::ImageError> {
    use crate::image::ImageError;
    let text = String::from_utf8_lossy(bytes);
    let dom = pluto_html::parse(&text);
    let svg_id = dom
        .all_node_ids()
        .into_iter()
        .find(|&id| dom.tag(id) == Some("svg"))
        .ok_or(ImageError::Empty)?;
    let parse_len = |name: &str| -> Option<f32> {
        let raw = dom.attr(svg_id, name)?.trim().to_ascii_lowercase();
        // Absolute CSS units at 96dpi; `%` / `em` have no basis
        // in a standalone image and fall back to the viewBox.
        let (num, factor) = [
            ("px", 1.0),
            ("pt", 96.0 / 72.0),
            ("pc", 16.0),
            ("mm", 96.0 / 25.4),
            ("cm", 96.0 / 2.54),
            ("in", 96.0),
        ]
        .iter()
        .find_map(|(unit, f)| raw.strip_suffix(unit).map(|n| (n, *f)))
        .unwrap_or((raw.as_str(), 1.0));
        num.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * factor)
            .filter(|v| *v > 0.0)
    };
    let view_box = dom.attr(svg_id, "viewBox").and_then(parse_view_box);
    let (w, h) = match (parse_len("width"), parse_len("height"), view_box) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(vb)) => (w, w * vb[3] / vb[2]),
        (None, Some(h), Some(vb)) => (h * vb[2] / vb[3], h),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, Some(vb)) => (vb[2], vb[3]),
        (None, None, None) => (300.0, 150.0),
    };
    let (w, h) = (w.round().max(1.0) as u32, h.round().max(1.0) as u32);
    if (w as usize).saturating_mul(h as usize) > MAX_RASTER_PIXELS {
        return Err(ImageError::TooLarge(
            (w as usize) * (h as usize) * 4,
        ));
    }
    // Empty style map on purpose: no document cascade ran, so
    // `collect_svg_content` resolves paint with its standalone
    // mini-cascade (the SVG's own `<style>` elements,
    // presentation attributes, inline `style=""`,
    // inheritance). Feeding it a pre-resolved map here would
    // bypass that cascade.
    let styles = SparseSecondaryMap::default();
    let content = collect_svg_content(&dom, svg_id, &styles, (w as f32, h as f32));
    let view = view_box_transform(
        w as f32,
        h as f32,
        view_box,
        dom.attr(svg_id, "preserveAspectRatio"),
    );
    match rasterize_svg_content(&content, view, w, h) {
        Some(img) => {
            if img.rgba.len() > crate::image::IMAGE_CACHE_BYTE_CAP {
                return Err(ImageError::TooLarge(img.rgba.len()));
            }
            Ok(img)
        }
        None => Err(ImageError::Empty),
    }
}

/// A fingerprint of one CSS gradient value (kind + stops):
/// the raster cache keys a radial `background-image` on it (plus
/// the element id and bitmap size), so a changed gradient
/// re-rasterises and an unchanged one reuses its bitmap. FNV-1a
/// over the raw bits — deterministic across runs, which is what
/// a cache key needs.
pub fn gradient_fingerprint(gradient: &Gradient) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |bits: u64| {
        hash ^= bits;
        hash = hash.wrapping_mul(0x100000001b3);
    };
    match &gradient.kind {
        GradientKind::Linear { angle_deg } => {
            mix(0);
            mix(angle_deg.to_bits() as u64);
        }
        GradientKind::Radial {
            center,
            shape,
            extent,
        } => {
            mix(1);
            mix(center.0.to_bits() as u64);
            mix(center.1.to_bits() as u64);
            mix(match shape {
                RadialShape::Circle => 0,
                RadialShape::Ellipse => 1,
            });
            mix(match extent {
                RadialExtent::ClosestSide => 0,
                RadialExtent::FarthestSide => 1,
                RadialExtent::ClosestCorner => 2,
                RadialExtent::FarthestCorner => 3,
            });
        }
    }
    for stop in &gradient.stops {
        mix(stop.offset.to_bits() as u64);
        // Record 114: stops hold parsed `Value`s — hash the
        // resolved RGBA for a concrete stop, or the text form
        // for a deferred/unresolved one.
        match pluto_css::value_to_rgba(&stop.color) {
            Some((r, g, b, a)) => {
                mix(r.to_bits() as u64);
                mix(g.to_bits() as u64);
                mix(b.to_bits() as u64);
                mix(a.to_bits() as u64);
            }
            None => {
                for b in format!("{}", stop.color).bytes() {
                    mix(b as u64);
                }
            }
        }
    }
    hash
}

/// A fingerprint of one `<svg>` subtree: tags + the SVG
/// attributes that affect paint, in document order. The raster
/// cache keys on it (plus the element id and bitmap size), so a
/// JS mutation that changes a `d` or a `fill` re-rasterises, and
/// an unchanged subtree reuses its bitmap. `Dom` exposes no
/// attribute enumeration, so the fingerprint hashes a fixed list
/// of the attribute names paint reads.
pub fn svg_fingerprint(dom: &Dom, svg_id: DomId) -> u64 {
    const ATTRS: &[&str] = &[
        "d", "points", "cx", "cy", "r", "rx", "ry", "x", "y", "width", "height", "x1", "y1",
        "x2", "y2", "fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin",
        "stroke-miterlimit", "fill-rule", "fill-opacity", "stroke-opacity", "opacity",
        "transform", "viewBox", "preserveAspectRatio", "stop-color", "stop-opacity", "offset",
        "gradientTransform", "gradientUnits", "href", "xlink:href", "id", "class", "style", "display",
        // Record 182: text + clip content.
        "clip-path", "clip-rule", "clipPathUnits", "text-anchor", "dominant-baseline",
        "font-family", "font-size", "font-weight", "font-style", "letter-spacing", "dx", "dy",
        "rotate", "textLength", "lengthAdjust",
    ];
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    };
    fn walk(dom: &Dom, id: DomId, mix: &mut impl FnMut(&[u8])) {
        if let Some(tag) = dom.tag(id) {
            mix(tag.as_bytes());
        }
        if let Some(text) = dom.text(id) {
            mix(text.as_bytes());
        }
        for name in ATTRS {
            if let Some(v) = dom.attr(id, name) {
                mix(name.as_bytes());
                mix(v.as_bytes());
            }
        }
        for &child in dom.children(id) {
            walk(dom, child, mix);
        }
    }
    walk(dom, svg_id, &mut mix);
    hash
}

/// The worker-side memo for rasterised SVG bitmaps, owned by the
/// layout actor: keyed by (element, bitmap size, content
/// fingerprint), so a scroll re-collect reuses the bitmap (and
/// the tab thread skips the `ResourceReady` re-send — the id is
/// deterministic, so the shell already holds the pixels), while
/// a resize or a content change re-rasterises. Bounded: past 128
/// entries the whole cache clears (simple, and a page with 128
/// live SVGs re-rasterises once — bounded work either way).
#[derive(Debug, Default)]
pub struct SvgRasterCache {
    map: HashMap<(u32, u32, u32, u64), (ResourceId, Resource)>,
}

impl SvgRasterCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn key(dom: DomId, width: u32, height: u32, fingerprint: u64) -> (u32, u32, u32, u64) {
        (
            dom.data().as_ffi() as u32,
            width,
            height,
            fingerprint,
        )
    }

    pub fn get(
        &self,
        dom: DomId,
        width: u32,
        height: u32,
        fingerprint: u64,
    ) -> Option<(ResourceId, &Resource)> {
        self.map
            .get(&Self::key(dom, width, height, fingerprint))
            .map(|(id, r)| (*id, r))
    }

    pub fn insert(
        &mut self,
        dom: DomId,
        width: u32,
        height: u32,
        fingerprint: u64,
        id: ResourceId,
        resource: Resource,
    ) {
        if self.map.len() >= 128 {
            self.map.clear();
        }
        self.map
            .insert(Self::key(dom, width, height, fingerprint), (id, resource));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluto_css::parse_value;
    use pluto_html::parse as parse_html;
    use pluto_layout::{ElementState, LayoutTree, Theme};

    fn svg_dom(html: &str) -> (Dom, DomId) {
        let dom = parse_html(html);
        // Find the first <svg> element (the document root's child
        // in these test documents).
        let mut found = None;
        fn walk(dom: &Dom, id: DomId, found: &mut Option<DomId>) {
            if found.is_some() {
                return;
            }
            if dom.tag(id) == Some("svg") {
                *found = Some(id);
                return;
            }
            for &child in dom.children(id) {
                walk(dom, child, found);
            }
        }
        let root = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("html"))
            .expect("html root");
        walk(&dom, root, &mut found);
        (dom, found.expect("an <svg> element"))
    }

    fn layout_for(dom: &Dom) -> LayoutTree {
        let sheet = pluto_css::Stylesheet::parse("");
        LayoutTree::build_with_state(dom, &sheet, 800.0, 600.0, &ElementState::default(), Theme::Light)
            .expect("layout builds")
    }

    #[test]
    fn view_box_transform_meet_centers_and_slice_crops() {
        // 200x100 box, 100x100 viewBox, meet: scale 1, centered
        // horizontally (50px margins each side).
        let t = view_box_transform(200.0, 100.0, Some([0.0, 0.0, 100.0, 100.0]), None);
        assert_eq!(t.apply(0.0, 0.0), (50.0, 0.0));
        assert_eq!(t.apply(100.0, 100.0), (150.0, 100.0));
        // slice: scale 2, centered vertically (-50px top).
        let t = view_box_transform(
            200.0,
            100.0,
            Some([0.0, 0.0, 100.0, 100.0]),
            Some("xMidYMid slice"),
        );
        assert_eq!(t.apply(0.0, 0.0), (0.0, -50.0));
        // none: non-uniform scale, no centering.
        let t = view_box_transform(
            200.0,
            100.0,
            Some([0.0, 0.0, 100.0, 100.0]),
            Some("none"),
        );
        assert_eq!(t.apply(100.0, 100.0), (200.0, 100.0));
        // No viewBox: identity.
        assert_eq!(
            view_box_transform(200.0, 100.0, None, None),
            Affine::identity()
        );
        // viewBox with an offset: scale 2, and the viewBox
        // origin maps to the viewport origin (no slack to
        // centre within, so the alignment is a no-op).
        let t = view_box_transform(100.0, 100.0, Some([10.0, 20.0, 50.0, 50.0]), None);
        assert_eq!(t.apply(10.0, 20.0), (0.0, 0.0));
        assert_eq!(t.apply(60.0, 70.0), (100.0, 100.0));
    }

    #[test]
    fn svg_transform_parses_and_composes_left_to_right() {
        // translate(10, 20) then scale(2): a point is scaled
        // first (in the translated system), then translated.
        let t = parse_svg_transform("translate(10 20) scale(2)");
        assert_eq!(t.apply(1.0, 1.0), (12.0, 22.0));
        let r = parse_svg_transform("rotate(90)");
        let (x, y) = r.apply(1.0, 0.0);
        assert!((x - 0.0).abs() < 1e-5 && (y - 1.0).abs() < 1e-5);
        let m = parse_svg_transform("matrix(1 0 0 1 5 6)");
        assert_eq!(m.apply(0.0, 0.0), (5.0, 6.0));
        // Garbage is the identity, never an error.
        assert_eq!(parse_svg_transform("bogus(1 2"), Affine::identity());
    }

    #[test]
    fn collect_svg_content_resolves_shapes_and_paints() {
        let html = r#"<svg viewBox="0 0 100 100" width="100" height="100">
            <rect x="10" y="10" width="80" height="80" fill="red"/>
            <circle cx="50" cy="50" r="20" fill="blue" stroke="black" stroke-width="2"/>
            <path d="M 0 0 L 10 10" stroke="green" fill="none"/>
            <g transform="translate(5 5)"><rect x="0" y="0" width="10" height="10" fill="yellow"/></g>
        </svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert_eq!(content.shapes.len(), 4);
        // The rect: solid red fill, no stroke.
        assert!(matches!(content.shapes[0].fill, SvgPaint::Solid(c) if c[0] > 0.9));
        assert!(matches!(content.shapes[0].stroke, SvgPaint::None));
        // The circle: blue fill + black stroke, width 2.
        assert!(matches!(content.shapes[1].stroke, SvgPaint::Solid(_)));
        assert_eq!(content.shapes[1].stroke_width, 2.0);
        // The path: no fill, green stroke.
        assert!(matches!(content.shapes[2].fill, SvgPaint::None));
        assert!(matches!(content.shapes[2].stroke, SvgPaint::Solid(c) if c[1] > 0.3));
        // The grouped rect: translated by (5, 5).
        let bounds = content.shapes[3].path.bounds().expect("bounds");
        assert!((bounds[0] - 5.0).abs() < 1e-5 && (bounds[1] - 5.0).abs() < 1e-5);
    }

    #[test]
    fn gradient_def_parses_and_evaluates() {
        let html = r#"<svg viewBox="0 0 100 100" width="100" height="100"><defs>
            <linearGradient id="g1" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color="red"/>
                <stop offset="1" stop-color="blue"/>
            </linearGradient>
            <radialGradient id="g2" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0" stop-color="white"/>
                <stop offset="1" stop-color="black"/>
            </radialGradient>
        </defs>
        <rect x="0" y="0" width="100" height="100" fill="url(#g1)"/>
        <circle cx="50" cy="50" r="40" fill="url(#g2)"/>
        </svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert_eq!(content.shapes.len(), 2);
        // The linear gradient is vector-eligible (2 stops); the
        // radial one is what forces the raster route below.
        assert!(!svg_needs_raster(&SvgContent {
            shapes: vec![content.shapes[0].clone()],
            texts: Vec::new(),
            viewport: content.viewport,
            images: Vec::new(),
        }));
        match &content.shapes[0].fill {
            SvgPaint::Gradient(def) => {
                assert_eq!(def.stops.len(), 2);
                let bbox = content.shapes[0].path.bounds().unwrap();
                let left = svg_gradient_color(def, bbox, (100.0, 100.0), 1.0, [0.0, 50.0]);
                let right = svg_gradient_color(def, bbox, (100.0, 100.0), 1.0, [100.0, 50.0]);
                assert!(left[0] > 0.9 && left[2] < 0.1, "left is red: {left:?}");
                assert!(right[2] > 0.9 && right[0] < 0.1, "right is blue: {right:?}");
            }
            other => panic!("rect fill should be a gradient, got {other:?}"),
        }
        // The radial gradient forces the raster route.
        assert!(matches!(content.shapes[1].fill, SvgPaint::Gradient(_)));
        assert!(svg_needs_raster(&content));
        // A missing gradient id paints nothing.
        let html2 = r#"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10" fill="url(#nope)"/></svg>"#;
        let (dom2, svg2) = svg_dom(html2);
        let tree2 = layout_for(&dom2);
        let content2 = collect_svg_content(&dom2, svg2, &tree2.node_styles, (10.0, 10.0));
        assert!(content2.shapes.is_empty(), "unresolvable url paints nothing");
    }

    #[test]
    fn rasterize_known_svg_produces_expected_pixels() {
        // A GitHub-style icon set: a star path, a circle, and a
        // rect — rasterised at 16x16, the icon size.
        let html = r#"<svg viewBox="0 0 16 16" width="16" height="16">
            <path d="M8 1 L9.6 5.6 L14.5 5.8 L10.8 9 L12.2 13.8 L8 11 L3.8 13.8 L5.2 9 L1.5 5.8 L6.4 5.6 Z" fill="black"/>
            <circle cx="13" cy="3" r="2" fill="red"/>
        </svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (16.0, 16.0));
        assert_eq!(content.shapes.len(), 2);
        assert!(!svg_needs_raster(&content));
        let view = view_box_transform(16.0, 16.0, Some([0.0, 0.0, 16.0, 16.0]), None);
        let img = rasterize_svg_content(&content, view, 16, 16).expect("rasterises");
        assert_eq!(img.width, 16);
        assert_eq!(img.height, 16);
        assert_eq!(img.rgba.len(), 16 * 16 * 4);
        // The star's centre (8, 8) is black; the red dot's centre
        // (13, 3) is red; a corner is transparent.
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 16 + x) * 4;
            [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
        };
        let centre = px(8, 8);
        assert_eq!(centre[3], 255, "star centre is opaque: {centre:?}");
        assert!(centre[0] < 40 && centre[1] < 40 && centre[2] < 40);
        let dot = px(13, 3);
        assert!(dot[0] > 200 && dot[3] == 255, "red dot: {dot:?}");
        assert_eq!(px(0, 0)[3], 0, "corner is transparent");
        // Non-empty: a real icon has both painted and clear pixels.
        let painted = img.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
        assert!(painted > 10 && painted < 256, "painted pixels: {painted}");
    }

    #[test]
    fn rasterize_radial_gradient_svg() {
        let html = r#"<svg viewBox="0 0 100 100" width="100" height="100"><defs>
            <radialGradient id="rg" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0" stop-color="white"/>
                <stop offset="1" stop-color="black"/>
            </radialGradient>
        </defs><rect x="0" y="0" width="100" height="100" fill="url(#rg)"/></svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert!(svg_needs_raster(&content));
        let view = view_box_transform(100.0, 100.0, Some([0.0, 0.0, 100.0, 100.0]), None);
        let img = rasterize_svg_content(&content, view, 100, 100).expect("rasterises");
        let centre = (50 * 100 + 50) * 4;
        assert!(img.rgba[centre] > 200, "radial centre is white");
        assert!(img.rgba[0] < 55, "radial corner is black");
    }

    #[test]
    fn raster_refuses_oversize_bitmaps() {
        let html = r#"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="10" height="10" fill="red"/></svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (10.0, 10.0));
        let view = Affine::identity();
        // 5000x5000 = 25M px > 16.7M cap.
        assert!(rasterize_svg_content(&content, view, 5000, 5000).is_none());
        assert!(rasterize_svg_content(&content, view, 10, 10).is_some());
    }

    #[test]
    fn svg_fingerprint_changes_with_content() {
        let a = r#"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="5" height="5" fill="red"/></svg>"#;
        let b = r#"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="5" height="5" fill="blue"/></svg>"#;
        let (dom_a, svg_a) = svg_dom(a);
        let (dom_b, svg_b) = svg_dom(b);
        let fa = svg_fingerprint(&dom_a, svg_a);
        let fb = svg_fingerprint(&dom_b, svg_b);
        assert_ne!(fa, fb);
        assert_eq!(fa, svg_fingerprint(&dom_a, svg_a), "deterministic");
    }

    #[test]
    fn parse_value_gradient_is_shared_with_css() {
        // The CSS gradient type parses through the same value
        // parser the layout cascade uses (Rec 7 wiring check).
        assert!(matches!(
            parse_value("linear-gradient(90deg, red, blue)"),
            pluto_css::Value::Gradient(_)
        ));
    }

    // ---- Stage 15 (M7 Phase 3, Rec 10/12) ----

    #[test]
    fn use_clones_the_referenced_shape() {
        let html = r##"<svg viewBox="0 0 100 100">
            <defs><rect id="box" x="10" y="10" width="20" height="20" fill="red"/></defs>
            <use href="#box" x="30" y="0"/>
        </svg>"##;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        // The def itself paints nothing; the <use> clones it once.
        assert_eq!(content.shapes.len(), 1, "one cloned rect");
        let bbox = content.shapes[0].path.bounds().unwrap();
        assert_eq!((bbox[0], bbox[1]), (40.0, 10.0), "use x/y translate the clone");
    }

    #[test]
    fn use_with_xlink_href_and_symbol_expands() {
        let html = r##"<svg viewBox="0 0 100 100">
            <symbol id="dot"><circle cx="5" cy="5" r="5" fill="blue"/></symbol>
            <use xlink:href="#dot" x="10" y="10"/>
        </svg>"##;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert_eq!(content.shapes.len(), 1);
        let bbox = content.shapes[0].path.bounds().unwrap();
        assert_eq!((bbox[0], bbox[1]), (10.0, 10.0));
    }

    #[test]
    fn decode_svg_image_composites_data_uri_image_with_clip() {
        // Google G logo shape (2026-12-23): clipPath + a
        // data-URI PNG <image> clipped to it. The rasteriser
        // dropped <image> entirely, decoding fully transparent.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="48" height="48" viewBox="0 0 48 48"><defs><clipPath id="a"><path d="M0 0h24v48H0z"/></clipPath></defs><g clip-path="url(#a)"><image width="48" height="48" xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII="/></g></svg>"##;
        let img = decode_svg_image(svg).expect("SVG decodes");
        assert_eq!((img.width, img.height), (48, 48));
        let px = |x: usize, y: usize| &img.rgba[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4];
        assert_eq!(px(12, 24), [255, 0, 0, 255], "inside clip paints red");
        assert_eq!(px(36, 24)[3], 0, "outside clip stays transparent");
    }

    #[test]
    fn use_cycle_is_refused_not_looped() {
        // A <use> referencing itself, and two <use>s referencing
        // each other: both must collect zero shapes and return.
        let html = r##"<svg viewBox="0 0 100 100">
            <use id="self" href="#self" x="0" y="0"/>
            <use id="a" href="#b" x="0" y="0"/>
            <use id="b" href="#a" x="0" y="0"/>
        </svg>"##;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert!(content.shapes.is_empty(), "cyclic uses paint nothing");
    }

    #[test]
    fn use_with_external_href_is_skipped() {
        let html = r#"<svg viewBox="0 0 100 100">
            <use href="icons.svg#box" x="0" y="0"/>
        </svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert!(content.shapes.is_empty(), "external <use> is same-document-only");
    }

    #[test]
    fn svg_image_is_collected_with_rect_and_href() {
        let html = r#"<svg viewBox="0 0 100 100">
            <image href="photo.png" x="5" y="6" width="40" height="30"/>
            <image xlink:href="other.png" x="0" y="0" width="10" height="10"/>
        </svg>"#;
        let (dom, svg) = svg_dom(html);
        let tree = layout_for(&dom);
        let content = collect_svg_content(&dom, svg, &tree.node_styles, (100.0, 100.0));
        assert_eq!(content.images.len(), 2);
        assert_eq!(content.images[0].href, "photo.png");
        assert_eq!(
            (content.images[0].x, content.images[0].y, content.images[0].width, content.images[0].height),
            (5.0, 6.0, 40.0, 30.0)
        );
        assert_eq!(content.images[1].href, "other.png");
    }

    #[test]
    fn decode_svg_image_rasterises_at_intrinsic_size() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10"><rect x="0" y="0" width="20" height="10" fill="red"/></svg>"#;
        assert!(looks_like_svg(svg));
        let img = decode_svg_image(svg).expect("SVG decodes");
        assert_eq!((img.width, img.height), (20, 10));
        // The PAGE's stylesheet never rides an external SVG, but
        // the SVG's own cascade does: the `fill="red"`
        // presentation attribute applies (2026-12-20 fix — an
        // empty style map with no mini-cascade painted every
        // external SVG shape with the initial black fill:
        // Wikipedia's wordmark/sister icons as black rectangles
        // on-box).
        assert_eq!(&img.rgba[0..4], &[255, 0, 0, 255], "red rect, not black");
    }

    #[test]
    fn decode_svg_image_applies_own_style_sheet_inheritance_and_none() {
        // <style> class rule (white ground — the shape that used
        // to paint the whole icon black), inherited fill from
        // <g>, inline style, and fill=none + stroke.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10"><style>.ground { fill: #ffffff; } .ink { fill: rgb(0, 0, 255); }</style><rect class="ground" x="0" y="0" width="40" height="10"/><g fill="#00ff00"><rect x="2" y="2" width="6" height="6"/></g><rect class="ink" x="12" y="2" width="6" height="6"/><rect x="22" y="2" width="6" height="6" style="fill: #ff00ff"/><rect x="32" y="1" width="6" height="8" fill="none" stroke="#000000" stroke-width="2"/></svg>"##;
        let img = decode_svg_image(svg).expect("SVG decodes");
        let px = |x: usize, y: usize| {
            let i = (y * img.width as usize + x) * 4;
            [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
        };
        assert_eq!(px(0, 0), [255, 255, 255, 255], "style-sheet white ground");
        assert_eq!(px(5, 5), [0, 255, 0, 255], "inherited g fill");
        assert_eq!(px(15, 5), [0, 0, 255, 255], "class rule fill");
        assert_eq!(px(25, 5), [255, 0, 255, 255], "inline style fill");
        assert_eq!(px(35, 5), [255, 255, 255, 255], "fill=none centre stays ground");
        assert_eq!(px(32, 5), [0, 0, 0, 255], "stroke paints");
    }

    #[test]
    fn decode_svg_image_uses_view_box_without_width_height() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 6"><circle cx="4" cy="3" r="3" fill="blue"/></svg>"#;
        let img = decode_svg_image(svg).expect("SVG decodes");
        assert_eq!((img.width, img.height), (8, 6));
    }

    fn px(img: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
    }

    #[test]
    fn decode_svg_image_paints_own_styles_not_black() {
        // A Wikipedia-portal-style logo: white background path,
        // class-styled shapes from the SVG's own `<style>`,
        // inherited group fill, inline style, currentColor, a
        // stroke-only ring, and a display:none layer. Every one
        // of these painted black (or at all) before the
        // standalone cascade.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20" viewBox="0 0 60 20">
          <style>.bg{fill:#ffffff}.brand{fill:#3366cc} g .dot{fill:#00aa00}</style>
          <rect class="bg" x="0" y="0" width="60" height="20"/>
          <rect class="brand" x="2" y="2" width="10" height="10"/>
          <g fill="#ff8800"><rect x="14" y="2" width="10" height="10"/>
            <circle class="dot" cx="29" cy="7" r="4"/></g>
          <rect x="36" y="2" width="10" height="10" style="fill:#8800ff"/>
          <g color="#123456"><rect x="48" y="2" width="10" height="10" fill="currentColor"/></g>
          <rect x="2" y="14" width="56" height="5" fill="#000000" display="none"/>
        </svg>"##;
        let img = decode_svg_image(svg).expect("SVG decodes");
        assert_eq!(px(&img, 0, 0), [255, 255, 255, 255], "white bg, not black rect");
        assert_eq!(px(&img, 5, 5), [0x33, 0x66, 0xcc, 255], "class fill from <style>");
        assert_eq!(px(&img, 18, 5), [255, 136, 0, 255], "inherited g fill");
        assert_eq!(px(&img, 29, 7), [0, 170, 0, 255], "descendant selector");
        assert_eq!(px(&img, 40, 5), [136, 0, 255, 255], "inline style fill");
        assert_eq!(px(&img, 52, 5), [0x12, 0x34, 0x56, 255], "currentColor");
        assert_eq!(px(&img, 30, 16), [255, 255, 255, 255], "display:none layer skipped");
    }

    #[test]
    fn decode_svg_image_stroke_none_and_opacity() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">
          <rect x="2" y="2" width="16" height="16" fill="none" stroke="#ff0000" stroke-width="2"/>
          <g opacity="0.5"><rect x="6" y="6" width="8" height="8" fill="#0000ff"/></g>
        </svg>"##;
        let img = decode_svg_image(svg).expect("SVG decodes");
        assert_eq!(px(&img, 2, 10), [255, 0, 0, 255], "stroke paints");
        assert_eq!(px(&img, 4, 4)[3], 0, "fill=none interior stays transparent");
        assert_eq!(px(&img, 10, 10), [0, 0, 255, 128], "group opacity applies");
    }

    #[test]
    fn decode_svg_image_gradient_stop_styles_and_href() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 20 10">
          <defs>
            <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
              <stop offset="0" style="stop-color:#ff0000"/>
              <stop offset="1" stop-color="#0000ff"/>
            </linearGradient>
            <linearGradient id="g2" href="#g" x1="0" y1="0" x2="0" y2="1"/>
          </defs>
          <rect x="0" y="0" width="10" height="10" fill="url(#g)"/>
          <rect x="10" y="0" width="10" height="10" fill="url(#g2)"/>
        </svg>"##;
        let img = decode_svg_image(svg).expect("SVG decodes");
        let left = px(&img, 0, 5);
        assert!(left[0] > 200 && left[2] < 60, "red stop via style: {left:?}");
        let top = px(&img, 15, 0);
        assert!(top[0] > 200 && top[2] < 60, "href-inherited stops: {top:?}");
    }

    #[test]
    fn symbol_use_scales_view_box_to_use_size() {
        // Sprite form: symbol viewBox 0 0 24 24 used at 12x12,
        // fill inherited from the `<use>`.
        let content = collect(
            "<svg width=100 height=100><defs>\
             <symbol id='i' viewBox='0 0 24 24'><rect x='0' y='0' width='24' height='24'/></symbol></defs>\
             <use href='#i' x=10 y=20 width=12 height=12 fill='#00ff00'/></svg>",
        );
        assert_eq!(content.shapes.len(), 1);
        let bbox = content.shapes[0].path.bounds().unwrap();
        assert_eq!((bbox[0], bbox[1], bbox[2], bbox[3]), (10.0, 20.0, 12.0, 12.0));
        assert!(
            matches!(content.shapes[0].fill, SvgPaint::Solid(c) if c[1] > 0.9),
            "use fill inherits into symbol: {:?}",
            content.shapes[0].fill
        );
    }

    #[test]
    fn nested_svg_view_box_scales_content() {
        let content = collect(
            "<svg width=100 height=100>\
             <svg x=10 y=10 width=50 height=50 viewBox='0 0 100 100'>\
             <rect x=0 y=0 width=100 height=100 fill=red/></svg></svg>",
        );
        assert_eq!(content.shapes.len(), 1);
        let bbox = content.shapes[0].path.bounds().unwrap();
        assert_eq!((bbox[0], bbox[1], bbox[2], bbox[3]), (10.0, 10.0, 50.0, 50.0));
    }

    #[test]
    fn decode_svg_image_intrinsic_units_and_aspect() {
        let img = decode_svg_image(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="1in" viewBox="0 0 200 100"><rect width="200" height="100" fill="red"/></svg>"#,
        )
        .expect("SVG decodes");
        assert_eq!((img.width, img.height), (96, 48), "inches + viewBox aspect");
        assert!(looks_like_svg(
            b"<?xml version=\"1.0\"?><!DOCTYPE svg [ <!ENTITY x \"y\"> ]><svg></svg>"
        ));
    }

    #[test]
    fn looks_like_svg_rejects_png_and_plain_text() {
        assert!(!looks_like_svg(b"not an image at all"));
        assert!(!looks_like_svg(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
        assert!(looks_like_svg(b"  <?xml version=\"1.0\"?>\n<svg></svg>"));
        assert!(!looks_like_svg(b"<html><svg></svg></html>"));
    }

    fn collect(html: &str) -> SvgContent {
        let (dom, svg) = svg_dom(html);
        let layout = layout_for(&dom);
        collect_svg_content(&dom, svg, &layout.node_styles, (200.0, 100.0))
    }

    #[test]
    fn record182_svg_text_anchor_tspan_and_dx() {
        let content = collect(
            "<svg width=200 height=100>             <text x=100 y=50 text-anchor=middle font-size=20>Hi</text>             <text x=10 y=20 font-size=10>A<tspan dx=5 dy=5>B</tspan><tspan x=10 y=40>C</tspan></text>             </svg>",
        );
        assert_eq!(content.texts.len(), 4, "runs: {:?}", content.texts.iter().map(|t| &t.text).collect::<Vec<_>>());
        let hi = &content.texts[0];
        assert!(hi.width > 0.0 && !hi.glyphs.is_empty());
        // Middle anchor: anchored start is half the width left of x.
        assert!((hi.anchored_x() - (100.0 - hi.width / 2.0)).abs() < 0.01);
        assert_eq!(hi.y, 50.0);
        let b = &content.texts[2];
        let a = &content.texts[1];
        assert!((b.x - (a.x + a.width + 5.0)).abs() < 0.01, "dx offsets tspan");
        assert_eq!(b.y, 25.0, "dy offsets tspan");
        let c = &content.texts[3];
        assert_eq!((c.x, c.y), (10.0, 40.0), "absolute tspan x/y");
        // End anchor.
        let content = collect("<svg><text x=100 y=10 text-anchor=end>Hi</text></svg>");
        let run = &content.texts[0];
        assert!((run.anchored_x() + run.width - 100.0).abs() < 0.01);
    }

    #[test]
    fn record182_svg_text_css_font_and_fill() {
        let (dom, svg) = svg_dom(
            "<svg width=200 height=100><text x=50 y=50>Yo</text></svg>",
        );
        let sheet = pluto_css::Stylesheet::parse(
            "text { font-size: 30px; fill: rgb(255,0,0); text-anchor: middle; }",
        );
        let layout = LayoutTree::build_with_state(
            &dom, &sheet, 800.0, 600.0, &ElementState::default(), Theme::Light,
        )
        .expect("layout builds");
        let content = collect_svg_content(&dom, svg, &layout.node_styles, (200.0, 100.0));
        let run = &content.texts[0];
        assert_eq!(run.font_size, 30.0);
        assert!(matches!(run.fill, SvgPaint::Solid(c) if c[0] > 0.9 && c[1] < 0.1));
        assert_eq!(run.anchor, TextAnchor::Middle);
    }

    #[test]
    fn record182_clip_path_user_space_and_object_bbox() {
        let content = collect(
            "<svg width=200 height=100><defs>             <clipPath id=u><rect x=0 y=0 width=50 height=\"100\"/></clipPath>             <clipPath id=o clipPathUnits=objectBoundingBox><rect x=0 y=0 width=0.5 height=\"1\"/></clipPath>             </defs>             <rect x=0 y=0 width=200 height=\"100\" fill=red clip-path='url(#u)'/>             <rect x=100 y=0 width=100 height=\"100\" fill=blue clip-path='url(#o)'/>             </svg>",
        );
        assert_eq!(content.shapes.len(), 2);
        let u = &content.shapes[0].clips;
        assert_eq!(u.len(), 1);
        assert!(u[0].contains(25.0, 50.0), "clip paths: {:?}", u[0].paths.iter().map(|(p,r)| (p.bounds(), format!("{r:?}"))).collect::<Vec<_>>());
        assert!(!u[0].contains(75.0, 50.0), "userSpace clip cuts at x=50");
        let o = &content.shapes[1].clips;
        // OBB: half of the 100-wide rect at x=100 -> clip to x<150.
        assert!(o[0].contains(125.0, 50.0));
        assert!(!o[0].contains(175.0, 50.0));
        // Simple clips ride PushClip; no raster needed.
        assert!(!svg_needs_raster(&content));
    }

    #[test]
    fn record182_clip_rule_evenodd_and_nested_intersect() {
        let content = collect(
            "<svg width=200 height=100><defs>             <clipPath id=e><path clip-rule=evenodd d='M0 0H100V100H0Z M25 25H75V75H25Z'/></clipPath>             <clipPath id=n><rect x=0 y=0 width=60 height=\"100\"/></clipPath>             </defs>             <g clip-path='url(#n)'><rect x=0 y=0 width=200 height=\"100\" fill=red clip-path='url(#e)'/></g>             </svg>",
        );
        let clips = &content.shapes[0].clips;
        assert_eq!(clips.len(), 2, "group + element clips intersect");
        assert!(clips[0].contains(10.0, 50.0) && clips[1].contains(10.0, 50.0));
        // Evenodd hole at centre: outer level passes, inner fails.
        assert!(!clips[1].contains(50.0, 50.0), "evenodd hole");
        // Beyond the group clip.
        assert!(!clips[0].contains(80.0, 50.0));
        // Raster pixels: hole + outside-group are transparent,
        // the ring inside both is red.
        let img = rasterize_svg_content(&content, Affine::identity(), 200, 100).expect("raster");
        let px = |x: usize, y: usize| img.rgba[(y * 200 + x) * 4 + 3];
        assert_eq!(px(10, 50), 255);
        assert_eq!(px(50, 50), 0, "evenodd hole paints nothing");
        assert_eq!(px(80, 50), 0, "group clip paints nothing");
    }

    #[test]
    fn record182_svg_text_rasterizes_and_clips() {
        let content = collect(
            "<svg width=200 height=100><defs><clipPath id=c><rect x=0 y=0 width=30 height=\"100\"/></clipPath></defs>             <text x=10 y=60 font-size=40 fill=black clip-path='url(#c)'>WWW</text></svg>",
        );
        assert_eq!(content.texts.len(), 1);
        let img = rasterize_svg_content(&content, Affine::identity(), 200, 100).expect("raster");
        let alpha = |x: usize, y: usize| img.rgba[(y * 200 + x) * 4 + 3];
        let left: u32 = (0..30).map(|x| (0..100).filter(|&y| alpha(x, y) > 0).count() as u32).sum();
        let right: u32 = (30..200).map(|x| (0..100).filter(|&y| alpha(x, y) > 0).count() as u32).sum();
        assert!(left > 0, "glyph pixels inside clip");
        assert_eq!(right, 0, "no glyph pixels outside clip");
    }

    #[test]
    fn record182_text_length_and_rotate() {
        let content = collect(
            "<svg><text x=0 y=20 textLength=100>Hi</text>             <text x=0 y=50 rotate='0 45'>AB</text></svg>",
        );
        assert!((content.texts[0].width - 100.0).abs() < 0.01);
        assert_eq!(content.texts[1].glyphs[0].rotate, 0.0);
        assert_eq!(content.texts[1].glyphs[1].rotate, 45.0);
        assert!(content.texts[1].rotated());
        assert!(svg_needs_raster(&content), "rotated text rasters");
    }
}

/// Resolve a document-level `clip-path: url(#name)` for an
/// HTML box (record 182): clip levels in layout space, where
/// `transform` maps the element's local space (border-box
/// origin) to layout space and `bbox` is `[0, 0, w, h]`.
pub fn resolve_document_clip(
    dom: &Dom,
    name: &str,
    styles: &SparseSecondaryMap<DomId, NodeStyle>,
    viewport: (f32, f32),
    transform: Affine,
    bbox: [f32; 4],
) -> Vec<SvgClip> {
    let gradients: HashMap<String, GradientDef> = HashMap::new();
    let sheet = pluto_css::Stylesheet::default();
    let mut clip_defs: HashMap<String, DomId> = HashMap::new();
    if let Some(root) = dom.root() {
        collect_clip_defs(dom, root, &mut clip_defs);
    }
    let mut ctx = WalkCtx {
        dom,
        styles,
        sheet: &sheet,
        viewport,
        gradients: &gradients,
        clip_defs: &clip_defs,
        shapes: Vec::new(),
        texts: Vec::new(),
        images: Vec::new(),
        use_stack: Vec::new(),
        clip_stack: Vec::new(),
        order: 0,
    };
    ctx.resolve_clip_path_ref(name, transform, Some(bbox))
}

//! GPU rendering (layer 5): display list + wgpu 2D/text renderer.
//!
//! Walks the laid-out boxes in document order and emits solid quads
//! (backgrounds), glyph runs, and image/blob items into a
//! [`DisplayList`]. Glyphs carry a serialisable [`GlyphKey`] (the
//! cosmic-text cache key in plain numbers), so the renderer
//! ([`renderer`]) only needs its own `FontSystem` + `SwashCache` to
//! rasterize them into the atlas — no font state crosses the
//! layout/paint boundary.
//!
//! The display list is a closed vocabulary of owned data (Stage 4
//! #4): no borrows into the DOM/layout arena, no `Rc`, no wgpu
//! handles. It serialises with postcard, so the same bytes that cross
//! the in-process channel today cross IPC at M5. Images and
//! unrepresentable content travel by [`ResourceId`] into a
//! [`ResourceTable`] (see [`image::ImageCache`]); the list is
//! validated against the table before it reaches the renderer
//! ([`DisplayList::validate`]).
//!
//! M1 scope: opaque backgrounds and mask glyphs. Images/blobs are
//! vocabulary + renderer support for M3; no borders or color glyphs
//! (emoji) yet.

use pluto_css::{
    Affine, BorderStyle, CssLength, FilterFunction, GradientKind, MAX_BOX_SHADOW_BLUR,
    ResolvedClipShape, ResolvedCorners, ResolvedShadow,
};
use pluto_html::Dom;
use pluto_layout::{
    BackgroundPosition, BackgroundRepeat, BackgroundSize, ColumnRuleGeometry, Dim, LayoutBox,
    LayoutTree, ObjectFit, PositionKind, SvgCanvasKind, Visibility,
};

use crate::canvas::canvas_blob_id;
use crate::canvas::video_blob_id;
use crate::path::{
    VectorVertex, clip_colored_triangles, flatten_path, linear_gradient_quad, parse_path_data,
};
use crate::raster::rasterize_gradient_rect;
use crate::svg::{
    MAX_RASTER_PIXELS, SvgClip, SvgContent, SvgPaint, SvgRasterCache, bg_gradient_blob_id,
    collect_svg_content, gradient_fingerprint, parse_view_box, rasterize_svg_content,
    resolve_document_clip, svg_blob_id, svg_fingerprint, svg_needs_raster, tessellate_svg_shape,
    view_box_transform,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub mod canvas;
pub mod glyph_key;
pub mod gpu;
pub mod image;
pub mod path;
pub mod perf;
pub mod raster;
pub mod raster_spike;
pub mod renderer;
pub mod svg;
pub mod webgl;
pub mod webgl_glsl;

pub use glyph_key::GlyphKey;
pub use image::{
    AnimatedFrames, AnimatedImage, DecodedImage, IMAGE_CACHE_BYTE_CAP, ImageCache, ImageError,
    MAX_ANIMATED_FRAMES, MAX_ANIMATION_FPS, MAX_IMAGE_DIMENSION, MIN_FRAME_DELAY_MS,
    build_mip_chain, decode_animated, decode_image, decode_images_parallel, decode_limits,
    downscale_rgba, mip_chain_bytes, mip_level_count_for, mip_level_for_scale, resize_rgba,
};

/// One paint operation, in paint order. A closed vocabulary: every
/// variant is plain owned data, so a list is serialisable and a
/// renderer in another process can draw it without pointers back
/// into the layout arena.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DisplayItem {
    /// A solid rectangle: page/element backgrounds.
    FillRect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
    },
    /// Glyphs of one color, positioned in page coordinates.
    Glyphs {
        color: [f32; 4],
        glyphs: Vec<PaintGlyph>,
    },
    /// A raster image by id: `<img>` / `background-image` (M3).
    /// The pixels live in the [`ResourceTable`]; the item only names
    /// them, so the same list bytes work in any process that holds
    /// the table.
    Image {
        resource: ResourceId,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
    /// Blob fallback (WebRender's term): anything the vocabulary
    /// cannot express — a canvas, an SVG, a video frame — rendered
    /// as a raster image by id. The escape hatch is designed in from
    /// the start, not bolted on: producers emit a `Blob` instead of
    /// failing, and the renderer draws it exactly like an `Image`.
    Blob {
        resource: ResourceId,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
    /// A solid rounded rectangle: a box background whose
    /// `border-radius` is non-zero. The fill is the rounded-rect
    /// SDF coverage in the renderer (Stage 8 Rec 4); a square box
    /// still uses [`DisplayItem::FillRect`].
    RoundedRect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: ResolvedCorners,
        color: [f32; 4],
    },
    /// One `box-shadow` layer (Stage 8 Rec 4), resolved to used
    /// pixels. The rect is the box's border box; the renderer
    /// expands it by `spread`, translates it by the offsets, and
    /// blurs it. `blur == 0` draws as an expanded rounded rect
    /// behind the box; `blur > 0` uses the erf closed-form shader.
    /// `inset` shadows draw after the background, before content
    /// (the builder emits them in that position); outer shadows
    /// draw before the background. Layers are emitted in reverse
    /// author order so the first-listed layer paints on top.
    BoxShadow {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: ResolvedCorners,
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        color: [f32; 4],
        inset: bool,
    },
    /// A border ring (Google hunt 2026-11-28): the box's border
    /// box with per-side widths, the box's `border-radius`, and
    /// one color. The renderer draws the ring as outer coverage
    /// minus inner coverage (the inner rect is the box shrunk by
    /// the widths, the inner radii the outer radii shrunk by the
    /// widths, clamped at zero). Non-solid styles render as a
    /// solid ring in v1; `none`/`hidden` and all-zero widths are
    /// never emitted (see the builder). Emitted after the
    /// background, before inset shadows — so content paints over
    /// the ring's inner edge, like a browser.
    Border {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        /// Per-side widths in px: top, right, bottom, left.
        widths: [f32; 4],
        radii: ResolvedCorners,
        color: [f32; 4],
    },
    /// Push a clip rect for a scroll container: every following item
    /// paints clipped to this rect until the matching `PopClip`.
    /// (R14, M2: the vocabulary gains the clip; the shader-side
    /// scissor itself is a Stage 8 follow-up — the renderer currently
    /// ignores these items, so they are data, not a visual change.)
    /// Stage 8 Rec 3: the renderer honours these — rect clips via
    /// `set_scissor_rect` (batched per scissor run, items outside
    /// culled on the CPU, never a zero-size scissor) and rounded
    /// clips (`radii: Some`) via an SDF discard in the fragment
    /// shader. The clip rect is the container's padding box.
    /// Record 113: `shape` carries a `clip-path` polygon / ellipse
    /// for the same per-pixel test (a `path()` is flattened to a
    /// polygon before it reaches the list, so it never rides here
    /// as a `Path`); `None` is a plain rect / rounded clip. The
    /// wire bump is `PROTOCOL_VERSION` 21→22.
    PushClip {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: Option<ResolvedCorners>,
        shape: Option<ResolvedClipShape>,
    },
    /// Pop the most recent `PushClip`.
    PopClip,
    /// The text caret of the focused editable control (Stage 13
    /// Rec 4): a 2px vertical bar at `x`, spanning the line height
    /// from `y`. The renderer draws it as a solid rect; the worker
    /// blinks it by omitting the item on alternate ~530 ms ticks.
    /// `color` is the control's text color.
    Caret {
        x: f32,
        y: f32,
        height: f32,
        color: [f32; 4],
    },
    /// The text-selection highlight of the focused editable
    /// control (Stage 13 Rec 4): one rect per selected line run
    /// (single-line controls emit one). Painted under the glyphs,
    /// above the background.
    SelectionRect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
    },
    /// Push a transform for the items that follow (M6 Phase 2,
    /// Rec 7): `matrix` maps layout coordinates to page
    /// coordinates — the box's page transform, absolute, so it
    /// already includes the ancestors and nesting never
    /// double-applies. The renderer applies it CPU-side to every
    /// vertex it emits until the matching `PopTransform`; no new
    /// bind group is needed (both are spoken for). `id` is the
    /// element's compositing key (`LayoutTree::dom_key`): a
    /// `CompositingUpdate` patches this matrix in place by id, so
    /// a transform-only change never rebuilds the list.
    PushTransform { id: u64, matrix: Affine },
    /// Pop the most recent `PushTransform`.
    PopTransform,
    /// Push a group opacity for the items that follow (M6 Phase 2,
    /// Rec 6): everything between this and the matching
    /// `PopOpacity` is one stacking-context group, composited at
    /// `opacity` as a layer. The renderer applies it by scaling
    /// vertex alpha — an explicit documented approximation of true
    /// group compositing (overlapping translucent siblings inside
    /// one group double-apply); the grouping here is already
    /// correct for a future offscreen-compositing renderer.
    /// `id` is the same compositing key as `PushTransform`.
    PushOpacity { id: u64, opacity: f32 },
    /// Pop the most recent `PushOpacity`.
    PopOpacity,
    /// Push viewport-fixed scope for the items that follow (M6
    /// Phase 3, Rec 1): everything between this and the matching
    /// `PopFixed` is painted in *viewport* coordinates, not page
    /// coordinates. The builder wraps every viewport-fixed subtree
    /// (a `position: fixed` box with no transformed ancestor, plus
    /// its descendants) in one of these. The renderer, which
    /// subtracts the viewport scroll from every page-space vertex,
    /// adds the scroll back inside this scope — the
    /// `canvas_rect` translate-by-`+scroll` pattern — so fixed
    /// content stays glued to the viewport. Appended last, so the
    /// earlier postcard discriminants never move.
    PushFixed,
    /// Pop the most recent `PushFixed`.
    PopFixed,
    /// A tessellated vector path (Stage 15, M7 Phase 2, Rec 4):
    /// flat coloured triangles in layout space, one item per
    /// shape of an inline `<svg>` (solid fills, two-stop linear
    /// gradients) or per CSS linear-gradient background.
    /// Vertices come in triples; `bounds` is the item's rect
    /// (the svg box, or the background box) for damage and CPU
    /// culling. Appended last, so the earlier postcard
    /// discriminants never move — the wire bump is
    /// `PROTOCOL_VERSION` 9→10.
    VectorPath {
        vertices: Vec<VectorVertex>,
        bounds: [f32; 4],
    },
    /// The DevTools inspector's highlight (Stage 18, M9 stage 3):
    /// the border box of the selected node, in page coordinates.
    /// The renderer draws it as an OUTLINE (four thin rects),
    /// never a fill — a fill would hide the content it is meant
    /// to point at. Emitted LAST by `build_inner`, so it draws
    /// on top of everything else; paint-only, so it never shifts
    /// layout, and page JS can never read it back. Appended last,
    /// so the earlier postcard discriminants never move — the
    /// wire bump is `PROTOCOL_VERSION` 14→15.
    Highlight {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
    },
    /// A `backdrop-filter` (Record 115): the element's border box
    /// plus the filter functions to apply to everything painted
    /// behind it (in paint order). The builder emits this BEFORE
    /// the element's own outer box-shadows and background, so the
    /// capture the renderer takes at this item holds exactly the
    /// backdrop — the element's own shadow and background paint
    /// over the filtered result, never into it. `radii` is the
    /// box's `border-radius` (None = square corners); the blur
    /// lengths are already resolved to px at build time. `filters`
    /// is never empty — `none` emits no item. Appended last, so
    /// the earlier postcard discriminants never move — the wire
    /// bump is `PROTOCOL_VERSION` 22→23.
    BackdropFilter {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: Option<ResolvedCorners>,
        filters: Vec<FilterFunction>,
    },
    /// Paint-order marker for an `<iframe>` box: the exact
    /// position in the list where the child frame's display
    /// list splices in (the engine replaces this item with
    /// the child's items, clipped to the iframe box), so
    /// content painting after the iframe paints over the
    /// frame and content before it paints under. `id` is the
    /// iframe element's compositing key
    /// (`LayoutTree::dom_key`). The renderer paints nothing
    /// for a marker that reaches it (a frame with no live
    /// child yet). Appended last, so the earlier postcard
    /// discriminants never move -- the wire bump is
    /// `PROTOCOL_VERSION` 33->34.
    FrameMarker { id: u64 },
    /// A CSS mask tile (2026-12-20, icon-mask pattern): the
    /// element's background colour `color`, shown only where the
    /// mask image's alpha is opaque — `background-color:
    /// currentColor; mask: url(icon.svg) …` is how sites draw
    /// monochrome icons, and unmodelled it painted a solid
    /// square. The renderer draws it with the image pipeline's
    /// mask fragment (rgb = `color`, alpha = texel alpha ×
    /// `color` alpha). Appended last, so the earlier postcard
    /// discriminants never move — the wire bump is
    /// `PROTOCOL_VERSION` 34→35 (shared with the LoadProgress
    /// epoch).
    MaskedImage {
        resource: ResourceId,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
    },
}

/// The DevTools inspector's highlight colour (Stage 18, M9
/// stage 3): a bright blue outline, readable on light and dark
/// canvases alike.
pub const DEVTOOLS_HIGHLIGHT_COLOR: [f32; 4] = [0.16, 0.47, 1.0, 1.0];

/// The document text-selection highlight colour (highlight
/// round, Joel's pick 2026-11-30): ext_purple #CF7DFF.
/// Opaque, like the rest of Pluto's five hex values — the
/// glyphs paint on top in their own colour, so the text stays
/// readable. Shared with the worker's tests; the colour lives
/// here because this crate emits the rects.
pub const TEXT_SELECTION_COLOR: [f32; 4] = [207.0 / 255.0, 125.0 / 255.0, 1.0, 1.0];
/// Find-in-page match colours (M10 Rec 6): every match paints
/// dim yellow behind its glyphs, the current match paints
/// strong orange — the Firefox idiom, so the jumped-to match
/// stands out from the rest. Both are fills under the text,
/// like the selection colour above.
pub const FIND_MATCH_COLOR: [f32; 4] = [1.0, 0.85, 0.0, 0.45];
pub const FIND_CURRENT_COLOR: [f32; 4] = [1.0, 0.6, 0.0, 0.8];

/// One element's compositing state (M6 Phase 2, Rec 9): the
/// transform/opacity of a single element, keyed by the same id its
/// `PushTransform`/`PushOpacity` items carry. Sent out-of-band in
/// `RendererToBrowser::CompositingUpdate` — the message carries
/// only the changed elements, never a rebuilt list, and stays far
/// under the 64 MiB IPC frame cap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompositedUpdate {
    pub id: u64,
    pub matrix: Affine,
    pub opacity: f32,
}

/// The subpixel bin for a glyph position (record 141, M10 Rec
/// 7): cosmic-text bins the fractional part of a glyph's page
/// position into quarters (0 / 0.25 / 0.5 / 0.75). After a zoom
/// scale the fractional part moves, so the bin is recomputed
/// from the scaled position instead of carried over.
pub(crate) fn subpixel_bin(position: f32) -> u8 {
    ((position.rem_euclid(1.0) * 4.0) as u8).min(3)
}

impl DisplayItem {
    /// The item's bounds in layout space, when it has computable
    /// ones: the rect the item paints (a shadow's bounds are the
    /// shape expanded by `spread` and inflated by `~3σ` of blur,
    /// the region its falloff can touch). `Glyphs` has no bounds
    /// here — glyph quads need font metrics the list does not
    /// carry — and `PopClip` has none. Used for the damage union
    /// and for CPU culling in the renderer.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        match self {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::RoundedRect {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Image {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Blob {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::MaskedImage {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::PushClip {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Highlight {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::SelectionRect {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Border {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::BackdropFilter {
                x,
                y,
                width,
                height,
                ..
            } => Some([*x, *y, *width, *height]),
            DisplayItem::Caret { x, y, height, .. } => Some([*x, *y, 2.0, *height]),
            DisplayItem::VectorPath { bounds, .. } => Some(*bounds),
            DisplayItem::BoxShadow {
                x,
                y,
                width,
                height,
                offset_x,
                offset_y,
                blur,
                spread,
                inset,
                ..
            } => {
                // The shadow's reach: the shape (expanded by spread,
                // translated by the offset) plus the blur falloff.
                // An inset shadow never leaves the box.
                if *inset {
                    Some([*x, *y, *width, *height])
                } else {
                    let falloff = 3.0 * (*blur / 2.0) + 1.0;
                    let pad = *spread + falloff;
                    Some([
                        x + offset_x - pad,
                        y + offset_y - pad,
                        width + 2.0 * pad,
                        height + 2.0 * pad,
                    ])
                }
            }
            DisplayItem::Glyphs { .. }
            | DisplayItem::PopClip
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PopTransform
            | DisplayItem::PushOpacity { .. }
            | DisplayItem::PopOpacity
            | DisplayItem::PushFixed
            | DisplayItem::PopFixed
            | DisplayItem::FrameMarker { .. } => None,
        }
    }

    /// The item's bounds under a page transform (M6 Phase 2,
    /// Rec 7): the axis-aligned bounding box of the item's corners
    /// mapped through `matrix`. `bounds()` is the untransformed
    /// rect, which is wrong for a rotated item — damage and CPU
    /// culling must use this. Exact for translate/scale; an
    /// over-approximation for rotate/skew (the AABB of the rotated
    /// AABB is bigger than the rotated shape), which is safe for
    /// both uses. `None` for the items `bounds()` returns `None`
    /// for.
    pub fn transformed_bounds(&self, matrix: &Affine) -> Option<[f32; 4]> {
        let [x, y, w, h] = self.bounds()?;
        let corners = [
            matrix.apply(x, y),
            matrix.apply(x + w, y),
            matrix.apply(x, y + h),
            matrix.apply(x + w, y + h),
        ];
        let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
        let max_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::NEG_INFINITY, f32::max);
        let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
        let max_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::NEG_INFINITY, f32::max);
        Some([min_x, min_y, max_x - min_x, max_y - min_y])
    }

    /// Scale every coordinate this item carries by `factor`
    /// (record 141, M10 Rec 7 — page zoom): the list is built in
    /// CSS px and this is the step that turns it into device px.
    /// Glyphs scale their position AND their font size (the atlas
    /// key carries the size, so the rasterized glyph is the zoomed
    /// size and the text stays sharp, not a blown-up bitmap); the
    /// subpixel bins are recomputed from the scaled positions.
    /// Transform matrices scale as a whole (all six components —
    /// `factor * (M * p) == (factor * M) * p`). `PushClip` shapes
    /// scale their points / centre / radii; a raw `Path` `d` is a
    /// string in the box's local coordinates and the builder
    /// flattens paths to polygons before they reach the list, so
    /// it never rides here — it is left untouched. Backdrop
    /// `blur()` radii are resolved px at build time, so only the
    /// `Px` arm scales. The caret's drawn width stays 2 device
    /// px (the renderer hardcodes it — see `renderer.rs`): at
    /// 200% zoom it reads as 1 CSS px wide, a cosmetic limit,
    /// not a layout error.
    pub fn scale(&mut self, factor: f32) {
        if factor == 1.0 {
            return;
        }
        let s = factor;
        match self {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Image {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Blob {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::MaskedImage {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::SelectionRect {
                x,
                y,
                width,
                height,
                ..
            }
            | DisplayItem::Highlight {
                x,
                y,
                width,
                height,
                ..
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
            }
            DisplayItem::RoundedRect {
                x,
                y,
                width,
                height,
                radii,
                ..
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
                *radii = radii.scaled_by(s);
            }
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
                ..
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
                *radii = radii.scaled_by(s);
                *offset_x *= s;
                *offset_y *= s;
                *blur *= s;
                *spread *= s;
            }
            DisplayItem::Border {
                x,
                y,
                width,
                height,
                widths,
                radii,
                ..
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
                for w in widths.iter_mut() {
                    *w *= s;
                }
                *radii = radii.scaled_by(s);
            }
            DisplayItem::Glyphs { glyphs, .. } => {
                for g in glyphs.iter_mut() {
                    g.x *= s;
                    g.y *= s;
                    let size = f32::from_bits(g.key.font_size_bits) * s;
                    g.key.font_size_bits = size.to_bits();
                    g.key.x_bin = subpixel_bin(g.x);
                    g.key.y_bin = subpixel_bin(g.y);
                }
            }
            DisplayItem::PushClip {
                x,
                y,
                width,
                height,
                radii,
                shape,
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
                if let Some(r) = radii {
                    *r = r.scaled_by(s);
                }
                if let Some(shape) = shape {
                    match shape {
                        ResolvedClipShape::Polygon { points, .. } => {
                            for p in points.iter_mut() {
                                p[0] *= s;
                                p[1] *= s;
                            }
                        }
                        ResolvedClipShape::Ellipse { cx, cy, rx, ry } => {
                            *cx *= s;
                            *cy *= s;
                            *rx *= s;
                            *ry *= s;
                        }
                        // A raw `Path` never reaches the list
                        // (the builder flattens it first).
                        ResolvedClipShape::Path { .. } => {}
                    }
                }
            }
            DisplayItem::Caret { x, y, height, .. } => {
                *x *= s;
                *y *= s;
                *height *= s;
            }
            DisplayItem::PushTransform { matrix, .. } => {
                // Record 141 (M10 Rec 7): only the translation
                // scales. The matrix maps layout space to page
                // space, and BOTH scale by the factor — so the
                // new matrix is S·M·S⁻¹, which leaves the linear
                // part (a scale/rotation factor, not a
                // coordinate — see the validator's note below)
                // untouched and scales only e/f. Scaling a/b/c/d
                // too would double-scale the transform: a
                // `translate(10px, 20px)` at 200% would render
                // as scale(2) + translate(20, 40).
                matrix.e *= s;
                matrix.f *= s;
            }
            DisplayItem::VectorPath { vertices, bounds } => {
                for v in vertices.iter_mut() {
                    v.position[0] *= s;
                    v.position[1] *= s;
                }
                bounds[0] *= s;
                bounds[1] *= s;
                bounds[2] *= s;
                bounds[3] *= s;
            }
            DisplayItem::BackdropFilter {
                x,
                y,
                width,
                height,
                radii,
                filters,
            } => {
                *x *= s;
                *y *= s;
                *width *= s;
                *height *= s;
                if let Some(r) = radii {
                    *r = r.scaled_by(s);
                }
                for f in filters.iter_mut() {
                    if let FilterFunction::Blur(CssLength::Px(v)) = f {
                        *v *= s;
                    }
                }
            }
            DisplayItem::PopClip
            | DisplayItem::PopTransform
            | DisplayItem::PushOpacity { .. }
            | DisplayItem::PopOpacity
            | DisplayItem::PushFixed
            | DisplayItem::PopFixed
            | DisplayItem::FrameMarker { .. } => {}
        }
    }
}

/// One glyph: serialisable cache key + page position of its origin.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaintGlyph {
    pub key: GlyphKey,
    pub x: f32,
    pub y: f32,
}

/// Handle into a [`ResourceTable`]. Id 0 is reserved as "no resource"
/// and is never handed out by [`ImageCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResourceId(pub u32);

/// One browser-owned resource: decoded pixels, stored once and
/// referenced by id from display items. (More kinds — fonts, shared
/// textures — arrive as variants here, not as new item types.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resource {
    /// Decoded RGBA8 pixels, row-major, `width * height * 4` bytes.
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// The resource table that travels with a display list: every
/// [`DisplayItem::Image`]/[`DisplayItem::Blob`] id must resolve here.
/// Owned by the browser (see [`ImageCache`]); at M5 it crosses IPC
/// beside the list bytes, fed once over shared memory, not per frame.
///
/// M3 (Stage 11): resources cross IPC out-of-band, once each, in
/// `RendererToBrowser::ResourceReady` — the worker sends
/// `SubmitDisplayList.resources` empty and the shell accumulates
/// the table per tab from those messages (see `pluto-ipc`'s module
/// docs). This type is unchanged: it is the shell-side table now,
/// filled from `ResourceReady`, not from the submit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTable {
    pub resources: HashMap<ResourceId, Resource>,
}

impl ResourceTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: ResourceId, resource: Resource) {
        self.resources.insert(id, resource);
    }

    pub fn get(&self, id: ResourceId) -> Option<&Resource> {
        self.resources.get(&id)
    }

    pub fn len(&self) -> usize {
        self.resources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }

    /// Bounds-check the table itself: every image's byte length must
    /// match its dimensions, and no single resource may exceed
    /// [`MAX_RESOURCE_BYTES`].
    pub fn validate(&self) -> Result<(), ValidationError> {
        for (id, resource) in &self.resources {
            match resource {
                Resource::Image {
                    width,
                    height,
                    rgba,
                } => {
                    if *width == 0 || *height == 0 {
                        return Err(ValidationError::EmptyImage { id: *id });
                    }
                    let expected = (*width as usize)
                        .checked_mul(*height as usize)
                        .and_then(|n| n.checked_mul(4))
                        .ok_or(ValidationError::ImageTooBig { id: *id })?;
                    if rgba.len() != expected {
                        return Err(ValidationError::ImageLengthMismatch {
                            id: *id,
                            expected,
                            actual: rgba.len(),
                        });
                    }
                    if rgba.len() > MAX_RESOURCE_BYTES {
                        return Err(ValidationError::ImageTooBig { id: *id });
                    }
                }
            }
        }
        Ok(())
    }
}

/// Bounds the browser enforces on an untrusted display list (Stage 4
/// #4): a hostile renderer must not be able to make the browser
/// allocate unboundedly or draw outside the viewport. The limits are
/// generous for real pages and tight enough to bound the work.
pub const MAX_DISPLAY_ITEMS: usize = 100_000;
pub const MAX_GLYPHS_TOTAL: usize = 1_000_000;
/// Cap on the vertices of one `VectorPath` item (Stage 15):
/// ~2.6 MB of vertex data, far above any real svg shape (the
/// tessellator's own cap is 65_536) and far below anything that
/// would let a hostile renderer blow the browser's memory.
pub const MAX_VECTOR_VERTICES: usize = 262_144;
pub const MAX_COORDINATE: f32 = 100_000.0;
pub const MAX_RESOURCE_BYTES: usize = 64 * 1024 * 1024;

/// What [`DisplayList::validate`] rejects, and why.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ValidationError {
    #[error("display list has {0} items, over the limit of {MAX_DISPLAY_ITEMS}")]
    TooManyItems(usize),
    #[error("display list has {0} glyphs, over the limit of {MAX_GLYPHS_TOTAL}")]
    TooManyGlyphs(usize),
    #[error("vector path has {0} vertices, over the limit of {MAX_VECTOR_VERTICES}")]
    TooManyVectorVertices(usize),
    #[error("vector path has {0} vertices, not a multiple of 3")]
    VectorPathNotTriangles(usize),
    #[error("non-finite or out-of-range coordinate {0}")]
    BadCoordinate(f32),
    #[error("negative or out-of-range size {0}")]
    BadSize(f32),
    #[error("clip-path shape is an unflattened path() (paint must flatten it first)")]
    UnflattenedClipPath,
    #[error("color component {0} outside 0..=1")]
    BadColor(f32),
    #[error("image/blob references missing resource {0:?}")]
    MissingResource(ResourceId),
    #[error("image resource {id:?} has zero width or height")]
    EmptyImage { id: ResourceId },
    #[error(
        "image resource {id:?} byte length {actual} does not match dimensions ({expected} expected)"
    )]
    ImageLengthMismatch {
        id: ResourceId,
        expected: usize,
        actual: usize,
    },
    #[error("image resource {id:?} exceeds {MAX_RESOURCE_BYTES} bytes")]
    ImageTooBig { id: ResourceId },
    #[error("box-shadow blur {0}px exceeds the {MAX_BOX_SHADOW_BLUR}px cap")]
    ShadowBlurTooLarge(f32),
    #[error("non-finite transform component {0}")]
    BadTransform(f32),
    #[error("opacity {0} outside 0..=1")]
    BadOpacity(f32),
    #[error("display list bytes do not decode: {0}")]
    Decode(String),
}

/// The damaged region of one display list, in layout space (Stage 8
/// Rec 5): the union of the invalidated item bounds. The worker
/// attaches it to each list; the shell skips a list whose damage is
/// empty (a clean skip, counted separately from deadline misses)
/// and records the damage-area ratio against the viewport. A full
/// rebuild invalidates everything it paints, so the damage of a
/// built list is the union of its boxes' bounds; per-item damage
/// (only the changed items) arrives with dirty-subtree layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DamageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl DamageRect {
    /// The union of two damage rects.
    pub fn union(self, other: DamageRect) -> DamageRect {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        DamageRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }

    /// Union with a `[x, y, w, h]` rect.
    pub fn union_rect(self, rect: [f32; 4]) -> DamageRect {
        self.union(DamageRect {
            x: rect[0],
            y: rect[1],
            width: rect[2],
            height: rect[3],
        })
    }

    /// Area in px², for the damage-area ratio.
    pub fn area(self) -> f32 {
        (self.width * self.height).max(0.0)
    }

    /// True when the rect covers nothing.
    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

/// The ordered paint operations for one frame, plus the damage rect
/// (Stage 8 Rec 5) the worker computed for it. `damage: None` means
/// the list paints nothing new — the shell clean-skips it.
///
/// Wire note (Stage 8): adding the damage field (and the
/// `PushClip` radii / new item variants) changes the postcard bytes,
/// so bytes written by an older build do not decode under this one.
/// Pluto ships one binary and the list is in-process today, so no
/// runtime migration exists; `PROTOCOL_VERSION` stays 2 by the
/// coordinator's decision (the v3 bump belongs to the wave that
/// changes `InputEvent`), and this incompatibility is flagged for
/// that wave.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayList(
    pub Vec<DisplayItem>,
    pub Option<DamageRect>,
    /// Process-local content generation (2026-12-20): a fresh
    /// value for every newly built/decoded list, bumped by every
    /// in-place mutation (`push`/`clear`/`scale`/
    /// `apply_compositing_update`/`bump_generation`). The
    /// renderer's clean-skip identity used to be the list's raw
    /// pointer address: a new list allocated at a freed list's
    /// address (same viewport/scroll) clean-skipped and drew the
    /// OLD buffers — scroll repaint ghosting/black blocks
    /// (mozilla.org on-box) — and an in-place compositing patch
    /// at the same address never repainted at all. Never
    /// serialised: the wire form is items + damage, and a decoded
    /// list is new content by definition, so it gets a fresh
    /// generation. Excluded from `PartialEq` (content equality).
    #[serde(skip, default = "fresh_display_generation")]
    pub u64,
);

fn fresh_display_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl PartialEq for DisplayList {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && self.1 == other.1
    }
}

impl Default for DisplayList {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayList {
    pub fn new() -> Self {
        Self(Vec::new(), None, fresh_display_generation())
    }

    /// Mark the content as changed after a direct `.0` mutation
    /// (frame splicing): the next `prepare` must not clean-skip
    /// against buffers built from the pre-mutation items.
    pub fn bump_generation(&mut self) {
        self.2 = fresh_display_generation();
    }

    pub fn push(&mut self, item: DisplayItem) {
        self.bump_generation();
        // Keep the damage honest for lists extended after build:
        // a pushed item with known bounds extends the union.
        if let Some(bounds) = item.bounds() {
            self.1 = Some(match self.1 {
                Some(damage) => damage.union_rect(bounds),
                None => DamageRect {
                    x: bounds[0],
                    y: bounds[1],
                    width: bounds[2],
                    height: bounds[3],
                },
            });
        }
        self.0.push(item);
    }

    pub fn clear(&mut self) {
        self.bump_generation();
        self.0.clear();
        self.1 = None;
    }

    /// Scale every coordinate in the list by `factor` (record
    /// 141, M10 Rec 7 — page zoom): the list is built in CSS px
    /// and this is the step that turns it into device px. The
    /// damage rect scales with the items, so the compositor's
    /// `content - viewport` derivation stays in the same space.
    /// A factor of 1.0 is a no-op — the unzoomed path skips the
    /// walk entirely.
    pub fn scale(&mut self, factor: f32) {
        if factor == 1.0 {
            return;
        }
        self.bump_generation();
        for item in self.0.iter_mut() {
            item.scale(factor);
        }
        if let Some(damage) = self.1.as_mut() {
            damage.x *= factor;
            damage.y *= factor;
            damage.width *= factor;
            damage.height *= factor;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Serialise the list to bytes (postcard): the payload of a
    /// `SubmitDisplayList` message, in-process today and over IPC at
    /// M5. The resource table travels beside it, not inside it.
    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("DisplayList serialises")
    }

    /// Decode bytes produced by [`DisplayList::to_bytes`]. A decode
    /// failure is a validation error, not a panic: bytes from a
    /// renderer are untrusted input.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ValidationError> {
        postcard::from_bytes(bytes).map_err(|e| ValidationError::Decode(e.to_string()))
    }

    /// Validate the list against `resources` before it reaches the
    /// renderer: item/glyph counts, finite in-range coordinates and
    /// sizes, colors in 0..=1, and every image/blob id resolving in
    /// the table (whose own bytes are checked by
    /// [`ResourceTable::validate`]). Written against the in-process
    /// path from day one — this is the same code that guards the IPC
    /// path at M5.
    pub fn validate(&self, resources: &ResourceTable) -> Result<(), ValidationError> {
        if self.0.len() > MAX_DISPLAY_ITEMS {
            return Err(ValidationError::TooManyItems(self.0.len()));
        }
        resources.validate()?;
        let mut glyphs = 0usize;
        for item in &self.0 {
            match item {
                DisplayItem::FillRect {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::RoundedRect {
                    x,
                    y,
                    width,
                    height,
                    radii,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    check_radii(*radii)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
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
                    ..
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    check_radii(*radii)?;
                    check_coord(*offset_x)?;
                    check_coord(*offset_y)?;
                    if !blur.is_finite() || *blur < 0.0 || *blur > MAX_BOX_SHADOW_BLUR {
                        return Err(ValidationError::ShadowBlurTooLarge(*blur));
                    }
                    check_size(*spread)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::Border {
                    x,
                    y,
                    width,
                    height,
                    widths,
                    radii,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    for w in widths {
                        check_size(*w)?;
                    }
                    check_radii(*radii)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::Glyphs { color, glyphs: gs } => {
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                    glyphs += gs.len();
                    if glyphs > MAX_GLYPHS_TOTAL {
                        return Err(ValidationError::TooManyGlyphs(glyphs));
                    }
                    for g in gs {
                        check_coord(g.x)?;
                        check_coord(g.y)?;
                    }
                }
                DisplayItem::Image {
                    resource,
                    x,
                    y,
                    width,
                    height,
                }
                | DisplayItem::Blob {
                    resource,
                    x,
                    y,
                    width,
                    height,
                }
                | DisplayItem::MaskedImage {
                    resource,
                    x,
                    y,
                    width,
                    height,
                    ..
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    if resources.get(*resource).is_none() {
                        return Err(ValidationError::MissingResource(*resource));
                    }
                }
                DisplayItem::PushClip {
                    x,
                    y,
                    width,
                    height,
                    radii,
                    shape,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    if let Some(radii) = radii {
                        check_radii(*radii)?;
                    }
                    if let Some(shape) = shape {
                        check_clip_shape(shape)?;
                    }
                }
                DisplayItem::PopClip => {}
                DisplayItem::Caret {
                    x,
                    y,
                    height,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*height)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::SelectionRect {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::Highlight {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    for c in color {
                        if !c.is_finite() || !(0.0..=1.0).contains(c) {
                            return Err(ValidationError::BadColor(*c));
                        }
                    }
                }
                DisplayItem::PushTransform { matrix, .. } => {
                    // The linear part is a scale/rotation factor, not
                    // a coordinate — only finiteness is meaningful
                    // there; the translation is a page coordinate.
                    for c in [matrix.a, matrix.b, matrix.c, matrix.d] {
                        if !c.is_finite() {
                            return Err(ValidationError::BadTransform(c));
                        }
                    }
                    check_coord(matrix.e)?;
                    check_coord(matrix.f)?;
                }
                DisplayItem::PopTransform => {}
                DisplayItem::PushOpacity { opacity, .. } => {
                    if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
                        return Err(ValidationError::BadOpacity(*opacity));
                    }
                }
                DisplayItem::PopOpacity => {}
                DisplayItem::PushFixed | DisplayItem::PopFixed => {}
                DisplayItem::FrameMarker { .. } => {}
                DisplayItem::BackdropFilter {
                    x,
                    y,
                    width,
                    height,
                    filters,
                    ..
                } => {
                    // Record 115: the rect validates like any
                    // other box rect; the filter values must be
                    // finite, and a blur radius non-negative
                    // (the parse rejects negatives, so this is a
                    // malformed-list guard, not a normal path).
                    // A non-px blur length is a caller bug — the
                    // builder resolves lengths before emitting.
                    check_coord(*x)?;
                    check_coord(*y)?;
                    check_size(*width)?;
                    check_size(*height)?;
                    for f in filters {
                        let (v, is_blur) = match f {
                            FilterFunction::Blur(l) => match l {
                                CssLength::Px(v) => (*v, true),
                                _ => return Err(ValidationError::BadSize(f32::NAN)),
                            },
                            FilterFunction::Brightness(v)
                            | FilterFunction::Contrast(v)
                            | FilterFunction::Grayscale(v)
                            | FilterFunction::HueRotate(v)
                            | FilterFunction::Invert(v)
                            | FilterFunction::Opacity(v)
                            | FilterFunction::Saturate(v)
                            | FilterFunction::Sepia(v) => (*v, false),
                        };
                        if !v.is_finite() || (is_blur && v < 0.0) {
                            return Err(ValidationError::BadSize(v));
                        }
                    }
                }
                DisplayItem::VectorPath { vertices, bounds } => {
                    check_coord(bounds[0])?;
                    check_coord(bounds[1])?;
                    check_size(bounds[2])?;
                    check_size(bounds[3])?;
                    if vertices.len() > MAX_VECTOR_VERTICES {
                        return Err(ValidationError::TooManyVectorVertices(vertices.len()));
                    }
                    if !vertices.len().is_multiple_of(3) {
                        return Err(ValidationError::VectorPathNotTriangles(vertices.len()));
                    }
                    for v in vertices {
                        check_coord(v.position[0])?;
                        check_coord(v.position[1])?;
                        for c in v.color {
                            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                                return Err(ValidationError::BadColor(c));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Build the paint operations for one laid-out document. The canvas
    /// background (html/body background, or white by default) paints the
    /// whole viewport first — it is always item 0, which the renderer
    /// relies on for the scroll-anchored canvas — then the boxes in
    /// Appendix E paint order (`LayoutTree::paint_order`, M6 Phase 2
    /// Rec 4), not document order, so a higher `z-index` paints
    /// later (on top) and hit-testing agrees with what is seen.
    ///
    /// Per box, in order: the clip stack is reconciled against the
    /// box's clip chain (Rec 5 — a real stack keyed to the paint
    /// walk, so a clipped subtree that paints out of document order
    /// still clips correctly), the opacity stack against the box's
    /// translucent-ancestor chain (Rec 6 — one `PushOpacity` group
    /// per stacking context with `opacity < 1`), a `PushTransform`
    /// carrying the box's page transform when it is not the identity
    /// (Rec 7 — absolute, so descendants are never double-applied),
    /// then the box's own items: its outer box-shadows, its
    /// background (a rounded rect when the box has a
    /// `border-radius`, a plain rect otherwise), its inset
    /// box-shadows (above the background, below the content), its
    /// background image, its `<img>`, then its glyphs. Clip rects
    /// in the list are page-space AABBs of the layout-space clip
    /// under the box's page transform (exact for translate/scale,
    /// an over-approximation for rotate/skew); item coordinates
    /// stay in layout space and the renderer transforms them.
    /// The list's damage is the union of the canvas, every box's
    /// transformed bounds, and every item's transformed bounds (a
    /// shadow's falloff can leave its box), so a rotated item is
    /// never damage-culled.
    /// Build the paint operations for one laid-out document (see
    /// [`DisplayList::build_inner`]). Inline `<svg>` elements and
    /// radial CSS gradient backgrounds paint nothing here — use
    /// [`DisplayList::build_with_svg`] for those.
    pub fn build(layout: &LayoutTree) -> Self {
        Self::build_inner(layout, None, &HashMap::new(), &[], &[]).0
    }

    /// Like [`DisplayList::build`], but inline `<svg>` elements
    /// and radial CSS gradient backgrounds also paint (vector
    /// triangles or raster Blobs — see `build_inner`). Returns
    /// the list plus the new raster resources: each is a
    /// `(ResourceId, Resource)` the tab thread must insert into
    /// its image cache and announce with `ResourceReady` before
    /// submitting the list. The ids are deterministic (see
    /// [`svg_blob_id`]), so a scroll rebuild names the id the
    /// shell already holds and no entry is returned twice.
    pub fn build_with_svg(
        layout: &LayoutTree,
        dom: &Dom,
        cache: &mut SvgRasterCache,
    ) -> (Self, Vec<(ResourceId, Resource)>) {
        Self::build_inner(layout, Some((dom, cache)), &HashMap::new(), &[], &[])
    }

    /// Like [`DisplayList::build_with_svg`], plus the Phase 3
    /// producers (Stage 15, M7 Phase 3, Rec 8/10): `svg_images`
    /// resolves `<svg><image>` elements (by DOM id) to the
    /// resource ids the tab thread's image map already holds;
    /// `canvas_live` names every `<canvas>` with a bitmap (its
    /// Blob is emitted even when the bitmap is unchanged);
    /// `canvas_new` carries the fresh bitmaps (id + `Resource`)
    /// the tab thread must announce — only dirty canvases ride
    /// here, so a static canvas costs one `ResourceReady` frame,
    /// not one per tick. Canvas blob ids are deterministic
    /// ([`canvas_blob_id`]).
    pub fn build_with_svg_and_canvas(
        layout: &LayoutTree,
        dom: &Dom,
        cache: &mut SvgRasterCache,
        svg_images: &HashMap<pluto_html::NodeId, ResourceId>,
        canvas_live: &[pluto_html::NodeId],
        canvas_new: &[(pluto_html::NodeId, Resource)],
    ) -> (Self, Vec<(ResourceId, Resource)>) {
        Self::build_inner(
            layout,
            Some((dom, cache)),
            svg_images,
            canvas_live,
            canvas_new,
        )
    }

    /// The shared builder: `svg` carries the DOM + raster cache
    /// for the SVG/gradient routes (`None` in plain `build()` —
    /// radial backgrounds and inline SVGs then paint nothing,
    /// and the box keeps its background fill).
    fn build_inner(
        layout: &LayoutTree,
        mut svg: Option<(&Dom, &mut SvgRasterCache)>,
        svg_images: &HashMap<pluto_html::NodeId, ResourceId>,
        canvas_live: &[pluto_html::NodeId],
        canvas_new: &[(pluto_html::NodeId, Resource)],
    ) -> (Self, Vec<(ResourceId, Resource)>) {
        let mut list = Self::new();
        let mut new_blobs: Vec<(ResourceId, Resource)> = Vec::new();
        // Canvas background, alpha preserved: item 0 is
        // always the canvas fill (renderer scroll-glue and
        // max-scroll derivation rely on it), but a
        // transparent canvas now carries alpha 0 instead of
        // opaque white — alpha blending paints nothing, so
        // an iframe composites over the embedder page
        // (Google ogs popover card) and a top-level page
        // shows the renderer's white clear.
        let bg = layout.canvas_background;
        list.0.push(DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: layout.viewport.0,
            height: layout.viewport.1,
            color: bg,
        });
        let boxes = layout.boxes();
        let order = layout.paint_order();
        let transforms = layout.page_transforms();
        let mut by_dom: HashMap<_, usize> = HashMap::new();
        for (i, bx) in boxes.iter().enumerate() {
            if let Some(dom) = bx.dom {
                by_dom.entry(dom).or_insert(i);
            }
        }
        // Record 113: the paint-ready `clip-path` shape per box,
        // in layout space. `Polygon` / `Ellipse` ride through as
        // resolved; a `Path` is flattened here (layout cannot
        // parse paths) to a polygon in the box's local coordinates,
        // offset to layout space. A path that parses but encloses
        // no area (< 3 points) is an empty clip, recorded in
        // `empty_clip`; a path that does not parse drops the
        // declaration (no clip).
        let mut paint_shapes: Vec<Option<ResolvedClipShape>> = Vec::with_capacity(boxes.len());
        let mut empty_clip: Vec<bool> = Vec::with_capacity(boxes.len());
        for bx in boxes.iter() {
            match &bx.clip_shape {
                Some(ResolvedClipShape::Path { d, even_odd }) => {
                    match parse_path_data(d).map(|p| flatten_path(&p)) {
                        Ok(mut points) => {
                            for p in points.iter_mut() {
                                p[0] += bx.x;
                                p[1] += bx.y;
                            }
                            if points.len() >= 3 {
                                paint_shapes.push(Some(ResolvedClipShape::Polygon {
                                    points,
                                    even_odd: *even_odd,
                                }));
                                empty_clip.push(false);
                            } else {
                                paint_shapes.push(None);
                                empty_clip.push(true);
                            }
                        }
                        Err(_) => {
                            paint_shapes.push(None);
                            empty_clip.push(false);
                        }
                    }
                }
                other => {
                    // Record 182: `clip-path: url(#id)` on an
                    // HTML box resolves against the document's
                    // <clipPath> defs. The first clip level
                    // rides as the box's shape (further nested
                    // levels are dropped here — the SVG walk
                    // keeps them all); a complex union clips by
                    // its bounds polygon approximation: the
                    // bounds rect as a polygon.
                    let url_clip = match (&bx.style.clip_path, svg.as_ref()) {
                        (Some(pluto_css::ClipPath::Url(name)), Some((dom, _))) => {
                            let levels = resolve_document_clip(
                                dom,
                                name,
                                &layout.node_styles,
                                layout.viewport,
                                Affine::translate(bx.x, bx.y),
                                [0.0, 0.0, bx.width, bx.height],
                            );
                            levels.into_iter().next()
                        }
                        _ => None,
                    };
                    match url_clip {
                        Some(level) => match level.pushclip_polygon() {
                            Some(Some((points, even_odd))) => {
                                paint_shapes
                                    .push(Some(ResolvedClipShape::Polygon { points, even_odd }));
                                empty_clip.push(false);
                            }
                            Some(None) => {
                                paint_shapes.push(None);
                                empty_clip.push(true);
                            }
                            None => match level.bounds() {
                                Some(b) => {
                                    paint_shapes.push(Some(ResolvedClipShape::Polygon {
                                        points: vec![
                                            [b[0], b[1]],
                                            [b[0] + b[2], b[1]],
                                            [b[0] + b[2], b[1] + b[3]],
                                            [b[0], b[1] + b[3]],
                                        ],
                                        even_odd: false,
                                    }));
                                    empty_clip.push(false);
                                }
                                None => {
                                    paint_shapes.push(None);
                                    empty_clip.push(true);
                                }
                            },
                        },
                        None => {
                            paint_shapes.push(other.clone());
                            empty_clip.push(false);
                        }
                    }
                }
            }
        }
        // The effective clip chain of a box, root-first: the
        // box's own clip plus each clipping ancestor's, with
        // consecutive duplicates merged (a nested clip equal to
        // its parent's is the same region). Layout space; the
        // caller maps each entry through the box's page transform.
        // A shape rides its own entry (its rect is the shape's
        // bounding box, already intersected with the accumulated
        // clip by layout — except a `path()`, whose flattened bbox
        // is intersected here).
        let clip_chain =
            |bi: usize| -> Vec<([f32; 4], Option<ResolvedCorners>, Option<ResolvedClipShape>)> {
                let mut chain: Vec<([f32; 4], Option<ResolvedCorners>, Option<ResolvedClipShape>)> =
                    Vec::new();
                // Containing-block clip escape: an absolutely
                // positioned box is clipped only by ancestors
                // at or above its containing block, and a
                // viewport-fixed box by no ancestor at all.
                // Walking every ancestor here re-added the
                // overflow:hidden header clip layout had
                // already restarted away from, so Google's
                // fixed/absolute popovers painted clipped to
                // the header strip. `seeking` is the kind of
                // containing block still being looked for
                // above the last absolute/fixed box passed:
                // ancestors below it contribute no clip.
                #[derive(Clone, Copy, PartialEq)]
                enum Seek { None, Absolute, Fixed }
                let mut seeking = Seek::None;
                let mut cur = Some(bi);
                while let Some(i) = cur {
                    let bx = &boxes[i];
                    // Text leaves clone the parent style: their
                    // position is the parent element's, and the
                    // parent box itself is next in the walk, so
                    // only real element boxes move the state.
                    if bx.dom.is_some() {
                        match seeking {
                            Seek::Absolute => {
                                // Containing block for absolute:
                                // nearest positioned or transformed
                                // ancestor. Below it: no clip.
                                let is_cb = bx.style.position
                                    != PositionKind::Static
                                    || bx.style.is_transform_containing_block();
                                if !is_cb {
                                    cur = bx.parent
                                        .and_then(|p| by_dom.get(&p).copied());
                                    continue;
                                }
                                seeking = Seek::None;
                            }
                            Seek::Fixed => {
                                // Containing block for fixed: a
                                // transformed ancestor only;
                                // otherwise the viewport, and no
                                // ancestor clip applies.
                                if !bx.style.is_transform_containing_block() {
                                    cur = bx.parent
                                        .and_then(|p| by_dom.get(&p).copied());
                                    continue;
                                }
                                seeking = Seek::None;
                            }
                            Seek::None => {}
                        }
                    }
                    if empty_clip[i] {
                        // A degenerate `path()` clips to nothing: the
                        // entry is an empty rect, which the renderer
                        // turns into an empty scissor (the run is
                        // skipped, never drawn).
                        let entry = ([0.0, 0.0, 0.0, 0.0], None, None);
                        if chain.last() != Some(&entry) {
                            chain.push(entry);
                        }
                    } else if let Some(shape) = &paint_shapes[i] {
                        let rect = match (bx.clip, shape.bounds()) {
                            (Some(c), Some(b)) => Some(intersect_rects(c, b)),
                            (Some(c), None) => Some(c),
                            (None, b) => b,
                        };
                        if let Some(rect) = rect {
                            let entry = (rect, bx.clip_radii, Some(shape.clone()));
                            if chain.last() != Some(&entry) {
                                chain.push(entry);
                            }
                        }
                    } else if let Some(c) = bx.clip {
                        let entry = (c, bx.clip_radii, None);
                        if chain.last() != Some(&entry) {
                            chain.push(entry);
                        }
                    }
                    if bx.dom.is_some() {
                        // Passing an absolute/fixed box: above
                        // it, only its containing block's clip
                        // chain applies (see `seeking` above).
                        // A viewport-fixed box's containing
                        // block is the viewport even though
                        // ancestors above may be positioned.
                        if bx.is_viewport_fixed {
                            seeking = Seek::Fixed;
                        } else if bx.style.position
                            == PositionKind::Absolute
                        {
                            seeking = Seek::Absolute;
                        } else if bx.style.position
                            == PositionKind::Fixed
                        {
                            seeking = Seek::Fixed;
                        }
                    }
                    cur = bx.parent.and_then(|p| by_dom.get(&p).copied());
                }
                chain.reverse();
                chain
            };
        // The translucent stacking-context ancestors of a box,
        // root-first (the box itself included when it is one):
        // the groups whose `PushOpacity` must wrap the box's
        // items. Keyed by the element's compositing key; text
        // leaves have no key of their own and never contribute
        // an entry — their parent element's entry covers them.
        let opacity_chain = |bi: usize| -> Vec<(u64, f32)> {
            let mut chain: Vec<(u64, f32)> = Vec::new();
            let mut cur = Some(bi);
            while let Some(i) = cur {
                let bx = &boxes[i];
                if bx.style.opacity < 1.0
                    && let Some(dom) = bx.dom
                {
                    chain.push((LayoutTree::dom_key(dom), bx.style.opacity));
                }
                cur = bx.parent.and_then(|p| by_dom.get(&p).copied());
            }
            chain.reverse();
            chain
        };
        // The compositing key of a box: its own element's key, or
        // for a text leaf the nearest ancestor element's — the
        // leaf's page transform is the same map as its parent
        // element's, so a `CompositingUpdate` for the parent
        // patches the leaf too.
        let compositing_key = |bi: usize| -> u64 {
            let mut cur = Some(bi);
            while let Some(i) = cur {
                let bx = &boxes[i];
                if let Some(dom) = bx.dom {
                    return LayoutTree::dom_key(dom);
                }
                cur = bx.parent.and_then(|p| by_dom.get(&p).copied());
            }
            0
        };
        // The two stacks the walk maintains, reconciled per box
        // against the box's own chains (pop to the common prefix,
        // then push the rest).
        let mut clip_stack: Vec<([f32; 4], Option<ResolvedCorners>, Option<ResolvedClipShape>)> =
            Vec::new();
        let mut opacity_stack: Vec<(u64, f32)> = Vec::new();
        // The fixed stack (M6 Phase 3, Rec 1): at most one level —
        // a box is either inside a viewport-fixed subtree or it
        // is not. The chain walks the box's ancestors (a fixed
        // box's descendants are fixed too — their own
        // `is_viewport_fixed` is false, they are static).
        let fixed_chain = |bi: usize| -> Vec<bool> {
            let mut cur = Some(bi);
            while let Some(i) = cur {
                if boxes[i].is_viewport_fixed {
                    return vec![true];
                }
                cur = boxes[i].parent.and_then(|p| by_dom.get(&p).copied());
            }
            Vec::new()
        };
        let mut fixed_stack: Vec<bool> = Vec::new();
        // Text selection (highlight round): the selected runs,
        // grouped by leaf box index so the walk below can emit
        // each leaf's rects just before its glyphs — under the
        // text, inside the leaf's clip/transform scope, exactly
        // like the editable control's `SelectionRect`s.
        let mut selection_by_leaf: HashMap<usize, Vec<[f32; 4]>> = HashMap::new();
        for (leaf, rect) in layout.selection_highlight_rects() {
            selection_by_leaf.entry(leaf).or_default().push(rect);
        }
        // Find-in-page matches (M10 Rec 6): same grouping as
        // the selection above — one rect per line run, emitted
        // just before the leaf's glyphs so the fill sits under
        // the text. The current match rides the strong orange,
        // the rest the dim yellow.
        let mut find_by_leaf: HashMap<usize, Vec<([f32; 4], bool)>> = HashMap::new();
        for (leaf, rect, current) in layout.find_match_rects() {
            find_by_leaf.entry(leaf).or_default().push((rect, current));
        }
        // Damage: the canvas plus every box's transformed bounds
        // (glyph-only boxes contribute their box rects here, since
        // glyph items carry no bounds of their own); item bounds
        // are unioned in a final pass below.
        let mut damage = DamageRect {
            x: 0.0,
            y: 0.0,
            width: layout.viewport.0,
            height: layout.viewport.1,
        };
        for &bi in &order {
            let bx = &boxes[bi];
            let page_t = transforms[bi];
            // Rec 1 (M6 Phase 3): reconcile the fixed stack first
            // (outermost) — a viewport-fixed subtree paints in
            // viewport coordinates, so its items ride inside a
            // `PushFixed` scope.
            reconcile_stack(
                &mut list,
                &mut fixed_stack,
                &fixed_chain(bi),
                |_| DisplayItem::PushFixed,
                || DisplayItem::PopFixed,
            );
            let in_fixed = !fixed_stack.is_empty();
            // Rec 5: reconcile the clip stack against this box's
            // chain, each entry mapped to page space by the box's
            // own page transform.
            let page_chain: Vec<([f32; 4], Option<ResolvedCorners>, Option<ResolvedClipShape>)> =
                clip_chain(bi)
                    .iter()
                    .map(|(r, radii, shape)| {
                        (
                            transform_rect(*r, &page_t),
                            radii.map(|r| scale_radii(r, &page_t)),
                            shape
                                .as_ref()
                                .and_then(|s| transform_clip_shape(s, &page_t)),
                        )
                    })
                    .collect();
            reconcile_stack(
                &mut list,
                &mut clip_stack,
                &page_chain,
                |&(r, radii, ref shape)| DisplayItem::PushClip {
                    x: r[0],
                    y: r[1],
                    width: r[2],
                    height: r[3],
                    radii,
                    shape: shape.clone(),
                },
                || DisplayItem::PopClip,
            );
            // Rec 6: reconcile the opacity stack against this
            // box's translucent-ancestor chain.
            reconcile_stack(
                &mut list,
                &mut opacity_stack,
                &opacity_chain(bi),
                |&(id, opacity)| DisplayItem::PushOpacity { id, opacity },
                || DisplayItem::PopOpacity,
            );
            // Rec 7: the box's page transform, pushed around its
            // own items only. The identity needs no item (the
            // renderer treats an empty stack as the identity), so
            // untransformed documents pay nothing for this.
            let has_transform = page_t != Affine::identity();
            if has_transform {
                list.0.push(DisplayItem::PushTransform {
                    id: compositing_key(bi),
                    matrix: page_t,
                });
            }
            // Record 99: `visibility: hidden` / `collapse` paints
            // nothing for the box or its subtree — but the clip /
            // opacity / transform stacks above were already
            // reconciled for this box, so descendants with
            // `visibility: visible` still paint inside them. A
            // text leaf's style is its parent element's clone, so
            // the leaf inherits the parent's visibility.
            // Record 181: backface-hidden facing away paints
            // nothing for this box (descendant elements decide
            // by their own facing — flattened projection).
            let hidden = matches!(
                bx.style.visibility,
                Visibility::Hidden | Visibility::Collapse
            ) || bx.backface_hidden;
            // A box with no `dom` is a text leaf: its style is its
            // parent element's clone, so its background and
            // box-shadows are the parent's — the parent's own box
            // already paints them, and the leaf painting them
            // again would draw a second shadow around the text
            // run's rect. A leaf paints only its glyphs.
            if !hidden && bx.dom.is_some() {
                // Record 115: `backdrop-filter` — emitted BEFORE
                // the outer box-shadows and the background, so the
                // renderer's capture at this item holds exactly the
                // backdrop (everything in paint order behind the
                // element); the element's own shadow and background
                // paint over the filtered result, never into it.
                // Blur lengths resolve to px here — the renderer
                // has no font/viewport context to resolve them.
                if !bx.style.backdrop_filter.is_empty() {
                    let filters: Vec<FilterFunction> = bx
                        .style
                        .backdrop_filter
                        .iter()
                        .map(|f| match f {
                            FilterFunction::Blur(l) => {
                                FilterFunction::Blur(CssLength::Px(l.resolve_px(
                                    bx.style.font_size,
                                    layout.root_font_size,
                                    layout.viewport,
                                    0.0,
                                )))
                            }
                            other => other.clone(),
                        })
                        .collect();
                    list.0.push(DisplayItem::BackdropFilter {
                        x: bx.x,
                        y: bx.y,
                        width: bx.width,
                        height: bx.height,
                        radii: if bx.radii.is_zero() {
                            None
                        } else {
                            Some(bx.radii)
                        },
                        filters,
                    });
                }
                // Box-shadows, resolved once per box: outer layers before
                // the background (they paint behind the box), inset
                // layers after it (above the background, below the
                // content). Each side is emitted in reverse author order
                // so the first-listed layer paints on top.
                let shadows: Vec<ResolvedShadow> = bx
                    .style
                    .box_shadow
                    .iter()
                    .map(|s| {
                        s.clone().resolve(
                            bx.style.font_size,
                            layout.root_font_size,
                            layout.viewport,
                            bx.style.color,
                        )
                    })
                    .collect();
                for shadow in shadows.iter().rev().filter(|s| !s.inset) {
                    list.0.push(shadow_item(bx, *shadow));
                }
                // Honour background alpha: a transparent or
                // translucent overlay must not paint opaque
                // (rgba(0,0,0,0) full-page overlays painted
                // solid black over cookies.com/Facebook).
                if let Some(bg) = bx.style.background {
                    let alpha = bx.style.background_alpha.clamp(0.0, 1.0);
                    // Mask (2026-12-20, icon-mask pattern): the
                    // background fill shows only through the mask
                    // image's alpha. While a mask is specified but
                    // its image has not arrived (or failed), paint
                    // NOTHING for the fill — the unmasked solid
                    // square is the bug this replaces.
                    if alpha > 0.0 && bx.style.mask_image.is_some() {
                        if let Some(resource) = bx.mask_image {
                            let mut color = rgba(bg);
                            color[3] = alpha;
                            let tiles = image_tiles(
                                bx,
                                layout.viewport,
                                bx.mask_image_size,
                                bx.style.mask_size,
                                bx.style.mask_repeat,
                                bx.style.mask_position,
                            );
                            if !tiles.is_empty() {
                                let clip_rect = transform_rect(
                                    [bx.x, bx.y, bx.width, bx.height],
                                    &page_t,
                                );
                                list.0.push(DisplayItem::PushClip {
                                    x: clip_rect[0],
                                    y: clip_rect[1],
                                    width: clip_rect[2],
                                    height: clip_rect[3],
                                    radii: if bx.radii.is_zero() {
                                        None
                                    } else {
                                        Some(scale_radii(bx.radii, &page_t))
                                    },
                                    shape: None,
                                });
                                for [x, y, w, h] in tiles {
                                    list.0.push(DisplayItem::MaskedImage {
                                        resource: ResourceId(resource),
                                        x,
                                        y,
                                        width: w,
                                        height: h,
                                        color,
                                    });
                                }
                                list.0.push(DisplayItem::PopClip);
                            }
                        }
                    } else if alpha > 0.0 {
                        let mut color = rgba(bg);
                        color[3] = alpha;
                        if bx.radii.is_zero() {
                            list.0.push(DisplayItem::FillRect {
                                x: bx.x,
                                y: bx.y,
                                width: bx.width,
                                height: bx.height,
                                color,
                            });
                        } else {
                            list.0.push(DisplayItem::RoundedRect {
                                x: bx.x,
                                y: bx.y,
                                width: bx.width,
                                height: bx.height,
                                radii: bx.radii,
                                color,
                            });
                        }
                    }
                }
                // The border: after the background (it paints
                // over the background's edge), before inset
                // shadows and content. Per-side style/color;
                // a uniform solid border is one `Border` ring
                // item, anything else decomposes into segment
                // fills (see `emit_border`).
                if !bx.style.border.is_empty() {
                    emit_border(&mut list, bx, layout.root_font_size, layout.viewport);
                }
                for shadow in shadows.iter().rev().filter(|s| s.inset) {
                    list.0.push(shadow_item(bx, *shadow));
                }
                // Record 112: column rules. A multicol container's
                // rules paint in its own background/border phase —
                // above its background and border, below its content
                // (the descendants paint later, in paint order, so
                // emitting here keeps the rules under the text).
                // The geometry comes from the layout tree; the
                // style (width / style / color) from this box.
                if let Some(geom) = layout.column_rule_geometry(bx.taffy) {
                    emit_column_rules(&mut list, bx, &geom, layout.root_font_size, layout.viewport);
                }
            }
            // Stage 11 Rec 1/3: images. The background image paints
            // above the background fill and below the content, clipped
            // to the box's padding box (with its border-radius, when
            // set); the `<img>` content image paints as the content.
            // The PushClip/PopClip pair is balanced inside this box's
            // iteration, so the clip stack above is unaffected. The
            // clip rect is page space — the box's padding box mapped
            // through the box's page transform — while the tiles
            // stay in layout space and the renderer transforms them.
            if !hidden && let Some(resource) = bx.background_image {
                let tiles = background_tiles(bx, layout.viewport);
                if !tiles.is_empty() {
                    let clip_rect = transform_rect([bx.x, bx.y, bx.width, bx.height], &page_t);
                    list.0.push(DisplayItem::PushClip {
                        x: clip_rect[0],
                        y: clip_rect[1],
                        width: clip_rect[2],
                        height: clip_rect[3],
                        radii: if bx.radii.is_zero() {
                            None
                        } else {
                            Some(scale_radii(bx.radii, &page_t))
                        },
                        shape: None,
                    });
                    for [x, y, w, h] in tiles {
                        list.0.push(DisplayItem::Image {
                            resource: ResourceId(resource),
                            x,
                            y,
                            width: w,
                            height: h,
                        });
                    }
                    list.0.push(DisplayItem::PopClip);
                }
            }
            // Stage 15 Rec 7: CSS gradient backgrounds. A linear
            // gradient is a vector quad subdivided per stop segment
            // (exact for any stop count — see
            // `path::linear_gradient_quad`); a radial gradient
            // rasterises to a Blob (per-pixel evaluation, like an
            // inline SVG's radial fill). The radial route needs
            // the DOM + raster cache, so plain `build()` paints
            // nothing for a radial background — the box keeps its
            // background fill. `background-image` and
            // `background_gradient` are mutually exclusive in the
            // cascade (setting one clears the other), and a text
            // leaf's style is its parent's clone, so this is
            // guarded by `bx.dom.is_some()` — the parent's own
            // box already paints its gradient. Rounded boxes clip
            // the gradient to the padding box, like the
            // background-image tiles above.
            if !hidden
                && bx.dom.is_some()
                && let Some(gradient) = &bx.style.background_gradient
            {
                let needs_clip = !bx.radii.is_zero();
                if needs_clip {
                    let clip_rect = transform_rect([bx.x, bx.y, bx.width, bx.height], &page_t);
                    list.0.push(DisplayItem::PushClip {
                        x: clip_rect[0],
                        y: clip_rect[1],
                        width: clip_rect[2],
                        height: clip_rect[3],
                        radii: Some(scale_radii(bx.radii, &page_t)),
                        shape: None,
                    });
                }
                match &gradient.kind {
                    GradientKind::Linear { .. } => {
                        let verts = linear_gradient_quad(bx.x, bx.y, bx.width, bx.height, gradient);
                        if !verts.is_empty() {
                            list.0.push(DisplayItem::VectorPath {
                                vertices: verts,
                                bounds: [bx.x, bx.y, bx.width, bx.height],
                            });
                        }
                    }
                    GradientKind::Radial { .. } => {
                        if let (Some(dom_id), Some((_, cache))) = (bx.dom, svg.as_mut()) {
                            Self::emit_radial_background(
                                &mut list,
                                &mut new_blobs,
                                cache,
                                dom_id,
                                bx,
                                gradient,
                            );
                        }
                    }
                }
                if needs_clip {
                    list.0.push(DisplayItem::PopClip);
                }
            }
            // Stage 16 (M8 Phase 2, Rec 5): the poster (`bx.image`)
            // is skipped while the video is live — the frame Blob
            // below replaces it. When the video is not live the
            // poster paints exactly like an `<img>`.
            let video_live = bx.svg_canvas == Some(SvgCanvasKind::Video) && bx.video_live;
            if !hidden && let Some(resource) = bx.image.filter(|_| !video_live) {
                // Record 99: `object-fit` sizes the content inside
                // the box; `cover` overflows it and is clipped to
                // the box (with its radii — rounded avatars). The
                // clip is balanced inside this box's iteration,
                // like the background-image tiles above.
                let dest =
                    object_fit_dest(bx, layout.viewport).unwrap_or([0.0, 0.0, bx.width, bx.height]);
                let needs_clip = bx.style.object_fit == ObjectFit::Cover;
                if needs_clip {
                    let clip_rect = transform_rect([bx.x, bx.y, bx.width, bx.height], &page_t);
                    list.0.push(DisplayItem::PushClip {
                        x: clip_rect[0],
                        y: clip_rect[1],
                        width: clip_rect[2],
                        height: clip_rect[3],
                        radii: if bx.radii.is_zero() {
                            None
                        } else {
                            Some(scale_radii(bx.radii, &page_t))
                        },
                        shape: None,
                    });
                }
                list.0.push(DisplayItem::Image {
                    resource: ResourceId(resource),
                    x: bx.x + dest[0],
                    y: bx.y + dest[1],
                    width: dest[2],
                    height: dest[3],
                });
                if needs_clip {
                    list.0.push(DisplayItem::PopClip);
                }
            }
            // Stage 15 Rec 3/5: inline `<svg>` content. The box
            // is the svg's viewport; its children paint as
            // vector triangles (solid + two-stop linear fills)
            // or as one raster Blob (radial / multi-stop
            // gradients), clipped to the box. Needs the DOM +
            // raster cache, so plain `build()` paints nothing
            // for an svg box (its background still paints).
            if !hidden
                && bx.svg_canvas == Some(SvgCanvasKind::Svg)
                && let (Some(svg_id), Some((dom, cache))) = (bx.dom, svg.as_mut())
            {
                Self::emit_svg(
                    &mut list,
                    &mut new_blobs,
                    layout,
                    dom,
                    cache,
                    svg_id,
                    bx,
                    svg_images,
                    page_t,
                );
            }
            // Stage 15 (M7 Phase 3, Rec 8): a `<canvas>` with a
            // live bitmap paints it as a Blob at the box's rect.
            // The Blob is emitted whenever the canvas is live
            // (even unchanged — the id is deterministic, so the
            // shell already holds the pixels); a fresh bitmap
            // rides `new_blobs` only when it is in `canvas_new`
            // (dirty canvases only — see `build_with_svg_and_canvas`).
            if !hidden
                && bx.svg_canvas == Some(SvgCanvasKind::Canvas)
                && let Some(canvas_id) = bx.dom
                && canvas_live.contains(&canvas_id)
            {
                let id = canvas_blob_id(canvas_id);
                if let Some((_, resource)) = canvas_new.iter().find(|(d, _)| *d == canvas_id) {
                    new_blobs.push((id, resource.clone()));
                }
                list.0.push(DisplayItem::Blob {
                    resource: id,
                    x: bx.x,
                    y: bx.y,
                    width: bx.width,
                    height: bx.height,
                });
            }
            // Stage 16 (M8 Phase 2, Rec 5): a `<video>` box paints
            // its current frame as a Blob at the box's rect when
            // live (the shell holds the latest frame under the
            // deterministic `video_blob_id` and re-uploads it on
            // every presented frame); with no frame yet and no
            // poster it paints black, like a browser's empty
            // video box; with a poster and no frame yet, the
            // poster above is the picture.
            if !hidden
                && bx.svg_canvas == Some(SvgCanvasKind::Video)
                && let Some(video_id) = bx.dom
            {
                if bx.video_live {
                    // Record 99: a video frame is `object-fit`
                    // content too — same sizing and `cover` clip
                    // as an `<img>` above.
                    let dest = object_fit_dest(bx, layout.viewport)
                        .unwrap_or([0.0, 0.0, bx.width, bx.height]);
                    let needs_clip = bx.style.object_fit == ObjectFit::Cover;
                    if needs_clip {
                        let clip_rect = transform_rect([bx.x, bx.y, bx.width, bx.height], &page_t);
                        list.0.push(DisplayItem::PushClip {
                            x: clip_rect[0],
                            y: clip_rect[1],
                            width: clip_rect[2],
                            height: clip_rect[3],
                            radii: if bx.radii.is_zero() {
                                None
                            } else {
                                Some(scale_radii(bx.radii, &page_t))
                            },
                            shape: None,
                        });
                    }
                    list.0.push(DisplayItem::Blob {
                        resource: video_blob_id(video_id),
                        x: bx.x + dest[0],
                        y: bx.y + dest[1],
                        width: dest[2],
                        height: dest[3],
                    });
                    if needs_clip {
                        list.0.push(DisplayItem::PopClip);
                    }
                } else if bx.image.is_none() {
                    list.0.push(DisplayItem::FillRect {
                        x: bx.x,
                        y: bx.y,
                        width: bx.width,
                        height: bx.height,
                        color: [0.0, 0.0, 0.0, 1.0],
                    });
                }
            }
            // Iframe paint-order marker: at the content phase
            // of the iframe box (after its background/border),
            // so the engine splices the child frame exactly
            // where the replaced content paints. A hidden
            // iframe emits no marker and its frame does not
            // composite.
            if !hidden
                && bx.svg_canvas == Some(SvgCanvasKind::Iframe)
                && let Some(dom_id) = bx.dom
            {
                list.0.push(DisplayItem::FrameMarker {
                    id: LayoutTree::dom_key(dom_id),
                });
            }
            if !hidden && !bx.glyphs.is_empty() {
                // Text selection (highlight round): this leaf's
                // selected runs paint first, so the purple sits
                // under the glyphs — the glyph colour is
                // untouched, so the text stays readable.
                if let Some(rects) = selection_by_leaf.get(&bi) {
                    for r in rects {
                        list.0.push(DisplayItem::SelectionRect {
                            x: r[0],
                            y: r[1],
                            width: r[2],
                            height: r[3],
                            color: TEXT_SELECTION_COLOR,
                        });
                    }
                }
                // Find-in-page matches (M10 Rec 6): same spot
                // as the selection — under the glyphs, before
                // them in the list. The current match is orange,
                // the rest dim yellow.
                if let Some(rects) = find_by_leaf.get(&bi) {
                    for (r, current) in rects {
                        list.0.push(DisplayItem::SelectionRect {
                            x: r[0],
                            y: r[1],
                            width: r[2],
                            height: r[3],
                            color: if *current {
                                FIND_CURRENT_COLOR
                            } else {
                                FIND_MATCH_COLOR
                            },
                        });
                    }
                }
                // Group consecutive glyphs of the same color into one item.
                let mut current_color = bx.glyphs[0].color;
                let mut current: Vec<PaintGlyph> = Vec::new();
                for g in &bx.glyphs {
                    if g.color != current_color {
                        list.0.push(DisplayItem::Glyphs {
                            color: rgba(current_color),
                            glyphs: std::mem::take(&mut current),
                        });
                        current_color = g.color;
                    }
                    current.push(PaintGlyph {
                        // The layout glyph's cache key becomes the
                        // serialisable wire key here, at the paint
                        // boundary — layout never sees the wire form.
                        key: GlyphKey::from(g.cache_key),
                        x: g.x,
                        y: g.y,
                    });
                }
                if !current.is_empty() {
                    list.0.push(DisplayItem::Glyphs {
                        color: rgba(current_color),
                        glyphs: current,
                    });
                }
            }
            if has_transform {
                list.0.push(DisplayItem::PopTransform);
            }
            // Damage: this box's bounds under its page transform —
            // except viewport-fixed boxes, whose bounds are in
            // viewport space: unioning them would inflate the page
            // damage (and the page's maximum scroll) by the
            // viewport scroll.
            if !in_fixed {
                // Clipped boxes contribute only their visible part
                // (2026-12-20): only the part inside the effective
                // clip can paint or be scrolled to, so unioning the
                // raw box let clipped overflow (a 5000px child in a
                // 100px overflow:hidden hero, a closed dropdown)
                // inflate the damage — and with it the max scroll —
                // into a long blank tail past the footer. Intersect
                // in layout space, then transform: intersecting the
                // two transformed AABBs instead would keep area the
                // clip excludes under rotate/skew.
                let rect = [bx.x, bx.y, bx.width, bx.height];
                let rect = match bx.clip {
                    Some(clip) => intersect_rects(rect, clip),
                    None => rect,
                };
                if rect[2] > 0.0 && rect[3] > 0.0 {
                    damage = damage.union_rect(transform_rect(rect, &page_t));
                }
            }
        }
        // Close whatever the walk left open (the last box's chains).
        while !clip_stack.is_empty() {
            clip_stack.pop();
            list.0.push(DisplayItem::PopClip);
        }
        while !opacity_stack.is_empty() {
            opacity_stack.pop();
            list.0.push(DisplayItem::PopOpacity);
        }
        while !fixed_stack.is_empty() {
            fixed_stack.pop();
            list.0.push(DisplayItem::PopFixed);
        }
        // Stage 18 (M9 stage 3): the DevTools highlight — one
        // outline rect per border box of the highlighted node,
        // LAST in the list so it draws on top of the page. The
        // rect is the box's border box under its page transform
        // (an AABB — exact for translate/scale, an
        // over-approximation for rotate/skew, which is safe for
        // an outline); a viewport-fixed box's coords are
        // viewport-space, so the viewport scroll is added back
        // to land it in page space. Zero-size boxes draw nothing
        // and are skipped. A dead id (no boxes) emits nothing —
        // a highlight never outlives its document.
        if let Some(id) = layout.highlight {
            for (bi, bx) in boxes.iter().enumerate() {
                if bx.dom != Some(id) || bx.width <= 0.0 || bx.height <= 0.0 {
                    continue;
                }
                let mut rect = transform_rect([bx.x, bx.y, bx.width, bx.height], &transforms[bi]);
                if bx.is_viewport_fixed {
                    rect[0] += layout.viewport_scroll.0;
                    rect[1] += layout.viewport_scroll.1;
                }
                list.0.push(DisplayItem::Highlight {
                    x: rect[0],
                    y: rect[1],
                    width: rect[2],
                    height: rect[3],
                    color: DEVTOOLS_HIGHLIGHT_COLOR,
                });
            }
        }
        // Damage, second half: every item's bounds under the
        // transform active at that point in the list — a shadow's
        // falloff can leave its box, and a rotated item's bounds
        // exceed its untransformed rect. `PushClip` bounds are
        // page space already (built that way above) and are
        // covered by the box bounds, so they are skipped here.
        // Items inside a fixed scope are viewport-space and
        // skipped too (same reason as the box union above).
        let mut transform_stack: Vec<Affine> = Vec::new();
        let mut fixed_depth = 0usize;
        // Effective clip (page space) for damage: items paint
        // only inside it, so only that part is damage / scrollable
        // overflow (2026-12-20 blank-tail fix, item half).
        let mut clip_stack: Vec<[f32; 4]> = Vec::new();
        for item in &list.0 {
            match item {
                DisplayItem::PushFixed => {
                    fixed_depth += 1;
                }
                DisplayItem::PopFixed => {
                    fixed_depth = fixed_depth.saturating_sub(1);
                }
                DisplayItem::PushTransform { matrix, .. } => {
                    transform_stack.push(*matrix);
                }
                DisplayItem::PopTransform => {
                    transform_stack.pop();
                }
                // Page-space clip rects bound what can paint:
                // intersect item bounds with the effective clip
                // (same clipped-overflow rule as the box union
                // above), or a shadow/image inside a clipped hero
                // re-stretches the damage the box union avoided.
                DisplayItem::PushClip {
                    x,
                    y,
                    width,
                    height,
                    ..
                } => {
                    let rect = [*x, *y, *width, *height];
                    let effective = match clip_stack.last() {
                        Some(parent) => intersect_rects(*parent, rect),
                        None => rect,
                    };
                    clip_stack.push(effective);
                }
                DisplayItem::PopClip => {
                    clip_stack.pop();
                }
                _ => {
                    if fixed_depth > 0 {
                        continue;
                    }
                    let t = transform_stack
                        .last()
                        .copied()
                        .unwrap_or_else(Affine::identity);
                    if let Some(mut b) = item.transformed_bounds(&t) {
                        if let Some(clip) = clip_stack.last() {
                            b = intersect_rects(b, *clip);
                        }
                        if b[2] > 0.0 && b[3] > 0.0 {
                            damage = damage.union_rect(b);
                        }
                    }
                }
            }
        }
        list.1 = Some(damage);
        // Record 141 (M10 Rec 7 — page zoom): the list was built
        // in CSS px; scale it into device px against the tree's
        // zoom factor. The damage rect scales with the items (see
        // `DisplayList::scale`), so the compositor's `content -
        // viewport` derivation and the shell's max-scroll stay in
        // the same space as the painted items. At zoom 1.0 this
        // is a no-op — the unzoomed path pays nothing.
        list.scale(layout.zoom);
        (list, new_blobs)
    }

    /// Paint one inline `<svg>` box (Stage 15, M7 Phase 2): the
    /// box is the svg's viewport. Vector-first: solid shapes and
    /// two-stop linear gradients tessellate to `VectorPath`
    /// items, clipped to the box; a radial or multi-stop
    /// gradient forces the raster route (one Blob, cached by
    /// content fingerprint + bitmap size). A raster refusal
    /// (oversize bitmap, tessellation failure) falls through to
    /// the vector route, which paints the shapes it can express
    /// and skips the rest — a shape whose tessellation fails is
    /// skipped individually, never the whole svg.
    #[allow(clippy::too_many_arguments)]
    fn emit_svg(
        list: &mut DisplayList,
        new_blobs: &mut Vec<(ResourceId, Resource)>,
        layout: &LayoutTree,
        dom: &Dom,
        cache: &mut SvgRasterCache,
        svg_id: pluto_html::NodeId,
        bx: &LayoutBox,
        svg_images: &HashMap<pluto_html::NodeId, ResourceId>,
        page_t: Affine,
    ) {
        if bx.width <= 0.0 || bx.height <= 0.0 {
            return;
        }
        let content = collect_svg_content(dom, svg_id, &layout.node_styles, (bx.width, bx.height));
        if content.shapes.is_empty() && content.texts.is_empty() && content.images.is_empty() {
            return;
        }
        let view = view_box_transform(
            bx.width,
            bx.height,
            dom.attr(svg_id, "viewBox").and_then(parse_view_box),
            dom.attr(svg_id, "preserveAspectRatio"),
        );
        if !content.shapes.is_empty() || !content.texts.is_empty() {
            // A raster refusal (oversize bitmap, tessellation
            // failure) falls through to the vector route, which
            // paints the items it can express and skips the rest
            // (complex clips then clip by their bounds only —
            // the PushClip polygon fallback in emit_svg_vector).
            let rastered = if svg_needs_raster(&content) {
                Self::emit_svg_raster(list, new_blobs, dom, cache, svg_id, &content, view, bx)
            } else {
                false
            };
            if !rastered {
                Self::emit_svg_vector(list, &content, view, bx, page_t);
            }
        }
        // Stage 15 (M7 Phase 3, Rec 10): `<svg><image>` elements
        // paint as `Image` items at their (viewBox-mapped) rects,
        // above the shapes — only when the tab thread resolved
        // the href to a resource id (an unfetched / broken image
        // paints nothing, like a broken `<img>`).
        for img in &content.images {
            let Some(resource) = svg_images.get(&img.dom) else {
                continue;
            };
            let (x0, y0) = view.apply(img.x, img.y);
            let (x1, y1) = view.apply(img.x + img.width, img.y + img.height);
            let pushed = push_svg_clips(list, &img.clips, view, bx, page_t);
            list.0.push(DisplayItem::Image {
                resource: *resource,
                x: bx.x + x0,
                y: bx.y + y0,
                width: (x1 - x0).abs(),
                height: (y1 - y0).abs(),
            });
            for _ in 0..pushed {
                list.0.push(DisplayItem::PopClip);
            }
        }
    }

    /// Raster route for one svg box: one Blob for the whole svg,
    /// at the box's used size. Returns true when a Blob was
    /// emitted (cache hit or fresh raster); false when the
    /// rasteriser refused (oversize/empty/tessellation failure).
    /// The Blob id is deterministic (`svg_blob_id`), so a scroll
    /// rebuild names the id the shell already holds and no
    /// `ResourceReady` is sent twice — a fresh bitmap is
    /// returned in `new_blobs` only on a cache miss.
    #[allow(clippy::too_many_arguments)]
    fn emit_svg_raster(
        list: &mut DisplayList,
        new_blobs: &mut Vec<(ResourceId, Resource)>,
        dom: &Dom,
        cache: &mut SvgRasterCache,
        svg_id: pluto_html::NodeId,
        content: &SvgContent,
        view: Affine,
        bx: &LayoutBox,
    ) -> bool {
        let w = bx.width.round().max(0.0) as u32;
        let h = bx.height.round().max(0.0) as u32;
        if w == 0 || h == 0 {
            return false;
        }
        let id = svg_blob_id(svg_id);
        let fingerprint = svg_fingerprint(dom, svg_id);
        if cache.get(svg_id, w, h, fingerprint).is_some() {
            list.0.push(DisplayItem::Blob {
                resource: id,
                x: bx.x,
                y: bx.y,
                width: bx.width,
                height: bx.height,
            });
            return true;
        }
        let Some(img) = rasterize_svg_content(content, view, w, h) else {
            return false;
        };
        let resource = Resource::Image {
            width: img.width,
            height: img.height,
            rgba: img.rgba,
        };
        cache.insert(svg_id, w, h, fingerprint, id, resource.clone());
        new_blobs.push((id, resource));
        list.0.push(DisplayItem::Blob {
            resource: id,
            x: bx.x,
            y: bx.y,
            width: bx.width,
            height: bx.height,
        });
        true
    }

    /// Vector route for one svg box (record 182: shapes and
    /// text merged in document order): one `VectorPath` per
    /// shape, one `Glyphs` per text run, each wrapped in its
    /// clip levels as `PushClip` polygons. Vertices/glyphs map
    /// by the viewBox transform, shapes clip to the box
    /// (Sutherland–Hodgman — the viewport clip, including
    /// `slice` overflow), then translate to the box position.
    /// A shape whose tessellation fails is skipped, never the
    /// whole svg. Complex clips reach here only on a raster
    /// refusal; they clip by bounds (documented fallback).
    fn emit_svg_vector(
        list: &mut DisplayList,
        content: &SvgContent,
        view: Affine,
        bx: &LayoutBox,
        page_t: Affine,
    ) {
        let clip = [0.0, 0.0, bx.width, bx.height];
        let view_scale = (view.a * view.a + view.b * view.b).sqrt().max(0.01);
        let mut items: Vec<(
            usize,
            Option<&crate::svg::SvgShape>,
            Option<&crate::svg::SvgTextRun>,
        )> = Vec::new();
        for shape in &content.shapes {
            items.push((shape.order, Some(shape), None));
        }
        for run in &content.texts {
            items.push((run.order, None, Some(run)));
        }
        items.sort_by_key(|(order, _, _)| *order);
        for (_, shape, run) in items {
            if let Some(shape) = shape {
                let Ok(mut verts) = tessellate_svg_shape(shape, content.viewport) else {
                    continue;
                };
                if verts.is_empty() {
                    continue;
                }
                for v in &mut verts {
                    let (x, y) = view.apply(v.position[0], v.position[1]);
                    v.position = [x, y];
                }
                let verts = clip_colored_triangles(&verts, clip);
                if verts.is_empty() {
                    continue;
                }
                let verts = verts
                    .into_iter()
                    .map(|mut v| {
                        v.position[0] += bx.x;
                        v.position[1] += bx.y;
                        v
                    })
                    .collect();
                let pushed = push_svg_clips(list, &shape.clips, view, bx, page_t);
                list.0.push(DisplayItem::VectorPath {
                    vertices: verts,
                    bounds: [bx.x, bx.y, bx.width, bx.height],
                });
                for _ in 0..pushed {
                    list.0.push(DisplayItem::PopClip);
                }
            }
            if let Some(run) = run {
                let color = match &run.fill {
                    SvgPaint::Solid(c) => *c,
                    // Gradient text forces raster; on refusal,
                    // paint nothing rather than a wrong colour.
                    _ => continue,
                };
                let glyphs: Vec<PaintGlyph> = run
                    .glyphs
                    .iter()
                    .map(|g| {
                        let (ux, uy) = run.transform.apply(run.anchored_x() + g.x, run.y + g.y);
                        let (vx, vy) = view.apply(ux, uy);
                        let mut key = GlyphKey::from(g.key);
                        key.font_size_bits = (run.font_size * view_scale).to_bits();
                        PaintGlyph {
                            key,
                            x: bx.x + vx,
                            y: bx.y + vy,
                        }
                    })
                    .collect();
                if glyphs.is_empty() {
                    continue;
                }
                let pushed = push_svg_clips(list, &run.clips, view, bx, page_t);
                list.0.push(DisplayItem::Glyphs { color, glyphs });
                for _ in 0..pushed {
                    list.0.push(DisplayItem::PopClip);
                }
            }
        }
    }

    /// Raster route for one radial CSS gradient background: one
    /// Blob at the box's used size, cached by element id,
    /// size, and gradient fingerprint (see `emit_svg_raster`
    /// for the deterministic-id contract). Oversize bitmaps
    /// paint nothing — the box keeps its background fill.
    fn emit_radial_background(
        list: &mut DisplayList,
        new_blobs: &mut Vec<(ResourceId, Resource)>,
        cache: &mut SvgRasterCache,
        dom_id: pluto_html::NodeId,
        bx: &LayoutBox,
        gradient: &pluto_css::Gradient,
    ) {
        let w = bx.width.round().max(0.0) as u32;
        let h = bx.height.round().max(0.0) as u32;
        if w == 0 || h == 0 || (w as usize).saturating_mul(h as usize) > MAX_RASTER_PIXELS {
            return;
        }
        let id = bg_gradient_blob_id(dom_id);
        let fingerprint = gradient_fingerprint(gradient);
        if cache.get(dom_id, w, h, fingerprint).is_some() {
            list.0.push(DisplayItem::Blob {
                resource: id,
                x: bx.x,
                y: bx.y,
                width: bx.width,
                height: bx.height,
            });
            return;
        }
        let img = rasterize_gradient_rect(gradient, w, h);
        let resource = Resource::Image {
            width: img.width,
            height: img.height,
            rgba: img.rgba,
        };
        cache.insert(dom_id, w, h, fingerprint, id, resource.clone());
        new_blobs.push((id, resource));
        list.0.push(DisplayItem::Blob {
            resource: id,
            x: bx.x,
            y: bx.y,
            width: bx.width,
            height: bx.height,
        });
    }

    /// Patch this list in place with a compositing update (M6
    /// Phase 2, Rec 9): for each `CompositedUpdate`, every
    /// `PushTransform` with the matching id takes the new matrix
    /// and every `PushOpacity` with the matching id takes the new
    /// opacity. The update carries only the changed elements, so
    /// a transform-only frame never rebuilds or resubmits the
    /// list. Returns how many items were patched (0 when the
    /// update names nothing in this list — a stale update for a
    /// rebuilt list). Damage expands to the whole viewport
    /// afterwards: the old and new positions of a moved item can
    /// be anywhere, and a transformed item's old bounds are not
    /// recoverable from the patched list, so a full repaint is
    /// the safe invalidation.
    pub fn apply_compositing_update(&mut self, updates: &[CompositedUpdate]) -> usize {
        let mut patched = 0;
        let mut max_delta = (0.0f32, 0.0f32);
        for update in updates {
            for item in self.0.iter_mut() {
                match item {
                    DisplayItem::PushTransform { id, matrix } if *id == update.id => {
                        max_delta.0 = max_delta.0.max((update.matrix.e - matrix.e).abs());
                        max_delta.1 = max_delta.1.max((update.matrix.f - matrix.f).abs());
                        *matrix = update.matrix;
                        patched += 1;
                    }
                    DisplayItem::PushOpacity { id, opacity } if *id == update.id => {
                        *opacity = update.opacity;
                        patched += 1;
                    }
                    _ => {}
                }
            }
        }
        if patched > 0 {
            self.bump_generation();
            // The old damage no longer bounds the moved content.
            // A built list's damage already covers the viewport,
            // so this is a no-op there; when damage was narrowed,
            // expand to every item's bounds inflated by the
            // transform delta (old and new positions). Item 0 is
            // no longer assumed to be an opaque canvas fill — a
            // transparent-canvas document emits none.
            let mut damage = self.1;
            for item in &self.0 {
                if let Some(b) = item.bounds() {
                    let inflated = [
                        b[0] - max_delta.0,
                        b[1] - max_delta.1,
                        b[2] + 2.0 * max_delta.0,
                        b[3] + 2.0 * max_delta.1,
                    ];
                    damage = Some(match damage {
                        Some(old) => old.union_rect(inflated),
                        None => DamageRect {
                            x: inflated[0],
                            y: inflated[1],
                            width: inflated[2],
                            height: inflated[3],
                        },
                    });
                }
            }
            if damage.is_some() {
                self.1 = damage;
            }
        }
        patched
    }
}

/// Reconcile a display-list stack against its target chain
/// (M6 Phase 2, Rec 5/6): pop down to the common prefix with the
/// stack, then push the rest. The stack and the target hold the
/// same kind of entry (a page-space clip, or an opacity-group
/// key), and `push`/`pop` build the list items for one entry.
fn reconcile_stack<T: PartialEq + Clone, F, G>(
    list: &mut DisplayList,
    stack: &mut Vec<T>,
    target: &[T],
    push: F,
    pop: G,
) where
    F: Fn(&T) -> DisplayItem,
    G: Fn() -> DisplayItem,
{
    let mut common = 0;
    while common < stack.len() && common < target.len() && stack[common] == target[common] {
        common += 1;
    }
    while stack.len() > common {
        stack.pop();
        list.0.push(pop());
    }
    for entry in &target[common..] {
        list.0.push(push(entry));
        stack.push(entry.clone());
    }
}

/// The axis-aligned bounding box of a rect's corners mapped
/// through a transform (M6 Phase 2, Rec 7): exact for
/// translate/scale, an over-approximation for rotate/skew (the
/// AABB of the rotated AABB is bigger than the rotated shape),
/// which is safe for damage and clip rects. Shared with the
/// renderer, which transforms SDF fields the same way.
pub(crate) fn transform_rect(rect: [f32; 4], matrix: &Affine) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let corners = [
        matrix.apply(x, y),
        matrix.apply(x + w, y),
        matrix.apply(x, y + h),
        matrix.apply(x + w, y + h),
    ];
    let min_x = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let max_x = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let max_y = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::NEG_INFINITY, f32::max);
    [min_x, min_y, max_x - min_x, max_y - min_y]
}

/// Intersect two `[x, y, w, h]` rects, clamping an empty
/// intersection to a zero-size rect (layout's
/// `intersect_clip`): an empty clip must stay an entry (the
/// renderer skips its runs), never vanish and unclip.
pub(crate) fn intersect_rects(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x = a[0].max(b[0]);
    let y = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    [x, y, (x2 - x).max(0.0), (y2 - y).max(0.0)]
}

/// Map a resolved `clip-path` shape through a page transform
/// (record 113): polygon points map exactly; an ellipse centre
/// maps exactly and its radii scale by the transform's per-axis
/// stretch (the same approximation `scale_radii` makes for
/// corner radii — exact for translate/scale). A `Path` never
/// reaches here (paint flattens it first) and drops to `None`.
pub(crate) fn transform_clip_shape(
    shape: &ResolvedClipShape,
    matrix: &Affine,
) -> Option<ResolvedClipShape> {
    match shape {
        ResolvedClipShape::Polygon { points, even_odd } => Some(ResolvedClipShape::Polygon {
            points: points
                .iter()
                .map(|&[x, y]| {
                    let (x, y) = matrix.apply(x, y);
                    [x, y]
                })
                .collect(),
            even_odd: *even_odd,
        }),
        ResolvedClipShape::Ellipse { cx, cy, rx, ry } => {
            let (cx, cy) = matrix.apply(*cx, *cy);
            let sx = (matrix.a * matrix.a + matrix.b * matrix.b).sqrt();
            let sy = (matrix.c * matrix.c + matrix.d * matrix.d).sqrt();
            Some(ResolvedClipShape::Ellipse {
                cx,
                cy,
                rx: rx * sx,
                ry: ry * sy,
            })
        }
        ResolvedClipShape::Path { .. } => None,
    }
}

/// Push one `PushClip` per SVG clip level (record 182),
/// returning how many were pushed (the caller pops that
/// many). Polygon points map user units -> viewBox -> box ->
/// page transform, the same space the renderer's clip test
/// runs in. A level that cannot ride a polygon (complex clip
/// on a raster refusal) clips by its bounds rect; an empty
/// level clips to nothing.
fn push_svg_clips(
    list: &mut DisplayList,
    clips: &[SvgClip],
    view: Affine,
    bx: &LayoutBox,
    page_t: Affine,
) -> usize {
    let mut pushed = 0;
    for level in clips {
        let map = |x: f32, y: f32| {
            let (vx, vy) = view.apply(x, y);
            page_t.apply(bx.x + vx, bx.y + vy)
        };
        match level.pushclip_polygon() {
            Some(None) => {
                list.0.push(DisplayItem::PushClip {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                    radii: None,
                    shape: None,
                });
                pushed += 1;
            }
            Some(Some((points, even_odd))) => {
                let points: Vec<[f32; 2]> = points
                    .iter()
                    .map(|&[x, y]| {
                        let (px, py) = map(x, y);
                        [px, py]
                    })
                    .collect();
                let shape = ResolvedClipShape::Polygon { points, even_odd };
                let rect = shape.bounds().unwrap_or([0.0, 0.0, 0.0, 0.0]);
                list.0.push(DisplayItem::PushClip {
                    x: rect[0],
                    y: rect[1],
                    width: rect[2],
                    height: rect[3],
                    radii: None,
                    shape: Some(shape),
                });
                pushed += 1;
            }
            None => {
                if let Some(b) = level.bounds() {
                    let (x0, y0) = map(b[0], b[1]);
                    let (x1, y1) = map(b[0] + b[2], b[1] + b[3]);
                    list.0.push(DisplayItem::PushClip {
                        x: x0.min(x1),
                        y: y0.min(y1),
                        width: (x1 - x0).abs(),
                        height: (y1 - y0).abs(),
                        radii: None,
                        shape: None,
                    });
                    pushed += 1;
                }
            }
        }
    }
    pushed
}

/// Scale corner radii by a transform's per-axis stretch (M6
/// Phase 2, Rec 5): the x-radius scales with the x-axis stretch
/// `|(a, b)|`, the y-radius with `|(c, d)|`. Exact for
/// translate/scale; an approximation for rotate/skew. Shared with
/// the renderer, which scales SDF radii the same way.
pub(crate) fn scale_radii(radii: ResolvedCorners, matrix: &Affine) -> ResolvedCorners {
    let sx = (matrix.a * matrix.a + matrix.b * matrix.b).sqrt();
    let sy = (matrix.c * matrix.c + matrix.d * matrix.d).sqrt();
    let scale = |(rx, ry): (f32, f32)| (rx * sx, ry * sy);
    ResolvedCorners {
        top_left: scale(radii.top_left),
        top_right: scale(radii.top_right),
        bottom_right: scale(radii.bottom_right),
        bottom_left: scale(radii.bottom_left),
    }
}

fn check_coord(v: f32) -> Result<(), ValidationError> {
    if !v.is_finite() || v.abs() > MAX_COORDINATE {
        return Err(ValidationError::BadCoordinate(v));
    }
    Ok(())
}

fn check_size(v: f32) -> Result<(), ValidationError> {
    if !v.is_finite() || v < 0.0 || v > MAX_COORDINATE {
        return Err(ValidationError::BadSize(v));
    }
    Ok(())
}

fn check_radii(radii: ResolvedCorners) -> Result<(), ValidationError> {
    for (rx, ry) in [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ] {
        check_size(rx)?;
        check_size(ry)?;
    }
    Ok(())
}

/// Validate a `clip-path` shape on a `PushClip` (record 113):
/// polygon points finite and in range, ellipse radii finite and
/// non-negative. A `Path` never rides a `PushClip` (paint flattens
/// it first) — one that does is a validation error, not a silent
/// unclip.
fn check_clip_shape(shape: &ResolvedClipShape) -> Result<(), ValidationError> {
    match shape {
        ResolvedClipShape::Polygon { points, .. } => {
            for &[x, y] in points {
                check_coord(x)?;
                check_coord(y)?;
            }
            Ok(())
        }
        ResolvedClipShape::Ellipse { cx, cy, rx, ry } => {
            check_coord(*cx)?;
            check_coord(*cy)?;
            check_size(*rx)?;
            check_size(*ry)?;
            Ok(())
        }
        ResolvedClipShape::Path { .. } => Err(ValidationError::UnflattenedClipPath),
    }
}

/// One resolved shadow layer as a display item, for `box`'s border
/// box. The renderer expands the rect by `spread` and translates it
/// by the offsets; the item itself keeps the box's own rect and
/// radii.
/// Emit the `column-rule` items for one multicol container
/// (Record 112). One rule per gap, centred in the gap, spanning
/// the column height. The rule paints as flat fills — the
/// vocabulary has no dash patterning (the Border shader paints
/// every style solid), so dashed/dotted/double are built from
/// segments here instead of borrowing the Border item:
///
/// * `solid` — one fill, the rule width wide.
/// * `dashed` — dashes `3w` long with `w` gaps (no CSS-mandated
///   pattern exists; browsers pick their own — this one matches
///   the 3:1 rhythm of the common engines at small widths).
/// * `dotted` — round dots of diameter `w` on a `2w` pitch
///   (a `RoundedRect` with radii `w/2` is a circle).
/// * `double` — two bars of `w/3` each, `w/3` apart (CSS
///   splits the width in thirds).
///
/// `groove` / `ridge` split into two half-width shaded bars;
/// `inset` / `outset` are one shaded bar (the left/top tone
/// convention of `border_3d_tones`). `none` / `hidden` paint
/// nothing. A zero
/// width paints nothing. The color is the rule color, or the
/// element's `color` (currentColor) when unset.
/// Darken (`f < 1`, multiply) or lighten (`f > 1`, mix toward
/// white by `f - 1`) a border color for the 3D styles. Alpha
/// is preserved.
fn shade_border_color(color: [f32; 4], f: f32) -> [f32; 4] {
    let mut out = color;
    for c in out.iter_mut().take(3) {
        *c = if f <= 1.0 {
            *c * f
        } else {
            *c + (1.0 - *c) * (f - 1.0)
        };
    }
    out
}

/// The two tones of a 3D border style on one side:
/// `(outer, inner)` shade factors. `inset`/`groove` read as
/// carved in (top/left dark, bottom/right light); `outset`/
/// `ridge` as raised (the reverse). Groove/ridge split the
/// width: the outer half takes one tone, the inner half the
/// opposite. Factors are the common-engine approximation
/// (dark = 55% of the color, light = 45% toward white).
fn border_3d_tones(style: BorderStyle, side: usize) -> (f32, f32) {
    const DARK: f32 = 0.55;
    const LIGHT: f32 = 1.45;
    // Top/left are the "shadow" sides for inset/groove.
    let shadow_side = side == 0 || side == 3;
    match style {
        BorderStyle::Inset => {
            if shadow_side {
                (DARK, DARK)
            } else {
                (LIGHT, LIGHT)
            }
        }
        BorderStyle::Outset => {
            if shadow_side {
                (LIGHT, LIGHT)
            } else {
                (DARK, DARK)
            }
        }
        BorderStyle::Groove => {
            if shadow_side {
                (DARK, LIGHT)
            } else {
                (LIGHT, DARK)
            }
        }
        BorderStyle::Ridge => {
            if shadow_side {
                (LIGHT, DARK)
            } else {
                (DARK, LIGHT)
            }
        }
        _ => (1.0, 1.0),
    }
}

/// Emit one box's border. A uniform solid border (every
/// visible side solid, one color) is the single `Border`
/// ring item (rounded corners in the shader). Anything else
/// -- per-side colors, dashed/dotted/double patterns, the
/// 3D styles -- decomposes into flat segment fills:
///
/// * Corners belong to the horizontal sides; vertical sides
///   span between the horizontal borders (no overlap, so
///   translucent colors never double-paint). When all four
///   sides are solid with differing colors the sides are
///   mitered trapezoids instead.
/// * `dashed`: dashes `3w` with `2w` gaps along the side.
/// * `dotted`: round dots of diameter `w` on a `2w` pitch.
/// * `double`: two bars of `w/3`, `w/3` apart.
/// * `groove`/`ridge`: outer/inner half-width strips in the
///   two tones; `inset`/`outset`: one shaded strip.
/// * `none`/`hidden` sides paint nothing (used width 0).
///
/// A non-zero `border-radius` clips the segments to the
/// rounded border box. Pattern phase starts at the side's
/// start corner (browsers differ; no spec pattern exists).
fn emit_border(list: &mut DisplayList, bx: &LayoutBox, root_font_size: f32, viewport: (f32, f32)) {
    let b = &bx.style.border;
    let mut widths = [0.0f32; 4];
    let mut colors = [[0.0f32; 4]; 4];
    for i in 0..4 {
        if b.side_visible(i) {
            widths[i] = b.widths[i]
                .resolve_px(bx.style.font_size, root_font_size, viewport, 0.0)
                .max(0.0);
        }
        colors[i] = match b.colors[i] {
            Some((r, g, bl, a)) => [r as f32 / 255.0, g as f32 / 255.0, bl as f32 / 255.0, a],
            None => rgba(bx.style.color),
        };
    }
    if widths.iter().all(|w| *w <= 0.0) || bx.width <= 0.0 || bx.height <= 0.0 {
        return;
    }
    let visible: Vec<usize> = (0..4).filter(|&i| widths[i] > 0.0).collect();
    let uniform_solid = visible
        .iter()
        .all(|&i| b.styles[i] == BorderStyle::Solid && colors[i] == colors[visible[0]]);
    if uniform_solid {
        list.0.push(DisplayItem::Border {
            x: bx.x,
            y: bx.y,
            width: bx.width,
            height: bx.height,
            widths,
            radii: bx.radii,
            color: colors[visible[0]],
        });
        return;
    }
    let clipped = !bx.radii.is_zero();
    if clipped {
        list.0.push(DisplayItem::PushClip {
            x: bx.x,
            y: bx.y,
            width: bx.width,
            height: bx.height,
            radii: Some(bx.radii),
            shape: None,
        });
    }
    let (x, y, w, h) = (bx.x, bx.y, bx.width, bx.height);
    let [wt, wr, wb, wl] = widths;
    // All-solid differing colors: mitered trapezoids.
    if visible.len() == 4 && visible.iter().all(|&i| b.styles[i] == BorderStyle::Solid) {
        // Outer corners, inner corners (clockwise from top-left).
        let o = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        let n = [
            (x + wl, y + wt),
            (x + w - wr, y + wt),
            (x + w - wr, y + h - wb),
            (x + wl, y + h - wb),
        ];
        for side in 0..4 {
            let (a, b2) = (o[side], o[(side + 1) % 4]);
            let (c, d) = (n[(side + 1) % 4], n[side]);
            let verts = [a, b2, c, a, c, d]
                .iter()
                .map(|&(px, py)| crate::path::VectorVertex {
                    position: [px, py],
                    color: colors[side],
                })
                .collect();
            list.0.push(DisplayItem::VectorPath {
                vertices: verts,
                bounds: [x, y, w, h],
            });
        }
        if clipped {
            list.0.push(DisplayItem::PopClip);
        }
        return;
    }
    // Side strips: horizontal sides own the corners.
    // Each side: (strip rect [x,y,w,h], horizontal?)
    let strips: [([f32; 4], bool); 4] = [
        ([x, y, w, wt], true),
        ([x + w - wr, y + wt, wr, (h - wt - wb).max(0.0)], false),
        ([x, y + h - wb, w, wb], true),
        ([x, y + wt, wl, (h - wt - wb).max(0.0)], false),
    ];
    for side in 0..4 {
        let bw = widths[side];
        if bw <= 0.0 {
            continue;
        }
        let ([sx, sy, sw, sh], horiz) = strips[side];
        if sw <= 0.0 || sh <= 0.0 {
            continue;
        }
        let color = colors[side];
        let fill = |list: &mut DisplayList, r: [f32; 4], c: [f32; 4]| {
            if r[2] > 0.0 && r[3] > 0.0 {
                list.0.push(DisplayItem::FillRect {
                    x: r[0],
                    y: r[1],
                    width: r[2],
                    height: r[3],
                    color: c,
                });
            }
        };
        // A sub-strip across the border width: `from`/`to` are
        // fractions of the width from the outer edge.
        let substrip = |from: f32, to: f32| -> [f32; 4] {
            match side {
                0 => [sx, sy + from * bw, sw, (to - from) * bw],
                2 => [sx, sy + (1.0 - to) * bw, sw, (to - from) * bw],
                3 => [sx + from * bw, sy, (to - from) * bw, sh],
                _ => [sx + (1.0 - to) * bw, sy, (to - from) * bw, sh],
            }
        };
        match b.styles[side] {
            BorderStyle::Solid => fill(list, [sx, sy, sw, sh], color),
            BorderStyle::Double => {
                fill(list, substrip(0.0, 1.0 / 3.0), color);
                fill(list, substrip(2.0 / 3.0, 1.0), color);
            }
            BorderStyle::Inset | BorderStyle::Outset | BorderStyle::Groove | BorderStyle::Ridge => {
                let (outer, inner) = border_3d_tones(b.styles[side], side);
                if outer == inner {
                    fill(list, [sx, sy, sw, sh], shade_border_color(color, outer));
                } else {
                    fill(list, substrip(0.0, 0.5), shade_border_color(color, outer));
                    fill(list, substrip(0.5, 1.0), shade_border_color(color, inner));
                }
            }
            BorderStyle::Dashed => {
                let dash = 3.0 * bw;
                let pitch = dash + 2.0 * bw;
                let len = if horiz { sw } else { sh };
                let mut at = 0.0;
                while at < len {
                    let seg = dash.min(len - at);
                    let r = if horiz {
                        [sx + at, sy, seg, sh]
                    } else {
                        [sx, sy + at, sw, seg]
                    };
                    fill(list, r, color);
                    at += pitch;
                }
            }
            BorderStyle::Dotted => {
                let r = bw / 2.0;
                let radii = ResolvedCorners {
                    top_left: (r, r),
                    top_right: (r, r),
                    bottom_right: (r, r),
                    bottom_left: (r, r),
                };
                let len = if horiz { sw } else { sh };
                let mut at = 0.0;
                while at + bw <= len + 0.01 {
                    let (dx, dy) = if horiz { (sx + at, sy) } else { (sx, sy + at) };
                    list.0.push(DisplayItem::RoundedRect {
                        x: dx,
                        y: dy,
                        width: bw,
                        height: bw,
                        radii,
                        color,
                    });
                    at += 2.0 * bw;
                }
            }
            BorderStyle::None | BorderStyle::Hidden => {}
        }
    }
    if clipped {
        list.0.push(DisplayItem::PopClip);
    }
}

fn emit_column_rules(
    list: &mut DisplayList,
    bx: &LayoutBox,
    geom: &ColumnRuleGeometry,
    root_font_size: f32,
    viewport: (f32, f32),
) {
    let style = bx.style.column_rule_style;
    if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
        return;
    }
    let w =
        bx.style
            .column_rule_width
            .resolve_px(bx.style.font_size, root_font_size, viewport, 0.0);
    if w <= 0.0 || !w.is_finite() {
        return;
    }
    let color = match bx.style.column_rule_color {
        Some((r, g, b, a)) => [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a],
        None => rgba(bx.style.color),
    };
    let y0 = geom.content_top;
    let y1 = y0 + geom.column_height;
    for i in 0..geom.count.saturating_sub(1) {
        let center = geom.content_x
            + (i as f32 + 1.0) * geom.col_width
            + i as f32 * geom.gap
            + geom.gap / 2.0;
        let x0 = center - w / 2.0;
        match style {
            BorderStyle::Solid => list.0.push(DisplayItem::FillRect {
                x: x0,
                y: y0,
                width: w,
                height: geom.column_height,
                color,
            }),
            BorderStyle::Double => {
                let third = w / 3.0;
                list.0.push(DisplayItem::FillRect {
                    x: x0,
                    y: y0,
                    width: third,
                    height: geom.column_height,
                    color,
                });
                list.0.push(DisplayItem::FillRect {
                    x: x0 + 2.0 * third,
                    y: y0,
                    width: third,
                    height: geom.column_height,
                    color,
                });
            }
            BorderStyle::Dashed => {
                let dash = 3.0 * w;
                let mut y = y0;
                while y < y1 {
                    list.0.push(DisplayItem::FillRect {
                        x: x0,
                        y,
                        width: w,
                        height: (y1 - y).min(dash),
                        color,
                    });
                    y += dash + w;
                }
            }
            BorderStyle::Dotted => {
                let r = w / 2.0;
                let radii = ResolvedCorners {
                    top_left: (r, r),
                    top_right: (r, r),
                    bottom_right: (r, r),
                    bottom_left: (r, r),
                };
                let mut y = y0;
                while y + w <= y1 {
                    list.0.push(DisplayItem::RoundedRect {
                        x: x0,
                        y,
                        width: w,
                        height: w,
                        radii,
                        color,
                    });
                    y += 2.0 * w;
                }
            }
            BorderStyle::Groove | BorderStyle::Ridge | BorderStyle::Inset | BorderStyle::Outset => {
                let (outer, inner) = border_3d_tones(style, 3);
                if outer == inner {
                    list.0.push(DisplayItem::FillRect {
                        x: x0,
                        y: y0,
                        width: w,
                        height: geom.column_height,
                        color: shade_border_color(color, outer),
                    });
                } else {
                    list.0.push(DisplayItem::FillRect {
                        x: x0,
                        y: y0,
                        width: w / 2.0,
                        height: geom.column_height,
                        color: shade_border_color(color, outer),
                    });
                    list.0.push(DisplayItem::FillRect {
                        x: x0 + w / 2.0,
                        y: y0,
                        width: w / 2.0,
                        height: geom.column_height,
                        color: shade_border_color(color, inner),
                    });
                }
            }
            _ => {}
        }
    }
}

fn shadow_item(bx: &pluto_layout::LayoutBox, shadow: ResolvedShadow) -> DisplayItem {
    DisplayItem::BoxShadow {
        x: bx.x,
        y: bx.y,
        width: bx.width,
        height: bx.height,
        radii: bx.radii,
        offset_x: shadow.offset_x,
        offset_y: shadow.offset_y,
        blur: shadow.blur,
        spread: shadow.spread,
        color: shadow.color,
        inset: shadow.inset,
    }
}

fn rgba(c: [u8; 3]) -> [f32; 4] {
    [
        c[0] as f32 / 255.0,
        c[1] as f32 / 255.0,
        c[2] as f32 / 255.0,
        1.0,
    ]
}

/// Resolve one [`Dim`] against a base length (a box side, or the
/// `box - image` free space for percentage positions) and the
/// viewport.
fn resolve_dim(dim: Dim, base: f32, viewport: (f32, f32)) -> f32 {
    match dim {
        Dim::Px(v) => v,
        Dim::Pct(f) => f * base,
        Dim::Vh(v) => v / 100.0 * viewport.1,
        Dim::Vw(v) => v / 100.0 * viewport.0,
        // Record 99: an intrinsic length in a length context is
        // invalid CSS — resolve to 0.
        Dim::MinContent | Dim::MaxContent | Dim::FitContent => 0.0,
    }
}

/// `object-fit` destination rect for one replaced-element box
/// (Record 99), relative to the box origin: `[x, y, w, h]` of the
/// drawn content. `fill` stretches to the box; `contain`
/// letterboxes (whole image, placed per `object-position`);
/// `cover` scales to fill and overflows (the caller clips to the
/// box); `none` draws at intrinsic size; `scale-down` is the
/// smaller of `none` and `contain`. `None` when there is no
/// intrinsic size or the box is empty — the caller then falls
/// back to the box rect (the old behaviour).
fn object_fit_dest(bx: &LayoutBox, viewport: (f32, f32)) -> Option<[f32; 4]> {
    let (iw, ih) = bx.image_size?;
    let (iw, ih) = (iw as f32, ih as f32);
    let (bw, bh) = (bx.width, bx.height);
    if iw <= 0.0 || ih <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return None;
    }
    // Percentage positions resolve against the free space
    // (box - image), per CSS; keywords pick an edge or the centre.
    let pos = |p: BackgroundPosition, free: f32| -> f32 {
        match p {
            BackgroundPosition::Start => 0.0,
            BackgroundPosition::Center => free / 2.0,
            BackgroundPosition::End => free,
            BackgroundPosition::Length(d) => resolve_dim(d, free, viewport),
        }
    };
    let (dw, dh) = match bx.style.object_fit {
        ObjectFit::Fill => (bw, bh),
        ObjectFit::Contain => {
            let s = (bw / iw).min(bh / ih);
            (iw * s, ih * s)
        }
        ObjectFit::Cover => {
            let s = (bw / iw).max(bh / ih);
            (iw * s, ih * s)
        }
        ObjectFit::None => (iw, ih),
        ObjectFit::ScaleDown => {
            let s = (bw / iw).min(bh / ih).min(1.0);
            (iw * s, ih * s)
        }
    };
    let ox = pos(bx.style.object_position.0, bw - dw);
    let oy = pos(bx.style.object_position.1, bh - dh);
    Some([ox, oy, dw, dh])
}

/// Background-image tile rects for one box, in page coordinates
/// (Stage 11 Rec 3): `background-size` (cover / contain / explicit
/// lengths / intrinsic) decides the drawn size, `background-position`
/// the offset of the first tile, `background-repeat` whether and
/// how it tiles. Multiple backgrounds are staged (only the first
/// image is modelled — layout keeps one `background_image` per
/// box). The tile count is capped at 1024 so a 1px tile on a huge
/// box cannot blow the display list up; the clip in `build` hides
/// the seam either way.
fn background_tiles(bx: &LayoutBox, viewport: (f32, f32)) -> Vec<[f32; 4]> {
    image_tiles(
        bx,
        viewport,
        bx.background_image_size,
        bx.style.background_size,
        bx.style.background_repeat,
        bx.style.background_position,
    )
}

/// Tile rects for one image layer (background or mask,
/// 2026-12-20): shared placement math.
fn image_tiles(
    bx: &LayoutBox,
    viewport: (f32, f32),
    intrinsic: Option<(u32, u32)>,
    size: BackgroundSize,
    repeat: BackgroundRepeat,
    position: (BackgroundPosition, BackgroundPosition),
) -> Vec<[f32; 4]> {
    const MAX_TILES: usize = 1024;
    let Some((iw, ih)) = intrinsic else {
        return Vec::new();
    };
    let (iw, ih) = (iw as f32, ih as f32);
    if iw <= 0.0 || ih <= 0.0 || bx.width <= 0.0 || bx.height <= 0.0 {
        return Vec::new();
    }
    let (bw, bh) = (bx.width, bx.height);
    let (dw, dh) = match size {
        BackgroundSize::Cover => {
            let s = (bw / iw).max(bh / ih);
            (iw * s, ih * s)
        }
        BackgroundSize::Contain => {
            let s = (bw / iw).min(bh / ih);
            (iw * s, ih * s)
        }
        BackgroundSize::Lengths(w, h) => {
            let w = w.map(|d| resolve_dim(d, bw, viewport));
            let h = h.map(|d| resolve_dim(d, bh, viewport));
            match (w, h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ih * (w / iw)),
                (None, Some(h)) => (iw * (h / ih), h),
                (None, None) => (iw, ih),
            }
        }
        BackgroundSize::Auto => (iw, ih),
    };
    if dw <= 0.0 || dh <= 0.0 {
        return Vec::new();
    }
    // Percentage positions resolve against the free space
    // (box - image), per CSS; keywords pick an edge or the centre.
    let pos = |p: BackgroundPosition, free: f32| -> f32 {
        match p {
            BackgroundPosition::Start => 0.0,
            BackgroundPosition::Center => free / 2.0,
            BackgroundPosition::End => free,
            BackgroundPosition::Length(d) => resolve_dim(d, free, viewport),
        }
    };
    let ox = pos(position.0, bw - dw);
    let oy = pos(position.1, bh - dh);
    let tile = |x: f32, y: f32| [bx.x + x, bx.y + y, dw, dh];
    match repeat {
        BackgroundRepeat::NoRepeat => vec![tile(ox, oy)],
        BackgroundRepeat::RepeatX => {
            let mut out = Vec::new();
            let mut k = (-ox / dw).floor() as i32;
            while out.len() < MAX_TILES {
                let x = ox + k as f32 * dw;
                if x >= bw {
                    break;
                }
                if x + dw > 0.0 {
                    out.push(tile(x, oy));
                }
                k += 1;
            }
            out
        }
        BackgroundRepeat::RepeatY => {
            let mut out = Vec::new();
            let mut k = (-oy / dh).floor() as i32;
            while out.len() < MAX_TILES {
                let y = oy + k as f32 * dh;
                if y >= bh {
                    break;
                }
                if y + dh > 0.0 {
                    out.push(tile(ox, y));
                }
                k += 1;
            }
            out
        }
        BackgroundRepeat::RepeatXY(repeat_x, repeat_y) => {
            // Two-value form (M6): each axis tiles independently
            // — `repeat no-repeat` tiles x only, `no-repeat
            // repeat` y only, `no-repeat no-repeat` one tile.
            let mut out = Vec::new();
            let mut ky = if repeat_y {
                (-oy / dh).floor() as i32
            } else {
                0
            };
            loop {
                let y = if repeat_y { oy + ky as f32 * dh } else { oy };
                if repeat_y && y >= bh {
                    break;
                }
                let mut kx = if repeat_x {
                    (-ox / dw).floor() as i32
                } else {
                    0
                };
                loop {
                    let x = if repeat_x { ox + kx as f32 * dw } else { ox };
                    if repeat_x && x >= bw {
                        break;
                    }
                    if x + dw > 0.0 && y + dh > 0.0 {
                        out.push(tile(x, y));
                    }
                    if out.len() >= MAX_TILES {
                        return out;
                    }
                    if !repeat_x {
                        break;
                    }
                    kx += 1;
                }
                if !repeat_y {
                    break;
                }
                ky += 1;
            }
            out
        }
        BackgroundRepeat::Repeat => {
            let mut out = Vec::new();
            let mut ky = (-oy / dh).floor() as i32;
            while out.len() < MAX_TILES {
                let y = oy + ky as f32 * dh;
                if y >= bh {
                    break;
                }
                let mut kx = (-ox / dw).floor() as i32;
                while out.len() < MAX_TILES {
                    let x = ox + kx as f32 * dw;
                    if x >= bw {
                        break;
                    }
                    if x + dw > 0.0 && y + dh > 0.0 {
                        out.push(tile(x, y));
                    }
                    kx += 1;
                }
                ky += 1;
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluto_css::Stylesheet;
    use pluto_html::parse as parse_html;
    use pluto_layout::{ElementState, LayoutTree, TextSelection, Theme};

    const EXAMPLE_COM: &str = r#"<!doctype html>
<html>
<head>
    <title>Example Domain</title>
    <meta charset="utf-8" />
    <style type="text/css">
    body {
        background-color: #f0f0f2;
        margin: 0;
        padding: 0;
    }
    div {
        width: 600px;
        margin: 5em auto;
        padding: 2em;
        background-color: #fdfdff;
    }
    a:link, a:visited {
        color: #38488f;
    }
    </style>
</head>
<body>
<div>
    <h1>Example Domain</h1>
    <p>This domain is for use in illustrative examples in documents. You may use this
    domain in literature without prior coordination or asking for permission.</p>
    <p><a href="https://www.iana.org/domains/example">More information...</a></p>
</div>
</body>
</html>"#;

    fn example_list() -> DisplayList {
        let dom = parse_html(EXAMPLE_COM);
        let style = dom
            .children(dom.root().unwrap())
            .iter()
            .find_map(|&c| {
                if dom.tag(c) == Some("html") {
                    dom.children(c)
                        .iter()
                        .find(|&&n| dom.tag(n) == Some("head"))
                        .and_then(|&head| {
                            dom.children(head)
                                .iter()
                                .find(|&&n| dom.tag(n) == Some("style"))
                                .copied()
                        })
                } else {
                    None
                }
            })
            .unwrap();
        let css: String = dom
            .children(style)
            .iter()
            .filter_map(|&c| dom.text(c))
            .collect();
        let sheet = Stylesheet::parse(&css);
        let tree =
            LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light).expect("layout builds");
        DisplayList::build(&tree)
    }

    #[test]
    fn example_com_display_list() {
        let list = example_list();
        assert!(!list.is_empty());
        // First item: the canvas background (body #f0f0f2) over the viewport.
        match &list.0[0] {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                assert_eq!((*x, *y), (0.0, 0.0));
                assert_eq!((*width, *height), (1024.0, 768.0));
                assert!((color[0] - 240.0 / 255.0).abs() < 0.001);
            }
            other => panic!("first item should be the canvas fill, got {other:?}"),
        }
        // The div's own background (#fdfdff) is painted as its own rect.
        // Content-box sizing (M2): width 600 + 2×32 padding = 664.
        assert!(list.0.iter().any(|item| matches!(
            item,
            DisplayItem::FillRect { width, color, .. }
            if *width == 664.0 && (color[0] - 253.0 / 255.0).abs() < 0.001
        )));
        // Text is present as glyph runs, including the link — in the
        // author `a:link` color #38488f now (blue 143/255), not the
        // UA default blue (238/255) the old expectation assumed.
        let glyph_items: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .collect();
        assert!(!glyph_items.is_empty());
        assert!(glyph_items.iter().any(|i| match i {
            DisplayItem::Glyphs { color, glyphs } => {
                !glyphs.is_empty() && (color[2] - 143.0 / 255.0).abs() < 0.01
            }
            _ => false,
        }));
    }

    #[test]
    fn display_list_scale_doubles_coords_and_glyph_sizes() {
        // Record 141 (M10 Rec 7): `scale` is the zoom step — every
        // coordinate doubles at 2x, and glyphs carry twice the font
        // size (so the atlas rasterizes them at the zoomed size and
        // the text stays sharp). The damage rect scales with the
        // items, and 1.0 is a no-op.
        let mut list = DisplayList::new();
        list.push(DisplayItem::FillRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
            color: [1.0, 0.0, 0.0, 1.0],
        });
        let key = GlyphKey {
            font_id: 7,
            glyph_id: 42,
            font_size_bits: 16.0f32.to_bits(),
            x_bin: 1,
            y_bin: 2,
            font_weight: 400,
            flags: 0,
        };
        list.push(DisplayItem::Glyphs {
            color: [0.0, 0.0, 0.0, 1.0],
            glyphs: vec![PaintGlyph {
                key,
                x: 10.25,
                y: 20.5,
            }],
        });
        list.push(DisplayItem::RoundedRect {
            x: 5.0,
            y: 5.0,
            width: 50.0,
            height: 40.0,
            radii: ResolvedCorners {
                top_left: (4.0, 4.0),
                top_right: (0.0, 0.0),
                bottom_right: (0.0, 0.0),
                bottom_left: (0.0, 0.0),
            },
            color: [0.0, 1.0, 0.0, 1.0],
        });
        list.push(DisplayItem::PushTransform {
            id: 9,
            matrix: Affine {
                a: std::f32::consts::FRAC_1_SQRT_2,
                b: std::f32::consts::FRAC_1_SQRT_2,
                c: -std::f32::consts::FRAC_1_SQRT_2,
                d: std::f32::consts::FRAC_1_SQRT_2,
                e: 3.0,
                f: 4.0,
            },
        });
        list.scale(1.0);
        assert_eq!(list.0.len(), 4);
        list.scale(2.0);
        match &list.0[0] {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                ..
            } => assert_eq!((*x, *y, *width, *height), (20.0, 40.0, 200.0, 100.0)),
            other => panic!("first item should be the scaled fill, got {other:?}"),
        }
        match &list.0[1] {
            DisplayItem::Glyphs { glyphs, .. } => {
                let g = &glyphs[0];
                assert_eq!((g.x, g.y), (20.5, 41.0));
                assert_eq!(f32::from_bits(g.key.font_size_bits), 32.0);
                // 20.5 -> frac .5 -> bin 2; 41.0 -> frac 0 -> bin 0.
                assert_eq!((g.key.x_bin, g.key.y_bin), (2, 0));
            }
            other => panic!("second item should be the scaled glyphs, got {other:?}"),
        }
        match &list.0[2] {
            DisplayItem::RoundedRect { radii, .. } => {
                assert_eq!(radii.top_left, (8.0, 8.0));
            }
            other => panic!("third item should be the scaled round rect, got {other:?}"),
        }
        match &list.0[3] {
            DisplayItem::PushTransform { matrix, .. } => {
                // Only the translation scales: the matrix maps
                // layout space to page space, and both scale —
                // the linear part is a rotation factor, not a
                // coordinate, so it stays put (scaling it would
                // double-scale the transform).
                let r = std::f32::consts::FRAC_1_SQRT_2;
                assert_eq!((matrix.a, matrix.b, matrix.c, matrix.d), (r, r, -r, r));
                assert_eq!((matrix.e, matrix.f), (6.0, 8.0));
            }
            other => panic!("fourth item should be the scaled transform, got {other:?}"),
        }
        // Damage is the union of the pushed items (the fill at
        // 10,20 100x50 plus the round rect at 5,5 50x40: x 5..110,
        // y 5..70) — scaled with the items.
        let damage = list.1.expect("damage set by push");
        assert_eq!(
            (damage.x, damage.y, damage.width, damage.height),
            (10.0, 10.0, 210.0, 130.0)
        );
    }

    #[test]
    fn zoomed_tree_builds_device_px_list() {
        // Record 141 (M10 Rec 7): the tree records the zoom and
        // the built list comes out in device px — a 400x300 CSS
        // viewport at 2x zoom paints an 800x600 canvas, and its
        // glyphs carry twice the font size of the unzoomed list.
        let dom = parse_html(EXAMPLE_COM);
        let sheet = Stylesheet::parse(
            "body { background-color: #f0f0f2; margin: 0; padding: 0; } \
             div { width: 600px; margin: 5em auto; padding: 2em; background-color: #fdfdff; }",
        );
        let plain =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let plain_list = DisplayList::build(&plain);
        let plain_size = glyph_font_size(&plain_list).expect("plain list has glyphs");
        let zoomed = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            400.0,
            300.0,
            &ElementState::default(),
            &pluto_layout::ImageMap::default(),
            Theme::Light,
            2.0,
        )
        .expect("layout builds");
        assert_eq!(zoomed.zoom, 2.0);
        let zoomed_list = DisplayList::build(&zoomed);
        match &zoomed_list.0[0] {
            DisplayItem::FillRect { width, height, .. } => {
                assert_eq!((*width, *height), (800.0, 600.0));
            }
            other => panic!("first item should be the zoomed canvas fill, got {other:?}"),
        }
        let zoomed_size = glyph_font_size(&zoomed_list).expect("zoomed list has glyphs");
        assert!((zoomed_size - plain_size * 2.0).abs() < 0.01);
    }

    /// The first glyph font size in the list, if any.
    fn glyph_font_size(list: &DisplayList) -> Option<f32> {
        list.0.iter().find_map(|item| match item {
            DisplayItem::Glyphs { glyphs, .. } => {
                glyphs.first().map(|g| f32::from_bits(g.key.font_size_bits))
            }
            _ => None,
        })
    }

    #[test]
    fn empty_document_is_transparent_canvas() {
        // An empty page emits no canvas fill: the canvas is
        // transparent (iframe compositing), and top-level the
        // renderer's white clear shows through.
        let dom = parse_html("<html><head></head><body></body></html>");
        let sheet = Stylesheet::parse("");
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        assert_eq!(tree.canvas_background[3], 0.0);
        assert_eq!(list.0.len(), 1);
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect { width: 800.0, height: 600.0, color, .. }
            if color[3] == 0.0
        ));
    }

    #[test]
    fn record115_backdrop_filter_emits_before_background() {
        // Record 115: a `backdrop-filter` box emits one
        // `BackdropFilter` item for its border box, BEFORE its
        // own background — the renderer's capture at that item
        // is exactly the backdrop. The blur length is resolved
        // to px at build time; `none` emits no item.
        let dom = parse_html(r#"<div class="card">hello</div><div class="plain">hi</div>"#);
        let sheet = Stylesheet::parse(
            "body { margin: 0; } .card { width: 100px; height: 50px; background-color: #ffffff; backdrop-filter: blur(5px) brightness(1.2); border-radius: 8px; } \
             .plain { width: 100px; height: 50px; background-color: #ffffff; }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let bd_pos = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::BackdropFilter { .. }))
            .expect("one BackdropFilter item");
        match &list.0[bd_pos] {
            DisplayItem::BackdropFilter {
                x,
                y,
                width,
                height,
                radii,
                filters,
            } => {
                assert_eq!((*x, *y, *width, *height), (0.0, 0.0, 100.0, 50.0));
                assert!(radii.is_some(), "the 8px radius rides the item");
                assert_eq!(
                    *filters,
                    vec![
                        FilterFunction::Blur(CssLength::Px(5.0)),
                        FilterFunction::Brightness(1.2),
                    ],
                    "blur resolved to px, order kept"
                );
            }
            other => panic!("expected BackdropFilter, got {other:?}"),
        }
        // The card's own background (a `RoundedRect` — it has an
        // 8px radius) comes after the backdrop item — the capture
        // never holds the element itself. (The plain div's
        // background paints before the card's items in list
        // order: the card is a stacking context, so its subtree
        // paints in the auto/0 step, after plain blocks — that
        // is the record-115 predicate working, not a bug.)
        let bg_pos = list
            .0
            .iter()
            .position(|i| {
                matches!(
                    i,
                    DisplayItem::RoundedRect {
                        width: 100.0,
                        height: 50.0,
                        ..
                    }
                )
            })
            .expect("card background");
        assert!(bd_pos < bg_pos, "backdrop item precedes the background");
        assert_eq!(
            list.0
                .iter()
                .filter(|i| matches!(i, DisplayItem::BackdropFilter { .. }))
                .count(),
            1,
            "the plain div emits no backdrop item"
        );
    }

    #[test]
    fn devtools_highlight_outlines_the_node_and_clears() {
        // Stage 18 (M9 stage 3): a highlighted node emits one
        // `Highlight` item for its border box, LAST in the list
        // (so it draws on top); clearing the highlight emits
        // none. The item is an outline, never a fill — the
        // renderer turns it into four thin rects.
        let dom = parse_html(EXAMPLE_COM);
        let style = dom
            .children(dom.root().unwrap())
            .iter()
            .find_map(|&c| {
                if dom.tag(c) == Some("html") {
                    dom.children(c)
                        .iter()
                        .find(|&&n| dom.tag(n) == Some("head"))
                        .and_then(|&head| {
                            dom.children(head)
                                .iter()
                                .find(|&&n| dom.tag(n) == Some("style"))
                                .copied()
                        })
                } else {
                    None
                }
            })
            .unwrap();
        let css: String = dom
            .children(style)
            .iter()
            .filter_map(|&c| dom.text(c))
            .collect();
        let sheet = Stylesheet::parse(&css);
        let div = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("div"))
            .expect("div exists");
        let div_box = LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light)
            .expect("layout builds")
            .boxes
            .iter()
            .find(|b| b.dom == Some(div))
            .map(|b| (b.x, b.y, b.width, b.height))
            .expect("div has a box");
        let mut tree =
            LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light).expect("layout builds");
        tree.highlight = Some(div);
        let list = DisplayList::build(&tree);
        let highlights: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::Highlight { .. }))
            .collect();
        assert_eq!(highlights.len(), 1, "one outline for the div");
        assert!(
            matches!(list.0.last(), Some(DisplayItem::Highlight { .. })),
            "the highlight is last, so it draws on top"
        );
        match highlights[0] {
            DisplayItem::Highlight {
                x,
                y,
                width,
                height,
                color,
            } => {
                assert_eq!((*x, *y, *width, *height), div_box);
                assert_eq!(*color, DEVTOOLS_HIGHLIGHT_COLOR);
            }
            other => panic!("expected Highlight, got {other:?}"),
        }
        // Clearing removes it; a node with no box emits nothing
        // either — a text node has no box of its own, so it
        // stands in for a dead id (a real dead id has no boxes
        // by the same token).
        tree.highlight = None;
        let list = DisplayList::build(&tree);
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Highlight { .. })),
            "no highlight once cleared"
        );
        let mut tree =
            LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light).expect("layout builds");
        let text = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.text(id).is_some())
            .expect("a text node exists");
        tree.highlight = Some(text);
        let list = DisplayList::build(&tree);
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Highlight { .. })),
            "a node with no box emits no highlight"
        );
    }

    /// The EXAMPLE_COM tree, for tests that set tree state before
    /// building the list (the `example_list` helper builds the
    /// list straight from the HTML).
    fn example_tree() -> LayoutTree {
        let dom = parse_html(EXAMPLE_COM);
        let style = dom
            .children(dom.root().unwrap())
            .iter()
            .find_map(|&c| {
                if dom.tag(c) == Some("html") {
                    dom.children(c)
                        .iter()
                        .find(|&&n| dom.tag(n) == Some("head"))
                        .and_then(|&head| {
                            dom.children(head)
                                .iter()
                                .find(|&&n| dom.tag(n) == Some("style"))
                                .copied()
                        })
                } else {
                    None
                }
            })
            .unwrap();
        let css: String = dom
            .children(style)
            .iter()
            .filter_map(|&c| dom.text(c))
            .collect();
        let sheet = Stylesheet::parse(&css);
        LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light).expect("layout builds")
    }

    #[test]
    fn text_selection_paints_purple_rects_under_glyphs() {
        // Text selection (highlight round): the selected runs
        // paint as `SelectionRect` items in ext_purple #CF7DFF,
        // BEFORE the first `Glyphs` item — so the purple sits
        // under the text, not over it — and the glyphs keep
        // their own colour.
        let mut tree = example_tree();
        let leaf = tree
            .boxes
            .iter()
            .find(|b| !b.glyphs.is_empty())
            .expect("a text leaf");
        let mut glyphs = leaf.glyphs.clone();
        glyphs.sort_by(|a, b| {
            (a.line_top, a.x)
                .partial_cmp(&(b.line_top, b.x))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        assert!(glyphs.len() >= 4, "enough glyphs to select across");
        let plain = DisplayList::build(&tree);
        let plain_glyph_color = plain
            .0
            .iter()
            .find_map(|i| match i {
                DisplayItem::Glyphs { color, .. } => Some(*color),
                _ => None,
            })
            .expect("glyphs paint without a selection");
        tree.text_selection = Some(TextSelection {
            anchor: (glyphs[0].x, glyphs[0].line_top + 1.0),
            focus: (glyphs[3].x + glyphs[3].advance, glyphs[3].line_top + 1.0),
        });
        let list = DisplayList::build(&tree);
        let sels: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::SelectionRect { .. }))
            .collect();
        assert!(!sels.is_empty(), "a selection paints rects");
        for item in &sels {
            match item {
                DisplayItem::SelectionRect { color, .. } => {
                    assert_eq!(*color, TEXT_SELECTION_COLOR, "ext_purple #CF7DFF");
                }
                other => panic!("expected SelectionRect, got {other:?}"),
            }
        }
        let first_glyph = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .expect("glyphs still paint");
        assert!(
            list.0
                .iter()
                .take(first_glyph)
                .any(|i| matches!(i, DisplayItem::SelectionRect { .. })),
            "the highlight paints before the glyphs, so it sits under them"
        );
        let glyph_color = list
            .0
            .iter()
            .find_map(|i| match i {
                DisplayItem::Glyphs { color, .. } => Some(*color),
                _ => None,
            })
            .expect("glyphs still paint with a selection");
        assert_eq!(
            glyph_color, plain_glyph_color,
            "the highlight never recolours the text"
        );
    }

    #[test]
    fn find_matches_paint_yellow_with_orange_current_under_glyphs() {
        // Find-in-page (M10 Rec 6): every match paints as a
        // `SelectionRect` under the glyphs — dim yellow for the
        // matches, strong orange for the current one. "domain"
        // occurs 3 times on example.com ("Domain" in the
        // heading, twice in the paragraph), so one rect is
        // orange and two are yellow.
        let mut tree = example_tree();
        assert_eq!(tree.find_text("domain", false, false), 3);
        let list = DisplayList::build(&tree);
        let rects: Vec<[f32; 4]> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::SelectionRect { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(rects.len(), 3, "one rect per match, got {}", rects.len());
        assert_eq!(
            rects.iter().filter(|c| **c == FIND_CURRENT_COLOR).count(),
            1,
            "exactly one current match"
        );
        assert_eq!(
            rects.iter().filter(|c| **c == FIND_MATCH_COLOR).count(),
            2,
            "the rest are dim matches"
        );
        let first_glyph = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .expect("glyphs still paint");
        assert!(
            list.0
                .iter()
                .take(first_glyph)
                .any(|i| matches!(i, DisplayItem::SelectionRect { .. })),
            "the matches paint before the glyphs, so they sit under them"
        );
    }

    #[test]
    fn text_selection_cleared_paints_nothing() {
        // Clearing the selection removes every rect, like the
        // inspector highlight clearing its outline.
        let mut tree = example_tree();
        let leaf = tree
            .boxes
            .iter()
            .find(|b| !b.glyphs.is_empty())
            .expect("a text leaf");
        let g = &leaf.glyphs[0];
        tree.text_selection = Some(TextSelection {
            anchor: (g.x, g.line_top + 1.0),
            focus: (g.x + g.advance, g.line_top + 1.0),
        });
        let list = DisplayList::build(&tree);
        assert!(
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::SelectionRect { .. })),
            "a selection paints rects"
        );
        tree.text_selection = None;
        let list = DisplayList::build(&tree);
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::SelectionRect { .. })),
            "no selection paints nothing"
        );
    }

    /// The live example.com page as served 2026-11-23 (577 bytes):
    /// unquoted attributes, a `<script src=/s.js>`, and a stylesheet
    /// whose `background: light-dark(...)` is beyond M1. Regression:
    /// the script tag used to parse-fail and render as literal text,
    /// and with no canvas fill the black paragraph text was invisible
    /// on the dark app background.
    const NEW_EXAMPLE_COM: &str = "<!doctype html><html lang=en><head><meta charset=utf-8><link rel=icon href=data:,><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>Example Domain</title><style>html{color-scheme:light dark;background:light-dark(#eee,#222)}body{font:16px/1.6 system-ui,sans-serif;max-width:26em;margin:auto;padding:25vh 2em 2em;text-align:center}</style></head><body><p>This domain is for use in documentation examples without needing permission. This is not a service; avoid relying on it for testing and monitoring purposes.</p><script src=/s.js></script></body></html>";

    #[test]
    fn new_example_com_renders() {
        let dom = parse_html(NEW_EXAMPLE_COM);
        let style = dom
            .children(dom.root().unwrap())
            .iter()
            .find_map(|&c| {
                if dom.tag(c) == Some("html") {
                    dom.children(c)
                        .iter()
                        .find(|&&n| dom.tag(n) == Some("head"))
                        .and_then(|&head| {
                            dom.children(head)
                                .iter()
                                .find(|&&n| dom.tag(n) == Some("style"))
                                .copied()
                        })
                } else {
                    None
                }
            })
            .unwrap();
        let css: String = dom
            .children(style)
            .iter()
            .filter_map(|&c| dom.text(c))
            .collect();
        let sheet = Stylesheet::parse(&css);
        let tree =
            LayoutTree::build(&dom, &sheet, 1024.0, 768.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        // Transparent canvas fill first, then the paragraph
        // glyphs. The script tag contributes nothing: it is an
        // element, not text.
        assert_eq!(list.0.len(), 2);
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect {
                width: 1024.0,
                height: 768.0,
                color,
                ..
            } if color[3] == 0.0
        ));
        let glyph_total: usize = list.0.iter().fold(0, |acc, item| match item {
            DisplayItem::Glyphs { glyphs, .. } => acc + glyphs.len(),
            _ => acc,
        });
        // 154 paragraph glyphs at this viewport (132 non-space chars,
        // constant across wraps, + 22 surviving spaces): `max-width:
        // 26em` is honoured now, so the paragraph wraps at 416px and
        // two spaces are consumed at line breaks (the old 155 predates
        // max-width). A range, not an exact wrap-dependent count: any
        // other wrap still lands near 132 non-space glyphs, while a
        // script tag leaking into text would add 18 more (out of range).
        assert!(
            (150..=160).contains(&glyph_total),
            "glyph total {glyph_total} outside the expected wrap range"
        );
    }

    fn small_list() -> DisplayList {
        let mut list = DisplayList::new();
        list.push(DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            color: [1.0, 1.0, 1.0, 1.0],
        });
        list
    }

    #[test]
    fn display_list_round_trips_through_bytes() {
        let list = example_list();
        let bytes = list.to_bytes();
        let back = DisplayList::from_bytes(&bytes).expect("list decodes");
        assert_eq!(back, list, "postcard round-trip must be lossless");
        assert!(DisplayList::from_bytes(b"\xff\xff\xff").is_err());
        assert!(DisplayList::from_bytes(&[]).is_err());
    }

    #[test]
    fn display_list_generation_is_fresh_per_list_and_bumps_on_mutation() {
        // The renderer's clean-skip identity (2026-12-20 scroll
        // ghosting): two lists never share a generation, a decoded
        // list is new content, and every in-place mutation bumps.
        let a = example_list();
        let b = example_list();
        assert_ne!(a.2, b.2, "distinct lists, distinct generations");
        let back = DisplayList::from_bytes(&a.to_bytes()).expect("decodes");
        assert_ne!(back.2, a.2, "decoded list gets a fresh generation");
        assert_eq!(back, a, "content equality ignores generation");
        let mut c = a.clone();
        assert_eq!(c.2, a.2, "clone is identical content");
        c.push(DisplayItem::PopClip);
        assert_ne!(c.2, a.2, "push bumps");
        let gen_before = c.2;
        c.clear();
        assert_ne!(c.2, gen_before, "clear bumps");
        let mut d = a.clone();
        d.scale(2.0);
        assert_ne!(d.2, a.2, "scale bumps");
        let mut e = a.clone();
        e.scale(1.0);
        assert_eq!(e.2, a.2, "no-op scale does not bump");
    }

    /// Build a layout + display list from inline HTML/CSS, for
    /// the M6 Phase 2 paint tests (viewport 800x600).
    fn build_list(html: &str, css: &str) -> (pluto_html::Dom, LayoutTree, DisplayList) {
        let dom = parse_html(html);
        let sheet = Stylesheet::parse(css);
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        (dom, tree, list)
    }

    /// Background alpha is honoured (2026-12-16 black regions):
    /// a full-page `rgba(0,0,0,0)` transparent overlay (the
    /// cookies.com/password shape) must paint NOTHING, a
    /// `rgba(0,0,0,0.4)` backdrop must keep its alpha (pixel
    /// over the white canvas = 0.6 grey, not black), and an
    /// opaque background still paints opaque. Discarding alpha
    /// in the cascade turned transparent overlays into solid
    /// black regions covering Facebook/cookies/atom pages.
    #[test]
    fn background_alpha_never_paints_opaque_black() {
        let rects = |list: &DisplayList| -> Vec<[f32; 4]> {
            list.0
                .iter()
                .filter_map(|i| match i {
                    DisplayItem::FillRect {
                        color,
                        width,
                        height,
                        ..
                    } if *width > 700.0 && *height > 500.0 => Some(*color),
                    _ => None,
                })
                .collect()
        };
        // Transparent overlay: only the transparent canvas.
        let (_, _, list) = build_list(
            r#"<div class="overlay"></div>"#,
            ".overlay { width: 800px; height: 600px; background-color: rgba(0, 0, 0, 0); }",
        );
        assert_eq!(rects(&list), vec![[0.0, 0.0, 0.0, 0.0]]);
        // Translucent backdrop: alpha survives to the item.
        let (_, _, list) = build_list(
            r#"<div class="overlay"></div>"#,
            ".overlay { width: 800px; height: 600px; background-color: rgba(0, 0, 0, 0.4); }",
        );
        let r = rects(&list);
        assert_eq!(r.len(), 2, "transparent canvas + backdrop: {r:?}");
        assert_eq!(r[1], [0.0, 0.0, 0.0, 0.4]);
        // Composited pixel over white is grey, never black.
        let pixel = r[1][0] * r[1][3] + 1.0 * (1.0 - r[1][3]);
        assert!((pixel - 0.6).abs() < 0.001);
        // `background: transparent` shorthand also paints nothing.
        let (_, _, list) = build_list(
            r#"<div class="overlay"></div>"#,
            ".overlay { width: 800px; height: 600px; background: transparent; }",
        );
        assert_eq!(rects(&list), vec![[0.0, 0.0, 0.0, 0.0]]);
        // Opaque still opaque.
        let (_, _, list) = build_list(
            r#"<div class="overlay"></div>"#,
            ".overlay { width: 800px; height: 600px; background-color: #123456; }",
        );
        let r = rects(&list);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1][3], 1.0);
    }

    /// Borders emit a ring item (Google hunt 2026-11-28): the
    /// search container's only visible cue was its faint shadow,
    /// because Pluto painted no borders at all. A bordered box
    /// emits one `Border` item after its background, with the
    /// resolved widths and color; an unbordered box emits none.
    /// The UA `input { border: 1px solid }` emits a 1px ring in
    /// the input's own color (black).
    #[test]
    fn bordered_box_emits_a_border_ring() {
        let (dom, tree, list) = build_list(
            r#"<div class="card"></div><input class="q" type="text">"#,
            ".card { width: 100px; height: 50px; border: 2px solid #1a73e8; border-radius: 8px; }",
        );
        let root = dom.root().unwrap();
        let card = find_by_class(&dom, root, "card").unwrap();
        let card_box = tree.boxes.iter().find(|b| b.dom == Some(card)).unwrap();
        let borders: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::Border { .. }))
            .collect();
        // One ring for the card, one for the input.
        assert_eq!(borders.len(), 2, "borders: {borders:?}");
        match borders[0] {
            DisplayItem::Border {
                x,
                y,
                width,
                height,
                widths,
                color,
                ..
            } => {
                assert_eq!((*x, *y), (card_box.x, card_box.y));
                assert_eq!((*width, *height), (card_box.width, card_box.height));
                assert_eq!(*widths, [2.0, 2.0, 2.0, 2.0]);
                assert!((color[2] - 232.0 / 255.0).abs() < 0.001, "color: {color:?}");
            }
            other => panic!("expected a Border item, got {other:?}"),
        }
        match borders[1] {
            DisplayItem::Border { widths, .. } => {
                assert_eq!(*widths, [1.0, 1.0, 1.0, 1.0]);
            }
            other => panic!("expected the input Border item, got {other:?}"),
        }
        // The card's ring comes after its background in paint order.
        let bg_pos = list.0.iter().position(
            |i| matches!(i, DisplayItem::RoundedRect { width, .. } if *width == card_box.width),
        );
        let border_pos = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::Border { widths, .. } if *widths == [2.0; 4]));
        assert!(bg_pos < border_pos, "border after background");
    }

    #[test]
    fn border_styles_paint_per_side() {
        // Dashed: segment fills with gaps, no Border ring item.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border: 4px dashed #ff0000; }",
        );
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Border { .. })),
            "dashed decomposes, no ring"
        );
        let dashes: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]))
            .collect();
        assert!(dashes.len() > 8, "many dashes: {}", dashes.len());
        // Dotted: round dots.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border: 6px dotted #00ff00; }",
        );
        let dots = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::RoundedRect { color, width, .. } if *color == [0.0, 1.0, 0.0, 1.0] && *width == 6.0))
            .count();
        assert!(dots > 8, "many dots: {dots}");
        // Double: two bars per side (8 fills), none full-width
        // at full border height on the top side.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border: 9px double #0000ff; }",
        );
        let bars: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [0.0, 0.0, 1.0, 1.0]))
            .collect();
        assert_eq!(bars.len(), 8, "double = 2 bars x 4 sides: {bars:?}");
        // Groove/inset shading: top darker than bottom for
        // inset; groove has both tones on the top side.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border: 8px inset #808080; }",
        );
        let fills: Vec<([f32; 4], f32)> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::FillRect {
                    color, y, height, ..
                } if *height == 8.0 => Some((*color, *y)),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 2, "top+bottom inset strips: {fills:?}");
        let (top, bottom) = if fills[0].1 < fills[1].1 {
            (fills[0].0, fills[1].0)
        } else {
            (fills[1].0, fills[0].0)
        };
        assert!(
            top[0] < 0.5 && bottom[0] > 0.5,
            "inset top dark bottom light: {top:?} {bottom:?}"
        );
        for style in ["groove", "ridge", "outset"] {
            let (_, _, list) = build_list(
                r#"<div class="a"></div>"#,
                &format!(".a {{ width: 100px; height: 50px; border: 8px {style} #808080; }}"),
            );
            let tones: std::collections::HashSet<u32> = list
                .0
                .iter()
                .filter_map(|i| match i {
                    DisplayItem::FillRect { color, .. } => Some((color[0] * 1000.0) as u32),
                    _ => None,
                })
                .collect();
            assert!(tones.len() >= 2, "{style} paints two tones: {tones:?}");
        }
        // Per-side solid colors: mitered trapezoids, 4 paths.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border: 4px solid;                   border-top-color: #ff0000; border-right-color: #00ff00;                   border-bottom-color: #0000ff; border-left-color: #ffff00; }",
        );
        let paths: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::VectorPath { .. }))
            .collect();
        assert_eq!(paths.len(), 4, "one trapezoid per side");
        // Mixed: solid top, dashed bottom, none sides paint
        // nothing on left/right.
        let (_, _, list) = build_list(
            r#"<div class="a"></div>"#,
            ".a { width: 100px; height: 50px; border-width: 4px;                   border-style: solid none dashed none; border-color: #ff0000; }",
        );
        assert!(
            list.0.iter().any(|i| matches!(i, DisplayItem::FillRect { width, height, .. } if *width >= 100.0 && *height == 4.0)),
            "solid top strip spans the box"
        );
    }

    #[test]
    fn iframe_emits_frame_marker_at_paint_position() {
        // Marker sits between the underlay and the overlay
        // sibling, so the spliced frame paints in stacking
        // order; fallback text paints nothing.
        let (_, _, list) = build_list(
            r#"<div class="under"></div><iframe width="100" height="50">FALLBACK</iframe><div class="over"></div>"#,
            ".under { width: 10px; height: 10px; background-color: #ff0000; }              .over { width: 10px; height: 10px; background-color: #00ff00; }",
        );
        let pos = |color: [f32; 4]| {
            list.0
                .iter()
                .position(|i| matches!(i, DisplayItem::FillRect { color: c, .. } if *c == color))
                .expect("fill")
        };
        let marker = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FrameMarker { .. }))
            .expect("frame marker");
        assert!(
            pos([1.0, 0.0, 0.0, 1.0]) < marker,
            "under paints before frame"
        );
        assert!(
            marker < pos([0.0, 1.0, 0.0, 1.0]),
            "over paints after frame"
        );
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Glyphs { .. })),
            "fallback text paints no glyphs"
        );
        // Marker round-trips through the wire bytes.
        let bytes = list.to_bytes();
        assert_eq!(DisplayList::from_bytes(&bytes).unwrap(), list);
    }

    /// First element with this class, depth-first (mirrors the
    /// layout tests' helper).
    fn find_by_class(
        dom: &pluto_html::Dom,
        id: pluto_html::NodeId,
        class: &str,
    ) -> Option<pluto_html::NodeId> {
        if dom.attr(id, "class") == Some(class) {
            return Some(id);
        }
        for &child in dom.children(id) {
            if let Some(found) = find_by_class(dom, child, class) {
                return Some(found);
            }
        }
        None
    }

    /// The background colours of the `FillRect` items in list
    /// order, skipping item 0 (the canvas).
    fn fill_colors(list: &DisplayList) -> Vec<[f32; 4]> {
        list.0
            .iter()
            .skip(1)
            .filter_map(|item| match item {
                DisplayItem::FillRect { color, .. } => Some(*color),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn build_paints_in_z_index_order_not_document_order() {
        // M6 Phase 2 (Rec 4): three overlapping siblings in
        // document order a, b, c with z-index 3, 1, 2 paint
        // b, c, a — the list is Appendix E order, not document
        // order.
        let (_dom, _tree, list) = build_list(
            r#"<div class="wrap"><div class="a">A</div><div class="b">B</div><div class="c">C</div></div>"#,
            ".wrap { position: relative; width: 200px; height: 200px; } \
             .a { position: absolute; left: 0; top: 0; width: 100px; height: 100px; z-index: 3; background-color: #ff0000; } \
             .b { position: absolute; left: 0; top: 0; width: 100px; height: 100px; z-index: 1; background-color: #00ff00; } \
             .c { position: absolute; left: 0; top: 0; width: 100px; height: 100px; z-index: 2; background-color: #0000ff; }",
        );
        assert_eq!(
            fill_colors(&list),
            vec![
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 0.0, 0.0, 1.0],
            ],
            "paint order is b (green), c (blue), a (red)"
        );
    }

    #[test]
    fn build_paints_negative_z_after_parent_background_before_content() {
        // M6 Phase 2 (Rec 4): a negative-z child paints after
        // the stacking-context root's own background (Appendix E
        // step 1) but before the root's in-flow content (step 3)
        // — behind the content, not behind the parent.
        let (_dom, _tree, list) = build_list(
            r#"<div class="parent">P<div class="neg"></div></div>"#,
            ".parent { position: relative; width: 200px; height: 200px; z-index: 0; background-color: #ff0000; } \
             .neg { position: absolute; left: 0; top: 0; width: 100px; height: 100px; z-index: -1; background-color: #00ff00; }",
        );
        let red = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]))
            .expect("parent background");
        let green = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [0.0, 1.0, 0.0, 1.0]))
            .expect("negative child background");
        let glyphs = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .expect("parent text glyphs");
        assert!(
            red < green && green < glyphs,
            "red {red} < green {green} < glyphs {glyphs}"
        );
    }

    #[test]
    fn record181_3d_transforms_reach_display_list() {
        // translate3d / scale3d / rotateX project into the
        // PushTransform affine; perspective magnifies; a
        // backface-hidden rotateY(180deg) box paints nothing.
        let push_matrix = |html: &str, css: &str| {
            let (_dom, _tree, list) = build_list(html, css);
            list.0.iter().find_map(|i| match i {
                DisplayItem::PushTransform { matrix, .. } => Some(*matrix),
                _ => None,
            })
        };
        let m = push_matrix(
            r#"<div class="t"></div>"#,
            ".t { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; \
                  transform: translate3d(10px, 20px, 30px); background-color: #ff0000; }",
        )
        .expect("translate3d PushTransform");
        assert_eq!((m.a, m.d, m.e, m.f), (1.0, 1.0, 10.0, 20.0));
        let m = push_matrix(
            r#"<div class="t"></div>"#,
            ".t { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; \
                  transform: scale3d(2, 0.5, 9); background-color: #ff0000; }",
        )
        .expect("scale3d PushTransform");
        assert_eq!((m.a, m.d), (2.0, 0.5));
        // rotateX(60deg) without perspective: y compressed by
        // cos60 = 0.5 (orthographic).
        let m = push_matrix(
            r#"<div class="t"></div>"#,
            ".t { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; \
                  transform: rotateX(60deg); background-color: #ff0000; }",
        )
        .expect("rotateX PushTransform");
        assert!((m.d - 0.5).abs() < 1e-5, "{m:?}");
        // With perspective + translateZ: uniform 1.25 magnification.
        let m = push_matrix(
            r#"<div class="t"></div>"#,
            ".t { position: absolute; left: 0px; top: 0px; width: 100px; height: 100px; \
                  transform: perspective(500px) translateZ(100px); \
                  background-color: #ff0000; }",
        )
        .expect("perspective PushTransform");
        assert!(
            (m.a - 1.25).abs() < 1e-6 && (m.d - 1.25).abs() < 1e-6,
            "{m:?}"
        );
        // Backface-hidden facing away: no red fill at all.
        let (_dom, _tree, list) = build_list(
            r#"<div class="t">X</div>"#,
            ".t { width: 100px; height: 100px; transform: rotateY(180deg); \
                  backface-visibility: hidden; background-color: #ff0000; }",
        );
        assert!(
            !list.0.iter().any(|i| matches!(
                i,
                DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]
            )),
            "backface-hidden box must not paint"
        );
        // Same box, backface visible: paints (mirrored).
        let (_dom, _tree, list) = build_list(
            r#"<div class="t">X</div>"#,
            ".t { width: 100px; height: 100px; transform: rotateY(180deg); \
                  background-color: #ff0000; }",
        );
        assert!(list.0.iter().any(|i| matches!(
            i,
            DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]
        )));
    }

    #[test]
    fn build_emits_push_transform_with_page_matrix() {
        // M6 Phase 2 (Rec 7/8): a rotated box's items sit
        // between a `PushTransform` carrying the box's page
        // transform (verbatim from the layout tree) and its
        // `PopTransform`, and the transformed bounds are the
        // rotated AABB (~141px for a 100px box at 45 degrees).
        let (dom, tree, list) = build_list(
            r#"<div class="spin"></div>"#,
            ".spin { position: absolute; left: 100px; top: 100px; width: 100px; height: 100px; transform: rotate(45deg); background-color: #ff0000; }",
        );
        let spin = find_by_class(&dom, dom.root().unwrap(), "spin").unwrap();
        let spin_idx = tree.boxes.iter().position(|b| b.dom == Some(spin)).unwrap();
        let page_t = tree.page_transforms()[spin_idx];
        assert_ne!(page_t, Affine::identity());
        let push = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::PushTransform { .. }))
            .expect("PushTransform");
        let pop = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::PopTransform))
            .expect("PopTransform");
        let fill = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]))
            .expect("spin background");
        assert!(
            push < fill && fill < pop,
            "background sits inside the transform pair"
        );
        match &list.0[push] {
            DisplayItem::PushTransform { id, matrix } => {
                assert_eq!(*id, LayoutTree::dom_key(spin));
                assert_eq!(
                    *matrix, page_t,
                    "the list carries the page transform verbatim"
                );
            }
            other => panic!("expected PushTransform, got {other:?}"),
        }
        let bounds = list.0[fill]
            .transformed_bounds(&page_t)
            .expect("fill has bounds");
        assert!(
            (bounds[2] - 141.42).abs() < 0.1,
            "rotated width {}",
            bounds[2]
        );
        assert!(
            (bounds[3] - 141.42).abs() < 0.1,
            "rotated height {}",
            bounds[3]
        );
        // Rec 8: `transform-origin` resolves against the border
        // box — rotating about the top-left corner (0% 0%)
        // leaves the top-left fixed.
        let (dom2, tree2, _list2) = build_list(
            r#"<div class="spin"></div>"#,
            ".spin { position: absolute; left: 100px; top: 100px; width: 100px; height: 100px; transform: rotate(45deg); transform-origin: 0% 0%; background-color: #ff0000; }",
        );
        let spin2 = find_by_class(&dom2, dom2.root().unwrap(), "spin").unwrap();
        let spin_idx2 = tree2
            .boxes
            .iter()
            .position(|b| b.dom == Some(spin2))
            .unwrap();
        let spin_box = &tree2.boxes[spin_idx2];
        let t2 = tree2.page_transforms()[spin_idx2];
        let (px, py) = t2.apply(spin_box.x, spin_box.y);
        assert!(
            (px - spin_box.x).abs() < 0.01 && (py - spin_box.y).abs() < 0.01,
            "top-left stays put with origin 0% 0%: ({px}, {py}) vs ({}, {})",
            spin_box.x,
            spin_box.y
        );
    }

    #[test]
    fn build_groups_opacity_with_push_pop() {
        // M6 Phase 2 (Rec 6): nested translucent stacking
        // contexts nest their `PushOpacity` groups — the outer
        // group's items wrap the inner group's, and the inner
        // background paints inside both.
        let (dom, tree, list) = build_list(
            r#"<div class="outer"><div class="inner"></div></div>"#,
            ".outer { width: 200px; height: 200px; opacity: 0.5; background-color: #ff0000; } \
             .inner { width: 100px; height: 100px; opacity: 0.5; background-color: #00ff00; }",
        );
        let root = dom.root().unwrap();
        let outer = find_by_class(&dom, root, "outer").unwrap();
        let inner = find_by_class(&dom, root, "inner").unwrap();
        let outer_key = LayoutTree::dom_key(outer);
        let inner_key = LayoutTree::dom_key(inner);
        let _ = tree;
        let pushes: Vec<(u64, f32)> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::PushOpacity { id, opacity } => Some((*id, *opacity)),
                _ => None,
            })
            .collect();
        assert_eq!(
            pushes,
            vec![(outer_key, 0.5), (inner_key, 0.5)],
            "outer group wraps the inner group"
        );
        let pops = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::PopOpacity))
            .count();
        assert_eq!(pops, 2, "both groups close");
        let red = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]))
            .unwrap();
        let green = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { color, .. } if *color == [0.0, 1.0, 0.0, 1.0]))
            .unwrap();
        let first_push = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::PushOpacity { .. }))
            .unwrap();
        let last_pop = list
            .0
            .iter()
            .rposition(|i| matches!(i, DisplayItem::PopOpacity))
            .unwrap();
        assert!(
            first_push < red && red < green && green < last_pop,
            "both backgrounds sit inside the groups"
        );
    }

    #[test]
    fn apply_compositing_update_patches_and_expands_damage() {
        // M6 Phase 2 (Rec 9): a `CompositingUpdate` patches the
        // matching `PushTransform` in place (no list rebuild) and
        // expands the damage back to the canvas; an update for
        // an id the list does not carry patches nothing.
        let (dom, tree, mut list) = build_list(
            r#"<div class="spin"></div>"#,
            ".spin { width: 100px; height: 100px; transform: translateX(10px); background-color: #ff0000; }",
        );
        let spin = find_by_class(&dom, dom.root().unwrap(), "spin").unwrap();
        let key = LayoutTree::dom_key(spin);
        let (_dom2, tree2, _list2) = build_list(
            r#"<div class="spin"></div>"#,
            ".spin { width: 100px; height: 100px; transform: translateX(30px); background-color: #ff0000; }",
        );
        let spin_idx = tree.boxes.iter().position(|b| b.dom == Some(spin)).unwrap();
        let new_matrix = tree2.page_transforms()[spin_idx];
        // Narrow the damage first, so the expansion is observable:
        // a patched list must invalidate the whole canvas, not
        // just the old (small) damage.
        list.1 = Some(DamageRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        });
        let patched = list.apply_compositing_update(&[CompositedUpdate {
            id: key,
            matrix: new_matrix,
            opacity: 1.0,
        }]);
        assert_eq!(patched, 1, "one PushTransform patched");
        match list
            .0
            .iter()
            .find(|i| matches!(i, DisplayItem::PushTransform { .. }))
        {
            Some(DisplayItem::PushTransform { matrix, .. }) => {
                assert_eq!(*matrix, new_matrix);
            }
            other => panic!("expected a patched PushTransform, got {other:?}"),
        }
        assert_eq!(
            list.1,
            Some(DamageRect {
                x: -20.0,
                y: 0.0,
                width: 840.0,
                height: 600.0,
            }),
            "damage expands to item bounds inflated by the transform delta"
        );
        // An unknown id patches nothing and leaves the list alone.
        let before = list.clone();
        assert_eq!(
            list.apply_compositing_update(&[CompositedUpdate {
                id: 0xdeadbeef,
                matrix: Affine::identity(),
                opacity: 1.0,
            }]),
            0
        );
        assert_eq!(list, before);
    }

    #[test]
    fn display_list_with_transform_and_opacity_round_trips() {
        // M6 Phase 2 (Rec 6/7): the new items survive the wire
        // (postcard discriminants appended at the end) and the
        // decoded list validates.
        let (_dom, _tree, list) = build_list(
            r#"<div class="ghost">G</div>"#,
            ".ghost { width: 100px; height: 100px; opacity: 0.5; transform: rotate(45deg); background-color: #ff0000; }",
        );
        assert!(
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::PushTransform { .. }))
        );
        assert!(
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::PushOpacity { .. }))
        );
        let back = DisplayList::from_bytes(&list.to_bytes()).expect("list decodes");
        assert_eq!(back, list, "round-trip must be lossless");
        back.validate(&ResourceTable::new())
            .expect("decoded list validates");
    }

    #[test]
    fn fixed_subtree_wraps_in_push_fixed_and_excludes_damage() {
        // M6 Phase 3 (Rec 1): a viewport-fixed subtree paints
        // inside one `PushFixed`/`PopFixed` scope (its background
        // rect sits between them), and its bounds never enter the
        // page damage — a 2000px fixed box on a short page must
        // not inflate the damage (or the page's maximum scroll)
        // past the viewport.
        let (_dom, _tree, list) = build_list(
            r#"<div class="fixed"></div><div class="content"></div>"#,
            ".fixed { position: fixed; top: 0px; left: 0px; width: 100px; height: 2000px; background-color: #ff0000; } \
             .content { height: 100px; background-color: #00ff00; }",
        );
        let push = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::PushFixed))
            .expect("a PushFixed opens the fixed scope");
        let pop = list
            .0
            .iter()
            .rposition(|i| matches!(i, DisplayItem::PopFixed))
            .expect("a PopFixed closes it");
        assert!(push < pop, "scope is balanced");
        let red = list
            .0
            .iter()
            .position(|i| {
                matches!(i, DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0])
            })
            .expect("fixed background rect");
        assert!(
            push < red && red < pop,
            "fixed background paints inside the scope"
        );
        assert_eq!(
            list.1,
            Some(DamageRect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            }),
            "damage is the viewport, not the 2000px fixed box"
        );
        // The new items survive the wire and validate.
        let back = DisplayList::from_bytes(&list.to_bytes()).expect("list decodes");
        assert_eq!(back, list, "round-trip must be lossless");
        back.validate(&ResourceTable::new())
            .expect("decoded list validates");
    }

    #[test]
    fn transparent_canvas_fill_is_alpha_zero() {
        // Google ogs popover shape: iframe document with a
        // transparent body and a floating card. The display
        // list must contain no opaque viewport fill, or the
        // splice paints a white slab over the embedder.
        let (_dom, tree, list) = build_list(
            r#"<div class="card"></div>"#,
            "body { background: transparent; } \
             .card { width: 200px; height: 100px; background-color: #ffffff; }",
        );
        assert_eq!(tree.canvas_background[3], 0.0, "canvas transparent");
        assert!(
            !list.0.iter().any(|i| matches!(
                i,
                DisplayItem::FillRect { width, height, color, .. }
                if *width == 800.0 && *height == 600.0 && color[3] > 0.0
            )),
            "no opaque viewport fill: {:?}",
            list.0
        );
        // Body background still propagates to the canvas
        // when html is transparent, with alpha kept.
        let (_dom, tree, list) = build_list(
            r#"<div></div>"#,
            "html { background: transparent; } \
             body { background-color: rgba(255, 0, 0, 0.5); }",
        );
        assert_eq!(tree.canvas_background, [1.0, 0.0, 0.0, 0.5]);
        assert!(matches!(
            list.0.first(),
            Some(DisplayItem::FillRect { color, .. }) if *color == [1.0, 0.0, 0.0, 0.5]
        ));
    }

    #[test]
    fn fixed_and_absolute_popovers_escape_header_clip() {
        // Google header shape: overflow:hidden strip, popover
        // fixed/absolute extending below it. Neither may be
        // clipped to the 60px strip: fixed's containing block
        // is the viewport, absolute's is the positioned body
        // ancestor above the strip.
        for position in ["fixed", "absolute"] {
            let css = format!(
                "body {{ position: relative; margin: 0; }} \
                 .strip {{ height: 60px; overflow: hidden; }} \
                 .pop {{ position: {position}; top: 60px; right: 16px; \
                         width: 200px; height: 300px; z-index: 991; \
                         background-color: #ff0000; }}"
            );
            let (_dom, _tree, list) = build_list(
                r#"<div class="strip"><div class="pop"></div></div>"#,
                &css,
            );
            let red = list
                .0
                .iter()
                .position(|i| {
                    matches!(i, DisplayItem::FillRect { color, .. }
                        if *color == [1.0, 0.0, 0.0, 1.0])
                })
                .expect("popover background rect");
            // No clip active at the popover rect may be the
            // 60px strip (height 60) — that clip would cut
            // the popover off at the header's bottom edge.
            let mut clip_stack: Vec<f32> = Vec::new();
            for item in &list.0[..=red] {
                match item {
                    DisplayItem::PushClip { height, .. } => {
                        clip_stack.push(*height)
                    }
                    DisplayItem::PopClip => {
                        clip_stack.pop();
                    }
                    _ => {}
                }
            }
            assert!(
                !clip_stack.iter().any(|h| *h <= 60.0),
                "{position} popover clipped to header strip: {clip_stack:?}"
            );
        }
    }

    #[test]
    fn build_with_svg_emits_vector_path_for_linear_gradient_background() {
        // Stage 15 Rec 7: a linear-gradient background is a
        // `VectorPath` (one strip per stop segment — exact), with
        // no raster resource attached.
        let dom = parse_html("<html><body><div></div></body></html>");
        let sheet = Stylesheet::parse(
            "div { width: 100px; height: 100px; background-image: linear-gradient(to right, red, blue); }",
        );
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert!(blobs.is_empty(), "linear backgrounds rasterise nothing");
        let vectors: Vec<_> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::VectorPath { .. }))
            .collect();
        assert_eq!(vectors.len(), 1, "one gradient background = one VectorPath");
        if let DisplayItem::VectorPath { vertices, bounds } = vectors[0] {
            assert!(!vertices.is_empty());
            assert_eq!(vertices.len() % 3, 0, "vertices come in triples");
            assert_eq!(bounds[2], 100.0);
            assert_eq!(bounds[3], 100.0);
        }
        list.validate(&ResourceTable::new())
            .expect("list validates with no resources");
    }

    #[test]
    fn record182_svg_text_and_clip_reach_display_list() {
        // SVG <text> emits Glyphs; a simple clipPath emits a
        // PushClip polygon around the clipped shape (record 182).
        let dom = parse_html(
            "<html><body><svg width=\"200\" height=\"100\">\
             <defs><clipPath id=\"c\"><rect x=\"0\" y=\"0\" width=\"50\" height=\"100\"/></clipPath></defs>\
             <rect x=\"0\" y=\"0\" width=\"200\" height=\"100\" fill=\"red\" clip-path=\"url(#c)\"/>\
             <text x=\"100\" y=\"50\" text-anchor=\"middle\" font-size=\"20\">Hi</text>\
             </svg></body></html>",
        );
        let sheet = Stylesheet::parse("");
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert!(blobs.is_empty(), "vector route, no raster");
        let glyph_items: Vec<_> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .collect();
        assert_eq!(glyph_items.len(), 1, "one text run = one Glyphs item");
        if let DisplayItem::Glyphs { glyphs, .. } = glyph_items[0] {
            assert_eq!(glyphs.len(), 2);
            // Middle-anchored at x=100 (+ body margin): glyphs
            // straddle the anchor.
            assert!(glyphs[0].x < glyphs[1].x);
        }
        let clip_shapes: Vec<_> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::PushClip { shape: Some(s), .. } => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(clip_shapes.len(), 1, "one clip polygon");
        let bounds = clip_shapes[0].bounds().expect("polygon bounds");
        assert_eq!(bounds[2], 50.0, "clip width is the clip rect");
        // Push/Pop balanced.
        let pushes = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
            .count();
        let pops = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::PopClip))
            .count();
        assert_eq!(pushes, pops);
        list.validate(&ResourceTable::new())
            .expect("list validates");
    }

    #[test]
    fn build_with_svg_emits_blob_for_radial_gradient_background() {
        // Stage 15 Rec 7: a radial-gradient background is one
        // Blob (per-pixel evaluation) plus one fresh resource —
        // and a second build with the same cache reuses it (same
        // Blob, no new resource: the id is deterministic).
        let dom = parse_html("<html><body><div></div></body></html>");
        let sheet = Stylesheet::parse(
            "div { width: 100px; height: 100px; background-image: radial-gradient(circle, white, black); }",
        );
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert_eq!(blobs.len(), 1, "one fresh raster");
        let (id, resource) = &blobs[0];
        assert!(matches!(
            resource,
            Resource::Image {
                width: 100,
                height: 100,
                ..
            }
        ));
        assert!(
            list.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if resource == id
            )),
            "the Blob names the fresh resource"
        );
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::VectorPath { .. })),
            "radial backgrounds never take the vector route"
        );
        let mut table = ResourceTable::new();
        table.insert(*id, resource.clone());
        list.validate(&table).expect("list validates");
        let (list2, blobs2) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert!(blobs2.is_empty(), "cache hit returns nothing new");
        assert!(
            list2.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if resource == id
            )),
            "the second build names the same Blob id"
        );
    }

    #[test]
    fn build_with_svg_emits_vector_paths_for_inline_svg() {
        // Stage 15 Rec 3/4: a solid inline SVG is `VectorPath`
        // items (one per shape), clipped to the svg box, with no
        // raster resource attached.
        let dom = parse_html(
            "<html><body><svg width=\"100\" height=\"100\" viewBox=\"0 0 100 100\"><rect x=\"10\" y=\"10\" width=\"80\" height=\"80\" fill=\"red\"/></svg></body></html>",
        );
        let sheet = Stylesheet::parse("");
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert!(blobs.is_empty(), "solid SVGs rasterise nothing");
        let vectors: Vec<_> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::VectorPath { .. }))
            .collect();
        assert_eq!(vectors.len(), 1, "one rect shape = one VectorPath");
        if let DisplayItem::VectorPath { vertices, bounds } = vectors[0] {
            assert!(!vertices.is_empty());
            assert_eq!(vertices.len() % 3, 0, "vertices come in triples");
            assert_eq!(bounds[2], 100.0, "bounds are the svg box");
            assert_eq!(bounds[3], 100.0);
        }
        // Plain build() paints nothing for the svg (no DOM/cache).
        let plain = DisplayList::build(&tree);
        assert!(
            !plain
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::VectorPath { .. })),
            "plain build() has no vector items"
        );
        list.validate(&ResourceTable::new())
            .expect("list validates with no resources");
    }

    #[test]
    fn build_with_svg_emits_blob_for_radial_gradient_svg() {
        // Stage 15 Rec 5: an inline SVG whose fill is a radial
        // gradient is one Blob plus one fresh resource — the
        // vector route cannot express it.
        let dom = parse_html(
            "<html><body><svg width=\"100\" height=\"100\" viewBox=\"0 0 100 100\"><defs><radialGradient id=\"rg\"><stop offset=\"0\" stop-color=\"red\"/><stop offset=\"1\" stop-color=\"white\"/></radialGradient></defs><rect x=\"0\" y=\"0\" width=\"100\" height=\"100\" fill=\"url(#rg)\"/></svg></body></html>",
        );
        let sheet = Stylesheet::parse("");
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert_eq!(blobs.len(), 1, "one fresh raster");
        let (id, resource) = &blobs[0];
        assert!(matches!(
            resource,
            Resource::Image {
                width: 100,
                height: 100,
                ..
            }
        ));
        assert!(
            list.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if resource == id
            )),
            "the Blob names the fresh resource"
        );
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::VectorPath { .. })),
            "a radial svg is raster-only"
        );
        let mut table = ResourceTable::new();
        table.insert(*id, resource.clone());
        list.validate(&table).expect("list validates");
        let (list2, blobs2) = DisplayList::build_with_svg(&tree, &dom, &mut cache);
        assert!(blobs2.is_empty(), "cache hit returns nothing new");
        assert!(
            list2.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if resource == id
            )),
            "the second build names the same Blob id"
        );
    }

    #[test]
    fn build_with_svg_and_canvas_emits_canvas_blob_and_svg_image() {
        // Stage 15 (M7 Phase 3, Rec 8/10): a live canvas paints
        // its bitmap as a Blob (fresh pixels ride `new_blobs`
        // once), and a resolved `<svg><image>` paints as an
        // `Image` item at its rect.
        let dom = parse_html(
            "<html><body><svg width=\"100\" height=\"100\" viewBox=\"0 0 100 100\"><image href=\"photo.png\" x=\"10\" y=\"10\" width=\"20\" height=\"20\"/></svg><canvas width=\"4\" height=\"4\"></canvas></body></html>",
        );
        let sheet = Stylesheet::parse("");
        let tree = LayoutTree::build_with_state(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            Theme::Light,
        )
        .expect("layout builds");
        let canvas_id = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("canvas"))
            .expect("canvas in DOM");
        let image_id = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("image"))
            .expect("svg image in DOM");
        let mut svg_images = HashMap::new();
        svg_images.insert(image_id, ResourceId(7));
        let fresh = Resource::Image {
            width: 4,
            height: 4,
            rgba: vec![255u8; 64],
        };
        let mut cache = SvgRasterCache::new();
        let (list, blobs) = DisplayList::build_with_svg_and_canvas(
            &tree,
            &dom,
            &mut cache,
            &svg_images,
            &[canvas_id],
            &[(canvas_id, fresh.clone())],
        );
        assert_eq!(blobs.len(), 1, "one fresh canvas bitmap");
        assert_eq!(blobs[0].0, crate::canvas::canvas_blob_id(canvas_id));
        assert!(
            list.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if *resource == crate::canvas::canvas_blob_id(canvas_id)
            )),
            "canvas Blob names the fresh bitmap"
        );
        assert!(
            list.0.iter().any(|i| matches!(
                i,
                DisplayItem::Image { resource, x, y, width, height }
                    if *resource == ResourceId(7) && (*x, *y, *width, *height) == (18.0, 18.0, 20.0, 20.0)
            )),
            "svg image paints at its rect (svg at 8,8 + image at 10,10)"
        );
        // A second build with the same live canvas but no fresh
        // bitmap still names the Blob, and announces nothing.
        let (list2, blobs2) = DisplayList::build_with_svg_and_canvas(
            &tree,
            &dom,
            &mut cache,
            &svg_images,
            &[canvas_id],
            &[],
        );
        assert!(blobs2.is_empty(), "unchanged canvas re-sends nothing");
        assert!(
            list2.0.iter().any(|i| matches!(
                i,
                DisplayItem::Blob { resource, .. } if *resource == crate::canvas::canvas_blob_id(canvas_id)
            )),
            "unchanged canvas still paints its Blob"
        );
    }

    #[test]
    fn validate_rejects_bad_opacity_and_transform() {
        // M6 Phase 2 (Rec 6/7): the new items are validated —
        // an opacity outside 0..=1 and a non-finite transform
        // component are both rejected, not silently rendered.
        let resources = ResourceTable::new();
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushOpacity {
            id: 1,
            opacity: 2.0,
        });
        assert!(matches!(
            list.validate(&resources),
            Err(ValidationError::BadOpacity(_))
        ));
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushTransform {
            id: 1,
            matrix: Affine {
                a: f32::NAN,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                e: 0.0,
                f: 0.0,
            },
        });
        assert!(matches!(
            list.validate(&resources),
            Err(ValidationError::BadTransform(_))
        ));
    }

    #[test]
    fn validation_accepts_a_real_list_and_an_empty_one() {
        let resources = ResourceTable::new();
        example_list()
            .validate(&resources)
            .expect("example.com list is valid");
        DisplayList::new()
            .validate(&resources)
            .expect("an empty list is valid");
    }

    #[test]
    fn validation_rejects_bad_geometry_and_colors() {
        let resources = ResourceTable::new();
        let mut nan_rect = small_list();
        nan_rect.0[0] = DisplayItem::FillRect {
            x: f32::NAN,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            color: [1.0; 4],
        };
        assert!(matches!(
            nan_rect.validate(&resources),
            Err(ValidationError::BadCoordinate(_))
        ));
        let mut neg_size = small_list();
        neg_size.0[0] = DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: -5.0,
            height: 10.0,
            color: [1.0; 4],
        };
        assert!(matches!(
            neg_size.validate(&resources),
            Err(ValidationError::BadSize(_))
        ));
        let mut bad_color = small_list();
        bad_color.0[0] = DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            color: [1.0, 0.0, 0.0, 1.5],
        };
        assert!(matches!(
            bad_color.validate(&resources),
            Err(ValidationError::BadColor(_))
        ));
        let mut huge = small_list();
        huge.0[0] = DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: MAX_COORDINATE + 1.0,
            height: 10.0,
            color: [1.0; 4],
        };
        assert!(matches!(
            huge.validate(&resources),
            Err(ValidationError::BadSize(_))
        ));
    }

    #[test]
    fn validation_rejects_missing_resources_and_bad_tables() {
        let mut resources = ResourceTable::new();
        let id = ResourceId(7);
        // An image naming an id the table does not hold.
        let mut list = small_list();
        list.push(DisplayItem::Image {
            resource: id,
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        });
        assert_eq!(
            list.validate(&resources),
            Err(ValidationError::MissingResource(id))
        );
        // A blob naming the same missing id fails the same way.
        let mut blob_list = small_list();
        blob_list.push(DisplayItem::Blob {
            resource: id,
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        });
        assert_eq!(
            blob_list.validate(&resources),
            Err(ValidationError::MissingResource(id))
        );
        // The id present but the pixels the wrong length: the table
        // itself is invalid, so the list fails too.
        resources.insert(
            id,
            Resource::Image {
                width: 2,
                height: 2,
                rgba: vec![0u8; 15], // 16 expected
            },
        );
        assert!(matches!(
            list.validate(&resources),
            Err(ValidationError::ImageLengthMismatch { .. })
        ));
        // Correct pixels: both the image and the blob validate.
        resources.insert(
            id,
            Resource::Image {
                width: 2,
                height: 2,
                rgba: vec![0u8; 16],
            },
        );
        list.validate(&resources).expect("image resolves");
        blob_list.validate(&resources).expect("blob resolves");
        // And the table itself round-trips through bytes with the list.
        let table_bytes = postcard::to_allocvec(&resources).expect("table serialises");
        let back: ResourceTable = postcard::from_bytes(&table_bytes).expect("table deserialises");
        assert_eq!(back, resources);
    }

    #[test]
    fn validation_rejects_too_many_items() {
        let resources = ResourceTable::new();
        let mut list = DisplayList::new();
        for _ in 0..=MAX_DISPLAY_ITEMS {
            list.push(DisplayItem::FillRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                color: [0.0; 4],
            });
        }
        assert_eq!(
            list.validate(&resources),
            Err(ValidationError::TooManyItems(MAX_DISPLAY_ITEMS + 1))
        );
    }

    #[test]
    fn rounded_box_emits_rounded_rect_and_shadows_in_order() {
        // Stage 8 Rec 4: a rounded box with an outer and an inset
        // shadow paints outer shadow -> rounded background -> inset
        // shadow, and the built list carries damage.
        let dom = parse_html("<html><head></head><body><div class=\"r\">x</div></body></html>");
        let sheet = Stylesheet::parse(
            ".r { width: 100px; height: 50px; background-color: #ff0000; border-radius: 8px; \
             box-shadow: 2px 3px 0 #000000, inset 0 0 4px #00ff00; }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let pos = |pred: &dyn Fn(&DisplayItem) -> bool| {
            list.0.iter().position(pred).expect("item present")
        };
        let outer = pos(&|i| matches!(i, DisplayItem::BoxShadow { inset: false, .. }));
        let rounded = pos(&|i| matches!(i, DisplayItem::RoundedRect { .. }));
        let inset = pos(&|i| matches!(i, DisplayItem::BoxShadow { inset: true, .. }));
        assert!(outer < rounded && rounded < inset, "outer -> bg -> inset");
        match &list.0[rounded] {
            DisplayItem::RoundedRect { radii, color, .. } => {
                assert_eq!(radii.top_left, (8.0, 8.0));
                assert!((color[0] - 1.0).abs() < 0.001);
            }
            other => panic!("expected a rounded rect, got {other:?}"),
        }
        match &list.0[outer] {
            DisplayItem::BoxShadow {
                offset_x,
                offset_y,
                blur,
                ..
            } => assert_eq!((*offset_x, *offset_y, *blur), (2.0, 3.0, 0.0)),
            other => panic!("expected an outer shadow, got {other:?}"),
        }
        // Damage covers the viewport (a full rebuild repaints it).
        let damage = list.1.expect("built lists carry damage");
        assert_eq!((damage.x, damage.y), (0.0, 0.0));
        assert!(damage.width >= 800.0 && damage.height >= 600.0);
        list.validate(&ResourceTable::new())
            .expect("rounded + shadow list is valid");
    }

    #[test]
    fn damage_ignores_clipped_overflow() {
        // The compositor derives max scroll from damage: a tall
        // child clipped by overflow:hidden must not stretch the
        // page into a long blank tail past the footer.
        let dom = parse_html(
            "<html><body><div class=\"clip\"><div class=\"tall\"></div></div><p>end</p></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".clip { height: 100px; overflow: hidden; } .tall { height: 5000px; background-color: #ff0000; }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let damage = list.1.expect("built lists carry damage");
        assert!(
            damage.y + damage.height <= 600.0,
            "damage bottom {} counts clipped overflow",
            damage.y + damage.height
        );
    }

    #[test]
    fn record114_gradient_and_shadow_color_mix_reach_display_list() {
        // A linear gradient whose first stop is a color-mix and
        // a box-shadow whose color is a color-mix both paint
        // through the real layout -> display-list path: the
        // gradient's vertex colors at the ends are the mixed
        // purple and green, and the shadow item carries the
        // mixed purple.
        let dom = parse_html("<html><head></head><body><div class=\"g\">x</div></body></html>");
        let sheet = Stylesheet::parse(
            ".g { width: 100px; height: 50px; \
             background-image: linear-gradient(to right, color-mix(in srgb, red, blue), green); \
             box-shadow: 2px 3px 0 color-mix(in srgb, red, blue); }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        // Gradient: a VectorPath whose left-edge vertices are
        // purple (128/255, 0, 128/255) and right-edge green.
        let verts: Vec<&VectorVertex> = list
            .0
            .iter()
            .flat_map(|item| match item {
                DisplayItem::VectorPath { vertices, .. } => vertices.iter().collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert!(!verts.is_empty(), "gradient emits vertices");
        let purple = 128.0 / 255.0;
        assert!(
            verts.iter().any(|v| (v.color[0] - purple).abs() < 0.01
                && v.color[1].abs() < 0.01
                && (v.color[2] - purple).abs() < 0.01),
            "left edge is mixed purple"
        );
        assert!(
            verts
                .iter()
                .any(|v| v.color[1] > 0.4 && v.color[0].abs() < 0.01),
            "right edge is green"
        );
        // Shadow: the outer BoxShadow item's color is the mixed
        // purple.
        let shadow = list
            .0
            .iter()
            .find_map(|item| match item {
                DisplayItem::BoxShadow {
                    color,
                    inset: false,
                    ..
                } => Some(*color),
                _ => None,
            })
            .expect("outer shadow present");
        assert!(
            (shadow[0] - purple).abs() < 0.01
                && shadow[1].abs() < 0.01
                && (shadow[2] - purple).abs() < 0.01,
            "shadow color is mixed purple, got {shadow:?}"
        );
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn scroll_container_with_radius_emits_rounded_clip() {
        // Stage 8 Rec 3: the clip a rounded scroll container pushes
        // carries the container's resolved radii.
        let dom = parse_html(
            "<html><head></head><body><div class=\"scroll\"><div class=\"tall\">hello</div></div></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".scroll { overflow: hidden; height: 50px; width: 200px; border-radius: 10px; } \
             .tall { height: 200px; }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let radii = list.0.iter().find_map(|item| match item {
            DisplayItem::PushClip { radii, .. } => Some(*radii),
            _ => None,
        });
        assert!(
            matches!(radii, Some(Some(r)) if r.top_left == (10.0, 10.0)),
            "clip carries the 10px radii, got {radii:?}"
        );
        assert!(list.1.is_some(), "built lists carry damage");
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn record113_clip_path_polygon_reaches_display_list() {
        // Record 113: a `clip-path: polygon()` rides the
        // display list as a `PushClip` shape (page coordinates),
        // with the polygon's bounding box as its rect — the
        // real paint path, not a parse-only check.
        let dom = parse_html(
            "<html><head></head><body><div class=\"clip\"><div class=\"tall\">hello</div></div></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".clip { width: 200px; height: 100px; background-color: #ff0000; \
             clip-path: polygon(0 0, 100% 0, 0 100%); } \
             .tall { height: 200px; }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let shape_clip = list.0.iter().find_map(|item| match item {
            DisplayItem::PushClip {
                x,
                y,
                width,
                height,
                shape: Some(shape),
                ..
            } => Some((*x, *y, *width, *height, shape.clone())),
            _ => None,
        });
        assert_eq!(
            shape_clip,
            Some((
                8.0,
                8.0,
                200.0,
                100.0,
                ResolvedClipShape::Polygon {
                    points: vec![[8.0, 8.0], [208.0, 8.0], [8.0, 108.0]],
                    even_odd: false,
                }
            ))
        );
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn record113_clip_path_circle_and_ellipse_reach_display_list() {
        // Record 113: `circle()` / `ellipse()` ride the list as
        // `Ellipse` shapes with the bbox as the clip rect.
        let dom = parse_html(
            "<html><head></head><body><div class=\"circ\">x</div><div class=\"ell\">x</div></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".circ { width: 200px; height: 100px; clip-path: circle(50px at left top); } \
             .ell { width: 200px; height: 100px; clip-path: ellipse(50% 30% at 20% 80%); }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let shapes: Vec<ResolvedClipShape> = list
            .0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::PushClip {
                    shape: Some(shape), ..
                } => Some(shape.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(shapes.len(), 2, "shapes: {shapes:?}");
        assert_eq!(
            shapes[0],
            ResolvedClipShape::Ellipse {
                cx: 8.0,
                cy: 8.0,
                rx: 50.0,
                ry: 50.0,
            }
        );
        // Second div, box at y=108: centre (48, 188); 30% of 100
        // is 30 within float dust.
        assert!(
            matches!(shapes[1], ResolvedClipShape::Ellipse { cx, cy, rx, ry }
                if (cx - 48.0).abs() < 0.01 && (cy - 188.0).abs() < 0.01
                    && (rx - 100.0).abs() < 0.01 && (ry - 30.0).abs() < 0.01),
            "ellipse shape: {:?}",
            shapes[1]
        );
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn record113_clip_path_path_flattens_to_polygon() {
        // Record 113: `path()` is flattened to a polygon in
        // layout space before it reaches the list — including a
        // two-subpath path (outer square + hole), whose bridge
        // out-and-back keeps the even-odd test correct.
        let dom = parse_html(
            "<html><head></head><body><div class=\"tri\">x</div><div class=\"hole\">x</div></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".tri { width: 200px; height: 100px; clip-path: path(\"M 0 0 L 100 0 L 0 100 Z\"); } \
             .hole { width: 200px; height: 100px; clip-path: path(evenodd, 'M 10 10 H 90 V 90 H 10 Z M 30 30 H 70 V 70 H 30 Z'); }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let shapes: Vec<ResolvedClipShape> = list
            .0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::PushClip {
                    shape: Some(shape), ..
                } => Some(shape.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            shapes,
            vec![
                ResolvedClipShape::Polygon {
                    points: vec![[8.0, 8.0], [108.0, 8.0], [8.0, 108.0], [8.0, 8.0]],
                    even_odd: false,
                },
                ResolvedClipShape::Polygon {
                    points: vec![
                        [18.0, 118.0],
                        [98.0, 118.0],
                        [98.0, 198.0],
                        [18.0, 198.0],
                        [18.0, 118.0],
                        [38.0, 138.0],
                        [78.0, 138.0],
                        [78.0, 178.0],
                        [38.0, 178.0],
                        [38.0, 138.0],
                        [18.0, 118.0],
                    ],
                    even_odd: true,
                },
            ],
            "shapes: {shapes:?}"
        );
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn record113_clip_path_degenerate_path_clips_to_nothing() {
        // Record 113: a `path()` that parses but encloses no area
        // (`M 0 0`) clips to an empty rect — nothing paints — and
        // an unparseable path drops the declaration (no clip).
        let dom = parse_html(
            "<html><head></head><body><div class=\"dot\">x</div><div class=\"bad\">x</div></body></html>",
        );
        let sheet = Stylesheet::parse(
            ".dot { width: 200px; height: 100px; clip-path: path(\"M 0 0\"); } \
             .bad { width: 200px; height: 100px; clip-path: path(\"garbage\"); }",
        );
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let clips: Vec<[f32; 4]> = list
            .0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::PushClip {
                    x,
                    y,
                    width,
                    height,
                    ..
                } => Some([*x, *y, *width, *height]),
                _ => None,
            })
            .collect();
        assert_eq!(clips, vec![[0.0, 0.0, 0.0, 0.0]], "clips: {clips:?}");
        list.validate(&ResourceTable::new()).expect("list is valid");
    }

    #[test]
    fn damage_rect_unions_and_push_clip_carries_radii() {
        let a = DamageRect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        };
        let b = DamageRect {
            x: 5.0,
            y: 5.0,
            width: 10.0,
            height: 10.0,
        };
        assert_eq!(
            a.union(b),
            DamageRect {
                x: 0.0,
                y: 0.0,
                width: 15.0,
                height: 15.0,
            }
        );
        assert!((a.area() - 100.0).abs() < f32::EPSILON);
        assert!(
            DamageRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 5.0,
            }
            .is_empty()
        );
        let radii = ResolvedCorners {
            top_left: (8.0, 8.0),
            top_right: (8.0, 8.0),
            bottom_right: (8.0, 8.0),
            bottom_left: (8.0, 8.0),
        };
        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
            radii: Some(radii),
            shape: None,
        });
        list.push(DisplayItem::PopClip);
        let back = DisplayList::from_bytes(&list.to_bytes()).expect("list decodes");
        assert_eq!(back, list);
        back.validate(&ResourceTable::new())
            .expect("clip list is valid");
    }

    #[test]
    fn validation_rejects_shadow_blur_above_the_cap() {
        // Stage 8 Rec 4: blur above 64px is a validation error, not
        // a silent clamp — the shell refuses the list.
        let resources = ResourceTable::new();
        let mut list = small_list();
        list.push(DisplayItem::BoxShadow {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            radii: ResolvedCorners::ZERO,
            offset_x: 0.0,
            offset_y: 0.0,
            blur: 100.0,
            spread: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
            inset: false,
        });
        assert_eq!(
            list.validate(&resources),
            Err(ValidationError::ShadowBlurTooLarge(100.0))
        );
        // Exactly at the cap validates.
        if let Some(DisplayItem::BoxShadow { blur, .. }) = list.0.last_mut() {
            *blur = MAX_BOX_SHADOW_BLUR;
        }
        list.validate(&resources).expect("blur at the cap is valid");
    }

    // ---- Stage 11 (M3): image items in the display list ----

    fn find_tag(dom: &pluto_html::Dom, tag: &str) -> pluto_html::NodeId {
        fn walk(
            dom: &pluto_html::Dom,
            id: pluto_html::NodeId,
            tag: &str,
        ) -> Option<pluto_html::NodeId> {
            if dom.tag(id) == Some(tag) {
                return Some(id);
            }
            dom.children(id).iter().find_map(|&c| walk(dom, c, tag))
        }
        walk(dom, dom.root().unwrap(), tag).expect("tag in dom")
    }

    fn image_items(list: &DisplayList) -> Vec<(u32, f32, f32, f32, f32)> {
        list.0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Image {
                    resource,
                    x,
                    y,
                    width,
                    height,
                } => Some((resource.0, *x, *y, *width, *height)),
                _ => None,
            })
            .collect()
    }

    /// Build a display list for one `<img>` with a known intrinsic
    /// size (record 99 object-fit probes): the image is resource
    /// 5, the box is `.pic`.
    fn img_list(css: &str, iw: u32, ih: u32) -> (pluto_html::Dom, LayoutTree, DisplayList) {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        let dom = parse_html("<html><body><img class=\"pic\" src=\"a.png\"></body></html>");
        let mut images = ImageMap::default();
        images.by_node.insert(
            find_tag(&dom, "img"),
            ImageInfo {
                resource: 5,
                width: iw,
                height: ih,
            },
        );
        let sheet = Stylesheet::parse(css);
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            800.0,
            600.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        (dom, tree, list)
    }

    #[test]
    fn display_list_emits_img_image_item() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        let dom = parse_html("<html><body><img src=\"a.png\"></body></html>");
        let mut images = ImageMap::default();
        images.by_node.insert(
            find_tag(&dom, "img"),
            ImageInfo {
                resource: 5,
                width: 400,
                height: 100,
            },
        );
        let sheet = Stylesheet::parse("");
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert_eq!(items[0].0, 5);
        assert_eq!((items[0].3, items[0].4), (400.0, 100.0));
        // The list validates against a table holding the pixels.
        let mut resources = ResourceTable::new();
        resources.insert(
            ResourceId(5),
            Resource::Image {
                width: 400,
                height: 100,
                rgba: vec![0u8; 400 * 100 * 4],
            },
        );
        list.validate(&resources).expect("image resolves");
    }

    #[test]
    fn display_list_paints_video_frame_poster_or_black() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme, VideoInfo};
        // Stage 16 (M8 Phase 2, Rec 5): a live video paints its
        // frame Blob (poster suppressed); a not-live video with a
        // poster paints the poster; a not-live video with neither
        // paints a black rect at the box's rect.
        for (has_frame, poster, want_blob, want_image, want_black) in [
            (true, true, true, false, false),
            (false, true, false, true, false),
            (false, false, false, false, true),
        ] {
            let dom = parse_html("<html><body><video src=\"v.mp4\"></video></body></html>");
            let video_id = find_tag(&dom, "video");
            let mut images = ImageMap::default();
            images.videos.insert(
                video_id,
                VideoInfo {
                    width: 640,
                    height: 360,
                    has_frame,
                },
            );
            if poster {
                images.by_node.insert(
                    video_id,
                    ImageInfo {
                        resource: 42,
                        width: 640,
                        height: 360,
                    },
                );
            }
            let sheet = Stylesheet::parse("");
            let tree = LayoutTree::build_with_state_and_images(
                &dom,
                &sheet,
                1024.0,
                768.0,
                &ElementState::default(),
                &images,
                Theme::Light,
                1.0,
            )
            .expect("layout builds");
            let mut cache = SvgRasterCache::new();
            let (list, _blobs) = DisplayList::build_with_svg_and_canvas(
                &tree,
                &dom,
                &mut cache,
                &HashMap::new(),
                &[],
                &[],
            );
            let blob_id = crate::canvas::video_blob_id(video_id);
            let has_blob = list.0.iter().any(|i| {
                matches!(i, DisplayItem::Blob { resource, width, height, .. }
                    if *resource == blob_id && (*width, *height) == (640.0, 360.0))
            });
            let has_image = list.0.iter().any(
                |i| matches!(i, DisplayItem::Image { resource, .. } if *resource == ResourceId(42)),
            );
            let has_black = list.0.iter().any(|i| {
                matches!(i, DisplayItem::FillRect { color, width, height, .. }
                    if *color == [0.0, 0.0, 0.0, 1.0] && (*width, *height) == (640.0, 360.0))
            });
            assert_eq!(
                has_blob, want_blob,
                "has_frame={has_frame} poster={poster}: blob"
            );
            assert_eq!(
                has_image, want_image,
                "has_frame={has_frame} poster={poster}: image"
            );
            assert_eq!(
                has_black, want_black,
                "has_frame={has_frame} poster={poster}: black"
            );
        }
    }

    #[test]
    fn damage_ignores_clipped_overflow_blank_tail() {
        // 2026-12-20: damage drives the shell's max scroll; a
        // clipped 5000px child must not stretch it past the
        // footer into a blank tail.
        let (_dom, _tree, list) = build_list(
            "<div class=wrap><div class=tall></div></div><div class=foot></div>",
            "body { margin: 0; } .wrap { height: 100px; overflow: hidden; } \
             .tall { height: 5000px; background: rgb(255,0,0); } \
             .foot { height: 50px; background: rgb(0,0,255); }",
        );
        let damage = list.1.expect("damage present");
        // Canvas is 800x600; content bottom is 150, so damage
        // height is the canvas, not 5100.
        assert_eq!(damage.height, 600.0, "damage: {damage:?}");
    }

    #[test]
    fn mask_icon_pattern_emits_masked_image_not_solid_fill() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        // 2026-12-20: background-color + mask url painted a solid
        // square while mask was unmodelled.
        let dom = parse_html("<html><body><div></div></body></html>");
        let mut images = ImageMap::default();
        images.backgrounds.insert(
            "icon.svg".to_string(),
            ImageInfo {
                resource: 11,
                width: 24,
                height: 24,
            },
        );
        let sheet = Stylesheet::parse(
            "div { width: 24px; height: 24px; background-color: rgb(255, 0, 0); \
                   mask: url(icon.svg) no-repeat center / contain; }",
        );
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let masked: Vec<_> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::MaskedImage {
                    resource,
                    width,
                    height,
                    color,
                    ..
                } => Some((resource.0, *width, *height, *color)),
                _ => None,
            })
            .collect();
        assert_eq!(masked.len(), 1, "one mask tile: {masked:?}");
        assert_eq!(masked[0].0, 11);
        assert_eq!((masked[0].1, masked[0].2), (24.0, 24.0));
        assert_eq!(masked[0].3, [1.0, 0.0, 0.0, 1.0], "tint is the bg colour");
        assert!(
            !list.0.iter().any(|i| matches!(
                i,
                DisplayItem::FillRect { color, width, height, .. }
                    if *color == [1.0, 0.0, 0.0, 1.0] && (*width, *height) == (24.0, 24.0)
            )),
            "no unmasked solid fill"
        );
        // Mask specified but image not arrived: no fill at all
        // (never the solid square).
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &ImageMap::default(),
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        assert!(
            !list.0.iter().any(|i| matches!(
                i,
                DisplayItem::FillRect { color, .. } if *color == [1.0, 0.0, 0.0, 1.0]
            ) || matches!(i, DisplayItem::MaskedImage { .. })),
            "missing mask image paints no fill"
        );
    }

    #[test]
    fn display_list_emits_background_image_cover_and_centered() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        // Cover: 800x600 into a 100x100 box scales to 133.3x100.
        let dom = parse_html("<html><body><div></div></body></html>");
        let mut images = ImageMap::default();
        images.backgrounds.insert(
            "bg.png".to_string(),
            ImageInfo {
                resource: 9,
                width: 800,
                height: 600,
            },
        );
        let sheet = Stylesheet::parse(
            "div { width: 100px; height: 100px; background-image: url(bg.png); background-size: cover; background-repeat: no-repeat; }",
        );
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one cover tile: {items:?}");
        assert_eq!(items[0].0, 9);
        assert!(
            (items[0].3 - 800.0 / 6.0).abs() < 0.01,
            "cover width: {:?}",
            items[0]
        );
        assert_eq!(items[0].4, 100.0);
        // The background tile is wrapped in a PushClip/PopClip pair
        // (cover overflows the box horizontally).
        assert!(
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::PushClip { .. })),
            "background clip present"
        );
        assert!(
            list.0.iter().any(|i| matches!(i, DisplayItem::PopClip)),
            "background clip popped"
        );

        // Centred, intrinsic size: 50x50 in a 200x100 box centres
        // at (+75, +25) relative to the box.
        let dom = parse_html("<html><body><div></div></body></html>");
        let mut images = ImageMap::default();
        images.backgrounds.insert(
            "bg.png".to_string(),
            ImageInfo {
                resource: 9,
                width: 50,
                height: 50,
            },
        );
        let sheet = Stylesheet::parse(
            "div { width: 200px; height: 100px; background-image: url(bg.png); background-position: center; background-repeat: no-repeat; }",
        );
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let div = tree
            .boxes()
            .iter()
            .find(|b| b.dom.is_some_and(|id| dom.tag(id) == Some("div")))
            .expect("div box");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one centred tile: {items:?}");
        assert!(
            (items[0].1 - (div.x + 75.0)).abs() < 0.01,
            "centred x: {:?}",
            items[0]
        );
        assert!(
            (items[0].2 - (div.y + 25.0)).abs() < 0.01,
            "centred y: {:?}",
            items[0]
        );
        assert_eq!((items[0].3, items[0].4), (50.0, 50.0));
    }

    #[test]
    fn display_list_tiles_repeating_background() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        // 30x30 tile repeated over a 100x100 box: 4x4 = 16 tiles.
        let dom = parse_html("<html><body><div></div></body></html>");
        let mut images = ImageMap::default();
        images.backgrounds.insert(
            "tile.png".to_string(),
            ImageInfo {
                resource: 4,
                width: 30,
                height: 30,
            },
        );
        let sheet = Stylesheet::parse(
            "div { width: 100px; height: 100px; background-image: url(tile.png); }",
        );
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 16, "4x4 tiles: {items:?}");
        assert!(items.iter().all(|i| i.0 == 4));
        assert!(items.iter().all(|i| (i.3, i.4) == (30.0, 30.0)));
    }

    #[test]
    fn display_list_tiles_repeat_no_repeat_one_axis_only() {
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        // M6 Phase 1: `repeat no-repeat` tiles x only — a 100x100
        // box with a 30x30 tile gives 4 tiles in one row, not 16.
        let dom = parse_html("<html><body><div></div></body></html>");
        let mut images = ImageMap::default();
        images.backgrounds.insert(
            "tile.png".to_string(),
            ImageInfo {
                resource: 4,
                width: 30,
                height: 30,
            },
        );
        let sheet = Stylesheet::parse(
            "div { width: 100px; height: 100px; background-image: url(tile.png); background-repeat: repeat no-repeat; }",
        );
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            1024.0,
            768.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 4, "one row of tiles: {items:?}");
        assert!(items.iter().all(|i| (i.3, i.4) == (30.0, 30.0)));
        assert!(
            items.iter().all(|i| (i.2 - items[0].2).abs() < 0.01),
            "all tiles share one row: {items:?}"
        );
    }

    // Record 99 audit probes: paint-level layout candidates.
    #[test]
    fn record99_audit_visibility_hidden_paints_nothing() {
        // `visibility: hidden` paints nothing for the box (or its
        // subtree) while layout keeps its space (see the layout
        // probe `record99_audit_visibility_hidden_keeps_space`).
        let (_dom, _tree, list) = build_list(
            r#"<div class="hid"></div><div class="vis"></div>"#,
            ".hid { width: 100px; height: 50px; background: #ff0000; visibility: hidden; } \
             .vis { width: 100px; height: 50px; background: #0000ff; }",
        );
        let reds: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::FillRect { color, .. } if color[0] > 0.9 && color[1] < 0.1 && color[2] < 0.1)
            })
            .collect();
        assert!(reds.is_empty(), "hidden box paints no red rect: {reds:?}");
        let blues: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::FillRect { color, .. } if color[2] > 0.9 && color[0] < 0.1 && color[1] < 0.1)
            })
            .collect();
        assert_eq!(blues.len(), 1, "visible sibling still paints: {blues:?}");
    }

    #[test]
    fn record99_visibility_visible_child_paints() {
        // A `visibility: visible` child of a hidden parent paints
        // again — only the parent's own background is skipped.
        let (_dom, _tree, list) = build_list(
            r#"<div class="hid"><div class="kid"></div></div>"#,
            ".hid { width: 100px; height: 50px; background: #ff0000; visibility: hidden; } \
             .kid { width: 50px; height: 25px; background: #00ff00; visibility: visible; }",
        );
        let reds: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::FillRect { color, .. } if color[0] > 0.9 && color[1] < 0.1 && color[2] < 0.1)
            })
            .collect();
        assert!(reds.is_empty(), "hidden parent paints no red: {reds:?}");
        let greens: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::FillRect { color, .. } if color[1] > 0.9 && color[0] < 0.1 && color[2] < 0.1)
            })
            .collect();
        assert_eq!(greens.len(), 1, "visible child paints: {greens:?}");
    }

    #[test]
    fn record99_audit_object_fit_contain_letterboxes() {
        // `object-fit: contain` on a 400x100 image in a 100x100
        // box: the picture letterboxes to 100x25, centred.
        use pluto_layout::{ElementState, ImageInfo, ImageMap, Theme};
        let dom = parse_html("<html><body><img class=\"pic\" src=\"a.png\"></body></html>");
        let mut images = ImageMap::default();
        images.by_node.insert(
            find_tag(&dom, "img"),
            ImageInfo {
                resource: 5,
                width: 400,
                height: 100,
            },
        );
        let sheet = Stylesheet::parse(".pic { width: 100px; height: 100px; object-fit: contain; }");
        let tree = LayoutTree::build_with_state_and_images(
            &dom,
            &sheet,
            800.0,
            600.0,
            &ElementState::default(),
            &images,
            Theme::Light,
            1.0,
        )
        .expect("layout builds");
        let list = DisplayList::build(&tree);
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!(
            (items[0].3 - 100.0).abs() < 0.5,
            "contain width {:?}",
            items[0]
        );
        assert!(
            (items[0].4 - 25.0).abs() < 0.5,
            "contain height {:?}",
            items[0]
        );
    }

    #[test]
    fn record99_object_fit_cover_overflows_and_clips() {
        // `object-fit: cover` on a 400x100 image in a 100x100 box:
        // the picture draws 400x100 (scale 1, fills width) centred
        // vertically, clipped to the box.
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: cover; }",
            400,
            100,
        );
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!((items[0].1 - -142.0).abs() < 0.5, "cover x {:?}", items[0]);
        assert!((items[0].2 - 8.0).abs() < 0.5, "cover y {:?}", items[0]);
        assert!(
            (items[0].3 - 400.0).abs() < 0.5,
            "cover width {:?}",
            items[0]
        );
        assert!(
            (items[0].4 - 100.0).abs() < 0.5,
            "cover height {:?}",
            items[0]
        );
        let clips: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
            .collect();
        assert_eq!(clips.len(), 1, "one clip around the cover: {clips:?}");
        match clips[0] {
            DisplayItem::PushClip {
                x,
                y,
                width,
                height,
                radii,
                shape,
            } => {
                assert!((*x, *y, *width, *height) == (8.0, 8.0, 100.0, 100.0));
                assert_eq!(*radii, None);
                assert_eq!(*shape, None);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn record99_object_fit_none_draws_intrinsic() {
        // `object-fit: none` draws at intrinsic size, centred,
        // with NO clip (visible overflow is correct).
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: none; }",
            400,
            100,
        );
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!((items[0].1 - -142.0).abs() < 0.5, "none x {:?}", items[0]);
        assert!((items[0].2 - 8.0).abs() < 0.5, "none y {:?}", items[0]);
        assert!(
            (items[0].3 - 400.0).abs() < 0.5,
            "none width {:?}",
            items[0]
        );
        assert!(
            (items[0].4 - 100.0).abs() < 0.5,
            "none height {:?}",
            items[0]
        );
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::PushClip { .. })),
            "no clip for none"
        );
    }

    #[test]
    fn record99_object_fit_scale_down() {
        // `scale-down` is the smaller of `none` and `contain`: a
        // big image letterboxes, a small one draws intrinsic.
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: scale-down; }",
            400,
            100,
        );
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!(
            (items[0].3 - 100.0).abs() < 0.5,
            "big scales down width {:?}",
            items[0]
        );
        assert!(
            (items[0].4 - 25.0).abs() < 0.5,
            "big scales down height {:?}",
            items[0]
        );
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: scale-down; }",
            50,
            25,
        );
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!(
            (items[0].3 - 50.0).abs() < 0.5,
            "small stays intrinsic width {:?}",
            items[0]
        );
        assert!(
            (items[0].4 - 25.0).abs() < 0.5,
            "small stays intrinsic height {:?}",
            items[0]
        );
    }

    #[test]
    fn record99_object_fit_contain_position_left_top() {
        // `object-position: left top` puts the letterboxed picture
        // at the box origin instead of the centre.
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: contain; object-position: left top; }",
            400,
            100,
        );
        let items = image_items(&list);
        assert_eq!(items.len(), 1, "one image item: {items:?}");
        assert!((items[0].1 - 8.0).abs() < 0.5, "left x {:?}", items[0]);
        assert!((items[0].2 - 8.0).abs() < 0.5, "top y {:?}", items[0]);
        assert!((items[0].3 - 100.0).abs() < 0.5, "width {:?}", items[0]);
        assert!((items[0].4 - 25.0).abs() < 0.5, "height {:?}", items[0]);
    }

    #[test]
    fn record99_object_fit_cover_rounded_clips_radii() {
        // `cover` + `border-radius: 50%`: the clip carries the
        // rounded radii (rounded avatars).
        let (_dom, _tree, list) = img_list(
            ".pic { width: 100px; height: 100px; object-fit: cover; border-radius: 50%; }",
            400,
            100,
        );
        let clips: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
            .collect();
        assert_eq!(clips.len(), 1, "one clip: {clips:?}");
        match clips[0] {
            DisplayItem::PushClip { radii, .. } => {
                assert_eq!(
                    radii.map(|r| r.top_left),
                    Some((50.0, 50.0)),
                    "rounded clip radii"
                );
            }
            _ => unreachable!(),
        }
    }

    /// Build a display list for a small multicol page (Record
    /// 112): 800x600 viewport, no body margin.
    fn multicol_list(html: &str, css: &str) -> DisplayList {
        let dom = parse_html(html);
        let sheet = Stylesheet::parse(css);
        let tree =
            LayoutTree::build(&dom, &sheet, 800.0, 600.0, Theme::Light).expect("layout builds");
        DisplayList::build(&tree)
    }

    /// The rule's solid fills of one width (the canvas fill is
    /// 800 wide, so a rule width never collides with it).
    fn rule_fills(list: &DisplayList, width: f32) -> Vec<&DisplayItem> {
        list.0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::FillRect { width: w, .. } if (*w - width).abs() < 0.001)
            })
            .collect()
    }

    #[test]
    fn record112_column_rule_solid_paints_between_columns() {
        // 2 columns over 800px, default gap 1em (16px): columns
        // are 392 wide, the gap is 392..408, so a 2px solid red
        // rule is centred at x=400 → x=399, spanning the
        // authored column height (200) from the content top (0).
        // It paints below the text: before the first glyphs.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 2px solid red; height: 200px; }",
        );
        let rules = rule_fills(&list, 2.0);
        assert_eq!(rules.len(), 1, "one rule: {rules:?}");
        match rules[0] {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                assert_eq!((*x, *y, *width, *height), (399.0, 0.0, 2.0, 200.0));
                assert_eq!(*color, [1.0, 0.0, 0.0, 1.0]);
            }
            other => panic!("rule should be a fill: {other:?}"),
        }
        let rule_pos = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::FillRect { width, .. } if *width == 2.0))
            .unwrap();
        let glyph_pos = list
            .0
            .iter()
            .position(|i| matches!(i, DisplayItem::Glyphs { .. }))
            .unwrap();
        assert!(
            rule_pos < glyph_pos,
            "rule paints below the column text (rule {rule_pos}, glyphs {glyph_pos})"
        );
    }

    #[test]
    fn record112_column_rule_dashed_segments() {
        // 3px dashed: dashes 9px long (3w) with 3px gaps, so
        // over 200px the dashes start at 0, 12, …, 192 — 17 of
        // them, the last clipped to 8px.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 3px dashed blue; height: 200px; }",
        );
        let rules = rule_fills(&list, 3.0);
        assert_eq!(rules.len(), 17, "17 dashes: {rules:?}");
        for (k, item) in rules.iter().enumerate() {
            match item {
                DisplayItem::FillRect {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    assert_eq!((*x, *width), (398.5, 3.0));
                    assert_eq!(*y, k as f32 * 12.0);
                    assert_eq!(*color, [0.0, 0.0, 1.0, 1.0]);
                    let expect_h = if k == 16 { 8.0 } else { 9.0 };
                    assert_eq!(*height, expect_h, "dash {k} height");
                }
                other => panic!("dash should be a fill: {other:?}"),
            }
        }
    }

    #[test]
    fn record112_column_rule_dotted_circles() {
        // 4px dotted: round dots of diameter 4 on an 8px pitch
        // (2w), so over 200px the dots sit at y = 0, 8, …, 192
        // — 25 of them, each a RoundedRect with radii 2.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 4px dotted green; height: 200px; }",
        );
        let dots: Vec<&DisplayItem> = list
            .0
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::RoundedRect { width, height, .. }
                    if *width == 4.0 && *height == 4.0)
            })
            .collect();
        assert_eq!(dots.len(), 25, "25 dots: {dots:?}");
        for (k, item) in dots.iter().enumerate() {
            match item {
                DisplayItem::RoundedRect {
                    x, y, radii, color, ..
                } => {
                    assert_eq!((*x, *y), (398.0, k as f32 * 8.0));
                    assert_eq!(radii.top_left, (2.0, 2.0));
                    assert!((color[1] - 128.0 / 255.0).abs() < 0.001);
                }
                other => panic!("dot should be a rounded rect: {other:?}"),
            }
        }
    }

    #[test]
    fn record112_column_rule_double_two_bars() {
        // 6px double: two 2px bars (w/3 each) at the rule's outer
        // edges, 2px apart — x=397 and x=401, full height.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 6px double #800080; height: 200px; }",
        );
        let rules = rule_fills(&list, 2.0);
        assert_eq!(rules.len(), 2, "two bars: {rules:?}");
        let xs: Vec<f32> = rules
            .iter()
            .map(|i| match i {
                DisplayItem::FillRect { x, .. } => *x,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(xs, vec![397.0, 401.0]);
        for item in &rules {
            match item {
                DisplayItem::FillRect {
                    y, height, color, ..
                } => {
                    assert_eq!((*y, *height), (0.0, 200.0));
                    assert!((color[0] - 128.0 / 255.0).abs() < 0.001);
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn record112_column_rule_none_and_groove_paint_nothing() {
        // `none` paints nothing, and `groove` (3D shading the
        // flat fills cannot express) paints nothing rather than
        // a fake solid bar.
        let none = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 2px none red; height: 200px; }",
        );
        assert!(rule_fills(&none, 2.0).is_empty(), "none paints nothing");
        let groove = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 4px groove red; height: 200px; }",
        );
        assert!(rule_fills(&groove, 4.0).is_empty(), "groove paints nothing");
    }

    #[test]
    fn record112_column_rule_three_columns_two_rules() {
        // 3 columns over 800px: columns 256 wide, gaps 16, so
        // the rules centre at x=264 and x=536 → x=263 and x=535.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 3; column-rule: 2px solid red; height: 100px; }",
        );
        let rules = rule_fills(&list, 2.0);
        assert_eq!(rules.len(), 2, "two rules: {rules:?}");
        let mut xs: Vec<f32> = rules
            .iter()
            .map(|i| match i {
                DisplayItem::FillRect { x, .. } => *x,
                _ => unreachable!(),
            })
            .collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(xs, vec![263.0, 535.0]);
        for item in &rules {
            match item {
                DisplayItem::FillRect { y, height, .. } => {
                    assert_eq!((*y, *height), (0.0, 100.0));
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn record121_column_rule_overflow_columns_paint() {
        // Ten paragraphs in a 2-column, 60px-high container
        // fragment into 6 columns (record 121 geometry), so
        // five 2px solid red rules paint — one in each gap,
        // including the four overflow gaps past the declared
        // count. Columns 192 wide, gap 16: gap centres at
        // x=200, 408, 616, 824, 1032 → fills at x=199, 407,
        // 615, 823, 1031, spanning the 60px column height.
        let list = multicol_list(
            r#"<div class="cols"><p>one</p><p>two</p><p>three</p><p>four</p><p>five</p><p>six</p><p>seven</p><p>eight</p><p>nine</p><p>ten</p></div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 2px solid red; height: 60px; overflow: auto; width: 400px; }",
        );
        let rules = rule_fills(&list, 2.0);
        assert_eq!(rules.len(), 5, "five rules: {rules:?}");
        let mut xs: Vec<f32> = rules
            .iter()
            .map(|i| match i {
                DisplayItem::FillRect { x, .. } => *x,
                _ => unreachable!(),
            })
            .collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(xs, vec![199.0, 407.0, 615.0, 823.0, 1031.0]);
        for item in &rules {
            match item {
                DisplayItem::FillRect {
                    y,
                    width,
                    height,
                    color,
                    ..
                } => {
                    assert_eq!((*y, *width, *height), (0.0, 2.0, 60.0));
                    assert_eq!(*color, [1.0, 0.0, 0.0, 1.0]);
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn record121_column_rule_groove_overflow_paints_nothing() {
        // Groove paints shaded bars on overflow columns —
        // the record-112 decision holds past the declared
        // count: no fake solid bar in the overflow gaps.
        let list = multicol_list(
            r#"<div class="cols"><p>one</p><p>two</p><p>three</p><p>four</p><p>five</p><p>six</p><p>seven</p><p>eight</p><p>nine</p><p>ten</p></div>"#,
            "body { margin: 0; } .cols { column-count: 2; column-rule: 4px groove red; height: 60px; overflow: auto; width: 400px; }",
        );
        assert!(
            rule_fills(&list, 4.0).is_empty(),
            "groove paints nothing, overflow columns included"
        );
    }

    #[test]
    fn record112_column_rule_currentcolor_and_thick() {
        // No rule color → currentColor (the element's blue);
        // `thick` width → 5px, centred at x=400 → x=397.5.
        let list = multicol_list(
            r#"<div class="cols">one two three four five six seven eight nine ten</div>"#,
            "body { margin: 0; } .cols { column-count: 2; color: blue; column-rule-width: thick; column-rule-style: solid; height: 200px; }",
        );
        let rules = rule_fills(&list, 5.0);
        assert_eq!(rules.len(), 1, "one rule: {rules:?}");
        match rules[0] {
            DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                assert_eq!((*x, *y, *width, *height), (397.5, 0.0, 5.0, 200.0));
                assert_eq!(*color, [0.0, 0.0, 1.0, 1.0]);
            }
            other => panic!("rule should be a fill: {other:?}"),
        }
    }
}

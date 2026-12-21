//! wgpu renderer for a [`DisplayList`](crate::DisplayList): solid quads
//! plus glyph-atlas text.
//!
//! Five pipelines share one uniform (the viewport size, for
//! pixel-to-clip conversion) plus a clip uniform (the clip slots,
//! see [`ClipUniformData`]). Rects are quads blended with
//! `ALPHA_BLENDING` (opaque at alpha 1, so the old `blend: None`
//! behaviour is preserved, and a translucent `PushOpacity` group
//! composites instead of overwriting); rounded rects evaluate the
//! rounded-box SDF for coverage; box shadows use the erf
//! closed-form blur profile of that SDF (sharp branch at blur 0);
//! glyphs sample a 1024x1024 R8 atlas of cosmic-text/Swash alpha
//! masks, tinted by the text color. The atlas is shelf-packed on
//! demand in `prepare`; the same glyph rasterized once stays
//! cached across frames. Color glyphs (emoji) and subpixel-mask
//! glyphs are skipped in M1.
//!
//! Glyph atlases (Stage 8 Rec 11): two atlases, both
//! [`GlyphAtlas`] guillotine packers with generation-stamped LRU
//! eviction — the mask atlas (`R8Unorm`) and a second colour atlas
//! (`Rgba8UnormSrgb`) for colour glyphs (emoji), which used to be
//! skipped. Neither atlas ever evicts a glyph in use by the current
//! frame; both grow their logical size 1024→2048 before evicting
//! anything. The textures are allocated at the 2048 maximum up
//! front (4 MiB mask + 16 MiB colour), so growth never invalidates
//! already-uploaded glyphs or their UVs — only the packer's
//! logical bound moves. A glyph that still cannot be allocated is
//! skipped for that frame and counted, never a frame failure.
//!
//! Images (Stage 8 Rec 12): textures are uploaded with a mip chain
//! ([`crate::image::build_mip_chain`]) and drawn from the level
//! matching the draw scale; the GPU texture cache
//! ([`ImageTextureCache`]) is byte-capped at
//! [`crate::image::IMAGE_CACHE_BYTE_CAP`] (64 MiB) with LRU
//! eviction that never evicts a texture drawn this frame. Images
//! culled by the CPU cull never reach the upload path at all, so a
//! culled image is neither uploaded nor bound. An animated frame
//! advance marks its texture dirty
//! ([`PaintRenderer::advance_image_frame`]) so the next prepare
//! re-uploads just that image from the already-swapped resource
//! table.
//!
//! Clipping (Stage 8 Rec 3): rect clips become `set_scissor_rect`
//! runs — one draw call per maximal run sharing a scissor rect —
//! and rounded clips become SDF slots in the clip uniform (the
//! outermost and innermost rounded clips of the stack; deeper
//! nesting keeps those two and the rect intersection stays exact).
//! Items fully outside the effective clip or the visible page
//! region are culled on the CPU in `prepare`, never uploaded.
//! A zero-size scissor is never emitted: the run is skipped.
//!
//! The renderer owns its own `FontSystem` for `SwashCache` lookups: the
//! cache keys in the display list are font ids, and two `FontSystem`s
//! loading the same system fonts in the same order assign the same ids.
//! Stage 3: `@font-face` faces reach this `FontSystem` through
//! pluto-layout's shared registry — `prepare` syncs it (and rebuilds
//! the font-id map) before glyph lookup, and
//! [`PaintRenderer::load_web_fonts`] registers faces directly. That
//! covers same-process rendering; a renderer in another process
//! still needs the font bytes delivered over IPC/display-list
//! resources, which is outside this stage's file scope (the shell
//! must forward them — glyph ids alone cannot carry a face).

use crate::canvas::is_video_blob_id;
use crate::glyph_key::font_id_map;
use crate::image::{IMAGE_CACHE_BYTE_CAP, build_mip_chain, mip_chain_bytes, mip_level_for_scale};
use crate::path::VectorVertex;
use crate::perf::{self, SpanKind};
use crate::{
    DecodedImage, DisplayItem, DisplayList, PaintGlyph, Resource, ResourceId, ResourceTable,
    scale_radii, transform_rect,
};
use cosmic_text::{FontSystem, SwashCache, SwashContent};
use pluto_css::Affine;
use pluto_css::{FilterFunction, ResolvedClipShape, ResolvedCorners};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use wgpu::util::DeviceExt;

/// The glyph atlas textures are allocated at this size (the Rec 11
/// maximum) up front; the packer's logical size starts at
/// [`ATLAS_INITIAL_SIZE`] and grows to this on demand.
const ATLAS_TEXTURE_SIZE: u32 = 2048;
/// The packer's logical size before growth (Rec 11: 1024→2048).
const ATLAS_INITIAL_SIZE: u32 = 1024;
/// The packer's logical size after growth; never larger.
const ATLAS_MAX_SIZE: u32 = 2048;
/// `queue.write_texture` requires rows padded to this many bytes.
const ROW_ALIGNMENT: usize = 256;

/// Shared WGSL for the rounded-clip SDF and the erf helpers
/// (Stage 8 Rec 3/4), written from scratch for Pluto. The
/// rounded-box SDF is the ellipse-normalised inside test (exact on
/// the boundary, distance scaled inside/outside), and `erf_approx`
/// is the Abramowitz & Stegun 7.1.26 polynomial (|ε| < 1.5e-7) —
/// public-domain numerical mathematics, not browser code. Each
/// shader below declares its own `clip` uniform binding after this
/// snippet (WGSL is order-independent at module scope) because the
/// clip lives at a different bind-group index per pipeline; the
/// sources are combined with `format!` in `PaintRenderer::new`
/// (`concat!` only accepts literals, not consts).
const CLIP_WGSL: &str = r#"
struct ClipSlot {
    rect: vec4<f32>,
    radii_a: vec4<f32>,
    radii_b: vec4<f32>,
    kind: u32,
    point_count: u32,
    even_odd: u32,
    _pad: u32,
    points: array<vec4<f32>, 32>,
}

struct ClipUniform {
    count: u32,
    slots: array<ClipSlot, 2>,
}

fn rounded_box_sdf(p: vec2<f32>, half: vec2<f32>, rtl: vec2<f32>, rtr: vec2<f32>, rbr: vec2<f32>, rbl: vec2<f32>) -> f32 {
    let ap = abs(p);
    var r = rbr;
    if (p.x < 0.0) {
        if (p.y < 0.0) { r = rtl; } else { r = rbl; }
    } else {
        if (p.y < 0.0) { r = rtr; } else { r = rbr; }
    }
    let c = half - r;
    let q = ap - c;
    if (q.x <= 0.0 || q.y <= 0.0) {
        return max(ap.x - half.x, ap.y - half.y);
    }
    let s = min(r.x, r.y);
    if (s <= 0.0) {
        return max(ap.x - half.x, ap.y - half.y);
    }
    return (length(q / r) - 1.0) * s;
}

// The signed distance to a clip polygon (record 113): negative
// inside, positive outside. The sign comes from the ray-crossing
// test (even-odd counts crossings, nonzero counts winding); the
// magnitude is the distance to the nearest edge, so the 1px AA
// band lands on the boundary. A polygon under 3 points encloses
// no area, so every point is outside.
fn polygon_sdf(p: vec2<f32>, points: array<vec4<f32>, 32>, count: u32, even_odd: u32) -> f32 {
    if (count < 3u) {
        return 1e9;
    }
    var winding = 0;
    var crossings = 0;
    var min_d = 1e9;
    for (var i = 0u; i < 32u; i++) {
        if (i >= count) { break; }
        let a = points[i].xy;
        let b = points[(i + 1u) % count].xy;
        let ab = b - a;
        let denom = dot(ab, ab);
        let t = clamp(dot(p - a, ab) / max(denom, 1e-12), 0.0, 1.0);
        min_d = min(min_d, distance(p, a + ab * t));
        if ((a.y > p.y) != (b.y > p.y)) {
            let xinters = (p.y - a.y) * (b.x - a.x) / (b.y - a.y) + a.x;
            if (p.x < xinters) {
                crossings += 1;
                if (b.y > a.y) { winding += 1; } else { winding -= 1; }
            }
        }
    }
    var inside = false;
    if (even_odd == 1u) {
        inside = (crossings % 2) == 1;
    } else {
        inside = winding != 0;
    }
    if (inside) {
        return -min_d;
    }
    return min_d;
}

// The signed distance to an ellipse (record 113): the ellipse
// test is the circle test with per-axis radii, scaled by the
// smaller radius like the rounded-box SDF.
fn ellipse_sdf(p: vec2<f32>, c: vec2<f32>, r: vec2<f32>) -> f32 {
    let rr = max(r, vec2<f32>(1e-6, 1e-6));
    return (length((p - c) / rr) - 1.0) * min(rr.x, rr.y);
}

fn clip_coverage(page: vec2<f32>) -> f32 {
    var cov = 1.0;
    for (var i = 0u; i < 2u; i++) {
        if (i >= clip.count) { break; }
        let slot = clip.slots[i];
        if (slot.kind == 0u) {
            let half = slot.rect.zw * 0.5;
            let center = slot.rect.xy + half;
            let d = rounded_box_sdf(page - center, half, slot.radii_a.xy, slot.radii_a.zw, slot.radii_b.xy, slot.radii_b.zw);
            cov = min(cov, 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d));
        } else if (slot.kind == 1u) {
            let d = polygon_sdf(page, slot.points, slot.point_count, slot.even_odd);
            cov = min(cov, 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d));
        } else if (slot.kind == 2u) {
            let d = ellipse_sdf(page, slot.rect.xy, slot.rect.zw);
            cov = min(cov, 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d));
        }
    }
    return cov;
}

fn erf_approx(x: f32) -> f32 {
    let s = sign(x);
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * exp(-ax * ax);
    return s * y;
}
"#;

const RECT_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct RectVertex {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
}

struct RectOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) page: vec2<f32>,
}

@vertex
fn rect_vs(v: RectVertex) -> RectOut {
    var out: RectOut;
    // The scroll offset is a view transform, not content: the
    // canvas fill is translated the other way on the CPU (see
    // `canvas_rect`), so it stays glued to the viewport.
    let p = v.position - uniforms.scroll;
    let clip = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.color = v.color;
    out.page = v.position;
    return out;
}

@fragment
fn rect_fs(in: RectOut) -> @location(0) vec4<f32> {
    let cov = clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, in.color.a * cov);
}
"#;

const VECTOR_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

// The vector pipeline (Stage 15, M7 Phase 2, Rec 4) is the rect
// pipeline with its own entry points: the same vertex layout
// (position + colour), the same group-0-only uniforms (viewport/
// scroll + clip coverage), the same clip SDF. A `VectorPath` is
// pre-tessellated triangles, so the shader does no more work
// than the rect shader — the tessellator did it on the CPU.
struct VectorVertex {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
}

struct VectorOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) page: vec2<f32>,
}

@vertex
fn vector_vs(v: VectorVertex) -> VectorOut {
    var out: VectorOut;
    let p = v.position - uniforms.scroll;
    let clip = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.color = v.color;
    out.page = v.position;
    return out;
}

@fragment
fn vector_fs(in: VectorOut) -> @location(0) vec4<f32> {
    let cov = clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, in.color.a * cov);
}
"#;

const GLYPH_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var atlas: texture_2d<f32>;
@group(1) @binding(1)
var atlas_sampler: sampler;

struct GlyphVertex {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct GlyphOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) page: vec2<f32>,
}

@vertex
fn glyph_vs(v: GlyphVertex) -> GlyphOut {
    var out: GlyphOut;
    let p = v.position - uniforms.scroll;
    let clip = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.uv = v.uv;
    out.color = v.color;
    out.page = v.position;
    return out;
}

@fragment
fn glyph_fs(in: GlyphOut) -> @location(0) vec4<f32> {
    let alpha = textureSample(atlas, atlas_sampler, in.uv).r;
    let cov = alpha * in.color.a * clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, cov);
}
"#;

/// Colour-glyph fragment (Stage 8 Rec 11): the colour atlas holds
/// RGBA emoji, so the fragment takes the texel's own colour (the
/// vertex colour contributes only its alpha, as a tint/opacity)
/// instead of tinting an alpha mask. Same vertex layout and bind
/// groups as the mask glyph pipeline, so colour and mask glyphs
/// share one vertex buffer and differ only by pipeline + atlas.
const COLOUR_GLYPH_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var atlas: texture_2d<f32>;
@group(1) @binding(1)
var atlas_sampler: sampler;

struct GlyphVertex {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct GlyphOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) page: vec2<f32>,
}

@vertex
fn glyph_vs(v: GlyphVertex) -> GlyphOut {
    var out: GlyphOut;
    let p = v.position - uniforms.scroll;
    let clip = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.uv = v.uv;
    out.color = v.color;
    out.page = v.position;
    return out;
}

@fragment
fn glyph_fs(in: GlyphOut) -> @location(0) vec4<f32> {
    let texel = textureSample(atlas, atlas_sampler, in.uv);
    let cov = texel.a * in.color.a * clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(texel.rgb, cov);
}
"#;

const IMAGE_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var tex: texture_2d<f32>;
@group(1) @binding(1)
var tex_sampler: sampler;

struct ImageVertex {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct ImageOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) page: vec2<f32>,
    @location(2) color: vec4<f32>,
}

@vertex
fn image_vs(v: ImageVertex) -> ImageOut {
    var out: ImageOut;
    let p = v.position - uniforms.scroll;
    let clip = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.uv = v.uv;
    out.page = v.position;
    out.color = v.color;
    return out;
}

@fragment
fn image_fs(in: ImageOut) -> @location(0) vec4<f32> {
    let texel = textureSample(tex, tex_sampler, in.uv);
    let a = texel.a * in.color.a * clip_coverage(in.page);
    if (a <= 0.0) { discard; }
    return vec4<f32>(texel.rgb, a);
}

// CSS mask tile (2026-12-20): rgb is the element's background
// colour (the vertex colour), alpha is the mask texel's alpha.
@fragment
fn mask_fs(in: ImageOut) -> @location(0) vec4<f32> {
    let texel = textureSample(tex, tex_sampler, in.uv);
    let a = texel.a * in.color.a * clip_coverage(in.page);
    if (a <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, a);
}
"#;

/// Rounded-rect fill (Stage 8 Rec 4): the fragment evaluates the
/// rounded-box SDF of the rect carried per vertex and outputs
/// colour × coverage (1 px AA). The clip SDF applies on top, so a
/// rounded fill inside a rounded clip stays correct.
const ROUNDED_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct RoundedVertex {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) rect: vec4<f32>,
    @location(3) radii_a: vec4<f32>,
    @location(4) radii_b: vec4<f32>,
}

struct RoundedOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) page: vec2<f32>,
    @location(2) rect: vec4<f32>,
    @location(3) radii_a: vec4<f32>,
    @location(4) radii_b: vec4<f32>,
}

@vertex
fn rounded_vs(v: RoundedVertex) -> RoundedOut {
    var out: RoundedOut;
    let p = v.position - uniforms.scroll;
    let ndc = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.color = v.color;
    out.page = v.position;
    out.rect = v.rect;
    out.radii_a = v.radii_a;
    out.radii_b = v.radii_b;
    return out;
}

@fragment
fn rounded_fs(in: RoundedOut) -> @location(0) vec4<f32> {
    let half = in.rect.zw * 0.5;
    let center = in.rect.xy + half;
    let d = rounded_box_sdf(in.page - center, half, in.radii_a.xy, in.radii_a.zw, in.radii_b.xy, in.radii_b.zw);
    let cov = (1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d)) * clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, in.color.a * cov);
}
"#;

/// Borders (Google hunt 2026-11-28): the ring is outer coverage
/// minus inner coverage — the inner rect is the box shrunk by the
/// per-side widths, the inner radii the outer radii shrunk by the
/// adjacent widths (clamped at zero). Same 1px AA smoothstep and
/// clip as the rounded fill; a degenerate inner rect (widths
/// covering the whole box) collapses to a point, so the ring fills
/// the box. Non-solid styles render as a solid ring in v1 — the
/// fragment has no dash patterning.
const BORDER_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct BorderVertex {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) outer: vec4<f32>,
    @location(3) outer_radii_a: vec4<f32>,
    @location(4) outer_radii_b: vec4<f32>,
    @location(5) inner: vec4<f32>,
    @location(6) inner_radii_a: vec4<f32>,
    @location(7) inner_radii_b: vec4<f32>,
}

struct BorderOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) page: vec2<f32>,
    @location(2) outer: vec4<f32>,
    @location(3) outer_radii_a: vec4<f32>,
    @location(4) outer_radii_b: vec4<f32>,
    @location(5) inner: vec4<f32>,
    @location(6) inner_radii_a: vec4<f32>,
    @location(7) inner_radii_b: vec4<f32>,
}

@vertex
fn border_vs(v: BorderVertex) -> BorderOut {
    var out: BorderOut;
    let p = v.position - uniforms.scroll;
    let ndc = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.color = v.color;
    out.page = v.position;
    out.outer = v.outer;
    out.outer_radii_a = v.outer_radii_a;
    out.outer_radii_b = v.outer_radii_b;
    out.inner = v.inner;
    out.inner_radii_a = v.inner_radii_a;
    out.inner_radii_b = v.inner_radii_b;
    return out;
}

@fragment
fn border_fs(in: BorderOut) -> @location(0) vec4<f32> {
    let outer_half = in.outer.zw * 0.5;
    let outer_center = in.outer.xy + outer_half;
    let d_outer = rounded_box_sdf(in.page - outer_center, outer_half, in.outer_radii_a.xy, in.outer_radii_a.zw, in.outer_radii_b.xy, in.outer_radii_b.zw);
    let inner_half = in.inner.zw * 0.5;
    let inner_center = in.inner.xy + inner_half;
    let d_inner = rounded_box_sdf(in.page - inner_center, inner_half, in.inner_radii_a.xy, in.inner_radii_a.zw, in.inner_radii_b.xy, in.inner_radii_b.zw);
    let outer_cov = 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d_outer);
    let inner_cov = 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d_inner);
    let cov = (outer_cov - inner_cov) * clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, in.color.a * cov);
}
"#;

/// Box-shadow (Stage 8 Rec 4): one erf closed-form shader for both
/// blurred and sharp shadows. The blur profile is the 1-D erf
/// profile of the rounded-box SDF — on a straight edge it reduces
/// exactly to the separable erf form (σ = blur/2), and at corners
/// the SDF's level sets round the corner for free, which is the
/// correction the separable form needs a corner loop for. `blur ==
/// 0` takes the sharp branch (the expanded rounded rect itself).
/// An inset shadow inverts the profile against the shape and clips
/// to the padding box.
const SHADOW_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct ShadowVertex {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) shape: vec4<f32>,
    @location(3) shape_radii_a: vec4<f32>,
    @location(4) shape_radii_b: vec4<f32>,
    @location(5) pad: vec4<f32>,
    @location(6) pad_radii_a: vec4<f32>,
    @location(7) pad_radii_b: vec4<f32>,
    @location(8) params: vec2<f32>,
}

struct ShadowOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) page: vec2<f32>,
    @location(2) shape: vec4<f32>,
    @location(3) shape_radii_a: vec4<f32>,
    @location(4) shape_radii_b: vec4<f32>,
    @location(5) pad: vec4<f32>,
    @location(6) pad_radii_a: vec4<f32>,
    @location(7) pad_radii_b: vec4<f32>,
    @location(8) params: vec2<f32>,
}

@vertex
fn shadow_vs(v: ShadowVertex) -> ShadowOut {
    var out: ShadowOut;
    let p = v.position - uniforms.scroll;
    let ndc = vec2<f32>(
        p.x / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - p.y / uniforms.viewport.y * 2.0,
    );
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.color = v.color;
    out.page = v.position;
    out.shape = v.shape;
    out.shape_radii_a = v.shape_radii_a;
    out.shape_radii_b = v.shape_radii_b;
    out.pad = v.pad;
    out.pad_radii_a = v.pad_radii_a;
    out.pad_radii_b = v.pad_radii_b;
    out.params = v.params;
    return out;
}

@fragment
fn shadow_fs(in: ShadowOut) -> @location(0) vec4<f32> {
    let shape_half = in.shape.zw * 0.5;
    let shape_center = in.shape.xy + shape_half;
    let d = rounded_box_sdf(in.page - shape_center, shape_half, in.shape_radii_a.xy, in.shape_radii_a.zw, in.shape_radii_b.xy, in.shape_radii_b.zw);
    let sigma = in.params.x;
    let inset = in.params.y > 0.5;
    var cov: f32;
    if (inset) {
        let pad_half = in.pad.zw * 0.5;
        let pad_center = in.pad.xy + pad_half;
        let d_pad = rounded_box_sdf(in.page - pad_center, pad_half, in.pad_radii_a.xy, in.pad_radii_a.zw, in.pad_radii_b.xy, in.pad_radii_b.zw);
        let pad_cov = 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d_pad);
        if (sigma < 0.01) {
            cov = pad_cov * smoothstep(-uniforms.aa.x, uniforms.aa.x, d);
        } else {
            cov = pad_cov * 0.5 * (1.0 + erf_approx(d / (sigma * 1.41421356)));
        }
    } else {
        if (sigma < 0.01) {
            cov = 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d);
        } else {
            cov = 0.5 * (1.0 - erf_approx(d / (sigma * 1.41421356)));
        }
    }
    cov = cov * clip_coverage(in.page);
    if (cov <= 0.0) { discard; }
    return vec4<f32>(in.color.rgb, in.color.a * cov);
}
"#;

/// Backdrop blur (Record 115): one pass of a separable 1-D
/// Gaussian over a texture, driven by a fullscreen triangle
/// (no vertex buffer). `direction` picks the axis; `sigma` is
/// the blur radius in texels (per MDN the `blur()` radius IS
/// the Gaussian's standard deviation); the kernel covers ±3σ,
/// clamped to 32 taps each side by the CPU (`taps`), with the
/// weights renormalised over the truncated window in-shader.
/// The sampler clamps at the edges, so the blur at the
/// element's border blends with the backdrop just outside it —
/// exactly the spec behaviour (the blur sees the whole
/// backdrop, the composite clips to the border box). Two passes
/// (horizontal then vertical) make the 2-D blur.
const BLUR_WGSL_BODY: &str = r#"
@group(0) @binding(0)
var src_tex: texture_2d<f32>;
@group(0) @binding(1)
var src_sampler: sampler;

struct BlurParams {
    direction: vec2<f32>,
    texel: vec2<f32>,
    sigma: f32,
    taps: u32,
}

@group(0) @binding(2)
var<uniform> blur: BlurParams;

struct BlurOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn blur_vs(@builtin(vertex_index) idx: u32) -> BlurOut {
    var out: BlurOut;
    let xy = vec2<f32>(f32(idx & 1u) * 4.0 - 1.0, f32(idx >> 1u) * 4.0 - 1.0);
    out.pos = vec4<f32>(xy, 0.0, 1.0);
    out.uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);
    return out;
}

@fragment
fn blur_fs(in: BlurOut) -> @location(0) vec4<f32> {
    let two_sigma2 = 2.0 * blur.sigma * blur.sigma;
    var sum = textureSample(src_tex, src_sampler, in.uv);
    var wsum = 1.0;
    for (var i = 1u; i <= 32u; i++) {
        if (i > blur.taps) { break; }
        let fi = f32(i);
        let w = exp(-fi * fi / two_sigma2);
        let off = blur.direction * blur.texel * fi;
        sum += textureSample(src_tex, src_sampler, in.uv + off) * w;
        sum += textureSample(src_tex, src_sampler, in.uv - off) * w;
        wsum += 2.0 * w;
    }
    return sum / wsum;
}
"#;

/// Backdrop composite (Record 115): draws the (blurred)
/// backdrop back into the page texture, clipped to the
/// element's border box with its `border-radius`, then applies
/// the colour filter ops in author order. A fullscreen
/// triangle; `pos` is in page-texture pixels, converted to
/// page coordinates with the shared viewport/scroll uniform
/// (group 0, the same layout as the rect pipeline). The colour
/// math is the CSS filter-effects set, on the stored channel
/// values: brightness scales, contrast pivots on 0.5,
/// grayscale/saturate mix toward/away from luma, hue-rotate
/// and sepia are the spec matrices, invert mixes toward
/// `1 - rgb`, opacity scales alpha. `op_count` caps at 8 — a
/// longer list is truncated at the tail by the CPU.
const COMPOSITE_WGSL_BODY: &str = r#"
@group(0) @binding(1)
var<uniform> clip: ClipUniform;

struct Uniforms {
    viewport: vec2<f32>,
    scroll: vec2<f32>,
    // aa.x: SDF AA half-width in list px (0.5 / display scale,
    // written by prepare_scaled); aa.y: the display scale.
    aa: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var src_tex: texture_2d<f32>;
@group(1) @binding(1)
var src_sampler: sampler;

struct CompositeParams {
    rect: vec4<f32>,
    radii_a: vec4<f32>,
    radii_b: vec4<f32>,
    tex_size: vec2<f32>,
    op_count: u32,
    _pad: u32,
    // `vec4` (kind in `.x`, value in `.y`) — a `vec2` array
    // has stride 8, which Naga rejects in a uniform (same
    // rule as the clip `points` array above).
    ops: array<vec4<f32>, 8>,
}

@group(1) @binding(2)
var<uniform> composite: CompositeParams;

struct CompositeOut {
    @builtin(position) pos: vec4<f32>,
}

@vertex
fn composite_vs(@builtin(vertex_index) idx: u32) -> CompositeOut {
    var out: CompositeOut;
    let xy = vec2<f32>(f32(idx & 1u) * 4.0 - 1.0, f32(idx >> 1u) * 4.0 - 1.0);
    out.pos = vec4<f32>(xy, 0.0, 1.0);
    return out;
}

// One colour op: kind 0 brightness, 1 contrast, 2 grayscale,
// 3 hue-rotate (degrees), 4 invert, 5 opacity, 6 saturate,
// 7 sepia. The matrices are the filter-effects spec's.
fn filter_op(c: vec4<f32>, kind: u32, value: f32) -> vec4<f32> {
    let luma = dot(c.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    if (kind == 0u) {
        return vec4<f32>(c.rgb * value, c.a);
    }
    if (kind == 1u) {
        return vec4<f32>((c.rgb - vec3<f32>(0.5)) * value + vec3<f32>(0.5), c.a);
    }
    if (kind == 2u) {
        return vec4<f32>(mix(c.rgb, vec3<f32>(luma), value), c.a);
    }
    if (kind == 3u) {
        let rad = value * 0.0174532925;
        let co = cos(rad);
        let si = sin(rad);
        let m = mat3x3<f32>(
            vec3<f32>(0.213 + 0.787 * co - 0.213 * si, 0.213 - 0.213 * co + 0.143 * si, 0.213 - 0.213 * co - 0.787 * si),
            vec3<f32>(0.715 - 0.715 * co - 0.715 * si, 0.715 + 0.285 * co + 0.140 * si, 0.715 - 0.715 * co + 0.715 * si),
            vec3<f32>(0.072 - 0.072 * co + 0.928 * si, 0.072 - 0.072 * co - 0.283 * si, 0.072 + 0.928 * co + 0.072 * si),
        );
        return vec4<f32>(m * c.rgb, c.a);
    }
    if (kind == 4u) {
        return vec4<f32>(mix(c.rgb, vec3<f32>(1.0) - c.rgb, value), c.a);
    }
    if (kind == 5u) {
        return vec4<f32>(c.rgb, c.a * value);
    }
    if (kind == 6u) {
        return vec4<f32>(mix(vec3<f32>(luma), c.rgb, value), c.a);
    }
    // Sepia (kind 7, and the fallback for an unknown kind,
    // which the CPU never emits).
    let m = mat3x3<f32>(
        vec3<f32>(0.393, 0.349, 0.272),
        vec3<f32>(0.769, 0.686, 0.534),
        vec3<f32>(0.189, 0.168, 0.131),
    );
    return vec4<f32>(mix(c.rgb, m * c.rgb, value), c.a);
}

@fragment
fn composite_fs(in: CompositeOut) -> @location(0) vec4<f32> {
    // Page-texture pixels -> page coordinates: the texture is
    // exactly the widget, so the scale is its width over the
    // layout viewport width.
    let scale = composite.tex_size.x / uniforms.viewport.x;
    let page = in.pos.xy / scale + uniforms.scroll;
    if (page.x < composite.rect.x || page.y < composite.rect.y ||
        page.x >= composite.rect.x + composite.rect.z ||
        page.y >= composite.rect.y + composite.rect.w) {
        discard;
    }
    let half = composite.rect.zw * 0.5;
    let center = composite.rect.xy + half;
    let d = rounded_box_sdf(page - center, half, composite.radii_a.xy, composite.radii_a.zw, composite.radii_b.xy, composite.radii_b.zw);
    var cov = 1.0 - smoothstep(-uniforms.aa.x, uniforms.aa.x, d);
    cov = cov * clip_coverage(page);
    if (cov <= 0.0) { discard; }
    let uv = in.pos.xy / composite.tex_size;
    var color = textureSample(src_tex, src_sampler, uv);
    for (var i = 0u; i < 8u; i++) {
        if (i >= composite.op_count) { break; }
        let op = composite.ops[i];
        color = filter_op(color, u32(op.x), op.y);
    }
    return vec4<f32>(color.rgb, color.a * cov);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct RectVertex {
    pos: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct GlyphVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct ImageVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    /// Tint/opacity (M6 Phase 2, Rec 6): white at full opacity
    /// normally, with the alpha scaled by the effective group
    /// opacity inside a `PushOpacity` group. The fragment
    /// multiplies it into the texel alpha — the only per-vertex
    /// channel images have, since they carry no colour of their
    /// own. Location 2 in the shader and the pipeline layout.
    color: [f32; 4],
}

/// One rounded-rect fill vertex: the quad position, the colour, and
/// the rect + radii the fragment evaluates the SDF against. The
/// rect/radii repeat per vertex (they are constant per quad); the
/// shader reads them from the varyings.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct RoundedVertex {
    pos: [f32; 2],
    color: [f32; 4],
    rect: [f32; 4],
    radii_a: [f32; 4],
    radii_b: [f32; 4],
}

/// One border vertex: the quad position, the colour, the outer
/// rect + radii (the box's border box) and the inner rect + radii
/// (the box shrunk by the per-side widths). The fragment draws
/// outer coverage minus inner coverage, so the quad is the outer
/// rect and the SDF fields do the ring. 30 floats = 120 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct BorderVertex {
    pos: [f32; 2],
    color: [f32; 4],
    outer: [f32; 4],
    outer_radii_a: [f32; 4],
    outer_radii_b: [f32; 4],
    inner: [f32; 4],
    inner_radii_a: [f32; 4],
    inner_radii_b: [f32; 4],
}

/// One box-shadow vertex: the quad position, the colour, the shadow
/// shape (already expanded by spread and translated by the offset,
/// with radii expanded the same way), the padding box the inset
/// shadow clips to (== the shape's box for outer shadows), and
/// `(sigma, inset)` — σ = blur/2, inset 1.0 for inset shadows.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct ShadowVertex {
    pos: [f32; 2],
    color: [f32; 4],
    shape: [f32; 4],
    shape_radii_a: [f32; 4],
    shape_radii_b: [f32; 4],
    pad: [f32; 4],
    pad_radii_a: [f32; 4],
    pad_radii_b: [f32; 4],
    params: [f32; 2],
}

/// The largest blur the shader loop covers in one pass (Record
/// 115): 32 taps each side. [`backdrop_blur_params`] clamps the
/// tap count here; a wider blur still blurs, just with its
/// Gaussian truncated (the weights renormalise in-shader, so the
/// result stays a smooth blur — only narrower than spec).
const BACKDROP_BLUR_MAX_TAPS: u32 = 32;

/// The most colour ops one composite uniform carries (Record
/// 115): a longer list is truncated at the tail — pathological
/// in practice (Facebook's sampled lists are a single function).
const BACKDROP_MAX_OPS: usize = 8;

/// The blur radius (px) → (σ, taps): per MDN the `blur()`
/// radius IS the Gaussian's standard deviation; the kernel
/// covers ±3σ, clamped to [`BACKDROP_BLUR_MAX_TAPS`] taps each
/// side. Pure — unit-tested below.
fn backdrop_blur_params(radius_px: f32) -> (f32, u32) {
    let sigma = radius_px.max(0.0);
    let taps = (sigma * 3.0).ceil() as u32;
    (sigma, taps.min(BACKDROP_BLUR_MAX_TAPS))
}

/// Split a filter list into its blur and its colour ops
/// (Record 115): the blur radius composes as one Gaussian
/// (σ = √(Σσ²) — Gaussians convolve), and the colour ops keep
/// author order as `(kind, value)` pairs for the composite
/// uniform. The split is exact because every colour op is an
/// affine map on the channel values, so it commutes with the
/// blur (and the page texture the blur reads is opaque — the
/// canvas fill covers the viewport — so alpha plays no part).
/// Kinds: 0 brightness, 1 contrast, 2 grayscale, 3 hue-rotate
/// (degrees), 4 invert, 5 opacity, 6 saturate, 7 sepia. Pure —
/// unit-tested below.
fn backdrop_split_filters(filters: &[FilterFunction]) -> (f32, Vec<[f32; 2]>) {
    let mut sigma_sq = 0.0f32;
    let mut ops: Vec<[f32; 2]> = Vec::new();
    for f in filters {
        let (kind, value) = match f {
            FilterFunction::Blur(l) => {
                // The builder resolved the length to px already;
                // a non-px length here means a caller bug — treat
                // it as 0 rather than guessing a unit.
                let r = match l {
                    pluto_css::CssLength::Px(v) => *v,
                    _ => 0.0,
                };
                sigma_sq += r.max(0.0) * r.max(0.0);
                continue;
            }
            FilterFunction::Brightness(v) => (0.0, *v),
            FilterFunction::Contrast(v) => (1.0, *v),
            FilterFunction::Grayscale(v) => (2.0, *v),
            FilterFunction::HueRotate(v) => (3.0, *v),
            FilterFunction::Invert(v) => (4.0, *v),
            FilterFunction::Opacity(v) => (5.0, *v),
            FilterFunction::Saturate(v) => (6.0, *v),
            FilterFunction::Sepia(v) => (7.0, *v),
        };
        if ops.len() < BACKDROP_MAX_OPS {
            ops.push([kind, value]);
        }
    }
    (sigma_sq.sqrt(), ops)
}

/// The blur uniform, field for field with `BlurParams` in
/// [`BLUR_WGSL_BODY`]: 24 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct BlurParams {
    direction: [f32; 2],
    texel: [f32; 2],
    sigma: f32,
    taps: u32,
}

/// The composite uniform, field for field with
/// `CompositeParams` in [`COMPOSITE_WGSL_BODY`]: 192 bytes.
/// `ops` is `(kind, value)` pairs — see
/// [`backdrop_split_filters`].
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct CompositeParams {
    rect: [f32; 4],
    radii_a: [f32; 4],
    radii_b: [f32; 4],
    tex_size: [f32; 2],
    op_count: u32,
    _pad: u32,
    ops: [[f32; 4]; BACKDROP_MAX_OPS],
}

/// One `DisplayItem::BackdropFilter` after `prepare` (Record
/// 115): the run index it splits at — every run before it is
/// the element's backdrop — the element's border box in page
/// coordinates (already through the box's page transform), its
/// radii, the filter list, and the clip + scissor active at
/// the item.
struct BackdropRun {
    run_index: usize,
    rect: [f32; 4],
    radii: Option<ResolvedCorners>,
    filters: Vec<FilterFunction>,
    clip: usize,
    scissor: Option<[f32; 4]>,
}

/// The cached backdrop targets (Record 115): widget-sized
/// textures, recreated when the widget size changes. The page
/// texture holds the segmented frame; the two temps ping-pong
/// the separable blur. `Rgba8Unorm` (not sRGB): the values the
/// rect shader writes land here unchanged, and the blit copies
/// them to the swapchain target — the same numbers the direct
/// path would have written there. The `Texture` fields are the
/// ownership — only the views are read — so the dead-code lint
/// is silenced on the struct, deliberately.
#[allow(dead_code)]
struct BackdropState {
    width: u32,
    height: u32,
    page_texture: wgpu::Texture,
    page_view: wgpu::TextureView,
    page_bind_group: wgpu::BindGroup,
    temp_a: wgpu::Texture,
    temp_a_view: wgpu::TextureView,
    temp_b: wgpu::Texture,
    temp_b_view: wgpu::TextureView,
}

impl BackdropState {
    fn new(
        device: &wgpu::Device,
        sampler: &wgpu::Sampler,
        atlas_layout: &wgpu::BindGroupLayout,
        width: u32,
        height: u32,
    ) -> Self {
        let mk = |label: &str| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                // COPY_SRC/COPY_DST: the no-blur composite
                // samples a copy of the page texture (see
                // `apply_backdrop` — sampling the page texture
                // while writing it is a same-pass conflict).
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let page_texture = mk("pluto backdrop page texture");
        let page_view = page_texture.create_view(&wgpu::TextureViewDescriptor::default());
        // The blit bind group: the page texture through the
        // atlas (texture + sampler) layout the image pipeline
        // already uses — NOT the backdrop layout, which carries
        // a third (uniform) binding the image pipeline does not
        // declare.
        let page_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto backdrop page bind group"),
            layout: atlas_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&page_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        let temp_a = mk("pluto backdrop blur temp A");
        let temp_a_view = temp_a.create_view(&wgpu::TextureViewDescriptor::default());
        let temp_b = mk("pluto backdrop blur temp B");
        let temp_b_view = temp_b.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            width,
            height,
            page_texture,
            page_view,
            page_bind_group,
            temp_a,
            temp_a_view,
            temp_b,
            temp_b_view,
        }
    }
}

/// One clip slot in the clip uniform: the clip rect plus the four
/// corner radii as two `vec4`s (`(tl.rx, tl.ry, tr.rx, tr.ry)` and
/// `(br.rx, br.ry, bl.rx, bl.ry)`), then the record-113 shape
/// fields — `kind` (0 rounded, 1 polygon, 2 ellipse),
/// `point_count` / `even_odd` for polygons, and the polygon
/// vertices. The WGSL `ClipUniform` is `count: u32` (4 bytes, then
/// 12 bytes of padding to the array's 16-byte alignment) followed
/// by two slots — this struct mirrors that layout exactly (320
/// bytes a slot, 656 bytes for the uniform).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct ClipSlotData {
    rect: [f32; 4],
    radii_a: [f32; 4],
    radii_b: [f32; 4],
    kind: u32,
    point_count: u32,
    even_odd: u32,
    _pad: u32,
    // Record 115 fix (pre-existing record-113 breakage): the
    // points ride as `vec4` (`.xy` used, `.zw` zero) — Naga
    // rejects `array<vec2<f32>, 32>` in a uniform buffer
    // ("array stride 8 is not a multiple of the required
    // alignment 16"), which made EVERY `CLIP_WGSL` shader
    // module fail validation, so `PaintRenderer::new` built no
    // pipelines at all. `ClipTest` keeps `vec2` points (pure
    // geometry); the widening happens in `clip_uniform_data`.
    points: [[f32; 4]; MAX_CLIP_POLYGON_POINTS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct ClipUniformData {
    count: u32,
    _pad: [u32; 3],
    slots: [ClipSlotData; 2],
}

impl ClipUniformData {
    /// No rounded clips: the shader's `clip_coverage` returns 1.
    fn empty() -> Self {
        Self {
            count: 0,
            _pad: [0; 3],
            slots: [ClipSlotData {
                rect: [0.0; 4],
                radii_a: [0.0; 4],
                radii_b: [0.0; 4],
                kind: CLIP_KIND_ROUNDED,
                point_count: 0,
                even_odd: 0,
                _pad: 0,
                points: [[0.0; 4]; MAX_CLIP_POLYGON_POINTS],
            }; 2],
        }
    }
}

/// Clip slot kinds (record 113): 0 = rounded rect (`rect` +
/// radii), 1 = polygon (`points`, `point_count`, `even_odd`),
/// 2 = ellipse (`rect` = `[cx, cy, rx, ry]`).
const CLIP_KIND_ROUNDED: u32 = 0;
const CLIP_KIND_POLYGON: u32 = 1;
const CLIP_KIND_ELLIPSE: u32 = 2;

/// The most polygon vertices one clip slot carries (record
/// 113): a bigger polygon falls back to its bounding-rect clip
/// (the rect is still exact for culling; the per-pixel test just
/// does not run). 32 points × 2 slots fits the uniform at 1168
/// bytes (record 115: the points widened `vec2` → `vec4` for
/// the uniform stride rule — see `ClipSlotData`). This must
/// match the `array<vec4<f32>, 32>` in `CLIP_WGSL` and the
/// `points` array below, field for field.
pub const MAX_CLIP_POLYGON_POINTS: usize = 32;

/// One clip-stack entry while walking the display list: a pushed
/// clip's rect plus its rounded radii and/or `clip-path` shape.
/// `shape` is a `Polygon` or `Ellipse` test only — `Rounded`
/// never appears here (the radii field carries it).
#[derive(Debug, Clone, PartialEq)]
struct ClipEntry {
    rect: [f32; 4],
    radii: Option<ResolvedCorners>,
    shape: Option<ClipTest>,
}

/// One shader-testable clip: a rounded rect, a polygon, or an
/// ellipse. At most two ride the uniform (outermost + innermost,
/// per `clip_stack_effective`). The polygon's vertices are boxed:
/// 32 points is 256 bytes, and an inline array would make this
/// enum (and every `ClipEntry` holding one) dwarf its siblings.
#[derive(Debug, Clone, PartialEq)]
enum ClipTest {
    Rounded {
        rect: [f32; 4],
        radii: ResolvedCorners,
    },
    Polygon {
        points: Box<[[f32; 2]; MAX_CLIP_POLYGON_POINTS]>,
        count: u8,
        even_odd: bool,
    },
    Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
    },
}

/// Lower a resolved `clip-path` shape to a shader test, or `None`
/// when it cannot ride a slot: a `Path` (paint flattens it first,
/// so one here is a bug — the rect still clips), or a polygon
/// past [`MAX_CLIP_POLYGON_POINTS`] (truncating it would change
/// the shape; the bounding rect clips instead).
fn clip_test_from_shape(shape: &ResolvedClipShape) -> Option<ClipTest> {
    match shape {
        ResolvedClipShape::Polygon { points, even_odd } => {
            if points.is_empty() || points.len() > MAX_CLIP_POLYGON_POINTS {
                return None;
            }
            let mut arr = [[0.0; 2]; MAX_CLIP_POLYGON_POINTS];
            arr[..points.len()].copy_from_slice(points);
            Some(ClipTest::Polygon {
                points: Box::new(arr),
                count: points.len() as u8,
                even_odd: *even_odd,
            })
        }
        ResolvedClipShape::Ellipse { cx, cy, rx, ry } => Some(ClipTest::Ellipse {
            cx: *cx,
            cy: *cy,
            rx: *rx,
            ry: *ry,
        }),
        ResolvedClipShape::Path { .. } => None,
    }
}

/// The effective clip of a clip stack, lowered for the renderer
/// (Stage 8 Rec 3, record 113): the intersection of every pushed
/// rect (the scissor), plus the shader-testable clips — the
/// outermost and the innermost test. Deeper nesting keeps those
/// two; the rect intersection stays exact either way. One entry
/// can contribute two tests (its rounded radii and its shape).
fn clip_stack_effective(stack: &[ClipEntry]) -> (Option<[f32; 4]>, Vec<ClipTest>) {
    let mut rect: Option<[f32; 4]> = None;
    for entry in stack {
        rect = Some(match rect {
            Some(current) => intersect_rect(current, entry.rect).unwrap_or([0.0; 4]),
            None => entry.rect,
        });
    }
    let mut tests: Vec<ClipTest> = Vec::new();
    for entry in stack {
        if let Some(radii) = entry.radii {
            tests.push(ClipTest::Rounded {
                rect: entry.rect,
                radii,
            });
        }
        if let Some(shape) = &entry.shape {
            tests.push(shape.clone());
        }
    }
    // Outermost + innermost only: the shader tests at most two slots.
    if tests.len() > 2 {
        let last = tests.pop().expect("non-empty");
        tests.truncate(1);
        tests.push(last);
    }
    (rect, tests)
}

/// Intersect two `[x, y, w, h]` rects, or `None` when they do not
/// overlap (an empty intersection means "skip the draw", never a
/// zero-size scissor).
fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let x = a[0].max(b[0]);
    let y = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    let (w, h) = (x2 - x, y2 - y);
    if w <= 0.0 || h <= 0.0 {
        None
    } else {
        Some([x, y, w, h])
    }
}

/// The Abramowitz & Stegun 7.1.26 erf approximation (|ε| < 1.5e-7),
/// mirroring `erf_approx` in the shadow shader. Public-domain
/// numerical mathematics, implemented from the formula.
pub fn erf_approx(x: f32) -> f32 {
    let sign = if x < 0.0 {
        -1.0
    } else if x > 0.0 {
        1.0
    } else {
        0.0
    };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061_405_4 * t - 1.453_152_1) * t) + 1.421_413_8) * t - 0.284_496_72) * t
            + 0.254_829_6)
            * t
            * (-ax * ax).exp();
    sign * y
}

/// The rounded-box SDF, mirroring `rounded_box_sdf` in the shaders:
/// negative inside, positive outside, zero on the curve. `p` is
/// relative to the box centre, `half` the half-size, `radii` the
/// four corner radii. Exact on the boundary for circular and
/// elliptical corners; the distance is scaled by the smaller radius
/// inside the corner region (the shader's 1 px AA band only needs
/// the sign and the boundary right).
pub fn rounded_box_sdf(p: [f32; 2], half: [f32; 2], radii: ResolvedCorners) -> f32 {
    let ap = [p[0].abs(), p[1].abs()];
    let r = if p[0] < 0.0 {
        if p[1] < 0.0 {
            radii.top_left
        } else {
            radii.bottom_left
        }
    } else if p[1] < 0.0 {
        radii.top_right
    } else {
        radii.bottom_right
    };
    let c = [half[0] - r.0, half[1] - r.1];
    let q = [ap[0] - c[0], ap[1] - c[1]];
    if q[0] <= 0.0 || q[1] <= 0.0 {
        return (ap[0] - half[0]).max(ap[1] - half[1]);
    }
    let s = r.0.min(r.1);
    if s <= 0.0 {
        return (ap[0] - half[0]).max(ap[1] - half[1]);
    }
    (((q[0] / r.0).powi(2) + (q[1] / r.1).powi(2)).sqrt() - 1.0) * s
}

/// The signed distance from `p` to a clip polygon (record 113),
/// mirroring `polygon_sdf` in the shaders: negative inside,
/// positive outside, zero on the edge. The sign comes from the
/// ray-crossing test (`even_odd` counts crossings, otherwise
/// winding); the magnitude is the distance to the nearest edge
/// (the shader's 1px AA band only needs the sign and the boundary
/// right). A polygon with fewer than 3 points encloses no area:
/// every point is outside.
pub fn polygon_clip_sdf(p: [f32; 2], points: &[[f32; 2]], even_odd: bool) -> f32 {
    if points.len() < 3 {
        return 1e9;
    }
    let mut winding: i32 = 0;
    let mut crossings: i32 = 0;
    let mut min_d = 1e9f32;
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        let ab = [b[0] - a[0], b[1] - a[1]];
        let denom = ab[0] * ab[0] + ab[1] * ab[1];
        let t =
            (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / denom.max(1e-12)).clamp(0.0, 1.0);
        let q = [a[0] + ab[0] * t, a[1] + ab[1] * t];
        min_d = min_d.min(((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt());
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let xinters = (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]) + a[0];
            if p[0] < xinters {
                crossings += 1;
                if b[1] > a[1] {
                    winding += 1;
                } else {
                    winding -= 1;
                }
            }
        }
    }
    let inside = if even_odd {
        crossings % 2 == 1
    } else {
        winding != 0
    };
    if inside { -min_d } else { min_d }
}

/// The signed distance from `p` to an ellipse (record 113),
/// mirroring `ellipse_sdf` in the shaders: negative inside,
/// positive outside. A zero radius clips to nothing (the layout
/// rect is already empty there; this is the defensive branch).
pub fn ellipse_clip_sdf(p: [f32; 2], center: [f32; 2], radii: [f32; 2]) -> f32 {
    let rr = [radii[0].max(1e-6), radii[1].max(1e-6)];
    let q = [(p[0] - center[0]) / rr[0], (p[1] - center[1]) / rr[1]];
    ((q[0] * q[0] + q[1] * q[1]).sqrt() - 1.0) * rr[0].min(rr[1])
}

/// The shadow coverage at a page point, mirroring `shadow_fs`: the
/// 1-D erf profile of the shape SDF for outer shadows (σ = blur/2;
/// the sharp branch at blur 0), inverted against the shape and
/// clipped to the padding box for inset shadows. `shape` is the
/// offset/spread-adjusted shape rect with its radii; `pad` is the
/// padding box with its radii (unused for outer shadows).
pub fn shadow_coverage(
    page: [f32; 2],
    shape: [f32; 4],
    shape_radii: ResolvedCorners,
    sigma: f32,
    inset: bool,
    pad: [f32; 4],
    pad_radii: ResolvedCorners,
) -> f32 {
    shadow_coverage_scaled(page, shape, shape_radii, sigma, inset, pad, pad_radii, 1.0)
}

/// [`shadow_coverage`] at a display scale: the sharp-branch
/// AA band is half a device px (`aa_half_width`), mirroring
/// the shader's `uniforms.aa.x`.
#[allow(clippy::too_many_arguments)]
pub fn shadow_coverage_scaled(
    page: [f32; 2],
    shape: [f32; 4],
    shape_radii: ResolvedCorners,
    sigma: f32,
    inset: bool,
    pad: [f32; 4],
    pad_radii: ResolvedCorners,
    scale: f32,
) -> f32 {
    let aa = aa_half_width(scale);
    const SQRT_2: f32 = std::f32::consts::SQRT_2;
    let smoothstep = |edge0: f32, edge1: f32, x: f32| {
        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let shape_half = [shape[2] * 0.5, shape[3] * 0.5];
    let shape_center = [shape[0] + shape_half[0], shape[1] + shape_half[1]];
    let d = rounded_box_sdf(
        [page[0] - shape_center[0], page[1] - shape_center[1]],
        shape_half,
        shape_radii,
    );
    if inset {
        let pad_half = [pad[2] * 0.5, pad[3] * 0.5];
        let pad_center = [pad[0] + pad_half[0], pad[1] + pad_half[1]];
        let d_pad = rounded_box_sdf(
            [page[0] - pad_center[0], page[1] - pad_center[1]],
            pad_half,
            pad_radii,
        );
        let pad_cov = 1.0 - smoothstep(-aa, aa, d_pad);
        if sigma < 0.01 {
            pad_cov * smoothstep(-aa, aa, d)
        } else {
            pad_cov * 0.5 * (1.0 + erf_approx(d / (sigma * SQRT_2)))
        }
    } else if sigma < 0.01 {
        1.0 - smoothstep(-0.5, 0.5, d)
    } else {
        0.5 * (1.0 - erf_approx(d / (sigma * SQRT_2)))
    }
}

/// Six vertices (two triangles) for one rounded rect, with the rect
/// + radii carried per vertex. Pure: unit-tested.
fn rounded_vertices_for(
    item: &DisplayItem,
    transform: &Affine,
    opacity: f32,
) -> Vec<RoundedVertex> {
    let DisplayItem::RoundedRect {
        x,
        y,
        width,
        height,
        radii,
        color,
    } = item
    else {
        return Vec::new();
    };
    let (x0, y0, x1, y1) = (*x, *y, x + width, y + height);
    // The SDF fields are evaluated in page space: the rect is the
    // AABB of the transformed rect and the radii are scaled by the
    // transform's per-axis stretch — exact for translate/scale,
    // an over-approximation for rotate/skew (the quad itself is
    // the exact transformed corners, so the fragment only ever
    // runs inside the true shape). The colour rides the group
    // opacity (M6 Phase 2, Rec 6).
    let rect = transform_rect([*x, *y, *width, *height], transform);
    let scaled = scale_radii(*radii, transform);
    let radii_a = [
        scaled.top_left.0,
        scaled.top_left.1,
        scaled.top_right.0,
        scaled.top_right.1,
    ];
    let radii_b = [
        scaled.bottom_right.0,
        scaled.bottom_right.1,
        scaled.bottom_left.0,
        scaled.bottom_left.1,
    ];
    let c = dim(*color, opacity);
    let quad = |pos: [f32; 2]| RoundedVertex {
        pos: xform(pos, transform),
        color: c,
        rect,
        radii_a,
        radii_b,
    };
    vec![
        quad([x0, y0]),
        quad([x1, y0]),
        quad([x0, y1]),
        quad([x1, y0]),
        quad([x1, y1]),
        quad([x0, y1]),
    ]
}

/// The six vertices of a border ring: the outer rect's quad, with
/// the outer rect + radii and the inner rect + radii riding per
/// vertex. The inner rect is the box shrunk by the per-side widths
/// (top, right, bottom, left); each inner radius is the outer
/// radius shrunk by its two adjacent widths, clamped at zero. A
/// degenerate inner rect (widths covering the whole box) collapses
/// to a zero-area rect at the box origin, so the ring fills the
/// box. Transform handling mirrors `rounded_vertices_for`.
fn border_vertices_for(item: &DisplayItem, transform: &Affine, opacity: f32) -> Vec<BorderVertex> {
    let DisplayItem::Border {
        x,
        y,
        width,
        height,
        widths,
        radii,
        color,
    } = item
    else {
        return Vec::new();
    };
    let (x0, y0, x1, y1) = (*x, *y, x + width, y + height);
    let outer = transform_rect([*x, *y, *width, *height], transform);
    let scaled = scale_radii(*radii, transform);
    let outer_radii_a = [
        scaled.top_left.0,
        scaled.top_left.1,
        scaled.top_right.0,
        scaled.top_right.1,
    ];
    let outer_radii_b = [
        scaled.bottom_right.0,
        scaled.bottom_right.1,
        scaled.bottom_left.0,
        scaled.bottom_left.1,
    ];
    // Widths scale with the transform's per-axis stretch (the same
    // approximation the radii use — see `scale_radii`); a zero
    // width stays zero.
    let sx = (transform.a * transform.a + transform.b * transform.b).sqrt();
    let sy = (transform.c * transform.c + transform.d * transform.d).sqrt();
    let (wt, wr, wb, wl) = (
        widths[0] * sy,
        widths[1] * sx,
        widths[2] * sy,
        widths[3] * sx,
    );
    let inner_local = [
        x + wl,
        y + wt,
        (width - wl - wr).max(0.0),
        (height - wt - wb).max(0.0),
    ];
    let (inner, inner_radii_a, inner_radii_b) = if inner_local[2] <= 0.0 || inner_local[3] <= 0.0 {
        // Degenerate: the ring fills the box.
        (
            transform_rect([*x, *y, 0.0, 0.0], transform),
            [0.0; 4],
            [0.0; 4],
        )
    } else {
        let shrink = |r: (f32, f32), dw: f32, dh: f32| ((r.0 - dw).max(0.0), (r.1 - dh).max(0.0));
        let inner_radii = ResolvedCorners {
            top_left: shrink(radii.top_left, wl, wt),
            top_right: shrink(radii.top_right, wr, wt),
            bottom_right: shrink(radii.bottom_right, wr, wb),
            bottom_left: shrink(radii.bottom_left, wl, wb),
        };
        let scaled_inner = scale_radii(inner_radii, transform);
        (
            transform_rect(inner_local, transform),
            [
                scaled_inner.top_left.0,
                scaled_inner.top_left.1,
                scaled_inner.top_right.0,
                scaled_inner.top_right.1,
            ],
            [
                scaled_inner.bottom_right.0,
                scaled_inner.bottom_right.1,
                scaled_inner.bottom_left.0,
                scaled_inner.bottom_left.1,
            ],
        )
    };
    let c = dim(*color, opacity);
    let quad = |pos: [f32; 2]| BorderVertex {
        pos: xform(pos, transform),
        color: c,
        outer,
        outer_radii_a,
        outer_radii_b,
        inner,
        inner_radii_a,
        inner_radii_b,
    };
    vec![
        quad([x0, y0]),
        quad([x1, y0]),
        quad([x0, y1]),
        quad([x1, y0]),
        quad([x1, y1]),
        quad([x0, y1]),
    ]
}

/// The quad a shadow item draws, plus the shape + padding box the
/// fragment evaluates against. Outer shadows cover the shape (the
/// box expanded by spread, translated by the offset) inflated by
/// (quad, shape, shape radii, pad, pad radii) of a shadow.
type ShadowGeometry = (
    [f32; 4],
    [f32; 4],
    ResolvedCorners,
    [f32; 4],
    ResolvedCorners,
);

/// `~3σ` of blur falloff; inset shadows cover exactly the padding
/// box. Pure: unit-tested.
fn shadow_geometry(item: &DisplayItem) -> Option<ShadowGeometry> {
    let DisplayItem::BoxShadow {
        x,
        y,
        width,
        height,
        radii,
        offset_x,
        offset_y,
        blur,
        spread,
        inset,
        ..
    } = item
    else {
        return None;
    };
    let pad = [*x, *y, *width, *height];
    if *inset {
        // The hole shrinks by spread (a positive spread makes an
        // inset shadow cover more of the interior); radii shrink
        // the same way, clamped at zero.
        let shape = [
            x + spread,
            y + spread,
            (width - 2.0 * spread).max(0.0),
            (height - 2.0 * spread).max(0.0),
        ];
        let shape = [shape[0] + offset_x, shape[1] + offset_y, shape[2], shape[3]];
        let shrink = |r: (f32, f32)| ((r.0 - spread).max(0.0), (r.1 - spread).max(0.0));
        let shape_radii = ResolvedCorners {
            top_left: shrink(radii.top_left),
            top_right: shrink(radii.top_right),
            bottom_right: shrink(radii.bottom_right),
            bottom_left: shrink(radii.bottom_left),
        };
        Some((pad, shape, shape_radii, pad, *radii))
    } else {
        let shape = [
            x + offset_x - spread,
            y + offset_y - spread,
            width + 2.0 * spread,
            height + 2.0 * spread,
        ];
        let shape_radii = radii.expanded_by(*spread);
        let falloff = 3.0 * (*blur / 2.0) + 1.0;
        let quad = [
            shape[0] - falloff,
            shape[1] - falloff,
            shape[2] + 2.0 * falloff,
            shape[3] + 2.0 * falloff,
        ];
        Some((quad, shape, shape_radii, pad, *radii))
    }
}

/// Six vertices (two triangles) for one shadow item. Pure:
/// unit-tested. The SDF fields are evaluated in page space, so
/// the shape and the padding box become the AABBs of their
/// transformed rects and their radii are scaled by the
/// transform's per-axis stretch — exact for translate/scale, an
/// over-approximation for rotate/skew (the quad itself is the
/// exact transformed corners, so the fragment only ever runs
/// inside the true shape). The colour rides the group opacity
/// (M6 Phase 2, Rec 6).
fn shadow_vertices_for(item: &DisplayItem, transform: &Affine, opacity: f32) -> Vec<ShadowVertex> {
    let DisplayItem::BoxShadow {
        color, blur, inset, ..
    } = item
    else {
        return Vec::new();
    };
    let Some((quad, shape, shape_radii, pad, pad_radii)) = shadow_geometry(item) else {
        return Vec::new();
    };
    let (x0, y0, x1, y1) = (quad[0], quad[1], quad[0] + quad[2], quad[1] + quad[3]);
    let shape = transform_rect(shape, transform);
    let pad = transform_rect(pad, transform);
    let shape_radii = scale_radii(shape_radii, transform);
    let pad_radii = scale_radii(pad_radii, transform);
    let shape_radii_a = [
        shape_radii.top_left.0,
        shape_radii.top_left.1,
        shape_radii.top_right.0,
        shape_radii.top_right.1,
    ];
    let shape_radii_b = [
        shape_radii.bottom_right.0,
        shape_radii.bottom_right.1,
        shape_radii.bottom_left.0,
        shape_radii.bottom_left.1,
    ];
    let pad_radii_a = [
        pad_radii.top_left.0,
        pad_radii.top_left.1,
        pad_radii.top_right.0,
        pad_radii.top_right.1,
    ];
    let pad_radii_b = [
        pad_radii.bottom_right.0,
        pad_radii.bottom_right.1,
        pad_radii.bottom_left.0,
        pad_radii.bottom_left.1,
    ];
    let c = dim(*color, opacity);
    let params = [*blur / 2.0, if *inset { 1.0 } else { 0.0 }];
    let quad_v = |pos: [f32; 2]| ShadowVertex {
        pos: xform(pos, transform),
        color: c,
        shape,
        shape_radii_a,
        shape_radii_b,
        pad,
        pad_radii_a,
        pad_radii_b,
        params,
    };
    vec![
        quad_v([x0, y0]),
        quad_v([x1, y0]),
        quad_v([x0, y1]),
        quad_v([x1, y0]),
        quad_v([x1, y1]),
        quad_v([x0, y1]),
    ]
}

/// One pipeline kind a draw run uses. Runs are walked in list
/// order in `render`, so paint order across pipelines is
/// preserved (a shadow draws before its box, a glyph after the
/// rect beneath it) while maximal runs sharing a pipeline, a clip
/// bind group, and a scissor rect batch into one draw call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Rect,
    /// Tessellated vector triangles (Stage 15, M7 Phase 2, Rec 4):
    /// `DisplayItem::VectorPath`, drawn by the vector pipeline
    /// (same vertex layout and group-0-only bind groups as Rect).
    Vector,
    Glyph,
    /// Colour glyphs (emoji): same vertex layout as `Glyph`, but
    /// the colour-glyph pipeline sampling the colour atlas.
    ColourGlyph,
    Image,
    /// CSS mask tiles: same vertex layout/buffer as `Image`, the
    /// mask fragment (colour × texel alpha).
    MaskImage,
    Rounded,
    Shadow,
    /// Border rings: outer coverage minus inner coverage.
    Border,
}

/// One maximal run of the display list: same pipeline, same clip
/// bind group, same scissor rect, contiguous vertices in that
/// pipeline's buffer. `scissor` is in page space (the effective
/// rect clip intersected with the viewport and the list damage);
/// `render` converts it to target pixels. `None` means the whole
/// widget. `image_bind_group` is set for `Image` runs only (one
/// per item — each image has its own texture).
struct DrawRun {
    kind: RunKind,
    clip: usize,
    scissor: Option<[f32; 4]>,
    first_vertex: u32,
    vertex_count: u32,
    image_bind_group: Option<wgpu::BindGroup>,
}

/// Build the clip uniform for the effective tests of a clip stack
/// (outermost + innermost, per `clip_stack_effective`). The slot
/// packing mirrors the WGSL `ClipSlot` and the
/// `rounded_vertices_for` packing: `radii_a` is (tl, tr),
/// `radii_b` is (br, bl). A polygon's `rect` is unused (the
/// shader reads `points`); an ellipse's `rect` is `[cx, cy, rx,
/// ry]`.
fn clip_uniform_data(tests: &[ClipTest]) -> ClipUniformData {
    let mut data = ClipUniformData::empty();
    data.count = tests.len() as u32;
    for (i, test) in tests.iter().enumerate() {
        data.slots[i] = match test {
            ClipTest::Rounded { rect, radii } => ClipSlotData {
                rect: *rect,
                radii_a: [
                    radii.top_left.0,
                    radii.top_left.1,
                    radii.top_right.0,
                    radii.top_right.1,
                ],
                radii_b: [
                    radii.bottom_right.0,
                    radii.bottom_right.1,
                    radii.bottom_left.0,
                    radii.bottom_left.1,
                ],
                kind: CLIP_KIND_ROUNDED,
                point_count: 0,
                even_odd: 0,
                _pad: 0,
                points: [[0.0; 4]; MAX_CLIP_POLYGON_POINTS],
            },
            ClipTest::Polygon {
                points,
                count,
                even_odd,
            } => {
                // Widen `vec2` points to `vec4` (`.zw` zero) —
                // the uniform stride rule (see `ClipSlotData`).
                let mut widened = [[0.0f32; 4]; MAX_CLIP_POLYGON_POINTS];
                for (i, p) in points.iter().enumerate() {
                    widened[i] = [p[0], p[1], 0.0, 0.0];
                }
                ClipSlotData {
                    rect: [0.0; 4],
                    radii_a: [0.0; 4],
                    radii_b: [0.0; 4],
                    kind: CLIP_KIND_POLYGON,
                    point_count: *count as u32,
                    even_odd: *even_odd as u32,
                    _pad: 0,
                    points: widened,
                }
            }
            ClipTest::Ellipse { cx, cy, rx, ry } => ClipSlotData {
                rect: [*cx, *cy, *rx, *ry],
                radii_a: [0.0; 4],
                radii_b: [0.0; 4],
                kind: CLIP_KIND_ELLIPSE,
                point_count: 0,
                even_odd: 0,
                _pad: 0,
                points: [[0.0; 4]; MAX_CLIP_POLYGON_POINTS],
            },
        };
    }
    data
}

/// Convert a page-space scissor rect to target pixels, or `None`
/// when it covers nothing of the widget (the run is skipped, never
/// drawn with a zero-size scissor). `scroll` is the page offset
/// the vertex shaders subtract; `widget` is the widget's rect in
/// target pixels; `scale` is target px per page px.
fn scissor_physical(
    rect: [f32; 4],
    scroll: (f32, f32),
    widget: (u32, u32, u32, u32),
    scale: f32,
) -> Option<(u32, u32, u32, u32)> {
    let (wx, wy, ww, wh) = (
        widget.0 as f32,
        widget.1 as f32,
        widget.2 as f32,
        widget.3 as f32,
    );
    let x0 = ((rect[0] - scroll.0) * scale + wx).floor().max(wx);
    let y0 = ((rect[1] - scroll.1) * scale + wy).floor().max(wy);
    let x1 = ((rect[0] + rect[2] - scroll.0) * scale + wx)
        .ceil()
        .min(wx + ww);
    let y1 = ((rect[1] + rect[3] - scroll.1) * scale + wy)
        .ceil()
        .min(wy + wh);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }
}

/// True when `bounds` (`[x, y, w, h]`, page space) is at least
/// partly inside both the visible page region (`visible`, page
/// space, `[scroll.x, scroll.y, vw, vh]`) and the run's
/// page-space scissor (`clip`, `None` = no rect clip). A
/// zero-area bounds never counts as visible.
fn bounds_visible(bounds: [f32; 4], clip: Option<[f32; 4]>, visible: [f32; 4]) -> bool {
    if bounds[2] <= 0.0 || bounds[3] <= 0.0 {
        return false;
    }
    let mut x0 = bounds[0].max(visible[0]);
    let mut y0 = bounds[1].max(visible[1]);
    let mut x1 = (bounds[0] + bounds[2]).min(visible[0] + visible[2]);
    let mut y1 = (bounds[1] + bounds[3]).min(visible[1] + visible[3]);
    if let Some(c) = clip {
        x0 = x0.max(c[0]);
        y0 = y0.max(c[1]);
        x1 = x1.min(c[0] + c[2]);
        y1 = y1.min(c[1] + c[3]);
    }
    x1 > x0 && y1 > y0
}

/// Extend the last run when the new vertices continue it (same
/// kind, clip, and scissor, contiguous in the same buffer), or
/// start a new run. Image runs never merge: each carries its own
/// texture bind group.
/// Append `count` vertices of `kind` to the run list, merging
/// into the last run when it is the same kind/clip/scissor and the
/// vertices are contiguous — UNLESS `merge_barrier` is set, in
/// which case a fresh run is always pushed and the barrier is
/// consumed. Record 115 sets the barrier at every backdrop item:
/// without it the first draw after the item would merge into
/// the run before the split, and the backdrop capture would
/// swallow content that paints after the element (the
/// negative-`z-index` child probe caught this — the child
/// blurred into the backdrop instead of painting over it).
#[allow(clippy::too_many_arguments)] // one arg per run field; the
// barrier (record 115) is the 8th — a struct would churn 8 call
// sites for no readability gain.
fn extend_run(
    runs: &mut Vec<DrawRun>,
    kind: RunKind,
    clip: usize,
    scissor: Option<[f32; 4]>,
    first_vertex: u32,
    count: u32,
    image_bind_group: Option<wgpu::BindGroup>,
    merge_barrier: &mut bool,
) {
    if count == 0 {
        return;
    }
    let barrier = std::mem::replace(merge_barrier, false);
    if !barrier
        && let Some(last) = runs.last_mut()
        && last.kind == kind
        && last.clip == clip
        && last.scissor == scissor
        && last.image_bind_group.is_none()
        && image_bind_group.is_none()
        && last.first_vertex + last.vertex_count == first_vertex
    {
        last.vertex_count += count;
        return;
    }
    runs.push(DrawRun {
        kind,
        clip,
        scissor,
        first_vertex,
        vertex_count: count,
        image_bind_group,
    });
}

/// Upload a vertex buffer, or `None` when there is nothing to draw
/// (an empty buffer would still be a valid draw of zero vertices,
/// but skipping it keeps `render` from binding a buffer for a run
/// that cannot exist).
fn make_buffer<T: bytemuck::Pod>(
    device: &wgpu::Device,
    label: &str,
    vertices: &[T],
) -> Option<wgpu::Buffer> {
    if vertices.is_empty() {
        None
    } else {
        Some(
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }),
        )
    }
}

/// One uploaded image/blob texture, cached by resource id: the
/// texture itself (kept so a dirty frame re-upload can write into
/// it) plus one bind group per mip level, each viewing only that
/// level — the draw picks the level for its scale (Rec 12).
struct CachedImage {
    texture: wgpu::Texture,
    bind_groups: Vec<wgpu::BindGroup>,
}

/// One packed rect in an atlas texture: top-left corner plus size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Which atlas a glyph lives in (Stage 8 Rec 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtlasKind {
    Mask,
    Colour,
}

/// Which atlas a Swash glyph image belongs in: alpha masks go to
/// the R8 mask atlas, RGBA colour glyphs (emoji) to the second
/// `Rgba8UnormSrgb` atlas, subpixel masks to neither — their data
/// is RGB per pixel, not a plain alpha mask, so they are skipped
/// (and counted) rather than drawn wrong.
pub fn atlas_kind_for(content: SwashContent) -> Option<AtlasKind> {
    match content {
        SwashContent::Mask => Some(AtlasKind::Mask),
        SwashContent::Color => Some(AtlasKind::Colour),
        SwashContent::SubpixelMask => None,
    }
}

/// One atlas entry: where the glyph sits, and the generation it
/// was last used in (the LRU key).
#[derive(Debug, Clone, Copy)]
struct AtlasEntry {
    rect: AtlasRect,
    last_used: u64,
}

/// A glyph atlas (Stage 8 Rec 11): a guillotine free-rectangle
/// packer with generation-stamped LRU eviction. The texture behind
/// it is allocated at [`ATLAS_TEXTURE_SIZE`] up front; `size` is
/// the packer's *logical* bound, starting at 1024 and growing to
/// 2048 before anything is evicted. Growth only adds free strips
/// for the new area, so already-packed glyphs keep their rects and
/// their uploads. Eviction removes the least-recently-used glyph
/// that is not in use by the current frame and returns its block
/// to the free list (merged with neighbours); a glyph that cannot
/// be allocated even after evicting everything evictable is
/// skipped by the caller, never a frame failure.
///
/// Blocks carry 1 px of padding on the right and bottom so
/// filtering never bleeds a neighbour; the padding is part of the
/// block the free list tracks, so evicted blocks merge exactly.
#[derive(Debug)]
pub struct GlyphAtlas {
    size: u32,
    max_size: u32,
    free: Vec<AtlasRect>,
    map: HashMap<cosmic_text::CacheKey, AtlasEntry>,
    generation: u64,
    in_use: HashSet<cosmic_text::CacheKey>,
    evictions: u64,
    growths: u32,
}

impl GlyphAtlas {
    pub fn new() -> Self {
        Self::with_size(ATLAS_INITIAL_SIZE, ATLAS_MAX_SIZE)
    }

    /// An atlas with an explicit logical size and maximum (tests
    /// use small sizes to force growth/eviction cheaply).
    pub fn with_size(size: u32, max_size: u32) -> Self {
        let size = size.max(1).min(max_size.max(1));
        Self {
            size,
            max_size: max_size.max(size),
            free: vec![AtlasRect {
                x: 0,
                y: 0,
                w: size,
                h: size,
            }],
            map: HashMap::new(),
            generation: 0,
            in_use: HashSet::new(),
            evictions: 0,
            growths: 0,
        }
    }

    /// The packer's current logical size (1024 before growth,
    /// 2048 after).
    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains(&self, key: &cosmic_text::CacheKey) -> bool {
        self.map.contains_key(key)
    }

    pub fn rect_for(&self, key: &cosmic_text::CacheKey) -> Option<AtlasRect> {
        self.map.get(key).map(|entry| entry.rect)
    }

    /// Glyphs evicted so far, and times the atlas grew.
    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    pub fn growths(&self) -> u32 {
        self.growths
    }

    /// Start a frame: the generation advances (the LRU clock) and
    /// the in-use set clears. Every glyph allocated this frame is
    /// in use until the next `begin_frame`, so eviction can never
    /// pull a glyph out from under a frame being built.
    pub fn begin_frame(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_use.clear();
    }

    /// Allocate (or find) `w`×`h` for `key`. A hit refreshes the
    /// glyph's generation and marks it in use. A miss packs a new
    /// block, growing 1024→2048 first when the atlas is full, and
    /// evicting least-recently-used glyphs only when growth cannot
    /// help. Returns `None` when the glyph is larger than the
    /// maximum atlas, has a zero dimension, or no evictable glyph
    /// remains.
    pub fn allocate(&mut self, key: cosmic_text::CacheKey, w: u32, h: u32) -> Option<AtlasRect> {
        if w == 0 || h == 0 || w > self.max_size || h > self.max_size {
            return None;
        }
        if let Some(entry) = self.map.get_mut(&key) {
            entry.last_used = self.generation;
            self.in_use.insert(key);
            return Some(entry.rect);
        }
        // The block carries 1 px of padding (except at the atlas
        // edge, where there is nothing to bleed into).
        let bw = if w < self.size { w + 1 } else { w };
        let bh = if h < self.size { h + 1 } else { h };
        if let Some(rect) = self.try_allocate(bw, bh) {
            let rect = AtlasRect { w, h, ..rect };
            self.map.insert(
                key,
                AtlasEntry {
                    rect,
                    last_used: self.generation,
                },
            );
            self.in_use.insert(key);
            return Some(rect);
        }
        if self.size < self.max_size {
            self.grow();
            if let Some(rect) = self.try_allocate(bw, bh) {
                let rect = AtlasRect { w, h, ..rect };
                self.map.insert(
                    key,
                    AtlasEntry {
                        rect,
                        last_used: self.generation,
                    },
                );
                self.in_use.insert(key);
                return Some(rect);
            }
        }
        // Evict least-recently-used glyphs, one at a time, until
        // the new block fits or nothing evictable remains.
        loop {
            self.evict_one()?;
            if let Some(rect) = self.try_allocate(bw, bh) {
                let rect = AtlasRect { w, h, ..rect };
                self.map.insert(
                    key,
                    AtlasEntry {
                        rect,
                        last_used: self.generation,
                    },
                );
                self.in_use.insert(key);
                return Some(rect);
            }
        }
    }

    /// Best-fit free block for a `bw`×`bh` block (smallest area
    /// that fits, then lowest, then leftmost, so packing is
    /// deterministic): carve it out of the free rect, returning
    /// the right strip and the bottom strip to the free list.
    fn try_allocate(&mut self, bw: u32, bh: u32) -> Option<AtlasRect> {
        let mut best: Option<(usize, u32)> = None; // (index, area)
        for (i, free) in self.free.iter().enumerate() {
            if free.w >= bw && free.h >= bh {
                let area = free.w * free.h;
                let better = match best {
                    None => true,
                    Some((bi, ba)) => {
                        area < ba
                            || (area == ba && (free.y, free.x) < (self.free[bi].y, self.free[bi].x))
                    }
                };
                if better {
                    best = Some((i, area));
                }
            }
        }
        let (i, _) = best?;
        let free = self.free.remove(i);
        if free.w > bw {
            self.free.push(AtlasRect {
                x: free.x + bw,
                y: free.y,
                w: free.w - bw,
                h: bh,
            });
        }
        if free.h > bh {
            self.free.push(AtlasRect {
                x: free.x,
                y: free.y + bh,
                w: free.w,
                h: free.h - bh,
            });
        }
        Some(AtlasRect {
            x: free.x,
            y: free.y,
            w: bw,
            h: bh,
        })
    }

    /// Double the logical size (1024→2048) and add the new area
    /// as free strips; packed glyphs are untouched. The strips
    /// merge with the existing free area, so a glyph as large as
    /// the new atlas can still pack into one rect.
    fn grow(&mut self) {
        let old = self.size;
        self.size = (self.size * 2).min(self.max_size);
        if self.size > old {
            self.free.push(AtlasRect {
                x: old,
                y: 0,
                w: self.size - old,
                h: old,
            });
            self.free.push(AtlasRect {
                x: 0,
                y: old,
                w: self.size,
                h: self.size - old,
            });
            self.merge_free();
            self.growths += 1;
        }
    }

    /// Evict the least-recently-used glyph that is not in use this
    /// frame, returning its block to the free list. Returns `None`
    /// when every cached glyph is in use (or the atlas is empty).
    fn evict_one(&mut self) -> Option<cosmic_text::CacheKey> {
        let mut victim: Option<(cosmic_text::CacheKey, u64)> = None;
        for (key, entry) in &self.map {
            if self.in_use.contains(key) {
                continue;
            }
            let better = match victim {
                None => true,
                Some((_, lu)) => entry.last_used < lu,
            };
            if better {
                victim = Some((*key, entry.last_used));
            }
        }
        let (key, _) = victim?;
        let entry = self.map.remove(&key).expect("victim was in the map");
        // The freed block includes the padding, so it merges
        // exactly with its neighbours.
        let bw = if entry.rect.w < self.size {
            entry.rect.w + 1
        } else {
            entry.rect.w
        };
        let bh = if entry.rect.h < self.size {
            entry.rect.h + 1
        } else {
            entry.rect.h
        };
        self.free.push(AtlasRect {
            x: entry.rect.x,
            y: entry.rect.y,
            w: bw,
            h: bh,
        });
        self.merge_free();
        self.evictions += 1;
        Some(key)
    }

    /// Merge adjacent free rects (same height, touching in x; or
    /// same width, touching in y) so evicted blocks recombine into
    /// usable space instead of fragmenting.
    fn merge_free(&mut self) {
        loop {
            let mut merged = false;
            'outer: for i in 0..self.free.len() {
                for j in (i + 1)..self.free.len() {
                    let (a, b) = (self.free[i], self.free[j]);
                    let merged_rect = if a.y == b.y && a.h == b.h && a.x + a.w == b.x {
                        Some(AtlasRect {
                            x: a.x,
                            y: a.y,
                            w: a.w + b.w,
                            h: a.h,
                        })
                    } else if b.y == a.y && b.h == a.h && b.x + b.w == a.x {
                        Some(AtlasRect {
                            x: b.x,
                            y: b.y,
                            w: b.w + a.w,
                            h: b.h,
                        })
                    } else if a.x == b.x && a.w == b.w && a.y + a.h == b.y {
                        Some(AtlasRect {
                            x: a.x,
                            y: a.y,
                            w: a.w,
                            h: a.h + b.h,
                        })
                    } else if b.x == a.x && b.w == a.w && b.y + b.h == a.y {
                        Some(AtlasRect {
                            x: b.x,
                            y: b.y,
                            w: b.w,
                            h: b.h + a.h,
                        })
                    } else {
                        None
                    };
                    if let Some(rect) = merged_rect {
                        self.free.remove(j);
                        self.free[i] = rect;
                        merged = true;
                        break 'outer;
                    }
                }
            }
            if !merged {
                break;
            }
        }
    }
}

impl Default for GlyphAtlas {
    fn default() -> Self {
        Self::new()
    }
}

/// One entry of the renderer's GPU image cache (Stage 8 Rec 12):
/// the mip-chain bytes it holds, how many levels were uploaded,
/// the generation it was last drawn in, whether its current frame
/// is waiting to be re-uploaded, and how many frame advances it
/// has taken. Pure bookkeeping — the wgpu handles live in the
/// renderer's separate map, so this is unit-tested without a device.
#[derive(Debug, Clone, Copy)]
struct ImageEntryMeta {
    bytes: usize,
    mip_levels: u32,
    /// Uploaded texture dimensions: a resource id reused at a
    /// different size (deterministic canvas/video/svg blob ids
    /// across pages/tabs) must re-upload, not sample the old
    /// texture at the new size (black/wrong blocks).
    dimensions: (u32, u32),
    last_used: u64,
    dirty: bool,
    frames_advanced: u32,
}

/// Byte-capped LRU bookkeeping for uploaded image textures (Stage 8
/// Rec 12): the cap is [`IMAGE_CACHE_BYTE_CAP`] (64 MiB), eviction
/// is least-recently-used and never evicts a texture drawn this
/// frame, and a frame advance dirties only its own entry.
///
/// Stage 16 (M8 Phase 2, Rec 5) eviction policy: video-frame
/// textures are the preferred victims — a 4K frame is ~33 MiB,
/// half the 64 MiB cap, and a frame is re-uploadable on the next
/// presented frame anyway, while a page image evicted wholesale
/// has to be re-decoded and re-uploaded. So each eviction round
/// takes the least-recently-used video Blob first; only when no
/// video texture is evictable does it fall back to the oldest
/// texture of any kind. The `in_use` guard still applies to both.
#[derive(Debug, Default)]
struct ImageTextureCache {
    entries: HashMap<ResourceId, ImageEntryMeta>,
    bytes_used: usize,
    generation: u64,
    in_use: HashSet<ResourceId>,
    evictions: u64,
}

impl ImageTextureCache {
    fn new() -> Self {
        Self::default()
    }

    fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    fn evictions(&self) -> u64 {
        self.evictions
    }

    fn contains(&self, id: ResourceId) -> bool {
        self.entries.contains_key(&id)
    }

    fn dimensions(&self, id: ResourceId) -> Option<(u32, u32)> {
        self.entries.get(&id).map(|entry| entry.dimensions)
    }

    fn set_dimensions(&mut self, id: ResourceId, dimensions: (u32, u32)) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.dimensions = dimensions;
        }
    }

    fn mip_levels(&self, id: ResourceId) -> Option<u32> {
        self.entries.get(&id).map(|entry| entry.mip_levels)
    }

    /// Start a frame: the generation advances and the in-use set
    /// clears, so eviction can never pull a texture out from under
    /// a frame being built.
    fn begin_frame(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_use.clear();
    }

    /// Record a freshly uploaded texture (or a re-upload, which
    /// keeps the same id and replaces the byte count).
    fn register(&mut self, id: ResourceId, bytes: usize, mip_levels: u32) {
        if let Some(old) = self.entries.get(&id) {
            self.bytes_used = self.bytes_used.saturating_sub(old.bytes);
        }
        self.entries.insert(
            id,
            ImageEntryMeta {
                bytes,
                mip_levels,
                dimensions: self
                    .entries
                    .get(&id)
                    .map_or((0, 0), |old| old.dimensions),
                last_used: self.generation,
                dirty: false,
                frames_advanced: self.entries.get(&id).map_or(0, |old| old.frames_advanced),
            },
        );
        self.bytes_used += bytes;
        self.in_use.insert(id);
    }

    /// Mark an entry drawn this frame (refreshes its generation).
    fn touch(&mut self, id: ResourceId) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.last_used = self.generation;
        }
        self.in_use.insert(id);
    }

    /// True when this image's current frame is waiting to be
    /// re-uploaded (set by [`mark_frame_dirty`]).
    fn is_dirty(&self, id: ResourceId) -> bool {
        self.entries.get(&id).is_some_and(|entry| entry.dirty)
    }

    /// Mark an image's texture dirty so the next prepare
    /// re-uploads just that image. Returns `false` when the image
    /// has no uploaded texture yet — the next prepare uploads the
    /// current table pixels fresh, so there is nothing to dirty.
    fn mark_frame_dirty(&mut self, id: ResourceId) -> bool {
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        entry.dirty = true;
        entry.frames_advanced += 1;
        true
    }

    /// Clear the dirty flag after a re-upload. Returns `true`
    /// when the flag was set.
    fn clear_dirty(&mut self, id: ResourceId) -> bool {
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        std::mem::replace(&mut entry.dirty, false)
    }

    /// Evict least-recently-used textures that were not drawn this
    /// frame until `needed` more bytes fit under `cap`, returning
    /// the evicted ids (the caller drops their wgpu handles).
    /// Stops when nothing evictable remains, even if the cap is
    /// still exceeded — a single image larger than the cap stores
    /// alone rather than being refused.
    fn evict_for(&mut self, needed: usize, cap: usize) -> Vec<ResourceId> {
        let mut evicted = Vec::new();
        while self.bytes_used + needed > cap {
            // Video-frame textures first (Stage 16, M8 Phase 2,
            // Rec 5): they are re-uploadable next frame, page
            // images are not. Oldest video victim wins; only
            // when none is evictable does the oldest texture of
            // any kind go.
            let mut victim: Option<(ResourceId, u64)> = None;
            for (id, entry) in &self.entries {
                if self.in_use.contains(id) || !is_video_blob_id(*id) {
                    continue;
                }
                let better = match victim {
                    None => true,
                    Some((_, lu)) => entry.last_used < lu,
                };
                if better {
                    victim = Some((*id, entry.last_used));
                }
            }
            if victim.is_none() {
                for (id, entry) in &self.entries {
                    if self.in_use.contains(id) {
                        continue;
                    }
                    let better = match victim {
                        None => true,
                        Some((_, lu)) => entry.last_used < lu,
                    };
                    if better {
                        victim = Some((*id, entry.last_used));
                    }
                }
            }
            let Some((id, _)) = victim else {
                break;
            };
            if let Some(entry) = self.entries.remove(&id) {
                self.bytes_used = self.bytes_used.saturating_sub(entry.bytes);
            }
            self.evictions += 1;
            evicted.push(id);
        }
        evicted
    }
}
/// Six vertices (two triangles) for one solid rect. Pure: unit-tested.
/// Apply a page transform to a vertex position (M6 Phase 2,
/// Rec 7): the current `PushTransform` matrix, or the identity
/// when no transform is active. Pure.
fn xform(p: [f32; 2], m: &Affine) -> [f32; 2] {
    let (x, y) = m.apply(p[0], p[1]);
    [x, y]
}

/// Scale a vertex colour's alpha by the effective group opacity
/// (M6 Phase 2, Rec 6): the product of the enclosing
/// `PushOpacity` values, 1.0 outside any group. This is an
/// explicit documented approximation of true group compositing
/// (overlapping translucent siblings inside one group
/// double-apply); the display list already groups correctly for
/// a future offscreen-compositing renderer. Pure.
fn dim(color: [f32; 4], opacity: f32) -> [f32; 4] {
    [color[0], color[1], color[2], color[3] * opacity]
}

fn rect_vertices_for(item: &DisplayItem, transform: &Affine, opacity: f32) -> Vec<RectVertex> {
    // The DevTools highlight (Stage 18, M9 stage 3) draws as an
    // OUTLINE — four thin rects around the border box — never a
    // fill that would hide the content underneath. Corners are
    // counted once each (the side rects inset by the thickness).
    if let DisplayItem::Highlight {
        x,
        y,
        width,
        height,
        color,
    } = item
    {
        let t = 2.0f32;
        let c = dim(*color, opacity);
        let mut verts: Vec<RectVertex> = Vec::with_capacity(24);
        let quad = |x0: f32, y0: f32, x1: f32, y1: f32, verts: &mut Vec<RectVertex>| {
            for (px, py) in [(x0, y0), (x1, y0), (x0, y1), (x1, y0), (x1, y1), (x0, y1)] {
                verts.push(RectVertex {
                    pos: xform([px, py], transform),
                    color: c,
                });
            }
        };
        quad(*x, *y, x + width, y + t, &mut verts);
        quad(*x, y + height - t, x + width, y + height, &mut verts);
        quad(*x, y + t, x + t, y + height - t, &mut verts);
        quad(x + width - t, y + t, x + width, y + height - t, &mut verts);
        return verts;
    }
    // Caret / selection paint as plain rects (Stage 13 Rec 4):
    // normalise them to a `FillRect` at this seam so the run
    // builder below needs no new run kind.
    let owned;
    let item = match item {
        DisplayItem::Caret {
            x,
            y,
            height,
            color,
        } => {
            owned = DisplayItem::FillRect {
                x: *x,
                y: *y,
                width: 2.0,
                height: *height,
                color: *color,
            };
            &owned
        }
        DisplayItem::SelectionRect {
            x,
            y,
            width,
            height,
            color,
        } => {
            owned = DisplayItem::FillRect {
                x: *x,
                y: *y,
                width: *width,
                height: *height,
                color: *color,
            };
            &owned
        }
        other => other,
    };
    let DisplayItem::FillRect {
        x,
        y,
        width,
        height,
        color,
    } = item
    else {
        return Vec::new();
    };
    let (x0, y0, x1, y1) = (*x, *y, x + width, y + height);
    let c = dim(*color, opacity);
    vec![
        RectVertex {
            pos: xform([x0, y0], transform),
            color: c,
        },
        RectVertex {
            pos: xform([x1, y0], transform),
            color: c,
        },
        RectVertex {
            pos: xform([x0, y1], transform),
            color: c,
        },
        RectVertex {
            pos: xform([x1, y0], transform),
            color: c,
        },
        RectVertex {
            pos: xform([x1, y1], transform),
            color: c,
        },
        RectVertex {
            pos: xform([x0, y1], transform),
            color: c,
        },
    ]
}

/// Map a `VectorPath`'s triangles through the current page
/// transform and scale their alpha by the effective group
/// opacity (Stage 15, M7 Phase 2, Rec 4): the vertices are
/// already in layout space, so this is the same `xform` + `dim`
/// the rect path applies — the vector pipeline shares the rect
/// vertex layout (`RectVertex`: pos + colour). Pure:
/// unit-tested.
fn vector_vertices_for(
    vertices: &[VectorVertex],
    transform: &Affine,
    opacity: f32,
) -> Vec<RectVertex> {
    vertices
        .iter()
        .map(|v| RectVertex {
            pos: xform(v.position, transform),
            color: dim(v.color, opacity),
        })
        .collect()
}

/// Six vertices (two triangles) for one image/blob item, with UVs
/// spanning the whole texture. Pure: unit-tested. UV (0,0) is the
/// texture's first texel (top-left as uploaded), and it lands on the
/// quad's top-left, so the image draws upright. `color` is the
/// tint/opacity — white at full opacity, alpha scaled by the
/// effective group opacity (M6 Phase 2, Rec 6) — and `transform`
/// is the current page transform (Rec 7), applied to the quad's
/// corners so a rotated image stays a rotated quad.
fn image_vertices_for(item: &DisplayItem, color: [f32; 4], transform: &Affine) -> Vec<ImageVertex> {
    let (x, y, width, height) = match item {
        DisplayItem::Image {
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
        } => (*x, *y, *width, *height),
        _ => return Vec::new(),
    };
    let (x0, y0, x1, y1) = (x, y, x + width, y + height);
    vec![
        ImageVertex {
            pos: xform([x0, y0], transform),
            uv: [0.0, 0.0],
            color,
        },
        ImageVertex {
            pos: xform([x1, y0], transform),
            uv: [1.0, 0.0],
            color,
        },
        ImageVertex {
            pos: xform([x0, y1], transform),
            uv: [0.0, 1.0],
            color,
        },
        ImageVertex {
            pos: xform([x1, y0], transform),
            uv: [1.0, 0.0],
            color,
        },
        ImageVertex {
            pos: xform([x1, y1], transform),
            uv: [1.0, 1.0],
            color,
        },
        ImageVertex {
            pos: xform([x0, y1], transform),
            uv: [0.0, 1.0],
            color,
        },
    ]
}

/// Upload RGBA8 pixels into one mip level of a texture, padding
/// rows to the 256-byte alignment `queue.write_texture` requires
/// (same pattern as `upload_glyph`, four bytes per pixel instead
/// of one).
fn upload_image_level(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip_level: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
) {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w * 4;
    let padded = row_bytes.div_ceil(ROW_ALIGNMENT) * ROW_ALIGNMENT;
    let mut bytes = vec![0u8; padded * h];
    for row in 0..h {
        bytes[row * padded..row * padded + row_bytes]
            .copy_from_slice(&rgba[row * row_bytes..(row + 1) * row_bytes]);
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded as u32),
            rows_per_image: Some(h as u32),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Upload a whole mip chain (level 0 is the image, each further
/// level a downscale) into the matching levels of `texture`.
fn upload_image_mips(queue: &wgpu::Queue, texture: &wgpu::Texture, chain: &[DecodedImage]) {
    for (level, image) in chain.iter().enumerate() {
        upload_image_level(
            queue,
            texture,
            level as u32,
            image.width,
            image.height,
            &image.rgba,
        );
    }
}

/// The texture format for an uploaded image, matched to the render
/// target: an sRGB target needs an sRGB texture so sampling converts
/// to linear and the target converts back (net: the stored bytes);
/// a non-sRGB target needs a plain texture. The swapchain formats a
/// browser actually sees are the two 8-bit sRGB ones.
fn image_texture_format(target: wgpu::TextureFormat) -> wgpu::TextureFormat {
    match target {
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb => {
            wgpu::TextureFormat::Rgba8UnormSrgb
        }
        _ => wgpu::TextureFormat::Rgba8Unorm,
    }
}

/// The canvas fill (item 0 of a list from [`DisplayList::build`])
/// translated by the scroll offset, so it stays glued to the
/// viewport while the content scrolls under it. The vertex shaders
/// subtract the scroll from every position; translating the canvas
/// by the same offset cancels that out for this one rect. Any other
/// item passes through unchanged. Pure: unit-tested.
fn canvas_rect(item: &DisplayItem, scroll: (f32, f32)) -> DisplayItem {
    match item {
        DisplayItem::FillRect {
            x,
            y,
            width,
            height,
            color,
        } => DisplayItem::FillRect {
            x: x + scroll.0,
            y: y + scroll.1,
            width: *width,
            height: *height,
            color: *color,
        },
        other => other.clone(),
    }
}

/// Upload one glyph's alpha mask into the atlas texture, padding rows to
/// the 256-byte alignment `queue.write_texture` requires.
fn upload_glyph(queue: &wgpu::Queue, texture: &wgpu::Texture, rect: AtlasRect, data: &[u8]) {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let padded = w.div_ceil(ROW_ALIGNMENT) * ROW_ALIGNMENT;
    let mut bytes = vec![0u8; padded * h];
    for row in 0..h {
        bytes[row * padded..row * padded + w].copy_from_slice(&data[row * w..(row + 1) * w]);
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: rect.x,
                y: rect.y,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        &bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded as u32),
            rows_per_image: Some(h as u32),
        },
        wgpu::Extent3d {
            width: rect.w,
            height: rect.h,
            depth_or_array_layers: 1,
        },
    );
}

/// Upload one colour glyph's RGBA pixels into the colour atlas
/// texture, padding rows to the 256-byte alignment
/// `queue.write_texture` requires (same pattern as `upload_glyph`,
/// four bytes per pixel instead of one).
fn upload_colour_glyph(queue: &wgpu::Queue, texture: &wgpu::Texture, rect: AtlasRect, data: &[u8]) {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let row_bytes = w * 4;
    let padded = row_bytes.div_ceil(ROW_ALIGNMENT) * ROW_ALIGNMENT;
    let mut bytes = vec![0u8; padded * h];
    for row in 0..h {
        bytes[row * padded..row * padded + row_bytes]
            .copy_from_slice(&data[row * row_bytes..(row + 1) * row_bytes]);
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: rect.x,
                y: rect.y,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        &bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded as u32),
            rows_per_image: Some(h as u32),
        },
        wgpu::Extent3d {
            width: rect.w,
            height: rect.h,
            depth_or_array_layers: 1,
        },
    );
}

/// Top-left corner and size of one glyph's quad, in y-down page
/// coordinates. Pure: unit-tested against the `with_pixels` oracle.
///
/// `glyph.x`/`glyph.y` is the glyph origin on the baseline: layout's
/// `physical()` call already folds the run's `line_y` into it (see
/// `shape_leaf` in pluto-layout), so no `line_y` is added here —
/// adding it again would shift every glyph a line down.
/// `placement.top` is the distance from the baseline *up* to the
/// bitmap's top scanline (Swash/zeno y-up convention, same as
/// FreeType's `bitmap_top`), so it is *subtracted* in y-down page
/// space. cosmic-text's own `with_pixels` does exactly this: it
/// enumerates the bitmap's first pixel at
/// `(placement.left, -placement.top)` relative to the origin.
/// `placement.left` may be negative (overhanging glyphs like `f`/`j`)
/// and must not be clamped. (Stage 1 research: the old code added
/// `placement.top` here, displacing each glyph down by `2 * top` —
/// most for overshooting round letters like O/S.)
#[allow(dead_code)]
fn glyph_quad(glyph: &PaintGlyph, placement: cosmic_text::Placement) -> (f32, f32, f32, f32) {
    glyph_quad_scaled(glyph, placement, 1.0)
}

/// Glyph quad in list px when the glyph rasterized at
/// `scale` device px per list px: placement metrics are
/// device px and divide back down.
fn glyph_quad_scaled(
    glyph: &PaintGlyph,
    placement: cosmic_text::Placement,
    scale: f32,
) -> (f32, f32, f32, f32) {
    let scale = sanitize_scale(scale);
    let x0 = glyph.x + placement.left as f32 / scale;
    let y0 = glyph.y - placement.top as f32 / scale;
    (
        x0,
        y0,
        x0 + placement.width as f32 / scale,
        y0 + placement.height as f32 / scale,
    )
}

/// Identity of a `prepare` call for the clean-skip check:
/// (list address, viewport, scroll).
/// Sanitize a display scale (device px per list px): finite
/// and positive, clamped to a sane raster range.
pub fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.1, 16.0)
    } else {
        1.0
    }
}

/// SDF antialiasing half-width in list px at `scale`: half a
/// device pixel. At scale 2 the AA band is 0.25 list px wide
/// on each side of an edge (one device px total).
pub fn aa_half_width(scale: f32) -> f32 {
    0.5 / sanitize_scale(scale)
}

/// Snap one edge coordinate to the device-pixel grid. Device
/// position is `(edge + translate - scroll) * scale`; the
/// snapped list coordinate puts it on an integer.
fn snap_edge(edge: f32, translate: f32, scroll: f32, scale: f32) -> f32 {
    scroll - translate + ((edge + translate - scroll) * scale).round() / scale
}

/// Snap a rect's edges to device px, keeping a positive size
/// from collapsing below one device px when it was at least
/// half a device px (a hairline divider stays visible, crisp,
/// instead of blurring across two rows or vanishing).
fn snap_rect(rect: [f32; 4], translate: (f32, f32), scroll: (f32, f32), scale: f32) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let x0 = snap_edge(x, translate.0, scroll.0, scale);
    let mut x1 = snap_edge(x + w, translate.0, scroll.0, scale);
    let y0 = snap_edge(y, translate.1, scroll.1, scale);
    let mut y1 = snap_edge(y + h, translate.1, scroll.1, scale);
    if x1 <= x0 && w * scale >= 0.5 {
        x1 = x0 + 1.0 / scale;
    }
    if y1 <= y0 && h * scale >= 0.5 {
        y1 = y0 + 1.0 / scale;
    }
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

/// Hairline snapping for one item: axis-aligned, untransformed
/// (pure-translation transform at most) borders and
/// backgrounds snap their edges to device px. Border rings
/// always snap (outer and inner edges, widths re-derived);
/// fill/rounded rects snap when a dimension is hairline
/// (<= 2 device px -- dividers, rules, border segments).
/// Anything rotated/scaled by a transform, and large
/// backgrounds, paint unsnapped (the SDF AA band, scaled by
/// `aa_half_width`, handles their edges). `None` = no snap.
fn snap_item(
    item: &DisplayItem,
    transform: &Affine,
    scroll: (f32, f32),
    scale: f32,
) -> Option<DisplayItem> {
    if transform.a != 1.0 || transform.d != 1.0 || transform.b != 0.0 || transform.c != 0.0 {
        return None;
    }
    let translate = (transform.e, transform.f);
    match item {
        DisplayItem::Border {
            x,
            y,
            width,
            height,
            widths,
            radii,
            color,
        } => {
            let outer = snap_rect([*x, *y, *width, *height], translate, scroll, scale);
            let inner = [
                x + widths[3],
                y + widths[0],
                (width - widths[1] - widths[3]).max(0.0),
                (height - widths[0] - widths[2]).max(0.0),
            ];
            // Snap inner edges directly (not via snap_rect's
            // min-size rule: a border covering the whole box
            // keeps a zero inner rect).
            let ix0 = snap_edge(inner[0], translate.0, scroll.0, scale)
                .clamp(outer[0], outer[0] + outer[2]);
            let ix1 = snap_edge(inner[0] + inner[2], translate.0, scroll.0, scale)
                .clamp(ix0, outer[0] + outer[2]);
            let iy0 = snap_edge(inner[1], translate.1, scroll.1, scale)
                .clamp(outer[1], outer[1] + outer[3]);
            let iy1 = snap_edge(inner[1] + inner[3], translate.1, scroll.1, scale)
                .clamp(iy0, outer[1] + outer[3]);
            // A visible hairline side keeps >= 1 device px.
            let mut snapped_widths = [
                (iy0 - outer[1]).max(0.0),
                (outer[0] + outer[2] - ix1).max(0.0),
                (outer[1] + outer[3] - iy1).max(0.0),
                (ix0 - outer[0]).max(0.0),
            ];
            for i in 0..4 {
                if widths[i] > 0.0 && widths[i] * scale >= 0.5 && snapped_widths[i] <= 0.0 {
                    snapped_widths[i] = 1.0 / scale;
                }
            }
            Some(DisplayItem::Border {
                x: outer[0],
                y: outer[1],
                width: outer[2],
                height: outer[3],
                widths: snapped_widths,
                radii: *radii,
                color: *color,
            })
        }
        DisplayItem::FillRect {
            x,
            y,
            width,
            height,
            color,
        } if width.min(*height) * scale <= 2.0 => {
            let r = snap_rect([*x, *y, *width, *height], translate, scroll, scale);
            Some(DisplayItem::FillRect {
                x: r[0],
                y: r[1],
                width: r[2],
                height: r[3],
                color: *color,
            })
        }
        DisplayItem::RoundedRect {
            x,
            y,
            width,
            height,
            radii,
            color,
        } if width.min(*height) * scale <= 2.0 => {
            let r = snap_rect([*x, *y, *width, *height], translate, scroll, scale);
            Some(DisplayItem::RoundedRect {
                x: r[0],
                y: r[1],
                width: r[2],
                height: r[3],
                radii: *radii,
                color: *color,
            })
        }
        _ => None,
    }
}

/// Identity of the last prepared frame for the clean-skip
/// check. This used to be the display list's address, which is
/// unsound three ways, all seen as scroll ghosting/black blocks
/// on mozilla.org: a compositing update patches the active list
/// in place (`Arc::make_mut` with no frame in flight — same
/// address, new transform/opacity, skipped); a new list can
/// reuse a freed list's address at the same scroll; and the
/// resource table can swap under the same list (an image
/// landing) without the address changing. So identity is the
/// list's contents (cloned once per rebuild, compared per
/// frame — far cheaper than rebuilding vertex buffers) plus a
/// fingerprint of the resource table (id, dimensions, pixel
/// buffer identity + sampled hash).
struct PreparedFrame {
    list: DisplayList,
    resources: Vec<(ResourceId, u32, u32, usize, usize, u64)>,
    viewport: (f32, f32),
    scroll: (f32, f32),
    scale_bits: u32,
}

fn resources_fingerprint(
    resources: &ResourceTable,
) -> Vec<(ResourceId, u32, u32, usize, usize, u64)> {
    let mut out: Vec<_> = resources
        .resources
        .iter()
        .map(|(id, resource)| {
            let crate::Resource::Image {
                width,
                height,
                rgba,
            } = resource;
            // Sampled FNV-1a: catches a same-size pixel swap
            // under a reused allocation without hashing whole
            // images every frame.
            let step = (rgba.len() / 1024).max(1);
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for &b in rgba.iter().step_by(step) {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            (
                *id,
                *width,
                *height,
                rgba.as_ptr() as usize,
                rgba.len(),
                hash,
            )
        })
        .collect();
    out.sort_by_key(|entry| entry.0 .0);
    out
}

pub struct PaintRenderer {
    rect_pipeline: wgpu::RenderPipeline,
    /// Vector-triangle pipeline (Stage 15, M7 Phase 2, Rec 4):
    /// the 7th pipeline, a sibling of the rect pipeline (same
    /// vertex layout, same group-0-only layout).
    vector_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    /// Colour-glyph pipeline (Stage 8 Rec 11): same vertex layout
    /// as the mask glyph pipeline, sampling the colour atlas.
    colour_glyph_pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    mask_pipeline: wgpu::RenderPipeline,
    /// Rounded-rect fill pipeline (Stage 8 Rec 4): the fragment
    /// evaluates the rounded-box SDF for coverage.
    rounded_pipeline: wgpu::RenderPipeline,
    /// Box-shadow pipeline (Stage 8 Rec 4): the erf closed-form
    /// blur profile of the shape SDF (sharp branch at blur 0).
    shadow_pipeline: wgpu::RenderPipeline,
    /// Border pipeline (Google hunt 2026-11-28): the fragment
    /// draws outer rounded-rect coverage minus inner coverage.
    border_pipeline: wgpu::RenderPipeline,
    /// The device this renderer was built on (Record 115):
    /// `render` is `&self`, so the backdrop targets it creates
    /// lazily are built from this clone.
    device: wgpu::Device,
    /// The blur pipeline (Record 115): one bind group (source
    /// texture + sampler + blur params), fullscreen-triangle
    /// vertex shader, separable 1-D Gaussian fragment.
    blur_pipeline: wgpu::RenderPipeline,
    /// The composite pipeline (Record 115): group 0 is the
    /// shared uniform + clip layout, group 1 the backdrop
    /// texture + sampler + composite params; the fragment
    /// samples the (blurred) backdrop, applies the colour-op
    /// chain, and discards outside the element's (rounded)
    /// border box.
    composite_pipeline: wgpu::RenderPipeline,
    /// The texture/sampler/uniform layout shared by the blur
    /// pipeline (group 0) and the composite pipeline (group 1).
    /// Two groups at most everywhere, like the rest: the
    /// Haswell 2-group cap still holds.
    backdrop_tex_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    /// The shared group-0 layout (binding 0: viewport/scroll
    /// uniform, vertex; binding 1: clip uniform, fragment): one
    /// layout object, used by every pipeline. Group 0 is built
    /// per clip in `prepare` (uniform buffer + clip buffer), so
    /// no pipeline needs more than two bind groups — some devices
    /// (Haswell) cap `max_bind_groups` at 2, and the old
    /// three-group glyph layout panicked at creation there.
    uniform_clip_bind_group_layout: wgpu::BindGroupLayout,
    atlas_texture: wgpu::Texture,
    atlas_bind_group: wgpu::BindGroup,
    /// The colour atlas texture + bind group (Stage 8 Rec 11):
    /// `Rgba8UnormSrgb`, same layout as the mask atlas.
    colour_atlas_texture: wgpu::Texture,
    colour_atlas_bind_group: wgpu::BindGroup,
    atlas_bind_group_layout: wgpu::BindGroupLayout,
    atlas_sampler: wgpu::Sampler,
    /// The mask atlas packer (Stage 8 Rec 11): LRU eviction,
    /// growth 1024→2048, in-use protection per frame.
    mask_atlas: GlyphAtlas,
    /// The colour atlas packer (Stage 8 Rec 11): same policy,
    /// independent entries — evicting a mask glyph never evicts
    /// its colour namesake.
    colour_atlas: GlyphAtlas,
    font_system: FontSystem,
    /// `@font-face` registry hashes already synced into
    /// `font_system` (Stage 3).
    loaded_web_fonts: HashSet<u64>,
    /// fontdb id (as the `u64` in [`GlyphKey`]) -> `fontdb::ID`:
    /// the reverse map [`GlyphKey::to_cache_key`] needs. Rebuilt
    /// whenever new webfont faces sync in.
    font_ids: HashMap<u64, fontdb::ID>,
    swash: SwashCache,
    rect_buffer: Option<wgpu::Buffer>,
    vector_buffer: Option<wgpu::Buffer>,
    glyph_buffer: Option<wgpu::Buffer>,
    image_buffer: Option<wgpu::Buffer>,
    rounded_buffer: Option<wgpu::Buffer>,
    shadow_buffer: Option<wgpu::Buffer>,
    border_buffer: Option<wgpu::Buffer>,
    /// The ordered draw runs of the last `prepare`, in list
    /// (paint) order. `render` walks these and nothing else.
    runs: Vec<DrawRun>,
    /// The backdrop items of the last `prepare`, in list order
    /// (Record 115): each splits the run list at `run_index` —
    /// every run before it is the element's backdrop. Empty on
    /// lists without `backdrop-filter` (the common case: `render`
    /// then takes the single-pass path, identical to before
    /// Record 115).
    backdrops: Vec<BackdropRun>,
    /// The blit quad for the backdrop path (Record 115): six
    /// `ImageVertex`es covering the visible page region, built
    /// in `prepare` (it knows scroll + viewport) and drawn by
    /// the image pipeline in `render` to copy the page texture
    /// to the swapchain target. `None` on lists without
    /// backdrops.
    blit_buffer: Option<wgpu::Buffer>,
    /// The lazily-created backdrop targets (Record 115): the
    /// page texture the segmented frame renders into, two blur
    /// temps, and their bind groups. `Mutex` because `render`
    /// is `&self`; the textures are recreated when the widget
    /// size changes.
    backdrop_state: std::sync::Mutex<Option<BackdropState>>,
    /// Clip bind groups built by the last `prepare`, indexed by
    /// `DrawRun::clip`. Rebuilt every frame (a handful at most);
    /// the buffers are small (656 bytes each).
    clip_groups: Vec<wgpu::BindGroup>,
    /// Uploaded image/blob textures, by resource id (Stage 8 Rec
    /// 12): the texture plus one bind group per mip level. The
    /// byte cap / LRU / dirty bookkeeping lives in `image_meta`.
    image_textures: HashMap<ResourceId, CachedImage>,
    /// Byte-capped LRU + frame-dirty bookkeeping for the GPU image
    /// cache (Stage 8 Rec 12).
    image_meta: ImageTextureCache,
    /// Identity of the last frame `prepare` built (see
    /// [`PreparedFrame`]). A repeat `prepare` with the same
    /// identity is a clean skip — no rebuild, no re-encode.
    last_prepared: Option<PreparedFrame>,
    viewport: (f32, f32),
    /// Display scale last written to the uniform (device px
    /// per list px; see `prepare_scaled`).
    scale: f32,
    /// The scroll offset last written to the uniform (page
    /// coordinates): the vertex shaders subtract it, so the content
    /// scrolls without a re-layout. The canvas fill is translated
    /// the other way in `prepare` so it stays glued to the viewport.
    scroll: (f32, f32),
    /// The render target's format, for picking the image texture
    /// format (see [`image_texture_format`]).
    target_format: wgpu::TextureFormat,
    /// Glyphs skipped because the mask atlas was full (diagnostic count).
    pub atlas_full_skips: u32,
    /// Colour glyphs skipped because the colour atlas was full
    /// (Stage 8 Rec 11, diagnostic count).
    pub colour_atlas_full_skips: u32,
    /// Subpixel-mask glyphs skipped: their data is RGB per pixel,
    /// not a plain alpha mask, so they are counted, not drawn wrong.
    pub subpixel_skips: u32,
    /// Image/blob items skipped because the resource was missing or
    /// its pixels did not match its dimensions (diagnostic count).
    /// The shell validates before handing a list over, so a skip
    /// here means a bug or a race, not a normal frame.
    pub image_skips: u32,
    /// Display-list items CPU-culled in the last `prepare`
    /// (outside the clip or the viewport); also recorded in the
    /// process-wide perf counters.
    pub items_culled: u64,
}

impl PaintRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        // Surface wgpu validation errors on stderr instead of
        // silently dropping the frame: on google.com (2026-11-28)
        // nothing after the first BoxShadow painted on-box, and a
        // validation error aborting the render pass mid-way is the
        // prime suspect — without this handler it leaves no trace
        // at all. The handler is per-device and idempotent (same
        // handler on re-creation), and only fires on a real error.
        device.on_uncaptured_error(std::sync::Arc::new(|error: wgpu::Error| {
            eprintln!("[pluto-paint] wgpu uncaptured error: {error:?}");
        }));
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pluto viewport uniform"),
            contents: bytemuck::cast_slice(&[1.0f32, 1.0, 0.0, 0.0, 0.5, 1.0]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        // Group 0 carries the viewport/scroll uniform (binding
        // 0, vertex) AND the clip uniform (binding 1, fragment).
        // The clip used to live in its own group — group 1 for
        // rect/rounded/shadow, group 2 for glyph/image — which
        // made the glyph layout three groups and panicked at
        // creation on devices whose `max_bind_groups` is 2
        // (Haswell: "Bind group layout count 3 exceeds device bind
        // group limit 2"). Merging it here keeps every pipeline
        // at two groups or fewer. Group 0 is built per clip in
        // `prepare` (uniform buffer + clip buffer); there is no
        // single uniform bind group anymore.
        // Record 115: binding 0 is visible to the fragment stage
        // too — the backdrop composite shader reads the viewport
        // + scroll there to turn its framebuffer position back
        // into page coordinates. The other shaders only read it
        // in the vertex stage; a wider visibility mask changes
        // nothing for them.
        let uniform_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pluto uniform + clip layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });

        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pluto glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_TEXTURE_SIZE,
                height: ATLAS_TEXTURE_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pluto glyph sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let atlas_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pluto atlas layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let atlas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto atlas bind group"),
            layout: &atlas_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&atlas_sampler),
                },
            ],
        });

        // The colour atlas (Stage 8 Rec 11): same size as the mask
        // atlas, `Rgba8UnormSrgb` so emoji sample as colour. The
        // texture is allocated at the maximum size up front, like
        // the mask atlas, so packer growth never invalidates it.
        let colour_atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pluto colour glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_TEXTURE_SIZE,
                height: ATLAS_TEXTURE_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let colour_atlas_view =
            colour_atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let colour_atlas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto colour atlas bind group"),
            layout: &atlas_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&colour_atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&atlas_sampler),
                },
            ],
        });

        // The glyph/image layout: group 0 is uniform + clip,
        // group 1 is texture/sampler. Two groups at most: some
        // devices (Haswell) cap `max_bind_groups` at 2, and the
        // old three-group layout ([uniform, atlas, clip]) panicked
        // at creation there.
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pluto pipeline layout"),
            bind_group_layouts: &[&uniform_bind_group_layout, &atlas_bind_group_layout],
            immediate_size: 0,
        });
        // The rect pipeline needs only group 0 (uniform + clip).
        // The rounded and shadow pipelines share this layout.
        let rect_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pluto rect pipeline layout"),
            bind_group_layouts: &[&uniform_bind_group_layout],
            immediate_size: 0,
        });
        // Each shader is the shared clip snippet (SDF + erf
        // helpers) plus its own body; `concat!` only accepts
        // literals, so the combination is a `format!`.
        let rect_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto rect shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{RECT_WGSL_BODY}").into()),
        });
        let glyph_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto glyph shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{GLYPH_WGSL_BODY}").into()),
        });
        let rounded_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto rounded shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{ROUNDED_WGSL_BODY}").into()),
        });
        let shadow_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto shadow shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{SHADOW_WGSL_BODY}").into()),
        });
        let border_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto border shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{BORDER_WGSL_BODY}").into()),
        });
        let rect_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto rect pipeline"),
            layout: Some(&rect_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &rect_shader,
                entry_point: Some("rect_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RectVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &rect_shader,
                entry_point: Some("rect_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // M6 Phase 2 (Rec 6): group opacity rides in
                    // the vertex alpha, so rects must blend —
                    // opaque content (alpha 1) reproduces the old
                    // `blend: None` exactly, and a translucent
                    // group now composites instead of overwriting.
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        // The vector pipeline (Stage 15, M7 Phase 2, Rec 4): a
        // sibling of the rect pipeline — same layout (group 0
        // only: uniform + clip, so it fits the 2-bind-group cap),
        // same vertex layout, same alpha blend for group
        // opacity. Its shader is the rect shader with its own
        // entry points.
        let vector_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto vector shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{VECTOR_WGSL_BODY}").into()),
        });
        let vector_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto vector pipeline"),
            layout: Some(&rect_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &vector_shader,
                entry_point: Some("vector_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RectVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &vector_shader,
                entry_point: Some("vector_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let glyph_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto glyph pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &glyph_shader,
                entry_point: Some("glyph_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GlyphVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 2,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &glyph_shader,
                entry_point: Some("glyph_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        // Colour glyphs (Stage 8 Rec 11): the same vertex layout
        // and bind-group layout as the mask glyph pipeline, with
        // the colour fragment shader sampling the colour atlas.
        let colour_glyph_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto colour glyph shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{COLOUR_GLYPH_WGSL_BODY}").into()),
        });
        let colour_glyph_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("pluto colour glyph pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &colour_glyph_shader,
                    entry_point: Some("glyph_vs"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<GlyphVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 0,
                                shader_location: 0,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 8,
                                shader_location: 1,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 16,
                                shader_location: 2,
                            },
                        ],
                    }],
                    compilation_options: Default::default(),
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &colour_glyph_shader,
                    entry_point: Some("glyph_fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            });
        let image_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto image shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{IMAGE_WGSL_BODY}").into()),
        });
        // Images sample a texture like glyphs do, so the image
        // pipeline reuses the glyph pipeline's two-group layout
        // (uniform + clip, texture/sampler); each image texture gets its
        // own bind group built against the atlas layout.
        let image_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto image pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &image_shader,
                entry_point: Some("image_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ImageVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 8,
                            shader_location: 1,
                        },
                        // M6 Phase 2 (Rec 6): the tint/opacity
                        // channel — white at full opacity, alpha
                        // scaled by the group opacity.
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 2,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &image_shader,
                entry_point: Some("image_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        // Mask pipeline (2026-12-20): the image pipeline with the
        // mask fragment — same layout, vertex state, blending.
        let mask_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto mask pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &image_shader,
                entry_point: Some("image_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ImageVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 2,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &image_shader,
                entry_point: Some("mask_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        // Record 115: the backdrop texture/sampler/uniform
        // layout — group 0 of the blur pipeline, group 1 of the
        // composite pipeline. One layout for both: the blur
        // passes and the composite sample a texture the same way.
        let backdrop_tex_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pluto backdrop texture layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
        // The blur pipeline: a fullscreen triangle, no vertex
        // buffer; the fragment is one 1-D Gaussian pass. The
        // target is always the `Rgba8Unorm` blur temp — never
        // the swapchain format — and the pass writes every
        // pixel in its scissor, so no blending.
        let blur_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto backdrop blur shader"),
            source: wgpu::ShaderSource::Wgsl(BLUR_WGSL_BODY.into()),
        });
        let blur_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pluto backdrop blur pipeline layout"),
            bind_group_layouts: &[&backdrop_tex_layout],
            immediate_size: 0,
        });
        let blur_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto backdrop blur pipeline"),
            layout: Some(&blur_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &blur_shader,
                entry_point: Some("blur_vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &blur_shader,
                entry_point: Some("blur_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        // The composite pipeline: group 0 is the shared uniform
        // + clip layout (viewport/scroll for the page-space
        // test, clip for ancestor clips), group 1 the backdrop
        // texture + sampler + composite params. The fragment
        // blends over the page texture (edge AA + `opacity()`),
        // so it keeps alpha blending.
        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto backdrop composite shader"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}{COMPOSITE_WGSL_BODY}").into()),
        });
        let composite_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("pluto backdrop composite pipeline layout"),
                bind_group_layouts: &[&uniform_bind_group_layout, &backdrop_tex_layout],
                immediate_size: 0,
            });
        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto backdrop composite pipeline"),
            layout: Some(&composite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &composite_shader,
                entry_point: Some("composite_vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &composite_shader,
                entry_point: Some("composite_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        // Rounded-rect fills (Stage 8 Rec 4): the rect + radii
        // ride per vertex; the fragment evaluates the SDF for
        // coverage (1 px AA) and applies the clip on top.
        let rounded_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto rounded pipeline"),
            layout: Some(&rect_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &rounded_shader,
                entry_point: Some("rounded_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RoundedVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 24,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 56,
                            shader_location: 4,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &rounded_shader,
                entry_point: Some("rounded_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        // Borders (Google hunt 2026-11-28): the ring's outer +
        // inner rect/radii ride per vertex (8 attributes, 144
        // bytes); the fragment subtracts inner from outer coverage.
        let border_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto border pipeline"),
            layout: Some(&rect_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &border_shader,
                entry_point: Some("border_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<BorderVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 24,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 56,
                            shader_location: 4,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 72,
                            shader_location: 5,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 88,
                            shader_location: 6,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 104,
                            shader_location: 7,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &border_shader,
                entry_point: Some("border_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        // Box shadows (Stage 8 Rec 4): one erf closed-form shader
        // for blurred and sharp shadows; the shape (already
        // expanded by spread and translated by the offset) rides
        // per vertex with `(sigma, inset)`.
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto shadow pipeline"),
            layout: Some(&rect_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shadow_shader,
                entry_point: Some("shadow_vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ShadowVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 8,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 24,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 56,
                            shader_location: 4,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 72,
                            shader_location: 5,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 88,
                            shader_location: 6,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 104,
                            shader_location: 7,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 120,
                            shader_location: 8,
                        },
                    ],
                }],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shadow_shader,
                entry_point: Some("shadow_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        // The font-id map for resolving wire glyph keys: built from
        // this renderer's own FontSystem, which loads the same system
        // fonts in the same order as layout's. Stage 3: sync any
        // already-registered `@font-face` faces first so their ids
        // line up with layout's.
        let mut font_system = FontSystem::new();
        let mut loaded_web_fonts = HashSet::new();
        pluto_layout::sync_web_fonts(&mut font_system, &mut loaded_web_fonts);
        let font_ids = font_id_map(&font_system);

        Self {
            rect_pipeline,
            vector_pipeline,
            glyph_pipeline,
            colour_glyph_pipeline,
            image_pipeline,
            mask_pipeline,
            rounded_pipeline,
            shadow_pipeline,
            border_pipeline,
            device: device.clone(),
            blur_pipeline,
            composite_pipeline,
            backdrop_tex_layout,
            uniform_buffer,
            uniform_clip_bind_group_layout: uniform_bind_group_layout,
            atlas_texture,
            atlas_bind_group,
            colour_atlas_texture,
            colour_atlas_bind_group,
            atlas_bind_group_layout,
            atlas_sampler,
            mask_atlas: GlyphAtlas::new(),
            colour_atlas: GlyphAtlas::new(),
            font_system,
            loaded_web_fonts,
            font_ids,
            swash: SwashCache::new(),
            rect_buffer: None,
            vector_buffer: None,
            glyph_buffer: None,
            image_buffer: None,
            rounded_buffer: None,
            shadow_buffer: None,
            border_buffer: None,
            runs: Vec::new(),
            backdrops: Vec::new(),
            blit_buffer: None,
            backdrop_state: std::sync::Mutex::new(None),
            clip_groups: Vec::new(),
            image_textures: HashMap::new(),
            image_meta: ImageTextureCache::new(),
            last_prepared: None,
            viewport: (1.0, 1.0),
            scale: 1.0,
            scroll: (0.0, 0.0),
            target_format: format,
            atlas_full_skips: 0,
            colour_atlas_full_skips: 0,
            subpixel_skips: 0,
            image_skips: 0,
            items_culled: 0,
        }
    }

    /// Register `@font-face` faces with this renderer (Stage 3):
    /// they enter pluto-layout's shared registry and sync into
    /// this renderer's `FontSystem`; the font-id map rebuilds and
    /// the clean-skip identity invalidates so the next `prepare`
    /// re-rasterises glyphs in the new faces. Returns per-input
    /// decode errors (WOFF2 unsupported offline).
    pub fn load_web_fonts(
        &mut self,
        faces: &[pluto_layout::WebFontFaceInput],
    ) -> Vec<(usize, pluto_layout::FontDecodeError)> {
        let mut errors = Vec::new();
        for (i, face) in faces.iter().enumerate() {
            if let Err(e) = pluto_layout::register_web_font(face) {
                errors.push((i, e));
            }
        }
        self.sync_web_fonts();
        errors
    }

    /// Sync the shared `@font-face` registry into this renderer's
    /// `FontSystem`. True when new faces landed (font-id map
    /// rebuilt, clean-skip invalidated).
    pub fn sync_web_fonts(&mut self) -> bool {
        if pluto_layout::sync_web_fonts(&mut self.font_system, &mut self.loaded_web_fonts) {
            self.font_ids = font_id_map(&self.font_system);
            self.last_prepared = None;
            true
        } else {
            false
        }
    }

    /// Mark an animated image's texture dirty so the next
    /// `prepare` re-uploads just that image (Stage 8 Rec 12).
    /// The caller advances the frame first — in the browser cache
    /// ([`crate::ImageCache::advance_animated`]) so the resource
    /// table already holds the new frame's pixels — then calls
    /// this; `prepare` re-uploads the texture from the table and
    /// clears the flag. Returns `false` when the image has no
    /// uploaded texture yet: the next prepare uploads the current
    /// table pixels fresh, so there is nothing to dirty. Also
    /// invalidates the clean-skip identity, or a repeat `prepare`
    /// of the same list would skip the re-upload entirely.
    pub fn advance_image_frame(&mut self, id: ResourceId) -> bool {
        if self.image_meta.mark_frame_dirty(id) {
            self.last_prepared = None;
            true
        } else {
            false
        }
    }

    /// Upload the display list for the next frame: rebuild the
    /// vertex buffers, rasterize any new glyphs into the atlas,
    /// upload any new image/blob textures. `resources` is the table
    /// the list's image/blob ids resolve against — the shell
    /// validates the pair before calling, so a missing resource
    /// here is defensive only. `scroll` is the viewport's scroll
    /// offset (page coordinates, clamped >= 0 by the shell): it
    /// goes into the uniform, and the canvas fill is translated by
    /// it so it stays glued to the viewport while the content
    /// scrolls.
    ///
    /// One walk, in list order (Stage 8 Rec 3/4): the clip stack
    /// is maintained as items are visited, items fully outside
    /// the effective clip or the visible page region are culled
    /// on the CPU (never uploaded), and vertices land in
    /// per-pipeline buffers with an ordered run list (`runs`) that
    /// `render` walks — paint order across pipelines preserved.
    /// A repeat `prepare` of the same list, viewport, and scroll
    /// is a clean skip (Rec 1/5): nothing is rebuilt.
    pub fn prepare(
        &mut self,
        list: &DisplayList,
        resources: &ResourceTable,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport: (f32, f32),
        scroll: (f32, f32),
    ) {
        self.prepare_scaled(list, resources, device, queue, viewport, scroll, 1.0)
    }

    /// Like [`Self::prepare`], with the display scale: device
    /// px per list px (the monitor scale factor; the list
    /// itself is already page-zoom scaled, so this is NOT
    /// zoom x scale -- it is the factor `render`'s target
    /// rect applies on top of list coordinates). It drives:
    ///
    /// * glyph rasterization: glyphs rasterize into the atlas
    ///   at `font_size * scale` (subpixel bins from the scaled
    ///   position) and their quads shrink back to list px, so
    ///   text is sharp on HiDPI instead of an upscaled bitmap;
    /// * the SDF AA half-width uniform (`0.5 / scale` list
    ///   px = half a device px) for rounded/border/shadow/
    ///   clip edges;
    /// * hairline snapping of axis-aligned untransformed
    ///   borders/backgrounds to device px (see `snap_item`).
    ///
    /// The clean-skip identity includes the scale: a scale
    /// change rebuilds even for the same list.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_scaled(
        &mut self,
        list: &DisplayList,
        resources: &ResourceTable,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport: (f32, f32),
        scroll: (f32, f32),
        scale: f32,
    ) {
        let scale = sanitize_scale(scale);
        let started = Instant::now();
        // Stage 3: `@font-face` faces registered since the last
        // frame (by layout/engine in this process) must be in this
        // FontSystem before glyph lookup; syncing invalidates the
        // clean-skip identity when faces land.
        self.sync_web_fonts();
        // Clean skip (Stage 8 Rec 1/5): the same list, resources,
        // viewport, and scroll as last time paints nothing new —
        // the buffers and runs from the last prepare stay valid.
        // Identity is the list's content generation, NOT its
        // address (2026-12-20): a new list reusing a freed list's
        // address clean-skipped into the old buffers (scroll
        // ghosting / black blocks), and an in-place compositing
        // patch at the same address never repainted. Generation
        // is fresh per build/decode and bumped on in-place
        // mutation; the cloned list in `PreparedFrame` carries
        // the generation it was prepared at (`list.2`, excluded
        // from `DisplayList` equality, so it is compared
        // explicitly). Content equality and the resources
        // fingerprint are required too: they catch a direct `.0`
        // mutation that skipped the generation bump and a
        // resource-table swap under the same list (an image
        // landing), neither of which generation alone sees.
        let fingerprint = resources_fingerprint(resources);
        if let Some(last) = &self.last_prepared
            && last.list.2 == list.2
            && last.list == *list
            && last.resources == fingerprint
            && last.viewport == viewport
            && last.scroll == scroll
            && last.scale_bits == scale.to_bits()
        {
            if let Ok(mut counters) = perf::global().lock() {
                counters.frames_clean_skipped += 1;
            }
            return;
        }
        // No empty-damage early-out: clearing the runs left the
        // LoadOp::Load target showing the previous frame (or
        // black swapchain) — ghosting. Every prepare builds a
        // full frame over a viewport background quad below.
        self.last_prepared = Some(PreparedFrame {
            list: list.clone(),
            resources: fingerprint,
            viewport,
            scroll,
            scale_bits: scale.to_bits(),
        });

        if viewport != self.viewport || scroll != self.scroll || scale != self.scale {
            self.viewport = viewport;
            self.scroll = scroll;
            self.scale = scale;
            queue.write_buffer(
                &self.uniform_buffer,
                0,
                bytemuck::cast_slice(&[
                    viewport.0,
                    viewport.1,
                    scroll.0,
                    scroll.1,
                    aa_half_width(scale),
                    scale,
                ]),
            );
        }

        // The visible page region, in page coordinates: the window
        // onto the page the viewport shows. Items are culled
        // against this (not [0,0,vw,vh] — the page scrolls).
        let visible: [f32; 4] = [scroll.0, scroll.1, viewport.0, viewport.1];
        // Damage does NOT scissor runs: the frame repaints the
        // whole viewport (background quad + canvas, LoadOp::Load
        // target), so scissoring clipped content to the damage
        // rect erased it wherever damage fell short of the
        // visible region — black/blank blocks while scrolling.
        // Damage remains the compositor's scroll-extent signal.

        let mut rect_vertices: Vec<RectVertex> = Vec::new();
        let mut vector_vertices: Vec<RectVertex> = Vec::new();
        let mut glyph_vertices: Vec<GlyphVertex> = Vec::new();
        let mut image_vertices: Vec<ImageVertex> = Vec::new();
        let mut rounded_vertices: Vec<RoundedVertex> = Vec::new();
        let mut shadow_vertices: Vec<ShadowVertex> = Vec::new();
        let mut border_vertices: Vec<BorderVertex> = Vec::new();
        let mut runs: Vec<DrawRun> = Vec::new();
        // Record 115: set at every backdrop item — the first
        // draw after it must start a fresh run (see
        // `extend_run`), or it would merge into the run before
        // the split and land in the backdrop capture.
        let mut merge_barrier = false;
        let mut backdrops: Vec<BackdropRun> = Vec::new();
        let mut clip_groups: Vec<wgpu::BindGroup> = Vec::new();
        let mut clip_data: Vec<ClipUniformData> = Vec::new();
        let mut clip_stack: Vec<ClipEntry> = Vec::new();
        // M6 Phase 2 (Rec 7/6): the transform and opacity
        // stacks. The transform stack holds absolute page
        // transforms (`PushTransform` matrices already include
        // the ancestors), so the current transform is the top,
        // or the identity when the stack is empty. The opacity
        // stack holds one group opacity per enclosing
        // `PushOpacity`; the effective opacity is their product
        // (recomputed on pop, so no float division drift).
        // Both stacks are structural: they update on every
        // push/pop item even under `clip_empty`, or the list
        // would desynchronise.
        let mut transform_stack: Vec<Affine> = Vec::new();
        let mut opacity_stack: Vec<f32> = Vec::new();
        // M6 Phase 3 (Rec 1): the viewport-fixed depth — items
        // inside a `PushFixed` scope paint in viewport
        // coordinates, so their vertices translate by +scroll
        // (the `canvas_rect` pattern) instead of scrolling away.
        // Structural like the other stacks: it updates on every
        // push/pop even under `clip_empty`.
        let mut fixed_depth = 0usize;
        let mut effective_opacity: f32 = 1.0;
        // The current run's clip, recomputed when the stack
        // changes: the clip bind-group index, the page-space
        // scissor (already intersected with the visible region
        // and the damage), and whether the stack clips everything
        // (empty rect intersection — items are culled, never drawn
        // with a zero-size scissor).
        let mut clip_index = 0usize;
        let mut scissor: Option<[f32; 4]> = None;
        let mut clip_empty = false;
        // The empty clip (no rounded slots) is always group 0.
        let empty_data = ClipUniformData::empty();
        clip_data.push(empty_data);
        clip_groups.push(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto uniform + clip bind group"),
            layout: &self.uniform_clip_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::Buffer::as_entire_binding(&device.create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("pluto clip uniform"),
                            contents: bytemuck::cast_slice(&[empty_data]),
                            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        },
                    )),
                },
            ],
        }));
        let mut culled: u64 = 0;
        let mut atlas_uploads: u64 = 0;
        let mut colour_uploads: u64 = 0;
        let mut image_uploads: u64 = 0;
        let mut glyphs_in_list = 0usize;
        let mut has_content = false;

        // New frame (Stage 8 Rec 11/12): advance the LRU
        // generations and clear the in-use sets, so eviction can
        // never pull a glyph or a texture out from under the frame
        // being built.
        self.mask_atlas.begin_frame();
        self.colour_atlas.begin_frame();
        self.image_meta.begin_frame();

        // Full-viewport background first, always: `render` loads
        // the target (shell chrome shares it), so any pixel the
        // list does not cover — an empty list, a canvas smaller
        // than the widget after a resize, overscroll past the
        // page end — otherwise shows the previous frame's ghost
        // or the black swapchain. The list's own canvas fill
        // (item 0) paints over this; white is the browser
        // default canvas.
        {
            let bg = DisplayItem::FillRect {
                x: scroll.0,
                y: scroll.1,
                width: viewport.0,
                height: viewport.1,
                color: [1.0, 1.0, 1.0, 1.0],
            };
            let first = rect_vertices.len() as u32;
            let verts = rect_vertices_for(&bg, &Affine::identity(), 1.0);
            let count = verts.len() as u32;
            rect_vertices.extend(verts);
            extend_run(
                &mut runs,
                RunKind::Rect,
                clip_index,
                None,
                first,
                count,
                None,
                &mut merge_barrier,
            );
        }

        for (i, item) in list.0.iter().enumerate() {
            match item {
                DisplayItem::PushClip {
                    x,
                    y,
                    width,
                    height,
                    radii,
                    shape,
                } => {
                    clip_stack.push(ClipEntry {
                        rect: [*x, *y, *width, *height],
                        radii: *radii,
                        shape: shape.as_ref().and_then(clip_test_from_shape),
                    });
                    // Recompute the effective clip for the items
                    // that follow. `clip_empty` also covers a rect
                    // clip that misses the visible region entirely:
                    // the rect clip is enforced only through the
                    // scissor (the shader tests the rounded slots
                    // alone), so a scissor of `None` there would
                    // draw items the clip excludes.
                    let (rect, tests) = clip_stack_effective(&clip_stack);
                    // M6 Phase 3 (Rec 1): a clip inside a fixed
                    // scope is viewport-space — translate it to
                    // page space so the intersect + scissor math
                    // below (which subtracts the scroll) lands
                    // right. Rounded and shape slots stay
                    // page-space data (a fixed clip of either kind
                    // is an approximation gap — see the `PushFixed`
                    // docs).
                    let rect = rect.map(|r| {
                        if fixed_depth > 0 {
                            [r[0] + scroll.0, r[1] + scroll.1, r[2], r[3]]
                        } else {
                            r
                        }
                    });
                    clip_empty = matches!(rect, Some(r) if r[2] <= 0.0 || r[3] <= 0.0)
                        || matches!(rect, Some(r) if intersect_rect(r, visible).is_none());
                    let data = clip_uniform_data(&tests);
                    clip_index = match clip_data.iter().position(|d| *d == data) {
                        Some(idx) => idx,
                        None => {
                            let idx = clip_data.len();
                            clip_data.push(data);
                            clip_groups.push(device.create_bind_group(
                                &wgpu::BindGroupDescriptor {
                                    label: Some("pluto uniform + clip bind group"),
                                    layout: &self.uniform_clip_bind_group_layout,
                                    entries: &[
                                        wgpu::BindGroupEntry {
                                            binding: 0,
                                            resource: self.uniform_buffer.as_entire_binding(),
                                        },
                                        wgpu::BindGroupEntry {
                                            binding: 1,
                                            resource: wgpu::Buffer::as_entire_binding(
                                                &device.create_buffer_init(
                                                    &wgpu::util::BufferInitDescriptor {
                                                        label: Some("pluto clip uniform"),
                                                        contents: bytemuck::cast_slice(&[data]),
                                                        usage: wgpu::BufferUsages::UNIFORM
                                                            | wgpu::BufferUsages::COPY_DST,
                                                    },
                                                ),
                                            ),
                                        },
                                    ],
                                },
                            ));
                            idx
                        }
                    };
                    scissor = rect.and_then(|r| intersect_rect(r, visible));
                    continue;
                }
                DisplayItem::PopClip => {
                    clip_stack.pop();
                    let (rect, tests) = clip_stack_effective(&clip_stack);
                    // M6 Phase 3 (Rec 1): a clip inside a fixed
                    // scope is viewport-space — translate it to
                    // page space so the intersect + scissor math
                    // below (which subtracts the scroll) lands
                    // right. Rounded and shape slots stay
                    // page-space data (a fixed clip of either kind
                    // is an approximation gap — see the `PushFixed`
                    // docs).
                    let rect = rect.map(|r| {
                        if fixed_depth > 0 {
                            [r[0] + scroll.0, r[1] + scroll.1, r[2], r[3]]
                        } else {
                            r
                        }
                    });
                    clip_empty = matches!(rect, Some(r) if r[2] <= 0.0 || r[3] <= 0.0)
                        || matches!(rect, Some(r) if intersect_rect(r, visible).is_none());
                    let data = clip_uniform_data(&tests);
                    clip_index = match clip_data.iter().position(|d| *d == data) {
                        Some(idx) => idx,
                        None => {
                            let idx = clip_data.len();
                            clip_data.push(data);
                            clip_groups.push(device.create_bind_group(
                                &wgpu::BindGroupDescriptor {
                                    label: Some("pluto uniform + clip bind group"),
                                    layout: &self.uniform_clip_bind_group_layout,
                                    entries: &[
                                        wgpu::BindGroupEntry {
                                            binding: 0,
                                            resource: self.uniform_buffer.as_entire_binding(),
                                        },
                                        wgpu::BindGroupEntry {
                                            binding: 1,
                                            resource: wgpu::Buffer::as_entire_binding(
                                                &device.create_buffer_init(
                                                    &wgpu::util::BufferInitDescriptor {
                                                        label: Some("pluto clip uniform"),
                                                        contents: bytemuck::cast_slice(&[data]),
                                                        usage: wgpu::BufferUsages::UNIFORM
                                                            | wgpu::BufferUsages::COPY_DST,
                                                    },
                                                ),
                                            ),
                                        },
                                    ],
                                },
                            ));
                            idx
                        }
                    };
                    scissor = rect.and_then(|r| intersect_rect(r, visible));
                    continue;
                }
                // M6 Phase 2 (Rec 7/6): the transform and opacity
                // stacks. A pop on an empty stack is a no-op (a
                // malformed list must not take the frame down).
                // The clip stack above is the same pattern.
                DisplayItem::PushTransform { matrix, .. } => {
                    transform_stack.push(*matrix);
                    continue;
                }
                DisplayItem::PopTransform => {
                    transform_stack.pop();
                    continue;
                }
                DisplayItem::PushOpacity { opacity, .. } => {
                    opacity_stack.push(*opacity);
                    effective_opacity = opacity_stack.iter().product();
                    continue;
                }
                DisplayItem::PopOpacity => {
                    opacity_stack.pop();
                    effective_opacity = opacity_stack.iter().product();
                    continue;
                }
                // M6 Phase 3 (Rec 1): viewport-fixed scope. A pop
                // on an empty stack is a no-op, like the others.
                DisplayItem::PushFixed => {
                    fixed_depth += 1;
                    continue;
                }
                DisplayItem::PopFixed => {
                    fixed_depth = fixed_depth.saturating_sub(1);
                    continue;
                }
                _ => {}
            }
            if clip_empty {
                // The clip stack's rect intersection is empty:
                // nothing under it can paint.
                culled += 1;
                continue;
            }
            // The transform active for this item (Rec 7): the
            // stack top, or the identity. Item 0 (the canvas)
            // always sees the identity — no transform is pushed
            // before it.
            let current_transform = transform_stack
                .last()
                .copied()
                .unwrap_or_else(Affine::identity);
            // M6 Phase 3 (Rec 1): inside a fixed scope the item's
            // coordinates are viewport-space — translate by +scroll
            // after the page transform, so the shader's scroll
            // subtraction leaves them glued to the viewport (the
            // same pattern as `canvas_rect` for item 0).
            let effective_transform = if fixed_depth > 0 {
                current_transform.then(Affine::translate(scroll.0, scroll.1))
            } else {
                current_transform
            };
            // Item 0 is the canvas fill (DisplayList::build pushes
            // it first): translate it by the scroll so the shader's
            // subtraction leaves it covering the viewport. Every
            // other rect scrolls with the content. The canvas is
            // never culled — it is the viewport background.
            if i == 0 {
                let first = rect_vertices.len() as u32;
                let verts = rect_vertices_for(&canvas_rect(item, scroll), &Affine::identity(), 1.0);
                let count = verts.len() as u32;
                rect_vertices.extend(verts);
                if count > 0 {
                    extend_run(
                        &mut runs,
                        RunKind::Rect,
                        clip_index,
                        None,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                continue;
            }
            // CPU cull: an item fully outside the visible region
            // or the effective rect clip never uploads. The bounds
            // are the TRANSFORMED bounds (Rec 7) — an
            // untransformed rect would cull a rotated item that
            // still shows, or upload one that does not. Glyphs
            // have no item bounds — their quads are culled
            // per-glyph below.
            if let Some(bounds) = item.transformed_bounds(&effective_transform)
                && !bounds_visible(bounds, scissor, visible)
            {
                culled += 1;
                continue;
            }
            match item {
                DisplayItem::FillRect { .. }
                | DisplayItem::Caret { .. }
                | DisplayItem::SelectionRect { .. }
                | DisplayItem::Highlight { .. } => {
                    has_content = true;
                    let first = rect_vertices.len() as u32;
                    let snapped = snap_item(item, &effective_transform, scroll, scale);
                    let verts = rect_vertices_for(
                        snapped.as_ref().unwrap_or(item),
                        &effective_transform,
                        effective_opacity,
                    );
                    let count = verts.len() as u32;
                    rect_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        RunKind::Rect,
                        clip_index,
                        scissor,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                DisplayItem::RoundedRect { .. } => {
                    has_content = true;
                    let first = rounded_vertices.len() as u32;
                    let snapped = snap_item(item, &effective_transform, scroll, scale);
                    let verts = rounded_vertices_for(
                        snapped.as_ref().unwrap_or(item),
                        &effective_transform,
                        effective_opacity,
                    );
                    let count = verts.len() as u32;
                    rounded_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        RunKind::Rounded,
                        clip_index,
                        scissor,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                DisplayItem::BoxShadow { .. } => {
                    has_content = true;
                    let first = shadow_vertices.len() as u32;
                    let verts = shadow_vertices_for(item, &effective_transform, effective_opacity);
                    let count = verts.len() as u32;
                    shadow_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        RunKind::Shadow,
                        clip_index,
                        scissor,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                DisplayItem::Border { .. } => {
                    has_content = true;
                    let first = border_vertices.len() as u32;
                    let snapped = snap_item(item, &effective_transform, scroll, scale);
                    let verts = border_vertices_for(
                        snapped.as_ref().unwrap_or(item),
                        &effective_transform,
                        effective_opacity,
                    );
                    let count = verts.len() as u32;
                    border_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        RunKind::Border,
                        clip_index,
                        scissor,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                DisplayItem::VectorPath { vertices, .. } => {
                    has_content = true;
                    let first = vector_vertices.len() as u32;
                    let verts =
                        vector_vertices_for(vertices, &effective_transform, effective_opacity);
                    let count = verts.len() as u32;
                    vector_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        RunKind::Vector,
                        clip_index,
                        scissor,
                        first,
                        count,
                        None,
                        &mut merge_barrier,
                    );
                }
                DisplayItem::Glyphs { color, glyphs } => {
                    has_content = true;
                    for glyph in glyphs {
                        glyphs_in_list += 1;
                        // The wire key resolves back to a cache key
                        // through this renderer's font database. An
                        // unresolvable key (a font the renderer
                        // never loaded) is skipped like a cache
                        // miss — never drawn wrong.
                        let Some(mut cache_key) = glyph.key.to_cache_key(&self.font_ids) else {
                            continue;
                        };
                        // Rasterize at device size: font size
                        // and subpixel bins scale, the quad
                        // (below) divides placement back to
                        // list px. The atlas keys on the scaled
                        // cache key, so scales coexist.
                        if scale != 1.0 {
                            let size = f32::from_bits(cache_key.font_size_bits) * scale;
                            cache_key.font_size_bits = size.to_bits();
                            let bin = |pos: f32| match crate::subpixel_bin(pos * scale) {
                                0 => cosmic_text::SubpixelBin::Zero,
                                1 => cosmic_text::SubpixelBin::One,
                                2 => cosmic_text::SubpixelBin::Two,
                                _ => cosmic_text::SubpixelBin::Three,
                            };
                            cache_key.x_bin = bin(glyph.x);
                            cache_key.y_bin = bin(glyph.y);
                        }
                        let Some(image) = self
                            .swash
                            .get_image(&mut self.font_system, cache_key)
                            .as_ref()
                        else {
                            continue;
                        };
                        // Colour glyphs (emoji) go to the second
                        // atlas (Rec 11); subpixel masks are
                        // skipped and counted, not drawn wrong.
                        let Some(kind) = atlas_kind_for(image.content) else {
                            self.subpixel_skips += 1;
                            continue;
                        };
                        let placement = image.placement;
                        if placement.width == 0 || placement.height == 0 {
                            continue;
                        }
                        // A rasterised glyph whose data does not
                        // match its placement is corrupt input:
                        // skip it rather than slicing out of bounds.
                        let expected_len = match kind {
                            AtlasKind::Mask => {
                                (placement.width as usize).checked_mul(placement.height as usize)
                            }
                            AtlasKind::Colour => (placement.width as usize)
                                .checked_mul(placement.height as usize)
                                .and_then(|n| n.checked_mul(4)),
                        };
                        if expected_len != Some(image.data.len()) {
                            match kind {
                                AtlasKind::Mask => self.atlas_full_skips += 1,
                                AtlasKind::Colour => self.colour_atlas_full_skips += 1,
                            }
                            continue;
                        }
                        let (gx0, gy0, gx1, gy1) = glyph_quad_scaled(glyph, placement, scale);
                        // The quad's corners through the current
                        // transform (Rec 7): a rotated glyph stays
                        // a rotated quad — the AABB alone would
                        // smear it into a rectangle. The cull uses
                        // the transformed AABB; the vertices use
                        // the exact corners.
                        let corners = [
                            xform([gx0, gy0], &effective_transform),
                            xform([gx1, gy0], &effective_transform),
                            xform([gx0, gy1], &effective_transform),
                            xform([gx1, gy1], &effective_transform),
                        ];
                        let min_x = corners.iter().map(|c| c[0]).fold(f32::INFINITY, f32::min);
                        let max_x = corners
                            .iter()
                            .map(|c| c[0])
                            .fold(f32::NEG_INFINITY, f32::max);
                        let min_y = corners.iter().map(|c| c[1]).fold(f32::INFINITY, f32::min);
                        let max_y = corners
                            .iter()
                            .map(|c| c[1])
                            .fold(f32::NEG_INFINITY, f32::max);
                        // Per-quad cull: a glyph fully outside the
                        // visible region or the clip rect never
                        // uploads (its atlas slot stays free).
                        if !bounds_visible(
                            [min_x, min_y, max_x - min_x, max_y - min_y],
                            scissor,
                            visible,
                        ) {
                            culled += 1;
                            continue;
                        }
                        // Allocate in the glyph's own atlas (Rec
                        // 11): growth before eviction, in-use
                        // glyphs never evicted, allocation failure
                        // skips just this glyph.
                        let is_new = match kind {
                            AtlasKind::Mask => !self.mask_atlas.contains(&cache_key),
                            AtlasKind::Colour => !self.colour_atlas.contains(&cache_key),
                        };
                        let rect = match kind {
                            AtlasKind::Mask => self.mask_atlas.allocate(
                                cache_key,
                                placement.width,
                                placement.height,
                            ),
                            AtlasKind::Colour => self.colour_atlas.allocate(
                                cache_key,
                                placement.width,
                                placement.height,
                            ),
                        };
                        let Some(rect) = rect else {
                            match kind {
                                AtlasKind::Mask => self.atlas_full_skips += 1,
                                AtlasKind::Colour => self.colour_atlas_full_skips += 1,
                            }
                            continue;
                        };
                        if is_new {
                            match kind {
                                AtlasKind::Mask => {
                                    upload_glyph(queue, &self.atlas_texture, rect, &image.data);
                                    atlas_uploads += 1;
                                }
                                AtlasKind::Colour => {
                                    upload_colour_glyph(
                                        queue,
                                        &self.colour_atlas_texture,
                                        rect,
                                        &image.data,
                                    );
                                    colour_uploads += 1;
                                }
                            }
                        }
                        // UVs are over the texture size (2048):
                        // the textures are allocated at the maximum
                        // up front, so growth never moves a UV.
                        let (u0, v0) = (
                            rect.x as f32 / ATLAS_TEXTURE_SIZE as f32,
                            rect.y as f32 / ATLAS_TEXTURE_SIZE as f32,
                        );
                        let (u1, v1) = (
                            (rect.x + rect.w) as f32 / ATLAS_TEXTURE_SIZE as f32,
                            (rect.y + rect.h) as f32 / ATLAS_TEXTURE_SIZE as f32,
                        );
                        let c = dim(*color, effective_opacity);
                        let first = glyph_vertices.len() as u32;
                        glyph_vertices.extend([
                            GlyphVertex {
                                pos: corners[0],
                                uv: [u0, v0],
                                color: c,
                            },
                            GlyphVertex {
                                pos: corners[1],
                                uv: [u1, v0],
                                color: c,
                            },
                            GlyphVertex {
                                pos: corners[2],
                                uv: [u0, v1],
                                color: c,
                            },
                            GlyphVertex {
                                pos: corners[1],
                                uv: [u1, v0],
                                color: c,
                            },
                            GlyphVertex {
                                pos: corners[3],
                                uv: [u1, v1],
                                color: c,
                            },
                            GlyphVertex {
                                pos: corners[2],
                                uv: [u0, v1],
                                color: c,
                            },
                        ]);
                        // One run per glyph: `extend_run` merges
                        // contiguous same-pipeline runs, and mask
                        // and colour glyphs must never merge (they
                        // draw from different atlases).
                        extend_run(
                            &mut runs,
                            match kind {
                                AtlasKind::Mask => RunKind::Glyph,
                                AtlasKind::Colour => RunKind::ColourGlyph,
                            },
                            clip_index,
                            scissor,
                            first,
                            6,
                            None,
                            &mut merge_barrier,
                        );
                    }
                }
                DisplayItem::Image { resource, .. }
                | DisplayItem::Blob { resource, .. }
                | DisplayItem::MaskedImage { resource, .. } => {
                    has_content = true;
                    // Resolve the id in the resource table. A
                    // missing resource or mismatched pixels is
                    // skipped and counted — the shell validates
                    // first, so this is a bug or a race, and a
                    // skipped image must never take the frame down
                    // with it. Culled images never reach this
                    // branch at all (the bounds check above): a
                    // culled image is neither uploaded nor bound.
                    let Some(Resource::Image {
                        width,
                        height,
                        rgba,
                    }) = resources.get(*resource)
                    else {
                        self.image_skips += 1;
                        continue;
                    };
                    if rgba.len() != (*width as usize) * (*height as usize) * 4 {
                        self.image_skips += 1;
                        continue;
                    }
                    // The draw scale for mip selection (Rec 12):
                    // the item's draw size over the texture's
                    // native size, smaller axis — the level must
                    // not be coarser than the tighter axis needs.
                    let (draw_width, draw_height) = match item {
                        DisplayItem::Image { width, height, .. }
                        | DisplayItem::Blob { width, height, .. }
                        | DisplayItem::MaskedImage { width, height, .. } => (*width, *height),
                        _ => unreachable!("image branch"),
                    };
                    let scale = (draw_width / *width as f32).min(draw_height / *height as f32);
                    if self.image_meta.is_dirty(*resource)
                        && self.image_meta.dimensions(*resource) == Some((*width, *height))
                    {
                        // Animated frame advance (Rec 12): the
                        // table already holds the new frame's
                        // pixels, so re-upload just this image's
                        // mip chain into its existing texture.
                        if let Some(entry) = self.image_textures.get(resource) {
                            let decoded = DecodedImage {
                                width: *width,
                                height: *height,
                                rgba: rgba.clone(),
                            };
                            let chain = build_mip_chain(&decoded);
                            upload_image_mips(queue, &entry.texture, &chain);
                            image_uploads += 1;
                        }
                        self.image_meta.clear_dirty(*resource);
                        self.image_meta.touch(*resource);
                    } else if !self.image_meta.contains(*resource)
                        || self.image_meta.dimensions(*resource) != Some((*width, *height))
                    {
                        // First sight: build the mip chain, evict
                        // LRU textures not drawn this frame until
                        // it fits under the 64 MiB cap, then upload
                        // every level and keep one bind group per
                        // level (each viewing only that level).
                        let decoded = DecodedImage {
                            width: *width,
                            height: *height,
                            rgba: rgba.clone(),
                        };
                        let chain = build_mip_chain(&decoded);
                        let chain_bytes = mip_chain_bytes(&chain);
                        for evicted in self.image_meta.evict_for(chain_bytes, IMAGE_CACHE_BYTE_CAP)
                        {
                            self.image_textures.remove(&evicted);
                        }
                        let mip_levels = chain.len() as u32;
                        let texture = device.create_texture(&wgpu::TextureDescriptor {
                            label: Some("pluto image texture"),
                            size: wgpu::Extent3d {
                                width: *width,
                                height: *height,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: mip_levels,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: image_texture_format(self.target_format),
                            usage: wgpu::TextureUsages::TEXTURE_BINDING
                                | wgpu::TextureUsages::COPY_DST,
                            view_formats: &[],
                        });
                        upload_image_mips(queue, &texture, &chain);
                        image_uploads += 1;
                        let bind_groups = (0..mip_levels)
                            .map(|level| {
                                let view = texture.create_view(&wgpu::TextureViewDescriptor {
                                    label: Some("pluto image mip view"),
                                    base_mip_level: level,
                                    mip_level_count: Some(1),
                                    ..Default::default()
                                });
                                device.create_bind_group(&wgpu::BindGroupDescriptor {
                                    label: Some("pluto image bind group"),
                                    layout: &self.atlas_bind_group_layout,
                                    entries: &[
                                        wgpu::BindGroupEntry {
                                            binding: 0,
                                            resource: wgpu::BindingResource::TextureView(&view),
                                        },
                                        wgpu::BindGroupEntry {
                                            binding: 1,
                                            resource: wgpu::BindingResource::Sampler(
                                                &self.atlas_sampler,
                                            ),
                                        },
                                    ],
                                })
                            })
                            .collect();
                        self.image_textures.insert(
                            *resource,
                            CachedImage {
                                texture,
                                bind_groups,
                            },
                        );
                        self.image_meta.register(*resource, chain_bytes, mip_levels);
                        self.image_meta.set_dimensions(*resource, (*width, *height));
                    } else {
                        self.image_meta.touch(*resource);
                    }
                    // Pick the mip level for this draw's scale and
                    // record one draw for this item (its level's
                    // bind group + vertex range).
                    let mip_levels = self.image_meta.mip_levels(*resource).unwrap_or(1);
                    let level = mip_level_for_scale(scale, mip_levels.saturating_sub(1));
                    let Some(entry) = self.image_textures.get(resource) else {
                        self.image_skips += 1;
                        continue;
                    };
                    let Some(bind_group) = entry.bind_groups.get(level as usize) else {
                        self.image_skips += 1;
                        continue;
                    };
                    // The borrow of `self.image_textures` ends
                    // before the next iteration mutates it: clone
                    // the bind group out here.
                    let bind_group = bind_group.clone();
                    let first = image_vertices.len() as u32;
                    // Mask tiles carry their background colour in
                    // the vertex colour (alpha scaled by group
                    // opacity); plain images are white/opacity.
                    let (vertex_color, run_kind) = match item {
                        DisplayItem::MaskedImage { color, .. } => {
                            let mut c = *color;
                            c[3] *= effective_opacity;
                            (c, RunKind::MaskImage)
                        }
                        _ => ([1.0, 1.0, 1.0, effective_opacity], RunKind::Image),
                    };
                    let verts =
                        image_vertices_for(item, vertex_color, &effective_transform);
                    let count = verts.len() as u32;
                    image_vertices.extend(verts);
                    extend_run(
                        &mut runs,
                        run_kind,
                        clip_index,
                        scissor,
                        first,
                        count,
                        Some(bind_group),
                        &mut merge_barrier,
                    );
                }
                // Record 115: the backdrop split point — every
                // run so far is this element's backdrop. The
                // generic bounds cull above already dropped
                // off-screen items, so a recorded backdrop is
                // visible. The rect rides through the box's page
                // transform like every other item's bounds (the
                // AABB of the transformed rect; the radii scale
                // by the transform's per-axis stretch — the same
                // approximation `rounded_vertices_for` uses).
                DisplayItem::BackdropFilter {
                    x,
                    y,
                    width,
                    height,
                    radii,
                    filters,
                } => {
                    let bounds = item
                        .transformed_bounds(&effective_transform)
                        .unwrap_or([*x, *y, *width, *height]);
                    merge_barrier = true;
                    backdrops.push(BackdropRun {
                        run_index: runs.len(),
                        rect: bounds,
                        radii: radii.map(|r| scale_radii(r, &effective_transform)),
                        filters: filters.clone(),
                        clip: clip_index,
                        scissor,
                    });
                }
                DisplayItem::PushClip { .. }
                | DisplayItem::PopClip
                | DisplayItem::PushTransform { .. }
                | DisplayItem::PopTransform
                | DisplayItem::PushOpacity { .. }
                | DisplayItem::PopOpacity
                | DisplayItem::PushFixed
                | DisplayItem::PopFixed => {
                    unreachable!("stack items handled above")
                }
                // A frame marker that reaches the renderer is
                // an iframe with no live child composited yet:
                // it paints nothing.
                DisplayItem::FrameMarker { .. } => {}
            }
        }

        // The post-shadow cutoff (google.com 2026-11-28): a run
        // whose vertex range exceeds its buffer aborts the render
        // pass at that draw on some drivers, taking every later
        // draw with it — and the frame then sticks, because the
        // next identical frame is clean-skipped (see the identity
        // check above). Validate every run's range here, loudly,
        // and clamp it to the buffer instead of submitting an
        // out-of-range draw.
        let buffer_len = |kind: RunKind| -> u32 {
            match kind {
                RunKind::Rect => rect_vertices.len() as u32,
                RunKind::Vector => vector_vertices.len() as u32,
                RunKind::Glyph | RunKind::ColourGlyph => glyph_vertices.len() as u32,
                RunKind::Image | RunKind::MaskImage => image_vertices.len() as u32,
                RunKind::Rounded => rounded_vertices.len() as u32,
                RunKind::Shadow => shadow_vertices.len() as u32,
                RunKind::Border => border_vertices.len() as u32,
            }
        };
        for run in runs.iter_mut() {
            let len = buffer_len(run.kind);
            if run.first_vertex > len || run.first_vertex + run.vertex_count > len {
                eprintln!(
                    "[pluto-paint] run out of range: {:?} {}..{} exceeds buffer len {len} (clamped)",
                    run.kind,
                    run.first_vertex,
                    run.first_vertex + run.vertex_count
                );
                run.vertex_count = len.saturating_sub(run.first_vertex);
            }
        }
        if std::env::var_os("PLUTO_PAINT_DEBUG").is_some_and(|v| v == "1") {
            let mut counts: [usize; 8] = [0; 8];
            for run in &runs {
                let slot = match run.kind {
                    RunKind::Rect => 0,
                    RunKind::Vector => 1,
                    RunKind::Glyph => 2,
                    RunKind::ColourGlyph => 3,
                    RunKind::Image | RunKind::MaskImage => 4,
                    RunKind::Rounded => 5,
                    RunKind::Shadow => 6,
                    RunKind::Border => 7,
                };
                counts[slot] += 1;
            }
            eprintln!(
                "[pluto-paint] prepare: {} runs (rect {} vector {} glyph {} colour-glyph {} image {} rounded {} shadow {} border {}), vertices rect {} vector {} glyph {} image {} rounded {} shadow {} border {}",
                runs.len(),
                counts[0],
                counts[1],
                counts[2],
                counts[3],
                counts[4],
                counts[5],
                counts[6],
                counts[7],
                rect_vertices.len(),
                vector_vertices.len(),
                glyph_vertices.len(),
                image_vertices.len(),
                rounded_vertices.len(),
                shadow_vertices.len(),
                border_vertices.len(),
            );
        }

        self.runs = runs;
        self.backdrops = backdrops;
        // Record 115: the blit quad for the backdrop path — the
        // visible page region in page coordinates, UV 0..1 over
        // the page texture. The image pipeline's vertex shader
        // maps page coords through the viewport uniform, so this
        // quad lands exactly on the widget. No backdrops, no
        // buffer (the blit never runs).
        self.blit_buffer = if self.backdrops.is_empty() {
            None
        } else {
            let verts = [
                ImageVertex {
                    pos: [scroll.0, scroll.1],
                    uv: [0.0, 0.0],
                    color: [1.0; 4],
                },
                ImageVertex {
                    pos: [scroll.0 + viewport.0, scroll.1],
                    uv: [1.0, 0.0],
                    color: [1.0; 4],
                },
                ImageVertex {
                    pos: [scroll.0, scroll.1 + viewport.1],
                    uv: [0.0, 1.0],
                    color: [1.0; 4],
                },
                ImageVertex {
                    pos: [scroll.0 + viewport.0, scroll.1],
                    uv: [1.0, 0.0],
                    color: [1.0; 4],
                },
                ImageVertex {
                    pos: [scroll.0 + viewport.0, scroll.1 + viewport.1],
                    uv: [1.0, 1.0],
                    color: [1.0; 4],
                },
                ImageVertex {
                    pos: [scroll.0, scroll.1 + viewport.1],
                    uv: [0.0, 1.0],
                    color: [1.0; 4],
                },
            ];
            Some(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("pluto backdrop blit vertices"),
                    contents: bytemuck::cast_slice(&verts),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
            )
        };
        self.clip_groups = clip_groups;
        self.items_culled = culled;
        self.rect_buffer = make_buffer(device, "pluto rect vertices", &rect_vertices);
        self.vector_buffer = make_buffer(device, "pluto vector vertices", &vector_vertices);
        self.glyph_buffer = make_buffer(device, "pluto glyph vertices", &glyph_vertices);
        self.image_buffer = make_buffer(device, "pluto image vertices", &image_vertices);
        self.rounded_buffer = make_buffer(device, "pluto rounded vertices", &rounded_vertices);
        self.shadow_buffer = make_buffer(device, "pluto shadow vertices", &shadow_vertices);
        self.border_buffer = make_buffer(device, "pluto border vertices", &border_vertices);

        // Frame instrumentation (Stage 8 Rec 5, report §i).
        if let Ok(mut counters) = perf::global().lock() {
            counters.frames_produced += 1;
            counters.items_culled = culled;
            counters.atlas_uploads = atlas_uploads;
            counters.atlas_evictions = self.mask_atlas.evictions() + self.colour_atlas.evictions();
            counters.atlas_growths =
                (self.mask_atlas.growths() + self.colour_atlas.growths()) as u64;
            counters.colour_atlas_uploads = colour_uploads;
            counters.colour_glyphs_skipped = self.colour_atlas_full_skips as u64;
            counters.glyphs_skipped = (self.atlas_full_skips + self.colour_atlas_full_skips) as u64;
            counters.image_cache_evictions = self.image_meta.evictions();
            counters.image_cache_bytes = self.image_meta.bytes_used();
            counters.image_uploads = image_uploads;
            counters.display_list_items = list.0.len();
            counters.display_list_glyphs = glyphs_in_list;
            counters.display_list_resources = resources.len();
            counters.note_damage(list.1, viewport);
            counters.note_frame(has_content);
        }
        perf::record_span(
            SpanKind::ShellPrepare,
            started.elapsed().as_secs_f32() * 1000.0,
        );
    }

    /// Draw the prepared frame (Record 115: this now owns the
    /// render passes — it takes the encoder + target instead of
    /// an already-begun pass, because the backdrop path ends the
    /// page pass mid-frame for its capture + blur + composite).
    /// `widget` is the target rect `(x, y, w, h)` in physical
    /// pixels and `scale` the physical-per-layout-px factor (the
    /// caller derives it from its clip bounds).
    ///
    /// Without `backdrop-filter` the frame is one pass straight
    /// into the caller's target — identical to before Record
    /// 115. With backdrops the frame renders into the cached
    /// page texture, split at each backdrop item (see
    /// [`Self::render_with_backdrops`]), and is blitted to the
    /// target at the end.
    pub fn render(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        widget: (u32, u32, u32, u32),
        scale: f32,
    ) {
        let started = Instant::now();
        if self.backdrops.is_empty() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto web viewport pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(
                widget.0 as f32,
                widget.1 as f32,
                widget.2 as f32,
                widget.3 as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(widget.0, widget.1, widget.2, widget.3);
            self.draw_runs(&mut pass, 0..self.runs.len(), widget, scale);
        } else {
            self.render_with_backdrops(encoder, target, widget, scale);
        }
        perf::record_span(
            SpanKind::ShellEncode,
            started.elapsed().as_secs_f32() * 1000.0,
        );
    }

    /// Draw a slice of the prepared runs into an already-begun
    /// pass, in paint order (Stage 8 Rec 3/4): each run sets its
    /// scissor (page-space rect → target pixels, or the whole
    /// widget when the run has none), its pipeline, and its bind
    /// groups — the clip group at group 1 (rect/rounded/
    /// shadow) or group 2 (glyph/image). `widget` is the pass
    /// target's rect in physical pixels — the swapchain widget,
    /// or `(0, 0, w, h)` for the page texture; the viewport /
    /// scissor the caller set before the call is the outer
    /// bound, and every run scissor is inside it.
    fn draw_runs(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        range: std::ops::Range<usize>,
        widget: (u32, u32, u32, u32),
        scale: f32,
    ) {
        // Opt-in per-run trace (`PLUTO_PAINT_DEBUG=1`): which
        // draws execute, in order, with their vertex ranges and
        // scissors — the evidence for the post-shadow cutoff
        // (google.com 2026-11-28), where the draws after the first
        // BoxShadow never appeared on-box.
        let debug = std::env::var_os("PLUTO_PAINT_DEBUG").is_some_and(|v| v == "1");
        for (i, run) in self.runs[range.clone()].iter().enumerate() {
            let run_i = range.start + i;
            if debug {
                eprintln!(
                    "[pluto-paint] run {run_i} {:?} verts {}..{} clip {} scissor {:?}",
                    run.kind,
                    run.first_vertex,
                    run.first_vertex + run.vertex_count,
                    run.clip,
                    run.scissor
                );
            }
            // The run's page-space scissor to target pixels, or
            // the whole widget when the run has none. A scissor
            // that rounds to empty skips the run — never a
            // zero-size scissor.
            let scissor = match run.scissor {
                Some(rect) => match scissor_physical(rect, self.scroll, widget, scale) {
                    Some(s) => s,
                    None => continue,
                },
                None => widget,
            };
            pass.set_scissor_rect(scissor.0, scissor.1, scissor.2, scissor.3);
            let range = run.first_vertex..run.first_vertex + run.vertex_count;
            match run.kind {
                RunKind::Rect => {
                    let Some(buffer) = &self.rect_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.rect_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Vector => {
                    let Some(buffer) = &self.vector_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.vector_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Glyph => {
                    let Some(buffer) = &self.glyph_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.glyph_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_bind_group(1, &self.atlas_bind_group, &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::ColourGlyph => {
                    let Some(buffer) = &self.glyph_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.colour_glyph_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_bind_group(1, &self.colour_atlas_bind_group, &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Image | RunKind::MaskImage => {
                    let Some(buffer) = &self.image_buffer else {
                        continue;
                    };
                    let Some(bind_group) = &run.image_bind_group else {
                        continue;
                    };
                    pass.set_pipeline(if run.kind == RunKind::MaskImage {
                        &self.mask_pipeline
                    } else {
                        &self.image_pipeline
                    });
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_bind_group(1, bind_group, &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Rounded => {
                    let Some(buffer) = &self.rounded_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.rounded_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Shadow => {
                    let Some(buffer) = &self.shadow_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.shadow_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
                RunKind::Border => {
                    let Some(buffer) = &self.border_buffer else {
                        continue;
                    };
                    pass.set_pipeline(&self.border_pipeline);
                    pass.set_bind_group(0, &self.clip_groups[run.clip], &[]);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.draw(range, 0..1);
                }
            }
        }
    }

    /// The backdrop path (Record 115): render the frame into
    /// the cached page texture, split at each backdrop item, and
    /// blit to the target. At each split the page texture holds
    /// exactly the element's backdrop (every run before it in
    /// paint order), so the capture is a read of that texture —
    /// no copy of the swapchain, which the shell may not offer
    /// as `COPY_SRC`. The first segment clears the page texture
    /// (white — the canvas fill covers the viewport anyway);
    /// later segments load it. The blit is one textured quad
    /// through the image pipeline.
    fn render_with_backdrops(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        widget: (u32, u32, u32, u32),
        scale: f32,
    ) {
        let (w, h) = (widget.2, widget.3);
        if w == 0 || h == 0 {
            return;
        }
        // Ensure the cached targets match the widget size.
        let (page_texture, temp_a, page_view, page_bind_group, temp_a_view, temp_b_view) = {
            let mut guard = self.backdrop_state.lock().unwrap();
            if guard.as_ref().is_none_or(|s| s.width != w || s.height != h) {
                *guard = Some(BackdropState::new(
                    &self.device,
                    &self.atlas_sampler,
                    &self.atlas_bind_group_layout,
                    w,
                    h,
                ));
            }
            let state = guard.as_ref().unwrap();
            (
                state.page_texture.clone(),
                state.temp_a.clone(),
                state.page_view.clone(),
                state.page_bind_group.clone(),
                state.temp_a_view.clone(),
                state.temp_b_view.clone(),
            )
        };
        let page_widget = (0, 0, w, h);
        let mut next_run = 0usize;
        let mut first_segment = true;
        for bd in &self.backdrops {
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pluto backdrop page pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &page_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: if first_segment {
                                wgpu::LoadOp::Clear(wgpu::Color::WHITE)
                            } else {
                                wgpu::LoadOp::Load
                            },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, w, h);
                self.draw_runs(&mut pass, next_run..bd.run_index, page_widget, scale);
            }
            first_segment = false;
            next_run = bd.run_index;
            self.apply_backdrop(
                encoder,
                &page_texture,
                &temp_a,
                &page_view,
                &temp_a_view,
                &temp_b_view,
                bd,
                widget,
                scale,
            );
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto backdrop page pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &page_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, w, h);
            self.draw_runs(&mut pass, next_run..self.runs.len(), page_widget, scale);
        }
        // Blit the page texture to the swapchain target: one
        // textured quad through the image pipeline (clip group
        // 0 is the empty clip — no clip test on the blit).
        let Some(clip0) = self.clip_groups.first() else {
            return;
        };
        let Some(blit) = &self.blit_buffer else {
            return;
        };
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto backdrop blit pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(
                widget.0 as f32,
                widget.1 as f32,
                widget.2 as f32,
                widget.3 as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(widget.0, widget.1, widget.2, widget.3);
            pass.set_pipeline(&self.image_pipeline);
            pass.set_bind_group(0, clip0, &[]);
            pass.set_bind_group(1, &page_bind_group, &[]);
            pass.set_vertex_buffer(0, blit.slice(..));
            pass.draw(0..6, 0..1);
        }
    }

    /// Apply one backdrop item (Record 115): blur the page
    /// texture into the temps when a `blur()` is present, then
    /// composite the filtered backdrop back into the page
    /// texture, clipped to the element's border box. Both the
    /// blur and the composite are scissored to the element's
    /// rect (the blur expanded by 3σ, so its kernel still sees
    /// the backdrop just outside the box) — a fullscreen blur
    /// per backdrop would cost the whole frame on every frame.
    #[allow(clippy::too_many_arguments)] // the encoder, the
    // page/temp texture handles, the run record and the
    // widget/scale are all genuinely needed here; bundling
    // them would hide which handle is which.
    fn apply_backdrop(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        page_texture: &wgpu::Texture,
        temp_a: &wgpu::Texture,
        page_view: &wgpu::TextureView,
        temp_a_view: &wgpu::TextureView,
        temp_b_view: &wgpu::TextureView,
        bd: &BackdropRun,
        widget: (u32, u32, u32, u32),
        scale: f32,
    ) {
        let (sigma, ops) = backdrop_split_filters(&bd.filters);
        let (w, h) = (widget.2 as f32, widget.3 as f32);
        // The element rect in page-texture pixels.
        let Some(phys) = scissor_physical(bd.rect, self.scroll, (0, 0, widget.2, widget.3), scale)
        else {
            return;
        };
        let src_view = if sigma > 0.0 {
            let (sigma, taps) = backdrop_blur_params(sigma);
            // The blur kernel reaches 3σ past the rect in each
            // direction; scissor the passes to that expanded
            // rect so the work stays proportional to the
            // element, not the page.
            let margin = (3.0 * sigma * scale).ceil() as u32;
            let mx0 = phys.0.saturating_sub(margin);
            let my0 = phys.1.saturating_sub(margin);
            let mx1 = (phys.0 + phys.2 + margin).min(widget.2);
            let my1 = (phys.1 + phys.3 + margin).min(widget.3);
            let blur_scissor = (mx0, my0, mx1 - mx0, my1 - my0);
            self.blur_pass(
                encoder,
                page_view,
                temp_a_view,
                [1.0, 0.0],
                sigma,
                taps,
                (w, h),
                blur_scissor,
            );
            self.blur_pass(
                encoder,
                temp_a_view,
                temp_b_view,
                [0.0, 1.0],
                sigma,
                taps,
                (w, h),
                blur_scissor,
            );
            temp_b_view
        } else {
            // No blur: the composite would sample the page
            // texture while writing it — a same-pass usage
            // conflict (a texture cannot be both sampled and a
            // colour target in one pass). Copy the element's
            // rect to temp A first and sample that instead.
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: page_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: phys.0,
                        y: phys.1,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: temp_a,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: phys.0,
                        y: phys.1,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: phys.2,
                    height: phys.3,
                    depth_or_array_layers: 1,
                },
            );
            temp_a_view
        };
        // The composite scissor is the element rect under the
        // clip active at the item (the shader discards outside
        // the rect itself; the scissor bounds the work).
        let clip_phys = bd
            .scissor
            .and_then(|r| scissor_physical(r, self.scroll, (0, 0, widget.2, widget.3), scale));
        let scissor = match clip_phys {
            Some(c) => {
                let x0 = phys.0.max(c.0);
                let y0 = phys.1.max(c.1);
                let x1 = (phys.0 + phys.2).min(c.0 + c.2);
                let y1 = (phys.1 + phys.3).min(c.1 + c.3);
                if x1 <= x0 || y1 <= y0 {
                    return;
                }
                (x0, y0, x1 - x0, y1 - y0)
            }
            None => phys,
        };
        let (radii_a, radii_b) = match bd.radii {
            Some(r) => (
                [r.top_left.0, r.top_left.1, r.top_right.0, r.top_right.1],
                [
                    r.bottom_right.0,
                    r.bottom_right.1,
                    r.bottom_left.0,
                    r.bottom_left.1,
                ],
            ),
            None => ([0.0; 4], [0.0; 4]),
        };
        let mut ops_arr = [[0.0f32; 4]; BACKDROP_MAX_OPS];
        for (i, op) in ops.iter().enumerate() {
            ops_arr[i] = [op[0], op[1], 0.0, 0.0];
        }
        let params = CompositeParams {
            rect: bd.rect,
            radii_a,
            radii_b,
            tex_size: [w, h],
            op_count: ops.len() as u32,
            _pad: 0,
            ops: ops_arr,
        };
        let uniform = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("pluto backdrop composite params"),
                contents: bytemuck::cast_slice(&[params]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto backdrop composite bind group"),
            layout: &self.backdrop_tex_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.atlas_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pluto backdrop composite pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: page_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, w, h, 0.0, 1.0);
        pass.set_scissor_rect(scissor.0, scissor.1, scissor.2, scissor.3);
        pass.set_pipeline(&self.composite_pipeline);
        pass.set_bind_group(0, &self.clip_groups[bd.clip], &[]);
        pass.set_bind_group(1, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// One 1-D Gaussian pass (Record 115): `src` → `dst`,
    /// fullscreen triangle, scissored to `scissor` (the
    /// element's rect expanded by the kernel radius — every
    /// texel the composite can sample is inside it).
    #[allow(clippy::too_many_arguments)] // one arg per blur
    // pass input (source/dest views, direction, sigma, taps,
    // texture size, scissor); a params struct would just
    // rename the same fields.
    fn blur_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src_view: &wgpu::TextureView,
        dst_view: &wgpu::TextureView,
        direction: [f32; 2],
        sigma: f32,
        taps: u32,
        size: (f32, f32),
        scissor: (u32, u32, u32, u32),
    ) {
        let params = BlurParams {
            direction,
            texel: [1.0 / size.0, 1.0 / size.1],
            sigma,
            taps,
        };
        let uniform = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("pluto backdrop blur params"),
                contents: bytemuck::cast_slice(&[params]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pluto backdrop blur bind group"),
            layout: &self.backdrop_tex_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.atlas_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pluto backdrop blur pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, size.0, size.1, 0.0, 1.0);
        pass.set_scissor_rect(scissor.0, scissor.1, scissor.2, scissor.3);
        pass.set_pipeline(&self.blur_pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DisplayItem;
    use cosmic_text::{Attrs, Buffer, Metrics, Shaping};
    use pluto_layout::{LayoutTree, Theme};

    #[test]
    fn aa_and_snap_follow_display_scale() {
        assert_eq!(aa_half_width(1.0), 0.5);
        assert_eq!(aa_half_width(2.0), 0.25);
        assert_eq!(aa_half_width(0.0), 0.5);
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        // 1px divider at x=10.3, scale 2: edges snap to
        // device grid (multiples of 0.5), width stays 1.
        let item = DisplayItem::FillRect {
            x: 10.3,
            y: 5.2,
            width: 1.0,
            height: 40.0,
            color: [0.0; 4],
        };
        match snap_item(&item, &Affine::identity(), (0.0, 0.0), 2.0) {
            Some(DisplayItem::FillRect {
                x,
                y,
                width,
                height,
                ..
            }) => {
                assert_eq!((x, width), (10.5, 1.0));
                assert_eq!((y, height), (5.0, 40.0));
            }
            other => panic!("expected snapped fill, got {other:?}"),
        }
        // Large background does not snap.
        let big = DisplayItem::FillRect {
            x: 10.3,
            y: 5.2,
            width: 100.0,
            height: 40.0,
            color: [0.0; 4],
        };
        assert!(snap_item(&big, &Affine::identity(), (0.0, 0.0), 2.0).is_none());
        // Rotated transform never snaps.
        let rot = Affine {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            e: 0.0,
            f: 0.0,
        };
        assert!(snap_item(&item, &rot, (0.0, 0.0), 2.0).is_none());
        // Border ring: fractional origin, 1px widths at
        // scale 2 snap outer+inner to the 0.5 grid.
        let border = DisplayItem::Border {
            x: 10.3,
            y: 10.3,
            width: 50.0,
            height: 30.0,
            widths: [1.0; 4],
            radii: ResolvedCorners::ZERO,
            color: [0.0; 4],
        };
        match snap_item(&border, &Affine::identity(), (0.0, 0.0), 2.0) {
            Some(DisplayItem::Border { x, y, widths, .. }) => {
                assert_eq!((x, y), (10.5, 10.5));
                assert_eq!(widths, [1.0; 4]);
            }
            other => panic!("expected snapped border, got {other:?}"),
        }
        // Hairline 0.4px at scale 2 = 0.8 device px: kept at
        // 1 device px (0.5 list px), not vanished.
        let hair = DisplayItem::FillRect {
            x: 10.1,
            y: 0.0,
            width: 0.4,
            height: 10.0,
            color: [0.0; 4],
        };
        match snap_item(&hair, &Affine::identity(), (0.0, 0.0), 2.0) {
            Some(DisplayItem::FillRect { width, .. }) => {
                assert!(width >= 0.5, "hairline kept: {width}")
            }
            other => panic!("expected snapped hairline, got {other:?}"),
        }
        // Glyph quad: device placement divides back to list px.
        let glyph = PaintGlyph {
            x: 10.0,
            y: 20.0,
            key: crate::GlyphKey {
                font_id: 0,
                glyph_id: 1,
                font_size_bits: 32.0f32.to_bits(),
                x_bin: 0,
                y_bin: 0,
                font_weight: 400,
                flags: 0,
            },
        };
        let placement = cosmic_text::Placement {
            left: 2,
            top: 24,
            width: 16,
            height: 28,
        };
        assert_eq!(
            glyph_quad_scaled(&glyph, placement, 2.0),
            (11.0, 8.0, 19.0, 22.0)
        );
    }

    /// Real cache keys, shaped from a real font (DejaVu ships in the
    /// sandbox), so the test does not guess at `CacheKey`'s fields.
    fn shaped_keys() -> Vec<cosmic_text::CacheKey> {
        let mut font_system = FontSystem::new();
        let mut buffer = Buffer::new(&mut font_system, Metrics::new(16.0, 19.2));
        buffer.set_text(
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            &Attrs::new(),
            Shaping::Advanced,
            None,
        );
        buffer.set_size(None, None);
        buffer.shape_until_scroll(&mut font_system, false);
        let mut keys = Vec::new();
        for run in buffer.layout_runs() {
            for g in run.glyphs {
                keys.push(g.physical((0.0, 0.0), 1.0).cache_key);
            }
        }
        keys
    }

    #[test]
    fn rect_vertices_cover_the_rect() {
        let verts = rect_vertices_for(
            &DisplayItem::FillRect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
                color: [1.0, 0.0, 0.0, 1.0],
            },
            &Affine::identity(),
            1.0,
        );
        assert_eq!(verts.len(), 6);
        let xs: Vec<f32> = verts.iter().map(|v| v.pos[0]).collect();
        let ys: Vec<f32> = verts.iter().map(|v| v.pos[1]).collect();
        assert!(xs.contains(&10.0) && xs.contains(&40.0));
        assert!(ys.contains(&20.0) && ys.contains(&60.0));
        assert!(verts.iter().all(|v| v.color == [1.0, 0.0, 0.0, 1.0]));
        assert!(
            rect_vertices_for(
                &DisplayItem::Glyphs {
                    color: [0.0; 4],
                    glyphs: vec![],
                },
                &Affine::identity(),
                1.0,
            )
            .is_empty()
        );
    }

    #[test]
    fn rect_vertices_apply_transform_and_opacity() {
        // M6 Phase 2 (Rec 6/7): a 90-degree rotation about the
        // origin maps the rect's corners, and a group opacity of
        // 0.5 halves the vertex alpha — the two mechanisms ride
        // together in one helper, so they are tested together.
        let verts = rect_vertices_for(
            &DisplayItem::FillRect {
                x: 10.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
                color: [1.0, 0.0, 0.0, 1.0],
            },
            &Affine::rotate(90.0),
            0.5,
        );
        assert_eq!(verts.len(), 6);
        // (10, 0) rotates to (0, 10); (30, 10) to (-10, 30).
        let pts: Vec<[f32; 2]> = verts.iter().map(|v| v.pos).collect();
        assert!(
            pts.iter()
                .any(|p| (p[0] - 0.0).abs() < 0.01 && (p[1] - 10.0).abs() < 0.01)
        );
        assert!(
            pts.iter()
                .any(|p| (p[0] + 10.0).abs() < 0.01 && (p[1] - 30.0).abs() < 0.01)
        );
        assert!(verts.iter().all(|v| v.color == [1.0, 0.0, 0.0, 0.5]));
        // Identity + full opacity reproduces the untransformed
        // vertices exactly.
        let plain = rect_vertices_for(
            &DisplayItem::FillRect {
                x: 10.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
                color: [1.0, 0.0, 0.0, 1.0],
            },
            &Affine::identity(),
            1.0,
        );
        assert_eq!(plain[0].pos, [10.0, 0.0]);
        assert_eq!(plain[0].color, [1.0, 0.0, 0.0, 1.0]);
    }

    /// Distinct cache keys, derived from one shaped key by varying
    /// the glyph id (offset so they never collide with the shaped
    /// keys themselves).
    fn distinct_keys(n: usize) -> Vec<cosmic_text::CacheKey> {
        let base = shaped_keys()[0];
        (0..n)
            .map(|i| cosmic_text::CacheKey {
                glyph_id: base.glyph_id.wrapping_add(1000 + i as u16),
                ..base
            })
            .collect()
    }

    #[test]
    fn glyph_atlas_packing_never_overlaps() {
        let keys = shaped_keys();
        assert!(!keys.is_empty(), "shaping produced no glyphs");
        let mut atlas = GlyphAtlas::new();
        atlas.begin_frame();
        let mut placed = Vec::new();
        // Pack every shaped glyph (plus repeats) at mixed sizes; none may
        // overlap, none may leave the atlas, and the same key always
        // returns the same rect.
        for (i, k) in keys.iter().enumerate() {
            let (w, h) = (8 + (i as u32 % 17), 8 + (i as u32 % 11));
            let r = atlas
                .allocate(*k, w, h)
                .unwrap_or_else(|| panic!("atlas full at glyph {i}"));
            placed.push(r);
            assert_eq!(atlas.allocate(*k, w, h), Some(r));
        }
        for (i, a) in placed.iter().enumerate() {
            assert!(a.x + a.w <= ATLAS_TEXTURE_SIZE && a.y + a.h <= ATLAS_TEXTURE_SIZE);
            for b in placed.iter().skip(i + 1) {
                let overlap =
                    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!overlap, "atlas rects {a:?} and {b:?} overlap");
            }
        }
        // An oversized glyph (larger than the maximum atlas) never fits.
        let mut big = keys[0];
        big.glyph_id = big.glyph_id.wrapping_add(1);
        assert!(atlas.allocate(big, 3000, 3000).is_none());
        // A full-size glyph fits an empty 2048 atlas (growth first).
        let mut fresh = GlyphAtlas::new();
        assert!(fresh.allocate(big, 2048, 2048).is_some());
        assert_eq!(fresh.size(), 2048);
    }

    #[test]
    fn glyph_atlas_lru_evicts_oldest_and_never_in_use() {
        // 64x64 atlas, 8x8 glyphs: small enough to fill fast.
        let mut atlas = GlyphAtlas::with_size(64, 64);
        let keys = distinct_keys(200);
        // Fill over successive frames (one glyph per frame, so each
        // gets its own generation — the LRU order) until the first
        // eviction: the atlas was full and the oldest glyph went.
        let mut filled_until = 0usize;
        for (i, key) in keys.iter().enumerate() {
            atlas.begin_frame();
            assert!(
                atlas.allocate(*key, 8, 8).is_some(),
                "allocation {i} succeeds"
            );
            if atlas.evictions() > 0 {
                filled_until = i;
                break;
            }
        }
        assert!(
            filled_until > 10,
            "atlas filled after {filled_until} glyphs"
        );
        let oldest = keys[0];
        assert!(
            !atlas.contains(&oldest),
            "the oldest glyph was evicted first"
        );
        // The glyph allocated just before the eviction is the most
        // recent survivor; a new frame that uses it must never
        // evict it, whatever else is allocated.
        let recent = keys[filled_until - 1];
        assert!(atlas.contains(&recent), "recent glyph survives the fill");
        atlas.begin_frame();
        assert_eq!(atlas.allocate(recent, 8, 8), atlas.rect_for(&recent));
        let evictions_before = atlas.evictions();
        for key in keys.iter().skip(filled_until + 1).take(20) {
            atlas.allocate(*key, 8, 8);
            if atlas.evictions() > evictions_before {
                break;
            }
        }
        assert!(
            atlas.evictions() > evictions_before,
            "fresh allocations evicted something"
        );
        assert!(
            atlas.contains(&recent),
            "a glyph in use this frame is never evicted"
        );
    }

    #[test]
    fn glyph_atlas_grows_before_evicting() {
        // 256x256 glyphs: ~9 fit at 1024, ~49 at 2048.
        let mut atlas = GlyphAtlas::with_size(1024, 2048);
        let keys = distinct_keys(200);
        let mut grew_at = None;
        let mut first_eviction_at = None;
        for (i, key) in keys.iter().enumerate() {
            atlas.begin_frame();
            assert!(
                atlas.allocate(*key, 256, 256).is_some(),
                "allocation {i} succeeds via growth or eviction"
            );
            if grew_at.is_none() && atlas.size() == 2048 {
                grew_at = Some(i);
                assert_eq!(atlas.evictions(), 0, "nothing evicted before growth");
                assert_eq!(atlas.growths(), 1);
            }
            if first_eviction_at.is_none() && atlas.evictions() > 0 {
                first_eviction_at = Some(i);
                break;
            }
        }
        let grew = grew_at.expect("atlas grew to 2048");
        let evicted = first_eviction_at.expect("atlas eventually evicted");
        assert!(
            grew < evicted,
            "growth at glyph {grew} must precede the first eviction at glyph {evicted}"
        );
        assert_eq!(atlas.size(), 2048);
        assert_eq!(atlas.growths(), 1, "growth happens once, 1024 -> 2048");
    }

    #[test]
    fn colour_glyphs_land_in_the_second_atlas() {
        assert_eq!(atlas_kind_for(SwashContent::Mask), Some(AtlasKind::Mask));
        assert_eq!(atlas_kind_for(SwashContent::Color), Some(AtlasKind::Colour));
        assert_eq!(atlas_kind_for(SwashContent::SubpixelMask), None);
        // The two atlases are independent: the same key lives in
        // both, and evicting it from the mask atlas leaves the
        // colour atlas untouched.
        let mut mask = GlyphAtlas::with_size(64, 64);
        let mut colour = GlyphAtlas::with_size(64, 64);
        let key = shaped_keys()[0];
        mask.begin_frame();
        colour.begin_frame();
        mask.allocate(key, 16, 16).expect("mask allocates");
        let colour_rect = colour.allocate(key, 16, 16).expect("colour allocates");
        let keys = distinct_keys(200);
        for k in &keys {
            mask.begin_frame();
            mask.allocate(*k, 16, 16);
            if !mask.contains(&key) {
                break;
            }
        }
        assert!(!mask.contains(&key), "mask atlas evicted the key");
        assert!(colour.contains(&key), "colour atlas still holds it");
        assert_eq!(colour.rect_for(&key), Some(colour_rect));
    }

    #[test]
    fn image_texture_cache_evicts_lru_and_never_in_use() {
        let mut cache = ImageTextureCache::new();
        // Distinct generations: one frame per registration.
        cache.begin_frame();
        cache.register(ResourceId(1), 100, 1);
        cache.begin_frame();
        cache.register(ResourceId(2), 100, 1);
        cache.begin_frame();
        cache.register(ResourceId(3), 100, 1);
        assert_eq!(cache.bytes_used(), 300);
        // A new frame that draws image 1: it is the most recent
        // and in use, so the cap evicts 2 then 3 (LRU order).
        cache.begin_frame();
        cache.touch(ResourceId(1));
        let evicted = cache.evict_for(100, 250);
        assert_eq!(evicted, vec![ResourceId(2), ResourceId(3)]);
        assert!(cache.contains(ResourceId(1)));
        assert!(!cache.contains(ResourceId(2)));
        assert_eq!(cache.bytes_used(), 100);
        assert_eq!(cache.evictions(), 2);
        // In-use protection: 2 and 3 are drawn this frame, so only
        // 1 (not drawn) can go — even though the cap is still
        // exceeded after it.
        let mut cache = ImageTextureCache::new();
        cache.begin_frame();
        cache.register(ResourceId(1), 100, 1);
        cache.begin_frame();
        cache.register(ResourceId(2), 100, 1);
        cache.begin_frame();
        cache.register(ResourceId(3), 100, 1);
        cache.begin_frame();
        cache.touch(ResourceId(2));
        cache.touch(ResourceId(3));
        let evicted = cache.evict_for(100, 250);
        assert_eq!(evicted, vec![ResourceId(1)]);
        assert!(cache.contains(ResourceId(2)));
        assert!(cache.contains(ResourceId(3)));
        assert_eq!(cache.bytes_used(), 200);
    }

    #[test]
    fn image_texture_cache_evicts_video_frames_before_page_images() {
        // Stage 16 (M8 Phase 2, Rec 5): a video-frame texture is
        // the preferred victim even when a page image is older —
        // the frame is re-uploadable next frame, the page image
        // is not.
        use crate::canvas::VIDEO_BLOB_ID_BASE;
        let mut cache = ImageTextureCache::new();
        cache.begin_frame();
        cache.register(ResourceId(1), 100, 1); // old page image
        cache.begin_frame();
        let video_id = ResourceId(VIDEO_BLOB_ID_BASE | 3);
        cache.register(video_id, 100, 1); // newer video frame
        cache.begin_frame();
        cache.register(ResourceId(2), 100, 1); // newest page image
        let evicted = cache.evict_for(100, 300);
        assert_eq!(evicted, vec![video_id], "video frame goes first");
        assert!(cache.contains(ResourceId(1)));
        assert!(cache.contains(ResourceId(2)));
        assert_eq!(cache.bytes_used(), 200);
        // With no video texture left, eviction falls back to
        // plain LRU: the oldest page image goes.
        let evicted = cache.evict_for(50, 150);
        assert_eq!(evicted, vec![ResourceId(1)]);
    }

    #[test]
    fn image_texture_cache_frame_dirty_is_per_image() {
        let mut cache = ImageTextureCache::new();
        cache.begin_frame();
        cache.register(ResourceId(1), 100, 1);
        cache.register(ResourceId(2), 100, 1);
        // Advancing a frame dirties only that image.
        assert!(cache.mark_frame_dirty(ResourceId(1)));
        assert!(cache.is_dirty(ResourceId(1)));
        assert!(!cache.is_dirty(ResourceId(2)));
        // Clearing after the re-upload leaves the other untouched.
        assert!(cache.clear_dirty(ResourceId(1)));
        assert!(!cache.is_dirty(ResourceId(1)));
        assert!(!cache.clear_dirty(ResourceId(1)), "already clear");
        // An image with no uploaded texture has nothing to dirty.
        assert!(!cache.mark_frame_dirty(ResourceId(99)));
        assert!(!cache.is_dirty(ResourceId(99)));
    }

    /// Stage 1 regression: a glyph quad's top-left must be
    /// `origin + (placement.left, -placement.top)`, pinned against
    /// cosmic-text's own `with_pixels` oracle. The old code added
    /// `placement.top`, pushing each glyph down by `2 * top` — most
    /// for overshooting round letters (O/S) — and making spacing
    /// look lumpy. The string covers flat caps (H), overshooting
    /// round caps (O S C A), x-height (x o), overhanging glyphs
    /// (f j, negative `left`), and descenders (g y p).
    #[test]
    fn image_vertices_cover_the_rect() {
        let item = DisplayItem::Image {
            resource: ResourceId(3),
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        let white = [1.0, 1.0, 1.0, 1.0];
        let verts = image_vertices_for(&item, white, &Affine::identity());
        assert_eq!(verts.len(), 6);
        let xs: Vec<f32> = verts.iter().map(|v| v.pos[0]).collect();
        let ys: Vec<f32> = verts.iter().map(|v| v.pos[1]).collect();
        assert!(xs.contains(&10.0) && xs.contains(&40.0));
        assert!(ys.contains(&20.0) && ys.contains(&60.0));
        assert!(verts.iter().all(|v| v.color == white));
        // UVs span the whole texture, top-left to bottom-right.
        assert!(verts.iter().any(|v| v.uv == [0.0, 0.0]));
        assert!(verts.iter().any(|v| v.uv == [1.0, 0.0]));
        assert!(verts.iter().any(|v| v.uv == [0.0, 1.0]));
        assert!(verts.iter().any(|v| v.uv == [1.0, 1.0]));
        // The blob escape hatch draws the same quad as an image.
        let blob = DisplayItem::Blob {
            resource: ResourceId(3),
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        assert_eq!(image_vertices_for(&blob, white, &Affine::identity()), verts);
        // Rects and glyphs are not images.
        assert!(
            image_vertices_for(
                &DisplayItem::FillRect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    color: [0.0; 4],
                },
                white,
                &Affine::identity(),
            )
            .is_empty()
        );
    }

    #[test]
    fn image_vertices_apply_transform_and_opacity() {
        // M6 Phase 2 (Rec 6/7): the quad's corners rotate and
        // the colour channel carries the group opacity — the
        // fragment multiplies it into the texel alpha.
        let verts = image_vertices_for(
            &DisplayItem::Image {
                resource: ResourceId(3),
                x: 10.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
            },
            [1.0, 1.0, 1.0, 0.25],
            &Affine::rotate(90.0),
        );
        assert_eq!(verts.len(), 6);
        let pts: Vec<[f32; 2]> = verts.iter().map(|v| v.pos).collect();
        assert!(
            pts.iter()
                .any(|p| (p[0] - 0.0).abs() < 0.01 && (p[1] - 10.0).abs() < 0.01)
        );
        assert!(
            pts.iter()
                .any(|p| (p[0] + 10.0).abs() < 0.01 && (p[1] - 30.0).abs() < 0.01)
        );
        assert!(verts.iter().all(|v| v.color == [1.0, 1.0, 1.0, 0.25]));
        // UVs are untouched by the transform.
        assert!(verts.iter().any(|v| v.uv == [0.0, 0.0]));
        assert!(verts.iter().any(|v| v.uv == [1.0, 1.0]));
    }

    #[test]
    fn rounded_vertices_apply_transform_and_opacity() {
        // M6 Phase 2 (Rec 6/7): the quad's corners rotate, the
        // SDF rect becomes the AABB of the rotated rect, and the
        // colour rides the group opacity. A 20x10 rect at (10, 0)
        // rotated 90 degrees about the origin occupies x in
        // [-10, 0], y in [10, 30].
        let radii = ResolvedCorners {
            top_left: (8.0, 4.0),
            top_right: (8.0, 4.0),
            bottom_right: (8.0, 4.0),
            bottom_left: (8.0, 4.0),
        };
        let verts = rounded_vertices_for(
            &DisplayItem::RoundedRect {
                x: 10.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
                radii,
                color: [0.0, 0.0, 1.0, 1.0],
            },
            &Affine::rotate(90.0),
            0.5,
        );
        assert_eq!(verts.len(), 6);
        let pts: Vec<[f32; 2]> = verts.iter().map(|v| v.pos).collect();
        assert!(
            pts.iter()
                .any(|p| (p[0] - 0.0).abs() < 0.01 && (p[1] - 10.0).abs() < 0.01)
        );
        assert!(
            pts.iter()
                .any(|p| (p[0] + 10.0).abs() < 0.01 && (p[1] - 30.0).abs() < 0.01)
        );
        // Every vertex carries the same SDF rect (the AABB) and
        // the halved alpha. A pure rotation does not stretch the
        // radii (both axis stretches are 1), so they stay (8, 4).
        assert!(verts.iter().all(|v| (v.rect[0] + 10.0).abs() < 0.01
            && (v.rect[1] - 10.0).abs() < 0.01
            && (v.rect[2] - 10.0).abs() < 0.01
            && (v.rect[3] - 20.0).abs() < 0.01));
        assert!(
            verts
                .iter()
                .all(|v| (v.radii_a[0] - 8.0).abs() < 0.01 && (v.radii_a[1] - 4.0).abs() < 0.01)
        );
        assert!(verts.iter().all(|v| v.color == [0.0, 0.0, 1.0, 0.5]));
        // A scale stretches the radii with it: 2x in x, 3x in y
        // turns (8, 4) into (16, 12), and the rect 20x10 at
        // (10, 0) into the AABB (20, 0, 40, 30).
        let scaled = rounded_vertices_for(
            &DisplayItem::RoundedRect {
                x: 10.0,
                y: 0.0,
                width: 20.0,
                height: 10.0,
                radii,
                color: [0.0, 0.0, 1.0, 1.0],
            },
            &Affine::scale(2.0, 3.0),
            1.0,
        );
        assert!(scaled.iter().all(|v| (v.rect[0] - 20.0).abs() < 0.01
            && (v.rect[1] - 0.0).abs() < 0.01
            && (v.rect[2] - 40.0).abs() < 0.01
            && (v.rect[3] - 30.0).abs() < 0.01));
        assert!(
            scaled
                .iter()
                .all(|v| (v.radii_a[0] - 16.0).abs() < 0.01 && (v.radii_a[1] - 12.0).abs() < 0.01)
        );
    }

    #[test]
    fn shadow_vertices_apply_transform_and_opacity() {
        // M6 Phase 2 (Rec 6/7): the shadow quad's corners
        // translate, the shape/pad SDF fields translate with
        // them, and the colour rides the group opacity. A
        // translate(50, 60) moves a 100x50 shadow at (10, 20)
        // to (60, 80); the blur falloff quad moves with it.
        let radii = ResolvedCorners {
            top_left: (4.0, 4.0),
            top_right: (4.0, 4.0),
            bottom_right: (4.0, 4.0),
            bottom_left: (4.0, 4.0),
        };
        let verts = shadow_vertices_for(
            &DisplayItem::BoxShadow {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 50.0,
                radii,
                offset_x: 0.0,
                offset_y: 0.0,
                blur: 0.0,
                spread: 0.0,
                color: [0.0, 0.0, 0.0, 0.8],
                inset: false,
            },
            &Affine::translate(50.0, 60.0),
            0.5,
        );
        assert_eq!(verts.len(), 6);
        let pts: Vec<[f32; 2]> = verts.iter().map(|v| v.pos).collect();
        // Blur 0, spread 0: the quad is the box (falloff 1px).
        assert!(
            pts.iter()
                .any(|p| (p[0] - 59.0).abs() < 0.01 && (p[1] - 79.0).abs() < 0.01)
        );
        assert!(
            pts.iter()
                .any(|p| (p[0] - 161.0).abs() < 0.01 && (p[1] - 131.0).abs() < 0.01)
        );
        assert!(verts.iter().all(|v| (v.shape[0] - 60.0).abs() < 0.01
            && (v.shape[1] - 80.0).abs() < 0.01
            && (v.shape[2] - 100.0).abs() < 0.01
            && (v.shape[3] - 50.0).abs() < 0.01));
        assert!(verts.iter().all(|v| v.color == [0.0, 0.0, 0.0, 0.4]));
    }

    #[test]
    fn border_vertices_apply_transform_and_opacity() {
        // Google hunt 2026-11-28: a 2px ring on a 100x50 box at
        // (10, 20) with 4px radii, translated (50, 60) at 0.5
        // opacity. The outer rect is the box; the inner rect is
        // the box shrunk by the widths; each inner radius is the
        // outer radius shrunk by its two adjacent widths.
        let radii = ResolvedCorners {
            top_left: (4.0, 4.0),
            top_right: (4.0, 4.0),
            bottom_right: (4.0, 4.0),
            bottom_left: (4.0, 4.0),
        };
        let verts = border_vertices_for(
            &DisplayItem::Border {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 50.0,
                widths: [2.0; 4],
                radii,
                color: [0.0, 0.0, 0.0, 0.8],
            },
            &Affine::translate(50.0, 60.0),
            0.5,
        );
        assert_eq!(verts.len(), 6);
        let pts: Vec<[f32; 2]> = verts.iter().map(|v| v.pos).collect();
        // The quad is the box itself (no blur falloff inflation).
        assert!(
            pts.iter()
                .any(|p| (p[0] - 60.0).abs() < 0.01 && (p[1] - 80.0).abs() < 0.01)
        );
        assert!(
            pts.iter()
                .any(|p| (p[0] - 160.0).abs() < 0.01 && (p[1] - 130.0).abs() < 0.01)
        );
        assert!(verts.iter().all(|v| v.outer == [60.0, 80.0, 100.0, 50.0]));
        assert!(verts.iter().all(|v| v.inner == [62.0, 82.0, 96.0, 46.0]));
        assert!(
            verts
                .iter()
                .all(|v| v.outer_radii_a == [4.0, 4.0, 4.0, 4.0])
        );
        assert!(
            verts
                .iter()
                .all(|v| v.outer_radii_b == [4.0, 4.0, 4.0, 4.0])
        );
        assert!(
            verts
                .iter()
                .all(|v| v.inner_radii_a == [2.0, 2.0, 2.0, 2.0])
        );
        assert!(
            verts
                .iter()
                .all(|v| v.inner_radii_b == [2.0, 2.0, 2.0, 2.0])
        );
        assert!(verts.iter().all(|v| v.color == [0.0, 0.0, 0.0, 0.4]));
    }

    #[test]
    fn border_vertices_degenerate_inner_fills_the_box() {
        // Widths covering the whole box: the inner rect collapses
        // to zero area and the ring fills the box.
        let radii = ResolvedCorners {
            top_left: (4.0, 4.0),
            top_right: (4.0, 4.0),
            bottom_right: (4.0, 4.0),
            bottom_left: (4.0, 4.0),
        };
        let verts = border_vertices_for(
            &DisplayItem::Border {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
                widths: [6.0; 4],
                radii,
                color: [0.0, 0.0, 0.0, 1.0],
            },
            &Affine::identity(),
            1.0,
        );
        assert_eq!(verts.len(), 6);
        assert!(verts.iter().all(|v| v.inner == [0.0, 0.0, 0.0, 0.0]));
        assert!(verts.iter().all(|v| v.inner_radii_a == [0.0; 4]));
        assert!(verts.iter().all(|v| v.inner_radii_b == [0.0; 4]));
    }

    #[test]
    fn canvas_rect_stays_glued_to_the_viewport() {
        // Scrolled down 100px, the canvas moves down 100 in page
        // space — the shader's subtraction then leaves it exactly
        // covering the viewport — while any other rect is untouched.
        let canvas = DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
            color: [1.0; 4],
        };
        assert_eq!(
            canvas_rect(&canvas, (0.0, 100.0)),
            DisplayItem::FillRect {
                x: 0.0,
                y: 100.0,
                width: 800.0,
                height: 600.0,
                color: [1.0; 4],
            }
        );
        assert_eq!(canvas_rect(&canvas, (0.0, 0.0)), canvas);
        // Anything that is not a rect passes through untouched
        // (the caller only applies this to item 0, the canvas).
        let image = DisplayItem::Image {
            resource: ResourceId(1),
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        assert_eq!(canvas_rect(&image, (5.0, 5.0)), image);
    }

    #[test]
    fn image_texture_format_matches_target() {
        // sRGB swapchains get sRGB textures (sampling converts to
        // linear, the target converts back); anything else gets a
        // plain texture.
        assert_eq!(
            image_texture_format(wgpu::TextureFormat::Bgra8UnormSrgb),
            wgpu::TextureFormat::Rgba8UnormSrgb
        );
        assert_eq!(
            image_texture_format(wgpu::TextureFormat::Rgba8UnormSrgb),
            wgpu::TextureFormat::Rgba8UnormSrgb
        );
        assert_eq!(
            image_texture_format(wgpu::TextureFormat::Bgra8Unorm),
            wgpu::TextureFormat::Rgba8Unorm
        );
        assert_eq!(
            image_texture_format(wgpu::TextureFormat::Rgba8Unorm),
            wgpu::TextureFormat::Rgba8Unorm
        );
    }

    #[test]
    fn glyph_quad_matches_with_pixels_oracle() {
        let text = "HOSCAxo fj gyp";
        for size in [16.0f32, 24.0] {
            let mut font_system = FontSystem::new();
            let mut swash = SwashCache::new();
            let mut buffer = Buffer::new(&mut font_system, Metrics::new(size, size * 1.2));
            buffer.set_text(text, &Attrs::new(), Shaping::Advanced, None);
            buffer.set_size(None, None);
            buffer.shape_until_scroll(&mut font_system, false);
            let mut glyphs_seen = 0;
            for run in buffer.layout_runs() {
                for g in run.glyphs {
                    // Same anchor as layout: offset carries the run's
                    // baseline, so physical.y IS the baseline.
                    let physical = g.physical((0.0, run.line_y), 1.0);
                    let Some(image) = swash
                        .get_image(&mut font_system, physical.cache_key)
                        .as_ref()
                    else {
                        continue;
                    };
                    if image.content != SwashContent::Mask {
                        continue;
                    }
                    let placement = image.placement;
                    if placement.width == 0 || placement.height == 0 {
                        continue;
                    }
                    glyphs_seen += 1;
                    let glyph = PaintGlyph {
                        key: crate::GlyphKey::from(physical.cache_key),
                        x: physical.x as f32,
                        y: physical.y as f32,
                    };
                    let (x0, y0, x1, y1) = glyph_quad(&glyph, placement);
                    // Headline formula: top-left = origin + (left, -top).
                    assert_eq!(x0, glyph.x + placement.left as f32);
                    assert_eq!(y0, glyph.y - placement.top as f32);
                    assert_eq!(x1, x0 + placement.width as f32);
                    assert_eq!(y1, y0 + placement.height as f32);
                    // The quad must straddle the baseline the right
                    // way round (top at/above it, bottom at/below it,
                    // within a pixel of hinting slack).
                    assert!(y0 <= glyph.y + 1.0, "quad top above baseline");
                    assert!(y1 >= glyph.y - 1.0, "quad bottom below baseline");
                    // Oracle: with_pixels enumerates the bitmap's
                    // first pixel at (left, -top) relative to the
                    // origin — it must land exactly on the quad's
                    // top-left corner.
                    let mut first: Option<(i32, i32)> = None;
                    swash.with_pixels(
                        &mut font_system,
                        physical.cache_key,
                        cosmic_text::Color::rgb(0, 0, 0),
                        |px, py, _| {
                            if first.is_none() {
                                first = Some((px, py));
                            }
                        },
                    );
                    let (fx, fy) = first.expect("with_pixels enumerates the bitmap");
                    assert_eq!((fx, fy), (placement.left, -placement.top));
                    assert_eq!((glyph.x + fx as f32, glyph.y + fy as f32), (x0, y0));
                }
            }
            assert!(
                glyphs_seen >= 11,
                "expected most of {text:?} shaped at {size}px, saw {glyphs_seen}"
            );
        }
    }

    /// Vector vertex emission (Stage 15, M7 Phase 2, Rec 4):
    /// a `VectorPath`'s triangles map through the page
    /// transform and their alpha scales by the group opacity —
    /// no GPU needed (this is the CPU half of the pipeline).
    #[test]
    fn vector_vertices_apply_transform_and_opacity() {
        let verts = vec![
            VectorVertex {
                position: [10.0, 20.0],
                color: [1.0, 0.0, 0.0, 1.0],
            },
            VectorVertex {
                position: [30.0, 20.0],
                color: [0.0, 1.0, 0.0, 0.5],
            },
            VectorVertex {
                position: [10.0, 40.0],
                color: [0.0, 0.0, 1.0, 0.25],
            },
        ];
        let out = vector_vertices_for(&verts, &Affine::translate(5.0, 5.0), 0.5);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].pos, [15.0, 25.0]);
        assert_eq!(out[0].color, [1.0, 0.0, 0.0, 0.5]);
        assert_eq!(out[1].pos, [35.0, 25.0]);
        assert_eq!(out[1].color, [0.0, 1.0, 0.0, 0.25]);
        assert_eq!(out[2].pos, [15.0, 45.0]);
        assert_eq!(out[2].color, [0.0, 0.0, 1.0, 0.125]);
    }

    /// Regression test for the Haswell crash (2026-11-24): the
    /// glyph pipeline's three-group layout ([uniform, atlas, clip])
    /// panicked at creation with "Bind group layout count 3 exceeds
    /// device bind group limit 2". Every shader must parse under
    /// naga and use only bind groups 0-1, so the fix (clip merged
    /// into group 0) cannot regress silently — the sandbox has no
    /// GPU, so this is the only automated check that the layout
    /// fits a 2-group device.
    #[test]
    fn shaders_parse_and_use_at_most_two_bind_groups() {
        let sources = [
            ("rect", format!("{CLIP_WGSL}{RECT_WGSL_BODY}")),
            ("glyph", format!("{CLIP_WGSL}{GLYPH_WGSL_BODY}")),
            (
                "colour glyph",
                format!("{CLIP_WGSL}{COLOUR_GLYPH_WGSL_BODY}"),
            ),
            ("image", format!("{CLIP_WGSL}{IMAGE_WGSL_BODY}")),
            ("rounded", format!("{CLIP_WGSL}{ROUNDED_WGSL_BODY}")),
            ("shadow", format!("{CLIP_WGSL}{SHADOW_WGSL_BODY}")),
            ("border", format!("{CLIP_WGSL}{BORDER_WGSL_BODY}")),
            ("vector", format!("{CLIP_WGSL}{VECTOR_WGSL_BODY}")),
        ];
        for (name, src) in sources {
            let module = naga::front::wgsl::parse_str(&src)
                .unwrap_or_else(|e| panic!("{name} shader must parse: {e:?}"));
            for (_, var) in module.global_variables.iter() {
                if let Some(binding) = var.binding {
                    assert!(
                        binding.group < 2,
                        "{name} shader uses bind group {}, above the 2-group cap",
                        binding.group
                    );
                }
            }
        }
    }

    /// Record 117: `PLUTO_REQUIRE_GPU=1` makes a missing adapter a
    /// hard failure instead of a silent skip. The gate
    /// (`scripts/run-gate.sh`) and CI set it, so a pixel test can
    /// never again report `ok` in 0.00s without rendering anything
    /// — the record-113 clip uniform shipped exactly that way.
    /// Without the variable, GPU-less machines still skip (loudly,
    /// on stderr — visible with `--nocapture`).
    fn gpu_required() -> bool {
        std::env::var_os("PLUTO_REQUIRE_GPU").is_some_and(|v| v != "0")
    }

    /// A wgpu device for headless `prepare` tests, or `None`
    /// (skip) on GPU-less machines — unless `PLUTO_REQUIRE_GPU`
    /// is set (record 117), in which case a missing adapter
    /// panics: the gate and CI must fail loudly, never skip.
    fn test_device(label: &str) -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        // Hardware-first even in tests (gpu.rs): a desktop run
        // uses the real GPU; sandbox/CI get SwiftShader/lavapipe
        // as the only adapter, logged as SOFTWARE FALLBACK.
        let adapter = match futures_executor::block_on(crate::gpu::request_adapter(
            &instance, label,
        )) {
            Ok(adapter) => adapter,
            Err(err) => {
                if gpu_required() {
                    panic!(
                        "{label}: PLUTO_REQUIRE_GPU is set but no wgpu adapter was found ({err:?}); \
                         in this sandbox set VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json, \
                         on CI install mesa-vulkan-drivers (lavapipe)"
                    );
                }
                eprintln!("{label}: SKIP — no wgpu adapter ({err:?})");
                return None;
            }
        };
        Some(
            futures_executor::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some(label),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            }))
            .unwrap_or_else(|e| panic!("{label}: request_device: {e:?}")),
        )
    }

    /// Regression test (Google hunt 2026-11-28): on google.com,
    /// nothing after the first BoxShadow painted on-box. The
    /// display list itself was correct (shadow, then rect, then
    /// glyphs, all in order), so `prepare` must keep the post-
    /// shadow runs, in order, with vertex ranges inside their
    /// buffers — an out-of-range draw aborts the render pass
    /// mid-way on some drivers. Needs a wgpu adapter; skips (like
    /// the raster spike) on GPU-less machines.
    #[test]
    fn post_shadow_runs_survive_prepare_in_order() {
        let Some((device, queue)) = test_device("pluto post_shadow_runs") else {
            return;
        };
        // google.com's search container: 24px radii, blur 6,
        // rgba(32,33,36,0.28), followed by a fill and black glyphs.
        let radii = ResolvedCorners {
            top_left: (24.0, 24.0),
            top_right: (24.0, 24.0),
            bottom_right: (24.0, 24.0),
            bottom_left: (24.0, 24.0),
        };
        let keys = shaped_keys();
        let glyphs: Vec<crate::PaintGlyph> = keys
            .iter()
            .take(8)
            .enumerate()
            .map(|(i, key)| crate::PaintGlyph {
                key: crate::GlyphKey::from(*key),
                x: 140.0 + i as f32 * 10.0,
                y: 300.0,
            })
            .collect();
        let mut list = DisplayList::new();
        // Item 0 is the canvas fill (DisplayList::build pushes it
        // first; prepare treats it as the viewport background).
        list.push(DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
            color: [1.0, 1.0, 1.0, 1.0],
        });
        list.push(DisplayItem::BoxShadow {
            x: 140.0,
            y: 181.0,
            width: 580.0,
            height: 46.0,
            radii,
            offset_x: 0.0,
            offset_y: 1.0,
            blur: 6.0,
            spread: 0.0,
            color: [32.0 / 255.0, 33.0 / 255.0, 36.0 / 255.0, 0.28],
            inset: false,
        });
        list.push(DisplayItem::FillRect {
            x: 140.0,
            y: 181.0,
            width: 580.0,
            height: 46.0,
            color: [1.0, 1.0, 1.0, 1.0],
        });
        list.push(DisplayItem::Glyphs {
            color: [0.0, 0.0, 0.0, 1.0],
            glyphs,
        });
        let resources = ResourceTable::new();
        let mut renderer = PaintRenderer::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
        renderer.prepare(
            &list,
            &resources,
            &device,
            &queue,
            (1000.0, 800.0),
            (0.0, 0.0),
        );
        let kinds: Vec<RunKind> = renderer.runs.iter().map(|r| r.kind).collect();
        let shadow_pos = kinds
            .iter()
            .position(|k| *k == RunKind::Shadow)
            .expect("a shadow run");
        let glyph_pos = kinds
            .iter()
            .position(|k| *k == RunKind::Glyph)
            .expect("a glyph run after the shadow");
        assert!(
            shadow_pos < glyph_pos,
            "shadow run at {shadow_pos} must precede the glyph run at {glyph_pos} (runs: {kinds:?})"
        );
        // Every run's range inside its own buffer (6 vertices per
        // shadow quad / rect, 6 per glyph): the prepare-time
        // validation clamps violations, so a range here that is
        // short of the item's vertices means the clamp fired.
        for run in &renderer.runs {
            // Buffer byte sizes divided by the vertex stride
            // (Rect 24, Vector 24, Glyph/Image 32, Rounded 72,
            // Shadow 128, Border 120 — the `#[repr(C)]` vertex
            // structs above).
            let buffer_len = match run.kind {
                RunKind::Rect => renderer.rect_buffer.as_ref().map(|b| b.size() / 24),
                RunKind::Vector => renderer.vector_buffer.as_ref().map(|b| b.size() / 24),
                RunKind::Glyph | RunKind::ColourGlyph => {
                    renderer.glyph_buffer.as_ref().map(|b| b.size() / 32)
                }
                RunKind::Image | RunKind::MaskImage => {
                    renderer.image_buffer.as_ref().map(|b| b.size() / 32)
                }
                RunKind::Rounded => renderer.rounded_buffer.as_ref().map(|b| b.size() / 72),
                RunKind::Shadow => renderer.shadow_buffer.as_ref().map(|b| b.size() / 128),
                RunKind::Border => renderer.border_buffer.as_ref().map(|b| b.size() / 120),
            };
            let len = buffer_len.expect("run kind has a buffer") as u32;
            assert!(
                run.first_vertex + run.vertex_count <= len,
                "{:?} run {}..{} exceeds buffer len {len}",
                run.kind,
                run.first_vertex,
                run.first_vertex + run.vertex_count
            );
            assert!(
                run.vertex_count > 0,
                "{:?} run must draw vertices",
                run.kind
            );
        }
        assert_eq!(
            renderer.runs[shadow_pos].vertex_count, 6,
            "one shadow quad is 6 vertices"
        );
        assert_eq!(
            renderer.runs[glyph_pos].vertex_count, 48,
            "8 glyphs are 48 vertices"
        );
    }

    /// Border round (Google hunt 2026-11-28): a 1px ring on a
    /// 580x46 box prepares into one Border run of 6 vertices,
    /// in range, and a glyph run after it survives — the search
    /// box's ring and its text must both reach the frame.
    #[test]
    fn border_run_survives_prepare() {
        let Some((device, queue)) = test_device("pluto border_run") else {
            return;
        };
        let radii = ResolvedCorners {
            top_left: (24.0, 24.0),
            top_right: (24.0, 24.0),
            bottom_right: (24.0, 24.0),
            bottom_left: (24.0, 24.0),
        };
        let keys = shaped_keys();
        let glyphs: Vec<crate::PaintGlyph> = keys
            .iter()
            .take(4)
            .enumerate()
            .map(|(i, key)| crate::PaintGlyph {
                key: crate::GlyphKey::from(*key),
                x: 150.0 + i as f32 * 10.0,
                y: 200.0,
            })
            .collect();
        let mut list = DisplayList::new();
        list.push(DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
            color: [1.0, 1.0, 1.0, 1.0],
        });
        list.push(DisplayItem::Border {
            x: 140.0,
            y: 181.0,
            width: 580.0,
            height: 46.0,
            widths: [1.0; 4],
            radii,
            color: [0.1, 0.1, 0.1, 1.0],
        });
        list.push(DisplayItem::Glyphs {
            color: [0.0, 0.0, 0.0, 1.0],
            glyphs,
        });
        let resources = ResourceTable::new();
        let mut renderer = PaintRenderer::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
        renderer.prepare(
            &list,
            &resources,
            &device,
            &queue,
            (1000.0, 800.0),
            (0.0, 0.0),
        );
        let kinds: Vec<RunKind> = renderer.runs.iter().map(|r| r.kind).collect();
        let border_pos = kinds
            .iter()
            .position(|k| *k == RunKind::Border)
            .expect("a border run");
        let glyph_pos = kinds
            .iter()
            .position(|k| *k == RunKind::Glyph)
            .expect("a glyph run after the border");
        assert!(
            border_pos < glyph_pos,
            "border run at {border_pos} must precede the glyph run at {glyph_pos} (runs: {kinds:?})"
        );
        assert_eq!(
            renderer.runs[border_pos].vertex_count, 6,
            "one border quad is 6 vertices"
        );
        let len = renderer.border_buffer.as_ref().unwrap().size() / 120;
        let run = &renderer.runs[border_pos];
        assert!(
            run.first_vertex + run.vertex_count <= len as u32,
            "border run {}..{} exceeds buffer len {len}",
            run.first_vertex,
            run.first_vertex + run.vertex_count
        );
    }

    #[test]
    fn record113_polygon_clip_sdf_matches_point_tests() {
        // Record 113: the CPU mirror of `polygon_sdf` — a triangle,
        // and a bridged two-subpath polygon (outer square + hole)
        // where even-odd and nonzero disagree in the hole.
        let tri = [[0.0, 0.0], [100.0, 0.0], [0.0, 100.0]];
        assert!(polygon_clip_sdf([10.0, 10.0], &tri, false) < 0.0, "inside");
        assert!(polygon_clip_sdf([90.0, 90.0], &tri, false) > 0.0, "outside");
        assert!(
            polygon_clip_sdf([50.0, 0.0], &tri, false).abs() < 0.01,
            "on the edge"
        );
        assert!(
            polygon_clip_sdf([10.0, 10.0], &tri, true) < 0.0,
            "even-odd inside"
        );
        let holed = [
            [0.0, 0.0],
            [100.0, 0.0],
            [100.0, 100.0],
            [0.0, 100.0],
            [0.0, 0.0],
            [40.0, 40.0],
            [60.0, 40.0],
            [60.0, 60.0],
            [40.0, 60.0],
            [40.0, 40.0],
            [0.0, 0.0],
        ];
        assert!(
            polygon_clip_sdf([10.0, 50.0], &holed, true) < 0.0,
            "outer ring inside"
        );
        assert!(
            polygon_clip_sdf([50.0, 50.0], &holed, true) > 0.0,
            "hole is outside (even-odd)"
        );
        assert!(
            polygon_clip_sdf([50.0, 50.0], &holed, false) < 0.0,
            "hole is inside (nonzero)"
        );
        assert!(
            polygon_clip_sdf([150.0, 150.0], &holed, true) > 0.0,
            "outside"
        );
        // Under 3 points encloses no area.
        assert!(polygon_clip_sdf([0.0, 0.0], &[[0.0, 0.0]], false) > 0.0);
    }

    #[test]
    fn record113_ellipse_clip_sdf_matches_point_tests() {
        // Record 113: the CPU mirror of `ellipse_sdf`.
        let (c, r) = ([50.0, 50.0], [40.0, 20.0]);
        assert!(ellipse_clip_sdf([50.0, 50.0], c, r) < 0.0, "centre");
        assert!(ellipse_clip_sdf([85.0, 50.0], c, r) < 0.0, "inside on x");
        assert!(ellipse_clip_sdf([95.0, 50.0], c, r) > 0.0, "outside on x");
        assert!(
            ellipse_clip_sdf([50.0, 70.0], c, r).abs() < 0.01,
            "on the y edge"
        );
        assert!(ellipse_clip_sdf([50.0, 75.0], c, r) > 0.0, "outside on y");
        // A zero radius clips to nothing: any point off the
        // centre is outside (the centre itself is the degenerate
        // ellipse, and layout already gives it an empty rect, so
        // the shader never sees it).
        assert!(
            ellipse_clip_sdf([60.0, 50.0], c, [0.0, 0.0]) > 0.0,
            "zero radii clip nothing"
        );
    }

    #[test]
    fn record113_clip_uniform_slots_carry_shapes() {
        // Record 113: the uniform packing — polygon vertices and
        // ellipse centre/radii ride their slots; three tests keep
        // outermost + innermost; an over-cap polygon falls back
        // to its rect (no slot, no truncation).
        let radii = ResolvedCorners {
            top_left: (4.0, 4.0),
            top_right: (4.0, 4.0),
            bottom_right: (4.0, 4.0),
            bottom_left: (4.0, 4.0),
        };
        let mut poly_points = [[0.0; 2]; MAX_CLIP_POLYGON_POINTS];
        poly_points[0] = [0.0, 0.0];
        poly_points[1] = [10.0, 0.0];
        poly_points[2] = [0.0, 10.0];
        let poly = ClipTest::Polygon {
            points: Box::new(poly_points),
            count: 3,
            even_odd: true,
        };
        let stack = [
            ClipEntry {
                rect: [0.0, 0.0, 100.0, 100.0],
                radii: Some(radii),
                shape: None,
            },
            ClipEntry {
                rect: [0.0, 0.0, 100.0, 100.0],
                radii: None,
                shape: Some(poly.clone()),
            },
            ClipEntry {
                rect: [10.0, 10.0, 80.0, 80.0],
                radii: None,
                shape: Some(ClipTest::Ellipse {
                    cx: 50.0,
                    cy: 50.0,
                    rx: 40.0,
                    ry: 40.0,
                }),
            },
        ];
        let (rect, tests) = clip_stack_effective(&stack);
        assert_eq!(rect, Some([10.0, 10.0, 80.0, 80.0]));
        assert_eq!(tests.len(), 2, "outermost + innermost only");
        assert!(matches!(tests[0], ClipTest::Rounded { .. }));
        assert!(matches!(tests[1], ClipTest::Ellipse { .. }));
        let data = clip_uniform_data(&tests);
        assert_eq!(data.count, 2);
        assert_eq!(data.slots[0].kind, CLIP_KIND_ROUNDED);
        assert_eq!(data.slots[1].kind, CLIP_KIND_ELLIPSE);
        assert_eq!(data.slots[1].rect, [50.0, 50.0, 40.0, 40.0]);
        // A polygon alone packs its vertices.
        let data = clip_uniform_data(&[poly]);
        assert_eq!(data.count, 1);
        assert_eq!(data.slots[0].kind, CLIP_KIND_POLYGON);
        assert_eq!(data.slots[0].point_count, 3);
        assert_eq!(data.slots[0].even_odd, 1);
        assert_eq!(data.slots[0].points[1], [10.0, 0.0, 0.0, 0.0]);
        // Over the cap: no slot (the rect still clips).
        let big = ResolvedClipShape::Polygon {
            points: vec![[0.0, 0.0]; MAX_CLIP_POLYGON_POINTS + 1],
            even_odd: false,
        };
        assert_eq!(clip_test_from_shape(&big), None);
        assert_eq!(
            clip_test_from_shape(&ResolvedClipShape::Path {
                d: "M 0 0".to_string(),
                even_odd: false,
            }),
            None
        );
        assert_eq!(std::mem::size_of::<ClipUniformData>(), 1168);
    }

    /// Copy an offscreen target back to CPU bytes (record 113):
    /// the 256-wide target is 1024 bytes/row, already 256-aligned
    /// for `copy_texture_to_buffer`.
    fn readback_target(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &crate::raster_spike::OffscreenTarget,
    ) -> Vec<u8> {
        let size = (target.width * target.height * 4) as u64;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pluto record113 readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pluto record113 readback encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.width * 4),
                    rows_per_image: Some(target.height),
                },
            },
            wgpu::Extent3d {
                width: target.width,
                height: target.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("record113: device poll");
        rx.recv()
            .expect("record113: map callback fired")
            .expect("record113: buffer mapped");
        let bytes = staging.slice(..).get_mapped_range().to_vec();
        staging.unmap();
        bytes
    }

    fn pixel(bytes: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]
    }

    /// Render one real page (layout -> display list -> prepare ->
    /// offscreen render) and return its pixels. Needs a wgpu
    /// adapter; skips on GPU-less machines (record 117: with
    /// `PLUTO_REQUIRE_GPU=1` a missing adapter fails instead).
    fn render_page_pixels(html: &str, css: &str) -> Option<Vec<u8>> {
        let (device, queue) = test_device("pluto record113 pixels")?;
        let dom = pluto_html::parse(html);
        let sheet = pluto_css::Stylesheet::parse(css);
        let tree =
            LayoutTree::build(&dom, &sheet, 256.0, 256.0, Theme::Light).expect("layout builds");
        let list = DisplayList::build(&tree);
        let target = crate::raster_spike::create_offscreen_target(&device, 256, 256);
        let mut renderer = PaintRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        renderer.prepare(
            &list,
            &ResourceTable::new(),
            &device,
            &queue,
            (256.0, 256.0),
            (0.0, 0.0),
        );
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pluto record113 render encoder"),
        });
        // Record 115: `render` owns the passes now (encoder +
        // target, not an already-begun pass) — the same call
        // exercises the backdrop path too, including its page
        // texture + blit, when the list carries a backdrop item.
        renderer.render(&mut encoder, &target.view, (0, 0, 256, 256), 1.0);
        queue.submit([encoder.finish()]);
        Some(readback_target(&device, &queue, &target))
    }

    #[test]
    fn scroll_repaint_never_ghosts_previous_frame() {
        // Mozilla scroll ghosting/black blocks: the clean-skip
        // identity was the list's address, so a list patched in
        // place (compositing update via Arc::make_mut) or a new
        // list reusing a freed address at the same scroll was
        // skipped and the old frame kept drawing; an empty list
        // cleared the runs and Load left the old frame (or the
        // black swapchain) showing. Every prepare must paint the
        // current list over a full-viewport background.
        let Some((device, queue)) = test_device("pluto scroll ghost") else {
            return;
        };
        let target = crate::raster_spike::create_offscreen_target(&device, 64, 64);
        let mut renderer = PaintRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let mut list = DisplayList::new();
        list.0.push(DisplayItem::FillRect {
            x: 0.0,
            y: 0.0,
            width: 64.0,
            height: 64.0,
            color: [1.0, 0.0, 0.0, 1.0],
        });
        let frame = |renderer: &mut PaintRenderer, list: &DisplayList| {
            renderer.prepare(
                list,
                &ResourceTable::new(),
                &device,
                &queue,
                (64.0, 64.0),
                (0.0, 0.0),
            );
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pluto scroll ghost encoder"),
            });
            renderer.render(&mut encoder, &target.view, (0, 0, 64, 64), 1.0);
            queue.submit([encoder.finish()]);
            pixel(&readback_target(&device, &queue, &target), 64, 32, 32)
        };
        assert_eq!(frame(&mut renderer, &list), [255, 0, 0, 255], "red frame");
        // Same allocation, patched in place, same scroll.
        if let DisplayItem::FillRect { color, .. } = &mut list.0[0] {
            *color = [0.0, 0.0, 1.0, 1.0];
        }
        assert_eq!(
            frame(&mut renderer, &list),
            [0, 0, 255, 255],
            "in-place patch repaints, no red ghost"
        );
        // Empty list: white canvas, not the previous frame.
        let empty = DisplayList::new();
        assert_eq!(
            frame(&mut renderer, &empty),
            [255, 255, 255, 255],
            "empty list paints the white canvas"
        );
    }

    #[test]
    fn record117_pipeline_creation_reports_no_validation_errors() {
        // Record 117: the record-113 clip uniform (`array<vec2<f32>, 32>`
        // in a uniform) failed Naga validation at `create_shader_module`,
        // which made every pipeline invalid and painted nothing on-box —
        // and the pixel tests still reported `ok`, because they skipped
        // (no adapter) in the sandbox and CI. This test creates the real
        // pipelines through `PaintRenderer::new` inside a validation
        // error scope and asserts the scope caught nothing: a shader
        // that fails Naga validation fails here, even if the pixels
        // downstream would have hidden it. Requires an adapter (see
        // `test_device`); with `PLUTO_REQUIRE_GPU=1` a missing adapter
        // is a failure, not a skip.
        let Some((device, _queue)) = test_device("pluto record117 pipelines") else {
            return;
        };
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _renderer = PaintRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let error = futures_executor::block_on(scope.pop());
        assert!(
            error.is_none(),
            "PaintRenderer::new raised a validation error: {error:?}"
        );
    }

    #[test]
    fn record115_backdrop_blur_params() {
        // σ is the radius; the kernel covers ±3σ, capped at 32
        // taps each side.
        assert_eq!(backdrop_blur_params(0.0), (0.0, 0));
        assert_eq!(backdrop_blur_params(5.0), (5.0, 15));
        assert_eq!(backdrop_blur_params(8.0), (8.0, 24));
        assert_eq!(backdrop_blur_params(20.0), (20.0, 32));
        assert_eq!(backdrop_blur_params(-3.0), (0.0, 0));
    }

    #[test]
    fn record115_backdrop_split_filters() {
        use pluto_css::CssLength;
        // Two blurs convolve (σ = √(Σσ²)); the colour ops keep
        // author order as (kind, value) pairs.
        let (sigma, ops) = backdrop_split_filters(&[
            FilterFunction::Blur(CssLength::Px(3.0)),
            FilterFunction::Brightness(1.5),
            FilterFunction::Blur(CssLength::Px(4.0)),
            FilterFunction::HueRotate(90.0),
        ]);
        assert!((sigma - 5.0).abs() < 1e-6, "3-4-5 triangle: σ {sigma}");
        assert_eq!(ops, vec![[0.0, 1.5], [3.0, 90.0]]);
        // Every colour function maps to its kind code.
        let (_, ops) = backdrop_split_filters(&[
            FilterFunction::Contrast(2.0),
            FilterFunction::Grayscale(0.5),
            FilterFunction::Invert(0.25),
            FilterFunction::Opacity(0.75),
            FilterFunction::Saturate(3.0),
            FilterFunction::Sepia(1.0),
        ]);
        assert_eq!(
            ops,
            vec![
                [1.0, 2.0],
                [2.0, 0.5],
                [4.0, 0.25],
                [5.0, 0.75],
                [6.0, 3.0],
                [7.0, 1.0],
            ]
        );
        // A list longer than the uniform's 8 ops truncates at
        // the tail.
        let many = vec![FilterFunction::Brightness(1.0); 10];
        let (_, ops) = backdrop_split_filters(&many);
        assert_eq!(ops.len(), BACKDROP_MAX_OPS);
    }

    #[test]
    fn record113_clip_path_polygon_renders_pixels() {
        // Record 113: the real paint path, pixel-checked — a red
        // box clipped to a triangle paints red inside the
        // triangle and white outside it (the box's bbox corner
        // is white, so the rect alone is not doing the clip).
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"clip\"></div></body></html>",
            ".clip { width: 100px; height: 100px; background-color: #ff0000; \
             clip-path: polygon(0 0, 100% 0, 0 100%); }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        assert_eq!(px(20, 20), [255, 0, 0, 255], "inside the triangle is red");
        assert_eq!(px(50, 50), [255, 0, 0, 255], "inside the triangle is red");
        assert_eq!(
            px(100, 100),
            [255, 255, 255, 255],
            "outside the triangle is white"
        );
        assert_eq!(
            px(60, 60),
            [255, 255, 255, 255],
            "past the hypotenuse is white"
        );
        assert_eq!(
            px(100, 20),
            [255, 255, 255, 255],
            "the box's top-right corner is white"
        );
        assert_eq!(
            px(200, 200),
            [255, 255, 255, 255],
            "outside the box is white"
        );
    }

    #[test]
    fn record113_clip_path_circle_renders_pixels() {
        // Record 113: the same probe for `circle()` — red inside
        // the disc, white in the box's corners.
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"clip\"></div></body></html>",
            ".clip { width: 100px; height: 100px; background-color: #ff0000; \
             clip-path: circle(50px at center); }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        assert_eq!(px(58, 58), [255, 0, 0, 255], "the centre is red");
        assert_eq!(px(58, 20), [255, 0, 0, 255], "inside the disc is red");
        assert_eq!(px(10, 10), [255, 255, 255, 255], "the corner is white");
        assert_eq!(px(100, 100), [255, 255, 255, 255], "the corner is white");
        assert_eq!(px(58, 100), [255, 0, 0, 255], "inside the disc is red");
    }

    #[test]
    fn record122_clip_path_ellipse_renders_pixels() {
        // Record 122: the ellipse probe record 113 left out —
        // a red box clipped by a non-circular ellipse paints red
        // inside the ellipse and white in the box's corners, so
        // the SDF's per-axis radii are really doing the clip.
        // (The circle test cannot catch an rx/ry swap; this one
        // can: swapping the radii would flip the red region.)
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"clip\"></div></body></html>",
            ".clip { width: 200px; height: 100px; background-color: #ff0000; \
             clip-path: ellipse(90px 40px at 50% 50%); }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        // Box at (8, 8)..(208, 108); centre (108, 58), rx 90, ry 40.
        assert_eq!(px(108, 58), [255, 0, 0, 255], "the centre is red");
        assert_eq!(
            px(150, 58),
            [255, 0, 0, 255],
            "inside on the long axis is red"
        );
        assert_eq!(
            px(60, 58),
            [255, 0, 0, 255],
            "inside on the long axis is red"
        );
        assert_eq!(
            px(108, 30),
            [255, 0, 0, 255],
            "inside on the short axis is red"
        );
        assert_eq!(px(180, 40), [255, 0, 0, 255], "inside the ellipse is red");
        assert_eq!(
            px(30, 58),
            [255, 0, 0, 255],
            "12px inside the left tip is red"
        );
        assert_eq!(
            px(12, 12),
            [255, 255, 255, 255],
            "the box's top-left corner is white"
        );
        assert_eq!(
            px(204, 12),
            [255, 255, 255, 255],
            "the box's top-right corner is white"
        );
        assert_eq!(
            px(12, 104),
            [255, 255, 255, 255],
            "the box's bottom-left corner is white"
        );
        assert_eq!(
            px(204, 104),
            [255, 255, 255, 255],
            "the box's bottom-right corner is white"
        );
        assert_eq!(
            px(15, 58),
            [255, 255, 255, 255],
            "just past the left tip is white"
        );
        assert_eq!(
            px(201, 58),
            [255, 255, 255, 255],
            "just past the right tip is white"
        );
        // Boundary with tolerance: the red run along the centre
        // row should span the full 2*rx = 180px, and along the
        // centre column the full 2*ry = 80px; the 1px AA at the
        // edge may move the count by a pixel or two either way.
        let redish = |p: [u8; 4]| p[0] > 200 && p[1] < 100;
        let row = (0..256).filter(|&x| redish(px(x, 58))).count();
        assert!(
            (176..=184).contains(&row),
            "centre row red run is 180px ± AA: got {row}"
        );
        let col = (0..256).filter(|&y| redish(px(108, y))).count();
        assert!(
            (77..=83).contains(&col),
            "centre column red run is 80px ± AA: got {col}"
        );
    }

    #[test]
    fn record122_clip_path_ellipse_at_position_renders_pixels() {
        // Record 122: the same probe for an offset ellipse —
        // `at 40% 60%` moves the centre off the box centre, so
        // the position math is exercised, not just a centred
        // ellipse. Percentages also exercise the f32 dust path:
        // 30% of 100px resolves to ry ≈ 30.000002 (record 113).
        // (The centre is picked so the whole ellipse stays
        // inside the box, so the row/column runs below measure
        // the ellipse alone, not the box edge.)
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"clip\"></div></body></html>",
            ".clip { width: 200px; height: 100px; background-color: #ff0000; \
             clip-path: ellipse(30% 30% at 40% 60%); }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        // Box at (8, 8)..(208, 108); centre (88, 68), rx 60, ry ~30.
        assert_eq!(px(88, 68), [255, 0, 0, 255], "the offset centre is red");
        assert_eq!(
            px(130, 68),
            [255, 0, 0, 255],
            "inside on the long axis is red"
        );
        assert_eq!(
            px(88, 45),
            [255, 0, 0, 255],
            "inside on the short axis is red"
        );
        assert_eq!(px(60, 80), [255, 0, 0, 255], "inside the ellipse is red");
        assert_eq!(
            px(40, 85),
            [255, 0, 0, 255],
            "inside near the lower-left is red"
        );
        assert_eq!(
            px(48, 28),
            [255, 255, 255, 255],
            "above the ellipse is white"
        );
        assert_eq!(
            px(88, 10),
            [255, 255, 255, 255],
            "above the ellipse is white"
        );
        assert_eq!(
            px(180, 40),
            [255, 255, 255, 255],
            "the box's top-right is white"
        );
        assert_eq!(
            px(200, 15),
            [255, 255, 255, 255],
            "the box's top-right corner is white"
        );
        assert_eq!(
            px(200, 100),
            [255, 255, 255, 255],
            "past the right tip is white"
        );
        assert_eq!(
            px(150, 95),
            [255, 255, 255, 255],
            "past the right tip is white"
        );
        assert_eq!(
            px(20, 20),
            [255, 255, 255, 255],
            "the box's top-left corner is white"
        );
        // Boundary with tolerance, as above: 2*rx = 120px along
        // the centre row, 2*ry = 60px along the centre column.
        let redish = |p: [u8; 4]| p[0] > 200 && p[1] < 100;
        let row = (0..256).filter(|&x| redish(px(x, 68))).count();
        assert!(
            (116..=124).contains(&row),
            "centre row red run is 120px ± AA: got {row}"
        );
        let col = (0..256).filter(|&y| redish(px(88, y))).count();
        assert!(
            (57..=63).contains(&col),
            "centre column red run is 60px ± AA: got {col}"
        );
    }

    #[test]
    fn record113_clip_path_path_renders_pixels() {
        // Record 113: the same probe for `path()` — the flattened
        // triangle clips exactly like the `polygon()` one.
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"clip\"></div></body></html>",
            ".clip { width: 100px; height: 100px; background-color: #ff0000; \
             clip-path: path(\"M 0 0 L 100 0 L 0 100 Z\"); }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        assert_eq!(
            px(20, 20),
            [255, 0, 0, 255],
            "inside the path triangle is red"
        );
        assert_eq!(
            px(100, 100),
            [255, 255, 255, 255],
            "outside the path triangle is white"
        );
    }

    /// A page with a sharp red/blue vertical boundary and a
    /// transparent panel over it: the panel's backdrop is the
    /// two divs, the panel itself paints nothing.
    fn record115_boundary_page(filter: &str) -> (String, String) {
        (
            "<html><head></head><body><div class=\"blue\"></div><div class=\"panel\"></div></body></html>"
                .to_string(),
            format!(
                "body {{ margin: 0; background-color: #ff0000; }} \
                 .blue {{ position: absolute; left: 128px; top: 0; width: 128px; height: 256px; background-color: #0000ff; }} \
                 .panel {{ position: absolute; left: 88px; top: 88px; width: 80px; height: 80px; backdrop-filter: {filter}; }}"
            ),
        )
    }

    #[test]
    fn record115_backdrop_blur_renders_pixels() {
        // Record 115: the real paint path, pixel-checked — a
        // `blur(8px)` panel over a sharp red/blue boundary
        // mixes the two colours at the boundary (neither pure
        // red nor pure blue), leaves uniform red alone 3.5σ
        // away, and leaves the boundary sharp outside the panel.
        let (html, css) = record115_boundary_page("blur(8px)");
        let Some(bytes) = render_page_pixels(&html, &css) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        let at = px(128, 128);
        assert!(
            (90..=170).contains(&at[0]) && (90..=170).contains(&at[2]),
            "at the boundary inside the panel the blur mixes red and blue: {at:?}"
        );
        assert_eq!(at[1], 0, "no green in the mix: {at:?}");
        let far = px(100, 128);
        assert!(
            far[0] > 240 && far[2] < 15,
            "3.5σ from the boundary the blur of uniform red is still red: {far:?}"
        );
        assert_eq!(
            px(127, 200),
            [255, 0, 0, 255],
            "outside the panel the boundary stays sharp red"
        );
        assert_eq!(
            px(129, 200),
            [0, 0, 255, 255],
            "outside the panel the boundary stays sharp blue"
        );
    }

    #[test]
    fn record115_backdrop_no_filter_stays_sharp() {
        // The control for the blur probe: the same panel with
        // no `backdrop-filter` paints nothing, so the boundary
        // pixel under it is the sharp blue of the right half.
        let (html, css) = record115_boundary_page("none");
        let Some(bytes) = render_page_pixels(&html, &css) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        assert_eq!(
            px(128, 128),
            [0, 0, 255, 255],
            "no filter, no blur: sharp blue"
        );
        assert_eq!(px(100, 128), [255, 0, 0, 255], "no filter: sharp red");
    }

    #[test]
    fn record115_backdrop_brightness_renders_pixels() {
        // Record 115: the colour-op chain — `brightness(0.5)`
        // halves the backdrop red under the panel, and leaves
        // the rest of the page alone.
        let (html, css) = record115_boundary_page("brightness(0.5)");
        let Some(bytes) = render_page_pixels(&html, &css) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        let at = px(100, 128);
        assert!(
            (120..=135).contains(&at[0]) && at[1] == 0 && at[2] == 0,
            "brightness(0.5) halves the red backdrop: {at:?}"
        );
        assert_eq!(
            px(100, 200),
            [255, 0, 0, 255],
            "outside the panel the red is untouched"
        );
    }

    #[test]
    fn record115_backdrop_grayscale_renders_pixels() {
        // Record 115: `grayscale(1)` turns the red backdrop
        // into its luma grey (0.2126 * 255 ≈ 54).
        let (html, css) = record115_boundary_page("grayscale(1)");
        let Some(bytes) = render_page_pixels(&html, &css) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        let at = px(100, 128);
        assert!(
            (50..=58).contains(&at[0]) && at[0] == at[1] && at[1] == at[2],
            "grayscale(1) turns red into luma grey: {at:?}"
        );
    }

    #[test]
    fn record115_backdrop_negative_child_paints_crisp() {
        // Record 115: the stacking-context pixel proof — a
        // negative-`z-index` red child of a blurred panel paints
        // AFTER the backdrop capture (contained in the panel's
        // stacking context), so its pixels are crisp red, not a
        // blurred mix of red and the blue page behind it.
        let Some(bytes) = render_page_pixels(
            "<html><head></head><body><div class=\"card\"><div class=\"neg\"></div></div></body></html>",
            "body { margin: 0; background-color: #0000ff; } \
             .card { position: relative; left: 88px; top: 88px; width: 80px; height: 80px; backdrop-filter: blur(8px); } \
             .neg { position: absolute; left: 12px; top: 12px; width: 40px; height: 40px; z-index: -1; background-color: #ff0000; }",
        ) else {
            return;
        };
        let px = |x, y| pixel(&bytes, 256, x, y);
        assert_eq!(
            px(120, 120),
            [255, 0, 0, 255],
            "the negative child paints crisp red over the blurred backdrop"
        );
        assert_eq!(
            px(95, 95),
            [0, 0, 255, 255],
            "inside the card but outside the child the backdrop is the blue page"
        );
    }
}

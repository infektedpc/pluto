//! HTML5 2D canvas backing store (Stage 15, M7 Phase 3, Rec 8/9).
//!
//! [`Canvas2d`] is the worker-side canvas bitmap + context state:
//! the JS bindings (pluto-js) talk to it through the [`DomHost`]
//! canvas call (plain data only — pluto-js never imports this
//! crate), the production host (`pluto-browser`) owns one per
//! `<canvas>` element, and the tab thread drains dirty bitmaps
//! into `ResourceReady` + `Blob` (the same producer path Phase 2
//! built for rasterised SVG — see [`crate::svg`]).
//!
//! Raster resolution is fixed: the bitmap is the canvas's
//! `width` × `height` attributes (300×150 default, honoured by
//! layout since Phase 1). Setting `width` / `height` from JS
//! resets the bitmap and the whole context state, per spec.
//! Updates are full-frame only, and a bitmap is re-sent only
//! when its `dirty` flag is set (a static canvas costs one
//! `ResourceReady` frame, not one per tick — the 64 MiB /
//! ~498 MB/s-at-1080p60 ceiling from the research report).
//!
//! Drawing reuses Phase 2's machinery: lyon tessellation
//! ([`crate::path`]) for fills/strokes and the CPU rasteriser
//! ([`crate::raster`]) for the bitmap. Gradient paints evaluate
//! per pixel through a coverage mask (the radial-gradient lesson
//! from `svg.rs` — per-vertex colours cannot express a radial
//! gradient). Text is shaped with cosmic-text and rasterised
//! with `SwashCache` (the same pair the renderer uses for glyphs).
//!
//! Tainting (Rec 9): [`Canvas2d::origin_clean`] starts `true`.
//! Drawing a cross-origin image without CORS approval taints the
//! canvas (the host decides what counts as cross-origin — see
//! [`crate::svg`] / `pluto-net::cors::tainting_for` for the fetch
//! model this extends); a tainted canvas refuses pixel readback
//! ([`Canvas2d::get_image_data`], [`Canvas2d::to_data_url`]
//! return [`CanvasError::Tainted`]). `putImageData` writes pixels
//! and exposes nothing, so — per spec — it is allowed on a
//! tainted canvas. A canvas drawn from another tainted canvas
//! inherits the taint.
//!
//! Stage 5a (canvas completion): `globalAlpha`, the full
//! `globalCompositeOperation` set (Porter-Duff + W3C blend
//! modes), shadows (offset/blur/colour), `setLineDash` +
//! `lineDashOffset`, `CanvasPattern` paints (all repetition
//! modes + pattern transform), conic gradients, the `filter`
//! function list (blur/brightness/contrast/grayscale/sepia/
//! invert/opacity/saturate/hue-rotate), and
//! `imageSmoothingEnabled` (bilinear vs nearest in
//! `drawImage`) are implemented in this rasteriser: every
//! paint operation renders into a premultiplied source layer,
//! the filter and shadow are applied to that layer, and the
//! layer is composited onto the bitmap under the current
//! composite operation and clip. This CPU raster is the
//! canvas spec surface; the hardware (GPU) page-paint path
//! is untouched and no software fallback is introduced
//! anywhere else.
//!
//! Documented approximations: `arc` flattens to line segments;
//! `fillText`/`strokeText` honour the `font` string's style,
//! weight, size, and family list (Stage 3: resolved through
//! pluto-layout's font module, `@font-face` faces included via
//! the shared registry); non-uniform CTM
//! scales apply the x-scale to glyph size; shadow/filter blur
//! is a three-pass box blur approximating a Gaussian (sigma =
//! `shadowBlur / 2`, resp. the `blur()` length), not an exact
//! Gaussian; `imageSmoothingQuality` medium/high use the same
//! bilinear sampler as low (no mipmaps); pattern sampling is
//! nearest-neighbour; `filter: url(…)` / `drop-shadow(…)` are
//! rejected by the filter parser (the setter ignores them, so
//! the previous filter stays — the JS layer must not expose
//! what it cannot carry to this raster).

use crate::path::{
    FillRule, SvgPath, VectorVertex, parse_line_cap, parse_line_join, path_from_rect,
    tessellate_fill, tessellate_stroke,
};
use crate::raster::{rasterize_coverage, rasterize_triangles_into};
use crate::svg::{MAX_RASTER_PIXELS, affine_inverse};
use crate::{DecodedImage, ResourceId};
use pluto_css::{Affine, Value, parse_value};
use pluto_html::NodeId as DomId;
use slotmap::Key as _;

/// Resource-id base for canvas bitmaps. Deterministic per
/// element (`BASE | slot-index`), like [`crate::svg::svg_blob_id`]
/// — a scroll rebuild names the id the tab thread already holds.
pub const CANVAS_BLOB_ID_BASE: u32 = 0x6000_0000;

/// Deterministic blob id for a `<canvas>` element's bitmap.
pub fn canvas_blob_id(id: DomId) -> ResourceId {
    ResourceId(CANVAS_BLOB_ID_BASE | (id.data().as_ffi() as u32 & 0x00FF_FFFF))
}

/// Resource-id base for video frames (Stage 16, M8 Phase 2,
/// Rec 5). Beside the canvas base: a video frame Blob is named
/// `BASE | slot-index` for its element, so a scroll rebuild
/// names the id the shell already holds (it re-uploads the
/// latest frame under the same id).
pub const VIDEO_BLOB_ID_BASE: u32 = 0x7000_0000;

/// Deterministic blob id for a `<video>` element's current frame.
pub fn video_blob_id(id: DomId) -> ResourceId {
    ResourceId(VIDEO_BLOB_ID_BASE | (id.data().as_ffi() as u32 & 0x00FF_FFFF))
}

/// True when `id` names a video-frame Blob (Stage 16, M8
/// Phase 2, Rec 5): the frame cache evicts these first.
pub fn is_video_blob_id(id: ResourceId) -> bool {
    (id.0 & 0xFF00_0000) == VIDEO_BLOB_ID_BASE
}

/// What a canvas operation can fail with. `Tainted` is the Rec 9
/// readback refusal (surfaced to JS as a `SecurityError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasError {
    /// The canvas is tainted: pixel readback is refused.
    Tainted,
    /// The requested bitmap would exceed [`MAX_RASTER_PIXELS`].
    TooLarge,
    /// The canvas has a zero width or height (no bitmap).
    Empty,
}

/// Parse a CSS colour spelling (`#rgb`, `#rrggbb`, `red`,
/// `rgb(…)` / `rgba(…)`) as used for `fillStyle` /
/// `strokeStyle`. Only the spellings the style layer already
/// understands are supported (hex + named colours +
/// `rgb()`/`rgba()` via [`pluto_css::parse_value`]).
pub fn parse_canvas_color(value: &str) -> Option<[u8; 4]> {
    match parse_value(value) {
        Value::Color(r, g, b) => Some([r, g, b, 255]),
        Value::ColorA(r, g, b, a) => Some([r, g, b, (a.clamp(0.0, 1.0) * 255.0) as u8]),
        _ => None,
    }
}

/// Format a colour as the `fillStyle` getter returns it: `#rrggbb`
/// for opaque colours, `rgba(r, g, b, a)` otherwise.
pub fn format_canvas_color(color: [u8; 4]) -> String {
    if color[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            color[0],
            color[1],
            color[2],
            color[3] as f32 / 255.0
        )
    }
}

/// A canvas gradient (from `createLinearGradient` /
/// `createRadialGradient`): geometry in user space + stops.
/// `createRadialGradient` has two circles (start + end); a
/// linear gradient is the segment between its two points.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasGradientKind {
    Linear {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    Radial {
        x1: f32,
        y1: f32,
        r1: f32,
        x2: f32,
        y2: f32,
        r2: f32,
    },
    /// `createConicGradient(startAngle, x, y)`: stops sweep
    /// clockwise (in y-down canvas space) around `(x, y)`,
    /// offset 0 at `start_angle` radians measured from the
    /// positive x-axis (the canvas convention — unlike CSS
    /// `conic-gradient`, whose 0deg points up).
    Conic {
        start_angle: f32,
        x: f32,
        y: f32,
    },
}

/// One canvas gradient: kind + stops (`offset` in 0..=1, colour
/// straight-alpha RGBA bytes). Stops are kept sorted by offset
/// (added out of order, they sort on insert — the spec sorts
/// them by offset at paint time).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasGradient {
    pub kind: CanvasGradientKind,
    pub stops: Vec<(f32, [u8; 4])>,
}

impl CanvasGradient {
    pub fn new(kind: CanvasGradientKind) -> Self {
        Self {
            kind,
            stops: Vec::new(),
        }
    }

    /// Add a stop (clamped to 0..=1; stops stay sorted).
    pub fn add_stop(&mut self, offset: f32, color: [u8; 4]) {
        let offset = offset.clamp(0.0, 1.0);
        self.stops.push((offset, color));
        self.stops
            .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }

    /// The colour at user-space point `p` (straight-alpha floats).
    /// Linear: projection onto the segment. Radial: solve for the
    /// `t` whose interpolated circle passes through `p`
    /// (`|p - c(t)| = r(t)`); outside 0..=1 the ends clamp.
    pub fn color_at(&self, p: [f32; 2]) -> [f32; 4] {
        if self.stops.is_empty() {
            return [0.0, 0.0, 0.0, 0.0];
        }
        let t = match self.kind {
            CanvasGradientKind::Linear { x1, y1, x2, y2 } => {
                let dx = x2 - x1;
                let dy = y2 - y1;
                let len2 = dx * dx + dy * dy;
                if len2 <= 0.0 {
                    0.0
                } else {
                    ((p[0] - x1) * dx + (p[1] - y1) * dy) / len2
                }
            }
            CanvasGradientKind::Radial {
                x1,
                y1,
                r1,
                x2,
                y2,
                r2,
            } => {
                // |p - (c1 + t (c2 - c1))| = r1 + t (r2 - r1):
                // a quadratic in t. The root in [0, 1] is the
                // parameter; a degenerate (concentric, equal radii)
                // gradient is t = 0.
                let dcx = x2 - x1;
                let dcy = y2 - y1;
                let dr = r2 - r1;
                let px = p[0] - x1;
                let py = p[1] - y1;
                let a = dcx * dcx + dcy * dcy - dr * dr;
                let b = -2.0 * (px * dcx + py * dcy) - 2.0 * r1 * dr;
                let c = px * px + py * py - r1 * r1;
                if a.abs() < f32::EPSILON {
                    if b.abs() < f32::EPSILON {
                        0.0
                    } else {
                        (-c / b).clamp(0.0, 1.0)
                    }
                } else {
                    let disc = b * b - 4.0 * a * c;
                    if disc < 0.0 {
                        0.0
                    } else {
                        let sq = disc.sqrt();
                        let t1 = (-b - sq) / (2.0 * a);
                        let t2 = (-b + sq) / (2.0 * a);
                        if (0.0..=1.0).contains(&t1) {
                            t1
                        } else if (0.0..=1.0).contains(&t2) {
                            t2
                        } else {
                            t1.clamp(0.0, 1.0)
                        }
                    }
                }
            }
            CanvasGradientKind::Conic {
                start_angle,
                x,
                y,
            } => {
                let angle = (p[1] - y).atan2(p[0] - x);
                (angle - start_angle).rem_euclid(std::f32::consts::TAU)
                    / std::f32::consts::TAU
            }
        };
        let t = t.clamp(0.0, 1.0);
        let at = |(_, c): (f32, [u8; 4])| -> [f32; 4] {
            [
                c[0] as f32 / 255.0,
                c[1] as f32 / 255.0,
                c[2] as f32 / 255.0,
                c[3] as f32 / 255.0,
            ]
        };
        if self.stops.len() == 1 || t <= self.stops[0].0 {
            return at(self.stops[0]);
        }
        let last = self.stops.len() - 1;
        if t >= self.stops[last].0 {
            return at(self.stops[last]);
        }
        for w in self.stops.windows(2) {
            let (a, b) = (w[0], w[1]);
            if t >= a.0 && t <= b.0 {
                let span = (b.0 - a.0).max(f32::EPSILON);
                let f = (t - a.0) / span;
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
        at(self.stops[last])
    }
}

/// A canvas paint: a solid colour or a gradient.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasPaint {
    Solid([u8; 4]),
    Gradient(CanvasGradient),
}

impl CanvasPaint {
    /// The colour at user-space point `p` (straight-alpha floats).
    pub fn color_at(&self, p: [f32; 2]) -> [f32; 4] {
        match self {
            CanvasPaint::Solid(c) => [
                c[0] as f32 / 255.0,
                c[1] as f32 / 255.0,
                c[2] as f32 / 255.0,
                c[3] as f32 / 255.0,
            ],
            CanvasPaint::Gradient(g) => g.color_at(p),
        }
    }

    pub fn is_gradient(&self) -> bool {
        matches!(self, CanvasPaint::Gradient(_))
    }
}

impl Default for CanvasPaint {
    fn default() -> Self {
        CanvasPaint::Solid([0, 0, 0, 255])
    }
}

/// How a [`CanvasPattern`] tiles (`createPattern` repetition).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternRepetition {
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

impl PatternRepetition {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "repeat" => Some(Self::Repeat),
            "repeat-x" => Some(Self::RepeatX),
            "repeat-y" => Some(Self::RepeatY),
            "no-repeat" => Some(Self::NoRepeat),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Repeat => "repeat",
            Self::RepeatX => "repeat-x",
            Self::RepeatY => "repeat-y",
            Self::NoRepeat => "no-repeat",
        }
    }
}

/// A `CanvasPattern` paint: a bitmap tiled in user space.
/// Kept beside [`CanvasPaint`] (not a variant of it) so the
/// host layers' exhaustive paint matches stay valid; the
/// context holds an optional pattern per fill/stroke and it
/// overrides the solid/gradient paint while set.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasPattern {
    pub image: DecodedImage,
    pub repetition: PatternRepetition,
    /// Pattern transform (`CanvasPattern.setTransform`):
    /// maps pattern space to user space.
    pub transform: Affine,
}

impl CanvasPattern {
    pub fn new(image: DecodedImage, repetition: PatternRepetition) -> Self {
        Self {
            image,
            repetition,
            transform: Affine::identity(),
        }
    }

    pub fn set_transform(&mut self, transform: Affine) {
        self.transform = transform;
    }

    /// The colour at user-space point `p` (straight-alpha
    /// floats; transparent outside the tile for the
    /// non-repeating axes). Nearest-neighbour sampling.
    pub fn color_at(&self, p: [f32; 2]) -> [f32; 4] {
        let (w, h) = (self.image.width as f32, self.image.height as f32);
        if w <= 0.0 || h <= 0.0 {
            return [0.0; 4];
        }
        let Some(inv) = affine_inverse(self.transform) else {
            return [0.0; 4];
        };
        let (mut x, mut y) = inv.apply(p[0], p[1]);
        match self.repetition {
            PatternRepetition::Repeat => {
                x = x.rem_euclid(w);
                y = y.rem_euclid(h);
            }
            PatternRepetition::RepeatX => {
                x = x.rem_euclid(w);
                if !(0.0..h).contains(&y) {
                    return [0.0; 4];
                }
            }
            PatternRepetition::RepeatY => {
                y = y.rem_euclid(h);
                if !(0.0..w).contains(&x) {
                    return [0.0; 4];
                }
            }
            PatternRepetition::NoRepeat => {
                if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
                    return [0.0; 4];
                }
            }
        }
        let px = (x.floor() as usize).min(self.image.width as usize - 1);
        let py = (y.floor() as usize).min(self.image.height as usize - 1);
        let idx = (py * self.image.width as usize + px) * 4;
        let c = &self.image.rgba[idx..idx + 4];
        [
            c[0] as f32 / 255.0,
            c[1] as f32 / 255.0,
            c[2] as f32 / 255.0,
            c[3] as f32 / 255.0,
        ]
    }
}

/// `globalCompositeOperation`: the Porter-Duff operators plus
/// the W3C blend modes canvas exposes. All 26 values are
/// implemented in [`composite_pixel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositeOp {
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl CompositeOp {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "source-over" => Self::SourceOver,
            "source-in" => Self::SourceIn,
            "source-out" => Self::SourceOut,
            "source-atop" => Self::SourceAtop,
            "destination-over" => Self::DestinationOver,
            "destination-in" => Self::DestinationIn,
            "destination-out" => Self::DestinationOut,
            "destination-atop" => Self::DestinationAtop,
            "lighter" => Self::Lighter,
            "copy" => Self::Copy,
            "xor" => Self::Xor,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SourceOver => "source-over",
            Self::SourceIn => "source-in",
            Self::SourceOut => "source-out",
            Self::SourceAtop => "source-atop",
            Self::DestinationOver => "destination-over",
            Self::DestinationIn => "destination-in",
            Self::DestinationOut => "destination-out",
            Self::DestinationAtop => "destination-atop",
            Self::Lighter => "lighter",
            Self::Copy => "copy",
            Self::Xor => "xor",
            Self::Multiply => "multiply",
            Self::Screen => "screen",
            Self::Overlay => "overlay",
            Self::Darken => "darken",
            Self::Lighten => "lighten",
            Self::ColorDodge => "color-dodge",
            Self::ColorBurn => "color-burn",
            Self::HardLight => "hard-light",
            Self::SoftLight => "soft-light",
            Self::Difference => "difference",
            Self::Exclusion => "exclusion",
            Self::Hue => "hue",
            Self::Saturation => "saturation",
            Self::Color => "color",
            Self::Luminosity => "luminosity",
        }
    }

    /// True when a fully transparent source pixel still
    /// erases the destination (so pixels outside the drawn
    /// shape's layer must be cleared too, within the clip):
    /// `copy`, `source-in`, `source-out`, `destination-in`
    /// and `destination-atop` all have destination
    /// coefficient 0 when the source alpha is 0.
    fn erases_uncovered(&self) -> bool {
        matches!(
            self,
            Self::Copy
                | Self::SourceIn
                | Self::SourceOut
                | Self::DestinationIn
                | Self::DestinationAtop
        )
    }

    fn is_blend(&self) -> bool {
        !matches!(
            self,
            Self::SourceOver
                | Self::SourceIn
                | Self::SourceOut
                | Self::SourceAtop
                | Self::DestinationOver
                | Self::DestinationIn
                | Self::DestinationOut
                | Self::DestinationAtop
                | Self::Lighter
                | Self::Copy
                | Self::Xor
        )
    }
}

/// One parsed `filter` function. Amounts are unitless
/// multipliers (percentages already divided by 100);
/// `Blur` is a length in device pixels (the Gaussian sigma),
/// `HueRotate` is degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FilterFn {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    Sepia(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    HueRotate(f32),
}

/// A parsed canvas `filter` value: `none`, or a sequence of
/// filter functions applied left to right to the source
/// layer before compositing. `url(…)` and `drop-shadow(…)`
/// are not supported and make the whole value invalid
/// (the setter then keeps the previous filter, per spec
/// invalid-assignment behaviour).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasFilter {
    text: String,
    fns: Vec<FilterFn>,
}

impl Default for CanvasFilter {
    fn default() -> Self {
        Self {
            text: "none".to_string(),
            fns: Vec::new(),
        }
    }
}

impl CanvasFilter {
    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed == "none" {
            return Some(Self::default());
        }
        if trimmed.is_empty() {
            return None;
        }
        let mut fns = Vec::new();
        let mut rest = trimmed;
        while !rest.is_empty() {
            let open = rest.find('(')?;
            let name = rest[..open].trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                return None;
            }
            let close = rest[open..].find(')')? + open;
            let arg = rest[open + 1..close].trim();
            let amount = |default: f32| -> Option<f32> {
                if arg.is_empty() {
                    return Some(default);
                }
                if let Some(pct) = arg.strip_suffix('%') {
                    pct.trim().parse::<f32>().ok().map(|v| v / 100.0)
                } else {
                    arg.parse::<f32>().ok()
                }
            };
            let f = match name {
                "blur" => {
                    let len = arg.strip_suffix("px").unwrap_or(arg).trim();
                    let v: f32 = if len.is_empty() {
                        0.0
                    } else {
                        len.parse().ok()?
                    };
                    if v < 0.0 {
                        return None;
                    }
                    FilterFn::Blur(v)
                }
                "brightness" => FilterFn::Brightness(amount(1.0)?),
                "contrast" => FilterFn::Contrast(amount(1.0)?),
                "grayscale" => FilterFn::Grayscale(amount(1.0)?.clamp(0.0, 1.0)),
                "sepia" => FilterFn::Sepia(amount(1.0)?.clamp(0.0, 1.0)),
                "invert" => FilterFn::Invert(amount(1.0)?.clamp(0.0, 1.0)),
                "opacity" => FilterFn::Opacity(amount(1.0)?.clamp(0.0, 1.0)),
                "saturate" => FilterFn::Saturate(amount(1.0)?),
                "hue-rotate" => {
                    let deg = if let Some(v) = arg.strip_suffix("deg") {
                        v.trim().parse::<f32>().ok()?
                    } else if let Some(v) = arg.strip_suffix("rad") {
                        v.trim().parse::<f32>().ok()?.to_degrees()
                    } else if let Some(v) = arg.strip_suffix("turn") {
                        v.trim().parse::<f32>().ok()? * 360.0
                    } else if arg.is_empty() {
                        0.0
                    } else {
                        arg.parse::<f32>().ok()?
                    };
                    FilterFn::HueRotate(deg)
                }
                _ => return None,
            };
            fns.push(f);
            rest = rest[close + 1..].trim_start();
        }
        if fns.is_empty() {
            return None;
        }
        Some(Self {
            text: trimmed.to_string(),
            fns,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_none(&self) -> bool {
        self.fns.is_empty()
    }

    /// Total blur spread in pixels (for layer padding).
    fn blur_spread(&self) -> usize {
        self.fns
            .iter()
            .map(|f| match f {
                FilterFn::Blur(v) => blur_radius(*v) * 3 + 1,
                _ => 0,
            })
            .sum()
    }
}

/// Box-blur radius approximating a Gaussian of sigma `sigma`
/// (three passes of this radius). Capped so a hostile
/// `blur(100000px)` cannot force unbounded padding; the
/// separable sliding-window blur itself is O(pixels).
fn blur_radius(sigma: f32) -> usize {
    if sigma <= 0.0 || !sigma.is_finite() {
        0
    } else {
        // Three box passes of radius r have variance
        // r(r+1); pick r so that matches sigma^2.
        let r = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).floor();
        (r as usize).clamp(1, 256)
    }
}

/// The parsed canvas `font` shorthand (Stage 3): style, numeric
/// weight, size in px, and the author family list. Resolution to
/// an installed/`@font-face` face happens at shape time through
/// pluto-layout's font module, same as page text.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCanvasFont {
    pub size: f32,
    pub weight: u16,
    pub style: pluto_layout::FontStyle,
    pub family: String,
}

impl Default for ParsedCanvasFont {
    fn default() -> Self {
        Self {
            size: 10.0,
            weight: 400,
            style: pluto_layout::FontStyle::Normal,
            family: "sans-serif".to_string(),
        }
    }
}

/// Parse a canvas `font` shorthand: `[style] [variant] [weight]
/// size[/line-height] family-list`. Relative sizes (`em`/`%`)
/// resolve against the 16px initial size (the canvas has no
/// element font to inherit from here — documented approximation).
/// An unparseable string keeps `fallback_size` with the default
/// sans family, matching the old size-only behaviour.
pub fn parse_canvas_font(font: &str, fallback_size: f32) -> ParsedCanvasFont {
    // Tokenise respecting quotes (family names may be quoted and
    // contain spaces); commas stay attached to tokens.
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in font.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    fn size_px(tok: &str) -> Option<f32> {
        let base = tok.split('/').next().unwrap_or(tok);
        let lower = base.to_ascii_lowercase();
        let keyword = match lower.as_str() {
            "xx-small" => Some(9.0),
            "x-small" => Some(10.0),
            "small" => Some(13.0),
            "medium" => Some(16.0),
            "large" => Some(18.0),
            "x-large" => Some(24.0),
            "xx-large" => Some(32.0),
            _ => None,
        };
        if keyword.is_some() {
            return keyword;
        }
        for (unit, factor) in [
            ("px", 1.0f32),
            ("pt", 96.0 / 72.0),
            ("pc", 16.0),
            ("in", 96.0),
            ("cm", 96.0 / 2.54),
            ("mm", 96.0 / 25.4),
            ("rem", 16.0),
            ("em", 16.0),
            ("%", 0.16),
        ] {
            if let Some(num) = lower.strip_suffix(unit) {
                if let Ok(v) = num.parse::<f32>() {
                    if v > 0.0 {
                        return Some(v * factor);
                    }
                }
            }
        }
        None
    }
    let mut parsed = ParsedCanvasFont {
        size: if fallback_size > 0.0 { fallback_size } else { 10.0 },
        ..ParsedCanvasFont::default()
    };
    let Some(size_idx) = tokens.iter().position(|t| size_px(t).is_some()) else {
        return parsed;
    };
    parsed.size = size_px(&tokens[size_idx]).unwrap_or(parsed.size);
    for tok in &tokens[..size_idx] {
        match tok.to_ascii_lowercase().as_str() {
            "italic" => parsed.style = pluto_layout::FontStyle::Italic,
            "oblique" => parsed.style = pluto_layout::FontStyle::Oblique,
            "bold" | "bolder" => parsed.weight = 700,
            "lighter" => parsed.weight = 300,
            "normal" | "small-caps" | "all-small-caps" | "petite-caps" | "all-petite-caps"
            | "unicase" | "titling-caps" | "condensed" | "expanded" | "ultra-condensed"
            | "extra-condensed" | "semi-condensed" | "semi-expanded" | "extra-expanded"
            | "ultra-expanded" => {}
            other => {
                if let Ok(w) = other.parse::<u16>() {
                    if (1..=1000).contains(&w) {
                        parsed.weight = w;
                    }
                }
            }
        }
    }
    let family = tokens[size_idx + 1..].join(" ");
    if !family.trim().is_empty() {
        parsed.family = family;
    }
    parsed
}

/// One saved context state (`save()` / `restore()`): everything
/// `save()` snapshots per spec (transform, paints, line style,
/// font, text alignment, clip mask). The path is NOT saved.
#[derive(Debug, Clone)]
struct SavedState {
    transform: Affine,
    fill: CanvasPaint,
    stroke: CanvasPaint,
    fill_pattern: Option<CanvasPattern>,
    stroke_pattern: Option<CanvasPattern>,
    line_width: f32,
    line_cap: lyon::tessellation::LineCap,
    line_join: lyon::tessellation::LineJoin,
    miter_limit: f32,
    line_dash: Vec<f32>,
    line_dash_offset: f32,
    global_alpha: f32,
    composite: CompositeOp,
    shadow_color: [u8; 4],
    shadow_blur: f32,
    shadow_offset_x: f32,
    shadow_offset_y: f32,
    filter: CanvasFilter,
    image_smoothing: bool,
    image_smoothing_quality: String,
    clip_mask: Option<Vec<u8>>,
    font: String,
    font_size: f32,
    parsed_font: ParsedCanvasFont,
    text_align: String,
    text_baseline: String,
}

/// The 2D canvas: bitmap + context state. All coordinates the
/// methods take are user-space (the CTM maps them to device
/// pixels); the bitmap is `width` × `height` device pixels.
pub struct Canvas2d {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    origin_clean: bool,
    dirty: bool,
    transform: Affine,
    fill: CanvasPaint,
    stroke: CanvasPaint,
    fill_pattern: Option<CanvasPattern>,
    stroke_pattern: Option<CanvasPattern>,
    line_width: f32,
    line_cap: lyon::tessellation::LineCap,
    line_join: lyon::tessellation::LineJoin,
    miter_limit: f32,
    line_dash: Vec<f32>,
    line_dash_offset: f32,
    global_alpha: f32,
    composite: CompositeOp,
    shadow_color: [u8; 4],
    shadow_blur: f32,
    shadow_offset_x: f32,
    shadow_offset_y: f32,
    filter: CanvasFilter,
    image_smoothing: bool,
    image_smoothing_quality: String,
    path: SvgPath,
    /// Current point of the path (`None` = no subpath yet).
    current: Option<[f32; 2]>,
    /// Start point of the current subpath (for `closePath`).
    subpath_start: Option<[f32; 2]>,
    /// Clip mask in device pixels (`None` = no clip). A mask is
    /// the intersection of every `clip()` so far, in device
    /// space (the CTM at `clip()` time is baked in).
    clip_mask: Option<Vec<u8>>,
    saved: Vec<SavedState>,
    font: String,
    font_size: f32,
    parsed_font: ParsedCanvasFont,
    text_align: String,
    text_baseline: String,
}

impl Canvas2d {
    /// A fresh canvas: transparent-black bitmap, origin-clean,
    /// default context state (spec defaults: black fill, black
    /// stroke, lineWidth 1, butt/miter, `10px sans-serif`).
    /// Returns `None` when the bitmap would exceed
    /// [`MAX_RASTER_PIXELS`] (the caller keeps the old canvas).
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if (width as usize).saturating_mul(height as usize)
            > MAX_RASTER_PIXELS
        {
            return None;
        }
        Some(Self {
            width,
            height,
            rgba: vec![0u8; (width as usize) * (height as usize) * 4],
            origin_clean: true,
            dirty: false,
            transform: Affine::identity(),
            fill: CanvasPaint::Solid([0, 0, 0, 255]),
            stroke: CanvasPaint::Solid([0, 0, 0, 255]),
            fill_pattern: None,
            stroke_pattern: None,
            line_width: 1.0,
            line_cap: lyon::tessellation::LineCap::Butt,
            line_join: lyon::tessellation::LineJoin::Miter,
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            global_alpha: 1.0,
            composite: CompositeOp::SourceOver,
            shadow_color: [0, 0, 0, 0],
            shadow_blur: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            filter: CanvasFilter::default(),
            image_smoothing: true,
            image_smoothing_quality: "low".to_string(),
            path: SvgPath::new(),
            current: None,
            subpath_start: None,
            clip_mask: None,
            saved: Vec::new(),
            font: "10px sans-serif".to_string(),
            font_size: 10.0,
            parsed_font: ParsedCanvasFont::default(),
            text_align: "start".to_string(),
            text_baseline: "alphabetic".to_string(),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// True when the canvas has never drawn cross-origin content
    /// (Rec 9 origin-clean flag).
    pub fn origin_clean(&self) -> bool {
        self.origin_clean
    }

    /// Mark the canvas tainted (a cross-origin drawImage, or a
    /// draw from a tainted canvas). Irreversible until resize.
    pub fn taint(&mut self) {
        self.origin_clean = false;
    }

    /// True when the bitmap changed since the last drain (the tab
    /// thread only re-sends dirty bitmaps).
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// The bitmap as a decoded image (a copy — the caller owns
    /// the pixels it announces), clearing the dirty flag.
    pub fn take_bitmap(&mut self) -> DecodedImage {
        self.dirty = false;
        DecodedImage {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
        }
    }

    /// Read the bitmap without clearing the dirty flag.
    pub fn bitmap(&self) -> DecodedImage {
        DecodedImage {
            width: self.width,
            height: self.height,
            rgba: self.rgba.clone(),
        }
    }

    /// Resize (spec: setting `width` / `height` clears the
    /// bitmap AND resets the whole context state). Returns false
    /// (and changes nothing) when the new size would exceed
    /// [`MAX_RASTER_PIXELS`]. A zero width or height is a legal
    /// empty canvas (no bitmap — drawing is a no-op).
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        if (width as usize).saturating_mul(height as usize)
            > MAX_RASTER_PIXELS
        {
            return false;
        }
        *self = Self::new(width, height).expect("size already checked");
        self.dirty = true;
        true
    }

    // --- state ---------------------------------------------------

    pub fn fill_paint(&self) -> &CanvasPaint {
        &self.fill
    }

    pub fn stroke_paint(&self) -> &CanvasPaint {
        &self.stroke
    }

    pub fn set_fill(&mut self, paint: CanvasPaint) {
        self.fill = paint;
        self.fill_pattern = None;
    }

    pub fn set_stroke(&mut self, paint: CanvasPaint) {
        self.stroke = paint;
        self.stroke_pattern = None;
    }

    pub fn fill_pattern(&self) -> Option<&CanvasPattern> {
        self.fill_pattern.as_ref()
    }

    pub fn stroke_pattern(&self) -> Option<&CanvasPattern> {
        self.stroke_pattern.as_ref()
    }

    /// Set (or clear, with `None`) the pattern fill paint.
    /// While set it overrides the solid/gradient fill.
    pub fn set_fill_pattern(&mut self, pattern: Option<CanvasPattern>) {
        self.fill_pattern = pattern;
    }

    pub fn set_stroke_pattern(&mut self, pattern: Option<CanvasPattern>) {
        self.stroke_pattern = pattern;
    }

    pub fn global_alpha(&self) -> f32 {
        self.global_alpha
    }

    /// `globalAlpha`: assignments outside 0..=1 or
    /// non-finite are ignored (spec).
    pub fn set_global_alpha(&mut self, alpha: f32) {
        if alpha.is_finite() && (0.0..=1.0).contains(&alpha) {
            self.global_alpha = alpha;
        }
    }

    pub fn composite_operation(&self) -> CompositeOp {
        self.composite
    }

    pub fn set_composite_operation(&mut self, op: CompositeOp) {
        self.composite = op;
    }

    /// `globalCompositeOperation = "…"`: unknown values are
    /// ignored (spec); returns whether it was accepted.
    pub fn set_composite_operation_text(&mut self, text: &str) -> bool {
        match CompositeOp::parse(text) {
            Some(op) => {
                self.composite = op;
                true
            }
            None => false,
        }
    }

    pub fn shadow_color(&self) -> [u8; 4] {
        self.shadow_color
    }

    pub fn set_shadow_color(&mut self, color: [u8; 4]) {
        self.shadow_color = color;
    }

    /// `shadowColor = "…"`: unparseable values are ignored.
    pub fn set_shadow_color_text(&mut self, text: &str) -> bool {
        match parse_canvas_color(text) {
            Some(color) => {
                self.shadow_color = color;
                true
            }
            None => false,
        }
    }

    pub fn shadow_blur(&self) -> f32 {
        self.shadow_blur
    }

    /// `shadowBlur`: negative / non-finite ignored (spec).
    pub fn set_shadow_blur(&mut self, blur: f32) {
        if blur.is_finite() && blur >= 0.0 {
            self.shadow_blur = blur;
        }
    }

    pub fn shadow_offset_x(&self) -> f32 {
        self.shadow_offset_x
    }

    pub fn shadow_offset_y(&self) -> f32 {
        self.shadow_offset_y
    }

    pub fn set_shadow_offset_x(&mut self, x: f32) {
        if x.is_finite() {
            self.shadow_offset_x = x;
        }
    }

    pub fn set_shadow_offset_y(&mut self, y: f32) {
        if y.is_finite() {
            self.shadow_offset_y = y;
        }
    }

    pub fn line_dash(&self) -> &[f32] {
        &self.line_dash
    }

    /// `setLineDash(segments)`: a negative or non-finite
    /// segment rejects the whole assignment (the JS layer
    /// throws; here it returns false and keeps the old
    /// dash). An odd-length list is duplicated (spec).
    pub fn set_line_dash(&mut self, segments: Vec<f32>) -> bool {
        if segments.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return false;
        }
        let mut segments = segments;
        if segments.len() % 2 == 1 {
            let doubled = segments.clone();
            segments.extend(doubled);
        }
        self.line_dash = segments;
        true
    }

    pub fn line_dash_offset(&self) -> f32 {
        self.line_dash_offset
    }

    pub fn set_line_dash_offset(&mut self, offset: f32) {
        if offset.is_finite() {
            self.line_dash_offset = offset;
        }
    }

    pub fn miter_limit(&self) -> f32 {
        self.miter_limit
    }

    pub fn set_miter_limit(&mut self, limit: f32) {
        if limit.is_finite() && limit > 0.0 {
            self.miter_limit = limit;
        }
    }

    pub fn filter(&self) -> &str {
        self.filter.as_str()
    }

    /// `filter = "…"`: invalid values (including `url(…)` /
    /// `drop-shadow(…)`, which this raster does not
    /// implement) are ignored and the previous filter stays.
    pub fn set_filter(&mut self, text: &str) -> bool {
        match CanvasFilter::parse(text) {
            Some(filter) => {
                self.filter = filter;
                true
            }
            None => false,
        }
    }

    pub fn image_smoothing_enabled(&self) -> bool {
        self.image_smoothing
    }

    pub fn set_image_smoothing_enabled(&mut self, enabled: bool) {
        self.image_smoothing = enabled;
    }

    pub fn image_smoothing_quality(&self) -> &str {
        &self.image_smoothing_quality
    }

    pub fn set_image_smoothing_quality(&mut self, quality: &str) -> bool {
        if matches!(quality, "low" | "medium" | "high") {
            self.image_smoothing_quality = quality.to_string();
            true
        } else {
            false
        }
    }

    /// True when a shadow would be painted: a non-transparent
    /// shadow colour and a non-zero blur or offset (spec —
    /// with all three zero the shadow is exactly under the
    /// shape and is not drawn).
    fn shadow_active(&self) -> bool {
        self.shadow_color[3] > 0
            && (self.shadow_blur > 0.0
                || self.shadow_offset_x != 0.0
                || self.shadow_offset_y != 0.0)
    }

    pub fn line_width(&self) -> f32 {
        self.line_width
    }

    pub fn set_line_width(&mut self, w: f32) {
        if w > 0.0 && w.is_finite() {
            self.line_width = w;
        }
    }

    pub fn line_cap(&self) -> &'static str {
        match self.line_cap {
            lyon::tessellation::LineCap::Butt => "butt",
            lyon::tessellation::LineCap::Round => "round",
            lyon::tessellation::LineCap::Square => "square",
        }
    }

    pub fn set_line_cap(&mut self, cap: &str) {
        self.line_cap = parse_line_cap(Some(cap));
    }

    pub fn line_join(&self) -> &'static str {
        match self.line_join {
            lyon::tessellation::LineJoin::Miter => "miter",
            lyon::tessellation::LineJoin::Round => "round",
            lyon::tessellation::LineJoin::Bevel => "bevel",
            _ => "miter",
        }
    }

    pub fn set_line_join(&mut self, join: &str) {
        self.line_join = parse_line_join(Some(join));
    }

    pub fn font(&self) -> &str {
        &self.font
    }

    /// Set the `font` string (Stage 3: style/weight/size/family
    /// list all parsed and honoured at shape time).
    pub fn set_font(&mut self, font: &str) {
        self.font = font.to_string();
        self.parsed_font = parse_canvas_font(font, self.font_size);
        self.font_size = self.parsed_font.size;
    }

    /// The parsed font shorthand currently in effect.
    pub fn parsed_font(&self) -> &ParsedCanvasFont {
        &self.parsed_font
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    pub fn text_align(&self) -> &str {
        &self.text_align
    }

    pub fn set_text_align(&mut self, align: &str) {
        self.text_align = align.to_string();
    }

    pub fn text_baseline(&self) -> &str {
        &self.text_baseline
    }

    pub fn set_text_baseline(&mut self, baseline: &str) {
        self.text_baseline = baseline.to_string();
    }

    pub fn transform(&self) -> Affine {
        self.transform
    }

    // --- transform + save/restore --------------------------------

    pub fn save(&mut self) {
        self.saved.push(SavedState {
            transform: self.transform,
            fill: self.fill.clone(),
            stroke: self.stroke.clone(),
            fill_pattern: self.fill_pattern.clone(),
            stroke_pattern: self.stroke_pattern.clone(),
            line_width: self.line_width,
            line_cap: self.line_cap,
            line_join: self.line_join,
            miter_limit: self.miter_limit,
            line_dash: self.line_dash.clone(),
            line_dash_offset: self.line_dash_offset,
            global_alpha: self.global_alpha,
            composite: self.composite,
            shadow_color: self.shadow_color,
            shadow_blur: self.shadow_blur,
            shadow_offset_x: self.shadow_offset_x,
            shadow_offset_y: self.shadow_offset_y,
            filter: self.filter.clone(),
            image_smoothing: self.image_smoothing,
            image_smoothing_quality: self.image_smoothing_quality.clone(),
            clip_mask: self.clip_mask.clone(),
            font: self.font.clone(),
            font_size: self.font_size,
            parsed_font: self.parsed_font.clone(),
            text_align: self.text_align.clone(),
            text_baseline: self.text_baseline.clone(),
        });
    }

    pub fn restore(&mut self) {
        if let Some(s) = self.saved.pop() {
            self.transform = s.transform;
            self.fill = s.fill;
            self.stroke = s.stroke;
            self.fill_pattern = s.fill_pattern;
            self.stroke_pattern = s.stroke_pattern;
            self.line_width = s.line_width;
            self.line_cap = s.line_cap;
            self.line_join = s.line_join;
            self.miter_limit = s.miter_limit;
            self.line_dash = s.line_dash;
            self.line_dash_offset = s.line_dash_offset;
            self.global_alpha = s.global_alpha;
            self.composite = s.composite;
            self.shadow_color = s.shadow_color;
            self.shadow_blur = s.shadow_blur;
            self.shadow_offset_x = s.shadow_offset_x;
            self.shadow_offset_y = s.shadow_offset_y;
            self.filter = s.filter;
            self.image_smoothing = s.image_smoothing;
            self.image_smoothing_quality = s.image_smoothing_quality;
            self.clip_mask = s.clip_mask;
            self.font = s.font;
            self.font_size = s.font_size;
            self.parsed_font = s.parsed_font;
            self.text_align = s.text_align;
            self.text_baseline = s.text_baseline;
        }
    }

    pub fn translate(&mut self, x: f32, y: f32) {
        self.transform = Affine::translate(x, y).then(self.transform);
    }

    pub fn scale(&mut self, x: f32, y: f32) {
        self.transform = Affine::scale(x, y).then(self.transform);
    }

    pub fn rotate(&mut self, angle_rad: f32) {
        self.transform =
            Affine::rotate(angle_rad.to_degrees()).then(self.transform);
    }

    pub fn set_transform(&mut self, m: Affine) {
        self.transform = m;
    }

    pub fn reset_transform(&mut self) {
        self.transform = Affine::identity();
    }

    // --- paths -----------------------------------------------------

    pub fn begin_path(&mut self) {
        self.path = SvgPath::new();
        self.current = None;
        self.subpath_start = None;
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to([x, y]);
        self.current = Some([x, y]);
        self.subpath_start = Some([x, y]);
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        if self.current.is_none() {
            self.move_to(x, y);
            return;
        }
        self.path.line_to([x, y]);
        self.current = Some([x, y]);
    }

    pub fn close_path(&mut self) {
        if self.current.is_none() {
            return;
        }
        self.path.close();
        self.current = self.subpath_start;
    }

    pub fn rect_path(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0.0 || h == 0.0 {
            return;
        }
        let rect = path_from_rect(x, y, w, h, 0.0, 0.0);
        self.path.segments.extend(rect.segments);
        self.move_to(x, y);
    }

    /// `arc(x, y, r, start, end, anticlockwise)`: flattened to
    /// line segments (tolerance ~4 px of arc length per segment,
    /// at least 8 segments, at most 256).
    pub fn arc(&mut self, x: f32, y: f32, r: f32, start: f32, end: f32, anticlockwise: bool) {
        if r < 0.0 || !r.is_finite() {
            return;
        }
        let a0 = start;
        let mut a1 = end;
        if anticlockwise {
            while a1 > a0 {
                a1 -= 2.0 * std::f32::consts::TAU;
            }
            if (a0 - a1) >= 2.0 * std::f32::consts::TAU {
                a1 = a0 - 2.0 * std::f32::consts::TAU;
            }
        } else {
            while a1 < a0 {
                a1 += 2.0 * std::f32::consts::TAU;
            }
            if (a1 - a0) >= 2.0 * std::f32::consts::TAU {
                a1 = a0 + 2.0 * std::f32::consts::TAU;
            }
        }
        let span = (a1 - a0).abs();
        if span == 0.0 {
            return;
        }
        let steps = ((span * r / 4.0).ceil() as usize).clamp(8, 256);
        let start_pt = [x + r * a0.cos(), y + r * a0.sin()];
        if self.current.is_none() {
            self.move_to(start_pt[0], start_pt[1]);
        } else {
            self.line_to(start_pt[0], start_pt[1]);
        }
        for i in 1..=steps {
            let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
            self.line_to(x + r * a.cos(), y + r * a.sin());
        }
        if span >= 2.0 * std::f32::consts::TAU - f32::EPSILON {
            self.close_path();
        }
    }

    pub fn quadratic_curve_to(&mut self, cpx: f32, cpy: f32, x: f32, y: f32) {
        if self.current.is_none() {
            self.move_to(cpx, cpy);
        }
        self.path.quad_to([cpx, cpy], [x, y]);
        self.current = Some([x, y]);
    }

    pub fn bezier_curve_to(
        &mut self,
        cp1x: f32,
        cp1y: f32,
        cp2x: f32,
        cp2y: f32,
        x: f32,
        y: f32,
    ) {
        if self.current.is_none() {
            self.move_to(cp1x, cp1y);
        }
        self.path.cubic_to([cp1x, cp1y], [cp2x, cp2y], [x, y]);
        self.current = Some([x, y]);
    }

    /// Fill the current path with the fill paint (nonzero rule
    /// unless `evenodd`).
    pub fn fill(&mut self, evenodd: bool) {
        let path = self.path.clone();
        let rule = if evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::NonZero
        };
        self.paint_fill_path(&path, rule);
    }

    /// Stroke the current path with the stroke paint.
    pub fn stroke(&mut self) {
        let path = self.path.clone();
        self.paint_stroke_path(&path);
    }

    /// Intersect the current path with the clip region (the CTM
    /// at `clip()` time is baked into the mask).
    pub fn clip(&mut self) {
        let path = self.path.clone();
        if path.is_empty() {
            return;
        }
        let transformed = transform_path(&path, self.transform);
        let Ok(tris) = tessellate_fill(&transformed, FillRule::NonZero, |_| [1.0; 4]) else {
            return;
        };
        let mask = rasterize_coverage(&tris, self.width, self.height);
        self.clip_mask = Some(match self.clip_mask.take() {
            None => mask,
            Some(old) => old
                .iter()
                .zip(mask.iter())
                .map(|(a, b)| (*a).min(*b))
                .collect(),
        });
    }

    // --- rects -----------------------------------------------------

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0.0 || h == 0.0 {
            return;
        }
        let path = path_from_rect(x, y, w, h, 0.0, 0.0);
        self.paint_fill_path(&path, FillRule::NonZero);
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0.0 || h == 0.0 {
            return;
        }
        let path = path_from_rect(x, y, w, h, 0.0, 0.0);
        self.paint_stroke_path(&path);
    }

    /// Clear a rect to transparent black (ignores the fill paint
    /// and the CTM — no: `clearRect` DOES apply the CTM per spec;
    /// it clears the transformed rect). Pixels outside the rect
    /// are untouched.
    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if w == 0.0 || h == 0.0 || self.width == 0 || self.height == 0 {
            return;
        }
        let path = path_from_rect(x, y, w, h, 0.0, 0.0);
        let transformed = transform_path(&path, self.transform);
        let Ok(tris) = tessellate_fill(&transformed, FillRule::NonZero, |_| [1.0; 4]) else {
            return;
        };
        let mask = rasterize_coverage(&tris, self.width, self.height);
        let w = self.width as usize;
        let mut changed = false;
        for (i, &m) in mask.iter().enumerate() {
            if m == 0 {
                continue;
            }
            if let Some(cm) = &self.clip_mask
                && cm[i] == 0
            {
                continue;
            }
            let idx = i * 4;
            if self.rgba[idx..idx + 4] != [0, 0, 0, 0] {
                self.rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                changed = true;
            }
            let _ = w;
        }
        if changed {
            self.dirty = true;
        }
    }

    // --- images ----------------------------------------------------

    /// Draw a source bitmap into a destination rect (user
    /// space, CTM applies). `src_rect` selects the source
    /// region; `dst` is `(x, y, w, h)` in user space. Sampling
    /// goes through the inverse CTM (so rotated / scaled draws
    /// work): bilinear in premultiplied space when
    /// `imageSmoothingEnabled` (the spec default), nearest-
    /// neighbour when it is off. `globalAlpha`, the composite
    /// operation, filter, shadow and clip all apply, as for
    /// any paint operation. Returns false when nothing
    /// changed (empty rects / zero source / fully transparent
    /// source under `source-over`). The caller decides
    /// tainting (see [`Canvas2d::taint`]).
    pub fn draw_image(
        &mut self,
        src: &DecodedImage,
        src_rect: (f32, f32, f32, f32),
        dst: (f32, f32, f32, f32),
    ) -> bool {
        if src.width == 0 || src.height == 0 || self.width == 0 || self.height == 0 {
            return false;
        }
        let (sx, sy, sw, sh) = src_rect;
        let (dx, dy, dw, dh) = dst;
        if sw <= 0.0 || sh <= 0.0 || dw == 0.0 || dh == 0.0 {
            return false;
        }
        // Device-space corners of the dest rect, then its bbox.
        let corners = [
            self.transform.apply(dx, dy),
            self.transform.apply(dx + dw, dy),
            self.transform.apply(dx, dy + dh),
            self.transform.apply(dx + dw, dy + dh),
        ];
        let min_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as i32;
        let max_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.width as f32) as i32;
        let min_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as i32;
        let max_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.height as f32) as i32;
        if min_x >= max_x || min_y >= max_y {
            return false;
        }
        let Some(inv) = affine_inverse(self.transform) else {
            return false;
        };
        let smoothing = self.image_smoothing;
        let alpha = self.global_alpha;
        let mut layer = Layer::new(min_x, min_y, (max_x - min_x) as usize, (max_y - min_y) as usize);
        for y in min_y..max_y {
            for x in min_x..max_x {
                let (ux, uy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
                let u = (ux - dx) / dw;
                let v = (uy - dy) / dh;
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                // Source position in pixel-centre coordinates.
                let spx = sx + u * sw - 0.5;
                let spy = sy + v * sh - 0.5;
                let mut px = if smoothing {
                    sample_bilinear_premult(src, spx, spy)
                } else {
                    let ix = (spx + 0.5).floor() as i32;
                    let iy = (spy + 0.5).floor() as i32;
                    sample_nearest_premult(src, ix, iy)
                };
                for c in px.iter_mut() {
                    *c *= alpha;
                }
                layer.set(x, y, px);
            }
        }
        self.composite_layer(layer)
    }

    // --- readback (Rec 9) -----------------------------------------

    /// `getImageData(x, y, w, h)`: the pixels in the rect
    /// (transparent black outside the bitmap). Refused when
    /// tainted — the caller surfaces `SecurityError`.
    pub fn get_image_data(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
    ) -> Result<DecodedImage, CanvasError> {
        if !self.origin_clean {
            return Err(CanvasError::Tainted);
        }
        if w == 0 || h == 0 {
            return Ok(DecodedImage {
                width: w,
                height: h,
                rgba: Vec::new(),
            });
        }
        let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
        for row in 0..h as i32 {
            let sy = y + row;
            if sy < 0 || sy >= self.height as i32 {
                continue;
            }
            for col in 0..w as i32 {
                let sx = x + col;
                if sx < 0 || sx >= self.width as i32 {
                    continue;
                }
                let sidx = ((sy as usize) * (self.width as usize) + (sx as usize)) * 4;
                let didx = ((row as usize) * (w as usize) + (col as usize)) * 4;
                out[didx..didx + 4].copy_from_slice(&self.rgba[sidx..sidx + 4]);
            }
        }
        Ok(DecodedImage {
            width: w,
            height: h,
            rgba: out,
        })
    }

    /// `putImageData(data, dx, dy)`: writes pixels ignoring the
    /// CTM (per spec) and ignoring the clip. Allowed on a tainted
    /// canvas — it exposes nothing. `data` must be
    /// `width * height * 4` bytes (a shorter buffer writes what
    /// fits; the binding validates the shape first).
    pub fn put_image_data(&mut self, data: &DecodedImage, dx: i32, dy: i32) {
        if self.width == 0 || self.height == 0 || data.width == 0 || data.height == 0 {
            return;
        }
        let mut changed = false;
        for row in 0..data.height as i32 {
            let ty = dy + row;
            if ty < 0 || ty >= self.height as i32 {
                continue;
            }
            for col in 0..data.width as i32 {
                let tx = dx + col;
                if tx < 0 || tx >= self.width as i32 {
                    continue;
                }
                let sidx = ((row as usize) * (data.width as usize) + (col as usize)) * 4;
                let didx = ((ty as usize) * (self.width as usize) + (tx as usize)) * 4;
                if self.rgba[didx..didx + 4] != data.rgba[sidx..sidx + 4] {
                    self.rgba[didx..didx + 4].copy_from_slice(&data.rgba[sidx..sidx + 4]);
                    changed = true;
                }
            }
        }
        if changed {
            self.dirty = true;
        }
    }

    /// `toDataURL()`: the bitmap as a `data:image/png;base64,…`
    /// URL. Refused when tainted.
    pub fn to_data_url(&self) -> Result<String, CanvasError> {
        if !self.origin_clean {
            return Err(CanvasError::Tainted);
        }
        let mut png = Vec::new();
        {
            use image::ImageEncoder;
            use image::codecs::png::PngEncoder;
            use image::ExtendedColorType;
            let enc = PngEncoder::new(&mut png);
            enc.write_image(&self.rgba, self.width, self.height, ExtendedColorType::Rgba8)
                .map_err(|_| CanvasError::Empty)?;
        }
        Ok(format!("data:image/png;base64,{}", base64_encode(&png)))
    }

    // --- text ------------------------------------------------------

    /// `fillText` / `strokeText`: shape `text` at `(x, y)` (the
    /// baseline, per `textBaseline`) with the fill / stroke paint.
    /// Stage 3: the parsed `font` (style/weight/size/family list,
    /// `@font-face` included) shapes the text. Text is laid out in user
    /// space; the CTM's uniform scale sizes the glyphs, its
    /// translation positions them (rotation/skew of glyphs is
    /// not applied — documented approximation).
    pub fn fill_text(&mut self, text: &str, x: f32, y: f32, stroke: bool) {
        if text.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let paint = if stroke {
            self.stroke.clone()
        } else {
            self.fill.clone()
        };
        // Horizontal alignment: measure first, then shift.
        let text_w = measure_text_with_font(text, &self.parsed_font);
        let scale = self.transform.a.hypot(self.transform.b).max(0.001);
        let size = self.font_size * scale;
        let mut bx = x;
        match self.text_align.as_str() {
            "center" => bx -= text_w / 2.0,
            "right" | "end" => bx -= text_w,
            _ => {}
        }
        // Baseline from the real font metrics (Stage 3), in user
        // units: `top` puts the ascent top at y, `middle` centres
        // the x-height on y, `bottom` puts the descent bottom at
        // y, `hanging` sits at ~80% of ascent (the hanging
        // baseline approximation browsers use for Latin).
        let metrics = canvas_font_metrics(&self.parsed_font);
        let (ascent, descent, x_height) = match metrics {
            Some(m) => (
                m.ascent,
                m.descent,
                m.x_height.unwrap_or(m.ascent * 0.5),
            ),
            None => (self.font_size * 0.8, self.font_size * 0.2, self.font_size * 0.5),
        };
        let baseline_y = match self.text_baseline.as_str() {
            "top" => y + ascent,
            "hanging" => y + ascent * 0.8,
            "middle" => y + x_height / 2.0,
            "bottom" | "ideographic" => y - descent,
            _ => y,
        };
        let (ox, oy) = self.transform.apply(bx, baseline_y);
        // Render glyphs into a scratch bitmap, then run the
        // same layer pipeline as every other paint operation
        // (globalAlpha / composite / filter / shadow / clip).
        // A pattern paint samples at the text origin, like a
        // gradient does (documented approximation).
        let paint = match if stroke {
            self.stroke_pattern.as_ref()
        } else {
            self.fill_pattern.as_ref()
        } {
            Some(pattern) => {
                let c = pattern.color_at([bx, baseline_y]);
                CanvasPaint::Solid([
                    (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (c[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                ])
            }
            None => paint,
        };
        let mut scratch = vec![0u8; self.rgba.len()];
        let mut device_font = self.parsed_font.clone();
        device_font.size = size;
        rasterize_text_into(
            &mut scratch,
            self.width,
            self.height,
            text,
            &device_font,
            ox,
            oy,
            &paint,
            None,
        );
        let alpha = self.global_alpha;
        let mut layer = Layer::new(0, 0, self.width as usize, self.height as usize);
        for (i, px) in scratch.as_chunks::<4>().0.iter().enumerate() {
            if px[3] == 0 {
                continue;
            }
            let a = px[3] as f32 / 255.0 * alpha;
            layer.px[i] = [
                px[0] as f32 / 255.0 * a,
                px[1] as f32 / 255.0 * a,
                px[2] as f32 / 255.0 * a,
                a,
            ];
        }
        // Trim to the painted bbox so erase-style composite
        // ops and shadow padding work on the glyph extent,
        // not the whole canvas.
        if let Some(layer) = layer.trimmed() {
            self.composite_layer(layer);
        }
    }

    /// The advance width of `text` in the current font
    /// (user units).
    pub fn measure_text(&self, text: &str) -> f32 {
        measure_text_with_font(text, &self.parsed_font)
    }

    // --- internals ---------------------------------------------------

    /// Fill a user-space path with the fill paint (CTM applies).
    fn paint_fill_path(&mut self, path: &SvgPath, rule: FillRule) {
        if path.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let transformed = transform_path(path, self.transform);
        if self.plain_source_over() && self.fill_pattern.is_none() && !self.fill.is_gradient() {
            // Fast path: the common solid source-over fill
            // rasterises straight into the bitmap, exactly as
            // before Stage 5a.
            let color = self.fill.color_at([0.0, 0.0]);
            if let Ok(tris) = tessellate_fill(&transformed, rule, move |_| color) {
                self.paint_solid_tris(&tris);
            }
            return;
        }
        let Ok(tris) = tessellate_fill(&transformed, rule, |_| [1.0; 4]) else {
            return;
        };
        let paint = self.fill.clone();
        let pattern = self.fill_pattern.clone();
        if let Some(layer) = self.layer_from_tris(&tris, &paint, pattern.as_ref()) {
            self.composite_layer(layer);
        }
    }

    /// Stroke a user-space path with the stroke paint (CTM
    /// applies; `lineWidth` is in user units, so the transformed
    /// path is tessellated at the same width — the CTM's scale
    /// widens the stroke, per spec). A non-empty line dash
    /// splits the user-space path into its "on" intervals
    /// first (dash lengths are user units), so the dash
    /// pattern follows the path geometry, curves included.
    fn paint_stroke_path(&mut self, path: &SvgPath) {
        if path.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let dashed;
        let effective = if self.line_dash.iter().any(|v| *v > 0.0) {
            dashed = dash_path(path, &self.line_dash, self.line_dash_offset);
            if dashed.is_empty() {
                return;
            }
            &dashed
        } else {
            path
        };
        let transformed = transform_path(effective, self.transform);
        if self.plain_source_over() && self.stroke_pattern.is_none() && !self.stroke.is_gradient()
        {
            let color = self.stroke.color_at([0.0, 0.0]);
            if let Ok(tris) = tessellate_stroke(
                &transformed,
                self.line_width,
                self.line_cap,
                self.line_join,
                self.miter_limit,
                move |_| color,
            ) {
                self.paint_solid_tris(&tris);
            }
            return;
        }
        let Ok(tris) = tessellate_stroke(
            &transformed,
            self.line_width,
            self.line_cap,
            self.line_join,
            self.miter_limit,
            |_| [1.0; 4],
        ) else {
            return;
        };
        let paint = self.stroke.clone();
        let pattern = self.stroke_pattern.clone();
        if let Some(layer) = self.layer_from_tris(&tris, &paint, pattern.as_ref()) {
            self.composite_layer(layer);
        }
    }

    /// True when the current state is a plain source-over
    /// paint at full alpha with no filter or shadow — the
    /// pre-Stage-5a behaviour, eligible for the direct
    /// raster fast path.
    fn plain_source_over(&self) -> bool {
        self.composite == CompositeOp::SourceOver
            && self.global_alpha == 1.0
            && self.filter.is_none()
            && !self.shadow_active()
    }

    /// Composite solid-colour triangles into the bitmap (through
    /// the clip mask when one is set). Fast path only — see
    /// [`Canvas2d::plain_source_over`].
    fn paint_solid_tris(&mut self, tris: &[VectorVertex]) {
        if tris.is_empty() {
            return;
        }
        match &self.clip_mask {
            None => {
                rasterize_triangles_into(&mut self.rgba, tris, self.width, self.height);
                self.dirty = true;
            }
            Some(mask) => {
                let mut tmp = vec![0u8; self.rgba.len()];
                rasterize_triangles_into(&mut tmp, tris, self.width, self.height);
                blend_masked(&mut self.rgba, &tmp, mask);
                self.dirty = true;
            }
        }
    }

    /// Build the premultiplied source layer for tessellated
    /// triangles: coverage mask, then the paint (solid /
    /// gradient / conic / pattern) evaluated per covered
    /// pixel at its user-space point (device pixel through
    /// the inverse CTM), scaled by `globalAlpha`.
    fn layer_from_tris(
        &self,
        tris: &[VectorVertex],
        paint: &CanvasPaint,
        pattern: Option<&CanvasPattern>,
    ) -> Option<Layer> {
        if tris.is_empty() {
            return None;
        }
        let mask = rasterize_coverage(tris, self.width, self.height);
        let inv = affine_inverse(self.transform)?;
        let w = self.width as usize;
        let mut layer = Layer::new(0, 0, w, self.height as usize);
        // Covered extent (not alpha extent): a fully
        // transparent shape under `copy` still clears.
        let mut extent: Option<(usize, usize, usize, usize)> = None;
        for (i, &m) in mask.iter().enumerate() {
            if m == 0 {
                continue;
            }
            let (cx, cy) = (i % w, i / w);
            extent = Some(match extent {
                None => (cx, cy, cx, cy),
                Some((x0, y0, x1, y1)) => (x0.min(cx), y0.min(cy), x1.max(cx), y1.max(cy)),
            });
            let x = (i % w) as f32 + 0.5;
            let y = (i / w) as f32 + 0.5;
            let (ux, uy) = inv.apply(x, y);
            let c = match pattern {
                Some(p) => p.color_at([ux, uy]),
                None => paint.color_at([ux, uy]),
            };
            let a = (c[3] * m as f32 / 255.0 * self.global_alpha).clamp(0.0, 1.0);
            layer.px[i] = [
                c[0].clamp(0.0, 1.0) * a,
                c[1].clamp(0.0, 1.0) * a,
                c[2].clamp(0.0, 1.0) * a,
                a,
            ];
        }
        let (x0, y0, x1, y1) = extent?;
        let (lw, lh) = (x1 - x0 + 1, y1 - y0 + 1);
        let mut out = Layer::new(x0 as i32, y0 as i32, lw, lh);
        for row in 0..lh {
            let src = (y0 + row) * w + x0;
            out.px[row * lw..row * lw + lw].copy_from_slice(&layer.px[src..src + lw]);
        }
        Some(out)
    }

    /// The Stage 5a pipeline: apply `filter` to the source
    /// layer, derive and merge the shadow underneath it,
    /// then composite the merged layer onto the bitmap under
    /// `globalCompositeOperation` and the clip. Returns
    /// whether any bitmap pixel changed (and sets `dirty`).
    fn composite_layer(&mut self, mut layer: Layer) -> bool {
        if layer.w == 0 || layer.h == 0 || self.width == 0 || self.height == 0 {
            return false;
        }
        // Filter (blur spreads the layer; pad first so the
        // spread has somewhere to go).
        if !self.filter.is_none() {
            let spread = self.filter.blur_spread();
            if spread > 0 {
                layer = layer.padded(spread);
            }
            apply_filter(&mut layer, &self.filter);
        }
        // Shadow: silhouette of the (filtered) layer alpha in
        // the shadow colour, offset in device pixels (the CTM
        // does not apply to shadow offsets, per spec), blurred
        // with sigma = shadowBlur / 2, merged under the source
        // so composite ops see shape+shadow as one source.
        if self.shadow_active() {
            let radius = blur_radius(self.shadow_blur / 2.0);
            let spread = radius * 3 + 1;
            let ox = self.shadow_offset_x.round() as i32;
            let oy = self.shadow_offset_y.round() as i32;
            let mut shadow = Layer::new(
                layer.x + ox - spread as i32,
                layer.y + oy - spread as i32,
                layer.w + spread * 2,
                layer.h + spread * 2,
            );
            let sc = self.shadow_color;
            let sa = sc[3] as f32 / 255.0;
            for row in 0..layer.h {
                for col in 0..layer.w {
                    let a = layer.px[row * layer.w + col][3] * sa;
                    if a <= 0.0 {
                        continue;
                    }
                    let idx = (row + spread) * shadow.w + (col + spread);
                    shadow.px[idx] = [
                        sc[0] as f32 / 255.0 * a,
                        sc[1] as f32 / 255.0 * a,
                        sc[2] as f32 / 255.0 * a,
                        a,
                    ];
                }
            }
            if radius > 0 {
                box_blur_layer(&mut shadow, radius);
            }
            layer = merge_layers(shadow, layer);
        }
        // Composite onto the bitmap, clipped.
        let op = self.composite;
        let cw = self.width as usize;
        let mut changed = false;
        for row in 0..layer.h {
            let y = layer.y + row as i32;
            if y < 0 || y >= self.height as i32 {
                continue;
            }
            for col in 0..layer.w {
                let x = layer.x + col as i32;
                if x < 0 || x >= self.width as i32 {
                    continue;
                }
                let i = y as usize * cw + x as usize;
                if let Some(cm) = &self.clip_mask
                    && cm[i] == 0
                {
                    continue;
                }
                let src = layer.px[row * layer.w + col];
                if src[3] <= 0.0 && !op.erases_uncovered() {
                    continue;
                }
                let idx = i * 4;
                let before = [
                    self.rgba[idx],
                    self.rgba[idx + 1],
                    self.rgba[idx + 2],
                    self.rgba[idx + 3],
                ];
                let after = composite_pixel(before, src, op);
                if after != before {
                    self.rgba[idx..idx + 4].copy_from_slice(&after);
                    changed = true;
                }
            }
        }
        // Erase-style ops act on the whole canvas: outside
        // the layer the source is transparent, which for
        // these ops clears the destination (within the clip).
        if op.erases_uncovered() {
            for y in 0..self.height as i32 {
                for x in 0..self.width as i32 {
                    if x >= layer.x
                        && x < layer.x + layer.w as i32
                        && y >= layer.y
                        && y < layer.y + layer.h as i32
                    {
                        continue;
                    }
                    let i = y as usize * cw + x as usize;
                    if let Some(cm) = &self.clip_mask
                        && cm[i] == 0
                    {
                        continue;
                    }
                    let idx = i * 4;
                    if self.rgba[idx..idx + 4] != [0, 0, 0, 0] {
                        self.rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.dirty = true;
        }
        changed
    }
}

/// Apply an affine to every point of a path (same helper shape
/// as [`crate::svg`]'s — the canvas CTM composes the same way).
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

/// Source-over `src` (straight alpha, transparent black where it
/// never painted) onto `dst`, only where `mask` is set.
fn blend_masked(dst: &mut [u8], src: &[u8], mask: &[u8]) {
    for (i, &m) in mask.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let idx = i * 4;
        let sa = src[idx + 3] as f32 / 255.0;
        if sa <= 0.0 {
            continue;
        }
        let da = dst[idx + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            continue;
        }
        for j in 0..3 {
            let sc = src[idx + j] as f32 / 255.0;
            let dc = dst[idx + j] as f32 / 255.0;
            let out = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            dst[idx + j] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        dst[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// A premultiplied RGBA float layer in device space: the
/// source of one paint operation before filter/shadow/
/// compositing. `(x, y)` is the device coordinate of pixel
/// (0, 0); it may be negative or extend past the canvas
/// (shadow/filter spread), and compositing clips it.
struct Layer {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Layer {
    fn new(x: i32, y: i32, w: usize, h: usize) -> Self {
        Self {
            x,
            y,
            w,
            h,
            px: vec![[0.0; 4]; w * h],
        }
    }

    fn set(&mut self, x: i32, y: i32, px: [f32; 4]) {
        let col = x - self.x;
        let row = y - self.y;
        if col >= 0 && row >= 0 && (col as usize) < self.w && (row as usize) < self.h {
            self.px[row as usize * self.w + col as usize] = px;
        }
    }

    /// Shrink to the bounding box of non-transparent pixels
    /// (`None` when fully transparent).
    fn trimmed(self) -> Option<Layer> {
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut any = false;
        for row in 0..self.h {
            for col in 0..self.w {
                if self.px[row * self.w + col][3] > 0.0 {
                    any = true;
                    min_x = min_x.min(col);
                    min_y = min_y.min(row);
                    max_x = max_x.max(col);
                    max_y = max_y.max(row);
                }
            }
        }
        if !any {
            return None;
        }
        let w = max_x - min_x + 1;
        let h = max_y - min_y + 1;
        let mut out = Layer::new(self.x + min_x as i32, self.y + min_y as i32, w, h);
        for row in 0..h {
            let src = (min_y + row) * self.w + min_x;
            out.px[row * w..row * w + w].copy_from_slice(&self.px[src..src + w]);
        }
        Some(out)
    }

    /// Grow by `pad` transparent pixels on every side.
    fn padded(self, pad: usize) -> Layer {
        if pad == 0 {
            return self;
        }
        let mut out = Layer::new(
            self.x - pad as i32,
            self.y - pad as i32,
            self.w + pad * 2,
            self.h + pad * 2,
        );
        for row in 0..self.h {
            let src = row * self.w;
            let dst = (row + pad) * out.w + pad;
            out.px[dst..dst + self.w].copy_from_slice(&self.px[src..src + self.w]);
        }
        out
    }
}

/// Merge `top` source-over `bottom` into one layer covering
/// both extents (shadow under shape).
fn merge_layers(bottom: Layer, top: Layer) -> Layer {
    let x = bottom.x.min(top.x);
    let y = bottom.y.min(top.y);
    let x2 = (bottom.x + bottom.w as i32).max(top.x + top.w as i32);
    let y2 = (bottom.y + bottom.h as i32).max(top.y + top.h as i32);
    let mut out = Layer::new(x, y, (x2 - x) as usize, (y2 - y) as usize);
    for (layer, over) in [(&bottom, false), (&top, true)] {
        for row in 0..layer.h {
            for col in 0..layer.w {
                let src = layer.px[row * layer.w + col];
                if src[3] <= 0.0 {
                    continue;
                }
                let dx = (layer.x + col as i32 - x) as usize;
                let dy = (layer.y + row as i32 - y) as usize;
                let idx = dy * out.w + dx;
                if over {
                    let dst = out.px[idx];
                    let keep = 1.0 - src[3];
                    out.px[idx] = [
                        src[0] + dst[0] * keep,
                        src[1] + dst[1] * keep,
                        src[2] + dst[2] * keep,
                        src[3] + dst[3] * keep,
                    ];
                } else {
                    out.px[idx] = src;
                }
            }
        }
    }
    out
}

/// Three separable box-blur passes over a premultiplied
/// layer (a Gaussian approximation; the layer is expected to
/// be padded so the spread is not clipped by its own edge).
/// Sliding-window, O(pixels) per pass regardless of radius.
fn box_blur_layer(layer: &mut Layer, radius: usize) {
    if radius == 0 || layer.w == 0 || layer.h == 0 {
        return;
    }
    for _ in 0..3 {
        blur_axis(layer, radius, true);
        blur_axis(layer, radius, false);
    }
}

fn blur_axis(layer: &mut Layer, radius: usize, horizontal: bool) {
    let (w, h) = (layer.w, layer.h);
    let src = layer.px.clone();
    let r = radius as i32;
    let window = (2 * r + 1) as f32;
    let lines = if horizontal { h } else { w };
    let len = if horizontal { w } else { h };
    for line in 0..lines {
        let at = |i: i32| -> [f32; 4] {
            let i = i.clamp(0, len as i32 - 1) as usize;
            if horizontal {
                src[line * w + i]
            } else {
                src[i * w + line]
            }
        };
        let mut acc = [0.0f32; 4];
        for i in -r..=r {
            let p = at(i);
            for c in 0..4 {
                acc[c] += p[c];
            }
        }
        for i in 0..len as i32 {
            let idx = if horizontal {
                line * w + i as usize
            } else {
                i as usize * w + line
            };
            for c in 0..4 {
                layer.px[idx][c] = acc[c] / window;
            }
            let out_p = at(i - r);
            let in_p = at(i + r + 1);
            for c in 0..4 {
                acc[c] += in_p[c] - out_p[c];
            }
        }
    }
}

/// Apply a parsed `filter` to a premultiplied layer, left to
/// right. Colour functions work on straight RGB; `opacity`
/// scales alpha; `blur` blurs the premultiplied layer.
fn apply_filter(layer: &mut Layer, filter: &CanvasFilter) {
    for f in &filter.fns {
        match *f {
            FilterFn::Blur(sigma) => box_blur_layer(layer, blur_radius(sigma)),
            FilterFn::Opacity(amount) => {
                for px in layer.px.iter_mut() {
                    for c in px.iter_mut() {
                        *c *= amount;
                    }
                }
            }
            other => {
                for px in layer.px.iter_mut() {
                    if px[3] <= 0.0 {
                        continue;
                    }
                    let a = px[3];
                    let mut rgb = [px[0] / a, px[1] / a, px[2] / a];
                    rgb = filter_color(other, rgb);
                    px[0] = rgb[0] * a;
                    px[1] = rgb[1] * a;
                    px[2] = rgb[2] * a;
                }
            }
        }
    }
}

/// One colour filter function on straight RGB (clamped).
fn filter_color(f: FilterFn, rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let out = match f {
        FilterFn::Brightness(v) => [r * v, g * v, b * v],
        FilterFn::Contrast(v) => [
            (r - 0.5) * v + 0.5,
            (g - 0.5) * v + 0.5,
            (b - 0.5) * v + 0.5,
        ],
        FilterFn::Invert(v) => [
            r * (1.0 - 2.0 * v) + v,
            g * (1.0 - 2.0 * v) + v,
            b * (1.0 - 2.0 * v) + v,
        ],
        FilterFn::Grayscale(v) => {
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            [
                r + (lum - r) * v,
                g + (lum - g) * v,
                b + (lum - b) * v,
            ]
        }
        FilterFn::Sepia(v) => {
            let s = [
                0.393 * r + 0.769 * g + 0.189 * b,
                0.349 * r + 0.686 * g + 0.168 * b,
                0.272 * r + 0.534 * g + 0.131 * b,
            ];
            [
                r + (s[0] - r) * v,
                g + (s[1] - g) * v,
                b + (s[2] - b) * v,
            ]
        }
        FilterFn::Saturate(v) => [
            (0.213 + 0.787 * v) * r + (0.715 - 0.715 * v) * g + (0.072 - 0.072 * v) * b,
            (0.213 - 0.213 * v) * r + (0.715 + 0.285 * v) * g + (0.072 - 0.072 * v) * b,
            (0.213 - 0.213 * v) * r + (0.715 - 0.715 * v) * g + (0.072 + 0.928 * v) * b,
        ],
        FilterFn::HueRotate(deg) => {
            let rad = deg.to_radians();
            let (sin, cos) = rad.sin_cos();
            [
                (0.213 + cos * 0.787 - sin * 0.213) * r
                    + (0.715 - cos * 0.715 - sin * 0.715) * g
                    + (0.072 - cos * 0.072 + sin * 0.928) * b,
                (0.213 - cos * 0.213 + sin * 0.143) * r
                    + (0.715 + cos * 0.285 + sin * 0.140) * g
                    + (0.072 - cos * 0.072 - sin * 0.283) * b,
                (0.213 - cos * 0.213 - sin * 0.787) * r
                    + (0.715 - cos * 0.715 + sin * 0.715) * g
                    + (0.072 + cos * 0.928 + sin * 0.072) * b,
            ]
        }
        FilterFn::Blur(_) | FilterFn::Opacity(_) => rgb,
    };
    [
        out[0].clamp(0.0, 1.0),
        out[1].clamp(0.0, 1.0),
        out[2].clamp(0.0, 1.0),
    ]
}

/// Composite one premultiplied source pixel onto a
/// straight-alpha destination pixel under `op`, returning
/// the new straight-alpha destination. Porter-Duff via the
/// (Fs, Fd) coefficients; blend modes via the W3C formula
/// `co = αs(1-αb)Cs + αsαb·B(Cb,Cs) + (1-αs)αb·Cb` with
/// source-over alpha.
fn composite_pixel(dst: [u8; 4], src: [f32; 4], op: CompositeOp) -> [u8; 4] {
    let sa = src[3].clamp(0.0, 1.0);
    let da = dst[3] as f32 / 255.0;
    let d = [
        dst[0] as f32 / 255.0 * da,
        dst[1] as f32 / 255.0 * da,
        dst[2] as f32 / 255.0 * da,
    ];
    let (out, out_a) = if op.is_blend() {
        let cs = if sa > 0.0 {
            [
                (src[0] / sa).clamp(0.0, 1.0),
                (src[1] / sa).clamp(0.0, 1.0),
                (src[2] / sa).clamp(0.0, 1.0),
            ]
        } else {
            [0.0; 3]
        };
        let cb = if da > 0.0 {
            [
                dst[0] as f32 / 255.0,
                dst[1] as f32 / 255.0,
                dst[2] as f32 / 255.0,
            ]
        } else {
            [0.0; 3]
        };
        let blended = blend_color(op, cb, cs);
        let mut out = [0.0f32; 3];
        for i in 0..3 {
            out[i] = sa * (1.0 - da) * cs[i] + sa * da * blended[i] + (1.0 - sa) * d[i];
        }
        (out, sa + da - sa * da)
    } else {
        let (fs, fd) = match op {
            CompositeOp::SourceOver => (1.0, 1.0 - sa),
            CompositeOp::DestinationOver => (1.0 - da, 1.0),
            CompositeOp::SourceIn => (da, 0.0),
            CompositeOp::DestinationIn => (0.0, sa),
            CompositeOp::SourceOut => (1.0 - da, 0.0),
            CompositeOp::DestinationOut => (0.0, 1.0 - sa),
            CompositeOp::SourceAtop => (da, 1.0 - sa),
            CompositeOp::DestinationAtop => (1.0 - da, sa),
            CompositeOp::Lighter => (1.0, 1.0),
            CompositeOp::Copy => (1.0, 0.0),
            CompositeOp::Xor => (1.0 - da, 1.0 - sa),
            _ => unreachable!("blend modes handled above"),
        };
        let mut out = [0.0f32; 3];
        for i in 0..3 {
            out[i] = fs * src[i] + fd * d[i];
        }
        (out, fs * sa + fd * da)
    };
    let out_a = out_a.clamp(0.0, 1.0);
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    [
        ((out[0] / out_a).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((out[1] / out_a).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((out[2] / out_a).clamp(0.0, 1.0) * 255.0).round() as u8,
        (out_a * 255.0).round() as u8,
    ]
}

/// The W3C blend function B(Cb, Cs) on straight RGB.
fn blend_color(op: CompositeOp, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    fn lum(c: [f32; 3]) -> f32 {
        0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
    }
    fn sat(c: [f32; 3]) -> f32 {
        c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
    }
    fn clip_color(mut c: [f32; 3]) -> [f32; 3] {
        let l = lum(c);
        let n = c[0].min(c[1]).min(c[2]);
        let x = c[0].max(c[1]).max(c[2]);
        if n < 0.0 {
            for v in c.iter_mut() {
                *v = l + (*v - l) * l / (l - n);
            }
        }
        if x > 1.0 {
            for v in c.iter_mut() {
                *v = l + (*v - l) * (1.0 - l) / (x - l);
            }
        }
        c
    }
    fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
        let d = l - lum(c);
        clip_color([c[0] + d, c[1] + d, c[2] + d])
    }
    fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
        let mut idx = [0usize, 1, 2];
        idx.sort_by(|&a, &b| c[a].partial_cmp(&c[b]).unwrap_or(std::cmp::Ordering::Equal));
        let (min, mid, max) = (idx[0], idx[1], idx[2]);
        let mut out = [0.0f32; 3];
        if c[max] > c[min] {
            out[mid] = (c[mid] - c[min]) * s / (c[max] - c[min]);
            out[max] = s;
        }
        out
    }
    let per_channel = |f: &dyn Fn(f32, f32) -> f32| -> [f32; 3] {
        [f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2])]
    };
    match op {
        CompositeOp::Multiply => per_channel(&|b, s| b * s),
        CompositeOp::Screen => per_channel(&|b, s| b + s - b * s),
        CompositeOp::Overlay => per_channel(&|b, s| {
            if b <= 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }),
        CompositeOp::Darken => per_channel(&|b, s| b.min(s)),
        CompositeOp::Lighten => per_channel(&|b, s| b.max(s)),
        CompositeOp::ColorDodge => per_channel(&|b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        CompositeOp::ColorBurn => per_channel(&|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        CompositeOp::HardLight => per_channel(&|b, s| {
            if s <= 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }),
        CompositeOp::SoftLight => per_channel(&|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        CompositeOp::Difference => per_channel(&|b, s| (b - s).abs()),
        CompositeOp::Exclusion => per_channel(&|b, s| b + s - 2.0 * b * s),
        CompositeOp::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        CompositeOp::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        CompositeOp::Color => set_lum(cs, lum(cb)),
        CompositeOp::Luminosity => set_lum(cb, lum(cs)),
        _ => cs,
    }
}

/// Split a path into the "on" intervals of a dash pattern
/// (user units; `offset` is the pattern position at the
/// start of each subpath). Curves are flattened first, so
/// dashes follow arc length along the geometry. The result
/// is a path of disjoint polylines to stroke; line caps
/// apply at dash ends, joins within an interval.
fn dash_path(path: &SvgPath, dash: &[f32], offset: f32) -> SvgPath {
    use crate::path::PathSeg;
    let total: f32 = dash.iter().sum();
    let mut out = SvgPath::new();
    if total <= 0.0 {
        return out;
    }
    // Flatten to subpaths of points.
    let mut subpaths: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut current: Vec<[f32; 2]> = Vec::new();
    let mut start: Option<[f32; 2]> = None;
    let mut pos: Option<[f32; 2]> = None;
    let flush = |current: &mut Vec<[f32; 2]>, subpaths: &mut Vec<Vec<[f32; 2]>>| {
        if current.len() >= 2 {
            subpaths.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };
    for seg in &path.segments {
        match *seg {
            PathSeg::MoveTo(p) => {
                flush(&mut current, &mut subpaths);
                current.push(p);
                start = Some(p);
                pos = Some(p);
            }
            PathSeg::LineTo(p) => {
                if pos.is_none() {
                    current.push(p);
                    start = Some(p);
                } else {
                    current.push(p);
                }
                pos = Some(p);
            }
            PathSeg::QuadTo(c, p) => {
                let from = pos.unwrap_or(c);
                if pos.is_none() {
                    current.push(from);
                    start = Some(from);
                }
                for i in 1..=16 {
                    let t = i as f32 / 16.0;
                    let u = 1.0 - t;
                    current.push([
                        u * u * from[0] + 2.0 * u * t * c[0] + t * t * p[0],
                        u * u * from[1] + 2.0 * u * t * c[1] + t * t * p[1],
                    ]);
                }
                pos = Some(p);
            }
            PathSeg::CubicTo(c1, c2, p) => {
                let from = pos.unwrap_or(c1);
                if pos.is_none() {
                    current.push(from);
                    start = Some(from);
                }
                for i in 1..=16 {
                    let t = i as f32 / 16.0;
                    let u = 1.0 - t;
                    current.push([
                        u * u * u * from[0]
                            + 3.0 * u * u * t * c1[0]
                            + 3.0 * u * t * t * c2[0]
                            + t * t * t * p[0],
                        u * u * u * from[1]
                            + 3.0 * u * u * t * c1[1]
                            + 3.0 * u * t * t * c2[1]
                            + t * t * t * p[1],
                    ]);
                }
                pos = Some(p);
            }
            PathSeg::Close => {
                if let (Some(s), Some(p)) = (start, pos)
                    && p != s
                {
                    current.push(s);
                }
                flush(&mut current, &mut subpaths);
                pos = start;
            }
        }
    }
    flush(&mut current, &mut subpaths);

    // Walk each subpath, emitting "on" intervals. Even dash
    // indices are on, odd are off.
    for sub in &subpaths {
        let mut pattern_pos = offset.rem_euclid(total);
        let mut idx = 0usize;
        while pattern_pos >= dash[idx] {
            pattern_pos -= dash[idx];
            idx = (idx + 1) % dash.len();
            if dash[idx] == 0.0 && pattern_pos == 0.0 {
                // Zero-length entries: skip without stalling.
                let mut guard = 0;
                while dash[idx] == 0.0 && guard <= dash.len() {
                    idx = (idx + 1) % dash.len();
                    guard += 1;
                }
                break;
            }
        }
        let mut remaining = dash[idx] - pattern_pos;
        let mut on = idx % 2 == 0;
        let mut pen: Option<[f32; 2]> = None;
        let advance = |idx: &mut usize, remaining: &mut f32, on: &mut bool| {
            let mut guard = 0;
            loop {
                *idx = (*idx + 1) % dash.len();
                *remaining = dash[*idx];
                *on = *idx % 2 == 0;
                guard += 1;
                if *remaining > 0.0 || guard > dash.len() {
                    break;
                }
            }
        };
        for seg in sub.windows(2) {
            let (a, b) = (seg[0], seg[1]);
            let seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
            if seg_len == 0.0 {
                continue;
            }
            let mut travelled = 0.0f32;
            while travelled < seg_len {
                if remaining <= 0.0 {
                    advance(&mut idx, &mut remaining, &mut on);
                    if remaining <= 0.0 {
                        break;
                    }
                    continue;
                }
                let step = remaining.min(seg_len - travelled);
                let t0 = travelled / seg_len;
                let t1 = (travelled + step) / seg_len;
                let p0 = [a[0] + (b[0] - a[0]) * t0, a[1] + (b[1] - a[1]) * t0];
                let p1 = [a[0] + (b[0] - a[0]) * t1, a[1] + (b[1] - a[1]) * t1];
                if on {
                    match pen {
                        None => {
                            out.move_to(p0);
                            out.line_to(p1);
                        }
                        Some(prev) if prev == p0 => out.line_to(p1),
                        Some(_) => {
                            out.move_to(p0);
                            out.line_to(p1);
                        }
                    }
                    pen = Some(p1);
                } else {
                    pen = None;
                }
                travelled += step;
                remaining -= step;
            }
        }
    }
    out
}

/// One source pixel as premultiplied floats, clamped to the
/// bitmap (edge replication for bilinear taps).
fn sample_nearest_premult(src: &DecodedImage, x: i32, y: i32) -> [f32; 4] {
    let x = x.clamp(0, src.width as i32 - 1) as usize;
    let y = y.clamp(0, src.height as i32 - 1) as usize;
    let idx = (y * src.width as usize + x) * 4;
    let a = src.rgba[idx + 3] as f32 / 255.0;
    [
        src.rgba[idx] as f32 / 255.0 * a,
        src.rgba[idx + 1] as f32 / 255.0 * a,
        src.rgba[idx + 2] as f32 / 255.0 * a,
        a,
    ]
}

/// Bilinear sample at pixel-centre coordinates `(x, y)`, in
/// premultiplied space (no colour halo from transparent
/// neighbours).
fn sample_bilinear_premult(src: &DecodedImage, x: f32, y: f32) -> [f32; 4] {
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let taps = [
        (sample_nearest_premult(src, x0, y0), (1.0 - fx) * (1.0 - fy)),
        (sample_nearest_premult(src, x0 + 1, y0), fx * (1.0 - fy)),
        (sample_nearest_premult(src, x0, y0 + 1), (1.0 - fx) * fy),
        (sample_nearest_premult(src, x0 + 1, y0 + 1), fx * fy),
    ];
    let mut out = [0.0f32; 4];
    for (px, w) in taps {
        for c in 0..4 {
            out[c] += px[c] * w;
        }
    }
    out
}

/// Standard base64 (no line breaks) — the `data:` URL encoder
/// for [`Canvas2d::to_data_url`]. No new dependency: the alphabet
/// is 64 bytes and the padding rule is three lines.
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// --- text (cosmic-text) ---------------------------------------------

/// The shared font system for canvas text: one `FontSystem` +
/// `SwashCache` per process (the renderer owns its own pair;
/// this one serves worker-side canvas rasterisation), plus the
/// set of `@font-face` registry hashes already synced into it
/// (Stage 3). Lazy — `FontSystem::new()` scans system fonts,
/// which is slow enough to pay only when a page actually draws
/// text.
fn font_system() -> &'static std::sync::Mutex<(
    cosmic_text::FontSystem,
    cosmic_text::SwashCache,
    std::collections::HashSet<u64>,
)> {
    use std::sync::{Mutex, OnceLock};
    static FONTS: OnceLock<
        Mutex<(
            cosmic_text::FontSystem,
            cosmic_text::SwashCache,
            std::collections::HashSet<u64>,
        )>,
    > = OnceLock::new();
    FONTS.get_or_init(|| {
        Mutex::new((
            cosmic_text::FontSystem::new(),
            cosmic_text::SwashCache::new(),
            std::collections::HashSet::new(),
        ))
    })
}

/// Register `@font-face` faces for canvas/SVG text (Stage 3):
/// they land in the shared registry and sync into the canvas
/// `FontSystem` on next use. Returns per-input decode errors
/// (WOFF2 unsupported offline — see pluto-layout's font module).
pub fn load_canvas_web_fonts(
    faces: &[pluto_layout::WebFontFaceInput],
) -> Vec<(usize, pluto_layout::FontDecodeError)> {
    let mut errors = Vec::new();
    for (i, face) in faces.iter().enumerate() {
        if let Err(e) = pluto_layout::register_web_font(face) {
            errors.push((i, e));
        }
    }
    errors
}

fn cosmic_style(style: pluto_layout::FontStyle) -> cosmic_text::Style {
    match style {
        pluto_layout::FontStyle::Normal => cosmic_text::Style::Normal,
        pluto_layout::FontStyle::Italic => cosmic_text::Style::Italic,
        pluto_layout::FontStyle::Oblique => cosmic_text::Style::Oblique,
    }
}

/// Fill `buffer` with `text` in `font`, resolving the family list
/// through pluto-layout (generics, `system-ui`, first-available,
/// `@font-face` by descriptor; unicode-range subsets split per
/// character). Caller syncs the registry first and shapes.
fn set_canvas_buffer_text(
    fs: &cosmic_text::FontSystem,
    buffer: &mut cosmic_text::Buffer,
    text: &str,
    font: &ParsedCanvasFont,
    letter_spacing_px: f32,
) {
    struct Run {
        text: String,
        choice: pluto_layout::FontFamilyChoice,
    }
    let mut runs: Vec<Run> = Vec::new();
    if pluto_layout::font::family_list_has_webfont(&font.family) {
        let mut cur_text = String::new();
        let mut cur_choice: Option<pluto_layout::FontFamilyChoice> = None;
        for c in text.chars() {
            let choice =
                pluto_layout::resolve_family(fs, &font.family, font.weight, font.style, Some(c));
            if cur_choice.as_ref() == Some(&choice) {
                cur_text.push(c);
            } else {
                if let Some(prev) = cur_choice.take() {
                    runs.push(Run {
                        text: std::mem::take(&mut cur_text),
                        choice: prev,
                    });
                }
                cur_choice = Some(choice);
                cur_text.push(c);
            }
        }
        if let Some(choice) = cur_choice {
            runs.push(Run {
                text: cur_text,
                choice,
            });
        }
    } else {
        runs.push(Run {
            text: text.to_string(),
            choice: pluto_layout::resolve_family(
                fs,
                &font.family,
                font.weight,
                font.style,
                text.chars().next(),
            ),
        });
    }
    fn attrs_for<'a>(run: &'a Run, font: &ParsedCanvasFont, letter_spacing_px: f32) -> cosmic_text::Attrs<'a> {
        let mut attrs = cosmic_text::Attrs::new()
            .family(run.choice.as_family())
            .weight(cosmic_text::Weight(font.weight))
            .style(cosmic_style(font.style));
        if letter_spacing_px != 0.0 && font.size > 0.0 {
            attrs = attrs.letter_spacing(letter_spacing_px / font.size);
        }
        attrs
    }
    if runs.is_empty() {
        buffer.set_text(
            "",
            &cosmic_text::Attrs::new(),
            cosmic_text::Shaping::Advanced,
            None,
        );
        return;
    }
    let default_attrs = attrs_for(&runs[0], font, letter_spacing_px);
    let spans: Vec<(&str, cosmic_text::Attrs)> =
        runs.iter().map(|r| (r.text.as_str(), attrs_for(r, font, letter_spacing_px))).collect();
    buffer.set_rich_text(spans, &default_attrs, cosmic_text::Shaping::Advanced, None);
}

/// Real metrics of the resolved canvas font (Stage 3), or `None`
/// when no face resolves (caller falls back to em fractions).
pub fn canvas_font_metrics(font: &ParsedCanvasFont) -> Option<pluto_layout::FontMetricsPx> {
    let mut guard = font_system().lock().unwrap_or_else(|e| e.into_inner());
    let (fs, _, loaded) = &mut *guard;
    pluto_layout::sync_web_fonts(fs, loaded);
    let choice =
        pluto_layout::resolve_family(fs, &font.family, font.weight, font.style, Some('x'));
    pluto_layout::font_metrics(fs, &choice, font.weight, font.style, font.size)
}

/// The advance width of `text` at `font_size` in the default
/// sans (user units). Kept for existing callers; canvas text
/// itself measures with [`measure_text_with_font`].
pub fn measure_text(text: &str, font_size: f32) -> f32 {
    measure_text_with_font(
        text,
        &ParsedCanvasFont {
            size: font_size,
            ..ParsedCanvasFont::default()
        },
    )
}

/// The advance width of `text` in `font` (user units): shape
/// once with the resolved face, sum the run widths.
pub fn measure_text_with_font(text: &str, font: &ParsedCanvasFont) -> f32 {
    if text.is_empty() || font.size <= 0.0 {
        return 0.0;
    }
    let mut guard = font_system().lock().unwrap_or_else(|e| e.into_inner());
    let (fs, _, loaded) = &mut *guard;
    pluto_layout::sync_web_fonts(fs, loaded);
    let line_height = canvas_line_height(fs, font);
    let mut buffer = cosmic_text::Buffer::new(
        fs,
        cosmic_text::Metrics::new(font.size, line_height),
    );
    set_canvas_buffer_text(fs, &mut buffer, text, font, 0.0);
    buffer.set_size(None, None);
    buffer.set_wrap(cosmic_text::Wrap::None);
    buffer.shape_until_scroll(fs, false);
    buffer
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0.0f32, f32::max)
}

/// `line-height: normal` for the resolved face (real metrics),
/// falling back to 1.2em only when no face resolves.
fn canvas_line_height(fs: &mut cosmic_text::FontSystem, font: &ParsedCanvasFont) -> f32 {
    let choice =
        pluto_layout::resolve_family(fs, &font.family, font.weight, font.style, Some('x'));
    pluto_layout::font_metrics(fs, &choice, font.weight, font.style, font.size)
        .map(|m| m.normal_line_height.max(1.0))
        .unwrap_or(font.size * 1.2)
}


/// One shaped glyph for SVG `<text>` (record 182): cache key +
/// x offset from the run start + advance, all in user units at
/// the shaped size. The baseline is the run's y (paint adds it).
pub struct SvgGlyphShape {
    pub key: cosmic_text::CacheKey,
    pub x: f32,
    pub advance: f32,
}

/// Shape one SVG text run (record 182) through the shared
/// canvas font system. Stage 3: the full author family list
/// resolves through pluto-layout (generics/`system-ui`/
/// first-available/`@font-face` descriptors), weight is the
/// bold flag mapped to 700/400 (SVG computed style's model),
/// style and letter-spacing (px; cosmic-text wants em) apply.
/// Returns glyphs + total advance width. No wrapping (SVG text
/// never wraps). An empty run shapes to nothing.
pub fn shape_svg_text(
    text: &str,
    family: &str,
    font_size: f32,
    bold: bool,
    italic: bool,
    letter_spacing: f32,
) -> (Vec<SvgGlyphShape>, f32) {
    if text.is_empty() || font_size <= 0.0 {
        return (Vec::new(), 0.0);
    }
    let font = ParsedCanvasFont {
        size: font_size,
        weight: if bold { 700 } else { 400 },
        style: if italic {
            pluto_layout::FontStyle::Italic
        } else {
            pluto_layout::FontStyle::Normal
        },
        family: if family.trim().is_empty() {
            "sans-serif".to_string()
        } else {
            family.to_string()
        },
    };
    let mut guard = font_system().lock().unwrap_or_else(|e| e.into_inner());
    let (fs, _, loaded) = &mut *guard;
    pluto_layout::sync_web_fonts(fs, loaded);
    let line_height = canvas_line_height(fs, &font);
    let mut buffer =
        cosmic_text::Buffer::new(fs, cosmic_text::Metrics::new(font_size, line_height));
    set_canvas_buffer_text(fs, &mut buffer, text, &font, letter_spacing);
    buffer.set_size(None, None);
    buffer.set_wrap(cosmic_text::Wrap::None);
    buffer.shape_until_scroll(fs, false);
    let mut glyphs = Vec::new();
    let mut width = 0.0f32;
    for run in buffer.layout_runs() {
        width = width.max(run.line_w);
        for g in run.glyphs {
            // physical() at origin (0,0): the cache key carries
            // the subpixel bin of x; paint re-bins by position
            // through GlyphKey like layout glyphs do.
            let physical = g.physical((0.0, 0.0), 1.0);
            glyphs.push(SvgGlyphShape { key: physical.cache_key, x: g.x, advance: g.w });
        }
    }
    (glyphs, width)
}

/// Rasterise one shaped SVG glyph (record 182) into `rgba` at
/// device-space baseline origin `(ox, oy)`, rotated `rotate_deg`
/// about that origin (per-glyph `rotate`, and rotated group
/// transforms on the raster route). Solid colour; `clip` masks.
/// Inverse-rotates each destination pixel in the glyph's
/// rotated bounds back into the glyph bitmap — exact enough at
/// raster resolution, no resampling filter (nearest).
#[allow(clippy::too_many_arguments)]
pub fn rasterize_svg_glyph(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    key: cosmic_text::CacheKey,
    ox: f32,
    oy: f32,
    rotate_deg: f32,
    color: [f32; 4],
    clip: Option<&[u8]>,
) {
    let alpha = color[3].clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let mut guard = font_system().lock().unwrap_or_else(|e| e.into_inner());
    let (fs, swash, loaded) = &mut *guard;
    pluto_layout::sync_web_fonts(fs, loaded);
    let Some(image) = swash.get_image(fs, key) else { return };
    if image.content != cosmic_text::SwashContent::Mask {
        return;
    }
    let placement = image.placement;
    if placement.width == 0 || placement.height == 0 {
        return;
    }
    // Unrotated bitmap top-left relative to the baseline origin.
    let gx = placement.left as f32;
    let gy = -(placement.top as f32);
    let pw = placement.width as usize;
    let ph = placement.height as usize;
    let (sin, cos) = rotate_deg.to_radians().sin_cos();
    // Rotated bounds of the bitmap rect.
    let corners = [(gx, gy), (gx + pw as f32, gy), (gx, gy + ph as f32), (gx + pw as f32, gy + ph as f32)];
    let mut min_x = f32::INFINITY; let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY; let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let rx = ox + cx * cos - cy * sin;
        let ry = oy + cx * sin + cy * cos;
        min_x = min_x.min(rx); min_y = min_y.min(ry);
        max_x = max_x.max(rx); max_y = max_y.max(ry);
    }
    let x0 = (min_x.floor() as i32).max(0);
    let y0 = (min_y.floor() as i32).max(0);
    let x1 = (max_x.ceil() as i32).min(width as i32);
    let y1 = (max_y.ceil() as i32).min(height as i32);
    let w = width as usize;
    for ty in y0..y1 {
        for tx in x0..x1 {
            // Destination pixel centre -> glyph bitmap space.
            let dx = tx as f32 + 0.5 - ox;
            let dy = ty as f32 + 0.5 - oy;
            let lx = dx * cos + dy * sin - gx;
            let ly = -dx * sin + dy * cos - gy;
            if lx < 0.0 || ly < 0.0 || lx >= pw as f32 || ly >= ph as f32 {
                continue;
            }
            let coverage = image.data[(ly as usize) * pw + (lx as usize)] as f32 / 255.0;
            if coverage <= 0.0 {
                continue;
            }
            let idx = (ty as usize) * w + (tx as usize);
            if let Some(cm) = clip && cm[idx] == 0 {
                continue;
            }
            let sa = alpha * coverage;
            let didx = idx * 4;
            let da = rgba[didx + 3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                continue;
            }
            for j in 0..3 {
                let sc = color[j].clamp(0.0, 1.0);
                let dc = rgba[didx + j] as f32 / 255.0;
                let out = (sc * sa + dc * da * (1.0 - sa)) / out_a;
                rgba[didx + j] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            rgba[didx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

/// Rasterise `text` into `rgba` (`width` × `height`, top-left
/// origin) at device-space origin `(ox, oy)` (the baseline), in
/// `paint`'s colour (gradients evaluate at the glyph origin —
/// text over a gradient is a solid-colour approximation,
/// documented). `clip` masks the output when set.
#[allow(clippy::too_many_arguments)]
fn rasterize_text_into(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    text: &str,
    font: &ParsedCanvasFont,
    ox: f32,
    oy: f32,
    paint: &CanvasPaint,
    clip: Option<&[u8]>,
) {
    let size = font.size;
    let color = paint.color_at([ox, oy]);
    let (r, g, b) = (
        (color[0].clamp(0.0, 1.0) * 255.0) as u8,
        (color[1].clamp(0.0, 1.0) * 255.0) as u8,
        (color[2].clamp(0.0, 1.0) * 255.0) as u8,
    );
    let alpha = color[3].clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let mut guard = font_system().lock().unwrap_or_else(|e| e.into_inner());
    let (fs, swash, loaded) = &mut *guard;
    pluto_layout::sync_web_fonts(fs, loaded);
    // Real line metrics: the buffer's line_y is the baseline
    // offset for `line-height: normal` of the resolved face, so
    // glyphs land with their baseline exactly on `oy`.
    let line_height = canvas_line_height(fs, font);
    let mut buffer = cosmic_text::Buffer::new(fs, cosmic_text::Metrics::new(size, line_height));
    set_canvas_buffer_text(fs, &mut buffer, text, font, 0.0);
    buffer.set_size(None, None);
    buffer.set_wrap(cosmic_text::Wrap::None);
    buffer.shape_until_scroll(fs, false);
    let w = width as usize;
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            let physical = glyph.physical((ox, oy), 1.0);
            let Some(image) = swash.get_image(fs, physical.cache_key) else {
                continue;
            };
            if image.content != cosmic_text::SwashContent::Mask {
                continue;
            }
            let placement = image.placement;
            if placement.width == 0 || placement.height == 0 {
                continue;
            }
            // Glyph bitmap origin: (physical.x + left,
            // physical.y - top) — the same anchor the renderer's
            // `glyph_quad` uses (see `renderer.rs`).
            let gx = physical.x + placement.left;
            let gy = physical.y - placement.top;
            let pw = placement.width as usize;
            let ph = placement.height as usize;
            for row in 0..ph {
                let ty = gy + row as i32;
                if ty < 0 || ty >= height as i32 {
                    continue;
                }
                for col in 0..pw {
                    let tx = gx + col as i32;
                    if tx < 0 || tx >= width as i32 {
                        continue;
                    }
                    let coverage = image.data[row * pw + col] as f32 / 255.0;
                    if coverage <= 0.0 {
                        continue;
                    }
                    let idx = (ty as usize) * w + (tx as usize);
                    if let Some(cm) = clip
                        && cm[idx] == 0
                    {
                        continue;
                    }
                    let sa = alpha * coverage;
                    let didx = idx * 4;
                    let da = rgba[didx + 3] as f32 / 255.0;
                    let out_a = sa + da * (1.0 - sa);
                    if out_a <= 0.0 {
                        continue;
                    }
                    for (j, &sc) in [r, g, b].iter().enumerate() {
                        let scf = sc as f32 / 255.0;
                        let dc = rgba[didx + j] as f32 / 255.0;
                        let out = (scf * sa + dc * da * (1.0 - sa)) / out_a;
                        rgba[didx + j] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                    rgba[didx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(c: &Canvas2d, x: u32, y: u32) -> [u8; 4] {
        let i = ((y as usize) * (c.width as usize) + (x as usize)) * 4;
        [c.rgba[i], c.rgba[i + 1], c.rgba[i + 2], c.rgba[i + 3]]
    }

    #[test]
    fn fill_rect_paints_pixels_and_clear_rect_empties_them() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(2.0, 2.0, 4.0, 4.0);
        assert_eq!(px(&c, 3, 3), [255, 0, 0, 255]);
        assert_eq!(px(&c, 0, 0), [0, 0, 0, 0]);
        assert!(c.dirty());
        c.clear_rect(2.0, 2.0, 4.0, 4.0);
        assert_eq!(px(&c, 3, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn stroke_rect_outlines_without_filling() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_stroke(CanvasPaint::Solid([0, 0, 255, 255]));
        c.set_line_width(2.0);
        c.stroke_rect(1.0, 1.0, 8.0, 8.0);
        assert_eq!(px(&c, 1, 5)[2], 255, "left edge is blue");
        assert_eq!(px(&c, 5, 5)[3], 0, "centre stays empty");
    }

    #[test]
    fn path_fill_and_stroke_follow_the_current_path() {
        let mut c = Canvas2d::new(20, 20).unwrap();
        c.set_fill(CanvasPaint::Solid([0, 255, 0, 255]));
        c.begin_path();
        c.move_to(2.0, 2.0);
        c.line_to(18.0, 2.0);
        c.line_to(10.0, 18.0);
        c.close_path();
        c.fill(false);
        assert_eq!(px(&c, 10, 6), [0, 255, 0, 255]);
        assert_eq!(px(&c, 1, 1)[3], 0);
    }

    #[test]
    fn arc_fills_a_disc() {
        let mut c = Canvas2d::new(20, 20).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.begin_path();
        c.arc(10.0, 10.0, 8.0, 0.0, std::f32::consts::TAU, false);
        c.fill(false);
        assert_eq!(px(&c, 10, 10), [255, 0, 0, 255]);
        assert_eq!(px(&c, 1, 1)[3], 0);
    }

    #[test]
    fn save_restore_and_transforms_apply() {
        let mut c = Canvas2d::new(20, 20).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.save();
        c.translate(10.0, 0.0);
        c.fill_rect(0.0, 0.0, 5.0, 5.0);
        c.restore();
        c.fill_rect(0.0, 0.0, 5.0, 5.0);
        assert_eq!(px(&c, 12, 2), [255, 0, 0, 255], "translated rect");
        assert_eq!(px(&c, 2, 2), [255, 0, 0, 255], "restored rect");
        assert_eq!(px(&c, 7, 2)[3], 0, "gap between the two rects");
    }

    #[test]
    fn linear_gradient_fill_interpolates() {
        let mut c = Canvas2d::new(10, 1).unwrap();
        let mut g = CanvasGradient::new(CanvasGradientKind::Linear {
            x1: 0.0,
            y1: 0.0,
            x2: 10.0,
            y2: 0.0,
        });
        g.add_stop(0.0, [255, 0, 0, 255]);
        g.add_stop(1.0, [0, 0, 255, 255]);
        c.set_fill(CanvasPaint::Gradient(g));
        c.fill_rect(0.0, 0.0, 10.0, 1.0);
        assert!(px(&c, 0, 0)[0] > 200, "left is red");
        assert!(px(&c, 9, 0)[2] > 200, "right is blue");
    }

    #[test]
    fn radial_gradient_fill_is_bright_in_the_centre() {
        let mut c = Canvas2d::new(9, 9).unwrap();
        let mut g = CanvasGradient::new(CanvasGradientKind::Radial {
            x1: 4.0,
            y1: 4.0,
            r1: 0.0,
            x2: 4.0,
            y2: 4.0,
            r2: 4.0,
        });
        g.add_stop(0.0, [255, 255, 255, 255]);
        g.add_stop(1.0, [0, 0, 0, 255]);
        c.set_fill(CanvasPaint::Gradient(g));
        c.fill_rect(0.0, 0.0, 9.0, 9.0);
        assert!(px(&c, 4, 4)[0] > 200, "centre is white");
        assert!(px(&c, 0, 0)[0] < 55, "corner is black");
    }

    #[test]
    fn clip_restricts_painting() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.begin_path();
        c.rect_path(0.0, 0.0, 5.0, 10.0);
        c.clip();
        c.fill_rect(0.0, 0.0, 10.0, 10.0);
        assert_eq!(px(&c, 2, 5)[0], 255);
        assert_eq!(px(&c, 7, 5)[3], 0, "outside the clip stays empty");
    }

    #[test]
    fn resize_resets_bitmap_and_state() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(0.0, 0.0, 10.0, 10.0);
        assert!(c.resize(4, 4));
        assert_eq!((c.width(), c.height()), (4, 4));
        assert_eq!(px(&c, 0, 0), [0, 0, 0, 0], "bitmap cleared");
        assert_eq!(
            c.fill_paint(),
            &CanvasPaint::Solid([0, 0, 0, 255]),
            "state reset to black"
        );
    }

    #[test]
    fn oversize_canvas_is_refused() {
        assert!(Canvas2d::new(5000, 5000).is_none(), "25 Mpx > 16.7 Mpx cap");
        assert!(Canvas2d::new(4096, 4096).is_none(), "4096^2 = 16,777,216 px > cap");
        assert!(Canvas2d::new(3840, 2160).is_some(), "4K fits the cap");
    }

    #[test]
    fn tainted_canvas_refuses_readback_but_accepts_put() {
        let mut c = Canvas2d::new(4, 4).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(0.0, 0.0, 4.0, 4.0);
        assert!(c.get_image_data(0, 0, 4, 4).is_ok());
        assert!(c.to_data_url().is_ok());
        c.taint();
        assert!(!c.origin_clean());
        assert_eq!(c.get_image_data(0, 0, 4, 4), Err(CanvasError::Tainted));
        assert_eq!(c.to_data_url(), Err(CanvasError::Tainted));
        // putImageData writes without reading: allowed.
        c.put_image_data(
            &DecodedImage {
                width: 1,
                height: 1,
                rgba: vec![0, 255, 0, 255],
            },
            0,
            0,
        );
        assert_eq!(px(&c, 0, 0), [0, 255, 0, 255]);
    }

    #[test]
    fn draw_image_blits_and_scales() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        let src = DecodedImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        };
        // Nearest sampling: exact quadrant colours. (The
        // spec-default bilinear smoothing blends the seams —
        // probed in `image_smoothing_blends_only_when_enabled`.)
        c.set_image_smoothing_enabled(false);
        assert!(c.draw_image(&src, (0.0, 0.0, 2.0, 2.0), (0.0, 0.0, 4.0, 4.0)));
        assert_eq!(px(&c, 0, 0), [255, 0, 0, 255]);
        assert_eq!(px(&c, 3, 0), [0, 255, 0, 255]);
        assert_eq!(px(&c, 0, 3), [0, 0, 255, 255]);
        assert_eq!(px(&c, 5, 5)[3], 0);
    }

    #[test]
    fn get_and_put_image_data_round_trip() {
        let mut c = Canvas2d::new(4, 4).unwrap();
        c.set_fill(CanvasPaint::Solid([10, 20, 30, 255]));
        c.fill_rect(1.0, 1.0, 2.0, 2.0);
        let img = c.get_image_data(0, 0, 4, 4).unwrap();
        assert_eq!(img.rgba[(4 + 1) * 4], 10);
        assert_eq!(img.rgba[0], 0, "outside the rect is transparent");
        // Put a green pixel at (3, 3) via ImageData.
        let data = DecodedImage {
            width: 1,
            height: 1,
            rgba: vec![0, 200, 0, 255],
        };
        c.put_image_data(&data, 3, 3);
        assert_eq!(px(&c, 3, 3), [0, 200, 0, 255]);
    }

    #[test]
    fn to_data_url_is_a_png_data_url() {
        let mut c = Canvas2d::new(2, 2).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(0.0, 0.0, 2.0, 2.0);
        let url = c.to_data_url().unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.len() > 30);
    }

    #[test]
    fn fill_text_paints_glyph_pixels() {
        let mut c = Canvas2d::new(60, 20).unwrap();
        c.set_fill(CanvasPaint::Solid([0, 0, 0, 255]));
        c.set_font("16px sans-serif");
        c.fill_text("Hi", 2.0, 16.0, false);
        let painted = c.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0);
        assert!(painted, "fillText must paint some pixels");
    }

    #[test]
    fn color_parsing_covers_css_spellings() {
        assert_eq!(parse_canvas_color("red"), Some([255, 0, 0, 255]));
        assert_eq!(parse_canvas_color("#00ff00"), Some([0, 255, 0, 255]));
        assert_eq!(parse_canvas_color("rgb(1, 2, 3)"), Some([1, 2, 3, 255]));
        assert_eq!(parse_canvas_color("rgba(1, 2, 3, 0.5)"), Some([1, 2, 3, 127]));
        assert_eq!(parse_canvas_color("not-a-colour"), None);
    }

    #[test]
    fn quadratic_and_bezier_curves_fill() {
        let mut c = Canvas2d::new(20, 20).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.begin_path();
        c.move_to(2.0, 18.0);
        c.quadratic_curve_to(10.0, 2.0, 18.0, 18.0);
        c.close_path();
        c.fill(false);
        assert_eq!(px(&c, 10, 12)[0], 255);
        let mut c2 = Canvas2d::new(20, 20).unwrap();
        c2.set_fill(CanvasPaint::Solid([0, 0, 255, 255]));
        c2.begin_path();
        c2.move_to(2.0, 18.0);
        c2.bezier_curve_to(2.0, 2.0, 18.0, 2.0, 18.0, 18.0);
        c2.close_path();
        c2.fill(false);
        assert_eq!(px(&c2, 10, 12)[2], 255);
    }

    // --- Stage 5a pixel probes ----------------------------------
    // Every state that used to be state-only in the JS layer
    // must move pixels here; these read back exact pixels.

    #[test]
    fn global_alpha_half_scales_paint() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_fill(CanvasPaint::Solid([255, 255, 255, 255]));
        c.fill_rect(0.0, 0.0, 10.0, 10.0);
        c.set_global_alpha(0.5);
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(0.0, 0.0, 10.0, 10.0);
        // Half-alpha red over white: pink, fully opaque.
        assert_eq!(px(&c, 5, 5), [255, 128, 128, 255]);
        // Over transparent: straight red at half alpha.
        let mut c2 = Canvas2d::new(4, 4).unwrap();
        c2.set_global_alpha(0.5);
        c2.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c2.fill_rect(0.0, 0.0, 4.0, 4.0);
        assert_eq!(px(&c2, 2, 2), [255, 0, 0, 128]);
        // Out-of-range assignments are ignored; save/restore
        // round-trips the value.
        c2.set_global_alpha(2.0);
        assert_eq!(c2.global_alpha(), 0.5);
        c2.save();
        c2.set_global_alpha(0.25);
        c2.restore();
        assert_eq!(c2.global_alpha(), 0.5);
    }

    #[test]
    fn destination_out_erases_where_painted() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_fill(CanvasPaint::Solid([0, 0, 255, 255]));
        c.fill_rect(0.0, 0.0, 10.0, 10.0);
        assert!(c.set_composite_operation_text("destination-out"));
        assert!(!c.set_composite_operation_text("bogus-op"));
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(0.0, 0.0, 5.0, 10.0);
        assert_eq!(px(&c, 2, 5), [0, 0, 0, 0], "erased half");
        assert_eq!(px(&c, 7, 5), [0, 0, 255, 255], "kept half");
        // Half-alpha destination-out halves the alpha.
        c.set_global_alpha(0.5);
        c.fill_rect(5.0, 0.0, 5.0, 10.0);
        assert_eq!(px(&c, 7, 5)[3], 128);
    }

    #[test]
    fn multiply_screen_and_friends_blend() {
        let probe = |op: &str, base: [u8; 4], over: [u8; 4]| -> [u8; 4] {
            let mut c = Canvas2d::new(4, 4).unwrap();
            c.set_fill(CanvasPaint::Solid(base));
            c.fill_rect(0.0, 0.0, 4.0, 4.0);
            c.set_composite_operation_text(op);
            c.set_fill(CanvasPaint::Solid(over));
            c.fill_rect(0.0, 0.0, 4.0, 4.0);
            px(&c, 2, 2)
        };
        // multiply: 128 grey x red = dark red.
        assert_eq!(
            probe("multiply", [128, 128, 128, 255], [255, 0, 0, 255]),
            [128, 0, 0, 255]
        );
        // screen: black screened with anything = the anything.
        assert_eq!(
            probe("screen", [0, 0, 0, 255], [10, 20, 30, 255]),
            [10, 20, 30, 255]
        );
        // darken/lighten pick per-channel min/max.
        assert_eq!(
            probe("darken", [200, 10, 90, 255], [100, 50, 90, 255]),
            [100, 10, 90, 255]
        );
        assert_eq!(
            probe("lighten", [200, 10, 90, 255], [100, 50, 90, 255]),
            [200, 50, 90, 255]
        );
        // overlay on mid-grey is (near) identity.
        let o = probe("overlay", [128, 128, 128, 255], [200, 30, 60, 255]);
        assert!((o[0] as i32 - 200).abs() <= 2, "overlay r {o:?}");
        // difference of identical colours is black.
        assert_eq!(
            probe("difference", [90, 140, 200, 255], [90, 140, 200, 255]),
            [0, 0, 0, 255]
        );
        // exclusion with black is identity.
        assert_eq!(
            probe("exclusion", [90, 140, 200, 255], [0, 0, 0, 255]),
            [90, 140, 200, 255]
        );
        // hue: blue hue over red keeps red's saturation and
        // luminosity — blue-dominant, not pure blue.
        let h = probe("hue", [255, 0, 0, 255], [0, 0, 255, 255]);
        assert!(h[2] > 150 && h[2] > h[0], "hue {h:?}");
        // luminosity: grey source flattens saturation.
        let l = probe("luminosity", [255, 0, 0, 255], [128, 128, 128, 255]);
        assert!(l[0] > l[1] && l[1] > 0, "luminosity {l:?}");
    }

    #[test]
    fn porter_duff_ops_move_pixels() {
        let probe = |op: &str| -> ([u8; 4], [u8; 4]) {
            let mut c = Canvas2d::new(10, 10).unwrap();
            c.set_fill(CanvasPaint::Solid([0, 0, 255, 255]));
            c.fill_rect(0.0, 0.0, 10.0, 10.0);
            c.set_composite_operation_text(op);
            c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
            c.fill_rect(0.0, 0.0, 5.0, 10.0);
            (px(&c, 2, 5), px(&c, 7, 5))
        };
        // copy: source replaces, outside the shape is erased.
        assert_eq!(probe("copy"), ([255, 0, 0, 255], [0, 0, 0, 0]));
        // source-in: kept only over destination; here the
        // destination is everywhere, so outside the shape
        // still erases (transparent source).
        assert_eq!(probe("source-in"), ([255, 0, 0, 255], [0, 0, 0, 0]));
        // xor of two opaque shapes: overlap erased, rest kept.
        assert_eq!(probe("xor"), ([0, 0, 0, 0], [0, 0, 255, 255]));
        // destination-over: new shape behind opaque old one.
        assert_eq!(
            probe("destination-over"),
            ([0, 0, 255, 255], [0, 0, 255, 255])
        );
        // lighter adds and clamps.
        let (inside, _) = probe("lighter");
        assert_eq!(inside, [255, 0, 255, 255]);
        // source-atop: source only where destination is.
        assert_eq!(
            probe("source-atop"),
            ([255, 0, 0, 255], [0, 0, 255, 255])
        );
    }

    #[test]
    fn line_dash_leaves_gaps() {
        let mut c = Canvas2d::new(40, 20).unwrap();
        c.set_stroke(CanvasPaint::Solid([255, 0, 0, 255]));
        c.set_line_width(4.0);
        assert!(c.set_line_dash(vec![10.0, 10.0]));
        assert_eq!(c.line_dash(), &[10.0, 10.0]);
        c.begin_path();
        c.move_to(0.0, 10.0);
        c.line_to(40.0, 10.0);
        c.stroke();
        assert_eq!(px(&c, 5, 10)[3], 255, "first dash painted");
        assert_eq!(px(&c, 15, 10)[3], 0, "gap is empty");
        assert_eq!(px(&c, 25, 10)[3], 255, "second dash painted");
        assert_eq!(px(&c, 35, 10)[3], 0, "second gap is empty");
        // Offset shifts the pattern: at offset 10 the line
        // starts in a gap.
        let mut c2 = Canvas2d::new(40, 20).unwrap();
        c2.set_stroke(CanvasPaint::Solid([255, 0, 0, 255]));
        c2.set_line_width(4.0);
        c2.set_line_dash(vec![10.0, 10.0]);
        c2.set_line_dash_offset(10.0);
        c2.begin_path();
        c2.move_to(0.0, 10.0);
        c2.line_to(40.0, 10.0);
        c2.stroke();
        assert_eq!(px(&c2, 5, 10)[3], 0, "offset starts in gap");
        assert_eq!(px(&c2, 15, 10)[3], 255, "dash arrives later");
        // Odd lists duplicate; negative segments reject.
        assert!(c2.set_line_dash(vec![6.0]));
        assert_eq!(c2.line_dash(), &[6.0, 6.0]);
        assert!(!c2.set_line_dash(vec![4.0, -1.0]));
        assert_eq!(c2.line_dash(), &[6.0, 6.0]);
    }

    #[test]
    fn shadow_offset_and_blur_paint() {
        let mut c = Canvas2d::new(40, 30).unwrap();
        c.set_shadow_color([0, 0, 0, 255]);
        c.set_shadow_offset_x(10.0);
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(5.0, 10.0, 10.0, 10.0);
        assert_eq!(px(&c, 10, 15), [255, 0, 0, 255], "shape itself");
        assert_eq!(px(&c, 20, 15), [0, 0, 0, 255], "shadow to the right");
        assert_eq!(px(&c, 2, 15)[3], 0, "no shadow to the left");
        // Blur spreads a soft halo past the silhouette.
        let mut c2 = Canvas2d::new(40, 30).unwrap();
        c2.set_shadow_color([0, 0, 0, 255]);
        c2.set_shadow_blur(6.0);
        c2.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c2.fill_rect(15.0, 10.0, 10.0, 10.0);
        let halo = px(&c2, 12, 15);
        assert!(halo[3] > 0 && halo[3] < 255, "soft halo {halo:?}");
        assert_eq!(px(&c2, 20, 15), [255, 0, 0, 255], "shape over shadow");
        // Transparent shadow colour: no shadow at all.
        let mut c3 = Canvas2d::new(40, 30).unwrap();
        c3.set_shadow_offset_x(10.0);
        c3.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c3.fill_rect(5.0, 10.0, 10.0, 10.0);
        assert_eq!(px(&c3, 20, 15)[3], 0);
    }

    #[test]
    fn pattern_tiles_repeat_modes() {
        let tile = DecodedImage {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, // red
                0, 255, 0, 255, // green
                0, 0, 255, 255, // blue
                255, 255, 255, 255, // white
            ],
        };
        let mut c = Canvas2d::new(8, 8).unwrap();
        c.set_fill_pattern(Some(CanvasPattern::new(
            tile.clone(),
            PatternRepetition::Repeat,
        )));
        c.fill_rect(0.0, 0.0, 8.0, 8.0);
        assert_eq!(px(&c, 0, 0), [255, 0, 0, 255]);
        assert_eq!(px(&c, 1, 0), [0, 255, 0, 255]);
        assert_eq!(px(&c, 4, 4), [255, 0, 0, 255], "tile repeats");
        assert_eq!(px(&c, 5, 5), [255, 255, 255, 255]);
        // repeat-x: one row of tiles, empty below.
        let mut cx = Canvas2d::new(8, 8).unwrap();
        cx.set_fill_pattern(Some(CanvasPattern::new(
            tile.clone(),
            PatternRepetition::RepeatX,
        )));
        cx.fill_rect(0.0, 0.0, 8.0, 8.0);
        assert_eq!(px(&cx, 4, 0), [255, 0, 0, 255]);
        assert_eq!(px(&cx, 4, 4)[3], 0, "no vertical repeat");
        // no-repeat: a single tile at the origin.
        let mut cn = Canvas2d::new(8, 8).unwrap();
        cn.set_fill_pattern(Some(CanvasPattern::new(
            tile,
            PatternRepetition::NoRepeat,
        )));
        cn.fill_rect(0.0, 0.0, 8.0, 8.0);
        assert_eq!(px(&cn, 1, 1), [255, 255, 255, 255]);
        assert_eq!(px(&cn, 4, 4)[3], 0);
        // Setting a solid fill clears the pattern.
        cn.set_fill(CanvasPaint::Solid([0, 0, 0, 255]));
        assert!(cn.fill_pattern().is_none());
    }

    #[test]
    fn conic_gradient_sweeps_quadrants() {
        let mut c = Canvas2d::new(21, 21).unwrap();
        let mut g = CanvasGradient::new(CanvasGradientKind::Conic {
            start_angle: 0.0,
            x: 10.0,
            y: 10.0,
        });
        g.add_stop(0.0, [255, 0, 0, 255]); // east: red
        g.add_stop(0.25, [0, 255, 0, 255]); // south: green
        g.add_stop(0.5, [0, 0, 255, 255]); // west: blue
        g.add_stop(0.75, [255, 255, 255, 255]); // north: white
        g.add_stop(1.0, [255, 0, 0, 255]);
        c.set_fill(CanvasPaint::Gradient(g));
        c.fill_rect(0.0, 0.0, 21.0, 21.0);
        let east = px(&c, 19, 10);
        assert!(east[0] > 200 && east[1] < 80, "east red {east:?}");
        let south = px(&c, 10, 19);
        assert!(south[1] > 200 && south[0] < 80, "south green {south:?}");
        let west = px(&c, 1, 10);
        assert!(west[2] > 200 && west[0] < 80, "west blue {west:?}");
        let north = px(&c, 10, 1);
        assert!(
            north[0] > 200 && north[1] > 200 && north[2] > 200,
            "north white {north:?}"
        );
    }

    #[test]
    fn filter_functions_move_pixels() {
        let probe = |filter: &str| -> [u8; 4] {
            let mut c = Canvas2d::new(10, 10).unwrap();
            assert!(c.set_filter(filter), "filter {filter} parses");
            c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
            c.fill_rect(0.0, 0.0, 10.0, 10.0);
            px(&c, 5, 5)
        };
        assert_eq!(probe("brightness(0.5)"), [128, 0, 0, 255]);
        assert_eq!(probe("brightness(50%)"), [128, 0, 0, 255]);
        assert_eq!(probe("opacity(0.5)"), [255, 0, 0, 128]);
        let grey = probe("grayscale(1)");
        assert_eq!(grey[0], grey[1]);
        assert_eq!(grey[1], grey[2]);
        assert!((grey[0] as i32 - 54).abs() <= 1, "red luminance {grey:?}");
        assert_eq!(probe("invert(1)"), [0, 255, 255, 255]);
        // contrast(0) collapses everything to mid-grey.
        assert_eq!(probe("contrast(0)"), [128, 128, 128, 255]);
        // Chained functions apply left to right.
        assert_eq!(probe("brightness(0.5) opacity(0.5)"), [128, 0, 0, 128]);
        // Invalid / unsupported values keep the old filter.
        let mut c = Canvas2d::new(4, 4).unwrap();
        assert!(c.set_filter("brightness(0.5)"));
        assert!(!c.set_filter("url(#f)"));
        assert!(!c.set_filter("drop-shadow(2px 2px 2px black)"));
        assert!(!c.set_filter("nonsense"));
        assert_eq!(c.filter(), "brightness(0.5)");
        assert!(c.set_filter("none"));
        assert_eq!(c.filter(), "none");
    }

    #[test]
    fn filter_blur_spreads_past_the_shape() {
        let mut c = Canvas2d::new(40, 40).unwrap();
        assert!(c.set_filter("blur(3px)"));
        c.set_fill(CanvasPaint::Solid([255, 0, 0, 255]));
        c.fill_rect(10.0, 10.0, 20.0, 20.0);
        let outside = px(&c, 8, 20);
        assert!(
            outside[3] > 0 && outside[3] < 255,
            "blurred edge outside {outside:?}"
        );
        assert_eq!(px(&c, 20, 20)[3], 255, "centre stays opaque");
        assert_eq!(px(&c, 0, 0)[3], 0, "far corner untouched");
    }

    #[test]
    fn image_smoothing_blends_only_when_enabled() {
        let src = DecodedImage {
            width: 2,
            height: 1,
            rgba: vec![0, 0, 0, 255, 255, 255, 255, 255],
        };
        // Default (enabled): the seam pixel is a blend.
        let mut smooth = Canvas2d::new(8, 1).unwrap();
        assert!(smooth.image_smoothing_enabled());
        assert!(smooth.draw_image(&src, (0.0, 0.0, 2.0, 1.0), (0.0, 0.0, 8.0, 1.0)));
        let seam = px(&smooth, 3, 0);
        assert!(seam[0] > 0 && seam[0] < 255, "blended seam {seam:?}");
        assert_eq!(px(&smooth, 0, 0)[0], 0);
        assert_eq!(px(&smooth, 7, 0)[0], 255);
        // Disabled: hard nearest-neighbour edge.
        let mut sharp = Canvas2d::new(8, 1).unwrap();
        sharp.set_image_smoothing_enabled(false);
        assert!(sharp.draw_image(&src, (0.0, 0.0, 2.0, 1.0), (0.0, 0.0, 8.0, 1.0)));
        assert_eq!(px(&sharp, 3, 0)[0], 0);
        assert_eq!(px(&sharp, 4, 0)[0], 255);
    }

    #[test]
    fn draw_image_respects_alpha_and_composite() {
        let src = DecodedImage {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        };
        let mut c = Canvas2d::new(4, 4).unwrap();
        c.set_global_alpha(0.5);
        assert!(c.draw_image(&src, (0.0, 0.0, 1.0, 1.0), (0.0, 0.0, 4.0, 4.0)));
        assert_eq!(px(&c, 2, 2), [255, 0, 0, 128]);
        // destination-out image erases.
        c.set_global_alpha(1.0);
        c.set_composite_operation_text("destination-out");
        assert!(c.draw_image(&src, (0.0, 0.0, 1.0, 1.0), (0.0, 0.0, 2.0, 4.0)));
        assert_eq!(px(&c, 1, 2)[3], 0, "erased by image");
        assert_eq!(px(&c, 3, 2)[3], 128, "outside image kept");
    }

    #[test]
    fn stage5a_state_save_restore_round_trip() {
        let mut c = Canvas2d::new(10, 10).unwrap();
        c.set_global_alpha(0.5);
        c.set_composite_operation_text("multiply");
        c.set_shadow_color([0, 0, 0, 255]);
        c.set_shadow_blur(4.0);
        c.set_line_dash(vec![3.0, 2.0]);
        c.set_filter("grayscale(1)");
        c.set_image_smoothing_enabled(false);
        c.save();
        c.set_global_alpha(1.0);
        c.set_composite_operation_text("source-over");
        c.set_shadow_blur(0.0);
        c.set_line_dash(vec![]);
        c.set_filter("none");
        c.set_image_smoothing_enabled(true);
        c.restore();
        assert_eq!(c.global_alpha(), 0.5);
        assert_eq!(c.composite_operation(), CompositeOp::Multiply);
        assert_eq!(c.shadow_blur(), 4.0);
        assert_eq!(c.line_dash(), &[3.0, 2.0]);
        assert_eq!(c.filter(), "grayscale(1)");
        assert!(!c.image_smoothing_enabled());
        // Resize resets the whole state (spec).
        assert!(c.resize(5, 5));
        assert_eq!(c.global_alpha(), 1.0);
        assert_eq!(c.composite_operation(), CompositeOp::SourceOver);
        assert_eq!(c.filter(), "none");
        assert!(c.line_dash().is_empty());
    }

    #[test]
    fn stage3_canvas_font_parsing_and_measure() {
        let parsed = parse_canvas_font("italic 700 32px 'No Such', monospace", 10.0);
        assert_eq!(parsed.size, 32.0);
        assert_eq!(parsed.weight, 700);
        assert_eq!(parsed.style, pluto_layout::FontStyle::Italic);
        assert!(parsed.family.contains("monospace"));
        let text = "WiiilllmmmWW";
        let mut c = Canvas2d::new(400, 60).unwrap();
        c.set_font("32px sans-serif");
        let sans = c.measure_text(text);
        c.set_font("32px serif");
        let serif = c.measure_text(text);
        c.set_font("32px monospace");
        let mono = c.measure_text(text);
        c.set_font("bold 32px sans-serif");
        let bold = c.measure_text(text);
        c.set_font("32px 'Liberation Sans'");
        let liberation = c.measure_text(text);
        c.set_font("italic 32px 'Liberation Sans'");
        let italic = c.measure_text(text);
        assert!((serif - sans).abs() > 1.0, "serif {serif} sans {sans}");
        assert!((mono - sans).abs() > 1.0, "mono {mono} sans {sans}");
        assert!(bold > sans + 0.5, "bold {bold} sans {sans}");
        assert!((italic - liberation).abs() > 0.1, "italic {italic} liberation {liberation}");
        // Save/restore carries the parsed font.
        c.set_font("20px monospace");
        c.save();
        c.set_font("20px sans-serif");
        c.restore();
        assert_eq!(c.parsed_font().family, "monospace");
        // Real metrics exist for the resolved face.
        let metrics = canvas_font_metrics(c.parsed_font()).expect("metrics");
        assert!(metrics.ascent > 5.0 && metrics.descent > 1.0);
        assert!(metrics.normal_line_height >= metrics.ascent + metrics.descent - 0.5);
    }
}

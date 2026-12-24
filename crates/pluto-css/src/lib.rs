//! Parsing & cascade (layer 3): CSS parser.
//!
//! M2 scope: complex selectors (combinators, attribute selectors,
//! structural/link/dynamic/logical pseudo-classes, pseudo-elements),
//! specificity, cascade data (origin / `!important` / layers / source
//! order), conditional group rules (`@media` / `@supports`), `@import`,
//! `@font-face`, `@layer`, `@keyframes` (structured steps), and a real UA
//! stylesheet ([`UA_CSS`]) parsed by this same parser.
//!
//! The parser is fault-tolerant per CSS Syntax L3: a bad declaration is
//! dropped to the next `;`, a bad selector drops the whole rule (one
//! invalid complex selector invalidates the whole selector list), an
//! unknown at-rule is skipped to `;` or its balanced `}`, and an
//! unclosed block is closed at EOF. Everything skipped is recorded in
//! [`Stylesheet::errors`] with a byte offset where cheap.
//!
//! Matching note: [`Selector::matches`] only answers for compound-only
//! selectors against a bare `(tag, id, classes)` triple. Anything
//! needing tree context (combinators, structural/dynamic pseudo-classes,
//! attribute selectors, `:has()`) returns `false` here; the real
//! right-to-left matcher lives in `pluto-layout` (wave 2) and consumes
//! [`Selector::compounds`] / [`Selector::combinators`] directly.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// A parsed CSS value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A bare keyword: `block`, `none`, `auto`, `flex`, ...
    Keyword(String),
    /// A `px` length (bare `0` counts as `Length(0.0)`).
    Length(f32),
    /// A `%` value.
    Percentage(f32),
    /// An `em` length, resolved against the element's own computed
    /// font size at style time.
    Em(f32),
    /// A `rem` length, resolved against the root element's font size.
    Rem(f32),
    /// A `vh` length, resolved against the viewport height at layout
    /// time (a *used* value, not a computed one).
    Vh(f32),
    /// A `vw` length, resolved against the viewport width at layout time.
    Vw(f32),
    /// An RGB color, alpha always opaque.
    Color(u8, u8, u8),
    /// An RGBA color (`rgba()` / `hsla()` / 4- and 8-digit hex). The
    /// alpha channel is preserved here; consumers that cannot paint
    /// alpha yet should use the RGB channels and note the drop.
    ColorA(u8, u8, u8, f32),
    /// `rgb(var(--name))` / `rgba(var(--name), a)` — a color whose
    /// channels come from a custom property holding an `r, g, b`
    /// triplet (Facebook's standard palette shape:
    /// `--web-always-white: 255, 255, 255`). It cannot be a plain
    /// `Var`: the var's value is a triplet, not a single value.
    /// Resolved in `resolve_vars` (layout) to `Color`/`ColorA`;
    /// when the var is undefined and there is no fallback the
    /// declaration is dropped, like a bare `var()`. The fallback
    /// is the raw triplet text (`rgb(var(--x, 1, 2, 3))`),
    /// parsed at resolve time.
    ColorVar {
        name: String,
        alpha: f32,
        fallback: Option<String>,
    },
    /// `border-radius: 1-4 lengths` (elliptical `/` radii are dropped).
    BorderRadius(BorderRadius),
    /// `clip-path: inset(...)` (record 99 — the dominant
    /// real-world form: Facebook's `clip-path` uses are
    /// overwhelmingly `inset()`) plus `polygon()` / `circle()` /
    /// `ellipse()` / `path()` (record 113). `none` clears it.
    /// `url()` / `var()` / `calc()`-bearing values are not
    /// modelled and stay `Raw` (the declaration is dropped).
    ClipPath(ClipPath),
    /// One `border-top-left-radius` / `border-start-start-radius`
    /// (etc.) corner: a single length. The corner it lands on is
    /// resolved at apply time (logical corners against the
    /// element's `direction`).
    BorderCorner(CssLength),
    /// `box-shadow: <shadow>, ...` (`none` is the empty list).
    BoxShadow(Vec<BoxShadow>),
    /// `backdrop-filter: <filter-function-list>` (`none` is the
    /// empty list) — Record 112: parsed and stored so
    /// `getComputedStyle` reports it; painting it needs a
    /// backdrop capture pass in the renderer (render the page
    /// behind the element, blur it, composite) that does not
    /// exist yet, so nothing paints this round.
    BackdropFilter(Vec<FilterFunction>),
    /// `border: <width> <style> <color>` — the full shorthand
    /// (missing width is `medium`, missing style is `none`,
    /// missing color is current color).
    Border(Border),
    /// `border-width: <1-4 widths>` (thin/medium/thick included).
    BorderWidths([CssLength; 4]),
    /// `border-style: <1-4 styles>` expanded top/right/bottom/left.
    /// (`column-rule-style` reuses this and takes the top slot —
    /// a rule has one style; a differing list is invalid there
    /// but the first value is the honest fallback.)
    BorderStyle([BorderStyle; 4]),
    /// `border-color: <1-4 colors>` expanded per side (`None` =
    /// current color on that side).
    BorderColor([Option<(u8, u8, u8, f32)>; 4]),
    /// `border-top|right|bottom|left: <width> <style> <color>` —
    /// one side's parts. `width`/`style` are `None` when not
    /// given (keeps the current value); `color` is `None` when
    /// not given, `Some(None)` for an explicit `currentcolor`.
    BorderSide {
        side: usize,
        width: Option<CssLength>,
        style: Option<BorderStyle>,
        color: Option<Option<(u8, u8, u8, f32)>>,
    },
    /// `border-inline-start|end` / `border-block-start|end`:
    /// `<width> <style> <color>` — one LOGICAL side's parts.
    /// The physical side is resolved at apply time against the
    /// element's `direction` (record 97: the CSS parser does
    /// not know the direction, so it cannot be a `BorderSide`
    /// yet). Same `None` conventions as `BorderSide`.
    BorderLogicalSide {
        inline: bool,
        start: bool,
        width: Option<CssLength>,
        style: Option<BorderStyle>,
        color: Option<Option<(u8, u8, u8, f32)>>,
    },
    /// `url(...)` — a resource reference, unquoted (Stage 11 Rec 3:
    /// `background-image`). The URL is stored verbatim at parse
    /// time; the sheet merge (record 123) rewrites relative URLs
    /// against the sheet's own URL before the rules reach the
    /// cascade, so by the time a consumer reads one it is
    /// absolute (fragment-only `#id` references are never
    /// rewritten). Inline `style="..."` URLs never pass the merge
    /// and stay relative — their resolution against the document
    /// base is the caller's job.
    Url(String),
    /// A time duration in seconds (`0.3s` / `300ms`). Negative
    /// durations are invalid and stay `Raw`.
    Time(f32),
    /// An angle in degrees (`45deg` / `0.5turn` / `1rad`).
    Angle(f32),
    /// A `transform` function list (`none` is the empty list).
    Transform(TransformList),
    /// A parsed `transition` shorthand / longhand list.
    Transitions(Vec<Transition>),
    /// A parsed `animation` shorthand / longhand list.
    Animations(Vec<Animation>),
    /// `var(--name)` / `var(--name, <fallback>)`. Resolved at
    /// style time by the layout pass, not here.
    Var {
        name: String,
        fallback: Option<Box<Value>>,
    },
    /// `calc(...)`.
    Calc(CalcExpr),
    /// `clamp(min, val, max)`.
    Clamp {
        min: Box<CalcExpr>,
        val: Box<CalcExpr>,
        max: Box<CalcExpr>,
    },
    /// `color-mix(in <space>, <color> [<pct>], <color> [<pct>])`
    /// (record 104 — Facebook uses it 67 times, all `in srgb`,
    /// almost always `var(--x) N%, transparent`). The colors are
    /// stored as parsed [`Value`]s so `var()` inside resolves at
    /// cascade time in `resolve_vars` (layout) to a plain
    /// `Color`/`ColorA`; percentages default to 50/50 and
    /// normalize to sum 100%. Supported spaces: `srgb`,
    /// `srgb-linear`, `hsl`, `hwb` (the hue method rides `hue`,
    /// default `Shorter`); any other space fails the parse and
    /// the declaration falls back to `Raw`. A color that does not
    /// resolve to an RGBA color at cascade time drops the
    /// declaration, like a bare `var()`.
    ColorMix {
        space: ColorMixSpace,
        hue: HueMethod,
        c1: Box<Value>,
        p1: Option<f32>,
        c2: Box<Value>,
        p2: Option<f32>,
    },
    /// A CSS system color (`Canvas`, `CanvasText`, `LinkText`,
    /// … — CSS Color 4, record 114). Stored typed, resolved at
    /// cascade time against the document theme by
    /// [`system_color_rgb`]: Pluto is dark-first, so the dark
    /// mapping is its shell palette (base `#2E2E2E`, white text,
    /// accent `#3E88FF`); the light mapping is the classic web
    /// palette. A system color inside a `color-mix()` or a
    /// gradient stop resolves through the same cascade path.
    SystemColor(SystemColor),
    /// A CSS gradient (`linear-gradient()` / `radial-gradient()`),
    /// parsed to stops + geometry (Stage 15, M7 Phase 2, Rec 7).
    /// Stop offsets are resolved 0..=1 at parse time (missing
    /// offsets are distributed evenly, per CSS); `px` stop offsets
    /// are not supported and fail the parse (the value falls back
    /// to `Raw`). Shared by CSS `background-image` and, through
    /// the paint layer, SVG `<linearGradient>` /
    /// `<radialGradient>` (whose own defs live in pluto-paint and
    /// convert to this type).
    Gradient(Gradient),
    /// Anything not modelled yet (font stacks, ...), kept verbatim.
    Raw(String),
}

impl Value {
    /// Rewrite every relative `url(...)` this value carries through
    /// `resolve` (record 123) — see [`rewrite_css_urls`]. A typed
    /// [`Value::Url`] is resolved directly (fragment-only `#id`
    /// references are left alone, like the raw rewriter); a
    /// [`Value::Raw`] is rewritten in place; `var()` fallbacks,
    /// `color-mix()` operands, and gradient stop colors are
    /// walked recursively. Absolute and `data:` URLs pass through
    /// unchanged — the resolver decides.
    pub fn resolve_urls(&mut self, resolve: &dyn Fn(&str) -> String) {
        match self {
            Value::Url(url) => {
                if !url.is_empty() && !url.starts_with('#') {
                    *url = resolve(url);
                }
            }
            Value::Raw(raw) => {
                let rewritten = rewrite_css_urls(raw, resolve);
                *raw = rewritten;
            }
            Value::Var {
                fallback: Some(fb), ..
            } => {
                fb.resolve_urls(resolve);
            }
            Value::ColorMix { c1, c2, .. } => {
                c1.resolve_urls(resolve);
                c2.resolve_urls(resolve);
            }
            Value::Gradient(g) => {
                for stop in &mut g.stops {
                    stop.color.resolve_urls(resolve);
                }
            }
            _ => {}
        }
    }
}

/// One gradient color stop: `offset` is a fraction along the
/// gradient line / radius (0..=1, resolved at parse time), `color`
/// is the stop color as a parsed [`Value`] (record 114) —
/// usually a concrete `Color` / `ColorA`, but a `color-mix()`,
/// `var()`, `currentcolor`, or system color survives here until
/// cascade time, where `resolve_vars` resolves it to a concrete
/// color (or drops the declaration). Paint reads stops through
/// [`Gradient::color_at`], which resolves the stored value.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientStop {
    pub offset: f32,
    pub color: Value,
}

/// The shape of a radial gradient.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialShape {
    Circle,
    Ellipse,
}

/// The sizing keyword of a radial gradient (default
/// `FarthestCorner`, per CSS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialExtent {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

/// A parsed gradient: its geometry plus its stops.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    pub kind: GradientKind,
    pub stops: Vec<GradientStop>,
}

/// The geometry of a gradient. A linear gradient's angle is in
/// degrees, clockwise from "to top" (0deg = to top, 90deg = to
/// right, 180deg = to bottom — the CSS default). A radial
/// gradient's center is fractions of the box (0.5, 0.5 = center);
/// its radii are derived from `shape` + `extent` against the box
/// at paint time, so the value stays box-independent.
#[derive(Debug, Clone, PartialEq)]
pub enum GradientKind {
    Linear { angle_deg: f32 },
    Radial {
        center: (f32, f32),
        shape: RadialShape,
        extent: RadialExtent,
    },
}

/// The interpolation color space of a `color-mix()` (record
/// 104). Only the four spaces below are supported; `lab` /
/// `lch` / `oklab` / `oklch` / `xyz` fail the parse (the
/// declaration falls back to `Raw`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMixSpace {
    Srgb,
    SrgbLinear,
    Hsl,
    Hwb,
}

/// How the hue channel interpolates in an `hsl` / `hwb`
/// `color-mix()` (CSS Color 5). `Shorter` is the default when no
/// method is written (`in hsl` == `in hsl shorter hue`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
    Specified,
}

/// One `backdrop-filter` / `filter` function (Record 112).
/// Factors are plain multipliers (`brightness(150%)` → 1.5;
/// `grayscale(50%)` → 0.5); angles are degrees. `drop-shadow()`
/// is deliberately NOT modelled — it needs shadow geometry the
/// filter pipeline has no use for yet, so a value containing it
/// fails the parse and falls back to `Raw`.
/// Record 115: serialisable — the variant rides
/// [`DisplayItem::BackdropFilter`] across the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FilterFunction {
    /// `blur(<length>)` — the radius; negative is invalid.
    Blur(CssLength),
    /// `brightness(<number> | <percentage>)`.
    Brightness(f32),
    /// `contrast(<number> | <percentage>)`.
    Contrast(f32),
    /// `grayscale(<number> | <percentage>)`.
    Grayscale(f32),
    /// `hue-rotate(<angle>)`.
    HueRotate(f32),
    /// `invert(<number> | <percentage>)`.
    Invert(f32),
    /// `opacity(<number> | <percentage>)`.
    Opacity(f32),
    /// `saturate(<number> | <percentage>)`.
    Saturate(f32),
    /// `sepia(<number> | <percentage>)`.
    Sepia(f32),
}

impl FilterFunction {
    /// Serialize back to CSS (`blur(5px)`, `brightness(1.5)`).
    /// Factors print as numbers (a `150%` input normalizes to
    /// `1.5` at parse time); lengths print in their own unit.
    pub fn to_css(&self) -> String {
        match self {
            FilterFunction::Blur(l) => format!("blur({l})"),
            FilterFunction::Brightness(v) => format!("brightness({v})"),
            FilterFunction::Contrast(v) => format!("contrast({v})"),
            FilterFunction::Grayscale(v) => format!("grayscale({v})"),
            FilterFunction::HueRotate(v) => format!("hue-rotate({v}deg)"),
            FilterFunction::Invert(v) => format!("invert({v})"),
            FilterFunction::Opacity(v) => format!("opacity({v})"),
            FilterFunction::Saturate(v) => format!("saturate({v})"),
            FilterFunction::Sepia(v) => format!("sepia({v})"),
        }
    }
}

impl Gradient {
    /// The colour at `t` (0..=1 along the gradient line / radius),
    /// as premultiplied-by-nothing RGBA floats. Stops are clamped
    /// to the ends outside 0..=1; between stops the colour
    /// interpolates linearly (per channel, alpha included). Pure.
    pub fn color_at(&self, t: f32) -> [f32; 4] {
        let t = t.clamp(0.0, 1.0);
        if self.stops.is_empty() {
            return [0.0, 0.0, 0.0, 0.0];
        }
        if self.stops.len() == 1 || t <= self.stops[0].offset {
            return stop_rgba(&self.stops[0]);
        }
        let last = self.stops.len() - 1;
        if t >= self.stops[last].offset {
            return stop_rgba(&self.stops[last]);
        }
        for w in self.stops.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            if t >= a.offset && t <= b.offset {
                let span = (b.offset - a.offset).max(f32::EPSILON);
                let f = (t - a.offset) / span;
                let ca = stop_rgba(a);
                let cb = stop_rgba(b);
                return [
                    ca[0] + (cb[0] - ca[0]) * f,
                    ca[1] + (cb[1] - ca[1]) * f,
                    ca[2] + (cb[2] - ca[2]) * f,
                    ca[3] + (cb[3] - ca[3]) * f,
                ];
            }
        }
        stop_rgba(&self.stops[last])
    }

    /// The parameter `t` of a point `p` on a linear gradient over
    /// the box `[x, y, w, h]`: the projection of `p` onto the
    /// gradient axis (the line through the box center at
    /// `angle_deg`, from the "start" corner to the "end" corner),
    /// normalised so the axis spans 0..=1 across the box. Pure.
    /// For a radial gradient this is meaningless — use
    /// [`Gradient::radial_t`] instead.
    pub fn linear_t(&self, p: (f32, f32), rect: (f32, f32, f32, f32)) -> f32 {
        let GradientKind::Linear { angle_deg } = self.kind else {
            return 0.0;
        };
        let (x, y, w, h) = rect;
        let rad = angle_deg.to_radians();
        // CSS angles are clockwise from "to top": the axis
        // direction is (sin, -cos).
        let dx = rad.sin();
        let dy = -rad.cos();
        let cx = x + w / 2.0;
        let cy = y + h / 2.0;
        // Half the axis length across the box: the projection of
        // the half-diagonal onto the axis.
        let half = (w * dx.abs() + h * dy.abs()) / 2.0;
        if half <= 0.0 {
            return 0.0;
        }
        ((p.0 - cx) * dx + (p.1 - cy) * dy) / (2.0 * half) + 0.5
    }

    /// The parameter `t` of a point `p` on a radial gradient over
    /// the box `[x, y, w, h]`: the distance from the center,
    /// normalised by the radius in `p`'s direction (elliptical
    /// when the shape is an ellipse). Pure.
    pub fn radial_t(&self, p: (f32, f32), rect: (f32, f32, f32, f32)) -> f32 {
        let GradientKind::Radial {
            center,
            shape,
            extent,
        } = self.kind
        else {
            return 0.0;
        };
        let (x, y, w, h) = rect;
        let cx = x + center.0 * w;
        let cy = y + center.1 * h;
        let (rx, ry) = radial_radii(shape, extent, center, w, h);
        if rx <= 0.0 || ry <= 0.0 {
            return 0.0;
        }
        let dx = (p.0 - cx) / rx;
        let dy = (p.1 - cy) / ry;
        (dx * dx + dy * dy).sqrt()
    }
}

/// A gradient stop's color as linear-light RGBA (record 114):
/// the stored [`Value`] resolved through [`value_to_rgba`].
/// Stops that survive to paint unresolved (a `var()` / mix that
/// cascade time failed to resolve — a caller bug, since an
/// unresolvable stop drops the declaration) paint transparent
/// rather than crashing the renderer.
fn stop_rgba(stop: &GradientStop) -> [f32; 4] {
    match value_to_rgba(&stop.color) {
        Some((r, g, b, a)) => [r, g, b, a],
        None => [0.0, 0.0, 0.0, 0.0],
    }
}

/// The (rx, ry) radii of a radial gradient over a `w`×`h` box
/// with center `center` (fractions of the box), from its shape +
/// extent keyword. Pure. Follows CSS Images 4: the circle radius
/// is the distance to the relevant side/corner; an ellipse through
/// a corner has radii `sqrt(2)` × the corner's axis distances.
pub fn radial_radii(
    shape: RadialShape,
    extent: RadialExtent,
    center: (f32, f32),
    w: f32,
    h: f32,
) -> (f32, f32) {
    let cx = center.0 * w;
    let cy = center.1 * h;
    // Distances from the center to each side.
    let (left, right, top, bottom) = (cx, w - cx, cy, h - cy);
    // Distances from the center to each corner (axis components).
    let corners = [
        (left, top),
        (right, top),
        (left, bottom),
        (right, bottom),
    ];
    let corner_dist = |dx: f32, dy: f32| (dx * dx + dy * dy).sqrt();
    match shape {
        RadialShape::Circle => {
            let r = match extent {
                RadialExtent::ClosestSide => left.min(right).min(top).min(bottom),
                RadialExtent::FarthestSide => left.max(right).max(top).max(bottom),
                RadialExtent::ClosestCorner => corners
                    .iter()
                    .map(|&(dx, dy)| corner_dist(dx, dy))
                    .fold(f32::INFINITY, f32::min),
                RadialExtent::FarthestCorner => corners
                    .iter()
                    .map(|&(dx, dy)| corner_dist(dx, dy))
                    .fold(0.0f32, f32::max),
            };
            (r, r)
        }
        RadialShape::Ellipse => {
            let (rx, ry) = match extent {
                RadialExtent::ClosestSide => (left.min(right), top.min(bottom)),
                RadialExtent::FarthestSide => (left.max(right), top.max(bottom)),
                RadialExtent::ClosestCorner | RadialExtent::FarthestCorner => {
                    let pick = if extent == RadialExtent::ClosestCorner {
                        corners
                            .iter()
                            .min_by(|a, b| {
                                corner_dist(a.0, a.1)
                                    .partial_cmp(&corner_dist(b.0, b.1))
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            })
                            .copied()
                            .unwrap_or((left, top))
                    } else {
                        corners
                            .iter()
                            .max_by(|a, b| {
                                corner_dist(a.0, a.1)
                                    .partial_cmp(&corner_dist(b.0, b.1))
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            })
                            .copied()
                            .unwrap_or((left, top))
                    };
                    // The ellipse through the corner, radii
                    // proportional to the corner's axis distances:
                    // (dx/rx)^2 + (dy/ry)^2 = 1 with rx = dx*s,
                    // ry = dy*s gives s = sqrt(2).
                    let s = std::f32::consts::SQRT_2;
                    (pick.0 * s, pick.1 * s)
                }
            };
            (rx, ry)
        }
    }
}

/// Light/dark colour-scheme theme, for `prefers-color-scheme`
/// media evaluation (M6 Rec 12). The shell owns the theme signal;
/// the layout entry points default to [`Theme::Light`] until it is
/// threaded through (a later phase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

/// An angle in degrees.
pub type Angle = f32;

/// A 2D affine transform, row-major `matrix(a, b, c, d, e, f)`:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`. One shared type
/// for the value model (pluto-css), the layout model
/// (pluto-layout) and — later — the display list (pluto-paint).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine {
    /// The identity transform.
    pub fn identity() -> Self {
        Affine {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// A translation by `(x, y)`.
    pub fn translate(x: f32, y: f32) -> Self {
        Affine {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: x,
            f: y,
        }
    }

    /// A scale by `(sx, sy)`.
    pub fn scale(sx: f32, sy: f32) -> Self {
        Affine {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    /// A rotation by `degrees` (clockwise, CSS convention).
    pub fn rotate(degrees: f32) -> Self {
        let r = degrees.to_radians();
        let (s, c) = r.sin_cos();
        Affine {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    /// A skew along the x axis by `degrees`.
    pub fn skew_x(degrees: f32) -> Self {
        Affine {
            a: 1.0,
            b: 0.0,
            c: degrees.to_radians().tan(),
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// A skew along the y axis by `degrees`.
    pub fn skew_y(degrees: f32) -> Self {
        Affine {
            a: 1.0,
            b: degrees.to_radians().tan(),
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Compose: `self.then(other)` applies `self` first, then
    /// `other` (the matrix product `other * self`).
    pub fn then(self, other: Affine) -> Self {
        Affine {
            a: other.a * self.a + other.c * self.b,
            b: other.b * self.a + other.d * self.b,
            c: other.a * self.c + other.c * self.d,
            d: other.b * self.c + other.d * self.d,
            e: other.a * self.e + other.c * self.f + other.e,
            f: other.b * self.e + other.d * self.f + other.f,
        }
    }

    /// Apply the transform to a point.
    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// The inverse transform, or `None` when the matrix is
    /// singular (determinant ~0).
    pub fn invert(self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        Some(Affine {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }
}

/// A 4×4 transform matrix, stored **column-major** exactly as
/// `matrix3d()` / `DOMMatrix` serialize it: `m[col * 4 + row]`,
/// so `m[0..4]` is the first column `(a, b, 0, 0)` of a 2D
/// matrix and the translation lives at `m[12..15]`. Points are
/// column vectors: `p' = M * p`, composition `A.mul(B)` is the
/// matrix product `A * B` (B applies to the point first).
///
/// Record 181 (CSS Transforms 2, 2D projection): Pluto paints and
/// hit-tests through the 2D [`Affine`] display list, so a 3D
/// transform is composed in full 4×4 here and then projected —
/// perspective divide `x/w, y/w` with `w = 1 - z/d` under a
/// `perspective()` / `perspective` property, plain orthographic
/// (z dropped) without one. The projection is linearized at the
/// transform origin (see [`Mat4::project_to_affine`]), which is
/// exact whenever `w` is constant over the element plane
/// (translateZ/scale3d/rotateZ, and any 3D transform without
/// perspective) and a tangent approximation for the genuinely
/// projective case (perspective + rotateX/rotateY), where the
/// true image is a trapezoid no affine can represent.
/// `transform-style: preserve-3d` is accepted but flattened the
/// same way — there is no true 3D rendering context, no z-order
/// sorting of intersecting planes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Mat4 {
    pub m: [f32; 16],
}

impl Mat4 {
    pub fn identity() -> Self {
        let mut m = [0.0f32; 16];
        m[0] = 1.0;
        m[5] = 1.0;
        m[10] = 1.0;
        m[15] = 1.0;
        Mat4 { m }
    }

    /// Build from row-major rows (the readable form at call
    /// sites); storage stays column-major.
    pub fn from_rows(rows: [[f32; 4]; 4]) -> Self {
        let mut m = [0.0f32; 16];
        for (r, row) in rows.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                m[c * 4 + r] = *v;
            }
        }
        Mat4 { m }
    }

    pub fn translate(x: f32, y: f32, z: f32) -> Self {
        Self::from_rows([
            [1.0, 0.0, 0.0, x],
            [0.0, 1.0, 0.0, y],
            [0.0, 0.0, 1.0, z],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    pub fn scale(x: f32, y: f32, z: f32) -> Self {
        Self::from_rows([
            [x, 0.0, 0.0, 0.0],
            [0.0, y, 0.0, 0.0],
            [0.0, 0.0, z, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    /// `perspective(d)`: `w' = 1 - z/d`. `d <= 0` is invalid in
    /// CSS and never reaches here from the parser; a non-positive
    /// or non-finite `d` degrades to identity rather than
    /// poisoning the matrix with infinities.
    pub fn perspective(d: f32) -> Self {
        if !(d > 0.0) || !d.is_finite() {
            return Self::identity();
        }
        Self::from_rows([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, -1.0 / d, 1.0],
        ])
    }

    /// Rotation about an arbitrary axis (Rodrigues), angle in
    /// degrees. A zero axis is the identity (per spec the
    /// function is still valid).
    pub fn rotate_axis(x: f32, y: f32, z: f32, degrees: f32) -> Self {
        let len = (x * x + y * y + z * z).sqrt();
        if len < 1e-12 || !len.is_finite() {
            return Self::identity();
        }
        let (x, y, z) = (x / len, y / len, z / len);
        let r = degrees.to_radians();
        let (s, c) = r.sin_cos();
        let t = 1.0 - c;
        Self::from_rows([
            [
                t * x * x + c,
                t * x * y - s * z,
                t * x * z + s * y,
                0.0,
            ],
            [
                t * x * y + s * z,
                t * y * y + c,
                t * y * z - s * x,
                0.0,
            ],
            [
                t * x * z - s * y,
                t * y * z + s * x,
                t * z * z + c,
                0.0,
            ],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    /// Matrix product `self * other` (`other` applies first).
    pub fn mul(self, other: Mat4) -> Self {
        let mut m = [0.0f32; 16];
        for c in 0..4 {
            for r in 0..4 {
                let mut sum = 0.0;
                for k in 0..4 {
                    sum += self.m[k * 4 + r] * other.m[c * 4 + k];
                }
                m[c * 4 + r] = sum;
            }
        }
        Mat4 { m }
    }

    /// Apply to a point, returning homogeneous `(x, y, z, w)`.
    pub fn apply(self, x: f32, y: f32, z: f32) -> (f32, f32, f32, f32) {
        let m = &self.m;
        (
            m[0] * x + m[4] * y + m[8] * z + m[12],
            m[1] * x + m[5] * y + m[9] * z + m[13],
            m[2] * x + m[6] * y + m[10] * z + m[14],
            m[3] * x + m[7] * y + m[11] * z + m[15],
        )
    }

    /// Apply and perspective-divide: `(x/w, y/w)`. A point on
    /// the viewer plane (`w ~ 0`) falls back to the
    /// orthographic `(x, y)` instead of infinities.
    pub fn project_point(self, x: f32, y: f32) -> (f32, f32) {
        let (px, py, _pz, w) = self.apply(x, y, 0.0);
        if w.abs() < 1e-9 {
            (px, py)
        } else {
            (px / w, py / w)
        }
    }

    /// True when the matrix is a plain 2D affine (the
    /// `matrix()` serialization case): no z coupling, no
    /// perspective row.
    pub fn is_2d(self) -> bool {
        let eps = 1e-6;
        self.m[2].abs() < eps
            && self.m[3].abs() < eps
            && self.m[6].abs() < eps
            && self.m[7].abs() < eps
            && self.m[8].abs() < eps
            && self.m[9].abs() < eps
            && (self.m[10] - 1.0).abs() < eps
            && self.m[11].abs() < eps
            && self.m[14].abs() < eps
            && (self.m[15] - 1.0).abs() < eps
    }

    /// The z component of the transformed plane normal, for
    /// `backface-visibility`: negative means the element plane
    /// faces away from the viewer, ~0 edge-on/singular. The
    /// normal transforms by the inverse-transpose, whose z
    /// component is `C33 / det` (C33 = the 2×2 minor) — using it
    /// (not the projected determinant, and not the raw cross
    /// product, which a mirror also flips) keeps a front-facing
    /// mirror (`scaleX(-1)`) visible, as the spec requires,
    /// while `rotateY(180deg)` faces away.
    pub fn normal_z(self) -> f32 {
        let m = &self.m;
        let c33 = m[0] * m[5] - m[1] * m[4];
        // det of the linear 3×3 (columns are e_x/e_y/e_z images).
        let det = m[0] * (m[5] * m[10] - m[6] * m[9])
            - m[4] * (m[1] * m[10] - m[2] * m[9])
            + m[8] * (m[1] * m[6] - m[2] * m[5]);
        if det.abs() < 1e-12 {
            0.0
        } else {
            c33 / det
        }
    }

    /// Project to the 2D affine paint/hit-testing consume,
    /// linearized at `at` (the transform origin, in the same
    /// local coordinates the affine will be applied to): the
    /// affine matches the projected point at `at` and the
    /// Jacobian of the perspective divide there. Exact when `w`
    /// is constant over the plane; a tangent approximation for
    /// perspective + rotateX/rotateY (true image: a trapezoid).
    pub fn project_to_affine(self, at: (f32, f32)) -> Affine {
        let m = &self.m;
        let (x, y, _z, w) = self.apply(at.0, at.1, 0.0);
        if w.abs() < 1e-9 || !w.is_finite() {
            // On the viewer plane: orthographic fallback, never
            // infinities into the display list.
            return Affine {
                a: m[0],
                b: m[1],
                c: m[4],
                d: m[5],
                e: m[12],
                f: m[13],
            };
        }
        let (fx, fy) = (x / w, y / w);
        // d(X/W) = (dX·W − X·dW) / W² per input axis.
        let inv_w2 = 1.0 / (w * w);
        let a = (m[0] * w - x * m[3]) * inv_w2;
        let b = (m[1] * w - y * m[3]) * inv_w2;
        let c = (m[4] * w - x * m[7]) * inv_w2;
        let d = (m[5] * w - y * m[7]) * inv_w2;
        Affine {
            a,
            b,
            c,
            d,
            e: fx - (a * at.0 + c * at.1),
            f: fy - (b * at.0 + d * at.1),
        }
    }

    /// Computed-style serialization: `matrix(...)` for a 2D
    /// matrix, `matrix3d(...)` (column-major, 16 values)
    /// otherwise. Near-zero noise from trig (`cos(90deg)` =
    /// 6e-8) prints as `0`, like browsers.
    pub fn to_css(self) -> String {
        fn num(v: f32) -> String {
            let v = if v.abs() < 1e-6 { 0.0 } else { v };
            // Avoid "-0".
            let v = if v == 0.0 { 0.0 } else { v };
            format!("{v}")
        }
        if self.is_2d() {
            format!(
                "matrix({}, {}, {}, {}, {}, {})",
                num(self.m[0]),
                num(self.m[1]),
                num(self.m[4]),
                num(self.m[5]),
                num(self.m[12]),
                num(self.m[13])
            )
        } else {
            let parts: Vec<String> = self.m.iter().map(|v| num(*v)).collect();
            format!("matrix3d({})", parts.join(", "))
        }
    }
}

/// One `transform` function. Lengths are [`CssLength`] (the
/// pluto-css length type — layout's `Dim` is the same shape one
/// crate up); angles are degrees. The 3D variants (record 181)
/// compose through [`Mat4`] and project to 2D for paint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TransformFunction {
    Translate(CssLength, CssLength),
    TranslateX(CssLength),
    TranslateY(CssLength),
    Translate3d(CssLength, CssLength, CssLength),
    TranslateZ(CssLength),
    Scale(f32, f32),
    ScaleX(f32),
    ScaleY(f32),
    Scale3d(f32, f32, f32),
    ScaleZ(f32),
    Rotate(Angle),
    RotateX(Angle),
    RotateY(Angle),
    RotateZ(Angle),
    /// Axis `(x, y, z)` (not necessarily normalized) + angle.
    Rotate3d(f32, f32, f32, Angle),
    SkewX(Angle),
    SkewY(Angle),
    Matrix([f32; 6]),
    /// Column-major 16 values, as authored.
    Matrix3d([f32; 16]),
    /// `perspective(<length>)` — a positive length.
    Perspective(CssLength),
    /// `perspective(none)` — valid, the identity.
    PerspectiveNone,
}

/// A `transform` value: the function list, in author order
/// (`none` is the empty list). Serializable (via
/// [`TransformFunction`]) so it can ride a computed style or a
/// display item.
pub type TransformList = Vec<TransformFunction>;

impl TransformFunction {
    /// True for functions that can take the element out of the
    /// 2D plane (used for diagnostics; computed serialization
    /// keys off the composed matrix, so `translate3d(x, y, 0)`
    /// still serializes as `matrix(...)`).
    pub fn is_3d(&self) -> bool {
        matches!(
            self,
            TransformFunction::Translate3d(..)
                | TransformFunction::TranslateZ(_)
                | TransformFunction::Scale3d(..)
                | TransformFunction::ScaleZ(_)
                | TransformFunction::RotateX(_)
                | TransformFunction::RotateY(_)
                | TransformFunction::Rotate3d(..)
                | TransformFunction::Matrix3d(_)
                | TransformFunction::Perspective(_)
                | TransformFunction::PerspectiveNone
        )
    }

    /// The 4×4 matrix for one function. Percentage translates
    /// resolve against `basis` (`(width, height)` of the border
    /// box; z percentages are invalid CSS and never stored);
    /// `em`/`rem` against the font sizes, `vh`/`vw` against the
    /// viewport.
    pub fn to_mat4(
        &self,
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> Mat4 {
        let len = |l: CssLength, axis_basis: f32| match l {
            CssLength::Px(v) => v,
            CssLength::Percentage(v) => v / 100.0 * axis_basis,
            CssLength::Em(v) => v * font_size,
            CssLength::Rem(v) => v * root_font_size,
            CssLength::Vh(v) => v / 100.0 * viewport.1,
            CssLength::Vw(v) => v / 100.0 * viewport.0,
        };
        match *self {
            TransformFunction::Translate(x, y) => {
                Mat4::translate(len(x, basis.0), len(y, basis.1), 0.0)
            }
            TransformFunction::TranslateX(x) => {
                Mat4::translate(len(x, basis.0), 0.0, 0.0)
            }
            TransformFunction::TranslateY(y) => {
                Mat4::translate(0.0, len(y, basis.1), 0.0)
            }
            TransformFunction::Translate3d(x, y, z) => Mat4::translate(
                len(x, basis.0),
                len(y, basis.1),
                len(z, 0.0),
            ),
            TransformFunction::TranslateZ(z) => {
                Mat4::translate(0.0, 0.0, len(z, 0.0))
            }
            TransformFunction::Scale(sx, sy) => Mat4::scale(sx, sy, 1.0),
            TransformFunction::ScaleX(sx) => Mat4::scale(sx, 1.0, 1.0),
            TransformFunction::ScaleY(sy) => Mat4::scale(1.0, sy, 1.0),
            TransformFunction::Scale3d(sx, sy, sz) => Mat4::scale(sx, sy, sz),
            TransformFunction::ScaleZ(sz) => Mat4::scale(1.0, 1.0, sz),
            TransformFunction::Rotate(a) | TransformFunction::RotateZ(a) => {
                Mat4::rotate_axis(0.0, 0.0, 1.0, a)
            }
            TransformFunction::RotateX(a) => Mat4::rotate_axis(1.0, 0.0, 0.0, a),
            TransformFunction::RotateY(a) => Mat4::rotate_axis(0.0, 1.0, 0.0, a),
            TransformFunction::Rotate3d(x, y, z, a) => Mat4::rotate_axis(x, y, z, a),
            TransformFunction::SkewX(a) => Mat4::from_rows([
                [1.0, a.to_radians().tan(), 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]),
            TransformFunction::SkewY(a) => Mat4::from_rows([
                [1.0, 0.0, 0.0, 0.0],
                [a.to_radians().tan(), 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]),
            TransformFunction::Matrix(m) => Mat4::from_rows([
                [m[0], m[2], 0.0, m[4]],
                [m[1], m[3], 0.0, m[5]],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]),
            TransformFunction::Matrix3d(m) => Mat4 { m },
            TransformFunction::Perspective(d) => Mat4::perspective(len(d, 0.0)),
            TransformFunction::PerspectiveNone => Mat4::identity(),
        }
    }
}

/// Helpers on a transform list.
pub trait TransformListExt {
    /// Compose the functions in author order, wrapped around
    /// `origin`: `T(origin) * M * T(-origin)`. Lengths resolve
    /// with the 16px / zero-basis defaults — percentages and
    /// viewport units resolve to 0; layout's
    /// [`TransformListExt::to_affine_in`] is the resolving form.
    fn to_affine(&self, origin: (f32, f32)) -> Affine;
    /// Like [`TransformListExt::to_affine`], but percentage
    /// translates resolve against `basis` (`(width, height)` of
    /// the border box), `em`/`rem` against the font sizes and
    /// `vh`/`vw` against the viewport.
    fn to_affine_in(
        &self,
        origin: (f32, f32),
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> Affine;
    /// The full 4×4 composition in spec order —
    /// `T(origin) * F1 * F2 * … * Fn * T(-origin)`, so the
    /// leftmost function is outermost (`translate(10px) scale(2)`
    /// scales the element, then translates it by an unscaled
    /// 10px) — with a 3D `transform-origin` (z in px).
    fn to_mat4_in(
        &self,
        origin: (f32, f32, f32),
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> Mat4;
    /// The computed-style serialization (`none`, `matrix(...)`,
    /// or `matrix3d(...)`): the composed matrix *without* the
    /// transform-origin wrap, per CSSOM.
    fn computed_css(
        &self,
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> String;
}

impl TransformListExt for TransformList {
    fn to_affine(&self, origin: (f32, f32)) -> Affine {
        self.to_affine_in(origin, (0.0, 0.0), 16.0, 16.0, (0.0, 0.0))
    }

    fn to_affine_in(
        &self,
        origin: (f32, f32),
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> Affine {
        self.to_mat4_in(
            (origin.0, origin.1, 0.0),
            basis,
            font_size,
            root_font_size,
            viewport,
        )
        .project_to_affine(origin)
    }

    fn to_mat4_in(
        &self,
        origin: (f32, f32, f32),
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> Mat4 {
        // Spec order: M = F1 * F2 * … * Fn (leftmost outermost).
        // Record 181 fix: the old 2D composition applied the
        // functions in the opposite order (`translate(10px)
        // scale(2)` scaled the translation too).
        let mut m = Mat4::identity();
        for f in self {
            m = m.mul(f.to_mat4(basis, font_size, root_font_size, viewport));
        }
        Mat4::translate(origin.0, origin.1, origin.2)
            .mul(m)
            .mul(Mat4::translate(-origin.0, -origin.1, -origin.2))
    }

    fn computed_css(
        &self,
        basis: (f32, f32),
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> String {
        if self.is_empty() {
            return "none".to_string();
        }
        self.to_mat4_in((0.0, 0.0, 0.0), basis, font_size, root_font_size, viewport)
            .to_css()
    }
}

/// Where a `steps()` jump lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPosition {
    Start,
    End,
}

/// A timing function for transitions and animations.
#[derive(Debug, Clone, PartialEq)]
pub enum Easing {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, StepPosition),
}

impl Easing {
    /// Parse a timing-function token: a keyword, `cubic-bezier()`
    /// or `steps()`.
    pub fn parse(raw: &str) -> Option<Easing> {
        let s = raw.trim();
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "linear" => return Some(Easing::Linear),
            "ease" => return Some(Easing::Ease),
            "ease-in" => return Some(Easing::EaseIn),
            "ease-out" => return Some(Easing::EaseOut),
            "ease-in-out" => return Some(Easing::EaseInOut),
            _ => {}
        }
        if lower.starts_with("cubic-bezier(") && lower.ends_with(')') {
            let inner = &s[13..s.len() - 1];
            let parts: Vec<&str> = inner.split(',').collect();
            if parts.len() == 4 {
                let nums: Option<Vec<f32>> =
                    parts.iter().map(|p| p.trim().parse::<f32>().ok()).collect();
                if let Some(n) = nums {
                    return Some(Easing::CubicBezier(n[0], n[1], n[2], n[3]));
                }
            }
            return None;
        }
        if lower.starts_with("steps(") && lower.ends_with(')') {
            let inner = &s[6..s.len() - 1];
            let parts: Vec<&str> = inner.split(',').collect();
            if parts.is_empty() || parts.len() > 2 {
                return None;
            }
            let n: u32 = parts[0].trim().parse().ok()?;
            if n == 0 {
                return None;
            }
            let pos = match parts.get(1).map(|p| p.trim().to_ascii_lowercase()) {
                None => StepPosition::End,
                Some(p) if p == "start" || p == "jump-start" => StepPosition::Start,
                Some(p) if p == "end" || p == "jump-end" => StepPosition::End,
                Some(_) => return None,
            };
            return Some(Easing::Steps(n, pos));
        }
        None
    }

    /// Sample the easing at progress `t` in `[0, 1]`.
    pub fn sample(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match *self {
            Easing::Linear => t,
            Easing::Ease => Easing::CubicBezier(0.25, 0.1, 0.25, 1.0).sample(t),
            Easing::EaseIn => Easing::CubicBezier(0.42, 0.0, 1.0, 1.0).sample(t),
            Easing::EaseOut => Easing::CubicBezier(0.0, 0.0, 0.58, 1.0).sample(t),
            Easing::EaseInOut => Easing::CubicBezier(0.42, 0.0, 0.58, 1.0).sample(t),
            Easing::CubicBezier(x1, y1, x2, y2) => cubic_bezier_sample(x1, y1, x2, y2, t),
            Easing::Steps(n, pos) => {
                let n = n as f32;
                match pos {
                    // Jumps at the end of each interval.
                    StepPosition::End => ((t * n).floor() / n).clamp(0.0, 1.0),
                    // Jumps at the start of each interval: progress
                    // 0 already shows the first step.
                    StepPosition::Start => {
                        if t <= 0.0 {
                            (1.0 / n).clamp(0.0, 1.0)
                        } else {
                            ((t * n).ceil() / n).clamp(0.0, 1.0)
                        }
                    }
                }
            }
        }
    }
}

impl fmt::Display for Easing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Easing::Linear => write!(f, "linear"),
            Easing::Ease => write!(f, "ease"),
            Easing::EaseIn => write!(f, "ease-in"),
            Easing::EaseOut => write!(f, "ease-out"),
            Easing::EaseInOut => write!(f, "ease-in-out"),
            Easing::CubicBezier(x1, y1, x2, y2) => {
                write!(f, "cubic-bezier({x1}, {y1}, {x2}, {y2})")
            }
            Easing::Steps(n, StepPosition::Start) => write!(f, "steps({n}, start)"),
            Easing::Steps(n, StepPosition::End) => write!(f, "steps({n}, end)"),
        }
    }
}

/// Sample a cubic-bezier easing at input progress `x`: solve for
/// the curve parameter `u` with `bezier_x(u) = x` (Newton, with a
/// bisection fallback when the derivative vanishes), then return
/// `bezier_y(u)`.
fn cubic_bezier_sample(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    // Polynomial coefficients for one axis: P(u) =
    // ((a*u + b)*u + c)*u.
    let (ax, bx, cx) = (1.0 - 3.0 * x2 + 3.0 * x1, 3.0 * x2 - 6.0 * x1, 3.0 * x1);
    let (ay, by, cy) = (1.0 - 3.0 * y2 + 3.0 * y1, 3.0 * y2 - 6.0 * y1, 3.0 * y1);
    let sample_x = |u: f32| ((ax * u + bx) * u + cx) * u;
    let sample_y = |u: f32| ((ay * u + by) * u + cy) * u;
    let sample_dx = |u: f32| (3.0 * ax * u + 2.0 * bx) * u + cx;
    // Newton from u = x; fall back to bisection on failure.
    let mut u = x;
    let mut solved = false;
    for _ in 0..8 {
        let err = sample_x(u) - x;
        if err.abs() < 1e-6 {
            solved = true;
            break;
        }
        let d = sample_dx(u);
        if d.abs() < 1e-6 {
            break;
        }
        let next = u - err / d;
        if !(0.0..=1.0).contains(&next) {
            break;
        }
        u = next;
    }
    if !solved {
        let mut lo = 0.0f32;
        let mut hi = 1.0f32;
        u = x;
        for _ in 0..20 {
            if sample_x(u) < x {
                lo = u;
            } else {
                hi = u;
            }
            u = (lo + hi) / 2.0;
        }
    }
    sample_y(u).clamp(0.0, 1.0)
}

/// One `transition` entry: which property, how long, with what
/// easing, after what delay. Durations/delays are seconds.
/// `behavior` is CSS Transitions 2 `transition-behavior` (record
/// 130): `normal` (the default — discrete properties flip
/// instantly, no transition runs) or `allow-discrete` (discrete
/// properties transition, flipping at 50%).
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub property: String,
    pub duration: f32,
    pub timing: Easing,
    pub delay: f32,
    pub behavior: TransitionBehavior,
}

/// CSS Transitions 2 `transition-behavior`: whether a transition
/// runs for discrete (non-interpolable) properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransitionBehavior {
    /// Discrete properties change instantly; no transition.
    #[default]
    Normal,
    /// Discrete properties transition, flipping at 50%.
    AllowDiscrete,
}

impl Default for Transition {
    fn default() -> Self {
        Transition {
            property: "all".to_string(),
            duration: 0.0,
            timing: Easing::Ease,
            delay: 0.0,
            behavior: TransitionBehavior::Normal,
        }
    }
}

/// How many times an animation repeats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IterationCount {
    Finite(f32),
    Infinite,
}

/// Which way an animation runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationDirection {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// What an animation applies outside its active interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

/// Whether an animation is running or paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Running,
    Paused,
}

/// One `animation` entry. Durations/delays are seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub name: String,
    pub duration: f32,
    pub timing: Easing,
    pub delay: f32,
    pub iteration_count: IterationCount,
    pub direction: AnimationDirection,
    pub fill_mode: FillMode,
    pub play_state: PlayState,
}

impl Default for Animation {
    fn default() -> Self {
        Animation {
            name: "none".to_string(),
            duration: 0.0,
            timing: Easing::Ease,
            delay: 0.0,
            iteration_count: IterationCount::Finite(1.0),
            direction: AnimationDirection::Normal,
            fill_mode: FillMode::None,
            play_state: PlayState::Running,
        }
    }
}

/// One keyframe step: its selectors plus the declarations that
/// apply at those offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeStep {
    pub selectors: Vec<KeyframeSelector>,
    pub declarations: Vec<Declaration>,
}

/// A keyframe selector: `from` / `to` / `50%`.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyframeSelector {
    From,
    To,
    Percentage(f32),
}

/// A `calc()` / `clamp()` expression tree. `Var` carries its
/// fallback expression, if any; `Mul`/`Div` only ever scale by a
/// plain number (anything else is unparseable and the whole value
/// falls back to `Raw`).
#[derive(Debug, Clone, PartialEq)]
pub enum CalcExpr {
    Len(CssLength),
    Pct(f32),
    Num(f32),
    Var(String, Option<Box<CalcExpr>>),
    Add(Box<CalcExpr>, Box<CalcExpr>),
    Sub(Box<CalcExpr>, Box<CalcExpr>),
    Mul(Box<CalcExpr>, f32),
    Div(Box<CalcExpr>, f32),
    /// `min(a, b, ...)` (record 177).
    Min(Vec<CalcExpr>),
    /// `max(a, b, ...)` (record 177).
    Max(Vec<CalcExpr>),
}

/// The context a `calc()` evaluates against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalcCtx {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport: (f32, f32),
    /// What a percentage resolves against (`None` = unresolvable
    /// here — the caller has no basis, so the expression yields
    /// `Pct` and the declaration falls back).
    pub pct_basis: Option<f32>,
}

/// The result of evaluating a [`CalcExpr`]: used pixels, or an
/// unresolved percentage (only when no basis was available).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalcNumber {
    Px(f32),
    Pct(f32),
}

impl CalcExpr {
    /// Evaluate against `ctx`. `None` means unresolvable (a `%`
    /// with no basis, a bare number where a length is needed, a
    /// `var()` with no fallback, mixed px/% arithmetic, division
    /// by zero) — the declaration falls back to its initial value.
    pub fn eval(&self, ctx: &CalcCtx) -> Option<CalcNumber> {
        match self {
            CalcExpr::Len(l) => Some(match *l {
                CssLength::Px(v) => CalcNumber::Px(v),
                CssLength::Em(v) => CalcNumber::Px(v * ctx.font_size),
                CssLength::Rem(v) => CalcNumber::Px(v * ctx.root_font_size),
                CssLength::Vh(v) => CalcNumber::Px(v / 100.0 * ctx.viewport.1),
                CssLength::Vw(v) => CalcNumber::Px(v / 100.0 * ctx.viewport.0),
                CssLength::Percentage(p) => return CalcExpr::Pct(p).eval(ctx),
            }),
            CalcExpr::Pct(p) => Some(match ctx.pct_basis {
                Some(b) => CalcNumber::Px(p / 100.0 * b),
                None => CalcNumber::Pct(*p),
            }),
            CalcExpr::Num(_) => None,
            CalcExpr::Var(_, fallback) => {
                fallback.as_ref().and_then(|f| f.eval(ctx))
            }
            CalcExpr::Add(a, b) => {
                let (x, y) = (a.eval(ctx)?, b.eval(ctx)?);
                match (x, y) {
                    (CalcNumber::Px(u), CalcNumber::Px(v)) => Some(CalcNumber::Px(u + v)),
                    (CalcNumber::Pct(u), CalcNumber::Pct(v)) => Some(CalcNumber::Pct(u + v)),
                    _ => None,
                }
            }
            CalcExpr::Sub(a, b) => {
                let (x, y) = (a.eval(ctx)?, b.eval(ctx)?);
                match (x, y) {
                    (CalcNumber::Px(u), CalcNumber::Px(v)) => Some(CalcNumber::Px(u - v)),
                    (CalcNumber::Pct(u), CalcNumber::Pct(v)) => Some(CalcNumber::Pct(u - v)),
                    _ => None,
                }
            }
            CalcExpr::Mul(e, n) => match e.eval(ctx)? {
                CalcNumber::Px(v) => Some(CalcNumber::Px(v * n)),
                CalcNumber::Pct(p) => Some(CalcNumber::Pct(p * n)),
            },
            CalcExpr::Div(e, n) => {
                if *n == 0.0 {
                    return None;
                }
                match e.eval(ctx)? {
                    CalcNumber::Px(v) => Some(CalcNumber::Px(v / n)),
                    CalcNumber::Pct(p) => Some(CalcNumber::Pct(p / n)),
                }
            }
            CalcExpr::Min(args) => eval_min_max(args, ctx, true),
            CalcExpr::Max(args) => eval_min_max(args, ctx, false),
        }
    }

    /// Convert a plain [`Value`] to a [`CalcExpr`], for `var()`
    /// substitution inside a `calc()`: lengths/percentages/
    /// numbers map directly, a nested `calc()` unwraps, a `var()`
    /// maps to its node (resolved by the caller first); anything
    /// else (colours, keywords, ...) is not a length and yields
    /// `None`.
    pub fn from_value(value: &Value) -> Option<CalcExpr> {
        Some(match value {
            Value::Length(v) => CalcExpr::Len(CssLength::Px(*v)),
            Value::Percentage(p) => CalcExpr::Pct(*p),
            Value::Em(v) => CalcExpr::Len(CssLength::Em(*v)),
            Value::Rem(v) => CalcExpr::Len(CssLength::Rem(*v)),
            Value::Vh(v) => CalcExpr::Len(CssLength::Vh(*v)),
            Value::Vw(v) => CalcExpr::Len(CssLength::Vw(*v)),
            Value::Calc(e) => e.clone(),
            Value::Clamp { min, val, max } => CalcExpr::Max(vec![
                (**min).clone(),
                CalcExpr::Min(vec![(**val).clone(), (**max).clone()]),
            ]),
            Value::Var { name, fallback } => CalcExpr::Var(
                name.clone(),
                fallback
                    .as_ref()
                    .and_then(|f| CalcExpr::from_value(f))
                    .map(Box::new),
            ),
            _ => return None,
        })
    }
}

/// `min()` / `max()` evaluation (record 177): every argument
/// must resolve to the same kind (all px, or all % with no
/// basis); mixed kinds are unresolvable like mixed `+`.
fn eval_min_max(args: &[CalcExpr], ctx: &CalcCtx, is_min: bool) -> Option<CalcNumber> {
    let mut best: Option<CalcNumber> = None;
    for arg in args {
        let value = arg.eval(ctx)?;
        best = Some(match (best, value) {
            (None, v) => v,
            (Some(CalcNumber::Px(a)), CalcNumber::Px(b)) => {
                CalcNumber::Px(if is_min { a.min(b) } else { a.max(b) })
            }
            (Some(CalcNumber::Pct(a)), CalcNumber::Pct(b)) => {
                CalcNumber::Pct(if is_min { a.min(b) } else { a.max(b) })
            }
            _ => return None,
        });
    }
    best
}

impl fmt::Display for CalcExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CalcExpr::Len(l) => write!(f, "{l}"),
            CalcExpr::Pct(p) => write!(f, "{p}%"),
            CalcExpr::Num(n) => write!(f, "{n}"),
            CalcExpr::Var(name, None) => write!(f, "var({name})"),
            CalcExpr::Var(name, Some(fb)) => write!(f, "var({name}, {fb})"),
            CalcExpr::Add(a, b) => write!(f, "({a} + {b})"),
            CalcExpr::Sub(a, b) => write!(f, "({a} - {b})"),
            CalcExpr::Mul(e, n) => write!(f, "({e} * {n})"),
            CalcExpr::Div(e, n) => write!(f, "({e} / {n})"),
            CalcExpr::Min(args) => {
                write!(f, "min(")?;
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{a}")?;
                }
                write!(f, ")")
            }
            CalcExpr::Max(args) => {
                write!(f, "max(")?;
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{a}")?;
                }
                write!(f, ")")
            }
        }
    }
}

/// Every `url(...)` reference in a raw CSS value, in order
/// (Stage 11 Rec 3): quoted or unquoted, `url(` matched
/// case-insensitively. Used for `background` shorthand values
/// (where the URL hides inside a multi-token `Raw`) and for
/// collecting background-image URLs from a stylesheet.
pub fn extract_css_urls(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = raw.to_ascii_lowercase();
    let mut rest = lower.as_str();
    let mut offset = 0usize;
    while let Some(pos) = rest.find("url(") {
        let start = offset + pos + 4;
        let inner = &raw[start..];
        let end = inner.find(')').unwrap_or(inner.len());
        let url = inner[..end]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim()
            .to_string();
        if !url.is_empty() {
            out.push(url);
        }
        let next = start + end + 1;
        if next >= raw.len() {
            break;
        }
        rest = &lower[next..];
        offset = next;
    }
    out
}

/// Rewrite every `url(...)` reference in a raw CSS value through
/// `resolve` (record 123): each relative URL is replaced by
/// `resolve(url)`; absolute and `data:` URLs pass through
/// unchanged (the resolver decides — `resolve_url` returns them
/// as-is). Fragment-only references (`url(#id)` — SVG paint
/// servers, `clip-path` targets) are left alone: they name
/// something in the same document, not a fetchable resource, and
/// rewriting them would break the fragment lookup. `url(` inside
/// a quoted string is not a reference and is left alone. Quoting
/// is preserved: `url('x')` rewrites to `url('<resolved>')`,
/// unquoted stays unquoted, and surrounding whitespace inside
/// the parens is kept.
pub fn rewrite_css_urls(raw: &str, resolve: &dyn Fn(&str) -> String) -> String {
    let bytes = raw.as_bytes();
    let lower = raw.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    // Byte offset in `raw` already copied into `out`.
    let mut copied = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'u' | b'U'
                if i + 4 <= bytes.len()
                    && lower_bytes[i..i + 4] == *b"url(" =>
            {
                // The inner span runs to the first `)` (a url()
                // cannot nest parens — same rule `extract_css_urls`
                // uses). Unclosed: leave the rest untouched.
                let inner_start = i + 4;
                let Some(rel) = raw[inner_start..].find(')') else {
                    break;
                };
                let inner_end = inner_start + rel;
                // Trim whitespace, then one layer of matching quotes.
                let mut cs = inner_start;
                let mut ce = inner_end;
                while cs < ce && raw.as_bytes()[cs].is_ascii_whitespace() {
                    cs += 1;
                }
                while ce > cs && raw.as_bytes()[ce - 1].is_ascii_whitespace() {
                    ce -= 1;
                }
                if ce - cs >= 2
                    && (raw.as_bytes()[cs] == b'\'' || raw.as_bytes()[cs] == b'"')
                    && raw.as_bytes()[cs] == raw.as_bytes()[ce - 1]
                {
                    cs += 1;
                    ce -= 1;
                }
                let url = &raw[cs..ce];
                if url.is_empty() || url.starts_with('#') {
                    i = inner_end + 1;
                    continue;
                }
                let resolved = resolve(url);
                out.push_str(&raw[copied..cs]);
                out.push_str(&resolved);
                copied = ce;
                i = inner_end + 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    out.push_str(&raw[copied..]);
    out
}

/// One length that can appear inside a structured value
/// ([`BorderRadius`], [`BoxShadow`], [`TransformFunction`]).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum CssLength {
    Px(f32),
    Percentage(f32),
    Em(f32),
    Rem(f32),
    Vh(f32),
    Vw(f32),
}

impl CssLength {
    /// Convert a typed [`Value`] to a [`CssLength`], or `None` when the
    /// value is not a length in any unit this type models.
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Length(v) => CssLength::Px(*v),
            Value::Percentage(v) => CssLength::Percentage(*v),
            Value::Em(v) => CssLength::Em(*v),
            Value::Rem(v) => CssLength::Rem(*v),
            Value::Vh(v) => CssLength::Vh(*v),
            Value::Vw(v) => CssLength::Vw(*v),
            _ => return None,
        })
    }

    /// Resolve this length to used pixels. `font_size` is the
    /// element's own computed font size (`em`), `root_font_size`
    /// the root element's (`rem`), `viewport` the layout viewport
    /// (`vw`/`vh`); a percentage resolves against `percent_base`,
    /// which the caller supplies per axis (width for horizontal
    /// radii, height for vertical ones).
    pub fn resolve_px(
        self,
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
        percent_base: f32,
    ) -> f32 {
        match self {
            CssLength::Px(v) => v,
            CssLength::Percentage(v) => v / 100.0 * percent_base,
            CssLength::Em(v) => v * font_size,
            CssLength::Rem(v) => v * root_font_size,
            CssLength::Vh(v) => v / 100.0 * viewport.1,
            CssLength::Vw(v) => v / 100.0 * viewport.0,
        }
    }
}

/// One corner's resolved radii, in used pixels: `(rx, ry)` — the
/// horizontal radius (a percentage of the box width) and the vertical
/// radius (a percentage of the box height). Kept as plain numbers so
/// the display list can carry them over IPC.
pub type CornerRadii = (f32, f32);

/// A box's four resolved corner radii, clockwise from the top-left.
/// Produced by [`BorderRadius::resolve`] at build time (Stage 8):
/// percentages resolved per axis, then normalised by the
/// corner-overlap rule, so paint and the renderer never re-derive
/// them and never see an overlapping pair.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCorners {
    pub top_left: CornerRadii,
    pub top_right: CornerRadii,
    pub bottom_right: CornerRadii,
    pub bottom_left: CornerRadii,
}

impl ResolvedCorners {
    /// All radii zero: a square box.
    pub const ZERO: Self = Self {
        top_left: (0.0, 0.0),
        top_right: (0.0, 0.0),
        bottom_right: (0.0, 0.0),
        bottom_left: (0.0, 0.0),
    };

    /// True when every radius is zero.
    pub fn is_zero(self) -> bool {
        self.top_left == (0.0, 0.0)
            && self.top_right == (0.0, 0.0)
            && self.bottom_right == (0.0, 0.0)
            && self.bottom_left == (0.0, 0.0)
    }

    /// Every radius grown by `spread` (a box-shadow spread expands
    /// the shape the shadow is cast from, radii included), clamped
    /// at zero.
    pub fn expanded_by(self, spread: f32) -> Self {
        let grow = |(rx, ry): CornerRadii| ((rx + spread).max(0.0), (ry + spread).max(0.0));
        Self {
            top_left: grow(self.top_left),
            top_right: grow(self.top_right),
            bottom_right: grow(self.bottom_right),
            bottom_left: grow(self.bottom_left),
        }
    }

    /// Every radius scaled by `factor` (the corner-overlap
    /// normalisation step).
    pub fn scaled_by(self, factor: f32) -> Self {
        let scale = |(rx, ry): CornerRadii| (rx * factor, ry * factor);
        Self {
            top_left: scale(self.top_left),
            top_right: scale(self.top_right),
            bottom_right: scale(self.bottom_right),
            bottom_left: scale(self.bottom_left),
        }
    }
}

/// A `clip-path` shape resolved against its element's border box
/// (record 113): points / centres / radii in layout coordinates
/// (page space minus the box's page transform — paint maps them
/// through the transform). `Polygon` and `Ellipse` are final;
/// `Path` still carries the raw `d` — layout cannot parse paths
/// (no pluto-paint dependency) — and paint flattens it to a
/// `Polygon` before it reaches the display list. Kept as plain
/// numbers / a string so the display list can carry them over
/// IPC (postcard).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ResolvedClipShape {
    Polygon {
        points: Vec<[f32; 2]>,
        even_odd: bool,
    },
    Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
    },
    Path {
        d: String,
        even_odd: bool,
    },
}

impl ResolvedClipShape {
    /// The shape's axis-aligned bounding box `[x, y, w, h]`, or
    /// `None` for a `Path` (its bounds need the parsed path —
    /// paint computes them when it flattens).
    pub fn bounds(&self) -> Option<[f32; 4]> {
        match self {
            Self::Polygon { points, .. } => {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &[x, y] in points {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
                if min_x.is_finite() {
                    Some([min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)])
                } else {
                    None
                }
            }
            Self::Ellipse { cx, cy, rx, ry } => Some([
                cx - rx,
                cy - ry,
                (2.0 * rx).max(0.0),
                (2.0 * ry).max(0.0),
            ]),
            Self::Path { .. } => None,
        }
    }
}

impl BorderRadius {
    /// Resolve this `border-radius` against a box of `width` ×
    /// `height`: each corner's single length becomes `(rx, ry)` —
    /// a percentage is of the width for `rx` and of the height for
    /// `ry` — and the result is normalised by the corner-overlap
    /// rule (CSS Backgrounds and Borders 3, §4.5 "Overlapping
    /// Curves", verified live against
    /// https://drafts.csswg.org/css-backgrounds-3/#corner-overlap
    /// on 2026-11-24): `f = min(Li / Si)` over the four sides,
    /// where `Si` is the sum of the two radii on side `i` (the
    /// horizontal radii on the top/bottom, the vertical radii on
    /// the left/right) and `Ltop = Lbottom = width`,
    /// `Lleft = Lright = height`; when `f < 1` every radius is
    /// multiplied by `f`. Negative lengths are invalid in CSS and
    /// clamp to zero here rather than failing the frame.
    pub fn resolve(
        self,
        width: f32,
        height: f32,
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
    ) -> ResolvedCorners {
        let corner = |len: CssLength| {
            let rx = len
                .resolve_px(font_size, root_font_size, viewport, width)
                .max(0.0);
            let ry = len
                .resolve_px(font_size, root_font_size, viewport, height)
                .max(0.0);
            (rx, ry)
        };
        let resolved = ResolvedCorners {
            top_left: corner(self.top_left),
            top_right: corner(self.top_right),
            bottom_right: corner(self.bottom_right),
            bottom_left: corner(self.bottom_left),
        };
        // §4.5: a side's factor is its length over the sum of the
        // two radii on that side (a zero sum means the side cannot
        // overflow, so it does not constrain `f`).
        let side = |a: f32, b: f32, len: f32| {
            let sum = a + b;
            if sum > 0.0 {
                len / sum
            } else {
                f32::INFINITY
            }
        };
        let f = side(resolved.top_left.0, resolved.top_right.0, width)
            .min(side(
                resolved.top_right.1,
                resolved.bottom_right.1,
                height,
            ))
            .min(side(
                resolved.bottom_right.0,
                resolved.bottom_left.0,
                width,
            ))
            .min(side(resolved.bottom_left.1, resolved.top_left.1, height));
        if f < 1.0 {
            resolved.scaled_by(f)
        } else {
            resolved
        }
    }
}

/// The largest `box-shadow` blur Pluto renders (Stage 8): above it
/// the display list fails validation instead of silently drawing a
/// cheaper shadow than the author asked for. Chromium caps at 128;
/// Pluto's 64 keeps the erf falloff (`~3σ`) inside a sane quad.
pub const MAX_BOX_SHADOW_BLUR: f32 = 64.0;

/// One `box-shadow` layer, fully resolved to used pixels: the shape
/// the renderer draws it from (the box's border box, expanded by
/// `spread` and translated by the offsets at draw time).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResolvedShadow {
    pub inset: bool,
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    /// `(r, g, b, a)` in 0..=1; `currentcolor` already resolved by
    /// the caller to the element's text color.
    pub color: [f32; 4],
}

impl BoxShadow {
    /// Resolve this shadow to used pixels. Offsets may be negative
    /// (a shadow may fall up/left); blur and spread clamp at zero
    /// (negative values are invalid in CSS). Blur is *not* clamped
    /// to [`MAX_BOX_SHADOW_BLUR`] here: a blur above the cap is a
    /// validation error on the display list, not a silent clamp.
    pub fn resolve(
        self,
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
        current_color: [u8; 3],
    ) -> ResolvedShadow {
        let len = |l: CssLength| l.resolve_px(font_size, root_font_size, viewport, 0.0);
        // Record 114: the stored color is a parsed `Value` —
        // usually a concrete color by now (cascade time resolved
        // it), but a `currentcolor` / `color-mix(currentcolor,
        // …)` deferred from the cascade resolves here against
        // the element's color. Anything else unresolvable falls
        // back to the current color rather than failing paint.
        let current = [
            current_color[0] as f32 / 255.0,
            current_color[1] as f32 / 255.0,
            current_color[2] as f32 / 255.0,
            1.0,
        ];
        let to_f32 = |(r, g, b, a): (u8, u8, u8, f32)| {
            [
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a,
            ]
        };
        let color = match &self.color {
            Some(v) => resolve_color_with_current(
                v,
                (current_color[0], current_color[1], current_color[2]),
            )
            .map(to_f32)
            .unwrap_or(current),
            None => current,
        };
        ResolvedShadow {
            inset: self.inset,
            offset_x: len(self.offset_x),
            offset_y: len(self.offset_y),
            blur: len(self.blur).max(0.0),
            spread: len(self.spread).max(0.0),
            color,
        }
    }
}

/// `border-radius` corners, clockwise from the top-left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderRadius {
    pub top_left: CssLength,
    pub top_right: CssLength,
    pub bottom_right: CssLength,
    pub bottom_left: CssLength,
}

/// `clip-path` (records 99, 113): `inset()` plus the remaining
/// basic shapes — `polygon()`, `circle()`, `ellipse()`, `path()`.
/// The offsets / points / radii resolve against the element's own
/// border box at layout time (percentages of its width for
/// left/right / x, height for top/bottom / y; a circle radius
/// percentage resolves against `sqrt(w² + h²) / sqrt(2)`, per
/// css-shapes). `round` reuses `BorderRadius` (horizontal radii
/// only — the `/` vertical set is dropped, like `border-radius`).
/// `url(#id)` references an SVG `<clipPath>` (record 182);
/// external URLs fall back to `Raw`.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    None,
    Inset {
        top: CssLength,
        right: CssLength,
        bottom: CssLength,
        left: CssLength,
        round: Option<BorderRadius>,
    },
    Polygon {
        points: Vec<(CssLength, CssLength)>,
        even_odd: bool,
    },
    Circle {
        radius: ShapeRadius,
        position: (ClipEdgeOffset, ClipEdgeOffset),
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        position: (ClipEdgeOffset, ClipEdgeOffset),
    },
    Path {
        /// SVG path data, exactly as written (case-sensitive:
        /// `M` and `m` differ). Flattened to a polygon at paint
        /// time — layout cannot parse paths (no pluto-paint
        /// dependency), and the data needs no box to resolve.
        d: String,
        even_odd: bool,
    },
    /// `url(#id)` referencing an SVG `<clipPath>` element
    /// (record 182). The fragment id, without `#`. Resolved at
    /// paint time against the document's clipPath defs; layout
    /// cannot resolve it (no DOM access in the clip resolver).
    /// Only same-document fragment references are modelled — an
    /// external URL stays `Raw` (dropped), never fetched.
    Url(String),
}

/// One axis of a `clip-path` `at <position>`: an offset from the
/// start edge (`left` / `top`, or a bare length / percentage) or
/// from the end edge (`right 10px` / `bottom 5%`). `center` is
/// `Start(Percentage(50))`. Resolved at layout time, where the
/// end form needs the box size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipEdgeOffset {
    Start(CssLength),
    End(CssLength),
}

impl ClipEdgeOffset {
    /// The centre of an axis: 50% from the start edge.
    pub const CENTER: Self = Self::Start(CssLength::Percentage(50.0));

    pub fn resolve_px(
        self,
        font_size: f32,
        root_font_size: f32,
        viewport: (f32, f32),
        base: f32,
    ) -> f32 {
        match self {
            Self::Start(l) => l.resolve_px(font_size, root_font_size, viewport, base),
            Self::End(l) => base - l.resolve_px(font_size, root_font_size, viewport, base),
        }
    }
}

/// A `circle()` / `ellipse()` radius: an explicit length, or the
/// distance from the centre to the nearest (`closest-side`) or
/// farthest (`farthest-side`) side of the reference box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeRadius {
    Length(CssLength),
    ClosestSide,
    FarthestSide,
}

/// One `box-shadow` layer.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxShadow {
    pub inset: bool,
    pub offset_x: CssLength,
    pub offset_y: CssLength,
    pub blur: CssLength,
    pub spread: CssLength,
    /// The shadow color as a parsed [`Value`]; `None` means
    /// "current color" (record 114: a `color-mix()` / `var()` /
    /// system color survives here until cascade time, where
    /// `resolve_vars` resolves it — or, for `currentcolor`,
    /// [`BoxShadow::resolve`] substitutes the element's color
    /// at paint time).
    pub color: Option<Value>,
}

/// A `border-style` keyword. Paint renders every visible style
/// per side (dashed/dotted/double segment patterns, groove/
/// ridge/inset/outset two-tone shading); `None`/`Hidden` paint
/// nothing and their used width is zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Hidden,
    Dotted,
    Dashed,
    Solid,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// One element's border: per-side widths, styles and colors
/// (top, right, bottom, left). A `colors[i]: None` means current
/// color (the element's `color`) on that side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    pub widths: [CssLength; 4],
    pub styles: [BorderStyle; 4],
    pub colors: [Option<(u8, u8, u8, f32)>; 4],
}

impl Border {
    /// The initial border: no width, style `none`, current color.
    pub fn none() -> Self {
        Border {
            widths: [CssLength::Px(0.0); 4],
            styles: [BorderStyle::None; 4],
            colors: [None; 4],
        }
    }

    /// A uniform border (the `border` shorthand's shape).
    pub fn uniform(
        width: CssLength,
        style: BorderStyle,
        color: Option<(u8, u8, u8, f32)>,
    ) -> Self {
        Border {
            widths: [width; 4],
            styles: [style; 4],
            colors: [color; 4],
        }
    }

    /// Whether side `i` paints at all (style not none/hidden).
    pub fn side_visible(&self, i: usize) -> bool {
        !matches!(self.styles[i], BorderStyle::None | BorderStyle::Hidden)
    }

    /// True when nothing paints: every side is none/hidden or
    /// has a zero px width. (A non-px width with a visible style
    /// is not empty — it resolves at layout/paint time.)
    pub fn is_empty(&self) -> bool {
        (0..4).all(|i| {
            !self.side_visible(i)
                || matches!(self.widths[i], CssLength::Px(v) if v <= 0.0)
        })
    }
}

/// An `an+b` argument to `:nth-child()` and friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnPlusB {
    pub a: i32,
    pub b: i32,
}

impl AnPlusB {
    /// The `an+b` microsyntax as written in a selector
    /// (`2n+1`; `odd` parses to `2, 1` and renders `2n+1` —
    /// the serialiser is faithful to the parsed values, not to
    /// the author's keywords).
    pub fn to_css(&self) -> String {
        match (self.a, self.b) {
            (0, b) => format!("{b}"),
            (a, 0) => match a {
                1 => "n".to_string(),
                -1 => "-n".to_string(),
                _ => format!("{a}n"),
            },
            (a, b) => {
                let a_part = match a {
                    1 => "n".to_string(),
                    -1 => "-n".to_string(),
                    _ => format!("{a}n"),
                };
                if b > 0 {
                    format!("{a_part}+{b}")
                } else {
                    format!("{a_part}{b}")
                }
            }
        }
    }
}

/// An attribute-selector operator: `[a]`, `[a=v]`, `[a~=v]`, `[a|=v]`,
/// `[a^=v]`, `[a$=v]`, `[a*=v]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals,
    Includes,
    Dash,
    Prefix,
    Suffix,
    Substring,
}

/// A pseudo-class. Structural and link variants are static (checkable
/// from the DOM); dynamic variants need event/hit-test state; logical
/// variants take forgiving selector lists. `:has()` matching lives
/// in `pluto-layout`'s `selector_matches` (record 104) — this crate
/// has no DOM to match against; see [`Selector::has_unimplemented`]
/// for what the flag does and does not mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    Root,
    FirstChild,
    LastChild,
    NthChild(AnPlusB),
    NthLastChild(AnPlusB),
    OnlyChild,
    Empty,
    FirstOfType,
    LastOfType,
    NthOfType(AnPlusB),
    NthLastOfType(AnPlusB),
    OnlyOfType,
    Link,
    Visited,
    AnyLink,
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    // Form pseudo-classes (Stage 13 Rec 8, M5): matched from the
    // worker-projected `ElementState` form sets (see
    // `pluto-layout`), never from the DOM directly — the matcher
    // only sees element ids.
    Valid,
    Invalid,
    Required,
    Optional,
    Disabled,
    Checked,
    ReadOnly,
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    Has(Vec<Selector>),
    /// `:host` / `:host(<compound>)` (record 160). `None` = bare
    /// `:host`; `Some` = argument selector list matched against
    /// the host element itself.
    Host(Option<Vec<Selector>>),
    /// `:host-context(<compound>)` (Shadow DOM completion):
    /// matches the shadow host when the host or an outer-tree
    /// ancestor matches the argument compound.
    HostContext(Vec<Selector>),
    /// `::slotted(<compound>)` (Shadow DOM completion): parsed
    /// from the double-colon form but stored as a pseudo-class
    /// part, because it carries an argument and styles a real
    /// element (the assigned light child), not a generated box.
    /// Only meaningful in a shadow sheet, in the last compound.
    Slotted(Vec<Selector>),
}

impl PseudoClass {
    /// Specificity contribution: `:where()` is zero, `:is()` / `:not()` /
    /// `:has()` take the max of their arguments, everything else is one
    /// pseudo-class (0, 1, 0).
    pub fn specificity(&self) -> (u32, u32, u32) {
        match self {
            PseudoClass::Where(_) => (0, 0, 0),
            PseudoClass::Is(args) | PseudoClass::Not(args) | PseudoClass::Has(args) => args
                .iter()
                .map(|s| s.specificity())
                .max()
                .unwrap_or((0, 0, 0)),
            // `:host()` = one pseudo-class plus its argument.
            PseudoClass::Host(args) => {
                let arg = args
                    .as_ref()
                    .and_then(|a| a.iter().map(|s| s.specificity()).max())
                    .unwrap_or((0, 0, 0));
                (arg.0, arg.1 + 1, arg.2)
            }
            // `:host-context()` = one pseudo-class plus argument;
            // `::slotted()` = one pseudo-element plus argument.
            PseudoClass::HostContext(args) => {
                let arg = args
                    .iter()
                    .map(|s| s.specificity())
                    .max()
                    .unwrap_or((0, 0, 0));
                (arg.0, arg.1 + 1, arg.2)
            }
            PseudoClass::Slotted(args) => {
                let arg = args
                    .iter()
                    .map(|s| s.specificity())
                    .max()
                    .unwrap_or((0, 0, 0));
                (arg.0, arg.1, arg.2 + 1)
            }
            _ => (0, 1, 0),
        }
    }

    /// The pseudo-class as written (`:hover`, `:nth-child(2n+1)`,
    /// `:not(.a, .b)`). The serialiser is faithful to the parsed
    /// values — `:nth-child(odd)` renders as `:nth-child(n+1)`.
    pub fn to_css(&self) -> String {
        let list = |args: &[Selector]| {
            args.iter()
                .map(|s| s.to_css())
                .collect::<Vec<_>>()
                .join(", ")
        };
        match self {
            PseudoClass::Root => ":root".to_string(),
            PseudoClass::FirstChild => ":first-child".to_string(),
            PseudoClass::LastChild => ":last-child".to_string(),
            PseudoClass::NthChild(ab) => format!(":nth-child({})", ab.to_css()),
            PseudoClass::NthLastChild(ab) => {
                format!(":nth-last-child({})", ab.to_css())
            }
            PseudoClass::OnlyChild => ":only-child".to_string(),
            PseudoClass::Empty => ":empty".to_string(),
            PseudoClass::FirstOfType => ":first-of-type".to_string(),
            PseudoClass::LastOfType => ":last-of-type".to_string(),
            PseudoClass::NthOfType(ab) => format!(":nth-of-type({})", ab.to_css()),
            PseudoClass::NthLastOfType(ab) => {
                format!(":nth-last-of-type({})", ab.to_css())
            }
            PseudoClass::OnlyOfType => ":only-of-type".to_string(),
            PseudoClass::Link => ":link".to_string(),
            PseudoClass::Visited => ":visited".to_string(),
            PseudoClass::AnyLink => ":any-link".to_string(),
            PseudoClass::Hover => ":hover".to_string(),
            PseudoClass::Active => ":active".to_string(),
            PseudoClass::Focus => ":focus".to_string(),
            PseudoClass::FocusVisible => ":focus-visible".to_string(),
            PseudoClass::FocusWithin => ":focus-within".to_string(),
            PseudoClass::Valid => ":valid".to_string(),
            PseudoClass::Invalid => ":invalid".to_string(),
            PseudoClass::Required => ":required".to_string(),
            PseudoClass::Optional => ":optional".to_string(),
            PseudoClass::Disabled => ":disabled".to_string(),
            PseudoClass::Checked => ":checked".to_string(),
            PseudoClass::ReadOnly => ":read-only".to_string(),
            PseudoClass::Not(args) => format!(":not({})", list(args)),
            PseudoClass::Is(args) => format!(":is({})", list(args)),
            PseudoClass::Where(args) => format!(":where({})", list(args)),
            PseudoClass::Has(args) => {
                // A leading combinator is stored against an implied
                // universal subject (`> img` is kept as `* > img`);
                // serialise it back as written, not as `* > img` —
                // the two spellings mean different things to a real
                // browser even though Pluto's matcher anchors both
                // at the `:has()` element. An authored `* > img`
                // is indistinguishable in storage and serialises
                // the same way, which matches how Pluto matches it.
                let rendered: Vec<String> = args
                    .iter()
                    .map(|arg| {
                        let implied_subject = arg.compounds.len() >= 2
                            && arg.compounds[0].parts.len() == 1
                            && matches!(
                                arg.compounds[0].parts[0],
                                SimpleSelector::Universal
                            )
                            && matches!(
                                arg.combinators.first(),
                                Some(
                                    Combinator::Child
                                        | Combinator::NextSibling
                                        | Combinator::SubsequentSibling
                                )
                            );
                        if implied_subject {
                            let comb = match arg.combinators[0] {
                                Combinator::Child => "> ",
                                Combinator::NextSibling => "+ ",
                                _ => "~ ",
                            };
                            let rest = Selector {
                                compounds: arg.compounds[1..].to_vec(),
                                combinators: arg.combinators[1..].to_vec(),
                                pseudo_element: arg.pseudo_element,
                                has_unimplemented: arg.has_unimplemented,
                            };
                            format!("{comb}{}", rest.to_css())
                        } else {
                            arg.to_css()
                        }
                    })
                    .collect();
                format!(":has({})", rendered.join(", "))
            }
            PseudoClass::Host(None) => ":host".to_string(),
            PseudoClass::Host(Some(args)) => format!(":host({})", list(args)),
            PseudoClass::HostContext(args) => {
                format!(":host-context({})", list(args))
            }
            PseudoClass::Slotted(args) => format!("::slotted({})", list(args)),
        }
    }
}

/// A pseudo-element (`::before`, ...). Parsed and stored on the
/// selector; generated boxes are a layout concern, not a CSS one.
///
/// Stage 1B: the `-webkit-` scrollbar family, `:-webkit-autofill`,
/// and `::placeholder` (plus its `-webkit-input-placeholder`
/// spelling) are recognised so a selector list mentioning them
/// survives instead of poisoning the whole rule. Layout only ever
/// generates `::before` / `::after` boxes and a selector carrying
/// any other pseudo-element never matches a real element, so these
/// are valid-but-unmatched until a later round models them.
/// `:-webkit-autofill` is stored here rather than as a
/// [`PseudoClass`] for the same reason: Pluto tracks no autofill
/// state, so it must never match, and the pseudo-element slot is
/// the existing never-matches-a-real-element mechanism (it also
/// keeps `pluto-layout`'s exhaustive pseudo-class matches intact).
/// Serialisation therefore renders it `::-webkit-autofill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    FirstLine,
    FirstLetter,
    Marker,
    Selection,
    /// `::placeholder` and `::-webkit-input-placeholder`.
    Placeholder,
    /// `::-webkit-scrollbar`.
    WebkitScrollbar,
    /// `::-webkit-scrollbar-thumb`.
    WebkitScrollbarThumb,
    /// `::-webkit-scrollbar-track`.
    WebkitScrollbarTrack,
    /// `::-webkit-scrollbar-button`.
    WebkitScrollbarButton,
    /// `::-webkit-scrollbar-corner`.
    WebkitScrollbarCorner,
    /// `:-webkit-autofill` (see the enum docs for why this is not
    /// a pseudo-class here).
    WebkitAutofill,
}

impl PseudoElement {
    /// The CSS name (`::before`, ...), without the colons.
    pub fn name(&self) -> &'static str {
        match self {
            PseudoElement::Before => "before",
            PseudoElement::After => "after",
            PseudoElement::FirstLine => "first-line",
            PseudoElement::FirstLetter => "first-letter",
            PseudoElement::Marker => "marker",
            PseudoElement::Selection => "selection",
            PseudoElement::Placeholder => "placeholder",
            PseudoElement::WebkitScrollbar => "-webkit-scrollbar",
            PseudoElement::WebkitScrollbarThumb => "-webkit-scrollbar-thumb",
            PseudoElement::WebkitScrollbarTrack => "-webkit-scrollbar-track",
            PseudoElement::WebkitScrollbarButton => "-webkit-scrollbar-button",
            PseudoElement::WebkitScrollbarCorner => "-webkit-scrollbar-corner",
            PseudoElement::WebkitAutofill => "-webkit-autofill",
        }
    }

    /// The `-webkit-` pseudo-elements Chrome treats specially:
    /// they may be followed by a pseudo-class
    /// (`::-webkit-scrollbar-thumb:hover`,
    /// `input:-webkit-autofill:focus`), by another pseudo-element
    /// (`input:-webkit-autofill::first-line`), and may sit in a
    /// non-final compound (`:-webkit-autofill + label`). The
    /// selector parser allows those shapes for these variants
    /// only; the selector still never matches (see enum docs).
    pub fn is_webkit_special(&self) -> bool {
        matches!(
            self,
            PseudoElement::WebkitScrollbar
                | PseudoElement::WebkitScrollbarThumb
                | PseudoElement::WebkitScrollbarTrack
                | PseudoElement::WebkitScrollbarButton
                | PseudoElement::WebkitScrollbarCorner
                | PseudoElement::WebkitAutofill
        )
    }
}

/// One simple selector: part of a compound selector, all parts of which
/// must match the same element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleSelector {
    Universal,
    Type(String),
    Class(String),
    Id(String),
    Attribute {
        name: String,
        op: AttrOp,
        value: Option<String>,
        /// `Some(false)` for the `i` flag, `Some(true)` for `s`,
        /// `None` for the default (case-sensitive, except quirks mode).
        case_sensitive: Option<bool>,
    },
    PseudoClass(PseudoClass),
    /// Kept in the compound only transiently while parsing; after a
    /// successful parse it is moved to [`Selector::pseudo_element`].
    /// It still appears here in a partially built selector.
    PseudoElement(PseudoElement),
}

impl SimpleSelector {
    /// Specificity contribution of one simple selector.
    pub fn specificity(&self) -> (u32, u32, u32) {
        match self {
            SimpleSelector::Universal => (0, 0, 0),
            SimpleSelector::Type(_) => (0, 0, 1),
            SimpleSelector::Class(_) => (0, 1, 0),
            SimpleSelector::Id(_) => (1, 0, 0),
            SimpleSelector::Attribute { .. } => (0, 1, 0),
            SimpleSelector::PseudoClass(pc) => pc.specificity(),
            SimpleSelector::PseudoElement(_) => (0, 0, 1),
        }
    }

    /// Indexing rank for [`Selector::key_selector`]: id beats
    /// class/attribute/pseudo-class beats type beats universal.
    fn key_rank(&self) -> u8 {
        match self {
            SimpleSelector::Id(_) => 4,
            SimpleSelector::Class(_)
            | SimpleSelector::Attribute { .. }
            | SimpleSelector::PseudoClass(_) => 3,
            SimpleSelector::Type(_) => 2,
            SimpleSelector::Universal => 1,
            SimpleSelector::PseudoElement(_) => 0,
        }
    }

    /// The simple selector as written (`.note`, `#main`,
    /// `[href^="https"]`, `:hover`). Attribute values are
    /// re-quoted (with `"` and `\` escaped), so the output
    /// always parses back to the same selector.
    pub fn to_css(&self) -> String {
        match self {
            SimpleSelector::Universal => "*".to_string(),
            SimpleSelector::Type(t) => t.clone(),
            SimpleSelector::Class(c) => format!(".{c}"),
            SimpleSelector::Id(w) => format!("#{w}"),
            SimpleSelector::Attribute {
                name,
                op,
                value,
                case_sensitive,
            } => {
                let mut out = format!("[{name}");
                if *op != AttrOp::Exists {
                    let op_str = match op {
                        AttrOp::Exists => unreachable!(),
                        AttrOp::Equals => "=",
                        AttrOp::Includes => "~=",
                        AttrOp::Dash => "|=",
                        AttrOp::Prefix => "^=",
                        AttrOp::Suffix => "$=",
                        AttrOp::Substring => "*=",
                    };
                    let v = value.as_deref().unwrap_or("");
                    let escaped = v.replace('\\', "\\\\").replace('"', "\\\"");
                    out.push_str(op_str);
                    out.push('"');
                    out.push_str(&escaped);
                    out.push('"');
                }
                match case_sensitive {
                    Some(false) => out.push_str(" i"),
                    Some(true) => out.push_str(" s"),
                    None => {}
                }
                out.push(']');
                out
            }
            SimpleSelector::PseudoClass(pc) => pc.to_css(),
            SimpleSelector::PseudoElement(pe) => format!("::{}", pe.name()),
        }
    }
}

/// A compound selector: `div`, `.note`, `#main`, `*`, `div.note`,
/// `a[href^="https"]:hover` — simple selectors with no whitespace
/// between them, all matching the same element.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompoundSelector {
    pub parts: Vec<SimpleSelector>,
}

/// A combinator joining two compounds in a complex selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    /// `A B` — B is a descendant of A.
    Descendant,
    /// `A > B` — B is a child of A.
    Child,
    /// `A + B` — B immediately follows A.
    NextSibling,
    /// `A ~ B` — B follows A among siblings.
    SubsequentSibling,
}

/// A complex selector: compounds joined by combinators, e.g.
/// `div.note > p:first-child`, plus an optional trailing
/// pseudo-element (`p::before`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selector {
    /// Compounds left to right; `combinators[i]` joins
    /// `compounds[i]` and `compounds[i + 1]`.
    pub compounds: Vec<CompoundSelector>,
    pub combinators: Vec<Combinator>,
    pub pseudo_element: Option<PseudoElement>,
    /// True when the selector contains `:has(...)` anywhere,
    /// including nested inside `:is()` / `:not()` / `:where()`
    /// arguments. The name is historical: `:has()` IS matched, by
    /// layout's `selector_matches` (record 104, descendant / child
    /// / next-sibling / subsequent-sibling relative selectors,
    /// selector lists, nesting in compounds and in
    /// `:not()` / `:is()`). What remains unimplemented is only
    /// deciding it in THIS crate: the compound-only
    /// `Selector::matches` helper below returns false for it,
    /// because that helper sees just (tag, id, classes) and cannot
    /// see the DOM around the element. Read the flag as "contains
    /// `:has()`; needs the DOM matcher", never as "never matches".
    pub has_unimplemented: bool,
}

impl Selector {
    /// Specificity as a lexicographic triple `(ids, classes, types)`:
    /// IDs; classes + attributes + pseudo-classes; types +
    /// pseudo-elements. Compared lexicographically, never as a single
    /// number — 256 classes do not beat one ID. `:is()` / `:not()` /
    /// `:has()` contribute the max of their arguments; `:where()`
    /// contributes zero.
    pub fn specificity(&self) -> (u32, u32, u32) {
        let mut spec = (0u32, 0u32, 0u32);
        for compound in &self.compounds {
            for part in &compound.parts {
                let (a, b, c) = part.specificity();
                spec.0 += a;
                spec.1 += b;
                spec.2 += c;
            }
        }
        if self.pseudo_element.is_some() {
            spec.2 += 1;
        }
        spec
    }

    /// The key selector for rule indexing (Stylo-style): the most
    /// selective simple selector of the rightmost compound —
    /// id > class/attribute/pseudo-class > type > universal. Layout
    /// buckets rules by this and tests only the matching buckets.
    pub fn key_selector(&self) -> Option<&SimpleSelector> {
        self.compounds
            .last()?
            .parts
            .iter()
            .max_by_key(|part| part.key_rank())
    }

    /// True when every part matches this element (`tag` lowercased,
    /// `id` and `classes` as given). Compound-only selectors only:
    /// any combinator, pseudo-element, `:has()`, attribute selector,
    /// or pseudo-class needing DOM/event context returns `false` —
    /// the real right-to-left matcher (wave 2, in `pluto-layout`)
    /// handles those against the DOM.
    pub fn matches(&self, tag: &str, id: Option<&str>, classes: &[&str]) -> bool {
        if self.compounds.len() != 1 || !self.combinators.is_empty() {
            return false;
        }
        if self.pseudo_element.is_some() || self.has_unimplemented {
            return false;
        }
        self.compounds[0].parts.iter().all(|part| match part {
            SimpleSelector::Universal => true,
            SimpleSelector::Type(t) => t == tag,
            SimpleSelector::Class(c) => classes.contains(&c.as_str()),
            SimpleSelector::Id(want) => id == Some(want.as_str()),
            // Attribute selectors and pseudo-classes need DOM or
            // event state this triple does not carry.
            _ => false,
        })
    }

    /// The selector as written (`div.card > a[href^="https"]:hover`,
    /// `p:nth-child(2n+1)`). Used by the DevTools inspector to
    /// show which rules matched an element — the serialiser is
    /// faithful to the parsed values, so `:nth-child(odd)` renders
    /// as `:nth-child(2n+1)` and `#ff0000` colours are unaffected
    /// (this only serialises selectors, never values).
    pub fn to_css(&self) -> String {
        let mut out = String::new();
        for (i, compound) in self.compounds.iter().enumerate() {
            if i > 0 {
                out.push_str(match self.combinators[i - 1] {
                    Combinator::Descendant => " ",
                    Combinator::Child => " > ",
                    Combinator::NextSibling => " + ",
                    Combinator::SubsequentSibling => " ~ ",
                });
            }
            for part in &compound.parts {
                out.push_str(&part.to_css());
            }
        }
        if let Some(pe) = &self.pseudo_element {
            out.push_str(&format!("::{}", pe.name()));
        }
        out
    }
}

/// Cascade origin (Cascade 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    /// The browser's own defaults ([`UA_CSS`]).
    Ua,
    /// The user's own stylesheet (not wired up yet).
    User,
    /// The document's own stylesheets (what the parser produces).
    #[default]
    Author,
}

impl Origin {
    /// Origin + importance rank, lowest first (Cascade 5 §6.1):
    /// UA normal < user normal < author normal < author `!important`
    /// < user `!important` < UA `!important`. Note the reversal:
    /// important user beats important author.
    pub fn rank(self, important: bool) -> u8 {
        match (self, important) {
            (Origin::Ua, false) => 0,
            (Origin::User, false) => 1,
            (Origin::Author, false) => 2,
            (Origin::Author, true) => 3,
            (Origin::User, true) => 4,
            (Origin::Ua, true) => 5,
        }
    }
}

/// One `property: value;` pair, plus whether it was `!important`.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub property: String,
    pub value: Value,
    pub important: bool,
}

/// A `@media` condition: `and` / `,` lists plus `max-width` /
/// `min-width` (and height) features with `px`/`em` values. Anything
/// else is kept as [`MediaCondition::Unknown`] and evaluates to
/// `None` (unknown), never silently to true or false.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCondition {
    /// A bare media type: `screen`, `print`, `all`, ...
    MediaType(String),
    /// `(max-width: 700px)` — `value` is `None` for boolean features
    /// such as `(color)`.
    Feature { name: String, value: Option<Value> },
    And(Vec<MediaCondition>),
    /// A comma list.
    Or(Vec<MediaCondition>),
    Not(Box<MediaCondition>),
    Unknown(String),
}

/// A media `resolution` value in dppx: `2dppx` / `2x` are the
/// ratio itself, `192dpi` divides by 96, `75.59dpcm` by
/// 96/2.54. A bare number (the `-webkit-device-pixel-ratio`
/// spelling) is the ratio. The value arrives as `Raw`/`Keyword`
/// (there is no resolution `Value` variant — nothing else in
/// the cascade consumes one).
fn resolution_dppx(v: &Value) -> Option<f32> {
    let text = match v {
        Value::Raw(t) | Value::Keyword(t) => t.trim().to_ascii_lowercase(),
        Value::Length(x) => return Some(*x),
        _ => return None,
    };
    for (unit, divisor) in [
        ("dppx", 1.0f32),
        ("dpcm", 96.0 / 2.54),
        ("dpi", 96.0),
        ("x", 1.0),
    ] {
        if let Some(num) = text.strip_suffix(unit) {
            return num.trim().parse::<f32>().ok().map(|n| n / divisor);
        }
    }
    text.parse::<f32>().ok()
}

impl MediaCondition {
    /// Parse a media query list. Never fails: unparseable input becomes
    /// [`MediaCondition::Unknown`].
    pub fn parse(raw: &str) -> Self {
        let text = raw.trim();
        if text.is_empty() {
            return MediaCondition::Unknown(String::new());
        }
        let comma_parts = split_top_level(text, ',');
        if comma_parts.len() > 1 {
            return MediaCondition::Or(
                comma_parts
                    .iter()
                    .map(|p| MediaCondition::parse(p))
                    .collect(),
            );
        }
        // MQ5 `or` between parenthesised conditions:
        // `(min-width: 64em) or (hover: hover)`. Without this
        // the whole query was Unknown and its rules dropped.
        let or_parts = split_top_level_keyword(text, "or");
        if or_parts.len() > 1 {
            return MediaCondition::Or(
                or_parts
                    .iter()
                    .map(|p| MediaCondition::parse(p))
                    .collect(),
            );
        }
        let and_parts = split_top_level_keyword(text, "and");
        if and_parts.len() > 1 {
            return MediaCondition::And(
                and_parts
                    .iter()
                    .map(|p| MediaCondition::parse(p))
                    .collect(),
            );
        }
        let lower = text.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("not ") {
            let rest_len = rest.len();
            let _ = rest_len;
            let inner = &text[4..];
            return MediaCondition::Not(Box::new(MediaCondition::parse(inner)));
        }
        if let Some(rest) = lower.strip_prefix("only ") {
            let _ = rest;
            return MediaCondition::parse(&text[5..]);
        }
        if text.starts_with('(') && text.ends_with(')') {
            let inner = text[1..text.len() - 1].trim();
            // Range syntax (MQ5): `(width >= 700px)`,
            // `(resolution > 1dppx)`. Encoded onto the plain
            // feature names eval already knows (`min-`/`max-`
            // for inclusive, `-gt`/`-lt` suffixes for strict).
            // The reversed form (`700px <= width`) and chained
            // ranges stay Unknown.
            for (op, make) in [
                (">=", 0u8),
                ("<=", 1),
                (">", 2),
                ("<", 3),
            ] {
                if let Some((name, value)) = inner.split_once(op) {
                    let name = name.trim().to_ascii_lowercase();
                    if matches!(
                        name.as_str(),
                        "width" | "height" | "resolution" | "device-pixel-ratio"
                            | "-webkit-device-pixel-ratio"
                    ) {
                        let name = match make {
                            0 => format!("min-{name}"),
                            1 => format!("max-{name}"),
                            2 => format!("{name}-gt"),
                            _ => format!("{name}-lt"),
                        };
                        return MediaCondition::Feature {
                            name,
                            value: Some(parse_value(value.trim())),
                        };
                    }
                }
            }
            if let Some((name, value)) = inner.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                return MediaCondition::Feature {
                    name,
                    value: if value.is_empty() {
                        None
                    } else {
                        Some(parse_value(value))
                    },
                };
            }
            return MediaCondition::Feature {
                name: inner.to_ascii_lowercase(),
                value: None,
            };
        }
        if text
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '-')
        {
            return MediaCondition::MediaType(lower);
        }
        MediaCondition::Unknown(text.to_string())
    }

    /// Evaluate against a viewport and a theme at DPR 1.
    pub fn eval(
        &self,
        viewport_width: f32,
        viewport_height: f32,
        theme: Theme,
    ) -> Option<bool> {
        self.eval_with_dpr(viewport_width, viewport_height, theme, 1.0)
    }

    /// Evaluate against a viewport, a theme and the device
    /// pixel ratio (page zoom x display scale). `None` means
    /// "cannot tell" (unknown feature or type); `em` in a feature
    /// resolves against the initial 16px font size.
    /// `prefers-color-scheme: dark` / `: light` compare against
    /// `theme`; a bare `(prefers-color-scheme)` (no value) is
    /// `None`. `resolution` / `min-` / `max-resolution` take
    /// `dppx` / `x` / `dpi` / `dpcm` (1dppx = 96dpi); the
    /// `-webkit-`/`device-pixel-ratio` spellings take a bare
    /// number. A non-positive or non-finite `dpr` reads as 1.
    pub fn eval_with_dpr(
        &self,
        viewport_width: f32,
        viewport_height: f32,
        theme: Theme,
        dpr: f32,
    ) -> Option<bool> {
        let dpr = if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 };
        match self {
            MediaCondition::MediaType(t) => match t.as_str() {
                "screen" | "all" => Some(true),
                "print" => Some(false),
                _ => None,
            },
            MediaCondition::Feature { name, value } => {
                if name == "prefers-color-scheme" {
                    return match value {
                        None => None,
                        Some(Value::Keyword(k)) if k == "dark" => {
                            Some(theme == Theme::Dark)
                        }
                        Some(Value::Keyword(k)) if k == "light" => {
                            Some(theme == Theme::Light)
                        }
                        Some(_) => None,
                    };
                }
                // Resolution features compare against the DPR,
                // not a length: `(min-resolution: 2dppx)`,
                // `(-webkit-min-device-pixel-ratio: 2)`.
                let res_name = name
                    .strip_prefix("-webkit-")
                    .unwrap_or(name.as_str());
                if res_name.contains("resolution")
                    || res_name.contains("device-pixel-ratio")
                {
                    let v = value.as_ref()?;
                    let limit = resolution_dppx(v)?;
                    return Some(match res_name {
                        "resolution" | "device-pixel-ratio" => {
                            (dpr - limit).abs() < 0.001
                        }
                        "min-resolution" | "min-device-pixel-ratio" => {
                            dpr >= limit - 0.001
                        }
                        "max-resolution" | "max-device-pixel-ratio" => {
                            dpr <= limit + 0.001
                        }
                        "resolution-gt" | "device-pixel-ratio-gt" => dpr > limit,
                        "resolution-lt" | "device-pixel-ratio-lt" => dpr < limit,
                        _ => return None,
                    });
                }
                // Desktop-truth keyword features. An unknown
                // feature evaluates to None and the WHOLE query
                // is skipped (layout's `rule_applies`), so
                // `@media (min-width: 64em) and (hover: hover)`
                // — a standard desktop-nav guard — dropped the
                // rule that hides the dropdown panel, and the
                // menu painted expanded (mozilla.org on-box
                // 2026-12-20). Pluto is a desktop browser with
                // a fine pointer and no reduced-motion /
                // forced-colors signal, so answer those
                // features honestly instead of "cannot tell".
                // Bare boolean forms follow MQ: `(hover)` means
                // hover-capable, `(prefers-reduced-motion)`
                // means reduce (false here).
                let keyword = match value {
                    Some(Value::Keyword(k)) => Some(k.as_str()),
                    Some(Value::Raw(t)) => Some(t.trim()),
                    _ => None,
                };
                let desktop = match name.as_str() {
                    "hover" | "any-hover" => Some(match keyword {
                        None => true,
                        Some("hover") => true,
                        Some("none") => false,
                        _ => return None,
                    }),
                    "pointer" | "any-pointer" => Some(match keyword {
                        None => true,
                        Some("fine") => true,
                        Some("coarse" | "none") => false,
                        _ => return None,
                    }),
                    "prefers-reduced-motion" => Some(match keyword {
                        None => false,
                        Some("no-preference") => true,
                        Some("reduce") => false,
                        _ => return None,
                    }),
                    "prefers-reduced-transparency" | "prefers-reduced-data" => {
                        Some(match keyword {
                            None => false,
                            Some("no-preference") => true,
                            Some("reduce") => false,
                            _ => return None,
                        })
                    }
                    "prefers-contrast" => Some(match keyword {
                        None => false,
                        Some("no-preference") => true,
                        Some("more" | "less" | "custom") => false,
                        _ => return None,
                    }),
                    "forced-colors" | "inverted-colors" => Some(match keyword {
                        None => false,
                        Some("none") => true,
                        Some("active" | "inverted") => false,
                        _ => return None,
                    }),
                    "display-mode" => Some(match keyword {
                        Some("browser") => true,
                        Some(
                            "fullscreen" | "standalone" | "minimal-ui"
                            | "window-controls-overlay" | "picture-in-picture",
                        ) => false,
                        _ => return None,
                    }),
                    "orientation" => Some(match keyword {
                        Some("landscape") => viewport_width >= viewport_height,
                        Some("portrait") => viewport_height > viewport_width,
                        _ => return None,
                    }),
                    "update" => Some(match keyword {
                        Some("fast") => true,
                        Some("slow" | "none") => false,
                        _ => return None,
                    }),
                    "overflow-block" | "overflow-inline" => Some(match keyword {
                        Some("scroll") => true,
                        Some("none" | "optional-paged" | "paged") => false,
                        _ => return None,
                    }),
                    "scripting" => Some(match keyword {
                        Some("enabled") => true,
                        Some("none" | "initial-only") => false,
                        _ => return None,
                    }),
                    "color-gamut" => Some(match keyword {
                        Some("srgb") => true,
                        Some("p3" | "rec2020") => false,
                        _ => return None,
                    }),
                    "dynamic-range" | "video-dynamic-range" => Some(match keyword {
                        Some("standard") => true,
                        Some("high") => false,
                        _ => return None,
                    }),
                    "environment-blending" => Some(match keyword {
                        Some("opaque") => true,
                        Some("additive" | "subtractive") => false,
                        _ => return None,
                    }),
                    _ => None,
                };
                if desktop.is_some() {
                    return desktop;
                }
                // Aspect ratio: `16/9` arrives as Raw.
                if matches!(
                    name.as_str(),
                    "aspect-ratio" | "min-aspect-ratio" | "max-aspect-ratio"
                        | "device-aspect-ratio" | "min-device-aspect-ratio"
                        | "max-device-aspect-ratio"
                ) {
                    let text = keyword?;
                    let (a, b) = text.split_once('/')?;
                    let wanted = a.trim().parse::<f32>().ok()?
                        / b.trim().parse::<f32>().ok()?;
                    if viewport_height <= 0.0 || !wanted.is_finite() {
                        return None;
                    }
                    let actual = viewport_width / viewport_height;
                    return Some(if name.starts_with("min-") {
                        actual >= wanted
                    } else if name.starts_with("max-") {
                        actual <= wanted
                    } else {
                        (actual - wanted).abs() < 0.01
                    });
                }
                // Integer features: 8 bits/color channel, no
                // monochrome, not a grid terminal.
                let int_feature = match name.as_str() {
                    "color" | "min-color" | "max-color" => Some(8.0f32),
                    "monochrome" | "min-monochrome" | "max-monochrome" | "grid" => {
                        Some(0.0)
                    }
                    _ => None,
                };
                if let Some(actual) = int_feature {
                    return Some(match value {
                        None => actual != 0.0,
                        Some(Value::Length(x)) => {
                            if name.starts_with("min-") {
                                actual >= *x
                            } else if name.starts_with("max-") {
                                actual <= *x
                            } else {
                                actual == *x
                            }
                        }
                        Some(Value::Raw(t)) => match t.trim().parse::<f32>() {
                            Ok(x) if name.starts_with("min-") => actual >= x,
                            Ok(x) if name.starts_with("max-") => actual <= x,
                            Ok(x) => actual == x,
                            Err(_) => return None,
                        },
                        Some(_) => return None,
                    });
                }
                let px = |v: &Value| -> Option<f32> {
                    match v {
                        Value::Length(x) => Some(*x),
                        Value::Em(x) => Some(x * 16.0),
                        Value::Percentage(p) => Some(p / 100.0 * viewport_width),
                        _ => None,
                    }
                };
                // Bare `(width)` / `(height)`: non-zero viewport.
                if value.is_none() {
                    return match name.as_str() {
                        "width" | "device-width" => Some(viewport_width > 0.0),
                        "height" | "device-height" => Some(viewport_height > 0.0),
                        _ => None,
                    };
                }
                let v = value.as_ref()?;
                let limit = px(v)?;
                match name.as_str() {
                    "max-width" | "max-device-width" => Some(viewport_width <= limit),
                    "min-width" | "min-device-width" => Some(viewport_width >= limit),
                    "max-height" | "max-device-height" => {
                        Some(viewport_height <= limit)
                    }
                    "min-height" | "min-device-height" => {
                        Some(viewport_height >= limit)
                    }
                    "width" | "device-width" => {
                        Some((viewport_width - limit).abs() < 0.5)
                    }
                    "height" | "device-height" => {
                        Some((viewport_height - limit).abs() < 0.5)
                    }
                    "width-gt" => Some(viewport_width > limit),
                    "width-lt" => Some(viewport_width < limit),
                    "height-gt" => Some(viewport_height > limit),
                    "height-lt" => Some(viewport_height < limit),
                    _ => None,
                }
            }
            MediaCondition::And(parts) => {
                let mut unknown = false;
                for p in parts {
                    match p.eval_with_dpr(viewport_width, viewport_height, theme, dpr) {
                        Some(false) => return Some(false),
                        None => unknown = true,
                        Some(true) => {}
                    }
                }
                if unknown {
                    None
                } else {
                    Some(true)
                }
            }
            MediaCondition::Or(parts) => {
                let mut unknown = false;
                for p in parts {
                    match p.eval_with_dpr(viewport_width, viewport_height, theme, dpr) {
                        Some(true) => return Some(true),
                        None => unknown = true,
                        Some(false) => {}
                    }
                }
                if unknown {
                    None
                } else {
                    Some(false)
                }
            }
            MediaCondition::Not(inner) => inner
                .eval_with_dpr(viewport_width, viewport_height, theme, dpr)
                .map(|b| !b),
            MediaCondition::Unknown(_) => None,
        }
    }
}

/// A raw `@supports` condition plus a best-effort evaluation for
/// `(property: value)` pairs the parser understands. Anything else
/// (`selector(...)`, unknown functions, unparseable syntax) evaluates
/// to `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportsCondition {
    pub raw: String,
}

impl SupportsCondition {
    pub fn parse(raw: &str) -> Self {
        SupportsCondition {
            raw: raw.trim().to_string(),
        }
    }

    /// Best-effort eval. A `(property: value)` pair is `Some(true)`
    /// when the property is known and the value parses to a typed
    /// (non-`Raw`) value, `Some(false)` when the property is unknown,
    /// and `None` when the value cannot be judged (e.g. a font stack
    /// kept as `Raw`). `and` / `or` / `not` combine per spec, with
    /// `None` propagating unless another branch decides the result.
    pub fn eval(&self) -> Option<bool> {
        eval_supports(&self.raw)
    }
}

/// Stage 1B: `-webkit-` prefixed aliases of properties Pluto
/// already implements unprefixed, as `(prefixed, unprefixed)`
/// pairs. Declaration parsing rewrites the property name through
/// [`normalize_property_name`] before anything else looks at it,
/// so the cascade, keyframes, and inline styles only ever see
/// the unprefixed name, and `CSS.supports` answers for the alias
/// exactly as for the real property.
///
/// Only aliases whose unprefixed property is genuinely applied
/// by the cascade belong here. Deliberately absent:
/// `-webkit-user-select`, `-webkit-appearance`, and
/// `-webkit-filter` — checked 2026-12-19, none of `user-select`,
/// `appearance`, or `filter` is modelled (only
/// `backdrop-filter` is), so aliasing them would make
/// `CSS.supports` lie. (`mask` joined 2026-12-20: the cascade
/// models mask-image/size/repeat/position and paint masks the
/// background fill — the icon pattern.) The old-flexbox `-webkit-box-*` properties
/// are not name aliases (their values need translating) and the
/// accepted no-ops (`-webkit-text-size-adjust`,
/// `-webkit-tap-highlight-color`, `-webkit-font-smoothing`) have
/// no unprefixed implementation either; both groups are handled
/// separately in `parse_declarations` / `grammar_checked_value`.
pub const WEBKIT_PROPERTY_ALIASES: &[(&str, &str)] = &[
    // Transform family.
    ("-webkit-transform", "transform"),
    ("-webkit-transform-origin", "transform-origin"),
    ("-webkit-transform-style", "transform-style"),
    ("-webkit-perspective", "perspective"),
    ("-webkit-perspective-origin", "perspective-origin"),
    ("-webkit-backface-visibility", "backface-visibility"),
    // Transition + longhands.
    ("-webkit-transition", "transition"),
    ("-webkit-transition-property", "transition-property"),
    ("-webkit-transition-duration", "transition-duration"),
    (
        "-webkit-transition-timing-function",
        "transition-timing-function",
    ),
    ("-webkit-transition-delay", "transition-delay"),
    // Animation + longhands.
    ("-webkit-animation", "animation"),
    ("-webkit-animation-name", "animation-name"),
    ("-webkit-animation-duration", "animation-duration"),
    (
        "-webkit-animation-timing-function",
        "animation-timing-function",
    ),
    ("-webkit-animation-delay", "animation-delay"),
    (
        "-webkit-animation-iteration-count",
        "animation-iteration-count",
    ),
    ("-webkit-animation-direction", "animation-direction"),
    ("-webkit-animation-fill-mode", "animation-fill-mode"),
    ("-webkit-animation-play-state", "animation-play-state"),
    // Box / paint properties with typed parsers or cascade arms.
    ("-webkit-clip-path", "clip-path"),
    // Mask family (2026-12-20): `-webkit-mask*` is how most
    // sites still spell the icon-mask pattern.
    ("-webkit-mask", "mask"),
    ("-webkit-mask-image", "mask-image"),
    ("-webkit-mask-size", "mask-size"),
    ("-webkit-mask-repeat", "mask-repeat"),
    ("-webkit-mask-position", "mask-position"),
    ("-webkit-backdrop-filter", "backdrop-filter"),
    ("-webkit-box-sizing", "box-sizing"),
    ("-webkit-border-radius", "border-radius"),
    (
        "-webkit-border-top-left-radius",
        "border-top-left-radius",
    ),
    (
        "-webkit-border-top-right-radius",
        "border-top-right-radius",
    ),
    (
        "-webkit-border-bottom-right-radius",
        "border-bottom-right-radius",
    ),
    (
        "-webkit-border-bottom-left-radius",
        "border-bottom-left-radius",
    ),
    ("-webkit-box-shadow", "box-shadow"),
    ("-webkit-line-clamp", "line-clamp"),
    // 2012 flexbox longhands (the `-webkit-box-*` 2009 syntax is
    // translated by value in `parse_declarations`).
    ("-webkit-flex", "flex"),
    ("-webkit-flex-direction", "flex-direction"),
    ("-webkit-flex-wrap", "flex-wrap"),
    ("-webkit-flex-grow", "flex-grow"),
    ("-webkit-flex-shrink", "flex-shrink"),
    ("-webkit-flex-basis", "flex-basis"),
    ("-webkit-justify-content", "justify-content"),
    ("-webkit-align-items", "align-items"),
    ("-webkit-align-content", "align-content"),
    ("-webkit-align-self", "align-self"),
    ("-webkit-order", "order"),
    // Grid longhands.
    ("-webkit-grid-template-columns", "grid-template-columns"),
    ("-webkit-grid-template-rows", "grid-template-rows"),
    ("-webkit-grid-template-areas", "grid-template-areas"),
    ("-webkit-grid-column", "grid-column"),
    ("-webkit-grid-row", "grid-row"),
    ("-webkit-grid-area", "grid-area"),
    ("-webkit-grid-column-start", "grid-column-start"),
    ("-webkit-grid-column-end", "grid-column-end"),
    ("-webkit-grid-row-start", "grid-row-start"),
    ("-webkit-grid-row-end", "grid-row-end"),
    ("-webkit-grid-auto-flow", "grid-auto-flow"),
    ("-webkit-grid-auto-rows", "grid-auto-rows"),
    ("-webkit-grid-auto-columns", "grid-auto-columns"),
];

/// The unprefixed name for a `-webkit-` alias in
/// [`WEBKIT_PROPERTY_ALIASES`], or `property` unchanged. Input is
/// expected lowercased (declaration parsing lowercases first);
/// callers with raw text should lowercase before calling.
pub fn normalize_property_name<'a>(property: &'a str) -> &'a str {
    WEBKIT_PROPERTY_ALIASES
        .iter()
        .find(|(prefixed, _)| *prefixed == property)
        .map(|(_, unprefixed)| *unprefixed)
        .unwrap_or(property)
}

/// Properties accepted as known no-ops (Stage 1B): retained as
/// declarations under their own name, dropped by the cascade
/// (which has no arm for them), and reported supported by
/// `CSS.supports` for grammatically valid values. Each is a
/// rendering hint Pluto either already satisfies or has no
/// surface for: text autosizing (no mobile text inflation),
/// tap highlight (no touch tap flash), font smoothing (the
/// rasteriser's antialiasing is not switchable per element).
/// `text-size-adjust` is the standard spelling of the first.
pub const KNOWN_NOOP_PROPERTIES: &[&str] = &[
    "-webkit-text-size-adjust",
    "text-size-adjust",
    "-webkit-tap-highlight-color",
    "-webkit-font-smoothing",
];

/// Old-flexbox (2009) `-webkit-box-*` properties whose values
/// `parse_declarations` translates to modern flexbox. Listed so
/// `CSS.supports` and the style Proxy recognise them; they are
/// not name aliases (see [`WEBKIT_PROPERTY_ALIASES`]).
pub const WEBKIT_BOX_PROPERTIES: &[&str] = &[
    "-webkit-box-orient",
    "-webkit-box-direction",
    "-webkit-box-pack",
    "-webkit-box-align",
    "-webkit-box-flex",
    "-webkit-box-lines",
    "-webkit-box-ordinal-group",
];

/// Properties the parser recognises for `@supports` evaluation and
/// for the `font` shorthand's keyword checks. This is a judgement
/// list, not an exhaustive CSS property table.
pub const KNOWN_PROPERTIES: &[&str] = &[
    "display",
    "position",
    "top",
    "right",
    "bottom",
    "left",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border",
    "border-radius",
    "border-collapse",
    "border-spacing",
    "caption-side",
    "table-layout",
    "word-break",
    "box-shadow",
    "box-sizing",
    "color",
    "background",
    // Record 129: `background-blend-mode` / `mix-blend-mode` —
    // Compositing Level 1 blend keywords; the cascade models
    // both (see `ComputedStyle`), and `supports_declaration`
    // validates their grammars below.
    "background-blend-mode",
    "background-color",
    "background-image",
    "background-size",
    "background-repeat",
    "background-position",
    // Mask family (2026-12-20, icon-mask pattern).
    "mask",
    "mask-image",
    "mask-size",
    "mask-repeat",
    "mask-position",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "line-height",
    "text-align",
    "text-decoration",
    "white-space",
    "vertical-align",
    "overflow",
    "overflow-x",
    "overflow-y",
    "overscroll-behavior",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "flex",
    "flex-direction",
    "flex-wrap",
    "flex-grow",
    "flex-shrink",
    "flex-basis",
    "justify-content",
    "align-items",
    "align-content",
    "place-items",
    "place-content",
    "place-self",
    "grid",
    "grid-template-columns",
    "grid-template-rows",
    "grid-column",
    "grid-row",
    "grid-area",
    "grid-auto-flow",
    "gap",
    "grid-gap",
    "row-gap",
    "column-gap",
    "column-count",
    "column-width",
    "columns",
    "column-rule",
    "break-inside",
    "list-style",
    "list-style-type",
    "float",
    "clear",
    "visibility",
    "text-overflow",
    "line-clamp",
    "-webkit-line-clamp",
    "clip-path",
    "clip-rule",
    "text-anchor",
    "dominant-baseline",
    "backdrop-filter",
    "object-fit",
    "object-position",
    "opacity",
    "z-index",
    "cursor",
    "transform",
    "transform-origin",
    "transform-box",
    // Record 181: 3D transform properties (2D projection).
    "transform-style",
    "perspective",
    "perspective-origin",
    "backface-visibility",
    "will-change",
    "transition",
    "transition-property",
    "transition-duration",
    "transition-timing-function",
    "transition-delay",
    "transition-behavior",
    "animation",
    "animation-name",
    "animation-duration",
    "animation-timing-function",
    "animation-delay",
    "animation-iteration-count",
    "animation-direction",
    "animation-fill-mode",
    "animation-play-state",
    "inset",
    "content",
    // Record 126: the properties `set_property_from` (the
    // cascade's inventory, in pluto-layout) handles but this list
    // lacked — border longhands/logicals, margin/padding/inset
    // logicals, grid placement, and the rest. `@supports` and
    // `CSS.supports` read this list, so a stale entry here made
    // them answer `false` for properties the engine applies.
    "align-self",
    "aspect-ratio",
    "border-block-end",
    "border-block-end-color",
    "border-block-end-style",
    "border-block-end-width",
    "border-block-start",
    "border-block-start-color",
    "border-block-start-style",
    "border-block-start-width",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-color",
    "border-end-end-radius",
    "border-end-start-radius",
    "border-inline-end",
    "border-inline-end-color",
    "border-inline-end-style",
    "border-inline-end-width",
    "border-inline-start",
    "border-inline-start-color",
    "border-inline-start-style",
    "border-inline-start-width",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-start-end-radius",
    "border-start-start-radius",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "border-width",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "direction",
    // Record 129: `empty-cells` / `isolation` — the WPT
    // interpolation harness gates on `CSS.supports` for them, and
    // the layout cascade models both (see `ComputedStyle`).
    "empty-cells",
    "isolation",
    "grid-auto-columns",
    "grid-auto-rows",
    "grid-column-end",
    "grid-column-start",
    "grid-row-end",
    "grid-row-start",
    "grid-template-areas",
    "inset-block",
    "inset-block-end",
    "inset-block-start",
    "inset-inline",
    "inset-inline-end",
    "inset-inline-start",
    "justify-items",
    "justify-self",
    "letter-spacing",
    "margin-block",
    "margin-block-end",
    "margin-block-start",
    "margin-inline",
    "margin-inline-end",
    "margin-inline-start",
    // Record 129: `mix-blend-mode` — see the
    // `background-blend-mode` note above.
    "mix-blend-mode",
    "order",
    "overflow-wrap",
    "padding-block",
    "padding-block-end",
    "padding-block-start",
    "padding-inline",
    "padding-inline-end",
    "padding-inline-start",
    "pointer-events",
    "stop-color",
    "stroke",
    "stroke-width",
    "table-caption",
    "table-column-group",
    "table-footer-group",
    "table-header-group",
    "table-row-group",
    "text-indent",
    "text-transform",
    "word-spacing",
    "word-wrap",
    // Stage 1B: every `-webkit-` alias of an implemented
    // property (see `WEBKIT_PROPERTY_ALIASES` — a test keeps
    // this list and that table in sync), the old-flexbox
    // `-webkit-box-*` properties, and the accepted no-ops.
    // Listing the prefixed spellings here is what lets the
    // style Proxy accept `el.style.webkitTransform` and store
    // it in the style text, where declaration parsing then
    // normalises it to the unprefixed name for the cascade.
    "-webkit-transform",
    "-webkit-transform-origin",
    "-webkit-transform-style",
    "-webkit-perspective",
    "-webkit-perspective-origin",
    "-webkit-backface-visibility",
    "-webkit-mask",
    "-webkit-mask-image",
    "-webkit-mask-size",
    "-webkit-mask-repeat",
    "-webkit-mask-position",
    "-webkit-transition",
    "-webkit-transition-property",
    "-webkit-transition-duration",
    "-webkit-transition-timing-function",
    "-webkit-transition-delay",
    "-webkit-animation",
    "-webkit-animation-name",
    "-webkit-animation-duration",
    "-webkit-animation-timing-function",
    "-webkit-animation-delay",
    "-webkit-animation-iteration-count",
    "-webkit-animation-direction",
    "-webkit-animation-fill-mode",
    "-webkit-animation-play-state",
    "-webkit-clip-path",
    "-webkit-backdrop-filter",
    "-webkit-box-sizing",
    "-webkit-border-radius",
    "-webkit-border-top-left-radius",
    "-webkit-border-top-right-radius",
    "-webkit-border-bottom-right-radius",
    "-webkit-border-bottom-left-radius",
    "-webkit-box-shadow",
    "-webkit-flex",
    "-webkit-flex-direction",
    "-webkit-flex-wrap",
    "-webkit-flex-grow",
    "-webkit-flex-shrink",
    "-webkit-flex-basis",
    "-webkit-justify-content",
    "-webkit-align-items",
    "-webkit-align-content",
    "-webkit-align-self",
    "-webkit-order",
    "-webkit-grid-template-columns",
    "-webkit-grid-template-rows",
    "-webkit-grid-template-areas",
    "-webkit-grid-column",
    "-webkit-grid-row",
    "-webkit-grid-area",
    "-webkit-grid-column-start",
    "-webkit-grid-column-end",
    "-webkit-grid-row-start",
    "-webkit-grid-row-end",
    "-webkit-grid-auto-flow",
    "-webkit-grid-auto-rows",
    "-webkit-grid-auto-columns",
    "-webkit-box-orient",
    "-webkit-box-direction",
    "-webkit-box-pack",
    "-webkit-box-align",
    "-webkit-box-flex",
    "-webkit-box-lines",
    "-webkit-box-ordinal-group",
    "-webkit-text-size-adjust",
    "text-size-adjust",
    "-webkit-tap-highlight-color",
    "-webkit-font-smoothing",
];

/// `CSS.supports(property, value)` — the two-argument form
/// (record 126). True iff the property is one the engine knows
/// AND the value parses to a typed value (not `Raw`). This is the
/// declaration branch of `eval_supports`, which is what `@supports
/// (prop: value)` uses — the two entry points now agree.
/// Compositing Level 1 `<blend-mode>` keywords (record 129).
/// `plus-lighter` is `mix-blend-mode`-only per the spec — it is
/// not a valid `background-blend-mode` layer.
pub const BLEND_MODE_KEYWORDS: &[&str] = &[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
];

/// CSS-wide keywords, valid for every property.
fn is_css_wide_keyword(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

/// Grammar validation for the properties whose values
/// `parse_value` cannot judge (record 129): `Some(valid)` when
/// the property is grammar-checked, `None` to fall through to
/// the generic `parse_value` gate. `parse_value` accepts any
/// single keyword (so it cannot tell a valid blend mode from
/// `foo`) and returns `Raw` for the comma-separated
/// `background-blend-mode` list.
///
/// Public so the style Proxy (`pluto-js`) validates IDL
/// attribute writes with the same grammar as `CSS.supports`.
pub fn grammar_checked_value(prop: &str, value: &str) -> Option<bool> {
    if is_css_wide_keyword(value) {
        return Some(true);
    }
    // Stage 1B: a `-webkit-` alias is judged by the unprefixed
    // property's grammar (`-webkit-transform: matrix(1, 2)` is
    // rejected exactly like `transform: matrix(1, 2)`).
    let prop = normalize_property_name(prop);
    let lower = value.trim().to_ascii_lowercase();
    match prop {
        "background-blend-mode" => Some(
            !lower.trim().is_empty()
                && lower
                    .split(',')
                    .map(str::trim)
                    .all(|part| BLEND_MODE_KEYWORDS.contains(&part)),
        ),
        "mix-blend-mode" => Some(
            BLEND_MODE_KEYWORDS.contains(&lower.as_str()) || lower == "plus-lighter",
        ),
        "isolation" => Some(matches!(lower.as_str(), "auto" | "isolate")),
        "empty-cells" => Some(matches!(lower.as_str(), "show" | "hide")),
        "transform-style" => Some(matches!(lower.as_str(), "flat" | "preserve-3d")),
        "backface-visibility" => Some(matches!(lower.as_str(), "visible" | "hidden")),
        "perspective" => Some(
            lower == "none"
                || matches!(
                    parse_value(value),
                    Value::Length(v) | Value::Em(v) | Value::Rem(v)
                        | Value::Vh(v) | Value::Vw(v)
                        if v >= 0.0
                )
                || matches!(parse_value(value), Value::Calc(_)),
        ),
        // Record 181: a transform list is valid iff it parses
        // as one (the style Proxy and CSS.supports share this,
        // so `el.style.transform = "matrix(1, 2)"` is rejected
        // instead of stored verbatim).
        "transform" => Some(
            lower == "none" || parse_transform_list(value).is_some(),
        ),
        // Origins: 1-3 (transform) / 1-4 (perspective, keyword
        // offsets) components, each a keyword, length,
        // percentage, or calc().
        "transform-origin" | "perspective-origin" => {
            let toks: Vec<&str> = value.split_whitespace().collect();
            let max = if prop == "transform-origin" { 3 } else { 4 };
            Some(
                !toks.is_empty()
                    && toks.len() <= max
                    && toks.iter().all(|t| {
                        matches!(
                            t.to_ascii_lowercase().as_str(),
                            "left" | "center" | "right" | "top" | "bottom"
                        ) || matches!(
                            parse_value(t),
                            Value::Length(_)
                                | Value::Percentage(_)
                                | Value::Em(_)
                                | Value::Rem(_)
                                | Value::Vh(_)
                                | Value::Vw(_)
                                | Value::Calc(_)
                        )
                    }),
            )
        }
        "float" => Some(matches!(
            lower.as_str(),
            "none" | "left" | "right" | "inline-start" | "inline-end"
        )),
        "clear" => Some(matches!(
            lower.as_str(),
            "none" | "left" | "right" | "both" | "inline-start" | "inline-end"
        )),
        // Stage 1B: old-flexbox `-webkit-box-*` values — the
        // exact keyword sets `parse_declarations` translates.
        "-webkit-box-orient" => Some(matches!(
            lower.as_str(),
            "horizontal" | "vertical" | "inline-axis" | "block-axis"
        )),
        "-webkit-box-direction" => {
            Some(matches!(lower.as_str(), "normal" | "reverse"))
        }
        "-webkit-box-pack" => Some(matches!(
            lower.as_str(),
            "start" | "end" | "center" | "justify"
        )),
        "-webkit-box-align" => Some(matches!(
            lower.as_str(),
            "start" | "end" | "center" | "baseline" | "stretch"
        )),
        "-webkit-box-flex" => Some(
            lower
                .parse::<f32>()
                .is_ok_and(|n| n.is_finite() && n >= 0.0),
        ),
        "-webkit-box-lines" => {
            Some(matches!(lower.as_str(), "single" | "multiple"))
        }
        "-webkit-box-ordinal-group" => Some(
            lower
                .parse::<i64>()
                .is_ok_and(|n| n >= 1),
        ),
        // Stage 1B: accepted no-ops (see
        // `KNOWN_NOOP_PROPERTIES`) — supported for their real
        // value grammars, not for arbitrary text.
        "-webkit-text-size-adjust" | "text-size-adjust" => Some(
            matches!(lower.as_str(), "auto" | "none")
                || matches!(parse_value(value), Value::Percentage(v) if v >= 0.0),
        ),
        "-webkit-tap-highlight-color" => Some(matches!(
            parse_value(value),
            Value::Color(..)
                | Value::ColorA(..)
                | Value::ColorVar { .. }
                | Value::ColorMix { .. }
                | Value::SystemColor(_)
                | Value::Var { .. }
        ) || lower == "transparent"
            || lower == "currentcolor"),
        "-webkit-font-smoothing" => Some(matches!(
            lower.as_str(),
            "auto" | "none" | "antialiased" | "subpixel-antialiased"
        )),
        _ => None,
    }
}

pub fn supports_declaration(property: &str, value: &str) -> bool {
    let prop = property.trim().to_ascii_lowercase();
    let value = value.trim();
    if prop.is_empty() || value.is_empty() {
        return false;
    }
    if !KNOWN_PROPERTIES.contains(&prop.as_str()) {
        return false;
    }
    // Record 129: grammar-checked properties first (see
    // `grammar_checked_value`) — the generic gate below would
    // accept any single keyword and reject the blend-mode list.
    // Stage 1B: `grammar_checked_value` normalises `-webkit-`
    // aliases, so an alias is judged by the real grammar.
    if let Some(valid) = grammar_checked_value(&prop, value) {
        return valid;
    }
    // Stage 1B: properties whose values only their dedicated
    // declaration parser can judge — `parse_value` leaves the
    // multi-token forms `Raw`, which used to make
    // `CSS.supports("animation", "spin 1s")` (and its
    // `-webkit-` alias) answer false for an implemented
    // shorthand. A `var()` value cannot be judged statically
    // and is accepted, as the generic gate accepted it before.
    let normalized = normalize_property_name(&prop);
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("var(") {
        return true;
    }
    match normalized {
        "display" => {
            // The `-webkit-` display values declaration parsing
            // translates to flex/inline-flex (Stage 1B); other
            // values keep the generic keyword gate.
            matches!(
                lower.as_str(),
                "-webkit-box" | "-webkit-inline-box" | "-webkit-flex"
                    | "-webkit-inline-flex"
            ) || !matches!(parse_value(value), Value::Raw(_))
        }
        "transition" => parse_transition_shorthand(value).is_some_and(|list| {
            list.iter().all(|t| {
                t.property == "all"
                    || t.property == "none"
                    || t.property.starts_with("--")
                    || KNOWN_PROPERTIES.contains(&t.property.as_str())
            })
        }),
        "animation" => parse_animation_shorthand(value).is_some_and(|list| {
            list.iter().all(|a| {
                !a.name.is_empty()
                    && a.name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        }),
        "backdrop-filter" => parse_backdrop_filter(value).is_some(),
        "clip-path" => parse_clip_path(value).is_some(),
        "box-shadow" => parse_box_shadow(value).is_some(),
        // `calc()` radii stay supported via the generic gate.
        "border-radius" => {
            parse_border_radius(value).is_some()
                || !matches!(parse_value(value), Value::Raw(_))
        }
        _ => !matches!(parse_value(value), Value::Raw(_)),
    }
}

/// `CSS.supports(condition)` — the one-argument form (record 126).
/// Evaluates the condition the way `@supports` does; a condition
/// that is unparseable or unknown is unsupported (`false`).
pub fn supports_condition(condition: &str) -> bool {
    eval_supports(condition).unwrap_or(false)
}

fn eval_supports(text: &str) -> Option<bool> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("not ") {
        let _ = rest;
        return eval_supports(&text[4..]).map(|b| !b);
    }
    let and_parts = split_top_level_keyword(text, "and");
    if and_parts.len() > 1 {
        let mut unknown = false;
        for p in &and_parts {
            match eval_supports(p) {
                Some(false) => return Some(false),
                None => unknown = true,
                Some(true) => {}
            }
        }
        return if unknown { None } else { Some(true) };
    }
    let or_parts = split_top_level_keyword(text, "or");
    if or_parts.len() > 1 {
        let mut unknown = false;
        for p in &or_parts {
            match eval_supports(p) {
                Some(true) => return Some(true),
                None => unknown = true,
                Some(false) => {}
            }
        }
        return if unknown { None } else { Some(false) };
    }
    if text.starts_with('(') && text.ends_with(')') && balanced_parens(text) {
        let inner = text[1..text.len() - 1].trim();
        let inner_lower = inner.to_ascii_lowercase();
        if inner_lower.starts_with("selector(") || inner_lower.starts_with("font-tech(") {
            return None;
        }
        if let Some((prop, value)) = split_top_level_once(inner, ':') {
            let prop = prop.trim().to_ascii_lowercase();
            let value = value.trim();
            if value.is_empty() {
                return Some(false);
            }
            if !KNOWN_PROPERTIES.contains(&prop.as_str()) {
                return Some(false);
            }
            // Record 129: route through the same declaration
            // gate as the two-argument form, so the blend-mode
            // grammars are judged identically in both forms.
            return Some(supports_declaration(&prop, value));
        }
        return None;
    }
    None
}

fn balanced_parens(text: &str) -> bool {
    let mut depth = 0i32;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// One `@import` rule. Fetching is the integration's job, not the
/// parser's: this only records what was imported, from where, and
/// under what conditions. `layer` is `Some("")` for the anonymous
/// `layer` keyword, `Some(name)` for `layer(name)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Import {
    pub url: String,
    pub layer: Option<String>,
    pub supports: Option<String>,
    pub media: Option<String>,
}

/// One `@font-face` descriptor block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontFace {
    pub family: Option<String>,
    pub src: Option<String>,
    pub unicode_range: Option<String>,
    pub display: Option<String>,
    pub weight: Option<String>,
    pub style: Option<String>,
}

/// One entry of a `@font-face` `src` list (Stage 3 text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceSource {
    /// `local("Family Name")` — an installed family, no fetch.
    Local(String),
    /// `url(...)` with its `format(...)` hint when declared.
    Url { url: String, format: Option<String> },
}

impl FontFaceSource {
    /// Fetch preference: formats Pluto can actually decode first
    /// (plain SFNT, then WOFF1), WOFF2 last — it is fetched only
    /// when nothing decodable is offered, and then reported as
    /// unsupported rather than silently mangled. `local(...)` is
    /// preferred over every fetch when listed, per CSS Fonts
    /// source order semantics for installed faces. Lower is better;
    /// ties keep author order (the caller stable-sorts).
    pub fn preference(&self) -> u8 {
        match self {
            FontFaceSource::Local(_) => 0,
            FontFaceSource::Url { url, format } => {
                let hint = format
                    .as_deref()
                    .map(|f| f.to_ascii_lowercase())
                    .unwrap_or_else(|| {
                        let lower = url.to_ascii_lowercase();
                        let path = lower.split(['?', '#']).next().unwrap_or("");
                        path.rsplit('.').next().unwrap_or("").to_string()
                    });
                match hint.as_str() {
                    "truetype" | "opentype" | "ttf" | "otf" | "ttc" | "collection" => 1,
                    "woff" => 2,
                    "woff2" => 4,
                    _ => 3,
                }
            }
        }
    }
}

impl FontFace {
    /// The `src` descriptor parsed into sources, in author order.
    pub fn sources(&self) -> Vec<FontFaceSource> {
        let Some(src) = self.src.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in split_top_level(src, ',') {
            let entry = entry.trim();
            let lower = entry.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("local(") {
                let inner = &entry[entry.len() - rest.len()..];
                let name = inner
                    .trim_end_matches(')')
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .trim()
                    .to_string();
                if !name.is_empty() {
                    out.push(FontFaceSource::Local(name));
                }
                continue;
            }
            // url(...) [format(...)] [tech(...)]
            let Some(url_start) = lower.find("url(") else {
                continue;
            };
            let after = &entry[url_start + 4..];
            let Some(end) = after.find(')') else {
                continue;
            };
            let url = after[..end]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim()
                .to_string();
            if url.is_empty() {
                continue;
            }
            let tail = after[end + 1..].to_ascii_lowercase();
            let format = tail.find("format(").and_then(|pos| {
                let rest = &after[end + 1 + pos + 7..];
                let close = rest.find(')')?;
                Some(
                    rest[..close]
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .trim()
                        .to_string(),
                )
            });
            out.push(FontFaceSource::Url { url, format });
        }
        out
    }

    /// The source Pluto should use: best decodable format, author
    /// order breaking ties (see [`FontFaceSource::preference`]).
    pub fn best_source(&self) -> Option<FontFaceSource> {
        let mut sources = self.sources();
        sources.sort_by_key(|s| s.preference());
        sources.into_iter().next()
    }

    /// `font-weight` descriptor as a range: `400`, `bold`, or the
    /// variable-font form `100 900`. Defaults to `(400, 400)`.
    pub fn weight_range(&self) -> (u16, u16) {
        let parse = |tok: &str| -> Option<u16> {
            match tok {
                "normal" => Some(400),
                "bold" => Some(700),
                _ => tok.parse::<f32>().ok().map(|n| n.clamp(1.0, 1000.0) as u16),
            }
        };
        let Some(raw) = self.weight.as_deref() else {
            return (400, 400);
        };
        let nums: Vec<u16> = raw.split_whitespace().filter_map(parse).collect();
        match nums.as_slice() {
            [a] => (*a, *a),
            [a, b, ..] => ((*a).min(*b), (*a).max(*b)),
            [] => (400, 400),
        }
    }

    /// `font-style` descriptor keyword (`normal` default; an
    /// `oblique <angle>` descriptor reports `oblique`).
    pub fn style_keyword(&self) -> &'static str {
        match self.style.as_deref().map(str::trim) {
            Some(s) if s.starts_with("italic") => "italic",
            Some(s) if s.starts_with("oblique") => "oblique",
            _ => "normal",
        }
    }

    /// `unicode-range` descriptor as inclusive codepoint ranges
    /// (`U+0025-00FF`, `U+4??` wildcards, single codepoints).
    /// Empty when the descriptor is absent (full range).
    pub fn unicode_ranges(&self) -> Vec<(u32, u32)> {
        let Some(raw) = self.unicode_range.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in raw.split(',') {
            let entry = entry.trim();
            let Some(hex) = entry
                .strip_prefix("U+")
                .or_else(|| entry.strip_prefix("u+"))
            else {
                continue;
            };
            if let Some((lo, hi)) = hex.split_once('-') {
                if let (Ok(lo), Ok(hi)) = (
                    u32::from_str_radix(lo.trim(), 16),
                    u32::from_str_radix(hi.trim(), 16),
                ) {
                    out.push((lo.min(hi), lo.max(hi)));
                }
            } else if hex.contains('?') {
                let lo = u32::from_str_radix(&hex.replace('?', "0"), 16).unwrap_or(0);
                let hi = u32::from_str_radix(&hex.replace('?', "F"), 16).unwrap_or(0);
                out.push((lo, hi));
            } else if let Ok(cp) = u32::from_str_radix(hex.trim(), 16) {
                out.push((cp, cp));
            }
        }
        out
    }
}

/// One `@keyframes` rule: name plus its parsed steps (M6 Rec 10:
/// the raw blob is gone — steps carry selectors + declarations).
/// No consumer runs animations yet (the engine is a later phase),
/// but the structure is what it will read.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    pub name: String,
    pub steps: Vec<KeyframeStep>,
}

/// One `selector, selector { declarations }` rule, with its cascade
/// data attached. `media` / `supports` are the conditions of the
/// enclosing `@media` / `@supports` group rules, if any — rules are
/// NOT flattened at parse time, because viewport/feature state can
/// change after parsing.
#[derive(Debug, Clone, Default)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    pub origin: Origin,
    /// Cascade layer name, or `None` for unlayered rules. Unlayered
    /// rules beat layered rules for normal declarations.
    pub layer: Option<String>,
    /// Global sequence across the whole stylesheet, in document order
    /// (UA sheet: 0..). Last of equal key wins.
    pub source_order: u32,
    pub media: Option<MediaCondition>,
    pub supports: Option<String>,
}

impl Rule {
    /// The cascade sort key for one declaration of this rule, as a
    /// [`CascadeKey`]. `layer_order` is resolved by the caller from
    /// [`Stylesheet::layer_order`]: higher wins for normal
    /// declarations, unlayered is `i32::MAX`. (For `!important`
    /// declarations the layer order reverses — the caller must invert
    /// it; see Cascade 5.) Specificity here is the max over the
    /// rule's selectors; the per-matching-selector key is the
    /// layout pass's job.
    pub fn sort_key(&self, decl: &Declaration, layer_order: i32, inline: bool) -> CascadeKey {
        CascadeKey::new(self, decl, layer_order, inline)
    }
}

/// The cascade sort key for one declaration: `(origin rank,
/// important, layer order, inline, specificity, source order)`,
/// compared lexicographically — only consult the next criterion on a
/// tie. Higher wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CascadeKey {
    pub origin_rank: u8,
    pub important: bool,
    pub layer_order: i32,
    pub inline: bool,
    pub specificity: (u32, u32, u32),
    pub source_order: u32,
}

impl CascadeKey {
    pub fn new(rule: &Rule, decl: &Declaration, layer_order: i32, inline: bool) -> Self {
        let (origin_rank, important, lo, inl, specificity, source_order) =
            sort_key(rule, decl, layer_order, inline);
        CascadeKey {
            origin_rank,
            important,
            layer_order: lo,
            inline: inl,
            specificity,
            source_order,
        }
    }
}

/// The cascade sort key for one declaration of `rule`, as a plain
/// tuple: `(origin rank, important, layer order, inline,
/// specificity, source order)`. See [`CascadeKey`] for the layer
/// order convention and the max-specificity approximation.
pub fn sort_key(
    rule: &Rule,
    decl: &Declaration,
    layer_order: i32,
    inline: bool,
) -> (u8, bool, i32, bool, (u32, u32, u32), u32) {
    let specificity = rule
        .selectors
        .iter()
        .map(|s| s.specificity())
        .max()
        .unwrap_or((0, 0, 0));
    (
        rule.origin.rank(decl.important),
        decl.important,
        layer_order,
        inline,
        specificity,
        rule.source_order,
    )
}

/// A parsed stylesheet: rules in source order (cascade order is
/// applied by the styler, not stored here), plus what was skipped and
/// why, plus the at-rule data the styler and loader need.
#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    /// The `rules_by_pseudo_class` index (Stage 8 Rec 9): which
    /// rules mention `:hover` / `:active` / `:focus`, and how far
    /// a state change on one element can reach. It also carries
    /// the Stage 10 Rec 4 `:has()` argument inventory
    /// (`PseudoClassIndex::has`). Rebuilt by
    /// [`Stylesheet::rebuild_pseudo_class_index`], which parsing
    /// and sheet merging call; pushing rules into `rules` by hand
    /// must rebuild it too, or hover/active/focus restyles will
    /// miss rules.
    pub pseudo_class_index: PseudoClassIndex,
    /// Human-readable notes for every skipped rule, declaration, or
    /// at-rule. Empty means the whole sheet parsed cleanly.
    pub errors: Vec<String>,
    /// Cascade layer names in declaration order (first declaration
    /// fixes the order). Block-form `@layer` also declares here.
    pub layers: Vec<String>,
    /// `@import` records, in document order. Fetching is not done here.
    pub imports: Vec<Import>,
    /// `@font-face` descriptor blocks, in document order.
    pub font_faces: Vec<FontFace>,
    /// `@keyframes` rules, in document order (name + parsed steps).
    pub keyframes: Vec<Keyframes>,
}

impl Stylesheet {
    /// Parse CSS text. Never fails outright: malformed rules are
    /// skipped and recorded in [`Stylesheet::errors`].
    pub fn parse(css: &str) -> Self {
        Self::parse_with_origin(css, Origin::Author)
    }

    /// Parse the built-in UA stylesheet ([`UA_CSS`]) with origin
    /// [`Origin::Ua`] and `source_order` starting at 0. This replaces
    /// the hardcoded defaults previously kept in `pluto-layout`.
    pub fn ua() -> Stylesheet {
        Self::ua_with_scripting(true)
    }

    /// The UA stylesheet for a view with scripting on or off
    /// (record 171, no-JS mode). Identical to [`Stylesheet::ua`]
    /// except the hidden-elements rule: with scripting off,
    /// `<noscript>` contents parse as real elements and must
    /// render, so `noscript` leaves the `display: none` list
    /// (the HTML rendering rules apply that rule only when
    /// scripting is enabled). Everything else — including
    /// `script` staying hidden — is unchanged.
    pub fn ua_with_scripting(scripting_enabled: bool) -> Stylesheet {
        // Record 175: parsed once, cloned after — the style
        // flush resolves per `getComputedStyle` read, and
        // re-parsing the UA sheet each time was a measurable
        // slice of the script budget on the WPT harness.
        static CACHE: std::sync::OnceLock<(Stylesheet, Stylesheet)> =
            std::sync::OnceLock::new();
        let (scripting, no_scripting) = CACHE.get_or_init(|| {
            let css = UA_CSS.replace(
                "head, title, style, script, meta, link, base, noscript { display: none; }",
                "head, title, style, script, meta, link, base { display: none; }",
            );
            debug_assert_ne!(css, UA_CSS, "UA hidden-elements rule drifted from ua_with_scripting");
            (
                Self::parse_with_origin(UA_CSS, Origin::Ua),
                Self::parse_with_origin(&css, Origin::Ua),
            )
        });
        if scripting_enabled {
            scripting.clone()
        } else {
            no_scripting.clone()
        }
    }

    fn parse_with_origin(css: &str, origin: Origin) -> Self {
        let mut sheet = Stylesheet::default();
        let mut order = 0u32;
        let mut seen_rule = false;
        let ctx = RuleCtx::default();
        // Comments are stripped in preprocessing (see
        // `strip_comments`); the recursive `parse_rules` calls
        // below receive already-clean block text.
        let css = strip_comments(css);
        parse_rules(&css, &mut sheet, &mut order, &ctx, origin, &mut seen_rule, true);
        sheet.rebuild_pseudo_class_index();
        sheet
    }

    /// Rebuild the [`PseudoClassIndex`] from the current rules
    /// (Stage 8 Rec 9). Call after pushing rules by hand; parsing
    /// and sheet merging call it already.
    pub fn rebuild_pseudo_class_index(&mut self) {
        self.pseudo_class_index = PseudoClassIndex::for_rules(&self.rules);
    }

    /// Resolve a layer name to its sort position: the index in
    /// [`Stylesheet::layers`] (later-declared wins for normal
    /// declarations), `i32::MAX` for unlayered rules, and
    /// `layers.len()` for a name that was never declared (defensive;
    /// block-form `@layer` always declares first).
    pub fn layer_order(&self, layer: &Option<String>) -> i32 {
        match layer {
            None => i32::MAX,
            Some(name) => self
                .layers
                .iter()
                .position(|l| l == name)
                .map(|i| i as i32)
                .unwrap_or(self.layers.len() as i32),
        }
    }

    /// Every `background-image` URL this sheet references, in rule
    /// order, deduped (Stage 11 Rec 3): `background-image:
    /// url(...)` declarations (typed [`Value::Url`]) plus URLs
    /// hiding in `background` shorthand values (scanned with
    /// [`extract_css_urls`]). The worker fetches + decodes these
    /// through the image pipeline, so a background image is a
    /// resource like any other — `none` contributes nothing. URLs
    /// from a merged sheet are already absolute (record 123
    /// rewrites them against the sheet's own URL at merge time),
    /// so a caller resolving them against the document base is a
    /// harmless no-op for sheet URLs — it still matters for the
    /// inline `style="..."` URLs the caller mixes in alongside.
    pub fn background_image_urls(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for rule in &self.rules {
            for decl in &rule.declarations {
                // Mask images ride the same fetch/decode pipeline
                // and the same backgrounds map (2026-12-20): the
                // layout box resolves `mask_image` by URL exactly
                // like `background_image`.
                let urls: Vec<String> = match (&decl.property[..], &decl.value) {
                    ("background-image" | "mask-image", Value::Url(url)) => vec![url.clone()],
                    ("background-image" | "mask-image", Value::Keyword(k)) if k == "none" => {
                        Vec::new()
                    }
                    ("background-image" | "mask-image", Value::Raw(raw)) => {
                        extract_css_urls(raw)
                    }
                    ("background" | "mask", Value::Raw(raw)) => extract_css_urls(raw),
                    ("background" | "mask", Value::Url(url)) => vec![url.clone()],
                    _ => Vec::new(),
                };
                for url in urls {
                    if !out.contains(&url) {
                        out.push(url);
                    }
                }
            }
        }
        out
    }

    /// Rewrite every relative `url(...)` in this sheet through
    /// `resolve` (record 123): rule declarations, `@font-face`
    /// `src` lists, and keyframe-step declarations. The sheet
    /// merge calls this with the sheet's own URL as the base, so
    /// an external sheet's `url(images/bg.png)` resolves against
    /// the sheet (`.../css/images/bg.png`), not the document —
    /// while an inline sheet passes the document's effective base
    /// and keeps its old resolution. Fragment-only `#id`
    /// references are never rewritten (see [`rewrite_css_urls`]).
    pub fn resolve_urls(&mut self, resolve: &dyn Fn(&str) -> String) {
        for rule in &mut self.rules {
            for decl in &mut rule.declarations {
                decl.value.resolve_urls(resolve);
            }
        }
        for face in &mut self.font_faces {
            if let Some(src) = &mut face.src {
                let rewritten = rewrite_css_urls(src, resolve);
                *src = rewritten;
            }
        }
        for keyframes in &mut self.keyframes {
            for step in &mut keyframes.steps {
                for decl in &mut step.declarations {
                    decl.value.resolve_urls(resolve);
                }
            }
        }
    }
}

/// Which elements a pseudo-class state change may restyle, beyond
/// the changed element itself (Stage 8 Rec 9). Over-marking is
/// safe (a bigger subtree relayout); under-marking is a missed
/// restyle, so the scan below is conservative.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PseudoReach {
    /// A rule styles descendants/children of the changed element
    /// (e.g. `a:hover b`, `a:hover > b`).
    pub descendants: bool,
    /// A rule styles following siblings (e.g. `a:hover + b`).
    pub siblings: bool,
    /// A rule styles ancestors of the changed element. Only
    /// `:focus-within` does this: focusing an element matches its
    /// ancestors.
    pub ancestors: bool,
}

impl std::ops::BitOrAssign for PseudoReach {
    fn bitor_assign(&mut self, other: Self) {
        self.descendants |= other.descendants;
        self.siblings |= other.siblings;
        self.ancestors |= other.ancestors;
    }
}

/// The `rules_by_pseudo_class` index (Stage 8 Rec 9): for each
/// dynamic pseudo-class, the rule indices whose selectors mention
/// it, plus how far a state change on one element can reach. A
/// hover/active/focus change re-matches only these rules, on the
/// changed elements plus the reach (descendants/siblings/ancestors
/// when a candidate rule has a combinator reaching them); the
/// resulting computed-style changes flow through the existing
/// RestyleHint/RestyleDamage path.
///
/// The `has` field (Stage 10 Rec 4) is the same idea for `:has()`:
/// parse-time bookkeeping of which simple selectors appear in each
/// `:has()` argument, so a change can ask
/// [`HasInvalidationIndex::could_affect`] before walking ancestors
/// to re-check anchors. Matching is implemented in layout
/// (`selector_matches`, record 104); `has` is the inventory the
/// incremental path consults so the walk is cheap.
#[derive(Debug, Clone, Default)]
pub struct PseudoClassIndex {
    pub hover: Vec<usize>,
    pub active: Vec<usize>,
    pub focus: Vec<usize>,
    pub hover_reach: PseudoReach,
    pub active_reach: PseudoReach,
    pub focus_reach: PseudoReach,
    /// `:has()` argument inventory (Stage 10 Rec 4): one entry
    /// per rule whose selectors contain `:has()`. Empty when no
    /// `:has()` rule exists.
    pub has: HasInvalidationIndex,
    /// How far a `:has()`-relevant change can reach: ancestors
    /// only — a `:has()` anchor is always an ancestor of the
    /// element its argument matches. Set (ancestors) exactly when
    /// `has` is non-empty.
    pub has_reach: PseudoReach,
}

impl PseudoClassIndex {
    /// Build the index for `rules` (rule indices are positions in
    /// the slice). `:has()` arguments are skipped — a pseudo-class
    /// inside an argument reaches only via its anchor (ancestors),
    /// so it belongs in the `has` inventory, not the outer index.
    /// The outer pseudos of a `:has()` selector ARE scanned:
    /// `div:has(...)` restyles its anchor when the anchor itself
    /// is hovered/focused. `:is()`/`:not()`/`:where()` arguments
    /// are scanned: they match, so a pseudo-class inside one
    /// counts, with the reach taken from the argument's own
    /// combinators after the pseudo plus (conservatively) the outer
    /// combinators after the compound holding the argument.
    pub fn for_rules(rules: &[Rule]) -> Self {
        let mut index = Self::default();
        for (i, rule) in rules.iter().enumerate() {
            for selector in &rule.selectors {
                // Record 104: `:has()` selectors are scanned like
                // any other now that they match (layout's
                // `selector_matches`). The scan itself still skips
                // the `:has()` arguments (see `scan_selector`).
                let mut scan = ScanOut::default();
                scan_selector(selector, &mut scan, None);
                if scan.hover {
                    push_unique(&mut index.hover, i);
                    index.hover_reach |= scan.hover_reach;
                }
                if scan.active {
                    push_unique(&mut index.active, i);
                    index.active_reach |= scan.active_reach;
                }
                if scan.focus {
                    push_unique(&mut index.focus, i);
                    index.focus_reach |= scan.focus_reach;
                }
            }
        }
        // `:has()` bookkeeping (Stage 10 Rec 4) is built from the
        // same rules, in the same rebuild: the argument inventory
        // is recorded here for the anchor re-check
        // (`recheck_anchors`) and the incremental path.
        index.has = HasInvalidationIndex::for_rules(rules);
        if !index.has.is_empty() {
            index.has_reach.ancestors = true;
        }
        index
    }
}

fn push_unique(list: &mut Vec<usize>, value: usize) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// Per-selector scan output: which dynamic pseudo-classes the
/// selector mentions, and how far each one's state change reaches.
#[derive(Debug, Default)]
struct ScanOut {
    hover: bool,
    active: bool,
    focus: bool,
    hover_reach: PseudoReach,
    active_reach: PseudoReach,
    focus_reach: PseudoReach,
}

/// Scan one complex selector for dynamic pseudo-class mentions.
/// `outer_after` is the combinators after the compound holding
/// this selector when it appears as an `:is()`/`:not()`/`:where()`
/// argument (`None` at the top level): they reach from the element
/// the argument is attached to, so they count toward the reach
/// too.
fn scan_selector(sel: &Selector, out: &mut ScanOut, outer_after: Option<&[Combinator]>) {
    for (ci, compound) in sel.compounds.iter().enumerate() {
        // Combinators after this compound (joining it to the next
        // one, and everything beyond): a rule styles the changed
        // element's descendants/siblings only through these.
        let after_here: &[Combinator] = sel.combinators.get(ci..).unwrap_or(&[]);
        for part in &compound.parts {
            let SimpleSelector::PseudoClass(pc) = part else {
                continue;
            };
            match pc {
                PseudoClass::Hover => {
                    out.hover = true;
                    out.hover_reach |= reach_from(after_here, outer_after);
                }
                PseudoClass::Active => {
                    out.active = true;
                    out.active_reach |= reach_from(after_here, outer_after);
                }
                PseudoClass::Focus | PseudoClass::FocusVisible => {
                    out.focus = true;
                    out.focus_reach |= reach_from(after_here, outer_after);
                }
                PseudoClass::FocusWithin => {
                    out.focus = true;
                    out.focus_reach.ancestors = true;
                    out.focus_reach |= reach_from(after_here, outer_after);
                }
                PseudoClass::Is(args) | PseudoClass::Not(args) | PseudoClass::Where(args) => {
                    for arg in args {
                        scan_selector(arg, out, Some(after_here));
                    }
                }
                // `:has()` arguments are skipped: a pseudo inside
                // an argument reaches only via its anchor, so it
                // is indexed in the `has` inventory, not here.
                // Everything else is static (structural/link) and
                // cannot change on hover/active/focus.
                _ => {}
            }
        }
    }
}

/// The reach of combinators after a pseudo-class: descendant/child
/// combinators reach descendants, sibling combinators reach
/// following siblings.
fn reach_from(after_here: &[Combinator], outer_after: Option<&[Combinator]>) -> PseudoReach {
    let mut reach = PseudoReach::default();
    for c in after_here.iter().chain(outer_after.into_iter().flatten()) {
        match c {
            Combinator::Descendant | Combinator::Child => reach.descendants = true,
            Combinator::NextSibling | Combinator::SubsequentSibling => reach.siblings = true,
        }
    }
    reach
}

// ---- Stage 10 Rec 4: `:has()` parse-time invalidation bookkeeping ----
//
// `:has()` matching is implemented in layout (`selector_matches`,
// record 104), and a naive implementation would re-run matching on
// every ancestor after every DOM/state change, multiplying the cost
// of the full restyle M2 already does on every build. This section
// records, at parse time, only what the matching build needs to
// avoid that scan: for each `:has()` rule, which simple selectors
// appear in its arguments. On a change the engine asks
// `HasInvalidationIndex::could_affect` first, and only walks up the
// ancestors re-checking anchors when the changed feature appears
// in some argument (`recheck_anchors` returns those rules).

/// One simple-selector feature that a DOM or state change can
/// alter, and that a `:has()` argument may mention. The query side
/// of the bookkeeping: a changed element contributes one feature
/// per simple selector it (newly) satisfies, and the index answers
/// whether any `:has()` argument mentions it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HasArgFeature {
    /// An element type name, lowercased (`img`, `div`).
    Type(String),
    /// A class name (`active`).
    Class(String),
    /// An id name (`main`).
    Id(String),
    /// An attribute name, lowercased (`href`); the value is not
    /// part of the gate — any change to a named attribute may
    /// affect an argument that mentions it.
    Attribute(String),
    /// A pseudo-class name, lowercased (`hover`, `first-child`).
    PseudoClass(String),
    /// An unspecified element change (insertion/removal, or a
    /// change the caller cannot name): matches any `:has()` rule,
    /// conservatively. Over-marking is safe; under-marking would
    /// miss a restyle.
    Universal,
}

impl HasArgFeature {
    pub fn type_selector(name: &str) -> Self {
        Self::Type(name.to_ascii_lowercase())
    }
    pub fn class(name: &str) -> Self {
        Self::Class(name.to_string())
    }
    pub fn id(name: &str) -> Self {
        Self::Id(name.to_string())
    }
    pub fn attribute(name: &str) -> Self {
        Self::Attribute(name.to_ascii_lowercase())
    }
    pub fn pseudo_class(name: &str) -> Self {
        Self::PseudoClass(name.to_ascii_lowercase())
    }
}

/// The simple selectors appearing in one `:has()` argument
/// selector, as sets (duplicates collapse; sets are sorted, so two
/// parses of the same sheet build identical inventories). This is
/// the per-argument inventory a later `:has()` build reads without
/// re-parsing: the argument selectors themselves stay stored in
/// the rule, this is only the gate over them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HasArgInventory {
    pub types: BTreeSet<String>,
    pub classes: BTreeSet<String>,
    pub ids: BTreeSet<String>,
    /// Attribute *names* only (see [`HasArgFeature::Attribute`]).
    pub attributes: BTreeSet<String>,
    /// Pseudo-class names (`hover`, `active`, `first-child`, ...),
    /// including ones nested inside `:is()` / `:not()` / `:where()`
    /// in the argument. Structural names are recorded, not
    /// evaluated: a sibling/child-structure change alters them
    /// without any feature on the changed element itself, so the
    /// later build must treat structure changes as affecting any
    /// argument that mentions one — the gate alone cannot see it.
    pub pseudo_classes: BTreeSet<String>,
    /// The argument contains a real `*` (not the parser's implied
    /// subject — see `collect_has_simple_selectors`): any element
    /// may be in scope, so any feature may affect it.
    pub has_universal: bool,
    /// The argument itself contains `:has(...)` (nested). Its
    /// selectors are folded into this inventory; the later build
    /// re-expands them from the stored rule selectors.
    pub has_nested_has: bool,
}

impl HasArgInventory {
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
            && self.classes.is_empty()
            && self.ids.is_empty()
            && self.attributes.is_empty()
            && self.pseudo_classes.is_empty()
            && !self.has_universal
            && !self.has_nested_has
    }

    /// True when a change carrying `feature` could affect an
    /// anchor guarded by this argument. A real `*` in the argument
    /// answers true for every feature (conservative — see
    /// `has_universal`); otherwise the feature must be listed.
    pub fn contains(&self, feature: &HasArgFeature) -> bool {
        if self.has_universal {
            return true;
        }
        match feature {
            HasArgFeature::Type(t) => self.types.contains(t),
            HasArgFeature::Class(c) => self.classes.contains(c),
            HasArgFeature::Id(i) => self.ids.contains(i),
            HasArgFeature::Attribute(a) => self.attributes.contains(a),
            HasArgFeature::PseudoClass(p) => self.pseudo_classes.contains(p),
            HasArgFeature::Universal => !self.is_empty(),
        }
    }

    /// Union `other` into this inventory.
    pub fn merge(&mut self, other: &Self) {
        self.types.extend(other.types.iter().cloned());
        self.classes.extend(other.classes.iter().cloned());
        self.ids.extend(other.ids.iter().cloned());
        self.attributes.extend(other.attributes.iter().cloned());
        self.pseudo_classes
            .extend(other.pseudo_classes.iter().cloned());
        self.has_universal |= other.has_universal;
        self.has_nested_has |= other.has_nested_has;
    }
}

/// One `:has()` argument selector, with its inventory and shape.
/// `selector` is the index into the rule's selector list,
/// `argument` the index into that `:has()`'s forgiving selector
/// list — together they locate the argument in the stored rule
/// without re-parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HasArgEntry {
    pub selector: usize,
    pub argument: usize,
    pub inventory: HasArgInventory,
    /// The argument selector's full combinator chain, in order.
    pub combinators: Vec<Combinator>,
    /// True when the argument is explicitly anchored to the anchor
    /// element: its first combinator is `>` / `+` / `~` (the
    /// parser rewrites a leading `>` as `* > ...`, so this is
    /// `combinators[0]` being a non-descendant combinator).
    /// False means the implicit-descendant (broad) form, e.g.
    /// `body:has(div)` — the argument may match at any depth
    /// below the anchor, so a later re-check must walk all
    /// ancestors, not just the parent.
    pub anchored: bool,
}

impl HasArgEntry {
    /// The broad form: the argument is not explicitly anchored
    /// (see [`HasArgEntry::anchored`]).
    pub fn broad(&self) -> bool {
        !self.anchored
    }
}

/// The `:has()` bookkeeping for one rule: every `:has()` argument
/// in every selector of the rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HasRuleEntry {
    pub rule: usize,
    pub args: Vec<HasArgEntry>,
}

impl HasRuleEntry {
    /// Union of all this rule's argument inventories.
    pub fn inventory(&self) -> HasArgInventory {
        let mut inv = HasArgInventory::default();
        for arg in &self.args {
            inv.merge(&arg.inventory);
        }
        inv
    }

    /// True when any argument of this rule is broad (see
    /// [`HasArgEntry::broad`]).
    pub fn is_broad(&self) -> bool {
        self.args.iter().any(|a| a.broad())
    }
}

/// The `:has()` invalidation index (Stage 10 Rec 4): per-rule
/// argument inventories for a whole stylesheet, plus their union.
/// Built by [`PseudoClassIndex::for_rules`] (and therefore by
/// every `Stylesheet` parse and
/// [`Stylesheet::rebuild_pseudo_class_index`]); pushing rules by
/// hand must rebuild it too, exactly like the `:hover` index.
/// Bookkeeping only — no matching, no behaviour change.
#[derive(Debug, Clone, Default)]
pub struct HasInvalidationIndex {
    /// One entry per rule containing `:has()`, in rule order.
    pub rules: Vec<HasRuleEntry>,
    /// Union of every rule's argument inventory: the gate.
    pub all: HasArgInventory,
}

impl HasInvalidationIndex {
    /// Build the index for `rules` (rule indices are positions in
    /// the slice). Finds `:has()` anywhere in a selector —
    /// including inside `:is()` / `:not()` / `:where()` — and
    /// records each argument's simple selectors.
    pub fn for_rules(rules: &[Rule]) -> Self {
        let mut index = Self::default();
        for (i, rule) in rules.iter().enumerate() {
            let mut entry = HasRuleEntry {
                rule: i,
                args: Vec::new(),
            };
            for (si, selector) in rule.selectors.iter().enumerate() {
                collect_has_args(selector, si, &mut entry.args);
            }
            if !entry.args.is_empty() {
                index.all.merge(&entry.inventory());
                index.rules.push(entry);
            }
        }
        index
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The gate: true exactly when `feature` appears in some
    /// `:has()` argument (or some argument contains a real `*`,
    /// which is conservative-true for every feature). False when
    /// the sheet has no `:has()` rule at all. A later `:has()`
    /// build calls this first on a change and only walks ancestors
    /// when it answers true.
    pub fn could_affect(&self, feature: &HasArgFeature) -> bool {
        !self.is_empty() && self.all.contains(feature)
    }

    /// True when any of `features` could affect an anchor.
    pub fn could_affect_any(&self, features: &[HasArgFeature]) -> bool {
        features.iter().any(|f| self.could_affect(f))
    }

    /// Rule indices whose `:has()` arguments mention `feature`
    /// (or contain a real `*`), in rule order — the candidate
    /// rules a later build re-checks on a change carrying it.
    /// Pure bookkeeping: no matching is performed.
    pub fn candidate_rules(&self, feature: &HasArgFeature) -> Vec<usize> {
        self.rules
            .iter()
            .filter(|entry| entry.args.iter().any(|a| a.inventory.contains(feature)))
            .map(|entry| entry.rule)
            .collect()
    }

    /// The anchor re-check (record 104): rule indices whose
    /// `:has()` arguments mention any of `features` (or contain
    /// a real `*`), in rule order — the candidate rules a change
    /// carrying those features may have flipped. Pure
    /// bookkeeping: no matching is performed here; the caller
    /// walks the changed nodes' ancestors and re-matches these
    /// rules' selectors against them.
    pub fn recheck_anchors(&self, features: &[HasArgFeature]) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for f in features {
            for rule in self.candidate_rules(f) {
                if !out.contains(&rule) {
                    out.push(rule);
                }
            }
        }
        out.sort_unstable();
        out
    }
}

/// Collect every `:has()` argument in `sel` (recursing into
/// `:is()` / `:not()` / `:where()` arguments, where a `:has()`
/// may also hide) into `out`.
fn collect_has_args(sel: &Selector, selector_idx: usize, out: &mut Vec<HasArgEntry>) {
    for compound in &sel.compounds {
        for part in &compound.parts {
            let SimpleSelector::PseudoClass(pc) = part else {
                continue;
            };
            match pc {
                PseudoClass::Has(args) => {
                    for (ai, arg) in args.iter().enumerate() {
                        out.push(HasArgEntry {
                            selector: selector_idx,
                            argument: ai,
                            inventory: inventory_for_selector(arg),
                            combinators: arg.combinators.clone(),
                            anchored: matches!(
                                arg.combinators.first(),
                                Some(
                                    Combinator::Child
                                        | Combinator::NextSibling
                                        | Combinator::SubsequentSibling
                                )
                            ),
                        });
                    }
                }
                PseudoClass::Is(args) | PseudoClass::Not(args) | PseudoClass::Where(args) => {
                    for arg in args {
                        collect_has_args(arg, selector_idx, out);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The inventory of one `:has()` argument selector.
fn inventory_for_selector(sel: &Selector) -> HasArgInventory {
    let mut inv = HasArgInventory::default();
    collect_has_simple_selectors(sel, &mut inv);
    inv
}

/// Record every simple selector in `sel` into `inv`, recursing
/// into `:is()` / `:not()` / `:where()` / nested `:has()`.
/// The parser rewrites a leading relative combinator as `* > ...`
/// (see `parse_forgiving_selector_list`), so a bare `*` as the
/// first compound of a multi-compound argument is the implied
/// subject, not a selector the author wrote: it is not counted as
/// `has_universal` (the rest of the argument discriminates). A
/// lone `*` argument, or a `*` anywhere else, is real and counts.
fn collect_has_simple_selectors(sel: &Selector, inv: &mut HasArgInventory) {
    for (ci, compound) in sel.compounds.iter().enumerate() {
        let implied_subject = ci == 0 && !sel.combinators.is_empty();
        for part in &compound.parts {
            match part {
                SimpleSelector::Universal => {
                    if !implied_subject {
                        inv.has_universal = true;
                    }
                }
                SimpleSelector::Type(t) => {
                    inv.types.insert(t.clone());
                }
                SimpleSelector::Class(c) => {
                    inv.classes.insert(c.clone());
                }
                SimpleSelector::Id(i) => {
                    inv.ids.insert(i.clone());
                }
                SimpleSelector::Attribute { name, .. } => {
                    inv.attributes.insert(name.to_ascii_lowercase());
                }
                SimpleSelector::PseudoClass(pc) => collect_has_pseudo(pc, inv),
                SimpleSelector::PseudoElement(_) => {}
            }
        }
    }
}

/// Record one pseudo-class from a `:has()` argument into `inv`.
fn collect_has_pseudo(pc: &PseudoClass, inv: &mut HasArgInventory) {
    match pc {
        PseudoClass::Has(args) => {
            inv.has_nested_has = true;
            for arg in args {
                collect_has_simple_selectors(arg, inv);
            }
        }
        PseudoClass::Is(args) | PseudoClass::Not(args) | PseudoClass::Where(args) => {
            for arg in args {
                collect_has_simple_selectors(arg, inv);
            }
        }
        other => {
            inv.pseudo_classes.insert(pseudo_class_name(other));
        }
    }
}

/// The canonical (lowercase, hyphenated) name of a pseudo-class
/// variant, for inventory and query purposes.
fn pseudo_class_name(pc: &PseudoClass) -> String {
    match pc {
        PseudoClass::Root => "root",
        PseudoClass::FirstChild => "first-child",
        PseudoClass::LastChild => "last-child",
        PseudoClass::NthChild(_) => "nth-child",
        PseudoClass::NthLastChild(_) => "nth-last-child",
        PseudoClass::OnlyChild => "only-child",
        PseudoClass::Empty => "empty",
        PseudoClass::FirstOfType => "first-of-type",
        PseudoClass::LastOfType => "last-of-type",
        PseudoClass::NthOfType(_) => "nth-of-type",
        PseudoClass::NthLastOfType(_) => "nth-last-of-type",
        PseudoClass::OnlyOfType => "only-of-type",
        PseudoClass::Link => "link",
        PseudoClass::Visited => "visited",
        PseudoClass::AnyLink => "any-link",
        PseudoClass::Hover => "hover",
        PseudoClass::Active => "active",
        PseudoClass::Focus => "focus",
        PseudoClass::FocusVisible => "focus-visible",
        PseudoClass::FocusWithin => "focus-within",
        PseudoClass::Valid => "valid",
        PseudoClass::Invalid => "invalid",
        PseudoClass::Required => "required",
        PseudoClass::Optional => "optional",
        PseudoClass::Disabled => "disabled",
        PseudoClass::Checked => "checked",
        PseudoClass::ReadOnly => "read-only",
        // Logical variants are recursed into by the caller and
        // never reach here; name them defensively anyway.
        PseudoClass::Not(_) => "not",
        PseudoClass::Is(_) => "is",
        PseudoClass::Where(_) => "where",
        PseudoClass::Host(_) => "host",
        PseudoClass::HostContext(_) => "host-context",
        PseudoClass::Slotted(_) => "slotted",
        PseudoClass::Has(_) => "has",
    }
    .to_string()
}

/// Rule context threaded through nested group rules: the enclosing
/// layer and conditions. Carried, not flattened.
#[derive(Debug, Clone, Default)]
struct RuleCtx {
    layer: Option<String>,
    media: Option<MediaCondition>,
    supports: Option<String>,
}

/// The browser's built-in stylesheet, as real CSS text parsed by the
/// same parser as author sheets (origin UA, source order 0..). Values
/// follow the usual UA defaults: body margin 8px, `h1` 2em bold with
/// 0.67em margins, `p`/`ul` 1em vertical margins, `ul` disc with
/// 40px left padding, links `#0000EE` underlined, `head`/`title`/
/// `style`/`script`/`meta`/`link`/`base`/`noscript` hidden,
/// table/form defaults.
pub const UA_CSS: &str = r#"
html { display: block; }
/* Google search on-box 2026-11-29: with scripting on a
   <noscript> block's contents are one raw-text node, and
   every real browser hides the element — without this its ~265
   fallback chars painted as the page's only visible content.
   Record 171 (no-JS mode): the scripting-off UA sheet
   (`Stylesheet::ua_with_scripting(false)`) drops `noscript`
   from this rule — scripting-off noscript contents are real
   elements and must render. The rule text below is matched
   exactly by that variant; keep them in sync. */
head, title, style, script, meta, link, base, noscript { display: none; }
body { display: block; margin: 8px; }
div, section, article, header, footer, nav, main, aside, figure, figcaption, blockquote, pre, hr, form, fieldset, address, dl, dt, dd, details, summary { display: block; }
span, a, b, i, em, strong, small, code, sub, sup, u, s, mark, abbr, cite, q, time, kbd, samp, var, bdi, bdo, data, wbr, label, output { display: inline; }
h1 { display: block; font-size: 2em; font-weight: bold; margin: 0.67em 0; }
h2 { display: block; font-size: 1.5em; font-weight: bold; margin: 0.83em 0; }
h3 { display: block; font-size: 1.17em; font-weight: bold; margin: 1em 0; }
h4 { display: block; font-size: 1em; font-weight: bold; margin: 1.33em 0; }
h5 { display: block; font-size: 0.83em; font-weight: bold; margin: 1.67em 0; }
h6 { display: block; font-size: 0.67em; font-weight: bold; margin: 2.33em 0; }
p { display: block; margin: 1em 0; }
ul { display: block; list-style-type: disc; margin: 1em 0; padding-left: 40px; }
ol { display: block; list-style-type: decimal; margin: 1em 0; padding-left: 40px; }
li { display: list-item; }
a { color: #0000EE; text-decoration: underline; }
a:visited { color: #551A8B; }
b, strong { font-weight: bold; }
i, em { font-style: italic; }
small { font-size: 0.83em; }
code, kbd, samp, tt { font-family: monospace; }
sub { font-size: 0.83em; vertical-align: sub; }
sup { font-size: 0.83em; vertical-align: super; }
blockquote { display: block; margin: 1em 40px; }
figure { display: block; margin: 1em 40px; }
pre { display: block; margin: 1em 0; white-space: pre; font-family: monospace; }
hr { display: block; margin: 0.5em auto; border: 1px inset; }
fieldset { display: block; margin: 0 2px; padding: 0.35em 0.75em 0.625em; border: 1px solid; }
table { display: table; border-collapse: separate; }
thead { display: table-header-group; }
tbody { display: table-row-group; }
tfoot { display: table-footer-group; }
tr { display: table-row; }
td, th { display: table-cell; padding: 1px; vertical-align: middle; }
th { font-weight: bold; text-align: center; }
caption { display: table-caption; text-align: center; }
col { display: table-column; }
colgroup { display: table-column-group; }
button, input, select, textarea { display: inline-block; }
button { padding: 1px 6px; }
input { padding: 1px; }
input, select, textarea { border: 1px solid; background: #ffffff; color: #000000; }
input { min-width: 150px; }
textarea { white-space: pre; }
input[type="checkbox"], input[type="radio"], input[type="submit"], input[type="button"], input[type="reset"] { min-width: 0; }
/* HTML spec: a hidden input takes no space — without this the
   UA `input { min-width: 150px; }` above lays it out as a
   152px-wide visible box. google.com's search row hides one
   inside the magnifier div, inflating that div to 200px and
   squeezing the textarea to 329px instead of ~480px. */
input[type="hidden"] { display: none; }
/* HTML spec: the boolean `hidden` attribute is `display: none`
   (the `[hidden]` UA rule). google.com's search row hides a
   `type="file"` input with `hidden=""` inside the magnifier div —
   without this it lays out 152px wide and squeezes the textarea.
   `!important` is load-bearing (the spec's rendering rule is
   `[hidden]:not([hidden="until-found" i]) { display: none
   !important; }`): author origin beats UA origin, so a plain
   UA rule loses to any author `display` on the same element —
   `.menu-panel { display: block; }` + `hidden` (the standard
   dropdown-nav shape, mozilla.org on-box 2026-12-20: menu
   expanded as huge unstyled blue links) painted the panel the
   page meant to keep shut until JS un-hides it. UA `!important`
   outranks author `!important` in the cascade, so only removing
   the attribute reveals it, as in a real browser. (`until-found`
   is not carved out: without `content-visibility` support,
   treating it as plain hidden is the honest approximation.) */
[hidden] { display: none !important; }
/* Closed <details>: only the <summary> renders; every other
   element child is hidden until `open` is set (HTML rendering
   rules — the content is in a `::details-content` box with
   `content-visibility: hidden`). Without this a closed details
   menu/accordion painted fully expanded. `!important` for the
   same reason as [hidden]: author `display` on the child must
   not resurrect it. Direct text-node children are not covered
   by a selector rule — known partial. */
details:not([open]) > :not(summary) { display: none !important; }
/* <template> contents never render in place; a closed <dialog>
   is not shown until show()/showModal() sets `open`. Plain UA
   rules (author display may override, as in browsers). */
template { display: none; }
dialog:not([open]) { display: none; }
img { display: inline; }
/* Stage 15 (M7 Phase 1, Rec 2): `<svg>` and `<canvas>` are replaced
   elements — atomic leaves sized by their intrinsic dimensions, never
   inline containers whose children would leak text into flow. The
   `inline-block` display routes them through `build_atomic` (the same
   leaf the `img` branch builds); layout also special-cases the tags
   by namespace, so an author `display: inline` cannot re-open the
   leak. */
svg, canvas { display: inline-block; }
/* Stage 16 (M8 Phase 2, Rec 5): `<video>` is a replaced element
   — the `inline-block` display routes it through `build_atomic`
   (the same leaf the `img` branch builds); layout also
   special-cases the tag, so an author `display: inline` cannot
   re-open the fallback-text leak. `<audio>` takes no space
   (no controls UI in M8), but it is still an atomic leaf. */
video, audio { display: inline-block; }
/* Stage 4: iframe replaced-element default box. Width/height attributes are presentational hints (author-level, specificity 0, in pluto-layout) so they beat this UA size per axis; author CSS beats both. Layout treats iframe as an atomic replaced leaf (fallback children never lay out). */
iframe { display: inline-block; width: 300px; height: 150px; }
/* The `<center>` element is a block that centers its inline
   content (HTML spec): without this rule it falls back to
   `display: inline`, so google.com's submit buttons — wrapped in
   `<center>` — never center and never shrink to their labels. */
center { display: block; text-align: center; }
/* Stage 25 (caret round): text controls do NOT inherit
   `text-align` — the browser default is `text-align: initial`
   (start in LTR). Without this rule google.com's search box,
   wrapped in `<center>`, inherited `center` and shaped its typed
   text centered while the caret (which assumes left-aligned
   text) sat at the left edge. Author rules still win over this
   UA rule, so an author-centered input keeps centering. */
input, select, textarea { text-align: initial; }
/* Record 160: a shadow-tree <slot> generates no box of its own;
   assigned (or fallback) nodes lay out in its place. */
slot { display: contents; }
"#;

// ---- top-level parsing ----

/// Parse rules from `text` into `sheet`, threading the cascade
/// context (`ctx`), the global source-order counter, and the
/// "have we seen a real rule yet" flag used by `@import`.
/// `top_level` is false inside group rules (`@import` is only valid
/// at the top level).
fn parse_rules(
    text: &str,
    sheet: &mut Stylesheet,
    order: &mut u32,
    ctx: &RuleCtx,
    origin: Origin,
    seen_rule: &mut bool,
    top_level: bool,
) {
    let mut cur = Cursor::new(text);
    loop {
        cur.skip_ws_comments();
        if cur.eof() {
            break;
        }
        let start_pos = cur.pos;
        if cur.rest().starts_with('@') {
            handle_at_rule(
                &mut cur, sheet, order, ctx, origin, seen_rule, top_level, start_pos,
            );
            continue;
        }
        let Some(prelude) = cur.read_until('{') else {
            if !cur.rest().trim().is_empty() {
                sheet.errors.push(format!(
                    "rule without '{{' skipped at byte {start_pos}: {:?}",
                    cur.rest().trim()
                ));
            }
            break;
        };
        let block_start = cur.pos;
        let (block, closed) = match cur.read_balanced_block() {
            Some(b) => (b, true),
            None => {
                sheet.errors.push(format!(
                    "unclosed rule block at byte {start_pos} (closed at EOF)"
                ));
                (&text[block_start..], false)
            }
        };
        let selectors = match parse_selector_list(prelude, &mut sheet.errors) {
            Some(sels) => sels,
            None => {
                if !closed {
                    break;
                }
                continue;
            }
        };
        let mut rule = Rule {
            selectors,
            declarations: Vec::new(),
            origin,
            layer: ctx.layer.clone(),
            source_order: *order,
            media: ctx.media.clone(),
            supports: ctx.supports.clone(),
        };
        *order += 1;
        *seen_rule = true;
        parse_declarations(block, &mut rule, &mut sheet.errors);
        sheet.rules.push(rule);
        if !closed {
            break;
        }
    }
}

/// Handle one at-rule; `cur` is positioned at the `@`.
#[allow(clippy::too_many_arguments)]
fn handle_at_rule(
    cur: &mut Cursor<'_>,
    sheet: &mut Stylesheet,
    order: &mut u32,
    ctx: &RuleCtx,
    origin: Origin,
    seen_rule: &mut bool,
    top_level: bool,
    start_pos: usize,
) {
    // Read the at-rule name: `@media`, `@-webkit-keyframes`, ...
    let rest = cur.rest();
    let mut name_end = 1;
    for (i, c) in rest.char_indices().skip(1) {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            name_end = i + c.len_utf8();
        } else {
            break;
        }
    }
    let name = rest[1..name_end].to_ascii_lowercase();
    cur.pos += name_end;
    let Some((off, term)) = cur.find_top_level(&[';', '{']) else {
        sheet
            .errors
            .push(format!("unterminated at-rule at byte {start_pos}: @{name}"));
        cur.pos = cur.s.len();
        return;
    };
    let prelude = cur.rest()[..off].trim().to_string();
    match term {
        ';' => {
            cur.pos += off + 1;
            match name.as_str() {
                "charset" => {
                    // Ignored: UTF-8 is assumed. Never an error.
                }
                "import" => {
                    if !top_level || *seen_rule {
                        sheet.errors.push(format!(
                            "@import ignored at byte {start_pos}: must precede all rules"
                        ));
                    } else {
                        match parse_import(&prelude) {
                            Some(import) => sheet.imports.push(import),
                            None => sheet.errors.push(format!(
                                "unparseable @import skipped at byte {start_pos}: {prelude:?}"
                            )),
                        }
                    }
                }
                "namespace" => {
                    sheet.errors.push(format!(
                        "@namespace skipped at byte {start_pos} (XML only): {prelude:?}"
                    ));
                    *seen_rule = true;
                }
                "layer" => {
                    // Statement form: `@layer a, b;` declares order.
                    // First declaration fixes it.
                    for layer in prelude.split(',') {
                        let layer = layer.trim();
                        if !layer.is_empty() && !sheet.layers.contains(&layer.to_string()) {
                            sheet.layers.push(layer.to_string());
                        }
                    }
                }
                _ => {
                    sheet.errors.push(format!(
                        "unknown at-rule skipped at byte {start_pos}: @{name}"
                    ));
                    *seen_rule = true;
                }
            }
        }
        '{' => {
            cur.pos += off + 1; // step past the '{'
            let block_start = cur.pos;
            let (block, closed) = match cur.read_balanced_block() {
                Some(b) => (b, true),
                None => {
                    sheet.errors.push(format!(
                        "unclosed at-rule block at byte {start_pos} (closed at EOF): @{name}"
                    ));
                    (&cur.s[block_start..], false)
                }
            };
            match name.as_str() {
                "media" => {
                    *seen_rule = true;
                    let cond = MediaCondition::parse(&prelude);
                    let mut inner = ctx.clone();
                    inner.media = Some(match ctx.media.clone() {
                        Some(outer) => MediaCondition::And(vec![outer, cond]),
                        None => cond,
                    });
                    parse_rules(block, sheet, order, &inner, origin, seen_rule, false);
                }
                "supports" => {
                    *seen_rule = true;
                    let mut inner = ctx.clone();
                    inner.supports = Some(match ctx.supports.clone() {
                        Some(outer) => format!("({outer}) and ({prelude})"),
                        None => prelude.clone(),
                    });
                    parse_rules(block, sheet, order, &inner, origin, seen_rule, false);
                }
                "layer" => {
                    *seen_rule = true;
                    // Block form: `@layer name { ... }` (one name;
                    // anonymous `@layer { ... }` gets "").
                    let layer_name = prelude.trim().to_string();
                    if layer_name.contains(',') {
                        sheet.errors.push(format!(
                            "@layer block with multiple names skipped at byte {start_pos}: {prelude:?}"
                        ));
                    } else {
                        if !sheet.layers.contains(&layer_name) {
                            sheet.layers.push(layer_name.clone());
                        }
                        let mut inner = ctx.clone();
                        inner.layer = Some(layer_name);
                        parse_rules(block, sheet, order, &inner, origin, seen_rule, false);
                    }
                }
                "font-face" => {
                    *seen_rule = true;
                    sheet.font_faces.push(parse_font_face(block));
                }
                "container" | "scope" | "property" => {
                    *seen_rule = true;
                    sheet.errors.push(format!(
                        "@{name} skipped at byte {start_pos} (not implemented yet)"
                    ));
                }
                _ if name == "keyframes" || name.ends_with("-keyframes") => {
                    *seen_rule = true;
                    let kf_name = prelude
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    sheet
                        .keyframes
                        .push(parse_keyframes_block(&kf_name, block));
                }
                _ => {
                    *seen_rule = true;
                    sheet.errors.push(format!(
                        "unknown at-rule skipped at byte {start_pos}: @{name}"
                    ));
                }
            }
            if !closed {
                // EOF was hit inside the block; nothing follows.
                cur.pos = cur.s.len();
            }
        }
        _ => unreachable!(),
    }
}

/// Parse an `@import` prelude (text after `@import`, before `;`):
/// `url("x.css")` or `"x.css"`, then optional `layer` /
/// `layer(name)`, `supports(...)`, and a media query list.
fn parse_import(prelude: &str) -> Option<Import> {
    let mut rest = prelude.trim();
    let url;
    if rest.to_ascii_lowercase().starts_with("url(") {
        let inner_start = 4;
        let mut depth = 1i32; // already inside url('s paren
        let mut end = None;
        for (i, c) in rest.char_indices().skip(inner_start) {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        let inner = rest[inner_start..end].trim();
        url = unquote(inner).unwrap_or_else(|| inner.to_string());
        rest = rest[end + 1..].trim_start();
    } else if rest.starts_with('"') || rest.starts_with('\'') {
        let (u, after) = parse_quoted(rest)?;
        url = u;
        rest = after.trim_start();
    } else {
        return None;
    }
    if url.is_empty() {
        return None;
    }
    let mut import = Import {
        url,
        ..Import::default()
    };
    // Optional `layer` / `layer(name)`, then `supports(...)`, then media.
    loop {
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with("layer(") {
            let end = rest.find(')')?;
            import.layer = Some(rest[6..end].trim().to_string());
            rest = rest[end + 1..].trim_start();
        } else if lower.starts_with("layer")
            && rest[5..]
                .chars()
                .next()
                .map(|c| c.is_whitespace())
                .unwrap_or(true)
        {
            import.layer = Some(String::new());
            rest = rest[5..].trim_start();
        } else if lower.starts_with("supports(") {
            let inner_start = 9;
            let mut depth = 1i32; // already inside supports('s paren
            let mut end = None;
            for (i, c) in rest.char_indices().skip(inner_start) {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end?;
            import.supports = Some(rest[inner_start..end].trim().to_string());
            rest = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    if !rest.is_empty() {
        import.media = Some(rest.to_string());
    }
    Some(import)
}

/// Parse an `@keyframes` block into structured steps: each
/// `from` / `to` / `50%` selector group (comma-separated) with
/// the declarations inside its braces. A step with no parseable
/// selector or no declarations is dropped; an unclosed step ends
/// the block.
fn parse_keyframes_block(name: &str, block: &str) -> Keyframes {
    let mut steps = Vec::new();
    let mut rest = block;
    loop {
        let rest_trimmed = rest.trim_start();
        if rest_trimmed.is_empty() {
            break;
        }
        rest = rest_trimmed;
        let Some(open) = rest.find('{') else {
            break;
        };
        let sel_text = &rest[..open];
        let mut depth = 0i32;
        let mut close = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            break;
        };
        let decl_block = &rest[open + 1..close];
        let selectors: Vec<KeyframeSelector> = sel_text
            .split(',')
            .filter_map(|t| {
                let t = t.trim().to_ascii_lowercase();
                match t.as_str() {
                    "from" => Some(KeyframeSelector::From),
                    "to" => Some(KeyframeSelector::To),
                    _ => t
                        .strip_suffix('%')
                        .and_then(|n| n.trim().parse::<f32>().ok())
                        .map(KeyframeSelector::Percentage),
                }
            })
            .collect();
        let mut rule = Rule::default();
        let mut errors = Vec::new();
        parse_declarations(decl_block, &mut rule, &mut errors);
        if !selectors.is_empty() && !rule.declarations.is_empty() {
            steps.push(KeyframeStep {
                selectors,
                declarations: rule.declarations,
            });
        }
        rest = &rest[close + 1..];
    }
    Keyframes {
        name: name.to_string(),
        steps,
    }
}

/// Parse a `@font-face` descriptor block into a [`FontFace`].
/// Descriptors are `name: value;` pairs; unknown ones are ignored.
fn parse_font_face(block: &str) -> FontFace {
    let mut face = FontFace::default();
    for chunk in split_top_level(block, ';') {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let Some((prop, raw)) = split_top_level_once(chunk, ':') else {
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let value = unquote(raw.trim()).unwrap_or_else(|| raw.trim().to_string());
        match prop.as_str() {
            "font-family" => face.family = Some(value),
            "src" => face.src = Some(value),
            "unicode-range" => face.unicode_range = Some(value),
            "font-display" => face.display = Some(value),
            "font-weight" => face.weight = Some(value),
            "font-style" => face.style = Some(value),
            _ => {}
        }
    }
    face
}

/// Parse a quoted string at the start of `s`: returns the unquoted
/// value and the remainder after the closing quote.
fn parse_quoted(s: &str) -> Option<(String, &str)> {
    let quote = s.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((_, esc)) = chars.next() {
                    out.push(esc);
                }
            }
            c if c == quote => {
                return Some((out, &s[1 + i + c.len_utf8()..]));
            }
            c => out.push(c),
        }
    }
    None
}

/// Strip matching quotes from a string, if it is quoted.
fn unquote(s: &str) -> Option<String> {
    parse_quoted(s).map(|(v, _)| v)
}

// ---- cursor over the stylesheet text ----

/// Byte cursor over a stylesheet (or a block of one), aware of
/// comments, strings, and nesting depth.
struct Cursor<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(s: &'a str) -> Self {
        Cursor { s, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    fn eof(&self) -> bool {
        self.pos >= self.s.len()
    }

    fn skip_ws_comments(&mut self) {
        loop {
            let trimmed = self.rest().trim_start();
            self.pos = self.s.len() - trimmed.len();
            if self.rest().starts_with("/*") {
                match self.rest().find("*/") {
                    Some(p) => self.pos += p + 2,
                    None => {
                        self.pos = self.s.len();
                        return;
                    }
                }
            } else {
                return;
            }
        }
    }

    /// Read up to `target` (outside strings); returns the slice
    /// before it and leaves the cursor just past `target`. `None`
    /// when never found. Note: only strings are skipped — brackets
    /// and parens do NOT hide the target, because a `{` in a rule
    /// prelude always opens the block even inside an (unclosed)
    /// attribute selector or functional pseudo-class.
    fn read_until(&mut self, target: char) -> Option<&'a str> {
        let start = self.pos;
        let mut iter = self.s[self.pos..].char_indices().peekable();
        while let Some((off, c)) = iter.next() {
            match c {
                '"' | '\'' => {
                    skip_string(&mut iter, c);
                }
                _ if c == target => {
                    let end = self.pos + off;
                    let out = &self.s[start..end];
                    self.pos = end + c.len_utf8();
                    return Some(out);
                }
                _ => {}
            }
        }
        None
    }

    /// Read a balanced `{ ... }` block; the cursor must be just past
    /// the opening `{`. Returns the inner text and leaves the cursor
    /// just past the matching `}`. `None` when the block never closes
    /// (cursor ends at EOF).
    fn read_balanced_block(&mut self) -> Option<&'a str> {
        let start = self.pos;
        let mut depth = 0i32;
        let mut iter = self.s[self.pos..].char_indices().peekable();
        while let Some((off, c)) = iter.next() {
            match c {
                '"' | '\'' => {
                    skip_string(&mut iter, c);
                }
                '/' if iter.peek().map(|(_, p)| *p) == Some('*') => {
                    iter.next();
                    let mut prev = ' ';
                    for (_, cc) in iter.by_ref() {
                        if prev == '*' && cc == '/' {
                            break;
                        }
                        prev = cc;
                    }
                }
                '{' => depth += 1,
                '}' => {
                    if depth == 0 {
                        let end = self.pos + off;
                        let inner = &self.s[start..end];
                        self.pos = end + 1;
                        return Some(inner);
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        self.pos = self.s.len();
        None
    }

    /// Offset (relative to the cursor) and character of the first
    /// top-level `;` or `{` (outside strings/parens/brackets).
    /// Used to tell statement at-rules from block at-rules.
    fn find_top_level(&self, targets: &[char]) -> Option<(usize, char)> {
        let mut depth = 0i32;
        let mut iter = self.rest().char_indices().peekable();
        while let Some((off, c)) = iter.next() {
            match c {
                '"' | '\'' => {
                    skip_string(&mut iter, c);
                }
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                _ if depth == 0 && targets.contains(&c) => {
                    return Some((off, c));
                }
                _ => {}
            }
        }
        None
    }
}

/// Skip a quoted string in a `char_indices` iterator (the opening
/// quote was already consumed).
fn skip_string(
    iter: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    quote: char,
) {
    while let Some((_, c)) = iter.next() {
        if c == '\\' {
            iter.next();
            continue;
        }
        if c == quote {
            break;
        }
    }
}

/// Byte length of the UTF-8 character starting with `b`.
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// Strip `/* */` comments from CSS text (CSS Syntax §3.3
/// preprocessing: comments are removed before tokenization,
/// everywhere except inside strings). An unterminated comment
/// drops the rest of the input, matching `skip_ws_comments`.
/// Escapes are honoured both in and out of strings, so `\/\*`
/// and `"/*"` survive. Returns the input unchanged (borrowed)
/// when it contains no comment opener, so the common path
/// allocates nothing.
///
/// Site-compat Round 3 follow-up: the declaration splitter
/// (`split_top_level`) is comment-blind, so a comment inside a
/// rule block used to fold into the following declaration's
/// property name (`/* note */ background`), silently dropping
/// the rule — and the same flaw hit selector preludes, at-rule
/// preludes, keyframe selectors, `@font-face` descriptors and
/// values. Stripping once at each entry point fixes all of them;
/// the ad-hoc comment skipping in `Cursor` stays as defence in
/// depth for text that never passes through here.
fn strip_comments(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains("/*") {
        return std::borrow::Cow::Borrowed(s);
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < b.len() {
        // Escape: copy the backslash and the following char verbatim.
        if b[i] == b'\\' && i + 1 < b.len() {
            let nlen = utf8_len(b[i + 1]);
            out.push_str(&s[i..i + 1 + nlen]);
            i += 1 + nlen;
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            // Copy the string verbatim, honouring escapes.
            let quote = b[i];
            out.push(quote as char);
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    let nlen = utf8_len(b[i + 1]);
                    out.push_str(&s[i..i + 1 + nlen]);
                    i += 1 + nlen;
                    continue;
                }
                let nlen = utf8_len(b[i]);
                let was_quote = b[i] == quote;
                out.push_str(&s[i..i + nlen]);
                i += nlen;
                if was_quote {
                    break;
                }
            }
            continue;
        }
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            match s[i + 2..].find("*/") {
                Some(p) => i += 2 + p + 2,
                None => break,
            }
            continue;
        }
        let nlen = utf8_len(b[i]);
        out.push_str(&s[i..i + nlen]);
        i += nlen;
    }
    std::borrow::Cow::Owned(out)
}

/// Split `s` on top-level occurrences of `sep` (outside strings,
/// parens, and brackets). The separator itself is dropped.
fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut iter = s.char_indices().peekable();
    while let Some((off, c)) = iter.next() {
        match c {
            '"' | '\'' => {
                skip_string(&mut iter, c);
            }
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if c == sep && depth == 0 => {
                out.push(&s[start..off]);
                start = off + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Split on the first top-level occurrence of `sep`.
fn split_top_level_once(s: &str, sep: char) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    let mut iter = s.char_indices().peekable();
    while let Some((off, c)) = iter.next() {
        match c {
            '"' | '\'' => {
                skip_string(&mut iter, c);
            }
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if c == sep && depth == 0 => {
                return Some((&s[..off], &s[off + c.len_utf8()..]));
            }
            _ => {}
        }
    }
    None
}

/// Split on top-level whitespace (outside strings and parens).
fn split_top_level_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut iter = s.char_indices().peekable();
    while let Some((off, c)) = iter.next() {
        match c {
            '"' | '\'' => {
                if start.is_none() {
                    start = Some(off);
                }
                skip_string(&mut iter, c);
            }
            '(' | '[' => {
                if start.is_none() {
                    start = Some(off);
                }
                depth += 1;
            }
            ')' | ']' => depth -= 1,
            _ if c.is_whitespace() && depth == 0 => {
                if let Some(st) = start.take() {
                    out.push(&s[st..off]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(off);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

/// Split on a top-level keyword (`and` / `or`) matched as a whole
/// word, case-insensitively, outside strings and parens.
fn split_top_level_keyword<'a>(s: &'a str, keyword: &str) -> Vec<&'a str> {
    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_string: Option<char> = None;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if let Some(q) = in_string {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c as u8 == q as u8 {
                in_string = None;
            }
            i += 1;
            continue;
        }
        match c {
            '"' | '\'' => {
                in_string = Some(c);
                i += 1;
            }
            '(' | '[' => {
                depth += 1;
                i += 1;
            }
            ')' | ']' => {
                depth -= 1;
                i += 1;
            }
            _ if depth == 0 && lower[i..].starts_with(keyword) => {
                let before_ok = i == 0
                    || !(bytes[i - 1] as char).is_ascii_alphanumeric()
                        && bytes[i - 1] != b'-'
                        && bytes[i - 1] != b'_';
                let after = i + keyword.len();
                let after_ok = after >= bytes.len()
                    || !(bytes[after] as char).is_ascii_alphanumeric()
                        && bytes[after] != b'-'
                        && bytes[after] != b'_';
                if before_ok && after_ok {
                    out.push(&s[start..i]);
                    start = after;
                    i = after;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out.push(&s[start..]);
    out
}

// ---- selector parsing ----

/// Parse a selector list. ONE invalid complex selector invalidates
/// the WHOLE list (CSS Syntax L3): returns `None` and records one
/// error, and the caller drops the entire rule.
/// Parse a selector list for `querySelector` (wave 2b): the same
/// parser the stylesheet uses, without a sheet attached. ONE
/// invalid complex selector invalidates the WHOLE list (CSS Syntax
/// L3), so an invalid selector returns an empty list — the caller
/// treats it as "no match", never as a partial match.
pub fn parse_selectors(text: &str) -> Vec<Selector> {
    let mut errors = Vec::new();
    let text = strip_comments(text);
    parse_selector_list(&text, &mut errors).unwrap_or_default()
}

fn parse_selector_list(text: &str, errors: &mut Vec<String>) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for item in split_top_level(text, ',') {
        let item = item.trim();
        if item.is_empty() {
            errors.push(format!(
                "invalid selector list (empty item), whole rule dropped: {text:?}"
            ));
            return None;
        }
        match parse_complex_selector(item) {
            Some(sel) => out.push(sel),
            None => {
                errors.push(format!(
                    "invalid selector {item:?} in list, whole rule dropped: {text:?}"
                ));
                return None;
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parse a forgiving selector list (inside `:is()` / `:not()` /
/// `:where()` / `:has()`): invalid entries are dropped, the valid
/// ones are kept.
///
/// `allow_relative` is true only for `:has()`, whose argument is a
/// relative selector list: a leading combinator (`> p`, `+ p`,
/// `~ p`) is stored against an implied universal subject (the
/// anchor element layout matches against). Everywhere else a
/// leading combinator is invalid — `:is(> p)` must drop the entry,
/// not silently become `* > p` and match any `p` with a parent.
///
/// Entries carrying a pseudo-element are dropped too:
/// pseudo-elements are not allowed inside `:is()` / `:not()` /
/// `:where()` / `:has()` (etc.) arguments, and layout's `:has()`
/// matcher would otherwise ignore the pseudo-element and match
/// the bare element — a silent wrong positive (`:has(p::before)`
/// matching any `div` with a `p` descendant).
fn parse_forgiving_selector_list(text: &str, allow_relative: bool) -> Vec<Selector> {
    let mut out = Vec::new();
    for item in split_top_level(text, ',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let item = if allow_relative
            && (item.starts_with('>') || item.starts_with('+') || item.starts_with('~'))
        {
            format!("* {item}")
        } else {
            item.to_string()
        };
        if let Some(sel) = parse_complex_selector(&item)
            && sel.pseudo_element.is_none()
        {
            out.push(sel);
        }
    }
    out
}

/// Parse one complex selector: compounds joined by combinators.
fn parse_complex_selector(text: &str) -> Option<Selector> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = SelectorParser {
        chars: &chars,
        i: 0,
    };
    let mut sel = Selector::default();
    p.skip_ws();
    if p.eof() {
        return None;
    }
    if matches!(p.peek(), Some('>') | Some('+') | Some('~')) {
        return None; // leading combinator
    }
    sel.compounds.push(p.parse_compound()?);
    loop {
        let had_ws = p.skip_ws();
        if p.eof() {
            break;
        }
        let comb = match p.peek() {
            Some('>') => {
                p.i += 1;
                Combinator::Child
            }
            Some('+') => {
                p.i += 1;
                Combinator::NextSibling
            }
            Some('~') => {
                p.i += 1;
                Combinator::SubsequentSibling
            }
            Some(_) if had_ws => Combinator::Descendant,
            _ => return None,
        };
        p.skip_ws();
        if p.eof() {
            return None; // trailing combinator
        }
        sel.compounds.push(p.parse_compound()?);
        sel.combinators.push(comb);
    }
    // A pseudo-element may only appear on the last compound; move
    // it onto the selector. Stage 1B exceptions, all for the
    // valid-but-unmatched `-webkit-` pseudos (see
    // `PseudoElement::is_webkit_special`): they may sit in a
    // non-final compound (`:-webkit-autofill + label` — the part
    // stays in the compound, where layout's matcher reads a
    // pseudo-element part as never matching), they may be
    // followed by pseudo-classes in the last compound
    // (`::-webkit-scrollbar-thumb:hover`), and a second
    // pseudo-element may follow them
    // (`input:-webkit-autofill::first-line` — the final one is
    // the selector's, the special one stays as a part).
    for compound in sel.compounds.iter().take(sel.compounds.len().saturating_sub(1)) {
        if compound.parts.iter().any(|part| {
            matches!(part, SimpleSelector::PseudoElement(pe) if !pe.is_webkit_special())
        }) {
            return None;
        }
    }
    let pseudo = sel.compounds.last().and_then(|last| {
        last.parts.iter().rev().find_map(|part| match part {
            SimpleSelector::PseudoElement(pe) => Some(*pe),
            _ => None,
        })
    });
    if let Some(pe) = pseudo {
        let last = sel.compounds.last_mut().unwrap();
        // Remove only the final pseudo-element part (the one
        // just found); any `-webkit-` special before it stays.
        if let Some(pos) = last
            .parts
            .iter()
            .rposition(|part| matches!(part, SimpleSelector::PseudoElement(_)))
        {
            last.parts.remove(pos);
        }
        sel.pseudo_element = Some(pe);
        if last.parts.is_empty() {
            // A bare pseudo-element (`::before`, `:after`,
            // `::-webkit-scrollbar`, `::placeholder`) means the
            // universal selector's pseudo-element (`*::before`).
            // Returning None here poisoned the whole selector
            // list: Google sign-in's
            // `*,:after,:before{box-sizing:inherit}` dropped
            // entirely, so nothing inherited border-box and the
            // two-column card wrapped stacked (2026-12-23).
            last.parts.push(SimpleSelector::Universal);
        }
    }
    sel.has_unimplemented = selector_contains_has(&sel);
    Some(sel)
}

/// True when `sel` contains `:has(...)` anywhere — in its own
/// compounds or nested inside `:is()` / `:not()` / `:where()` /
/// `:has()` / `:host()` / `:host-context()` / `::slotted()`
/// arguments (`:not(:has(img))` counts). Backs
/// [`Selector::has_unimplemented`]: the flag must not claim "no
/// `:has()` here" for a selector whose `:has()` is merely nested.
fn selector_contains_has(sel: &Selector) -> bool {
    sel.compounds.iter().any(|compound| {
        compound.parts.iter().any(|part| match part {
            SimpleSelector::PseudoClass(pc) => match pc {
                PseudoClass::Has(_) => true,
                PseudoClass::Is(args)
                | PseudoClass::Not(args)
                | PseudoClass::Where(args)
                | PseudoClass::HostContext(args)
                | PseudoClass::Slotted(args) => {
                    args.iter().any(selector_contains_has)
                }
                PseudoClass::Host(Some(args)) => {
                    args.iter().any(selector_contains_has)
                }
                _ => false,
            },
            _ => false,
        })
    })
}

struct SelectorParser<'a> {
    chars: &'a [char],
    i: usize,
}

impl<'a> SelectorParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn eof(&self) -> bool {
        self.i >= self.chars.len()
    }

    /// Skip whitespace; true when any was skipped.
    fn skip_ws(&mut self) -> bool {
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.i += 1;
        }
        self.i > start
    }

    fn parse_compound(&mut self) -> Option<CompoundSelector> {
        let mut parts = Vec::new();
        // The most recent pseudo-element in this compound, if
        // any. Stage 1B: after a `-webkit-` special
        // (`PseudoElement::is_webkit_special`) a pseudo-class or
        // a further pseudo-element may still follow
        // (`::-webkit-scrollbar-thumb:hover`,
        // `input:-webkit-autofill::first-line`); after a
        // standard pseudo-element nothing may.
        let mut saw_pseudo_element: Option<PseudoElement> = None;
        loop {
            match self.peek() {
                None => break,
                Some(c) if c.is_whitespace() || c == '>' || c == '+' || c == '~' || c == ',' => {
                    break
                }
                Some('*') => {
                    if saw_pseudo_element.is_some() {
                        return None;
                    }
                    self.i += 1;
                    parts.push(SimpleSelector::Universal);
                }
                Some('#') | Some('.') => {
                    if saw_pseudo_element.is_some() {
                        return None;
                    }
                    let kind = self.peek().unwrap();
                    self.i += 1;
                    let name = self.parse_name()?;
                    parts.push(if kind == '#' {
                        SimpleSelector::Id(name)
                    } else {
                        SimpleSelector::Class(name)
                    });
                }
                Some('[') => {
                    if saw_pseudo_element.is_some() {
                        return None;
                    }
                    parts.push(self.parse_attribute()?);
                }
                Some(':') => match self.parse_pseudo()? {
                    PseudoOut::Element(pe) => {
                        if let Some(prev) = saw_pseudo_element
                            && !prev.is_webkit_special()
                        {
                            return None;
                        }
                        saw_pseudo_element = Some(pe);
                        parts.push(SimpleSelector::PseudoElement(pe));
                    }
                    PseudoOut::Class(pc) => {
                        if let Some(prev) = saw_pseudo_element
                            && !prev.is_webkit_special()
                        {
                            return None;
                        }
                        parts.push(SimpleSelector::PseudoClass(pc));
                    }
                },
                Some(c) if is_ident_start(c) => {
                    if saw_pseudo_element.is_some() {
                        return None;
                    }
                    let name = self.parse_name()?;
                    parts.push(SimpleSelector::Type(name.to_ascii_lowercase()));
                }
                _ => return None,
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(CompoundSelector { parts })
        }
    }

    /// An identifier: `[A-Za-z0-9_-]` plus non-ASCII, with `\x`
    /// escapes. `None` when empty.
    fn parse_name(&mut self) -> Option<String> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c == '\\' {
                self.i += 1;
                let esc = self.peek()?;
                out.push(esc);
                self.i += 1;
            } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                out.push(c);
                self.i += 1;
            } else {
                break;
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    fn parse_attribute(&mut self) -> Option<SimpleSelector> {
        debug_assert_eq!(self.peek(), Some('['));
        self.i += 1;
        self.skip_ws();
        let name = self.parse_name()?;
        self.skip_ws();
        if self.peek() == Some(']') {
            self.i += 1;
            return Some(SimpleSelector::Attribute {
                name,
                op: AttrOp::Exists,
                value: None,
                case_sensitive: None,
            });
        }
        let op = match (self.peek(), self.chars.get(self.i + 1).copied()) {
            (Some('='), _) => {
                self.i += 1;
                AttrOp::Equals
            }
            (Some('~'), Some('=')) => {
                self.i += 2;
                AttrOp::Includes
            }
            (Some('|'), Some('=')) => {
                self.i += 2;
                AttrOp::Dash
            }
            (Some('^'), Some('=')) => {
                self.i += 2;
                AttrOp::Prefix
            }
            (Some('$'), Some('=')) => {
                self.i += 2;
                AttrOp::Suffix
            }
            (Some('*'), Some('=')) => {
                self.i += 2;
                AttrOp::Substring
            }
            _ => return None,
        };
        self.skip_ws();
        let value = match self.peek() {
            Some('"') | Some('\'') => {
                let quote = self.peek().unwrap();
                self.i += 1;
                let mut out = String::new();
                loop {
                    match self.peek() {
                        None => return None,
                        Some(c) if c == quote => {
                            self.i += 1;
                            break;
                        }
                        Some('\\') => {
                            self.i += 1;
                            let esc = self.peek()?;
                            out.push(esc);
                            self.i += 1;
                        }
                        Some(c) => {
                            out.push(c);
                            self.i += 1;
                        }
                    }
                }
                out
            }
            Some(_) => self.parse_name()?,
            None => return None,
        };
        self.skip_ws();
        // An `i`/`s` case flag only counts when followed by `]` (or
        // whitespace then `]`).
        let mut case_sensitive = None;
        if let Some(flag) = self.peek()
            && matches!(flag, 'i' | 'I' | 's' | 'S')
            && self
                .chars
                .get(self.i + 1)
                .copied()
                .is_some_and(|c| c == ']' || c.is_whitespace())
        {
            case_sensitive = Some(matches!(flag, 's' | 'S'));
            self.i += 1;
            self.skip_ws();
        }
        if self.peek() != Some(']') {
            return None;
        }
        self.i += 1;
        Some(SimpleSelector::Attribute {
            name,
            op,
            value: Some(value),
            case_sensitive,
        })
    }

    /// Read the balanced `( ... )` after a functional pseudo-class.
    fn read_paren_arg(&mut self) -> Option<String> {
        if self.peek() != Some('(') {
            return None;
        }
        self.i += 1;
        let start = self.i;
        let mut depth = 1i32;
        while let Some(c) = self.peek() {
            match c {
                '"' | '\'' => {
                    let quote = c;
                    self.i += 1;
                    loop {
                        match self.peek() {
                            None => return None,
                            Some('\\') => self.i += 2,
                            Some(c2) if c2 == quote => {
                                self.i += 1;
                                break;
                            }
                            Some(_) => self.i += 1,
                        }
                    }
                }
                '(' => {
                    depth += 1;
                    self.i += 1;
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        let arg: String = self.chars[start..self.i].iter().collect();
                        self.i += 1;
                        return Some(arg);
                    }
                    self.i += 1;
                }
                _ => self.i += 1,
            }
        }
        None
    }

    fn parse_pseudo(&mut self) -> Option<PseudoOut> {
        debug_assert_eq!(self.peek(), Some(':'));
        self.i += 1;
        if self.peek() == Some(':') {
            self.i += 1;
            let name = self.parse_name()?.to_ascii_lowercase();
            return match name.as_str() {
                "before" => Some(PseudoOut::Element(PseudoElement::Before)),
                "after" => Some(PseudoOut::Element(PseudoElement::After)),
                "first-line" => Some(PseudoOut::Element(PseudoElement::FirstLine)),
                "first-letter" => Some(PseudoOut::Element(PseudoElement::FirstLetter)),
                "marker" => Some(PseudoOut::Element(PseudoElement::Marker)),
                "selection" => Some(PseudoOut::Element(PseudoElement::Selection)),
                // Stage 1B: valid-but-unmatched (see the
                // `PseudoElement` docs) — recognised so selector
                // lists mentioning them survive.
                "placeholder" | "-webkit-input-placeholder" => {
                    Some(PseudoOut::Element(PseudoElement::Placeholder))
                }
                "-webkit-scrollbar" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitScrollbar))
                }
                "-webkit-scrollbar-thumb" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitScrollbarThumb))
                }
                "-webkit-scrollbar-track" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitScrollbarTrack))
                }
                "-webkit-scrollbar-button" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitScrollbarButton))
                }
                "-webkit-scrollbar-corner" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitScrollbarCorner))
                }
                "-webkit-autofill" => {
                    Some(PseudoOut::Element(PseudoElement::WebkitAutofill))
                }
                // `::slotted(<compound>)`: functional, argument
                // required; stored as a pseudo-class part (see
                // `PseudoClass::Slotted`).
                "slotted" => {
                    let arg = self.read_paren_arg()?;
                    let list = parse_forgiving_selector_list(&arg, false);
                    if list.is_empty() {
                        return None;
                    }
                    Some(PseudoOut::Class(PseudoClass::Slotted(list)))
                }
                _ => None,
            };
        }
        let name = self.parse_name()?.to_ascii_lowercase();
        // Legacy single-colon pseudo-elements.
        match name.as_str() {
            "before" => return Some(PseudoOut::Element(PseudoElement::Before)),
            "after" => return Some(PseudoOut::Element(PseudoElement::After)),
            "first-line" => return Some(PseudoOut::Element(PseudoElement::FirstLine)),
            "first-letter" => return Some(PseudoOut::Element(PseudoElement::FirstLetter)),
            // Stage 1B: `:-webkit-autofill` is the canonical
            // single-colon spelling; the placeholder alias is
            // also seen single-colon in the wild.
            "-webkit-autofill" => {
                return Some(PseudoOut::Element(PseudoElement::WebkitAutofill));
            }
            "-webkit-input-placeholder" => {
                return Some(PseudoOut::Element(PseudoElement::Placeholder));
            }
            _ => {}
        }
        let pc = match name.as_str() {
            "root" => PseudoClass::Root,
            "first-child" => PseudoClass::FirstChild,
            "last-child" => PseudoClass::LastChild,
            "only-child" => PseudoClass::OnlyChild,
            "empty" => PseudoClass::Empty,
            "first-of-type" => PseudoClass::FirstOfType,
            "last-of-type" => PseudoClass::LastOfType,
            "only-of-type" => PseudoClass::OnlyOfType,
            "link" => PseudoClass::Link,
            "visited" => PseudoClass::Visited,
            "any-link" => PseudoClass::AnyLink,
            "hover" => PseudoClass::Hover,
            "active" => PseudoClass::Active,
            "focus" => PseudoClass::Focus,
            "focus-visible" => PseudoClass::FocusVisible,
            "focus-within" => PseudoClass::FocusWithin,
            "valid" => PseudoClass::Valid,
            "invalid" => PseudoClass::Invalid,
            "required" => PseudoClass::Required,
            "optional" => PseudoClass::Optional,
            "disabled" => PseudoClass::Disabled,
            "checked" => PseudoClass::Checked,
            "read-only" => PseudoClass::ReadOnly,
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                let arg = self.read_paren_arg()?;
                let ab = parse_an_plus_b(&arg)?;
                match name.as_str() {
                    "nth-child" => PseudoClass::NthChild(ab),
                    "nth-last-child" => PseudoClass::NthLastChild(ab),
                    "nth-of-type" => PseudoClass::NthOfType(ab),
                    _ => PseudoClass::NthLastOfType(ab),
                }
            }
            "not" | "is" | "where" | "has" => {
                let arg = self.read_paren_arg()?;
                // Only `:has()` takes relative selectors.
                let list = parse_forgiving_selector_list(&arg, name == "has");
                if list.is_empty() {
                    return None;
                }
                match name.as_str() {
                    "not" => PseudoClass::Not(list),
                    "is" => PseudoClass::Is(list),
                    "where" => PseudoClass::Where(list),
                    _ => PseudoClass::Has(list),
                }
            }
            // Record 160: `:host` and `:host(<compound>)`;
            // `:host-context(<compound>)` (Shadow DOM completion).
            "host-context" => {
                let arg = self.read_paren_arg()?;
                let list = parse_forgiving_selector_list(&arg, false);
                if list.is_empty() {
                    return None;
                }
                PseudoClass::HostContext(list)
            }
            "host" => {
                if self.peek() == Some('(') {
                    let arg = self.read_paren_arg()?;
                    let list = parse_forgiving_selector_list(&arg, false);
                    if list.is_empty() {
                        return None;
                    }
                    PseudoClass::Host(Some(list))
                } else {
                    PseudoClass::Host(None)
                }
            }
            _ => return None, // unknown pseudo-class invalidates the selector
        };
        Some(PseudoOut::Class(pc))
    }
}

enum PseudoOut {
    Element(PseudoElement),
    Class(PseudoClass),
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '-' || !c.is_ascii()
}

/// Parse an `an+b` argument: `odd`, `even`, `3`, `n`, `-n+3`, `2n+1`.
fn parse_an_plus_b(s: &str) -> Option<AnPlusB> {
    let t = s.trim().to_ascii_lowercase();
    if t == "odd" {
        return Some(AnPlusB { a: 2, b: 1 });
    }
    if t == "even" {
        return Some(AnPlusB { a: 2, b: 0 });
    }
    if let Ok(n) = t.parse::<i32>() {
        return Some(AnPlusB { a: 0, b: n });
    }
    let t: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    let npos = t.find('n')?;
    let (a_part, rest) = t.split_at(npos);
    let a = match a_part {
        "" | "+" => 1,
        "-" => -1,
        _ => a_part.parse::<i32>().ok()?,
    };
    let rest = &rest[1..];
    let b = if rest.is_empty() {
        0
    } else {
        rest.parse::<i32>().ok()?
    };
    Some(AnPlusB { a, b })
}

// ---- declarations & shorthands ----

fn decl(property: String, value: Value, important: bool) -> Declaration {
    Declaration {
        property,
        value,
        important,
    }
}

/// Stage 1B: translate one old-flexbox (2009) `-webkit-box-*`
/// declaration to its modern flexbox equivalent, pushing the
/// translated declaration onto `rule`. Returns `true` when the
/// declaration was handled (including deliberately emitting
/// nothing, for a leading `-webkit-box-direction: normal`);
/// `false` for an invalid or `var()` value, which the caller
/// retains under its prefixed name for the cascade to drop.
///
/// `box_vertical` / `box_reverse` / `box_direction_emitted` carry
/// the `-webkit-box-orient` + `-webkit-box-direction` pair across
/// one declaration block: each of the pair re-emits
/// `flex-direction` for the axis/reverse known so far, so the
/// later declaration wins in source order exactly as written,
/// and a standard `flex-direction` written after them (the usual
/// fallback-stack order) still overrides both.
fn translate_webkit_box(
    prop: &str,
    raw: &str,
    important: bool,
    rule: &mut Rule,
    box_vertical: &mut Option<bool>,
    box_reverse: &mut bool,
    box_direction_emitted: &mut bool,
) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    // A CSS-wide keyword translates to the same keyword on the
    // modern property, which the cascade already handles.
    if is_css_wide_keyword(&lower) {
        let target = match prop {
            "-webkit-box-orient" | "-webkit-box-direction" => "flex-direction",
            "-webkit-box-pack" => "justify-content",
            "-webkit-box-align" => "align-items",
            "-webkit-box-flex" => "flex-grow",
            "-webkit-box-lines" => "flex-wrap",
            "-webkit-box-ordinal-group" => "order",
            _ => return false,
        };
        rule.declarations
            .push(decl(target.to_string(), Value::Keyword(lower), important));
        return true;
    }
    let keyword = |rule: &mut Rule, target: &str, value: &str| {
        rule.declarations.push(decl(
            target.to_string(),
            Value::Keyword(value.to_string()),
            important,
        ));
    };
    match prop {
        "-webkit-box-orient" => {
            let vertical = match lower.as_str() {
                "horizontal" | "inline-axis" => false,
                "vertical" | "block-axis" => true,
                _ => return false,
            };
            *box_vertical = Some(vertical);
            *box_direction_emitted = true;
            let value = match (vertical, *box_reverse) {
                (false, false) => "row",
                (false, true) => "row-reverse",
                (true, false) => "column",
                (true, true) => "column-reverse",
            };
            keyword(rule, "flex-direction", value);
            true
        }
        "-webkit-box-direction" => {
            let reverse = match lower.as_str() {
                "normal" => false,
                "reverse" => true,
                _ => return false,
            };
            *box_reverse = reverse;
            // A leading `normal` is the default axis direction;
            // emitting `row` for it would clobber an earlier
            // standard `flex-direction`. Emit only when reversing
            // or when an earlier orient/direction already did.
            if reverse || *box_direction_emitted {
                *box_direction_emitted = true;
                let value = match (box_vertical.unwrap_or(false), reverse) {
                    (false, false) => "row",
                    (false, true) => "row-reverse",
                    (true, false) => "column",
                    (true, true) => "column-reverse",
                };
                keyword(rule, "flex-direction", value);
            }
            true
        }
        "-webkit-box-pack" => {
            let value = match lower.as_str() {
                "start" => "flex-start",
                "end" => "flex-end",
                "center" => "center",
                "justify" => "space-between",
                _ => return false,
            };
            keyword(rule, "justify-content", value);
            true
        }
        "-webkit-box-align" => {
            let value = match lower.as_str() {
                "start" => "flex-start",
                "end" => "flex-end",
                "center" => "center",
                "baseline" => "baseline",
                "stretch" => "stretch",
                _ => return false,
            };
            keyword(rule, "align-items", value);
            true
        }
        "-webkit-box-flex" => {
            // The 2009 flex factor distributes extra space over a
            // content-sized base — `flex-grow` (basis left auto),
            // not the `flex` shorthand (which zeroes the basis).
            match lower.parse::<f32>() {
                Ok(n) if n.is_finite() && n >= 0.0 => {
                    rule.declarations
                        .push(decl("flex-grow".to_string(), parse_value(raw), important));
                    true
                }
                _ => false,
            }
        }
        "-webkit-box-lines" => {
            let value = match lower.as_str() {
                "single" => "nowrap",
                "multiple" => "wrap",
                _ => return false,
            };
            keyword(rule, "flex-wrap", value);
            true
        }
        "-webkit-box-ordinal-group" => match lower.parse::<i64>() {
            // Ordinal groups are 1-based; `order` is 0-based.
            Ok(n) if n >= 1 => {
                rule.declarations.push(decl(
                    "order".to_string(),
                    parse_value(&(n - 1).to_string()),
                    important,
                ));
                true
            }
            _ => false,
        },
        _ => false,
    }
}

fn parse_declarations(block: &str, rule: &mut Rule, errors: &mut Vec<String>) {
    // Stage 1B old-flexbox state, per declaration block (see
    // `translate_webkit_box`).
    let mut box_vertical: Option<bool> = None;
    let mut box_reverse = false;
    let mut box_direction_emitted = false;
    for chunk in split_top_level(block, ';') {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let Some((prop, raw)) = split_top_level_once(chunk, ':') else {
            errors.push(format!("declaration without ':' skipped: {chunk:?}"));
            continue;
        };
        let prop = prop.trim().to_ascii_lowercase();
        let mut raw = raw.trim();
        if prop.is_empty() || raw.is_empty() {
            errors.push(format!("empty declaration skipped: {chunk:?}"));
            continue;
        }
        // A second top-level ':' in the value means a missing `;`
        // merged two declarations into one invalid one: both are lost.
        if split_top_level_once(raw, ':').is_some() {
            errors.push(format!(
                "declaration merged by missing ';' dropped: {chunk:?}"
            ));
            continue;
        }
        let mut important = false;
        if let Some(stripped) = strip_important(raw) {
            if stripped.is_empty() {
                errors.push(format!("empty declaration skipped: {chunk:?}"));
                continue;
            }
            raw = stripped;
            important = true;
        }
        // Stage 1B: `-webkit-` normalisation, before any
        // property-specific parsing, so stylesheet rules,
        // keyframe steps, and inline styles (parsed through a
        // synthetic rule) all reach the cascade unprefixed.
        // Old-flexbox `-webkit-box-*` values translate by value;
        // an untranslatable one is retained under its prefixed
        // name below and dropped by the cascade, as unknown
        // declarations always have been.
        let mut prop = prop;
        let mut raw_owned: Option<String> = None;
        if WEBKIT_BOX_PROPERTIES.contains(&prop.as_str())
            && translate_webkit_box(
                &prop,
                raw,
                important,
                rule,
                &mut box_vertical,
                &mut box_reverse,
                &mut box_direction_emitted,
            )
        {
            continue;
        }
        prop = normalize_property_name(&prop).to_string();
        if prop == "display" {
            // `display: -webkit-box` and friends (the 2009/2012
            // flexbox display values) are flex containers.
            raw_owned = match raw.trim().to_ascii_lowercase().as_str() {
                "-webkit-box" | "-webkit-flex" => Some("flex".to_string()),
                "-webkit-inline-box" | "-webkit-inline-flex" => {
                    Some("inline-flex".to_string())
                }
                _ => None,
            };
        } else if prop == "transition-property" || prop == "will-change" {
            // Property names inside the value normalise too:
            // `transition-property: -webkit-transform` must name
            // the property the cascade actually animates.
            let names: Vec<String> = split_top_level(raw, ',')
                .iter()
                .map(|name| {
                    let name = name.trim().to_ascii_lowercase();
                    normalize_property_name(&name).to_string()
                })
                .collect();
            let joined = names.join(", ");
            if joined != raw.trim() {
                raw_owned = Some(joined);
            }
        }
        let raw: &str = raw_owned.as_deref().unwrap_or(raw);
        match prop.as_str() {
            "margin" | "padding" => match expand_shorthand(&prop, raw, important) {
                Some(decls) => rule.declarations.extend(decls),
                None => rule
                    .declarations
                    .push(decl(prop, parse_value(raw), important)),
            },
            // `list-style` shorthand: type/position/image in any
            // order. Only the type is modelled; position/image
            // tokens are consumed so `list-style: none` (every
            // nav/footer) expands to `list-style-type: none`
            // instead of riding through as a shorthand the
            // cascade drops, leaving the inherited disc marker.
            // The shorthand resets the type, so no type token
            // (`inside`, `url(...)`) means the initial `disc`.
            "list-style" => {
                let ty = raw
                    .split_whitespace()
                    .map(|t| t.to_ascii_lowercase())
                    .find(|t| {
                        matches!(
                            t.as_str(),
                            "none"
                                | "disc"
                                | "circle"
                                | "square"
                                | "decimal"
                                | "decimal-leading-zero"
                                | "lower-alpha"
                                | "upper-alpha"
                                | "lower-roman"
                                | "upper-roman"
                                | "lower-latin"
                                | "upper-latin"
                        )
                    })
                    .unwrap_or_else(|| "disc".to_string());
                rule.declarations.push(decl(
                    "list-style-type".to_string(),
                    Value::Keyword(ty),
                    important,
                ));
            }
            "font" => match expand_font_shorthand(raw, important) {
                Some(decls) => rule.declarations.extend(decls),
                None => errors.push(format!("invalid font shorthand dropped: {chunk:?}")),
            },
            "border-radius" => match parse_border_radius(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "clip-path" => match parse_clip_path(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "box-shadow" => match parse_box_shadow(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "border" => match parse_border(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "border-width" => match parse_border_width(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "border-style" => match parse_border_style(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "border-color" => match parse_border_color(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            // Record 109 resume: `column-rule` is a border in
            // disguise — same `<width> <style> <color>` grammar
            // as `border`, so it reuses the border parsers (the
            // layout round stores it on the computed style;
            // painting the rule is a paint-round job).
            "column-rule" => match parse_border(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "column-rule-width" => match parse_border_width(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "column-rule-style" => match parse_border_style(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "column-rule-color" => match parse_border_color(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            // Record 112: `backdrop-filter` is a list of filter
            // functions (Facebook's uses are all `blur(Npx)`);
            // parsed + stored this round, painting is a
            // follow-up (backdrop capture pass).
            "backdrop-filter" => match parse_backdrop_filter(raw) {
                Some(v) => rule.declarations.push(decl(prop, v, important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "border-top" | "border-right" | "border-bottom" | "border-left" => {
                let side = match prop.as_str() {
                    "border-top" => 0,
                    "border-right" => 1,
                    "border-bottom" => 2,
                    _ => 3,
                };
                match parse_border_side(raw, side) {
                    Some(v) => rule.declarations.push(decl(prop, v, important)),
                    None => rule
                        .declarations
                        .push(decl(prop, Value::Raw(raw.to_string()), important)),
                }
            }
            // Record 97: per-side border longhands
            // (`border-top-width`, `border-bottom-color`, …).
            // A lone part parses to a `BorderSide` via
            // `parse_border_side` — but only when it carries
            // exactly that part: `border-top-width: 2px solid`
            // is invalid and must not smuggle the style in.
            // A `var()` / `calc()` value is kept typed so
            // `resolve_vars` can resolve it before `apply_decl`
            // (a `Raw` fallback would never resolve — see
            // `resolve_vars`). Facebook uses these longhands
            // with `var(--…)` pervasively
            // (`border-top-color: var(--primary-text)`), so the
            // typed path is the one that matters on real pages.
            "border-top-width" | "border-right-width" | "border-bottom-width"
            | "border-left-width" | "border-top-style" | "border-right-style"
            | "border-bottom-style" | "border-left-style" | "border-top-color"
            | "border-right-color" | "border-bottom-color" | "border-left-color" => {
                let side = match prop.as_str() {
                    "border-top-width" | "border-top-style" | "border-top-color" => 0,
                    "border-right-width" | "border-right-style" | "border-right-color" => 1,
                    "border-bottom-width" | "border-bottom-style" | "border-bottom-color" => 2,
                    _ => 3,
                };
                let want = if prop.ends_with("-width") {
                    "width"
                } else if prop.ends_with("-style") {
                    "style"
                } else {
                    "color"
                };
                let single = match parse_border_side(raw, side) {
                    Some(Value::BorderSide {
                        width, style, color, ..
                    }) => {
                        let only = match want {
                            "width" => width.is_some() && style.is_none() && color.is_none(),
                            "style" => style.is_some() && width.is_none() && color.is_none(),
                            _ => color.is_some() && width.is_none() && style.is_none(),
                        };
                        only.then_some(Value::BorderSide {
                            side,
                            width,
                            style,
                            color,
                        })
                    }
                    _ => None,
                };
                match single {
                    Some(v) => rule.declarations.push(decl(prop, v, important)),
                    None => match parse_value(raw) {
                        Value::Var { .. }
                        | Value::Calc(_)
                        | Value::Clamp { .. }
                        | Value::ColorVar { .. }
                        | Value::ColorMix { .. }
                        | Value::SystemColor(_) => {
                            rule.declarations.push(decl(prop, parse_value(raw), important))
                        }
                        // Record 104: a CSS-wide keyword on a
                        // border longhand (`border-top-color:
                        // unset`) is a valid declaration the
                        // cascade handles, not a `Raw` drop.
                        Value::Keyword(k)
                            if matches!(
                                k.as_str(),
                                "inherit" | "initial" | "unset" | "revert"
                            ) =>
                        {
                            rule.declarations.push(decl(prop, parse_value(raw), important))
                        }
                        _ => rule
                            .declarations
                            .push(decl(prop, Value::Raw(raw.to_string()), important)),
                    },
                }
            }
            // Record 97: logical border sides
            // (`border-inline-start`, `border-block-end`, …) and
            // the axis shorthands (`border-inline`,
            // `border-block`, expanded to their two sides like
            // `margin`/`padding` are). The physical side is
            // resolved at apply time against `direction`.
            "border-inline-start" | "border-inline-end" | "border-block-start"
            | "border-block-end" => {
                let (inline, start) = match prop.as_str() {
                    "border-inline-start" => (true, true),
                    "border-inline-end" => (true, false),
                    "border-block-start" => (false, true),
                    _ => (false, false),
                };
                match parse_border_logical_side(raw, inline, start) {
                    Some(v) => rule.declarations.push(decl(prop, v, important)),
                    None => rule
                        .declarations
                        .push(decl(prop, Value::Raw(raw.to_string()), important)),
                }
            }
            "border-inline" | "border-block" => {
                let inline = prop == "border-inline";
                let start_name = if inline {
                    "border-inline-start"
                } else {
                    "border-block-start"
                };
                let end_name = if inline {
                    "border-inline-end"
                } else {
                    "border-block-end"
                };
                match (
                    parse_border_logical_side(raw, inline, true),
                    parse_border_logical_side(raw, inline, false),
                ) {
                    (Some(a), Some(b)) => {
                        rule.declarations
                            .push(decl(start_name.to_string(), a, important));
                        rule.declarations
                            .push(decl(end_name.to_string(), b, important));
                    }
                    _ => rule
                        .declarations
                        .push(decl(prop, Value::Raw(raw.to_string()), important)),
                }
            }
            // Record 97: logical per-side border longhands
            // (`border-inline-start-width`,
            // `border-block-end-color`, …) — same shape as the
            // physical longhands above, with the axis+start
            // instead of a physical side. Facebook uses
            // `border-inline-start-width: 0` and
            // `border-inline-end-color: var(--xbot0hz)` in its
            // main stylesheet.
            "border-inline-start-width" | "border-inline-end-width"
            | "border-block-start-width" | "border-block-end-width"
            | "border-inline-start-style" | "border-inline-end-style"
            | "border-block-start-style" | "border-block-end-style"
            | "border-inline-start-color" | "border-inline-end-color"
            | "border-block-start-color" | "border-block-end-color" => {
                let (inline, start) = match prop.as_str() {
                    "border-inline-start-width" | "border-inline-start-style"
                    | "border-inline-start-color" => (true, true),
                    "border-inline-end-width" | "border-inline-end-style"
                    | "border-inline-end-color" => (true, false),
                    "border-block-start-width" | "border-block-start-style"
                    | "border-block-start-color" => (false, true),
                    _ => (false, false),
                };
                let want = if prop.ends_with("-width") {
                    "width"
                } else if prop.ends_with("-style") {
                    "style"
                } else {
                    "color"
                };
                let single = match parse_border_logical_side(raw, inline, start) {
                    Some(Value::BorderLogicalSide {
                        width, style, color, ..
                    }) => {
                        let only = match want {
                            "width" => width.is_some() && style.is_none() && color.is_none(),
                            "style" => style.is_some() && width.is_none() && color.is_none(),
                            _ => color.is_some() && width.is_none() && style.is_none(),
                        };
                        only.then_some(Value::BorderLogicalSide {
                            inline,
                            start,
                            width,
                            style,
                            color,
                        })
                    }
                    _ => None,
                };
                match single {
                    Some(v) => rule.declarations.push(decl(prop, v, important)),
                    None => match parse_value(raw) {
                        Value::Var { .. }
                        | Value::Calc(_)
                        | Value::Clamp { .. }
                        | Value::ColorVar { .. }
                        | Value::ColorMix { .. }
                        | Value::SystemColor(_) => {
                            rule.declarations.push(decl(prop, parse_value(raw), important))
                        }
                        // Record 104: a CSS-wide keyword on a
                        // border longhand (`border-top-color:
                        // unset`) is a valid declaration the
                        // cascade handles, not a `Raw` drop.
                        Value::Keyword(k)
                            if matches!(
                                k.as_str(),
                                "inherit" | "initial" | "unset" | "revert"
                            ) =>
                        {
                            rule.declarations.push(decl(prop, parse_value(raw), important))
                        }
                        _ => rule
                            .declarations
                            .push(decl(prop, Value::Raw(raw.to_string()), important)),
                    },
                }
            }
            // Record 97: single-corner `border-radius` longhands
            // — physical (`border-top-left-radius`) and logical
            // (`border-start-start-radius`, ~2090 uses in
            // Facebook's stylesheet). One length; the corner it
            // lands on is resolved at apply time. A `var()` /
            // `calc()` value is kept typed for `resolve_vars`.
            "border-top-left-radius" | "border-top-right-radius"
            | "border-bottom-right-radius" | "border-bottom-left-radius"
            | "border-start-start-radius" | "border-start-end-radius"
            | "border-end-start-radius" | "border-end-end-radius" => {
                match CssLength::from_value(&parse_value(raw)) {
                    Some(l) => rule
                        .declarations
                        .push(decl(prop, Value::BorderCorner(l), important)),
                    None => {
                        // `8px 8px` — horizontal + vertical radii
                        // for one corner; Pluto stores one length
                        // per corner (no elliptical radii, same as
                        // the shorthand's `/` drop), so take the
                        // horizontal (first) value.
                        let parts = split_top_level_ws(raw);
                        let two = match parts.as_slice() {
                            [a, b] => match (
                                CssLength::from_value(&parse_value(a)),
                                CssLength::from_value(&parse_value(b)),
                            ) {
                                (Some(la), Some(_)) => Some(la),
                                _ => None,
                            },
                            _ => None,
                        };
                        match two {
                            Some(l) => rule.declarations.push(decl(
                                prop,
                                Value::BorderCorner(l),
                                important,
                            )),
                            None => match parse_value(raw) {
                                Value::Var { .. }
                                | Value::Calc(_)
                                | Value::Clamp { .. }
                                | Value::ColorVar { .. } => rule.declarations.push(decl(
                                    prop,
                                    parse_value(raw),
                                    important,
                                )),
                                // Record 104: a CSS-wide keyword
                                // on a radius corner
                                // (`border-start-start-radius:
                                // inherit`, 5 uses in fb-main.css)
                                // is a valid declaration the
                                // cascade handles, not a `Raw` drop.
                                Value::Keyword(k)
                                    if matches!(
                                        k.as_str(),
                                        "inherit" | "initial" | "unset" | "revert"
                                    ) =>
                                {
                                    rule.declarations.push(decl(
                                        prop,
                                        parse_value(raw),
                                        important,
                                    ))
                                }
                                _ => rule.declarations.push(decl(
                                    prop,
                                    Value::Raw(raw.to_string()),
                                    important,
                                )),
                            },
                        }
                    }
                }
            }
            // M6 Rec 10: transition / animation shorthands expand
            // to structured values; the longhands keep their
            // parsed single values and are zipped by the layout
            // pass (`apply_decl`).
            "transition" => match parse_transition_shorthand(raw) {
                Some(list) => rule
                    .declarations
                    .push(decl(prop, Value::Transitions(list), important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            "animation" => match parse_animation_shorthand(raw) {
                Some(list) => rule
                    .declarations
                    .push(decl(prop, Value::Animations(list), important)),
                None => rule
                    .declarations
                    .push(decl(prop, Value::Raw(raw.to_string()), important)),
            },
            _ => rule
                .declarations
                .push(decl(prop, parse_value(raw), important)),
        }
    }
}

/// Strip a trailing `!important` (case-insensitive, whitespace
/// allowed around the `!`). Returns the value without it.
fn strip_important(raw: &str) -> Option<&str> {
    let t = raw.trim_end();
    let lower = t.to_ascii_lowercase();
    let stripped = lower.strip_suffix("important")?;
    let stripped = stripped.trim_end();
    let stripped = stripped.strip_suffix('!')?;
    Some(t[..stripped.len()].trim_end())
}

/// Expand `margin`/`padding: 1-4 values` into the four longhands.
/// Returns `None` when a token is not a length, percentage, or `auto`
/// (the declaration is then kept as a single `Raw` value).
fn expand_shorthand(prop: &str, raw: &str, important: bool) -> Option<Vec<Declaration>> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut vals = Vec::with_capacity(tokens.len());
    for t in &tokens {
        match parse_value(t) {
            Value::Length(v) => vals.push(Value::Length(v)),
            Value::Percentage(v) => vals.push(Value::Percentage(v)),
            Value::Em(v) => vals.push(Value::Em(v)),
            Value::Rem(v) => vals.push(Value::Rem(v)),
            Value::Vh(v) => vals.push(Value::Vh(v)),
            Value::Vw(v) => vals.push(Value::Vw(v)),
            Value::Keyword(k) if k == "auto" => vals.push(Value::Keyword(k)),
            _ => return None,
        }
    }
    let (top, right, bottom, left) = match vals.len() {
        1 => (
            vals[0].clone(),
            vals[0].clone(),
            vals[0].clone(),
            vals[0].clone(),
        ),
        2 => (
            vals[0].clone(),
            vals[1].clone(),
            vals[0].clone(),
            vals[1].clone(),
        ),
        3 => (
            vals[0].clone(),
            vals[1].clone(),
            vals[2].clone(),
            vals[1].clone(),
        ),
        4 => (
            vals[0].clone(),
            vals[1].clone(),
            vals[2].clone(),
            vals[3].clone(),
        ),
        _ => unreachable!(),
    };
    Some(vec![
        decl(format!("{prop}-top"), top, important),
        decl(format!("{prop}-right"), right, important),
        decl(format!("{prop}-bottom"), bottom, important),
        decl(format!("{prop}-left"), left, important),
    ])
}

const FONT_SIZE_KEYWORDS: &[&str] = &[
    "xx-small", "x-small", "small", "medium", "large", "x-large", "xx-large", "xxx-large",
    "larger", "smaller",
];

/// Expand `font: [style] [variant] [weight] size[/line-height] family`
/// into its longhands. Size + family are required; anything else
/// invalid returns `None` (the declaration is dropped).
fn expand_font_shorthand(raw: &str, important: bool) -> Option<Vec<Declaration>> {
    let tokens = split_top_level_ws(raw);
    if tokens.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut style: Option<String> = None;
    let mut variant: Option<String> = None;
    let mut weight: Option<Value> = None;
    // Style / variant / weight keywords before the size.
    while i < tokens.len() {
        let tok = tokens[i];
        let lower = tok.to_ascii_lowercase();
        match lower.as_str() {
            "italic" | "oblique" => {
                if style.is_some() {
                    return None;
                }
                style = Some(lower);
                i += 1;
            }
            "small-caps" => {
                if variant.is_some() {
                    return None;
                }
                variant = Some(lower);
                i += 1;
            }
            "bold" | "bolder" | "lighter" => {
                if weight.is_some() {
                    return None;
                }
                weight = Some(Value::Keyword(lower));
                i += 1;
            }
            "normal" => {
                i += 1; // `normal` for style/variant/weight: no decl needed
            }
            _ => {
                if let Ok(n) = tok.parse::<f32>() {
                    if (1.0..=1000.0).contains(&n) && weight.is_none() {
                        weight = Some(Value::Raw(tok.to_string()));
                        i += 1;
                    } else {
                        return None;
                    }
                } else {
                    break; // must be the size token
                }
            }
        }
    }
    if i >= tokens.len() {
        return None; // no size, no family
    }
    // Size token, optionally with `/line-height` (which may also be
    // split across tokens: `12px / 1.5`).
    let mut size_tok = tokens[i].to_string();
    i += 1;
    let mut line_height: Option<Value> = None;
    if size_tok.ends_with('/') {
        size_tok.pop();
        if i < tokens.len() {
            line_height = Some(parse_value(tokens[i]));
            i += 1;
        } else {
            return None;
        }
    } else if let Some((size_part, lh_part)) = size_tok.split_once('/') {
        let lh_part = lh_part.to_string();
        size_tok = size_part.to_string();
        if lh_part.is_empty() {
            if i < tokens.len() {
                line_height = Some(parse_value(tokens[i]));
                i += 1;
            } else {
                return None;
            }
        } else {
            line_height = Some(parse_value(&lh_part));
        }
    }
    let size = match parse_value(&size_tok) {
        v @ (Value::Length(_)
        | Value::Percentage(_)
        | Value::Em(_)
        | Value::Rem(_)
        | Value::Vh(_)
        | Value::Vw(_)) => v,
        Value::Keyword(k) if FONT_SIZE_KEYWORDS.contains(&k.as_str()) => Value::Keyword(k),
        _ => return None,
    };
    // A unitless line-height (`font: 12px/1.5 ...`) arrives as
    // `Raw` — accept it when it parses as a number; anything else
    // in that slot is not a line-height.
    if let Some(Value::Raw(raw)) = line_height.as_ref()
        && raw.trim().parse::<f32>().is_err()
    {
        return None;
    }
    if i >= tokens.len() {
        return None; // no family
    }
    let family = tokens[i..].join(" ");
    if family.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    if let Some(s) = style {
        out.push(decl(
            "font-style".to_string(),
            Value::Keyword(s),
            important,
        ));
    }
    if let Some(v) = variant {
        out.push(decl(
            "font-variant".to_string(),
            Value::Keyword(v),
            important,
        ));
    }
    if let Some(w) = weight {
        out.push(decl("font-weight".to_string(), w, important));
    }
    out.push(decl("font-size".to_string(), size, important));
    if let Some(lh) = line_height {
        out.push(decl("line-height".to_string(), lh, important));
    }
    out.push(decl(
        "font-family".to_string(),
        Value::Raw(family),
        important,
    ));
    Some(out)
}

/// Parse `border-radius: 1-4 lengths`. The elliptical part after `/`
/// is dropped (not modelled yet). `None` keeps the `Raw` fallback.
/// Format a [`ShapeRadius`] back to CSS (`50px`, `closest-side`).
fn fmt_shape_radius(radius: ShapeRadius) -> String {
    match radius {
        ShapeRadius::Length(l) => format!("{l}"),
        ShapeRadius::ClosestSide => "closest-side".to_string(),
        ShapeRadius::FarthestSide => "farthest-side".to_string(),
    }
}

/// Format an `at <position>` back to CSS. One token per axis
/// when both are start-anchored (`left top`, `20% center`);
/// otherwise the explicit 4-value edge-offset form (`right 10px
/// top 50%`), which the parser reads back exactly.
fn fmt_clip_position(position: (ClipEdgeOffset, ClipEdgeOffset)) -> String {
    let single = |o: ClipEdgeOffset, horizontal: bool| -> Option<String> {
        let (start_kw, end_kw) = if horizontal {
            ("left", "right")
        } else {
            ("top", "bottom")
        };
        Some(match o {
            ClipEdgeOffset::Start(CssLength::Percentage(0.0)) => start_kw.to_string(),
            ClipEdgeOffset::Start(CssLength::Percentage(50.0)) => "center".to_string(),
            ClipEdgeOffset::Start(CssLength::Percentage(100.0)) => end_kw.to_string(),
            ClipEdgeOffset::Start(l) => format!("{l}"),
            ClipEdgeOffset::End(CssLength::Percentage(0.0)) => end_kw.to_string(),
            ClipEdgeOffset::End(_) => return None,
        })
    };
    if let (Some(x), Some(y)) = (single(position.0, true), single(position.1, false)) {
        return format!("{x} {y}");
    }
    let pair = |o: ClipEdgeOffset, horizontal: bool| -> String {
        match o {
            ClipEdgeOffset::Start(l) => {
                format!("{} {l}", if horizontal { "left" } else { "top" })
            }
            ClipEdgeOffset::End(l) => {
                format!("{} {l}", if horizontal { "right" } else { "bottom" })
            }
        }
    };
    format!("{} {}", pair(position.0, true), pair(position.1, false))
}

/// Parse `clip-path: inset(...)` / `polygon(...)` /
/// `circle(...)` / `ellipse(...)` / `path(...)` / `none`. `None`
/// keeps the `Raw` fallback (the declaration is dropped). `url()`
/// references are out of scope, and `calc()`- / `var()`-bearing
/// values drop (record 99 behaviour, kept for every shape).
/// Parse a `clip-path` value (also used for the SVG
/// presentation attribute, record 182).
pub fn parse_clip_path_value(raw: &str) -> Option<Value> {
    parse_clip_path(raw)
}

fn parse_clip_path(raw: &str) -> Option<Value> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("none") {
        return Some(Value::ClipPath(ClipPath::None));
    }
    if raw.contains("calc(") || raw.contains("var(") {
        return None;
    }
    // `inset()` keeps its record-99 parser verbatim.
    if raw
        .strip_prefix("inset(")
        .and_then(|s| s.strip_suffix(')'))
        .is_some()
    {
        return parse_clip_path_inset(raw);
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("url(") {
        // Record 182: `url(#id)` / `url("#id")` — same-document
        // clipPath reference only. The id is case-sensitive, so
        // read it from the original text.
        let inner = raw.get(4..)?.strip_suffix(')')?.trim();
        let inner = inner
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(inner)
            .trim();
        let id = inner.strip_prefix('#')?;
        if id.is_empty() || id.contains(char::is_whitespace) {
            return None;
        }
        return Some(Value::ClipPath(ClipPath::Url(id.to_string())));
    }
    // `path()` data is case-sensitive (`M` vs `m`), so it is
    // read from the original text, not the lowered copy.
    if lower.starts_with("path(") {
        return parse_clip_path_fn(raw).map(Value::ClipPath);
    }
    let (name, inner) = lower.split_once('(')?;
    let inner = inner.strip_suffix(')')?;
    match name {
        "polygon" => parse_clip_polygon(inner).map(Value::ClipPath),
        "circle" => parse_clip_circle(inner).map(Value::ClipPath),
        "ellipse" => parse_clip_ellipse(inner).map(Value::ClipPath),
        _ => None,
    }
}

/// One length token as a [`CssLength`], or `None` when the token
/// is not a length in any unit this type models.
fn clip_length(tok: &str) -> Option<CssLength> {
    CssLength::from_value(&parse_value(tok.trim()))
}

/// A `circle()` / `ellipse()` radius token: a length (negative
/// radii are invalid CSS and drop the declaration), or an
/// extent keyword.
fn clip_shape_radius(tok: &str) -> Option<ShapeRadius> {
    match tok.trim() {
        "closest-side" => Some(ShapeRadius::ClosestSide),
        "farthest-side" => Some(ShapeRadius::FarthestSide),
        t => {
            let len = clip_length(t)?;
            let negative = matches!(
                len,
                CssLength::Px(v)
                    | CssLength::Percentage(v)
                    | CssLength::Em(v)
                    | CssLength::Rem(v)
                    | CssLength::Vh(v)
                    | CssLength::Vw(v)
                    if v < 0.0
            );
            if negative {
                return None;
            }
            Some(ShapeRadius::Length(len))
        }
    }
}

/// Split a shape prelude (`circle(50px at left top)`) at its
/// ` at <position>` tail: the head tokens and the position text.
/// A leading `at` (`circle(at center)`) is a tail with an empty
/// head.
fn split_at_tail(inner: &str) -> (&str, Option<&str>) {
    let inner = inner.trim();
    if let Some(pos) = inner.strip_prefix("at ") {
        return ("", Some(pos));
    }
    match inner.split_once(" at ") {
        Some((h, a)) => (h, Some(a)),
        None => (inner, None),
    }
}

/// Parse an `at <position>`: 1–2 values (keywords, lengths,
/// percentages) or the 3–4 value edge-offset form (`right 10px
/// top 20px`). A bare `center` in the 3–4 value form is not
/// modelled (it takes no offset) and drops the declaration.
fn parse_clip_position(s: &str) -> Option<(ClipEdgeOffset, ClipEdgeOffset)> {
    let toks: Vec<&str> = s.split_whitespace().collect();
    if toks.is_empty() || toks.len() > 4 {
        return None;
    }
    if toks.len() <= 2 {
        // One token per axis; a length's axis is its position
        // (first = x, second = y), a keyword keeps its own.
        #[derive(Clone, Copy)]
        enum Axis {
            X(ClipEdgeOffset),
            Y(ClipEdgeOffset),
            Either,
        }
        let classify = |tok: &str, first: bool| -> Option<Axis> {
            match tok {
                "left" => Some(Axis::X(ClipEdgeOffset::Start(CssLength::Percentage(0.0)))),
                "right" => Some(Axis::X(ClipEdgeOffset::End(CssLength::Percentage(0.0)))),
                "top" => Some(Axis::Y(ClipEdgeOffset::Start(CssLength::Percentage(0.0)))),
                "bottom" => Some(Axis::Y(ClipEdgeOffset::End(CssLength::Percentage(0.0)))),
                "center" => Some(Axis::Either),
                _ => {
                    let len = clip_length(tok)?;
                    Some(if first {
                        Axis::X(ClipEdgeOffset::Start(len))
                    } else {
                        Axis::Y(ClipEdgeOffset::Start(len))
                    })
                }
            }
        };
        let center = ClipEdgeOffset::CENTER;
        if toks.len() == 1 {
            return Some(match classify(toks[0], true)? {
                Axis::X(x) => (x, center),
                Axis::Y(y) => (center, y),
                Axis::Either => (center, center),
            });
        }
        let (a, b) = (classify(toks[0], true)?, classify(toks[1], false)?);
        return Some(match (a, b) {
            (Axis::X(x), Axis::Y(y)) | (Axis::Y(y), Axis::X(x)) => (x, y),
            (Axis::X(x), Axis::Either) => (x, center),
            (Axis::Either, Axis::Y(y)) | (Axis::Y(y), Axis::Either) => (center, y),
            (Axis::Either, Axis::Either) => (center, center),
            _ => return None,
        });
    }
    // 3–4 tokens: (keyword [offset]) pairs, one horizontal and
    // one vertical, in either order.
    let mut pairs: Vec<(bool, ClipEdgeOffset)> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let (horizontal, base) = match toks[i] {
            "left" => (true, ClipEdgeOffset::Start(CssLength::Percentage(0.0))),
            "right" => (true, ClipEdgeOffset::End(CssLength::Percentage(0.0))),
            "top" => (false, ClipEdgeOffset::Start(CssLength::Percentage(0.0))),
            "bottom" => (false, ClipEdgeOffset::End(CssLength::Percentage(0.0))),
            _ => return None,
        };
        i += 1;
        let edge = if i < toks.len()
            && let Some(len) = clip_length(toks[i])
        {
            i += 1;
            match base {
                ClipEdgeOffset::Start(_) => ClipEdgeOffset::Start(len),
                ClipEdgeOffset::End(_) => ClipEdgeOffset::End(len),
            }
        } else {
            base
        };
        pairs.push((horizontal, edge));
    }
    if pairs.len() != 2 || pairs[0].0 == pairs[1].0 {
        return None;
    }
    let x = pairs.iter().find(|p| p.0).map(|p| p.1)?;
    let y = pairs.iter().find(|p| !p.0).map(|p| p.1)?;
    Some((x, y))
}

/// `polygon([evenodd|nonzero,] <x> <y>, ...)`: comma-separated
/// point pairs. A segment that is not exactly two lengths (an
/// odd point count, a stray keyword) drops the declaration —
/// it must not panic, and a lone value cannot form a point.
fn parse_clip_polygon(inner: &str) -> Option<ClipPath> {
    let segments: Vec<&str> = inner.split(',').collect();
    if segments.is_empty() {
        return None;
    }
    let mut even_odd = false;
    let mut first = 0;
    match segments[0].trim() {
        "evenodd" => {
            even_odd = true;
            first = 1;
        }
        "nonzero" => first = 1,
        _ => {}
    }
    if segments.len() - first < 1 {
        return None;
    }
    let mut points = Vec::with_capacity(segments.len() - first);
    for seg in &segments[first..] {
        let toks: Vec<&str> = seg.split_whitespace().collect();
        if toks.len() != 2 {
            return None;
        }
        points.push((clip_length(toks[0])?, clip_length(toks[1])?));
    }
    Some(ClipPath::Polygon { points, even_odd })
}

/// `circle([<length> | closest-side | farthest-side]? [at
/// <position>]?)`: the radius defaults to `closest-side`, the
/// position to the centre.
fn parse_clip_circle(inner: &str) -> Option<ClipPath> {
    // Normalise runs of whitespace first: the `" at "` split
    // below would miss `50px  at  left top`.
    let inner = inner
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let (head, at) = split_at_tail(&inner);
    let head = head.trim();
    if !head.is_empty() && head.split_whitespace().count() > 1 {
        return None;
    }
    let radius = if head.is_empty() {
        ShapeRadius::ClosestSide
    } else {
        clip_shape_radius(head)?
    };
    let position = match at {
        Some(p) => parse_clip_position(p)?,
        None => (ClipEdgeOffset::CENTER, ClipEdgeOffset::CENTER),
    };
    Some(ClipPath::Circle { radius, position })
}

/// `ellipse([<length> <length> | <keyword>{1,2}]? [at
/// <position>]?)`: two lengths, or one keyword (both axes) or
/// two. A single length is invalid — an ellipse needs both radii.
fn parse_clip_ellipse(inner: &str) -> Option<ClipPath> {
    let inner = inner
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let (head, at) = split_at_tail(&inner);
    let toks: Vec<&str> = head.split_whitespace().collect();
    let (rx, ry) = match toks.len() {
        0 => (ShapeRadius::ClosestSide, ShapeRadius::ClosestSide),
        1 => match clip_shape_radius(toks[0])? {
            ShapeRadius::Length(_) => return None,
            kw => (kw, kw),
        },
        2 => (clip_shape_radius(toks[0])?, clip_shape_radius(toks[1])?),
        _ => return None,
    };
    if matches!(
        (rx, ry),
        (ShapeRadius::Length(_), ShapeRadius::ClosestSide)
            | (ShapeRadius::Length(_), ShapeRadius::FarthestSide)
            | (ShapeRadius::ClosestSide, ShapeRadius::Length(_))
            | (ShapeRadius::FarthestSide, ShapeRadius::Length(_))
    ) {
        return None;
    }
    let position = match at {
        Some(p) => parse_clip_position(p)?,
        None => (ClipEdgeOffset::CENTER, ClipEdgeOffset::CENTER),
    };
    Some(ClipPath::Ellipse { rx, ry, position })
}

/// `path([evenodd|nonzero,]? "<string>")`: the data is kept
/// verbatim (case-sensitive) and flattened at paint time. An
/// empty string clips nothing real, so it drops the declaration.
fn parse_clip_path_fn(raw: &str) -> Option<ClipPath> {
    let inner = raw.trim();
    let inner = inner.get("path(".len()..)?.strip_suffix(')')?;
    let inner = inner.trim();
    let (even_odd, data) = match inner.split_once(',') {
        Some((rule, rest)) if rule.trim().eq_ignore_ascii_case("evenodd") => {
            (true, rest.trim())
        }
        Some((rule, rest)) if rule.trim().eq_ignore_ascii_case("nonzero") => {
            (false, rest.trim())
        }
        _ => (false, inner),
    };
    let data = data.strip_prefix('"').and_then(|s| s.strip_suffix('"')).or_else(|| {
        data.strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
    })?;
    if data.trim().is_empty() {
        return None;
    }
    Some(ClipPath::Path {
        d: data.to_string(),
        even_odd,
    })
}

fn parse_clip_path_inset(raw: &str) -> Option<Value> {
    let inner = raw
        .strip_prefix("inset(")
        .and_then(|s| s.strip_suffix(')'))?;
    if inner.contains("calc(") || inner.contains("var(") {
        return None;
    }
    let (offsets, round) = match inner.split_once("round") {
        Some((o, r)) => (o, Some(r)),
        None => (inner, None),
    };
    let tokens: Vec<&str> = offsets.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut vals = Vec::with_capacity(tokens.len());
    for t in &tokens {
        vals.push(CssLength::from_value(&parse_value(t))?);
    }
    let (top, right, bottom, left) = match vals.len() {
        1 => (vals[0], vals[0], vals[0], vals[0]),
        2 => (vals[0], vals[1], vals[0], vals[1]),
        3 => (vals[0], vals[1], vals[2], vals[1]),
        4 => (vals[0], vals[1], vals[2], vals[3]),
        _ => unreachable!(),
    };
    let round = match round {
        Some(r) => Some(match parse_border_radius(r.trim())? {
            Value::BorderRadius(br) => br,
            _ => return None,
        }),
        None => None,
    };
    Some(Value::ClipPath(ClipPath::Inset {
        top,
        right,
        bottom,
        left,
        round,
    }))
}

fn parse_border_radius(raw: &str) -> Option<Value> {
    let before_slash = raw.split('/').next()?;
    let tokens: Vec<&str> = before_slash.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut vals = Vec::with_capacity(tokens.len());
    for t in &tokens {
        vals.push(CssLength::from_value(&parse_value(t))?);
    }
    let (tl, tr, br, bl) = match vals.len() {
        1 => (vals[0], vals[0], vals[0], vals[0]),
        2 => (vals[0], vals[1], vals[0], vals[1]),
        3 => (vals[0], vals[1], vals[2], vals[1]),
        4 => (vals[0], vals[1], vals[2], vals[3]),
        _ => unreachable!(),
    };
    Some(Value::BorderRadius(BorderRadius {
        top_left: tl,
        top_right: tr,
        bottom_right: br,
        bottom_left: bl,
    }))
}

/// Parse `box-shadow: <shadow>, ...`. `None` keeps the `Raw` fallback.
fn parse_box_shadow(raw: &str) -> Option<Value> {
    if raw.trim().eq_ignore_ascii_case("none") {
        return Some(Value::BoxShadow(Vec::new()));
    }
    let mut shadows = Vec::new();
    for part in split_top_level(raw, ',') {
        shadows.push(parse_one_box_shadow(part.trim())?);
    }
    if shadows.is_empty() {
        return None;
    }
    Some(Value::BoxShadow(shadows))
}

fn parse_one_box_shadow(s: &str) -> Option<BoxShadow> {
    let mut inset = false;
    let mut lengths = Vec::new();
    let mut color = None;
    for tok in split_top_level_ws(s) {
        if tok.eq_ignore_ascii_case("inset") {
            inset = true;
            continue;
        }
        if let Some(l) = CssLength::from_value(&parse_value(tok)) {
            lengths.push(l);
            continue;
        }
        if color.is_none() && let Some(c) = parse_color_token(tok) {
            color = Some(c);
            continue;
        }
        return None;
    }
    if lengths.len() < 2 || lengths.len() > 4 {
        return None;
    }
    Some(BoxShadow {
        inset,
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur: lengths.get(2).copied().unwrap_or(CssLength::Px(0.0)),
        spread: lengths.get(3).copied().unwrap_or(CssLength::Px(0.0)),
        color,
    })
}

/// Parse one box-shadow color token to its parsed [`Value`]
/// (record 114): any color form — a concrete color, a
/// `color-mix()` / `var()` / system color for cascade-time
/// resolution, or `currentcolor` for paint-time resolution.
/// `None` when the token is not a color at all.
fn parse_color_token(tok: &str) -> Option<Value> {
    let v = parse_value(tok);
    is_color_value(&v).then_some(v)
}

/// Parse one `border-style` keyword.
fn parse_border_style_keyword(tok: &str) -> Option<BorderStyle> {
    Some(match tok.to_ascii_lowercase().as_str() {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "dotted" => BorderStyle::Dotted,
        "dashed" => BorderStyle::Dashed,
        "solid" => BorderStyle::Solid,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

/// Parse one `border-width` token: a length, or the `thin` /
/// `medium` / `thick` keywords (1px / 3px / 5px per spec).
/// Percentages are invalid for border-width and rejected.
fn parse_border_width_token(tok: &str) -> Option<CssLength> {
    match tok.to_ascii_lowercase().as_str() {
        "thin" => Some(CssLength::Px(1.0)),
        "medium" => Some(CssLength::Px(3.0)),
        "thick" => Some(CssLength::Px(5.0)),
        _ => match CssLength::from_value(&parse_value(tok)) {
            Some(CssLength::Percentage(_)) | None => None,
            Some(l) => Some(l),
        },
    }
}

/// Parse a border color token: a color, `transparent`, or
/// `currentcolor` (current color — `None`, not an error).
/// Border colors stay concrete tuples (record 114 leaves
/// `color-mix()` in border colors out of scope — a mix there
/// falls back to `Raw`, as before).
fn parse_border_color_token(tok: &str) -> Option<Option<(u8, u8, u8, f32)>> {
    if tok.eq_ignore_ascii_case("transparent") {
        return Some(Some((0, 0, 0, 0.0)));
    }
    if tok.eq_ignore_ascii_case("currentcolor") {
        return Some(None);
    }
    match parse_value(tok) {
        Value::Color(r, g, b) => Some(Some((r, g, b, 1.0))),
        Value::ColorA(r, g, b, a) => Some(Some((r, g, b, a))),
        _ => None,
    }
}

/// Parse `border: <width> <style> <color>` (any order, any subset).
/// `None` keeps the `Raw` fallback.
fn parse_border(raw: &str) -> Option<Value> {
    let mut width = None;
    let mut style = None;
    let mut color = None;
    let mut seen_color = false;
    for tok in split_top_level_ws(raw) {
        if width.is_none()
            && let Some(w) = parse_border_width_token(tok)
        {
            width = Some(w);
            continue;
        }
        if style.is_none()
            && let Some(s) = parse_border_style_keyword(tok)
        {
            style = Some(s);
            continue;
        }
        if !seen_color
            && let Some(c) = parse_border_color_token(tok)
        {
            color = c;
            seen_color = true;
            continue;
        }
        return None;
    }
    if width.is_none() && style.is_none() && !seen_color {
        return None;
    }
    Some(Value::Border(Border::uniform(
        width.unwrap_or(CssLength::Px(3.0)),
        style.unwrap_or(BorderStyle::None),
        color,
    )))
}

/// Expand a 1-4 token list the `border-radius` way
/// (1→all, 2→vertical/horizontal, 3→top/horizontal/bottom,
/// 4→top/right/bottom/left). `None` keeps the `Raw` fallback.
fn expand_four<T: Copy>(vals: Vec<T>) -> Option<[T; 4]> {
    Some(match vals.len() {
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        4 => [vals[0], vals[1], vals[2], vals[3]],
        _ => return None,
    })
}

/// Parse `border-width: <1-4 widths>`.
fn parse_border_width(raw: &str) -> Option<Value> {
    let mut vals = Vec::new();
    for tok in split_top_level_ws(raw) {
        vals.push(parse_border_width_token(tok)?);
    }
    Some(Value::BorderWidths(expand_four(vals)?))
}

/// Parse `border-style: <1-4 styles>`, expanded per side.
fn parse_border_style(raw: &str) -> Option<Value> {
    let mut vals = Vec::new();
    for tok in split_top_level_ws(raw) {
        vals.push(parse_border_style_keyword(tok)?);
    }
    Some(Value::BorderStyle(expand_four(vals)?))
}

/// Parse `border-color: <1-4 colors>`, expanded per side.
fn parse_border_color(raw: &str) -> Option<Value> {
    let mut vals = Vec::new();
    for tok in split_top_level_ws(raw) {
        vals.push(parse_border_color_token(tok)?);
    }
    Some(Value::BorderColor(expand_four(vals)?))
}

/// Parse `border-top|right|bottom|left: <width> <style> <color>`.
fn parse_border_side(raw: &str, side: usize) -> Option<Value> {
    let mut width = None;
    let mut style = None;
    let mut color: Option<Option<(u8, u8, u8, f32)>> = None;
    for tok in split_top_level_ws(raw) {
        if width.is_none()
            && let Some(w) = parse_border_width_token(tok)
        {
            width = Some(w);
            continue;
        }
        if style.is_none()
            && let Some(s) = parse_border_style_keyword(tok)
        {
            style = Some(s);
            continue;
        }
        if color.is_none()
            && let Some(c) = parse_border_color_token(tok)
        {
            color = Some(c);
            continue;
        }
        return None;
    }
    if width.is_none() && style.is_none() && color.is_none() {
        return None;
    }
    Some(Value::BorderSide {
        side,
        width,
        style,
        color,
    })
}

/// Parse `border-inline-start|end` / `border-block-start|end`:
/// `<width> <style> <color>` — same token walk as
/// [`parse_border_side`], but the physical side is resolved at
/// apply time, so the result is a `BorderLogicalSide`.
fn parse_border_logical_side(raw: &str, inline: bool, start: bool) -> Option<Value> {
    let mut width = None;
    let mut style = None;
    let mut color: Option<Option<(u8, u8, u8, f32)>> = None;
    for tok in split_top_level_ws(raw) {
        if width.is_none()
            && let Some(w) = parse_border_width_token(tok)
        {
            width = Some(w);
            continue;
        }
        if style.is_none()
            && let Some(s) = parse_border_style_keyword(tok)
        {
            style = Some(s);
            continue;
        }
        if color.is_none()
            && let Some(c) = parse_border_color_token(tok)
        {
            color = Some(c);
            continue;
        }
        return None;
    }
    if width.is_none() && style.is_none() && color.is_none() {
        return None;
    }
    Some(Value::BorderLogicalSide {
        inline,
        start,
        width,
        style,
        color,
    })
}

// ---- values ----

/// Interpret one raw value string as a typed [`Value`].
pub fn parse_value(raw: &str) -> Value {
    // A comment inside a value (`red /* c */`) is stripped here
    // (see `strip_comments`); values arriving through a parsed
    // stylesheet are already clean, so this is a no-op for them.
    let raw = strip_comments(raw);
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    // NOTE: `rem` must be checked before `em` ("2rem" ends in "em").
    if let Some(num) = lower.strip_suffix("rem")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Rem(v);
    }
    if let Some(num) = lower.strip_suffix("em")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Em(v);
    }
    // Record 177: small/large/dynamic viewport units map to
    // the plain viewport units (Pluto has no collapsing
    // browser chrome, so svh == lvh == dvh == vh here).
    for unit in ["svh", "lvh", "dvh"] {
        if let Some(num) = lower.strip_suffix(unit)
            && let Ok(v) = num.trim().parse::<f32>()
        {
            return Value::Vh(v);
        }
    }
    for unit in ["svw", "lvw", "dvw"] {
        if let Some(num) = lower.strip_suffix(unit)
            && let Ok(v) = num.trim().parse::<f32>()
        {
            return Value::Vw(v);
        }
    }
    if let Some(num) = lower.strip_suffix("vh")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Vh(v);
    }
    if let Some(num) = lower.strip_suffix("vw")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Vw(v);
    }
    if let Some(num) = lower.strip_suffix("px")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v);
    }
    // Record 97: absolute lengths convert to px (1in = 96px,
    // 1pt = 1/72in, 1pc = 12pt, 1cm = 96/2.54px, 1mm = 96/25.4px,
    // 1q = 96/101.6px). Facebook's radii use `pt` (`23.5pt`).
    if let Some(num) = lower.strip_suffix("pt")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 96.0 / 72.0);
    }
    if let Some(num) = lower.strip_suffix("pc")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 16.0);
    }
    if let Some(num) = lower.strip_suffix("in")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 96.0);
    }
    if let Some(num) = lower.strip_suffix("cm")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 96.0 / 2.54);
    }
    if let Some(num) = lower.strip_suffix("mm")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 96.0 / 25.4);
    }
    if let Some(num) = lower.strip_suffix('q')
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Length(v * 96.0 / 101.6);
    }
    if let Some(num) = lower.strip_suffix('%')
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Percentage(v);
    }
    // Time: `ms` before `s` ("300ms" ends in "s" too). Negative
    // times are legal delays (record 175: `transition-delay:
    // -30s` starts the transition partway through — the WPT
    // interpolation harness parks progress with exactly that,
    // and rejecting it silently zeroed every delay). Duration
    // consumers clamp to 0 where a negative duration is invalid.
    if let Some(num) = lower.strip_suffix("ms")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Time(v / 1000.0);
    }
    if let Some(num) = lower.strip_suffix('s')
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Time(v);
    }
    // Angles, in degrees: `deg` / `turn` / `rad`.
    if let Some(num) = lower.strip_suffix("deg")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Angle(v);
    }
    if let Some(num) = lower.strip_suffix("turn")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Angle(v * 360.0);
    }
    if let Some(num) = lower.strip_suffix("rad")
        && let Ok(v) = num.trim().parse::<f32>()
    {
        return Value::Angle(v * 180.0 / std::f32::consts::PI);
    }
    if let Ok(v) = s.parse::<f32>() {
        // A bare number is either a unitless zero (`margin: 0`,
        // the only bare number that is a length) or a plain number
        // (`flex-grow: 2`, `opacity: 0.5`, `line-height: 1.5`).
        // Only zero becomes a `Length`; any other bare number
        // stays `Raw`, so a consumer that needs a number
        // (`number_value`) reads it and a consumer that needs a
        // length (`dim_value`) drops it — and, critically, `flex:
        // 1` (a grow number) is never confused with `flex: 1px`
        // (a basis width) the way the old code conflated them.
        if v == 0.0 {
            return Value::Length(0.0);
        }
        return Value::Raw(s.to_string());
    }
    if let Some(hex) = lower.strip_prefix('#')
        && let Some((r, g, b, a)) = parse_hex_color(hex)
    {
        if a >= 1.0 {
            return Value::Color(r, g, b);
        }
        return Value::ColorA(r, g, b, a);
    }
    if lower.starts_with("rgba(")
        && lower.ends_with(')')
        && let Some(c) = parse_rgba(&lower[5..lower.len() - 1])
    {
        return Value::ColorA(c.0, c.1, c.2, c.3);
    }
    // Record 97: `rgb(var(--name))` / `rgba(var(--name), a)` —
    // the var holds an `r, g, b` triplet, so this is a typed
    // `ColorVar`, not `Raw` (Facebook uses it 583 times in its
    // main stylesheet: `color`, `background-color`, and the
    // border color longhands).
    if let Some(v) = parse_color_var(s) {
        return v;
    }
    // Record 104: `color-mix(...)` (Facebook: 67 uses, all
    // `in srgb`, mostly `var(--x) N%, transparent`). Parsed
    // before the generic function branch below, which would
    // otherwise claim it as a transform list.
    if lower.starts_with("color-mix(")
        && lower.ends_with(')')
        && let Some(v) = parse_color_mix(s)
    {
        return v;
    }
    if lower.starts_with("rgb(")
        && lower.ends_with(')')
        && let Some(c) = parse_rgb(&lower[4..lower.len() - 1])
    {
        return Value::Color(c.0, c.1, c.2);
    }
    if lower.starts_with("hsla(")
        && lower.ends_with(')')
        && let Some(c) = parse_hsl(&lower[5..lower.len() - 1], true)
    {
        return Value::ColorA(c.0, c.1, c.2, c.3);
    }
    if lower.starts_with("hsl(")
        && lower.ends_with(')')
        && let Some(c) = parse_hsl(&lower[4..lower.len() - 1], false)
    {
        return Value::Color(c.0, c.1, c.2);
    }
    if let Some(c) = named_color(&lower) {
        return Value::Color(c.0, c.1, c.2);
    }
    // Record 114: CSS system colors (`Canvas`, `CanvasText`,
    // `LinkText`, …) parse to a typed value, resolved at cascade
    // time against the document theme — never baked in here, so
    // one stylesheet serves both themes.
    if let Some(c) = system_color(&lower) {
        return Value::SystemColor(c);
    }
    if lower.starts_with("url(") && lower.ends_with(')') {
        // Stage 11 Rec 3: `background-image: url(...)` parses to
        // a typed value instead of `Raw`, so the cascade can read
        // it without re-parsing text.
        let inner = s[4..s.len() - 1]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if !inner.is_empty() {
            return Value::Url(inner.to_string());
        }
    }
    // `var()` / `calc()` / `clamp()` / transform functions, before
    // the keyword fallthrough (they all contain parens, so the
    // keyword arm below would never claim them — but `Raw` would).
    if lower.starts_with("var(") && lower.ends_with(')')
        && let Some(v) = parse_var_value(&s[4..s.len() - 1]) {
            return v;
        }
    if lower.starts_with("calc(") && lower.ends_with(')')
        && let Some(e) = parse_calc_str(&s[5..s.len() - 1]) {
            return Value::Calc(e);
        }
    if lower.starts_with("clamp(") && lower.ends_with(')') {
        let inner = &s[6..s.len() - 1];
        let parts = split_top_level(inner, ',');
        if parts.len() == 3
            && let (Some(min), Some(val), Some(max)) = (
                parse_calc_str(parts[0]),
                parse_calc_str(parts[1]),
                parse_calc_str(parts[2]),
            ) {
                return Value::Clamp {
                    min: Box::new(min),
                    val: Box::new(val),
                    max: Box::new(max),
                };
            }
    }
    // `min(...)` / `max(...)` (record 177): math functions
    // over calc expressions, stored as a Calc value.
    for (prefix, is_min) in [("min(", true), ("max(", false)] {
        if lower.starts_with(prefix) && lower.ends_with(')') {
            let inner = &s[prefix.len()..s.len() - 1];
            let parts = split_top_level(inner, ',');
            let args: Option<Vec<CalcExpr>> =
                parts.iter().map(|part| parse_calc_str(part)).collect();
            if let Some(args) = args
                && !args.is_empty()
            {
                return Value::Calc(if is_min {
                    CalcExpr::Min(args)
                } else {
                    CalcExpr::Max(args)
                });
            }
        }
    }
    // CSS gradients (Stage 15, M7 Phase 2, Rec 7): parse before
    // the generic function branch below — `linear-gradient(`
    // contains a paren, so `parse_transform_list` would claim it
    // first. An unparseable gradient falls through to `Raw`.
    if lower.starts_with("linear-gradient(") && lower.ends_with(')')
        && let Some(g) = parse_gradient(&s[16..s.len() - 1], true) {
            return Value::Gradient(g);
        }
    if lower.starts_with("radial-gradient(") && lower.ends_with(')')
        && let Some(g) = parse_gradient(&s[16..s.len() - 1], false) {
            return Value::Gradient(g);
        }
    if s.contains('(')
        && let Some(list) = parse_transform_list(s) {
            return Value::Transform(list);
        }
    if s.split_whitespace().count() == 1
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        // A CSS identifier — digits allowed after the first
        // character (`preserve-3d`, record 181).
        return Value::Keyword(lower);
    }
    Value::Raw(s.to_string())
}

/// Parse the inside of `var(...)`: `--name` plus an optional
/// fallback (itself a parsed [`Value`]; a nested `var()` in the
/// fallback is allowed — `parse_value` recurses for it).
fn parse_var_value(inner: &str) -> Option<Value> {
    let (name, fallback) = match split_top_level_once(inner, ',') {
        Some((n, f)) => (n.trim(), Some(f.trim())),
        None => (inner.trim(), None),
    };
    if !name.starts_with("--") || name.len() < 3 {
        return None;
    }
    Some(Value::Var {
        name: name.to_string(),
        fallback: fallback.map(|f| Box::new(parse_value(f))),
    })
}

/// Parse one angle token (`45deg` / `0.5turn` / `1rad`) to
/// degrees, or `None` when it is not an angle.
fn parse_angle_value(tok: &str) -> Option<f32> {
    match parse_value(tok) {
        Value::Angle(a) => Some(a),
        _ => None,
    }
}

/// Parse the inside of `linear-gradient(...)` /
/// `radial-gradient(...)` (without the parens) into a
/// [`Gradient`]. `linear` selects the linear form. Missing stop
/// offsets are distributed evenly (first 0, last 1); offsets may
/// be `%` or a bare number (read as a fraction); `px` offsets are
/// not supported and fail the parse. A gradient with fewer than
/// two stops fails the parse.
fn parse_gradient(inner: &str, linear: bool) -> Option<Gradient> {
    let parts = split_top_level(inner, ',');
    if parts.len() < 2 {
        return None;
    }
    let mut rest: &[&str] = &parts;
    let mut kind = if linear {
        GradientKind::Linear { angle_deg: 180.0 }
    } else {
        GradientKind::Radial {
            center: (0.5, 0.5),
            shape: RadialShape::Ellipse,
            extent: RadialExtent::FarthestCorner,
        }
    };
    // The first part may be geometry, not a stop: an angle / `to
    // ...` direction (linear), or a shape / extent / `at ...`
    // position (radial). A part whose first token parses as a
    // colour is a stop, not geometry.
    let first = parts[0].trim();
    let first_is_stop = parse_gradient_stop(first).is_some();
    if !first_is_stop {
        if linear {
            if let Some(angle) = parse_angle_value(first) {
                kind = GradientKind::Linear { angle_deg: angle };
                rest = &parts[1..];
            } else {
                let angle = parse_to_direction(first)?;
                kind = GradientKind::Linear { angle_deg: angle };
                rest = &parts[1..];
            }
        } else {
            let lower = first.to_ascii_lowercase();
            if lower.contains("circle")
                || lower.contains("ellipse")
                || lower.contains("closest")
                || lower.contains("farthest")
                || lower.contains(" at ")
                || lower.ends_with(" at")
                || lower.starts_with("at ")
            {
                kind = parse_radial_prelude(first)?;
                rest = &parts[1..];
            } else {
                return None;
            }
        }
    }
    let mut stops: Vec<(Option<f32>, Value)> =
        Vec::with_capacity(rest.len());
    for part in rest {
        let (offset, color) = parse_gradient_stop(part.trim())?;
        stops.push((offset, color));
    }
    if stops.len() < 2 {
        return None;
    }
    // Distribute missing offsets, per CSS: the first stop
    // defaults to 0, the last to 1, and runs between known
    // offsets interpolate evenly.
    if stops[0].0.is_none() {
        stops[0].0 = Some(0.0);
    }
    let last = stops.len() - 1;
    if stops[last].0.is_none() {
        stops[last].0 = Some(1.0);
    }
    let mut resolved: Vec<GradientStop> = Vec::with_capacity(stops.len());
    let mut i = 0;
    while i < stops.len() {
        if stops[i].0.is_some() {
            resolved.push(GradientStop {
                offset: stops[i].0.unwrap(),
                color: stops[i].1.clone(),
            });
            i += 1;
            continue;
        }
        // A run of missing offsets starting at i, ending at the
        // next known offset (both ends are known now: the first
        // and last stops were pinned above).
        let mut j = i;
        while j < stops.len() && stops[j].0.is_none() {
            j += 1;
        }
        let start = stops[i - 1].0.unwrap();
        let end = stops[j].0.unwrap();
        let run = j - i;
        for k in 0..run {
            let f = (k + 1) as f32 / (run + 1) as f32;
            resolved.push(GradientStop {
                offset: start + (end - start) * f,
                color: stops[i + k].1.clone(),
            });
        }
        i = j;
    }
    // Offsets must be non-decreasing (a stop behind the previous
    // one clamps to it, per CSS).
    let mut prev = f32::NEG_INFINITY;
    for stop in &mut resolved {
        if stop.offset < prev {
            stop.offset = prev;
        }
        prev = stop.offset;
    }
    Some(Gradient {
        kind,
        stops: resolved,
    })
}

/// Parse one gradient stop (`red`, `red 50%`, `#fff 0.2`,
/// `color-mix(in srgb, red 30%, blue) 50%`): the colour plus
/// an optional offset (fraction). `None` when the first token
/// is not a colour. The split is paren-aware
/// ([`split_top_level_ws`]), so a function colour
/// (`color-mix(...)`, `rgb(255, 0, 0)`, `var(--x)`) is one
/// token even with spaces inside. The colour is kept as its
/// parsed [`Value`] — a `color-mix()` / `var()` /
/// `currentcolor` / system color resolves at cascade time
/// (record 114); only a concrete color is resolved here.
fn parse_gradient_stop(part: &str) -> Option<(Option<f32>, Value)> {
    let toks = split_top_level_ws(part);
    let color_tok = toks.first()?;
    let color = parse_value(color_tok);
    if !is_color_value(&color) {
        return None;
    }
    let offset = match toks.get(1) {
        None => None,
        Some(tok) => {
            let tok = tok.trim();
            if let Some(num) = tok.strip_suffix('%')
                && let Ok(v) = num.trim().parse::<f32>()
            {
                Some(v / 100.0)
            } else if let Ok(v) = tok.parse::<f32>() {
                Some(v)
            } else {
                // A second token that is neither % nor a bare
                // number (e.g. `10px`) — unsupported.
                return None;
            }
        }
    };
    if toks.len() > 2 {
        return None;
    }
    Some((offset, color))
}

/// Parse a `to <side>` direction (`to top`, `to bottom right`,
/// ...) to degrees (0 = to top, 90 = to right, 180 = to bottom,
/// 270 = to left).
fn parse_to_direction(s: &str) -> Option<f32> {
    let lower = s.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("to ")?.trim();
    let words: Vec<&str> = rest.split_whitespace().collect();
    let (mut vertical, mut horizontal): (Option<f32>, Option<f32>) = (None, None);
    for w in words {
        match w {
            "top" => vertical = Some(-1.0),
            "bottom" => vertical = Some(1.0),
            "left" => horizontal = Some(-1.0),
            "right" => horizontal = Some(1.0),
            _ => return None,
        }
    }
    let (v, h) = (vertical.unwrap_or(0.0), horizontal.unwrap_or(0.0));
    if v == 0.0 && h == 0.0 {
        return None;
    }
    // atan2 of (horizontal, -vertical): CSS 0deg is "to top".
    Some(h.atan2(-v).to_degrees().rem_euclid(360.0))
}

/// Parse a radial prelude (`circle`, `ellipse at 20% 30%`,
/// `farthest-side`, `circle closest-corner at left top`, ...).
fn parse_radial_prelude(s: &str) -> Option<GradientKind> {
    let lower = s.trim().to_ascii_lowercase();
    let mut shape = RadialShape::Ellipse;
    let mut extent = RadialExtent::FarthestCorner;
    let mut center = (0.5f32, 0.5f32);
    // Split off an `at <position>` tail first.
    let (head, at) = match lower.split_once(" at ") {
        Some((h, a)) => (h, Some(a)),
        None => (lower.as_str(), None),
    };
    for tok in head.split_whitespace() {
        match tok {
            "circle" => shape = RadialShape::Circle,
            "ellipse" => shape = RadialShape::Ellipse,
            "closest-side" => extent = RadialExtent::ClosestSide,
            "farthest-side" => extent = RadialExtent::FarthestSide,
            "closest-corner" => extent = RadialExtent::ClosestCorner,
            "farthest-corner" => extent = RadialExtent::FarthestCorner,
            "" => {}
            _ => return None,
        }
    }
    if let Some(pos) = at {
        let toks: Vec<&str> = pos.split_whitespace().collect();
        if toks.is_empty() || toks.len() > 2 {
            return None;
        }
        let parse_pos = |t: &str| -> Option<f32> {
            match t {
                "left" | "top" => Some(0.0),
                "center" => Some(0.5),
                "right" | "bottom" => Some(1.0),
                _ => {
                    if let Some(num) = t.strip_suffix('%')
                        && let Ok(v) = num.parse::<f32>()
                    {
                        Some(v / 100.0)
                    } else {
                        None
                    }
                }
            }
        };
        let x = parse_pos(toks[0])?;
        let y = if toks.len() == 2 {
            parse_pos(toks[1])?
        } else {
            0.5
        };
        center = (x, y);
    }
    Some(GradientKind::Radial {
        center,
        shape,
        extent,
    })
}

/// Parse a `transform` function list: `translate(...) scale(...)
/// rotate(...) skew(...) matrix(...)` (comma- or space-separated
/// arguments), `none` → the empty list. Returns `None` when the
/// text is not a transform list at all (so `parse_value` falls
/// through to `Raw`).
/// Parse a `backdrop-filter` value into a filter-function list
/// (Record 112): `none` → the empty list; otherwise a
/// whitespace-separated list of `name(args)` functions. Any
/// function outside the modelled set (`drop-shadow()`, `url()`,
/// a `var()` inside the list, garbage) fails the whole parse
/// and the declaration falls back to `Raw`. A bare `var(--x)`
/// delegates to the generic value parser (`Value::Var`), which
/// the cascade resolves before apply (a custom property holding
/// `blur(20px)` re-parses through
/// [`parse_backdrop_filter_list`] at apply time).
fn parse_backdrop_filter(s: &str) -> Option<Value> {
    // A bare `var(--x)` is not a filter function — hand it to
    // the generic value parser, which turns it into `Value::Var`
    // for the cascade to resolve (a `var()` inside a function,
    // e.g. `blur(var(--r))`, is not supported and falls back
    // to `Raw` below).
    let lower = s.trim().to_ascii_lowercase();
    if lower.starts_with("var(") && lower.ends_with(')') {
        return Some(parse_value(s));
    }
    parse_backdrop_filter_list(s).map(Value::BackdropFilter)
}

/// The list form of [`parse_backdrop_filter`], shared with the
/// layout pass for `Raw` values.
pub fn parse_backdrop_filter_list(s: &str) -> Option<Vec<FilterFunction>> {
    let lower = s.trim().to_ascii_lowercase();
    if lower == "none" {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let len = |tok: &str| -> Option<CssLength> { CssLength::from_value(&parse_value(tok)) };
    // A `<number>` or `<percentage>` as a plain factor (`150%`
    // → 1.5); negative or non-finite factors are invalid.
    let factor = |tok: &str| -> Option<f32> {
        let t = tok.trim();
        let v = if let Some(p) = t.strip_suffix('%') {
            p.trim().parse::<f32>().ok().map(|v| v / 100.0)?
        } else {
            t.parse::<f32>().ok()?
        };
        if v < 0.0 || !v.is_finite() {
            None
        } else {
            Some(v)
        }
    };
    loop {
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        // Function name, up to '(' — letters, digits and
        // hyphens (`hue-rotate` has one; the transform parser's
        // letters-only scan would stop at it).
        let name_start = i;
        while i < bytes.len()
            && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'-')
        {
            i += 1;
        }
        if i == name_start || i >= bytes.len() || bytes[i] != b'(' {
            return None;
        }
        let name = s[name_start..i].to_ascii_lowercase();
        // Balanced args up to the matching ')'.
        let mut depth = 0i32;
        let mut end = None;
        let mut j = i;
        while j < bytes.len() {
            match bytes[j] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let end = end?;
        let args: Vec<&str> = s[i + 1..end]
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .collect();
        if args.len() != 1 {
            return None;
        }
        let arg = args[0];
        let f = match name.as_str() {
            "blur" => {
                // `blur()` takes a length, not a percentage, and
                // a negative radius is invalid.
                let l = len(arg)?;
                match l {
                    CssLength::Percentage(_) => return None,
                    CssLength::Px(v)
                    | CssLength::Em(v)
                    | CssLength::Rem(v)
                    | CssLength::Vh(v)
                    | CssLength::Vw(v)
                        if v < 0.0 =>
                    {
                        return None;
                    }
                    _ => {}
                }
                FilterFunction::Blur(l)
            }
            "brightness" => FilterFunction::Brightness(factor(arg)?),
            "contrast" => FilterFunction::Contrast(factor(arg)?),
            "grayscale" => FilterFunction::Grayscale(factor(arg)?),
            "hue-rotate" => FilterFunction::HueRotate(parse_angle_value(arg)?),
            "invert" => FilterFunction::Invert(factor(arg)?),
            "opacity" => FilterFunction::Opacity(factor(arg)?),
            "saturate" => FilterFunction::Saturate(factor(arg)?),
            "sepia" => FilterFunction::Sepia(factor(arg)?),
            _ => return None,
        };
        out.push(f);
        i = end + 1;
    }
    Some(out)
}

fn parse_transform_list(s: &str) -> Option<TransformList> {
    let lower = s.trim().to_ascii_lowercase();
    if lower == "none" {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let len = |tok: &str| -> Option<CssLength> {
        CssLength::from_value(&parse_value(tok))
    };
    let num = |tok: &str| -> Option<f32> { tok.trim().parse::<f32>().ok() };
    // A scale factor: `<number>` or `<percentage>` (`150%` = 1.5).
    let factor = |tok: &str| -> Option<f32> {
        let t = tok.trim();
        if let Some(p) = t.strip_suffix('%') {
            p.trim().parse::<f32>().ok().map(|v| v / 100.0)
        } else {
            t.parse::<f32>().ok()
        }
    };
    // A z-axis length: percentages are invalid for translateZ /
    // the z of translate3d / perspective() (no reference box
    // depth), so they fail the whole declaration.
    let zlen = |tok: &str| -> Option<CssLength> {
        match len(tok)? {
            CssLength::Percentage(_) => None,
            l => Some(l),
        }
    };
    loop {
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        // Function name, up to '(' — alphanumeric so the 3D
        // names (`translate3d`, `matrix3d`, `rotate3d`) scan
        // whole instead of stopping at the digit.
        let name_start = i;
        while i < bytes.len() && (bytes[i] as char).is_ascii_alphanumeric() {
            i += 1;
        }
        if i == name_start || i >= bytes.len() || bytes[i] != b'(' {
            return None;
        }
        let name = s[name_start..i].to_ascii_lowercase();
        // Balanced args up to the matching ')'.
        let mut depth = 0i32;
        let mut end = None;
        let mut j = i;
        while j < bytes.len() {
            match bytes[j] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let end = end?;
        let args_raw = &s[i + 1..end];
        let args: Vec<&str> = args_raw
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .collect();
        let f = match name.as_str() {
            "translate" => {
                if args.is_empty() || args.len() > 2 {
                    return None;
                }
                let x = len(args[0])?;
                let y = if args.len() == 2 {
                    len(args[1])?
                } else {
                    CssLength::Px(0.0)
                };
                TransformFunction::Translate(x, y)
            }
            "translatex" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::TranslateX(len(args[0])?)
            }
            "translatey" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::TranslateY(len(args[0])?)
            }
            "scale" => {
                if args.is_empty() || args.len() > 2 {
                    return None;
                }
                let sx = factor(args[0])?;
                let sy = if args.len() == 2 { factor(args[1])? } else { sx };
                TransformFunction::Scale(sx, sy)
            }
            "scalex" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::ScaleX(factor(args[0])?)
            }
            "scaley" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::ScaleY(factor(args[0])?)
            }
            "rotate" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::Rotate(parse_angle_value(args[0])?)
            }
            "skew" => {
                if args.is_empty() || args.len() > 2 {
                    return None;
                }
                out.push(TransformFunction::SkewX(parse_angle_value(args[0])?));
                if args.len() == 2 {
                    out.push(TransformFunction::SkewY(parse_angle_value(args[1])?));
                }
                i = end + 1;
                continue;
            }
            "skewx" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::SkewX(parse_angle_value(args[0])?)
            }
            "skewy" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::SkewY(parse_angle_value(args[0])?)
            }
            "translate3d" => {
                if args.len() != 3 {
                    return None;
                }
                TransformFunction::Translate3d(
                    len(args[0])?,
                    len(args[1])?,
                    zlen(args[2])?,
                )
            }
            "translatez" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::TranslateZ(zlen(args[0])?)
            }
            "scale3d" => {
                if args.len() != 3 {
                    return None;
                }
                TransformFunction::Scale3d(
                    factor(args[0])?,
                    factor(args[1])?,
                    factor(args[2])?,
                )
            }
            "scalez" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::ScaleZ(factor(args[0])?)
            }
            "rotatex" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::RotateX(parse_angle_value(args[0])?)
            }
            "rotatey" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::RotateY(parse_angle_value(args[0])?)
            }
            "rotatez" => {
                if args.len() != 1 {
                    return None;
                }
                TransformFunction::RotateZ(parse_angle_value(args[0])?)
            }
            "rotate3d" => {
                if args.len() != 4 {
                    return None;
                }
                TransformFunction::Rotate3d(
                    num(args[0])?,
                    num(args[1])?,
                    num(args[2])?,
                    parse_angle_value(args[3])?,
                )
            }
            "perspective" => {
                if args.len() != 1 {
                    return None;
                }
                if args[0].eq_ignore_ascii_case("none") {
                    // `perspective(none)` is the identity.
                    TransformFunction::PerspectiveNone
                } else {
                    let d = zlen(args[0])?;
                    // `perspective()` requires a positive length.
                    let positive = match d {
                        CssLength::Px(v)
                        | CssLength::Em(v)
                        | CssLength::Rem(v)
                        | CssLength::Vh(v)
                        | CssLength::Vw(v) => v > 0.0,
                        CssLength::Percentage(_) => false,
                    };
                    if !positive {
                        return None;
                    }
                    TransformFunction::Perspective(d)
                }
            }
            "matrix3d" => {
                if args.len() != 16 {
                    return None;
                }
                let mut m = [0.0f32; 16];
                for (k, t) in args.iter().enumerate() {
                    m[k] = num(t)?;
                }
                TransformFunction::Matrix3d(m)
            }
            "matrix" => {
                if args.len() != 6 {
                    return None;
                }
                let mut m = [0.0f32; 6];
                for (k, t) in args.iter().enumerate() {
                    m[k] = num(t)?;
                }
                TransformFunction::Matrix(m)
            }
            _ => return None,
        };
        out.push(f);
        i = end + 1;
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

/// Parse a `transition` shorthand value (comma-separated list of
/// `property duration timing delay` items, in any order per item)
/// into structured [`Transition`]s.
fn parse_transition_shorthand(raw: &str) -> Option<Vec<Transition>> {
    let mut out = Vec::new();
    for item in split_top_level(raw, ',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let mut t = Transition::default();
        let mut seen_time = false;
        let mut seen_property = false;
        for tok in split_top_level_ws(item) {
            match parse_value(tok) {
                Value::Time(d) => {
                    if !seen_time {
                        t.duration = d;
                        seen_time = true;
                    } else {
                        t.delay = d;
                    }
                }
                _ => {
                    // Record 130: `transition-behavior` in the
                    // shorthand (`transition: float 1s
                    // allow-discrete`). It must be classified
                    // before the property fallback, or
                    // `allow-discrete` would be read as a property
                    // name. `normal` is a behavior keyword too
                    // (no property is named `normal`).
                    let lower = tok.to_ascii_lowercase();
                    if lower == "allow-discrete" {
                        t.behavior = TransitionBehavior::AllowDiscrete;
                        continue;
                    }
                    if lower == "normal" {
                        t.behavior = TransitionBehavior::Normal;
                        continue;
                    }
                    if let Some(e) = Easing::parse(tok) {
                        t.timing = e;
                    } else if !seen_property {
                        // Stage 1B: `-webkit-transition:
                        // -webkit-transform .3s` animates
                        // `transform`.
                        let name = tok.to_ascii_lowercase();
                        t.property = normalize_property_name(&name).to_string();
                        seen_property = true;
                    }
                }
            }
        }
        out.push(t);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parse an `animation` shorthand value (comma-separated list) into
/// structured [`Animation`]s. Tokens are classified by shape: a
/// time is duration (first) then delay, an easing keyword /
/// function is the timing, `infinite` / a bare number is the
/// iteration count, the direction / fill / play-state keywords
/// name themselves, and the first remaining token is the name.
fn parse_animation_shorthand(raw: &str) -> Option<Vec<Animation>> {
    let mut out = Vec::new();
    for item in split_top_level(raw, ',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let mut a = Animation::default();
        let mut seen_time = false;
        let mut seen_name = false;
        for tok in split_top_level_ws(item) {
            let lower = tok.to_ascii_lowercase();
            match parse_value(tok) {
                Value::Time(d) => {
                    if !seen_time {
                        a.duration = d;
                        seen_time = true;
                    } else {
                        a.delay = d;
                    }
                }
                _ => {
                    if let Some(e) = Easing::parse(tok) {
                        a.timing = e;
                        continue;
                    }
                    match lower.as_str() {
                        "infinite" => a.iteration_count = IterationCount::Infinite,
                        "normal" => a.direction = AnimationDirection::Normal,
                        "reverse" => a.direction = AnimationDirection::Reverse,
                        "alternate" => a.direction = AnimationDirection::Alternate,
                        "alternate-reverse" => {
                            a.direction = AnimationDirection::AlternateReverse
                        }
                        "none" if !seen_name => {
                            // `none` as a fill keyword only when a
                            // name was already seen; as the first
                            // bare token it is the animation name.
                            a.name = "none".to_string();
                            seen_name = true;
                        }
                        "forwards" => a.fill_mode = FillMode::Forwards,
                        "backwards" => a.fill_mode = FillMode::Backwards,
                        "both" => a.fill_mode = FillMode::Both,
                        "running" => a.play_state = PlayState::Running,
                        "paused" => a.play_state = PlayState::Paused,
                        _ => {
                            if let Ok(n) = tok.parse::<f32>() {
                                a.iteration_count = IterationCount::Finite(n);
                            } else if !seen_name {
                                a.name = tok.to_string();
                                seen_name = true;
                            }
                        }
                    }
                }
            }
        }
        out.push(a);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parse a `calc(...)` inner expression into a [`CalcExpr`].
/// Grammar: `expr := term (('+'|'-') term)*`,
/// `term := factor (('*'|'/') factor)*`,
/// `factor := number[unit] | '(' expr ')' | var(...)`.
/// `*` / `/` only scale by a plain number (a length on either
/// side of a number is folded into `Mul`/`Div`); anything else
/// fails the whole parse (`None` → the value stays `Raw`).
fn parse_calc_str(s: &str) -> Option<CalcExpr> {
    let mut p = CalcParser {
        bytes: s.as_bytes(),
        pos: 0,
    };
    let expr = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return None;
    }
    Some(expr)
}

struct CalcParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && (self.bytes[self.pos] as char).is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<CalcExpr> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = CalcExpr::Add(Box::new(lhs), Box::new(rhs));
                }
                Some(b'-') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = CalcExpr::Sub(Box::new(lhs), Box::new(rhs));
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<CalcExpr> {
        let mut lhs = self.parse_factor()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    match (lhs, rhs) {
                        (CalcExpr::Num(n), e) => lhs = CalcExpr::Mul(Box::new(e), n),
                        (e, CalcExpr::Num(n)) => lhs = CalcExpr::Mul(Box::new(e), n),
                        _ => return None,
                    }
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    match rhs {
                        CalcExpr::Num(n) => lhs = CalcExpr::Div(Box::new(lhs), n),
                        _ => return None,
                    }
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_factor(&mut self) -> Option<CalcExpr> {
        self.skip_ws();
        match self.peek()? {
            b'(' => {
                self.pos += 1;
                let e = self.parse_expr()?;
                self.skip_ws();
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                Some(e)
            }
            b'c' | b'C' | b'm' | b'M' => {
                // Nested math functions (record 177):
                // `calc(...)`, `min(...)`, `max(...)`,
                // `clamp(a, b, c)` inside a calc expression.
                let rest = &self.bytes[self.pos..];
                let lower: String = rest
                    .iter()
                    .take(6)
                    .map(|b| (*b as char).to_ascii_lowercase())
                    .collect();
                let (name_len, kind) = if lower.starts_with("calc(") {
                    (5, 0)
                } else if lower.starts_with("min(") {
                    (4, 1)
                } else if lower.starts_with("max(") {
                    (4, 2)
                } else if lower.starts_with("clamp(") {
                    (6, 3)
                } else {
                    return None;
                };
                self.pos += name_len;
                let mut args = vec![self.parse_expr()?];
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                        args.push(self.parse_expr()?);
                    } else {
                        break;
                    }
                }
                self.skip_ws();
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                match kind {
                    0 if args.len() == 1 => Some(args.pop().unwrap()),
                    1 => Some(CalcExpr::Min(args)),
                    2 => Some(CalcExpr::Max(args)),
                    3 if args.len() == 3 => {
                        let max = args.pop().unwrap();
                        let val = args.pop().unwrap();
                        let min = args.pop().unwrap();
                        Some(CalcExpr::Max(vec![
                            min,
                            CalcExpr::Min(vec![val, max]),
                        ]))
                    }
                    _ => None,
                }
            }
            b'v' | b'V' => {
                // `var(--name)` / `var(--name, <fallback expr>)`.
                let rest = &self.bytes[self.pos..];
                let lower: String = rest
                    .iter()
                    .take(4)
                    .map(|b| (*b as char).to_ascii_lowercase())
                    .collect();
                if lower != "var(" {
                    return None;
                }
                self.pos += 4;
                self.skip_ws();
                let name_start = self.pos;
                while let Some(c) = self.peek() {
                    if c == b',' || c == b')' {
                        break;
                    }
                    self.pos += 1;
                }
                let name = std::str::from_utf8(&self.bytes[name_start..self.pos])
                    .ok()?
                    .trim()
                    .to_string();
                if !name.starts_with("--") {
                    return None;
                }
                self.skip_ws();
                let fallback = if self.peek() == Some(b',') {
                    self.pos += 1;
                    Some(Box::new(self.parse_expr()?))
                } else {
                    None
                };
                self.skip_ws();
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                Some(CalcExpr::Var(name, fallback))
            }
            _ => self.parse_number(),
        }
    }

    /// A number with an optional length unit: `10px`, `50%`,
    /// `2em`, `1.5` (bare number). A leading `+`/`-` is part of
    /// the number when it directly precedes digits.
    fn parse_number(&mut self) -> Option<CalcExpr> {
        self.skip_ws();
        let start = self.pos;
        if matches!(self.peek(), Some(b'+') | Some(b'-')) {
            self.pos += 1;
        }
        let mut seen_digit = false;
        let mut seen_dot = false;
        while let Some(c) = self.peek() {
            match c {
                b'0'..=b'9' => {
                    seen_digit = true;
                    self.pos += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !seen_digit {
            self.pos = start;
            return None;
        }
        let num_str = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let v: f32 = num_str.parse().ok()?;
        let unit_start = self.pos;
        while let Some(c) = self.peek() {
            if (c as char).is_ascii_alphabetic() || c == b'%' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let unit = std::str::from_utf8(&self.bytes[unit_start..self.pos])
            .ok()?
            .to_ascii_lowercase();
        Some(match unit.as_str() {
            "" => CalcExpr::Num(v),
            "px" => CalcExpr::Len(CssLength::Px(v)),
            "%" => CalcExpr::Pct(v),
            "em" => CalcExpr::Len(CssLength::Em(v)),
            "rem" => CalcExpr::Len(CssLength::Rem(v)),
            "vh" | "svh" | "lvh" | "dvh" => CalcExpr::Len(CssLength::Vh(v)),
            "vw" | "svw" | "lvw" | "dvw" => CalcExpr::Len(CssLength::Vw(v)),
            _ => return None,
        })
    }
}

/// `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`. Alpha is 1.0 unless the
/// 4/8-digit form says otherwise.
fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8, f32)> {
    let nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let b = hex.as_bytes();
    match b.len() {
        3 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            1.0,
        )),
        4 => Some((
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            nibble(b[3])? as f32 * 17.0 / 255.0,
        )),
        6 => Some((
            nibble(b[0])? * 16 + nibble(b[1])?,
            nibble(b[2])? * 16 + nibble(b[3])?,
            nibble(b[4])? * 16 + nibble(b[5])?,
            1.0,
        )),
        8 => Some((
            nibble(b[0])? * 16 + nibble(b[1])?,
            nibble(b[2])? * 16 + nibble(b[3])?,
            nibble(b[4])? * 16 + nibble(b[5])?,
            (nibble(b[6])? * 16 + nibble(b[7])?) as f32 / 255.0,
        )),
        _ => None,
    }
}

fn parse_channel(s: &str) -> Option<u8> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        return Some((v / 100.0 * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    s.parse::<u8>().ok()
}

fn parse_alpha(s: &str) -> Option<f32> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        return Some((v / 100.0).clamp(0.0, 1.0));
    }
    s.parse::<f32>().ok().map(|v| v.clamp(0.0, 1.0))
}

fn parse_rgb(inner: &str) -> Option<(u8, u8, u8)> {
    let mut parts = inner.split(',');
    let r = parse_channel(parts.next()?)?;
    let g = parse_channel(parts.next()?)?;
    let b = parse_channel(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b))
}

fn parse_rgba(inner: &str) -> Option<(u8, u8, u8, f32)> {
    let mut parts = inner.split(',');
    let r = parse_channel(parts.next()?)?;
    let g = parse_channel(parts.next()?)?;
    let b = parse_channel(parts.next()?)?;
    let a = parse_alpha(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b, a))
}

/// Parse `rgb(var(--name))`, `rgba(var(--name), a)` and the
/// `var(--name, r, g, b)` fallback form into a [`Value::ColorVar`]
/// (record 97). The var's value is an `r, g, b` triplet, not a
/// single value, so `parse_rgb`/`parse_rgba` cannot handle it —
/// and a plain `Value::Var` would resolve to the triplet text,
/// which no color consumer could read. The custom property
/// name is case-sensitive and kept verbatim (only the
/// `rgb(`/`rgba(` function name is matched case-insensitively).
/// Both spellings of the alpha take it: `rgba(var(--x), a)`
/// and the legacy 4-arg `rgb(var(--x), a)`; `rgba(var(--x))`
/// with no alpha reads as opaque.
fn parse_color_var(s: &str) -> Option<Value> {
    let lower = s.to_ascii_lowercase();
    let inner = if lower.starts_with("rgb(") && lower.ends_with(')') {
        &s[4..s.len() - 1]
    } else if lower.starts_with("rgba(") && lower.ends_with(')') {
        &s[5..s.len() - 1]
    } else {
        return None;
    };
    let parts = split_top_level(inner, ',');
    let (var_part, alpha) = match parts.as_slice() {
        [v] => (*v, 1.0),
        [v, a] => (*v, parse_alpha(a)?),
        _ => return None,
    };
    let inner = var_part.trim();
    if !inner.to_ascii_lowercase().starts_with("var(") || !inner.ends_with(')') {
        return None;
    }
    let var_inner = &inner[4..inner.len() - 1];
    let (name, fallback) = match split_top_level_once(var_inner, ',') {
        Some((n, f)) => (n.trim(), Some(f.trim().to_string())),
        None => (var_inner.trim(), None),
    };
    if !name.starts_with("--") || name.len() < 3 {
        return None;
    }
    // A fallback, when present, must be a triplet ("1, 2, 3").
    if let Some(f) = &fallback
        && f.split(',').count() != 3
    {
        return None;
    }
    Some(Value::ColorVar {
        name: name.to_string(),
        alpha,
        fallback,
    })
}

/// Parse `color-mix(in <space> [<hue-method> hue], <color>
/// [<pct>], <color> [<pct>])` into a [`Value::ColorMix`]
/// (record 104). The colors are kept as parsed [`Value`]s
/// (usually `Var` / `Color` / `ColorA` / `Keyword("transparent")`)
/// for cascade-time resolution in `resolve_vars`. Percentages
/// are stored as fractions 0..=1 (`50%` -> `Some(0.5)`),
/// clamped to that range. `None` when the space is unsupported,
/// the shape is wrong, or a color part does not parse.
fn parse_color_mix(s: &str) -> Option<Value> {
    let lower = s.to_ascii_lowercase();
    let inner = if lower.starts_with("color-mix(") && lower.ends_with(')') {
        &s[10..s.len() - 1]
    } else {
        return None;
    };
    let parts = split_top_level(inner, ',');
    if parts.len() != 3 {
        return None;
    }
    // `in <space> [<method> hue]`.
    let prelude: Vec<&str> = parts[0].split_whitespace().collect();
    if prelude.len() < 2 || !prelude[0].eq_ignore_ascii_case("in") {
        return None;
    }
    let space = match prelude[1].to_ascii_lowercase().as_str() {
        "srgb" => ColorMixSpace::Srgb,
        "srgb-linear" => ColorMixSpace::SrgbLinear,
        "hsl" => ColorMixSpace::Hsl,
        "hwb" => ColorMixSpace::Hwb,
        _ => return None,
    };
    let mut hue = HueMethod::Shorter;
    if prelude.len() > 2 {
        // `in hsl longer hue`: a method word plus the literal
        // `hue`. Only hsl/hwb take one.
        if !matches!(space, ColorMixSpace::Hsl | ColorMixSpace::Hwb) {
            return None;
        }
        let (method, hue_word) = match prelude.as_slice() {
            [_, _, m, h] => (*m, *h),
            _ => return None,
        };
        if !hue_word.eq_ignore_ascii_case("hue") {
            return None;
        }
        hue = match method.to_ascii_lowercase().as_str() {
            "shorter" => HueMethod::Shorter,
            "longer" => HueMethod::Longer,
            "increasing" => HueMethod::Increasing,
            "decreasing" => HueMethod::Decreasing,
            "specified" => HueMethod::Specified,
            _ => return None,
        };
    }
    let (c1, p1) = parse_color_mix_part(parts[1])?;
    let (c2, p2) = parse_color_mix_part(parts[2])?;
    Some(Value::ColorMix {
        space,
        hue,
        c1: Box::new(c1),
        p1,
        c2: Box::new(c2),
        p2,
    })
}

/// Parse one `color-mix()` color part: `<color> [<pct>]`. The
/// color is `parse_value`d (so `var(--x)`, hex, named colors,
/// `rgb()` / `hsl()`, `transparent` all survive typed); a part
/// that parses to `Raw` is not a color and fails the mix.
fn parse_color_mix_part(part: &str) -> Option<(Value, Option<f32>)> {
    let toks = split_top_level_ws(part);
    if toks.is_empty() || toks.len() > 2 {
        return None;
    }
    let (color_toks, pct) = if toks.len() == 2 {
        let pct = toks[1]
            .trim()
            .strip_suffix('%')
            .and_then(|n| n.trim().parse::<f32>().ok())?;
        (&toks[..1], Some((pct / 100.0).clamp(0.0, 1.0)))
    } else {
        (&toks[..], None)
    };
    let color = parse_value(&color_toks.join(" "));
    // Only real colors survive: a bare word that is not a color
    // keyword is not a color. Shared with gradient stops and
    // box-shadow colors ([`is_color_value`]).
    if !is_color_value(&color) {
        return None;
    }
    Some((color, pct))
}

/// `hsl(h, s%, l%)` / `hsla(h, s%, l%, a)`. Hue may carry a `deg`
/// suffix; `s`/`l` are percentages.
fn parse_hsl(inner: &str, with_alpha: bool) -> Option<(u8, u8, u8, f32)> {
    let mut parts = inner.split(',');
    let h_raw = parts.next()?.trim();
    let h_raw = h_raw.strip_suffix("deg").unwrap_or(h_raw);
    let h: f32 = h_raw.parse().ok()?;
    let s_raw = parts.next()?.trim();
    let s_pct: f32 = s_raw.strip_suffix('%')?.trim().parse().ok()?;
    let l_raw = parts.next()?.trim();
    let l_pct: f32 = l_raw.strip_suffix('%')?.trim().parse().ok()?;
    let a = if with_alpha {
        parse_alpha(parts.next()?)?
    } else {
        1.0
    };
    if parts.next().is_some() {
        return None;
    }
    let (r, g, b) = hsl_to_rgb(h, s_pct / 100.0, l_pct / 100.0);
    Some((r, g, b, a))
}

fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = (((h_deg % 360.0) + 360.0) % 360.0) / 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let conv = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (conv(r), conv(g), conv(b))
}

/// Convert an sRGB channel (0..=1) to linear light (record 104,
/// for `color-mix(in srgb-linear, ...)`).
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a linear-light channel (0..=1) back to sRGB.
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// sRGB (0..=1 floats) to HSL: (hue degrees 0..360, s 0..=1,
/// l 0..=1).
fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// sRGB (0..=1 floats) to HWB: (hue degrees, whiteness 0..=1,
/// blackness 0..=1).
fn rgb_to_hwb(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (h, _, _) = rgb_to_hsl(r, g, b);
    let w = r.min(g).min(b);
    let bl = 1.0 - r.max(g).max(b);
    (h, w.clamp(0.0, 1.0), bl.clamp(0.0, 1.0))
}

/// HWB to sRGB (0..=1 floats): hue to RGB at full saturation,
/// then mix toward white by `w` and toward black by `b`. When
/// `w + b >= 1` the result is the gray `w / (w + b)` (CSS Color
/// 4 § HWB).
fn hwb_to_rgb(h_deg: f32, w: f32, b: f32) -> (f32, f32, f32) {
    let w = w.clamp(0.0, 1.0);
    let b = b.clamp(0.0, 1.0);
    if w + b >= 1.0 {
        let gray = w / (w + b);
        return (gray, gray, gray);
    }
    let (r, g, bl) = hsl_to_rgb(h_deg, 1.0, 0.5);
    let f = |v: u8| ((v as f32 / 255.0) * (1.0 - w - b) + w).clamp(0.0, 1.0);
    (f(r), f(g), f(bl))
}

/// Interpolate a hue angle from `h1` to `h2` by `t` (0..=1)
/// under `method` (CSS Color 5 hue interpolation).
fn interpolate_hue(h1: f32, h2: f32, t: f32, method: HueMethod) -> f32 {
    let d = match method {
        HueMethod::Shorter => ((h2 - h1 + 540.0).rem_euclid(360.0)) - 180.0,
        HueMethod::Longer => {
            let d = (h2 - h1).rem_euclid(360.0);
            if d > 180.0 || d == 0.0 {
                d
            } else {
                d - 360.0
            }
        }
        HueMethod::Increasing => (h2 - h1).rem_euclid(360.0),
        HueMethod::Decreasing => (h2 - h1).rem_euclid(360.0) - 360.0,
        HueMethod::Specified => h2 - h1,
    };
    (h1 + d * t).rem_euclid(360.0)
}

/// Normalize two `color-mix()` percentages (fractions, `None` =
/// unspecified) to proportions summing to 1: one missing value
/// takes the complement; both missing is 50/50; both present
/// scale to sum 1. A zero total yields (0, 0) — the caller
/// treats that as transparent black.
pub fn normalize_mix_percentages(p1: Option<f32>, p2: Option<f32>) -> (f32, f32) {
    match (p1, p2) {
        (None, None) => (0.5, 0.5),
        (Some(a), None) => (a.clamp(0.0, 1.0), 1.0 - a.clamp(0.0, 1.0)),
        (None, Some(b)) => (1.0 - b.clamp(0.0, 1.0), b.clamp(0.0, 1.0)),
        (Some(a), Some(b)) => {
            let (a, b) = (a.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
            let sum = a + b;
            if sum <= 0.0 {
                (0.0, 0.0)
            } else {
                (a / sum, b / sum)
            }
        }
    }
}

/// Mix two RGBA colors (channels 0..=1, alpha 0..=1) per
/// `color-mix()` in `space`, with `p1`/`p2` the (already
/// normalized) proportions. Channels interpolate premultiplied
/// by alpha (CSS Color 5); hue interpolates directly under
/// `hue`. Returns (r, g, b, a) as 0..=255 bytes + alpha float.
/// A zero total alpha yields transparent black.
pub fn mix_colors(
    space: ColorMixSpace,
    hue: HueMethod,
    c1: (f32, f32, f32, f32),
    c2: (f32, f32, f32, f32),
    p1: f32,
    p2: f32,
) -> (u8, u8, u8, f32) {
    let a_out = c1.3 * p1 + c2.3 * p2;
    if a_out <= 0.0 {
        return (0, 0, 0, 0.0);
    }
    // Premultiply each channel by its alpha, interpolate, then
    // divide by the mixed alpha. Hue is an angle, not a channel:
    // it interpolates directly.
    let premix = |x1: f32, a1: f32, x2: f32, a2: f32| (x1 * a1 * p1 + x2 * a2 * p2) / a_out;
    let (r, g, b) = match space {
        ColorMixSpace::Srgb => (
            premix(c1.0, c1.3, c2.0, c2.3),
            premix(c1.1, c1.3, c2.1, c2.3),
            premix(c1.2, c1.3, c2.2, c2.3),
        ),
        ColorMixSpace::SrgbLinear => {
            let l1 = (
                srgb_to_linear(c1.0),
                srgb_to_linear(c1.1),
                srgb_to_linear(c1.2),
            );
            let l2 = (
                srgb_to_linear(c2.0),
                srgb_to_linear(c2.1),
                srgb_to_linear(c2.2),
            );
            (
                linear_to_srgb(premix(l1.0, c1.3, l2.0, c2.3)),
                linear_to_srgb(premix(l1.1, c1.3, l2.1, c2.3)),
                linear_to_srgb(premix(l1.2, c1.3, l2.2, c2.3)),
            )
        }
        ColorMixSpace::Hsl => {
            let (h1, s1, l1) = rgb_to_hsl(c1.0, c1.1, c1.2);
            let (h2, s2, l2) = rgb_to_hsl(c2.0, c2.1, c2.2);
            // Hue goes from h1 (t=0) to h2 (t=1); c2's
            // proportion p2 is the distance from h1.
            let h = interpolate_hue(h1, h2, p2, hue);
            let (r, g, b) = hsl_to_rgb(
                h,
                premix(s1, c1.3, s2, c2.3),
                premix(l1, c1.3, l2, c2.3),
            );
            (
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
            )
        }
        ColorMixSpace::Hwb => {
            let (h1, w1, b1) = rgb_to_hwb(c1.0, c1.1, c1.2);
            let (h2, w2, b2) = rgb_to_hwb(c2.0, c2.1, c2.2);
            let h = interpolate_hue(h1, h2, p2, hue);
            hwb_to_rgb(
                h,
                premix(w1, c1.3, w2, c2.3),
                premix(b1, c1.3, b2, c2.3),
            )
        }
    };
    let conv = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (conv(r), conv(g), conv(b), a_out.clamp(0.0, 1.0))
}

/// Read an RGBA color out of a resolved [`Value`]: `Color` /
/// `ColorA` directly, `Keyword("transparent")`, or a `Raw`
/// `r, g, b` triplet (the stored form of a triplet custom
/// property). `None` for anything else — the caller drops the
/// declaration.
pub fn value_to_rgba(value: &Value) -> Option<(f32, f32, f32, f32)> {
    match value {
        Value::Color(r, g, b) => Some((
            *r as f32 / 255.0,
            *g as f32 / 255.0,
            *b as f32 / 255.0,
            1.0,
        )),
        Value::ColorA(r, g, b, a) => Some((
            *r as f32 / 255.0,
            *g as f32 / 255.0,
            *b as f32 / 255.0,
            *a,
        )),
        Value::Keyword(k) if k == "transparent" => Some((0.0, 0.0, 0.0, 0.0)),
        Value::Raw(r) => parse_rgb(r).map(|(r, g, b)| {
            (
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                1.0,
            )
        }),
        _ => None,
    }
}

/// A CSS system color (CSS Color 4, record 114): the 19
/// non-deprecated names. Deprecated names (`ActiveBorder`,
/// `Background`, `Menu`, `Window`, …) are not recognised —
/// they parse to `Keyword` / `Raw` as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemColor {
    Canvas,
    CanvasText,
    LinkText,
    VisitedText,
    ActiveText,
    ButtonFace,
    ButtonText,
    ButtonBorder,
    Field,
    FieldText,
    Highlight,
    HighlightText,
    SelectedItem,
    SelectedItemText,
    Mark,
    MarkText,
    GrayText,
    AccentColor,
    AccentColorText,
}

impl SystemColor {
    /// The CSS keyword for this system color (`CanvasText`,
    /// `ButtonFace`, …).
    pub fn css_name(self) -> &'static str {
        match self {
            SystemColor::Canvas => "Canvas",
            SystemColor::CanvasText => "CanvasText",
            SystemColor::LinkText => "LinkText",
            SystemColor::VisitedText => "VisitedText",
            SystemColor::ActiveText => "ActiveText",
            SystemColor::ButtonFace => "ButtonFace",
            SystemColor::ButtonText => "ButtonText",
            SystemColor::ButtonBorder => "ButtonBorder",
            SystemColor::Field => "Field",
            SystemColor::FieldText => "FieldText",
            SystemColor::Highlight => "Highlight",
            SystemColor::HighlightText => "HighlightText",
            SystemColor::SelectedItem => "SelectedItem",
            SystemColor::SelectedItemText => "SelectedItemText",
            SystemColor::Mark => "Mark",
            SystemColor::MarkText => "MarkText",
            SystemColor::GrayText => "GrayText",
            SystemColor::AccentColor => "AccentColor",
            SystemColor::AccentColorText => "AccentColorText",
        }
    }
}

/// Parse a system-color keyword (case-insensitive) to its
/// [`SystemColor`], or `None` when the name is not one.
pub fn system_color(name: &str) -> Option<SystemColor> {
    Some(match name.to_ascii_lowercase().as_str() {
        "canvas" => SystemColor::Canvas,
        "canvastext" => SystemColor::CanvasText,
        "linktext" => SystemColor::LinkText,
        "visitedtext" => SystemColor::VisitedText,
        "activetext" => SystemColor::ActiveText,
        "buttonface" => SystemColor::ButtonFace,
        "buttontext" => SystemColor::ButtonText,
        "buttonborder" => SystemColor::ButtonBorder,
        "field" => SystemColor::Field,
        "fieldtext" => SystemColor::FieldText,
        "highlight" => SystemColor::Highlight,
        "highlighttext" => SystemColor::HighlightText,
        "selecteditem" => SystemColor::SelectedItem,
        "selecteditemtext" => SystemColor::SelectedItemText,
        "mark" => SystemColor::Mark,
        "marktext" => SystemColor::MarkText,
        "graytext" => SystemColor::GrayText,
        "accentcolor" => SystemColor::AccentColor,
        "accentcolortext" => SystemColor::AccentColorText,
        _ => return None,
    })
}

/// Map a system color to an RGB triple for `theme` (record 114).
/// Pluto is dark-first: the dark mapping is its shell palette —
/// base `#2E2E2E` for `Canvas`, white `#FFFFFF` text, accent
/// `#3E88FF` for links / highlight / accent, `#CF7DFF` for
/// visited links, `#434343` button face, `#C0C0C0` button border,
/// `#1E1E1E` fields. The light mapping is the classic web
/// palette (white canvas, black text, `#0000EE` links,
/// `#551A8B` visited, `#0078D7` highlight). `Mark` is the
/// classic yellow marker in both themes; `ActiveText` is the
/// classic active-link red in both.
pub fn system_color_rgb(color: SystemColor, theme: Theme) -> (u8, u8, u8) {
    use SystemColor::*;
    match (color, theme) {
        (Canvas, Theme::Dark) => (0x2E, 0x2E, 0x2E),
        (Canvas, Theme::Light) => (255, 255, 255),
        (CanvasText, Theme::Dark) => (255, 255, 255),
        (CanvasText, Theme::Light) => (0, 0, 0),
        (LinkText, Theme::Dark) => (0x3E, 0x88, 0xFF),
        (LinkText, Theme::Light) => (0, 0, 238),
        (VisitedText, Theme::Dark) => (0xCF, 0x7D, 0xFF),
        (VisitedText, Theme::Light) => (0x55, 0x1A, 0x8B),
        (ActiveText, _) => (0xEE, 0, 0),
        (ButtonFace, Theme::Dark) => (0x43, 0x43, 0x43),
        (ButtonFace, Theme::Light) => (0xEF, 0xEF, 0xEF),
        (ButtonText, Theme::Dark) => (255, 255, 255),
        (ButtonText, Theme::Light) => (0, 0, 0),
        (ButtonBorder, Theme::Dark) => (0xC0, 0xC0, 0xC0),
        (ButtonBorder, Theme::Light) => (0x76, 0x76, 0x76),
        (Field, Theme::Dark) => (0x1E, 0x1E, 0x1E),
        (Field, Theme::Light) => (255, 255, 255),
        (FieldText, Theme::Dark) => (255, 255, 255),
        (FieldText, Theme::Light) => (0, 0, 0),
        (Highlight, Theme::Dark) => (0x3E, 0x88, 0xFF),
        (Highlight, Theme::Light) => (0x00, 0x78, 0xD7),
        (HighlightText, _) => (255, 255, 255),
        (SelectedItem, Theme::Dark) => (0x3E, 0x88, 0xFF),
        (SelectedItem, Theme::Light) => (0x00, 0x78, 0xD7),
        (SelectedItemText, _) => (255, 255, 255),
        (Mark, _) => (255, 255, 0),
        (MarkText, _) => (0, 0, 0),
        (GrayText, Theme::Dark) => (0x80, 0x80, 0x80),
        (GrayText, Theme::Light) => (0x6C, 0x6C, 0x6C),
        (AccentColor, _) => (0x3E, 0x88, 0xFF),
        (AccentColorText, _) => (255, 255, 255),
    }
}

/// True when a parsed [`Value`] can serve as a color (record
/// 114): a concrete color, a `var()` / `rgb(var(--triplet))` /
/// nested `color-mix()`, `currentcolor`, a system color, or
/// `transparent`. One shared predicate for every site that
/// accepts a color inside a composite value — `color-mix()`
/// parts, gradient stops, box-shadow colors — so a new color
/// form is accepted (or rejected) everywhere at once.
pub fn is_color_value(value: &Value) -> bool {
    match value {
        Value::Var { .. }
        | Value::Color(..)
        | Value::ColorA(..)
        | Value::ColorVar { .. }
        | Value::ColorMix { .. }
        | Value::SystemColor(_) => true,
        Value::Keyword(k) => matches!(k.as_str(), "transparent" | "currentcolor"),
        _ => false,
    }
}

/// True when a color [`Value`] mentions `currentcolor`
/// anywhere: bare, or inside a `color-mix()` side, or inside a
/// `var()` fallback (record 114). Used by the cascade to tell a
/// "defer until the element's `color` is known" color from an
/// unresolvable one (an undefined `var()`).
pub fn mentions_currentcolor(value: &Value) -> bool {
    match value {
        Value::Keyword(k) => k.eq_ignore_ascii_case("currentcolor"),
        Value::ColorMix { c1, c2, .. } => {
            mentions_currentcolor(c1) || mentions_currentcolor(c2)
        }
        Value::Var { fallback, .. } => fallback
            .as_deref()
            .map(mentions_currentcolor)
            .unwrap_or(false),
        _ => false,
    }
}

/// Resolve a color [`Value`] to RGBA with `current` standing in
/// for `currentcolor`, recursing into `color-mix()` sides
/// (record 114). `Var` / `ColorVar` / system colors are NOT
/// resolved here — they must already be gone (cascade time
/// resolves them; a survivor means the declaration was dropped
/// upstream, so `None` here is a caller bug, never a value to
/// paint). `None` for those and for non-colors.
pub fn resolve_color_with_current(
    value: &Value,
    current: (u8, u8, u8),
) -> Option<(u8, u8, u8, f32)> {
    match value {
        Value::Color(r, g, b) => Some((*r, *g, *b, 1.0)),
        Value::ColorA(r, g, b, a) => Some((*r, *g, *b, *a)),
        Value::Keyword(k) if k == "transparent" => Some((0, 0, 0, 0.0)),
        Value::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
            Some((current.0, current.1, current.2, 1.0))
        }
        Value::ColorMix {
            space,
            hue,
            c1,
            p1,
            c2,
            p2,
        } => {
            let to_f32 = |(r, g, b, a): (u8, u8, u8, f32)| {
                (
                    r as f32 / 255.0,
                    g as f32 / 255.0,
                    b as f32 / 255.0,
                    a,
                )
            };
            let a = to_f32(resolve_color_with_current(c1, current)?);
            let b = to_f32(resolve_color_with_current(c2, current)?);
            let (pa, pb) = normalize_mix_percentages(*p1, *p2);
            Some(mix_colors(*space, *hue, a, b, pa, pb))
        }
        _ => None,
    }
}

fn named_color(name: &str) -> Option<(u8, u8, u8)> {
    Some(match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "gray" | "grey" => (128, 128, 128),
        "silver" => (192, 192, 192),
        "maroon" => (128, 0, 0),
        "navy" => (0, 0, 128),
        "olive" => (128, 128, 0),
        "teal" => (0, 128, 128),
        "purple" => (128, 0, 128),
        "orange" => (255, 165, 0),
        "pink" => (255, 192, 203),
        "brown" => (165, 42, 42),
        "gold" => (255, 215, 0),
        "beige" => (245, 245, 220),
        _ => return None,
    })
}

impl fmt::Display for ClipPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClipPath::None => write!(f, "none"),
            ClipPath::Inset {
                top,
                right,
                bottom,
                left,
                round,
            } => {
                let mut s = format!("inset({top} {right} {bottom} {left}");
                if let Some(round) = round {
                    s.push_str(&format!(
                        " round {} {} {} {}",
                        round.top_left, round.top_right, round.bottom_right, round.bottom_left
                    ));
                }
                s.push(')');
                write!(f, "{s}")
            }
            ClipPath::Polygon { points, even_odd } => {
                let pts: Vec<String> = points
                    .iter()
                    .map(|(x, y)| format!("{x} {y}"))
                    .collect();
                if *even_odd {
                    write!(f, "polygon(evenodd, {})", pts.join(", "))
                } else {
                    write!(f, "polygon({})", pts.join(", "))
                }
            }
            ClipPath::Circle { radius, position } => {
                write!(
                    f,
                    "circle({} at {})",
                    fmt_shape_radius(*radius),
                    fmt_clip_position(*position)
                )
            }
            ClipPath::Ellipse { rx, ry, position } => {
                write!(
                    f,
                    "ellipse({} {} at {})",
                    fmt_shape_radius(*rx),
                    fmt_shape_radius(*ry),
                    fmt_clip_position(*position)
                )
            }
            ClipPath::Path { d, even_odd } => {
                if *even_odd {
                    write!(f, "path(evenodd, \"{d}\")")
                } else {
                    write!(f, "path(\"{d}\")")
                }
            }
            ClipPath::Url(id) => write!(f, "url(#{id})"),
        }
    }
}

impl fmt::Display for BorderStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            BorderStyle::None => "none",
            BorderStyle::Hidden => "hidden",
            BorderStyle::Dotted => "dotted",
            BorderStyle::Dashed => "dashed",
            BorderStyle::Solid => "solid",
            BorderStyle::Double => "double",
            BorderStyle::Groove => "groove",
            BorderStyle::Ridge => "ridge",
            BorderStyle::Inset => "inset",
            BorderStyle::Outset => "outset",
        };
        write!(f, "{s}")
    }
}

impl fmt::Display for CssLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CssLength::Px(v) => write!(f, "{v}px"),
            CssLength::Percentage(v) => write!(f, "{v}%"),
            CssLength::Em(v) => write!(f, "{v}em"),
            CssLength::Rem(v) => write!(f, "{v}rem"),
            CssLength::Vh(v) => write!(f, "{v}vh"),
            CssLength::Vw(v) => write!(f, "{v}vw"),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Keyword(k) => write!(f, "{k}"),
            Value::Length(v) => write!(f, "{v}px"),
            Value::Percentage(v) => write!(f, "{v}%"),
            Value::Em(v) => write!(f, "{v}em"),
            Value::Rem(v) => write!(f, "{v}rem"),
            Value::Vh(v) => write!(f, "{v}vh"),
            Value::Vw(v) => write!(f, "{v}vw"),
            Value::Color(r, g, b) => write!(f, "rgb({r}, {g}, {b})"),
            Value::ColorA(r, g, b, a) => write!(f, "rgba({r}, {g}, {b}, {a})"),
            Value::ColorVar {
                name,
                alpha,
                fallback,
            } => {
                if let Some(fb) = fallback {
                    write!(f, "rgb(var({name}, {fb}))")
                } else if *alpha >= 1.0 {
                    write!(f, "rgb(var({name}))")
                } else {
                    write!(f, "rgba(var({name}), {alpha})")
                }
            }
            Value::BorderRadius(br) => {
                let corners = [br.top_left, br.top_right, br.bottom_right, br.bottom_left];
                if corners.iter().all(|c| *c == corners[0]) {
                    write!(f, "{}", corners[0])
                } else if corners[0] == corners[2] && corners[1] == corners[3] {
                    write!(f, "{} {}", corners[0], corners[1])
                } else if corners[1] == corners[3] {
                    write!(f, "{} {} {}", corners[0], corners[1], corners[2])
                } else {
                    write!(
                        f,
                        "{} {} {} {}",
                        corners[0], corners[1], corners[2], corners[3]
                    )
                }
            }
            Value::BoxShadow(shadows) => {
                if shadows.is_empty() {
                    return write!(f, "none");
                }
                let mut first = true;
                for sh in shadows {
                    if !first {
                        write!(f, ", ")?;
                    }
                    first = false;
                    if sh.inset {
                        write!(f, "inset ")?;
                    }
                    write!(f, "{} {}", sh.offset_x, sh.offset_y)?;
                    if sh.blur != CssLength::Px(0.0) || sh.spread != CssLength::Px(0.0) {
                        write!(f, " {}", sh.blur)?;
                    }
                    if sh.spread != CssLength::Px(0.0) {
                        write!(f, " {}", sh.spread)?;
                    }
                    if let Some(c) = &sh.color {
                        write!(f, " {c}")?;
                    }
                }
                Ok(())
            }
            Value::Url(url) => write!(f, "url({url})"),
            Value::Border(b) => {
                // Widths first (collapsed like border-radius),
                // then the style, then the color.
                let w = b.widths;
                if w.iter().all(|x| *x == w[0]) {
                    write!(f, "{}", w[0])?;
                } else if w[0] == w[2] && w[1] == w[3] {
                    write!(f, "{} {}", w[0], w[1])?;
                } else if w[1] == w[3] {
                    write!(f, "{} {} {}", w[0], w[1], w[2])?;
                } else {
                    write!(f, "{} {} {} {}", w[0], w[1], w[2], w[3])?;
                }
                write!(f, " {}", b.styles[0])?;
                if let Some((r, g, b2, a)) = b.colors[0] {
                    if a >= 1.0 {
                        write!(f, " rgb({r}, {g}, {b2})")?;
                    } else {
                        write!(f, " rgba({r}, {g}, {b2}, {a})")?;
                    }
                }
                Ok(())
            }
            Value::BorderWidths(w) => {
                if w.iter().all(|x| *x == w[0]) {
                    write!(f, "{}", w[0])
                } else if w[0] == w[2] && w[1] == w[3] {
                    write!(f, "{} {}", w[0], w[1])
                } else if w[1] == w[3] {
                    write!(f, "{} {} {}", w[0], w[1], w[2])
                } else {
                    write!(f, "{} {} {} {}", w[0], w[1], w[2], w[3])
                }
            }
            Value::BorderStyle(styles) => {
                // Collapse like border-width (1/2/3/4 values).
                if styles.iter().all(|x| *x == styles[0]) {
                    write!(f, "{}", styles[0])
                } else if styles[0] == styles[2] && styles[1] == styles[3] {
                    write!(f, "{} {}", styles[0], styles[1])
                } else if styles[1] == styles[3] {
                    write!(f, "{} {} {}", styles[0], styles[1], styles[2])
                } else {
                    write!(
                        f,
                        "{} {} {} {}",
                        styles[0], styles[1], styles[2], styles[3]
                    )
                }
            }
            Value::BorderColor(colors) => {
                let one = |c: &Option<(u8, u8, u8, f32)>| match c {
                    Some((r, g, b, a)) => {
                        if *a >= 1.0 {
                            format!("rgb({r}, {g}, {b})")
                        } else {
                            format!("rgba({r}, {g}, {b}, {a})")
                        }
                    }
                    None => "currentcolor".to_string(),
                };
                if colors.iter().all(|x| *x == colors[0]) {
                    write!(f, "{}", one(&colors[0]))
                } else if colors[0] == colors[2] && colors[1] == colors[3] {
                    write!(f, "{} {}", one(&colors[0]), one(&colors[1]))
                } else if colors[1] == colors[3] {
                    write!(
                        f,
                        "{} {} {}",
                        one(&colors[0]),
                        one(&colors[1]),
                        one(&colors[2])
                    )
                } else {
                    write!(
                        f,
                        "{} {} {} {}",
                        one(&colors[0]),
                        one(&colors[1]),
                        one(&colors[2]),
                        one(&colors[3])
                    )
                }
            }
            Value::BorderSide {
                side,
                width,
                style,
                color,
            } => {
                let name = ["top", "right", "bottom", "left"][*side];
                write!(f, "border-{name}:")?;
                if let Some(w) = width {
                    write!(f, " {w}")?;
                }
                if let Some(s) = style {
                    write!(f, " {s}")?;
                }
                if let Some(c) = color {
                    match c {
                        Some((r, g, b, a)) => {
                            if *a >= 1.0 {
                                write!(f, " rgb({r}, {g}, {b})")?;
                            } else {
                                write!(f, " rgba({r}, {g}, {b}, {a})")?;
                            }
                        }
                        None => write!(f, " currentcolor")?,
                    }
                }
                Ok(())
            }
            Value::BorderLogicalSide {
                inline,
                start,
                width,
                style,
                color,
            } => {
                let axis = if *inline { "inline" } else { "block" };
                let end = if *start { "start" } else { "end" };
                write!(f, "border-{axis}-{end}:")?;
                if let Some(w) = width {
                    write!(f, " {w}")?;
                }
                if let Some(s) = style {
                    write!(f, " {s}")?;
                }
                if let Some(c) = color {
                    match c {
                        Some((r, g, b, a)) => {
                            if *a >= 1.0 {
                                write!(f, " rgb({r}, {g}, {b})")?;
                            } else {
                                write!(f, " rgba({r}, {g}, {b}, {a})")?;
                            }
                        }
                        None => write!(f, " currentcolor")?,
                    }
                }
                Ok(())
            }
            Value::BorderCorner(l) => write!(f, "{l}"),
            Value::Time(v) => write!(f, "{v}s"),
            Value::Angle(v) => write!(f, "{v}deg"),
            Value::Transform(list) => {
                if list.is_empty() {
                    return write!(f, "none");
                }
                let mut first = true;
                for func in list {
                    if !first {
                        write!(f, " ")?;
                    }
                    first = false;
                    match func {
                        TransformFunction::Translate(x, y) => {
                            write!(f, "translate({x}, {y})")?
                        }
                        TransformFunction::TranslateX(x) => write!(f, "translateX({x})")?,
                        TransformFunction::TranslateY(y) => write!(f, "translateY({y})")?,
                        TransformFunction::Scale(sx, sy) => write!(f, "scale({sx}, {sy})")?,
                        TransformFunction::ScaleX(sx) => write!(f, "scaleX({sx})")?,
                        TransformFunction::ScaleY(sy) => write!(f, "scaleY({sy})")?,
                        TransformFunction::Rotate(a) => write!(f, "rotate({a}deg)")?,
                        TransformFunction::SkewX(a) => write!(f, "skewX({a}deg)")?,
                        TransformFunction::SkewY(a) => write!(f, "skewY({a}deg)")?,
                        TransformFunction::Translate3d(x, y, z) => {
                            write!(f, "translate3d({x}, {y}, {z})")?
                        }
                        TransformFunction::TranslateZ(z) => {
                            write!(f, "translateZ({z})")?
                        }
                        TransformFunction::Scale3d(sx, sy, sz) => {
                            write!(f, "scale3d({sx}, {sy}, {sz})")?
                        }
                        TransformFunction::ScaleZ(sz) => write!(f, "scaleZ({sz})")?,
                        TransformFunction::RotateX(a) => write!(f, "rotateX({a}deg)")?,
                        TransformFunction::RotateY(a) => write!(f, "rotateY({a}deg)")?,
                        TransformFunction::RotateZ(a) => write!(f, "rotateZ({a}deg)")?,
                        TransformFunction::Rotate3d(x, y, z, a) => {
                            write!(f, "rotate3d({x}, {y}, {z}, {a}deg)")?
                        }
                        TransformFunction::Matrix(m) => write!(
                            f,
                            "matrix({}, {}, {}, {}, {}, {})",
                            m[0], m[1], m[2], m[3], m[4], m[5]
                        )?,
                        TransformFunction::Matrix3d(m) => {
                            let parts: Vec<String> =
                                m.iter().map(|v| v.to_string()).collect();
                            write!(f, "matrix3d({})", parts.join(", "))?
                        }
                        TransformFunction::Perspective(d) => {
                            write!(f, "perspective({d})")?
                        }
                        TransformFunction::PerspectiveNone => {
                            write!(f, "perspective(none)")?
                        }
                    }
                }
                Ok(())
            }
            Value::Transitions(list) => {
                let mut first = true;
                for t in list {
                    if !first {
                        write!(f, ", ")?;
                    }
                    first = false;
                    write!(
                        f,
                        "{} {}s {} {}s",
                        t.property, t.duration, t.timing, t.delay
                    )?;
                }
                Ok(())
            }
            Value::Animations(list) => {
                let mut first = true;
                for a in list {
                    if !first {
                        write!(f, ", ")?;
                    }
                    first = false;
                    write!(
                        f,
                        "{} {}s {} {}s",
                        a.name, a.duration, a.timing, a.delay
                    )?;
                }
                Ok(())
            }
            Value::Var { name, fallback } => match fallback {
                Some(fb) => write!(f, "var({name}, {fb})"),
                None => write!(f, "var({name})"),
            },
            Value::Calc(e) => write!(f, "calc({e})"),
            Value::Clamp { min, val, max } => write!(f, "clamp({min}, {val}, {max})"),
            Value::Gradient(g) => {
                let stops: Vec<String> = g
                    .stops
                    .iter()
                    .map(|s| format!("{} {}%", s.color, s.offset * 100.0))
                    .collect();
                match &g.kind {
                    GradientKind::Linear { angle_deg } => {
                        write!(f, "linear-gradient({angle_deg}deg, {})", stops.join(", "))
                    }
                    GradientKind::Radial {
                        center,
                        shape,
                        extent,
                    } => write!(
                        f,
                        "radial-gradient({:?} {:?} at {}% {}%, {})",
                        shape,
                        extent,
                        center.0 * 100.0,
                        center.1 * 100.0,
                        stops.join(", ")
                    ),
                }
            }
            Value::ClipPath(cp) => write!(f, "{cp}"),
            Value::ColorMix {
                space,
                hue,
                c1,
                p1,
                c2,
                p2,
            } => {
                let space = match space {
                    ColorMixSpace::Srgb => "srgb",
                    ColorMixSpace::SrgbLinear => "srgb-linear",
                    ColorMixSpace::Hsl => "hsl",
                    ColorMixSpace::Hwb => "hwb",
                };
                let hue = match hue {
                    HueMethod::Shorter => "",
                    HueMethod::Longer => " longer hue",
                    HueMethod::Increasing => " increasing hue",
                    HueMethod::Decreasing => " decreasing hue",
                    HueMethod::Specified => " specified hue",
                };
                let pct = |p: &Option<f32>| match p {
                    Some(p) => format!(" {}%", p * 100.0),
                    None => String::new(),
                };
                write!(
                    f,
                    "color-mix(in {space}{hue}, {c1}{}, {c2}{})",
                    pct(p1),
                    pct(p2)
                )
            }
            Value::SystemColor(c) => write!(f, "{}", c.css_name()),
            Value::BackdropFilter(fs) => {
                if fs.is_empty() {
                    write!(f, "none")
                } else {
                    let parts: Vec<String> = fs.iter().map(|x| x.to_css()).collect();
                    write!(f, "{}", parts.join(" "))
                }
            }
            Value::Raw(r) => write!(f, "{r}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real example.com `<style>` block (see pluto-html tests).
    const EXAMPLE_CSS: &str = r#"
    body {
        background-color: #f0f0f2;
        margin: 0;
        padding: 0;
        font-family: -apple-system, system-ui, BlinkMacSystemFont, "Segoe UI", "Open Sans", "Helvetica Neue", Helvetica, Arial, sans-serif;
    }
    div {
        width: 600px;
        margin: 5em auto;
        padding: 2em;
        background-color: #fdfdff;
        border-radius: 0.5em;
        box-shadow: 2px 3px 7px 2px rgba(0,0,0,0.02);
    }
    a:link, a:visited {
        color: #38488f;
        text-decoration: none;
    }
    @media (max-width: 700px) {
        div {
            margin: 0 auto;
            width: auto;
        }
    }
    "#;

    fn decl<'a>(rule: &'a Rule, prop: &str) -> Option<&'a Value> {
        rule.declarations
            .iter()
            .find(|d| d.property == prop)
            .map(|d| &d.value)
    }

    fn decl_entry<'a>(rule: &'a Rule, prop: &str) -> Option<&'a Declaration> {
        rule.declarations.iter().find(|d| d.property == prop)
    }

    #[test]
    fn host_context_and_slotted_parse_specificity_serialize() {
        let sheet = Stylesheet::parse(
            ":host-context(.dark) { color: red; } \
             ::slotted(span.note) { color: blue; } \
             .wrap ::slotted(*) { margin: 0; } \
             :host(.on) { color: green; }",
        );
        assert_eq!(sheet.rules.len(), 4, "errors: {:?}", sheet.errors);
        assert_eq!(
            sheet.rules[0].selectors[0].to_css(),
            ":host-context(.dark)"
        );
        // pseudo-class (0,1,0) + argument class (0,1,0)
        assert_eq!(sheet.rules[0].selectors[0].specificity(), (0, 2, 0));
        assert_eq!(
            sheet.rules[1].selectors[0].to_css(),
            "::slotted(span.note)"
        );
        // pseudo-element (0,0,1) + argument (0,1,1)
        assert_eq!(sheet.rules[1].selectors[0].specificity(), (0, 1, 2));
        assert_eq!(
            sheet.rules[2].selectors[0].to_css(),
            ".wrap ::slotted(*)"
        );
        // Bare ::slotted / :host-context without argument and
        // single-colon :slotted are invalid selectors.
        let bad = Stylesheet::parse(
            "::slotted { color: red; } :host-context { color: red; } \
             :slotted(span) { color: red; }",
        );
        assert_eq!(bad.rules.len(), 0, "rules: {:?}", bad.rules.len());
    }

    #[test]
    fn parses_example_com_stylesheet() {
        let sheet = Stylesheet::parse(EXAMPLE_CSS);
        // M2 truth: everything parses now — body, div, a:link/a:visited,
        // and the @media div rule. Zero errors.
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 4);

        let body = &sheet.rules[0];
        assert_eq!(body.selectors.len(), 1);
        assert!(body.selectors[0].matches("body", None, &[]));
        assert_eq!(
            decl(body, "background-color"),
            Some(&Value::Color(240, 240, 242))
        );
        assert_eq!(decl(body, "margin-top"), Some(&Value::Length(0.0)));
        assert_eq!(decl(body, "margin-left"), Some(&Value::Length(0.0)));
        // font-family is a multi-word stack: kept verbatim.
        assert!(matches!(decl(body, "font-family"), Some(Value::Raw(_))));

        let div = &sheet.rules[1];
        assert_eq!(decl(div, "width"), Some(&Value::Length(600.0)));
        assert_eq!(
            decl(div, "background-color"),
            Some(&Value::Color(253, 253, 255))
        );
        // `margin: 5em auto` now expands (em is typed in M2).
        assert_eq!(decl(div, "margin-top"), Some(&Value::Em(5.0)));
        assert_eq!(
            decl(div, "margin-right"),
            Some(&Value::Keyword("auto".into()))
        );
        assert_eq!(decl(div, "margin-bottom"), Some(&Value::Em(5.0)));
        assert_eq!(decl(div, "padding-top"), Some(&Value::Em(2.0)));
        assert_eq!(
            decl(div, "border-radius"),
            Some(&Value::BorderRadius(BorderRadius {
                top_left: CssLength::Em(0.5),
                top_right: CssLength::Em(0.5),
                bottom_right: CssLength::Em(0.5),
                bottom_left: CssLength::Em(0.5),
            }))
        );
        assert_eq!(
            decl(div, "box-shadow"),
            Some(&Value::BoxShadow(vec![BoxShadow {
                inset: false,
                offset_x: CssLength::Px(2.0),
                offset_y: CssLength::Px(3.0),
                blur: CssLength::Px(7.0),
                spread: CssLength::Px(2.0),
                color: Some(Value::ColorA(0, 0, 0, 0.02)),
            }]))
        );

        // a:link, a:visited now parse (link pseudo-classes stored).
        let link = &sheet.rules[2];
        assert_eq!(link.selectors.len(), 2);
        assert_eq!(
            decl(link, "color"),
            Some(&Value::Color(0x38, 0x48, 0x8f))
        );

        // The @media rule is kept with its condition attached.
        let media_div = &sheet.rules[3];
        assert_eq!(
            media_div.media,
            Some(MediaCondition::Feature {
                name: "max-width".to_string(),
                value: Some(Value::Length(700.0)),
            })
        );
        assert_eq!(
            media_div.media.as_ref().unwrap().eval(600.0, 800.0, Theme::Light),
            Some(true)
        );
        assert_eq!(
            media_div.media.as_ref().unwrap().eval(800.0, 800.0, Theme::Light),
            Some(false)
        );
        assert_eq!(decl(media_div, "width"), Some(&Value::Keyword("auto".into())));
        assert_eq!(decl(media_div, "margin-top"), Some(&Value::Length(0.0)));
    }

    #[test]
    fn shorthand_expansion() {
        let sheet = Stylesheet::parse("div { margin: 1px 2px 3px 4px; padding: 10px 20px; }");
        assert!(sheet.errors.is_empty());
        let rule = &sheet.rules[0];
        assert_eq!(decl(rule, "margin-top"), Some(&Value::Length(1.0)));
        assert_eq!(decl(rule, "margin-right"), Some(&Value::Length(2.0)));
        assert_eq!(decl(rule, "margin-bottom"), Some(&Value::Length(3.0)));
        assert_eq!(decl(rule, "margin-left"), Some(&Value::Length(4.0)));
        assert_eq!(decl(rule, "padding-top"), Some(&Value::Length(10.0)));
        assert_eq!(decl(rule, "padding-bottom"), Some(&Value::Length(10.0)));
        assert_eq!(decl(rule, "padding-right"), Some(&Value::Length(20.0)));
        assert_eq!(decl(rule, "padding-left"), Some(&Value::Length(20.0)));
        assert!(decl(rule, "margin").is_none());
    }

    #[test]
    fn list_style_shorthand_expands_to_type() {
        // w3.org nav/footer: `list-style: none` must kill the
        // inherited disc marker, not ride through as an unknown
        // shorthand the cascade drops (stray bullets on-box).
        let sheet = Stylesheet::parse(
            "ul { list-style: none; } ol { list-style: decimal inside; } \
             li { list-style: square outside; }",
        );
        assert_eq!(
            decl(&sheet.rules[0], "list-style-type"),
            Some(&Value::Keyword("none".into()))
        );
        assert_eq!(
            decl(&sheet.rules[1], "list-style-type"),
            Some(&Value::Keyword("decimal".into()))
        );
        assert_eq!(
            decl(&sheet.rules[2], "list-style-type"),
            Some(&Value::Keyword("square".into()))
        );
        assert!(decl(&sheet.rules[0], "list-style").is_none());
    }

    #[test]
    fn selectors_and_matching() {
        let sheet = Stylesheet::parse("div, .note, #main, *, div.note { display: block; }");
        assert!(sheet.errors.is_empty());
        let rule = &sheet.rules[0];
        assert_eq!(rule.selectors.len(), 5);
        assert!(rule.selectors[0].matches("div", None, &[]));
        assert!(!rule.selectors[0].matches("p", None, &[]));
        assert!(rule.selectors[1].matches("p", None, &["note"]));
        assert!(!rule.selectors[1].matches("p", None, &["other"]));
        assert!(rule.selectors[2].matches("div", Some("main"), &[]));
        assert!(!rule.selectors[2].matches("div", Some("other"), &[]));
        assert!(rule.selectors[3].matches("anything", None, &[]));
        assert!(rule.selectors[4].matches("div", None, &["note"]));
        assert!(!rule.selectors[4].matches("p", None, &["note"]));
        assert_eq!(decl(rule, "display"), Some(&Value::Keyword("block".into())));
    }

    #[test]
    fn comments_and_fault_tolerance() {
        let sheet = Stylesheet::parse(
            "/* header */ div { color: red; bogus } p { width: 10px; }",
        );
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(sheet.errors.len(), 1);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        assert_eq!(decl(&sheet.rules[1], "width"), Some(&Value::Length(10.0)));
    }

    // CSS comment-parser bug (site-compat Round 3): a `/* */`
    // comment inside a rule block used to fold into the following
    // declaration's property name (`/* note */ background`), silently
    // dropping the rule. Comments are stripped in preprocessing
    // (CSS Syntax §3.3), everywhere except inside strings.
    #[test]
    fn comment_between_declarations() {
        let sheet =
            Stylesheet::parse("a { color: red; /* note */ background: blue; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        assert_eq!(
            decl(&sheet.rules[0], "background"),
            Some(&Value::Color(0, 0, 255))
        );
    }

    #[test]
    fn comment_at_block_edges() {
        let sheet = Stylesheet::parse(
            "a { /* leading */ color: red; width: 10px /* value */; /* trailing */ }",
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        assert_eq!(decl(&sheet.rules[0], "width"), Some(&Value::Length(10.0)));
    }

    #[test]
    fn comment_between_rules_and_in_selector() {
        let sheet = Stylesheet::parse(
            "a { color: red; } /* between */ b /* c */ i { width: 10px; }",
        );
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        assert_eq!(decl(&sheet.rules[1], "width"), Some(&Value::Length(10.0)));
        // The comment must not split the descendant selector.
        assert_eq!(sheet.rules[1].selectors.len(), 1);
    }

    #[test]
    fn comment_in_at_rule_and_keyframes() {
        let sheet = Stylesheet::parse(
            "@media /* small */ (max-width: 700px) { div { color: red; } } \
             @keyframes /* fade */ fade { from /* start */ { opacity: 0; } to { opacity: 1; } }",
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        assert_eq!(sheet.keyframes.len(), 1);
        assert_eq!(sheet.keyframes[0].steps.len(), 2);
    }

    #[test]
    fn comment_in_font_face() {
        let sheet = Stylesheet::parse(
            "@font-face { /* family */ font-family: 'Test'; /* src */ src: url(test.woff2); }",
        );
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(sheet.font_faces[0].family.as_deref(), Some("Test"));
        assert_eq!(
            sheet.font_faces[0].src.as_deref(),
            Some("url(test.woff2)")
        );
    }

    #[test]
    fn comment_heavy_stylesheet() {
        // Real-world-ish: several comments in every position.
        let sheet = Stylesheet::parse(
            "/* page header */\n\
             body { margin: 0; /* reset */ padding: 0; background: #fff; }\n\
             /* nav */\n\
             .nav a /* link */ { color: #38488f; /* brand blue */ text-decoration: none; }\n\
             .card { border: 1px solid #ddd; /* hairline */ border-radius: 8px; }\n",
        );
        assert_eq!(sheet.rules.len(), 3);
        assert_eq!(decl(&sheet.rules[0], "margin-top"), Some(&Value::Length(0.0)));
        assert_eq!(decl(&sheet.rules[0], "padding-top"), Some(&Value::Length(0.0)));
        assert_eq!(
            decl(&sheet.rules[1], "color"),
            Some(&Value::Color(0x38, 0x48, 0x8f))
        );
        assert_eq!(
            decl(&sheet.rules[1], "text-decoration"),
            Some(&Value::Keyword("none".into()))
        );
        assert!(decl(&sheet.rules[2], "border-radius").is_some());
    }

    #[test]
    fn comment_markers_inside_strings_are_kept() {
        let sheet = Stylesheet::parse(
            r#"a { content: "/* not a comment */"; color: red; }"#,
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(
            decl(&sheet.rules[0], "content"),
            Some(&Value::Raw("\"/* not a comment */\"".into()))
        );
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
        // Same for a value parsed on its own (SVG presentation attrs).
        assert_eq!(parse_value("red /* trailing */"), Value::Color(255, 0, 0));
        assert_eq!(
            parse_value("\"/* kept */\""),
            Value::Raw("\"/* kept */\"".into())
        );
    }

    #[test]
    fn unterminated_comment_is_dropped() {
        let sheet =
            Stylesheet::parse("a { color: red; } /* trailing junk, never closed");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(decl(&sheet.rules[0], "color"), Some(&Value::Color(255, 0, 0)));
    }

    #[test]
    fn comment_in_selector_list() {
        // `parse_selectors` is a separate entry point (querySelector);
        // a comment there must not break the selector either.
        let sels = parse_selectors("a /* c */ b, p");
        assert_eq!(sels.len(), 2);
    }

    #[test]
    fn colors() {
        assert_eq!(parse_value("#fff"), Value::Color(255, 255, 255));
        assert_eq!(parse_value("#f0f0f2"), Value::Color(240, 240, 242));
        assert_eq!(parse_value("rgb(1, 2, 3)"), Value::Color(1, 2, 3));
        assert_eq!(parse_value("red"), Value::Color(255, 0, 0));
        assert_eq!(parse_value("50%"), Value::Percentage(50.0));
        assert_eq!(parse_value("12px"), Value::Length(12.0));
        assert_eq!(parse_value("auto"), Value::Keyword("auto".into()));
        // M2: `2em` is typed now (was Raw in M1).
        assert_eq!(parse_value("2em"), Value::Em(2.0));
        assert_eq!(parse_value("1.5rem"), Value::Rem(1.5));
        assert_eq!(parse_value("25vh"), Value::Vh(25.0));
        assert_eq!(parse_value("100vw"), Value::Vw(100.0));
        assert_eq!(
            parse_value("rgba(10, 20, 30, 0.5)"),
            Value::ColorA(10, 20, 30, 0.5)
        );
        // hsla(0, 100%, 50%, 0.25) is red at quarter alpha.
        assert_eq!(
            parse_value("hsla(0, 100%, 50%, 0.25)"),
            Value::ColorA(255, 0, 0, 0.25)
        );
        assert_eq!(parse_value("hsl(120, 100%, 50%)"), Value::Color(0, 255, 0));
        assert_eq!(
            parse_value("#ff000080"),
            Value::ColorA(255, 0, 0, 128.0 / 255.0)
        );
    }

    // ---- R5: complex selectors ----

    #[test]
    fn combinators_parse() {
        let sheet = Stylesheet::parse(
            "div p { color: red; } div > p { color: green; } \
             h1 + p { color: blue; } h1 ~ p { color: yellow; } \
             div.note > p:first-child { color: pink; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 5);
        let combos = [
            Combinator::Descendant,
            Combinator::Child,
            Combinator::NextSibling,
            Combinator::SubsequentSibling,
            Combinator::Child,
        ];
        for (i, want) in combos.iter().enumerate() {
            let sel = &sheet.rules[i].selectors[0];
            assert_eq!(sel.compounds.len(), 2, "rule {i}");
            assert_eq!(sel.combinators, vec![*want], "rule {i}");
        }
        // Compound-only matches() still works; combinator selectors
        // need DOM context and return false here.
        assert!(!sheet.rules[0].selectors[0].matches("p", None, &[]));
        assert!(!sheet.rules[4].selectors[0].matches("p", None, &[]));
        // The :first-child pseudo-class is stored on the last compound.
        let last = &sheet.rules[4].selectors[0];
        assert!(matches!(
            last.compounds[1].parts.last(),
            Some(SimpleSelector::PseudoClass(PseudoClass::FirstChild))
        ));
    }

    #[test]
    fn specificity_cases() {
        let spec = |css: &str| {
            let sheet = Stylesheet::parse(&format!("{css} {{ color: red; }}"));
            assert!(sheet.errors.is_empty(), "{css}: {:?}", sheet.errors);
            sheet.rules[0].selectors[0].specificity()
        };
        assert_eq!(spec("#a"), (1, 0, 0));
        assert_eq!(spec(".a.b"), (0, 2, 0));
        assert_eq!(spec("div"), (0, 0, 1));
        assert_eq!(spec("div.note#main"), (1, 1, 1));
        assert_eq!(spec("*"), (0, 0, 0));
        assert_eq!(spec("ul li a"), (0, 0, 3));
        assert_eq!(spec("a:hover"), (0, 1, 1));
        assert_eq!(spec("[href]"), (0, 1, 0));
        assert_eq!(spec("p::before"), (0, 0, 2));
        // :where() contributes zero; :is()/:not() take the max arg.
        assert_eq!(spec(":where(.a)"), (0, 0, 0));
        assert_eq!(spec(":where(#a)"), (0, 0, 0));
        assert_eq!(spec(":is(.a, #b)"), (1, 0, 0));
        assert_eq!(spec(":is(.a, .b)"), (0, 1, 0));
        assert_eq!(spec(":not(.a)"), (0, 1, 0));
        assert_eq!(spec("div:not(#a)"), (1, 0, 1));
        assert_eq!(spec(":nth-child(2n+1)"), (0, 1, 0));
        // Lexicographic: 256 classes do NOT beat one id.
        let many_classes = ".c".repeat(256);
        assert_eq!(spec(&many_classes), (0, 256, 0));
        assert!(spec(&many_classes) < spec("#a"));
    }

    #[test]
    fn attribute_selectors_parse() {
        let sheet = Stylesheet::parse(
            r#"[href] { color: red; } a[href^="https"] { color: green; }
               [data-x~="y" i] { color: blue; } [lang|="en"] { color: pink; }
               a[href$=".pdf" s] { color: yellow; } [title*="hi"] { color: purple; }"#,
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 6);
        let attr = |rule: usize| match &sheet.rules[rule].selectors[0].compounds[0].parts[..] {
            [SimpleSelector::Attribute { op, .. }] => *op,
            [_, SimpleSelector::Attribute { op, .. }] => *op,
            _ => panic!("rule {rule} has no attribute selector"),
        };
        assert_eq!(attr(0), AttrOp::Exists);
        assert_eq!(attr(1), AttrOp::Prefix);
        assert_eq!(attr(2), AttrOp::Includes);
        assert_eq!(attr(3), AttrOp::Dash);
        assert_eq!(attr(4), AttrOp::Suffix);
        assert_eq!(attr(5), AttrOp::Substring);
        // Case flags: `i` is insensitive, `s` is sensitive.
        let flag = |rule: usize| {
            let parts = &sheet.rules[rule].selectors[0].compounds[0].parts;
            match &parts[..] {
                [SimpleSelector::Attribute {
                    case_sensitive, ..
                }] => *case_sensitive,
                [_, SimpleSelector::Attribute {
                    case_sensitive, ..
                }] => *case_sensitive,
                _ => panic!("rule {rule}"),
            }
        };
        assert_eq!(flag(2), Some(false));
        assert_eq!(flag(4), Some(true));
    }

    #[test]
    fn pseudo_classes_and_elements_parse() {
        let sheet = Stylesheet::parse(
            "p::before { content: \"x\"; } a:hover { color: red; } \
             li:nth-child(2n+1) { color: green; } :root { color: blue; } \
             p:empty { color: pink; } div:has(> p) { color: yellow; } \
             a:any-link { color: purple; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 7);
        assert_eq!(
            sheet.rules[0].selectors[0].pseudo_element,
            Some(PseudoElement::Before)
        );
        assert!(matches!(
            sheet.rules[1].selectors[0].compounds[0].parts[1],
            SimpleSelector::PseudoClass(PseudoClass::Hover)
        ));
        assert!(matches!(
            sheet.rules[2].selectors[0].compounds[0].parts[1],
            SimpleSelector::PseudoClass(PseudoClass::NthChild(AnPlusB { a: 2, b: 1 }))
        ));
        // :has() is parsed, stored, and flagged as containing
        // :has() (matched by layout, not by the compound-only
        // helper below).
        let has = &sheet.rules[5].selectors[0];
        assert!(has.has_unimplemented);
        assert!(!has.matches("div", None, &[]));
        assert!(matches!(
            sheet.rules[6].selectors[0].compounds[0].parts[1],
            SimpleSelector::PseudoClass(PseudoClass::AnyLink)
        ));
    }

    #[test]
    fn key_selector_picks_most_selective() {
        let sheet = Stylesheet::parse("div#main .note { color: red; } div p { color: blue; }");
        assert!(sheet.errors.is_empty());
        assert!(matches!(
            sheet.rules[0].selectors[0].key_selector(),
            Some(SimpleSelector::Class(c)) if c == "note"
        ));
        assert!(matches!(
            sheet.rules[1].selectors[0].key_selector(),
            Some(SimpleSelector::Type(t)) if t == "p"
        ));
    }

    #[test]
    fn one_bad_selector_kills_the_whole_list() {
        // CHANGED BEHAVIOUR (M2, CSS Syntax L3): previously the good
        // selectors were kept; now one invalid complex invalidates
        // the whole list and the rule is dropped.
        let sheet = Stylesheet::parse(
            "div, .bad[foo, p { color: red; } span { color: blue; }",
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.errors.len(), 1);
        assert!(sheet.errors[0].contains("whole rule dropped"));
        assert!(sheet.rules[0].selectors[0].matches("span", None, &[]));

        let sheet = Stylesheet::parse("div, span:hover-ish { color: red; }");
        assert_eq!(sheet.rules.len(), 0);
        assert_eq!(sheet.errors.len(), 1);
    }

    // ---- R6: cascade data ----

    #[test]
    fn important_flag_parsed() {
        let sheet =
            Stylesheet::parse("p { color: red !important; margin: 0 !IMPORTANT; width: 1px; }");
        assert!(sheet.errors.is_empty());
        let rule = &sheet.rules[0];
        assert!(decl_entry(rule, "color").unwrap().important);
        assert!(decl_entry(rule, "margin-top").unwrap().important);
        assert!(!decl_entry(rule, "width").unwrap().important);
    }

    #[test]
    fn cascade_key_ordering() {
        let sheet = Stylesheet::parse(
            "p { color: red; } p { color: blue !important; }",
        );
        let (normal, important) = (&sheet.rules[0], &sheet.rules[1]);
        let normal_decl = &normal.declarations[0];
        let important_decl = &important.declarations[0];
        let kn = normal.sort_key(normal_decl, i32::MAX, false);
        let ki = important.sort_key(important_decl, i32::MAX, false);
        assert!(ki > kn);
        assert_eq!(kn.origin_rank, 2); // author normal
        assert_eq!(ki.origin_rank, 3); // author !important
        // Source order breaks ties between equal keys.
        let later = Rule {
            selectors: normal.selectors.clone(),
            declarations: vec![],
            origin: Origin::Author,
            layer: None,
            source_order: 99,
            media: None,
            supports: None,
        };
        assert_eq!(later.source_order, 99);
    }

    #[test]
    fn layer_statement_and_block_order() {
        let sheet = Stylesheet::parse(
            "@layer b, a; @layer a { p { color: red; } } @layer b { p { color: blue; } } \
             p { color: green; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        // First declaration fixes the order.
        assert_eq!(sheet.layers, vec!["b".to_string(), "a".to_string()]);
        assert_eq!(sheet.rules.len(), 3);
        assert_eq!(sheet.rules[0].layer, Some("a".to_string()));
        assert_eq!(sheet.rules[1].layer, Some("b".to_string()));
        assert_eq!(sheet.rules[2].layer, None);
        assert_eq!(sheet.layer_order(&Some("b".to_string())), 0);
        assert_eq!(sheet.layer_order(&Some("a".to_string())), 1);
        assert_eq!(sheet.layer_order(&None), i32::MAX);
    }

    #[test]
    fn import_recorded_and_late_import_ignored() {
        let sheet = Stylesheet::parse(
            r#"@import url("base.css") layer(foo) supports(display: grid) screen and (max-width: 600px);
               @import "theme.css";
               p { color: red; }"#,
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.imports.len(), 2);
        assert_eq!(sheet.imports[0].url, "base.css");
        assert_eq!(sheet.imports[0].layer, Some("foo".to_string()));
        assert_eq!(
            sheet.imports[0].supports,
            Some("display: grid".to_string())
        );
        assert_eq!(
            sheet.imports[0].media,
            Some("screen and (max-width: 600px)".to_string())
        );
        assert_eq!(sheet.imports[1].url, "theme.css");
        assert_eq!(sheet.imports[1].layer, None);

        let late = Stylesheet::parse("p { color: red; } @import url(\"x.css\");");
        assert!(late.imports.is_empty());
        assert_eq!(late.errors.len(), 1);
        assert!(late.errors[0].contains("@import ignored"));
    }

    #[test]
    fn charset_and_namespace_do_not_choke() {
        let sheet = Stylesheet::parse(
            "@charset \"UTF-8\"; @namespace url(http://www.w3.org/1999/xhtml); p { color: red; }",
        );
        assert_eq!(sheet.rules.len(), 1);
        // @charset is silently ignored; @namespace is recorded, skipped.
        assert_eq!(sheet.errors.len(), 1);
        assert!(sheet.errors[0].contains("@namespace"));
    }

    // ---- R6/R7: @media / @supports / @font-face / @keyframes ----

    #[test]
    fn media_conditions_parse_and_eval() {
        let sheet = Stylesheet::parse(
            "@media screen and (min-width: 100px) { p { color: red; } } \
             @media (max-width: 700px), (min-width: 1200px) { p { color: blue; } }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 2);
        let and = sheet.rules[0].media.as_ref().unwrap();
        assert!(matches!(and, MediaCondition::And(_)));
        assert_eq!(and.eval(50.0, 800.0, Theme::Light), Some(false));
        assert_eq!(and.eval(200.0, 800.0, Theme::Light), Some(true));
        let or = sheet.rules[1].media.as_ref().unwrap();
        assert!(matches!(or, MediaCondition::Or(_)));
        assert_eq!(or.eval(600.0, 800.0, Theme::Light), Some(true));
        assert_eq!(or.eval(800.0, 800.0, Theme::Light), Some(false));
        assert_eq!(or.eval(1300.0, 800.0, Theme::Light), Some(true));
        // `em` in a media feature resolves against 16px.
        let em = MediaCondition::parse("(max-width: 40em)");
        assert_eq!(em.eval(640.0, 800.0, Theme::Light), Some(true));
        assert_eq!(em.eval(641.0, 800.0, Theme::Light), Some(false));
        // Desktop-truth features answer honestly (see eval):
        // an unknown feature poisons the whole query, so
        // `(min-width: 64em) and (hover: hover)` dropping its
        // rule is how a hidden nav panel painted expanded.
        for (query, want) in [
            ("(pointer: fine)", true),
            ("(pointer: coarse)", false),
            ("(hover: hover)", true),
            ("(hover: none)", false),
            ("(hover)", true),
            ("(prefers-reduced-motion: no-preference)", true),
            ("(prefers-reduced-motion: reduce)", false),
            ("(prefers-reduced-motion)", false),
            ("(forced-colors: none)", true),
            ("(display-mode: browser)", true),
            ("(orientation: landscape)", true),
            ("(orientation: portrait)", false),
            ("(min-aspect-ratio: 4/3)", true),
            ("(max-device-width: 900px)", true),
            ("(min-width: 64em) and (hover: hover)", false),
            ("(min-width: 40em) and (hover: hover)", true),
            ("(max-width: 10em) or (hover: hover)", true),
            ("(scripting: enabled)", true),
            ("(color)", true),
            ("(monochrome)", false),
        ] {
            assert_eq!(
                MediaCondition::parse(query).eval(800.0, 600.0, Theme::Light),
                Some(want),
                "{query}"
            );
        }
        // Genuinely unknown features still evaluate to None,
        // never silently true/false.
        assert_eq!(
            MediaCondition::parse("(made-up-feature: yes)")
                .eval(800.0, 600.0, Theme::Light),
            None
        );
        assert_eq!(
            MediaCondition::parse("print").eval(800.0, 600.0, Theme::Light),
            Some(false)
        );
    }

    #[test]
    fn supports_condition_best_effort_eval() {
        assert_eq!(
            SupportsCondition::parse("(display: grid)").eval(),
            Some(true)
        );
        assert_eq!(
            SupportsCondition::parse("(display: grid) and (color: red)").eval(),
            Some(true)
        );
        assert_eq!(
            SupportsCondition::parse("(foo: bar)").eval(),
            Some(false)
        );
        assert_eq!(
            SupportsCondition::parse("(display: grid) or (foo: bar)").eval(),
            Some(true)
        );
        assert_eq!(
            SupportsCondition::parse("not (foo: bar)").eval(),
            Some(true)
        );
        assert_eq!(
            SupportsCondition::parse("selector(.foo)").eval(),
            None
        );
        // Rules inside @supports keep the raw condition attached.
        let sheet = Stylesheet::parse("@supports (display: grid) { p { color: red; } }");
        assert!(sheet.errors.is_empty());
        assert_eq!(
            sheet.rules[0].supports,
            Some("(display: grid)".to_string())
        );
    }

    #[test]
    fn record126_supports_declaration_and_condition() {
        // Record 126: the `CSS.supports()` entry points, sharing
        // the `@supports` evaluator.
        assert!(supports_declaration("display", "grid"));
        assert!(supports_declaration("border-left-style", "dotted"));
        assert!(supports_declaration("border-left-style", "initial"));
        assert!(supports_declaration("color", "revert-rule"));
        assert!(supports_declaration("margin-inline-start", "10px"));
        // `grid-template-areas` takes quoted strings, which
        // `parse_value` leaves `Raw` — so only the `none` keyword
        // reads as supported here (a known `supports()` gap for
        // string-valued properties, not a cascade gap).
        assert!(supports_declaration("grid-template-areas", "none"));
        assert!(!supports_declaration("grid-template-areas", "\"a b\""));
        assert!(!supports_declaration("foo", "bar"));
        assert!(!supports_declaration("display", ""));
        assert!(!supports_declaration("", "grid"));
        assert!(!supports_declaration("display", "not-a-display-value!!!"));
        assert!(supports_condition("(display: grid)"));
        assert!(supports_condition("(display: grid) and (color: red)"));
        assert!(!supports_condition("(foo: bar)"));
        assert!(!supports_condition("selector(.foo)"));
        assert!(!supports_condition(""));
        assert!(!supports_condition("(display:"));
    }

    #[test]
    fn record129_supports_empty_cells_and_isolation() {
        // Record 129: the WPT interpolation harness gates on
        // `CSS.supports` for these two properties (90 subtests in
        // the record-126 run failed the gate alone). Both are real
        // keywords the cascade models, so the declaration form and
        // the condition form agree.
        assert!(supports_declaration("empty-cells", "show"));
        assert!(supports_declaration("empty-cells", "hide"));
        assert!(supports_declaration("empty-cells", "initial"));
        assert!(supports_declaration("isolation", "auto"));
        assert!(supports_declaration("isolation", "isolate"));
        assert!(supports_declaration("isolation", "initial"));
        assert!(supports_condition("(empty-cells: hide)"));
        assert!(supports_condition("(isolation: isolate)"));
        assert!(!supports_condition("(empty-cells: bogus-value!!!)"));
    }

    #[test]
    fn record129_supports_blend_modes() {
        // Record 129: the compositing parsing/computed WPT files
        // gate on `CSS.supports` for both blend properties. The
        // grammar is checked, not just "is it a keyword": `auto`
        // and space-separated lists are invalid, the comma list
        // is valid only for `background-blend-mode`, and
        // `plus-lighter` is `mix-blend-mode`-only.
        assert!(supports_declaration("background-blend-mode", "normal"));
        assert!(supports_declaration("background-blend-mode", "multiply"));
        assert!(supports_declaration("background-blend-mode", "color-dodge"));
        assert!(supports_declaration("background-blend-mode", "luminosity"));
        assert!(supports_declaration(
            "background-blend-mode",
            "normal, luminosity"
        ));
        assert!(supports_declaration(
            "background-blend-mode",
            "screen, overlay, screen"
        ));
        assert!(!supports_declaration("background-blend-mode", "auto"));
        assert!(!supports_declaration(
            "background-blend-mode",
            "normal luminosity"
        ));
        assert!(!supports_declaration(
            "background-blend-mode",
            "plus-lighter"
        ));
        assert!(!supports_declaration("background-blend-mode", "normal,"));
        assert!(supports_declaration("mix-blend-mode", "normal"));
        assert!(supports_declaration("mix-blend-mode", "plus-lighter"));
        assert!(supports_declaration("mix-blend-mode", "initial"));
        assert!(!supports_declaration("mix-blend-mode", "auto"));
        assert!(!supports_declaration("mix-blend-mode", "normal luminosity"));
        assert!(!supports_declaration("mix-blend-mode", "normal, luminosity"));
        assert!(!supports_declaration("isolation", "none"));
        assert!(!supports_declaration("isolation", "auto isolate"));
        assert!(supports_declaration("float", "left"));
        assert!(supports_declaration("clear", "both"));
        assert!(!supports_declaration("float", "bogus"));
        assert!(supports_condition("(background-blend-mode: normal, luminosity)"));
        assert!(!supports_condition("(mix-blend-mode: auto)"));
    }

    #[test]
    fn font_face_and_keyframes_stored() {
        let sheet = Stylesheet::parse(
            "@font-face { font-family: Foo; src: url(foo.woff2); font-display: swap; \
             font-weight: 400; } \
             @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } } \
             p { color: red; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.font_faces.len(), 1);
        assert_eq!(sheet.font_faces[0].family, Some("Foo".to_string()));
        assert_eq!(sheet.font_faces[0].src, Some("url(foo.woff2)".to_string()));
        assert_eq!(sheet.font_faces[0].display, Some("swap".to_string()));
        assert_eq!(sheet.font_faces[0].weight, Some("400".to_string()));
        assert_eq!(sheet.keyframes.len(), 1);
        assert_eq!(sheet.keyframes[0].name, "spin");
        assert_eq!(sheet.keyframes[0].steps.len(), 2);
        assert_eq!(
            sheet.keyframes[0].steps[0].selectors,
            vec![KeyframeSelector::From]
        );
        assert_eq!(
            sheet.keyframes[0].steps[1].selectors,
            vec![KeyframeSelector::To]
        );
        assert_eq!(
            sheet.keyframes[0].steps[0].declarations[0].property,
            "transform"
        );
        assert_eq!(
            sheet.keyframes[0].steps[1].declarations[0].value,
            Value::Transform(vec![TransformFunction::Rotate(360.0)])
        );
        assert_eq!(sheet.rules.len(), 1);
    }

    #[test]
    fn time_and_angle_values_parse() {
        assert_eq!(parse_value("0.3s"), Value::Time(0.3));
        assert_eq!(parse_value("300ms"), Value::Time(0.3));
        assert_eq!(parse_value("0s"), Value::Time(0.0));
        assert_eq!(parse_value("2s"), Value::Time(2.0));
        // Record 175: negative times parse (legal delays —
        // `transition-delay: -30s` starts partway through);
        // duration consumers clamp.
        assert_eq!(parse_value("-0.3s"), Value::Time(-0.3));
        assert_eq!(parse_value("-50s"), Value::Time(-50.0));
        assert_eq!(parse_value("45deg"), Value::Angle(45.0));
        assert_eq!(parse_value("0.5turn"), Value::Angle(180.0));
        assert!((match parse_value("1rad") {
            Value::Angle(a) => a,
            _ => panic!("expected Angle"),
        } - 57.29578)
            .abs()
            < 1e-4);
    }

    #[test]
    fn transform_functions_parse_and_compose() {
        // Each function parses to its typed form.
        assert_eq!(
            parse_value("translate(10px, 20px)"),
            Value::Transform(vec![TransformFunction::Translate(
                CssLength::Px(10.0),
                CssLength::Px(20.0),
            )])
        );
        assert_eq!(
            parse_value("translateX(5%)"),
            Value::Transform(vec![TransformFunction::TranslateX(
                CssLength::Percentage(5.0),
            )])
        );
        assert_eq!(
            parse_value("scale(2, 3)"),
            Value::Transform(vec![TransformFunction::Scale(2.0, 3.0)])
        );
        assert_eq!(
            parse_value("scale(2)"),
            Value::Transform(vec![TransformFunction::Scale(2.0, 2.0)])
        );
        assert_eq!(
            parse_value("rotate(90deg)"),
            Value::Transform(vec![TransformFunction::Rotate(90.0)])
        );
        assert_eq!(
            parse_value("skewX(45deg)"),
            Value::Transform(vec![TransformFunction::SkewX(45.0)])
        );
        assert_eq!(
            parse_value("matrix(1, 2, 3, 4, 5, 6)"),
            Value::Transform(vec![TransformFunction::Matrix([1.0, 2.0, 3.0, 4.0, 5.0, 6.0])])
        );
        assert_eq!(parse_value("none"), Value::Keyword("none".to_string()));
        // Composition: rotate(90deg) maps (1, 0) to (0, 1).
        let list = match parse_value("rotate(90deg)") {
            Value::Transform(l) => l,
            _ => panic!("expected Transform"),
        };
        let (x, y) = list.to_affine((0.0, 0.0)).apply(1.0, 0.0);
        assert!(x.abs() < 1e-5, "x={x}");
        assert!((y - 1.0).abs() < 1e-5, "y={y}");
        // Order (spec, record 181): the leftmost function is
        // outermost — `translate(10px) scale(2)` scales the
        // point first, then translates by an unscaled 10px:
        // (1, 0) -> scale -> (2, 0) -> translate -> (12, 0).
        // (The pre-181 composition gave 22, scaling the
        // translation too.)
        let list = match parse_value("translate(10px, 0px) scale(2)") {
            Value::Transform(l) => l,
            _ => panic!("expected Transform"),
        };
        let (x, y) = list.to_affine((0.0, 0.0)).apply(1.0, 0.0);
        assert!((x - 12.0).abs() < 1e-5, "x={x}");
        assert!(y.abs() < 1e-5, "y={y}");
        // Origin wrapping: rotate(90deg) about (10, 0) leaves the
        // origin point itself fixed.
        let rot = match parse_value("rotate(90deg)") {
            Value::Transform(l) => l,
            _ => panic!("expected Transform"),
        };
        let (x, y) = rot.to_affine((10.0, 0.0)).apply(10.0, 0.0);
        assert!((x - 10.0).abs() < 1e-4, "x={x}");
        assert!(y.abs() < 1e-4, "y={y}");
        // ...and maps a point 10px to the right of the origin to
        // 10px below it.
        let (x, y) = rot.to_affine((10.0, 0.0)).apply(20.0, 0.0);
        assert!((x - 10.0).abs() < 1e-4, "x={x}");
        assert!((y - 10.0).abs() < 1e-4, "y={y}");
        // `invert` round-trips.
        let m = Affine::translate(3.0, 4.0).then(Affine::rotate(30.0));
        let inv = m.invert().expect("invertible");
        let (x, y) = inv.apply(m.apply(7.0, -2.0).0, m.apply(7.0, -2.0).1);
        assert!((x - 7.0).abs() < 1e-4, "x={x}");
        assert!((y + 2.0).abs() < 1e-4, "y={y}");
        assert!(Affine::scale(0.0, 1.0).invert().is_none());
    }

    #[test]
    fn transform_3d_parse_and_project() {
        // Record 181: every 3D function parses to its typed form.
        assert_eq!(
            parse_value("translate3d(10px, 20px, 30px)"),
            Value::Transform(vec![TransformFunction::Translate3d(
                CssLength::Px(10.0),
                CssLength::Px(20.0),
                CssLength::Px(30.0),
            )])
        );
        assert_eq!(
            parse_value("translateZ(-5px)"),
            Value::Transform(vec![TransformFunction::TranslateZ(CssLength::Px(-5.0))])
        );
        assert_eq!(
            parse_value("scale3d(2, 3, 4)"),
            Value::Transform(vec![TransformFunction::Scale3d(2.0, 3.0, 4.0)])
        );
        assert_eq!(
            parse_value("scaleZ(50%)"),
            Value::Transform(vec![TransformFunction::ScaleZ(0.5)])
        );
        assert_eq!(
            parse_value("rotateX(45deg)"),
            Value::Transform(vec![TransformFunction::RotateX(45.0)])
        );
        assert_eq!(
            parse_value("rotateY(0.5turn)"),
            Value::Transform(vec![TransformFunction::RotateY(180.0)])
        );
        assert_eq!(
            parse_value("rotateZ(90deg)"),
            Value::Transform(vec![TransformFunction::RotateZ(90.0)])
        );
        assert_eq!(
            parse_value("rotate3d(1, 1, 0, 45deg)"),
            Value::Transform(vec![TransformFunction::Rotate3d(1.0, 1.0, 0.0, 45.0)])
        );
        assert_eq!(
            parse_value("perspective(500px)"),
            Value::Transform(vec![TransformFunction::Perspective(CssLength::Px(500.0))])
        );
        let m3 = parse_value(
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)",
        );
        assert_eq!(
            m3,
            Value::Transform(vec![TransformFunction::Matrix3d([
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 10.0,
                20.0, 30.0, 1.0,
            ])])
        );
        // Invalid 3D values fall through to Raw (declaration dropped).
        assert!(matches!(parse_value("translateZ(10%)"), Value::Raw(_)));
        assert!(matches!(parse_value("translate3d(0, 0, 10%)"), Value::Raw(_)));
        assert!(matches!(parse_value("perspective(0px)"), Value::Raw(_)));
        assert!(matches!(parse_value("perspective(-100px)"), Value::Raw(_)));
        assert!(matches!(parse_value("matrix3d(1, 2, 3)"), Value::Raw(_)));
        // Serialization round-trips through Display.
        for src in [
            "translate3d(10px, 20px, 30px)",
            "translateZ(-5px)",
            "scale3d(2, 3, 4)",
            "rotateX(45deg)",
            "rotate3d(1, 1, 0, 45deg)",
            "perspective(500px)",
        ] {
            assert_eq!(format!("{}", parse_value(src)), src, "round-trip {src}");
        }

        let affine_of = |src: &str| match parse_value(src) {
            Value::Transform(l) => l.to_affine((0.0, 0.0)),
            _ => panic!("expected Transform for {src}"),
        };
        // Orthographic (no perspective): z is dropped.
        assert_eq!(affine_of("translate3d(10px, 20px, 999px)"), Affine::translate(10.0, 20.0));
        assert_eq!(affine_of("scale3d(2, 3, 99)"), Affine::scale(2.0, 3.0));
        assert_eq!(affine_of("translateZ(100px)"), Affine::identity());
        assert_eq!(affine_of("scaleZ(5)"), Affine::identity());
        // rotateX(90deg) collapses height to ~0; rotateY(90deg)
        // collapses width. rotateX(60deg) scales y by cos60=0.5.
        let a = affine_of("rotateX(90deg)");
        assert!(a.d.abs() < 1e-5 && (a.a - 1.0).abs() < 1e-5, "{a:?}");
        let a = affine_of("rotateY(90deg)");
        assert!(a.a.abs() < 1e-5 && (a.d - 1.0).abs() < 1e-5, "{a:?}");
        let a = affine_of("rotateX(60deg)");
        assert!((a.d - 0.5).abs() < 1e-5, "{a:?}");
        // rotate3d about z == rotate; about x == rotateX.
        assert_eq!(affine_of("rotate3d(0, 0, 1, 90deg)"), affine_of("rotate(90deg)"));
        assert_eq!(affine_of("rotate3d(2, 0, 0, 60deg)"), affine_of("rotateX(60deg)"));
        // Zero axis is identity.
        assert_eq!(affine_of("rotate3d(0, 0, 0, 45deg)"), Affine::identity());

        // Perspective divide: perspective(500px) translateZ(100px)
        // scales by 1/(1-100/500) = 1.25 exactly (w constant).
        let a = affine_of("perspective(500px) translateZ(100px)");
        assert!((a.a - 1.25).abs() < 1e-6 && (a.d - 1.25).abs() < 1e-6, "{a:?}");
        // translateZ(-500px) at d=500: 1/(1+1) = 0.5.
        let a = affine_of("perspective(500px) translateZ(-500px)");
        assert!((a.a - 0.5).abs() < 1e-6, "{a:?}");
        // Spec order matters: translateZ then perspective in the
        // list means perspective is innermost (applied to the
        // z=0 plane first) — no scaling.
        let a = affine_of("translateZ(100px) perspective(500px)");
        assert!((a.a - 1.0).abs() < 1e-6, "{a:?}");
        // Perspective + rotateX linearized at the origin: the
        // origin stays fixed, y-scale is cos(60)=0.5 at origin.
        let list = match parse_value("perspective(500px) rotateX(60deg)") {
            Value::Transform(l) => l,
            _ => panic!("expected Transform"),
        };
        let a = list.to_affine((50.0, 50.0));
        let (x, y) = a.apply(50.0, 50.0);
        assert!((x - 50.0).abs() < 1e-4 && (y - 50.0).abs() < 1e-4, "({x}, {y})");
        assert!((a.d - 0.5).abs() < 1e-4, "{a:?}");
        // The exact projected point below the origin comes
        // toward the viewer (z>0) and magnifies: y=100 rel +50,
        // Y=25, z=50*sin60=43.3, w=1-43.3/500=0.9134,
        // y' = 50 + 25/0.9134 = 77.37 (affine tangent: 75).
        let m = list.to_mat4_in((50.0, 50.0, 0.0), (0.0, 0.0), 16.0, 16.0, (0.0, 0.0));
        let (px, py) = m.project_point(50.0, 100.0);
        assert!((px - 50.0).abs() < 1e-4 && (py - 77.37).abs() < 0.01, "({px}, {py})");

        // Origin z: rotateX(90deg) about origin z=10 — the
        // origin point (0,0) maps to y = ... T(o) R T(-o) with
        // o=(0,0,10): point (0,0,0) -> rel (0,0,-10) -> rotateX90
        // -> (0, 10, 0) -> +o -> (0, 10, 10), projected y=10.
        let list = match parse_value("rotateX(90deg)") {
            Value::Transform(l) => l,
            _ => panic!("expected Transform"),
        };
        let m = list.to_mat4_in((0.0, 0.0, 10.0), (0.0, 0.0), 16.0, 16.0, (0.0, 0.0));
        let (px, py) = m.project_point(0.0, 0.0);
        assert!(px.abs() < 1e-4 && (py - 10.0).abs() < 1e-4, "({px}, {py})");

        // Computed serialization: matrix() for 2D results
        // (including 3D functions that compose to 2D),
        // matrix3d(...) when the result is genuinely 3D.
        let computed = |src: &str| match parse_value(src) {
            Value::Transform(l) => l.computed_css((0.0, 0.0), 16.0, 16.0, (0.0, 0.0)),
            _ => panic!("expected Transform for {src}"),
        };
        assert_eq!(computed("translate(10px, 20px)"), "matrix(1, 0, 0, 1, 10, 20)");
        assert_eq!(
            computed("translate3d(10px, 20px, 0px)"),
            "matrix(1, 0, 0, 1, 10, 20)"
        );
        assert_eq!(
            computed("translate3d(10px, 20px, 30px)"),
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)"
        );
        assert!(computed("rotateX(45deg)").starts_with("matrix3d("));
        assert!(computed("perspective(500px)").starts_with("matrix3d("));
        assert_eq!(computed("rotate(0deg)"), "matrix(1, 0, 0, 1, 0, 0)");
        let empty: TransformList = Vec::new();
        assert_eq!(empty.computed_css((0.0, 0.0), 16.0, 16.0, (0.0, 0.0)), "none");

        // Backface normal: rotateY(180) faces away, scaleX(-1)
        // is a front-facing mirror.
        let normal_z = |src: &str| match parse_value(src) {
            Value::Transform(l) => l
                .to_mat4_in((0.0, 0.0, 0.0), (0.0, 0.0), 16.0, 16.0, (0.0, 0.0))
                .normal_z(),
            _ => panic!("expected Transform for {src}"),
        };
        assert!(normal_z("rotateY(180deg)") < 0.0);
        assert!(normal_z("rotateX(180deg)") < 0.0);
        assert!(normal_z("scaleX(-1)") > 0.0);
        assert!(normal_z("rotateY(45deg)") > 0.0);

        // CSS.supports grammar for the new properties.
        assert!(supports_declaration("transform", "translate3d(0, 0, 0)"));
        assert!(supports_declaration("transform-style", "preserve-3d"));
        assert!(!supports_declaration("transform-style", "wobbly"));
        assert!(supports_declaration("backface-visibility", "hidden"));
        assert!(supports_declaration("perspective", "500px"));
        assert!(supports_declaration("perspective", "none"));
        assert!(!supports_declaration("perspective", "-5px"));
        assert!(supports_declaration("perspective", "0px"));
        assert!(supports_declaration("transform", "perspective(none)"));
        assert!(!supports_declaration("transform", "matrix(1, 2)"));
        assert!(supports_declaration("transform-origin", "left center 6px"));
        assert!(supports_declaration("perspective-origin", "bottom right"));
    }

    #[test]
    fn easing_samples() {
        assert_eq!(Easing::Linear.sample(0.5), 0.5);
        assert_eq!(Easing::Ease.sample(0.0), 0.0);
        assert_eq!(Easing::Ease.sample(1.0), 1.0);
        // `cubic-bezier(0, 0, 1, 1)` is the identity.
        assert!((Easing::CubicBezier(0.0, 0.0, 1.0, 1.0).sample(0.37) - 0.37).abs() < 1e-4);
        // `ease` runs fast through the middle (above the diagonal),
        // slow at both ends.
        assert!(Easing::Ease.sample(0.5) > 0.5);
        assert!(Easing::EaseIn.sample(0.5) < 0.5);
        assert!(Easing::EaseOut.sample(0.5) > 0.5);
        // Steps: end jumps at interval ends, start at interval starts.
        assert_eq!(Easing::Steps(4, StepPosition::End).sample(0.0), 0.0);
        assert_eq!(Easing::Steps(4, StepPosition::End).sample(0.3), 0.25);
        assert_eq!(Easing::Steps(4, StepPosition::Start).sample(0.0), 0.25);
        assert_eq!(Easing::Steps(4, StepPosition::Start).sample(0.3), 0.5);
        assert_eq!(Easing::parse("linear"), Some(Easing::Linear));
        assert_eq!(Easing::parse("ease-in"), Some(Easing::EaseIn));
        assert_eq!(
            Easing::parse("cubic-bezier(0.1, 0.2, 0.3, 0.4)"),
            Some(Easing::CubicBezier(0.1, 0.2, 0.3, 0.4))
        );
        assert_eq!(
            Easing::parse("steps(4, start)"),
            Some(Easing::Steps(4, StepPosition::Start))
        );
        assert_eq!(Easing::parse("bounce"), None);
    }

    #[test]
    fn transition_shorthand_parses() {
        let sheet = Stylesheet::parse("div { transition: opacity .3s ease-in .1s; }");
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let v = sheet.rules[0]
            .declarations
            .iter()
            .find(|d| d.property == "transition")
            .map(|d| &d.value)
            .expect("transition decl");
        assert_eq!(
            v,
            &Value::Transitions(vec![Transition {
                property: "opacity".to_string(),
                duration: 0.3,
                timing: Easing::EaseIn,
                delay: 0.1,
                behavior: TransitionBehavior::Normal,
            }])
        );
        // Comma-separated lists, and `ms` durations.
        let sheet = Stylesheet::parse(
            "div { transition: opacity 300ms, transform 1s linear; }",
        );
        let v = sheet.rules[0]
            .declarations
            .iter()
            .find(|d| d.property == "transition")
            .map(|d| &d.value)
            .expect("transition decl");
        assert_eq!(
            v,
            &Value::Transitions(vec![
                Transition {
                    property: "opacity".to_string(),
                    duration: 0.3,
                    timing: Easing::Ease,
                    delay: 0.0,
                    behavior: TransitionBehavior::Normal,
                },
                Transition {
                    property: "transform".to_string(),
                    duration: 1.0,
                    timing: Easing::Linear,
                    delay: 0.0,
                    behavior: TransitionBehavior::Normal,
                },
            ])
        );
    }

    #[test]
    fn animation_shorthand_parses() {
        let sheet = Stylesheet::parse(
            "div { animation: spin 2s linear infinite alternate both running; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let v = sheet.rules[0]
            .declarations
            .iter()
            .find(|d| d.property == "animation")
            .map(|d| &d.value)
            .expect("animation decl");
        assert_eq!(
            v,
            &Value::Animations(vec![Animation {
                name: "spin".to_string(),
                duration: 2.0,
                timing: Easing::Linear,
                delay: 0.0,
                iteration_count: IterationCount::Infinite,
                direction: AnimationDirection::Alternate,
                fill_mode: FillMode::Both,
                play_state: PlayState::Running,
            }])
        );
        let sheet = Stylesheet::parse("div { animation: fade 0.5s ease-in-out 0.2s 3 reverse; }");
        let v = sheet.rules[0]
            .declarations
            .iter()
            .find(|d| d.property == "animation")
            .map(|d| &d.value)
            .expect("animation decl");
        assert_eq!(
            v,
            &Value::Animations(vec![Animation {
                name: "fade".to_string(),
                duration: 0.5,
                timing: Easing::EaseInOut,
                delay: 0.2,
                iteration_count: IterationCount::Finite(3.0),
                direction: AnimationDirection::Reverse,
                fill_mode: FillMode::None,
                play_state: PlayState::Running,
            }])
        );
    }

    #[test]
    fn keyframes_percentage_and_multi_selectors_parse() {
        let sheet = Stylesheet::parse(
            "@keyframes bounce { 0%, 100% { transform: translateY(0px); } 50% { transform: translateY(-10px); } }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.keyframes.len(), 1);
        assert_eq!(sheet.keyframes[0].steps.len(), 2);
        assert_eq!(
            sheet.keyframes[0].steps[0].selectors,
            vec![
                KeyframeSelector::Percentage(0.0),
                KeyframeSelector::Percentage(100.0),
            ]
        );
        assert_eq!(
            sheet.keyframes[0].steps[1].selectors,
            vec![KeyframeSelector::Percentage(50.0)]
        );
        assert_eq!(
            sheet.keyframes[0].steps[1].declarations[0].value,
            Value::Transform(vec![TransformFunction::TranslateY(CssLength::Px(-10.0))])
        );
    }

    #[test]
    fn var_and_calc_parse_and_eval() {
        assert_eq!(
            parse_value("var(--x)"),
            Value::Var {
                name: "--x".to_string(),
                fallback: None,
            }
        );
        assert_eq!(
            parse_value("var(--x, 10px)"),
            Value::Var {
                name: "--x".to_string(),
                fallback: Some(Box::new(Value::Length(10.0))),
            }
        );
        assert_eq!(
            parse_value("var(--x, var(--y, 5px))"),
            Value::Var {
                name: "--x".to_string(),
                fallback: Some(Box::new(Value::Var {
                    name: "--y".to_string(),
                    fallback: Some(Box::new(Value::Length(5.0))),
                })),
            }
        );
        assert_eq!(
            parse_value("calc(100% - 20px)"),
            Value::Calc(CalcExpr::Sub(
                Box::new(CalcExpr::Pct(100.0)),
                Box::new(CalcExpr::Len(CssLength::Px(20.0))),
            ))
        );
        // `calc(100% - 20px)` evaluates where a basis exists.
        let ctx = CalcCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport: (800.0, 600.0),
            pct_basis: Some(200.0),
        };
        assert_eq!(
            match parse_value("calc(100% - 20px)") {
                Value::Calc(e) => e.eval(&ctx),
                _ => panic!("expected Calc"),
            },
            Some(CalcNumber::Px(180.0))
        );
        // ...and stays an unresolved percentage without one.
        let no_basis = CalcCtx {
            pct_basis: None,
            ..ctx
        };
        assert_eq!(
            match parse_value("calc(100% - 20px)") {
                Value::Calc(e) => e.eval(&no_basis),
                _ => panic!("expected Calc"),
            },
            None
        );
        // Pure-px calc, `*` / `/` by plain numbers, `em`.
        let px = |s: &str| match parse_value(s) {
            Value::Calc(e) => e.eval(&ctx),
            _ => panic!("expected Calc"),
        };
        assert_eq!(px("calc(100px + 20px)"), Some(CalcNumber::Px(120.0)));
        assert_eq!(px("calc(10px * 2)"), Some(CalcNumber::Px(20.0)));
        assert_eq!(px("calc(2 * 10px)"), Some(CalcNumber::Px(20.0)));
        assert_eq!(px("calc(100px / 4)"), Some(CalcNumber::Px(25.0)));
        assert_eq!(px("calc(2em + 8px)"), Some(CalcNumber::Px(40.0)));
        assert_eq!(px("calc((10px + 5px) * 2)"), Some(CalcNumber::Px(30.0)));
        // `*` by a length is unparseable → Raw.
        assert_eq!(
            parse_value("calc(10px * 2px)"),
            Value::Raw("calc(10px * 2px)".to_string())
        );
        // `clamp()` clamps the value between min and max.
        let clamp = match parse_value("clamp(10px, 50px, 20px)") {
            Value::Clamp { min, val, max } => {
                let lo = min.eval(&ctx).unwrap();
                let v = val.eval(&ctx).unwrap();
                let hi = max.eval(&ctx).unwrap();
                match (lo, v, hi) {
                    (CalcNumber::Px(a), CalcNumber::Px(b), CalcNumber::Px(c)) => {
                        b.clamp(a, c)
                    }
                    _ => panic!("expected px"),
                }
            }
            _ => panic!("expected Clamp"),
        };
        assert_eq!(clamp, 20.0);
    }

    #[test]
    fn prefers_color_scheme_media_eval() {
        let dark = MediaCondition::parse("(prefers-color-scheme: dark)");
        assert_eq!(dark.eval(800.0, 600.0, Theme::Dark), Some(true));
        assert_eq!(dark.eval(800.0, 600.0, Theme::Light), Some(false));
        let light = MediaCondition::parse("(prefers-color-scheme: light)");
        assert_eq!(light.eval(800.0, 600.0, Theme::Dark), Some(false));
        assert_eq!(light.eval(800.0, 600.0, Theme::Light), Some(true));
        // Bare `(prefers-color-scheme)` (no value) is unknown.
        assert_eq!(
            MediaCondition::parse("(prefers-color-scheme)").eval(800.0, 600.0, Theme::Dark),
            None
        );
        // Combined with a width feature, both must hold.
        let combo = MediaCondition::parse(
            "screen and (max-width: 700px) and (prefers-color-scheme: dark)",
        );
        assert_eq!(combo.eval(600.0, 800.0, Theme::Dark), Some(true));
        assert_eq!(combo.eval(600.0, 800.0, Theme::Light), Some(false));
        assert_eq!(combo.eval(800.0, 800.0, Theme::Dark), Some(false));
    }

    #[test]
    fn resolution_media_eval_uses_dpr() {
        let ev = |q: &str, dpr: f32| {
            MediaCondition::parse(q).eval_with_dpr(800.0, 600.0, Theme::Light, dpr)
        };
        assert_eq!(ev("(min-resolution: 2dppx)", 2.0), Some(true));
        assert_eq!(ev("(min-resolution: 2dppx)", 1.5), Some(false));
        assert_eq!(ev("(max-resolution: 192dpi)", 2.0), Some(true));
        assert_eq!(ev("(resolution: 1.5x)", 1.5), Some(true));
        assert_eq!(ev("(-webkit-min-device-pixel-ratio: 2)", 2.5), Some(true));
        assert_eq!(ev("(-webkit-max-device-pixel-ratio: 1)", 2.0), Some(false));
        // Range syntax, strict and inclusive.
        assert_eq!(ev("(resolution >= 2dppx)", 2.0), Some(true));
        assert_eq!(ev("(resolution > 2dppx)", 2.0), Some(false));
        assert_eq!(ev("(width >= 700px)", 1.0), Some(true));
        // Plain eval is DPR 1; a bogus DPR also reads as 1.
        assert_eq!(
            MediaCondition::parse("(min-resolution: 2dppx)")
                .eval(800.0, 600.0, Theme::Light),
            Some(false)
        );
        assert_eq!(ev("(resolution: 1dppx)", 0.0), Some(true));
        assert_eq!(ev("(min-resolution: bogus)", 2.0), None);
    }

    // ---- R7: UA stylesheet ----

    #[test]
    fn ua_stylesheet_no_js_keeps_noscript_visible() {
        // Record 171: scripting off drops `noscript` from the
        // UA display:none list (its contents are real elements
        // then); scripting on keeps today's sheet byte-for-byte
        // in rule count, and `script` stays hidden either way.
        let on = Stylesheet::ua_with_scripting(true);
        let off = Stylesheet::ua_with_scripting(false);
        assert!(on.errors.is_empty(), "errors: {:?}", on.errors);
        assert!(off.errors.is_empty(), "errors: {:?}", off.errors);
        assert_eq!(on.rules.len(), off.rules.len());
        let hidden = |sheet: &Stylesheet| -> Vec<String> {
            sheet
                .rules
                .iter()
                .filter(|r| {
                    r.declarations
                        .iter()
                        .any(|d| d.property == "display" && d.value == Value::Keyword("none".to_string()))
                })
                .flat_map(|r| r.selectors.iter().map(|sel| format!("{sel:?}")).collect::<Vec<_>>())
                .collect()
        };
        let on_hidden = hidden(&on).join(" ");
        let off_hidden = hidden(&off).join(" ");
        assert!(on_hidden.contains("noscript"), "scripting on hides noscript: {on_hidden}");
        assert!(!off_hidden.contains("noscript"), "scripting off shows noscript: {off_hidden}");
        assert!(off_hidden.contains("script"), "script stays hidden: {off_hidden}");
    }

    #[test]
    fn ua_stylesheet_parses_cleanly() {
        let ua = Stylesheet::ua();
        assert!(ua.errors.is_empty(), "errors: {:?}", ua.errors);
        assert!(!ua.rules.is_empty());
        // Every UA rule is origin Ua with source_order 0.. in order.
        for (i, rule) in ua.rules.iter().enumerate() {
            assert_eq!(rule.origin, Origin::Ua);
            assert_eq!(rule.source_order, i as u32);
        }
        let has = |tag: &str| {
            ua.rules.iter().any(|r| {
                r.selectors
                    .iter()
                    .any(|s| s.compounds.len() == 1 && s.compounds[0].parts.iter().any(|p| matches!(p, SimpleSelector::Type(t) if t == tag)))
            })
        };
        assert!(has("body"));
        assert!(has("h1"));
        assert!(has("a"));
        assert!(has("ul"));
        assert!(has("table"));
        let body = ua
            .rules
            .iter()
            .find(|r| {
                r.selectors.iter().any(|s| {
                    s.compounds.len() == 1
                        && s.compounds[0].parts == vec![SimpleSelector::Type("body".into())]
                })
            })
            .unwrap();
        assert_eq!(decl(body, "margin-top"), Some(&Value::Length(8.0)));
        let h1 = ua
            .rules
            .iter()
            .find(|r| {
                r.selectors.iter().any(|s| {
                    s.compounds.len() == 1
                        && s.compounds[0].parts == vec![SimpleSelector::Type("h1".into())]
                })
            })
            .unwrap();
        assert_eq!(decl(h1, "font-size"), Some(&Value::Em(2.0)));
        assert_eq!(decl(h1, "margin-top"), Some(&Value::Em(0.67)));
        let a = ua
            .rules
            .iter()
            .find(|r| {
                r.selectors.len() == 1
                    && r.selectors[0].compounds.len() == 1
                    && r.selectors[0].compounds[0].parts
                        == vec![SimpleSelector::Type("a".into())]
            })
            .unwrap();
        assert_eq!(decl(a, "color"), Some(&Value::Color(0, 0, 238)));
    }

    // ---- R13/R16: values & shorthands ----

    #[test]
    fn font_shorthand_expands() {
        let sheet = Stylesheet::parse("p { font: italic bold 12px/1.5 sans-serif; }");
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let rule = &sheet.rules[0];
        assert_eq!(
            decl(rule, "font-style"),
            Some(&Value::Keyword("italic".into()))
        );
        assert_eq!(
            decl(rule, "font-weight"),
            Some(&Value::Keyword("bold".into()))
        );
        assert_eq!(decl(rule, "font-size"), Some(&Value::Length(12.0)));
        // A unitless line-height is a bare number, which parses
        // as `Raw` (only `0` is a `Length`).
        assert_eq!(decl(rule, "line-height"), Some(&Value::Raw("1.5".into())));
        assert_eq!(decl(rule, "font-family"), Some(&Value::Raw("sans-serif".into())));
        assert!(decl(rule, "font").is_none());

        let minimal = Stylesheet::parse("p { font: 16px serif; }");
        assert!(minimal.errors.is_empty());
        assert_eq!(
            decl(&minimal.rules[0], "font-size"),
            Some(&Value::Length(16.0))
        );
        assert_eq!(
            decl(&minimal.rules[0], "font-family"),
            Some(&Value::Raw("serif".into()))
        );
        assert!(decl(&minimal.rules[0], "line-height").is_none());

        // Missing size/family: invalid, dropped with an error.
        let bad = Stylesheet::parse("p { font: bold; color: red; }");
        assert_eq!(bad.rules[0].declarations.len(), 1);
        assert_eq!(bad.errors.len(), 1);
        assert_eq!(
            decl(&bad.rules[0], "color"),
            Some(&Value::Color(255, 0, 0))
        );
    }

    #[test]
    fn shorthand_with_em_expands() {
        let sheet = Stylesheet::parse("div { margin: 5em auto; padding: 2em; }");
        assert!(sheet.errors.is_empty());
        let rule = &sheet.rules[0];
        assert_eq!(decl(rule, "margin-top"), Some(&Value::Em(5.0)));
        assert_eq!(
            decl(rule, "margin-right"),
            Some(&Value::Keyword("auto".into()))
        );
        assert_eq!(decl(rule, "padding-top"), Some(&Value::Em(2.0)));
        assert_eq!(decl(rule, "padding-left"), Some(&Value::Em(2.0)));
    }

    #[test]
    fn border_radius_resolve_normalises_by_spec_overlap_rule() {
        // CSS Backgrounds and Borders 3 §4.5, worked example (verified
        // live 2026-11-24): a 6em x 2em box with
        // `border-radius: 0.5em 2em 0.5em 2em` at 16px type is reduced
        // by factor 0.8, to 0.4em and 1.6em.
        let sheet = Stylesheet::parse("div { border-radius: 0.5em 2em 0.5em 2em; }");
        let Value::BorderRadius(br) = decl(&sheet.rules[0], "border-radius").unwrap() else {
            panic!("border-radius parses");
        };
        let resolved = br.resolve(96.0, 32.0, 16.0, 16.0, (1024.0, 768.0));
        assert_eq!(resolved.top_left, (6.4, 6.4));
        assert_eq!(resolved.top_right, (25.6, 25.6));
        assert_eq!(resolved.bottom_right, (6.4, 6.4));
        assert_eq!(resolved.bottom_left, (25.6, 25.6));
        // The same radii on a tall enough box are untouched.
        let roomy = br.resolve(96.0, 40.0, 16.0, 16.0, (1024.0, 768.0));
        assert_eq!(roomy.top_left, (8.0, 8.0));
        assert_eq!(roomy.top_right, (32.0, 32.0));
    }

    #[test]
    fn border_radius_percentages_resolve_per_axis() {
        // `border-radius: 50%` on a 200x100 box: rx is 50% of the
        // width, ry 50% of the height — and the pair fits exactly,
        // so no scale-down.
        let sheet = Stylesheet::parse("div { border-radius: 50%; }");
        let Value::BorderRadius(br) = decl(&sheet.rules[0], "border-radius").unwrap() else {
            panic!("border-radius parses");
        };
        let resolved = br.resolve(200.0, 100.0, 16.0, 16.0, (1024.0, 768.0));
        assert_eq!(resolved.top_left, (100.0, 50.0));
        // `border-radius: 100%` overflows both axes by 2x: f = 0.5.
        let sheet = Stylesheet::parse("div { border-radius: 100%; }");
        let Value::BorderRadius(br) = decl(&sheet.rules[0], "border-radius").unwrap() else {
            panic!("border-radius parses");
        };
        let resolved = br.resolve(200.0, 100.0, 16.0, 16.0, (1024.0, 768.0));
        assert_eq!(resolved.top_left, (100.0, 50.0));
        // A zero box never divides by zero: all radii stay zero.
        let resolved = br.resolve(0.0, 0.0, 16.0, 16.0, (1024.0, 768.0));
        assert!(resolved.is_zero());
    }

    #[test]
    fn box_shadow_resolve_keeps_offsets_and_caps_blur_at_validation() {
        let sheet = Stylesheet::parse(
            "div { box-shadow: -2px 3px 7px 2px rgba(0,0,0,0.5), inset 0 0 100px black; }",
        );
        let Value::BoxShadow(shadows) = decl(&sheet.rules[0], "box-shadow").unwrap() else {
            panic!("box-shadow parses");
        };
        let first = shadows[0]
            .clone()
            .resolve(16.0, 16.0, (1024.0, 768.0), [0, 0, 0]);
        assert_eq!(
            (first.offset_x, first.offset_y, first.blur, first.spread),
            (-2.0, 3.0, 7.0, 2.0)
        );
        assert_eq!(first.color, [0.0, 0.0, 0.0, 0.5]);
        assert!(!first.inset);
        // The blur is resolved, not clamped: the cap is enforced by
        // display-list validation, so a 100px blur still resolves
        // here and is rejected there.
        let second = shadows[1]
            .clone()
            .resolve(16.0, 16.0, (1024.0, 768.0), [255, 0, 0]);
        assert!(second.inset);
        assert_eq!(second.blur, 100.0);
        assert!(second.blur > MAX_BOX_SHADOW_BLUR);
        assert_eq!(second.color, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn border_radius_and_box_shadow_parse() {
        let sheet = Stylesheet::parse(
            "div { border-radius: 4px 8px; box-shadow: 2px 3px 7px 2px rgba(0,0,0,0.02); }",
        );
        assert!(sheet.errors.is_empty());
        let rule = &sheet.rules[0];
        assert_eq!(
            decl(rule, "border-radius"),
            Some(&Value::BorderRadius(BorderRadius {
                top_left: CssLength::Px(4.0),
                top_right: CssLength::Px(8.0),
                bottom_right: CssLength::Px(4.0),
                bottom_left: CssLength::Px(8.0),
            }))
        );
        assert_eq!(
            decl(rule, "box-shadow"),
            Some(&Value::BoxShadow(vec![BoxShadow {
                inset: false,
                offset_x: CssLength::Px(2.0),
                offset_y: CssLength::Px(3.0),
                blur: CssLength::Px(7.0),
                spread: CssLength::Px(2.0),
                color: Some(Value::ColorA(0, 0, 0, 0.02)),
            }]))
        );
        let inset = Stylesheet::parse("div { box-shadow: inset 0 1px 2px #000; }");
        assert!(inset.errors.is_empty());
        match decl(&inset.rules[0], "box-shadow") {
            Some(Value::BoxShadow(shadows)) => {
                assert_eq!(shadows.len(), 1);
                assert!(shadows[0].inset);
                assert_eq!(shadows[0].color, Some(Value::Color(0, 0, 0)));
            }
            other => panic!("unexpected box-shadow: {other:?}"),
        }
        // Unparseable shapes fall back to Raw, never an error.
        let bad = Stylesheet::parse("div { border-radius: bogus; box-shadow: bogus; }");
        assert!(bad.errors.is_empty());
        assert!(matches!(decl(&bad.rules[0], "border-radius"), Some(Value::Raw(_))));
        assert!(matches!(decl(&bad.rules[0], "box-shadow"), Some(Value::Raw(_))));
    }

    #[test]
    fn border_shorthand_and_longhands_parse() {
        let sheet = Stylesheet::parse(
            "div { border: 1px solid #1a73e8; } \
             input { border: 1px solid; } \
             .w { border-width: 1px 2px 3px 4px; } \
             .s { border-style: dashed; } \
             .c { border-color: red; } \
             .t { border-top: 2px dotted blue; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(
            decl(&sheet.rules[0], "border"),
            Some(&Value::Border(Border::uniform(
                CssLength::Px(1.0),
                BorderStyle::Solid,
                Some((26, 115, 232, 1.0)),
            )))
        );
        // No color in the shorthand: current color.
        assert_eq!(
            decl(&sheet.rules[1], "border"),
            Some(&Value::Border(Border::uniform(
                CssLength::Px(1.0),
                BorderStyle::Solid,
                None,
            )))
        );
        assert_eq!(
            decl(&sheet.rules[2], "border-width"),
            Some(&Value::BorderWidths([
                CssLength::Px(1.0),
                CssLength::Px(2.0),
                CssLength::Px(3.0),
                CssLength::Px(4.0),
            ]))
        );
        assert_eq!(
            decl(&sheet.rules[3], "border-style"),
            Some(&Value::BorderStyle([BorderStyle::Dashed; 4]))
        );
        assert_eq!(
            decl(&sheet.rules[4], "border-color"),
            Some(&Value::BorderColor([Some((255, 0, 0, 1.0)); 4]))
        );
        assert_eq!(
            decl(&sheet.rules[5], "border-top"),
            Some(&Value::BorderSide {
                side: 0,
                width: Some(CssLength::Px(2.0)),
                style: Some(BorderStyle::Dotted),
                color: Some(Some((0, 0, 255, 1.0))),
            })
        );
        // Keywords thin/medium/thick; a percentage width is
        // invalid and falls back to Raw; differing per-side
        // styles/colors expand per side (2 values: vertical /
        // horizontal).
        let more = Stylesheet::parse(
            "a { border-width: thin medium thick; } \
             b { border-width: 5%; } \
             c { border-style: solid dashed; } \
             d { border-color: red blue; }",
        );
        assert!(more.errors.is_empty());
        assert_eq!(
            decl(&more.rules[0], "border-width"),
            Some(&Value::BorderWidths([
                CssLength::Px(1.0),
                CssLength::Px(3.0),
                CssLength::Px(5.0),
                CssLength::Px(3.0),
            ]))
        );
        assert!(matches!(decl(&more.rules[1], "border-width"), Some(Value::Raw(_))));
        assert_eq!(
            decl(&more.rules[2], "border-style"),
            Some(&Value::BorderStyle([
                BorderStyle::Solid,
                BorderStyle::Dashed,
                BorderStyle::Solid,
                BorderStyle::Dashed,
            ]))
        );
        assert_eq!(
            decl(&more.rules[3], "border-color"),
            Some(&Value::BorderColor([
                Some((255, 0, 0, 1.0)),
                Some((0, 0, 255, 1.0)),
                Some((255, 0, 0, 1.0)),
                Some((0, 0, 255, 1.0)),
            ]))
        );
    }

    #[test]
    fn record99_clip_path_inset_parses() {
        // Record 99: `clip-path: inset()` parses to a typed
        // `ClipPath`; `none` clears it; `calc()`-bearing values
        // stay `Raw` (the declaration is dropped at apply time).
        // Record 113: `polygon()` now parses too (it was `Raw`
        // in record 99).
        let sheet = Stylesheet::parse(
            "a { clip-path: inset(10px 20px 30px 40px); } \
             b { clip-path: inset(0 round 19px); } \
             c { clip-path: inset(50%); } \
             d { clip-path: none; } \
             e { clip-path: polygon(0 0, 100% 0, 0 100%); } \
             f { clip-path: inset(9px calc(100% - 20px) 9px 0); }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(
            decl(&sheet.rules[0], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Inset {
                top: CssLength::Px(10.0),
                right: CssLength::Px(20.0),
                bottom: CssLength::Px(30.0),
                left: CssLength::Px(40.0),
                round: None,
            }))
        );
        assert_eq!(
            decl(&sheet.rules[1], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Inset {
                top: CssLength::Px(0.0),
                right: CssLength::Px(0.0),
                bottom: CssLength::Px(0.0),
                left: CssLength::Px(0.0),
                round: Some(BorderRadius {
                    top_left: CssLength::Px(19.0),
                    top_right: CssLength::Px(19.0),
                    bottom_right: CssLength::Px(19.0),
                    bottom_left: CssLength::Px(19.0),
                }),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[2], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Inset {
                top: CssLength::Percentage(50.0),
                right: CssLength::Percentage(50.0),
                bottom: CssLength::Percentage(50.0),
                left: CssLength::Percentage(50.0),
                round: None,
            }))
        );
        assert_eq!(
            decl(&sheet.rules[3], "clip-path"),
            Some(&Value::ClipPath(ClipPath::None))
        );
        assert_eq!(
            decl(&sheet.rules[4], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Polygon {
                points: vec![
                    (CssLength::Px(0.0), CssLength::Px(0.0)),
                    (CssLength::Percentage(100.0), CssLength::Px(0.0)),
                    (CssLength::Px(0.0), CssLength::Percentage(100.0)),
                ],
                even_odd: false,
            }))
        );
        assert!(matches!(decl(&sheet.rules[5], "clip-path"), Some(Value::Raw(_))));
        assert!(KNOWN_PROPERTIES.contains(&"clip-path"));
    }

    #[test]
    fn record113_clip_path_shapes_parse() {
        // Record 113: `polygon()` / `circle()` / `ellipse()` /
        // `path()` parse to typed `ClipPath`s; degenerate input
        // stays `Raw` and never panics.
        let sheet = Stylesheet::parse(
            "a { clip-path: polygon(evenodd, 0 0, 100% 0, 50% 100%); } \
             b { clip-path: circle(50px at left top); } \
             c { clip-path: circle(closest-side at 20% 80%); } \
             d { clip-path: circle(farthest-side); } \
             e { clip-path: circle(at center); } \
             f { clip-path: ellipse(50% 30% at right 10px top 20px); } \
             g { clip-path: ellipse(closest-side farthest-side); } \
             h { clip-path: path(\"M 0 0 L 100 0 L 0 100 Z\"); } \
             i { clip-path: path(evenodd, 'M 10 10 H 90 V 90 H 10 Z M 30 30 H 70 V 70 H 30 Z'); } \
             j { clip-path: url(#clip); } \
             k { clip-path: polygon(0 0, 100% 0, 50%); } \
             l { clip-path: polygon(0 0); } \
             m { clip-path: polygon(); } \
             n { clip-path: circle(-5px); } \
             o { clip-path: ellipse(50%); } \
             p { clip-path: path(\"\"); } \
             q { clip-path: circle(10px 20px); }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(
            decl(&sheet.rules[0], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Polygon {
                points: vec![
                    (CssLength::Px(0.0), CssLength::Px(0.0)),
                    (CssLength::Percentage(100.0), CssLength::Px(0.0)),
                    (CssLength::Percentage(50.0), CssLength::Percentage(100.0)),
                ],
                even_odd: true,
            }))
        );
        assert_eq!(
            decl(&sheet.rules[1], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Circle {
                radius: ShapeRadius::Length(CssLength::Px(50.0)),
                position: (
                    ClipEdgeOffset::Start(CssLength::Percentage(0.0)),
                    ClipEdgeOffset::Start(CssLength::Percentage(0.0)),
                ),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[2], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Circle {
                radius: ShapeRadius::ClosestSide,
                position: (
                    ClipEdgeOffset::Start(CssLength::Percentage(20.0)),
                    ClipEdgeOffset::Start(CssLength::Percentage(80.0)),
                ),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[3], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Circle {
                radius: ShapeRadius::FarthestSide,
                position: (ClipEdgeOffset::CENTER, ClipEdgeOffset::CENTER),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[4], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Circle {
                radius: ShapeRadius::ClosestSide,
                position: (ClipEdgeOffset::CENTER, ClipEdgeOffset::CENTER),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[5], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Ellipse {
                rx: ShapeRadius::Length(CssLength::Percentage(50.0)),
                ry: ShapeRadius::Length(CssLength::Percentage(30.0)),
                position: (
                    ClipEdgeOffset::End(CssLength::Px(10.0)),
                    ClipEdgeOffset::Start(CssLength::Px(20.0)),
                ),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[6], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Ellipse {
                rx: ShapeRadius::ClosestSide,
                ry: ShapeRadius::FarthestSide,
                position: (ClipEdgeOffset::CENTER, ClipEdgeOffset::CENTER),
            }))
        );
        assert_eq!(
            decl(&sheet.rules[7], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Path {
                d: "M 0 0 L 100 0 L 0 100 Z".to_string(),
                even_odd: false,
            }))
        );
        assert_eq!(
            decl(&sheet.rules[8], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Path {
                d: "M 10 10 H 90 V 90 H 10 Z M 30 30 H 70 V 70 H 30 Z".to_string(),
                even_odd: true,
            }))
        );
        // `url(#id)` references a <clipPath> (record 182).
        assert_eq!(
            decl(&sheet.rules[9], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Url("clip".to_string())))
        );
        // Odd point count: the last segment is one length, not a point.
        assert!(matches!(decl(&sheet.rules[10], "clip-path"), Some(Value::Raw(_))));
        // A one-point polygon parses (it encloses no area, so it
        // clips to nothing — layout's empty bbox does that).
        assert_eq!(
            decl(&sheet.rules[11], "clip-path"),
            Some(&Value::ClipPath(ClipPath::Polygon {
                points: vec![(CssLength::Px(0.0), CssLength::Px(0.0))],
                even_odd: false,
            }))
        );
        // Empty polygon, negative circle radius, one ellipse
        // radius, empty path data, two circle radii: all invalid.
        for (i, rule) in sheet.rules.iter().enumerate().skip(12) {
            assert!(
                matches!(decl(rule, "clip-path"), Some(Value::Raw(_))),
                "rule {i} should stay Raw, got {:?}",
                decl(rule, "clip-path")
            );
        }
        // Display round-trips back through the parser.
        let round_trip = |v: &Value| {
            let text = format!("{v}");
            let reparsed = Stylesheet::parse(&format!("x {{ clip-path: {text}; }}"));
            assert_eq!(decl(&reparsed.rules[0], "clip-path"), Some(v), "round-trip: {text}");
        };
        round_trip(decl(&sheet.rules[0], "clip-path").unwrap());
        round_trip(decl(&sheet.rules[1], "clip-path").unwrap());
        round_trip(decl(&sheet.rules[5], "clip-path").unwrap());
        round_trip(decl(&sheet.rules[7], "clip-path").unwrap());
        round_trip(decl(&sheet.rules[8], "clip-path").unwrap());
        round_trip(decl(&sheet.rules[9], "clip-path").unwrap());
    }

    #[test]
    fn record97_border_side_longhands_parse() {
        // Record 97: per-side border longhands — a lone part
        // parses to a `BorderSide`; a `var()` / `calc()` value is
        // kept typed for `resolve_vars` (a `Raw` fallback would
        // never resolve); a longhand carrying the wrong part
        // (`border-top-width: 2px solid`) is invalid and drops.
        let sheet = Stylesheet::parse(
            "a { border-top-width: 2px; border-top-color: #ff0000; border-bottom-style: dashed; } \
             b { border-top-color: var(--primary-text); border-top-width: var(--w); } \
             c { border-top-width: 2px solid; } \
             d { border-inline-start-width: 0; border-inline-end-color: rgb(var(--x)); border-block-end-style: dotted; } \
             e { border-inline: 2px solid red; border-block: 1px dashed blue; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(
            decl(&sheet.rules[0], "border-top-width"),
            Some(&Value::BorderSide {
                side: 0,
                width: Some(CssLength::Px(2.0)),
                style: None,
                color: None,
            })
        );
        assert_eq!(
            decl(&sheet.rules[0], "border-top-color"),
            Some(&Value::BorderSide {
                side: 0,
                width: None,
                style: None,
                color: Some(Some((255, 0, 0, 1.0))),
            })
        );
        assert_eq!(
            decl(&sheet.rules[0], "border-bottom-style"),
            Some(&Value::BorderSide {
                side: 2,
                width: None,
                style: Some(BorderStyle::Dashed),
                color: None,
            })
        );
        assert!(matches!(
            decl(&sheet.rules[1], "border-top-color"),
            Some(Value::Var { name, .. }) if name == "--primary-text"
        ));
        assert!(matches!(
            decl(&sheet.rules[1], "border-top-width"),
            Some(Value::Var { name, .. }) if name == "--w"
        ));
        assert!(
            matches!(decl(&sheet.rules[2], "border-top-width"), Some(Value::Raw(_))),
            "a width longhand carrying a style is invalid and drops"
        );
        assert_eq!(
            decl(&sheet.rules[3], "border-inline-start-width"),
            Some(&Value::BorderLogicalSide {
                inline: true,
                start: true,
                width: Some(CssLength::Px(0.0)),
                style: None,
                color: None,
            })
        );
        assert!(matches!(
            decl(&sheet.rules[3], "border-inline-end-color"),
            Some(Value::ColorVar { name, .. }) if name == "--x"
        ));
        assert_eq!(
            decl(&sheet.rules[3], "border-block-end-style"),
            Some(&Value::BorderLogicalSide {
                inline: false,
                start: false,
                width: None,
                style: Some(BorderStyle::Dotted),
                color: None,
            })
        );
        // Axis shorthands expand to their two sides.
        assert_eq!(
            decl(&sheet.rules[4], "border-inline-start"),
            Some(&Value::BorderLogicalSide {
                inline: true,
                start: true,
                width: Some(CssLength::Px(2.0)),
                style: Some(BorderStyle::Solid),
                color: Some(Some((255, 0, 0, 1.0))),
            })
        );
        assert_eq!(
            decl(&sheet.rules[4], "border-inline-end"),
            Some(&Value::BorderLogicalSide {
                inline: true,
                start: false,
                width: Some(CssLength::Px(2.0)),
                style: Some(BorderStyle::Solid),
                color: Some(Some((255, 0, 0, 1.0))),
            })
        );
        assert_eq!(
            decl(&sheet.rules[4], "border-block-start"),
            Some(&Value::BorderLogicalSide {
                inline: false,
                start: true,
                width: Some(CssLength::Px(1.0)),
                style: Some(BorderStyle::Dashed),
                color: Some(Some((0, 0, 255, 1.0))),
            })
        );
    }

    #[test]
    fn record97_border_radius_corners_parse() {
        // Record 97: single-corner `border-radius` longhands —
        // physical and logical; a `var()` stays typed; `8px 8px`
        // takes the horizontal radius; `pt` converts to px.
        let sheet = Stylesheet::parse(
            "a { border-top-left-radius: 8px; border-start-start-radius: 4px; } \
             b { border-end-end-radius: var(--r); } \
             c { border-end-start-radius: 8px 8px; } \
             d { border-start-end-radius: 23.5pt; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(
            decl(&sheet.rules[0], "border-top-left-radius"),
            Some(&Value::BorderCorner(CssLength::Px(8.0)))
        );
        assert_eq!(
            decl(&sheet.rules[0], "border-start-start-radius"),
            Some(&Value::BorderCorner(CssLength::Px(4.0)))
        );
        assert!(matches!(
            decl(&sheet.rules[1], "border-end-end-radius"),
            Some(Value::Var { name, .. }) if name == "--r"
        ));
        assert_eq!(
            decl(&sheet.rules[2], "border-end-start-radius"),
            Some(&Value::BorderCorner(CssLength::Px(8.0)))
        );
        // 23.5pt = 23.5 * 96/72 px.
        assert!(
            matches!(
                decl(&sheet.rules[3], "border-start-end-radius"),
                Some(Value::BorderCorner(CssLength::Px(v))) if (*v - 31.333332).abs() < 0.01
            ),
            "23.5pt converts to px, got {:?}",
            decl(&sheet.rules[3], "border-start-end-radius")
        );
    }

    #[test]
    fn record97_color_var_parses() {
        // Record 97: `rgb(var(--name))` is a typed `ColorVar`,
        // not `Raw` — the var holds an `r, g, b` triplet.
        assert_eq!(
            parse_value("rgb(var(--web-always-white))"),
            Value::ColorVar {
                name: "--web-always-white".to_string(),
                alpha: 1.0,
                fallback: None,
            }
        );
        assert_eq!(
            parse_value("rgba(var(--x), 0.5)"),
            Value::ColorVar {
                name: "--x".to_string(),
                alpha: 0.5,
                fallback: None,
            }
        );
        assert_eq!(
            parse_value("rgba(var(--x))"),
            Value::ColorVar {
                name: "--x".to_string(),
                alpha: 1.0,
                fallback: None,
            }
        );
        assert_eq!(
            parse_value("rgb(var(--x), 0.25)"),
            Value::ColorVar {
                name: "--x".to_string(),
                alpha: 0.25,
                fallback: None,
            }
        );
        assert_eq!(
            parse_value("rgb(var(--x, 1, 2, 3))"),
            Value::ColorVar {
                name: "--x".to_string(),
                alpha: 1.0,
                fallback: Some("1, 2, 3".to_string()),
            }
        );
        // Plain rgb() is unchanged.
        assert_eq!(parse_value("rgb(1, 2, 3)"), Value::Color(1, 2, 3));
        assert_eq!(
            parse_value("rgba(1, 2, 3, 0.5)"),
            Value::ColorA(1, 2, 3, 0.5)
        );
        // Not a triplet var: a bare number inside rgb() is not a
        // var at all, and a non-var single arg is not a ColorVar.
        assert!(matches!(parse_value("rgb(255, 0, 0)"), Value::Color(..)));
        assert!(matches!(
            parse_value("rgb(var(--x, red))"),
            Value::Raw(_)
        ));
        // Display round-trips.
        assert_eq!(
            format!("{}", parse_value("rgb(var(--web-always-white))")),
            "rgb(var(--web-always-white))"
        );
    }

    #[test]
    fn record97_absolute_length_units_parse() {
        // Record 97: `pt` / `pc` / `in` / `cm` / `mm` / `q`
        // convert to px (1in = 96px).
        assert_eq!(parse_value("72pt"), Value::Length(96.0));
        assert_eq!(parse_value("1pc"), Value::Length(16.0));
        assert_eq!(parse_value("0.5in"), Value::Length(48.0));
        assert!((match parse_value("2.54cm") {
            Value::Length(v) => v,
            _ => -1.0,
        } - 96.0)
            .abs()
            < 0.01);
        assert!((match parse_value("25.4mm") {
            Value::Length(v) => v,
            _ => -1.0,
        } - 96.0)
            .abs()
            < 0.01);
        assert!((match parse_value("101.6q") {
            Value::Length(v) => v,
            _ => -1.0,
        } - 96.0)
            .abs()
            < 0.01);
    }

    #[test]
    fn grid_and_flex_properties_accepted() {
        let sheet = Stylesheet::parse(
            "div { display: grid; grid-template-columns: 1fr 2fr; grid-template-rows: auto; \
             gap: 10px; grid-column: 1 / 3; flex-direction: column; flex-wrap: wrap; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let rule = &sheet.rules[0];
        assert_eq!(decl(rule, "display"), Some(&Value::Keyword("grid".into())));
        assert!(decl(rule, "grid-template-columns").is_some());
        assert!(decl(rule, "grid-template-rows").is_some());
        assert_eq!(decl(rule, "gap"), Some(&Value::Length(10.0)));
        assert!(decl(rule, "grid-column").is_some());
        assert_eq!(
            decl(rule, "flex-direction"),
            Some(&Value::Keyword("column".into()))
        );
        assert_eq!(
            decl(rule, "flex-wrap"),
            Some(&Value::Keyword("wrap".into()))
        );
    }

    #[test]
    fn grid_auto_flow_property_known_and_value_shapes() {
        // Stage 10 Rec 5: the property is recognised (so `@supports
        // (grid-auto-flow: ...)` evaluates instead of failing
        // unknown), and its value shapes are the ones layout's
        // parser consumes: single keywords as `Keyword`, the
        // two-word forms as `Raw`.
        assert!(KNOWN_PROPERTIES.contains(&"grid-auto-flow"));
        assert!(KNOWN_PROPERTIES.contains(&"place-items"));
        assert!(KNOWN_PROPERTIES.contains(&"place-content"));
        assert!(KNOWN_PROPERTIES.contains(&"place-self"));
        assert_eq!(parse_value("column"), Value::Keyword("column".into()));
        assert_eq!(parse_value("dense"), Value::Keyword("dense".into()));
        assert_eq!(
            parse_value("row dense"),
            Value::Raw("row dense".into())
        );
        assert_eq!(
            parse_value("column dense"),
            Value::Raw("column dense".into())
        );
        assert_eq!(
            SupportsCondition::parse("(grid-auto-flow: column)").eval(),
            Some(true)
        );
    }

    // ---- error-recovery granularity ----

    #[test]
    fn error_recovery_granularity() {
        // Bad declaration: only that declaration is dropped.
        let sheet = Stylesheet::parse("p { color: red; bogus:; width: 10px; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.rules[0].declarations.len(), 2);
        assert_eq!(sheet.errors.len(), 1);

        // Missing semicolon merges two declarations: both are lost,
        // the rest of the rule survives.
        let sheet = Stylesheet::parse("p { color: red width: 10px; height: 5px; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(
            decl(&sheet.rules[0], "color"),
            None,
            "merged declaration must be dropped"
        );
        assert_eq!(
            decl(&sheet.rules[0], "height"),
            Some(&Value::Length(5.0))
        );
        assert_eq!(sheet.errors.len(), 1);

        // Bad selector: the whole rule is dropped, other rules survive.
        let sheet = Stylesheet::parse("div > > p { color: red; } p { color: blue; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.errors.len(), 1);

        // Unknown at-rule (statement and block): skipped, rest survives.
        let sheet = Stylesheet::parse(
            "@foo bar; p { color: red; } @bar { div { width: 1px; } } p { color: blue; }",
        );
        assert_eq!(sheet.rules.len(), 2);
        assert_eq!(sheet.errors.len(), 2);

        // Unclosed block: closed at EOF, the rule is still kept.
        let sheet = Stylesheet::parse("p { color: red; ");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(
            decl(&sheet.rules[0], "color"),
            Some(&Value::Color(255, 0, 0))
        );
        assert_eq!(sheet.errors.len(), 1);

        // @container is parsed-and-skipped with correct brace matching.
        let sheet = Stylesheet::parse(
            "@container (min-width: 400px) { p { color: red; } } p { color: blue; }",
        );
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.errors.len(), 1);
        assert_eq!(
            decl(&sheet.rules[0], "color"),
            Some(&Value::Color(0, 0, 255))
        );
    }

    #[test]
    fn pseudo_class_index_covers_hover_active_focus_and_reach() {
        // A plain rule mentions nothing; a bare `:hover` reaches
        // nothing beyond its element; a descendant combinator after
        // the pseudo reaches descendants; `+`/`~` reach siblings.
        let sheet = Stylesheet::parse(
            "p { color: red; } \
             a:hover { color: blue; } \
             div:hover span { color: green; } \
             div:hover + p { color: yellow; } \
             button:active { color: pink; } \
             input:focus { color: orange; } \
             form:focus-within { color: purple; } \
             div:has(a:hover) { color: grey; }",
        );
        let index = &sheet.pseudo_class_index;
        assert_eq!(index.hover, vec![1, 2, 3]);
        assert_eq!(index.active, vec![4]);
        assert_eq!(index.focus, vec![5, 6]);
        assert!(index.hover_reach.descendants); // `div:hover span`
        assert!(index.hover_reach.siblings); // `div:hover + p`
        assert!(!index.hover_reach.ancestors);
        assert!(!index.active_reach.descendants && !index.active_reach.siblings);
        assert!(index.focus_reach.ancestors); // `:focus-within`
        // The `:hover` inside `div:has(a:hover)` is not in the
        // outer hover index: argument pseudos reach only via
        // their anchor, so they live in the `has` inventory.
        assert!(!index.hover.contains(&7));
        assert!(index.has.could_affect(&HasArgFeature::type_selector("a")));
    }

    #[test]
    fn pseudo_class_index_reaches_through_is_not_and_ignores_plain_combinators() {
        // A combinator BEFORE the pseudo does not reach: hovering
        // the `b` in `div b:hover` restyles only `b` itself.
        // `:is()`/`:not()` arguments count; a combinator after the
        // argument's pseudo still reaches.
        let sheet = Stylesheet::parse(
            "div b:hover { color: red; } \
             a:is(span:hover) { color: blue; } \
             a:not(:hover) { color: green; } \
             div:is(span:hover b) { color: yellow; }",
        );
        let index = &sheet.pseudo_class_index;
        assert_eq!(index.hover, vec![0, 1, 2, 3]);
        // Only the last rule reaches: its `:hover` sits before a
        // descendant combinator inside the `:is()` argument.
        assert!(index.hover_reach.descendants);
        assert!(!index.hover_reach.siblings);
    }

    #[test]
    fn pseudo_class_index_rebuilds_after_hand_pushed_rules() {
        let mut sheet = Stylesheet::parse("p { color: red; }");
        assert!(sheet.pseudo_class_index.hover.is_empty());
        let mut pushed = Stylesheet::parse("a:hover { color: blue; }");
        sheet.rules.append(&mut pushed.rules);
        // Stale until rebuilt: the index still says no hover rule.
        assert!(sheet.pseudo_class_index.hover.is_empty());
        sheet.rebuild_pseudo_class_index();
        assert_eq!(sheet.pseudo_class_index.hover, vec![1]);
    }

    // ---- Stage 10 Rec 4: `:has()` parse-time invalidation bookkeeping ----

    #[test]
    fn has_index_records_argument_selectors() {
        let sheet = Stylesheet::parse(
            "div:has(> img) { color: red; } \
             li:has(.active) { color: blue; } \
             body:has(div) { color: green; } \
             p { color: black; } \
             a:has(img, .thumb) { color: yellow; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let index = &sheet.pseudo_class_index.has;
        // Only the four `:has()` rules are indexed; the plain `p`
        // rule (3) is not.
        assert_eq!(
            index.rules.iter().map(|e| e.rule).collect::<Vec<_>>(),
            vec![0, 1, 2, 4]
        );
        assert!(!index.is_empty());
        // Anchors are ancestors of the changed element.
        assert!(sheet.pseudo_class_index.has_reach.ancestors);
        assert!(!sheet.pseudo_class_index.has_reach.descendants);
        assert!(!sheet.pseudo_class_index.has_reach.siblings);

        // `div:has(> img)`: one argument, anchored child, the
        // parser's implied `*` subject is NOT counted as universal.
        let r0 = &index.rules[0];
        assert_eq!(r0.args.len(), 1);
        assert_eq!(r0.args[0].selector, 0);
        assert_eq!(r0.args[0].argument, 0);
        assert!(r0.args[0].anchored);
        assert!(!r0.args[0].broad());
        assert_eq!(r0.args[0].combinators, vec![Combinator::Child]);
        assert!(r0.args[0].inventory.types.contains("img"));
        assert!(!r0.args[0].inventory.has_universal);
        assert!(!r0.is_broad());

        // `li:has(.active)`: implicit descendant — broad.
        let r1 = &index.rules[1];
        assert_eq!(r1.args.len(), 1);
        assert!(!r1.args[0].anchored);
        assert!(r1.args[0].broad());
        assert!(r1.args[0].combinators.is_empty());
        assert!(r1.args[0].inventory.classes.contains("active"));
        assert!(r1.is_broad());

        // `body:has(div)`: broad un-anchored argument.
        let r2 = &index.rules[2];
        assert!(r2.is_broad());
        assert!(r2.args[0].inventory.types.contains("div"));

        // `a:has(img, .thumb)`: two arguments, located by index.
        let r4 = &index.rules[3];
        assert_eq!(r4.args.len(), 2);
        assert_eq!(r4.args[0].argument, 0);
        assert!(r4.args[0].inventory.types.contains("img"));
        assert_eq!(r4.args[1].argument, 1);
        assert!(r4.args[1].inventory.classes.contains("thumb"));

        // The union covers every argument's selectors.
        assert!(index.all.types.contains("img"));
        assert!(index.all.types.contains("div"));
        assert!(index.all.classes.contains("active"));
        assert!(index.all.classes.contains("thumb"));
    }

    #[test]
    fn has_query_matches_only_mentioned_features() {
        let sheet = Stylesheet::parse(
            "div:has(> img) { color: red; } \
             li:has(.active) { color: blue; } \
             body:has(div) { color: green; } \
             a:has(img, .thumb) { color: yellow; } \
             section:has([href]) { color: pink; } \
             nav:has(a:hover) { color: orange; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let index = &sheet.pseudo_class_index.has;
        let img = HasArgFeature::type_selector("img");
        let div = HasArgFeature::type_selector("div");
        let span = HasArgFeature::type_selector("span");
        let active = HasArgFeature::class("active");
        let thumb = HasArgFeature::class("thumb");
        let missing = HasArgFeature::class("missing");
        let href = HasArgFeature::attribute("href");
        let hover = HasArgFeature::pseudo_class("hover");
        let focus = HasArgFeature::pseudo_class("focus");

        assert!(index.could_affect(&img));
        assert!(index.could_affect(&div));
        assert!(index.could_affect(&active));
        assert!(index.could_affect(&thumb));
        assert!(index.could_affect(&href));
        // A `:hover` inside a `:has()` argument is inventoried
        // (it can change the anchor later), even though the
        // `:hover` index itself skips `:has()` rules.
        assert!(index.could_affect(&hover));
        assert!(!sheet.pseudo_class_index.hover.contains(&5));

        assert!(!index.could_affect(&span));
        assert!(!index.could_affect(&missing));
        assert!(!index.could_affect(&focus));
        assert!(!index.could_affect(&HasArgFeature::id("main")));

        assert!(index.could_affect_any(&[span.clone(), active.clone()]));
        assert!(!index.could_affect_any(&[span.clone(), missing.clone()]));
        assert!(!index.could_affect_any(&[]));

        // Candidate rules are the rules whose arguments mention
        // the feature, in rule order.
        assert_eq!(index.candidate_rules(&img), vec![0, 3]);
        assert_eq!(index.candidate_rules(&active), vec![1]);
        assert_eq!(index.candidate_rules(&div), vec![2]);
        assert_eq!(index.candidate_rules(&href), vec![4]);
        assert_eq!(index.candidate_rules(&hover), vec![5]);
        assert!(index.candidate_rules(&span).is_empty());
    }

    #[test]
    fn has_index_folds_nested_has_and_logical_args() {
        let sheet = Stylesheet::parse(
            "div:has(:is(.a, #b)) { color: red; } \
             div:has(span:has(img)) { color: blue; } \
             div:has(> *) { color: green; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let index = &sheet.pseudo_class_index.has;
        // `:is()` arguments count: the class and id are features.
        let r0 = &index.rules[0];
        assert!(r0.args[0].inventory.classes.contains("a"));
        assert!(r0.args[0].inventory.ids.contains("b"));
        assert!(index.could_affect(&HasArgFeature::id("b")));
        // Nested `:has()` folds into the enclosing inventory and
        // is flagged, so the gate sees the inner selectors too.
        let r1 = &index.rules[1];
        assert!(r1.args[0].inventory.has_nested_has);
        assert!(r1.args[0].inventory.types.contains("span"));
        assert!(r1.args[0].inventory.types.contains("img"));
        assert!(index.could_affect(&HasArgFeature::type_selector("img")));
        // A real `*` (here the child of the implied subject) is
        // universal: any feature may affect that rule.
        let r2 = &index.rules[2];
        assert!(r2.args[0].inventory.has_universal);
        assert!(index.could_affect(&HasArgFeature::type_selector("anything")));
        assert_eq!(
            index.candidate_rules(&HasArgFeature::type_selector("anything")),
            vec![2]
        );
    }

    #[test]
    fn has_index_rebuilds_after_hand_pushed_rules() {
        let mut sheet = Stylesheet::parse("p { color: red; }");
        assert!(sheet.pseudo_class_index.has.is_empty());
        let mut pushed = Stylesheet::parse("div:has(> img) { color: blue; }");
        sheet.rules.append(&mut pushed.rules);
        // Stale until rebuilt: the index still says no `:has()`.
        assert!(sheet.pseudo_class_index.has.is_empty());
        sheet.rebuild_pseudo_class_index();
        assert_eq!(sheet.pseudo_class_index.has.rules.len(), 1);
        assert!(sheet.pseudo_class_index.has.could_affect(
            &HasArgFeature::type_selector("img")
        ));
        assert!(!sheet.pseudo_class_index.has.could_affect(
            &HasArgFeature::type_selector("span")
        ));
    }

    #[test]
    fn has_anchor_recheck_returns_candidate_rules() {
        // Record 104: the anchor re-check is implemented — the
        // gate and the candidate rules agree, and `recheck_anchors`
        // returns exactly the rules whose arguments mention the
        // changed feature (the compound-only `Selector::matches`
        // helper still returns false for `:has()` selectors — it
        // cannot see the DOM around the element; real matching
        // lives in layout's `selector_matches`).
        let sheet = Stylesheet::parse(
            "div:has(> img) { color: red; } \
             li:has(.active) { color: blue; } \
             body:has(div) { color: green; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        for rule in &sheet.rules {
            for sel in &rule.selectors {
                assert!(sel.has_unimplemented);
                assert!(!sel.matches("div", None, &[]));
                assert!(!sel.matches("li", None, &["active"]));
            }
        }
        let index = &sheet.pseudo_class_index.has;
        // The gate passes for a mentioned feature ...
        let img = HasArgFeature::type_selector("img");
        assert!(index.could_affect(&img));
        assert_eq!(index.candidate_rules(&img), vec![0]);
        // ... and the re-check returns exactly those rules.
        assert_eq!(index.recheck_anchors(&[img]), vec![0]);
        assert_eq!(
            index.recheck_anchors(&[HasArgFeature::class("active")]),
            vec![1]
        );
        assert_eq!(
            index.recheck_anchors(&[HasArgFeature::type_selector("div")]),
            vec![2]
        );
        assert!(index
            .recheck_anchors(&[HasArgFeature::type_selector("span")])
            .is_empty());
        // And a sheet with no `:has()` at all gates everything off.
        let plain = Stylesheet::parse("p { color: red; }");
        assert!(plain.pseudo_class_index.has.is_empty());
        assert!(!plain
            .pseudo_class_index
            .has
            .could_affect(&HasArgFeature::type_selector("img")));
    }

    // `:has()` matching itself lives in pluto-layout
    // (`selector_matches` / `match_has_arg`, record 104, tested
    // there against a real DOM: descendant, child, `+`, `~`,
    // non-match, nested). This crate has no DOM, so the tests
    // below pin the in-crate contract layout relies on: the
    // stored relative-selector shapes, selector lists, nesting,
    // specificity, serialisation, and honest rejection of the
    // shapes that must never match silently-wrong.

    fn has_args(sel: &Selector) -> &[Selector] {
        for compound in &sel.compounds {
            for part in &compound.parts {
                if let SimpleSelector::PseudoClass(PseudoClass::Has(args)) = part {
                    return args;
                }
            }
        }
        panic!("no :has() in {}", sel.to_css());
    }

    #[test]
    fn has_relative_selector_shapes_are_stored_for_layout() {
        // Descendant (default): no leading combinator stored.
        let sel = &parse_selectors("div:has(img)")[0];
        let args = has_args(sel);
        assert_eq!(args.len(), 1);
        assert_eq!(args[0].compounds.len(), 1);
        assert!(args[0].combinators.is_empty());
        assert!(sel.has_unimplemented);

        // Child / next-sibling / subsequent-sibling: leading
        // combinator stored against the implied universal subject
        // layout anchors at the :has() element.
        for (css, comb) in [
            ("div:has(> img)", Combinator::Child),
            ("div:has(+ img)", Combinator::NextSibling),
            ("div:has(~ img)", Combinator::SubsequentSibling),
        ] {
            let sel = &parse_selectors(css)[0];
            let args = has_args(sel);
            assert_eq!(args[0].compounds.len(), 2, "{css}");
            assert_eq!(
                args[0].compounds[0].parts,
                vec![SimpleSelector::Universal],
                "{css}"
            );
            assert_eq!(args[0].combinators, vec![comb], "{css}");
        }

        // Selector list: every entry kept, mixed relations.
        let sel = &parse_selectors("div:has(> img, .active, + p)")[0];
        assert_eq!(has_args(sel).len(), 3);

        // Complex argument: combinators after the first compound
        // are the author's own.
        let sel = &parse_selectors("div:has(> ul li.active)")[0];
        assert_eq!(
            has_args(sel)[0].combinators,
            vec![Combinator::Child, Combinator::Descendant]
        );

        // Nested in a compound with other parts.
        let sel = &parse_selectors("div.card#main:has(> img):hover")[0];
        assert_eq!(sel.compounds[0].parts.len(), 5);
        assert!(sel.has_unimplemented);
    }

    #[test]
    fn has_nested_in_not_is_where_is_flagged() {
        // The parser allows :has() inside :not()/:is()/:where()
        // (real browsers do too), and the flag must say so —
        // previously only top-level compounds were scanned, so
        // these claimed "no :has() here".
        for css in [
            "div:not(:has(img))",
            "div:is(:has(> img))",
            "div:where(:has(img))",
            "div:not(.a, :has(img))",
        ] {
            let sels = parse_selectors(css);
            assert_eq!(sels.len(), 1, "{css}");
            assert!(sels[0].has_unimplemented, "{css}");
            // The compound-only helper still cannot decide it.
            assert!(!sels[0].matches("div", None, &[]), "{css}");
        }
        // And a plain selector is not flagged.
        assert!(!parse_selectors("div:not(.a)")[0].has_unimplemented);
    }

    #[test]
    fn has_specificity_is_max_of_arguments() {
        // Verified, not assumed: :has() contributes the max
        // specificity of its arguments; the implied universal
        // subject of a leading combinator contributes nothing.
        assert_eq!(parse_selectors("div:has(img)")[0].specificity(), (0, 0, 2));
        assert_eq!(
            parse_selectors("div:has(> img)")[0].specificity(),
            (0, 0, 2)
        );
        assert_eq!(
            parse_selectors(":has(.a, #b, img)")[0].specificity(),
            (1, 0, 0)
        );
        assert_eq!(
            parse_selectors("div:has(> #hero)")[0].specificity(),
            (1, 0, 1)
        );
        assert_eq!(
            parse_selectors("div:not(:has(img))")[0].specificity(),
            (0, 0, 2)
        );
        assert_eq!(
            parse_selectors("div:is(:has(.a))")[0].specificity(),
            (0, 1, 1)
        );
    }

    #[test]
    fn has_serialises_as_written_and_round_trips() {
        for css in [
            "div:has(img)",
            "div:has(> img)",
            "div:has(+ p)",
            "div:has(~ p)",
            "div:has(> img, .active)",
            "li:has(.active)",
            "div:not(:has(img))",
        ] {
            let sel = &parse_selectors(css)[0];
            assert_eq!(sel.to_css(), css, "serialisation of {css}");
            // And the serialised form parses back to the same
            // selector (no `* >` leak changing the meaning).
            assert_eq!(&parse_selectors(&sel.to_css())[0], sel, "{css}");
        }
    }

    #[test]
    fn has_invalid_arguments_never_match_silently_wrong() {
        // Forgiving list: the bad entry is dropped, the good one
        // kept — the rule still means what the author wrote.
        let sel = &parse_selectors("div:has(> img, ???)")[0];
        assert_eq!(has_args(sel).len(), 1);

        // Pseudo-element argument: invalid inside :has(); dropped
        // rather than matching the bare element. Alone, it
        // invalidates the whole selector.
        let sel = &parse_selectors("div:has(p::before, img)")[0];
        assert_eq!(has_args(sel).len(), 1);
        assert!(parse_selectors("div:has(p::before)").is_empty());
        assert!(parse_selectors("div:is(p::before)").is_empty());
        assert!(parse_selectors("div:not(p::before)").is_empty());

        // Empty / combinator-only arguments are invalid.
        assert!(parse_selectors("div:has()").is_empty());
        assert!(parse_selectors("div:has(>)").is_empty());

        // Leading combinators are relative selectors ONLY in
        // :has(). In :is()/:not()/:where() they are invalid and
        // must not be rewritten to `* > p` (which matched any p
        // with a parent). Forgiving: a valid sibling entry is
        // still kept.
        assert!(parse_selectors("div:is(> p)").is_empty());
        assert!(parse_selectors("div:not(+ p)").is_empty());
        assert!(parse_selectors("div:where(~ p)").is_empty());
        let sel = &parse_selectors("div:is(> p, .a)")[0];
        assert_eq!(sel.to_css(), "div:is(.a)");
    }

    // Record 104: `color-mix()` parsing + mix math.

    #[test]
    fn color_mix_parses_srgb_and_defaults() {
        // 50/50 red+blue in srgb, percentages default.
        let v = parse_value("color-mix(in srgb, red, blue)");
        match &v {
            Value::ColorMix {
                space,
                hue,
                c1,
                p1,
                c2,
                p2,
            } => {
                assert_eq!(*space, ColorMixSpace::Srgb);
                assert_eq!(*hue, HueMethod::Shorter);
                assert_eq!(**c1, Value::Color(255, 0, 0));
                assert_eq!(**c2, Value::Color(0, 0, 255));
                assert_eq!(*p1, None);
                assert_eq!(*p2, None);
            }
            other => panic!("expected ColorMix, got {other:?}"),
        }
        // The Facebook form: var + percentage + transparent.
        let v = parse_value(
            "color-mix(in srgb, var(--surface-background) 24%, transparent)",
        );
        match &v {
            Value::ColorMix { c1, p1, c2, p2, .. } => {
                assert!(matches!(**c1, Value::Var { .. }));
                assert_eq!(*p1, Some(0.24));
                assert_eq!(**c2, Value::Keyword("transparent".to_string()));
                assert_eq!(*p2, None);
            }
            other => panic!("expected ColorMix, got {other:?}"),
        }
        // Hue method + hsl/hwb spaces parse.
        assert!(matches!(
            parse_value("color-mix(in hsl longer hue, red, blue)"),
            Value::ColorMix {
                space: ColorMixSpace::Hsl,
                hue: HueMethod::Longer,
                ..
            }
        ));
        assert!(matches!(
            parse_value("color-mix(in hwb, red 30%, blue 70%)"),
            Value::ColorMix {
                space: ColorMixSpace::Hwb,
                ..
            }
        ));
        assert!(matches!(
            parse_value("color-mix(in srgb-linear, black, white)"),
            Value::ColorMix {
                space: ColorMixSpace::SrgbLinear,
                ..
            }
        ));
    }

    #[test]
    fn color_mix_math_srgb_and_alpha() {
        // 50/50 red + blue = purple (128, 0, 128).
        let (r, g, b, a) = mix_colors(
            ColorMixSpace::Srgb,
            HueMethod::Shorter,
            (1.0, 0.0, 0.0, 1.0),
            (0.0, 0.0, 1.0, 1.0),
            0.5,
            0.5,
        );
        assert_eq!((r, g, b), (128, 0, 128));
        assert!((a - 1.0).abs() < 1e-6);
        // The Facebook tint: 24% white over transparent is 24%
        // white (premultiplied alpha: the color stays white, the
        // alpha is 0.24).
        let (r, g, b, a) = mix_colors(
            ColorMixSpace::Srgb,
            HueMethod::Shorter,
            (1.0, 1.0, 1.0, 1.0),
            (0.0, 0.0, 0.0, 0.0),
            0.24,
            0.76,
        );
        assert_eq!((r, g, b), (255, 255, 255));
        assert!((a - 0.24).abs() < 1e-6);
        // Percentages normalize: 25% + 25% = 50/50.
        assert_eq!(
            normalize_mix_percentages(Some(0.25), Some(0.25)),
            (0.5, 0.5)
        );
        assert_eq!(normalize_mix_percentages(None, None), (0.5, 0.5));
        assert_eq!(
            normalize_mix_percentages(Some(0.75), None),
            (0.75, 0.25)
        );
        // Both zero -> transparent black.
        assert_eq!(
            mix_colors(
                ColorMixSpace::Srgb,
                HueMethod::Shorter,
                (1.0, 0.0, 0.0, 1.0),
                (0.0, 0.0, 1.0, 1.0),
                0.0,
                0.0
            ),
            (0, 0, 0, 0.0)
        );
    }

    #[test]
    fn color_mix_math_hsl_hwb_and_linear() {
        // hsl: red (0 deg) + blue (240 deg), shorter arc goes
        // through magenta (300 deg).
        let (r, g, b, _) = mix_colors(
            ColorMixSpace::Hsl,
            HueMethod::Shorter,
            (1.0, 0.0, 0.0, 1.0),
            (0.0, 0.0, 1.0, 1.0),
            0.5,
            0.5,
        );
        assert_eq!((r, g, b), (255, 0, 255));
        // hwb: red + white 50/50 is light red.
        let (r, g, b, _) = mix_colors(
            ColorMixSpace::Hwb,
            HueMethod::Shorter,
            (1.0, 0.0, 0.0, 1.0),
            (1.0, 1.0, 1.0, 1.0),
            0.5,
            0.5,
        );
        assert_eq!((r, g, b), (255, 128, 128));
        // srgb-linear: black + white 50/50 is lighter than
        // mid-grey in sRGB (linear 0.5 -> sRGB ~0.735).
        let (r, g, b, _) = mix_colors(
            ColorMixSpace::SrgbLinear,
            HueMethod::Shorter,
            (0.0, 0.0, 0.0, 1.0),
            (1.0, 1.0, 1.0, 1.0),
            0.5,
            0.5,
        );
        assert!((r as i32 - 188).abs() <= 1, "r={r}");
        assert_eq!((g, b), (r, r));
    }

    #[test]
    fn color_mix_invalid_forms_fall_back_to_raw() {
        // Unsupported space, wrong arity, non-color part, extra part.
        assert!(matches!(
            parse_value("color-mix(in lab, red, blue)"),
            Value::Raw(_)
        ));
        assert!(matches!(
            parse_value("color-mix(in srgb, red)"),
            Value::Raw(_)
        ));
        assert!(matches!(
            parse_value("color-mix(in srgb, nonsense-color, blue)"),
            Value::Raw(_)
        ));
        assert!(matches!(
            parse_value("color-mix(in srgb, red 30%, blue 40%, green)"),
            Value::Raw(_)
        ));
    }

    // Record 114: color-mix() inside gradients and box-shadow,
    // system colors.

    #[test]
    fn record114_color_mix_in_linear_gradient_stops() {
        let v = parse_value(
            "linear-gradient(to right, color-mix(in srgb, red, blue), green)",
        );
        match &v {
            Value::Gradient(g) => {
                assert_eq!(g.stops.len(), 2);
                assert!(matches!(g.stops[0].color, Value::ColorMix { .. }));
                assert_eq!(g.stops[1].color, Value::Color(0, 128, 0));
                assert!((g.stops[0].offset - 0.0).abs() < 1e-6);
                assert!((g.stops[1].offset - 1.0).abs() < 1e-6);
            }
            other => panic!("expected Gradient, got {other:?}"),
        }
        // A var-based mix in a stop parses, and a stop with an
        // explicit position keeps it.
        let v = parse_value(
            "linear-gradient(90deg, color-mix(in srgb, var(--brand) 30%, white) 0%, blue 100%)",
        );
        match &v {
            Value::Gradient(g) => {
                assert_eq!(g.stops.len(), 2);
                assert!(matches!(g.stops[0].color, Value::ColorMix { .. }));
                assert!((g.stops[1].offset - 1.0).abs() < 1e-6);
            }
            other => panic!("expected Gradient, got {other:?}"),
        }
    }

    #[test]
    fn record114_color_mix_in_radial_gradient_and_currentcolor_stop() {
        let v = parse_value(
            "radial-gradient(circle, color-mix(in srgb, red 25%, blue), currentcolor)",
        );
        match &v {
            Value::Gradient(g) => {
                assert!(matches!(g.kind, GradientKind::Radial { .. }));
                assert_eq!(g.stops.len(), 2);
                assert!(matches!(g.stops[0].color, Value::ColorMix { .. }));
                assert!(matches!(
                    g.stops[1].color,
                    Value::Keyword(ref k) if k.eq_ignore_ascii_case("currentcolor")
                ));
            }
            other => panic!("expected Gradient, got {other:?}"),
        }
    }

    #[test]
    fn record114_rgb_with_spaces_and_invalid_mix_in_gradient() {
        // Bonus from the paren-aware stop split: rgb() with
        // spaces no longer breaks the whole gradient.
        let v = parse_value("linear-gradient(to right, rgb(255, 0, 0), blue)");
        match &v {
            Value::Gradient(g) => {
                assert_eq!(g.stops.len(), 2);
                assert_eq!(g.stops[0].color, Value::Color(255, 0, 0));
            }
            other => panic!("expected Gradient, got {other:?}"),
        }
        // An invalid mix in a stop fails the whole gradient.
        assert!(matches!(
            parse_value("linear-gradient(to right, color-mix(in lab, red, blue), green)"),
            Value::Raw(_)
        ));
        // conic-gradient() has no plumbing yet — Raw, documented.
        assert!(matches!(
            parse_value("conic-gradient(red, blue)"),
            Value::Raw(_)
        ));
    }

    #[test]
    fn record114_color_mix_in_box_shadow() {
        let sheet = Stylesheet::parse(
            "div { box-shadow: 2px 2px 4px color-mix(in srgb, red, blue); }",
        );
        match decl(&sheet.rules[0], "box-shadow") {
            Some(Value::BoxShadow(shadows)) => {
                assert_eq!(shadows.len(), 1);
                assert!(matches!(shadows[0].color, Some(Value::ColorMix { .. })));
            }
            other => panic!("expected BoxShadow, got {other:?}"),
        }
        // Var-based mix in a shadow color parses.
        let sheet = Stylesheet::parse(
            "div { box-shadow: 0 0 8px color-mix(in srgb, var(--brand) 40%, transparent); }",
        );
        assert!(matches!(
            decl(&sheet.rules[0], "box-shadow"),
            Some(Value::BoxShadow(shadows))
                if matches!(shadows[0].color, Some(Value::ColorMix { .. }))
        ));
        // An invalid mix fails the whole shadow (Raw fallback).
        let bad = Stylesheet::parse(
            "div { box-shadow: 2px 2px color-mix(in lab, red, blue); }",
        );
        assert!(matches!(
            decl(&bad.rules[0], "box-shadow"),
            Some(Value::Raw(_))
        ));
        // A plain color still parses to a concrete color.
        let plain = Stylesheet::parse("div { box-shadow: 2px 2px 4px red; }");
        assert!(matches!(
            decl(&plain.rules[0], "box-shadow"),
            Some(Value::BoxShadow(shadows))
                if shadows[0].color == Some(Value::Color(255, 0, 0))
        ));
    }

    #[test]
    fn record114_system_colors_parse_and_map() {
        assert_eq!(
            parse_value("Canvas"),
            Value::SystemColor(SystemColor::Canvas)
        );
        assert_eq!(
            parse_value("canvastext"),
            Value::SystemColor(SystemColor::CanvasText)
        );
        assert_eq!(
            parse_value("ButtonFace"),
            Value::SystemColor(SystemColor::ButtonFace)
        );
        // Dark theme: Pluto's shell palette.
        assert_eq!(
            system_color_rgb(SystemColor::Canvas, Theme::Dark),
            (0x2E, 0x2E, 0x2E)
        );
        assert_eq!(
            system_color_rgb(SystemColor::CanvasText, Theme::Dark),
            (0xFF, 0xFF, 0xFF)
        );
        assert_eq!(
            system_color_rgb(SystemColor::LinkText, Theme::Dark),
            (0x3E, 0x88, 0xFF)
        );
        assert_eq!(
            system_color_rgb(SystemColor::VisitedText, Theme::Dark),
            (0xCF, 0x7D, 0xFF)
        );
        // Light theme: the classic web palette.
        assert_eq!(
            system_color_rgb(SystemColor::Canvas, Theme::Light),
            (0xFF, 0xFF, 0xFF)
        );
        assert_eq!(
            system_color_rgb(SystemColor::CanvasText, Theme::Light),
            (0x00, 0x00, 0x00)
        );
        assert_eq!(
            system_color_rgb(SystemColor::LinkText, Theme::Light),
            (0x00, 0x00, 0xEE)
        );
        // Deprecated system colors are NOT recognised (spec).
        assert!(matches!(parse_value("Menu"), Value::Keyword(_)));
        assert!(matches!(parse_value("Window"), Value::Keyword(_)));
    }

    #[test]
    fn record114_currentcolor_inside_color_mix_parses() {
        assert!(matches!(
            parse_value("color-mix(in srgb, currentcolor, blue)"),
            Value::ColorMix { .. }
        ));
        assert!(mentions_currentcolor(&parse_value(
            "color-mix(in srgb, currentcolor, blue)"
        )));
        assert!(!mentions_currentcolor(&parse_value(
            "color-mix(in srgb, red, blue)"
        )));
        // resolve_color_with_current mixes against the given color.
        let v = parse_value("color-mix(in srgb, currentcolor, blue)");
        assert_eq!(
            resolve_color_with_current(&v, (255, 0, 0)),
            Some((128, 0, 128, 1.0))
        );
    }

    // Stage 11 Rec 3: background-image parsing + URL collection.

    #[test]
    fn background_image_url_value_parses() {
        assert_eq!(
            parse_value("url(bg.png)"),
            Value::Url("bg.png".to_string())
        );
        assert_eq!(
            parse_value("url(\"quoted.png\")"),
            Value::Url("quoted.png".to_string())
        );
        assert_eq!(
            parse_value("URL('UP.PNG')"),
            Value::Url("UP.PNG".to_string())
        );
        assert_eq!(parse_value("none"), Value::Keyword("none".to_string()));
        assert_eq!(
            parse_value("url(  spaced.png  )"),
            Value::Url("spaced.png".to_string())
        );
    }

    #[test]
    fn extract_css_urls_finds_shorthand_urls() {
        assert_eq!(
            extract_css_urls("url(a.png) no-repeat center"),
            vec!["a.png".to_string()]
        );
        assert_eq!(
            extract_css_urls("url(a.png), url(b.png)"),
            vec!["a.png".to_string(), "b.png".to_string()]
        );
        assert!(extract_css_urls("red").is_empty());
        assert!(extract_css_urls("none").is_empty());
    }

    /// Record 123: the raw-value URL rewriter — relative URLs are
    /// resolved, absolute / data: / fragment-only references pass
    /// through, quoting is preserved, and `url(` inside a quoted
    /// string is not a reference.
    #[test]
    fn record123_rewrite_css_urls_resolves_relative_keeps_the_rest() {
        // A fake resolver in the shape of `resolve_url`: relative
        // joins the sheet dir, everything else passes through.
        let resolve = |u: &str| {
            if u.contains("://") || u.starts_with("data:") || u.starts_with('#') {
                u.to_string()
            } else {
                format!("https://example.com/css/{u}")
            }
        };
        assert_eq!(
            rewrite_css_urls("url(images/bg.png) no-repeat", &resolve),
            "url(https://example.com/css/images/bg.png) no-repeat"
        );
        assert_eq!(
            rewrite_css_urls("url('a.png'), url(\"b.png\")", &resolve),
            "url('https://example.com/css/a.png'), url(\"https://example.com/css/b.png\")"
        );
        assert_eq!(
            rewrite_css_urls("url(  spaced.png  )", &resolve),
            "url(  https://example.com/css/spaced.png  )"
        );
        assert_eq!(
            rewrite_css_urls("url(https://cdn.example/x.png)", &resolve),
            "url(https://cdn.example/x.png)"
        );
        assert_eq!(
            rewrite_css_urls("url(data:image/png;base64,AAAA)", &resolve),
            "url(data:image/png;base64,AAAA)"
        );
        assert_eq!(
            rewrite_css_urls("url(#grad)", &resolve),
            "url(#grad)",
            "fragment-only references name same-document targets"
        );
        assert_eq!(rewrite_css_urls("url()", &resolve), "url()");
        assert_eq!(
            rewrite_css_urls("content: \"url(not-a-ref.png)\"", &resolve),
            "content: \"url(not-a-ref.png)\"",
            "url( inside a quoted string is not a reference"
        );
        assert_eq!(
            rewrite_css_urls("URL(BIG.PNG)", &resolve),
            "URL(https://example.com/css/BIG.PNG)",
            "url( matches case-insensitively"
        );
    }

    /// Record 123: `Stylesheet::resolve_urls` rewrites rule
    /// declarations, `@font-face` sources, and keyframe steps —
    /// and leaves fragment-only references alone.
    #[test]
    fn record123_stylesheet_resolve_urls_rewrites_rules_faces_keyframes() {
        let resolve = |u: &str| {
            if u.contains("://") || u.starts_with("data:") || u.starts_with('#') {
                u.to_string()
            } else {
                format!("https://example.com/css/{u}")
            }
        };
        let mut sheet = Stylesheet::parse(
            "div { background-image: url(images/bg.png); } \
             svg { fill: url(#grad); } \
             @font-face { font-family: 'F'; src: url(fonts/f.woff2) format('woff2'); } \
             @keyframes slide { from { background-image: url(start.png); } to { background-image: url(end.png); } }",
        );
        sheet.resolve_urls(&resolve);
        let urls = sheet.background_image_urls();
        assert_eq!(
            urls,
            vec!["https://example.com/css/images/bg.png".to_string()],
            "only the div's background-image is collected, sheet-relative: {urls:?}"
        );
        // The SVG fill keeps its fragment reference.
        let fill = sheet
            .rules
            .iter()
            .find(|r| r.selectors.iter().any(|s| s.to_css() == "svg"))
            .expect("svg rule survives")
            .declarations
            .iter()
            .find(|d| d.property == "fill")
            .expect("fill declaration survives");
        assert_eq!(fill.value, Value::Url("#grad".to_string()));
        let face = sheet.font_faces.first().expect("font face survives");
        assert_eq!(
            face.src.as_deref(),
            Some("url(https://example.com/css/fonts/f.woff2) format('woff2')")
        );
        let kf = sheet.keyframes.first().expect("keyframes survive");
        let from = kf
            .steps
            .iter()
            .find(|s| s.selectors.iter().any(|k| matches!(k, KeyframeSelector::From)))
            .expect("from step survives");
        assert_eq!(
            from.declarations
                .iter()
                .find(|d| d.property == "background-image")
                .map(|d| &d.value),
            Some(&Value::Url(
                "https://example.com/css/start.png".to_string()
            ))
        );
    }

    #[test]
    fn background_image_urls_collects_from_rules() {
        let sheet = Stylesheet::parse(
            "div { background-image: url(hero.png); } \
             p { background: url(tile.png) repeat; } \
             span { background-image: none; } \
             a { background-image: url(hero.png); }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        // Deduped, in rule order; `none` contributes nothing.
        assert_eq!(
            sheet.background_image_urls(),
            vec!["hero.png".to_string(), "tile.png".to_string()]
        );
        let plain = Stylesheet::parse("p { color: red; }");
        assert!(plain.background_image_urls().is_empty());
    }

    // Stage 15 (M7 Phase 2, Rec 7): CSS gradient values.
    fn gradient_value(s: &str) -> Gradient {
        match parse_value(s) {
            Value::Gradient(g) => g,
            other => panic!("{s} should parse as a gradient, got {other:?}"),
        }
    }

    #[test]
    fn linear_gradient_angle_and_stops_parse() {
        let g = gradient_value("linear-gradient(45deg, red, blue)");
        assert_eq!(g.kind, GradientKind::Linear { angle_deg: 45.0 });
        assert_eq!(g.stops.len(), 2);
        assert_eq!(g.stops[0], GradientStop { offset: 0.0, color: Value::Color(255, 0, 0) });
        assert_eq!(g.stops[1], GradientStop { offset: 1.0, color: Value::Color(0, 0, 255) });
        // Default direction is `to bottom` (180deg).
        let d = gradient_value("linear-gradient(red, blue)");
        assert_eq!(d.kind, GradientKind::Linear { angle_deg: 180.0 });
        // `to ...` directions.
        assert_eq!(
            gradient_value("linear-gradient(to top right, red, blue)").kind,
            GradientKind::Linear { angle_deg: 45.0 }
        );
        assert_eq!(
            gradient_value("linear-gradient(to left, red, blue)").kind,
            GradientKind::Linear { angle_deg: 270.0 }
        );
        // Explicit offsets + a middle stop without one (distributed).
        let m = gradient_value("linear-gradient(90deg, red 0%, green, blue 100%)");
        assert_eq!(m.stops[0].offset, 0.0);
        assert_eq!(m.stops[1].offset, 0.5);
        assert_eq!(m.stops[2].offset, 1.0);
        assert_eq!(m.stops[1].color, Value::Color(0, 128, 0));
    }

    #[test]
    fn radial_gradient_shape_position_and_extent_parse() {
        let g = gradient_value("radial-gradient(circle at 20% 30%, red, blue)");
        assert_eq!(
            g.kind,
            GradientKind::Radial {
                center: (0.2, 0.3),
                shape: RadialShape::Circle,
                extent: RadialExtent::FarthestCorner,
            }
        );
        let e = gradient_value("radial-gradient(closest-side, red, blue)");
        assert_eq!(
            e.kind,
            GradientKind::Radial {
                center: (0.5, 0.5),
                shape: RadialShape::Ellipse,
                extent: RadialExtent::ClosestSide,
            }
        );
        // One stop, px offsets, and unknown directions are not
        // gradients — they fall back to Raw, never an error.
        assert!(matches!(parse_value("linear-gradient(red)"), Value::Raw(_)));
        assert!(matches!(
            parse_value("linear-gradient(red 10px, blue)"),
            Value::Raw(_)
        ));
    }

    #[test]
    fn gradient_color_at_and_linear_t_are_exact() {
        let g = gradient_value("linear-gradient(90deg, red, blue)");
        // 90deg = to the right: t runs left (0) to right (1).
        // (Float noise: 90deg in f32 radians is a hair off pi/2,
        // so compare approximately.)
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(approx(g.linear_t((0.0, 50.0), (0.0, 0.0, 100.0, 100.0)), 0.0));
        assert!(approx(g.linear_t((100.0, 50.0), (0.0, 0.0, 100.0, 100.0)), 1.0));
        assert!(approx(g.linear_t((50.0, 50.0), (0.0, 0.0, 100.0, 100.0)), 0.5));
        assert_eq!(g.color_at(0.0), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(g.color_at(1.0), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(g.color_at(0.5), [0.5, 0.0, 0.5, 1.0]);
        // Radial: center is t = 0, the farthest corner is t = 1
        // for the default (ellipse, farthest-corner) gradient.
        let r = gradient_value("radial-gradient(red, blue)");
        assert_eq!(r.radial_t((50.0, 50.0), (0.0, 0.0, 100.0, 100.0)), 0.0);
        let corner = r.radial_t((100.0, 100.0), (0.0, 0.0, 100.0, 100.0));
        assert!((corner - 1.0).abs() < 1e-5, "corner t = {corner}");
    }

    #[test]
    fn selector_to_css_round_trip() {
        // Stage 19 (M9 stage 4): the inspector shows matched
        // rules by selector text, so the serialiser must render
        // what the parser parsed — including combinators,
        // attribute operators, pseudo-classes, logical
        // pseudo-classes, and pseudo-elements. A re-parse of the
        // serialised text must give the same selector back.
        let cases = [
            ("div", "div"),
            ("*", "*"),
            ("div.note", "div.note"),
            ("#main", "#main"),
            ("div.card > a[href^=\"https\"]:hover", "div.card > a[href^=\"https\"]:hover"),
            ("ul li + li", "ul li + li"),
            ("p ~ span", "p ~ span"),
            ("a:link, a:visited", "a:link"),
            ("p:nth-child(2n+1)", "p:nth-child(2n+1)"),
            ("p:nth-child(odd)", "p:nth-child(2n+1)"),
            ("li:first-child", "li:first-child"),
            ("input:checked", "input:checked"),
            ("div:not(.a, .b)", "div:not(.a, .b)"),
            ("div:is(.a, #b)", "div:is(.a, #b)"),
            ("p::first-line", "p::first-line"),
            ("a::after", "a::after"),
            ("[data-x]", "[data-x]"),
            ("[href$='.pdf' i]", "[href$=\".pdf\" i]"),
            (":root", ":root"),
            // The parser inserts the implied universal for a
            // relative selector (`> img` stored as `* > img`),
            // but serialisation renders it back as written —
            // `* > img` means something else to a real browser.
            ("div:has(> img)", "div:has(> img)"),
        ];
        for (source, expected) in cases {
            let sheet = Stylesheet::parse(&format!("{source} {{ color: red; }}"));
            assert_eq!(sheet.rules.len(), 1, "one rule for {source}");
            let got = sheet.rules[0].selectors[0].to_css();
            assert_eq!(got, expected, "serialise {source}");
            // Re-parsing the serialised text gives the same
            // selector back (the `odd` case re-parses to the
            // same `2n+1` form, which is the point).
            let again = Stylesheet::parse(&format!("{got} {{ color: red; }}"));
            assert_eq!(again.rules.len(), 1, "re-parse {got}");
            assert_eq!(again.rules[0].selectors[0], sheet.rules[0].selectors[0]);
        }
        // The comma case above parses two selectors; the second
        // one serialises too.
        let sheet = Stylesheet::parse("a:link, a:visited { color: red; }");
        assert_eq!(sheet.rules[0].selectors.len(), 2);
        assert_eq!(sheet.rules[0].selectors[1].to_css(), "a:visited");
    }

    #[test]
    fn record112_backdrop_filter_parses() {
        // `blur(Npx)` — Facebook's only real-world form — plus
        // the other modelled functions, `none`, and multi-function
        // lists.
        let sheet = Stylesheet::parse("div { backdrop-filter: blur(5px); }");
        assert_eq!(
            decl(&sheet.rules[0], "backdrop-filter"),
            Some(&Value::BackdropFilter(vec![FilterFunction::Blur(
                CssLength::Px(5.0)
            )]))
        );
        let sheet = Stylesheet::parse(
            "div { backdrop-filter: blur(8px) brightness(150%) hue-rotate(90deg) grayscale(50%); }",
        );
        assert_eq!(
            decl(&sheet.rules[0], "backdrop-filter"),
            Some(&Value::BackdropFilter(vec![
                FilterFunction::Blur(CssLength::Px(8.0)),
                FilterFunction::Brightness(1.5),
                FilterFunction::HueRotate(90.0),
                FilterFunction::Grayscale(0.5),
            ]))
        );
        let sheet = Stylesheet::parse("div { backdrop-filter: none; }");
        assert_eq!(
            decl(&sheet.rules[0], "backdrop-filter"),
            Some(&Value::BackdropFilter(vec![]))
        );
        // The value round-trips through Display.
        assert_eq!(
            format!(
                "{}",
                Value::BackdropFilter(vec![
                    FilterFunction::Blur(CssLength::Px(5.0)),
                    FilterFunction::Brightness(1.2),
                ])
            ),
            "blur(5px) brightness(1.2)"
        );
    }

    #[test]
    fn record112_backdrop_filter_invalid_falls_back_to_raw() {
        // `drop-shadow()` is not modelled, a negative blur is
        // invalid, and a unitless blur is not a length — each
        // fails the whole parse and the declaration stays Raw
        // (the property is dropped at apply time).
        for source in [
            "div { backdrop-filter: drop-shadow(2px 2px 2px black); }",
            "div { backdrop-filter: blur(-5px); }",
            "div { backdrop-filter: blur(5); }",
            "div { backdrop-filter: blur(5%) }",
            "div { backdrop-filter: nonsense; }",
            "div { backdrop-filter: blur(5px) drop-shadow(1px 1px black); }",
        ] {
            let sheet = Stylesheet::parse(source);
            assert!(
                matches!(decl(&sheet.rules[0], "backdrop-filter"), Some(Value::Raw(_))),
                "falls back to Raw: {source}"
            );
        }
    }

    #[test]
    fn stage1b_webkit_aliases_normalize_to_unprefixed() {
        let sheet = Stylesheet::parse(
            ".a { -webkit-transform: rotate(45deg); \
                  -webkit-transition: -webkit-transform .3s ease; \
                  -webkit-animation: spin 1s linear infinite; \
                  -webkit-clip-path: circle(50%); \
                  -webkit-backdrop-filter: blur(5px); \
                  -webkit-box-sizing: border-box; \
                  -webkit-border-radius: 4px; \
                  -webkit-border-top-left-radius: 2px; \
                  -webkit-box-shadow: 0 2px 4px black; \
                  -webkit-flex-direction: column; \
                  -webkit-justify-content: center; \
                  -webkit-grid-template-columns: 1fr 2fr; \
                  -webkit-line-clamp: 3; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        let rule = &sheet.rules[0];
        // Nothing reaches the cascade still prefixed.
        assert!(
            rule.declarations
                .iter()
                .all(|d| !d.property.starts_with("-webkit-")),
            "declarations: {:?}",
            rule.declarations
        );
        assert!(matches!(decl(rule, "transform"), Some(Value::Transform(_))));
        match decl(rule, "transition") {
            Some(Value::Transitions(list)) => {
                assert_eq!(list.len(), 1);
                // The property named inside the shorthand is
                // normalised too.
                assert_eq!(list[0].property, "transform");
            }
            other => panic!("transition: {other:?}"),
        }
        assert!(matches!(decl(rule, "animation"), Some(Value::Animations(_))));
        assert!(matches!(decl(rule, "clip-path"), Some(Value::ClipPath(_))));
        assert!(matches!(
            decl(rule, "backdrop-filter"),
            Some(Value::BackdropFilter(_))
        ));
        assert_eq!(
            decl(rule, "box-sizing"),
            Some(&Value::Keyword("border-box".to_string()))
        );
        assert!(matches!(
            decl(rule, "border-radius"),
            Some(Value::BorderRadius(_))
        ));
        assert!(matches!(
            decl(rule, "border-top-left-radius"),
            Some(Value::BorderCorner(_))
        ));
        assert!(matches!(decl(rule, "box-shadow"), Some(Value::BoxShadow(_))));
        assert_eq!(
            decl(rule, "flex-direction"),
            Some(&Value::Keyword("column".to_string()))
        );
        assert!(decl(rule, "grid-template-columns").is_some());
        assert!(decl(rule, "line-clamp").is_some());

        // A fallback stack keeps both declarations, in order,
        // under the one unprefixed name.
        let sheet = Stylesheet::parse(
            ".a { -webkit-transform: rotate(1deg); transform: rotate(2deg); }",
        );
        let props: Vec<&str> = sheet.rules[0]
            .declarations
            .iter()
            .map(|d| d.property.as_str())
            .collect();
        assert_eq!(props, ["transform", "transform"]);

        // Keyframe steps go through the same normalisation.
        let sheet = Stylesheet::parse(
            "@-webkit-keyframes spin { from { -webkit-transform: rotate(0deg); } \
             to { -webkit-transform: rotate(360deg); } }",
        );
        assert_eq!(sheet.keyframes.len(), 1);
        assert_eq!(sheet.keyframes[0].steps.len(), 2);
        assert_eq!(
            sheet.keyframes[0].steps[0].declarations[0].property,
            "transform"
        );

        // Property names inside `transition-property` /
        // `will-change` values normalise as well.
        let sheet = Stylesheet::parse(
            ".a { -webkit-transition-property: -webkit-transform, opacity; \
                  will-change: -webkit-transform; }",
        );
        assert_eq!(
            decl(&sheet.rules[0], "transition-property"),
            Some(&Value::Raw("transform, opacity".to_string()))
        );
        assert_eq!(
            decl(&sheet.rules[0], "will-change"),
            Some(&Value::Keyword("transform".to_string()))
        );
    }

    #[test]
    fn stage1b_display_webkit_values_and_old_box() {
        let sheet = Stylesheet::parse(
            ".a { display: -webkit-box; } .b { display: -webkit-inline-box; } \
             .c { display: -webkit-flex; } .d { display: -webkit-inline-flex; }",
        );
        let displays: Vec<Option<&Value>> = sheet
            .rules
            .iter()
            .map(|rule| decl(rule, "display"))
            .collect();
        assert_eq!(
            displays,
            [
                Some(&Value::Keyword("flex".to_string())),
                Some(&Value::Keyword("inline-flex".to_string())),
                Some(&Value::Keyword("flex".to_string())),
                Some(&Value::Keyword("inline-flex".to_string())),
            ]
        );

        // The 2009 box properties translate by value.
        let sheet = Stylesheet::parse(
            ".a { display: -webkit-box; -webkit-box-orient: vertical; \
                  -webkit-box-pack: justify; -webkit-box-align: center; \
                  -webkit-box-lines: multiple; } \
             .b { -webkit-box-flex: 2; -webkit-box-ordinal-group: 3; }",
        );
        let rule = &sheet.rules[0];
        assert_eq!(
            decl(rule, "flex-direction"),
            Some(&Value::Keyword("column".to_string()))
        );
        assert_eq!(
            decl(rule, "justify-content"),
            Some(&Value::Keyword("space-between".to_string()))
        );
        assert_eq!(
            decl(rule, "align-items"),
            Some(&Value::Keyword("center".to_string()))
        );
        assert_eq!(
            decl(rule, "flex-wrap"),
            Some(&Value::Keyword("wrap".to_string()))
        );
        let rule = &sheet.rules[1];
        assert_eq!(decl(rule, "flex-grow"), Some(&Value::Raw("2".to_string())));
        // Ordinal groups are 1-based, `order` is 0-based.
        assert_eq!(decl(rule, "order"), Some(&Value::Raw("2".to_string())));

        // Orient + direction combine, in either order.
        for source in [
            ".a { -webkit-box-orient: vertical; -webkit-box-direction: reverse; }",
            ".a { -webkit-box-direction: reverse; -webkit-box-orient: vertical; }",
        ] {
            let sheet = Stylesheet::parse(source);
            let last = sheet.rules[0]
                .declarations
                .iter()
                .rev()
                .find(|d| d.property == "flex-direction")
                .map(|d| &d.value);
            assert_eq!(
                last,
                Some(&Value::Keyword("column-reverse".to_string())),
                "{source}"
            );
        }
        // A leading `normal` direction emits nothing and does not
        // clobber an earlier standard `flex-direction`.
        let sheet = Stylesheet::parse(
            ".a { flex-direction: column; -webkit-box-direction: normal; }",
        );
        assert_eq!(sheet.rules[0].declarations.len(), 1);
        assert_eq!(
            decl(&sheet.rules[0], "flex-direction"),
            Some(&Value::Keyword("column".to_string()))
        );
        // A standard declaration after the old syntax wins by
        // source order (the usual fallback-stack shape).
        let sheet = Stylesheet::parse(
            ".a { -webkit-box-orient: vertical; flex-direction: row; }",
        );
        let last = sheet.rules[0].declarations.last().unwrap();
        assert_eq!(last.property, "flex-direction");
        assert_eq!(last.value, Value::Keyword("row".to_string()));
        // An invalid old-box value is retained prefixed (the
        // cascade drops it), not mistranslated.
        let sheet = Stylesheet::parse(".a { -webkit-box-pack: sideways; }");
        assert!(decl(&sheet.rules[0], "justify-content").is_none());
        assert!(decl(&sheet.rules[0], "-webkit-box-pack").is_some());
    }

    #[test]
    fn stage1b_webkit_pseudos_survive_selector_lists() {
        let sheet = Stylesheet::parse(
            ".a, ::-webkit-scrollbar { width: 8px; } \
             .b::-webkit-scrollbar-thumb:hover, \
             input:-webkit-autofill:focus, \
             ::-webkit-input-placeholder, .c { color: red; } \
             input:-webkit-autofill::first-line { font-size: 16px; } \
             :-webkit-autofill + label { color: blue; } \
             ::placeholder { color: gray; } \
             div::-webkit-scrollbar-track, div::-webkit-scrollbar-button, \
             div::-webkit-scrollbar-corner { background: transparent; }",
        );
        assert!(sheet.errors.is_empty(), "errors: {:?}", sheet.errors);
        assert_eq!(sheet.rules.len(), 6);
        // Bare `::-webkit-scrollbar` is a universal compound
        // carrying the pseudo-element; the list-mate survives.
        assert_eq!(sheet.rules[0].selectors.len(), 2);
        assert_eq!(
            sheet.rules[0].selectors[1].pseudo_element,
            Some(PseudoElement::WebkitScrollbar)
        );
        assert_eq!(sheet.rules[1].selectors.len(), 4);
        assert_eq!(
            sheet.rules[1].selectors[0].pseudo_element,
            Some(PseudoElement::WebkitScrollbarThumb)
        );
        assert_eq!(
            sheet.rules[1].selectors[1].pseudo_element,
            Some(PseudoElement::WebkitAutofill)
        );
        // The placeholder alias maps to the standard pseudo.
        assert_eq!(
            sheet.rules[1].selectors[2].pseudo_element,
            Some(PseudoElement::Placeholder)
        );
        assert_eq!(
            sheet.rules[2].selectors[0].pseudo_element,
            Some(PseudoElement::FirstLine)
        );
        // Non-final autofill: no pseudo-element on the selector,
        // the part stays in its compound (never matches).
        assert_eq!(sheet.rules[3].selectors[0].pseudo_element, None);
        assert_eq!(sheet.rules[3].selectors[0].compounds.len(), 2);
        assert_eq!(
            sheet.rules[4].selectors[0].pseudo_element,
            Some(PseudoElement::Placeholder)
        );
        assert_eq!(sheet.rules[5].selectors.len(), 3);
        // Serialisation keeps the names recognisable.
        assert!(
            sheet.rules[0].selectors[1]
                .to_css()
                .contains("-webkit-scrollbar")
        );

        // Genuinely unknown pseudos still poison their list, and
        // a pseudo-class after a standard pseudo-element is
        // still invalid.
        let sheet = Stylesheet::parse(".a, ::-webkit-foo { color: red; }");
        assert_eq!(sheet.rules.len(), 0);
        let sheet = Stylesheet::parse("p::before:hover { color: red; }");
        assert_eq!(sheet.rules.len(), 0);
        // Bare standard pseudo-elements are `*::before` (the
        // universal originating element) and must not poison a
        // list: Google sign-in's
        // `*,:after,:before{box-sizing:inherit}` depends on it.
        let sheet = Stylesheet::parse("::before { color: red; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(
            sheet.rules[0].selectors[0].pseudo_element,
            Some(PseudoElement::Before)
        );
        let sheet = Stylesheet::parse("*,:after,:before { box-sizing: inherit; }");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.rules[0].selectors.len(), 3);
    }

    #[test]
    fn stage1b_supports_reflects_aliases_and_noops() {
        // Aliases of implemented properties report supported,
        // judged by the real grammar.
        assert!(supports_declaration("-webkit-transform", "rotate(1deg)"));
        assert!(!supports_declaration("-webkit-transform", "matrix(1, 2)"));
        assert_eq!(
            grammar_checked_value("-webkit-transform", "matrix(1, 2)"),
            Some(false)
        );
        assert!(supports_declaration(
            "-webkit-transition",
            "-webkit-transform .3s"
        ));
        assert!(supports_declaration("transition", "transform .3s"));
        assert!(!supports_declaration("-webkit-transition", "bogus!!! .3s"));
        assert!(supports_declaration("-webkit-animation", "spin 1s"));
        assert!(supports_declaration("animation", "spin 1s"));
        assert!(supports_declaration("-webkit-backdrop-filter", "blur(5px)"));
        assert!(!supports_declaration("-webkit-backdrop-filter", "nonsense"));
        assert!(supports_declaration("-webkit-clip-path", "circle(50%)"));
        assert!(supports_declaration(
            "-webkit-box-shadow",
            "0 2px 4px black"
        ));
        assert!(supports_declaration("-webkit-border-radius", "4px"));
        assert!(supports_declaration("-webkit-box-sizing", "border-box"));
        assert!(supports_declaration("-webkit-flex-direction", "column"));
        assert!(supports_declaration("display", "-webkit-box"));
        assert!(supports_declaration("display", "-webkit-inline-flex"));
        assert!(supports_condition("(-webkit-transform: rotate(1deg))"));
        assert!(supports_condition("(display: -webkit-box)"));

        // Unprefixed properties Pluto does not model stay
        // unsupported under either spelling.
        for (prop, value) in [
            ("-webkit-user-select", "none"),
            ("user-select", "none"),
            ("-webkit-appearance", "none"),
            ("appearance", "none"),
            ("-webkit-filter", "blur(2px)"),
            ("filter", "blur(2px)"),
        ] {
            assert!(!supports_declaration(prop, value), "{prop}: {value}");
        }

        // Mask family is modelled (2026-12-20): supported under
        // both spellings.
        assert!(supports_declaration("mask", "none"));
        assert!(supports_declaration("-webkit-mask-image", "url(icon.svg)"));
        assert!(supports_declaration("mask-size", "contain"));
        assert!(supports_declaration("-webkit-mask-repeat", "no-repeat"));

        // Accepted no-ops: valid values supported, junk not.
        assert!(supports_declaration("-webkit-text-size-adjust", "100%"));
        assert!(supports_declaration("-webkit-text-size-adjust", "auto"));
        assert!(!supports_declaration("-webkit-text-size-adjust", "huge"));
        assert!(supports_declaration(
            "-webkit-tap-highlight-color",
            "transparent"
        ));
        assert!(supports_declaration(
            "-webkit-tap-highlight-color",
            "rgba(0, 0, 0, 0)"
        ));
        assert!(!supports_declaration(
            "-webkit-tap-highlight-color",
            "banana"
        ));
        assert!(supports_declaration("-webkit-font-smoothing", "antialiased"));
        assert!(!supports_declaration("-webkit-font-smoothing", "chunky"));

        // Old-flexbox properties report their translated values.
        assert!(supports_declaration("-webkit-box-orient", "vertical"));
        assert!(!supports_declaration("-webkit-box-orient", "diagonal"));
        assert!(supports_declaration("-webkit-box-pack", "justify"));
        assert!(supports_declaration("-webkit-box-flex", "1"));
        assert!(!supports_declaration("-webkit-box-flex", "-1"));

        // No-op declarations are retained under their own name.
        let sheet = Stylesheet::parse(
            ".a { -webkit-font-smoothing: antialiased; \
                  -webkit-tap-highlight-color: transparent; }",
        );
        assert_eq!(
            decl(&sheet.rules[0], "-webkit-font-smoothing"),
            Some(&Value::Keyword("antialiased".to_string()))
        );
        assert!(decl(&sheet.rules[0], "-webkit-tap-highlight-color").is_some());
    }

    #[test]
    fn stage1b_alias_table_syncs_with_known_properties() {
        for (prefixed, unprefixed) in WEBKIT_PROPERTY_ALIASES {
            assert!(
                KNOWN_PROPERTIES.contains(prefixed),
                "{prefixed} missing from KNOWN_PROPERTIES"
            );
            assert!(
                KNOWN_PROPERTIES.contains(unprefixed),
                "{unprefixed} missing from KNOWN_PROPERTIES"
            );
            assert_eq!(normalize_property_name(prefixed), *unprefixed);
        }
        for prop in WEBKIT_BOX_PROPERTIES.iter().chain(KNOWN_NOOP_PROPERTIES) {
            assert!(
                KNOWN_PROPERTIES.contains(prop),
                "{prop} missing from KNOWN_PROPERTIES"
            );
        }
        // Non-aliases pass through unchanged.
        assert_eq!(normalize_property_name("color"), "color");
        assert_eq!(
            normalize_property_name("-webkit-user-select"),
            "-webkit-user-select"
        );
    }

    #[test]
    fn stage3_font_face_descriptors() {
        let face = FontFace {
            family: Some("Foo".to_string()),
            src: Some(
                "url(foo.woff2) format('woff2'), url(foo.woff) format('woff'),                  url(foo.ttf) format('truetype')"
                    .to_string(),
            ),
            unicode_range: Some("U+0025-00FF, U+4??, U+2019".to_string()),
            display: Some("swap".to_string()),
            weight: Some("100 900".to_string()),
            style: Some("oblique 10deg".to_string()),
        };
        // Decodable formats preferred over WOFF2 regardless of order.
        assert_eq!(
            face.best_source(),
            Some(FontFaceSource::Url {
                url: "foo.ttf".to_string(),
                format: Some("truetype".to_string())
            })
        );
        assert_eq!(face.weight_range(), (100, 900));
        assert_eq!(face.style_keyword(), "oblique");
        assert_eq!(
            face.unicode_ranges(),
            vec![(0x25, 0xFF), (0x400, 0x4FF), (0x2019, 0x2019)]
        );
        let local = FontFace {
            src: Some("url(a.woff2) format('woff2'), local('My Font')".to_string()),
            weight: Some("bold".to_string()),
            style: Some("italic".to_string()),
            ..FontFace::default()
        };
        assert_eq!(
            local.best_source(),
            Some(FontFaceSource::Local("My Font".to_string()))
        );
        assert_eq!(local.weight_range(), (700, 700));
        assert_eq!(local.style_keyword(), "italic");
        assert!(local.unicode_ranges().is_empty());
        let woff_only = FontFace {
            src: Some("url(a.woff2) format('woff2'), url(a.woff) format('woff')".to_string()),
            ..FontFace::default()
        };
        assert!(matches!(
            woff_only.best_source(),
            Some(FontFaceSource::Url { ref url, .. }) if url == "a.woff"
        ));
    }
}

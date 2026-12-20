//! CSS transitions, keyframe animations, and the Web Animations
//! subset (`Element.animate` / `getAnimations`) — M6 Rec 11.
//!
//! Progress is sampled from a **monotonic [`Instant`]** at each tab
//! tick — never by counting ticks. The tab tick is 16 ms and a
//! vsync interval is 16.67 ms, so counting ticks would run every
//! animation ~4% fast. `advance(now)` takes the tick's `Instant`
//! and derives all progress from `now - started`, so a missed or
//! late tick only ever shifts the sample, never the rate.
//!
//! The engine is pure: it knows nothing about the DOM, the style
//! resolver, or the renderer. The tab thread owns one engine, feeds
//! it style changes (transition starts) and animation specs, and
//! applies the sampled values it returns. Values are
//! [`AnimatedValue`]s — numbers, resolved lengths, colours, and
//! transform lists — so the actor can write them straight back into
//! a [`ComputedStyle`] without re-parsing CSS text.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use pluto_css::{
    Animation, CalcCtx, CalcNumber, CssLength, Easing, KeyframeSelector, Keyframes,
    TransformFunction, TransformList, TransformListExt, Transition, Value,
};
/// Re-exported for the tab thread, which builds [`AnimTiming`]
/// from WAAPI specs (M6 Phase 3, Rec 11).
pub use pluto_css::{AnimationDirection, FillMode, IterationCount};
use pluto_html::NodeId as DomId;

use crate::ComputedStyle;

/// A sampled animatable value: always in *used* form (lengths are
/// resolved pixels, colours are RGBA, transforms are function
/// lists), so interpolation never has to re-resolve units.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimatedValue {
    /// A bare number (`opacity`, `font-size`).
    Number(f32),
    /// A resolved length in px.
    Length(f32),
    /// RGBA colour.
    Colour(u8, u8, u8, f32),
    /// A `transform` function list.
    Transform(TransformList),
    /// A keyword value (`visibility`, `float`, `clear`, the
    /// border styles, ...). Record 130: discrete properties
    /// carry their keywords through the engine so a transition
    /// with `allow-discrete` (or a WAAPI keyframe) can flip
    /// them at 50% instead of dropping the transition
    /// outright. Keywords never interpolate — `lerp` returns
    /// `None` and the caller falls back to the discrete
    /// switch — except `visibility`, which has its own rule
    /// (see [`discrete_sample`]).
    Keyword(String),
}

impl AnimatedValue {
    /// Resolve a parsed CSS [`Value`] to an animatable value, or
    /// `None` when the value is not animatable (keywords, URLs,
    /// `calc()` that will not resolve against `ctx`, ...).
    pub fn from_value(value: &Value, ctx: &CalcCtx) -> Option<Self> {
        match value {
            Value::Length(v) => Some(AnimatedValue::Length(*v)),
            Value::Em(v) => Some(AnimatedValue::Length(*v * ctx.font_size)),
            Value::Rem(v) => Some(AnimatedValue::Length(*v * ctx.root_font_size)),
            Value::Vh(v) => Some(AnimatedValue::Length(*v / 100.0 * ctx.viewport.1)),
            Value::Vw(v) => Some(AnimatedValue::Length(*v / 100.0 * ctx.viewport.0)),
            Value::Percentage(v) => ctx.pct_basis.map(|b| AnimatedValue::Length(*v / 100.0 * b)),
            Value::Calc(expr) => match expr.eval(ctx)? {
                CalcNumber::Px(v) => Some(AnimatedValue::Length(v)),
                CalcNumber::Pct(_) => None,
            },
            Value::Clamp { min, val, max } => {
                let px = |e: &pluto_css::CalcExpr| match e.eval(ctx)? {
                    CalcNumber::Px(v) => Some(v),
                    CalcNumber::Pct(_) => None,
                };
                let (lo, v, hi) = (px(min)?, px(val)?, px(max)?);
                Some(AnimatedValue::Length(v.clamp(lo.min(hi), hi.max(lo))))
            }
            Value::Color(r, g, b) => Some(AnimatedValue::Colour(*r, *g, *b, 1.0)),
            Value::ColorA(r, g, b, a) => Some(AnimatedValue::Colour(*r, *g, *b, *a)),
            Value::Transform(list) => Some(AnimatedValue::Transform(list.clone())),
            // Record 175: a border longhand declaration carries
            // its one component as `BorderSide` (`border-top-style:
            // dotted` → style only). Without this arm keyframe
            // steps for border styles dropped silently — the
            // `to` step vanished and the animation held `from`.
            Value::BorderSide {
                width,
                style,
                color,
                ..
            } => {
                if let Some(style) = style {
                    Some(AnimatedValue::Keyword(style.to_string()))
                } else if let Some(width) = width {
                    AnimatedValue::from_value(
                        &Value::Length(match width {
                            pluto_css::CssLength::Px(v) => *v,
                            pluto_css::CssLength::Em(v) => v * ctx.font_size,
                            pluto_css::CssLength::Rem(v) => v * ctx.root_font_size,
                            pluto_css::CssLength::Vh(v) => v / 100.0 * ctx.viewport.1,
                            pluto_css::CssLength::Vw(v) => v / 100.0 * ctx.viewport.0,
                            pluto_css::CssLength::Percentage(v) => {
                                ctx.pct_basis.map(|b| v / 100.0 * b)?
                            }
                        }),
                        ctx,
                    )
                } else if let Some(Some((r, g, b, a))) = color {
                    Some(AnimatedValue::Colour(*r, *g, *b, *a))
                } else {
                    None
                }
            }
            // Record 130: keywords are discrete values. A bare
            // number in `Raw` form still resolves to `Number`
            // (the `Raw` arm below); anything else becomes a
            // `Keyword` so discrete transitions and keyframes can
            // flip it instead of dropping the animation.
            Value::Keyword(k) => Some(AnimatedValue::Keyword(k.clone())),
            Value::Raw(s) => s
                .trim()
                .parse::<f32>()
                .ok()
                .map(AnimatedValue::Number)
                .or_else(|| Some(AnimatedValue::Keyword(s.trim().to_string()))),
            _ => None,
        }
    }

    /// Interpolate towards `other` at progress `t` in `[0, 1]`.
    /// `None` means the pair is not interpolable (mismatched
    /// kinds, or transform lists whose functions differ) — the
    /// caller falls back to a discrete switch at `t = 0.5`.
    pub fn lerp(&self, other: &Self, t: f32, ctx: &CalcCtx) -> Option<Self> {
        let t = t.clamp(0.0, 1.0);
        match (self, other) {
            (AnimatedValue::Number(a), AnimatedValue::Number(b)) => {
                Some(AnimatedValue::Number(a + (b - a) * t))
            }
            (AnimatedValue::Length(a), AnimatedValue::Length(b)) => {
                Some(AnimatedValue::Length(a + (b - a) * t))
            }
            // A bare `0` parses as a `Length` while any other bare
            // number parses as a `Number`, so a unitless property's
            // keyframes can straddle the two kinds (`opacity: 0`
            // → Length(0), `opacity: 1` → Number(1)). They
            // interpolate as plain numbers; the `Length` side is
            // necessarily a bare zero in any valid mixed pair.
            (AnimatedValue::Number(a), AnimatedValue::Length(b)) => {
                Some(AnimatedValue::Number(a + (b - a) * t))
            }
            (AnimatedValue::Length(a), AnimatedValue::Number(b)) => {
                Some(AnimatedValue::Number(a + (b - a) * t))
            }
            (AnimatedValue::Colour(ar, ag, ab, aa), AnimatedValue::Colour(br, bg, bb, ba)) => {
                Some(AnimatedValue::Colour(
                    lerp_u8(*ar, *br, t),
                    lerp_u8(*ag, *bg, t),
                    lerp_u8(*ab, *bb, t),
                    aa + (ba - aa) * t,
                ))
            }
            (AnimatedValue::Transform(a), AnimatedValue::Transform(b)) => {
                lerp_transform(a, b, t, ctx).map(AnimatedValue::Transform)
            }
            _ => None,
        }
    }

    /// The value as CSS text, for the `getComputedStyle` cache and
    /// for `Element.animate` keyframe reporting. Lengths serialise
    /// as `px`; colours as `rgb()` / `rgba()`.
    pub fn to_css(&self) -> String {
        match self {
            AnimatedValue::Number(v) => format!("{v}"),
            AnimatedValue::Length(v) => format!("{v}px"),
            AnimatedValue::Colour(r, g, b, a) => {
                if (*a - 1.0).abs() < 1e-6 {
                    format!("rgb({r}, {g}, {b})")
                } else {
                    format!("rgba({r}, {g}, {b}, {a})")
                }
            }
            AnimatedValue::Transform(list) => transform_to_css(list),
            AnimatedValue::Keyword(k) => k.clone(),
        }
    }
}

/// Sample a discrete (non-interpolable) value pair at progress
/// `t` in `[0, 1]`. Record 130 — CSS Transitions 2 / Web
/// Animations 2:
/// * The plain rule flips at 50%: `from` below 0.5, `to` at or
///   above.
/// * `visibility` is special: for progress strictly between 0
///   and 1, the result is `visible` if EITHER endpoint is
///   `visible` (so a visible→hidden transition stays visible
///   until the end, and hidden→visible becomes visible
///   immediately). `collapse` is treated as a plain flip
///   (collapse→hidden at 0.5), matching the WPT expectation.
pub fn discrete_sample(
    property: &str,
    from: &AnimatedValue,
    to: &AnimatedValue,
    t: f32,
) -> AnimatedValue {
    if property == "visibility" {
        let is_visible =
            |v: &AnimatedValue| matches!(v, AnimatedValue::Keyword(k) if k == "visible");
        if t <= 0.0 {
            return from.clone();
        }
        if t >= 1.0 {
            return to.clone();
        }
        if is_visible(from) || is_visible(to) {
            return AnimatedValue::Keyword("visible".to_string());
        }
        // Neither endpoint is visible (hidden/collapse): plain flip.
        return if t < 0.5 { from.clone() } else { to.clone() };
    }
    if t < 0.5 { from.clone() } else { to.clone() }
}

/// True when `property` is discrete (non-interpolable): its
/// values flip instead of lerping. Record 130.
pub fn is_discrete_property(property: &str) -> bool {
    DISCRETE_PROPERTIES.contains(&property)
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

fn css_length_px(l: CssLength, ctx: &CalcCtx) -> f32 {
    match l {
        CssLength::Px(v) => v,
        CssLength::Percentage(v) => ctx.pct_basis.map_or(0.0, |b| v / 100.0 * b),
        CssLength::Em(v) => v * ctx.font_size,
        CssLength::Rem(v) => v * ctx.root_font_size,
        CssLength::Vh(v) => v / 100.0 * ctx.viewport.1,
        CssLength::Vw(v) => v / 100.0 * ctx.viewport.0,
    }
}

/// Interpolate two transform lists (record 181).
///
/// Matching function lists interpolate component-wise, with the
/// primitive equivalences CSS Transforms 2 defines
/// (`translate` ≡ `translate3d` with z=0, `scale` ≡ `scale3d`
/// with z=1, `rotate` ≡ `rotateZ`, `matrix` ≡ `matrix3d`, and
/// the single-axis forms against their 3d forms). An empty list
/// (`none`) pads with the identity of each function on the
/// other side. Anything else — different lengths, mismatched
/// kinds — falls back to composing both sides to 4×4 matrices
/// and lerping the 16 components, the same component-wise
/// approach the pre-181 code used for `matrix()` pairs. That
/// is NOT the spec's matrix decomposition (no quaternion slerp:
/// a mismatched rotate interpolation shrinks through the
/// middle instead of rotating at constant scale) — documented,
/// and matching-list interpolation (the common authored shape)
/// is exact.
fn lerp_transform(
    a: &[TransformFunction],
    b: &[TransformFunction],
    t: f32,
    ctx: &CalcCtx,
) -> Option<TransformList> {
    use TransformFunction as F;
    let identity_of = |f: &F| -> F {
        match f {
            F::Translate(..) => F::Translate(CssLength::Px(0.0), CssLength::Px(0.0)),
            F::TranslateX(_) => F::TranslateX(CssLength::Px(0.0)),
            F::TranslateY(_) => F::TranslateY(CssLength::Px(0.0)),
            F::Translate3d(..) => {
                F::Translate3d(CssLength::Px(0.0), CssLength::Px(0.0), CssLength::Px(0.0))
            }
            F::TranslateZ(_) => F::TranslateZ(CssLength::Px(0.0)),
            F::Scale(..) => F::Scale(1.0, 1.0),
            F::ScaleX(_) => F::ScaleX(1.0),
            F::ScaleY(_) => F::ScaleY(1.0),
            F::Scale3d(..) => F::Scale3d(1.0, 1.0, 1.0),
            F::ScaleZ(_) => F::ScaleZ(1.0),
            F::Rotate(_) => F::Rotate(0.0),
            F::RotateX(_) => F::RotateX(0.0),
            F::RotateY(_) => F::RotateY(0.0),
            F::RotateZ(_) => F::RotateZ(0.0),
            F::Rotate3d(x, y, z, _) => F::Rotate3d(*x, *y, *z, 0.0),
            F::SkewX(_) => F::SkewX(0.0),
            F::SkewY(_) => F::SkewY(0.0),
            F::Matrix(_) => F::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            F::Matrix3d(_) | F::Perspective(_) | F::PerspectiveNone => {
                F::Matrix3d(pluto_css::Mat4::identity().m)
            }
        }
    };
    let a_pad: Vec<F>;
    let b_pad: Vec<F>;
    let (a, b): (&[F], &[F]) = if a.is_empty() && !b.is_empty() {
        a_pad = b.iter().map(&identity_of).collect();
        (&a_pad, b)
    } else if b.is_empty() && !a.is_empty() {
        b_pad = a.iter().map(&identity_of).collect();
        (a, &b_pad)
    } else {
        (a, b)
    };
    let num = |x: f32, y: f32| x + (y - x) * t;
    let len = |x: CssLength, y: CssLength| CssLength::Px(lerp_len(x, y, t, ctx));
    if a.len() == b.len() {
        let mut out = Vec::with_capacity(a.len());
        let mut matched = true;
        for (fa, fb) in a.iter().zip(b.iter()) {
            // Normalize translate/scale/rotate primitives to
            // their 3d forms for the equivalence cases; exact
            // kind matches keep their authored shape.
            let f = match (fa, fb) {
                (F::Translate(ax, ay), F::Translate(bx, by)) => {
                    F::Translate(len(*ax, *bx), len(*ay, *by))
                }
                (F::TranslateX(ax), F::TranslateX(bx)) => F::TranslateX(len(*ax, *bx)),
                (F::TranslateY(ay), F::TranslateY(by)) => F::TranslateY(len(*ay, *by)),
                (F::TranslateZ(az), F::TranslateZ(bz)) => F::TranslateZ(len(*az, *bz)),
                (F::Scale(ax, ay), F::Scale(bx, by)) => F::Scale(num(*ax, *bx), num(*ay, *by)),
                (F::ScaleX(ax), F::ScaleX(bx)) => F::ScaleX(num(*ax, *bx)),
                (F::ScaleY(ay), F::ScaleY(by)) => F::ScaleY(num(*ay, *by)),
                (F::ScaleZ(az), F::ScaleZ(bz)) => F::ScaleZ(num(*az, *bz)),
                (F::Rotate(aa), F::Rotate(ba)) => F::Rotate(num(*aa, *ba)),
                (F::RotateX(aa), F::RotateX(ba)) => F::RotateX(num(*aa, *ba)),
                (F::RotateY(aa), F::RotateY(ba)) => F::RotateY(num(*aa, *ba)),
                (F::RotateZ(aa), F::RotateZ(ba)) => F::RotateZ(num(*aa, *ba)),
                (F::Rotate(aa), F::RotateZ(ba)) | (F::RotateZ(aa), F::Rotate(ba)) => {
                    F::RotateZ(num(*aa, *ba))
                }
                (F::SkewX(aa), F::SkewX(ba)) => F::SkewX(num(*aa, *ba)),
                (F::SkewY(aa), F::SkewY(ba)) => F::SkewY(num(*aa, *ba)),
                (F::Rotate3d(ax, ay, az, aa), F::Rotate3d(bx, by, bz, ba))
                    if ax == bx && ay == by && az == bz =>
                {
                    F::Rotate3d(*ax, *ay, *az, num(*aa, *ba))
                }
                (F::Perspective(ad), F::Perspective(bd)) => {
                    // Interpolate 1/d (the matrix entry), so the
                    // midpoint of perspective(100px) →
                    // perspective(300px) is perspective(150px),
                    // matching matrix interpolation.
                    let (pa, pb) = (css_length_px(*ad, ctx), css_length_px(*bd, ctx));
                    if pa > 0.0 && pb > 0.0 {
                        F::Perspective(CssLength::Px(1.0 / num(1.0 / pa, 1.0 / pb)))
                    } else {
                        matched = false;
                        break;
                    }
                }
                _ => {
                    // Equivalence normalization.
                    let ta = translate3d_of(fa);
                    let tb = translate3d_of(fb);
                    let sa = scale3d_of(fa);
                    let sb = scale3d_of(fb);
                    let ma = matrix3d_of(fa);
                    let mb = matrix3d_of(fb);
                    if let (Some((ax, ay, az)), Some((bx, by, bz))) = (ta, tb) {
                        F::Translate3d(len(ax, bx), len(ay, by), len(az, bz))
                    } else if let (Some((ax, ay, az)), Some((bx, by, bz))) = (sa, sb) {
                        F::Scale3d(num(ax, bx), num(ay, by), num(az, bz))
                    } else if let (Some(ma), Some(mb)) = (ma, mb) {
                        let mut m = [0.0f32; 16];
                        for i in 0..16 {
                            m[i] = num(ma[i], mb[i]);
                        }
                        F::Matrix3d(m)
                    } else if matches!(fa, F::Matrix(_)) && matches!(fb, F::Matrix(_)) {
                        unreachable!("matrix pair handled by matrix3d_of")
                    } else {
                        matched = false;
                        break;
                    }
                }
            };
            out.push(f);
        }
        if matched {
            return Some(out);
        }
    }
    // Mismatched lists: component-wise 4×4 lerp (see doc).
    let basis = ctx.pct_basis.map_or((0.0, 0.0), |w| (w, w));
    let ma = a.to_vec().to_mat4_in(
        (0.0, 0.0, 0.0),
        basis,
        ctx.font_size,
        ctx.root_font_size,
        ctx.viewport,
    );
    let mb = b.to_vec().to_mat4_in(
        (0.0, 0.0, 0.0),
        basis,
        ctx.font_size,
        ctx.root_font_size,
        ctx.viewport,
    );
    let mut m = [0.0f32; 16];
    for i in 0..16 {
        m[i] = num(ma.m[i], mb.m[i]);
    }
    Some(vec![F::Matrix3d(m)])
}

/// The `translate3d` equivalent of a translate primitive.
fn translate3d_of(f: &TransformFunction) -> Option<(CssLength, CssLength, CssLength)> {
    use TransformFunction as F;
    let z = CssLength::Px(0.0);
    Some(match *f {
        F::Translate(x, y) => (x, y, z),
        F::TranslateX(x) => (x, z, z),
        F::TranslateY(y) => (z, y, z),
        F::TranslateZ(zz) => (z, z, zz),
        F::Translate3d(x, y, zz) => (x, y, zz),
        _ => return None,
    })
}

/// The `scale3d` equivalent of a scale primitive.
fn scale3d_of(f: &TransformFunction) -> Option<(f32, f32, f32)> {
    use TransformFunction as F;
    Some(match *f {
        F::Scale(x, y) => (x, y, 1.0),
        F::ScaleX(x) => (x, 1.0, 1.0),
        F::ScaleY(y) => (1.0, y, 1.0),
        F::ScaleZ(z) => (1.0, 1.0, z),
        F::Scale3d(x, y, z) => (x, y, z),
        _ => return None,
    })
}

/// The `matrix3d` equivalent of a matrix primitive (a
/// `perspective()` is its matrix, so perspective ↔ matrix3d
/// pairs interpolate component-wise).
fn matrix3d_of(f: &TransformFunction) -> Option<[f32; 16]> {
    use TransformFunction as F;
    Some(match *f {
        F::Matrix(m) => {
            pluto_css::Mat4::from_rows([
                [m[0], m[2], 0.0, m[4]],
                [m[1], m[3], 0.0, m[5]],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ])
            .m
        }
        F::Matrix3d(m) => m,
        F::Perspective(d) => {
            let px = match d {
                CssLength::Px(v) => v,
                _ => return None,
            };
            pluto_css::Mat4::perspective(px).m
        }
        F::PerspectiveNone => pluto_css::Mat4::identity().m,
        _ => return None,
    })
}

fn lerp_len(a: CssLength, b: CssLength, t: f32, ctx: &CalcCtx) -> f32 {
    let pa = css_length_px(a, ctx);
    let pb = css_length_px(b, ctx);
    pa + (pb - pa) * t
}

/// The computed-style serialization of a transform list
/// (record 181): `none`, `matrix(...)`, or `matrix3d(...)` —
/// what `getComputedStyle(el).transform` returns, including
/// mid-transition/animation. (Pre-181 this echoed the authored
/// function list.) Percentage translates resolve against a
/// zero basis — the cache has no border box; the sampled
/// animation value itself keeps its lengths for paint.
fn transform_to_css(list: &[TransformFunction]) -> String {
    list.to_vec()
        .computed_css((0.0, 0.0), 16.0, 16.0, (0.0, 0.0))
}

/// The properties the engine can animate, in one place so the
/// actor, the computed-style cache, and the transition detector
/// agree on the set.
pub const ANIMATABLE_PROPERTIES: &[&str] = &[
    "opacity",
    "transform",
    "color",
    "background-color",
    "width",
    "height",
    "left",
    "right",
    "top",
    "bottom",
    "font-size",
    // Record 130: discrete properties — they animate only as
    // flips (transitions need `transition-behavior:
    // allow-discrete`; WAAPI keyframes flip at 50%). The
    // engine carries them as `AnimatedValue::Keyword`.
    "visibility",
    "float",
    "clear",
    "border-collapse",
    "empty-cells",
    "isolation",
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
];

/// The discrete subset of [`ANIMATABLE_PROPERTIES`]: properties
/// whose values never interpolate. Record 130.
pub const DISCRETE_PROPERTIES: &[&str] = &[
    "visibility",
    "float",
    "clear",
    "border-collapse",
    "empty-cells",
    "isolation",
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
];

/// The animatable properties of `style` as `(property, css text)`
/// pairs, for the tab thread's `getComputedStyle` cache. Only
/// properties that resolve through `ctx` are included (a `%` width
/// with no basis is omitted — the cache keeps the last value it
/// had, or nothing).
pub fn animatable_pairs(style: &ComputedStyle, ctx: &CalcCtx) -> Vec<(String, String)> {
    ANIMATABLE_PROPERTIES
        .iter()
        .filter_map(|p| animated_value_of_style(style, p, ctx).map(|v| (p.to_string(), v.to_css())))
        .collect()
}

/// Read the underlying (non-animated) value of `property` out of
/// a computed style, for transition `from` snapshots and for the
/// base values a keyframe animation returns to when its fill is
/// `none`. Lengths resolve through `ctx` (percentages against the
/// border-box basis the caller supplies). `None` means the property
/// is not animatable through this engine.
pub fn animated_value_of_style(
    style: &ComputedStyle,
    property: &str,
    ctx: &CalcCtx,
) -> Option<AnimatedValue> {
    use crate::Dim;
    let dim_px = |d: Option<Dim>| -> Option<AnimatedValue> {
        match d? {
            Dim::Px(v) => Some(AnimatedValue::Length(v)),
            Dim::Pct(f) => ctx.pct_basis.map(|b| AnimatedValue::Length(f * b)),
            Dim::Vh(f) => Some(AnimatedValue::Length(f * ctx.viewport.1)),
            Dim::Vw(f) => Some(AnimatedValue::Length(f * ctx.viewport.0)),
            // Record 99: intrinsic sizes are not animatable.
            Dim::MinContent | Dim::MaxContent | Dim::FitContent => None,
        }
    };
    match property {
        "opacity" => Some(AnimatedValue::Number(style.opacity)),
        "transform" => Some(AnimatedValue::Transform(style.transform.clone())),
        "color" => Some(AnimatedValue::Colour(
            style.color[0],
            style.color[1],
            style.color[2],
            1.0,
        )),
        "background-color" => style
            .background
            .map(|[r, g, b]| AnimatedValue::Colour(r, g, b, style.background_alpha)),
        "width" => dim_px(style.width),
        "height" => dim_px(style.height),
        "left" => dim_px(style.inset[3]),
        "right" => dim_px(style.inset[1]),
        "top" => dim_px(style.inset[0]),
        "bottom" => dim_px(style.inset[2]),
        "font-size" => Some(AnimatedValue::Number(style.font_size)),
        // Record 130: discrete properties read as keywords.
        // The border styles share one style across sides
        // (record 92's `Border` design), so every side reads
        // the same value.
        "visibility" => Some(AnimatedValue::Keyword(
            match style.visibility {
                crate::Visibility::Visible => "visible",
                crate::Visibility::Hidden => "hidden",
                crate::Visibility::Collapse => "collapse",
            }
            .to_string(),
        )),
        "float" => Some(AnimatedValue::Keyword(
            match style.float {
                crate::Float::Left => "left",
                crate::Float::Right => "right",
                crate::Float::None => "none",
            }
            .to_string(),
        )),
        "clear" => Some(AnimatedValue::Keyword(
            match style.clear {
                crate::Clear::Left => "left",
                crate::Clear::Right => "right",
                crate::Clear::Both => "both",
                crate::Clear::None => "none",
            }
            .to_string(),
        )),
        "border-collapse" => Some(AnimatedValue::Keyword(
            match style.border_collapse {
                crate::BorderCollapse::Separate => "separate",
                crate::BorderCollapse::Collapse => "collapse",
            }
            .to_string(),
        )),
        "empty-cells" => Some(AnimatedValue::Keyword(
            match style.empty_cells {
                crate::EmptyCells::Show => "show",
                crate::EmptyCells::Hide => "hide",
            }
            .to_string(),
        )),
        "isolation" => Some(AnimatedValue::Keyword(
            match style.isolation {
                crate::Isolation::Auto => "auto",
                crate::Isolation::Isolate => "isolate",
            }
            .to_string(),
        )),
        "border-top-style" => {
            Some(AnimatedValue::Keyword(style.border.styles[0].to_string()))
        }
        "border-right-style" => {
            Some(AnimatedValue::Keyword(style.border.styles[1].to_string()))
        }
        "border-bottom-style" => {
            Some(AnimatedValue::Keyword(style.border.styles[2].to_string()))
        }
        "border-left-style" => {
            Some(AnimatedValue::Keyword(style.border.styles[3].to_string()))
        }
        _ => None,
    }
}

/// Write a sampled [`AnimatedValue`] back into a computed style.
/// The inverse of [`animated_value_of_style`]; the actor applies
/// this to the resolved styles before classification, so an
/// in-flight value flows through the same damage path as any other
/// style change. Unknown properties are ignored.
pub fn apply_animated_value(style: &mut ComputedStyle, property: &str, value: &AnimatedValue) {
    use crate::Dim;
    match (property, value) {
        // `opacity: 0` parses as a length (bare `0` is
        // `Length(0.0)`), so keyframe values arrive as `Length`
        // while style snapshots arrive as `Number` — accept both.
        ("opacity", AnimatedValue::Number(v)) | ("opacity", AnimatedValue::Length(v)) => {
            style.opacity = v.clamp(0.0, 1.0)
        }
        ("transform", AnimatedValue::Transform(list)) => style.transform = list.clone(),
        ("color", AnimatedValue::Colour(r, g, b, _)) => style.color = [*r, *g, *b],
        ("background-color", AnimatedValue::Colour(r, g, b, a)) => {
            style.background = Some([*r, *g, *b]);
            style.background_alpha = a.clamp(0.0, 1.0);
        }
        ("width", AnimatedValue::Length(v)) => style.width = Some(Dim::Px(*v)),
        ("height", AnimatedValue::Length(v)) => style.height = Some(Dim::Px(*v)),
        ("left", AnimatedValue::Length(v)) => style.inset[3] = Some(Dim::Px(*v)),
        ("right", AnimatedValue::Length(v)) => style.inset[1] = Some(Dim::Px(*v)),
        ("top", AnimatedValue::Length(v)) => style.inset[0] = Some(Dim::Px(*v)),
        ("bottom", AnimatedValue::Length(v)) => style.inset[2] = Some(Dim::Px(*v)),
        ("font-size", AnimatedValue::Number(v)) => style.font_size = *v,
        // Record 130: discrete properties write keywords back.
        // The border styles share one style across sides, so a
        // sampled side writes the shared style.
        ("visibility", AnimatedValue::Keyword(k)) => {
            style.visibility = match k.as_str() {
                "hidden" => crate::Visibility::Hidden,
                "collapse" => crate::Visibility::Collapse,
                _ => crate::Visibility::Visible,
            }
        }
        ("float", AnimatedValue::Keyword(k)) => {
            style.float = match k.as_str() {
                "left" => crate::Float::Left,
                "right" => crate::Float::Right,
                _ => crate::Float::None,
            }
        }
        ("clear", AnimatedValue::Keyword(k)) => {
            style.clear = match k.as_str() {
                "left" => crate::Clear::Left,
                "right" => crate::Clear::Right,
                "both" => crate::Clear::Both,
                _ => crate::Clear::None,
            }
        }
        ("border-collapse", AnimatedValue::Keyword(k)) => {
            style.border_collapse = match k.as_str() {
                "collapse" => crate::BorderCollapse::Collapse,
                _ => crate::BorderCollapse::Separate,
            }
        }
        ("empty-cells", AnimatedValue::Keyword(k)) => {
            style.empty_cells = match k.as_str() {
                "hide" => crate::EmptyCells::Hide,
                _ => crate::EmptyCells::Show,
            }
        }
        ("isolation", AnimatedValue::Keyword(k)) => {
            style.isolation = match k.as_str() {
                "isolate" => crate::Isolation::Isolate,
                _ => crate::Isolation::Auto,
            }
        }
        (
            "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style",
            AnimatedValue::Keyword(k),
        ) => {
            if let Some(s) = border_style_keyword(k) {
                let side = match property {
                    "border-top-style" => 0,
                    "border-right-style" => 1,
                    "border-bottom-style" => 2,
                    _ => 3,
                };
                style.border.styles[side] = s;
            }
        }
        _ => {}
    }
}

/// Parse a border-style keyword (record 130 — mirrors
/// `border_style_keyword` in `lib.rs`, which is private there).
fn border_style_keyword(kw: &str) -> Option<crate::BorderStyle> {
    use crate::BorderStyle;
    Some(match kw {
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

/// The timing parameters shared by CSS animations and WAAPI
/// animations (both are the same machine; only the event surface
/// differs).
#[derive(Debug, Clone, PartialEq)]
pub struct AnimTiming {
    pub duration: f32,
    pub delay: f32,
    pub timing: Easing,
    pub iteration_count: IterationCount,
    pub direction: AnimationDirection,
    pub fill_mode: FillMode,
}

impl From<&Animation> for AnimTiming {
    fn from(a: &Animation) -> Self {
        AnimTiming {
            duration: a.duration,
            delay: a.delay,
            timing: a.timing.clone(),
            iteration_count: a.iteration_count,
            direction: a.direction,
            fill_mode: a.fill_mode,
        }
    }
}

/// One running CSS transition: `from` → `to` over `duration`,
/// starting after `delay`, sampled with `spec.timing`.
#[derive(Debug, Clone)]
struct RunningTransition {
    property: String,
    spec: Transition,
    from: AnimatedValue,
    to: AnimatedValue,
    started: Instant,
}

/// One running keyframe animation (CSS `animation` or WAAPI):
/// normalised keyframe steps plus the underlying base values it
/// returns to when its fill is `none`.
#[derive(Debug, Clone)]
struct RunningKeyframes {
    timing: AnimTiming,
    /// The CSS animation name (`Some`), or `None` for WAAPI.
    name: Option<String>,
    /// `(offset 0..1, [(property, value)])`, sorted by offset.
    steps: Vec<(f32, Vec<(String, AnimatedValue)>)>,
    /// Underlying values for the animated properties.
    base: HashMap<String, AnimatedValue>,
    started: Instant,
    /// When this entry's own pause began (effective time — see
    /// [`AnimationEngine::effective_now`]), or `None` while running.
    /// A paused entry samples its frozen progress; `resume` folds
    /// the paused interval into `accumulated_pause`.
    paused_at: Option<Instant>,
    /// Total time this entry spent paused so far.
    accumulated_pause: Duration,
    /// WAAPI animation id, or `None` for a CSS `animation`.
    waapi_id: Option<u64>,
    /// `true` once the post-fill value has been emitted, so a
    /// finished animation does not re-report every tick.
    finish_emitted: bool,
}

/// What [`AnimationEngine::advance`] found at one tick.
#[derive(Debug, Default)]
pub struct EngineOutcome {
    /// `(element, [(property, sampled value)])` — the caller
    /// applies these to the resolved styles and marks the element
    /// dirty. Only properties whose sampled value changed since
    /// the last tick are included.
    pub changed: Vec<(DomId, Vec<(String, AnimatedValue)>)>,
    /// `(element, event type)` — `"transitionend"` /
    /// `"animationend"`, dispatched through the tab's JS.
    pub finished_events: Vec<(DomId, &'static str)>,
    /// WAAPI animation ids that finished this tick, per element —
    /// the tab thread updates the matching `Animation` object's
    /// `playState` / `currentTime` from these.
    pub waapi_finished: Vec<(DomId, u64)>,
}

#[derive(Debug)]
pub struct AnimationEngine {
    transitions: HashMap<DomId, Vec<RunningTransition>>,
    animations: HashMap<DomId, Vec<RunningKeyframes>>,
    /// The resolution context for sampled values (viewport, root
    /// font size) — the tab thread refreshes it when the viewport
    /// changes. Percentages in transform lists resolve against a
    /// zero basis here; layout-time values use the element's box.
    ctx: CalcCtx,
    /// Paused while the tab is hidden (animations freeze; the
    /// clock resumes where it left off, it does not jump).
    paused_since: Option<Instant>,
    accumulated_pause: Duration,
}

impl Default for AnimationEngine {
    fn default() -> Self {
        AnimationEngine {
            transitions: HashMap::new(),
            animations: HashMap::new(),
            ctx: CalcCtx {
                font_size: 16.0,
                root_font_size: 16.0,
                viewport: (0.0, 0.0),
                pct_basis: None,
            },
            paused_since: None,
            accumulated_pause: Duration::ZERO,
        }
    }
}

impl AnimationEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.transitions.is_empty() && self.animations.is_empty()
    }

    /// Refresh the resolution context (viewport / font sizes).
    pub fn set_ctx(&mut self, ctx: CalcCtx) {
        self.ctx = ctx;
    }

    /// Start (or restart) a transition on `id`. A running
    /// transition on the same property is replaced — its current
    /// sampled value becomes the new `from` only when the caller
    /// passes it; the engine itself just swaps the entry.
    pub fn start_transition(
        &mut self,
        id: DomId,
        spec: Transition,
        from: AnimatedValue,
        to: AnimatedValue,
        now: Instant,
    ) {
        let list = self.transitions.entry(id).or_default();
        list.retain(|t| t.property != spec.property);
        list.push(RunningTransition {
            property: spec.property.clone(),
            spec,
            from,
            to,
            started: now,
        });
    }

    /// Start a CSS `animation` on `id`, resolving its keyframe
    /// steps against `ctx` (lengths become px; unresolvable
    /// declarations are dropped from their step). The animation
    /// replaces any running CSS animation of the same name on the
    /// element — WAAPI animations are independent and untouched.
    pub fn start_animation(
        &mut self,
        id: DomId,
        spec: Animation,
        keyframes: &Keyframes,
        base: HashMap<String, AnimatedValue>,
        ctx: &CalcCtx,
        now: Instant,
    ) {
        let steps = resolve_css_wide_steps(normalise_steps(keyframes, ctx), &base);
        if steps.is_empty() {
            return;
        }
        let list = self.animations.entry(id).or_default();
        list.retain(|a| !(a.waapi_id.is_none() && a.name.as_deref() == Some(spec.name.as_str())));
        list.push(RunningKeyframes {
            timing: AnimTiming::from(&spec),
            name: Some(spec.name.clone()),
            steps,
            base,
            started: now,
            paused_at: None,
            accumulated_pause: Duration::ZERO,
            waapi_id: None,
            finish_emitted: false,
        });
    }

    /// Start a WAAPI animation (`Element.animate`). `steps` arrive
    /// already normalised (the tab thread parses the keyframe
    /// objects); `anim_id` is the id the JS side tracks.
    pub fn start_waapi(
        &mut self,
        id: DomId,
        anim_id: u64,
        timing: AnimTiming,
        steps: Vec<(f32, Vec<(String, AnimatedValue)>)>,
        base: HashMap<String, AnimatedValue>,
        now: Instant,
    ) {
        let steps = resolve_css_wide_steps(steps, &base);
        if steps.is_empty() {
            return;
        }
        let list = self.animations.entry(id).or_default();
        list.retain(|a| a.waapi_id != Some(anim_id));
        list.push(RunningKeyframes {
            timing,
            name: None,
            steps,
            base,
            started: now,
            paused_at: None,
            accumulated_pause: Duration::ZERO,
            waapi_id: Some(anim_id),
            finish_emitted: false,
        });
    }

    /// The entry matching `pred` on `id`, if any.
    fn find_entry_mut(
        &mut self,
        id: DomId,
        pred: impl Fn(&RunningKeyframes) -> bool,
    ) -> Option<&mut RunningKeyframes> {
        self.animations.get_mut(&id)?.iter_mut().find(|a| pred(a))
    }

    /// Elapsed seconds for one entry at effective time `now`,
    /// less its own paused intervals (a paused entry is frozen).
    fn entry_elapsed(a: &RunningKeyframes, now: Instant) -> f32 {
        let end = a.paused_at.unwrap_or(now);
        end.saturating_duration_since(a.started)
            .saturating_sub(a.accumulated_pause)
            .as_secs_f32()
    }

    /// Total active seconds of one entry's iterations (`INFINITY`
    /// for an infinite count).
    fn entry_total(a: &RunningKeyframes) -> f32 {
        let dur = a.timing.duration.max(0.0);
        match a.timing.iteration_count {
            IterationCount::Finite(n) => dur * n.max(0.0),
            IterationCount::Infinite => f32::INFINITY,
        }
    }

    /// Freeze one WAAPI animation at its current progress.
    pub fn pause_waapi(&mut self, id: DomId, anim_id: u64, now: Instant) -> bool {
        let eff = self.effective_now(now);
        match self.find_entry_mut(id, |a| a.waapi_id == Some(anim_id)) {
            Some(a) if a.paused_at.is_none() => {
                a.paused_at = Some(eff);
                true
            }
            _ => false,
        }
    }

    /// Resume a paused WAAPI animation (the paused interval folds
    /// into its accumulated pause, so it does not jump).
    pub fn resume_waapi(&mut self, id: DomId, anim_id: u64, now: Instant) -> bool {
        let eff = self.effective_now(now);
        match self.find_entry_mut(id, |a| a.waapi_id == Some(anim_id)) {
            Some(a) => match a.paused_at.take() {
                Some(p) => {
                    a.accumulated_pause += eff.saturating_duration_since(p);
                    true
                }
                None => false,
            },
            None => false,
        }
    }

    /// Jump a WAAPI animation to the end of its active interval:
    /// the next `advance` emits the final values and the finish.
    /// A finite animation ends at its total; an infinite one at
    /// the end of its current iteration. Works while paused.
    pub fn finish_waapi(&mut self, id: DomId, anim_id: u64, now: Instant) -> bool {
        let eff = self.effective_now(now);
        let Some(a) = self.find_entry_mut(id, |a| a.waapi_id == Some(anim_id)) else {
            return false;
        };
        let dur = a.timing.duration.max(0.0);
        let target = {
            let total = Self::entry_total(a);
            if total.is_finite() {
                total
            } else if dur > 0.0 {
                let elapsed = Self::entry_elapsed(a, eff) - a.timing.delay;
                (elapsed / dur).floor().max(0.0).mul_add(dur, dur)
            } else {
                0.0
            }
        };
        // Rewind `started` so the entry's elapsed time equals
        // `delay + target` at `eff` (paused time excluded).
        let want = a.timing.delay + target;
        a.started = eff - a.accumulated_pause - Duration::from_secs_f32(want.max(0.0));
        a.paused_at = None;
        a.finish_emitted = false;
        true
    }

    /// Seek a WAAPI animation to `current_time_ms` (record 175:
    /// `animation.currentTime = t` — the WPT interpolation
    /// harness samples midpoints exactly this way, and the seek
    /// previously never reached the engine). The seek sets the
    /// entry's local time (delay phase included, per WAAPI), so
    /// the next `advance` samples at that point. A paused entry
    /// stays paused at the sought time; a finished entry
    /// re-arms so seeking back before the end samples again.
    pub fn seek_waapi(
        &mut self,
        id: DomId,
        anim_id: u64,
        current_time_ms: f32,
        now: Instant,
    ) -> bool {
        let eff = self.effective_now(now);
        let Some(a) = self.find_entry_mut(id, |a| a.waapi_id == Some(anim_id)) else {
            return false;
        };
        let want = (current_time_ms / 1000.0).max(0.0);
        let end = a.paused_at.unwrap_or(eff);
        a.started = end - a.accumulated_pause - Duration::from_secs_f32(want);
        a.finish_emitted = false;
        true
    }

    /// True while a transition on `property` is running on `id`
    /// (record 175: the host dedupes transition starts the
    /// style flush and the frame tick both report).
    pub fn has_transition(&self, id: DomId, property: &str) -> bool {
        self.transitions
            .get(&id)
            .is_some_and(|list| list.iter().any(|t| t.property == property))
    }

    /// True while a CSS animation named `name` is running on
    /// `id` (record 175, same dedupe as [`Self::has_transition`]).
    pub fn has_css_animation(&self, id: DomId, name: &str) -> bool {
        self.animations.get(&id).is_some_and(|list| {
            list.iter()
                .any(|a| a.waapi_id.is_none() && a.name.as_deref() == Some(name))
        })
    }

    /// Cancel a WAAPI animation by id; returns its underlying base
    /// values when it was running (the caller restores them — fill
    /// `none` semantics), or `None` when it was not running.
    pub fn cancel_waapi(
        &mut self,
        id: DomId,
        anim_id: u64,
    ) -> Option<HashMap<String, AnimatedValue>> {
        let list = self.animations.get_mut(&id)?;
        let pos = list.iter().position(|a| a.waapi_id == Some(anim_id))?;
        Some(list.remove(pos).base)
    }

    /// Freeze one CSS animation by name at its current progress.
    pub fn pause_css(&mut self, id: DomId, name: &str, now: Instant) -> bool {
        let eff = self.effective_now(now);
        match self.find_entry_mut(id, |a| {
            a.waapi_id.is_none() && a.name.as_deref() == Some(name)
        }) {
            Some(a) if a.paused_at.is_none() => {
                a.paused_at = Some(eff);
                true
            }
            _ => false,
        }
    }

    /// Resume a paused CSS animation by name.
    pub fn resume_css(&mut self, id: DomId, name: &str, now: Instant) -> bool {
        let eff = self.effective_now(now);
        match self.find_entry_mut(id, |a| {
            a.waapi_id.is_none() && a.name.as_deref() == Some(name)
        }) {
            Some(a) => match a.paused_at.take() {
                Some(p) => {
                    a.accumulated_pause += eff.saturating_duration_since(p);
                    true
                }
                None => false,
            },
            None => false,
        }
    }

    /// Jump a CSS animation by name to the end of its active
    /// interval (same rule as [`Self::finish_waapi`]).
    pub fn finish_css(&mut self, id: DomId, name: &str, now: Instant) -> bool {
        let eff = self.effective_now(now);
        let Some(a) = self.find_entry_mut(id, |a| {
            a.waapi_id.is_none() && a.name.as_deref() == Some(name)
        }) else {
            return false;
        };
        let dur = a.timing.duration.max(0.0);
        let target = {
            let total = Self::entry_total(a);
            if total.is_finite() {
                total
            } else if dur > 0.0 {
                let elapsed = Self::entry_elapsed(a, eff) - a.timing.delay;
                (elapsed / dur).floor().max(0.0).mul_add(dur, dur)
            } else {
                0.0
            }
        };
        let want = a.timing.delay + target;
        a.started = eff - a.accumulated_pause - Duration::from_secs_f32(want.max(0.0));
        a.paused_at = None;
        a.finish_emitted = false;
        true
    }

    /// Cancel a CSS animation by name; returns its underlying base
    /// values when it was running.
    pub fn cancel_css(&mut self, id: DomId, name: &str) -> Option<HashMap<String, AnimatedValue>> {
        let list = self.animations.get_mut(&id)?;
        let pos = list
            .iter()
            .position(|a| a.waapi_id.is_none() && a.name.as_deref() == Some(name))?;
        Some(list.remove(pos).base)
    }

    /// Drop every running transition/animation on `id` (element
    /// removed, style reset).
    pub fn cancel_for(&mut self, id: DomId) {
        self.transitions.remove(&id);
        self.animations.remove(&id);
    }

    /// Drop everything — the navigation boundary.
    pub fn clear(&mut self) {
        self.transitions.clear();
        self.animations.clear();
        self.paused_since = None;
        self.accumulated_pause = Duration::ZERO;
    }

    /// Freeze the clock (tab hidden). `advance` keeps returning
    /// the frozen values until [`resume`](Self::resume).
    pub fn pause(&mut self, now: Instant) {
        if self.paused_since.is_none() {
            self.paused_since = Some(now);
        }
    }

    /// Resume the clock: the paused interval is added to the
    /// accumulated pause, so no animation jumps.
    pub fn resume(&mut self, now: Instant) {
        if let Some(since) = self.paused_since.take() {
            self.accumulated_pause += now.saturating_duration_since(since);
        }
    }

    /// The monotonic clock the engine samples against: wall time
    /// minus every paused interval.
    fn effective_now(&self, now: Instant) -> Instant {
        let mut eff = now - self.accumulated_pause;
        if let Some(since) = self.paused_since {
            // Frozen at the pause point.
            eff = since - self.accumulated_pause;
        }
        eff
    }

    /// Advance to `now`, sampling every running transition and
    /// animation from the monotonic clock. Finished entries are
    /// removed; their final values and events are reported once.
    pub fn advance(&mut self, now: Instant) -> EngineOutcome {
        self.advance_filtered(now, None)
    }

    /// Advance only one element's entries (record 175: a
    /// `getComputedStyle` read samples the element it reads,
    /// not every running transition/animation in the document
    /// — the WPT harness parks 168 and reads each in turn).
    pub fn advance_element(&mut self, id: DomId, now: Instant) -> EngineOutcome {
        self.advance_filtered(now, Some(id))
    }

    fn advance_filtered(&mut self, now: Instant, only: Option<DomId>) -> EngineOutcome {
        let now = self.effective_now(now);
        let mut out = EngineOutcome::default();

        // Transitions.
        let mut empty_t = Vec::new();
        for (id, list) in self.transitions.iter_mut() {
            if only.is_some_and(|only| only != *id) {
                continue;
            }
            let mut i = 0;
            while i < list.len() {
                let tr = &list[i];
                let elapsed =
                    now.saturating_duration_since(tr.started).as_secs_f32() - tr.spec.delay;
                if elapsed < 0.0 {
                    i += 1;
                    continue;
                }
                let dur = tr.spec.duration.max(0.0);
                if dur <= 0.0 || elapsed >= dur {
                    let value = tr.to.clone();
                    let prop = tr.property.clone();
                    push_changed(&mut out.changed, *id, prop, value);
                    out.finished_events.push((*id, "transitionend"));
                    list.remove(i);
                } else {
                    let p = tr.spec.timing.sample(elapsed / dur);
                    let prop = tr.property.clone();
                    let value = tr.from.lerp(&tr.to, p, &self.ctx).unwrap_or_else(|| {
                        // Record 130: discrete pairs (keywords)
                        // flip through `discrete_sample`, which
                        // applies the `visibility` special rule.
                        discrete_sample(&prop, &tr.from, &tr.to, p)
                    });
                    push_changed(&mut out.changed, *id, prop, value);
                    i += 1;
                }
            }
            if list.is_empty() {
                empty_t.push(*id);
            }
        }
        for id in empty_t {
            self.transitions.remove(&id);
        }

        // Keyframe animations (CSS + WAAPI share the machine).
        let mut empty_a = Vec::new();
        for (id, list) in self.animations.iter_mut() {
            if only.is_some_and(|only| only != *id) {
                continue;
            }
            let mut i = 0;
            while i < list.len() {
                let a = &mut list[i];
                let ctx = self.ctx;
                let local = Self::entry_elapsed(a, now) - a.timing.delay;
                let dur = a.timing.duration.max(0.0);
                let total = Self::entry_total(a);
                if local < 0.0 {
                    // In the delay: fill backwards/both shows the
                    // first keyframe, otherwise nothing applies.
                    if matches!(a.timing.fill_mode, FillMode::Backwards | FillMode::Both) {
                        let vals = first_step_values(a);
                        push_changed_many(&mut out.changed, *id, vals);
                    }
                    i += 1;
                    continue;
                }
                if dur <= 0.0 || local >= total {
                    // Finished: hold the last keyframe under a
                    // forwards fill, else return to the base
                    // values — exactly once.
                    if !a.finish_emitted {
                        let vals =
                            if matches!(a.timing.fill_mode, FillMode::Forwards | FillMode::Both) {
                                last_step_values(a)
                            } else {
                                a.base.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                            };
                        push_changed_many(&mut out.changed, *id, vals);
                        match a.waapi_id {
                            Some(wid) => out.waapi_finished.push((*id, wid)),
                            None => out.finished_events.push((*id, "animationend")),
                        }
                        a.finish_emitted = true;
                    }
                    list.remove(i);
                    continue;
                }
                let iteration = (local / dur).floor();
                let mut frac = local / dur - iteration;
                frac = match a.timing.direction {
                    AnimationDirection::Normal => frac,
                    AnimationDirection::Reverse => 1.0 - frac,
                    AnimationDirection::Alternate => {
                        if (iteration as u64).is_multiple_of(2) {
                            frac
                        } else {
                            1.0 - frac
                        }
                    }
                    AnimationDirection::AlternateReverse => {
                        if (iteration as u64).is_multiple_of(2) {
                            1.0 - frac
                        } else {
                            frac
                        }
                    }
                };
                let eased = a.timing.timing.sample(frac);
                let vals = sample_steps(&a.steps, eased, &ctx);
                push_changed_many(&mut out.changed, *id, vals);
                i += 1;
            }
            if list.is_empty() {
                empty_a.push(*id);
            }
        }
        for id in empty_a {
            self.animations.remove(&id);
        }
        out
    }

    /// Snapshot for `getAnimations`: the names of the CSS
    /// animations still running on `id`.
    pub fn running_css_animations(&self, id: DomId) -> Vec<String> {
        self.animations
            .get(&id)
            .map(|list| {
                list.iter()
                    .filter(|a| a.waapi_id.is_none())
                    .filter_map(|a| a.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// WAAPI state for `getAnimations`: `(anim_id, running)` per
    /// WAAPI entry on `id`.
    pub fn waapi_ids(&self, id: DomId) -> Vec<u64> {
        self.animations
            .get(&id)
            .map(|list| list.iter().filter_map(|a| a.waapi_id).collect())
            .unwrap_or_default()
    }
}

/// Append one sampled value to the outcome, merging with an
/// earlier entry for the same element.
fn push_changed(
    changed: &mut Vec<(DomId, Vec<(String, AnimatedValue)>)>,
    id: DomId,
    property: String,
    value: AnimatedValue,
) {
    if let Some((_, vals)) = changed.iter_mut().find(|(e, _)| *e == id) {
        vals.push((property, value));
    } else {
        changed.push((id, vec![(property, value)]));
    }
}

fn push_changed_many(
    changed: &mut Vec<(DomId, Vec<(String, AnimatedValue)>)>,
    id: DomId,
    values: Vec<(String, AnimatedValue)>,
) {
    for (prop, value) in values {
        push_changed(changed, id, prop, value);
    }
}

/// Resolve CSS-wide keywords in keyframe values (record 175):
/// `from { border-left-style: initial }` and the WAAPI
/// equivalent carry the bare keyword through parsing, and
/// sampling it verbatim would report `"initial"` as the
/// computed value. `initial` resolves to the property's
/// initial value (the discrete set plus `opacity` /
/// `font-size` / `transform` are modelled; anything else
/// falls back to the underlying base value), and
/// `inherit` / `unset` / `revert` resolve to the base value
/// (the underlying style is the best available approximation
/// of the inherited one here). A keyword with no base and no
/// modelled initial is left as-is.
fn resolve_css_wide_steps(
    steps: Vec<(f32, Vec<(String, AnimatedValue)>)>,
    base: &HashMap<String, AnimatedValue>,
) -> Vec<(f32, Vec<(String, AnimatedValue)>)> {
    steps
        .into_iter()
        .map(|(offset, vals)| {
            let vals = vals
                .into_iter()
                .map(|(prop, val)| {
                    let resolved = match &val {
                        AnimatedValue::Keyword(k) if k == "initial" => {
                            initial_animated_value(&prop)
                                .or_else(|| base.get(&prop).cloned())
                                .unwrap_or(val)
                        }
                        AnimatedValue::Keyword(k)
                            if matches!(k.as_str(), "inherit" | "unset" | "revert") =>
                        {
                            base.get(&prop).cloned().unwrap_or(val)
                        }
                        _ => val,
                    };
                    (prop, resolved)
                })
                .collect();
            (offset, vals)
        })
        .collect()
}

/// The initial value of an animatable property, for
/// [`resolve_css_wide_steps`]. `None` when the initial value
/// is not modelled as an [`AnimatedValue`] (the `auto`
/// lengths, colours).
fn initial_animated_value(property: &str) -> Option<AnimatedValue> {
    let keyword = |k: &str| Some(AnimatedValue::Keyword(k.to_string()));
    match property {
        "opacity" => Some(AnimatedValue::Number(1.0)),
        "font-size" => Some(AnimatedValue::Number(16.0)),
        "transform" => Some(AnimatedValue::Transform(Vec::new())),
        "visibility" => keyword("visible"),
        "float" | "clear" => keyword("none"),
        "border-collapse" => keyword("separate"),
        "empty-cells" => keyword("show"),
        "isolation" => keyword("auto"),
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            keyword("none")
        }
        _ => None,
    }
}

/// Normalise a parsed `@keyframes` rule into sorted
/// `(offset, [(property, value)])` steps: `from` = 0, `to` = 1,
/// multiple selectors on one step expand to one entry each,
/// duplicate offsets merge (later declarations win).
fn normalise_steps(
    keyframes: &Keyframes,
    ctx: &CalcCtx,
) -> Vec<(f32, Vec<(String, AnimatedValue)>)> {
    let mut steps: Vec<(f32, Vec<(String, AnimatedValue)>)> = Vec::new();
    for step in &keyframes.steps {
        let values: Vec<(String, AnimatedValue)> = step
            .declarations
            .iter()
            .filter_map(|d| {
                AnimatedValue::from_value(&d.value, ctx).map(|v| (d.property.clone(), v))
            })
            .collect();
        if values.is_empty() {
            continue;
        }
        for sel in &step.selectors {
            let offset = match sel {
                KeyframeSelector::From => 0.0,
                KeyframeSelector::To => 1.0,
                KeyframeSelector::Percentage(p) => (*p / 100.0).clamp(0.0, 1.0),
            };
            if let Some((_, existing)) = steps.iter_mut().find(|(o, _)| (*o - offset).abs() < 1e-6)
            {
                for (prop, val) in &values {
                    if let Some((_, old)) = existing.iter_mut().find(|(p, _)| *p == *prop) {
                        *old = val.clone();
                    } else {
                        existing.push((prop.clone(), val.clone()));
                    }
                }
            } else {
                steps.push((offset, values.clone()));
            }
        }
    }
    steps.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    steps
}

/// Sample the normalised steps at eased progress `e`: per
/// property, bracket its own (offset, value) timeline and
/// interpolate; before the first defined offset the first value
/// holds, after the last the last value holds.
fn sample_steps(
    steps: &[(f32, Vec<(String, AnimatedValue)>)],
    e: f32,
    ctx: &CalcCtx,
) -> Vec<(String, AnimatedValue)> {
    let mut props: HashMap<String, Vec<(f32, AnimatedValue)>> = HashMap::new();
    for (offset, values) in steps {
        for (prop, val) in values {
            props
                .entry(prop.clone())
                .or_default()
                .push((*offset, val.clone()));
        }
    }
    let mut out = Vec::new();
    for (prop, timeline) in props {
        let mut timeline = timeline;
        timeline.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let value = if e <= timeline[0].0 {
            timeline[0].1.clone()
        } else if e >= timeline[timeline.len() - 1].0 {
            timeline[timeline.len() - 1].1.clone()
        } else {
            let mut val = timeline[timeline.len() - 1].1.clone();
            for w in timeline.windows(2) {
                let (o0, v0) = &w[0];
                let (o1, v1) = &w[1];
                if e >= *o0 && e <= *o1 {
                    let t = if (*o1 - *o0).abs() < 1e-6 {
                        1.0
                    } else {
                        (e - *o0) / (*o1 - *o0)
                    };
                    val = v0.lerp(v1, t, ctx).unwrap_or_else(|| {
                        // Record 130: discrete pairs (keywords)
                        // flip through `discrete_sample`, which
                        // applies the `visibility` special rule.
                        discrete_sample(&prop, v0, v1, t)
                    });
                    break;
                }
            }
            val
        };
        out.push((prop, value));
    }
    out
}

fn first_step_values(a: &RunningKeyframes) -> Vec<(String, AnimatedValue)> {
    a.steps
        .first()
        .map(|(_, vals)| vals.clone())
        .unwrap_or_default()
}

fn last_step_values(a: &RunningKeyframes) -> Vec<(String, AnimatedValue)> {
    a.steps
        .last()
        .map(|(_, vals)| vals.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluto_css::{Easing, Keyframes, Stylesheet, TransitionBehavior};

    fn ctx() -> CalcCtx {
        CalcCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport: (800.0, 600.0),
            pct_basis: None,
        }
    }

    /// Read a numeric sampled value regardless of whether it
    /// arrived as `Number` (style snapshot) or `Length`
    /// (`opacity: 0` parses as a bare-zero length).
    fn num(v: &AnimatedValue) -> f32 {
        match v {
            AnimatedValue::Number(n) | AnimatedValue::Length(n) => *n,
            other => panic!("not numeric: {other:?}"),
        }
    }

    /// A real element id from a tiny parsed document.
    fn test_dom_id() -> DomId {
        let dom = pluto_html::parse("<div></div>");
        crate::find_element(&dom, dom.root().unwrap(), "div").unwrap()
    }

    fn opacity_frames() -> Keyframes {
        let mut sheet =
            Stylesheet::parse("@keyframes fade { from { opacity: 0; } to { opacity: 1; } }");
        sheet.keyframes.drain(..).next().expect("one rule")
    }

    /// Rec 11: progress comes from the monotonic clock, never
    /// from counting ticks — sampling at exact offsets lands on
    /// exact values however many ticks elapsed between samples.
    #[test]
    fn transition_samples_from_monotonic_time() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "opacity".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Number(0.0),
            AnimatedValue::Number(1.0),
            start,
        );
        // One sample 250 ms in — not "16 ticks later".
        let out = engine.advance(start + Duration::from_millis(250));
        assert_eq!(out.changed.len(), 1);
        assert_eq!(out.finished_events.len(), 0);
        let (_, vals) = &out.changed[0];
        assert_eq!(vals.len(), 1);
        assert!((num(&vals[0].1) - 0.25).abs() < 1e-6);
        let out = engine.advance(start + Duration::from_millis(1000));
        assert_eq!(out.finished_events, vec![(id, "transitionend")]);
        assert!(engine.is_empty());
    }

    #[test]
    fn transition_delay_holds_from_value() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "opacity".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.5,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Number(0.0),
            AnimatedValue::Number(1.0),
            start,
        );
        // Still in the delay: nothing reported.
        let out = engine.advance(start + Duration::from_millis(250));
        assert!(out.changed.is_empty());
        // 250 ms into the 1 s run: 0.25.
        let out = engine.advance(start + Duration::from_millis(750));
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn transition_easing_shapes_progress() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "opacity".to_string(),
                duration: 1.0,
                timing: Easing::EaseIn,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Number(0.0),
            AnimatedValue::Number(1.0),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(500));
        let (_, vals) = &out.changed[0];
        let v = num(&vals[0].1);
        assert!(v < 0.5, "ease-in at halfway is below 0.5: {v}");
        assert!(v > 0.0);
    }

    #[test]
    fn keyframe_animation_interpolates_and_ends() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        let frames = opacity_frames();
        let mut base = HashMap::new();
        base.insert("opacity".to_string(), AnimatedValue::Number(0.0));
        engine.start_animation(
            id,
            Animation {
                name: "fade".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                iteration_count: IterationCount::Finite(1.0),
                direction: AnimationDirection::Normal,
                fill_mode: FillMode::None,
                play_state: pluto_css::PlayState::Running,
            },
            &frames,
            base,
            &ctx(),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(500));
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.5).abs() < 1e-6);
        // Past the end with fill none: back to the base value,
        // plus the animationend event.
        let out = engine.advance(start + Duration::from_millis(1000));
        assert_eq!(out.finished_events, vec![(id, "animationend")]);
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.0).abs() < 1e-6);
        assert!(engine.is_empty());
    }

    #[test]
    fn keyframe_animation_fill_forwards_holds_last_value() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        let frames = opacity_frames();
        let mut base = HashMap::new();
        base.insert("opacity".to_string(), AnimatedValue::Number(0.0));
        engine.start_animation(
            id,
            Animation {
                name: "fade".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                iteration_count: IterationCount::Finite(1.0),
                direction: AnimationDirection::Normal,
                fill_mode: FillMode::Forwards,
                play_state: pluto_css::PlayState::Running,
            },
            &frames,
            base,
            &ctx(),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(1500));
        assert_eq!(out.finished_events, vec![(id, "animationend")]);
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn animation_alternate_reverses_second_iteration() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        let frames = opacity_frames();
        engine.start_animation(
            id,
            Animation {
                name: "fade".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                iteration_count: IterationCount::Finite(2.0),
                direction: AnimationDirection::Alternate,
                fill_mode: FillMode::None,
                play_state: pluto_css::PlayState::Running,
            },
            &frames,
            HashMap::new(),
            &ctx(),
            start,
        );
        // 1.5 s in = halfway through the reversed second
        // iteration: 0.5 again, coming down.
        let out = engine.advance(start + Duration::from_millis(1500));
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn paused_engine_does_not_advance() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "opacity".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Number(0.0),
            AnimatedValue::Number(1.0),
            start,
        );
        engine.pause(start + Duration::from_millis(100));
        // 900 ms of wall time pass while paused: the sample is
        // still the frozen 100 ms value.
        let out = engine.advance(start + Duration::from_millis(1000));
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.1).abs() < 1e-6);
        // Resume: the clock continues from 100 ms, not from 1000.
        engine.resume(start + Duration::from_millis(1000));
        let out = engine.advance(start + Duration::from_millis(1200));
        let (_, vals) = &out.changed[0];
        assert!((num(&vals[0].1) - 0.3).abs() < 1e-6);
    }

    #[test]
    fn clear_removes_all_animations() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "opacity".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Number(0.0),
            AnimatedValue::Number(1.0),
            start,
        );
        engine.clear();
        assert!(engine.is_empty());
        assert!(
            engine
                .advance(start + Duration::from_millis(500))
                .changed
                .is_empty()
        );
    }

    #[test]
    fn transform_list_lerps_translate() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "transform".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Transform(vec![TransformFunction::TranslateX(CssLength::Px(0.0))]),
            AnimatedValue::Transform(vec![TransformFunction::TranslateX(CssLength::Px(100.0))]),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(500));
        let (_, vals) = &out.changed[0];
        assert_eq!(vals[0].1.to_css(), "matrix(1, 0, 0, 1, 50, 0)");
    }

    #[test]
    fn record181_transform_3d_interpolation() {
        let ctx = ctx();
        let lerp = |a: Vec<TransformFunction>, b: Vec<TransformFunction>, t: f32| {
            AnimatedValue::Transform(a)
                .lerp(&AnimatedValue::Transform(b), t, &ctx)
                .expect("interpolable")
        };
        // Matching 3D lists: midpoint component-wise.
        let mid = lerp(
            vec![TransformFunction::Translate3d(
                CssLength::Px(0.0),
                CssLength::Px(0.0),
                CssLength::Px(0.0),
            )],
            vec![TransformFunction::Translate3d(
                CssLength::Px(100.0),
                CssLength::Px(50.0),
                CssLength::Px(200.0),
            )],
            0.5,
        );
        assert_eq!(
            mid,
            AnimatedValue::Transform(vec![TransformFunction::Translate3d(
                CssLength::Px(50.0),
                CssLength::Px(25.0),
                CssLength::Px(100.0),
            )])
        );
        // Computed serialization mid-transition is matrix3d.
        assert_eq!(
            mid.to_css(),
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 50, 25, 100, 1)"
        );
        // rotateX midpoint.
        let mid = lerp(
            vec![TransformFunction::RotateX(0.0)],
            vec![TransformFunction::RotateX(90.0)],
            0.5,
        );
        assert_eq!(
            mid,
            AnimatedValue::Transform(vec![TransformFunction::RotateX(45.0)])
        );
        // Equivalence: translate -> translate3d, none -> scale3d.
        let mid = lerp(
            vec![TransformFunction::Translate(
                CssLength::Px(0.0),
                CssLength::Px(0.0),
            )],
            vec![TransformFunction::Translate3d(
                CssLength::Px(10.0),
                CssLength::Px(20.0),
                CssLength::Px(30.0),
            )],
            0.5,
        );
        assert_eq!(
            mid,
            AnimatedValue::Transform(vec![TransformFunction::Translate3d(
                CssLength::Px(5.0),
                CssLength::Px(10.0),
                CssLength::Px(15.0),
            )])
        );
        let mid = lerp(vec![], vec![TransformFunction::Scale3d(3.0, 3.0, 3.0)], 0.5);
        assert_eq!(
            mid,
            AnimatedValue::Transform(vec![TransformFunction::Scale3d(2.0, 2.0, 2.0)])
        );
        // Mismatched lists fall back to a matrix3d lerp (not
        // discrete): translateX(100px) vs rotateY(90deg) at
        // t=0.5 has e = 50 in the composed matrix.
        let mid = lerp(
            vec![TransformFunction::TranslateX(CssLength::Px(100.0))],
            vec![TransformFunction::RotateY(90.0)],
            0.5,
        );
        match &mid {
            AnimatedValue::Transform(list)
                if matches!(list.as_slice(), [TransformFunction::Matrix3d(_)]) =>
            {
                let TransformFunction::Matrix3d(m) = list[0] else {
                    unreachable!()
                };
                assert!((m[12] - 50.0).abs() < 1e-5, "{m:?}");
            }
            other => panic!("expected Matrix3d fallback, got {other:?}"),
        }
    }

    #[test]
    fn waapi_animation_reports_finish_by_id() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_waapi(
            id,
            7,
            AnimTiming {
                duration: 1.0,
                delay: 0.0,
                timing: Easing::Linear,
                iteration_count: IterationCount::Finite(1.0),
                direction: AnimationDirection::Normal,
                fill_mode: FillMode::None,
            },
            vec![
                (
                    0.0,
                    vec![("opacity".to_string(), AnimatedValue::Number(0.0))],
                ),
                (
                    1.0,
                    vec![("opacity".to_string(), AnimatedValue::Number(1.0))],
                ),
            ],
            HashMap::new(),
            start,
        );
        assert_eq!(engine.waapi_ids(id), vec![7]);
        let out = engine.advance(start + Duration::from_millis(1000));
        assert_eq!(out.waapi_finished, vec![(id, 7)]);
        assert!(out.finished_events.is_empty());
        assert!(engine.cancel_waapi(id, 7).is_none());
    }

    fn waapi_timing(duration: f32) -> AnimTiming {
        AnimTiming {
            duration,
            delay: 0.0,
            timing: Easing::Linear,
            iteration_count: IterationCount::Finite(1.0),
            direction: AnimationDirection::Normal,
            fill_mode: FillMode::None,
        }
    }

    fn opacity_steps() -> Vec<(f32, Vec<(String, AnimatedValue)>)> {
        vec![
            (
                0.0,
                vec![("opacity".to_string(), AnimatedValue::Number(0.0))],
            ),
            (
                1.0,
                vec![("opacity".to_string(), AnimatedValue::Number(1.0))],
            ),
        ]
    }

    fn sampled_opacity(out: &EngineOutcome, id: DomId) -> Option<f32> {
        out.changed
            .iter()
            .find(|(e, _)| *e == id)
            .and_then(|(_, vals)| {
                vals.iter()
                    .find(|(p, _)| p == "opacity")
                    .map(|(_, v)| num(v))
            })
    }

    /// Rec 11: pausing a WAAPI animation freezes its progress at
    /// the pause point (later wall time changes nothing); resuming
    /// continues from there — the paused interval never counts.
    #[test]
    fn waapi_pause_freezes_and_resume_continues() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_waapi(
            id,
            3,
            waapi_timing(1.0),
            opacity_steps(),
            HashMap::new(),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(500));
        assert!((sampled_opacity(&out, id).unwrap() - 0.5).abs() < 1e-6);
        assert!(engine.pause_waapi(id, 3, start + Duration::from_millis(500)));
        let out = engine.advance(start + Duration::from_millis(1400));
        assert!((sampled_opacity(&out, id).unwrap() - 0.5).abs() < 1e-6);
        assert!(engine.resume_waapi(id, 3, start + Duration::from_millis(1400)));
        let out = engine.advance(start + Duration::from_millis(1900));
        assert_eq!(out.waapi_finished, vec![(id, 3)]);
        assert!(engine.waapi_ids(id).is_empty());
    }

    /// Rec 11: `finish()` jumps to the end of the active interval
    /// — the next tick reports the finish (and the final value
    /// under a forwards fill, or the base under fill `none`).
    #[test]
    fn waapi_finish_jumps_to_end() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_waapi(
            id,
            9,
            waapi_timing(1.0),
            opacity_steps(),
            HashMap::new(),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(200));
        assert!((sampled_opacity(&out, id).unwrap() - 0.2).abs() < 1e-6);
        assert!(engine.finish_waapi(id, 9, start + Duration::from_millis(200)));
        let out = engine.advance(start + Duration::from_millis(210));
        assert_eq!(out.waapi_finished, vec![(id, 9)]);
        assert!(engine.waapi_ids(id).is_empty());
    }

    /// Rec 11: cancelling a WAAPI animation hands its underlying
    /// base values back, so the caller can restore them.
    #[test]
    fn waapi_cancel_returns_base_values() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        let mut base = HashMap::new();
        base.insert("opacity".to_string(), AnimatedValue::Number(0.3));
        engine.start_waapi(id, 5, waapi_timing(1.0), opacity_steps(), base, start);
        let base = engine.cancel_waapi(id, 5).expect("running");
        assert!((num(&base["opacity"]) - 0.3).abs() < 1e-6);
        assert!(engine.waapi_ids(id).is_empty());
        assert!(engine.cancel_waapi(id, 5).is_none());
    }

    /// Rec 11: CSS animations pause/resume/finish by name — same
    /// machine as WAAPI, keyed on the animation name instead.
    #[test]
    fn css_pause_resume_and_finish_by_name() {
        use pluto_css::{Animation, PlayState};
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        let frames = opacity_frames();
        let spec = Animation {
            name: "fade".to_string(),
            duration: 1.0,
            timing: Easing::Linear,
            delay: 0.0,
            iteration_count: IterationCount::Finite(1.0),
            direction: AnimationDirection::Normal,
            fill_mode: FillMode::None,
            play_state: PlayState::Running,
        };
        engine.start_animation(id, spec, &frames, HashMap::new(), &ctx(), start);
        assert_eq!(engine.running_css_animations(id), vec!["fade".to_string()]);
        let out = engine.advance(start + Duration::from_millis(400));
        assert!((sampled_opacity(&out, id).unwrap() - 0.4).abs() < 1e-6);
        assert!(engine.pause_css(id, "fade", start + Duration::from_millis(400)));
        let out = engine.advance(start + Duration::from_millis(900));
        assert!((sampled_opacity(&out, id).unwrap() - 0.4).abs() < 1e-6);
        assert!(engine.resume_css(id, "fade", start + Duration::from_millis(900)));
        assert!(engine.finish_css(id, "fade", start + Duration::from_millis(1000)));
        let out = engine.advance(start + Duration::from_millis(1010));
        assert_eq!(out.finished_events, vec![(id, "animationend")]);
        assert!(engine.running_css_animations(id).is_empty());
        assert!(!engine.pause_css(id, "fade", start + Duration::from_millis(1010)));
    }

    // Record 130: discrete animation interpolation.
    fn kw(v: &AnimatedValue) -> &str {
        match v {
            AnimatedValue::Keyword(k) => k,
            other => panic!("not a keyword: {other:?}"),
        }
    }

    fn sampled_prop(out: &EngineOutcome, id: DomId, prop: &str) -> Option<AnimatedValue> {
        out.changed
            .iter()
            .find(|(e, _)| *e == id)
            .and_then(|(_, vals)| vals.iter().find(|(p, _)| p == prop).map(|(_, v)| v.clone()))
    }

    #[test]
    fn discrete_sample_visibility_rule() {
        let visible = AnimatedValue::Keyword("visible".to_string());
        let hidden = AnimatedValue::Keyword("hidden".to_string());
        let collapse = AnimatedValue::Keyword("collapse".to_string());
        // Visible→hidden stays visible for any interior progress.
        assert_eq!(
            kw(&discrete_sample("visibility", &visible, &hidden, 0.1)),
            "visible"
        );
        assert_eq!(
            kw(&discrete_sample("visibility", &visible, &hidden, 0.9)),
            "visible"
        );
        assert_eq!(
            kw(&discrete_sample("visibility", &visible, &hidden, 0.0)),
            "visible"
        );
        assert_eq!(
            kw(&discrete_sample("visibility", &visible, &hidden, 1.0)),
            "hidden"
        );
        // Hidden→visible becomes visible immediately.
        assert_eq!(
            kw(&discrete_sample("visibility", &hidden, &visible, 0.1)),
            "visible"
        );
        // Neither endpoint visible: plain flip at 0.5.
        assert_eq!(
            kw(&discrete_sample("visibility", &collapse, &hidden, 0.4)),
            "collapse"
        );
        assert_eq!(
            kw(&discrete_sample("visibility", &collapse, &hidden, 0.6)),
            "hidden"
        );
    }

    #[test]
    fn discrete_sample_plain_flip() {
        let left = AnimatedValue::Keyword("left".to_string());
        let right = AnimatedValue::Keyword("right".to_string());
        assert_eq!(kw(&discrete_sample("float", &left, &right, 0.49)), "left");
        assert_eq!(kw(&discrete_sample("float", &left, &right, 0.5)), "right");
        assert_eq!(kw(&discrete_sample("float", &left, &right, 0.99)), "right");
    }

    #[test]
    fn keyword_from_value() {
        let ctx = ctx();
        assert_eq!(
            AnimatedValue::from_value(&Value::Keyword("hidden".to_string()), &ctx),
            Some(AnimatedValue::Keyword("hidden".to_string()))
        );
        // A non-numeric raw value becomes a keyword; a numeric
        // raw value still becomes a number.
        assert_eq!(
            AnimatedValue::from_value(&Value::Raw("solid".to_string()), &ctx),
            Some(AnimatedValue::Keyword("solid".to_string()))
        );
        assert_eq!(
            AnimatedValue::from_value(&Value::Raw("1.5".to_string()), &ctx),
            Some(AnimatedValue::Number(1.5))
        );
        // Keywords never interpolate: lerp returns None.
        let a = AnimatedValue::Keyword("left".to_string());
        let b = AnimatedValue::Keyword("right".to_string());
        assert_eq!(a.lerp(&b, 0.5, &ctx), None);
    }

    #[test]
    fn discrete_transition_visibility_stays_visible_until_end() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "visibility".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::Normal,
            },
            AnimatedValue::Keyword("visible".to_string()),
            AnimatedValue::Keyword("hidden".to_string()),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(600));
        assert_eq!(
            kw(&sampled_prop(&out, id, "visibility").unwrap()),
            "visible"
        );
        // Past the end the transition completes to `hidden`.
        let out = engine.advance(start + Duration::from_millis(1100));
        assert_eq!(kw(&sampled_prop(&out, id, "visibility").unwrap()), "hidden");
    }

    #[test]
    fn discrete_transition_float_flips_at_half() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_transition(
            id,
            Transition {
                property: "float".to_string(),
                duration: 1.0,
                timing: Easing::Linear,
                delay: 0.0,
                behavior: TransitionBehavior::AllowDiscrete,
            },
            AnimatedValue::Keyword("left".to_string()),
            AnimatedValue::Keyword("right".to_string()),
            start,
        );
        let out = engine.advance(start + Duration::from_millis(400));
        assert_eq!(kw(&sampled_prop(&out, id, "float").unwrap()), "left");
        let out = engine.advance(start + Duration::from_millis(600));
        assert_eq!(kw(&sampled_prop(&out, id, "float").unwrap()), "right");
    }

    #[test]
    fn discrete_style_round_trip() {
        let ctx = ctx();
        let mut style = ComputedStyle::initial();
        style.visibility = crate::Visibility::Hidden;
        style.border_collapse = crate::BorderCollapse::Collapse;
        assert_eq!(
            animated_value_of_style(&style, "visibility", &ctx),
            Some(AnimatedValue::Keyword("hidden".to_string()))
        );
        assert_eq!(
            animated_value_of_style(&style, "border-collapse", &ctx),
            Some(AnimatedValue::Keyword("collapse".to_string()))
        );
        assert_eq!(
            animated_value_of_style(&style, "border-top-style", &ctx),
            Some(AnimatedValue::Keyword("none".to_string()))
        );
        apply_animated_value(
            &mut style,
            "visibility",
            &AnimatedValue::Keyword("visible".to_string()),
        );
        assert_eq!(style.visibility, crate::Visibility::Visible);
        apply_animated_value(
            &mut style,
            "border-left-style",
            &AnimatedValue::Keyword("solid".to_string()),
        );
        assert_eq!(style.border.styles[3], crate::BorderStyle::Solid);
    }

    /// Record 175: a WAAPI seek moves the sampled point, and
    /// discrete keyframes flip at the sought progress. This is
    /// the WPT interpolation harness's sampling shape:
    /// `animate(...)`, `pause()`, `currentTime = half`.
    #[test]
    fn waapi_seek_samples_discrete_flip() {
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_waapi(
            id,
            7,
            AnimTiming {
                duration: 100.0,
                delay: 0.0,
                timing: Easing::Linear,
                iteration_count: IterationCount::Finite(1.0),
                direction: AnimationDirection::Normal,
                fill_mode: FillMode::Forwards,
            },
            vec![
                (
                    0.0,
                    vec![(
                        "border-left-style".to_string(),
                        AnimatedValue::Keyword("initial".to_string()),
                    )],
                ),
                (
                    1.0,
                    vec![(
                        "border-left-style".to_string(),
                        AnimatedValue::Keyword("dotted".to_string()),
                    )],
                ),
            ],
            HashMap::new(),
            start,
        );
        assert!(engine.pause_waapi(id, 7, start));
        // Seek to 30%: still the from value — and `initial`
        // resolved to the property's initial `none`, never the
        // bare keyword.
        assert!(engine.seek_waapi(id, 7, 30_000.0, start));
        let out = engine.advance(start);
        assert_eq!(
            kw(&sampled_prop(&out, id, "border-left-style").unwrap()),
            "none"
        );
        // Seek to 50%: the discrete flip has happened.
        assert!(engine.seek_waapi(id, 7, 50_000.0, start));
        let out = engine.advance(start);
        assert_eq!(
            kw(&sampled_prop(&out, id, "border-left-style").unwrap()),
            "dotted"
        );
        // Seeking an unknown id is a no-op, not a panic.
        assert!(!engine.seek_waapi(id, 99, 0.0, start));
    }

    /// Record 175: CSS keyframes carrying `initial` resolve
    /// against the property's initial value at start.
    #[test]
    fn css_keyframes_initial_keyword_resolves() {
        let mut sheet = Stylesheet::parse(
            "@keyframes bs { from { border-top-style: initial; } \
             to { border-top-style: dotted; } }",
        );
        let kf = sheet.keyframes.drain(..).next().expect("one rule");
        let mut engine = AnimationEngine::new();
        let start = Instant::now();
        let id = test_dom_id();
        engine.start_animation(
            id,
            Animation {
                name: "bs".to_string(),
                duration: 100.0,
                timing: Easing::Linear,
                delay: -30.0,
                iteration_count: IterationCount::Finite(1.0),
                direction: AnimationDirection::Normal,
                fill_mode: FillMode::None,
                play_state: pluto_css::PlayState::Running,
            },
            &kf,
            HashMap::new(),
            &ctx(),
            start,
        );
        assert!(engine.has_css_animation(id, "bs"));
        let out = engine.advance(start);
        assert_eq!(
            kw(&sampled_prop(&out, id, "border-top-style").unwrap()),
            "none"
        );
    }
}

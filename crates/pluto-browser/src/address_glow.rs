//! Address-bar load glow (2026-11-30): the blue glow that traces
//! around the address bar's outline as a page loads, replacing the
//! 3px bottom progress bar (Stage 11 Rec 9 — removed, see `view`
//! in `lib.rs`). The visual spec is the animated mockup Space
//! `address-bar-glow-mockup`, as Joel approved it ("love the
//! address bar glow"):
//!
//! * The glow is a 2px ring 3px outside the address bar's outline,
//!   starting at the top-centre and sweeping clockwise. Its filled
//!   arc length IS the load progress (0% -> 0 deg, 100% -> 360 deg).
//! * The trail runs indigo `#0339F8` -> light `#40E0D0` along the
//!   filled arc; the final ~20 deg ramp to a white `#FFFFFF`
//!   comet tip. A faint `rgba(3,57,248,0.16)` full-outline
//!   track shows underneath while loading.
//!   (Colour remap, Joel 2026-11-30 record 73: glow `#2f7bff` ->
//!   `Vibrant Blue` `#0339F8`, trail `#8fc6ff` -> `Turquoise`
//!   `#40E0D0`, tip `#e3f1ff` -> white `#FFFFFF`.)
//! * At 100% the full outline flashes brighter (x1.25) for 350 ms,
//!   then ring and track fade out together over 0.8 s. During a
//!   stall the arc simply freezes where progress stopped — the
//!   glow never moves on its own; it is driven only by real
//!   `LoadProgress` events (and the fade ticks after a commit).
//!
//! Deviations from the mockup, forced by the real shell:
//! * The mockup's bar is a 38px pill (radius 999px); Pluto's real
//!   address bar is a `small_text_input_style` input with the
//!   shell's 4.0px radius (`SHELL_RADIUS`), so the glow traces a
//!   4px rounded rect (7px at the ring), not a pill.
//! * The mockup's soft drop-shadow blur has no iced equivalent;
//!   the outer glow is faked with two wider, fainter strokes of
//!   the filled arc under the 2px core.
//! * The mockup's Stop button does not exist in Pluto (Reload
//!   only), so there is no stop-freeze: the glow fades when the
//!   load ends (commit / crash / new navigation's progress).
//! * Indeterminate loads (no Content-Length) show a half arc —
//!   the old bar's behaviour — because the mockup has no
//!   indeterminate state.
//!
//! The frame clip (video-proven 2026-11-30): an iced `Frame`
//! clips everything outside its own rectangle, and the ring is
//! drawn 3px outside the canvas — so a frame exactly the
//! canvas's size clips the whole ring away and the glow never
//! paints. `draw` therefore builds the frame with
//! `Frame::with_bounds` and the clip expanded by
//! [`GLOW_CLIP_MARGIN`] on every side (the documented escape
//! hatch for drawing outside a frame). The canvas widget itself
//! does not clip; only the frame does.
//!
//! The drawing lives in a `canvas` under the text input in a
//! `stack` (see `view`): the canvas is BELOW the input, so it
//! never intercepts clicks, typing, or the I-beam cursor, and
//! the stack is always present — never added or removed with the
//! load — so the input keeps its widget-tree state (focus,
//! cursor) when the glow appears or fades. (An earlier version
//! of this doc claimed the canvas "does not clip to its bounds,
//! so the ring 3px outside the input still renders" — wrong:
//! the WIDGET does not clip, but the `Frame` does, and the ring
//! was clipped away. See `draw`.)

use cosmic::iced::core::mouse;
use cosmic::iced::core::{Color, Point, Rectangle, Size};
use cosmic::iced::widget::canvas::{self, Frame, Geometry, LineCap, LineJoin, Path, Stroke};

/// The ring sits this far outside the address bar's outline
/// (mockup: `inset: -3px`).
pub const GLOW_OUTSET: f32 = 3.0;
/// How far past the ring the frame's clip extends: the 7px halo
/// reaches 6.5px past the bar's outline and the comet dot 6px,
/// so 8px covers both with margin. (The frame MUST be this big:
/// see `draw` — a frame exactly the canvas's size clips the
/// whole ring away.)
pub const GLOW_CLIP_MARGIN: f32 = 8.0;
/// The core stroke width (mockup: 2px ring).
pub const GLOW_WIDTH: f32 = 2.0;
/// The full-outline flash at 100% holds this long before the
/// fade starts (mockup: 350 ms).
pub const GLOW_FLASH_HOLD_SECS: f32 = 0.35;
/// The fade-out after the flash (mockup: 0.8 s ease).
pub const GLOW_FADE_SECS: f32 = 0.8;
/// The comet tip ramps over the final this-many degrees of the
/// outline (mockup: ~20 deg).
pub const GLOW_TIP_DEGREES: f32 = 20.0;
/// How finely straight edges are sampled for the gradient
/// (corner arcs get 6 points each regardless).
const OUTLINE_STEP: f32 = 12.0;

/// The glow's colour triple (remap 2026-11-30 record 73, Joel:
/// glow `Vibrant Blue` `#0339F8`, trail `Turquoise` `#40E0D0`,
/// tip white `#FFFFFF` — was the mockup's `#2f7bff` / `#8fc6ff` /
/// `#e3f1ff`).
pub const GLOW_BLUE: Color = Color::from_rgb8(0x03, 0x39, 0xf8);
pub const GLOW_BRIGHT: Color = Color::from_rgb8(0x40, 0xe0, 0xd0);
pub const GLOW_HEAD: Color = Color::from_rgb8(0xff, 0xff, 0xff);
/// The faint full-outline track while loading
/// (`rgba(3,57,248,0.16)` — the glow blue at 16% alpha).
pub const GLOW_TRACK: Color = Color::from_rgba8(3, 57, 248, 0.16);
/// The outer-glow blue (mockup's drop-shadow colour).
const GLOW_HALO: Color = Color::from_rgb8(0x03, 0x39, 0xf8);

/// Document-load progress as a 0.0..=1.0 fraction — the same
/// mapping the old bottom bar used: a known total gives the byte
/// ratio (clamped), a zero total is complete, and no total
/// (indeterminate) shows a half arc.
pub fn load_fraction(received: u64, total: Option<u64>) -> f32 {
    total.map_or(0.5, |t| {
        if t == 0 {
            1.0
        } else {
            (received as f32 / t as f32).clamp(0.0, 1.0)
        }
    })
}

/// The fade's opacity at `elapsed` seconds since the load
/// completed: 1.0 through the 350 ms flash hold, then an
/// ease-in-out fade to 0.0 over 0.8 s.
/// Address-bar gradient fill strength (Erin, 2026-12-21): the bar
/// itself fills with the Bright & Cool tab gradient while loading
/// instead of a ring circling it. Live load: 0.35 at 0% (already
/// visibly coloured) brightening to 1.0 at 100%; indeterminate
/// sits mid. After completion the flash/fade alpha drives it back
/// to 0.0 = plain white, loaded.
pub fn fill_strength(progress: Option<(u64, Option<u64>)>, fade: Option<f32>) -> f32 {
    match progress {
        Some((received, total)) => 0.35 + 0.65 * load_fraction(received, total),
        None => fade.map_or(0.0, glow_fade_alpha),
    }
}

pub fn glow_fade_alpha(elapsed: f32) -> f32 {
    if elapsed < GLOW_FLASH_HOLD_SECS {
        1.0
    } else if elapsed < GLOW_FLASH_HOLD_SECS + GLOW_FADE_SECS {
        let t = (elapsed - GLOW_FLASH_HOLD_SECS) / GLOW_FADE_SECS;
        1.0 - ease_in_out(t.clamp(0.0, 1.0))
    } else {
        0.0
    }
}

/// The mockup's segment easing (`easeInOut`): `2t^2` below half,
/// `1 - (-2t + 2)^2 / 2` above.
fn ease_in_out(t: f32) -> f32 {
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    }
}

/// Brighten a colour by `factor`, clamping channels at 1.0
/// (the flash's 1.25x lift).
fn brighten(c: Color, factor: f32) -> Color {
    Color {
        r: (c.r * factor).min(1.0),
        g: (c.g * factor).min(1.0),
        b: (c.b * factor).min(1.0),
        a: c.a,
    }
}

fn with_alpha(c: Color, alpha: f32) -> Color {
    Color {
        a: (c.a * alpha).clamp(0.0, 1.0),
        ..c
    }
}

/// Sampled points along a rounded rectangle's outline, starting
/// at the top-centre and running clockwise (the mockup's trace
/// direction: `conic-gradient(from -90deg, ...)`). Straight edges
/// are sampled every [`OUTLINE_STEP`] px so the trail gradient
/// stays smooth on long edges; each corner arc gets 6 points.
/// The last point closes the loop back at the start.
pub fn rounded_rect_outline(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Vec<Point> {
    let r = radius.clamp(0.0, (width.min(height)) / 2.0);
    let mut pts = vec![Point::new(x + width / 2.0, y)];
    push_line(&mut pts, Point::new(x + width - r, y));
    push_arc(&mut pts, Point::new(x + width - r, y + r), r, -90.0, 0.0);
    push_line(&mut pts, Point::new(x + width, y + height - r));
    push_arc(
        &mut pts,
        Point::new(x + width - r, y + height - r),
        r,
        0.0,
        90.0,
    );
    push_line(&mut pts, Point::new(x + r, y + height));
    push_arc(&mut pts, Point::new(x + r, y + height - r), r, 90.0, 180.0);
    push_line(&mut pts, Point::new(x, y + r));
    push_arc(&mut pts, Point::new(x + r, y + r), r, 180.0, 270.0);
    push_line(&mut pts, Point::new(x + width / 2.0, y));
    pts
}

/// Append sampled points from the last point in `pts` to `to`,
/// every [`OUTLINE_STEP`] px (the endpoint itself included).
fn push_line(pts: &mut Vec<Point>, to: Point) {
    let from = *pts.last().expect("outline always starts with a point");
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let len = (dx * dx + dy * dy).sqrt();
    let steps = (len / OUTLINE_STEP).ceil().max(1.0) as usize;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        pts.push(Point::new(from.x + dx * t, from.y + dy * t));
    }
}

/// Append 6 sampled points along a quarter-circle arc (the start
/// point is already the last point in `pts`; the end is included).
/// Angles are degrees, y-down, so increasing angle is clockwise.
fn push_arc(pts: &mut Vec<Point>, center: Point, radius: f32, start_deg: f32, end_deg: f32) {
    const STEPS: usize = 6;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let a = (start_deg + (end_deg - start_deg) * t).to_radians();
        pts.push(Point::new(
            center.x + radius * a.cos(),
            center.y + radius * a.sin(),
        ));
    }
}

/// The glow ring's outline for a canvas of `bounds` (record
/// 158): recomputed from the CURRENT bounds on every draw, so
/// a resize / maximise / un-maximise can never leave the ring
/// tracing the address bar's old geometry — the detached,
/// split glow Joel saw after un-maximising. The ring sits
/// [`GLOW_OUTSET`] outside the bar on every side; the outline
/// starts at the top-centre of the current width.
pub fn glow_outline(bounds: Rectangle, radius: f32) -> Vec<Point> {
    rounded_rect_outline(
        -GLOW_OUTSET,
        -GLOW_OUTSET,
        bounds.width + 2.0 * GLOW_OUTSET,
        bounds.height + 2.0 * GLOW_OUTSET,
        radius + GLOW_OUTSET,
    )
}

/// How long load progress may sit unchanged before the glow
/// settles itself (record 158): a load whose progress events
/// stop without a commit / failure / crash clearing them left
/// the arc frozen mid-animation forever (rocket.com). Ten
/// seconds of silence is a settled load, not a slow one — the
/// document request timeout is 30 s and progress events ride
/// every chunk, so a live load never goes this quiet.
pub const GLOW_STALE_PROGRESS_SECS: f32 = 10.0;

/// The frame's clip bounds for a canvas of `bounds`: the canvas
/// itself, expanded by [`GLOW_CLIP_MARGIN`] on every side so the
/// ring, halo, and comet dot (all drawn outside the bar's
/// outline) survive the frame's clip. The origin is negative —
/// the drawing coordinates are unchanged (the ring is still
/// drawn at -[`GLOW_OUTSET`] .. width + [`GLOW_OUTSET`]); only
/// the clip rectangle grows.
pub fn glow_frame_bounds(bounds: Rectangle) -> Rectangle {
    Rectangle::new(
        Point::new(-GLOW_CLIP_MARGIN, -GLOW_CLIP_MARGIN),
        Size::new(
            bounds.width + 2.0 * GLOW_CLIP_MARGIN,
            bounds.height + 2.0 * GLOW_CLIP_MARGIN,
        ),
    )
}
/// The total length of a polyline.
pub fn polyline_length(points: &[Point]) -> f32 {
    points
        .windows(2)
        .map(|w| {
            let dx = w[1].x - w[0].x;
            let dy = w[1].y - w[0].y;
            (dx * dx + dy * dy).sqrt()
        })
        .sum()
}

/// The prefix of a polyline up to `distance` along it (the last
/// point interpolated). A zero distance returns just the start
/// point; a distance past the end returns the whole polyline.
pub fn arc_prefix(points: &[Point], distance: f32) -> Vec<Point> {
    if points.is_empty() {
        return Vec::new();
    }
    if distance <= 0.0 {
        return vec![points[0]];
    }
    let mut out = vec![points[0]];
    let mut travelled = 0.0;
    for w in points.windows(2) {
        let dx = w[1].x - w[0].x;
        let dy = w[1].y - w[0].y;
        let seg = (dx * dx + dy * dy).sqrt();
        if travelled + seg >= distance {
            let t = if seg > 0.0 {
                (distance - travelled) / seg
            } else {
                0.0
            };
            out.push(Point::new(w[0].x + dx * t, w[0].y + dy * t));
            return out;
        }
        out.push(w[1]);
        travelled += seg;
    }
    out
}

/// The trail colour at `distance` along a filled arc of
/// `filled_len` on an outline of `total_len`: blue -> bright
/// along the arc, ramping to the near-white head over the final
/// ~20 deg of the outline (the mockup's comet tip — absent while
/// the filled arc is shorter than the ramp, as in the mockup's
/// `max(0, p*3.6 - 20)`).
fn segment_color(distance: f32, filled_len: f32, total_len: f32) -> Color {
    let t = if filled_len > 0.0 {
        (distance / filled_len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let base = lerp_color(GLOW_BLUE, GLOW_BRIGHT, t);
    let tip_len = total_len * (GLOW_TIP_DEGREES / 360.0);
    if filled_len > tip_len && distance > filled_len - tip_len {
        let u = (distance - (filled_len - tip_len)) / tip_len;
        lerp_color(base, GLOW_HEAD, u.clamp(0.0, 1.0))
    } else {
        base
    }
}

fn path_through(points: &[Point]) -> Path {
    Path::new(|b| {
        if let Some(first) = points.first() {
            b.move_to(*first);
            for p in &points[1..] {
                b.line_to(*p);
            }
        }
    })
}

/// The glow program for the canvas under the address bar.
///
/// * `fraction`: 0.0..=1.0 of the outline traced (live load), or
///   1.0 while the post-load flash/fade runs.
/// * `alpha`: overall opacity (1.0 live, fading after completion).
/// * `complete`: the load reached 100% — the outline draws at
///   flash brightness (x1.25, stronger halo) and the tip dot is
///   skipped (the whole outline is the tip).
/// * `radius`: the address bar's own corner radius
///   (`SHELL_RADIUS`); the ring's radius is this + [`GLOW_OUTSET`].
pub struct AddressGlow {
    pub fraction: f32,
    pub alpha: f32,
    pub complete: bool,
    pub radius: f32,
}

impl AddressGlow {
    #[allow(dead_code)] // ring retired for address bar (Erin 2026-12-21); frozen-tab sweep + tests remain
    /// The glow for the active tab's state: a live load drives it
    /// from `progress`; a finished load (`fade = Some(elapsed)`)
    /// draws the full outline at the fade's alpha.
    pub fn for_active(progress: Option<(u64, Option<u64>)>, fade: Option<f32>) -> Self {
        match progress {
            Some((received, total)) => {
                let fraction = load_fraction(received, total);
                Self {
                    fraction,
                    alpha: 1.0,
                    complete: fraction >= 1.0,
                    radius: super::SHELL_RADIUS,
                }
            }
            None => match fade {
                Some(elapsed) => Self {
                    fraction: 1.0,
                    alpha: glow_fade_alpha(elapsed),
                    complete: elapsed < GLOW_FLASH_HOLD_SECS,
                    radius: super::SHELL_RADIUS,
                },
                None => Self {
                    fraction: 0.0,
                    alpha: 0.0,
                    complete: false,
                    radius: super::SHELL_RADIUS,
                },
            },
        }
    }
}

impl<Message> canvas::Program<Message, cosmic::Theme, cosmic::iced::Renderer> for AddressGlow {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &cosmic::iced::Renderer,
        _theme: &cosmic::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        if self.alpha <= 0.0 || self.fraction <= 0.0 || bounds.width < 1.0 || bounds.height < 1.0 {
            return Vec::new();
        }
        // The frame's clip is the bug that hid the glow on-box
        // (video, 2026-11-30): `Frame::new` clips everything
        // outside its own rectangle, and the ring is drawn 3px
        // outside the canvas on every side — so the whole ring,
        // halo, and comet dot were clipped away and the glow
        // never painted during a load, even though progress
        // reached the shell (the status bar showed it). The
        // canvas widget itself does not clip; the FRAME does.
        // `with_bounds` with the clip expanded past the ring is
        // the documented escape hatch for exactly this.
        let mut frame = Frame::with_bounds(renderer, glow_frame_bounds(bounds));
        let points = glow_outline(bounds, self.radius);
        let total = polyline_length(&points);
        if total <= 0.0 {
            return Vec::new();
        }
        let filled = (self.fraction * total).clamp(0.0, total);
        let alpha = self.alpha;

        // The faint full-outline track while loading (at 100% the
        // full bright outline covers it).
        if self.fraction < 1.0 {
            frame.stroke(
                &path_through(&points),
                Stroke::default()
                    .with_color(with_alpha(GLOW_TRACK, alpha))
                    .with_width(GLOW_WIDTH)
                    .with_line_join(LineJoin::Round),
            );
        }

        let prefix = arc_prefix(&points, filled);
        if prefix.len() >= 2 {
            let prefix_path = path_through(&prefix);
            // Outer glow, faked with two wider, fainter strokes
            // of the filled arc (iced has no drop-shadow blur):
            // stronger while flashing, as in the mockup's
            // `.complete` shadows.
            let (halo_wide, halo_mid) = if self.complete {
                (0.45, 0.6)
            } else {
                (0.3, 0.45)
            };
            frame.stroke(
                &prefix_path,
                Stroke::default()
                    .with_color(with_alpha(GLOW_HALO, halo_wide * alpha))
                    .with_width(7.0)
                    .with_line_cap(LineCap::Round)
                    .with_line_join(LineJoin::Round),
            );
            frame.stroke(
                &prefix_path,
                Stroke::default()
                    .with_color(with_alpha(GLOW_HALO, halo_mid * alpha))
                    .with_width(4.0)
                    .with_line_cap(LineCap::Round)
                    .with_line_join(LineJoin::Round),
            );
            // The 2px core, one stroke per sampled segment so the
            // colour grades blue -> bright along the arc and ramps
            // to the near-white tip at the front. Round caps
            // overlap at the joints so the arc stays continuous.
            let mut prev = prefix[0];
            let mut travelled = 0.0;
            for &p in &prefix[1..] {
                let dx = p.x - prev.x;
                let dy = p.y - prev.y;
                let seg = (dx * dx + dy * dy).sqrt();
                let mut color = segment_color(travelled + seg / 2.0, filled, total);
                if self.complete {
                    color = brighten(color, 1.25);
                }
                frame.stroke(
                    &Path::line(prev, p),
                    Stroke::default()
                        .with_color(with_alpha(color, alpha))
                        .with_width(GLOW_WIDTH)
                        .with_line_cap(LineCap::Round),
                );
                travelled += seg;
                prev = p;
            }
            // The comet head: a bright dot at the leading edge
            // while loading (at 100% the whole outline is bright,
            // so there is no separate tip).
            if self.fraction < 1.0 {
                let mut head = GLOW_HEAD;
                if self.complete {
                    head = brighten(head, 1.25);
                }
                frame.fill(
                    &Path::circle(*prefix.last().expect("prefix has 2+ points"), 3.0),
                    with_alpha(head, alpha),
                );
            }
        }

        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn glow_frame_bounds_expands_past_the_ring() {
        // The clip fix (video, 2026-11-30): the ring is drawn
        // from -GLOW_OUTSET to width + GLOW_OUTSET, the 7px halo
        // reaches 6.5px past the bar's outline, and the comet dot
        // 6px — so the clip must extend past all of them on every
        // side, or the frame clips the glow away entirely.
        let bounds = Rectangle::new(Point::new(100.0, 50.0), Size::new(800.0, 40.0));
        let clip = glow_frame_bounds(bounds);
        // The clip is in the frame's local space (origin at the
        // canvas's top-left), so it starts at -margin.
        assert!(approx(clip.x, -GLOW_CLIP_MARGIN));
        assert!(approx(clip.y, -GLOW_CLIP_MARGIN));
        assert!(approx(clip.width, 800.0 + 2.0 * GLOW_CLIP_MARGIN));
        assert!(approx(clip.height, 40.0 + 2.0 * GLOW_CLIP_MARGIN));
        // The ring's outermost reach (halo edge, 6.5px past the
        // outline) sits inside the clip on every side.
        assert!(clip.x < -GLOW_OUTSET - 3.5 && clip.y < -GLOW_OUTSET - 3.5);
        assert!(clip.x + clip.width > 800.0 + GLOW_OUTSET + 3.5);
        assert!(clip.y + clip.height > 40.0 + GLOW_OUTSET + 3.5);
    }

    #[test]
    fn record158_glow_outline_tracks_current_bounds() {
        // Record 158: the ring is recomputed from the current
        // bounds every draw — after a maximise the outline's
        // top-centre and right edge move with the bar, never
        // tracing the old geometry (the detached/split glow).
        let small = Rectangle::new(Point::new(200.0, 60.0), Size::new(600.0, 36.0));
        let big = Rectangle::new(Point::new(200.0, 60.0), Size::new(1500.0, 36.0));
        let a = glow_outline(small, 4.0);
        let b = glow_outline(big, 4.0);
        // Start: top-centre of the CURRENT width (ring outset
        // included), at the ring's top edge.
        assert!(approx(a[0].x, 300.0) && approx(a[0].y, -GLOW_OUTSET));
        assert!(approx(b[0].x, 750.0) && approx(b[0].y, -GLOW_OUTSET));
        // Right edge: current width + outset, both sizes.
        let max_x = |pts: &[Point]| pts.iter().map(|p| p.x).fold(f32::MIN, f32::max);
        assert!(approx(max_x(&a), 600.0 + GLOW_OUTSET));
        assert!(approx(max_x(&b), 1500.0 + GLOW_OUTSET));
        // Bottom edge likewise; the two outlines differ.
        let max_y = |pts: &[Point]| pts.iter().map(|p| p.y).fold(f32::MIN, f32::max);
        assert!(approx(max_y(&a), 36.0 + GLOW_OUTSET));
        assert!(polyline_length(&b) > polyline_length(&a));
    }

    #[test]
    fn load_fraction_known_total() {
        assert!(approx(load_fraction(0, Some(100)), 0.0));
        assert!(approx(load_fraction(50, Some(100)), 0.5));
        assert!(approx(load_fraction(100, Some(100)), 1.0));
        // Over-full clamps, never overshoots the outline.
        assert!(approx(load_fraction(150, Some(100)), 1.0));
    }

    #[test]
    fn load_fraction_zero_total_is_complete() {
        assert!(approx(load_fraction(0, Some(0)), 1.0));
        assert!(approx(load_fraction(7, Some(0)), 1.0));
    }

    #[test]
    fn load_fraction_no_total_is_half() {
        // Indeterminate: the old bar's half-bar behaviour.
        assert!(approx(load_fraction(0, None), 0.5));
        assert!(approx(load_fraction(9999, None), 0.5));
    }

    #[test]
    fn fill_strength_loading_brightens_then_returns_white() {
        assert!(approx(fill_strength(None, None), 0.0));
        assert!(approx(fill_strength(Some((0, Some(100))), None), 0.35));
        assert!(approx(fill_strength(Some((50, Some(100))), None), 0.675));
        assert!(approx(fill_strength(Some((100, Some(100))), None), 1.0));
        assert!(approx(fill_strength(None, Some(0.1)), 1.0));
        assert!(approx(fill_strength(None, Some(2.0)), 0.0));
    }

    #[test]
    fn glow_fade_alpha_holds_then_fades() {
        assert!(approx(glow_fade_alpha(0.0), 1.0));
        assert!(approx(glow_fade_alpha(0.34), 1.0));
        assert!(approx(glow_fade_alpha(0.35), 1.0));
        // Mid-fade: t = (0.75 - 0.35) / 0.8 = 0.5, eased to 0.5.
        assert!(approx(glow_fade_alpha(0.75), 0.5));
        assert!(approx(glow_fade_alpha(1.15), 0.0));
        assert!(approx(glow_fade_alpha(2.0), 0.0));
    }

    #[test]
    fn rounded_rect_outline_starts_top_centre_and_runs_clockwise() {
        let pts = rounded_rect_outline(0.0, 0.0, 100.0, 40.0, 4.0);
        assert!(!pts.is_empty());
        // Start: top-centre. End: closed back at the start.
        assert!(approx(pts[0].x, 50.0) && approx(pts[0].y, 0.0));
        assert!(approx(pts[pts.len() - 1].x, 50.0) && approx(pts[pts.len() - 1].y, 0.0));
        // Clockwise: the top edge runs right (x grows, y stays 0)
        // and the right edge runs down (x stays 100, y grows).
        let top: Vec<Point> = pts
            .iter()
            .take_while(|p| approx(p.y, 0.0))
            .copied()
            .collect();
        assert!(top.len() >= 2);
        assert!(top.windows(2).all(|w| w[1].x >= w[0].x));
        let right: Vec<Point> = pts.iter().filter(|p| approx(p.x, 100.0)).copied().collect();
        assert!(right.len() >= 2);
        assert!(right.windows(2).all(|w| w[1].y >= w[0].y));
        // All points stay inside the rect.
        assert!(
            pts.iter()
                .all(|p| p.x >= -1e-4 && p.x <= 100.0 + 1e-4 && p.y >= -1e-4 && p.y <= 40.0 + 1e-4)
        );
    }

    #[test]
    fn rounded_rect_outline_length_matches_perimeter() {
        // Rounded-rect perimeter: 2*(w+h) - 8r + 2*pi*r.
        let (w, h, r) = (200.0, 40.0, 4.0);
        let pts = rounded_rect_outline(0.0, 0.0, w, h, r);
        let expected = 2.0 * (w + h) - 8.0 * r + 2.0 * std::f32::consts::PI * r;
        let got = polyline_length(&pts);
        // Sampling error stays small (corners are 6-step arcs).
        assert!(
            (got - expected).abs() < 1.0,
            "got {got}, expected {expected}"
        );
    }

    #[test]
    fn arc_prefix_lengths() {
        let pts = rounded_rect_outline(0.0, 0.0, 200.0, 40.0, 4.0);
        let total = polyline_length(&pts);
        let zero = arc_prefix(&pts, 0.0);
        assert_eq!(zero.len(), 1);
        let half = arc_prefix(&pts, total / 2.0);
        assert!((polyline_length(&half) - total / 2.0).abs() < 1e-3);
        let full = arc_prefix(&pts, total * 2.0);
        assert_eq!(full.len(), pts.len());
    }

    #[test]
    fn segment_color_grades_blue_to_head() {
        let total = 360.0;
        let filled = 180.0;
        // Start of the arc: the plain blue.
        let start = segment_color(0.0, filled, total);
        assert!(approx(start.r, GLOW_BLUE.r) && approx(start.b, GLOW_BLUE.b));
        // Mid-arc: between blue and bright (green channel rises).
        let mid = segment_color(90.0, filled, total);
        assert!(mid.g > GLOW_BLUE.g && mid.g < GLOW_BRIGHT.g);
        // The very tip: the white head.
        let tip = segment_color(180.0, filled, total);
        assert!(approx(tip.r, GLOW_HEAD.r) && approx(tip.b, GLOW_HEAD.b));
        // A short filled arc (shorter than the tip ramp) has no
        // head at all — the whole arc is just the trail gradient
        // (t = 5/10 = 0.5 between blue and bright, derived from
        // the constants so a remap cannot leave this stale).
        let short = segment_color(5.0, 10.0, total);
        let expect_r = GLOW_BLUE.r + (GLOW_BRIGHT.r - GLOW_BLUE.r) * 0.5;
        let expect_g = GLOW_BLUE.g + (GLOW_BRIGHT.g - GLOW_BLUE.g) * 0.5;
        assert!(approx(short.r, expect_r) && approx(short.g, expect_g));
        assert!(short.r < GLOW_HEAD.r && short.g < GLOW_HEAD.g);
    }

    #[test]
    fn for_active_maps_live_and_fading_states() {
        // Live load at half.
        let g = AddressGlow::for_active(Some((50, Some(100))), None);
        assert!(approx(g.fraction, 0.5) && approx(g.alpha, 1.0) && !g.complete);
        // Live load complete: the flash state.
        let g = AddressGlow::for_active(Some((100, Some(100))), None);
        assert!(approx(g.fraction, 1.0) && g.complete);
        // Fading after completion: full outline, flash alpha.
        let g = AddressGlow::for_active(None, Some(0.1));
        assert!(approx(g.fraction, 1.0) && approx(g.alpha, 1.0) && g.complete);
        // Fading near the end: dimmed, no longer flashing.
        let g = AddressGlow::for_active(None, Some(1.0));
        assert!(approx(g.fraction, 1.0) && g.alpha < 0.5 && !g.complete);
        // Idle: nothing drawn.
        let g = AddressGlow::for_active(None, None);
        assert!(approx(g.fraction, 0.0) && approx(g.alpha, 0.0));
        // A live load supersedes a stale fade.
        let g = AddressGlow::for_active(Some((10, Some(100))), Some(0.5));
        assert!(approx(g.fraction, 0.1) && approx(g.alpha, 1.0));
    }
}

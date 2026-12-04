//! Tab transitions (record 110, 2026-12-04): the two animations
//! that play when the user changes tabs.
//!
//! * **Splash** — only when opening a blank page (a new tab /
//!   `about:blank`): the tab bar's strip slides up to the top of
//!   the window and opens to reveal a big Pluto logo with the
//!   words "the far out browser" circling around it exactly ONE
//!   time, the loading glow (`#3E88FF` tail -> `#A1C0EB` trail
//!   -> white tip, the address-bar glow's colours) going around
//!   the planet like it is about to load something cool. The
//!   panel then sinks back to the tab bar and the blank page
//!   shows. ~1.7 s total.
//! * **Slide** — when selecting an already-open tab: no splash,
//!   no logo. A curtain lifts off the top of the window over
//!   ~0.35 s, revealing the tab's real painted content (the
//!   compositor's last-good list shows instantly on a switch, so
//!   the page is already there under the curtain).
//!
//! Both are driven by one 16 ms ticker (`Message::TabTransitionTick`)
//! while a transition is active; the canvas draws the current
//! frame from `progress` alone, so the animation is a pure
//! function of state — the same progress always paints the same
//! frame. The glow ring around the planet is NOT drawn here: it
//! is a second canvas in `view` running the proven
//! `address_glow::AddressGlow` program (fraction = the orbit
//! fraction), stacked over the logo.

use cosmic::iced::core::alignment;
use cosmic::iced::core::text::Alignment;
use cosmic::iced::core::{Color, Point, Rectangle, Size};
use cosmic::iced::widget::canvas::{self, Frame, Geometry, Text as CanvasText};
use cosmic::iced::widget::image::Handle as ImageHandle;

/// The tagline that orbits the planet, exactly the window
/// title's words: "Pluto ~ The far out browser ~ <tab title>".
pub const ORBIT_TAGLINE: &str = "the far out browser";
/// The big Pluto logo's size in the splash.
pub const SPLASH_LOGO_SIZE: f32 = 220.0;
/// The splash logo, downscaled once at startup so the canvas
/// never re-uploads the 1600x1600 asset per frame.
pub const SPLASH_LOGO_PIXELS: u32 = 256;
/// One splash tick's progress step: 108 ticks ≈ 1.7 s at 16 ms.
pub const SPLASH_TICK_STEP: f32 = 1.0 / 108.0;
/// One slide tick's progress step: 22 ticks ≈ 0.35 s at 16 ms.
pub const SLIDE_TICK_STEP: f32 = 1.0 / 22.0;
/// The splash's rise phase ends here (progress 0.25): the panel
/// has covered the window and the logo appears.
pub const SPLASH_RISE_END: f32 = 0.25;
/// The splash's reveal phase ends here (progress 0.85): the
/// tagline has made its one revolution and the panel sinks.
pub const SPLASH_REVEAL_END: f32 = 0.85;
/// How far outside the logo the orbiting tagline sits.
pub const ORBIT_RADIUS_EXTRA: f32 = 44.0;
/// The orbiting tagline's text size.
pub const ORBIT_TEXT_SIZE: f32 = 20.0;

/// The panel's fill: the base `#2E2E2E` — the splash is a dark
/// panel, like the rest of the shell.
pub const PANEL_COLOR: Color = Color::from_rgb8(0x2e, 0x2e, 0x2e);
/// The orbiting tagline's colour: white `#FFFFFF`.
pub const ORBIT_TEXT_COLOR: Color = Color::from_rgb8(0xff, 0xff, 0xff);

/// Which transition is playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionKind {
    /// New blank tab: the logo splash.
    Splash,
    /// Existing tab: the curtain lift over the painted page.
    Slide,
}

/// One in-flight tab transition: its kind and its 0.0..=1.0
/// progress (advanced one tick at a time by the ticker).
#[derive(Debug, Clone, Copy)]
pub struct TabTransition {
    pub kind: TransitionKind,
    pub progress: f32,
}

impl TabTransition {
    pub fn splash() -> Self {
        Self {
            kind: TransitionKind::Splash,
            progress: 0.0,
        }
    }

    pub fn slide() -> Self {
        Self {
            kind: TransitionKind::Slide,
            progress: 0.0,
        }
    }

    /// This transition's per-tick step.
    pub fn step(&self) -> f32 {
        match self.kind {
            TransitionKind::Splash => SPLASH_TICK_STEP,
            TransitionKind::Slide => SLIDE_TICK_STEP,
        }
    }

    /// Advance one tick. Returns true when the transition just
    /// finished (progress reached 1.0).
    pub fn advance(&mut self) -> bool {
        self.progress = (self.progress + self.step()).min(1.0);
        self.progress >= 1.0
    }
}

/// The splash panel's rise fraction: 0 (a strip at the tab bar)
/// ..= 1 (the panel covers the window).
pub fn splash_rise(progress: f32) -> f32 {
    (progress / SPLASH_RISE_END).clamp(0.0, 1.0)
}

/// The splash's orbit fraction: 0 ..= 1 over the reveal phase.
/// At 1.0 the tagline has made exactly one revolution.
pub fn splash_orbit(progress: f32) -> f32 {
    ((progress - SPLASH_RISE_END) / (SPLASH_REVEAL_END - SPLASH_RISE_END)).clamp(0.0, 1.0)
}

/// Whether the logo + orbiting tagline are visible yet: only
/// once the panel has risen, and gone again once it sinks.
pub fn splash_content_visible(progress: f32) -> bool {
    (SPLASH_RISE_END..SPLASH_REVEAL_END).contains(&progress)
}

/// The splash panel's height as a fraction of the window: rises
/// from the tab bar, holds full height through the reveal, then
/// sinks back to the tab bar.
pub fn splash_panel_height_frac(progress: f32) -> f32 {
    if progress < SPLASH_RISE_END {
        splash_rise(progress)
    } else if progress < SPLASH_REVEAL_END {
        1.0
    } else {
        1.0 - (progress - SPLASH_REVEAL_END) / (1.0 - SPLASH_REVEAL_END)
    }
}

/// The slide curtain's height as a fraction of the window: 1
/// (covers the window) ..= 0 (lifted away, page revealed).
pub fn slide_curtain_frac(progress: f32) -> f32 {
    1.0 - progress.clamp(0.0, 1.0)
}

/// The orbit angle (radians) of character `index` of `count` at
/// `orbit` (0..=1 = one full revolution). Character 0 starts at
/// the top (-90°) and the whole ring rotates clockwise exactly
/// once — at `orbit` 1.0 every character is back where it
/// started, one turn later.
pub fn orbit_angle(index: usize, count: usize, orbit: f32) -> f32 {
    let step = 2.0 * std::f32::consts::PI / count.max(1) as f32;
    -std::f32::consts::FRAC_PI_2 + index as f32 * step + orbit * 2.0 * std::f32::consts::PI
}

/// A character's centre on the orbit circle.
pub fn orbit_char_pos(center: Point, radius: f32, angle: f32) -> Point {
    Point::new(center.x + radius * angle.cos(), center.y + radius * angle.sin())
}

/// The canvas program for a tab transition: one full-window
/// canvas, drawn from `kind` + `progress` alone. The logo is
/// the downscaled splash icon (`SPLASH_LOGO_PIXELS`); the glow
/// ring around the planet is a separate `AddressGlow` canvas in
/// `view` (fraction = `splash_orbit(progress)`).
pub struct TabTransitionCanvas {
    pub kind: TransitionKind,
    pub progress: f32,
    pub logo: Option<ImageHandle>,
}

impl<Message> canvas::Program<Message, cosmic::Theme, cosmic::iced::Renderer>
    for TabTransitionCanvas
{
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &cosmic::iced::Renderer,
        _theme: &cosmic::Theme,
        bounds: Rectangle,
        _cursor: cosmic::iced::core::mouse::Cursor,
    ) -> Vec<Geometry> {
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return Vec::new();
        }
        let mut frame = Frame::new(renderer, bounds.size());
        match self.kind {
            TransitionKind::Slide => {
                // The curtain: a dark panel anchored at the top,
                // shrinking away to reveal the painted page.
                let h = bounds.height * slide_curtain_frac(self.progress);
                if h > 0.5 {
                    frame.fill_rectangle(
                        Point::new(0.0, 0.0),
                        Size::new(bounds.width, h),
                        PANEL_COLOR,
                    );
                }
            }
            TransitionKind::Splash => {
                // The panel: rises from the tab bar, holds, sinks.
                let h = bounds.height * splash_panel_height_frac(self.progress);
                if h > 0.5 {
                    frame.fill_rectangle(
                        Point::new(0.0, bounds.height - h),
                        Size::new(bounds.width, h),
                        PANEL_COLOR,
                    );
                }
                if splash_content_visible(self.progress) {
                    let center = Point::new(bounds.width / 2.0, bounds.height / 2.0);
                    if let Some(logo) = &self.logo {
                        let s = SPLASH_LOGO_SIZE;
                        frame.draw_image(
                            Rectangle::new(
                                Point::new(center.x - s / 2.0, center.y - s / 2.0),
                                Size::new(s, s),
                            ),
                            logo,
                        );
                    }
                    // The tagline, one character per orbit slot,
                    // upright on the circle, rotating once.
                    let chars: Vec<char> = ORBIT_TAGLINE.chars().collect();
                    let radius = SPLASH_LOGO_SIZE / 2.0 + ORBIT_RADIUS_EXTRA;
                    let orbit = splash_orbit(self.progress);
                    for (i, ch) in chars.iter().enumerate() {
                        let pos =
                            orbit_char_pos(center, radius, orbit_angle(i, chars.len(), orbit));
                        frame.fill_text(CanvasText {
                            content: ch.to_string(),
                            position: pos,
                            color: ORBIT_TEXT_COLOR,
                            size: ORBIT_TEXT_SIZE.into(),
                            align_x: Alignment::Center,
                            align_y: alignment::Vertical::Center,
                            ..Default::default()
                        });
                    }
                }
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
    fn splash_rise_covers_the_window_by_quarter() {
        assert!(approx(splash_rise(0.0), 0.0));
        assert!(approx(splash_rise(0.125), 0.5));
        assert!(approx(splash_rise(0.25), 1.0));
        assert!(approx(splash_rise(0.9), 1.0));
    }

    #[test]
    fn splash_orbit_is_one_revolution_over_the_reveal() {
        assert!(approx(splash_orbit(0.0), 0.0));
        assert!(approx(splash_orbit(0.25), 0.0));
        // Mid-reveal: half a turn.
        assert!(approx(splash_orbit(0.55), 0.5));
        assert!(approx(splash_orbit(0.85), 1.0));
        assert!(approx(splash_orbit(1.0), 1.0));
    }

    #[test]
    fn splash_content_shows_only_during_the_reveal() {
        assert!(!splash_content_visible(0.0));
        assert!(!splash_content_visible(0.24));
        assert!(splash_content_visible(0.25));
        assert!(splash_content_visible(0.5));
        assert!(!splash_content_visible(0.85));
        assert!(!splash_content_visible(1.0));
    }

    #[test]
    fn splash_panel_rises_holds_then_sinks() {
        assert!(approx(splash_panel_height_frac(0.0), 0.0));
        assert!(approx(splash_panel_height_frac(0.125), 0.5));
        assert!(approx(splash_panel_height_frac(0.25), 1.0));
        assert!(approx(splash_panel_height_frac(0.5), 1.0));
        assert!(approx(splash_panel_height_frac(0.85), 1.0));
        // Mid-sink: half height.
        assert!(approx(splash_panel_height_frac(0.925), 0.5));
        assert!(approx(splash_panel_height_frac(1.0), 0.0));
    }

    #[test]
    fn slide_curtain_lifts_away() {
        assert!(approx(slide_curtain_frac(0.0), 1.0));
        assert!(approx(slide_curtain_frac(0.5), 0.5));
        assert!(approx(slide_curtain_frac(1.0), 0.0));
    }

    #[test]
    fn orbit_angle_makes_exactly_one_revolution() {
        let count = ORBIT_TAGLINE.chars().count();
        assert!(count > 0);
        // Every character returns to its start angle after one
        // full orbit (mod 2π).
        for i in 0..count {
            let start = orbit_angle(i, count, 0.0);
            let end = orbit_angle(i, count, 1.0);
            // A full turn is 2π — modulo f32 rounding, a char
            // may land a hair under 2π instead of exactly on
            // it, so the turned angle is wrapped into [-π, π)
            // before it is compared with zero.
            let turned = (end - start).rem_euclid(2.0 * std::f32::consts::PI);
            let turned = if turned > std::f32::consts::PI {
                turned - 2.0 * std::f32::consts::PI
            } else {
                turned
            };
            assert!(approx(turned, 0.0), "char {i} turned {turned}");
        }
        // Character 0 starts at the top.
        let top = orbit_angle(0, count, 0.0);
        assert!(approx(top, -std::f32::consts::FRAC_PI_2));
        // Mid-orbit: character 0 is at the bottom (half a turn).
        let bottom = orbit_angle(0, count, 0.5);
        assert!(approx(bottom, std::f32::consts::FRAC_PI_2));
    }

    #[test]
    fn orbit_char_positions_sit_on_the_circle() {
        let center = Point::new(400.0, 300.0);
        let radius = 154.0;
        let count = ORBIT_TAGLINE.chars().count();
        for i in 0..count {
            let pos = orbit_char_pos(center, radius, orbit_angle(i, count, 0.3));
            let dx = pos.x - center.x;
            let dy = pos.y - center.y;
            let dist = (dx * dx + dy * dy).sqrt();
            assert!((dist - radius).abs() < 1e-3, "char {i} off the circle: {dist}");
        }
    }

    #[test]
    fn transition_advance_finishes_at_one() {
        let mut splash = TabTransition::splash();
        assert_eq!(splash.kind, TransitionKind::Splash);
        let mut ticks = 0;
        while !splash.advance() {
            ticks += 1;
            assert!(ticks < 1000, "splash never finished");
        }
        assert!(approx(splash.progress, 1.0));
        let mut slide = TabTransition::slide();
        assert_eq!(slide.kind, TransitionKind::Slide);
        let mut ticks = 0;
        while !slide.advance() {
            ticks += 1;
            assert!(ticks < 1000, "slide never finished");
        }
        assert!(approx(slide.progress, 1.0));
        // The slide is much quicker than the splash.
        const { assert!(SLIDE_TICK_STEP > SPLASH_TICK_STEP) };
    }
}

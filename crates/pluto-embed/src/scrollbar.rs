//! Scrollbar geometry, drag math, and style (record 161).
//!
//! The page viewport is a custom wgpu canvas, so iced's
//! `scrollable` widget cannot wrap it — the bar is Pluto's own
//! overlay. Record 158 shipped it display-only with a blue
//! thumb; record 161 makes it draggable (thumb drag, track
//! click page-jump) and styles it to match libcosmic's
//! scrollable: a 10 px rail whose background is the theme's
//! `small_widget` container colour at 0.7 alpha, a scroller in
//! the palette's `neutral_6` (dark) / `neutral_5` (light) at
//! 0.7 alpha, both with the theme's `radius_s` corners.
//! libcosmic's hovered/dragged style is identical to its
//! active style, so the overlay does not change colour on
//! hover or drag either — matching means matching.
//!
//! Everything here is pure: the shell (or any embedding host)
//! owns pointer events and scroll state, this module owns the
//! arithmetic, unit-tested without rendering.

/// Rail thickness in px: iced's scrollable default
/// (`Scrollbar::width` / `scroller_width` are both 10.0 in the
/// pinned libcosmic rev).
pub const BAR_WIDTH: f32 = 10.0;

/// Minimum thumb length in px, so a huge page still shows a
/// grabbable thumb (record 158's floor).
pub const MIN_THUMB: f32 = 24.0;

/// Which axis a bar scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// The colours a host paints the bar with, as linear-ish RGBA
/// f32 quads (the host converts from its theme). The shell
/// fills these from the live COSMIC theme exactly the way
/// libcosmic's scrollable catalog does; a non-COSMIC host can
/// supply its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollbarStyle {
    /// Rail (track) background: theme `small_widget` @ 0.7.
    pub rail: [f32; 4],
    /// Scroller (thumb): palette `neutral_6`/`neutral_5` @ 0.7.
    pub scroller: [f32; 4],
    /// Corner radius: theme `radius_s` (8 px in COSMIC's
    /// default corner set), clamped to half the bar width when
    /// painted so the thumb stays a pill.
    pub radius: f32,
}

/// One axis's thumb: `(offset, length)` along a track of
/// `track` px, or `None` when the page cannot scroll that way
/// (`max_scroll` zero, negative, or non-finite — the
/// compositor's unbounded pre-first-list maximum). `viewport`
/// and `max_scroll` are CSS px (the compositor's units); the
/// thumb's length is the visible fraction of the content,
/// floored at [`MIN_THUMB`], and its offset tracks
/// `scroll / max_scroll` exactly — at the top it touches the
/// track's start, at the bottom its end. (Record 158's
/// `scrollbar_thumb`, moved here in record 161.)
pub fn thumb(track: f32, viewport: f32, max_scroll: f32, scroll: f32) -> Option<(f32, f32)> {
    if track < 1.0 || viewport <= 0.0 || !max_scroll.is_finite() || max_scroll <= 0.0 {
        return None;
    }
    let content = viewport + max_scroll;
    let len = (track * viewport / content).clamp(MIN_THUMB.min(track), track);
    let frac = (scroll / max_scroll).clamp(0.0, 1.0);
    Some(((track - len) * frac, len))
}

/// What a pointer press on one axis's bar means.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    /// The press landed on the thumb: begin a drag. `grab` is
    /// the pointer's offset inside the thumb, so the thumb
    /// does not jump to centre on the pointer.
    Drag { grab: f32 },
    /// The press landed on the track: page-jump toward it.
    /// `scroll` is the new scroll offset (one viewport toward
    /// the press, clamped) — the press also begins a drag
    /// anchored at the thumb's new position, the way native
    /// scrollbars behave when the jump lands under the
    /// pointer; hosts that prefer jump-only can ignore the
    /// drag that follows.
    PageJump { scroll: f32 },
}

/// Classify a press at `pos` (px along the track) on one
/// axis's bar. `None` when the axis does not scroll.
pub fn press(
    track: f32,
    viewport: f32,
    max_scroll: f32,
    scroll: f32,
    pos: f32,
) -> Option<Press> {
    let (offset, len) = thumb(track, viewport, max_scroll, scroll)?;
    if pos >= offset && pos <= offset + len {
        Some(Press::Drag { grab: pos - offset })
    } else {
        let dir = if pos < offset { -1.0 } else { 1.0 };
        Some(Press::PageJump {
            scroll: (scroll + dir * viewport).clamp(0.0, max_scroll),
        })
    }
}

/// The scroll offset for a drag: the pointer at `pos` (px
/// along the track) holding the thumb at `grab` px inside it.
/// Inverse of [`thumb`]'s offset mapping, clamped to
/// `[0, max_scroll]`. `None` when the axis does not scroll or
/// the thumb fills the track (nothing to drag through).
pub fn drag_scroll(
    track: f32,
    viewport: f32,
    max_scroll: f32,
    grab: f32,
    pos: f32,
) -> Option<f32> {
    let (_, len) = thumb(track, viewport, max_scroll, 0.0)?;
    let travel = track - len;
    if travel <= 0.0 {
        return None;
    }
    let frac = ((pos - grab) / travel).clamp(0.0, 1.0);
    Some(frac * max_scroll)
}

/// Whether `pos` (px across the bar's thickness axis, measured
/// from the viewport edge the bar hugs) is inside the bar.
/// The bar sits flush against the edge — libcosmic's rail is
/// part of the scrollable's layout, not inset — so the hit
/// region is exactly [`BAR_WIDTH`] px from the edge.
pub fn in_bar(from_edge: f32) -> bool {
    (0.0..=BAR_WIDTH).contains(&from_edge)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Record 158's geometry, kept: presence + offset/length.
    #[test]
    fn record161_thumb_presence_and_geometry() {
        assert_eq!(thumb(800.0, 800.0, 0.0, 0.0), None);
        assert_eq!(thumb(800.0, 800.0, f32::INFINITY, 0.0), None);
        assert_eq!(thumb(0.0, 800.0, 400.0, 0.0), None);
        let (off, len) = thumb(800.0, 800.0, 800.0, 0.0).unwrap();
        assert_eq!((off, len), (0.0, 400.0));
        assert_eq!(thumb(800.0, 800.0, 800.0, 400.0), Some((200.0, 400.0)));
        assert_eq!(thumb(800.0, 800.0, 800.0, 800.0), Some((400.0, 400.0)));
        assert_eq!(thumb(800.0, 800.0, 800.0, 9999.0), Some((400.0, 400.0)));
        let (_, len) = thumb(800.0, 800.0, 800_000.0, 0.0).unwrap();
        assert_eq!(len, MIN_THUMB);
    }

    #[test]
    fn record161_press_on_thumb_drags_with_grab_offset() {
        // Thumb spans 200..600 at scroll 400; press at 250
        // grabs 50 px inside it — no jump.
        assert_eq!(
            press(800.0, 800.0, 800.0, 400.0, 250.0),
            Some(Press::Drag { grab: 50.0 })
        );
        // Edges of the thumb are thumb, not track.
        assert_eq!(
            press(800.0, 800.0, 800.0, 400.0, 200.0),
            Some(Press::Drag { grab: 0.0 })
        );
        assert_eq!(
            press(800.0, 800.0, 800.0, 400.0, 600.0),
            Some(Press::Drag { grab: 400.0 })
        );
    }

    #[test]
    fn record161_track_click_page_jumps_one_viewport() {
        // Below the thumb: one viewport (800) down, clamped to
        // the 800 max.
        assert_eq!(
            press(800.0, 800.0, 800.0, 0.0, 700.0),
            Some(Press::PageJump { scroll: 800.0 })
        );
        // Above the thumb: one viewport up, clamped at 0.
        assert_eq!(
            press(800.0, 800.0, 800.0, 800.0, 100.0),
            Some(Press::PageJump { scroll: 0.0 })
        );
        // A longer page: jump is exactly one viewport, not to
        // the press position.
        assert_eq!(
            press(800.0, 800.0, 3200.0, 0.0, 700.0),
            Some(Press::PageJump { scroll: 800.0 })
        );
        // No scroll, no press.
        assert_eq!(press(800.0, 800.0, 0.0, 0.0, 100.0), None);
    }

    #[test]
    fn record161_drag_scroll_inverts_thumb_offset() {
        // Grab the middle of the thumb at scroll 0 (thumb
        // 0..400, grab 200) and pull to the track's end: full
        // scroll. Halfway: half scroll.
        assert_eq!(drag_scroll(800.0, 800.0, 800.0, 200.0, 600.0), Some(800.0));
        assert_eq!(drag_scroll(800.0, 800.0, 800.0, 200.0, 400.0), Some(400.0));
        assert_eq!(drag_scroll(800.0, 800.0, 800.0, 200.0, 200.0), Some(0.0));
        // Past either end clamps.
        assert_eq!(drag_scroll(800.0, 800.0, 800.0, 200.0, 9999.0), Some(800.0));
        assert_eq!(drag_scroll(800.0, 800.0, 800.0, 200.0, -50.0), Some(0.0));
        // Round-trip: drag to a scroll, the thumb offset there
        // puts the pointer back where it was.
        let scroll = drag_scroll(800.0, 800.0, 3200.0, 30.0, 500.0).unwrap();
        let (offset, _) = thumb(800.0, 800.0, 3200.0, scroll).unwrap();
        assert!((offset + 30.0 - 500.0).abs() < 0.01);
        // Nothing to drag when the page fits.
        assert_eq!(drag_scroll(800.0, 800.0, 0.0, 0.0, 100.0), None);
    }

    #[test]
    fn record161_bar_hit_region_is_flush_to_the_edge() {
        assert!(in_bar(0.0));
        assert!(in_bar(BAR_WIDTH));
        assert!(!in_bar(BAR_WIDTH + 0.1));
        assert!(!in_bar(-1.0));
    }
}

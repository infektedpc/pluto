//! Pluto's default colour scheme — the single place that names
//! the libcosmic palette entries Pluto uses (record 72;
//! Joel-confirmed 2026-11-30, corrected to adhere to libcosmic
//! colours).
//!
//! NO hardcoded hex lives here — with one deliberate exception:
//! the accent is hardcoded to Vibrant Blue `#0339F8` in
//! [`accent`] (Erin Bright & Cool, 2026-12-19, superseding
//! Joel's 2026-11-30 record 74 ext_indigo —
//! accent and glow are the same value now; libcosmic's theme
//! theme has no Pluto accent slot). Every other colour is read
//! from the theme at the point of use, so a user accent override
//! or a light theme flows through. The exact dark-default hex
//! values below are records from `cosmic-theme/src/model/dark.ron`
//! (pinned libcosmic rev ecc5fe4) — documentation, not values
//! in code.
//!
//! The scheme, in libcosmic's own words:
//!
//! * Dark grey base — the shell/background stays dark grey as
//!   it is: the theme's component background
//!   (`component.base`; the dark default renders it
//!   as `#2E2E2E` — the palette's `neutral_3` — with the hover
//!   surface `#434343`, the divider and the on-colour both
//!   `#C0C0C0`, all neutral greys, pinned by
//!   `shell_scheme_values` in `lib.rs`).
//!   The hover / divider / border shades are the theme's own
//!   neutral-grey family (`component.hover`, `component.divider`)
//!   and stay as the theme provides them.
//! * White — the palette's `neutral_10`, `#FFFFFF`
//!   ([`white`]). Used where the scheme specifies white: the
//!   "+" plus glyph, the bookmarks-bar delete/edit/add
//!   controls, the tab favicon fallback letter.
//! * Blue accent — Pluto's accent, `Vibrant Blue` `#0339F8`
//!   ([`accent`], Joel-overridden 2026-11-30 record 74;
//!   libcosmic's own accent stays `accent_blue` `#63D0DF`).
//!   Used for hover: every hovered shell icon turns the
//!   accent. The active tab border and the DevTools waterfall
//!   bars read the accent through [`accent`] too, so they match.
//!
//! RESOLVED (Joel 2026-11-30 record 74, superseding record 73):
//! the glow traced `Vibrant Blue` `#0339F8` while the accent was
//! `ext_blue` `#48B9C7` — two different blues. Joel: accent
//! and glow should be the same. The accent is now `Vibrant Blue`
//! `#0339F8` ([`accent`]) — the same value as the glow
//! (`address_glow::GLOW_BLUE`), pinned by
//! `glow_and_accent_are_the_same_remapped_value` in `lib.rs`.

use cosmic::iced::core::Color;

/// Pluto's accent — the hover / accent colour for shell chrome.
/// `Vibrant Blue` `#0339F8`, hardcoded by Joel's override
/// (2026-11-30 record 74): libcosmic's theme accent is
/// `accent_blue` `#63D0DF` and the theme has no Pluto accent
/// slot, so the override lives here. Every Pluto accent read
/// goes through this fn (hover icons, plus glyph, tab border,
/// waterfall bars) so the value stays one hex everywhere.
/// (Caveat: libcosmic's own widgets read the theme accent
/// directly, so any accent a libcosmic widget paints itself
/// still shows `#63D0DF`.)
pub fn accent(_theme: &cosmic::Theme) -> Color {
    Color::from_rgb8(0x03, 0x39, 0xf8)
}

/// White — the palette's `neutral_10`, `#FFFFFF`. Read from
/// the theme, never hardcoded.
/// Bright & Cool violet `#8F00FF` (Erin, 2026-12-18).
pub fn violet() -> Color {
    Color::from_rgb8(0x8f, 0x00, 0xff)
}
/// Bright & Cool turquoise `#40E0D0`.
pub fn turquoise() -> Color {
    Color::from_rgb8(0x40, 0xe0, 0xd0)
}
/// Bright & Cool indigo `#3C40C6`.
pub fn indigo() -> Color {
    Color::from_rgb8(0x3c, 0x40, 0xc6)
}
/// Bright & Cool indigo depth `#4B0082`.
pub fn depth() -> Color {
    Color::from_rgb8(0x4b, 0x00, 0x82)
}

pub fn white(theme: &cosmic::Theme) -> Color {
    Color::from(theme.cosmic().palette.neutral_10)
}

/// The "+" new-tab glyph's colour (record 72): white idle,
/// theme accent on hover. The colour is resolved from the
/// button's style closure at the point of use (see
/// `plus_button_style` in lib.rs), so no app hover tracking
/// is needed.
pub fn plus_glyph_color(theme: &cosmic::Theme, hovered: bool) -> Color {
    if hovered { accent(theme) } else { white(theme) }
}

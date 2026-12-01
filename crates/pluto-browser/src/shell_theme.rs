//! Pluto's default colour scheme — the single place that names
//! the libcosmic palette entries Pluto uses (record 72;
//! Joel-confirmed 2026-11-30, corrected to adhere to libcosmic
//! colours).
//!
//! NO hardcoded hex lives here — with one deliberate exception:
//! the accent is hardcoded to `ext_blue` `#48B9C7` in
//! [`accent`] (Joel's override, 2026-11-30 record 73 —
//! libcosmic's theme accent is `accent_blue` `#63D0DF` and the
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
//! * Blue accent — Pluto's accent, `ext_blue` `#48B9C7`
//!   ([`accent`], Joel-overridden 2026-11-30 record 73;
//!   libcosmic's own accent stays `accent_blue` `#63D0DF`).
//!   Used for hover: every hovered shell icon turns the
//!   accent. The active tab border and the DevTools waterfall
//!   bars read the accent through [`accent`] too, so they match.
//!
//! RESOLVED (Joel 2026-11-30 record 73): the glow traced its own
//! blue `#2f7bff` while the accent was `#63D0DF` — two different
//! blues. Joel remapped both: the glow is now `ext_indigo`
//! `#3E88FF` (`address_glow::GLOW_BLUE`) and the accent is now
//! `ext_blue` `#48B9C7` ([`accent`]). They stay different values
//! by design (the glow is not the accent), pinned by
//! `glow_and_accent_are_distinct_remapped_values` in `lib.rs`.

use cosmic::iced::core::Color;

/// Pluto's accent — the hover / accent colour for shell chrome.
/// `ext_blue` `#48B9C7`, hardcoded by Joel's override
/// (2026-11-30 record 73): libcosmic's theme accent is
/// `accent_blue` `#63D0DF` and the theme has no Pluto accent
/// slot, so the override lives here. Every Pluto accent read
/// goes through this fn (hover icons, plus glyph, tab border,
/// waterfall bars) so the value stays one hex everywhere.
/// (Caveat: libcosmic's own widgets read the theme accent
/// directly, so any accent a libcosmic widget paints itself
/// still shows `#63D0DF`.)
pub fn accent(_theme: &cosmic::Theme) -> Color {
    Color::from_rgb8(0x48, 0xb9, 0xc7)
}

/// White — the palette's `neutral_10`, `#FFFFFF`. Read from
/// the theme, never hardcoded.
pub fn white(theme: &cosmic::Theme) -> Color {
    Color::from(theme.cosmic().palette.neutral_10)
}

/// The "+" new-tab glyph's colour (record 72): white idle,
/// theme accent on hover. The glyph's explicit colour wins over
/// the button style, so the hover state is tracked in the app
/// (see `Message::PlusHovered`) and the colour is resolved
/// here, from the theme, at the point of use.
pub fn plus_glyph_color(theme: &cosmic::Theme, hovered: bool) -> Color {
    if hovered {
        accent(theme)
    } else {
        white(theme)
    }
}

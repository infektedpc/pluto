//! Pluto's default colour scheme — the single place that names
//! the libcosmic palette entries Pluto uses (record 72;
//! Joel-confirmed 2026-11-30, corrected to adhere to libcosmic
//! colours).
//!
//! NO hardcoded hex lives here: every colour is read from the
//! theme at the point of use, so a user accent override or a
//! light theme flows through. The exact dark-default hex values
//! below are records from `cosmic-theme/src/model/dark.ron`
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
//! * Light blue accent — the theme accent, `accent_blue`,
//!   `#63D0DF` by default unless the user overrode it
//!   ([`accent`]). Used for hover: every hovered shell icon
//!   turns the theme accent. The active tab border and the
//!   DevTools waterfall bars already used
//!   `theme.cosmic().accent_color()` and stay on it.
//!
//! CONFLICT (reported, not resolved — Joel to decide): the
//! address-bar glow traces its own blue, `#2f7bff`
//! (`address_glow::GLOW_BLUE`), which is NOT the libcosmic
//! accent `#63D0DF`. Icons now hover `#63D0DF` while the glow
//! traces `#2f7bff`. Either the glow moves to the theme accent
//! or the accent is overridden to `#2f7bff` — that choice is
//! Joel's, so the glow is deliberately left alone here (see
//! `address_glow.rs`, which keeps its own `#2f7bff`).

use cosmic::iced::core::Color;

/// The theme accent — the hover / accent colour for shell
/// chrome. Dark default: `accent_blue` `#63D0DF` (unless the
/// user overrode the accent). Read from the theme, never
/// hardcoded.
pub fn accent(theme: &cosmic::Theme) -> Color {
    Color::from(theme.cosmic().accent_color())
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

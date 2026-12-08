//! Record 134 grep-gate: the header tab strip is left-aligned
//! (Fill viewport, tabs start at the left), the tab title is
//! scheme white, and the chip shows the site's fetched favicon.
//! The pinned iced version's `Widget` trait exposes no `width()`
//! on `&dyn Widget`, so the strip's declared width cannot be
//! read off the element tree — these tests pin the source the
//! way record 131's gate does. They read the source tree (via
//! `CARGO_MANIFEST_DIR`) instead of the crate, so the tokens
//! can appear here without tripping the gate themselves.

use std::path::PathBuf;

fn src_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn lib_rs() -> String {
    std::fs::read_to_string(src_dir().join("lib.rs")).expect("lib.rs is readable")
}

/// The body of `fn name(` in the source: from the signature to
/// the next `fn ` at the same indent. Enough to scope a token
/// check to one function.
fn fn_body(src: &str, name: &str) -> String {
    let sig = format!("fn {name}(");
    let start = src
        .find(&sig)
        .unwrap_or_else(|| panic!("lib.rs must contain `{sig}`"));
    let rest = &src[start..];
    let end = rest[1..]
        .find("\n    fn ")
        .map(|i| i + 1)
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

#[test]
fn record134_tab_strip_viewport_is_fill_not_shrink() {
    let src = lib_rs();
    let body = fn_body(&src, "header_tab_bar");
    // The scrollable viewport must fill the header's center
    // region: libcosmic centers a Shrink child, so Shrink is
    // the record 131 centering bug back again.
    assert!(
        body.contains("cosmic::iced::widget::scrollable(row)"),
        "header_tab_bar must build the strip as a scrollable"
    );
    assert!(
        body.contains(".width(Length::Fill)"),
        "the tab strip scrollable must be Length::Fill so tabs start at the left"
    );
    // The row inside stays Shrink (content-sized): that is what
    // keeps overflow scrolling exactly as record 131 proved.
    assert!(
        body.contains(".width(Length::Shrink)"),
        "the tab row inside the scrollable must stay Shrink so overflow scrolls"
    );
}

#[test]
fn record134_tab_title_is_scheme_white() {
    let src = lib_rs();
    let body = fn_body(&src, "tab_button<'a>");
    // The title text must carry the white class — the inherited
    // theme text colour is not guaranteed white on the dark
    // header bar.
    assert!(
        body.contains("cosmic::theme::Text::Color(crate::shell_theme::white("),
        "tab_button must render the title with Text::Color(shell_theme::white(..))"
    );
}

#[test]
fn record134_tab_chip_shows_the_sites_fetched_favicon() {
    let src = lib_rs();
    let body = fn_body(&src, "favicon_element");
    // The chip renders the tab's fetched favicon from the
    // resources table — not a placeholder. The fetch path is the
    // worker's FaviconChanged -> tab.favicon_id (record 93);
    // the header chip reuses it, it does not invent its own.
    assert!(
        body.contains("tab.favicon_id"),
        "favicon_element must render the tab's fetched favicon (tab.favicon_id)"
    );
    assert!(
        body.contains("pluto_paint::Resource::Image"),
        "favicon_element must render the fetched favicon image from the resources table"
    );
}

#[test]
fn record134_blank_tabs_keep_default_icon_and_no_title() {
    // Blank tabs (about:blank, no title/favicon) keep the
    // default icon: favicon_element falls back to
    // `default_favicon` (Pluto's own icon), never an invented
    // placeholder title.
    let src = lib_rs();
    let body = fn_body(&src, "favicon_element");
    assert!(
        body.contains("self.default_favicon"),
        "favicon_element must fall back to the default icon when a tab has no site favicon"
    );
}

#[test]
fn record136_active_tab_has_plain_blue_outline_not_a_glow_ring() {
    // Record 136 corrects record 134: the active tab's indicator
    // is a plain blue outline — the 2px accent border in
    // `tab_chip_style` — not the AddressGlow ring record 134
    // stacked under the chip in `tab_button`. The loading glow
    // stays on the address bar only (`AddressGlow::for_active`
    // is still used there); no glow canvas is built for a tab.
    let src = lib_rs();
    let chip = fn_body(&src, "tab_chip_style");
    assert!(
        chip.contains("if active { 2.0 } else { 1.0 },"),
        "tab_chip_style must give the active tab a 2px border and an inactive tab 1px"
    );
    assert!(
        chip.contains("crate::shell_theme::accent(theme)"),
        "the active tab's border must be the accent blue"
    );
    let button = fn_body(&src, "tab_button<'a>");
    assert!(
        !button.contains("complete: true,"),
        "tab_button must not build an AddressGlow ring for the active tab"
    );
    assert!(
        !button.contains("if active {"),
        "tab_button must not add any underlay for the active tab"
    );
    assert!(
        src.contains("AddressGlow::for_active"),
        "the address-bar loading glow must still exist (record 136 touches tabs only)"
    );
}

#[test]
fn record134_frozen_tab_chip_is_filled_freeze_blue() {
    // A frozen tab's whole chip is freeze blue — the fill
    // backgrounds a frozen chip with GLOW_BLUE (#3E88FF), not
    // just a glow or an accent edge. Record 142 moved the
    // fill decision into the shared `tab_chip_background`
    // (the title fade needs the same colour), so the pin
    // follows it there — and `tab_chip_style` must still
    // take its background from that helper, so the chip
    // really gets the fill.
    let src = lib_rs();
    let bg = fn_body(&src, "tab_chip_background");
    assert!(
        bg.contains("address_glow::GLOW_BLUE"),
        "tab_chip_background must fill a frozen tab's chip with GLOW_BLUE"
    );
    assert!(
        bg.contains("if frozen {"),
        "tab_chip_background must branch on frozen for the fill"
    );
    let chip = fn_body(&src, "tab_chip_style");
    assert!(
        chip.contains("tab_chip_background(theme, active, frozen)"),
        "tab_chip_style must fill the chip from the shared tab_chip_background"
    );
}

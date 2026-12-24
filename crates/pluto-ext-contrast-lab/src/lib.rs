//! Contrast Lab — WCAG contrast checker, first-party Pluto
//! extension guest.
//!
//! Deliberately the least-privilege shape: manifest permission
//! `ui` only. The guest calls no host interface except the
//! popup render the SDK does after every event — no tabs, no
//! archive, no identity. All state (foreground + background
//! RGB) lives in the guest; all math is the pure
//! [`contrast`] module.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later

// Native builds exist only to unit-test the pure module; the
// popup state machine is reachable only in the wasm component.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

pub mod contrast;

use contrast::{contrast_ratio, relative_luminance, verdicts, Rgb};
use pluto_ext_sdk::prelude::*;

// The WIT bindings + export only exist in the wasm component;
// gating them lets `cargo test` run the pure module natively.
#[cfg(target_arch = "wasm32")]
wit_bindgen::generate!({
    path: "../pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

/// Bright & Cool palette pairs: (label, foreground, background).
/// Labels carry both hexes because the popup widget set has no
/// colour-swatch widget — the hex text is the swatch.
const PRESETS: &[(&str, Rgb, Rgb)] = &[
    (
        "White on Vibrant Blue",
        Rgb::new(0xFF, 0xFF, 0xFF),
        Rgb::new(0x03, 0x39, 0xF8),
    ),
    (
        "White on Vibrant Indigo",
        Rgb::new(0xFF, 0xFF, 0xFF),
        Rgb::new(0x3C, 0x40, 0xC6),
    ),
    (
        "Turquoise on Indigo depth",
        Rgb::new(0x40, 0xE0, 0xD0),
        Rgb::new(0x4B, 0x00, 0x82),
    ),
    (
        "Black on Turquoise",
        Rgb::new(0x00, 0x00, 0x00),
        Rgb::new(0x40, 0xE0, 0xD0),
    ),
    (
        "White on near-black",
        Rgb::new(0xFF, 0xFF, 0xFF),
        Rgb::new(0x10, 0x10, 0x14),
    ),
    (
        "Near-black on off-white",
        Rgb::new(0x10, 0x10, 0x14),
        Rgb::new(0xF4, 0xF4, 0xF8),
    ),
];

struct ContrastLab {
    fg: Rgb,
    bg: Rgb,
}

impl Default for ContrastLab {
    fn default() -> Self {
        // White on Vibrant Blue #0339F8.
        Self {
            fg: PRESETS[0].1,
            bg: PRESETS[0].2,
        }
    }
}

fn pass_fail(ok: bool) -> &'static str {
    if ok {
        "PASS"
    } else {
        "FAIL"
    }
}

/// Slider change values arrive as an f32 string; clamp and
/// round to a byte. Garbage keeps the current channel.
fn channel_from(value: &str, current: u8) -> u8 {
    match value.trim().parse::<f32>() {
        Ok(v) if v.is_finite() => v.round().clamp(0.0, 255.0) as u8,
        _ => current,
    }
}

impl Extension for ContrastLab {
    fn on_load(&mut self) {}

    fn on_ui_event(&mut self, id: &str, _event_type: &str, value: &str) {
        match id {
            "swap" => std::mem::swap(&mut self.fg, &mut self.bg),
            "fg-r" => self.fg.r = channel_from(value, self.fg.r),
            "fg-g" => self.fg.g = channel_from(value, self.fg.g),
            "fg-b" => self.fg.b = channel_from(value, self.fg.b),
            "bg-r" => self.bg.r = channel_from(value, self.bg.r),
            "bg-g" => self.bg.g = channel_from(value, self.bg.g),
            "bg-b" => self.bg.b = channel_from(value, self.bg.b),
            _ => {
                if let Some(idx) = id
                    .strip_prefix("preset-")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    if let Some((_, fg, bg)) = PRESETS.get(idx) {
                        self.fg = *fg;
                        self.bg = *bg;
                    }
                }
            }
        }
    }

    fn view(&self) -> Widget {
        let ratio = contrast_ratio(self.fg, self.bg);
        let v = verdicts(ratio);
        let mut children = vec![
            Widget::text("Contrast Lab — WCAG checker"),
            Widget::text(format!("Text (fg): {}", self.fg.to_hex())),
            Widget::text(format!("Background (bg): {}", self.bg.to_hex())),
            Widget::text(format!("Contrast ratio: {ratio:.2}:1")),
            Widget::text(format!(
                "AA normal text (>= 4.5): {}",
                pass_fail(v.aa_normal)
            )),
            Widget::text(format!(
                "AA large text (>= 3.0): {}",
                pass_fail(v.aa_large)
            )),
            Widget::text(format!(
                "AAA normal text (>= 7.0): {}",
                pass_fail(v.aaa_normal)
            )),
            Widget::text(format!(
                "AAA large text (>= 4.5): {}",
                pass_fail(v.aaa_large)
            )),
            Widget::text(format!(
                "Luminance fg: {:.4}  bg: {:.4}",
                relative_luminance(self.fg),
                relative_luminance(self.bg)
            )),
            Widget::slider(
                "fg-r",
                format!("FG red: {}", self.fg.r),
                0.0,
                255.0,
                self.fg.r as f32,
            ),
            Widget::slider(
                "fg-g",
                format!("FG green: {}", self.fg.g),
                0.0,
                255.0,
                self.fg.g as f32,
            ),
            Widget::slider(
                "fg-b",
                format!("FG blue: {}", self.fg.b),
                0.0,
                255.0,
                self.fg.b as f32,
            ),
            Widget::slider(
                "bg-r",
                format!("BG red: {}", self.bg.r),
                0.0,
                255.0,
                self.bg.r as f32,
            ),
            Widget::slider(
                "bg-g",
                format!("BG green: {}", self.bg.g),
                0.0,
                255.0,
                self.bg.g as f32,
            ),
            Widget::slider(
                "bg-b",
                format!("BG blue: {}", self.bg.b),
                0.0,
                255.0,
                self.bg.b as f32,
            ),
            Widget::button("swap", "Swap fg / bg"),
            Widget::text("Bright & Cool presets:"),
        ];
        for (i, (label, fg, bg)) in PRESETS.iter().enumerate() {
            let active = *fg == self.fg && *bg == self.bg;
            children.push(Widget::button_active(
                format!("preset-{i}"),
                format!("{label} {} on {}", fg.to_hex(), bg.to_hex()),
                active,
            ));
        }
        Widget::column(children)
    }
}

#[cfg(target_arch = "wasm32")]
pluto_ext_sdk::register_extension!(ContrastLab);

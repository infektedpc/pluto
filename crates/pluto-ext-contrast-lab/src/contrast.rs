//! Pure WCAG 2.x contrast math. No host calls, no state —
//! unit-testable natively.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later

/// An sRGB colour, one byte per channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// "#RRGGBB", uppercase.
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Parse "#RRGGBB" or "RRGGBB" (case-insensitive).
    pub fn from_hex(s: &str) -> Option<Self> {
        let s = s.strip_prefix('#').unwrap_or(s);
        if s.len() != 6 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        Some(Self::new(
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
        ))
    }
}

/// Linearize one sRGB channel (WCAG 2.x / IEC 61966-2-1):
/// c/12.92 below the knee, ((c+0.055)/1.055)^2.4 above it,
/// where c is the channel scaled to 0..=1.
fn linearize(channel: u8) -> f64 {
    let c = channel as f64 / 255.0;
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance, 0.0 (black) ..= 1.0 (white).
pub fn relative_luminance(c: Rgb) -> f64 {
    0.2126 * linearize(c.r) + 0.7152 * linearize(c.g) + 0.0722 * linearize(c.b)
}

/// WCAG contrast ratio, 1.0 (identical) ..= 21.0 (black/white).
/// Symmetric: argument order does not matter.
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// The four WCAG verdicts for a ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdicts {
    /// AA, normal text: >= 4.5
    pub aa_normal: bool,
    /// AA, large text: >= 3.0
    pub aa_large: bool,
    /// AAA, normal text: >= 7.0
    pub aaa_normal: bool,
    /// AAA, large text: >= 4.5
    pub aaa_large: bool,
}

pub fn verdicts(ratio: f64) -> Verdicts {
    Verdicts {
        aa_normal: ratio >= 4.5,
        aa_large: ratio >= 3.0,
        aaa_normal: ratio >= 7.0,
        aaa_large: ratio >= 4.5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: Rgb = Rgb::new(0, 0, 0);
    const WHITE: Rgb = Rgb::new(255, 255, 255);

    fn approx(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected} ± {tol}, got {actual}"
        );
    }

    #[test]
    fn black_on_white_is_21() {
        approx(contrast_ratio(BLACK, WHITE), 21.0, 0.01);
        approx(contrast_ratio(WHITE, BLACK), 21.0, 0.01);
    }

    #[test]
    fn same_colour_is_1() {
        approx(contrast_ratio(WHITE, WHITE), 1.0, 0.001);
        let c = Rgb::from_hex("#0339F8").unwrap();
        approx(contrast_ratio(c, c), 1.0, 0.001);
    }

    #[test]
    fn luminance_endpoints() {
        approx(relative_luminance(BLACK), 0.0, 0.0001);
        approx(relative_luminance(WHITE), 1.0, 0.0001);
    }

    #[test]
    fn grey_767676_passes_aa_normal() {
        // The classic lightest grey that passes AA on white.
        let grey = Rgb::from_hex("#767676").unwrap();
        let ratio = contrast_ratio(grey, WHITE);
        approx(ratio, 4.54, 0.02);
        assert!(verdicts(ratio).aa_normal);
    }

    #[test]
    fn grey_777777_fails_aa_normal() {
        // One step lighter and AA normal fails; AA large passes.
        let grey = Rgb::from_hex("#777777").unwrap();
        let ratio = contrast_ratio(grey, WHITE);
        approx(ratio, 4.48, 0.02);
        let v = verdicts(ratio);
        assert!(!v.aa_normal);
        assert!(v.aa_large);
        assert!(!v.aaa_normal);
        assert!(!v.aaa_large);
    }

    #[test]
    fn verdict_thresholds_are_inclusive() {
        assert!(verdicts(4.5).aa_normal && verdicts(4.5).aaa_large);
        assert!(verdicts(3.0).aa_large);
        assert!(verdicts(7.0).aaa_normal);
        assert!(!verdicts(4.49).aa_normal);
        assert!(!verdicts(2.99).aa_large);
        assert!(!verdicts(6.99).aaa_normal);
    }

    #[test]
    fn hex_round_trip() {
        for hex in ["#0339F8", "#3C40C6", "#40E0D0", "#4B0082", "#101014", "#F4F4F8"] {
            assert_eq!(Rgb::from_hex(hex).unwrap().to_hex(), hex);
        }
        assert_eq!(Rgb::from_hex("0339f8").unwrap().to_hex(), "#0339F8");
        assert_eq!(Rgb::new(3, 57, 248).to_hex(), "#0339F8");
    }

    #[test]
    fn hex_rejects_garbage() {
        assert_eq!(Rgb::from_hex(""), None);
        assert_eq!(Rgb::from_hex("#12345"), None);
        assert_eq!(Rgb::from_hex("#1234567"), None);
        assert_eq!(Rgb::from_hex("#GGGGGG"), None);
        assert_eq!(Rgb::from_hex("#12 456"), None);
    }

    #[test]
    fn default_pair_white_on_vibrant_blue() {
        // Default popup state; ratio pinned so a math change is loud.
        let blue = Rgb::from_hex("#0339F8").unwrap();
        let ratio = contrast_ratio(WHITE, blue);
        assert!(ratio > 7.0, "expected AAA normal pass, got {ratio}");
        assert!(verdicts(ratio).aaa_normal);
    }
}

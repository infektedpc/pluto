//! Passphrase Forge — first-party Pluto extension.
//!
//! Generates strong passphrases/passwords entirely in-guest
//! from OS/WASI randomness (`getrandom` → `wasi:random/random`,
//! linked by the host's locked-down WASI context). Permission:
//! `ui` only — no tabs, no archive, no identity. If randomness
//! fails, the popup shows an honest error; there is no seeded
//! PRNG fallback, ever. Secrets are never logged.
//!
//! There is no clipboard API in the extension contract, so the
//! popup says so plainly: read it, type it where needed, store
//! it in a password manager. Generating a new one replaces it.
//!
//! The pure logic lives in `forge` (unit-tested natively); the
//! WIT guest glue below only compiles for wasm32, which is what
//! lets `cargo test` run on the host.

pub mod forge;

#[cfg(target_arch = "wasm32")]
mod guest {
    use crate::forge::{
        charset, passphrase, passphrase_entropy_bits, password, password_entropy_bits,
        ByteSource, Separator,
    };
    use pluto_ext_sdk::prelude::*;

    wit_bindgen::generate!({
        path: "../pluto-ext/wit/browser.wit",
        world: "browser-extension",
    });

    /// Byte source backed by `getrandom`, refilling a small
    /// buffer as needed. A `getrandom` failure is an error the
    /// popup shows — never a reason to invent weaker bytes.
    struct OsSource {
        buf: [u8; 128],
        pos: usize,
    }

    impl OsSource {
        fn new() -> Self {
            // pos == len forces a fill on first use.
            Self { buf: [0; 128], pos: 128 }
        }
    }

    impl ByteSource for OsSource {
        fn next_byte(&mut self) -> Result<u8, String> {
            if self.pos >= self.buf.len() {
                getrandom::fill(&mut self.buf)
                    .map_err(|e| format!("random source unavailable: {e}"))?;
                self.pos = 0;
            }
            let byte = self.buf[self.pos];
            self.pos += 1;
            Ok(byte)
        }
    }

    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Mode {
        Words,
        Password,
    }

    struct Forge {
        mode: Mode,
        word_count: usize,
        separator: Separator,
        capitalise: bool,
        append_digit: bool,
        pw_length: usize,
        pw_symbols: bool,
        pw_digits: bool,
        pw_uppercase: bool,
        secret: Option<String>,
        entropy_bits: f64,
        error: Option<String>,
    }

    impl Default for Forge {
        fn default() -> Self {
            Self {
                mode: Mode::Words,
                word_count: 5,
                separator: Separator::Hyphen,
                capitalise: false,
                append_digit: false,
                pw_length: 20,
                pw_symbols: true,
                pw_digits: true,
                pw_uppercase: true,
                secret: None,
                entropy_bits: 0.0,
                error: None,
            }
        }
    }

    impl Forge {
        fn generate(&mut self) {
            let mut source = OsSource::new();
            let result = match self.mode {
                Mode::Words => passphrase(
                    &mut source,
                    self.word_count,
                    self.separator,
                    self.capitalise,
                    self.append_digit,
                )
                .map(|secret| {
                    (
                        secret,
                        passphrase_entropy_bits(self.word_count, self.append_digit),
                    )
                }),
                Mode::Password => {
                    let set = charset(self.pw_symbols, self.pw_digits, self.pw_uppercase);
                    let bits = password_entropy_bits(self.pw_length, set.chars().count());
                    password(&mut source, self.pw_length, &set)
                        .map(|secret| (secret, bits))
                }
            };
            match result {
                Ok((secret, bits)) => {
                    self.secret = Some(secret);
                    self.entropy_bits = bits;
                    self.error = None;
                }
                Err(message) => {
                    // Honest failure: no secret, no fallback.
                    self.secret = None;
                    self.error = Some(message);
                }
            }
        }

        fn toggle(value: &str, current: bool) -> bool {
            match value {
                "true" => true,
                "false" => false,
                _ => !current,
            }
        }

        fn slider_usize(value: &str, min: usize, max: usize, current: usize) -> usize {
            value
                .parse::<f32>()
                .map(|v| (v.round() as i64).clamp(min as i64, max as i64) as usize)
                .unwrap_or(current)
        }
    }

    impl Extension for Forge {
        fn on_load(&mut self) {
            self.generate();
        }

        fn on_ui_event(&mut self, id: &str, _event_type: &str, value: &str) {
            match id {
                "mode-words" => self.mode = Mode::Words,
                "mode-password" => self.mode = Mode::Password,
                "generate" => {}
                "sep-hyphen" => self.separator = Separator::Hyphen,
                "sep-space" => self.separator = Separator::Space,
                "sep-dot" => self.separator = Separator::Dot,
                "capitalise" => self.capitalise = Self::toggle(value, self.capitalise),
                "append-digit" => {
                    self.append_digit = Self::toggle(value, self.append_digit)
                }
                "word-count" => {
                    self.word_count = Self::slider_usize(value, 3, 8, self.word_count)
                }
                "pw-length" => {
                    self.pw_length = Self::slider_usize(value, 12, 32, self.pw_length)
                }
                "pw-symbols" => self.pw_symbols = Self::toggle(value, self.pw_symbols),
                "pw-digits" => self.pw_digits = Self::toggle(value, self.pw_digits),
                "pw-uppercase" => {
                    self.pw_uppercase = Self::toggle(value, self.pw_uppercase)
                }
                _ => return, // Unknown id: keep the current secret.
            }
            // Generate button, mode switch, and every setting
            // change all produce a fresh secret.
            self.generate();
        }

        fn view(&self) -> Widget {
            let mut children = vec![
                Widget::text("Passphrase Forge"),
                Widget::row(vec![
                    Widget::button_active("mode-words", "Words", self.mode == Mode::Words),
                    Widget::button_active(
                        "mode-password",
                        "Password",
                        self.mode == Mode::Password,
                    ),
                ]),
            ];

            match (&self.secret, &self.error) {
                (Some(secret), _) => {
                    children.push(Widget::text(secret.clone()));
                    children.push(Widget::text(format!(
                        "About {:.0} bits of entropy",
                        self.entropy_bits
                    )));
                }
                (None, Some(error)) => {
                    children.push(Widget::text(format!("Error: {error}")));
                    children.push(Widget::text("No secret generated."));
                }
                (None, None) => children.push(Widget::text("No secret yet.")),
            }

            children.push(Widget::button("generate", "Generate new"));

            match self.mode {
                Mode::Words => {
                    children.push(Widget::slider(
                        "word-count",
                        format!("Words: {}", self.word_count),
                        3.0,
                        8.0,
                        self.word_count as f32,
                    ));
                    children.push(Widget::row(vec![
                        Widget::button_active(
                            "sep-hyphen",
                            "hyphen -",
                            self.separator == Separator::Hyphen,
                        ),
                        Widget::button_active(
                            "sep-space",
                            "space",
                            self.separator == Separator::Space,
                        ),
                        Widget::button_active(
                            "sep-dot",
                            "dot .",
                            self.separator == Separator::Dot,
                        ),
                    ]));
                    children.push(Widget::toggle(
                        "capitalise",
                        "Capitalise words",
                        self.capitalise,
                    ));
                    if self.capitalise {
                        children.push(Widget::text(
                            "Capitals add 0 bits (fixed rule).",
                        ));
                    }
                    children.push(Widget::toggle(
                        "append-digit",
                        "Append a digit",
                        self.append_digit,
                    ));
                }
                Mode::Password => {
                    children.push(Widget::slider(
                        "pw-length",
                        format!("Length: {}", self.pw_length),
                        12.0,
                        32.0,
                        self.pw_length as f32,
                    ));
                    children.push(Widget::toggle(
                        "pw-symbols",
                        "Symbols",
                        self.pw_symbols,
                    ));
                    children.push(Widget::toggle("pw-digits", "Digits", self.pw_digits));
                    children.push(Widget::toggle(
                        "pw-uppercase",
                        "Uppercase",
                        self.pw_uppercase,
                    ));
                    children.push(Widget::text("Lowercase always on."));
                }
            }

            children.push(Widget::text("Shown here only. No clipboard."));
            children.push(Widget::text(
                "Type it where needed, or save it",
            ));
            children.push(Widget::text("in a password manager."));
            children.push(Widget::text("A new one replaces this one."));

            Widget::column(children)
        }
    }

    pluto_ext_sdk::register_extension!(Forge);
}

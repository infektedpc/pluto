//! Pure passphrase/password generation logic.
//!
//! Everything here is deterministic given a byte source, so it
//! unit-tests natively with fixed bytes. The guest feeds it
//! bytes from `getrandom` (OS / WASI `wasi:random/random`);
//! there is deliberately NO fallback PRNG anywhere in this
//! crate — if randomness is unavailable, generation fails
//! honestly instead of producing a guessable secret.
//!
//! Sampling is unbiased: indices come from rejection sampling
//! (draws at or above the largest multiple of `n` that fits the
//! draw range are discarded), never `byte % n` on raw bytes.

/// A source of random bytes. `Err` carries a human-readable
/// reason; callers must surface it, not substitute weaker bytes.
pub trait ByteSource {
    fn next_byte(&mut self) -> Result<u8, String>;
}

/// Fixed byte source for tests: yields the slice in order, then
/// errors when exhausted.
pub struct SliceSource<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SliceSource<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub fn consumed(&self) -> usize {
        self.pos
    }
}

impl ByteSource for SliceSource<'_> {
    fn next_byte(&mut self) -> Result<u8, String> {
        let byte = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "byte source exhausted".to_string())?;
        self.pos += 1;
        Ok(byte)
    }
}

/// Uniform index in `0..n` via rejection sampling.
///
/// Draws one byte when `n <= 256`, two bytes (little-endian)
/// when `n <= 65536`. Draws `>= range - (range % n)` are
/// rejected and redrawn, so every index is exactly equally
/// likely. Panics only on a programmer error (`n` out of range);
/// byte-source failures propagate as `Err`.
pub fn unbiased_index<S: ByteSource>(source: &mut S, n: usize) -> Result<usize, String> {
    assert!((1..=65536).contains(&n), "unbiased_index: n={n}");
    if n == 1 {
        return Ok(0);
    }
    let (range, bytes_per_draw) = if n <= 256 { (256usize, 1) } else { (65536usize, 2) };
    let limit = range - (range % n);
    loop {
        let mut draw = 0usize;
        for i in 0..bytes_per_draw {
            draw |= (source.next_byte()? as usize) << (8 * i);
        }
        if draw < limit {
            return Ok(draw % n);
        }
        // Out of range: reject and redraw (no modulo bias).
    }
}

/// Embedded wordlist: 320 common, distinct, lowercase words
/// written for this extension. 320 words ≈ 8.32 bits per word.
pub const WORDS: &[&str] = &[
    "apple", "arrow", "atlas", "autumn", "bacon", "badge", "bagel", "bamboo",
    "banjo", "basket", "beacon", "bear", "berry", "bicycle", "birch", "biscuit",
    "blanket", "blaze", "blueberry", "boat", "bobcat", "bonfire", "book", "boot",
    "bottle", "boulder", "breeze", "brick", "bridge", "brook", "broom", "bubble",
    "bucket", "buffalo", "button", "cabin", "cactus", "cake", "camel", "camp",
    "candle", "canyon", "caramel", "carbon", "carpet", "carrot", "castle", "cat",
    "cedar", "chalk", "champion", "channel", "cheese", "cherry", "chestnut", "chicken",
    "chimney", "cinnamon", "circle", "citrus", "cliff", "clock", "cloud", "clover",
    "cobalt", "cocoa", "coconut", "coffee", "coin", "comet", "compass", "copper",
    "coral", "corn", "cottage", "cotton", "coyote", "cradle", "crane", "creek",
    "cricket", "crown", "crystal", "cucumber", "cupcake", "current", "curtain", "cushion",
    "daisy", "dance", "dandelion", "dawn", "desert", "diamond", "dice", "dolphin",
    "domino", "door", "dove", "dragon", "driftwood", "drum", "dune", "dusk",
    "eagle", "echo", "eclipse", "elm", "ember", "emerald", "engine", "falcon",
    "feather", "fern", "festival", "fig", "finch", "fir", "firefly", "fjord",
    "flame", "flannel", "flint", "flour", "flower", "flute", "fog", "forest",
    "fork", "fortress", "fountain", "fox", "frost", "garden", "garlic", "garnet",
    "gate", "glacier", "glass", "globe", "glove", "goat", "gold", "goose",
    "granite", "grape", "gravel", "grove", "guitar", "hammer", "harbor", "harvest",
    "hat", "hazel", "hearth", "hedge", "heron", "hill", "hive", "holly",
    "honey", "horizon", "horn", "horse", "hotel", "hound", "iceberg", "icon",
    "igloo", "ink", "island", "ivory", "jacket", "jaguar", "jasper", "jazz",
    "jelly", "jewel", "jungle", "juniper", "kangaroo", "kettle", "key", "kite",
    "kiwi", "ladder", "lagoon", "lake", "lamp", "lantern", "lark", "laser",
    "laurel", "lava", "leaf", "lemon", "leopard", "lettuce", "lighthouse", "lilac",
    "lily", "lime", "linen", "lion", "lizard", "lobster", "lodge", "lotus",
    "lumber", "lunar", "magnet", "mango", "maple", "marble", "marmalade", "marsh",
    "meadow", "melon", "mesa", "meteor", "mint", "mirror", "mitten", "mocha",
    "mole", "monarch", "monkey", "moon", "moose", "morning", "mosaic", "moss",
    "moth", "mountain", "mouse", "muffin", "mulberry", "mushroom", "mustard", "nectar",
    "needle", "nest", "nettle", "nightingale", "nutmeg", "oak", "oasis", "oat",
    "ocean", "olive", "onion", "onyx", "opal", "orange", "orchard", "orchid",
    "otter", "owl", "oyster", "paddle", "palace", "palm", "panda", "panther",
    "paper", "parade", "parcel", "park", "parrot", "parsley", "pasture", "patch",
    "path", "peach", "peanut", "pearl", "pebble", "pecan", "pelican", "penguin",
    "pepper", "perch", "perfume", "petal", "piano", "pickle", "picnic", "pier",
    "pigeon", "pine", "pink", "pioneer", "pirate", "pistol", "pizza", "planet",
    "plank", "plum", "pocket", "poem", "polar", "pond", "pony", "pool",
    "poppy", "porch", "porcupine", "portal", "prairie", "prism", "puddle", "pumpkin",
    "purple", "puzzle", "pyramid", "quartz", "queen", "quilt", "rabbit", "raccoon",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Separator {
    Hyphen,
    Space,
    Dot,
}

impl Separator {
    pub fn as_str(self) -> &'static str {
        match self {
            Separator::Hyphen => "-",
            Separator::Space => " ",
            Separator::Dot => ".",
        }
    }
}

/// Generate a passphrase of `word_count` words joined by `sep`.
/// `capitalise` upper-cases each word's first letter (a fixed
/// rule — it adds no entropy, see `passphrase_entropy_bits`).
/// `append_digit` appends one uniform digit 0-9 at the end.
pub fn passphrase<S: ByteSource>(
    source: &mut S,
    word_count: usize,
    sep: Separator,
    capitalise: bool,
    append_digit: bool,
) -> Result<String, String> {
    let mut words = Vec::with_capacity(word_count);
    for _ in 0..word_count {
        let word = WORDS[unbiased_index(source, WORDS.len())?];
        if capitalise {
            let mut chars = word.chars();
            let first = chars.next().unwrap_or_default().to_ascii_uppercase();
            words.push(format!("{first}{}", chars.as_str()));
        } else {
            words.push(word.to_string());
        }
    }
    let mut out = words.join(sep.as_str());
    if append_digit {
        let digit = unbiased_index(source, 10)?;
        out.push(char::from_digit(digit as u32, 10).unwrap_or('0'));
    }
    Ok(out)
}

/// Honest entropy for passphrase mode: `count * log2(list_size)`,
/// plus `log2(10)` ≈ 3.32 bits when a random digit is appended.
/// Capitalising is a deterministic rule an attacker can assume,
/// so it adds 0 bits and is not counted. Separator choice is a
/// user setting, not per-secret randomness, so it adds 0 too.
pub fn passphrase_entropy_bits(word_count: usize, append_digit: bool) -> f64 {
    let mut bits = word_count as f64 * (WORDS.len() as f64).log2();
    if append_digit {
        bits += 10f64.log2();
    }
    bits
}

pub const LOWERCASE: &str = "abcdefghijklmnopqrstuvwxyz";
pub const UPPERCASE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
pub const DIGITS: &str = "0123456789";
pub const SYMBOLS: &str = "!@#$%^&*()-_=+[]{};:,.?/";

/// Build the password charset. Lowercase is always included so
/// the charset is never empty.
pub fn charset(symbols: bool, digits: bool, uppercase: bool) -> String {
    let mut set = String::from(LOWERCASE);
    if uppercase {
        set.push_str(UPPERCASE);
    }
    if digits {
        set.push_str(DIGITS);
    }
    if symbols {
        set.push_str(SYMBOLS);
    }
    set
}

/// Generate a password of `length` characters, each drawn
/// uniformly (rejection sampling) from `set`.
pub fn password<S: ByteSource>(
    source: &mut S,
    length: usize,
    set: &str,
) -> Result<String, String> {
    let chars: Vec<char> = set.chars().collect();
    assert!(!chars.is_empty(), "password: empty charset");
    let mut out = String::with_capacity(length);
    for _ in 0..length {
        out.push(chars[unbiased_index(source, chars.len())?]);
    }
    Ok(out)
}

/// Entropy for password mode: `length * log2(charset_size)`.
/// (Each position is an independent uniform draw, so this is
/// exact, not an estimate of human choice.)
pub fn password_entropy_bits(length: usize, charset_size: usize) -> f64 {
    length as f64 * (charset_size as f64).log2()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn rejection_sampling_skips_out_of_range_bytes() {
        // n=10: limit = 256 - 6 = 250, so 250..=255 are rejected.
        let mut src = SliceSource::new(&[255, 250, 7]);
        assert_eq!(unbiased_index(&mut src, 10).unwrap(), 7);
        assert_eq!(src.consumed(), 3);
    }

    #[test]
    fn rejection_sampling_two_byte_draws() {
        // n=320: range 65536, 65536 % 320 = 256, limit = 65280.
        // 0xFFFF = 65535 is rejected; next draw 0x0005 -> index 5.
        let mut src = SliceSource::new(&[0xFF, 0xFF, 0x05, 0x00]);
        assert_eq!(unbiased_index(&mut src, 320).unwrap(), 5);
        assert_eq!(src.consumed(), 4);
    }

    #[test]
    fn index_one_consumes_nothing() {
        let mut src = SliceSource::new(&[]);
        assert_eq!(unbiased_index(&mut src, 1).unwrap(), 0);
        assert_eq!(src.consumed(), 0);
    }

    #[test]
    fn exhausted_source_errors() {
        let mut src = SliceSource::new(&[255]);
        assert!(unbiased_index(&mut src, 10).is_err());
    }

    #[test]
    fn wordlist_size_and_distinctness() {
        assert!(WORDS.len() >= 256, "wordlist has {} words", WORDS.len());
        let unique: HashSet<&&str> = WORDS.iter().collect();
        assert_eq!(unique.len(), WORDS.len(), "duplicate words in list");
        for word in WORDS {
            assert!(
                word.chars().all(|c| c.is_ascii_lowercase()),
                "word not plain lowercase: {word}"
            );
        }
    }

    #[test]
    fn passphrase_shape_and_options() {
        // Two-byte draws: indices 0, 1, 2 -> apple, arrow, atlas.
        let bytes = [0, 0, 1, 0, 2, 0, 9];
        let mut src = SliceSource::new(&bytes);
        let phrase = passphrase(&mut src, 3, Separator::Hyphen, true, true).unwrap();
        assert_eq!(phrase, "Apple-Arrow-Atlas9");

        let mut src = SliceSource::new(&bytes);
        let phrase = passphrase(&mut src, 3, Separator::Dot, false, false).unwrap();
        assert_eq!(phrase, "apple.arrow.atlas");
    }

    #[test]
    fn passphrase_entropy_values() {
        // 320 words -> log2(320) ≈ 8.3219 bits/word.
        let five = passphrase_entropy_bits(5, false);
        assert!((five - 41.61).abs() < 0.01, "five words: {five}");
        let with_digit = passphrase_entropy_bits(5, true);
        assert!((with_digit - five - 3.3219).abs() < 0.001);
        assert!(passphrase_entropy_bits(8, false) > passphrase_entropy_bits(3, false));
    }

    #[test]
    fn charset_building() {
        assert_eq!(charset(false, false, false), LOWERCASE);
        assert_eq!(charset(false, false, true).len(), 52);
        assert_eq!(charset(false, true, true).len(), 62);
        assert_eq!(charset(true, true, true).len(), 62 + SYMBOLS.len());
        let set = charset(true, true, true);
        let unique: HashSet<char> = set.chars().collect();
        assert_eq!(unique.len(), set.len(), "duplicate chars in charset");
    }

    #[test]
    fn password_length_and_membership() {
        // Cycling bytes 0..=200 stay under every rejection limit
        // used here (charset 62 -> limit 248).
        let bytes: Vec<u8> = (0..=200u8).cycle().take(64).collect();
        let set = charset(false, true, true);
        let mut src = SliceSource::new(&bytes);
        let pw = password(&mut src, 20, &set).unwrap();
        assert_eq!(pw.chars().count(), 20);
        assert!(pw.chars().all(|c| set.contains(c)), "char outside charset");

        let set = charset(true, true, true);
        let mut src = SliceSource::new(&bytes);
        let pw = password(&mut src, 32, &set).unwrap();
        assert_eq!(pw.chars().count(), 32);
        assert!(pw.chars().all(|c| set.contains(c)));
    }

    #[test]
    fn password_entropy_values() {
        // 20 chars from 62 -> 20 * log2(62) ≈ 119.08 bits.
        let bits = password_entropy_bits(20, 62);
        assert!((bits - 119.08).abs() < 0.01, "bits: {bits}");
        assert_eq!(password_entropy_bits(10, 2), 10.0);
    }
}

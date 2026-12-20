//! Font resolution, real font metrics, and the shared `@font-face`
//! registry (Stage 3 text).
//!
//! Pluto has several `cosmic_text::FontSystem`s by design: the layout
//! tree's owner-thread system, one thread-local per rayon preshape
//! worker, the paint renderer's, and the canvas/SVG one. System fonts
//! reach all of them because each scans the same directories.
//! Downloaded `@font-face` faces reach all of them through this
//! module: a face is registered once (decoded to plain SFNT bytes),
//! and every `FontSystem` syncs the registry into its own fontdb
//! before it shapes or rasterises. Sync order is registration order,
//! so — under the same assumption the glyph-key wire format already
//! makes (same system fonts scanned in the same order) — the fontdb
//! ids agree across systems.
//!
//! Descriptor fidelity: fontdb would name a downloaded face by the
//! family/weight/style baked into the binary, but CSS says the
//! `@font-face` descriptors win (an alias family, a declared weight
//! range, a `unicode-range` subset). Each registered face is
//! therefore loaded under a unique internal family alias, and
//! [`resolve_family`] picks the exact face for a span (family list
//! order, then style, then weight distance, then unicode-range
//! coverage of the actual characters) and hands the shaper that
//! alias. Two subsets of one family never collide in fontdb's
//! matcher, and a span whose characters fall outside a subset falls
//! through to the next family in the author's list, as CSS requires.

use crate::FontStyle;
use cosmic_text::{Family, FontSystem};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// One `@font-face` face as the engine hands it over: descriptors
/// plus the downloaded bytes (still in their wire format — WOFF1 is
/// decoded here, WOFF2 is reported, see [`FontDecodeError`]).
#[derive(Debug, Clone)]
pub struct WebFontFaceInput {
    pub family: String,
    /// Declared weight range (`font-weight: 100 900` for variable
    /// fonts); a single weight is `(w, w)`.
    pub weight: (u16, u16),
    pub style: FontStyle,
    /// `unicode-range` descriptor as inclusive codepoint ranges;
    /// empty means the full range.
    pub unicode_range: Vec<(u32, u32)>,
    /// `local(...)` name when the chosen source was local: no bytes,
    /// the descriptor family aliases an installed family.
    pub local_name: Option<String>,
    pub bytes: Vec<u8>,
}

impl WebFontFaceInput {
    pub fn new(family: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            family: family.into(),
            weight: (400, 400),
            style: FontStyle::Normal,
            unicode_range: Vec::new(),
            local_name: None,
            bytes,
        }
    }
}

/// Why a downloaded face could not be registered. WOFF2 is the
/// honest gap: it needs Brotli decompression *and* the WOFF2 table
/// transforms (glyf/loca reconstruction) — neither `brotli` nor a
/// WOFF2 decoder is in `Cargo.lock` or the offline registry cache,
/// so adding one would break the offline build. The engine prefers
/// `truetype`/`opentype`/`woff` sources when a site offers them;
/// a WOFF2-only face reports this error and text falls back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontDecodeError {
    Woff2Unsupported,
    Malformed(&'static str),
}

impl std::fmt::Display for FontDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FontDecodeError::Woff2Unsupported => write!(
                f,
                "WOFF2 @font-face not decoded (no brotli/WOFF2 decoder in the offline dependency set)"
            ),
            FontDecodeError::Malformed(why) => write!(f, "malformed font: {why}"),
        }
    }
}

impl std::error::Error for FontDecodeError {}

/// A registered face, decoded and ready to load into any fontdb.
#[derive(Debug, Clone)]
struct RegisteredFace {
    family: String,
    weight: (u16, u16),
    style: FontStyle,
    unicode_range: Vec<(u32, u32)>,
    local_name: Option<String>,
    /// Decoded SFNT bytes; empty for `local(...)` aliases.
    sfnt: Arc<[u8]>,
    /// Unique internal fontdb family for this exact face.
    alias: String,
    hash: u64,
}

#[derive(Default)]
struct Registry {
    faces: Vec<RegisteredFace>,
    generation: u64,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

/// Register one downloaded `@font-face` face in the shared registry.
/// Returns `Ok(true)` when the face is new (callers must rebuild /
/// re-shape), `Ok(false)` when an identical face was already
/// registered, and `Err` when the bytes cannot be decoded.
pub fn register_web_font(input: &WebFontFaceInput) -> Result<bool, FontDecodeError> {
    let sfnt: Arc<[u8]> = if input.local_name.is_some() {
        Arc::from(&[][..])
    } else {
        Arc::from(decode_font_bytes(&input.bytes)?.into_boxed_slice())
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    input.family.to_ascii_lowercase().hash(&mut hasher);
    input.weight.hash(&mut hasher);
    (input.style as u8).hash(&mut hasher);
    input.unicode_range.hash(&mut hasher);
    input.local_name.hash(&mut hasher);
    sfnt.hash(&mut hasher);
    let hash = hasher.finish();
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg.faces.iter().any(|f| f.hash == hash) {
        return Ok(false);
    }
    let alias = format!("{}\u{1}pluto-webfont-{hash:016x}", input.family);
    reg.faces.push(RegisteredFace {
        family: input.family.clone(),
        weight: input.weight,
        style: input.style,
        unicode_range: input.unicode_range.clone(),
        local_name: input.local_name.clone(),
        sfnt,
        alias,
        hash,
    });
    reg.generation += 1;
    Ok(true)
}

/// Monotonic registry generation; a changed value means some
/// `FontSystem` may be missing faces.
pub fn web_font_generation() -> u64 {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .generation
}

/// Load every registered face this `FontSystem` has not seen yet
/// (tracked by face hash in `loaded`). Returns true when at least
/// one face landed. Descriptor weight/style are written onto the
/// loaded face info under the internal alias family, so fontdb's
/// own matcher also sees the declared values.
pub fn sync_web_fonts(font_system: &mut FontSystem, loaded: &mut HashSet<u64>) -> bool {
    let faces: Vec<RegisteredFace> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.faces
            .iter()
            .filter(|f| !loaded.contains(&f.hash))
            .cloned()
            .collect()
    };
    if faces.is_empty() {
        return false;
    }
    let db = font_system.db_mut();
    let mut landed = false;
    for face in faces {
        loaded.insert(face.hash);
        if face.local_name.is_some() || face.sfnt.is_empty() {
            // Local aliases resolve by name in `resolve_family`;
            // there is no binary to load.
            continue;
        }
        // A reused FontSystem (new tree, fresh `loaded` set) may
        // already carry this alias; loading again would duplicate
        // the face under a new id and break cross-system id
        // agreement. Skip when the alias is already present.
        if db
            .faces()
            .any(|f| f.families.iter().any(|(name, _)| name == &face.alias))
        {
            continue;
        }
        let source = fontdb::Source::Binary(Arc::new(face.sfnt.to_vec()));
        let ids = db.load_font_source(source);
        for id in ids {
            // Rewrite the face info to the descriptor identity.
            // `push_face_info` + `remove_face` is the public way to
            // replace a face's metadata in fontdb 0.23.
            if let Some(info) = db.face(id).cloned() {
                let mut info = info;
                info.families = vec![(face.alias.clone(), fontdb::Language::English_UnitedStates)];
                // A variable range is matched by `resolve_family`
                // exactly; fontdb sees the range midpoint so its
                // matcher does not reject the face outright, and
                // cosmic applies the requested `wght` axis value
                // when it instantiates the font.
                info.weight =
                    fontdb::Weight(((face.weight.0 as u32 + face.weight.1 as u32) / 2) as u16);
                info.style = match face.style {
                    FontStyle::Normal => fontdb::Style::Normal,
                    FontStyle::Italic => fontdb::Style::Italic,
                    FontStyle::Oblique => fontdb::Style::Oblique,
                };
                db.push_face_info(info);
                db.remove_face(id);
                landed = true;
            }
        }
    }
    landed
}

/// Decode downloaded font bytes to plain SFNT (TTF/OTF/TTC pass
/// through, WOFF1 is inflated). WOFF2 is an honest error (see
/// [`FontDecodeError`]).
pub fn decode_font_bytes(bytes: &[u8]) -> Result<Vec<u8>, FontDecodeError> {
    if bytes.len() < 4 {
        return Err(FontDecodeError::Malformed("shorter than a magic number"));
    }
    match &bytes[0..4] {
        b"wOF2" => Err(FontDecodeError::Woff2Unsupported),
        b"wOFF" => decode_woff1(bytes),
        // TrueType, OpenType/CFF, TrueType Collection, Apple TrueType.
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"ttcf" | b"true" | b"typ1" => Ok(bytes.to_vec()),
        _ => Err(FontDecodeError::Malformed("unknown font magic")),
    }
}

fn be_u16(b: &[u8], off: usize) -> Result<u16, FontDecodeError> {
    b.get(off..off + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .ok_or(FontDecodeError::Malformed("truncated WOFF"))
}

fn be_u32(b: &[u8], off: usize) -> Result<u32, FontDecodeError> {
    b.get(off..off + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(FontDecodeError::Malformed("truncated WOFF"))
}

/// WOFF1 (W3C REC): 44-byte header, 20-byte table directory entries,
/// each table zlib-compressed when smaller than the original.
/// Rebuilds the SFNT offset table + directory with real checksums
/// (including the `head` checksum adjustment), so downstream
/// parsers see an ordinary TTF/OTF.
fn decode_woff1(bytes: &[u8]) -> Result<Vec<u8>, FontDecodeError> {
    use std::io::Read;
    if bytes.len() < 44 {
        return Err(FontDecodeError::Malformed("WOFF header truncated"));
    }
    let flavor = be_u32(bytes, 4)?;
    let num_tables = be_u16(bytes, 12)? as usize;
    if num_tables == 0 || num_tables > 512 {
        return Err(FontDecodeError::Malformed("WOFF table count implausible"));
    }
    struct Table {
        tag: [u8; 4],
        data: Vec<u8>,
    }
    let mut tables: Vec<Table> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let off = 44 + i * 20;
        let tag: [u8; 4] = bytes
            .get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or(FontDecodeError::Malformed("WOFF directory truncated"))?;
        let offset = be_u32(bytes, off + 4)? as usize;
        let comp_len = be_u32(bytes, off + 8)? as usize;
        let orig_len = be_u32(bytes, off + 12)? as usize;
        if orig_len > 64 * 1024 * 1024 {
            return Err(FontDecodeError::Malformed("WOFF table too large"));
        }
        let raw = bytes
            .get(offset..offset + comp_len)
            .ok_or(FontDecodeError::Malformed("WOFF table out of bounds"))?;
        let data = if comp_len == orig_len {
            raw.to_vec()
        } else {
            let mut out = Vec::with_capacity(orig_len);
            flate2::read::ZlibDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|_| FontDecodeError::Malformed("WOFF zlib stream corrupt"))?;
            if out.len() != orig_len {
                return Err(FontDecodeError::Malformed("WOFF table length mismatch"));
            }
            out
        };
        tables.push(Table { tag, data });
    }
    // SFNT directory entries are sorted by tag.
    tables.sort_by_key(|t| t.tag);
    let search_range = {
        let mut p = 1usize;
        while p * 2 <= num_tables {
            p *= 2;
        }
        p
    };
    let entry_selector = search_range.trailing_zeros() as u16;
    let header_len = 12 + num_tables * 16;
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&((search_range * 16) as u16).to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&(((num_tables - search_range) * 16) as u16).to_be_bytes());
    // Directory placeholders, filled once table offsets are known.
    out.resize(header_len, 0);
    let mut head_offset: Option<usize> = None;
    for (i, table) in tables.iter().enumerate() {
        while out.len() % 4 != 0 {
            out.push(0);
        }
        let offset = out.len();
        if &table.tag == b"head" {
            head_offset = Some(offset);
        }
        let mut data = table.data.clone();
        if &table.tag == b"head" && data.len() >= 12 {
            // checksumAdjustment is zero while checksums are computed.
            data[8..12].copy_from_slice(&[0, 0, 0, 0]);
        }
        out.extend_from_slice(&data);
        let dir = 12 + i * 16;
        out[dir..dir + 4].copy_from_slice(&table.tag);
        out[dir + 4..dir + 8].copy_from_slice(&sfnt_checksum(&data).to_be_bytes());
        out[dir + 8..dir + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        out[dir + 12..dir + 16].copy_from_slice(&(table.data.len() as u32).to_be_bytes());
    }
    while out.len() % 4 != 0 {
        out.push(0);
    }
    if let Some(head) = head_offset
        && head + 12 <= out.len()
    {
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(sfnt_checksum(&out));
        out[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    Ok(out)
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in data.chunks(4) {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
    }
    sum
}

/// The shaper-facing result of resolving an author family list:
/// either a concrete family name (installed spelling, or a webfont
/// internal alias) or a generic family fontdb knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFamilyChoice {
    Name(String),
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
}

impl FontFamilyChoice {
    pub fn as_family(&self) -> Family<'_> {
        match self {
            FontFamilyChoice::Name(name) => Family::Name(name),
            FontFamilyChoice::Serif => Family::Serif,
            FontFamilyChoice::SansSerif => Family::SansSerif,
            FontFamilyChoice::Monospace => Family::Monospace,
            FontFamilyChoice::Cursive => Family::Cursive,
            FontFamilyChoice::Fantasy => Family::Fantasy,
        }
    }
}

/// Split an author `font-family` list into names: commas at top
/// level, quotes stripped, whitespace collapsed for unquoted names.
pub fn parse_family_list(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in list.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ',' => {
                let name = cur.split_whitespace().collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    out.push(name);
                }
                cur.clear();
            }
            None => cur.push(c),
        }
    }
    let name = cur.split_whitespace().collect::<Vec<_>>().join(" ");
    if !name.is_empty() {
        out.push(name);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generic {
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
}

fn generic_of(name: &str) -> Option<Generic> {
    // Generic keywords are only generic unquoted in CSS, but the
    // computed value has lost quoting by the time it reaches here;
    // a quoted "serif" family is vanishingly rare and every engine
    // treats the bare keyword as generic. `system-ui` and friends
    // map to the platform sans (CSS Fonts 4 generic families).
    Some(match name.to_ascii_lowercase().as_str() {
        "serif" | "ui-serif" | "math" | "fangsong" => Generic::Serif,
        "sans-serif" | "sans" | "system-ui" | "-apple-system" | "blinkmacsystemfont"
        | "ui-sans-serif" | "ui-rounded" | "emoji" => Generic::SansSerif,
        "monospace" | "ui-monospace" => Generic::Monospace,
        "cursive" => Generic::Cursive,
        "fantasy" => Generic::Fantasy,
        _ => return None,
    })
}

/// Installed-family preference lists for generics, used when
/// cosmic-text's hardcoded generic names (Open Sans / DejaVu Serif /
/// Noto Sans Mono) are not installed — the generic must still land
/// on a real serif/sans/mono face, not on whatever fallback the
/// shaper picks for a missing family.
fn generic_candidates(generic: Generic) -> &'static [&'static str] {
    match generic {
        Generic::Serif => &[
            "DejaVu Serif",
            "Liberation Serif",
            "Noto Serif",
            "Times New Roman",
            "Times",
            "Georgia",
        ],
        Generic::SansSerif => &[
            "DejaVu Sans",
            "Liberation Sans",
            "Noto Sans",
            "Open Sans",
            "Arial",
            "Helvetica Neue",
            "Helvetica",
            "Segoe UI",
            "Roboto",
        ],
        Generic::Monospace => &[
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
            "Courier New",
            "Menlo",
            "Consolas",
        ],
        Generic::Cursive => &["Comic Sans MS", "Apple Chancery", "URW Chancery L"],
        Generic::Fantasy => &["Impact", "Papyrus", "DejaVu Serif"],
    }
}

fn installed_family_name(db: &fontdb::Database, name: &str) -> Option<String> {
    db.faces()
        .flat_map(|face| face.families.iter())
        .find(|(family, _)| family.eq_ignore_ascii_case(name))
        .map(|(family, _)| family.clone())
}

fn generic_choice(db: &fontdb::Database, generic: Generic) -> FontFamilyChoice {
    // fontdb's own generic mapping first (cosmic sets DejaVu Serif /
    // Open Sans / Noto Sans Mono): honour it when installed.
    let mapped = match generic {
        Generic::Serif => db.family_name(&Family::Serif).to_string(),
        Generic::SansSerif => db.family_name(&Family::SansSerif).to_string(),
        Generic::Monospace => db.family_name(&Family::Monospace).to_string(),
        Generic::Cursive => db.family_name(&Family::Cursive).to_string(),
        Generic::Fantasy => db.family_name(&Family::Fantasy).to_string(),
    };
    if let Some(name) = installed_family_name(db, &mapped) {
        return FontFamilyChoice::Name(name);
    }
    for candidate in generic_candidates(generic) {
        if let Some(name) = installed_family_name(db, candidate) {
            return FontFamilyChoice::Name(name);
        }
    }
    // Nothing suitable installed: hand the generic to fontdb and let
    // cosmic's script fallback do its best.
    match generic {
        Generic::Serif => FontFamilyChoice::Serif,
        Generic::SansSerif => FontFamilyChoice::SansSerif,
        Generic::Monospace => FontFamilyChoice::Monospace,
        Generic::Cursive => FontFamilyChoice::Cursive,
        Generic::Fantasy => FontFamilyChoice::Fantasy,
    }
}

fn style_rank(want: FontStyle, have: FontStyle) -> u32 {
    // CSS font matching: italic/oblique substitute for each other
    // before falling back to normal; normal text prefers normal.
    match (want, have) {
        (a, b) if a == b => 0,
        (FontStyle::Italic, FontStyle::Oblique) | (FontStyle::Oblique, FontStyle::Italic) => 1,
        (FontStyle::Normal, _) => 2,
        (_, FontStyle::Normal) => 3,
        _ => 4,
    }
}

fn weight_distance(want: u16, range: (u16, u16)) -> u32 {
    if want < range.0 {
        (range.0 - want) as u32
    } else if want > range.1 {
        (want - range.1) as u32
    } else {
        0
    }
}

fn unicode_range_covers(face: &RegisteredFace, c: char) -> bool {
    face.unicode_range.is_empty()
        || face
            .unicode_range
            .iter()
            .any(|&(lo, hi)| (c as u32) >= lo && (c as u32) <= hi)
}

/// Whether any registered webfont claims one of the named families
/// in this list (the caller then splits the span per character so
/// `unicode-range` subsets route correctly).
pub fn family_list_has_webfont(list: &str) -> bool {
    let names = parse_family_list(list);
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    names.iter().any(|name| {
        generic_of(name).is_none()
            && reg
                .faces
                .iter()
                .any(|f| f.family.eq_ignore_ascii_case(name))
    })
}

/// Resolve an author family list for one character (or, with
/// `probe: None`, for a whole span — unicode-range then only
/// excludes faces whose range covers nothing at all, which cannot
/// happen, so the best face wins). Author order is honoured: the
/// first family that is actually available — a registered webfont
/// covering the character, an installed family, or a generic —
/// wins. A named family that is not available falls through to the
/// next entry instead of silently shaping in the default sans.
pub fn resolve_family(
    font_system: &FontSystem,
    list: &str,
    weight: u16,
    style: FontStyle,
    probe: Option<char>,
) -> FontFamilyChoice {
    let db = font_system.db();
    for name in parse_family_list(list) {
        if let Some(generic) = generic_of(&name) {
            return generic_choice(db, generic);
        }
        // Registered webfonts first: an @font-face family shadows an
        // installed family of the same name (CSS Fonts: the
        // @font-face set is consulted for that family name).
        let webfont = {
            let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
            reg.faces
                .iter()
                .filter(|f| f.family.eq_ignore_ascii_case(&name))
                .filter(|f| probe.is_none_or(|c| unicode_range_covers(f, c)))
                .min_by_key(|f| {
                    (
                        style_rank(style, f.style),
                        weight_distance(weight, f.weight),
                    )
                })
                .map(|f| (f.alias.clone(), f.local_name.clone()))
        };
        if let Some((alias, local_name)) = webfont {
            if let Some(local) = local_name {
                if let Some(installed) = installed_family_name(db, &local) {
                    return FontFamilyChoice::Name(installed);
                }
                // local() name not installed: fall through.
                continue;
            }
            // The alias only resolves once this FontSystem has
            // synced the registry; callers sync before shaping, but
            // check so a stale system degrades to the next family
            // instead of a missing-family fallback.
            if installed_family_name(db, &alias).is_some() {
                return FontFamilyChoice::Name(alias);
            }
            continue;
        }
        if let Some(installed) = installed_family_name(db, &name) {
            return FontFamilyChoice::Name(installed);
        }
        // Unavailable named family: next entry in the list.
    }
    generic_choice(db, Generic::SansSerif)
}

/// Real metrics of the resolved face, in px at `font_size`:
/// ascent/descent from the font's line metrics (OS/2 typo or hhea,
/// via skrifa through cosmic-text), x-height/cap-height when the
/// font declares them. `descent` is a positive distance below the
/// baseline. `normal_line_height` is ascent + descent + line gap —
/// what CSS `line-height: normal` means for this font.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontMetricsPx {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub x_height: Option<f32>,
    pub cap_height: Option<f32>,
    pub normal_line_height: f32,
}

pub fn font_metrics(
    font_system: &mut FontSystem,
    choice: &FontFamilyChoice,
    weight: u16,
    style: FontStyle,
    font_size: f32,
) -> Option<FontMetricsPx> {
    let family = choice.as_family();
    let id = font_system.db().query(&fontdb::Query {
        families: &[family],
        weight: fontdb::Weight(weight),
        stretch: fontdb::Stretch::Normal,
        style: match style {
            FontStyle::Normal => fontdb::Style::Normal,
            FontStyle::Italic => fontdb::Style::Italic,
            FontStyle::Oblique => fontdb::Style::Oblique,
        },
    })?;
    let font = font_system.get_font(id, fontdb::Weight(weight))?;
    let m = font.metrics();
    if m.units_per_em == 0 {
        return None;
    }
    let scale = font_size / m.units_per_em as f32;
    let ascent = m.ascent * scale;
    // skrifa descent is negative (below baseline); store positive.
    let descent = -m.descent * scale;
    let line_gap = m.leading * scale;
    Some(FontMetricsPx {
        ascent,
        descent,
        line_gap,
        x_height: m.x_height.map(|v| v * scale),
        cap_height: m.cap_height.map(|v| v * scale),
        normal_line_height: ascent + descent + line_gap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_list_parsing() {
        assert_eq!(
            parse_family_list("\"Helvetica Neue\", Arial, sans-serif"),
            vec!["Helvetica Neue", "Arial", "sans-serif"]
        );
        assert_eq!(parse_family_list("serif"), vec!["serif"]);
        assert_eq!(parse_family_list("  'A B' ,  C  D "), vec!["A B", "C D"]);
    }

    #[test]
    fn woff2_is_reported_not_mangled() {
        assert_eq!(
            decode_font_bytes(b"wOF2...."),
            Err(FontDecodeError::Woff2Unsupported)
        );
        assert!(matches!(
            decode_font_bytes(b"nope...."),
            Err(FontDecodeError::Malformed(_))
        ));
    }

    /// Build a WOFF1 around a real system TTF and decode it back:
    /// the result must load in fontdb under the same family.
    #[test]
    fn woff1_round_trips_a_real_font() {
        use std::io::Write;
        // Find any system TTF via fontdb itself.
        let fs = FontSystem::new();
        // A plain SFNT face (not a .ttc collection, whose directory
        // is not a single font's table directory).
        let (family, data) = fs
            .db()
            .faces()
            .filter(|f| !f.families.is_empty())
            .find_map(|face| {
                let data = fs.db().with_face_data(face.id, |data, _| data.to_vec())?;
                if data.len() > 12 && &data[0..4] != b"ttcf" {
                    Some((face.families[0].0.clone(), data))
                } else {
                    None
                }
            })
            .expect("a plain SFNT system face");
        // Parse the SFNT directory and re-wrap as WOFF1.
        let num = u16::from_be_bytes([data[4], data[5]]) as usize;
        let mut tables = Vec::new();
        for i in 0..num {
            let dir = 12 + i * 16;
            let tag: [u8; 4] = data[dir..dir + 4].try_into().unwrap();
            let off = u32::from_be_bytes(data[dir + 8..dir + 12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(data[dir + 12..dir + 16].try_into().unwrap()) as usize;
            tables.push((tag, data[off..off + len].to_vec()));
        }
        let mut woff = Vec::new();
        woff.extend_from_slice(b"wOFF");
        woff.extend_from_slice(&data[0..4]); // flavor
        woff.extend_from_slice(&[0; 4]); // length, patched below
        woff.extend_from_slice(&(num as u16).to_be_bytes());
        woff.extend_from_slice(&[0; 2]); // reserved
        woff.extend_from_slice(&(data.len() as u32).to_be_bytes());
        woff.extend_from_slice(&[0; 24]); // versions + meta/priv
        assert_eq!(woff.len(), 44);
        let dir_start = woff.len();
        woff.resize(dir_start + num * 20, 0);
        for (i, (tag, table)) in tables.iter().enumerate() {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(table).unwrap();
            let compressed = encoder.finish().unwrap();
            let (payload, comp_len) = if compressed.len() < table.len() {
                (compressed.clone(), compressed.len())
            } else {
                (table.clone(), table.len())
            };
            let offset = woff.len();
            woff.extend_from_slice(&payload);
            let dir = dir_start + i * 20;
            woff[dir..dir + 4].copy_from_slice(tag);
            woff[dir + 4..dir + 8].copy_from_slice(&(offset as u32).to_be_bytes());
            woff[dir + 8..dir + 12].copy_from_slice(&(comp_len as u32).to_be_bytes());
            woff[dir + 12..dir + 16].copy_from_slice(&(table.len() as u32).to_be_bytes());
        }
        let total = woff.len() as u32;
        woff[8..12].copy_from_slice(&total.to_be_bytes());

        let decoded = decode_font_bytes(&woff).expect("woff1 decodes");
        let mut db = fontdb::Database::new();
        db.load_font_data(decoded);
        assert!(
            db.faces()
                .any(|f| f.families.iter().any(|(n, _)| n == &family)),
            "decoded WOFF1 loads as {family}"
        );
    }
}

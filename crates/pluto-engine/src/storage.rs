//! Partitioned web storage, browser side (Stage 9 Rec 4).
//!
//! The JS surface is in `pluto-js` (`bindings::storage`); this
//! module is the profile-backed store it talks to through the
//! [`StorageBackend`] trait:
//!
//! * [`LocalStorageStore`] — one bucket per [`StorageKey`]
//!   (`top-level site`, `origin`), shared across all tabs of
//!   that origin, persisted to the profile as `local-storage.json`
//!   (serde-free JSON — `pluto-browser` has no serde dependency
//!   of its own — written temp-file + rename, the
//!   [`security`](crate::security) pattern).
//! * [`SessionStorageStore`] — the same buckets, per top-level
//!   browsing context (per tab), memory-only, dropped (hence
//!   cleared) when the tab closes.
//!
//! Quotas: 5 MiB (5 × 2²⁰ bytes) per bucket, counted as the UTF-8
//! byte length of keys + values; a write that would exceed it
//! returns [`StorageError::QuotaExceeded`] and writes nothing.
//! An opaque document origin (sandboxed iframe without
//! `allow-same-origin`, `data:` document) returns
//! [`StorageError::SecurityError`] before any bucket is touched.
//!
//! The top-level site is `scheme + host` of the top-level origin
//! — the host stands in for the registrable domain because there
//! is NO public-suffix list in the tree (do not hand-roll one);
//! a PSL is the future refinement. See
//! [`pluto_js::bindings::storage::top_level_site_of`].
//!
//! Wiring: [`PlutoStorageBackend`] is the per-tab backend
//! (shared local store + its own session store). The tab thread
//! builds one per tab via [`crate::js_host::new_tab_backends`];
//! the `TabJs` setter that attaches it is the follow-up hunk
//! documented there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pluto_ipc::Origin;
use pluto_js::bindings::storage::{
    StorageBackend, StorageError, StorageKey, StorageKind, STORAGE_QUOTA_BYTES,
};

use crate::security::profile_dir;

/// File name for the persisted `localStorage` store inside the
/// profile dir.
pub const LOCAL_STORAGE_FILE: &str = "local-storage.json";

// ------------------------------------------------------------------ JSON
//
// Minimal JSON value + parser, only what the profile files need
// (objects / arrays / strings / numbers / booleans / null).
// `pluto-browser` names no serde dependency, so the profile
// stores serialize by hand; the parser is deliberately strict
// about structure and lenient about nothing else — a corrupt
// file loads as an empty store (logged, never fatal).

/// A parsed JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonValue>),
    Obj(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// The value of `key` in an object, if this is one.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Obj(pairs) => pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// The string, if this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The number, if this is one.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Num(n) => Some(*n),
            _ => None,
        }
    }

    /// The array, if this is one.
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Arr(items) => Some(items),
            _ => None,
        }
    }
}

/// Escape a string as a JSON string literal (including the
/// quotes).
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct JsonParser<'a> {
    chars: Vec<char>,
    pos: usize,
    input: &'a str,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
            input,
        }
    }

    fn err(&self, msg: &str) -> String {
        format!("JSON parse error at byte {}: {msg}", self.pos)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.chars.get(self.pos).copied()
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        match self.peek() {
            Some(got) if got == c => {
                self.pos += 1;
                Ok(())
            }
            other => Err(self.err(&format!("expected '{c}', got {other:?}"))),
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => Ok(JsonValue::Str(self.parse_string()?)),
            Some('t') => self.parse_lit("true", JsonValue::Bool(true)),
            Some('f') => self.parse_lit("false", JsonValue::Bool(false)),
            Some('n') => self.parse_lit("null", JsonValue::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            other => Err(self.err(&format!("unexpected character {other:?}"))),
        }
    }

    fn parse_lit(&mut self, lit: &str, value: JsonValue) -> Result<JsonValue, String> {
        for expected in lit.chars() {
            match self.chars.get(self.pos) {
                Some(&got) if got == expected => self.pos += 1,
                _ => return Err(self.err(&format!("expected literal '{lit}'"))),
            }
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        while self.pos < self.chars.len()
            && matches!(
                self.chars[self.pos],
                '-' | '+' | '.' | 'e' | 'E' | '0'..='9'
            )
        {
            self.pos += 1;
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse::<f64>()
            .map(JsonValue::Num)
            .map_err(|_| self.err(&format!("bad number '{text}'")))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let Some(c) = self.chars.get(self.pos).copied() else {
                return Err(self.err("unterminated string"));
            };
            self.pos += 1;
            match c {
                '"' => break,
                '\\' => {
                    let esc = self.chars.get(self.pos).copied().ok_or_else(|| {
                        self.err("unterminated escape")
                    })?;
                    self.pos += 1;
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'u' => {
                            let mut code: u32 = 0;
                            for _ in 0..4 {
                                let h = self.chars.get(self.pos).copied().ok_or_else(|| {
                                    self.err("short \\u escape")
                                })?;
                                self.pos += 1;
                                code = code * 16
                                    + h.to_digit(16)
                                        .ok_or_else(|| self.err("bad \\u escape"))?;
                            }
                            // Surrogate pairs: a high surrogate is
                            // followed by `\uDC00`–`\uDFFF`.
                            if (0xD800..0xDC00).contains(&code)
                                && self.chars.get(self.pos) == Some(&'\\')
                                && self.chars.get(self.pos + 1) == Some(&'u')
                            {
                                let save = self.pos;
                                self.pos += 2;
                                let mut low: u32 = 0;
                                let mut ok = true;
                                for _ in 0..4 {
                                    match self.chars.get(self.pos).copied() {
                                        Some(h) => {
                                            self.pos += 1;
                                            match h.to_digit(16) {
                                                Some(d) => low = low * 16 + d,
                                                None => ok = false,
                                            }
                                        }
                                        None => ok = false,
                                    }
                                }
                                if ok && (0xDC00..0xE000).contains(&low) {
                                    let c = 0x10000
                                        + ((code - 0xD800) << 10)
                                        + (low - 0xDC00);
                                    out.push(
                                        char::from_u32(c).unwrap_or('\u{FFFD}'),
                                    );
                                } else {
                                    self.pos = save;
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push(
                                    char::from_u32(code).unwrap_or('\u{FFFD}'),
                                );
                            }
                        }
                        other => {
                            return Err(self.err(&format!(
                                "bad escape '\\{other}'"
                            )))
                        }
                    }
                }
                c => out.push(c),
            }
        }
        Ok(out)
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.expect('[')?;
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(JsonValue::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(']') => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(self.err(&format!(
                        "expected ',' or ']' in array, got {other:?}"
                    )))
                }
            }
        }
        Ok(JsonValue::Arr(items))
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.expect('{')?;
        let mut pairs = Vec::new();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(JsonValue::Obj(pairs));
        }
        loop {
            if self.peek() != Some('"') {
                return Err(self.err("expected string key in object"));
            }
            let key = self.parse_string()?;
            self.expect(':')?;
            let value = self.parse_value()?;
            pairs.push((key, value));
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(self.err(&format!(
                        "expected ',' or '}}' in object, got {other:?}"
                    )))
                }
            }
        }
        Ok(JsonValue::Obj(pairs))
    }
}

/// Parse a whole JSON document. Trailing garbage is an error.
pub fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err(parser.err("trailing characters after JSON value"));
    }
    let _ = parser.input;
    Ok(value)
}

/// Write a file atomically (temp-file + rename), creating the
/// profile dir if needed — the shared writer in
/// [`crate::atomic`] (Stage 13 Rec 9 / trap 14: one copy for the
/// whole browser crate, with `fsync` + a startup temp sweep).
/// Kept as a `pub` shim: `bookmarks` / `permissions` / tests call
/// it through this module.
pub fn write_file_atomic(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    crate::atomic::write_file_atomic(dir, name, contents)
}

// ------------------------------------------------------------------ bucket

/// One storage bucket: entries in insertion order (the `key(n)`
/// order), with the quota accounted in UTF-8 bytes. Mirrors the
/// `pluto-js` bucket semantics exactly (same quota rule, same
/// order); the two implementations are separate because the
/// browser store is the persistent one and the `pluto-js` one is
/// the in-memory default.
#[derive(Debug, Default, Clone)]
struct Bucket {
    entries: Vec<(String, String)>,
}

impl Bucket {
    fn byte_len(&self) -> usize {
        self.entries.iter().map(|(k, v)| k.len() + v.len()).sum()
    }

    fn get(&self, name: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn set(&mut self, name: &str, value: &str) -> Result<(), StorageError> {
        let new_size = match self.entries.iter().find(|(k, _)| k == name) {
            Some((_, old)) => self.byte_len() - old.len() + value.len(),
            None => self.byte_len() + name.len() + value.len(),
        };
        if new_size > STORAGE_QUOTA_BYTES {
            return Err(StorageError::QuotaExceeded);
        }
        match self.entries.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = value.to_string(),
            None => self.entries.push((name.to_string(), value.to_string())),
        }
        Ok(())
    }

    fn remove(&mut self, name: &str) {
        self.entries.retain(|(k, _)| k != name);
    }

    fn key(&self, index: usize) -> Option<String> {
        self.entries.get(index).map(|(k, _)| k.clone())
    }

    fn to_json(&self) -> String {
        let parts: Vec<String> = self
            .entries
            .iter()
            .map(|(k, v)| format!("[{},{}]", json_escape(k), json_escape(v)))
            .collect();
        format!("[{}]", parts.join(","))
    }

    fn from_json(value: &JsonValue) -> Option<Self> {
        let mut bucket = Bucket::default();
        for pair in value.as_array()? {
            let pair = pair.as_array()?;
            if pair.len() != 2 {
                return None;
            }
            bucket.entries.push((
                pair[0].as_str()?.to_string(),
                pair[1].as_str()?.to_string(),
            ));
        }
        Some(bucket)
    }
}

fn check_origin(origin: &Origin) -> Result<(), StorageError> {
    if origin.is_opaque() {
        return Err(StorageError::SecurityError);
    }
    Ok(())
}

fn buckets_to_json(buckets: &HashMap<StorageKey, Bucket>) -> String {
    let mut parts = Vec::new();
    for (key, bucket) in buckets {
        parts.push(format!(
            "{{\"top_level_site\":{},\"origin\":{},\"entries\":{}}}",
            json_escape(&key.top_level_site),
            json_escape(&key.origin.serialize()),
            bucket.to_json(),
        ));
    }
    format!("{{\"version\":1,\"buckets\":[{}]}}", parts.join(","))
}

fn buckets_from_json(text: &str) -> HashMap<StorageKey, Bucket> {
    let parsed = match parse_json(text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[pluto] corrupt local-storage profile ({e}); starting empty");
            return HashMap::new();
        }
    };
    let mut out = HashMap::new();
    let Some(buckets) = parsed.get("buckets").and_then(|b| b.as_array()) else {
        eprintln!("[pluto] local-storage profile has no buckets; starting empty");
        return out;
    };
    for item in buckets {
        let (Some(site), Some(origin_s), Some(entries)) = (
            item.get("top_level_site").and_then(|v| v.as_str()),
            item.get("origin").and_then(|v| v.as_str()),
            item.get("entries"),
        ) else {
            continue;
        };
        let origin = Origin::from_url(origin_s);
        if origin.is_opaque() {
            continue; // Opaque origins never persist a bucket.
        }
        let Some(bucket) = Bucket::from_json(entries) else {
            continue;
        };
        out.insert(
            StorageKey::new(&origin, site),
            bucket,
        );
    }
    out
}

// ------------------------------------------------------------------ local

/// One `localStorage` mutation, for the cross-tab `storage`
/// event fan-out (Stage 13 Rec 10d): the shared store is the
/// fan-out point — every tab records its mutations here with its
/// tab id, and every other tab drains the ones it has not seen.
/// The mutating tab never receives its own events (the drain
/// filters by `tab_id`).
#[derive(Debug, Clone)]
pub struct StorageEvent {
    /// The tab that mutated.
    pub tab_id: u64,
    /// The origin whose bucket changed (serialised URL origin).
    pub origin: String,
    /// The mutated key (`None` = whole-bucket `clear()`).
    pub key: Option<String>,
    /// The previous value (`None` = key absent).
    pub old_value: Option<String>,
    /// The new value (`None` = key removed / bucket cleared).
    pub new_value: Option<String>,
}

/// Global cap for the whole profile `localStorage` store (Stage
/// 13 Rec 10b): buckets are 5 MiB each but bucket count is
/// unbounded, so the store as a whole needs a bound. When a write
/// would exceed it, whole other buckets are evicted (largest
/// first) until it fits.
pub const GLOBAL_STORAGE_CAP_BYTES: usize = 50 * 1024 * 1024;

/// How long a dirty store waits before a debounced save flushes
/// it (Stage 13 Rec 10b): rapid `setItem`s coalesce into one
/// file write; tab close / an explicit `flush()` always writes.
pub const SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);

/// One not-yet-saved `localStorage` mutation (record 167).
/// Saves replay these over the file currently on disk instead
/// of writing the whole in-memory snapshot: every renderer
/// process holds its own snapshot of the store, and a
/// whole-snapshot write silently discards every key another
/// process (or tab) saved since this snapshot loaded — the
/// mechanism behind the CI #155 / record-144 storage failures,
/// where a flushed store came back missing keys. Replaying
/// only this store's own mutations merges instead of
/// clobbering, and removals/clears replay too, so they are not
/// resurrected by another store's next save.
#[derive(Debug, Clone)]
enum PendingOp {
    Set(StorageKey, String, String),
    Remove(StorageKey, String),
    Clear(StorageKey),
    /// Whole-bucket eviction under the global cap.
    Evict(StorageKey),
}

impl PendingOp {
    fn apply(&self, buckets: &mut HashMap<StorageKey, Bucket>) {
        match self {
            PendingOp::Set(key, name, value) => {
                // Quota was checked against the in-memory bucket
                // at mutation time; the merged bucket can differ,
                // so write directly rather than re-checking.
                let bucket = buckets.entry(key.clone()).or_default();
                match bucket.entries.iter_mut().find(|(k, _)| k == name) {
                    Some((_, v)) => *v = value.clone(),
                    None => bucket.entries.push((name.clone(), value.clone())),
                }
            }
            PendingOp::Remove(key, name) => {
                if let Some(bucket) = buckets.get_mut(key) {
                    bucket.remove(name);
                }
            }
            PendingOp::Clear(key) => {
                if let Some(bucket) = buckets.get_mut(key) {
                    bucket.entries.clear();
                }
            }
            PendingOp::Evict(key) => {
                buckets.remove(key);
            }
        }
    }
}

/// The profile-backed `localStorage` store: one bucket per
/// partition key, shared across all tabs of that origin.
#[derive(Debug, Default)]
pub struct LocalStorageStore {
    buckets: HashMap<StorageKey, Bucket>,
    /// True since the last successful save (debounce state).
    dirty: bool,
    /// When the store was last written to disk.
    last_saved: Option<std::time::Instant>,
    /// Mutation log for the `storage` event fan-out, in order.
    events: Vec<(u64, StorageEvent)>,
    /// Next event sequence number.
    next_event_seq: u64,
    /// The profile dir this store loaded from (record 167).
    /// Saves write here, never to whatever `HOME` resolves to
    /// at save time: `HOME` is process-global and the headless
    /// tab / test guards repoint it under live stores, which
    /// wrote one profile's storage into another profile's file.
    /// `None` until first save binds it (a store built with
    /// [`LocalStorageStore::new`] has no profile yet).
    profile_dir: Option<PathBuf>,
    /// Mutations since the last successful save, replayed over
    /// the on-disk file at save time (see [`PendingOp`]).
    pending: Vec<PendingOp>,
    /// True when `buckets` started life as the on-disk file
    /// (loaded, or saved once), so `pending` is the complete
    /// delta against disk and merging is sound. A store built
    /// in memory and never saved writes whole instead.
    base_is_disk: bool,
}

impl LocalStorageStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_item(
        &self,
        key: &StorageKey,
        name: &str,
    ) -> Result<Option<String>, StorageError> {
        check_origin(&key.origin)?;
        Ok(self.buckets.get(key).and_then(|b| b.get(name)))
    }

    pub fn set_item(
        &mut self,
        key: &StorageKey,
        name: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        check_origin(&key.origin)?;
        // Global cap (Stage 13 Rec 10b): evict whole *other*
        // buckets, largest first, until the write fits. The
        // per-bucket quota already bounds one bucket, so a write
        // that still does not fit after evicting every other
        // bucket is a quota error, not a silent drop.
        let projected = {
            let mut probe = self
                .buckets
                .get(key)
                .cloned()
                .unwrap_or_default();
            probe.set(name, value)?;
            self.total_bytes() - self.bucket_bytes(key) + probe.byte_len()
        };
        if projected > GLOBAL_STORAGE_CAP_BYTES {
            let mut others: Vec<(StorageKey, usize)> = self
                .buckets
                .iter()
                .filter(|(k, _)| *k != key)
                .map(|(k, b)| (k.clone(), b.byte_len()))
                .collect();
            others.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
            let mut freed = 0usize;
            let over = projected - GLOBAL_STORAGE_CAP_BYTES;
            for (other, size) in others {
                if freed >= over {
                    break;
                }
                self.buckets.remove(&other);
                self.pending.push(PendingOp::Evict(other));
                self.dirty = true;
                freed += size;
            }
            if self.total_bytes() - self.bucket_bytes(key)
                + {
                    let mut probe = self
                        .buckets
                        .get(key)
                        .cloned()
                        .unwrap_or_default();
                    probe.set(name, value)?;
                    probe.byte_len()
                }
                > GLOBAL_STORAGE_CAP_BYTES
            {
                return Err(StorageError::QuotaExceeded);
            }
        }
        let result = self.buckets.entry(key.clone()).or_default().set(name, value);
        if result.is_ok() {
            self.pending.push(PendingOp::Set(
                key.clone(),
                name.to_string(),
                value.to_string(),
            ));
            self.dirty = true;
        }
        result
    }

    /// Bytes in one bucket (0 when absent).
    pub fn bucket_bytes(&self, key: &StorageKey) -> usize {
        self.buckets.get(key).map(|b| b.byte_len()).unwrap_or(0)
    }

    /// Bytes across all buckets.
    pub fn total_bytes(&self) -> usize {
        self.buckets.values().map(|b| b.byte_len()).sum()
    }

    /// `(used, cap)` for `navigator.storage.estimate()`.
    pub fn usage_bytes(&self) -> (u64, u64) {
        (self.total_bytes() as u64, GLOBAL_STORAGE_CAP_BYTES as u64)
    }

    /// Whether the store has unsaved changes.
    #[allow(dead_code)]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Bind the store to a profile dir (record 167): saves
    /// write `local-storage.json` there regardless of later
    /// `HOME` changes. Loading binds automatically; this is
    /// for stores built in memory that should persist to a
    /// known profile (tests, embedders).
    pub fn bind_profile_dir(&mut self, dir: PathBuf) {
        self.profile_dir = Some(dir);
    }

    /// Record one mutation for the `storage` event fan-out
    /// (Stage 13 Rec 10d). Prunes the log to the newest 1000
    /// entries — a tab that sleeps through more than that misses
    /// the oldest events rather than growing the log forever.
    pub fn record_event(&mut self, event: StorageEvent) {
        self.next_event_seq += 1;
        self.events.push((self.next_event_seq, event));
        if self.events.len() > 1000 {
            let excess = self.events.len() - 1000;
            self.events.drain(..excess);
        }
    }

    /// Events after `seq` (exclusive), plus the newest sequence
    /// number. Callers advance their cursor to the returned seq
    /// even for events they filter out (their own tab's).
    pub fn events_since(&self, seq: u64) -> (Vec<(u64, StorageEvent)>, u64) {
        let out: Vec<(u64, StorageEvent)> = self
            .events
            .iter()
            .filter(|(s, _)| *s > seq)
            .cloned()
            .collect();
        (out, self.next_event_seq)
    }

    /// Write the store now if it is dirty (tab close / explicit
    /// flush always writes, whatever the debounce says).
    #[allow(dead_code)]
    pub fn flush(&mut self) {
        if self.dirty {
            save_local_storage(self);
        }
    }

    /// Write the store now if it is dirty AND the debounce
    /// window has elapsed since the last save (Stage 13 Rec 10b).
    pub fn save_if_due(&mut self) {
        if !self.dirty {
            return;
        }
        let due = match self.last_saved {
            None => true,
            Some(t) => t.elapsed() >= SAVE_DEBOUNCE,
        };
        if due {
            save_local_storage(self);
        }
    }

    pub fn remove_item(&mut self, key: &StorageKey, name: &str) {
        if check_origin(&key.origin).is_err() {
            return;
        }
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.remove(name);
        }
        // Recorded even when the bucket is absent locally: the
        // key may exist in the file (written by another store
        // since this snapshot loaded), and the removal must
        // replay over it at save time (record 167).
        self.pending
            .push(PendingOp::Remove(key.clone(), name.to_string()));
        self.dirty = true;
    }

    pub fn clear(&mut self, key: &StorageKey) {
        if check_origin(&key.origin).is_err() {
            return;
        }
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.entries.clear();
        }
        // Same replay reasoning as `remove_item`.
        self.pending.push(PendingOp::Clear(key.clone()));
        self.dirty = true;
    }

    pub fn key(&self, key: &StorageKey, index: usize) -> Option<String> {
        if check_origin(&key.origin).is_err() {
            return None;
        }
        self.buckets.get(key).and_then(|b| b.key(index))
    }

    pub fn len(&self, key: &StorageKey) -> usize {
        if check_origin(&key.origin).is_err() {
            return 0;
        }
        self.buckets.get(key).map(|b| b.entries.len()).unwrap_or(0)
    }

    /// Serialise the whole store (for the profile file).
    pub fn to_json(&self) -> String {
        buckets_to_json(&self.buckets)
    }

    /// Deserialise a profile file (corrupt input → empty store,
    /// logged).
    pub fn from_json(text: &str) -> Self {
        Self {
            buckets: buckets_from_json(text),
            ..Default::default()
        }
    }
}

/// The process-wide shared `localStorage` store (Stage 13 Rec
/// 10a): ONE `Arc<Mutex<LocalStorageStore>>` per profile dir,
/// handed to every tab instead of a fresh `load_local_storage()`
/// per tab. The per-tab load was a live lost-update race — two
/// tabs each held a snapshot, and whichever saved last silently
/// discarded the other's writes; every single-tab test passed,
/// so the race was invisible to the suite.
///
/// Keyed by profile dir so tests under distinct temp HOMEs get
/// distinct stores; production tabs share one HOME, so they
/// share one store. (In the out-of-process world the canonical
/// store moves browser-side into the broker — Rec 11 — and the
/// renderer tabs talk to it over IPC; this registry is the
/// in-process sharing point until then.)
pub fn shared_local_storage() -> Arc<Mutex<LocalStorageStore>> {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<LocalStorageStore>>>>> =
        OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let Some(dir) = profile_dir() else {
        // No HOME: no persistence to share — a fresh store.
        return Arc::new(Mutex::new(LocalStorageStore::new()));
    };
    let mut registry = registry.lock().unwrap();
    registry
        .entry(dir)
        .or_insert_with(|| Arc::new(Mutex::new(load_local_storage())))
        .clone()
}

/// Load the persisted `localStorage` store. Missing or corrupt
/// files fall back to an empty store (logged, not fatal). The
/// store is bound to the profile dir it loaded from: saves go
/// back there even if `HOME` moves afterwards (record 167).
pub fn load_local_storage() -> LocalStorageStore {
    let Some(dir) = profile_dir() else {
        eprintln!("[pluto] no HOME: localStorage persistence disabled");
        return LocalStorageStore::new();
    };
    let mut store = match std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)) {
        Ok(text) => LocalStorageStore::from_json(&text),
        Err(_) => {
            eprintln!(
                "[pluto] no persisted localStorage yet ({})",
                dir.display()
            );
            LocalStorageStore::new()
        }
    };
    store.profile_dir = Some(dir);
    store.base_is_disk = true;
    store
}

/// Save the `localStorage` store to its profile (record 167).
/// Failures are logged, never fatal, and leave the store dirty
/// so a later flush retries.
///
/// Three rules close the lost-update race behind CI #155 and
/// the record-144 failure:
///
/// * A clean store writes nothing. The old unconditional
///   whole-snapshot write let any tab closing — even one that
///   never touched storage — overwrite the file with its
///   load-time snapshot, erasing keys saved since.
/// * The write goes to the profile dir the store loaded from,
///   not to whatever `HOME` resolves to now.
/// * A dirty store replays only its own mutations
///   ([`PendingOp`]) over the file currently on disk, so
///   interleaved saves from two snapshots merge instead of
///   the later one discarding the earlier one's keys. The
///   merged result becomes this store's buckets, so other
///   writers' keys are visible here after a save. A missing
///   or corrupt file falls back to writing the in-memory
///   buckets whole (there is nothing sound to merge onto).
pub fn save_local_storage(store: &mut LocalStorageStore) {
    if !store.dirty {
        return;
    }
    let dir = match &store.profile_dir {
        Some(dir) => dir.clone(),
        None => match profile_dir() {
            Some(dir) => {
                store.profile_dir = Some(dir.clone());
                dir
            }
            None => return,
        },
    };
    let merged = if store.base_is_disk {
        match std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)) {
            Ok(text) if parse_json(&text).is_ok() => {
                let mut buckets = buckets_from_json(&text);
                for op in &store.pending {
                    op.apply(&mut buckets);
                }
                Some(buckets)
            }
            _ => None,
        }
    } else {
        None
    };
    let contents = match &merged {
        Some(buckets) => buckets_to_json(buckets),
        None => store.to_json(),
    };
    if let Err(e) = write_file_atomic(&dir, LOCAL_STORAGE_FILE, &contents) {
        eprintln!("[pluto] could not save localStorage: {e}");
        return;
    }
    if let Some(buckets) = merged {
        store.buckets = buckets;
    }
    store.pending.clear();
    store.base_is_disk = true;
    store.dirty = false;
    store.last_saved = Some(std::time::Instant::now());
}

// ------------------------------------------------------------------ session

/// The per-tab `sessionStorage` store: the same buckets, but
/// memory-only and owned by one tab — dropping the owning
/// [`PlutoStorageBackend`] (on tab close) clears it.
#[derive(Debug, Default)]
pub struct SessionStorageStore {
    buckets: HashMap<StorageKey, Bucket>,
}

impl SessionStorageStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop every bucket (the tab-close clear; also what dropping
    /// the store does implicitly).
    #[allow(dead_code)]
    pub fn clear_all(&mut self) {
        self.buckets.clear();
    }

    pub fn get_item(
        &self,
        key: &StorageKey,
        name: &str,
    ) -> Result<Option<String>, StorageError> {
        check_origin(&key.origin)?;
        Ok(self.buckets.get(key).and_then(|b| b.get(name)))
    }

    pub fn set_item(
        &mut self,
        key: &StorageKey,
        name: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        check_origin(&key.origin)?;
        self.buckets.entry(key.clone()).or_default().set(name, value)
    }

    pub fn remove_item(&mut self, key: &StorageKey, name: &str) {
        if check_origin(&key.origin).is_err() {
            return;
        }
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.remove(name);
        }
    }

    pub fn clear(&mut self, key: &StorageKey) {
        if check_origin(&key.origin).is_err() {
            return;
        }
        if let Some(bucket) = self.buckets.get_mut(key) {
            bucket.entries.clear();
        }
    }

    pub fn key(&self, key: &StorageKey, index: usize) -> Option<String> {
        if check_origin(&key.origin).is_err() {
            return None;
        }
        self.buckets.get(key).and_then(|b| b.key(index))
    }

    pub fn len(&self, key: &StorageKey) -> usize {
        if check_origin(&key.origin).is_err() {
            return 0;
        }
        self.buckets.get(key).map(|b| b.entries.len()).unwrap_or(0)
    }
}

// ------------------------------------------------------------------ backend

/// The per-tab storage backend for one realm: the shared,
/// profile-backed `localStorage` store plus this tab's own
/// `sessionStorage` store. Implements the `pluto-js`
/// [`StorageBackend`] trait, so the JS bindings call it through
/// the same interface as the in-memory default.
pub struct PlutoStorageBackend {
    local: Arc<Mutex<LocalStorageStore>>,
    session: Arc<Mutex<SessionStorageStore>>,
    /// Tab id tagging this backend's mutations (fan-out).
    tab_id: std::sync::atomic::AtomicU64,
    /// Event-log cursor for `drain_storage_events`.
    last_event_seq: Mutex<u64>,
}

impl PlutoStorageBackend {
    /// A backend over the shared local store (loaded once per
    /// tab creation from the profile) with a fresh session store.
    pub fn new(local: Arc<Mutex<LocalStorageStore>>) -> Self {
        Self {
            local,
            session: Arc::new(Mutex::new(SessionStorageStore::new())),
            tab_id: std::sync::atomic::AtomicU64::new(0),
            last_event_seq: Mutex::new(0),
        }
    }

    /// The shared local store (for saving after a write).
    #[allow(dead_code)]
    pub fn local_store(&self) -> Arc<Mutex<LocalStorageStore>> {
        Arc::clone(&self.local)
    }

    /// Persist the shared local store to the profile now
    /// (flush: writes when dirty, whatever the debounce says —
    /// tab close calls this). A store with no unsaved changes
    /// writes nothing: flushing a stale snapshot whole was
    /// the lost-update race of record 167.
    pub fn save_local(&self) {
        self.local.lock().unwrap().flush();
    }

    /// The tab id this backend's mutations are tagged with for
    /// the `storage` event fan-out (Stage 13 Rec 10d).
    pub fn set_tab_id(&self, tab_id: u64) {
        self.tab_id.store(tab_id, std::sync::atomic::Ordering::Relaxed);
    }

    /// Drain `storage` events from other tabs for this tab's
    /// origin (Stage 13 Rec 10d): events this tab has not seen
    /// yet, excluding its own mutations. The caller dispatches
    /// them to the window; the cursor advances past every event
    /// seen, including its own.
    pub fn drain_storage_events_for_tab(&self) -> Vec<StorageEvent> {
        let last = *self.last_event_seq.lock().unwrap();
        let (events, newest) = self.local.lock().unwrap().events_since(last);
        *self.last_event_seq.lock().unwrap() = newest;
        let mine = self.tab_id.load(std::sync::atomic::Ordering::Relaxed);
        events
            .into_iter()
            .filter(|(_, e)| e.tab_id != mine)
            .map(|(_, e)| e)
            .collect()
    }

    /// `(used, cap)` bytes for `navigator.storage.estimate()`.
    pub fn usage_bytes(&self) -> (u64, u64) {
        self.local.lock().unwrap().usage_bytes()
    }
}

impl StorageBackend for PlutoStorageBackend {
    fn get_item(
        &self,
        kind: StorageKind,
        key: &StorageKey,
        name: &str,
    ) -> Result<Option<String>, StorageError> {
        match kind {
            StorageKind::Local => self.local.lock().unwrap().get_item(key, name),
            StorageKind::Session => self.session.lock().unwrap().get_item(key, name),
        }
    }

    fn set_item(
        &self,
        kind: StorageKind,
        key: &StorageKey,
        name: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        let old_value = if kind == StorageKind::Local {
            self.local.lock().unwrap().get_item(key, name).ok().flatten()
        } else {
            None
        };
        let result = match kind {
            StorageKind::Local => self.local.lock().unwrap().set_item(key, name, value),
            StorageKind::Session => {
                self.session.lock().unwrap().set_item(key, name, value)
            }
        };
        // `localStorage` persists to disk (debounced: rapid
        // `setItem`s coalesce into one write — Stage 13 Rec 10b)
        // and fans the mutation out to other tabs (Rec 10d).
        if result.is_ok() && kind == StorageKind::Local {
            let mut store = self.local.lock().unwrap();
            store.record_event(StorageEvent {
                tab_id: self.tab_id.load(std::sync::atomic::Ordering::Relaxed),
                origin: key.origin.serialize(),
                key: Some(name.to_string()),
                old_value,
                new_value: Some(value.to_string()),
            });
            store.save_if_due();
        }
        result
    }

    fn remove_item(&self, kind: StorageKind, key: &StorageKey, name: &str) {
        match kind {
            StorageKind::Local => {
                let old_value = self
                    .local
                    .lock()
                    .unwrap()
                    .get_item(key, name)
                    .ok()
                    .flatten();
                let mut store = self.local.lock().unwrap();
                store.remove_item(key, name);
                store.record_event(StorageEvent {
                    tab_id: self.tab_id.load(std::sync::atomic::Ordering::Relaxed),
                    origin: key.origin.serialize(),
                    key: Some(name.to_string()),
                    old_value,
                    new_value: None,
                });
                store.save_if_due();
            }
            StorageKind::Session => self.session.lock().unwrap().remove_item(key, name),
        }
    }

    fn clear(&self, kind: StorageKind, key: &StorageKey) {
        match kind {
            StorageKind::Local => {
                let mut store = self.local.lock().unwrap();
                store.clear(key);
                store.record_event(StorageEvent {
                    tab_id: self.tab_id.load(std::sync::atomic::Ordering::Relaxed),
                    origin: key.origin.serialize(),
                    key: None,
                    old_value: None,
                    new_value: None,
                });
                store.save_if_due();
            }
            StorageKind::Session => self.session.lock().unwrap().clear(key),
        }
    }

    fn key(&self, kind: StorageKind, key: &StorageKey, index: usize) -> Option<String> {
        match kind {
            StorageKind::Local => self.local.lock().unwrap().key(key, index),
            StorageKind::Session => self.session.lock().unwrap().key(key, index),
        }
    }

    fn drain_storage_events(
        &self,
    ) -> Vec<pluto_js::bindings::storage::StorageEventRecord> {
        self.drain_storage_events_for_tab()
            .into_iter()
            .map(|e| pluto_js::bindings::storage::StorageEventRecord {
                origin: e.origin,
                key: e.key,
                old_value: e.old_value,
                new_value: e.new_value,
            })
            .collect()
    }

    fn usage_bytes(&self) -> (u64, u64) {
        self.usage_bytes()
    }

    fn len(&self, kind: StorageKind, key: &StorageKey) -> usize {
        match kind {
            StorageKind::Local => self.local.lock().unwrap().len(key),
            StorageKind::Session => self.session.lock().unwrap().len(key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluto_js::bindings::storage::top_level_site_of;

    fn temp_home(tag: &str) -> PathBuf {
        // Unique per call (record 167): the old fixed
        // `/tmp/pluto-storage-test-{tag}` path was deleted and
        // recreated before the HOME lock was taken, so a
        // parallel test process — or a lingering worker still
        // flushing into it — could collide with this test's
        // profile. Pid + counter, like the renderer/headless
        // home guards.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pluto-storage-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Guard holding the shared HOME lock for the span between
    /// `with_home` and `restore_home` (see `TEST_HOME_LOCK`).
    /// Restores `HOME` on drop, so a panicking test cannot
    /// leave `HOME` pointing at its temp dir for the rest of
    /// the suite (record 167).
    struct HomeGuard {
        old: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            unsafe {
                match self.old.take() {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
            }
            // `self._lock` drops after this, so no other
            // HOME-mutating test can interleave.
        }
    }

    fn with_home(dir: &PathBuf) -> HomeGuard {
        // Serialise with every other HOME-mutating test in the
        // crate: `HOME` is process-global, and a parallel test
        // swapping it mid-span made the store read the wrong home.
        let lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on this thread while the lock is held.
        unsafe {
            std::env::set_var("HOME", dir);
        }
        HomeGuard { old, _lock: lock }
    }

    fn restore_home(guard: HomeGuard) {
        // Drop restores HOME, then releases the lock.
        drop(guard);
    }

    fn widget_key(site: &str) -> StorageKey {
        StorageKey::new(
            &Origin::from_url("https://widget.example/embed"),
            site,
        )
    }

    #[test]
    fn partition_keys_differ_by_top_level_site() {
        let mut store = LocalStorageStore::new();
        let shop = widget_key("https://shop.example");
        let news = widget_key("https://news.example");
        store.set_item(&shop, "cart", "shop-cart").unwrap();
        store.set_item(&news, "cart", "news-cart").unwrap();
        assert_eq!(
            store.get_item(&shop, "cart").unwrap().as_deref(),
            Some("shop-cart")
        );
        assert_eq!(
            store.get_item(&news, "cart").unwrap().as_deref(),
            Some("news-cart")
        );
        // The same widget at top level gets its own bucket.
        let top = StorageKey::for_document(&Origin::from_url("https://widget.example/"));
        assert_eq!(store.get_item(&top, "cart").unwrap(), None);
        // Site ignores port: :8443 and no port share the site,
        // hence the same key shape (different frame origins still
        // differ).
        let a = StorageKey::new(
            &Origin::from_url("https://widget.example:8443/embed"),
            &top_level_site_of(&Origin::from_url("https://shop.example:8443/")),
        );
        let b = StorageKey::new(
            &Origin::from_url("https://widget.example:8443/embed"),
            &top_level_site_of(&Origin::from_url("https://shop.example/")),
        );
        assert_eq!(a, b);
    }

    #[test]
    fn five_mib_quota_enforced() {
        let mut store = LocalStorageStore::new();
        let key = StorageKey::for_document(&Origin::from_url("https://quota.example/"));
        let value = "x".repeat(STORAGE_QUOTA_BYTES - 1);
        store.set_item(&key, "k", &value).unwrap();
        assert_eq!(
            store.set_item(&key, "k2", "x"),
            Err(StorageError::QuotaExceeded)
        );
        store.set_item(&key, "k", "small").unwrap();
        store.set_item(&key, "k2", "x").unwrap();
        // The failed write left the old value untouched.
        assert_eq!(
            store.get_item(&key, "k").unwrap().as_deref(),
            Some("small")
        );
    }

    #[test]
    fn opaque_origin_is_security_error() {
        let mut store = LocalStorageStore::new();
        let key = StorageKey::for_document(&Origin::opaque());
        assert_eq!(
            store.set_item(&key, "k", "v"),
            Err(StorageError::SecurityError)
        );
        assert_eq!(
            store.get_item(&key, "k"),
            Err(StorageError::SecurityError)
        );
        assert_eq!(store.len(&key), 0);
        let mut session = SessionStorageStore::new();
        assert_eq!(
            session.set_item(&key, "k", "v"),
            Err(StorageError::SecurityError)
        );
    }

    #[test]
    fn session_storage_is_per_tab_and_cleared_on_close() {
        let key = StorageKey::for_document(&Origin::from_url("https://tab.example/"));
        // Two tabs: independent session buckets.
        let mut tab_a = SessionStorageStore::new();
        let mut tab_b = SessionStorageStore::new();
        tab_a.set_item(&key, "tab", "a").unwrap();
        tab_b.set_item(&key, "tab", "b").unwrap();
        assert_eq!(
            tab_a.get_item(&key, "tab").unwrap().as_deref(),
            Some("a")
        );
        assert_eq!(
            tab_b.get_item(&key, "tab").unwrap().as_deref(),
            Some("b")
        );
        // Closing tab A (dropping / clearing its store) does not
        // touch tab B — and a fresh store starts empty.
        tab_a.clear_all();
        assert_eq!(tab_a.get_item(&key, "tab").unwrap(), None);
        assert_eq!(
            tab_b.get_item(&key, "tab").unwrap().as_deref(),
            Some("b")
        );
        drop(tab_a);
        let fresh = SessionStorageStore::new();
        assert_eq!(fresh.get_item(&key, "tab").unwrap(), None);
    }

    #[test]
    fn local_storage_persists_across_loads() {
        let home = temp_home("round-trip");
        let old = with_home(&home);
        let key = StorageKey::for_document(&Origin::from_url("https://persist.example/"));
        let shop = widget_key("https://shop.example");
        {
            let mut store = load_local_storage();
            store.set_item(&key, "name", "pluto \"quoted\" \\ backslash\nnewline").unwrap();
            store.set_item(&shop, "cart", "3 items").unwrap();
            save_local_storage(&mut store);
        }
        let loaded = load_local_storage();
        assert_eq!(
            loaded.get_item(&key, "name").unwrap().as_deref(),
            Some("pluto \"quoted\" \\ backslash\nnewline")
        );
        assert_eq!(
            loaded.get_item(&shop, "cart").unwrap().as_deref(),
            Some("3 items")
        );
        // The other site's bucket stayed separate on disk too.
        let news = widget_key("https://news.example");
        assert_eq!(loaded.get_item(&news, "cart").unwrap(), None);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn corrupt_local_storage_loads_empty() {
        let home = temp_home("corrupt");
        let old = with_home(&home);
        let dir = profile_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LOCAL_STORAGE_FILE), "not json{{").unwrap();
        let loaded = load_local_storage();
        let key = StorageKey::for_document(&Origin::from_url("https://example.com/"));
        assert_eq!(loaded.len(&key), 0);
        // And a store that round-trips keeps insertion order for
        // `key(n)`.
        let mut store = LocalStorageStore::new();
        store.set_item(&key, "b", "2").unwrap();
        store.set_item(&key, "a", "1").unwrap();
        assert_eq!(store.key(&key, 0).as_deref(), Some("b"));
        assert_eq!(store.key(&key, 1).as_deref(), Some("a"));
        assert_eq!(store.key(&key, 2), None);
        let reloaded = LocalStorageStore::from_json(&store.to_json());
        assert_eq!(reloaded.key(&key, 0).as_deref(), Some("b"));
        assert_eq!(reloaded.key(&key, 1).as_deref(), Some("a"));
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn json_helpers_round_trip() {
        for (value, text) in [
            (JsonValue::Str("a\"b\\c\nd".to_string()), "\"a\\\"b\\\\c\\nd\""),
            (JsonValue::Num(42.0), "42"),
            (JsonValue::Bool(true), "true"),
            (JsonValue::Null, "null"),
        ] {
            let parsed = parse_json(text).unwrap();
            assert_eq!(parsed, value);
        }
        let doc = "{\"a\":[1,\"x\",{\"b\":null}],\"c\":\"\\u00e9\"}";
        let parsed = parse_json(doc).unwrap();
        assert_eq!(
            parsed
                .get("c")
                .and_then(|v| v.as_str()),
            Some("é")
        );
        assert!(parse_json("{\"a\":}").is_err());
        assert!(parse_json("[1,2] trailing").is_err());
        assert!(parse_json("").is_err());
    }

    #[test]
    fn concurrent_atomic_writes_never_corrupt() {
        // Stage 10 Rec 6: the old fixed `.{name}.tmp` temp name
        // let concurrent writers to one profile dir interleave
        // into a single corrupt file (one JSON value plus trailing
        // bytes — the observed permissions flake). Every write
        // must land whole: while the writers hammer the same file,
        // a reader thread must only ever see whole documents, and
        // the final file must hold exactly one writer's document,
        // with no temp file left behind.
        let dir = temp_home("atomic-race");
        // Distinct lengths per writer: a short write landing after
        // a longer one on a shared temp file leaves the longer
        // writer's tail behind — the exact trailing-bytes
        // corruption the old code produced.
        let docs: Vec<String> = (0..8)
            .map(|w| {
                let pad = "x".repeat(512 + w * 997);
                format!("{{\"writer\":{w},\"pad\":\"{pad}\"}}")
            })
            .collect();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_dir = dir.clone();
        let reader_done = std::sync::Arc::clone(&done);
        let reader_barrier = std::sync::Arc::clone(&barrier);
        let reader = std::thread::spawn(move || -> (usize, Option<String>) {
            reader_barrier.wait();
            let mut reads = 0;
            loop {
                if reader_done.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if let Ok(text) = std::fs::read_to_string(reader_dir.join("race.json")) {
                    reads += 1;
                    // Any published state must be a whole document.
                    if let Err(e) = parse_json(&text) {
                        return (reads, Some(format!("{e} in {text:?}")));
                    }
                }
            }
            (reads, None)
        });
        let mut handles = Vec::new();
        for doc in docs.iter() {
            let dir = dir.clone();
            let doc = doc.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || -> std::io::Result<()> {
                barrier.wait();
                for _ in 0..50 {
                    write_file_atomic(&dir, "race.json", &doc)?;
                }
                Ok(())
            }));
        }
        for h in handles {
            h.join().unwrap().expect("every concurrent write succeeds");
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let (reads, bad) = reader.join().unwrap();
        assert!(bad.is_none(), "reader saw a corrupt publication: {bad:?}");
        assert!(reads > 0, "reader observed at least one publication");
        let text = std::fs::read_to_string(dir.join("race.json")).unwrap();
        let parsed = parse_json(&text).expect("final file is a whole JSON document");
        assert!(matches!(parsed, JsonValue::Obj(_)), "target is a JSON object");
        assert!(
            docs.contains(&text),
            "target holds exactly one writer's document, got {} bytes",
            text.len()
        );
        // No temp file left behind by any write.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "race.json")
            .collect();
        assert!(leftovers.is_empty(), "no temp files left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Stage 13 Rec 10a — the two-tab test: interleaved
    /// `setItem`s from two live tabs sharing one store both
    /// survive in the file AND after a reload. (The old
    /// per-tab `load_local_storage()` snapshots lost whichever
    /// tab saved first; this test is the regression proof.)
    #[test]
    fn two_tabs_share_one_store_without_lost_updates() {
        let home = temp_home("two-tab");
        let old = with_home(&home);
        let key = StorageKey::for_document(&Origin::from_url("https://shop.example/"));
        let shared = shared_local_storage();
        let tab_a = PlutoStorageBackend::new(Arc::clone(&shared));
        let tab_b = PlutoStorageBackend::new(Arc::clone(&shared));
        tab_a.set_tab_id(1);
        tab_b.set_tab_id(2);
        // Interleaved writes, exactly the race the old snapshots lost.
        tab_a.set_item(StorageKind::Local, &key, "cart-a", "1").unwrap();
        tab_b.set_item(StorageKind::Local, &key, "cart-b", "2").unwrap();
        tab_a.set_item(StorageKind::Local, &key, "cart-a2", "3").unwrap();
        tab_b.set_item(StorageKind::Local, &key, "cart-b2", "4").unwrap();
        // Both tabs read each other's writes immediately.
        assert_eq!(
            tab_a.get_item(StorageKind::Local, &key, "cart-b").unwrap().as_deref(),
            Some("2")
        );
        assert_eq!(
            tab_b.get_item(StorageKind::Local, &key, "cart-a2").unwrap().as_deref(),
            Some("3")
        );
        // Flush (tab close) + reload from disk: nothing lost.
        tab_a.save_local();
        let reloaded = load_local_storage();
        for (name, want) in [("cart-a", "1"), ("cart-b", "2"), ("cart-a2", "3"), ("cart-b2", "4")] {
            assert_eq!(
                reloaded.get_item(&key, name).unwrap().as_deref(),
                Some(want),
                "key {name} survives in the file after restart"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    /// Stage 13 Rec 10b — the global cap evicts whole other
    /// buckets (largest first) instead of failing or growing
    /// the profile without bound.
    #[test]
    fn global_cap_evicts_other_buckets() {
        let mut store = LocalStorageStore::new();
        // Fill the store to just under the cap with ten buckets,
        // each under the 5 MiB per-bucket quota.
        let mut keys = Vec::new();
        for i in 0..10 {
            let k = StorageKey::for_document(&Origin::from_url(&format!(
                "https://big{i}.example/"
            )));
            // 5,242,874 bytes per bucket: just under the 5 MiB
            // per-bucket quota, ten of them just under the 50 MiB
            // global cap (52,428,740 of 52,428,800).
            store
                .set_item(&k, "bulk", &"x".repeat(5_242_870))
                .unwrap();
            keys.push(k);
        }
        assert!(store.total_bytes() <= GLOBAL_STORAGE_CAP_BYTES);
        // A 1 KiB write from another origin exceeds the cap, so
        // whole other buckets are evicted (largest first) until
        // it fits.
        let other = StorageKey::for_document(&Origin::from_url("https://other.example/"));
        store
            .set_item(&other, "small", &"v".repeat(1024))
            .unwrap();
        assert_eq!(
            store.get_item(&other, "small").unwrap().as_deref(),
            Some("v".repeat(1024).as_str())
        );
        assert!(
            keys.iter().any(|k| store.get_item(k, "bulk").unwrap().is_none()),
            "at least one old bucket was evicted"
        );
        assert!(store.total_bytes() <= GLOBAL_STORAGE_CAP_BYTES);
    }

    /// Stage 13 Rec 10b — debounced saves coalesce rapid writes
    /// into one file write; `flush()` always writes when dirty.
    #[test]
    fn debounced_save_coalesces_and_flush_writes() {
        let home = temp_home("debounce");
        let old = with_home(&home);
        let key = StorageKey::for_document(&Origin::from_url("https://deb.example/"));
        let mut store = load_local_storage();
        store.set_item(&key, "a", "1").unwrap();
        assert!(store.is_dirty());
        // A save within the debounce window does not happen on its own.
        store.save_if_due();
        // (First save has no `last_saved`, so it is due — force
        // the not-due case by saving, then writing again at once.)
        assert!(!store.is_dirty());
        store.set_item(&key, "b", "2").unwrap();
        let dir = profile_dir().unwrap();
        let before = std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)).unwrap();
        store.save_if_due();
        let after = std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)).unwrap();
        assert_eq!(before, after, "no write inside the debounce window");
        store.flush();
        assert!(!store.is_dirty());
        let flushed = load_local_storage();
        // CI run 46031419304 (head 958b406c) failed here once
        // with `None` instead of `Some("2")`, and CI #155
        // (record 165) failed the round-trip test the same
        // way. Record 167 root-caused it: saves wrote the
        // whole in-memory snapshot to whatever `HOME`
        // resolved to at save time, unconditionally — a stale
        // store flushing after this one (a lingering worker
        // past its HOME guard, another tab closing) overwrote
        // the file and the flushed keys vanished. Saves are
        // now dirty-only, bound to the loaded profile, and
        // merge by replaying pending mutations over the file;
        // the regression tests are
        // `stale_store_flush_does_not_clobber_newer_writes`,
        // `save_writes_to_loaded_profile_not_current_home`,
        // and `interleaved_stores_merge_on_save`.
        assert_eq!(
            flushed.get_item(&key, "b").unwrap().as_deref(),
            Some("2"),
            "flushed store lost 'b'; on-disk {} was: {}",
            dir.join(LOCAL_STORAGE_FILE).display(),
            std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE))
                .unwrap_or_else(|e| format!("<unreadable: {e}>")),
        );
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    /// Record 167 — a store loaded before another writer saved
    /// must not clobber the newer writes when it is flushed
    /// without changes of its own. This is the CI #155 /
    /// record-144 mechanism: `save_local` wrote the whole
    /// snapshot unconditionally, so any tab closing (or test
    /// worker lingering past its HOME guard) overwrote
    /// `local-storage.json` with its load-time state and the
    /// keys written since simply vanished.
    #[test]
    fn stale_store_flush_does_not_clobber_newer_writes() {
        let home = temp_home("stale-flush");
        let old = with_home(&home);
        let key = StorageKey::for_document(&Origin::from_url("https://stale.example/"));
        let mut writer = load_local_storage();
        writer.set_item(&key, "a", "1").unwrap();
        save_local_storage(&mut writer);
        // A second tab loads its snapshot now…
        let stale = PlutoStorageBackend::new(Arc::new(Mutex::new(load_local_storage())));
        // …the first writer saves another key…
        writer.set_item(&key, "b", "2").unwrap();
        save_local_storage(&mut writer);
        // …and the stale tab closes, flushing a store it never
        // mutated. The newer key must survive.
        stale.save_local();
        let reloaded = load_local_storage();
        assert_eq!(
            reloaded.get_item(&key, "a").unwrap().as_deref(),
            Some("1")
        );
        assert_eq!(
            reloaded.get_item(&key, "b").unwrap().as_deref(),
            Some("2"),
            "stale snapshot flush clobbered the newer write"
        );
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    /// Record 167 — a save goes to the profile the store was
    /// loaded from, not to whatever `HOME` resolves to at save
    /// time. `HOME` is process-global and the headless tab /
    /// test guards repoint it; a store that re-resolved the
    /// profile dir on every save wrote one profile's storage
    /// into another profile's file.
    #[test]
    fn save_writes_to_loaded_profile_not_current_home() {
        let home_a = temp_home("bound-a");
        let home_b = temp_home("bound-b");
        let old = with_home(&home_a);
        let key = StorageKey::for_document(&Origin::from_url("https://bound.example/"));
        let mut store = load_local_storage();
        store.set_item(&key, "name", "from-a").unwrap();
        // HOME moves under the live store (another tab/test).
        unsafe {
            std::env::set_var("HOME", &home_b);
        }
        save_local_storage(&mut store);
        unsafe {
            std::env::set_var("HOME", &home_a);
        }
        let reloaded = load_local_storage();
        assert_eq!(
            reloaded.get_item(&key, "name").unwrap().as_deref(),
            Some("from-a"),
            "save must land in the profile the store loaded from"
        );
        assert!(
            !home_b.join(".config/pluto").join(LOCAL_STORAGE_FILE).exists(),
            "nothing may be written into the other profile"
        );
        let _ = std::fs::remove_dir_all(&home_a);
        let _ = std::fs::remove_dir_all(&home_b);
        restore_home(old);
    }

    /// Record 167 — two stores over one profile (two renderer
    /// processes, each with its own snapshot) merge on save:
    /// interleaved writes to the same bucket both survive, and
    /// removals/clears replay over the file instead of being
    /// resurrected by the other store's next save.
    #[test]
    fn interleaved_stores_merge_on_save() {
        let home = temp_home("merge");
        let old = with_home(&home);
        let key = StorageKey::for_document(&Origin::from_url("https://merge.example/"));
        let mut one = load_local_storage();
        let mut two = load_local_storage();
        one.set_item(&key, "x", "1").unwrap();
        save_local_storage(&mut one);
        two.set_item(&key, "y", "2").unwrap();
        save_local_storage(&mut two);
        let reloaded = load_local_storage();
        assert_eq!(reloaded.get_item(&key, "x").unwrap().as_deref(), Some("1"));
        assert_eq!(reloaded.get_item(&key, "y").unwrap().as_deref(), Some("2"));
        // Removal by one store is not resurrected by the other.
        one.remove_item(&key, "x");
        save_local_storage(&mut one);
        two.set_item(&key, "z", "3").unwrap();
        save_local_storage(&mut two);
        let reloaded = load_local_storage();
        assert_eq!(reloaded.get_item(&key, "x").unwrap(), None);
        assert_eq!(reloaded.get_item(&key, "y").unwrap().as_deref(), Some("2"));
        assert_eq!(reloaded.get_item(&key, "z").unwrap().as_deref(), Some("3"));
        // Clear by one store, then a write by the other: only
        // the new write remains.
        one.clear(&key);
        save_local_storage(&mut one);
        two.set_item(&key, "w", "4").unwrap();
        save_local_storage(&mut two);
        let reloaded = load_local_storage();
        assert_eq!(reloaded.get_item(&key, "y").unwrap(), None);
        assert_eq!(reloaded.get_item(&key, "z").unwrap(), None);
        assert_eq!(reloaded.get_item(&key, "w").unwrap().as_deref(), Some("4"));
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    /// Stage 13 Rec 10d — a tab drains the other tab's events
    /// but never its own.
    #[test]
    fn storage_events_fan_out_to_other_tabs_only() {
        // Bound to a temp profile (record 167): the backend's
        // debounced save used to resolve the real `HOME` and
        // write this test's store into the developer's profile.
        let home = temp_home("events");
        let mut store = LocalStorageStore::new();
        store.bind_profile_dir(home.join(".config").join("pluto"));
        let shared = Arc::new(Mutex::new(store));
        let key = StorageKey::for_document(&Origin::from_url("https://ev.example/"));
        let a = PlutoStorageBackend::new(Arc::clone(&shared));
        let b = PlutoStorageBackend::new(Arc::clone(&shared));
        a.set_tab_id(1);
        b.set_tab_id(2);
        a.set_item(StorageKind::Local, &key, "x", "1").unwrap();
        // B sees A's mutation; A never sees its own.
        let b_events = b.drain_storage_events_for_tab();
        assert_eq!(b_events.len(), 1);
        assert_eq!(b_events[0].key.as_deref(), Some("x"));
        assert_eq!(b_events[0].new_value.as_deref(), Some("1"));
        assert!(a.drain_storage_events_for_tab().is_empty());
        // Draining again delivers nothing (cursor advanced).
        assert!(b.drain_storage_events_for_tab().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

}

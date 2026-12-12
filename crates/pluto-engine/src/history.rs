//! Persistent session history (Stage 10 Rec 8; titles + search,
//! Record 139, M10 Rec 5).
//!
//! The shell's session history (`history: Vec<HistoryEntry>` in
//! `PlutoBrowser`, pushed on every committed navigation) vanished
//! when Pluto closed. This persists it to the profile as
//! `history.json` next to `bookmarks.json` (`$HOME/.config/pluto/`,
//! see [`crate::security::profile_dir`]), following the
//! `BookmarkStore` pattern exactly: the same profile dir, the
//! same temp-file + rename write via
//! [`crate::js_host::storage::write_file_atomic`], the same
//! serde-free JSON, and the same corrupt-file behaviour (empty
//! history, logged, never fatal).
//!
//! The format is version 2 (Record 139): entries are objects
//! with the committed URL and the page title once known —
//! `{"version":2,"history":[{"url":…,"title":…},…]}` — the
//! entries in order, oldest first, exactly the shell's
//! in-memory order. A version-1 file (`{"version":1,
//! "history":[url,…]}`, URLs only) still loads, with `title:
//! None` on every entry. Only the newest
//! [`crate::HISTORY_PANEL_LIMIT`] entries are persisted (the
//! same 50 the History panel shows): the in-memory list is
//! unbounded, but the panel caps at the newest 50, so anything
//! older would never be seen again anyway.
//!
//! Search is substring over URLs + titles, case-insensitive
//! ([`search_history`]); full-text search over page content is
//! a different feature (an archiver/Vault concern, not browser
//! history).
//!
//! This also makes Rec 3's `:visited` durable across restarts:
//! the worker seeds its `visited_urls` set from the loaded
//! history in `TabState::new` (see `renderer.rs`).

use crate::HISTORY_PANEL_LIMIT;
use crate::js_host::storage::{JsonValue, json_escape, parse_json, write_file_atomic};
use crate::security::profile_dir;

/// File name for the persisted history inside the profile dir.
pub const HISTORY_FILE: &str = "history.json";

/// One persisted history entry: the committed URL and the page
/// title once the worker reported it (`None` = unknown — the
/// page never titled, or the file predates titles).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRecord {
    pub url: String,
    pub title: Option<String>,
}

/// Serialise the history for the profile file: the newest
/// [`HISTORY_PANEL_LIMIT`] entries, oldest first. Version 2:
/// objects with `url` and (when known) `title`.
pub fn history_to_json(history: &[HistoryRecord]) -> String {
    let start = history.len().saturating_sub(HISTORY_PANEL_LIMIT);
    let parts: Vec<String> = history[start..]
        .iter()
        .map(|record| match &record.title {
            Some(title) => format!(
                "{{\"url\":{},\"title\":{}}}",
                json_escape(&record.url),
                json_escape(title)
            ),
            None => format!("{{\"url\":{}}}", json_escape(&record.url)),
        })
        .collect();
    format!("{{\"version\":2,\"history\":[{}]}}", parts.join(","))
}

/// Deserialise a profile file (corrupt input → empty history,
/// logged). Version-1 string entries load with no title;
/// version-2 object entries load their `url` and `title`.
/// Entries that are neither, objects without a `url`, and
/// empty URLs are skipped.
pub fn history_from_json(text: &str) -> Vec<HistoryRecord> {
    let parsed = match parse_json(text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[pluto] corrupt history profile ({e}); starting empty");
            return Vec::new();
        }
    };
    let Some(items) = parsed.get("history").and_then(|v| v.as_array()) else {
        eprintln!("[pluto] history profile has no history; starting empty");
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| match v {
            JsonValue::Str(url) => Some(HistoryRecord {
                url: url.clone(),
                title: None,
            }),
            JsonValue::Obj(_) => {
                let url = v.get("url")?.as_str()?.to_string();
                let title = v.get("title").and_then(|t| t.as_str()).map(str::to_string);
                Some(HistoryRecord { url, title })
            }
            _ => None,
        })
        .filter(|record| !record.url.is_empty())
        .collect()
}

/// Load the persisted history. Missing or corrupt files fall
/// back to an empty history (logged, not fatal).
pub fn load_history() -> Vec<HistoryRecord> {
    let Some(dir) = profile_dir() else {
        eprintln!("[pluto] no HOME: history persistence disabled");
        return Vec::new();
    };
    match std::fs::read_to_string(dir.join(HISTORY_FILE)) {
        Ok(text) => history_from_json(&text),
        Err(_) => {
            eprintln!("[pluto] no persisted history yet ({})", dir.display());
            Vec::new()
        }
    }
}

/// Save the history to the profile (newest
/// [`HISTORY_PANEL_LIMIT`] entries — see [`history_to_json`]).
/// Failures are logged, never fatal.
pub fn save_history(history: &[HistoryRecord]) {
    let Some(dir) = profile_dir() else {
        return;
    };
    if let Err(e) = write_file_atomic(&dir, HISTORY_FILE, &history_to_json(history)) {
        eprintln!("[pluto] could not save history: {e}");
    }
}

/// Does one entry match a search query? `query_lower` must
/// already be lowercased: an empty query matches everything,
/// otherwise the query must appear as a substring of the URL
/// or (when known) the title, case-insensitively.
pub fn history_matches(url: &str, title: Option<&str>, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    if url.to_lowercase().contains(query_lower) {
        return true;
    }
    match title {
        Some(title) => title.to_lowercase().contains(query_lower),
        None => false,
    }
}

/// Search the history: entries matching `query` (substring
/// over URL + title, case-insensitive), newest first, capped
/// at [`HISTORY_PANEL_LIMIT`]. An empty query returns the
/// newest entries unfiltered — the same list the History panel
/// shows with no search typed.
pub fn search_history<'a>(history: &'a [HistoryRecord], query: &str) -> Vec<&'a HistoryRecord> {
    let query_lower = query.to_lowercase();
    history
        .iter()
        .rev()
        .filter(|record| history_matches(&record.url, record.title.as_deref(), &query_lower))
        .take(HISTORY_PANEL_LIMIT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pluto-history-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Guard holding the shared HOME lock for the span between
    /// `with_home` and `restore_home` (see `TEST_HOME_LOCK`).
    struct HomeGuard {
        old: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn with_home(dir: &PathBuf) -> HomeGuard {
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
        unsafe {
            match guard.old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
        // `guard._lock` drops here, after HOME is restored.
    }

    #[test]
    fn history_round_trip_preserves_order() {
        let home = temp_home("round-trip");
        let old = with_home(&home);
        let history = vec![
            HistoryRecord { url: "https://example.com/".to_string(), title: None },
            HistoryRecord {
                url: "https://quoted.example/a?b=\"c\"".to_string(),
                title: Some("Quoted \"Page\"".to_string()),
            },
            HistoryRecord {
                url: "https://example.com/page#frag".to_string(),
                title: None,
            },
        ];
        save_history(&history);
        let loaded = load_history();
        assert_eq!(loaded, history, "entries survive in order");
        // A later save overwrites: removing an entry persists.
        save_history(&history[..2]);
        let loaded2 = load_history();
        assert_eq!(loaded2.len(), 2);
        assert_eq!(loaded2[1].url, "https://quoted.example/a?b=\"c\"");
        assert_eq!(loaded2[1].title.as_deref(), Some("Quoted \"Page\""));
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn version_one_file_loads_without_titles() {
        // A pre-Record-139 file (URLs only) still loads — every
        // entry comes back with no title.
        let loaded = history_from_json(
            "{\"version\":1,\"history\":[\"https://a.example/\",\"https://b.example/\"]}",
        );
        assert_eq!(
            loaded,
            vec![
                HistoryRecord { url: "https://a.example/".to_string(), title: None },
                HistoryRecord { url: "https://b.example/".to_string(), title: None },
            ]
        );
        // And a version-2 file with a title-less object loads too.
        let loaded2 = history_from_json(
            "{\"version\":2,\"history\":[{\"url\":\"https://c.example/\"}]}",
        );
        assert_eq!(
            loaded2,
            vec![HistoryRecord { url: "https://c.example/".to_string(), title: None }]
        );
    }

    #[test]
    fn corrupt_history_loads_empty() {
        let home = temp_home("corrupt");
        let old = with_home(&home);
        let dir = profile_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HISTORY_FILE), "not json{{").unwrap();
        let loaded = load_history();
        assert!(loaded.is_empty());
        // A document with a non-string entry skips it; a
        // document with no history key loads empty.
        let partial = history_from_json(
            "{\"version\":1,\"history\":[42,\"https://ok.example/\",null]}",
        );
        assert_eq!(
            partial,
            vec![HistoryRecord { url: "https://ok.example/".to_string(), title: None }]
        );
        assert!(history_from_json("{\"version\":1}").is_empty());
        // A version-2 object without a url is skipped, and an
        // empty url is skipped too.
        let partial2 = history_from_json(
            "{\"version\":2,\"history\":[{\"title\":\"No Url\"},{\"url\":\"\",\"title\":\"Empty\"},{\"url\":\"https://ok.example/\",\"title\":\"Ok\"}]}",
        );
        assert_eq!(
            partial2,
            vec![HistoryRecord {
                url: "https://ok.example/".to_string(),
                title: Some("Ok".to_string()),
            }]
        );
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn persist_cap_keeps_newest_fifty() {
        let home = temp_home("cap");
        let old = with_home(&home);
        let history: Vec<HistoryRecord> = (0..60)
            .map(|i| HistoryRecord { url: format!("https://example.com/{i}"), title: None })
            .collect();
        save_history(&history);
        let loaded = load_history();
        assert_eq!(loaded.len(), HISTORY_PANEL_LIMIT);
        assert_eq!(loaded[0].url, "https://example.com/10");
        assert_eq!(loaded[HISTORY_PANEL_LIMIT - 1].url, "https://example.com/59");
        // The in-memory list stays uncapped — only the
        // persisted copy is trimmed.
        assert_eq!(history.len(), 60);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    fn search_fixture() -> Vec<HistoryRecord> {
        vec![
            HistoryRecord { url: "https://example.com/".to_string(), title: None },
            HistoryRecord {
                url: "https://en.wikipedia.org/wiki/Rust_(programming_language)".to_string(),
                title: Some("Rust (programming language) - Wikipedia".to_string()),
            },
            HistoryRecord {
                url: "https://news.ycombinator.com/item?id=123".to_string(),
                title: Some("Show HN: A tiny Rust browser".to_string()),
            },
        ]
    }

    #[test]
    fn search_matches_url_and_title_case_insensitively() {
        let history = search_fixture();
        // Title match, case-insensitive.
        let hits = search_history(&history, "rust");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://news.ycombinator.com/item?id=123");
        assert_eq!(
            hits[1].url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        // URL-only match (no title on the first entry).
        let hits = search_history(&history, "EXAMPLE.COM");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://example.com/");
        // Title-only match: "wikipedia" appears in the title
        // and the URL, but "tiny" only in a title.
        let hits = search_history(&history, "tiny");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://news.ycombinator.com/item?id=123");
        // No match at all.
        assert!(search_history(&history, "zzz-no-such-page").is_empty());
    }

    #[test]
    fn search_empty_query_returns_newest_first_capped() {
        let history: Vec<HistoryRecord> = (0..60)
            .map(|i| HistoryRecord { url: format!("https://example.com/{i}"), title: None })
            .collect();
        let hits = search_history(&history, "");
        assert_eq!(hits.len(), HISTORY_PANEL_LIMIT);
        assert_eq!(hits[0].url, "https://example.com/59");
        assert_eq!(hits[HISTORY_PANEL_LIMIT - 1].url, "https://example.com/10");
        // Whitespace-only is not empty — it matches nothing
        // (no URL or title contains a space here).
        assert!(search_history(&history, " ").is_empty());
    }
}

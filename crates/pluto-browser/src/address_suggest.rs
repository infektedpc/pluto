//! Address-bar autocomplete from history (Pluto round B,
//! 2026-12-23): the pure suggestion ranking + selection state
//! behind the dropdown under the address bar. History only —
//! no search-engine suggestions, no network, no new
//! persistence; the records are the persisted visit log the
//! shell already keeps (`history_store`).
//!
//! Ranking, deliberately simple (documented so it can be
//! argued with):
//!
//! 1. **Host-prefix matches first** — the typed text is a
//!    prefix of the entry's host (`git` → `github.com/…`),
//!    ignoring a leading `www.` on either side. This is the
//!    "I am typing where I want to go" case every browser
//!    puts first.
//! 2. **URL-prefix matches** — the typed text is a prefix of
//!    the scheme-stripped URL (`github.com/foo` →
//!    `github.com/foo/bar`).
//! 3. **Substring matches** — the history panel's own rule
//!    (`history_matches`: substring over URL + title,
//!    case-insensitive), so a title word finds its page.
//!
//! Within a tier, most recent visit first. Duplicate URLs
//! collapse to their most recent visit (an older visit's
//! title fills in when the newest has none). Only
//! `http://` / `https://` entries are suggested — never
//! `file:` or internal `about:` pages — and an entry the
//! typed text already spells out exactly is not suggested
//! back. At most [`MAX_SUGGESTIONS`] rows.
//!
//! Selection: the highlight starts empty (the typed text is
//! what Enter opens). Down walks `none → 0 → … → last →
//! none`, Up walks the same cycle backwards — cycling back
//! to `none` is how the typed text comes back, so the
//! address bar's text is never overwritten by highlighting.
//! Escape dismisses the list and likewise leaves the typed
//! text untouched.

use crate::history::{HistoryRecord, history_matches};

/// How many suggestion rows the dropdown shows at most.
pub(crate) const MAX_SUGGESTIONS: usize = 6;

/// One dropdown row: where it goes, and the page title when
/// history knows one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AddressSuggestion {
    pub(crate) url: String,
    pub(crate) title: Option<String>,
}

/// A keyboard action on the dropdown, from the captured-key
/// listener (the address input has focus) or the page-key
/// handler (it does not, but the dropdown is open).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestKey {
    Down,
    Up,
    Dismiss,
}

/// The dropdown's state: the current rows and which one (if
/// any) is highlighted. Empty rows = closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SuggestionState {
    items: Vec<AddressSuggestion>,
    highlight: Option<usize>,
}

impl SuggestionState {
    pub(crate) fn is_open(&self) -> bool {
        !self.items.is_empty()
    }

    pub(crate) fn items(&self) -> &[AddressSuggestion] {
        &self.items
    }

    pub(crate) fn highlight(&self) -> Option<usize> {
        self.highlight
    }

    /// New typed text, new rows: the highlight resets to
    /// none — Enter opens what was typed until the user
    /// arrows onto a row.
    pub(crate) fn refresh(&mut self, items: Vec<AddressSuggestion>) {
        self.items = items;
        self.highlight = None;
    }

    /// Close the dropdown. The typed text lives in the tab,
    /// not here, so dismissing never loses it.
    pub(crate) fn dismiss(&mut self) {
        self.items.clear();
        self.highlight = None;
    }

    /// Down: none → first → … → last → none (typed text).
    pub(crate) fn move_down(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.highlight = match self.highlight {
            None => Some(0),
            Some(i) if i + 1 < self.items.len() => Some(i + 1),
            Some(_) => None,
        };
    }

    /// Up: none → last → … → first → none (typed text).
    pub(crate) fn move_up(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.highlight = match self.highlight {
            None => Some(self.items.len() - 1),
            Some(0) => None,
            Some(i) => Some(i - 1),
        };
    }

    /// The highlighted row's URL, if a row is highlighted.
    pub(crate) fn highlighted_url(&self) -> Option<&str> {
        self.highlight
            .and_then(|i| self.items.get(i))
            .map(|item| item.url.as_str())
    }

    /// Take the highlighted row's URL and close (Enter on a
    /// highlighted row). `None` when nothing is highlighted —
    /// Enter then opens the typed text instead.
    pub(crate) fn take_highlighted(&mut self) -> Option<String> {
        let url = self.highlighted_url().map(str::to_string);
        if url.is_some() {
            self.dismiss();
        }
        url
    }

    /// Take row `index`'s URL and close (a click on a row).
    pub(crate) fn take_pick(&mut self, index: usize) -> Option<String> {
        let url = self.items.get(index).map(|item| item.url.clone());
        if url.is_some() {
            self.dismiss();
        }
        url
    }
}

/// The URL without its scheme, lowercased:
/// `https://GitHub.com/Foo` → `github.com/foo`.
fn scheme_stripped_lower(url: &str) -> String {
    let lower = url.to_lowercase();
    match lower.split_once("://") {
        Some((_, rest)) => rest.to_string(),
        None => lower,
    }
}

/// The host part of a scheme-stripped URL: up to the first
/// `/`, `?`, `#`, or port `:`. (IPv6 literals keep their
/// brackets and lose at the first `:` — they simply never
/// host-prefix-match, which is fine for v1.)
fn host_of(stripped: &str) -> &str {
    let end = stripped
        .find(['/', '?', '#', ':'])
        .unwrap_or(stripped.len());
    &stripped[..end]
}

/// Rank history records against the typed address-bar text.
/// `records` is oldest-first (the visit log's order); the
/// result is best-first, at most [`MAX_SUGGESTIONS`] rows.
/// See the module docs for the ranking rule.
pub(crate) fn rank_suggestions(records: &[HistoryRecord], query: &str) -> Vec<AddressSuggestion> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    // The typed text with any scheme the user typed stripped,
    // for the prefix tiers; substring matching uses the text
    // as typed (a title search should not lose words).
    let query_stripped = scheme_stripped_lower(&query);
    let query_host = query_stripped
        .strip_prefix("www.")
        .unwrap_or(&query_stripped);

    // Newest first, so the first sighting of a URL is its
    // most recent visit and recency order falls out of the
    // iteration; the tier sort below is stable, preserving
    // recency inside each tier.
    let mut ranked: Vec<(u8, AddressSuggestion)> = Vec::new();
    for record in records.iter().rev() {
        let url_lower = record.url.to_lowercase();
        if !(url_lower.starts_with("http://") || url_lower.starts_with("https://")) {
            continue;
        }
        let stripped = scheme_stripped_lower(&record.url);
        // Never suggest back the address already spelled out
        // in full (with or without scheme / trailing slash).
        let spelled_out = |text: &str| {
            text == url_lower
                || text == stripped
                || text.trim_end_matches('/') == stripped.trim_end_matches('/')
        };
        if spelled_out(&query) || spelled_out(&query_stripped) {
            continue;
        }
        let host = host_of(&stripped);
        let host_bare = host.strip_prefix("www.").unwrap_or(host);
        let tier = if !query_host.is_empty()
            && !query_host.contains(['/', '?', '#', ' '])
            && (host.starts_with(query_host) || host_bare.starts_with(query_host))
        {
            0
        } else if stripped.starts_with(&query_stripped) {
            1
        } else if history_matches(&record.url, record.title.as_deref(), &query) {
            2
        } else {
            continue;
        };
        // Collapse duplicate URLs to the most recent visit;
        // an older visit's title fills a missing one.
        if let Some((_, existing)) = ranked.iter_mut().find(|(_, item)| item.url == record.url) {
            if existing.title.is_none() {
                existing.title = record.title.clone();
            }
            continue;
        }
        ranked.push((
            tier,
            AddressSuggestion {
                url: record.url.clone(),
                title: record.title.clone(),
            },
        ));
    }
    ranked.sort_by_key(|(tier, _)| *tier);
    ranked.truncate(MAX_SUGGESTIONS);
    ranked.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(url: &str, title: Option<&str>) -> HistoryRecord {
        HistoryRecord {
            url: url.to_string(),
            title: title.map(str::to_string),
        }
    }

    fn urls(items: &[AddressSuggestion]) -> Vec<&str> {
        items.iter().map(|item| item.url.as_str()).collect()
    }

    #[test]
    fn host_prefix_beats_recent_substring() {
        // Oldest first, as the visit log stores them: the
        // substring-only match is the most recent visit, but
        // the host-prefix match still ranks first.
        let records = vec![
            record("https://github.com/infektedpc/pluto", Some("Pluto")),
            record("https://example.com/git-notes", Some("Notes")),
        ];
        let items = rank_suggestions(&records, "git");
        assert_eq!(
            urls(&items),
            [
                "https://github.com/infektedpc/pluto",
                "https://example.com/git-notes"
            ]
        );
        assert_eq!(items[0].title.as_deref(), Some("Pluto"));
    }

    #[test]
    fn recent_first_within_a_tier_and_www_ignored() {
        let records = vec![
            record("https://www.github.com/old", None),
            record("https://gitlab.com/newer", None),
            record("https://github.com/newest", None),
        ];
        // All three host-prefix-match "git" (www. ignored);
        // most recent first.
        assert_eq!(
            urls(&rank_suggestions(&records, "git")),
            [
                "https://github.com/newest",
                "https://gitlab.com/newer",
                "https://www.github.com/old"
            ]
        );
    }

    #[test]
    fn url_prefix_beats_title_substring() {
        let records = vec![
            record("https://github.com/foo/bar", None),
            record("https://example.com/", Some("github.com/foo mirror")),
        ];
        assert_eq!(
            urls(&rank_suggestions(&records, "github.com/foo")),
            ["https://github.com/foo/bar", "https://example.com/"]
        );
    }

    #[test]
    fn title_substring_matches_case_insensitively() {
        let records = vec![
            record("https://example.com/a", Some("Rust Book")),
            record("https://example.com/b", Some("Cooking")),
        ];
        assert_eq!(
            urls(&rank_suggestions(&records, "RUST")),
            ["https://example.com/a"]
        );
    }

    #[test]
    fn duplicates_collapse_and_older_title_fills_in() {
        let records = vec![
            record("https://github.com/", Some("GitHub")),
            record("https://github.com/", None),
        ];
        let items = rank_suggestions(&records, "git");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title.as_deref(), Some("GitHub"));
    }

    #[test]
    fn capped_at_six_and_exact_address_not_suggested_back() {
        let mut records: Vec<HistoryRecord> = (0..10)
            .map(|i| record(&format!("https://git{i}.example.com/"), None))
            .collect();
        records.push(record("https://github.com/", None));
        assert_eq!(rank_suggestions(&records, "git").len(), MAX_SUGGESTIONS);
        // The fully typed address itself drops out; its
        // neighbours still show.
        let items = rank_suggestions(&records, "github.com");
        assert!(!urls(&items).contains(&"https://github.com/"));
        let items = rank_suggestions(&records, "https://github.com/");
        assert!(!urls(&items).contains(&"https://github.com/"));
    }

    #[test]
    fn only_http_and_https_are_suggested() {
        let records = vec![
            record("file:///home/erin/git.html", Some("git file")),
            record("about:settings", Some("git settings")),
            record("https://github.com/", None),
        ];
        assert_eq!(
            urls(&rank_suggestions(&records, "git")),
            ["https://github.com/"]
        );
    }

    #[test]
    fn empty_or_unmatched_query_suggests_nothing() {
        let records = vec![record("https://github.com/", None)];
        assert!(rank_suggestions(&records, "").is_empty());
        assert!(rank_suggestions(&records, "   ").is_empty());
        assert!(rank_suggestions(&records, "zzz").is_empty());
        assert!(rank_suggestions(&[], "git").is_empty());
    }

    fn state_with(n: usize) -> SuggestionState {
        let mut state = SuggestionState::default();
        state.refresh(
            (0..n)
                .map(|i| AddressSuggestion {
                    url: format!("https://example.com/{i}"),
                    title: None,
                })
                .collect(),
        );
        state
    }

    #[test]
    fn down_cycles_through_none_and_up_walks_back() {
        let mut state = state_with(3);
        assert_eq!(state.highlight(), None);
        state.move_down();
        assert_eq!(state.highlight(), Some(0));
        state.move_down();
        state.move_down();
        assert_eq!(state.highlight(), Some(2));
        // Past the last row: back to the typed text.
        state.move_down();
        assert_eq!(state.highlight(), None);
        // Up from the typed text lands on the last row, and
        // up past the first row returns to the typed text.
        state.move_up();
        assert_eq!(state.highlight(), Some(2));
        state.move_up();
        state.move_up();
        assert_eq!(state.highlight(), Some(0));
        state.move_up();
        assert_eq!(state.highlight(), None);
    }

    #[test]
    fn refresh_and_dismiss_reset_the_highlight() {
        let mut state = state_with(2);
        state.move_down();
        state.refresh(state.items().to_vec());
        assert!(state.is_open());
        assert_eq!(state.highlight(), None);
        state.move_down();
        state.dismiss();
        assert!(!state.is_open());
        assert_eq!(state.highlight(), None);
        // Arrowing a closed dropdown is a no-op.
        state.move_down();
        state.move_up();
        assert_eq!(state.highlight(), None);
    }

    #[test]
    fn take_highlighted_and_take_pick_close_the_dropdown() {
        let mut state = state_with(2);
        // Nothing highlighted: Enter opens the typed text, so
        // there is nothing to take and the list stays.
        assert_eq!(state.take_highlighted(), None);
        assert!(state.is_open());
        state.move_down();
        state.move_down();
        assert_eq!(
            state.take_highlighted().as_deref(),
            Some("https://example.com/1")
        );
        assert!(!state.is_open());

        let mut state = state_with(2);
        assert_eq!(state.take_pick(0).as_deref(), Some("https://example.com/0"));
        assert!(!state.is_open());
        assert_eq!(state.take_pick(9), None);
    }
}

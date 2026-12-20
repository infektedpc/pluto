//! EasyList-compatible network-rule tracker blocker, Round 1
//! (basic only) — Stage 9 Recommendation 12.
//!
//! Syntax essentials (Adblock Plus filter docs; see the Stage 9
//! research report §h, "Tracker blocking"): header
//! `[Adblock Plus 2.0]`; `!` comments; network rules
//! `[pattern][$options]`; `||` domain anchor; `|` start/end
//! anchor; `^` separator placeholder; `*` wildcard; `/regex/`
//! rules; `$options` (comma-separated, `~` negates); `@@`
//! exception rules (checked before blocking rules, override
//! them); `$important` (overrides exceptions); `$document`
//! per-site disable (short-circuits everything for the page).
//!
//! Round 1 is network rules ONLY:
//!
//! - NO scriptlets.
//!
//! Round 2 (M10 Rec 9, record 145) is cosmetic filtering: `##` /
//! `#@#` hide rules are parsed into [`CosmeticRule`]s and matched
//! against the document's DOM by the tab thread (see
//! [`Blocker::cosmetic_hide_selectors`]), which hides matched
//! elements with `display: none` at style time. Procedural
//! (`#?#`) and scriptlet (`##+js`) rules are still parsed and
//! ignored — they are Round 3, which needs a JS injection point
//! and a body filter the engine does not have yet.
//!
//! Matching shape (report §h): `||domain^` rules compile into a
//! hash set keyed by domain for O(1) lookup (the lookup walks the
//! request host's label suffixes, so subdomains match); substring
//! / wildcard rules live in a second list; regex rules are
//! compiled ONCE at list load and capped at [`MAX_REGEX_RULES`]
//! (extras are ignored and logged). A filter is a regex ONLY
//! when it starts AND ends with `/` (record 89): a `/`-leading
//! pattern with no closing slash (EasyList 124 `/ad.css?`) is a
//! plain filter, and a trailing `?` in a plain filter is the
//! query-string boundary — it matches `?` or end of string, so
//! `/ad.css?` means the `ad.css` file with or without a query
//! string. Per rule we store the pattern kind, domain, type mask,
//!
//! Lists: EasyList + EasyPrivacy, fetched over HTTPS from
//! easylist.to with ETag / `If-Modified-Since`, refreshed at most
//! once every [`REFRESH_INTERVAL`]; the last-good copy is kept on
//! failure and a missing/empty list means "allow everything".
//! Refresh is async and never blocks page loads: matching is a
//! synchronous read over the in-memory compiled rules, and the
//! finisher is expected to hold the `Blocker` behind a lock and
//! refresh it from a background task.
//!
//! Gate order (Stage 5, frozen): the blocker runs BEFORE cache
//! lookup, so a blocked resource is neither served from cache nor
//! cached. The finisher wires the gate into `service.rs`.
//!
//! Lists: EasyList and EasyPrivacy are by the EasyList authors,
//! licensed CC BY-SA 3.0. Attribution belongs in Settings/About
//! (the browser UI), not just here — this comment is the code-side
//! record of that obligation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{HeaderMap, header};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use pluto_ipc::Destination;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::client::shared_client;

/// Default EasyList URL (ads).
pub const EASYLIST_URL: &str = "https://easylist.to/easylist/easylist.txt";
/// Default EasyPrivacy URL (trackers — the primary list for this
/// blocker).
pub const EASYPRIVACY_URL: &str = "https://easylist.to/easylist/easyprivacy.txt";

/// File names for the lists inside the profile dir
/// (`$HOME/.config/pluto/`, owned by `pluto-browser`).
pub const EASYLIST_FILE: &str = "easylist.txt";
pub const EASYPRIVACY_FILE: &str = "easyprivacy.txt";
/// Per-list fetch metadata (ETag / Last-Modified / fetched-at),
/// so conditional requests survive a restart.
pub const BLOCKER_META_FILE: &str = "blocker-meta.json";

/// Maximum compiled regex rules. EasyList regex rules are the
/// slowest match class and a few use look-around, which the
/// `regex` crate cannot compile at all; beyond this cap extras
/// are ignored and counted (see [`Blocker::regex_skipped`]).
pub const MAX_REGEX_RULES: usize = 512;

/// Maximum hide selectors returned for one document (see
/// [`Blocker::cosmetic_hide_selectors`]). EasyList ships tens of
/// thousands of generic cosmetic rules; matching every one against
/// every node on every DOM change is the Round 2 perf risk, so the
/// list is capped — domain-anchored rules first (most cosmetic
/// rules are domain-scoped, and the ones for this page are the
/// ones that matter), generic rules last, and the tail is dropped.
/// A tunable bound, not a measured optimum: measure with the
/// frame-time histogram before raising it.
pub const MAX_COSMETIC_SELECTORS: usize = 1024;

/// Scriptlets injected for one document are bounded like the
/// selector cap: a list that ships hundreds of scriptlets for
/// one page is a mistake, and each injection is a realm turn.
pub const MAX_SCRIPTLETS: usize = 64;

/// Minimum time between list fetches: refresh at most once every
/// ~4 h (report §h: "at most once every ~4–6 h"). A refresh
/// inside the window is a no-op (`SkippedRecent`).
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

/// A list fetch that takes longer than this is abandoned; the
/// last-good copy stays in place.
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(60);

/// Largest list body accepted (EasyList is a few MB; 32 MiB is a
/// generous bound against a compromised/misbehaving list host
/// OOMing the browser).
pub const MAX_LIST_BYTES: usize = 32 * 1024 * 1024;

// ---------------------------------------------------------------------
// Type mask bits (one per ABP resource type option).
// ---------------------------------------------------------------------

const T_SCRIPT: u32 = 1 << 0;
const T_IMAGE: u32 = 1 << 1;
const T_STYLESHEET: u32 = 1 << 2;
const T_OBJECT: u32 = 1 << 3;
const T_SUBDOCUMENT: u32 = 1 << 4;
const T_XHR: u32 = 1 << 5;
const T_FONT: u32 = 1 << 6;
const T_MEDIA: u32 = 1 << 7;
const T_WEBSOCKET: u32 = 1 << 8;
const T_PING: u32 = 1 << 9;
const T_POPUP: u32 = 1 << 10;
const T_DOCUMENT: u32 = 1 << 11;
const T_OTHER: u32 = 1 << 12;
const T_ALL: u32 = (1 << 13) - 1;

/// Map a [`Destination`] to its ABP type bit. `Fetch` is
/// `xmlhttprequest` (covers `fetch()`); `Document` is `document`
/// (top-level navigations only — subdocument/iframe loads have no
/// `Destination` yet, so `$subdocument` rules never match a Pluto
/// request in this milestone). Stage 16 Phase 1, Rec 2: `Audio` /
/// `Video` are `media` and `WebSocket` is `websocket`, so `$media`
/// and `$websocket` rules finally match. Types with no
/// `Destination` (`object`, `ping`, `popup`) can only appear in a
/// rule's mask; a rule restricted to *only* those types never
/// matches.
fn destination_bit(destination: Destination) -> u32 {
    match destination {
        Destination::Document => T_DOCUMENT,
        Destination::Stylesheet => T_STYLESHEET,
        Destination::Script => T_SCRIPT,
        Destination::Image => T_IMAGE,
        Destination::Font => T_FONT,
        // Stage 16 Phase 3, Rec 12: a streaming fetch is a fetch
        // for blocker purposes (`$xmlhttprequest` rules match it).
        Destination::Fetch | Destination::Stream => T_XHR,
        Destination::Audio | Destination::Video => T_MEDIA,
        Destination::WebSocket => T_WEBSOCKET,
        Destination::Other => T_OTHER,
        // Stage 4: a frame navigation is a subdocument.
        Destination::Iframe => T_SUBDOCUMENT,
    }
}

/// One ABP type-option name → its bit. `xhr` is the alias for
/// `xmlhttprequest`; `3p` is the alias for `third-party`
/// (handled separately, not a type bit).
fn type_option_bit(name: &str) -> Option<u32> {
    Some(match name {
        "script" => T_SCRIPT,
        "image" => T_IMAGE,
        "stylesheet" => T_STYLESHEET,
        "object" => T_OBJECT,
        "subdocument" => T_SUBDOCUMENT,
        "xmlhttprequest" | "xhr" => T_XHR,
        "font" => T_FONT,
        "media" => T_MEDIA,
        "websocket" => T_WEBSOCKET,
        "ping" => T_PING,
        "popup" => T_POPUP,
        "document" => T_DOCUMENT,
        "other" => T_OTHER,
        _ => return None,
    })
}

/// Whether a token is a recognised `$option` name at all
/// (type, third-party, domain=, important, match-case,
/// redirect=). Used to decide whether a `$suffix` is really
/// an options list or just a `$` inside the pattern (e.g. a
/// query string).
fn is_known_option(token: &str) -> bool {
    let name = token.strip_prefix('~').unwrap_or(token);
    type_option_bit(name).is_some()
        || matches!(name, "third-party" | "3p" | "important" | "match-case")
        || name.starts_with("domain=")
        || name.starts_with("redirect=")
}

// ---------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------

/// Which list a rule came from. Serialised into the fetch
/// metadata file, so the names are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListSource {
    EasyList,
    EasyPrivacy,
    /// A user-supplied list (not fetched; loaded from disk or
    /// pasted in by the user). Round 1 loads it like any other
    /// list; the settings UI that manages it is later work.
    User,
}

impl ListSource {
    /// Display name, for log / terminal lines (M10 Rec 1).
    pub fn name(self) -> &'static str {
        match self {
            ListSource::EasyList => "EasyList",
            ListSource::EasyPrivacy => "EasyPrivacy",
            ListSource::User => "user filters",
        }
    }

    /// File name inside the profile dir.
    pub fn file_name(self) -> &'static str {
        match self {
            ListSource::EasyList => EASYLIST_FILE,
            ListSource::EasyPrivacy => EASYPRIVACY_FILE,
            ListSource::User => "user-filters.txt",
        }
    }

    /// Default fetch URL, if the list is fetched at all.
    pub fn url(self) -> Option<&'static str> {
        match self {
            ListSource::EasyList => Some(EASYLIST_URL),
            ListSource::EasyPrivacy => Some(EASYPRIVACY_URL),
            ListSource::User => None,
        }
    }
}

/// The rule that decided a block, for the "why was this blocked"
/// UI: the original rule text, where it came from, and whether it
/// is an exception / `$important` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedRule {
    /// The original rule line, trimmed.
    pub pattern: String,
    /// Which list the rule came from.
    pub source: ListSource,
    /// 1-based line number in that list.
    pub line: usize,
    /// `@@` exception rule.
    pub exception: bool,
    /// `$important` rule (overrides exceptions).
    pub important: bool,
    /// `$redirect=<name>` (Round 3, M10 Rec 10): instead of
    /// erroring, the fetch is answered with the named built-in
    /// redirect resource (see [`redirect_resource`]). `None`
    /// for an ordinary block.
    pub redirect: Option<String>,
}

/// Outcome of refreshing one list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshStatus {
    /// A new copy was fetched and compiled.
    Updated,
    /// The server answered 304 — the stored copy is current.
    NotModified,
    /// Inside [`REFRESH_INTERVAL`] of the last fetch; no request
    /// was made.
    SkippedRecent,
    /// The fetch failed (transport, HTTP status, oversize body,
    /// or timeout). The last-good copy stays in place.
    Failed,
}

/// One list's refresh outcome, with the failure reason (if any)
/// as a human-readable string.
#[derive(Debug, Clone)]
pub struct ListRefresh {
    pub source: ListSource,
    pub status: RefreshStatus,
    /// Set when `status == Failed`.
    pub reason: Option<String>,
}

/// Outcome of [`Blocker::refresh`], one entry per fetched list.
#[derive(Debug, Clone)]
pub struct RefreshOutcome {
    pub results: Vec<ListRefresh>,
}

impl RefreshOutcome {
    /// One line per list, for the terminal / log (M10 Rec 1):
    /// `EasyList: updated; EasyPrivacy: not modified`, with the
    /// failure reason when a list failed. No network is touched
    /// here — this only formats an outcome already produced.
    pub fn summary(&self) -> String {
        self.results
            .iter()
            .map(|r| {
                let status = match r.status {
                    RefreshStatus::Updated => "updated".to_string(),
                    RefreshStatus::NotModified => "not modified".to_string(),
                    RefreshStatus::SkippedRecent => "skipped (recent)".to_string(),
                    RefreshStatus::Failed => match &r.reason {
                        Some(reason) => format!("failed: {reason}"),
                        None => "failed".to_string(),
                    },
                };
                format!("{}: {status}", r.source.name())
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

// ---------------------------------------------------------------------
// Internal rule representation
// ---------------------------------------------------------------------

/// One token of a wildcard pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A literal character.
    Lit(char),
    /// `*`: any sequence of characters (including empty).
    Star,
    /// `^`: one separator character (anything that is not a
    /// letter, digit, `_`, `-`, `.`, `%`) — or end of string.
    Sep,
    /// A trailing `?` in a plain pattern: the query-string
    /// boundary. It matches a literal `?` or end of string, so
    /// `/ad.css?` means the `ad.css` file with or without a
    /// query string — but not `ad.cssx`, and not `ad.css` as
    /// part of a longer filename (the leading `/` is still a
    /// literal that must match). Only a `?` in last position
    /// becomes this token; a mid-pattern `?` is a literal
    /// ([`Token::Lit`]).
    QueryEnd,
}

/// How a rule's pattern matches a URL.
#[derive(Debug)]
enum PatternKind {
    /// `||domain^`: the request host is the domain or a
    /// subdomain of it. Indexed in a hash set (see
    /// [`Blocker::domain_index`]).
    Domain { domain: String },
    /// `||domain<rest>`: domain-anchored, with a wildcard tail
    /// matched against the URL remainder after the domain.
    DomainPrefix { domain: String, rest: Vec<Token> },
    /// Any other pattern: optional start/end anchors plus
    /// wildcard tokens, matched against the full URL. Implicit
    /// `*` at both ends unless anchored (bare patterns are
    /// substring matches).
    Generic { tokens: Vec<Token> },
    /// `/regex/` rule, compiled once at list load.
    Regex(regex::Regex),
}

/// A page-domain restriction from `$domain=`: the rule applies
/// only on pages whose host matches (suffix match, so a
/// restriction on `example.com` also covers
/// `sub.example.com`), unless `negated`.
#[derive(Debug, Clone)]
struct DomainRestriction {
    domain: String,
    negated: bool,
}

/// One compiled network rule.
#[derive(Debug)]
struct Rule {
    kind: PatternKind,
    /// ABP type mask, or `None` when the rule has no type
    /// options (applies to every destination).
    types: Option<u32>,
    /// `Some(true)` = `$third-party` only, `Some(false)` =
    /// `$~third-party` (first-party only), `None` = either.
    third_party: Option<bool>,
    /// `$domain=` restrictions (empty = unrestricted).
    domains: Vec<DomainRestriction>,
    /// `$match-case`: match case-sensitively. Default (absent)
    /// is case-insensitive.
    match_case: bool,
    /// The public "why was this blocked" record — including
    /// `$redirect=<name>` (Round 3), which rides `info`
    /// because the fetch gate reads the winning rule's record.
    info: MatchedRule,
}

/// One parsed scriptlet rule (Round 3, M10 Rec 10):
/// `[domains]##+js(name, args…)` injects the named scriptlet —
/// a browser-trusted JS snippet from the built-in library in
/// `pluto-js` — into the page at document start, before any
/// page script runs. `[domains]#@#+js(…)` is the exception: it
/// cancels an injection with the same name and arguments on the
/// same document. Unknown scriptlet names are never injected
/// (the library is a closed set; a list naming a scriptlet
/// Pluto does not ship is ignored, not executed).
#[derive(Debug, Clone)]
struct ScriptletRule {
    /// Which list the rule came from (a reload replaces only
    /// that source's rules).
    source: ListSource,
    /// Positive domains (lowercased), as in [`CosmeticRule`].
    domains: Vec<String>,
    /// `~`-prefixed domains (lowercased): a match vetoes.
    excluded: Vec<String>,
    /// The library name (`abort-on-property-read`, …).
    name: String,
    /// Arguments, quotes stripped (`"a b"` → `a b`).
    args: Vec<String>,
    /// `#@#+js(…)` exception rule (un-inject).
    exception: bool,
}

/// Which ancestor a procedural `:upward()` hides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upward {
    /// Hide the Nth ancestor (1 = the parent).
    Ancestors(usize),
    /// Hide the nearest ancestor matching this selector.
    Matching(String),
}

/// One parsed procedural cosmetic rule (Round 3):
/// `[domains]#?#selector` hides like `##`; a trailing
/// `:remove()` hides too — the visual equivalent (the node
/// stays in the DOM; the renderer documents the difference);
/// a trailing `:upward(n)` / `:upward(selector)` hides the
/// ancestor instead. Other procedural operators
/// (`:matches-css(`, `:xpath(`, `:contains(`, `:has-text(`,
/// `:matches-attr(`, `:min-text-length(`, `:nth-ancestor(`,
/// `:if(`, `:if-not(`, `:watch-attr(`) are NOT stored: rules
/// that need them stay ignored, exactly as Round 2 ignored
/// all of `#?#`.
#[derive(Debug, Clone)]
struct ProceduralRule {
    source: ListSource,
    domains: Vec<String>,
    excluded: Vec<String>,
    /// The base selector text (without the trailing operator).
    selector: String,
    /// `:upward(…)` target, if any. A trailing `:remove()`
    /// needs no field: it maps to the same `Hide` action as a
    /// plain `#?#` rule (see [`CosmeticAction::Hide`]).
    upward: Option<Upward>,
    /// `#@#?#…` exception rule.
    exception: bool,
}

/// One parsed `:style(` rule (Round 3):
/// `[domains]##selector:style(declarations)` applies the
/// declarations to every element the selector matches, at
/// style time, above the author cascade (the same synthetic
/// cascade key as the hide rule, one step below a DevTools
/// override). `!important` on a declaration is stripped —
/// the application key is already important.
#[derive(Debug, Clone)]
struct StyleRule {
    source: ListSource,
    domains: Vec<String>,
    excluded: Vec<String>,
    /// The selector text (before `:style(`).
    selector: String,
    /// `(property, value)` pairs, in rule order.
    declarations: Vec<(String, String)>,
    /// `#@#selector:style(…)` exception rule.
    exception: bool,
}

/// What `parse_cosmetic` found on one list line (Round 3
/// extends Round 2's single hide kind).
enum CosmeticParsed {
    Hide(CosmeticRule),
    Scriptlet(ScriptletRule),
    Procedural(ProceduralRule),
    Style(StyleRule),
}

/// One scriptlet injection for a document: the library name
/// and its arguments, in list order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scriptlet {
    /// The library name (`abort-on-property-read`, …).
    pub name: String,
    /// Arguments, quotes stripped.
    pub args: Vec<String>,
}

/// One cosmetic action for a document (Round 3): what the
/// renderer does with elements a rule's selector matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CosmeticAction {
    /// Hide the matched elements (`##`, `#?#`, `#?#…:remove()`).
    Hide { selector: String },
    /// Hide an ancestor of each matched element (`:upward()`).
    HideAncestor { selector: String, upward: Upward },
    /// Apply these declarations to each matched element
    /// (`:style(`).
    Style {
        selector: String,
        declarations: Vec<(String, String)>,
    },
}

/// The procedural operators this slice does NOT implement:
/// a `#?#` base selector containing one stays ignored.
const UNSUPPORTED_PROCEDURAL_OPS: &[&str] = &[
    ":matches-css(",
    ":xpath(",
    ":contains(",
    ":has-text(",
    ":matches-attr(",
    ":min-text-length(",
    ":nth-ancestor(",
    ":if(",
    ":if-not(",
    ":watch-attr(",
    ":style(",
];

/// Parse a cosmetic domain list (`example.com,~excluded.org`):
/// every comma-separated entry is empty or `[~]name` with only
/// letters, digits, `-` and `.`. Returns `None` when any entry
/// is not a domain — the line is not a cosmetic rule at all.
fn parse_domain_list(text: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut domains = Vec::new();
    let mut excluded = Vec::new();
    for entry in text.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (name, negated) = match entry.strip_prefix('~') {
            Some(rest) => (rest, true),
            None => (entry, false),
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        {
            return None;
        }
        if negated {
            excluded.push(name.to_lowercase());
        } else {
            domains.push(name.to_lowercase());
        }
    }
    Some((domains, excluded))
}

/// Split on `sep` at paren/bracket/brace depth 0, respecting
/// single/double quotes and backslash escapes — for `+js(`
/// argument lists and `:style(` declaration lists, where a
/// bare split would cut inside a string or a nested call.
fn split_top_level(text: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut cur = String::new();
    for c in text.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_single || in_double => {
                cur.push(c);
                escaped = true;
            }
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(c);
            }
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(c);
            }
            '(' | '[' | '{' if !in_single && !in_double => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' if !in_single && !in_double => {
                depth -= 1;
                cur.push(c);
            }
            _ if c == sep && depth == 0 && !in_single && !in_double => {
                out.push(cur);
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Index of the `)` matching the `(` at `open`, quote- and
/// escape-aware. `None` when the parens never balance.
fn find_matching_close(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_single || in_double => escaped = true,
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'(' if !in_single && !in_double => depth += 1,
            b')' if !in_single && !in_double => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Strip one pair of matching surrounding quotes (`'…'` or
/// `"…"`), if present — `+js(` arguments arrive quoted in the
/// lists.
fn strip_quotes(arg: &str) -> String {
    let arg = arg.trim();
    if arg.len() >= 2 {
        let (first, last) = (arg.chars().next(), arg.chars().last());
        if (first == Some('\'') && last == Some('\''))
            || (first == Some('"') && last == Some('"'))
        {
            return arg[1..arg.len() - 1].to_string();
        }
    }
    arg.to_string()
}

/// Parse a scriptlet body (`+js(name, args…)`): the first
/// top-level comma separates the library name from its
/// arguments. `None` when the parens never balance or the
/// name is empty.
fn parse_scriptlet(
    source: ListSource,
    domains_text: &str,
    body: &str,
    exception: bool,
) -> Option<ScriptletRule> {
    let open = body.find("+js(")? + 3;
    let close = find_matching_close(body, open)?;
    let inner = &body[open + 1..close];
    let mut parts = split_top_level(inner, ',');
    if parts.is_empty() {
        return None;
    }
    let name = parts.remove(0).trim().to_string();
    if name.is_empty() {
        return None;
    }
    let args = parts
        .iter()
        .map(|a| strip_quotes(a))
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>();
    let (domains, excluded) = parse_domain_list(domains_text)?;
    Some(ScriptletRule {
        source,
        domains,
        excluded,
        name,
        args,
        exception,
    })
}

/// Parse a procedural body (the text after `#?#`): an optional
/// trailing `:remove()` or `:upward(…)` operator, then the
/// base selector. `None` when the base is empty or needs a
/// procedural operator this slice does not implement.
fn parse_procedural(
    source: ListSource,
    domains_text: &str,
    body: &str,
    exception: bool,
) -> Option<ProceduralRule> {
    let body = body.trim();
    let (base, upward) = if let Some(stripped) = body.strip_suffix(":remove()") {
        (stripped.trim(), None)
    } else if let Some(up_pos) = body.rfind(":upward(") {
        let open = up_pos + ":upward".len();
        let close = find_matching_close(body, open)?;
        if close != body.len() - 1 {
            // `:upward(` is not the trailing operator — the
            // rest is not a shape this slice understands.
            return None;
        }
        let arg = body[open + 1..close].trim();
        let upward = if let Ok(n) = arg.parse::<usize>() {
            Upward::Ancestors(n)
        } else if !arg.is_empty() {
            Upward::Matching(arg.to_string())
        } else {
            return None;
        };
        (body[..up_pos].trim(), Some(upward))
    } else {
        (body, None)
    };
    if base.is_empty()
        || UNSUPPORTED_PROCEDURAL_OPS
            .iter()
            .any(|op| base.contains(op))
    {
        return None;
    }
    let (domains, excluded) = parse_domain_list(domains_text)?;
    Some(ProceduralRule {
        source,
        domains,
        excluded,
        selector: base.to_string(),
        upward,
        exception,
    })
}

/// Parse a `:style(` body (`selector:style(declarations)`):
/// the selector is everything before the first `:style(`,
/// the declarations are inside its matching paren. `None`
/// when either side is empty or the parens never balance.
/// A malformed declaration (no `:`, empty name or value, a
/// non-`[a-z-]` name) is dropped and the rest still apply —
/// ABP leniency: one typo in a list must not kill the rule.
fn parse_style_rule(
    source: ListSource,
    domains_text: &str,
    body: &str,
    exception: bool,
) -> Option<StyleRule> {
    let style_pos = body.find(":style(")?;
    let selector = body[..style_pos].trim();
    if selector.is_empty() {
        return None;
    }
    let open = style_pos + ":style".len();
    let close = find_matching_close(body, open)?;
    if !body[close + 1..].trim().is_empty() {
        return None;
    }
    let decls_text = &body[open + 1..close];
    let mut declarations = Vec::new();
    for decl in split_top_level(decls_text, ';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim().to_lowercase();
        let mut value = value.trim().to_string();
        // `!important` is stripped: the application key is
        // already important (see the layout side).
        if let Some(stripped) = value
            .to_lowercase()
            .strip_suffix("!important")
            .map(|s| s.trim().to_string())
        {
            value = stripped;
        }
        if prop.is_empty()
            || value.is_empty()
            || !prop
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-')
        {
            continue;
        }
        declarations.push((prop, value));
    }
    if declarations.is_empty() {
        return None;
    }
    let (domains, excluded) = parse_domain_list(domains_text)?;
    Some(StyleRule {
        source,
        domains,
        excluded,
        selector: selector.to_string(),
        declarations,
        exception,
    })
}

/// One parsed cosmetic (element-hiding) rule (Round 2, M10 Rec 9):
/// `[domains]##selector` hides, `[domains]#@#selector` unhides
/// (an exception — it cancels a hide rule with the same selector
/// text on the same document). Procedural (`#?#`), scriptlet
/// (`##+js`), and `:style(` rules live in their own structs
/// ([`ProceduralRule`], [`ScriptletRule`], [`StyleRule`]) —
/// see [`parse_cosmetic`].
#[derive(Debug, Clone)]
struct CosmeticRule {
    /// Which list the rule came from (a reload replaces only
    /// that source's rules, cosmetic included).
    source: ListSource,
    /// Positive domains (lowercased): the rule applies on the
    /// domain or any subdomain. Empty = the rule is generic (or
    /// exclusion-only — see `excluded`).
    domains: Vec<String>,
    /// `~`-prefixed domains (lowercased): a match vetoes the
    /// rule even when a positive domain matched (or when there
    /// are no positive domains at all).
    excluded: Vec<String>,
    /// The CSS selector text to hide. Parsed by the caller with
    /// the stylesheet's selector parser; an unparseable selector
    /// (a `:style(` rule the blocker could not tell apart, a
    /// pseudo-element, …) parses to nothing and never matches.
    selector: String,
    /// `#@#` exception rule (unhide).
    exception: bool,
}

/// Parse one list line as a cosmetic rule, if it is one.
/// Returns `None` for non-cosmetic lines. Round 2 hide rules
/// (`##` / `#@#`) parse to [`CosmeticParsed::Hide`]; Round 3
/// adds scriptlets (`##+js`, `#@#+js`), procedural rules
/// (`#?#`, `#@#?#`), and `:style(` rules.
///
/// The domain list must look like domains: every comma-separated
/// entry is empty or `[~]name` with only letters, digits, `-`
/// and `.`. A `##` inside anything else (a network pattern with
/// a fragment, `||example.com/page##section`) is NOT a cosmetic
/// rule — it falls through and is skipped as a network line, as
/// Round 1 did, instead of hiding every `<section>` on the web.
fn parse_cosmetic(source: ListSource, line: &str) -> Option<CosmeticParsed> {
    // The earliest of the three cosmetic markers wins; `#@#`
    // and `#?#` do not contain `##`, so the three searches do
    // not overlap.
    let (pos, marker, exception) = [
        (line.find("##"), "##", false),
        (line.find("#@#"), "#@#", true),
        (line.find("#?#"), "#?#", false),
    ]
    .into_iter()
    .filter_map(|(pos, marker, exception)| pos.map(|p| (p, marker, exception)))
    .min_by_key(|(pos, _, _)| *pos)?;
    // Procedural rules (`#?#`, and `#@#?#` — an exception
    // marker in front of a procedural body) are Round 3.
    let body = line[pos + marker.len()..].trim();
    let proc_body = body.strip_prefix("?#").unwrap_or(body);
    if marker == "#?#" || body.starts_with("?#") {
        return parse_procedural(source, &line[..pos], proc_body, exception)
            .map(CosmeticParsed::Procedural);
    }
    let domains_text = &line[..pos];
    let selector = body;
    // Scriptlets (`##+js(...)`, `#@#+js(...)`) are Round 3,
    // not hiding.
    if selector.starts_with("+js(") {
        return parse_scriptlet(source, domains_text, selector, exception)
            .map(CosmeticParsed::Scriptlet);
    }
    // Style-injection rules (`##selector:style(...)`) are
    // Round 3, not hiding.
    if selector.contains(":style(") {
        return parse_style_rule(source, domains_text, selector, exception)
            .map(CosmeticParsed::Style);
    }
    if selector.is_empty() {
        return None;
    }
    let (domains, excluded) = parse_domain_list(domains_text)?;
    Some(CosmeticParsed::Hide(CosmeticRule {
        source,
        domains,
        excluded,
        selector: selector.to_string(),
        exception,
    }))
}

/// Does a cosmetic rule with these domains apply to a
/// document on `host` (already lowercased)? A negated domain
/// matching the host vetoes the rule; with no positive domains
/// the rule applies everywhere the veto does not reach
/// (generic, or exclusion-only); otherwise one positive domain
/// must match (the host itself or a subdomain). Shared by all
/// four cosmetic rule kinds — they all carry the same
/// `domains` / `excluded` shape.
fn cosmetic_rule_applies(domains: &[String], excluded: &[String], host: &str) -> bool {
    if excluded
        .iter()
        .any(|d| host_domain_offset(host, d).is_some())
    {
        return false;
    }
    if domains.is_empty() {
        return true;
    }
    domains
        .iter()
        .any(|d| host_domain_offset(host, d).is_some())
}

/// Which precedence class a matching rule falls in
/// (`$important` block > `@@` exception > ordinary block).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchClass {
    ImportantBlock,
    Block,
    Exception,
}

/// Per-list fetch metadata, persisted to
/// [`BLOCKER_META_FILE`] so conditional requests survive a
/// restart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ListMeta {
    etag: Option<String>,
    last_modified: Option<String>,
    /// Seconds since the Unix epoch of the last fetch attempt
    /// that reached the server (200 or 304).
    fetched_at_secs: Option<u64>,
}

// ---------------------------------------------------------------------
// Blocker
// ---------------------------------------------------------------------

/// An EasyList-compatible network-rule blocker (Round 1).
///
/// Matching is pure and offline: [`Blocker::is_blocked`] reads
/// only the compiled in-memory rules. Lists are loaded from
/// disk ([`Blocker::load_from_dir`]) or from text
/// ([`Blocker::load_list`], the test seam), and refreshed over
/// HTTPS ([`Blocker::refresh`]). A missing/empty list means
/// "allow everything" — the blocker never fails closed on a
/// missing list, it just has nothing to match.
#[derive(Debug, Default)]
pub struct Blocker {
    /// All compiled rules, in load order.
    rules: Vec<Rule>,
    /// `||domain^` rules, keyed by their domain. Lookup walks
    /// the request host's label suffixes (`a.b.c.com`,
    /// `b.c.com`, `c.com`), so each suffix probe is O(1) and
    /// subdomains match without scanning the rule list.
    domain_index: HashMap<String, Vec<usize>>,
    /// Generic (substring/wildcard) and domain-prefixed rules,
    /// in load order.
    generic: Vec<usize>,
    /// Compiled regex rules, in load order (capped at
    /// [`MAX_REGEX_RULES`] across all lists).
    regexes: Vec<usize>,
    /// Exception rules carrying the `$document` type: a match
    /// against the top-level site disables blocking for the
    /// whole page.
    document_exceptions: Vec<usize>,
    /// Parsed cosmetic (element-hiding) rules (Round 2, M10
    /// Rec 9), in load order. Matched per document, not per
    /// request — see [`Blocker::cosmetic_hide_selectors`].
    cosmetic_rules: Vec<CosmeticRule>,
    /// Parsed scriptlet rules (Round 3, M10 Rec 10), in load
    /// order — see [`Blocker::scriptlets_for`].
    scriptlet_rules: Vec<ScriptletRule>,
    /// Parsed procedural cosmetic rules (Round 3), in load
    /// order — see [`Blocker::cosmetic_actions`].
    procedural_rules: Vec<ProceduralRule>,
    /// Parsed `:style(` rules (Round 3), in load order — see
    /// [`Blocker::cosmetic_actions`].
    style_rules: Vec<StyleRule>,
    /// Fetch metadata per list.
    meta: HashMap<ListSource, ListMeta>,
    /// Regex rules ignored because the [`MAX_REGEX_RULES`] cap
    /// was already reached, per list (so a reload does not
    /// double-count). See [`Blocker::regex_skipped`].
    regex_skipped_by_source: HashMap<ListSource, usize>,
}

impl Blocker {
    /// An empty blocker: no lists loaded, everything allowed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load the persisted lists (and fetch metadata) from a
    /// profile dir. Missing or unreadable files are skipped —
    /// the blocker just starts empty for that list.
    pub fn load_from_dir(dir: &Path) -> Self {
        let mut blocker = Self::new();
        if let Ok(text) = std::fs::read_to_string(dir.join(BLOCKER_META_FILE)) {
            blocker.meta = serde_json::from_str(&text).unwrap_or_default();
        }
        for source in [ListSource::EasyList, ListSource::EasyPrivacy, ListSource::User] {
            if let Ok(text) = std::fs::read_to_string(dir.join(source.file_name())) {
                blocker.load_list(source, &text);
            }
        }
        blocker
    }

    /// Flip the per-site blocking toggle for `host` (Round 3,
    /// M10 Rec 10): appends `@@||host^$document` to the user
    /// list file in `dir` to disable blocking for the site, or
    /// removes that line to re-enable it, then reloads the user
    /// list in place so the toggle applies to the next
    /// navigation (network, cosmetic, and scriptlets all honour
    /// the `$document` exception). Returns `Ok(true)` when
    /// blocking is now DISABLED for the host. The host is
    /// normalised (scheme/path stripped, lowercased), so a full
    /// page URL toggles its site; an empty host after
    /// normalisation is an `InvalidInput` error, never a
    /// garbage rule. The line is matched exactly — a
    /// hand-edited user list carrying the same rule toggles off
    /// the same way. A missing user file is created.
    pub fn toggle_site(&mut self, dir: &Path, host: &str) -> std::io::Result<bool> {
        let host = normalize_site_host(host);
        if host.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "no site host to toggle",
            ));
        }
        let line = format!("@@||{host}^$document");
        let path = dir.join(ListSource::User.file_name());
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<&str> = text.lines().collect();
        let disabled = if lines.iter().any(|l| l.trim() == line) {
            lines.retain(|l| l.trim() != line);
            false
        } else {
            lines.push(&line);
            true
        };
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        std::fs::create_dir_all(dir)?;
        std::fs::write(&path, &out)?;
        self.load_list(ListSource::User, &out);
        Ok(disabled)
    }

    /// Parse `text` as a filter list and REPLACE that source's
    /// rules with the result. The matching core's test seam, and
    /// what [`Blocker::refresh`] calls after a successful fetch.
    /// A malformed line is skipped, never fatal.
    pub fn load_list(&mut self, source: ListSource, text: &str) {
        self.rules.retain(|r| r.info.source != source);
        self.cosmetic_rules.retain(|r| r.source != source);
        self.scriptlet_rules.retain(|r| r.source != source);
        self.procedural_rules.retain(|r| r.source != source);
        self.style_rules.retain(|r| r.source != source);
        // The cap counts regex rules across ALL lists, so start
        // from the ones still compiled after this source's old
        // rules were dropped.
        let mut regex_count = self
            .rules
            .iter()
            .filter(|r| matches!(r.kind, PatternKind::Regex(_)))
            .count();
        let mut skipped_here = 0usize;
        for (idx, line) in text.lines().enumerate() {
            match parse_rule(source, idx + 1, line, regex_count) {
                ParseOutcome::Rule(rule) => {
                    if matches!(rule.kind, PatternKind::Regex(_)) {
                        regex_count += 1;
                    }
                    self.rules.push(rule);
                }
                ParseOutcome::Cosmetic(rule) => {
                    self.cosmetic_rules.push(rule);
                }
                ParseOutcome::Scriptlet(rule) => {
                    self.scriptlet_rules.push(rule);
                }
                ParseOutcome::Procedural(rule) => {
                    self.procedural_rules.push(rule);
                }
                ParseOutcome::Style(rule) => {
                    self.style_rules.push(rule);
                }
                ParseOutcome::RegexCapped => {
                    skipped_here += 1;
                }
                ParseOutcome::Skip => {}
            }
        }
        if skipped_here > 0 {
            eprintln!(
                "[pluto] blocker: {n} regex rules from {source:?} ignored \
                 (cap {cap} reached); regex rules are the slowest match class",
                n = skipped_here,
                cap = MAX_REGEX_RULES,
            );
        }
        self.regex_skipped_by_source.insert(source, skipped_here);
        self.rebuild_indexes();
    }

    /// Total compiled rules across all lists.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Compiled rules from one list.
    pub fn rule_count_for(&self, source: ListSource) -> usize {
        self.rules.iter().filter(|r| r.info.source == source).count()
    }

    /// Parsed cosmetic (element-hiding) rules currently loaded,
    /// across all lists (Round 2, M10 Rec 9).
    pub fn cosmetic_rule_count(&self) -> usize {
        self.cosmetic_rules.len()
    }

    /// Parsed scriptlet rules currently loaded, across all
    /// lists (Round 3, M10 Rec 10).
    pub fn scriptlet_rule_count(&self) -> usize {
        self.scriptlet_rules.len()
    }

    /// Parsed procedural cosmetic rules currently loaded,
    /// across all lists (Round 3).
    pub fn procedural_rule_count(&self) -> usize {
        self.procedural_rules.len()
    }

    /// Parsed `:style(` rules currently loaded, across all
    /// lists (Round 3).
    pub fn style_rule_count(&self) -> usize {
        self.style_rules.len()
    }

    /// True when no list is loaded (or all loaded lists were
    /// empty): everything is allowed.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Regex rules ignored because the [`MAX_REGEX_RULES`] cap
    /// was reached (across all lists currently loaded).
    pub fn regex_skipped(&self) -> usize {
        self.regex_skipped_by_source.values().sum()
    }

    /// When this list was last fetched from the network (200 or
    /// 304), if ever. `None` means never fetched (or loaded
    /// from disk without metadata).
    pub fn last_refresh(&self, source: ListSource) -> Option<SystemTime> {
        self.meta
            .get(&source)?
            .fetched_at_secs
            .map(|s| UNIX_EPOCH + Duration::from_secs(s))
    }

    /// Rebuild the match indexes after the rule set changed.
    fn rebuild_indexes(&mut self) {
        self.domain_index.clear();
        self.generic.clear();
        self.regexes.clear();
        self.document_exceptions.clear();
        for (idx, rule) in self.rules.iter().enumerate() {
            match &rule.kind {
                PatternKind::Domain { domain } => {
                    self.domain_index.entry(domain.clone()).or_default().push(idx);
                }
                PatternKind::DomainPrefix { .. } | PatternKind::Generic { .. } => {
                    self.generic.push(idx);
                }
                PatternKind::Regex(_) => self.regexes.push(idx),
            }
            if rule.info.exception
                && rule.types.is_some_and(|t| t & T_DOCUMENT != 0)
            {
                self.document_exceptions.push(idx);
            }
        }
    }

    /// True when a `$document` exception matches this page: the
    /// page is excepted from blocking — network AND cosmetic —
    /// for its whole lifetime. The same short-circuit the network
    /// rules use ([`Blocker::is_blocked`]), exposed so the
    /// cosmetic path can honour it without re-matching requests.
    pub fn is_document_disabled(&self, document_url: &str) -> bool {
        let Some(host) = url_host(document_url) else {
            return false;
        };
        self.page_has_document_exception(document_url, &host)
    }

    /// Scriptlets to inject for one document (Round 3, M10
    /// Rec 10): the `##+js` rules that apply to
    /// `document_url`'s host, in list order, deduplicated,
    /// capped at [`MAX_SCRIPTLETS`]. A `#@#+js` exception
    /// cancels an injection with the same name and arguments
    /// on the same document. A `$document` exception disables
    /// injection for the page entirely. An unparseable document
    /// URL (no host) yields nothing. The caller resolves each
    /// name against the built-in scriptlet library — an unknown
    /// name is skipped there, never executed.
    pub fn scriptlets_for(&self, document_url: &str) -> Vec<Scriptlet> {
        if self.is_document_disabled(document_url) {
            return Vec::new();
        }
        let Some(host) = url_host(document_url) else {
            return Vec::new();
        };
        let mut exceptions: HashSet<(&str, &[String])> = HashSet::new();
        let mut out: Vec<Scriptlet> = Vec::new();
        let mut seen: HashSet<(&str, &[String])> = HashSet::new();
        for rule in &self.scriptlet_rules {
            if !cosmetic_rule_applies(&rule.domains, &rule.excluded, &host) {
                continue;
            }
            let key = (rule.name.as_str(), rule.args.as_slice());
            if rule.exception {
                exceptions.insert(key);
            } else if !exceptions.contains(&key) && seen.insert(key) {
                out.push(Scriptlet {
                    name: rule.name.clone(),
                    args: rule.args.clone(),
                });
                if out.len() >= MAX_SCRIPTLETS {
                    break;
                }
            }
        }
        // An exception listed AFTER its injection still cancels
        // it (lists do not guarantee exception order).
        if !exceptions.is_empty() {
            out.retain(|s| !exceptions.contains(&(s.name.as_str(), s.args.as_slice())));
        }
        out
    }

    /// Cosmetic actions for one document (Rounds 2–3): the
    /// hide / hide-ancestor / style actions that apply to
    /// `document_url`'s host. Order is domain-anchored rules
    /// first (in load order), generic rules last, deduplicated,
    /// and capped at [`MAX_COSMETIC_SELECTORS`] — the cap bounds
    /// the same matching cost as Round 2's selector cap, shared
    /// across all three action kinds.
    ///
    /// A `#@#` exception cancels an action whose selector text
    /// it matches (for a `:style(` action, either the bare
    /// selector or the full `selector:style(…)` text). A
    /// `$document` exception disables cosmetic filtering for
    /// the page entirely. An unparseable document URL (no host)
    /// yields no actions.
    pub fn cosmetic_actions(&self, document_url: &str) -> Vec<CosmeticAction> {
        if self.is_document_disabled(document_url) {
            return Vec::new();
        }
        let Some(host) = url_host(document_url) else {
            return Vec::new();
        };
        // (action, dedupe key)
        let mut anchored: Vec<(CosmeticAction, String)> = Vec::new();
        let mut generic: Vec<(CosmeticAction, String)> = Vec::new();
        let mut exceptions: HashSet<String> = HashSet::new();
        let push = |list: &mut Vec<(CosmeticAction, String)>,
                       action: CosmeticAction,
                       key: String| {
            list.push((action, key));
        };
        for rule in &self.cosmetic_rules {
            if !cosmetic_rule_applies(&rule.domains, &rule.excluded, &host) {
                continue;
            }
            if rule.exception {
                exceptions.insert(rule.selector.clone());
            } else if rule.domains.is_empty() && rule.excluded.is_empty() {
                let key = format!("hide:{}", rule.selector);
                push(&mut generic, CosmeticAction::Hide {
                    selector: rule.selector.clone(),
                }, key);
            } else {
                let key = format!("hide:{}", rule.selector);
                push(&mut anchored, CosmeticAction::Hide {
                    selector: rule.selector.clone(),
                }, key);
            }
        }
        for rule in &self.procedural_rules {
            if !cosmetic_rule_applies(&rule.domains, &rule.excluded, &host) {
                continue;
            }
            if rule.exception {
                exceptions.insert(rule.selector.clone());
                continue;
            }
            let (action, key) = match &rule.upward {
                Some(upward) => (
                    CosmeticAction::HideAncestor {
                        selector: rule.selector.clone(),
                        upward: upward.clone(),
                    },
                    format!("upward:{}:{:?}", rule.selector, upward),
                ),
                None => (
                    CosmeticAction::Hide {
                        selector: rule.selector.clone(),
                    },
                    format!("hide:{}", rule.selector),
                ),
            };
            if rule.domains.is_empty() && rule.excluded.is_empty() {
                push(&mut generic, action, key);
            } else {
                push(&mut anchored, action, key);
            }
        }
        for rule in &self.style_rules {
            if !cosmetic_rule_applies(&rule.domains, &rule.excluded, &host) {
                continue;
            }
            if rule.exception {
                exceptions.insert(rule.selector.clone());
                exceptions.insert(format!(
                    "{}:style({})",
                    rule.selector,
                    rule.declarations
                        .iter()
                        .map(|(p, v)| format!("{p}: {v}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
                continue;
            }
            let key = format!(
                "style:{}:{:?}",
                rule.selector, rule.declarations
            );
            let action = CosmeticAction::Style {
                selector: rule.selector.clone(),
                declarations: rule.declarations.clone(),
            };
            if rule.domains.is_empty() && rule.excluded.is_empty() {
                push(&mut generic, action, key);
            } else {
                push(&mut anchored, action, key);
            }
        }
        let mut out: Vec<CosmeticAction> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (action, key) in anchored.into_iter().chain(generic) {
            let cancelled = match &action {
                CosmeticAction::Hide { selector }
                | CosmeticAction::HideAncestor { selector, .. } => {
                    exceptions.contains(selector)
                }
                CosmeticAction::Style {
                    selector,
                    declarations,
                } => {
                    exceptions.contains(selector)
                        || exceptions.contains(&format!(
                            "{}:style({})",
                            selector,
                            declarations
                                .iter()
                                .map(|(p, v)| format!("{p}: {v}"))
                                .collect::<Vec<_>>()
                                .join("; ")
                        ))
                }
            };
            if cancelled || !seen.insert(key) {
                continue;
            }
            out.push(action);
            if out.len() >= MAX_COSMETIC_SELECTORS {
                break;
            }
        }
        out
    }

    /// Hide selectors for one document (Round 2, M10 Rec 9):
    /// the `Hide` actions from [`Blocker::cosmetic_actions`],
    /// as CSS selector strings. Kept for the Round 2 callers
    /// and tests; new code should use `cosmetic_actions`.
    pub fn cosmetic_hide_selectors(&self, document_url: &str) -> Vec<String> {
        self.cosmetic_actions(document_url)
            .into_iter()
            .filter_map(|a| match a {
                CosmeticAction::Hide { selector } => Some(selector),
                _ => None,
            })
            .collect()
    }

    /// The matching core: is this request blocked, and by which
    /// rule? Pure and offline — reads only the compiled rules.
    ///
    /// * `url` — the request URL.
    /// * `destination` — the resource type ([`Destination`]).
    /// * `top_level_site` — the page URL (document URL / origin
    ///   string). Drives `$third-party` and `$domain=`; a
    ///   `$document` exception matching it disables blocking for
    ///   the whole page.
    ///
    /// Returns the rule that blocked the request, or `None`
    /// when the request is allowed. Precedence: an `$important`
    /// blocking rule beats any exception; an `@@` exception beats
    /// an ordinary blocking rule; a `$document` exception on the
    /// page beats an ordinary blocking rule but not an
    /// `$important` one.
    pub fn is_blocked(
        &self,
        url: &str,
        destination: Destination,
        top_level_site: &str,
    ) -> Option<&MatchedRule> {
        if self.rules.is_empty() {
            return None;
        }
        let host = url_host(url)?;
        let page_host = url_host(top_level_site).unwrap_or_default();
        let third_party = is_third_party(&host, &page_host);
        let dest_bit = destination_bit(destination);

        // The request URL in both cases, for `$match-case` rules
        // (default matching is case-insensitive).
        let url_lower = url.to_lowercase();
        let host_path = strip_scheme(url);
        let host_path_lower = host_path.to_lowercase();

        // Scan in specificity order (domain-hash, then generic,
        // then regex), recording the first match of each
        // precedence class. The scan cannot return early: an
        // exception later in the list still beats an ordinary
        // block found earlier.
        let mut important_block: Option<&Rule> = None;
        let mut block: Option<&Rule> = None;
        let mut exception: Option<&Rule> = None;

        // Classify one rule against this request (or `None`
        // when it does not match), then file the first match of
        // each precedence class. Expanded inline by the macro
        // below (a closure cannot hold the matched `&Rule` past
        // its own call — E0521).
        #[allow(clippy::too_many_arguments)]
        fn classify<'r>(
            rule: &'r Rule,
            url_lower: &str,
            url: &str,
            host_path_lower: &str,
            host_path: &str,
            host: &str,
            dest_bit: u32,
            third_party: bool,
            page_host: &str,
        ) -> Option<(MatchClass, &'r Rule)> {
            if !rule_applies(rule, dest_bit, third_party, page_host) {
                return None;
            }
            if !rule_pattern_matches(rule, url_lower, url, host_path_lower, host_path, host) {
                return None;
            }
            let class = if rule.info.important && !rule.info.exception {
                MatchClass::ImportantBlock
            } else if rule.info.exception {
                MatchClass::Exception
            } else {
                MatchClass::Block
            };
            Some((class, rule))
        }

        macro_rules! consider {
            ($idx:expr) => {
                if let Some((class, rule)) = classify(
                    &self.rules[$idx],
                    &url_lower,
                    url,
                    &host_path_lower,
                    host_path,
                    &host,
                    dest_bit,
                    third_party,
                    &page_host,
                ) {
                    match class {
                        MatchClass::ImportantBlock => {
                            if important_block.is_none() {
                                important_block = Some(rule);
                            }
                        }
                        MatchClass::Exception => {
                            if exception.is_none() {
                                exception = Some(rule);
                            }
                        }
                        MatchClass::Block => {
                            if block.is_none() {
                                block = Some(rule);
                            }
                        }
                    }
                }
            };
        }

        // Domain-hash rules first: walk the host's label
        // suffixes and probe the set for each.
        let mut suffix = host.as_str();
        loop {
            if let Some(idxs) = self.domain_index.get(suffix) {
                for &idx in idxs {
                    consider!(idx);
                }
            }
            let Some(dot) = suffix.find('.') else {
                break;
            };
            suffix = &suffix[dot + 1..];
        }
        for &idx in &self.generic {
            consider!(idx);
        }
        for &idx in &self.regexes {
            consider!(idx);
        }

        if let Some(rule) = important_block {
            return Some(&rule.info);
        }
        // `$document` exception on the page: short-circuits
        // everything for the page (unless an `$important` rule
        // above already won).
        if self.page_has_document_exception(top_level_site, &page_host) {
            return None;
        }
        if exception.is_some() {
            return None;
        }
        block.map(|rule| &rule.info)
    }

    /// Does a `$document` exception match this page? The
    /// exception's pattern is matched against the top-level
    /// site URL as a document request.
    fn page_has_document_exception(&self, top_level_site: &str, page_host: &str) -> bool {
        if self.document_exceptions.is_empty() || top_level_site.is_empty() {
            return false;
        }
        let url_lower = top_level_site.to_lowercase();
        let host_path = strip_scheme(top_level_site);
        let host_path_lower = host_path.to_lowercase();
        for &idx in &self.document_exceptions {
            let rule = &self.rules[idx];
            // A `$document` exception applies to the whole page
            // regardless of which page the rule's `$domain=`
            // restriction names — the restriction is still
            // honoured (it is the page-domain check itself).
            if rule_applies(rule, T_DOCUMENT, false, page_host)
                && rule_pattern_matches(
                    rule,
                    &url_lower,
                    top_level_site,
                    &host_path_lower,
                    host_path,
                    page_host,
                )
            {
                return true;
            }
        }
        false
    }

    /// Refresh EasyList + EasyPrivacy over HTTPS, honouring the
    /// cadence ([`REFRESH_INTERVAL`]) and conditional requests
    /// (ETag / `If-Modified-Since`). Writes the new copies and
    /// the fetch metadata to `dir` (atomically, temp file +
    /// rename). On any failure the last-good compiled rules stay
    /// in place and the outcome reports `Failed`.
    ///
    /// This never blocks page loads: it is async, it only
    /// touches the network from a background task, and matching
    /// ([`Blocker::is_blocked`]) never waits on it. It takes
    /// `&mut self`, so the caller holds the `Blocker` behind a
    /// lock while a background task refreshes it.
    pub async fn refresh(&mut self, dir: &Path) -> RefreshOutcome {
        let mut results = Vec::with_capacity(2);
        for source in [ListSource::EasyList, ListSource::EasyPrivacy] {
            results.push(self.refresh_one(source, dir).await);
        }
        RefreshOutcome { results }
    }

    async fn refresh_one(&mut self, source: ListSource, dir: &Path) -> ListRefresh {
        let Some(url) = source.url() else {
            return ListRefresh {
                source,
                status: RefreshStatus::Failed,
                reason: Some("list has no fetch URL".to_string()),
            };
        };
        let meta = self.meta.entry(source).or_default();
        if let Some(fetched_at) = meta.fetched_at_secs {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH + Duration::from_secs(fetched_at))
                .unwrap_or(Duration::ZERO);
            if elapsed < REFRESH_INTERVAL {
                return ListRefresh {
                    source,
                    status: RefreshStatus::SkippedRecent,
                    reason: None,
                };
            }
        }
        let fetched = fetch_list(url, meta.etag.as_deref(), meta.last_modified.as_deref()).await;
        match fetched {
            FetchOutcome::NotModified => {
                meta.fetched_at_secs = Some(now_secs());
                self.save_meta(dir);
                ListRefresh {
                    source,
                    status: RefreshStatus::NotModified,
                    reason: None,
                }
            }
            FetchOutcome::Updated { text, etag, last_modified } => {
                self.load_list(source, &text);
                if write_file_atomic(dir, source.file_name(), &text).is_err() {
                    // The compiled rules are already live; only
                    // the on-disk copy failed to update.
                    eprintln!("[pluto] blocker: could not save {}", source.file_name());
                }
                let meta = self.meta.entry(source).or_default();
                meta.etag = etag;
                meta.last_modified = last_modified;
                meta.fetched_at_secs = Some(now_secs());
                self.save_meta(dir);
                ListRefresh {
                    source,
                    status: RefreshStatus::Updated,
                    reason: None,
                }
            }
            FetchOutcome::Failed(reason) => ListRefresh {
                source,
                status: RefreshStatus::Failed,
                reason: Some(reason),
            },
        }
    }

    fn save_meta(&self, dir: &Path) {
        let Ok(json) = serde_json::to_string(&self.meta) else {
            return;
        };
        if write_file_atomic(dir, BLOCKER_META_FILE, &json).is_err() {
            eprintln!("[pluto] blocker: could not save {BLOCKER_META_FILE}");
        }
    }
}

/// Seconds since the Unix epoch.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

/// Atomic write inside the profile dir (temp file + rename, the
/// same pattern `pluto-browser` uses for its profile files).
/// The temp name is unique per write (process id + a
/// per-process counter, created with `O_EXCL` and retried on
/// collision): two writers to the same profile dir — two Pluto
/// windows sharing `$HOME/.config/pluto`, or two test threads —
/// must never share one temp file, or their writes interleave
/// and the renamed target ends up corrupt (Stage 10 Rec 6).
fn write_file_atomic(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(name);
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut attempt = 0;
    loop {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(mut file) => {
                use std::io::Write;
                let written = file.write_all(contents.as_bytes());
                drop(file);
                let result = written.and_then(|()| std::fs::rename(&tmp, target));
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                return result;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // A stale temp file with this pid + counter (a pid
                // reused after a crash, or a counter wrap): take
                // the next name instead of clobbering it.
                attempt += 1;
                if attempt > 100 {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

// ---------------------------------------------------------------------
// Matching helpers (pure)
// ---------------------------------------------------------------------

/// The registrable domain of a host, approximated as the last
/// two labels (`sub.example.com` → `example.com`). No public
/// suffix list is bundled yet (report §b: a PSL is the M5
/// refinement for `top_level_site`); this mis-keys hosts under
/// two-label public suffixes (`example.co.uk` → `co.uk`).
/// IP literals and single-label hosts are returned whole.
fn registrable_domain(host: &str) -> &str {
    if host.contains(':') || host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return host;
    }
    // Last two labels (`sub.example.com` → `example.com`).
    let mut labels = host.rsplit('.');
    let last = labels.next().unwrap_or("");
    let Some(second) = labels.next() else {
        return host;
    };
    if second.is_empty() {
        return host;
    }
    &host[host.len() - second.len() - 1 - last.len()..]
}

/// Whether the request host is third-party relative to the page
/// host (different registrable domains). An unparseable/empty
/// page host counts as first-party — the blocker must not break
/// pages when it lacks page context.
fn is_third_party(host: &str, page_host: &str) -> bool {
    if page_host.is_empty() {
        return false;
    }
    registrable_domain(host) != registrable_domain(page_host)
}

/// Host of a URL, lowercased. `None` when the URL does not parse
/// or has no host.
fn url_host(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()?
        .host_str()
        .map(|h| h.to_lowercase())
}

/// The host of a URL, lowercased, or `None` when the URL has
/// no host (`about:blank`, a bare path, …). The per-site
/// toggle's default-host lookup (Round 3).
pub fn site_host(url: &str) -> Option<String> {
    url_host(url)
}

/// Normalise a per-site toggle argument (Round 3) to a bare
/// lowercase host: a full URL yields its host, a bare host
/// (optionally with a path or port) yields itself, lowercased.
/// An IPv6 literal keeps its brackets (no port strip).
fn normalize_site_host(host: &str) -> String {
    let host = host.trim();
    if let Some(h) = url_host(host) {
        return h;
    }
    let host = host.split('/').next().unwrap_or(host);
    let host = if host.starts_with('[') {
        host
    } else {
        host.split(':').next().unwrap_or(host)
    };
    host.to_lowercase()
}

/// The URL after `scheme://` (host + path + query + fragment),
/// for `||` domain-anchored matching. URLs without `://` are
/// returned whole.
fn strip_scheme(url: &str) -> &str {
    match url.find("://") {
        Some(idx) => &url[idx + 3..],
        None => url,
    }
}

/// A separator character for `^`: anything that is not a letter,
/// digit, `_`, `-`, `.`, or `%` (ABP filter docs).
fn is_separator(c: char) -> bool {
    !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '%'))
}

/// Do the rule's type mask, third-party flag, and `$domain=`
/// restrictions admit this request? (Pattern matching is
/// separate, in [`rule_pattern_matches`].)
fn rule_applies(rule: &Rule, dest_bit: u32, third_party: bool, page_host: &str) -> bool {
    if let Some(types) = rule.types
        && types & dest_bit == 0 {
            return false;
        }
    if let Some(only_third_party) = rule.third_party
        && only_third_party != third_party {
            return false;
        }
    if !rule.domains.is_empty() {
        let mut has_positive = false;
        let mut positive_hit = false;
        for restriction in &rule.domains {
            let hit = host_matches_domain(page_host, &restriction.domain);
            if restriction.negated {
                if hit {
                    return false;
                }
            } else {
                has_positive = true;
                if hit {
                    positive_hit = true;
                }
            }
        }
        if has_positive && !positive_hit {
            return false;
        }
    }
    true
}

/// Does `host` equal `domain` or sit under it (`sub.domain`)?
/// Both sides are already lowercased.
fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Does the rule's pattern match this request? The caller
/// supplies the URL (and host+path remainder) in both cases so
/// `$match-case` rules can match the original case while
/// everything else matches lowercased.
fn rule_pattern_matches(
    rule: &Rule,
    url_lower: &str,
    url: &str,
    host_path_lower: &str,
    host_path: &str,
    host: &str,
) -> bool {
    let (url_text, host_path_text) = if rule.match_case {
        (url, host_path)
    } else {
        (url_lower, host_path_lower)
    };
    match &rule.kind {
        PatternKind::Domain { domain } => host_matches_domain(host, domain),
        PatternKind::DomainPrefix { domain, rest } => {
            // The host must be the domain or a subdomain of it;
            // the tail is matched against the URL remainder
            // AFTER the domain (which starts with the separator
            // the `^` consumed, or is empty at end of host).
            let Some(offset) = host_domain_offset(host, domain) else {
                return false;
            };
            let remainder = &host_path_text[offset + domain.len()..];
            let text: Vec<char> = remainder.chars().collect();
            wildcard_match(rest, &text)
        }
        PatternKind::Generic { tokens } => {
            let text: Vec<char> = url_text.chars().collect();
            wildcard_match(tokens, &text)
        }
        PatternKind::Regex(re) => re.is_match(url_text),
    }
}

/// Byte offset in `host_path` where `domain` starts, or `None`
/// when the host is not the domain or a subdomain of it.
/// `host_path` begins with the host, so the offset is the
/// domain's start inside the host prefix.
fn host_domain_offset(host: &str, domain: &str) -> Option<usize> {
    if host == domain {
        Some(0)
    } else { host.strip_suffix(&format!(".{domain}")).map(|rest| rest.len() + 1) }
}

/// Wildcard match over tokens: `Lit` matches one equal char,
/// `Sep` matches one separator char or end of string, `Star`
/// matches any sequence, `QueryEnd` matches a literal `?` or
/// end of string. Classic two-pointer match with star
/// backtracking; `Sep`/`QueryEnd` matching end-of-string is
/// handled by the trailing-token drain (a trailing `Sep` or
/// `QueryEnd` consumes nothing at end of input).
fn wildcard_match(tokens: &[Token], text: &[char]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, None);
    while t < text.len() {
        match tokens.get(p) {
            Some(Token::Lit(c)) if *c == text[t] => {
                p += 1;
                t += 1;
            }
            Some(Token::Sep) if is_separator(text[t]) => {
                p += 1;
                t += 1;
            }
            Some(Token::QueryEnd) if text[t] == '?' => {
                p += 1;
                t += 1;
            }
            Some(Token::Star) => {
                star_p = Some(p + 1);
                star_t = Some(t);
                p += 1;
            }
            _ => {
                // Mismatch (or pattern exhausted): rewind to
                // the last `*` and let it swallow one more char.
                match (star_p, star_t) {
                    (Some(sp), Some(st)) => {
                        p = sp;
                        t = st + 1;
                        star_t = Some(st + 1);
                    }
                    _ => return false,
                }
            }
        }
    }
    // Text exhausted: only trailing `*`s and `^`s (matching end
    // of string) and trailing `?`s (the query-string boundary,
    // matching end of string) may remain.
    while p < tokens.len() {
        match tokens[p] {
            Token::Star | Token::Sep | Token::QueryEnd => p += 1,
            Token::Lit(_) => return false,
        }
    }
    true
}

// ---------------------------------------------------------------------
// List parsing
// ---------------------------------------------------------------------

enum ParseOutcome {
    Rule(Rule),
    /// A cosmetic (element-hiding) rule: parsed, not a network
    /// rule (Round 2, M10 Rec 9).
    Cosmetic(CosmeticRule),
    /// A scriptlet rule (`##+js`, Round 3, M10 Rec 10).
    Scriptlet(ScriptletRule),
    /// A procedural cosmetic rule (`#?#`, Round 3).
    Procedural(ProceduralRule),
    /// A `:style(` rule (Round 3).
    Style(StyleRule),
    /// A regex rule beyond [`MAX_REGEX_RULES`]: ignored.
    RegexCapped,
    /// Comment, header, blank line, or malformed line:
    /// ignored.
    Skip,
}

/// Parse one list line into a compiled rule, if it is a network
/// rule. `regex_count` is the number of regex rules already
/// compiled across all lists (for the cap).
fn parse_rule(source: ListSource, line_no: usize, line: &str, regex_count: usize) -> ParseOutcome {
    let line = line.trim();
    if line.is_empty() || line.starts_with('!') || line.starts_with('[') {
        return ParseOutcome::Skip;
    }
    // Cosmetic rules (Rounds 2–3) are parsed into their own
    // rule kinds, not network rules. A line starting with
    // `@@` is a network exception, never a cosmetic rule — the
    // intercept runs before the `@@` strip. A cosmetic line
    // that parses to `None` (an unsupported procedural
    // operator, an unparseable scriptlet, …) falls through to
    // the network path, which skips it exactly as Round 1
    // skipped all cosmetics.
    if !line.starts_with("@@") && let Some(parsed) = parse_cosmetic(source, line) {
        return match parsed {
            CosmeticParsed::Hide(rule) => ParseOutcome::Cosmetic(rule),
            CosmeticParsed::Scriptlet(rule) => ParseOutcome::Scriptlet(rule),
            CosmeticParsed::Procedural(rule) => ParseOutcome::Procedural(rule),
            CosmeticParsed::Style(rule) => ParseOutcome::Style(rule),
        };
    }
    let mut rest = line;
    let mut exception = false;
    if let Some(stripped) = rest.strip_prefix("@@") {
        exception = true;
        rest = stripped;
    }

    // Split pattern from `$options`. A regex rule's options
    // follow its closing `/`; anything else splits on the last
    // `$` — but only when the suffix parses as options (a `$`
    // inside a pattern, e.g. a query string, is not a separator).
    // A line starting with `/` that is NOT a well-formed
    // `/regex/[$options]` (e.g. the substring pattern
    // `/ads/banner`) falls back to plain-pattern parsing.
    let (pattern, options) = if rest.starts_with('/') {
        match split_regex_options(rest) {
            Some((pat, opts)) => (pat, opts),
            None => split_pattern_options(rest),
        }
    } else {
        split_pattern_options(rest)
    };

    // Cosmetic rules were intercepted above (a parseable `##` /
    // `#@#` line returned `Cosmetic`); what reaches here is a
    // procedural / scriptlet / malformed cosmetic line, or a
    // network pattern that merely contains `##` — all skipped,
    // exactly as Round 1 skipped them.
    if pattern.contains("##") || pattern.contains("#@#") || pattern.contains("#?#") {
        return ParseOutcome::Skip;
    }
    if pattern.is_empty() {
        return ParseOutcome::Skip;
    }

    let opts = parse_options(options);
    let match_case = opts.match_case;

    let kind = if let Some(stripped) = pattern.strip_prefix("||") {
        match parse_domain_rule(pattern, match_case) {
            Some(kind) => Some(kind),
            // `*` in the domain part (e.g. `||*.example.com^`)
            // or an empty domain: fall back to a generic
            // substring match on the remainder. Slightly
            // over-broad (it can match in a path too), but it
            // preserves coverage for a rare shape.
            None => parse_generic_rule(stripped, match_case),
        }
    } else if pattern.len() >= 2 && pattern.starts_with('/') && pattern.ends_with('/') {
        // A `/regex/` rule (options already split off). The
        // closing `/` is REQUIRED: a pattern that merely starts
        // with `/` but has no closing slash — EasyList 124
        // `/ad.css?` — is a plain filter, not a regex (record
        // 89: the old code stripped the first and last chars as
        // regex delimiters, turning `/ad.css?` into the regex
        // `ad.css`, which matched "ad.css" inside
        // "sharedhead.css"). A lone `/` is also plain.
        if regex_count >= MAX_REGEX_RULES {
            return ParseOutcome::RegexCapped;
        }
        let src = &pattern[1..pattern.len().saturating_sub(1)];
        let compiled = if match_case {
            regex::Regex::new(src)
        } else {
            regex::Regex::new(&format!("(?i){src}"))
        };
        match compiled {
            Ok(re) => Some(PatternKind::Regex(re)),
            Err(_) => return ParseOutcome::Skip, // e.g. look-around: unsupported, skip
        }
    } else {
        parse_generic_rule(pattern, match_case)
    };

    let Some(kind) = kind else {
        return ParseOutcome::Skip;
    };

    ParseOutcome::Rule(Rule {
        kind,
        types: opts.types,
        third_party: opts.third_party,
        domains: opts.domains,
        match_case,
        info: MatchedRule {
            pattern: line.to_string(),
            source,
            line: line_no,
            exception,
            important: opts.important,
            redirect: opts.redirect,
        },
    })
}

/// For a `/regex/[$options]` line: the regex is between the
/// first and last `/`; options (if any) follow the last `/` after
/// a `$`. Returns `None` when there is no closing `/`.
fn split_regex_options(line: &str) -> Option<(&str, Option<&str>)> {
    let last_slash = line.rfind('/')?;
    if last_slash == 0 {
        return None;
    }
    let pattern = &line[..=last_slash];
    let after = &line[last_slash + 1..];
    let options = match after.strip_prefix('$') {
        Some(opts) => Some(opts),
        None if after.is_empty() => None,
        None => return None, // trailing junk after the regex
    };
    Some((pattern, options))
}

/// For a non-regex line: split on the last `$` when the suffix
/// parses as an options list (at least one recognised option);
/// otherwise the whole line is the pattern.
fn split_pattern_options(line: &str) -> (&str, Option<&str>) {
    let Some(dollar) = line.rfind('$') else {
        return (line, None);
    };
    let (pattern, suffix) = line.split_at(dollar);
    let options = &suffix[1..];
    if options.is_empty() {
        return (line, None);
    }
    let looks_like_options = options
        .split(',')
        .any(|token| is_known_option(token.trim()));
    if looks_like_options {
        (pattern, Some(options))
    } else {
        (line, None)
    }
}

struct ParsedOptions {
    types: Option<u32>,
    third_party: Option<bool>,
    domains: Vec<DomainRestriction>,
    important: bool,
    match_case: bool,
    redirect: Option<String>,
}

/// Parse a `$options` list (comma-separated, `~` negates).
/// Unknown options are ignored (ABP leniency — lists contain
/// options Pluto does not implement yet, e.g. `csp=`).
fn parse_options(options: Option<&str>) -> ParsedOptions {
    let mut types: Option<u32> = None;
    let mut negated_types: u32 = 0;
    let mut third_party: Option<bool> = None;
    let mut domains = Vec::new();
    let mut important = false;
    let mut match_case = false;
    let mut redirect = None;
    let Some(options) = options else {
        return ParsedOptions {
            types,
            third_party,
            domains,
            important,
            match_case,
            redirect,
        };
    };
    for raw in options.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let (negated, name) = match token.strip_prefix('~') {
            Some(n) => (true, n),
            None => (false, token),
        };
        if let Some(bit) = type_option_bit(name) {
            if negated {
                negated_types |= bit;
            } else {
                types = Some(types.unwrap_or(0) | bit);
            }
            continue;
        }
        match name {
            "third-party" | "3p" => third_party = Some(!negated),
            "important" => {
                if !negated {
                    important = true;
                }
            }
            "match-case" => {
                if !negated {
                    match_case = true;
                }
            }
            _ => {
                if let Some(value) = name.strip_prefix("domain=") {
                    for domain in value.split('|') {
                        let domain = domain.trim();
                        if domain.is_empty() {
                            continue;
                        }
                        let (dneg, dname) = match domain.strip_prefix('~') {
                            Some(d) => (true, d),
                            None => (false, domain),
                        };
                        domains.push(DomainRestriction {
                            domain: dname.to_lowercase(),
                            negated: dneg,
                        });
                    }
                }
                // Anything else (csp=, badfilter, …) is not
                // implemented: ignored.
                if let Some(value) = name.strip_prefix("redirect=") {
                    let value = value.trim();
                    if !value.is_empty() {
                        redirect = Some(value.to_string());
                    }
                }
            }
        }
    }
    // A rule with only negated types applies to every type
    // except the negated ones.
    if types.is_none() && negated_types != 0 {
        types = Some(T_ALL & !negated_types);
    } else if let Some(t) = types {
        types = Some(t & !negated_types);
    }
    ParsedOptions {
        types,
        third_party,
        domains,
        important,
        match_case,
        redirect,
    }
}

/// Parse a `||domain...` rule. Returns `None` when the domain
/// part is empty or malformed.
fn parse_domain_rule(pattern: &str, match_case: bool) -> Option<PatternKind> {
    let after = &pattern[2..];
    // The domain runs up to the first `/`, `^`, or `*`.
    let end = after
        .find(['/', '^', '*'])
        .unwrap_or(after.len());
    let domain = after[..end].to_lowercase();
    if domain.is_empty() {
        return None;
    }
    let rest = &after[end..];
    // A `*` in the domain means the rule is not a plain domain
    // rule — fall back to the generic matcher over the
    // host+path remainder.
    if domain.contains('*') {
        return None;
    }
    if rest.is_empty() || rest == "^" {
        return Some(PatternKind::Domain { domain });
    }
    let mut rest = rest;
    let mut end_anchor = false;
    if let Some(stripped) = rest.strip_suffix('|') {
        end_anchor = true;
        rest = stripped;
    }
    let mut tokens = tokenize(rest, match_case);
    if !end_anchor {
        tokens.push(Token::Star);
    }
    Some(PatternKind::DomainPrefix { domain, rest: tokens })
}

/// Parse any other pattern into a generic wildcard rule.
fn parse_generic_rule(pattern: &str, match_case: bool) -> Option<PatternKind> {
    let mut pattern = pattern;
    let mut start_anchor = false;
    let mut end_anchor = false;
    if let Some(stripped) = pattern.strip_prefix('|') {
        start_anchor = true;
        pattern = stripped;
    }
    if let Some(stripped) = pattern.strip_suffix('|') {
        end_anchor = true;
        pattern = stripped;
    }
    if pattern.is_empty() {
        return None;
    }
    let mut tokens = tokenize(pattern, match_case);
    if !start_anchor {
        tokens.insert(0, Token::Star);
    }
    if !end_anchor {
        tokens.push(Token::Star);
    }
    Some(PatternKind::Generic { tokens })
}

/// Tokenize a pattern fragment: `*` → Star, `^` → Sep, a
/// trailing `?` → QueryEnd (the query-string boundary — see
/// [`Token::QueryEnd`]), anything else → Lit (lowercased
/// unless `$match-case`).
fn tokenize(pattern: &str, match_case: bool) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let last = chars.len().saturating_sub(1);
    chars
        .into_iter()
        .enumerate()
        .map(|(i, c)| match c {
            '*' => Token::Star,
            '^' => Token::Sep,
            '?' if i == last => Token::QueryEnd,
            _ => Token::Lit(if match_case { c } else { c.to_ascii_lowercase() }),
        })
        .collect()
}

// ---------------------------------------------------------------------
// List fetching
// ---------------------------------------------------------------------

enum FetchOutcome {
    NotModified,
    Updated {
        text: String,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Failed(String),
}

/// Fetch one list over HTTPS with conditional-request headers.
/// A 304 means the stored copy is current; anything else that is
/// not a 200 is a failure (the last-good copy stays in place).
async fn fetch_list(
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> FetchOutcome {
    let mut builder = Request::builder()
        .method("GET")
        .uri(url)
        .header(header::USER_AGENT, format!("Pluto/{}", env!("CARGO_PKG_VERSION")));
    let mut headers = HeaderMap::new();
    if let Some(etag) = etag
        && let Ok(value) = header::HeaderValue::from_str(etag) {
            headers.insert(header::IF_NONE_MATCH, value);
        }
    if let Some(last_modified) = last_modified
        && let Ok(value) = header::HeaderValue::from_str(last_modified) {
            headers.insert(header::IF_MODIFIED_SINCE, value);
        }
    for (name, value) in headers.iter() {
        builder = builder.header(name, value);
    }
    let Ok(request) = builder.body(Full::new(Bytes::new())) else {
        return FetchOutcome::Failed("could not build list request".to_string());
    };
    let response = match tokio::time::timeout(
        REFRESH_TIMEOUT,
        shared_client().request(request),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => return FetchOutcome::Failed(format!("list fetch failed: {e}")),
        Err(_) => {
            return FetchOutcome::Failed(format!(
                "list fetch timed out after {}s",
                REFRESH_TIMEOUT.as_secs()
            ));
        }
    };
    let status = response.status();
    if status == hyper::StatusCode::NOT_MODIFIED {
        return FetchOutcome::NotModified;
    }
    if !status.is_success() {
        return FetchOutcome::Failed(format!("list server returned {status}"));
    }
    if let Some(len) = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        && len > MAX_LIST_BYTES {
            return FetchOutcome::Failed(format!("list body too large ({len} bytes)"));
        }
    let etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let last_modified = response
        .headers()
        .get(header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = match tokio::time::timeout(REFRESH_TIMEOUT, response.into_body().collect()).await {
        Ok(Ok(collected)) => collected.to_bytes(),
        Ok(Err(e)) => return FetchOutcome::Failed(format!("list body read failed: {e}")),
        Err(_) => return FetchOutcome::Failed("list body read timed out".to_string()),
    };
    if body.len() > MAX_LIST_BYTES {
        return FetchOutcome::Failed(format!("list body too large ({} bytes)", body.len()));
    }
    match String::from_utf8(body.to_vec()) {
        Ok(text) => FetchOutcome::Updated {
            text,
            etag,
            last_modified,
        },
        Err(_) => FetchOutcome::Failed("list body is not valid UTF-8".to_string()),
    }
}

/// Where fetched lists live on disk, for the finisher: the
/// profile dir (`$HOME/.config/pluto/`). Kept as a helper so
/// the browser-side wiring does not re-derive the path.
/// Built-in redirect resources (Round 3, M10 Rec 10):
/// `$redirect=<name>` answers the blocked fetch with one of
/// these instead of an error. Names follow uBO's
/// redirect-resources. An unknown name returns `None` — the
/// caller blocks the request instead (fail closed: serving
/// the wrong bytes for a script the page expects to be a
/// library would be worse than blocking it). The bytes are
/// deliberately inert: empty scripts / stylesheets / pages,
/// a 1×1 transparent GIF, transparent PNGs.
pub fn redirect_resource(name: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match name {
        "noop.js" => ("application/javascript", b""),
        "noop.css" => ("text/css", b""),
        "noop.txt" => ("text/plain", b""),
        "noop.html" => ("text/html", b""),
        "empty" => ("application/octet-stream", b""),
        "1x1.gif" => (
            "image/gif",
            // 1×1 transparent GIF (43 bytes).
            &[
                0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00,
                0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x21, 0xF9, 0x04, 0x01, 0x00, 0x00, 0x00,
                0x00, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02,
                0x44, 0x01, 0x00, 0x3B,
            ],
        ),
        "2x2.png" => (
            "image/png",
            // 2×2 transparent PNG (68 bytes).
            &[
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0,
                0, 2, 8, 6, 0, 0, 0, 114, 182, 13, 36, 0, 0, 0, 11, 73, 68, 65, 84, 120, 156,
                99, 96, 64, 7, 0, 0, 18, 0, 1, 119, 241, 250, 0, 0, 0, 0, 0, 73, 69, 78, 68,
                174, 66, 96, 130,
            ],
        ),
        "32x32.png" => (
            "image/png",
            // 32×32 transparent PNG (83 bytes).
            &[
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 32, 0, 0,
                0, 32, 8, 6, 0, 0, 0, 115, 122, 122, 244, 0, 0, 0, 26, 73, 68, 65, 84, 120,
                156, 237, 193, 1, 1, 0, 0, 0, 130, 32, 255, 175, 110, 72, 64, 1, 0, 0, 0, 239,
                6, 16, 32, 0, 1, 25, 67, 52, 238, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
            ],
        ),
        _ => return None,
    })
}

pub fn profile_list_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config").join("pluto"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocker_with(rules: &str) -> Blocker {
        let mut b = Blocker::new();
        b.load_list(ListSource::EasyList, rules);
        b
    }

    fn blocked(
        b: &Blocker,
        url: &str,
        dest: Destination,
        page: &str,
    ) -> Option<MatchedRule> {
        b.is_blocked(url, dest, page).cloned()
    }

    const PAGE: &str = "https://news.example.com/article";

    // --- ||domain^ matching, incl. subdomains -----------------------

    #[test]
    fn domain_rule_matches_host_and_subdomains() {
        let b = blocker_with("||tracker.com^\n");
        assert!(blocked(&b, "https://tracker.com/pixel.gif", Destination::Image, PAGE).is_some());
        assert!(blocked(
            &b,
            "https://sub.tracker.com/pixel.gif",
            Destination::Image,
            PAGE
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://deep.sub.tracker.com/x.js",
            Destination::Script,
            PAGE
        )
        .is_some());
    }

    #[test]
    fn domain_rule_does_not_match_lookalike_hosts() {
        let b = blocker_with("||tracker.com^\n");
        assert!(blocked(&b, "https://nottracker.com/x.js", Destination::Script, PAGE).is_none());
        assert!(blocked(&b, "https://tracker.com.evil.com/x.js", Destination::Script, PAGE).is_none());
        assert!(blocked(&b, "https://example.com/x.js", Destination::Script, PAGE).is_none());
    }

    #[test]
    fn domain_rule_requires_separator_after_domain() {
        // `||tracker.com^` must not match a host where the
        // domain is followed by a letter (e.g. tracker.comx).
        let b = blocker_with("||tracker.com^\n");
        assert!(blocked(&b, "https://tracker.comx/x.js", Destination::Script, PAGE).is_none());
    }

    // --- wildcard / anchor / ^ handling ------------------------------

    #[test]
    fn bare_pattern_is_a_substring_match() {
        let b = blocker_with("/ads/banner\n");
        assert!(blocked(&b, "https://example.com/ads/banner.png", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://example.com/ads/banner", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://example.com/nope.png", Destination::Image, PAGE).is_none());
    }

    #[test]
    fn star_wildcard_matches_anything() {
        let b = blocker_with("*/tracker/*\n");
        assert!(blocked(&b, "https://a.com/x/tracker/y.js", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://a.com/tracker.js", Destination::Script, PAGE).is_none());
    }

    #[test]
    fn start_anchor_pins_to_url_start() {
        let b = blocker_with("|https://ads.example.com^\n");
        assert!(blocked(&b, "https://ads.example.com/x", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://evil.com/?u=https://ads.example.com/x", Destination::Image, PAGE).is_none());
    }

    #[test]
    fn end_anchor_pins_to_url_end() {
        let b = blocker_with("*.gif|\n");
        assert!(blocked(&b, "https://example.com/a.gif", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://example.com/a.gif?x=1", Destination::Image, PAGE).is_none());
    }

    #[test]
    fn separator_placeholder_matches_separator_or_end() {
        let b = blocker_with("example.com^foo\n");
        // `^` matches `/`.
        assert!(blocked(&b, "https://example.com/foo", Destination::Image, PAGE).is_some());
        // `^` matches `?` and `&`.
        assert!(blocked(&b, "https://example.com?foo", Destination::Image, PAGE).is_some());
        // `^` does not match a letter.
        assert!(blocked(&b, "https://example.comxfoo", Destination::Image, PAGE).is_none());
        // `^` matches end of string.
        let b2 = blocker_with("example.com^\n");
        assert!(blocked(&b2, "https://example.com", Destination::Image, PAGE).is_some());
    }

    #[test]
    fn domain_prefix_rule_matches_path_tail() {
        // Real EasyList shape: domain + literal path (no `^`
        // between domain and path — `||domain^/path` would be
        // dead in ABP too, since `^` already consumes the `/`).
        let b = blocker_with("||tracker.com/ads/\n");
        assert!(blocked(&b, "https://tracker.com/ads/banner.js", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://sub.tracker.com/ads/x", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://tracker.com/other/x", Destination::Script, PAGE).is_none());
        // Separator form: `^` consumes the `/` after the domain.
        let b2 = blocker_with("||tracker.com^ads/\n");
        assert!(blocked(&b2, "https://tracker.com/ads/banner.js", Destination::Script, PAGE).is_some());
        assert!(blocked(&b2, "https://tracker.com/other/x", Destination::Script, PAGE).is_none());
    }

    // --- $third-party -------------------------------------------------

    #[test]
    fn third_party_option_only_blocks_cross_site() {
        let b = blocker_with("||example.com^$third-party\n");
        // Same registrable domain as the page: first-party.
        assert!(blocked(
            &b,
            "https://cdn.example.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_none());
        // Different registrable domain: third-party.
        assert!(blocked(
            &b,
            "https://example.com/x.js",
            Destination::Script,
            "https://other.org/article"
        )
        .is_some());
    }

    #[test]
    fn negated_third_party_only_blocks_first_party() {
        let b = blocker_with("||example.com^$~third-party\n");
        assert!(blocked(
            &b,
            "https://example.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://example.com/x.js",
            Destination::Script,
            "https://other.org/article"
        )
        .is_none());
    }

    // --- $domain= restriction ----------------------------------------

    #[test]
    fn domain_option_restricts_by_page_domain() {
        let b = blocker_with("||tracker.com^$domain=news.example.com\n");
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://other.org/article"
        )
        .is_none());
        // Subdomains of the listed page domain count.
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://sub.news.example.com/article"
        )
        .is_some());
    }

    #[test]
    fn negated_domain_option_excludes_a_page() {
        let b = blocker_with("||tracker.com^$domain=~news.example.com\n");
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_none());
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://other.org/article"
        )
        .is_some());
    }

    // --- @@ exceptions, $important, $document -------------------------

    // Stage 16 Phase 1, Rec 2: `$media` and `$websocket` rules
    // finally match — before this the bits existed but no
    // destination could produce them, so a `$websocket`-only rule
    // never matched anything.
    #[test]
    fn media_and_websocket_type_options_match() {
        let b = blocker_with("||ads.example.com^$media\n||ws.example.com^$websocket\n");
        assert!(blocked(
            &b,
            "https://ads.example.com/preroll.mp4",
            Destination::Video,
            PAGE
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://ads.example.com/jingle.mp3",
            Destination::Audio,
            PAGE
        )
        .is_some());
        // A $media rule does not block images or scripts.
        assert!(blocked(
            &b,
            "https://ads.example.com/banner.png",
            Destination::Image,
            PAGE
        )
        .is_none());
        assert!(blocked(
            &b,
            "https://ws.example.com/socket",
            Destination::WebSocket,
            PAGE
        )
        .is_some());
        // A $websocket rule does not block a fetch to the same host.
        assert!(blocked(
            &b,
            "https://ws.example.com/api",
            Destination::Fetch,
            PAGE
        )
        .is_none());
    }

    #[test]
    fn exception_overrides_block() {
        let b = blocker_with(
            "||tracker.com^\n@@||tracker.com^$image\n",
        );
        assert!(blocked(&b, "https://tracker.com/x.png", Destination::Image, PAGE).is_none());
        assert!(blocked(&b, "https://tracker.com/x.js", Destination::Script, PAGE).is_some());
    }

    #[test]
    fn exception_checked_before_block_regardless_of_order() {
        // The exception comes first in the list; the block must
        // still lose to it.
        let b = blocker_with(
            "@@||tracker.com^$image\n||tracker.com^\n",
        );
        assert!(blocked(&b, "https://tracker.com/x.png", Destination::Image, PAGE).is_none());
    }

    #[test]
    fn important_overrides_exception() {
        let b = blocker_with(
            "||tracker.com^$important\n@@||tracker.com^\n",
        );
        assert!(blocked(&b, "https://tracker.com/x.js", Destination::Script, PAGE).is_some());
    }

    #[test]
    fn document_exception_short_circuits_the_page() {
        let b = blocker_with(
            "||tracker.com^\n@@||news.example.com^$document\n",
        );
        // Every subresource on the excepted page is allowed…
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_none());
        // …but the same request on another page is blocked.
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://other.org/article"
        )
        .is_some());
    }

    #[test]
    fn important_block_beats_document_exception() {
        let b = blocker_with(
            "||tracker.com^$important\n@@||news.example.com^$document\n",
        );
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_some());
    }

    #[test]
    fn blocking_document_rule_blocks_navigations_only() {
        let b = blocker_with("||ads.example.com^$document\n");
        assert!(blocked(
            &b,
            "https://ads.example.com/",
            Destination::Document,
            "https://other.org/"
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://ads.example.com/x.js",
            Destination::Script,
            PAGE
        )
        .is_none());
    }

    // --- regex rules ---------------------------------------------------

    #[test]
    fn regex_rule_matches() {
        let b = blocker_with("/^https:\\/\\/([^\\/]+\\.)?tracker\\.com\\//\n");
        assert!(blocked(&b, "https://tracker.com/x", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://sub.tracker.com/x", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://tracker.org/x", Destination::Script, PAGE).is_none());
    }

    #[test]
    fn regex_rule_with_options() {
        let b = blocker_with("/tracker/$script\n");
        assert!(blocked(&b, "https://example.com/tracker/x", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://example.com/tracker/x", Destination::Image, PAGE).is_none());
    }

    #[test]
    fn regex_cap_is_enforced() {
        // Zero-padded names so no capped rule's pattern is a
        // substring of an earlier rule's pattern (regex rules
        // are unanchored: `/t051/` would match a `t512` URL).
        let mut text = String::new();
        for i in 0..(MAX_REGEX_RULES + 10) {
            text.push_str(&format!("/t{i:03}/$script\n"));
        }
        let b = blocker_with(&text);
        assert_eq!(b.rule_count(), MAX_REGEX_RULES);
        assert_eq!(b.regex_skipped(), 10);
        // The first 512 still match; the 513th was ignored.
        assert!(blocked(
            &b,
            "https://example.com/t000",
            Destination::Script,
            PAGE
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://example.com/t511",
            Destination::Script,
            PAGE
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://example.com/t512",
            Destination::Script,
            PAGE
        )
        .is_none());
    }

    // --- type masks -----------------------------------------------------

    #[test]
    fn type_mask_restricts_destinations() {
        let b = blocker_with("||tracker.com^$script,image\n");
        assert!(blocked(&b, "https://tracker.com/x.js", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://tracker.com/x.png", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://tracker.com/x.css", Destination::Stylesheet, PAGE).is_none());
        assert!(blocked(&b, "https://tracker.com/x", Destination::Document, PAGE).is_none());
    }

    #[test]
    fn negated_type_means_all_except() {
        let b = blocker_with("||tracker.com^$~script\n");
        assert!(blocked(&b, "https://tracker.com/x.js", Destination::Script, PAGE).is_none());
        assert!(blocked(&b, "https://tracker.com/x.png", Destination::Image, PAGE).is_some());
    }

    #[test]
    fn fetch_destination_maps_to_xmlhttprequest() {
        let b = blocker_with("||api.tracker.com^$xmlhttprequest\n");
        assert!(blocked(&b, "https://api.tracker.com/v1", Destination::Fetch, PAGE).is_some());
        assert!(blocked(&b, "https://api.tracker.com/v1", Destination::Script, PAGE).is_none());
        // The `xhr` alias means the same thing.
        let b2 = blocker_with("||api.tracker.com^$xhr\n");
        assert!(blocked(&b2, "https://api.tracker.com/v1", Destination::Fetch, PAGE).is_some());
    }

    #[test]
    fn no_type_options_matches_every_destination() {
        let b = blocker_with("||tracker.com^\n");
        for dest in [
            Destination::Document,
            Destination::Script,
            Destination::Image,
            Destination::Stylesheet,
            Destination::Font,
            Destination::Fetch,
            Destination::Other,
        ] {
            assert!(
                blocked(&b, "https://tracker.com/x", dest, PAGE).is_some(),
                "{dest:?} should match an untyped rule"
            );
        }
    }

    // --- list parsing ---------------------------------------------------

    #[test]
    fn parsing_ignores_comments_headers_and_cosmetics() {
        let b = blocker_with(
            "[Adblock Plus 2.0]\n\
             ! a comment\n\
             \n\
             ##.ad-banner\n\
             example.com##.sponsored\n\
             example.com##+js(abort-on-property-read, foo)\n\
             #@#.ad-allowed\n\
             ||tracker.com^\n",
        );
        assert_eq!(b.rule_count(), 1);
        assert!(blocked(&b, "https://tracker.com/x", Destination::Script, PAGE).is_some());
    }

    // --- cosmetic filtering (Round 2, M10 Rec 9) --------------------

    #[test]
    fn cosmetic_rules_parse_but_are_not_network_rules() {
        let b = blocker_with(
            "##.ad-banner\n\
             example.com##.sponsored\n\
             example.com,other.org##.shared\n\
             example.com##+js(abort-on-property-read, foo)\n\
             example.com#?#.procedural\n\
             example.com##.styled:style(display: none)\n\
             #@#.ad-allowed\n\
             ||tracker.com^\n",
        );
        // Only the network rule counts as a network rule…
        assert_eq!(b.rule_count(), 1);
        // …but the hide rules and the exception are stored as
        // cosmetics: one generic, two domain-anchored, one
        // exception. Scriptlet, procedural, and `:style(`
        // lines are Round 3 — parsed and ignored, as before.
        assert_eq!(b.cosmetic_rule_count(), 4);
    }

    #[test]
    fn cosmetic_hide_selectors_are_domain_scoped() {
        let b = blocker_with(
            "##.generic-ad\n\
             example.com##.sponsored\n\
             other.org##.elsewhere\n\
             sub.example.com##.sub-only\n",
        );
        let on_example = b.cosmetic_hide_selectors("https://example.com/page");
        // Domain-anchored first, generic last.
        assert_eq!(on_example, vec![".sponsored", ".generic-ad"]);
        // Subdomains inherit their parent's rules…
        let on_sub = b.cosmetic_hide_selectors("https://sub.example.com/page");
        assert_eq!(on_sub, vec![".sponsored", ".sub-only", ".generic-ad"]);
        // …but another site's rules never leak in.
        let on_other = b.cosmetic_hide_selectors("https://other.org/page");
        assert_eq!(on_other, vec![".elsewhere", ".generic-ad"]);
    }

    #[test]
    fn cosmetic_exception_cancels_the_same_selector() {
        let b = blocker_with(
            "##.ad-banner\n\
             example.com##.sponsored\n\
             example.com#@#.sponsored\n",
        );
        // The exception unhides `.sponsored` on example.com…
        assert_eq!(
            b.cosmetic_hide_selectors("https://example.com/page"),
            vec![".ad-banner"]
        );
        // …but the same selector stays hidden elsewhere, and
        // the generic rule is untouched everywhere.
        assert_eq!(
            b.cosmetic_hide_selectors("https://other.org/page"),
            vec![".ad-banner"]
        );
    }

    #[test]
    fn cosmetic_negated_domain_vetoes_the_rule() {
        let b = blocker_with(
            "example.com,~sub.example.com##.ad\n\
             ~example.com##.everywhere-but\n\
             ##.generic\n",
        );
        assert_eq!(
            b.cosmetic_hide_selectors("https://example.com/page"),
            vec![".ad", ".generic"]
        );
        // The negated subdomain vetoes the first rule…
        assert_eq!(
            b.cosmetic_hide_selectors("https://sub.example.com/page"),
            vec![".generic"]
        );
        // …and the exclusion-only rule applies everywhere else.
        assert_eq!(
            b.cosmetic_hide_selectors("https://other.org/page"),
            vec![".everywhere-but", ".generic"]
        );
    }

    #[test]
    fn cosmetic_document_exception_disables_hiding() {
        let b = blocker_with(
            "##.ad-banner\n\
             ||tracker.com^\n\
             @@||news.example.com^$document\n",
        );
        assert!(b
            .cosmetic_hide_selectors("https://news.example.com/article")
            .is_empty());
        assert_eq!(
            b.cosmetic_hide_selectors("https://other.org/article"),
            vec![".ad-banner"]
        );
        assert!(b.is_document_disabled("https://news.example.com/article"));
        assert!(!b.is_document_disabled("https://other.org/article"));
    }

    #[test]
    fn cosmetic_selectors_dedupe_and_cap() {
        let mut text = String::new();
        // The same selector from two lists must appear once.
        text.push_str("##.dup\n##.dup\n");
        for i in 0..(MAX_COSMETIC_SELECTORS + 10) {
            text.push_str(&format!("##.tail{i:04}\n"));
        }
        let b = blocker_with(&text);
        let selectors = b.cosmetic_hide_selectors("https://example.com/page");
        assert_eq!(selectors.len(), MAX_COSMETIC_SELECTORS);
        assert_eq!(selectors[0], ".dup");
        // The cap cuts the tail, not the head.
        assert!(selectors.contains(&format!(".tail{:04}", MAX_COSMETIC_SELECTORS - 2)));
        assert!(!selectors.contains(&format!(".tail{:04}", MAX_COSMETIC_SELECTORS)));
    }

    #[test]
    fn cosmetic_double_hash_in_a_network_pattern_is_not_a_rule() {
        // A `##` inside a network pattern (a URL fragment) is
        // not a cosmetic rule — it stays ignored, as Round 1
        // ignored it, instead of hiding every `<section>`.
        let b = blocker_with("||example.com/page##section\n");
        assert_eq!(b.rule_count(), 0);
        assert_eq!(b.cosmetic_rule_count(), 0);
        assert!(b
            .cosmetic_hide_selectors("https://example.com/page")
            .is_empty());
    }

    #[test]
    fn cosmetic_load_list_replaces_only_that_source() {
        let mut b = Blocker::new();
        b.load_list(ListSource::EasyList, "##.a\n");
        b.load_list(ListSource::EasyPrivacy, "##.b\n");
        assert_eq!(b.cosmetic_rule_count(), 2);
        b.load_list(ListSource::EasyList, "##.c\n");
        assert_eq!(b.cosmetic_rule_count(), 2);
        // Load order survives the replace: `.b` (EasyPrivacy,
        // kept) precedes `.c` (EasyList, reloaded).
        assert_eq!(
            b.cosmetic_hide_selectors("https://example.com/page"),
            vec![".b", ".c"]
        );
    }

    #[test]
    fn matched_rule_carries_source_and_line() {
        let b = blocker_with("! comment\n||tracker.com^\n@@||tracker.com^$image\n");
        let m = blocked(&b, "https://tracker.com/x.js", Destination::Script, PAGE).unwrap();
        assert_eq!(m.pattern, "||tracker.com^");
        assert_eq!(m.source, ListSource::EasyList);
        assert_eq!(m.line, 2);
        assert!(!m.exception);
        assert!(!m.important);
    }

    #[test]
    fn empty_blocker_allows_everything() {
        let b = Blocker::new();
        assert!(b.is_empty());
        assert!(b.is_blocked("https://tracker.com/x", Destination::Script, PAGE).is_none());
    }

    #[test]
    fn load_list_replaces_only_that_source() {
        let mut b = Blocker::new();
        b.load_list(ListSource::EasyList, "||a.com^\n");
        b.load_list(ListSource::EasyPrivacy, "||b.com^\n");
        assert_eq!(b.rule_count(), 2);
        b.load_list(ListSource::EasyList, "||c.com^\n");
        assert_eq!(b.rule_count(), 2);
        assert!(blocked(&b, "https://a.com/x", Destination::Script, PAGE).is_none());
        assert!(blocked(&b, "https://b.com/x", Destination::Script, PAGE).is_some());
        assert!(blocked(&b, "https://c.com/x", Destination::Script, PAGE).is_some());
    }

    #[test]
    fn unparseable_url_is_allowed() {
        let b = blocker_with("||tracker.com^\n");
        assert!(b.is_blocked("not a url", Destination::Script, PAGE).is_none());
    }

    #[test]
    fn load_from_dir_reads_persisted_lists() {
        let dir = std::env::temp_dir().join("pluto-blocker-test-load");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(EASYLIST_FILE), "||tracker.com^\n").unwrap();
        let b = Blocker::load_from_dir(&dir);
        assert_eq!(b.rule_count(), 1);
        assert!(blocked(&b, "https://tracker.com/x", Destination::Script, PAGE).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registrable_domain_approximation() {
        assert_eq!(registrable_domain("sub.example.com"), "example.com");
        assert_eq!(registrable_domain("example.com"), "example.com");
        assert_eq!(registrable_domain("localhost"), "localhost");
        assert_eq!(registrable_domain("127.0.0.1"), "127.0.0.1");
    }

    #[test]
    fn concurrent_atomic_writes_never_corrupt() {
        // Stage 10 Rec 6, same writer as `pluto-browser`'s
        // profile files: two tracker-list refreshes (or two Pluto
        // windows) writing one list dir must each land a whole
        // file — the old fixed temp name made their writes
        // interleave (and renames fail outright when another
        // writer renamed the shared temp file first).
        let dir = std::env::temp_dir().join("pluto-blocker-test-atomic-race");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let docs: Vec<String> = (0..4)
            .map(|w| format!("||tracker{w}.com^\n{}", "x".repeat(512 + w * 997)))
            .collect();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for doc in docs.iter() {
            let dir = dir.clone();
            let doc = doc.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || -> std::io::Result<()> {
                barrier.wait();
                for _ in 0..25 {
                    write_file_atomic(&dir, "race.txt", &doc)?;
                }
                Ok(())
            }));
        }
        for h in handles {
            h.join().unwrap().expect("every concurrent write succeeds");
        }
        let text = std::fs::read_to_string(dir.join("race.txt")).unwrap();
        assert!(
            docs.contains(&text),
            "target holds exactly one writer's document, got {} bytes",
            text.len()
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "race.txt")
            .collect();
        assert!(leftovers.is_empty(), "no temp files left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- record 89: `/`-leading patterns are not regexes -----------

    #[test]
    fn slash_leading_pattern_without_closing_slash_is_not_a_regex() {
        // EasyList rule 124, verbatim: the Microsoft stylesheet
        // `reimaginesharedhead.css` was blocked on-box because
        // the matcher treated `/ad.css?` as the regex `ad.css`,
        // which matches "ad.css" inside "sharedhead.css". A
        // filter is a regex only when it starts AND ends with
        // `/`; `/ad.css?` is a plain filter for the ad
        // stylesheet, with a query string.
        let b = blocker_with("/ad.css?$stylesheet\n");
        let ms = "https://www.microsoft.com/en-us";
        // The false positive: the filename merely contains
        // "ad.css" as part of "sharedhead.css".
        assert!(blocked(
            &b,
            "https://www.microsoft.com/msonecloudapi/assets/reimaginesharedhead.css",
            Destination::Stylesheet,
            ms
        )
        .is_none());
        assert!(blocked(
            &b,
            "https://example.com/sharedhead.css",
            Destination::Stylesheet,
            PAGE
        )
        .is_none());
        // The rule's real target: the ad.css file itself, with
        // a query string (its path ends in /ad.css).
        assert!(blocked(
            &b,
            "https://example.com/ad.css?v=2",
            Destination::Stylesheet,
            PAGE
        )
        .is_some());
        // …and the bare file, with no query string.
        assert!(blocked(
            &b,
            "https://example.com/ad.css",
            Destination::Stylesheet,
            PAGE
        )
        .is_some());
        // A different filename that merely ends in the same
        // letters is not the file.
        assert!(blocked(
            &b,
            "https://example.com/ad.cssx",
            Destination::Stylesheet,
            PAGE
        )
        .is_none());
        // `$stylesheet` still restricts the rule to stylesheets.
        assert!(blocked(
            &b,
            "https://example.com/ad.css",
            Destination::Script,
            PAGE
        )
        .is_none());
    }

    #[test]
    fn slash_leading_tracker_pattern_still_blocks() {
        // EasyPrivacy 3190, verbatim shape: the Adobe Helix RUM
        // script was correctly blocked on-box. The same
        // misclassification turned this plain pattern into the
        // regex `.rum/@adobe/helix` — and, as a regex, it burned
        // a slot under the regex cap; as a plain pattern it is a
        // cheap substring match that still blocks the tracker.
        let b = blocker_with("/.rum/@adobe/helix-\n");
        assert!(blocked(
            &b,
            "https://rum.hlx.page/.rum/@adobe/helix-rum-js@%5E2/dist/alice.js",
            Destination::Script,
            "https://www.microsoft.com/en-us"
        )
        .is_some());
        assert!(blocked(
            &b,
            "https://rum.hlx.page/other.js",
            Destination::Script,
            "https://www.microsoft.com/en-us"
        )
        .is_none());
    }

    #[test]
    fn question_mark_is_literal_except_at_pattern_end() {
        // A `?` in the middle of a plain pattern is a literal
        // question mark, not a separator: `/foo?bar` matches a
        // URL with a real `?`, not one with `/` in that spot.
        let b = blocker_with("/foo?bar\n");
        assert!(blocked(&b, "https://example.com/foo?bar", Destination::Image, PAGE).is_some());
        assert!(blocked(&b, "https://example.com/foo/bar", Destination::Image, PAGE).is_none());
    }

    // --- Round 3 (M10 Rec 10): scriptlets, procedural rules,
    // `:style(` rules, `$redirect` ------------------------------

    #[test]
    fn scriptlet_rule_parses_name_and_args() {
        // `##+js(name, arg, ...)` — the name and its args ride
        // the rule; the library in pluto-js resolves the name.
        let b = blocker_with(
            "example.com##+js(abort-on-property-read, foo.bar)\n\
             example.com##+js(set-constant, ads, false)\n",
        );
        let found = b.scriptlets_for("https://example.com/page");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "abort-on-property-read");
        assert_eq!(found[0].args, vec!["foo.bar".to_string()]);
        assert_eq!(found[1].name, "set-constant");
        assert_eq!(found[1].args, vec!["ads".to_string(), "false".to_string()]);
        assert!(b.scriptlets_for("https://other.com/").is_empty());
    }

    #[test]
    fn procedural_upward_and_remove_parse_to_actions() {
        // `:upward(1)` hides the 1st ancestor of each match;
        // `:upward(.wrapper)` hides the nearest matching
        // ancestor; `:remove()` is a plain hide (Round 3: the
        // visual equivalent — the node stays in the DOM).
        let b = blocker_with(
            "example.com#?#.inner:upward(1)\n\
             example.com#?#.card:upward(.wrapper)\n\
             example.com#?#.ad:remove()\n",
        );
        let actions = b.cosmetic_actions("https://example.com/");
        assert_eq!(actions.len(), 3);
        match &actions[0] {
            CosmeticAction::HideAncestor { selector, upward } => {
                assert_eq!(selector, ".inner");
                assert!(matches!(upward, Upward::Ancestors(1)));
            }
            other => panic!("expected HideAncestor, got {other:?}"),
        }
        match &actions[1] {
            CosmeticAction::HideAncestor { selector, upward } => {
                assert_eq!(selector, ".card");
                assert!(matches!(upward, Upward::Matching(s) if s == ".wrapper"));
            }
            other => panic!("expected HideAncestor, got {other:?}"),
        }
        match &actions[2] {
            CosmeticAction::Hide { selector } => assert_eq!(selector, ".ad"),
            other => panic!("expected Hide, got {other:?}"),
        }
    }

    #[test]
    fn style_rule_parses_declarations() {
        // `:style(prop: value; ...)` — declarations are split
        // on `;`, each `name: value` trimmed; a declaration
        // without `:` is dropped, never a parse error.
        let b = blocker_with(
            "example.com##.ad:style(background-color: #0000ff; color: red)\n\
             example.com##.box:style(bogus; width: 10px)\n",
        );
        let actions = b.cosmetic_actions("https://example.com/");
        assert_eq!(actions.len(), 2);
        match &actions[0] {
            CosmeticAction::Style {
                selector,
                declarations,
            } => {
                assert_eq!(selector, ".ad");
                assert_eq!(
                    declarations,
                    &vec![
                        ("background-color".to_string(), "#0000ff".to_string()),
                        ("color".to_string(), "red".to_string()),
                    ]
                );
            }
            other => panic!("expected Style, got {other:?}"),
        }
        match &actions[1] {
            CosmeticAction::Style {
                selector,
                declarations,
            } => {
                assert_eq!(selector, ".box");
                assert_eq!(
                    declarations,
                    &vec![("width".to_string(), "10px".to_string())]
                );
            }
            other => panic!("expected Style, got {other:?}"),
        }
    }

    #[test]
    fn redirect_option_rides_the_matched_rule() {
        // `$redirect=<name>` — the name rides the matched rule
        // for the service to serve. A document still blocks
        // (an untyped redirect rule matches it); the service
        // layer refuses to serve a redirect for a document, so
        // the block stands instead of an empty page.
        let b = blocker_with(
            "||ads.example.com^$script,redirect=noop.js\n\
             ||img.example.com^$redirect=noop.js\n",
        );
        let hit = blocked(
            &b,
            "https://ads.example.com/x.js",
            Destination::Script,
            PAGE,
        )
        .expect("script blocks");
        assert_eq!(hit.redirect.as_deref(), Some("noop.js"));
        assert!(blocked(
            &b,
            "https://img.example.com/x.png",
            Destination::Document,
            PAGE,
        )
        .is_some());
    }

    #[test]
    fn redirect_resources_are_known_and_typed() {
        let (ct, body) = redirect_resource("noop.js").expect("noop.js exists");
        assert_eq!(ct, "application/javascript");
        assert!(body.is_empty());
        let (ct, body) = redirect_resource("1x1.gif").expect("1x1.gif exists");
        assert_eq!(ct, "image/gif");
        assert_eq!(body.len(), 43);
        let (ct, body) = redirect_resource("2x2.png").expect("2x2.png exists");
        assert_eq!(ct, "image/png");
        assert_eq!(body.len(), 68);
        assert!(redirect_resource("no-such-resource").is_none());
    }

    #[test]
    fn record146_counts_cover_the_new_rule_kinds() {
        let b = blocker_with(
            "example.com##+js(abort-on-property-read, x)\n\
             example.com#?#.inner:upward(1)\n\
             example.com##.ad:style(color: red)\n",
        );
        assert_eq!(b.scriptlet_rule_count(), 1);
        assert_eq!(b.procedural_rule_count(), 1);
        assert_eq!(b.style_rule_count(), 1);
    }

    #[test]
    fn toggle_site_flips_the_document_exception() {
        let dir = std::env::temp_dir().join("pluto-blocker-test-toggle-site");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut b = blocker_with("||tracker.com^\n");
        // Blocking live before the toggle.
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_some());
        // Off: a full page URL toggles by its host; the
        // exception lands in the user file and the blocker
        // reloads, so the same tracker URL now passes on that
        // page.
        assert!(b
            .toggle_site(&dir, "https://news.example.com/article")
            .unwrap());
        assert!(std::fs::read_to_string(dir.join("user-filters.txt"))
            .unwrap()
            .contains("@@||news.example.com^$document"));
        assert!(b.is_document_disabled("https://news.example.com/article"));
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_none());
        // Another site is unaffected.
        assert!(!b.is_document_disabled("https://other.example.com/"));
        // On: the line leaves the file and blocking resumes.
        assert!(!b.toggle_site(&dir, "news.example.com").unwrap());
        assert!(!std::fs::read_to_string(dir.join("user-filters.txt"))
            .unwrap()
            .contains("@@||news.example.com^$document"));
        assert!(!b.is_document_disabled("https://news.example.com/article"));
        assert!(blocked(
            &b,
            "https://tracker.com/x.js",
            Destination::Script,
            "https://news.example.com/article"
        )
        .is_some());
        // An empty host is an error, never a garbage rule.
        assert!(b.toggle_site(&dir, "").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regex_rule_requires_closing_slash() {
        // A `/.../` rule (closing slash present) is a regex:
        // `.` matches any character. The same text without the
        // closing slash is a plain filter, where `.` is literal.
        let re = blocker_with("/tracker./$script\n");
        assert!(blocked(&re, "https://example.com/trackerX", Destination::Script, PAGE).is_some());
        let plain = blocker_with("/tracker.\n");
        assert!(blocked(&plain, "https://example.com/trackerX", Destination::Script, PAGE).is_none());
        assert!(blocked(&plain, "https://example.com/tracker.", Destination::Script, PAGE).is_some());
    }



}

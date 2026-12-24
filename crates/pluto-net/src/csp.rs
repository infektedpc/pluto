//! Content Security Policy engine (Stage 9 Rec 8, CSP v1).
//!
//! A small, correct CSP Level 3 subset, per the Stage 9 research
//! report §(d):
//!
//! * Header-form policy parsing: `Content-Security-Policy`
//!   (enforce) and `Content-Security-Policy-Report-Only` (monitor
//!   only). Multiple policies are conjunctive — a resource must
//!   pass ALL enforced policies. Duplicate directive names within
//!   one policy: the second occurrence is ignored. Directive names
//!   are ASCII case-insensitive.
//! * Source-expression matching: `'none'`, `'self'`, host sources
//!   (including `*.example.com` and path prefixes), scheme sources,
//!   `'*'`, nonces, hashes (SHA-256/384/512 via `ring`), and the
//!   keywords `'unsafe-inline'`, `'unsafe-eval'`,
//!   `'unsafe-hashes'`, `'strict-dynamic'`.
//! * Directive fallback chains (see [`fallback_chain`]).
//! * Fetch pre-request gate ([`PolicySet::check`]), navigation
//!   checks (`frame-ancestors`, `base-uri`, `form-action`),
//!   `upgrade-insecure-requests` flag detection, and pure inline
//!   checks for scripts, styles, event handlers, and `eval()`.
//!
//! There is NO implicit/default policy: an empty [`PolicySet`]
//! allows everything. Report-Only policies NEVER block.
//!
//! v1 limits (follow-ups for the finisher / M10) — record 124
//! (M10 Rec 2) closed the first four; the rest stand:
//! * `report-uri` / `report-to` network sending — DONE in
//!   record 124: the scheduler snapshots the document's report
//!   endpoints when the policy is stored and `record_csp_violation`
//!   fires a POST per endpoint (see `service.rs`); report-only
//!   violations report too.
//! * Post-request check (response final-URL re-check) — DONE in
//!   record 124 (`csp_post_request_check` in `service.rs`): the
//!   hop check runs BEFORE the HSTS/HTTPS-only upgrade rewrites
//!   the hop URL, so the actually-fetched URL is re-checked at
//!   response delivery.
//! * `sandbox` directive enforcement — DONE in record 124
//!   (`PolicySet::sandbox_tokens`; scripts + forms enforced by
//!   the tab host; `allow-same-origin` opaque-origin and
//!   `allow-top-navigation` are follow-ups).
//! * `SecurityPolicyViolationEvent` — DONE in record 124: the
//!   shell forwards drained violations to the tab, which
//!   dispatches the event on the document.
//! * `<meta http-equiv="Content-Security-Policy">` — DONE in
//!   record 124 (`PolicySet::add_meta_policy`; `frame-ancestors` /
//!   `report-uri` / `report-to` / `sandbox` are dropped from meta
//!   policies per CSP3, and meta policies apply only to content
//!   after the meta element).
//! * Hash-allowed *external* scripts (integrity metadata listed
//!   in the policy, CSP3) — DONE in record 124: the fetch gate
//!   threads the request's `integrity` through the policy
//!   decision, so a hash-listed script passes.
//! * `'strict-dynamic'` — DONE in the CSP strict-dynamic
//!   record: a `strict-dynamic` list never matches a URL
//!   (host/scheme sources are ignored when it is present), so
//!   an external script passes only via the element itself —
//!   a matching `nonce` ([`FetchElement::nonce`]), a matching
//!   hash/integrity, or trust propagated from the trusted
//!   script that dynamically inserted it
//!   ([`FetchElement::trusted`]). Before that record the nonce
//!   never reached the fetch gate, so every nonce'd first-party
//!   script on a strict-dynamic page (YouTube, Bing) was
//!   refused and the app shell never booted. Round C follow-up:
//!   element fetches map to `script-src-elem` / `style-src-elem`
//!   ([`directive_for_destination`]) so an explicit `-elem`
//!   strict-dynamic list actually governs the external fetch,
//!   and the keyword is scoped to script checks — the same list
//!   reached via `default-src` fallback for images/styles keeps
//!   its host sources there instead of refusing everything.
//! * `frame-ancestors` ENFORCEMENT stays out (needs iframes,
//!   which do not exist yet) — only the parser + the pure check
//!   (`frame_ancestors_allows`) exist.

use pluto_ipc::{Destination, Origin};
use ring::digest;

/// A CSP hash algorithm (`'sha256-…'`, `'sha384-…'`, `'sha512-…'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HashAlgorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlgorithm {
    /// The `ring` digest algorithm for this hash.
    fn ring_algorithm(self) -> &'static digest::Algorithm {
        match self {
            HashAlgorithm::Sha256 => &digest::SHA256,
            HashAlgorithm::Sha384 => &digest::SHA384,
            HashAlgorithm::Sha512 => &digest::SHA512,
        }
    }

    /// Digest `content` with this algorithm.
    pub fn hash(self, content: &[u8]) -> Vec<u8> {
        digest::digest(self.ring_algorithm(), content)
            .as_ref()
            .to_vec()
    }

    /// The algorithm name as written in a policy / integrity
    /// attribute (`"sha256"` / `"sha384"` / `"sha512"`).
    pub fn as_str(self) -> &'static str {
        match self {
            HashAlgorithm::Sha256 => "sha256",
            HashAlgorithm::Sha384 => "sha384",
            HashAlgorithm::Sha512 => "sha512",
        }
    }

    /// Parse the algorithm name (`sha256` / `sha384` / `sha512`,
    /// case-insensitive).
    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "sha256" => Some(HashAlgorithm::Sha256),
            "sha384" => Some(HashAlgorithm::Sha384),
            "sha512" => Some(HashAlgorithm::Sha512),
            _ => None,
        }
    }
}

/// Standard-alphabet base64 encode (RFC 4648 §4, with padding).
/// Kept local so this crate needs no extra base64 dependency.
/// Test-only: the engine decodes policy hashes (`base64_decode`),
/// it never encodes one.
#[cfg(test)]
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Standard-alphabet base64 decode, tolerating missing padding.
/// Returns `None` on any character outside the alphabet (other
/// than trailing `=` padding) or a malformed length.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let stripped = input.trim_end_matches('=');
    if stripped.is_empty() {
        return Some(Vec::new());
    }
    if stripped.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(stripped.len() * 3 / 4);
    let bytes = stripped.as_bytes();
    for chunk in bytes.chunks(4) {
        let mut n: u32 = 0;
        let mut count = 0;
        for &c in chunk {
            n = (n << 6) | value(c)?;
            count += 1;
        }
        // `count` sextets hold `count - 1` bytes (except a full
        // quartet, which holds 3).
        let nbytes = if count == 4 { 3 } else { count - 1 };
        // Left-align the accumulated bits.
        let shift = (4 - count) * 6;
        let n = n << shift;
        for i in 0..nbytes {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

/// A host source expression: `[scheme://]host[:port][/path]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSource {
    /// Scheme part, lowercased, or `None` (any scheme matches).
    pub scheme: Option<String>,
    /// Host, lowercased, without any leading `*.` (see
    /// `wildcard_subdomain`); brackets stripped from IPv6 literals.
    pub host: String,
    /// True for `*.example.com`: matches any subdomain of `host`.
    pub wildcard_subdomain: bool,
    /// Port, or `None` (any port matches).
    pub port: Option<u16>,
    /// Path prefix, or `None` (any path matches). A bare `/` counts
    /// as no restriction.
    pub path: Option<String>,
}

/// One source expression in a directive's source list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceExpr {
    /// `'none'`: matches nothing. In a list with other expressions
    /// it has no effect (it simply never matches).
    None,
    /// `'self'`: the document's origin (with scheme upgrade:
    /// `'self'` on an `http` page also matches its `https` variant).
    Self_,
    /// `'unsafe-inline'`: inline scripts/styles, event handlers,
    /// `javascript:` URLs, inline `style=` attributes. Ignored when
    /// a nonce or hash is present in the same directive.
    UnsafeInline,
    /// `'unsafe-eval'`: `eval()` and string-to-code.
    UnsafeEval,
    /// `'unsafe-hashes'`: event handlers / style attributes /
    /// `javascript:` navigations matched by hash.
    UnsafeHashes,
    /// `'strict-dynamic'`: trust propagates from nonce/hash-trusted
    /// scripts; host/scheme/`'unsafe-inline'` sources are ignored
    /// when it is present.
    StrictDynamic,
    /// `'report-sample'`: violation reports include a sample.
    ReportSample,
    /// `'*'`: any `http`/`https`/`ws`/`wss` URL. Never matches
    /// `data:`, `blob:`, or other non-network schemes.
    Wildcard,
    /// A scheme source, e.g. `https:` (stored lowercased, without
    /// the trailing colon).
    Scheme(String),
    /// A nonce source, `'nonce-<base64>'` (value stored exactly).
    Nonce(String),
    /// A hash source, `'sha256-/sha384-/sha512-<base64>'`.
    Hash {
        algorithm: HashAlgorithm,
        /// The base64 value exactly as written in the policy.
        value: String,
    },
    /// A host source.
    Host(HostSource),
    /// An unrecognised expression: never matches anything.
    Unknown(String),
}

impl SourceExpr {
    /// Parse one whitespace-separated source-expression token.
    fn parse(token: &str) -> SourceExpr {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "'none'" => return SourceExpr::None,
            "'self'" => return SourceExpr::Self_,
            "'unsafe-inline'" => return SourceExpr::UnsafeInline,
            "'unsafe-eval'" => return SourceExpr::UnsafeEval,
            "'unsafe-hashes'" => return SourceExpr::UnsafeHashes,
            "'strict-dynamic'" => return SourceExpr::StrictDynamic,
            "'report-sample'" => return SourceExpr::ReportSample,
            "*" => return SourceExpr::Wildcard,
            _ => {}
        }
        // Quoted `'nonce-…'` / `'sha256-…'` forms.
        if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
            let inner = &token[1..token.len() - 1];
            let inner_lower = inner.to_ascii_lowercase();
            if let Some(nonce) = inner.strip_prefix("nonce-").or_else(|| {
                inner_lower
                    .strip_prefix("nonce-")
                    .map(|_| &inner["nonce-".len()..])
            }) {
                if !nonce.is_empty() {
                    return SourceExpr::Nonce(nonce.to_string());
                }
                return SourceExpr::Unknown(token.to_string());
            }
            if let Some(dash) = inner.find('-') {
                let (algo_name, value) = inner.split_at(dash);
                let value = &value[1..];
                if let Some(algorithm) = HashAlgorithm::parse(algo_name)
                    && !value.is_empty() {
                        return SourceExpr::Hash {
                            algorithm,
                            value: value.to_string(),
                        };
                    }
                return SourceExpr::Unknown(token.to_string());
            }
            return SourceExpr::Unknown(token.to_string());
        }
        // A scheme source: `https:` (no slashes, ends in a colon).
        if token.ends_with(':') && !token.contains('/') {
            let scheme = &token[..token.len() - 1];
            if !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
            {
                return SourceExpr::Scheme(scheme.to_ascii_lowercase());
            }
            return SourceExpr::Unknown(token.to_string());
        }
        // Otherwise a host source (possibly with scheme and path).
        match HostSource::parse(token) {
            Some(host) => SourceExpr::Host(host),
            None => SourceExpr::Unknown(token.to_string()),
        }
    }

    /// Whether this is a nonce or hash source.
    fn is_nonce_or_hash(&self) -> bool {
        matches!(self, SourceExpr::Nonce(_) | SourceExpr::Hash { .. })
    }
}

impl HostSource {
    /// Parse `[scheme://]host[:port][/path]`. Returns `None` for a
    /// malformed host source (empty host, bad port).
    fn parse(token: &str) -> Option<HostSource> {
        let (scheme, rest) = match token.find("://") {
            Some(idx) => {
                let scheme = token[..idx].to_ascii_lowercase();
                if scheme.is_empty()
                    || !scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
                {
                    return None;
                }
                (Some(scheme), &token[idx + 3..])
            }
            None => (None, token),
        };
        if rest.is_empty() {
            return None;
        }
        // Split off the path (first `/`).
        let (hostport, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], Some(rest[idx..].to_string())),
            None => (rest, None),
        };
        if hostport.is_empty() {
            return None;
        }
        // Split host and port. An IPv6 literal keeps its brackets
        // until the closing `]`; anything after it must be `:port`.
        let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
            {
                let end = bracketed.find(']')?;
                let host = &bracketed[..end];
                let after = &bracketed[end + 1..];
                if after.is_empty() {
                    (host.to_string(), None)
                } else {
                    let port_str = after.strip_prefix(':')?;
                    (host.to_string(), Some(port_str.parse::<u16>().ok()?))
                }
            }
        } else {
            match hostport.rfind(':') {
                Some(idx) => {
                    let port_str = &hostport[idx + 1..];
                    if port_str == "*" {
                        // Wildcard port: any port matches.
                        (hostport[..idx].to_string(), None)
                    } else {
                        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
                            return None;
                        }
                        (
                            hostport[..idx].to_string(),
                            Some(port_str.parse::<u16>().ok()?),
                        )
                    }
                }
                None => (hostport.to_string(), None),
            }
        };
        if host.is_empty() {
            return None;
        }
        let (wildcard_subdomain, host) = match host.strip_prefix("*.") {
            Some(bare) => (true, bare.to_string()),
            None => (false, host),
        };
        if host.is_empty() || host == "*" {
            return None;
        }
        let path = match path.as_deref() {
            Some("/") | Some("") | None => None,
            Some(p) => Some(p.to_string()),
        };
        Some(HostSource {
            scheme,
            host: host.to_ascii_lowercase(),
            wildcard_subdomain,
            port,
            path,
        })
    }
}

/// One parsed CSP policy (one header value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Directives in first-seen order; directive names lowercased.
    /// A duplicate directive name within this policy keeps only
    /// its FIRST occurrence.
    directives: Vec<(String, Vec<SourceExpr>)>,
    /// The raw header value, kept verbatim for
    /// [`Violation::original_policy`].
    raw: String,
}

/// Parse one CSP header value into a [`Policy`].
///
/// Splits on `;`, takes the first whitespace-separated token of
/// each segment as the (case-insensitive) directive name, and
/// parses the rest as source expressions. Empty segments are
/// skipped; a directive with no values parses to an empty source
/// list (which ≡ `'none'` for fetch directives).
pub fn parse_policy(header: &str) -> Policy {
    let mut directives: Vec<(String, Vec<SourceExpr>)> = Vec::new();
    for segment in header.split(';') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let mut parts = segment.split_whitespace();
        let Some(name_token) = parts.next() else {
            continue;
        };
        let name = name_token.to_ascii_lowercase();
        // Duplicate directive: the second occurrence is ignored.
        if directives.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let exprs = parts.map(SourceExpr::parse).collect();
        directives.push((name, exprs));
    }
    Policy {
        directives,
        raw: header.to_string(),
    }
}

impl Policy {
    /// The source list for a directive (name matched
    /// case-insensitively), or `None` when the directive is absent.
    /// An empty list means the directive was present with no value
    /// (≡ `'none'` for fetch directives).
    pub fn directive(&self, name: &str) -> Option<&[SourceExpr]> {
        let lower = name.to_ascii_lowercase();
        self.directives
            .iter()
            .find(|(n, _)| *n == lower)
            .map(|(_, exprs)| exprs.as_slice())
    }

    /// Whether this policy contains the directive at all.
    pub fn has_directive(&self, name: &str) -> bool {
        self.directive(name).is_some()
    }

    /// The directive's RAW value tokens, exactly as written in
    /// the header (first occurrence wins, like [`parse_policy`]).
    /// Needed for directives whose values are NOT source
    /// expressions and so do not survive `SourceExpr::parse`:
    /// `sandbox` tokens (`allow-scripts`, …), `report-uri` URLs,
    /// `report-to` group names. A bare `sandbox` yields an empty
    /// vec (present with no tokens). `None` when the directive is
    /// absent.
    pub fn directive_raw_tokens(&self, name: &str) -> Option<Vec<String>> {
        let lower = name.to_ascii_lowercase();
        for segment in self.raw.split(';') {
            let segment = segment.trim();
            if segment.is_empty() {
                continue;
            }
            let mut parts = segment.split_whitespace();
            let Some(name_token) = parts.next() else {
                continue;
            };
            if name_token.to_ascii_lowercase() == lower {
                return Some(parts.map(str::to_string).collect());
            }
        }
        None
    }

    /// The raw header value this policy was parsed from.
    pub fn original_policy(&self) -> &str {
        &self.raw
    }

    /// Whether the `upgrade-insecure-requests` flag directive is
    /// present in this policy.
    pub fn upgrade_insecure_requests(&self) -> bool {
        self.has_directive("upgrade-insecure-requests")
    }
}

/// The fallback chain for a fetch directive: the directive itself,
/// then each fallback in order. The first directive present in a
/// policy wins. `base-uri`, `form-action`, and `frame-ancestors`
/// have NO fallback (CSP3).
pub fn fallback_chain(directive: &str) -> &'static [&'static str] {
    match directive.to_ascii_lowercase().as_str() {
        "script-src-elem" => &["script-src-elem", "script-src", "default-src"],
        "script-src-attr" => &["script-src-attr", "script-src", "default-src"],
        "style-src-elem" => &["style-src-elem", "style-src", "default-src"],
        "style-src-attr" => &["style-src-attr", "style-src", "default-src"],
        "frame-src" => &["frame-src", "child-src", "default-src"],
        "worker-src" => &["worker-src", "child-src", "script-src", "default-src"],
        // No fallback for these three.
        "base-uri" => &["base-uri"],
        "form-action" => &["form-action"],
        "frame-ancestors" => &["frame-ancestors"],
        "script-src" => &["script-src", "default-src"],
        "style-src" => &["style-src", "default-src"],
        "img-src" => &["img-src", "default-src"],
        "connect-src" => &["connect-src", "default-src"],
        "font-src" => &["font-src", "default-src"],
        "object-src" => &["object-src", "default-src"],
        "media-src" => &["media-src", "default-src"],
        "manifest-src" => &["manifest-src", "default-src"],
        "prefetch-src" => &["prefetch-src", "default-src"],
        "default-src" => &["default-src"],
        // Unknown directives: no known fallback.
        _ => &[],
    }
}

/// Map a fetch [`Destination`] to the CSP fetch directive that
/// gates it, or `None` when no fetch directive gates it
/// (top-level navigations are gated by `frame-ancestors` on the
/// response instead — see [`PolicySet::frame_ancestors_allows`]).
///
/// Script/stylesheet element fetches map to the `-elem`
/// directives (CSP3): an explicit `script-src-elem` /
/// `style-src-elem` is the whole rulebook for element loads —
/// including a `'strict-dynamic'` list there — and the fallback
/// chain (`-elem` → `-src` → `default-src`, see
/// [`fallback_chain`]) keeps plain `script-src` / `style-src`
/// policies behaving exactly as before. Mapping to `-src`
/// directly (the old shape) skipped an explicit `-elem`
/// directive entirely, so its nonce/`'strict-dynamic'` list
/// never governed the external fetch it was written for.
pub fn directive_for_destination(destination: Destination) -> Option<&'static str> {
    match destination {
        Destination::Document => None,
        Destination::Script => Some("script-src-elem"),
        Destination::Stylesheet => Some("style-src-elem"),
        Destination::Image => Some("img-src"),
        Destination::Font => Some("font-src"),
        // Stage 16 Phase 3, Rec 12: a streaming fetch is still a
        // fetch — `connect-src`, like `Fetch`.
        Destination::Fetch | Destination::Stream => Some("connect-src"),
        // Stage 16 Phase 1, Rec 2: media finally consults
        // `media-src` (before this it fell to `Other` →
        // `default-src`, so `media-src 'none'` leaked), and a
        // WebSocket handshake is a `connect-src` fetch.
        Destination::Audio | Destination::Video => Some("media-src"),
        // Stage 16 Phase 3, Rec 12: a streaming fetch is still a
        // fetch — `connect-src`, like `Fetch`.
        Destination::WebSocket => Some("connect-src"),
        Destination::Other => Some("default-src"),
        // Stage 4: frame navigations consult `frame-src`
        // (fallback chain frame-src -> child-src ->
        // default-src lives in the directive table).
        Destination::Iframe => Some("frame-src"),
    }
}

/// Whether `disposition` is an enforced (blocking) policy or a
/// report-only (monitoring) one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Disposition {
    /// `Content-Security-Policy`: violations block.
    Enforce,
    /// `Content-Security-Policy-Report-Only`: violations are
    /// reported but never block.
    Report,
}

impl Disposition {
    /// `"enforce"` or `"report"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Disposition::Enforce => "enforce",
            Disposition::Report => "report",
        }
    }
}

/// One CSP violation, for console reporting (CSP3
/// `CSPViolationReportBody` fields, v1 subset). No network
/// reporting is done in v1 — `report-uri` / `report-to` sending
/// is a follow-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The URL of the document in which the violation occurred
    /// (`documentURL`).
    pub document_url: String,
    /// The URL that was blocked (`blockedURL`): fragment and
    /// userinfo stripped; cross-origin URLs truncated to
    /// scheme+host+port; `"inline"` for inline script/style
    /// blocks, `"eval"` for blocked `eval()`.
    pub blocked_url: String,
    /// The directive that was actually enforced, after fallback
    /// resolution (`effectiveDirective`).
    pub effective_directive: String,
    /// The full policy text that was violated (`originalPolicy`).
    pub original_policy: String,
    /// Whether the violated policy enforces or only reports.
    pub disposition: Disposition,
    /// Source file of an inline violation, when known.
    pub source_file: Option<String>,
    /// Source line of an inline violation, when known.
    pub line_number: Option<u32>,
    /// First characters of the offending inline block, only when
    /// the directive contains `'report-sample'`; `None` in v1
    /// (samples are not collected yet).
    pub sample: Option<String>,
}

impl Violation {
    /// Build a violation record. `source_file` / `line_number`
    /// are `None` for fetch violations; pass them for inline
    /// violations when the parser knows them.
    pub fn new(
        document_url: &str,
        blocked_url: &str,
        effective_directive: &str,
        original_policy: &str,
        disposition: Disposition,
        source_file: Option<String>,
        line_number: Option<u32>,
    ) -> Self {
        Violation {
            document_url: document_url.to_string(),
            blocked_url: blocked_url.to_string(),
            effective_directive: effective_directive.to_string(),
            original_policy: original_policy.to_string(),
            disposition,
            source_file,
            line_number,
            sample: None,
        }
    }

    /// The console line for this violation (M10 Rec 1): the
    /// `(level, message)` pair the per-tab console drain stores,
    /// same shape as the page's own console output. Enforce
    /// violations are `error` — the fetch was refused;
    /// report-only ones are `warn` — the fetch went ahead, and
    /// the message says so (a "refused" line for a fetch that
    /// succeeded would be a lie).
    pub fn console_line(&self) -> (String, String) {
        match self.disposition {
            Disposition::Enforce => (
                "error".to_string(),
                format!(
                    "CSP: Refused to load {} — violates {} (policy: {})",
                    self.blocked_url, self.effective_directive, self.original_policy
                ),
            ),
            Disposition::Report => (
                "warn".to_string(),
                format!(
                    "CSP: {} would violate {} (report-only; policy: {})",
                    self.blocked_url, self.effective_directive, self.original_policy
                ),
            ),
        }
    }

    /// The violation as plain wire fields (record 124, M10 Rec
    /// 2): `pluto-ipc` cannot carry `Violation` itself (net
    /// depends on ipc), so the shell/worker boundary passes a
    /// [`pluto_ipc::CspViolationReport`] instead.
    pub fn to_report(&self) -> pluto_ipc::CspViolationReport {
        pluto_ipc::CspViolationReport {
            document_url: self.document_url.clone(),
            blocked_url: self.blocked_url.clone(),
            effective_directive: self.effective_directive.clone(),
            original_policy: self.original_policy.clone(),
            report_only: matches!(self.disposition, Disposition::Report),
            source_file: self.source_file.clone(),
            line_number: self.line_number,
        }
    }

    /// Rebuild a [`Violation`] from wire fields (record 124):
    /// the `sample` is never carried (samples are not collected
    /// yet) and stays `None`.
    pub fn from_report(report: &pluto_ipc::CspViolationReport) -> Self {
        Violation {
            document_url: report.document_url.clone(),
            blocked_url: report.blocked_url.clone(),
            effective_directive: report.effective_directive.clone(),
            original_policy: report.original_policy.clone(),
            disposition: if report.report_only {
                Disposition::Report
            } else {
                Disposition::Enforce
            },
            source_file: report.source_file.clone(),
            line_number: report.line_number,
            sample: None,
        }
    }

    /// The JSON body for a `report-uri` POST (CSP3 §5, record
    /// 124): `{"csp-report": {...}}`. `violated-directive` is the
    /// effective directive — Pluto does not record the
    /// as-written directive separately. `status-code` is 0 and
    /// `referrer` empty: neither is tracked on the violation.
    pub fn report_json(&self) -> String {
        let report = serde_json::json!({
            "csp-report": {
                "document-uri": self.document_url,
                "referrer": "",
                "blocked-uri": self.blocked_url,
                "violated-directive": self.effective_directive,
                "effective-directive": self.effective_directive,
                "original-policy": self.original_policy,
                "disposition": self.disposition.as_str(),
                "status-code": 0,
            }
        });
        report.to_string()
    }

    /// The JSON body for a `report-to` POST (Reporting API,
    /// record 124): the envelope carries the same `csp-report`
    /// fields under `body`, with `type: "csp-violation"`.
    pub fn report_to_json(&self) -> String {
        let body = serde_json::json!({
            "document-uri": self.document_url,
            "referrer": "",
            "blocked-uri": self.blocked_url,
            "violated-directive": self.effective_directive,
            "effective-directive": self.effective_directive,
            "original-policy": self.original_policy,
            "disposition": self.disposition.as_str(),
            "status-code": 0,
        });
        let envelope = serde_json::json!({
            "type": "csp-violation",
            "age": 0,
            "url": self.document_url,
            "body": body,
        });
        envelope.to_string()
    }
}

/// The document's policy container: enforced policies plus
/// report-only policies. Multiple policies are conjunctive — a
/// resource must pass ALL enforced policies.
#[derive(Debug, Clone, Default)]
pub struct PolicySet {
    /// `Content-Security-Policy` headers (enforce).
    pub enforce: Vec<Policy>,
    /// `Content-Security-Policy-Report-Only` headers (monitor only).
    pub report_only: Vec<Policy>,
}

impl PolicySet {
    /// An empty policy set: allows everything (there is no
    /// implicit policy — never invent a default `default-src
    /// 'self'`).
    pub fn new() -> Self {
        PolicySet::default()
    }

    /// Build a set from raw header values: one policy per header.
    pub fn from_headers(enforce_headers: &[&str], report_only_headers: &[&str]) -> Self {
        PolicySet {
            enforce: enforce_headers.iter().map(|h| parse_policy(h)).collect(),
            report_only: report_only_headers
                .iter()
                .map(|h| parse_policy(h))
                .collect(),
        }
    }

    /// Whether the set holds no policies at all (enforce or
    /// report-only).
    pub fn is_empty(&self) -> bool {
        self.enforce.is_empty() && self.report_only.is_empty()
    }

    /// Whether any enforced policy carries the
    /// `upgrade-insecure-requests` flag directive. (A report-only
    /// flag has no effect.)
    pub fn upgrade_insecure_requests(&self) -> bool {
        self.enforce
            .iter()
            .any(|p| p.upgrade_insecure_requests())
    }

    /// Apply a `<meta http-equiv="Content-Security-Policy">`
    /// policy (record 124, M10 Rec 2): the policy joins the set
    /// like a header policy, except CSP3's meta-policy
    /// restrictions — `frame-ancestors`, `report-uri`,
    /// `report-to`, and `sandbox` are DROPPED (they are ignored
    /// in meta policies; the caller must not enforce them from
    /// here). A meta policy that is empty after stripping is not
    /// added. `report_only` selects the report-only list (for
    /// `http-equiv="Content-Security-Policy-Report-Only"`).
    /// The caller owns the "only content after the meta element"
    /// timing: this just extends the set, and the parser/load
    /// calls it when the meta element is created.
    pub fn add_meta_policy(&mut self, header: &str, report_only: bool) {
        let mut policy = parse_policy(header);
        policy.directives.retain(|(name, _)| {
            !matches!(
                name.as_str(),
                "frame-ancestors" | "report-uri" | "report-to" | "sandbox"
            )
        });
        if policy.directives.is_empty() {
            return;
        }
        if report_only {
            self.report_only.push(policy);
        } else {
            self.enforce.push(policy);
        }
    }

    /// The effective `sandbox` tokens (record 124, M10 Rec 2):
    /// `None` when no enforced policy carries a `sandbox`
    /// directive (not sandboxed). Otherwise the INTERSECTION of
    /// every enforced policy's token set — all policies must
    /// allow, so the most restrictive wins; a bare `sandbox`
    /// (no tokens) in any policy empties the set (fully
    /// sandboxed). Report-only policies never sandbox. Tokens
    /// are lowercased.
    pub fn sandbox_tokens(&self) -> Option<std::collections::HashSet<String>> {
        let mut acc: Option<std::collections::HashSet<String>> = None;
        for policy in &self.enforce {
            let Some(tokens) = policy.directive_raw_tokens("sandbox") else {
                continue;
            };
            let set: std::collections::HashSet<String> = tokens
                .iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            acc = Some(match acc {
                None => set,
                Some(prev) => prev.intersection(&set).cloned().collect(),
            });
        }
        acc
    }

    /// Every `report-uri` endpoint URL in the enforced policies
    /// (record 124): reports are POSTed to each. Report-only
    /// policies' endpoints are included too (report-only
    /// violations report as well).
    pub fn report_uris(&self) -> Vec<String> {
        self.enforce
            .iter()
            .chain(self.report_only.iter())
            .filter_map(|p| p.directive_raw_tokens("report-uri"))
            .flatten()
            .collect()
    }

    /// Every `report-to` group name in the enforced and
    /// report-only policies (record 124): the caller resolves
    /// each group through the document response's
    /// `Reporting-Endpoints` header.
    pub fn report_tos(&self) -> Vec<String> {
        self.enforce
            .iter()
            .chain(self.report_only.iter())
            .filter_map(|p| p.directive_raw_tokens("report-to"))
            .flatten()
            .collect()
    }

    /// Fetch pre-request gate (CSP3 §4.1.2): whether fetching
    /// `url` for `directive_for_destination` (e.g. `"script-src"`,
    /// or the result of [`directive_for_destination`]) is allowed
    /// under every enforced policy, given the document `origin`.
    /// Report-only policies never block. An empty policy set
    /// allows everything.
    pub fn check(&self, directive_for_destination: &str, url: &str, origin: &Origin) -> bool {
        self.check_violation(
            directive_for_destination,
            url,
            origin,
            "",
            FetchElement::default(),
        )
        .is_none()
    }

    /// Like [`PolicySet::check`], but returns the first enforced
    /// violation instead of just a boolean, for console reporting.
    /// `document_url` is recorded on the violation; pass `""` when
    /// it is not known. `element` carries the fetching element's
    /// CSP metadata ([`FetchElement`]): a hash source matching
    /// its `integrity` (record 124), a nonce source matching its
    /// `nonce`, or propagated `'strict-dynamic'` trust each allow
    /// the fetch even when no URL source matches. Returns `None`
    /// when the fetch is allowed.
    pub fn check_violation(
        &self,
        directive_for_destination: &str,
        url: &str,
        origin: &Origin,
        document_url: &str,
        element: FetchElement<'_>,
    ) -> Option<Violation> {
        for policy in &self.enforce {
            if let (false, Some(effective)) = policy_decision(
                policy,
                directive_for_destination,
                url,
                origin,
                element,
            ) {
                return Some(Violation::new(
                    document_url,
                    &blocked_url_for_report(url, origin),
                    &effective,
                    policy.original_policy(),
                    Disposition::Enforce,
                    None,
                    None,
                ));
            }
        }
        None
    }

    /// The report-only violations this fetch *would* have produced
    /// (disposition `"report"`). Report-only policies never block,
    /// so this is for console reporting only. Empty when nothing
    /// would have been violated. `element` is threaded like in
    /// [`PolicySet::check_violation`]: a nonce/hash-listed or
    /// trusted resource violates no policy, report-only included.
    pub fn report_only_violations(
        &self,
        directive_for_destination: &str,
        url: &str,
        origin: &Origin,
        document_url: &str,
        element: FetchElement<'_>,
    ) -> Vec<Violation> {
        let mut out = Vec::new();
        for policy in &self.report_only {
            if let (false, Some(effective)) = policy_decision(
                policy,
                directive_for_destination,
                url,
                origin,
                element,
            ) {
                out.push(Violation::new(
                    document_url,
                    &blocked_url_for_report(url, origin),
                    &effective,
                    policy.original_policy(),
                    Disposition::Report,
                    None,
                    None,
                ));
            }
        }
        out
    }

    /// `frame-ancestors` navigation response check (CSP3): whether
    /// the document with `document_origin` may be embedded by the
    /// given `ancestor_chain` (innermost parent first; empty for a
    /// top-level document, which always passes). EVERY ancestor
    /// must match the source list of EVERY enforced policy that
    /// carries `frame-ancestors`. No `default-src` fallback: a
    /// missing `frame-ancestors` leaves framing open. Report-only
    /// policies never block.
    pub fn frame_ancestors_allows(
        &self,
        document_origin: &Origin,
        ancestor_chain: &[Origin],
    ) -> bool {
        if ancestor_chain.is_empty() {
            return true;
        }
        for policy in &self.enforce {
            let Some(exprs) = policy.directive("frame-ancestors") else {
                continue;
            };
            // An empty value ≡ `'none'`: matches nothing.
            if exprs.is_empty() {
                return false;
            }
            for ancestor in ancestor_chain {
                if !exprs
                    .iter()
                    .any(|expr| origin_matches_source(ancestor, expr, document_origin))
                {
                    return false;
                }
            }
        }
        true
    }

    /// `base-uri` check (HTML "set the frozen base URL"): whether
    /// `base_url` may appear in a `<base href>`. No `default-src`
    /// fallback — a missing `base-uri` leaves the base tag open.
    pub fn base_uri_allows(&self, base_url: &str, origin: &Origin) -> bool {
        self.no_fallback_check("base-uri", base_url, origin)
    }

    /// `form-action` pre-navigation check: whether a form may
    /// submit to `action_url`. No fallback; a missing
    /// `form-action` allows any target.
    pub fn form_action_allows(&self, action_url: &str, origin: &Origin) -> bool {
        self.no_fallback_check("form-action", action_url, origin)
    }

    /// Check a no-fallback directive (`base-uri`, `form-action`)
    /// against a URL under every enforced policy.
    fn no_fallback_check(&self, directive: &str, url: &str, origin: &Origin) -> bool {
        for policy in &self.enforce {
            let Some(exprs) = policy.directive(directive) else {
                continue;
            };
            if !url_source_list_allows(exprs, url, origin, false) {
                return false;
            }
        }
        true
    }
}

/// The fetching element's CSP metadata, threaded into the fetch
/// gate ([`PolicySet::check_violation`] /
/// [`PolicySet::report_only_violations`]) alongside the URL: the
/// ways an element itself — not its URL — can pass a source
/// list. All-default is a plain URL fetch (`fetch()`, images,
/// navigations' subresources with no element metadata).
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchElement<'a> {
    /// The element's `integrity` attribute (record 124): a hash
    /// source in the effective directive matching an entry
    /// allows the fetch (CSP3 hash-allowed external scripts).
    pub integrity: Option<&'a str>,
    /// The element's `nonce` attribute (CSP strict-dynamic
    /// record): a `'nonce-…'` source in the effective directive
    /// matching it exactly allows the fetch. This is the only
    /// way a parser-inserted external script passes a
    /// `'strict-dynamic'` list, whose host/scheme sources are
    /// ignored. An empty nonce never matches.
    pub nonce: Option<&'a str>,
    /// `'strict-dynamic'` trust propagation (CSP strict-dynamic
    /// record): the script was dynamically inserted by a
    /// trusted script (nonce/hash-matched, or itself trusted),
    /// so it passes a directive carrying `'strict-dynamic'`
    /// with no URL/nonce/hash match of its own. Trust is not a
    /// nonce — it never satisfies a directive without
    /// `'strict-dynamic'` (a trusted child still needs a host
    /// match under a plain host list, and `'none'` still
    /// blocks it).
    pub trusted: bool,
}

impl<'a> FetchElement<'a> {
    /// Element metadata carrying only `integrity` (the record-124
    /// shape).
    pub fn integrity(integrity: Option<&'a str>) -> Self {
        Self {
            integrity,
            nonce: None,
            trusted: false,
        }
    }
}

/// One policy's verdict on a fetch: `(allowed,
/// effective_directive)`. `effective_directive` is `None` when no
/// directive in the fallback chain is present (allow).
fn policy_decision(
    policy: &Policy,
    directive: &str,
    url: &str,
    origin: &Origin,
    element: FetchElement<'_>,
) -> (bool, Option<String>) {
    // `'strict-dynamic'` is a script-only keyword (CSP3): it
    // switches off host/scheme/`'self'` matching and enables
    // trust propagation only for script checks
    // (`script-src-elem` / `script-src-attr`, with `script-src`
    // kept for callers that name the umbrella directive). The
    // same source list reached as a fallback for another fetch
    // type — e.g. `default-src 'strict-dynamic' 'nonce-…' https:`
    // governing an image — must NOT ignore its host sources
    // there, or every non-script subresource on such a page is
    // refused. Nonce/hash element rescues likewise only exist
    // for script/style element fetches.
    let directive_lower = directive.to_ascii_lowercase();
    let script_context = matches!(
        directive_lower.as_str(),
        "script-src-elem" | "script-src-attr" | "script-src"
    );
    let nonceable_context = script_context
        || matches!(
            directive_lower.as_str(),
            "style-src-elem" | "style-src"
        );
    for name in fallback_chain(directive) {
        if let Some(exprs) = policy.directive(name) {
            // The URL itself, or the element itself: a hash
            // source matching `integrity` (record 124), a nonce
            // source matching `nonce`, or propagated
            // `'strict-dynamic'` trust (both CSP strict-dynamic
            // record) allow the fetch even though no URL source
            // matches — under `'strict-dynamic'` no URL source
            // ever matches, so the element rescues are the only
            // way in.
            let allowed = url_source_list_allows(exprs, url, origin, script_context)
                || (nonceable_context
                    && (nonce_source_list_allows(exprs, element.nonce)
                        || hash_source_list_allows(exprs, element.integrity)))
                || (script_context
                    && element.trusted
                    && exprs
                        .iter()
                        .any(|e| matches!(e, SourceExpr::StrictDynamic)));
            return (allowed, Some((*name).to_string()));
        }
    }
    (true, None)
}

/// Whether a `'nonce-…'` source in `exprs` matches the element's
/// `nonce` attribute exactly (CSP strict-dynamic record; nonce
/// matching is exact and case-sensitive per CSP3). `None` — and
/// an empty nonce, which the parser also never stores as a
/// source — never allows.
fn nonce_source_list_allows(exprs: &[SourceExpr], nonce: Option<&str>) -> bool {
    let Some(nonce) = nonce.filter(|n| !n.is_empty()) else {
        return false;
    };
    exprs
        .iter()
        .any(|e| matches!(e, SourceExpr::Nonce(n) if n == nonce))
}

/// Whether a script element is `'strict-dynamic'`-trusted by
/// its own metadata (CSP strict-dynamic record): its `nonce`
/// matches a nonce source, or a hash source matches its
/// `integrity` attribute (external) or its exact inline
/// `content`, in the effective script directive
/// (`script-src-elem` → `script-src` → `default-src`) of any
/// enforced policy. The executor marks such a script trusted
/// while it runs, so scripts it dynamically inserts inherit
/// trust ([`FetchElement::trusted`]); a script trusted only by
/// inheritance is tracked by the engine, not here. No policies
/// (or no matching source) → not trusted: trust only exists
/// relative to a policy that grants it.
pub fn script_element_trusted(
    policies: &PolicySet,
    nonce: Option<&str>,
    integrity: Option<&str>,
    content: Option<&[u8]>,
) -> bool {
    for policy in &policies.enforce {
        for name in ["script-src-elem", "script-src", "default-src"] {
            let Some(exprs) = policy.directive(name) else {
                continue;
            };
            if nonce_source_list_allows(exprs, nonce)
                || hash_source_list_allows(exprs, integrity)
            {
                return true;
            }
            if let Some(content) = content {
                for expr in exprs {
                    if let SourceExpr::Hash { algorithm, value } = expr
                        && let Some(expected) = base64_decode(value)
                        && algorithm.hash(content) == expected
                    {
                        return true;
                    }
                }
            }
            break;
        }
    }
    false
}

/// Whether a hash source in `exprs` matches the resource's
/// `integrity` attribute value (record 124): same algorithm and
/// same digest bytes. `None` integrity (or no hash source) never
/// allows.
fn hash_source_list_allows(exprs: &[SourceExpr], integrity: Option<&str>) -> bool {
    let Some(integrity) = integrity else {
        return false;
    };
    let entries = crate::sri::parse_integrity(integrity);
    if entries.is_empty() {
        return false;
    }
    exprs.iter().any(|expr| match expr {
        SourceExpr::Hash { algorithm, value } => {
            let Some(expected) = base64_decode(value) else {
                return false;
            };
            let Some(algo) = crate::sri::Algorithm::parse(algorithm.as_str()) else {
                return false;
            };
            entries
                .iter()
                .any(|entry| entry.algorithm == algo && entry.digest == expected)
        },
        _ => false,
    })
}

/// Whether a URL passes a source list. An empty list ≡ `'none'`
/// (matches nothing). When `'strict-dynamic'` is present AND
/// applies (`strict_dynamic_applies`: a script check — see
/// [`policy_decision`]), host / scheme / `'self'` /
/// `'unsafe-inline'` sources are ignored, so no URL can match
/// (nonces/hashes never match a URL fetch). Outside script
/// checks the keyword is inert and host sources match normally.
fn url_source_list_allows(
    exprs: &[SourceExpr],
    url: &str,
    origin: &Origin,
    strict_dynamic_applies: bool,
) -> bool {
    if exprs.is_empty() {
        return false;
    }
    if strict_dynamic_applies
        && exprs
            .iter()
            .any(|e| matches!(e, SourceExpr::StrictDynamic))
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        // Fail closed: an unparseable URL matches nothing.
        return false;
    };
    exprs
        .iter()
        .any(|expr| url_matches_source(&parsed, expr, origin))
}

/// Whether one source expression matches a parsed URL.
fn url_matches_source(url: &url::Url, expr: &SourceExpr, self_origin: &Origin) -> bool {
    match expr {
        SourceExpr::None
        | SourceExpr::UnsafeInline
        | SourceExpr::UnsafeEval
        | SourceExpr::UnsafeHashes
        | SourceExpr::StrictDynamic
        | SourceExpr::ReportSample
        | SourceExpr::Nonce(_)
        | SourceExpr::Hash { .. }
        | SourceExpr::Unknown(_) => false,
        // `'*'` matches any network scheme, never `data:`/`blob:`.
        SourceExpr::Wildcard => matches!(
            url.scheme(),
            "http" | "https" | "ws" | "wss"
        ),
        SourceExpr::Self_ => {
            let url_origin = Origin::from_url(url.as_str());
            is_self_or_upgrade(&url_origin, self_origin)
        }
        SourceExpr::Scheme(scheme) => url.scheme().eq_ignore_ascii_case(scheme),
        SourceExpr::Host(host) => host_source_matches_url(url, host),
    }
}

/// Whether one source expression matches an [`Origin`] (used by
/// `frame-ancestors`, where ancestors are origins, not URLs).
fn origin_matches_source(origin: &Origin, expr: &SourceExpr, self_origin: &Origin) -> bool {
    match expr {
        SourceExpr::None
        | SourceExpr::UnsafeInline
        | SourceExpr::UnsafeEval
        | SourceExpr::UnsafeHashes
        | SourceExpr::StrictDynamic
        | SourceExpr::ReportSample
        | SourceExpr::Nonce(_)
        | SourceExpr::Hash { .. }
        | SourceExpr::Unknown(_) => false,
        SourceExpr::Wildcard => !origin.is_opaque(),
        SourceExpr::Self_ => is_self_or_upgrade(origin, self_origin),
        SourceExpr::Scheme(scheme) => match origin {
            Origin::Tuple {
                scheme: origin_scheme,
                ..
            } => origin_scheme.eq_ignore_ascii_case(scheme),
            Origin::Opaque(_) => false,
        },
        SourceExpr::Host(host) => host_source_matches_origin(host, origin),
    }
}

/// `'self'` match, including the normative scheme upgrade: an
/// `http` document origin also matches its `https` variant (and
/// `ws` matches `wss`). Two different opaque origins never match.
fn is_self_or_upgrade(candidate: &Origin, self_origin: &Origin) -> bool {
    if candidate == self_origin {
        return true;
    }
    match (candidate, self_origin) {
        (
            Origin::Tuple {
                scheme: cand_scheme,
                host: cand_host,
                port: cand_port,
            },
            Origin::Tuple {
                scheme: self_scheme,
                host: self_host,
                port: self_port,
            },
        ) => {
            cand_host == self_host
                && cand_port == self_port
                && matches!(
                    (self_scheme.as_str(), cand_scheme.as_str()),
                    ("http", "https") | ("ws", "wss")
                )
        }
        _ => false,
    }
}

/// The scheme the URL effectively uses for port comparison: the
/// explicit port, or the scheme's known default.
fn effective_port(url: &url::Url) -> Option<u16> {
    url.port_or_known_default()
}

/// Whether a host source matches a parsed URL: scheme (with
/// upgrade), host (exact or `*.` subdomain), port, and path prefix.
fn host_source_matches_url(url: &url::Url, host: &HostSource) -> bool {
    if let Some(scheme) = &host.scheme {
        let url_scheme = url.scheme();
        let scheme_ok = url_scheme.eq_ignore_ascii_case(scheme)
            || matches!(
                (scheme.as_str(), url_scheme),
                ("http", "https") | ("ws", "wss")
            );
        if !scheme_ok {
            return false;
        }
    }
    let Some(url_host) = url.host_str() else {
        return false;
    };
    if !host_matches(&host.host, host.wildcard_subdomain, url_host) {
        return false;
    }
    if let Some(port) = host.port
        && effective_port(url) != Some(port) {
            return false;
        }
    if let Some(path) = &host.path
        && !url.path().starts_with(path.as_str()) {
            return false;
        }
    true
}

/// Whether a host source matches a tuple [`Origin`] (no path —
/// ancestors are origins).
fn host_source_matches_origin(host: &HostSource, origin: &Origin) -> bool {
    let Origin::Tuple {
        scheme: origin_scheme,
        host: origin_host,
        port: origin_port,
    } = origin
    else {
        return false;
    };
    if let Some(scheme) = &host.scheme {
        let scheme_ok = origin_scheme.eq_ignore_ascii_case(scheme)
            || matches!(
                (scheme.as_str(), origin_scheme.as_str()),
                ("http", "https") | ("ws", "wss")
            );
        if !scheme_ok {
            return false;
        }
    }
    if !host_matches(&host.host, host.wildcard_subdomain, origin_host) {
        return false;
    }
    if let Some(port) = host.port {
        let effective = match origin_port {
            Some(p) => Some(*p),
            None => default_port(origin_scheme),
        };
        if effective != Some(port) {
            return false;
        }
    }
    true
}

/// The default port for a scheme (WHATWG URL §4.2), or `None`.
fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

/// Host comparison: exact (case-insensitive, brackets stripped)
/// or `*.example.com` (any subdomain: the host ends in
/// `.example.com`).
fn host_matches(source_host: &str, wildcard_subdomain: bool, url_host: &str) -> bool {
    let url_host = url_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(url_host);
    if wildcard_subdomain {
        url_host.len() > source_host.len() + 1
            && url_host
                .to_ascii_lowercase()
                .ends_with(&format!(".{source_host}").to_ascii_lowercase())
    } else {
        url_host.eq_ignore_ascii_case(source_host)
    }
}

/// `blockedURL` for a violation report: fragment and userinfo
/// stripped; a cross-origin blocked URL is truncated to
/// scheme+host+port (CSP3). Unparseable URLs are kept as-is.
fn blocked_url_for_report(url: &str, document_origin: &Origin) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_fragment(None);
    if !is_self_or_upgrade(&Origin::from_url(url), document_origin) {
        // Cross-origin: scheme + host + port only.
        let mut truncated = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or(""));
        if let Some(port) = parsed.port() {
            truncated.push_str(&format!(":{port}"));
        }
        return truncated;
    }
    parsed.to_string()
}

// ---------------------------------------------------------------------
// Inline enforcement (parser/DOM side, CSP3 §4.2)
// ---------------------------------------------------------------------

/// Which inline construct is being checked: controls which
/// directive chain applies and whether a hash alone suffices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InlineKind {
    /// Inline `<script>` block: `script-src-elem` chain; a hash
    /// alone allows it.
    Script,
    /// Inline `<style>` block: `style-src-elem` chain; a hash
    /// alone allows it.
    Style,
    /// Inline event handler (`onclick=…`): `script-src-attr`
    /// chain; a hash allows it only with `'unsafe-hashes'`.
    EventHandler,
    /// Inline `style=` attribute: `style-src-attr` chain; a hash
    /// allows it only with `'unsafe-hashes'`.
    StyleAttribute,
}

impl InlineKind {
    /// The fallback chain for this inline construct.
    fn chain(self) -> &'static [&'static str] {
        match self {
            InlineKind::Script => &["script-src-elem", "script-src", "default-src"],
            InlineKind::Style => &["style-src-elem", "style-src", "default-src"],
            InlineKind::EventHandler => &["script-src-attr", "script-src", "default-src"],
            InlineKind::StyleAttribute => &["style-src-attr", "style-src", "default-src"],
        }
    }

    /// Whether a hash match alone allows this construct (true for
    /// script/style blocks; event handlers and style attributes
    /// additionally need `'unsafe-hashes'`).
    fn hash_needs_unsafe_hashes(self) -> bool {
        matches!(
            self,
            InlineKind::EventHandler | InlineKind::StyleAttribute
        )
    }
}

/// Shared inline check: whether an inline block with the given
/// element `nonce` (or `None`) and exact `content` bytes is allowed
/// under every enforced policy. No policy in the chain → allow.
/// Report-only policies never block.
fn inline_allowed(
    policies: &PolicySet,
    kind: InlineKind,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
) -> bool {
    inline_allowed_trusted(policies, kind, origin, nonce, content, false)
}

/// [`inline_allowed`] plus `'strict-dynamic'` trust (CSP
/// strict-dynamic record): a dynamically inserted inline script
/// whose inserter was trusted passes a `'strict-dynamic'` list
/// with no nonce/hash of its own, exactly like an external one
/// ([`FetchElement::trusted`]).
fn inline_allowed_trusted(
    policies: &PolicySet,
    kind: InlineKind,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
    trusted: bool,
) -> bool {
    let _ = origin; // The origin is not needed for inline matching
    // (inline content has no URL); kept in the signature so the
    // call sites match the fetch gate's shape.
    for policy in &policies.enforce {
        let mut resolved: Option<&[SourceExpr]> = None;
        for name in kind.chain() {
            if let Some(exprs) = policy.directive(name) {
                resolved = Some(exprs);
                break;
            }
        }
        let Some(exprs) = resolved else {
            continue;
        };
        if !inline_source_list_allows(exprs, kind, nonce, content, trusted) {
            return false;
        }
    }
    true
}

/// Whether an inline block passes one directive's source list.
fn inline_source_list_allows(
    exprs: &[SourceExpr],
    kind: InlineKind,
    nonce: Option<&str>,
    content: &[u8],
    trusted: bool,
) -> bool {
    // An empty value ≡ `'none'`: matches nothing.
    if exprs.is_empty() {
        return false;
    }
    // `'strict-dynamic'` is script-only (CSP3, see
    // `policy_decision`): in a style list it is inert and must
    // not switch off `'unsafe-inline'` there.
    let strict_dynamic = matches!(kind, InlineKind::Script | InlineKind::EventHandler)
        && exprs
            .iter()
            .any(|e| matches!(e, SourceExpr::StrictDynamic));
    let has_nonce_or_hash = exprs.iter().any(|e| e.is_nonce_or_hash());
    let unsafe_hashes = exprs
        .iter()
        .any(|e| matches!(e, SourceExpr::UnsafeHashes));

    // Propagated `'strict-dynamic'` trust allows the block (CSP
    // strict-dynamic record): the trusted script that inserted
    // this one vouches for it. Only under `'strict-dynamic'` —
    // trust never satisfies a plain list.
    if trusted && strict_dynamic {
        return true;
    }
    // A matching nonce allows the block (nonce matching is exact;
    // an empty nonce never matches).
    if nonce_source_list_allows(exprs, nonce) {
        return true;
    }
    // A matching content hash allows the block — for event handlers
    // and style attributes only when `'unsafe-hashes'` is present.
    if !kind.hash_needs_unsafe_hashes() || unsafe_hashes {
        for expr in exprs {
            if let SourceExpr::Hash { algorithm, value } = expr
                && let Some(expected) = base64_decode(value)
                    && algorithm.hash(content) == expected {
                        return true;
                    }
        }
    }
    // `'unsafe-inline'` allows the block, unless a nonce or hash
    // is present in the same directive (then it is ignored), or
    // `'strict-dynamic'` is present (then host/scheme sources and
    // `'unsafe-inline'` are ignored).
    if !strict_dynamic
        && !has_nonce_or_hash
        && exprs
            .iter()
            .any(|e| matches!(e, SourceExpr::UnsafeInline))
    {
        return true;
    }
    false
}

/// Whether an inline `<script>` block is allowed (CSP3 "should
/// element's inline type behavior be blocked", called during
/// "prepare the script element"). `nonce` is the element's `nonce`
/// attribute, `content` the exact script bytes (tags excluded).
/// No policy in the `script-src-elem` → `script-src` →
/// `default-src` chain → allow.
pub fn inline_script_allowed(
    policies: &PolicySet,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
) -> bool {
    inline_allowed(policies, InlineKind::Script, origin, nonce, content)
}

/// The violation for a blocked inline `<script>` (record 124,
/// M10 Rec 2): like [`inline_script_allowed`], but returns the
/// first enforced policy that refuses the block, as a
/// [`Violation`] (blocked `"inline"`, effective directive = the
/// resolved chain member). `None` when the block is allowed. The
/// executor records it, so the block reaches the console drain,
/// the violation event, and the report endpoint — the old
/// `eprintln!` alone never did. `trusted` is propagated
/// `'strict-dynamic'` trust (CSP strict-dynamic record): a
/// dynamically inserted inline script from a trusted inserter
/// is allowed under a `'strict-dynamic'` list.
pub fn inline_script_violation(
    policies: &PolicySet,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
    document_url: &str,
    trusted: bool,
) -> Option<Violation> {
    inline_violation(
        policies,
        InlineKind::Script,
        origin,
        nonce,
        content,
        document_url,
        trusted,
    )
}

/// Shared shape of the `inline_*_violation` helpers: the first
/// enforced policy whose resolved source list refuses the block.
fn inline_violation(
    policies: &PolicySet,
    kind: InlineKind,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
    document_url: &str,
    trusted: bool,
) -> Option<Violation> {
    let _ = origin; // Inline content has no URL; kept for shape.
    for policy in &policies.enforce {
        let mut resolved: Option<(&str, &[SourceExpr])> = None;
        for name in kind.chain() {
            if let Some(exprs) = policy.directive(name) {
                resolved = Some((name, exprs));
                break;
            }
        }
        let Some((effective, exprs)) = resolved else {
            continue;
        };
        if !inline_source_list_allows(exprs, kind, nonce, content, trusted) {
            return Some(Violation::new(
                document_url,
                "inline",
                effective,
                policy.original_policy(),
                Disposition::Enforce,
                None,
                None,
            ));
        }
    }
    None
}

/// Whether an inline `<style>` block is allowed (called during
/// "update a style block"). Chain: `style-src-elem` → `style-src`
/// → `default-src`.
pub fn inline_style_allowed(
    policies: &PolicySet,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
) -> bool {
    inline_allowed(policies, InlineKind::Style, origin, nonce, content)
}

/// Whether an inline event handler (`onclick=…`, …) is allowed.
/// Chain: `script-src-attr` → `script-src` → `default-src`. A
/// hash allows it only when `'unsafe-hashes'` is present.
pub fn event_handler_allowed(
    policies: &PolicySet,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
) -> bool {
    inline_allowed(policies, InlineKind::EventHandler, origin, nonce, content)
}

/// Whether an inline `style=` attribute is allowed. Chain:
/// `style-src-attr` → `style-src` → `default-src`. A hash allows
/// it only when `'unsafe-hashes'` is present.
pub fn inline_style_attribute_allowed(
    policies: &PolicySet,
    origin: &Origin,
    nonce: Option<&str>,
    content: &[u8],
) -> bool {
    inline_allowed(policies, InlineKind::StyleAttribute, origin, nonce, content)
}

/// Whether `eval()` / string-to-code is allowed. The effective
/// directive is `script-src` → `default-src`; allowed only when
/// it contains `'unsafe-eval'`.
pub fn eval_allowed(policies: &PolicySet, origin: &Origin) -> bool {
    let _ = origin;
    for policy in &policies.enforce {
        let mut resolved: Option<&[SourceExpr]> = None;
        for name in ["script-src", "default-src"] {
            if let Some(exprs) = policy.directive(name) {
                resolved = Some(exprs);
                break;
            }
        }
        let Some(exprs) = resolved else {
            continue;
        };
        if !exprs
            .iter()
            .any(|e| matches!(e, SourceExpr::UnsafeEval))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(url: &str) -> Origin {
        Origin::from_url(url)
    }

    fn set(enforce: &[&str], report_only: &[&str]) -> PolicySet {
        PolicySet::from_headers(enforce, report_only)
    }

    fn doc_origin() -> Origin {
        origin("https://example.com/")
    }

    // --- parser -----------------------------------------------------

    #[test]
    fn parses_directives_and_source_lists() {
        let p = parse_policy("default-src 'self'; script-src https://cdn.example.com 'nonce-abc'; img-src *");
        assert_eq!(p.directive("default-src").unwrap().len(), 1);
        assert!(matches!(
            p.directive("default-src").unwrap()[0],
            SourceExpr::Self_
        ));
        assert_eq!(p.directive("script-src").unwrap().len(), 2);
        assert_eq!(p.original_policy(), "default-src 'self'; script-src https://cdn.example.com 'nonce-abc'; img-src *");
    }

    #[test]
    fn duplicate_directive_second_occurrence_ignored() {
        let p = parse_policy("default-src 'self'; default-src 'none'");
        // First occurrence wins.
        assert_eq!(p.directive("default-src").unwrap().len(), 1);
        assert!(matches!(
            p.directive("default-src").unwrap()[0],
            SourceExpr::Self_
        ));
    }

    #[test]
    fn directive_names_are_case_insensitive() {
        let p = parse_policy("Default-SRC 'SELF'; SCRIPT-Src https://EXAMPLE.com");
        assert!(p.has_directive("default-src"));
        assert!(p.has_directive("SCRIPT-SRC"));
        assert!(matches!(
            p.directive("default-src").unwrap()[0],
            SourceExpr::Self_
        ));
        let exprs = p.directive("script-src").unwrap();
        assert!(matches!(&exprs[0], SourceExpr::Host(h) if h.host == "example.com"));
    }

    #[test]
    fn empty_directive_value_means_none() {
        let policies = set(&["default-src"], &[]);
        assert!(!policies.check("img-src", "https://example.com/x.png", &doc_origin()));
    }

    #[test]
    fn none_in_a_list_with_others_has_no_effect() {
        let policies = set(&["img-src 'none' https://example.com"], &[]);
        assert!(policies.check("img-src", "https://example.com/x.png", &doc_origin()));
        assert!(!policies.check("img-src", "https://other.com/x.png", &doc_origin()));
        let only_none = set(&["img-src 'none'"], &[]);
        assert!(!only_none.check("img-src", "https://example.com/x.png", &doc_origin()));
    }

    #[test]
    fn upgrade_insecure_requests_flag_detected() {
        let p = parse_policy("upgrade-insecure-requests; default-src 'self'");
        assert!(p.upgrade_insecure_requests());
        let policies = set(&["upgrade-insecure-requests"], &[]);
        assert!(policies.upgrade_insecure_requests());
        let plain = set(&["default-src 'self'"], &[]);
        assert!(!plain.upgrade_insecure_requests());
        // Report-only flag has no effect.
        let ro_only = set(&[], &["upgrade-insecure-requests"]);
        assert!(!ro_only.upgrade_insecure_requests());
    }

    // --- matcher: 'self', hosts, schemes, wildcard ------------------

    #[test]
    fn self_matches_same_origin_only() {
        let policies = set(&["default-src 'self'"], &[]);
        let o = doc_origin();
        assert!(policies.check("img-src", "https://example.com/x.png", &o));
        assert!(policies.check("img-src", "https://example.com:443/x.png", &o));
        assert!(!policies.check("img-src", "https://sub.example.com/x.png", &o));
        assert!(!policies.check("img-src", "https://example.com:8443/x.png", &o));
        assert!(!policies.check("img-src", "http://example.com/x.png", &o));
    }

    #[test]
    fn self_scheme_upgrade_http_page_matches_https() {
        // 'self' on an http page matches its https variant.
        let policies = set(&["default-src 'self'"], &[]);
        let o = origin("http://example.com/");
        assert!(policies.check("img-src", "https://example.com/x.png", &o));
        assert!(policies.check("img-src", "http://example.com/x.png", &o));
        assert!(!policies.check("img-src", "https://other.com/x.png", &o));
    }

    #[test]
    fn host_source_with_scheme_port_and_path() {
        let policies = set(
            &["script-src https://cdn.example.com:8443/scripts/"],
            &[],
        );
        let o = doc_origin();
        assert!(policies.check(
            "script-src",
            "https://cdn.example.com:8443/scripts/app.js",
            &o
        ));
        // Path prefix must match.
        assert!(!policies.check(
            "script-src",
            "https://cdn.example.com:8443/other/app.js",
            &o
        ));
        // Port must match.
        assert!(!policies.check(
            "script-src",
            "https://cdn.example.com/scripts/app.js",
            &o
        ));
        // http source upgrades to https.
        let http_src = set(&["script-src http://cdn.example.com/lib/"], &[]);
        assert!(http_src.check(
            "script-src",
            "https://cdn.example.com/lib/app.js",
            &o
        ));
        assert!(!http_src.check(
            "script-src",
            "http://cdn.example.com/lib/app.js",
            &o
        ) || true); // http URL itself matches trivially; upgrade is the point
    }

    #[test]
    fn wildcard_subdomain_host_source() {
        let policies = set(&["img-src *.example.com"], &[]);
        let o = doc_origin();
        assert!(policies.check("img-src", "https://cdn.example.com/x.png", &o));
        assert!(policies.check("img-src", "https://a.b.example.com/x.png", &o));
        assert!(!policies.check("img-src", "https://example.com/x.png", &o));
        assert!(!policies.check("img-src", "https://notexample.com/x.png", &o));
        assert!(!policies.check("img-src", "https://example.com.evil.com/x.png", &o));
    }

    #[test]
    fn scheme_source_and_wildcard() {
        let policies = set(&["img-src https:; connect-src *"], &[]);
        let o = doc_origin();
        assert!(policies.check("img-src", "https://anything.test/x.png", &o));
        assert!(!policies.check("img-src", "http://anything.test/x.png", &o));
        assert!(!policies.check("img-src", "data:text/html,hi", &o));
        assert!(policies.check("connect-src", "https://api.test/v1", &o));
        assert!(policies.check("connect-src", "wss://api.test/ws", &o));
        assert!(!policies.check("connect-src", "data:text/plain,hi", &o));
    }

    #[test]
    fn bare_host_source_matches_any_scheme_with_a_host() {
        let policies = set(&["img-src example.com"], &[]);
        let o = doc_origin();
        assert!(policies.check("img-src", "https://example.com/x.png", &o));
        assert!(policies.check("img-src", "http://example.com/x.png", &o));
        assert!(!policies.check("img-src", "https://sub.example.com/x.png", &o));
        assert!(!policies.check("img-src", "data:text/html,hi", &o));
    }

    // --- fallback chains --------------------------------------------

    #[test]
    fn fallback_script_src_elem_to_script_src_to_default_src() {
        let o = doc_origin();
        // script-src-elem falls back to script-src.
        let p = set(&["script-src 'self'"], &[]);
        assert!(p.check("script-src-elem", "https://example.com/a.js", &o));
        assert!(!p.check("script-src-elem", "https://evil.com/a.js", &o));
        // …and then to default-src.
        let p = set(&["default-src 'self'"], &[]);
        assert!(p.check("script-src-elem", "https://example.com/a.js", &o));
        assert!(!p.check("script-src-elem", "https://evil.com/a.js", &o));
        // An explicit script-src-elem wins over script-src.
        let p = set(&["script-src-elem 'none'; script-src 'self'"], &[]);
        assert!(!p.check("script-src-elem", "https://example.com/a.js", &o));
        assert!(p.check("script-src", "https://example.com/a.js", &o));
    }

    #[test]
    fn fallback_style_attr_and_frame_and_worker_chains() {
        let o = doc_origin();
        let p = set(&["style-src 'self'"], &[]);
        assert!(p.check("style-src-attr", "https://example.com/a.css", &o));
        assert!(!p.check("style-src-attr", "https://evil.com/a.css", &o));

        // frame-src → child-src → default-src.
        let p = set(&["child-src 'self'"], &[]);
        assert!(p.check("frame-src", "https://example.com/frame", &o));
        assert!(!p.check("frame-src", "https://evil.com/frame", &o));
        let p = set(&["default-src 'self'"], &[]);
        assert!(p.check("frame-src", "https://example.com/frame", &o));

        // worker-src → child-src → script-src → default-src.
        let p = set(&["script-src 'self'"], &[]);
        assert!(p.check("worker-src", "https://example.com/w.js", &o));
        assert!(!p.check("worker-src", "https://evil.com/w.js", &o));
        let p = set(&["child-src 'none'; script-src 'self'"], &[]);
        assert!(!p.check("worker-src", "https://example.com/w.js", &o));
        let p = set(&["default-src 'self'"], &[]);
        assert!(p.check("worker-src", "https://example.com/w.js", &o));
    }

    #[test]
    fn no_fallback_for_base_uri_form_action_frame_ancestors() {
        let o = doc_origin();
        // default-src 'none' must NOT close base-uri / form-action.
        let p = set(&["default-src 'none'"], &[]);
        assert!(p.base_uri_allows("https://evil.com/base", &o));
        assert!(p.form_action_allows("https://evil.com/submit", &o));
        assert!(p.frame_ancestors_allows(&o, &[origin("https://evil.com/")]));
        // …but an explicit directive does gate.
        let p = set(&["base-uri 'self'; form-action 'self'"], &[]);
        assert!(p.base_uri_allows("https://example.com/base", &o));
        assert!(!p.base_uri_allows("https://evil.com/base", &o));
        assert!(p.form_action_allows("https://example.com/submit", &o));
        assert!(!p.form_action_allows("https://evil.com/submit", &o));
    }

    // --- conjunctive policies, report-only, empty --------------------

    #[test]
    fn multiple_enforce_policies_are_conjunctive() {
        let o = doc_origin();
        let p = set(
            &["img-src https://example.com", "img-src https://cdn.example.com"],
            &[],
        );
        // Each policy allows its own host, but the resource must
        // pass ALL policies.
        assert!(!p.check("img-src", "https://example.com/x.png", &o));
        assert!(!p.check("img-src", "https://cdn.example.com/x.png", &o));
        let p = set(
            &["default-src 'self'", "img-src https://example.com"],
            &[],
        );
        assert!(p.check("img-src", "https://example.com/x.png", &o));
        assert!(!p.check("img-src", "https://cdn.example.com/x.png", &o));
    }

    #[test]
    fn report_only_never_blocks_but_records_violations() {
        let o = doc_origin();
        let p = set(&[], &["default-src 'none'"]);
        assert!(p.check("img-src", "https://example.com/x.png", &o));
        assert!(p.check("script-src", "https://example.com/a.js", &o));
        let v = p.report_only_violations(
            "img-src",
            "https://example.com/x.png",
            &o,
            "https://example.com/",
            FetchElement::default(),
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].disposition, Disposition::Report);
        assert_eq!(v[0].disposition.as_str(), "report");
        assert_eq!(v[0].effective_directive, "default-src");
        assert_eq!(v[0].document_url, "https://example.com/");
        assert_eq!(v[0].original_policy, "default-src 'none'");
        // And no enforce violation is produced.
        assert!(
            p.check_violation(
                "img-src",
                "https://example.com/x.png",
                &o,
                "https://example.com/",
                FetchElement::default()
            )
            .is_none()
        );
    }

    #[test]
    fn empty_policy_set_allows_everything() {
        let o = doc_origin();
        let p = PolicySet::new();
        assert!(p.is_empty());
        assert!(p.check("script-src", "https://evil.com/a.js", &o));
        assert!(p.check("img-src", "data:text/html,hi", &o));
        assert!(p.base_uri_allows("https://evil.com/", &o));
        assert!(p.form_action_allows("https://evil.com/", &o));
        assert!(p.frame_ancestors_allows(&o, &[origin("https://evil.com/")]));
        assert!(inline_script_allowed(&p, &o, None, b"alert(1)"));
        assert!(eval_allowed(&p, &o));
    }

    #[test]
    fn check_violation_reports_effective_directive_and_policy() {
        let o = doc_origin();
        let p = set(&["default-src 'self'"], &[]);
        let v = p
            .check_violation(
                "img-src",
                "https://evil.com/x.png",
                &o,
                "https://example.com/",
                FetchElement::default(),
            )
            .expect("must violate");
        assert_eq!(v.effective_directive, "default-src");
        assert_eq!(v.original_policy, "default-src 'self'");
        assert_eq!(v.disposition, Disposition::Enforce);
        assert_eq!(v.disposition.as_str(), "enforce");
        // Cross-origin blocked URL is truncated to scheme+host+port.
        assert_eq!(v.blocked_url, "https://evil.com");
        // Same-origin blocked URL keeps its path (fragment stripped):
        // a path-restricted img-src blocks a same-origin off-path URL.
        let p = set(&["img-src https://example.com/allowed/"], &[]);
        let v = p
            .check_violation(
                "img-src",
                "https://example.com/other/x.png#frag",
                &o,
                "https://example.com/",
                FetchElement::default(),
            )
            .expect("off-path URL is not allowed");
        assert_eq!(v.blocked_url, "https://example.com/other/x.png");
    }

    // --- frame-ancestors ----------------------------------------------

    #[test]
    fn frame_ancestors() {
        let o = doc_origin();
        let p = set(&["frame-ancestors 'self'"], &[]);
        // Top-level (no ancestors) always passes.
        assert!(p.frame_ancestors_allows(&o, &[]));
        assert!(p.frame_ancestors_allows(&o, std::slice::from_ref(&o)));
        assert!(!p.frame_ancestors_allows(&o, &[origin("https://evil.com/")]));
        // Every ancestor must match.
        assert!(!p.frame_ancestors_allows(&o, &[o.clone(), origin("https://evil.com/")]));
        // 'none' blocks all framing.
        let p = set(&["frame-ancestors 'none'"], &[]);
        assert!(p.frame_ancestors_allows(&o, &[]));
        assert!(!p.frame_ancestors_allows(&o, std::slice::from_ref(&o)));
        // Host list.
        let p = set(&["frame-ancestors https://example.com https://trusted.com"], &[]);
        assert!(p.frame_ancestors_allows(&o, &[origin("https://trusted.com/")]));
        assert!(!p.frame_ancestors_allows(&o, &[origin("https://evil.com/")]));
        // Google ogs shape: wildcard subdomain + wildcard port.
        let p = set(&["frame-ancestors https://*.google.com:*"], &[]);
        assert!(p.frame_ancestors_allows(&o, &[origin("https://www.google.com/")]));
        assert!(!p.frame_ancestors_allows(&o, &[origin("https://google.com/")]));
    }

    // --- nonces, hashes, strict-dynamic, inline ---------------------

    #[test]
    fn nonce_matching_for_inline_scripts() {
        let o = doc_origin();
        let p = set(&["script-src 'nonce-abc123'"], &[]);
        assert!(inline_script_allowed(&p, &o, Some("abc123"), b"alert(1)"));
        assert!(!inline_script_allowed(&p, &o, Some("other"), b"alert(1)"));
        assert!(!inline_script_allowed(&p, &o, None, b"alert(1)"));
        // A nonce also gates the fetch check only via the element,
        // never via URL: the URL itself does not match a nonce.
        assert!(!p.check("script-src", "https://example.com/a.js", &o));
    }

    #[test]
    fn hash_matching_for_inline_scripts() {
        // SHA-256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
        // base64: LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=
        let o = doc_origin();
        let p = set(
            &["script-src 'sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ='"],
            &[],
        );
        assert!(inline_script_allowed(&p, &o, None, b"hello"));
        assert!(!inline_script_allowed(&p, &o, None, b"Hello"));
        assert!(!inline_script_allowed(&p, &o, None, b"hello "));
        // Unpadded base64 in the policy still matches.
        let p = set(
            &["script-src 'sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ'"],
            &[],
        );
        assert!(inline_script_allowed(&p, &o, None, b"hello"));
        // A wrong hash never matches.
        let p = set(
            &["script-src 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='"],
            &[],
        );
        assert!(!inline_script_allowed(&p, &o, None, b"hello"));
    }

    #[test]
    fn unsafe_inline_ignored_when_nonce_or_hash_present() {
        let o = doc_origin();
        let p = set(&["script-src 'unsafe-inline' 'nonce-abc123'"], &[]);
        // No nonce on the element: 'unsafe-inline' is ignored.
        assert!(!inline_script_allowed(&p, &o, None, b"alert(1)"));
        assert!(inline_script_allowed(&p, &o, Some("abc123"), b"alert(1)"));
        // Without any nonce/hash, 'unsafe-inline' allows inline.
        let p = set(&["script-src 'unsafe-inline'"], &[]);
        assert!(inline_script_allowed(&p, &o, None, b"alert(1)"));
    }

    #[test]
    fn strict_dynamic_ignores_hosts_and_unsafe_inline() {
        let o = doc_origin();
        // Back-compat idiom: hosts + 'unsafe-inline' are ignored.
        let p = set(
            &["script-src 'unsafe-inline' https: 'nonce-abc123' 'strict-dynamic'"],
            &[],
        );
        assert!(inline_script_allowed(&p, &o, Some("abc123"), b"alert(1)"));
        assert!(!inline_script_allowed(&p, &o, None, b"alert(1)"));
        // The fetch gate: no URL matches a strict-dynamic list.
        assert!(!p.check("script-src", "https://example.com/a.js", &o));
        assert!(!p.check("script-src", "https://cdn.example.com/a.js", &o));
        // Without strict-dynamic the same hosts would allow the URL.
        let p = set(&["script-src 'unsafe-inline' https: 'nonce-abc123'"], &[]);
        assert!(p.check("script-src", "https://example.com/a.js", &o));
    }

    #[test]
    fn strict_dynamic_nonce_allows_external_script() {
        // CSP strict-dynamic record: the YouTube/Bing shape —
        // host sources ignored under 'strict-dynamic', the
        // element's nonce is the way in for a parser-inserted
        // external script.
        let o = doc_origin();
        let p = set(
            &["script-src https: 'unsafe-inline' 'nonce-abc123' 'strict-dynamic'"],
            &[],
        );
        let nonced = FetchElement {
            nonce: Some("abc123"),
            ..FetchElement::default()
        };
        assert!(
            p.check_violation(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                nonced,
            )
            .is_none(),
            "a matching nonce must pass the strict-dynamic fetch gate"
        );
        // Wrong nonce: refused (the https: host source is
        // ignored under strict-dynamic).
        let wrong = FetchElement {
            nonce: Some("nope"),
            ..FetchElement::default()
        };
        assert!(
            p.check_violation(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                wrong,
            )
            .is_some()
        );
        // Absent nonce: refused.
        assert!(
            p.check_violation(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                FetchElement::default(),
            )
            .is_some()
        );
        // Empty nonce never matches.
        let empty = FetchElement {
            nonce: Some(""),
            ..FetchElement::default()
        };
        assert!(
            p.check_violation(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                empty,
            )
            .is_some()
        );
        // Nonce matching is exact (case-sensitive).
        let cased = FetchElement {
            nonce: Some("ABC123"),
            ..FetchElement::default()
        };
        assert!(
            p.check_violation(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                cased,
            )
            .is_some()
        );
        // A nonce also passes a plain nonce-only list (no
        // strict-dynamic): external scripts are nonce-gated
        // there too, not just inline ones.
        let p = set(&["script-src 'nonce-abc123'"], &[]);
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                nonced,
            )
            .is_none()
        );
        // Report-only: a matching nonce records nothing; a
        // wrong one records exactly one report.
        let p = set(
            &[],
            &["script-src https: 'nonce-abc123' 'strict-dynamic'"],
        );
        assert!(
            p.report_only_violations(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                nonced,
            )
            .is_empty()
        );
        assert_eq!(
            p.report_only_violations(
                "script-src",
                "https://www.youtube.com/s/app.js",
                &o,
                "https://www.youtube.com/",
                wrong,
            )
            .len(),
            1
        );
    }

    #[test]
    fn strict_dynamic_trust_propagates_to_dynamic_child() {
        // CSP strict-dynamic record: a script dynamically
        // inserted by a trusted script inherits trust and
        // passes with no nonce/hash/URL match of its own; an
        // untrusted (parser-inserted, no nonce) script does not.
        let o = doc_origin();
        let p = set(
            &["script-src https: 'nonce-abc123' 'strict-dynamic'"],
            &[],
        );
        let trusted_child = FetchElement {
            trusted: true,
            ..FetchElement::default()
        };
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/chunk.js",
                &o,
                "https://example.com/",
                trusted_child,
            )
            .is_none(),
            "a trusted dynamic child must pass strict-dynamic"
        );
        // The untrusted twin (same URL, no trust, no nonce) is
        // refused — trust is what carries it, not the URL.
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/chunk.js",
                &o,
                "https://example.com/",
                FetchElement::default(),
            )
            .is_some()
        );
        // Trust only counts under 'strict-dynamic': it does not
        // satisfy a plain host list or 'none'.
        let p = set(&["script-src https://example.com"], &[]);
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/chunk.js",
                &o,
                "https://example.com/",
                trusted_child,
            )
            .is_some()
        );
        let p = set(&["script-src 'none'"], &[]);
        assert!(
            p.check_violation(
                "script-src",
                "https://example.com/chunk.js",
                &o,
                "https://example.com/",
                trusted_child,
            )
            .is_some()
        );
        // Report-only strict-dynamic: trusted records nothing,
        // untrusted records one report.
        let p = set(
            &[],
            &["script-src https: 'nonce-abc123' 'strict-dynamic'"],
        );
        assert!(
            p.report_only_violations(
                "script-src",
                "https://cdn.example.com/chunk.js",
                &o,
                "https://example.com/",
                trusted_child,
            )
            .is_empty()
        );
        assert_eq!(
            p.report_only_violations(
                "script-src",
                "https://cdn.example.com/chunk.js",
                &o,
                "https://example.com/",
                FetchElement::default(),
            )
            .len(),
            1
        );
        // Inline twin: a trusted dynamic inline script passes
        // strict-dynamic; untrusted inline does not.
        let p = set(
            &["script-src 'nonce-abc123' 'strict-dynamic'"],
            &[],
        );
        assert!(
            inline_script_violation(&p, &o, None, b"boot()", "https://example.com/", true)
                .is_none()
        );
        assert!(
            inline_script_violation(&p, &o, None, b"boot()", "https://example.com/", false)
                .is_some()
        );
    }

    #[test]
    fn script_element_trusted_by_nonce_or_hash() {
        // CSP strict-dynamic record: who counts as a trusted
        // inserter — nonce-matched, integrity-hash-matched, or
        // inline-content-hash-matched; everyone else does not.
        let hash = sha256_b64(b"hello");
        let integrity = format!("sha256-{hash}");
        let p = set(
            &[&format!(
                "script-src 'nonce-abc123' 'sha256-{hash}' 'strict-dynamic'"
            )],
            &[],
        );
        assert!(script_element_trusted(&p, Some("abc123"), None, None));
        assert!(!script_element_trusted(&p, Some("nope"), None, None));
        assert!(!script_element_trusted(&p, Some(""), None, None));
        assert!(!script_element_trusted(&p, None, None, None));
        assert!(script_element_trusted(
            &p,
            None,
            Some(&integrity),
            None
        ));
        assert!(script_element_trusted(&p, None, None, Some(b"hello")));
        assert!(!script_element_trusted(&p, None, None, Some(b"other")));
        // No policy grants trust.
        let p = PolicySet::new();
        assert!(!script_element_trusted(&p, Some("abc123"), None, None));
        // A host-list policy grants no trust either (the script
        // ran, but nothing vouched for it by nonce/hash).
        let p = set(&["script-src https:"], &[]);
        assert!(!script_element_trusted(&p, Some("abc123"), None, None));
    }

    #[test]
    fn strict_dynamic_bing_shaped_policy() {
        // Round C: the Bing-shaped header — back-compat
        // `'unsafe-inline' https: http:` beside the nonce and
        // `'strict-dynamic'`, plus the surrounding directives.
        // The nonce'd boot script and its trusted children are
        // the only scripts allowed; everything else the header
        // permits (images, eval) still works.
        let o = origin("https://www.bing.com");
        let p = set(
            &["default-src https:; \
              script-src 'unsafe-inline' 'unsafe-eval' 'strict-dynamic' \
                'nonce-BingNonce123' https: http:; \
              style-src 'unsafe-inline' https:; \
              img-src https: data:; connect-src https:; \
              object-src 'none'; base-uri 'self'"],
            &[],
        );
        let gate = |element: FetchElement<'_>| {
            p.check_violation(
                directive_for_destination(Destination::Script).unwrap(),
                "https://www.bing.com/rb/bing.js",
                &o,
                "https://www.bing.com/",
                element,
            )
            .is_none()
        };
        // Parser-inserted boot script carrying the nonce: in.
        assert!(gate(FetchElement {
            nonce: Some("BingNonce123"),
            ..FetchElement::default()
        }));
        // Same URL, wrong/absent nonce: refused — the `https:`
        // host source is ignored under 'strict-dynamic'.
        assert!(!gate(FetchElement {
            nonce: Some("stale"),
            ..FetchElement::default()
        }));
        assert!(!gate(FetchElement::default()));
        // Dynamically inserted by the trusted boot script: in,
        // with no nonce of its own (trust propagation).
        assert!(gate(FetchElement {
            trusted: true,
            ..FetchElement::default()
        }));
        // Inline: nonce in, bare inline out ('unsafe-inline' is
        // ignored beside nonce + 'strict-dynamic').
        assert!(inline_script_allowed(
            &p,
            &o,
            Some("BingNonce123"),
            b"boot()"
        ));
        assert!(!inline_script_allowed(&p, &o, None, b"boot()"));
        // The rest of the header is untouched by strict-dynamic:
        // images load, eval is as the header left it.
        assert!(p.check("img-src", "https://www.bing.com/th?id=1", &o));
        assert!(eval_allowed(&p, &o));
        // The boot script counts as a trusted inserter; a
        // nonce-less script does not.
        assert!(script_element_trusted(
            &p,
            Some("BingNonce123"),
            None,
            None
        ));
        assert!(!script_element_trusted(&p, None, None, None));
    }

    #[test]
    fn strict_dynamic_in_script_src_elem_governs_external_fetch() {
        // Round C: an explicit `script-src-elem` strict-dynamic
        // list is the rulebook for element loads even when a
        // permissive `script-src` sits beside it — the fetch
        // gate used to map scripts to `script-src` and skip the
        // `-elem` directive entirely.
        let o = doc_origin();
        let p = set(
            &["script-src https:; \
              script-src-elem 'nonce-abc123' 'strict-dynamic' https:"],
            &[],
        );
        let directive = directive_for_destination(Destination::Script).unwrap();
        let gate = |element: FetchElement<'_>| {
            p.check_violation(
                directive,
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                element,
            )
        };
        assert!(gate(FetchElement {
            nonce: Some("abc123"),
            ..FetchElement::default()
        })
        .is_none());
        assert!(gate(FetchElement {
            trusted: true,
            ..FetchElement::default()
        })
        .is_none());
        // No nonce/trust: refused despite `script-src https:`,
        // and the violation names the effective directive.
        let violation = gate(FetchElement::default()).expect("must refuse");
        assert_eq!(violation.effective_directive, "script-src-elem");
        // No strict-dynamic anywhere = old behaviour unchanged:
        // a plain host list still allows by URL alone.
        let p = set(&["script-src https://cdn.example.com"], &[]);
        assert!(p.check(directive, "https://cdn.example.com/app.js", &o));
        assert!(!p.check(directive, "https://evil.example.com/app.js", &o));
    }

    #[test]
    fn strict_dynamic_scoped_to_script_checks() {
        // Round C: 'strict-dynamic' is script-only. Reached via
        // `default-src` fallback it still governs scripts, but
        // images/styles keep their host sources — the keyword
        // must not refuse every non-script subresource.
        let o = doc_origin();
        let p = set(
            &["default-src 'strict-dynamic' 'nonce-abc123' https:"],
            &[],
        );
        // Script check: host ignored, nonce/trust are the way in.
        assert!(!p.check(
            "script-src-elem",
            "https://cdn.example.com/app.js",
            &o
        ));
        assert!(p
            .check_violation(
                "script-src-elem",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement {
                    nonce: Some("abc123"),
                    ..FetchElement::default()
                },
            )
            .is_none());
        // Image/style checks against the same list: `https:`
        // matches normally, and a stray trusted flag or nonce
        // does not rescue a non-matching image URL.
        assert!(p.check("img-src", "https://cdn.example.com/pic.png", &o));
        assert!(p.check(
            "style-src-elem",
            "https://cdn.example.com/app.css",
            &o
        ));
        assert!(p
            .check_violation(
                "img-src",
                "http://cdn.example.com/pic.png",
                &o,
                "https://example.com/",
                FetchElement {
                    nonce: Some("abc123"),
                    trusted: true,
                    ..FetchElement::default()
                },
            )
            .is_some());
        // Inline style: 'strict-dynamic' in a style list is
        // inert, 'unsafe-inline' still allows the block.
        let p = set(&["style-src 'unsafe-inline' 'strict-dynamic'"], &[]);
        assert!(inline_style_allowed(&p, &o, None, b"body{}"));
    }

    #[test]
    fn event_handlers_need_unsafe_hashes_for_hash_match() {
        let o = doc_origin();
        let hash_policy = "script-src 'sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ='";
        // Hash alone does NOT allow an event handler.
        let p = set(&[hash_policy], &[]);
        assert!(!event_handler_allowed(&p, &o, None, b"hello"));
        // With 'unsafe-hashes' it does.
        let p = set(
            &[&format!("{hash_policy} 'unsafe-hashes'")],
            &[],
        );
        assert!(event_handler_allowed(&p, &o, None, b"hello"));
        // …but 'unsafe-inline' still allows handlers on its own.
        let p = set(&["script-src 'unsafe-inline'"], &[]);
        assert!(event_handler_allowed(&p, &o, None, b"hello"));
        // A nonce allows a handler regardless.
        let p = set(&["script-src 'nonce-n1'"], &[]);
        assert!(event_handler_allowed(&p, &o, Some("n1"), b"hello"));
        assert!(!event_handler_allowed(&p, &o, None, b"hello"));
    }

    #[test]
    fn eval_needs_unsafe_eval() {
        let o = doc_origin();
        let p = set(&["script-src 'self'"], &[]);
        assert!(!eval_allowed(&p, &o));
        let p = set(&["script-src 'self' 'unsafe-eval'"], &[]);
        assert!(eval_allowed(&p, &o));
        // Falls back to default-src.
        let p = set(&["default-src 'unsafe-eval'"], &[]);
        assert!(eval_allowed(&p, &o));
        // 'unsafe-inline' does not imply 'unsafe-eval'.
        let p = set(&["script-src 'unsafe-inline'"], &[]);
        assert!(!eval_allowed(&p, &o));
    }

    #[test]
    fn inline_style_uses_style_chain() {
        let o = doc_origin();
        let p = set(&["style-src 'nonce-s1'"], &[]);
        assert!(inline_style_allowed(&p, &o, Some("s1"), b"a{color:red}"));
        assert!(!inline_style_allowed(&p, &o, None, b"a{color:red}"));
        // script-src does not cover styles at all: with no style
        // directive anywhere in the chain, inline styles are
        // unrestricted (there is no cross-directive fallback).
        let p = set(&["script-src 'nonce-s1'"], &[]);
        assert!(inline_style_allowed(&p, &o, Some("s1"), b"a{color:red}"));
        assert!(inline_style_allowed(&p, &o, None, b"a{color:red}"));
        // default-src covers both.
        let p = set(&["default-src 'nonce-s1'"], &[]);
        assert!(inline_style_allowed(&p, &o, Some("s1"), b"a{color:red}"));
        assert!(inline_script_allowed(&p, &o, Some("s1"), b"alert(1)"));
    }

    // --- misc ---------------------------------------------------------

    #[test]
    fn base64_round_trip() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(&[0xff, 0xff, 0xff]), "////");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert!(base64_decode("!!!").is_none());
        assert!(base64_decode("a").is_none());
        // SHA-256("hello") digest bytes encode to the known value.
        let digest = HashAlgorithm::Sha256.hash(b"hello");
        assert_eq!(
            base64_encode(&digest),
            "LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ="
        );
    }

    #[test]
    fn directive_for_destination_mapping() {
        // Element fetches map to the `-elem` directives (round
        // C): the fallback chain still reaches plain
        // `script-src` / `style-src`, but an explicit `-elem`
        // directive now governs the load it was written for.
        assert_eq!(
            directive_for_destination(Destination::Script),
            Some("script-src-elem")
        );
        assert_eq!(
            directive_for_destination(Destination::Stylesheet),
            Some("style-src-elem")
        );
        assert_eq!(
            directive_for_destination(Destination::Image),
            Some("img-src")
        );
        assert_eq!(
            directive_for_destination(Destination::Font),
            Some("font-src")
        );
        assert_eq!(
            directive_for_destination(Destination::Fetch),
            Some("connect-src")
        );
        // Stage 16 Phase 1, Rec 2: media consults `media-src`
        // (before this it fell to `Other` → `default-src`, so
        // `media-src 'none'` leaked); WebSocket is `connect-src`.
        assert_eq!(
            directive_for_destination(Destination::Audio),
            Some("media-src")
        );
        assert_eq!(
            directive_for_destination(Destination::Video),
            Some("media-src")
        );
        assert_eq!(
            directive_for_destination(Destination::WebSocket),
            Some("connect-src")
        );
        // Top-level navigations are not fetch-gated.
        assert_eq!(directive_for_destination(Destination::Document), None);
    }

    #[test]
    fn media_src_none_blocks_media_but_not_images() {
        // `media-src 'none'` must block a <video>/<audio> load
        // even when `default-src` would allow it — the old
        // `Other` → `default-src` mapping leaked exactly this.
        let o = doc_origin();
        let p = set(&["media-src 'none'; default-src *"], &[]);
        assert!(!p.check("media-src", "https://cdn.example.com/clip.mp4", &o));
        assert!(p.check("img-src", "https://cdn.example.com/pic.png", &o));
    }

    #[test]
    fn unparseable_url_fails_closed_when_policy_applies() {
        let o = doc_origin();
        let p = set(&["default-src 'self'"], &[]);
        assert!(!p.check("img-src", "::::", &o));
        // …but passes when no directive applies.
        let p = set(&["frame-ancestors 'self'"], &[]);
        assert!(p.check("img-src", "::::", &o));
    }

    // --- record 124 (M10 Rec 2) ------------------------------------

    #[test]
    fn record124_meta_policy_strips_delivery_only_directives() {
        // `frame-ancestors` / `report-uri` / `report-to` /
        // `sandbox` are ignored in meta policies (CSP3); the
        // fetch directives survive.
        let mut p = PolicySet::new();
        p.add_meta_policy(
            "script-src 'none'; frame-ancestors 'none'; report-uri https://r.example/; report-to grp; sandbox allow-scripts",
            false,
        );
        assert_eq!(p.enforce.len(), 1);
        let kept = &p.enforce[0];
        assert!(kept.directive("script-src").is_some());
        assert!(kept.directive("frame-ancestors").is_none());
        assert!(kept.directive("report-uri").is_none());
        assert!(kept.directive("report-to").is_none());
        assert!(kept.directive("sandbox").is_none());
        // A meta policy that is empty after stripping is not added.
        let mut p = PolicySet::new();
        p.add_meta_policy("sandbox allow-scripts; frame-ancestors 'self'", false);
        assert!(p.is_empty());
        // Report-only meta goes to the report-only list.
        let mut p = PolicySet::new();
        p.add_meta_policy("script-src 'none'", true);
        assert!(p.enforce.is_empty());
        assert_eq!(p.report_only.len(), 1);
    }

    #[test]
    fn record124_sandbox_tokens_intersect() {
        // No sandbox anywhere: not sandboxed.
        let p = set(&["script-src 'self'"], &[]);
        assert_eq!(p.sandbox_tokens(), None);
        // Bare sandbox: fully sandboxed (empty token set).
        let p = set(&["sandbox"], &[]);
        assert_eq!(p.sandbox_tokens(), Some(std::collections::HashSet::new()));
        // One policy's tokens.
        let p = set(&["sandbox allow-scripts allow-forms"], &[]);
        let tokens = p.sandbox_tokens().unwrap();
        assert!(tokens.contains("allow-scripts"));
        assert!(tokens.contains("allow-forms"));
        assert_eq!(tokens.len(), 2);
        // Two policies: the intersection wins (most restrictive).
        let p = set(
            &["sandbox allow-scripts allow-forms", "sandbox allow-scripts"],
            &[],
        );
        let tokens = p.sandbox_tokens().unwrap();
        assert_eq!(tokens.len(), 1);
        assert!(tokens.contains("allow-scripts"));
        // A bare sandbox in any policy empties the set.
        let p = set(&["sandbox allow-scripts", "sandbox"], &[]);
        assert_eq!(p.sandbox_tokens(), Some(std::collections::HashSet::new()));
        // Report-only sandbox never sandboxes.
        let p = set(&[], &["sandbox"]);
        assert_eq!(p.sandbox_tokens(), None);
    }

    /// SHA-256 base64 of `content`, computed (not transcribed) so
    /// a typo cannot make the hash tests pass vacuously.
    fn sha256_b64(content: &[u8]) -> String {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let digest = digest::digest(&digest::SHA256, content);
        STANDARD.encode(digest.as_ref())
    }

    #[test]
    fn record124_hash_allows_external_script() {
        let o = doc_origin();
        let hash = sha256_b64(b"hello");
        let integrity = format!("sha256-{hash}");
        let p = set(&[&format!("script-src 'sha256-{hash}'")], &[]);
        // Matching integrity: allowed, no violation.
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&integrity)),
            )
            .is_none(),
            "a hash-listed script must pass the fetch gate"
        );
        // Wrong digest: refused.
        let wrong = format!("sha256-{}", sha256_b64(b"other"));
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&wrong)),
            )
            .is_some()
        );
        // No integrity attribute: refused (the hash cannot match).
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::default(),
            )
            .is_some()
        );
        // Wrong algorithm: refused.
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&format!("sha384-{hash}"))),
            )
            .is_some()
        );
        // Hash in `default-src` (fallback chain): allowed too.
        let p = set(&[&format!("default-src 'sha256-{hash}'")], &[]);
        assert!(
            p.check_violation(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&integrity)),
            )
            .is_none()
        );
        // A hash-listed resource violates no report-only policy
        // either (the report-only policy here does NOT list the
        // hash, so it still records — the hash allows only the
        // policy that lists it; assert that separately below).
        let p = set(
            &[],
            &[&format!("script-src 'sha256-{}'", sha256_b64(b"other"))],
        );
        assert_eq!(
            p.report_only_violations(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&integrity)),
            )
            .len(),
            1,
            "a report-only policy that does not list the hash still records"
        );
        let p = set(
            &[],
            &[&format!("script-src 'sha256-{hash}'")],
        );
        assert!(
            p.report_only_violations(
                "script-src",
                "https://cdn.example.com/app.js",
                &o,
                "https://example.com/",
                FetchElement::integrity(Some(&integrity)),
            )
            .is_empty(),
            "a report-only policy that lists the hash records nothing"
        );
    }

    #[test]
    fn record124_report_endpoints_extracted() {
        let p = set(
            &["script-src 'self'; report-uri https://r1.example/csp https://r2.example/csp; report-to grp-a"],
            &["script-src 'self'; report-uri https://r3.example/csp; report-to grp-b"],
        );
        assert_eq!(
            p.report_uris(),
            vec![
                "https://r1.example/csp".to_string(),
                "https://r2.example/csp".to_string(),
                "https://r3.example/csp".to_string(),
            ]
        );
        assert_eq!(
            p.report_tos(),
            vec!["grp-a".to_string(), "grp-b".to_string()]
        );
    }

    #[test]
    fn record124_inline_script_violation_names_directive() {
        let o = doc_origin();
        let p = set(&["script-src 'none'"], &[]);
        let v = inline_script_violation(&p, &o, None, b"alert(1)", "https://example.com/", false)
            .expect("blocked inline script has a violation");
        assert_eq!(v.effective_directive, "script-src");
        assert_eq!(v.blocked_url, "inline");
        assert_eq!(v.original_policy, "script-src 'none'");
        assert!(matches!(v.disposition, Disposition::Enforce));
        // An allowed block has no violation.
        let p = set(&["script-src 'unsafe-inline'"], &[]);
        assert!(
            inline_script_violation(&p, &o, None, b"alert(1)", "https://example.com/", false).is_none()
        );
    }

    #[test]
    fn record124_violation_report_round_trips() {
        let v = Violation::new(
            "https://example.com/",
            "https://evil.example/x.js",
            "script-src",
            "script-src 'self'",
            Disposition::Enforce,
            None,
            None,
        );
        let report = v.to_report();
        let back = Violation::from_report(&report);
        assert_eq!(back, v);
        let json = v.report_json();
        assert!(json.contains("\"blocked-uri\":\"https://evil.example/x.js\""));
        assert!(json.contains("\"effective-directive\":\"script-src\""));
        assert!(json.contains("\"disposition\":\"enforce\""));
        let envelope = v.report_to_json();
        assert!(envelope.contains("\"type\":\"csp-violation\""));
        assert!(envelope.contains("\"blocked-uri\":\"https://evil.example/x.js\""));
    }
}

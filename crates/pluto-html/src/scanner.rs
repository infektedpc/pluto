//! The preload scanner (R4): a scan-only mode of the SAME Pluto
//! tokenizer the main parser uses.
//!
//! While the main parser is blocked (script fetch, stylesheet wait, or
//! simply waiting for the next chunk), the scanner runs ahead over the
//! already-buffered bytes, recognises only fetchable attributes, and
//! hands URLs to the network stack so responses are already in flight
//! when the main parser reaches them. It builds no tree, matches no
//! CSS, executes nothing — so nothing it does is observable to the
//! page. It is an optimisation, not a specification: engines do not
//! scan identically, and it is not a correctness contract.
//!
//! The scanner shares two code paths with the main parser, so the two
//! cannot disagree: attribute values arrive entity-decoded from the
//! same Pluto `Tokenizer` (see `crate` docs on entities), and URL
//! resolution goes through the same [`resolve_url`] + first-`<base>`-
//! wins rule the streaming parser uses. Dedup is the Stage 5
//! scheduler's job — the scanner just emits; a speculative fetch of a
//! resource the parser later discards is wasted bandwidth, not a
//! correctness bug.
//!
//! # Blind spots (documented, not fixed here)
//!
//! * JS-injected URLs / `document.write` / DOM-injected tags —
//!   invisible until the injecting script runs.
//! * `data-src` (lazy-load libraries) — not a fetchable attribute; the
//!   scanner cannot know the library's convention.
//! * CSS `url()` — background images, `@font-face` `src` — discovered
//!   only when the CSSOM is built and the using element is styled.
//! * `@import` inside a stylesheet — the scanner reads the `<link>`,
//!   not the imported file; each import level costs a sequential
//!   round trip.
//! * `<template>` contents — not scanned (inert); the scanner tracks
//!   template depth and skips discoveries inside it.
//! * `srcset`/`sizes` — the scanner selects ONE candidate per
//!   `<img>` / `<picture>` (Stage 11 Rec 10: `w` descriptors
//!   against `sizes` + viewport, `x` against the DPR, `<source>`
//!   media/type first); it guesses the layout viewport when the
//!   caller does not pass one (`scan_with_viewport` takes the
//!   real one).
//! * `<base href>` appearing *after* resources it affects —
//!   base-resolution hazard; URLs seen before the `<base>` resolve
//!   against the document URL, and a later `<base>` does not rewrite
//!   them.
//! * Very large inline `<script>`/`<style>` blocks — the tokenizer
//!   treats their contents as raw text, so no false tag discoveries,
//!   but the scanner only sees what is buffered; a huge inline block
//!   early in the document delays everything after it.
//! * Client-rendered SPA shells — near-empty document; the scanner
//!   finds the bundle and then runs out of document.
//! * `<iframe src>` — discovered as `Destination::Iframe`
//!   (Stage 4 nested browsing contexts; before that, Stage 9
//!   Rec 7 T12 deliberately skipped it). The preload
//!   pipeline must not warm-fetch it: the frame renderer
//!   owns the load under sandbox/allow policy, and a
//!   discarded preload fetch would leak + double-load.
//! * `<noscript>` contents are scanned as tags: the raw tokenizer has
//!   no scripting flag, so with scripting enabled the real parser
//!   treats noscript content as raw text while the scanner may
//!   over-fetch from it. Wasted bandwidth, not a correctness bug.

use crate::Dom;
use crate::builder::{NS_HTML, NS_SVG};
use crate::scripts::{ScriptTypeKind, classify_script_type};
use crate::tokenizer::{Token, Tokenizer};

/// What kind of resource a discovery is asking for.
///
/// This mirrors `pluto_ipc::Destination` variant-for-variant (same
/// names, same meaning) — it is a *local* mirror, not the ipc type,
/// because `pluto-html` cannot depend on `pluto-ipc`: that would
/// cycle (`pluto-html` → `pluto-ipc` → `pluto-paint` → `pluto-layout`
/// → `pluto-html`). The boundary maps this enum onto
/// `pluto_ipc::Destination` one-to-one (in `pluto-net` / the browser
/// worker, which can depend on both crates) when a discovery becomes
/// a `ResourceRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Destination {
    Document,
    Stylesheet,
    Script,
    Image,
    Font,
    Fetch,
    /// Stage 16 Phase 1, Rec 2: mirrors
    /// `pluto_ipc::Destination::Audio` / `Video` / `WebSocket`
    /// (see that enum's docs). `WebSocket` has no HTML producer
    /// — it exists so the mirror stays variant-for-variant.
    Audio,
    Video,
    WebSocket,
    Other,
    /// Stage 4: mirrors `pluto_ipc::Destination::Iframe`
    /// — an `<iframe src>` nested browsing context
    /// navigation. Discovered so the destination is
    /// named end-to-end; the preload pipeline does NOT
    /// warm-fetch it (the frame's own renderer process
    /// owns the load, under sandbox/allow policy).
    Iframe,
}

/// Fetch priority, mirroring `pluto_ipc::Priority` (Chromium's five
/// bands). A hint, not a guarantee — bandwidth is still subject to
/// connection limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    VeryHigh,
    High,
    Medium,
    Low,
    VeryLow,
}

/// One subresource the scanner (or the streaming parser) discovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredResource {
    /// Absolute URL, resolved against the document base (see
    /// [`resolve_url`]).
    pub url: String,
    pub destination: Destination,
    pub priority: Priority,
    /// Where it was found, e.g. `"img[src]"`, `"link[rel=stylesheet]"`.
    /// Debugging aid, not load-bearing — with one load-bearing
    /// exception: `"imageset"` (Stage 9 Rec 6, Mixed Content L2
    /// §3.1). A `srcset` / `<picture>` image candidate is labelled
    /// `"imageset"`, the L2 initiator name: unlike a plain
    /// `img[src]` it must BLOCK on a secure page, never
    /// auto-upgrade to https. The browser-side call site that turns
    /// a discovery into a `ResourceRequest` (`page.rs`,
    /// `subresource_request`) reads the label into
    /// `ResourceRequest.is_imageset`.
    pub from: &'static str,
    /// The element's `integrity` attribute (Stage 9 Rec 14, SRI),
    /// verbatim as written — the fetch layer parses it into hash
    /// entries and verifies the streamed bytes against them. Only
    /// `img` / `script` / `link` discoveries carry it (those are
    /// the elements the HTML spec gives integrity metadata to);
    /// every other discovery has `None`.
    pub integrity: Option<String>,
    /// The element's `nonce` attribute (CSP strict-dynamic
    /// record), verbatim — the fetch gate matches it against
    /// `'nonce-…'` sources so a parser-inserted external
    /// `<script nonce src>` passes under `'strict-dynamic'`.
    /// Only `script` / `link` discoveries carry it (the
    /// elements CSP gives a nonce to); every other discovery
    /// has `None`.
    pub nonce: Option<String>,
    /// Stage 12 Rec 1: the discovery is a `type="module"` script.
    /// Carried through from [`RawDiscovery::is_module`]; `false`
    /// for every other destination.
    pub is_module: bool,
}

/// Resolve `raw` against `base` (RFC 3986 join). Absolute URLs pass
/// through unchanged; unparseable bases fall back to a naive join
/// (origin + root-relative path, else base directory + relative
/// path). The same function resolves scanner discoveries and
/// streaming-parser resource events.
pub fn resolve_url(base: &str, raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return base.to_string();
    }
    if let Ok(abs) = url::Url::parse(raw) {
        return abs.to_string();
    }
    if let Ok(b) = url::Url::parse(base) {
        if let Ok(joined) = b.join(raw) {
            return joined.to_string();
        }
        return raw.to_string();
    }
    // No parseable base (e.g. `about:blank`): naive join.
    if raw.starts_with('/') {
        return raw.to_string();
    }
    match base.rfind('/') {
        Some(i) => format!("{}{}", &base[..i + 1], raw),
        None => raw.to_string(),
    }
}

/// The effective base URL for resolving relative URLs in `dom`:
/// the first `<base href>` in tree order, resolved against
/// `document_url` — or the document URL itself when there is no
/// usable base (no `<base>`, empty `href`, or a base without one).
///
/// This is the same first-`<base>`-wins rule the parser's builder
/// records during the parse (`builder.base_href`) and the preload
/// scanner uses, so the finished document, the streaming
/// discoveries, and the scanner can never disagree about what a
/// relative URL means. One deliberate simplification, matching the
/// builder: any `<base>` in the tree counts, head or not — the
/// spec restricts it to `<head>`, but Pluto's parser never
/// enforced that, and tightening it here alone would split the
/// two paths.
///
/// Behaviour for a *finished* document: the first base in the
/// whole tree wins for every resolution, even for elements that
/// appear before it in the source. During a streaming parse the
/// rule is different by necessity — a resource discovered before
/// the `<base>` arrives resolves against the document URL (see
/// the scanner's blind-spot note) — but once the parse finishes,
/// the document's base is the finished-tree answer here.
///
/// The document URL itself (origin, referrer, storage) is
/// untouched by this: only *resolution* uses the effective base.
pub fn effective_base_url(dom: &Dom, document_url: &str) -> String {
    let Some(root) = dom.root() else {
        return document_url.to_string();
    };
    // Tree-order walk (children pushed reversed so the pop order
    // is document order); the first `<base href>` wins.
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if dom.tag(id) == Some("base")
            && let Some(href) = dom.attr(id, "href")
            && !href.trim().is_empty()
        {
            return resolve_url(document_url, href);
        }
        for &child in dom.children(id).iter().rev() {
            stack.push(child);
        }
    }
    document_url.to_string()
}

/// A fetchable attribute on one element, before URL resolution:
/// `(raw url, destination, priority, from)`.
#[derive(Debug, Clone)]
pub struct RawDiscovery {
    pub url: String,
    pub destination: Destination,
    pub priority: Priority,
    pub from: &'static str,
    /// The element's `integrity` attribute, verbatim (Stage 9 Rec
    /// 14, SRI) — `Some` only for `img` / `script` / `link`
    /// elements, `None` otherwise.
    pub integrity: Option<String>,
    /// The element's `nonce` attribute, verbatim (CSP
    /// strict-dynamic record) — `Some` only for `script` /
    /// `link` elements, `None` otherwise.
    pub nonce: Option<String>,
    /// Stage 12 Rec 1: the discovery is a `type="module"` script.
    /// The loader pre-fetches a module's import graph; classic
    /// scripts never get the treatment. `false` for every other
    /// destination.
    pub is_module: bool,
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// `fetchpriority="high|low"` overrides the default priority for the
/// element; anything else (including `auto`) keeps the default.
fn fetch_priority(attrs: &[(String, String)], default: Priority) -> Priority {
    match attr(attrs, "fetchpriority") {
        Some("high") => Priority::High,
        Some("low") => Priority::Low,
        _ => default,
    }
}

/// Parse a `srcset` value into its candidate URLs (descriptors
/// discarded). Commas separate candidates; the URL is the first
/// whitespace-separated token of each candidate.
fn srcset_urls(srcset: &str) -> Vec<String> {
    parse_srcset(srcset)
        .into_iter()
        .map(|c| c.url)
        .collect()
}

/// One `srcset` candidate: its URL and its descriptor (HTML
/// Standard §4.8.4.3). `None` when the candidate carries no
/// descriptor (bare URL — valid only as the sole candidate, but
/// tolerated here as "pick me").
#[derive(Debug, Clone, PartialEq)]
pub struct SrcsetCandidate {
    pub url: String,
    pub descriptor: SrcsetDescriptor,
}

/// A `srcset` descriptor: `w` (intrinsic width in px) or `x`
/// (pixel density), or none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SrcsetDescriptor {
    Width(u32),
    Density(f32),
    None,
}

/// Parse a `srcset` value into candidates with descriptors
/// (Stage 11 Rec 10): commas separate candidates; each candidate
/// is a URL followed by an optional `Nw` or `Nx` descriptor.
/// Malformed candidates (empty URL, bad descriptor, mixed `w`
/// and `x` in one candidate) are dropped, never fatal.
pub fn parse_srcset(srcset: &str) -> Vec<SrcsetCandidate> {
    let mut out = Vec::new();
    // A `data:` URL carries its payload after a comma, so a
    // plain comma split would tear it in two — re-join a `data:`
    // head with its payload chunk (base64 / percent-encoded
    // payloads never contain a literal comma). `data:`
    // candidates are no longer dropped: the image pipeline
    // decodes them inline (on-box fixes round). Limitation:
    // an SVG `data:` URL whose markup itself contains literal
    // commas is only partly re-joined — the tail chunks parse
    // as (usually invalid) extra candidates.
    let raw: Vec<&str> = srcset.split(',').collect();
    let mut cands: Vec<String> = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let chunk = raw[i];
        i += 1;
        if chunk.split_whitespace().next().is_some_and(|u| u.starts_with("data:")) {
            let mut joined = chunk.to_string();
            if let Some(next) = raw.get(i) {
                joined.push(',');
                joined.push_str(next);
                i += 1;
            }
            cands.push(joined);
        } else {
            cands.push(chunk.to_string());
        }
    }
    for cand in cands {
        let mut parts = cand.split_whitespace();
        let Some(url) = parts.next().filter(|u| !u.is_empty()) else {
            continue;
        };
        let descriptor = match parts.next() {
            None => SrcsetDescriptor::None,
            Some(d) => {
                let d = d.trim_end_matches(',');
                if let Some(w) = d.strip_suffix('w')
                    && let Ok(n) = w.parse::<u32>()
                {
                    SrcsetDescriptor::Width(n)
                } else if let Some(x) = d.strip_suffix('x')
                    && let Ok(n) = x.parse::<f32>()
                    && n > 0.0
                {
                    SrcsetDescriptor::Density(n)
                } else {
                    // A bad descriptor invalidates the candidate.
                    continue;
                }
            }
        };
        out.push(SrcsetCandidate {
            url: url.to_string(),
            descriptor,
        });
    }
    out
}

/// Whether a simple media condition holds at `viewport_width`
/// (Stage 11 Rec 10 — the subset `sizes` / `<source media>`
/// need): `(max-width: Npx)` / `(min-width: Npx)` (px or em,
/// 1em = 16px), `screen` / `all` (true), `print` (false), and
/// `and` combinations. Anything else is unknown and does not
/// match — an unknown condition never selects a candidate.
/// A media query is a media type (`screen` / `print` / `all`,
/// optionally prefixed with the `only` qualifier, which is a
/// no-op, or the `not` qualifier, which inverts the type match)
/// plus `and`-separated width features (`max-width` /
/// `min-width` in px or em). Anything else is unknown and does
/// not match — an unknown condition never selects a candidate.
/// A `not` in front of a *feature* (`not (max-width: …)`) is
/// not supported and does not match; real pages qualify the
/// type (`only screen and …`, Apple's breakpoint queries), not
/// the feature.
pub fn media_matches(condition: &str, viewport_width: f32) -> bool {
    media_matches_with_dpr(condition, viewport_width, 1.0)
}

/// [`media_matches`] with a device pixel ratio (zoom x
/// display scale): resolution features evaluate against it
/// -- `resolution` / `min-` / `max-resolution` in dppx, x,
/// dpi or dpcm (1dppx = 96dpi), and `device-pixel-ratio`
/// (plus `-webkit-` spellings) as a bare number. The
/// preload-scanner callers keep DPR 1 (no scale reaches the
/// scanner); `matchMedia` passes the live ratio.
pub fn media_matches_with_dpr(condition: &str, viewport_width: f32, dpr: f32) -> bool {
    let dpr = if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 };
    let condition = condition.trim();
    if condition.is_empty() {
        return true;
    }
    condition.split("and").all(|part| {
        let part = part.trim().trim_matches(|c| c == '(' || c == ')').trim();
        if part.is_empty() {
            return true;
        }
        // `only <type>` is the type itself; `not <type>` inverts
        // the type match. (A `not` on a feature is not a type
        // qualifier — it falls through to the feature branch
        // below and does not match.)
        let (part, negated) = strip_media_qualifier(part);
        if part.eq_ignore_ascii_case("screen") || part.eq_ignore_ascii_case("all") {
            return !negated;
        }
        if part.eq_ignore_ascii_case("print") {
            return negated;
        }
        if negated {
            return false;
        }
        let Some((feature, value)) = part.split_once(':') else {
            return false;
        };
        let value = value.trim();
        let feature = feature.trim().to_ascii_lowercase();
        let feature = feature.strip_prefix("-webkit-").unwrap_or(&feature);
        match feature {
            "max-width" | "min-width" => {
                let Ok(px) = media_length_px(value) else {
                    return false;
                };
                if feature == "max-width" {
                    viewport_width <= px
                } else {
                    viewport_width >= px
                }
            }
            "resolution" | "min-resolution" | "max-resolution" => {
                let Some(want) = media_resolution_dppx(value) else {
                    return false;
                };
                match feature {
                    "resolution" => (dpr - want).abs() < 0.001,
                    "min-resolution" => dpr >= want,
                    _ => dpr <= want,
                }
            }
            "device-pixel-ratio" | "min-device-pixel-ratio"
            | "max-device-pixel-ratio" => {
                let Ok(want) = value.parse::<f32>() else {
                    return false;
                };
                match feature {
                    "device-pixel-ratio" => (dpr - want).abs() < 0.001,
                    "min-device-pixel-ratio" => dpr >= want,
                    _ => dpr <= want,
                }
            }
            _ => false,
        }
    })
}

/// Strip a leading `only` / `not` media qualifier from one
/// `and`-separated part. Returns the rest and whether it was
/// negated. Case-insensitive; the qualifier must be a whole
/// word (`onlyscreen` is not a qualifier).
fn strip_media_qualifier(part: &str) -> (&str, bool) {
    let lower = part.to_ascii_lowercase();
    if lower.starts_with("only ") {
        (&part[5..], false)
    } else if lower.starts_with("not ") {
        (&part[4..], true)
    } else {
        (part, false)
    }
}

/// A media-query length in px: `Npx` or `Nem` (1em = 16px).
fn media_length_px(value: &str) -> Result<f32, ()> {
    let value = value.trim();
    if let Some(n) = value.strip_suffix("px") {
        n.trim().parse::<f32>().map_err(|_| ())
    } else if let Some(n) = value.strip_suffix("em") {
        n.trim().parse::<f32>().map(|v| v * 16.0).map_err(|_| ())
    } else {
        Err(())
    }
}

/// A media-query resolution in dppx: `Ndppx`, `Nx`, `Ndpi`
/// (96dpi = 1dppx), `Ndpcm`, or a bare number.
fn media_resolution_dppx(value: &str) -> Option<f32> {
    let value = value.trim().to_ascii_lowercase();
    let (num, factor) = if let Some(n) = value.strip_suffix("dppx") {
        (n, 1.0)
    } else if let Some(n) = value.strip_suffix("dpcm") {
        (n, 2.54 / 96.0)
    } else if let Some(n) = value.strip_suffix("dpi") {
        (n, 1.0 / 96.0)
    } else if let Some(n) = value.strip_suffix('x') {
        (n, 1.0)
    } else {
        (value.as_str(), 1.0)
    };
    num.trim().parse::<f32>().ok().map(|v| v * factor)
}

/// A `sizes` length in px: `Npx`, `Nvw` (percent of the viewport
/// width), `Nem` (16px each), or `N%` (percent of the viewport
/// width — `sizes` percentages resolve against the viewport).
fn sizes_length_px(value: &str, viewport_width: f32) -> Option<f32> {
    let value = value.trim();
    if let Some(n) = value.strip_suffix("px") {
        n.trim().parse::<f32>().ok()
    } else if let Some(n) = value.strip_suffix("vw") {
        n.trim().parse::<f32>().ok().map(|v| v / 100.0 * viewport_width)
    } else if let Some(n) = value.strip_suffix("em") {
        n.trim().parse::<f32>().ok().map(|v| v * 16.0)
    } else if let Some(n) = value.strip_suffix('%') {
        n.trim().parse::<f32>().ok().map(|v| v / 100.0 * viewport_width)
    } else {
        None
    }
}

/// Evaluate a `sizes` attribute to the source size in px (HTML
/// Standard §4.8.4.3): the first entry whose media condition
/// holds wins; the last entry (a bare length, no condition) is
/// the fallback. `None` sizes means `100vw`.
pub fn eval_sizes(sizes: Option<&str>, viewport_width: f32) -> f32 {
    let Some(sizes) = sizes.filter(|s| !s.trim().is_empty()) else {
        return viewport_width;
    };
    let entries: Vec<&str> = sizes.split(',').collect();
    for (i, entry) in entries.iter().enumerate() {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if i + 1 == entries.len() {
            // Last entry: a bare length, no media condition.
            if let Some(px) = sizes_length_px(entry, viewport_width) {
                return px;
            }
            continue;
        }
        // `<media-condition> <length>`: the length is the last
        // whitespace-separated token.
        let mut parts = entry.rsplitn(2, |c: char| c.is_whitespace());
        let Some(length) = parts.next() else {
            continue;
        };
        let Some(condition) = parts.next() else {
            continue;
        };
        if media_matches(condition, viewport_width)
            && let Some(px) = sizes_length_px(length, viewport_width)
        {
            return px;
        }
    }
    viewport_width
}

/// Select the one `srcset` candidate to fetch (Stage 11 Rec 10):
/// `w` descriptors against the `sizes` source size (smallest
/// candidate at least as wide as the source, else the largest);
/// `x` descriptors against the device pixel ratio (smallest
/// density at least the DPR, else the largest); a bare candidate
/// is picked as-is. `None` when there is no candidate. Only the
/// selected URL is ever fetched — emitting every candidate was
/// the bandwidth bug this replaces.
pub fn select_srcset(
    candidates: &[SrcsetCandidate],
    sizes: Option<&str>,
    viewport_width: f32,
    dpr: f32,
) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    // `w` descriptors win when any are present (mixed `w`/`x`
    // sets are invalid per spec; the `x` candidates are dropped).
    let widths: Vec<(u32, &str)> = candidates
        .iter()
        .filter_map(|c| match c.descriptor {
            SrcsetDescriptor::Width(w) => Some((w, c.url.as_str())),
            _ => None,
        })
        .collect();
    if !widths.is_empty() {
        let source_size = eval_sizes(sizes, viewport_width);
        let mut best: Option<(u32, &str)> = None;
        for (w, url) in &widths {
            if (*w as f32) >= source_size
                && best.is_none_or(|(bw, _)| *w < bw) {
                    best = Some((*w, url));
                }
        }
        if let Some((_, url)) = best {
            return Some(url.to_string());
        }
        // None wide enough: the largest candidate.
        return widths
            .iter()
            .max_by_key(|(w, _)| *w)
            .map(|(_, url)| url.to_string());
    }
    let densities: Vec<(f32, &str)> = candidates
        .iter()
        .filter_map(|c| match c.descriptor {
            SrcsetDescriptor::Density(x) => Some((x, c.url.as_str())),
            _ => None,
        })
        .collect();
    if !densities.is_empty() {
        let mut best: Option<(f32, &str)> = None;
        for (x, url) in &densities {
            if *x >= dpr && best.is_none_or(|(bx, _)| *x < bx) {
                best = Some((*x, url));
            }
        }
        if let Some((_, url)) = best {
            return Some(url.to_string());
        }
        return densities
            .iter()
            .max_by(|(a, _), (b, _)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(_, url)| url.to_string());
    }
    // No descriptor at all: the (single) bare candidate.
    candidates.first().map(|c| c.url.clone())
}

/// One `<source>` inside a `<picture>` (Stage 11 Rec 10): its
/// `srcset` plus the `media` / `type` that decide whether it
/// applies. Raw attribute values, unresolved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PictureSource {
    pub srcset: Option<String>,
    pub media: Option<String>,
    pub type_: Option<String>,
}

/// Whether a `<source type>` is a format Pluto decodes (Stage 11
/// Rec 10): the `image` crate's formats, plus SVG (Stage 15, M7
/// Phase 3, Rec 12 — SVG bytes rasterise through the M7
/// rasteriser, so an SVG `<source>` is now a real candidate).
/// Parameters (`;...`) are stripped; an empty type always applies.
pub fn source_type_supported(type_: Option<&str>) -> bool {
    let Some(type_) = type_.filter(|t| !t.trim().is_empty()) else {
        return true;
    };
    let mime = type_.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    // Record 103: BMP and ICO decode in `pluto-paint` but were
    // missing here, so a `<source type="image/bmp">` (or ICO)
    // fell through to the img fallback instead of selecting.
    // AVIF stays out deliberately: no AVIF decoder exists in
    // this tree (the `image` crate's AVIF decode needs dav1d,
    // which is not in the offline cargo cache).
    matches!(
        mime.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/svg+xml"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
    )
}

/// Select the image URL for an `<img>` (Stage 11 Rec 10, HTML
/// Standard §4.8.4): `<picture>` `<source>` media/type matching
/// first, in document order — the first matching source's srcset
/// selects; then the img's own srcset; then `img[src]`. Returns
/// the selected URL plus whether it came from a srcset / source
/// (an `imageset` initiator for the mixed-content gate) or from
/// plain `src`.
pub fn select_img_url(
    sources: &[PictureSource],
    img_srcset: Option<&str>,
    img_sizes: Option<&str>,
    img_src: Option<&str>,
    viewport_width: f32,
    dpr: f32,
) -> Option<(String, bool)> {
    for source in sources {
        let media_ok = source
            .media
            .as_deref()
            .is_none_or(|m| media_matches(m, viewport_width));
        if !media_ok || !source_type_supported(source.type_.as_deref()) {
            continue;
        }
        if let Some(srcset) = source.srcset.as_deref()
            && let Some(url) = select_srcset(
                &parse_srcset(srcset),
                img_sizes,
                viewport_width,
                dpr,
            )
        {
            return Some((url, true));
        }
    }
    if let Some(srcset) = img_srcset.filter(|s| !s.trim().is_empty())
        && let Some(url) = select_srcset(&parse_srcset(srcset), img_sizes, viewport_width, dpr)
    {
        return Some((url, true));
    }
    img_src
        .filter(|s| !s.trim().is_empty() && !s.trim_start().starts_with("data:"))
        .map(|s| (s.to_string(), false))
}

/// Whether a connection hint warms a hostname (Stage 11 Rec 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintKind {
    /// DNS + TCP + TLS warm, socket parked in the pool.
    Preconnect,
    /// DNS resolve only, no connection.
    DnsPrefetch,
}

/// One `preconnect` / `dns-prefetch` hint (Stage 11 Rec 6): a
/// `<link>` the scanner records but never fetches — the tab
/// thread acts on it (DNS-only for prefetch, full warm for
/// preconnect). Resolved against the document base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionHint {
    pub url: String,
    pub kind: HintKind,
}

/// Scan buffered HTML bytes for connection hints (`<link
/// rel="preconnect">` / `rel="dns-prefetch">`), resolved against
/// `document_url` (and any `<base href>` in the scanned prefix).
/// Hints are not fetches: the scanner never downloads them, and
/// neither does the preload path — the tab thread warms them
/// (Rec 6) after the blocker + HSTS gates.
pub fn scan_hints(bytes: &[u8], document_url: &str) -> Vec<ConnectionHint> {
    let text = String::from_utf8_lossy(bytes);
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed_str(&text);
    tokenizer.set_eof();
    let mut hints = Vec::new();
    let mut base: Option<String> = None;
    while let Some(token) = tokenizer.next_token() {
        match token {
            Token::Eof => break,
            Token::StartTag(tag) => {
                if tag.name == "base" {
                    if base.is_none()
                        && let Some(href) = attr(&tag.attrs, "href")
                        && !href.trim().is_empty()
                    {
                        base = Some(resolve_url(document_url, href));
                    }
                    continue;
                }
                if tag.name != "link" {
                    continue;
                }
                let rel = attr(&tag.attrs, "rel").unwrap_or("");
                let rel_lc = rel.to_ascii_lowercase();
                let rels: Vec<&str> = rel_lc.split_whitespace().collect();
                let kind = if rels.contains(&"preconnect") {
                    HintKind::Preconnect
                } else if rels.contains(&"dns-prefetch") {
                    HintKind::DnsPrefetch
                } else {
                    continue;
                };
                if let Some(href) = attr(&tag.attrs, "href")
                    && !href.trim().is_empty()
                    && !href.trim_start().starts_with("data:")
                {
                    let b = base.clone().unwrap_or_else(|| document_url.to_string());
                    hints.push(ConnectionHint {
                        url: resolve_url(&b, href),
                        kind,
                    });
                }
            }
            _ => {}
        }
    }
    hints
}

/// Classify one element's fetchable attributes. Shared by the preload
/// scanner and the streaming parser (which classifies `ElementCreated`
/// events the same way), so the two can never disagree about what an
/// element fetches. `in_picture` / `media_tag` disambiguate `<source>`:
/// inside `<picture>` it is an image candidate, inside
/// `<video>`/`<audio>` it is media — `Destination::Video` or
/// `Destination::Audio` by the enclosing media tag (Stage 16 Phase
/// 1, Rec 2; before this it was `Destination::Other`, which capped
/// media at 10 MiB and gated it as blockable mixed content).
/// `media_tag` is `Some("video")` / `Some("audio")` for the
/// innermost enclosing media element, `None` outside media.
///
/// `viewport_width` / `dpr` drive `srcset` selection (Stage 11 Rec
/// 10): an `<img>` with a `srcset` emits exactly ONE discovery —
/// the selected candidate — never every candidate. An `<img>`
/// inside a `<picture>` emits NOTHING here: its candidates live on
/// sibling `<source>` elements, so the caller selects from them
/// ([`select_img_url`] / [`select_img_url_from_dom`]) and emits the
/// one selected URL itself.
///
/// `namespace` is the element's namespace URI (`""` = HTML; Stage 15,
/// M7 Phase 1, Rec 11): an SVG `<script src>` is never fetched — SVG
/// script is inert, so fetching it would only let a page make the
/// browser request a URL that can never execute.
///
/// Returns raw (unresolved) URLs; the caller resolves them against the
/// document base with [`resolve_url`].
pub fn classify_element(
    tag: &str,
    namespace: &str,
    attrs: &[(String, String)],
    in_picture: bool,
    media_tag: Option<&str>,
    viewport_width: f32,
    dpr: f32,
) -> Vec<RawDiscovery> {
    let mut out = Vec::new();
    let has = |name: &str| attr(attrs, name).is_some_and(|v| !v.trim().is_empty());
    // Stage 9 Rec 14 (SRI): the element's `integrity` attribute
    // rides every discovery the element makes. Only `img` /
    // `script` / `link` carry integrity metadata per the HTML
    // spec; every other element's discoveries get `None`.
    let integrity = if matches!(tag, "img" | "script" | "link") {
        attr(attrs, "integrity").map(|s| s.to_string())
    } else {
        None
    };
    // CSP strict-dynamic record: the element's `nonce` rides
    // script/link discoveries to the fetch gate, exactly like
    // `integrity` — without it a nonce'd external script can
    // never pass a `'strict-dynamic'` policy.
    let nonce = if matches!(tag, "script" | "link") {
        attr(attrs, "nonce").map(|s| s.to_string())
    } else {
        None
    };
    match tag {
        "script" => {
            // Stage 15 (M7 Phase 1, Rec 11): only an HTML
            // `<script>` fetches. An SVG (or MathML) `<script>` is
            // inert — its `src` must never become a `Script`
            // discovery, or the page could make the browser request
            // a URL that can never execute.
            //
            // Round 1 (site-compat): a script whose `type` is not
            // JavaScript (`application/json`, `application/ld+json`,
            // `importmap`, …) is a data block per HTML §4.12 — it
            // is never fetched, so a `src` on one must not become
            // a `Script` discovery either.
            if (namespace.is_empty() || namespace == NS_HTML)
                && let Some(src) = attr(attrs, "src")
                    && !src.trim().is_empty()
                    && !src.trim_start().starts_with("data:")
                    && !matches!(
                        classify_script_type(attr(attrs, "type")),
                        ScriptTypeKind::DataBlock | ScriptTypeKind::ImportMap
                    )
                {
                    let is_module =
                        classify_script_type(attr(attrs, "type")) == ScriptTypeKind::Module;
                    let blocking = !has("async") && !has("defer") && !is_module;
                    out.push(RawDiscovery {
                        url: src.to_string(),
                        destination: Destination::Script,
                        priority: fetch_priority(
                            attrs,
                            if blocking { Priority::High } else { Priority::Medium },
                        ),
                        from: "script[src]",
                        integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module,
                    });
                }
        }
        "image" => {
            // Stage 15 (M7 Phase 3, Rec 10): `<svg><image>` fetches
            // like an `<img>` (same Stage 9 gates — the loader
            // treats a `Destination::Image` discovery the same way
            // regardless of which element made it). `href` is the
            // SVG2 spelling, `xlink:href` the legacy one; a
            // fragment-only href (`#id`) is not a fetch.
            if namespace == NS_SVG
                && let Some(href) = attr(attrs, "href")
                    .or_else(|| attr(attrs, "xlink:href"))
                    && !href.trim().is_empty()
                    && !href.trim_start().starts_with('#')
                    && !href.trim_start().starts_with("data:")
                {
                    out.push(RawDiscovery {
                        url: href.to_string(),
                        destination: Destination::Image,
                        priority: fetch_priority(attrs, Priority::Low),
                        from: "svg:image[href]",
                        integrity: None,
                        nonce: None,
                        is_module: false,
                    });
                }
        }
        "img" => {
            // Record 103: `loading="lazy"` defers the fetch until
            // the image is near the viewport — the tab thread's
            // lazy sweep (renderer.rs) fetches it then, so the
            // scanner must not discover it eagerly here (or in
            // the preload scan's in-picture branch below). The
            // value is ASCII case-insensitive per the HTML spec;
            // anything else (absent, `eager`, garbage) is eager.
            // 215 lazy imgs in the sampled real pages — the
            // highest-use gap in this round's audit.
            if attr(attrs, "loading").is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy")) {
                return out;
            }
            // Stage 11 Rec 10: an <img> inside a <picture> emits
            // nothing here — the caller selects from the picture's
            // <source> siblings + this img (see the fn docs).
            // Outside a picture, the srcset selects exactly one
            // candidate; without a srcset the plain src is the
            // discovery.
            if in_picture {
                // Caller-selected; nothing to emit.
            } else if let Some(srcset) = attr(attrs, "srcset")
                && !srcset.trim().is_empty()
            {
                let sizes = attr(attrs, "sizes");
                if let Some(url) = select_srcset(
                    &parse_srcset(srcset),
                    sizes,
                    viewport_width,
                    dpr,
                ) {
                    out.push(RawDiscovery {
                        url,
                        destination: Destination::Image,
                        priority: fetch_priority(attrs, Priority::Low),
                        // Stage 9 Rec 6: a `srcset` candidate is
                        // an `imageset` initiator (Mixed Content
                        // L2 §3.1) — it blocks on a secure page,
                        // never auto-upgrades.
                        from: "imageset",
                        integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                    });
                } else if let Some(src) = attr(attrs, "src")
                    && !src.trim().is_empty() {
                        // On-box fixes round: a `data:` src IS a
                        // discovery — it goes to the image
                        // pipeline, which decodes it inline
                        // (`ImageStore::spawn_fetch`); it never
                        // reaches the broker as a network fetch.
                        out.push(RawDiscovery {
                            url: src.to_string(),
                            destination: Destination::Image,
                            priority: fetch_priority(attrs, Priority::Low),
                            from: "img[src]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
            } else if let Some(src) = attr(attrs, "src")
                && !src.trim().is_empty() {
                    // On-box fixes round: see the srcset-fallback
                    // branch above — a `data:` src is discovered
                    // for the image pipeline, not fetched.
                    out.push(RawDiscovery {
                        url: src.to_string(),
                        destination: Destination::Image,
                        priority: fetch_priority(attrs, Priority::Low),
                        from: "img[src]",
                        integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                    });
                }
        }
        "source" => {
            if media_tag.is_some() && !in_picture {
                if let Some(src) = attr(attrs, "src")
                    && !src.trim().is_empty() {
                        out.push(RawDiscovery {
                            url: src.to_string(),
                            destination: match media_tag {
                                Some("audio") => Destination::Audio,
                                _ => Destination::Video,
                            },
                            priority: Priority::Low,
                            from: "source[src]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
            } else if in_picture {
                // Stage 11 Rec 10: a `<source>` inside a
                // `<picture>` is consumed by the `<img>`'s
                // candidate selection (media/type matching, then
                // srcset selection) — it emits nothing on its own,
                // or every picture would fetch every source.
            } else {
                if let Some(src) = attr(attrs, "src")
                    && !src.trim().is_empty() {
                        out.push(RawDiscovery {
                            url: src.to_string(),
                            destination: Destination::Image,
                            priority: fetch_priority(attrs, Priority::Low),
                            // Stage 9 Rec 6: a `<source>` inside a
                            // `<picture>` is an `imageset` initiator
                            // (L2 §3.1); outside one it is a plain
                            // image fetch.
                            from: "source[src]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
                if let Some(srcset) = attr(attrs, "srcset") {
                    for url in srcset_urls(srcset) {
                        out.push(RawDiscovery {
                            url,
                            destination: Destination::Image,
                            priority: fetch_priority(attrs, Priority::Low),
                            from: "imageset",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
                }
            }
        }
        "link" => {
            let rel = attr(attrs, "rel").unwrap_or("");
            let rel_lc = rel.to_ascii_lowercase();
            let rels: Vec<&str> = rel_lc.split_whitespace().collect();
            if let Some(href) = attr(attrs, "href")
                && !href.trim().is_empty() && !href.trim_start().starts_with("data:") {
                    if rels.contains(&"stylesheet") {
                        out.push(RawDiscovery {
                            url: href.to_string(),
                            destination: Destination::Stylesheet,
                            priority: fetch_priority(attrs, Priority::High),
                            from: "link[rel=stylesheet]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    } else if rels.contains(&"preload") {
                        let dest = match attr(attrs, "as") {
                            Some("script") => Destination::Script,
                            Some("style") => Destination::Stylesheet,
                            Some("image") => Destination::Image,
                            Some("font") => Destination::Font,
                            Some("fetch") => Destination::Fetch,
                            _ => Destination::Other,
                        };
                        out.push(RawDiscovery {
                            url: href.to_string(),
                            destination: dest,
                            priority: fetch_priority(attrs, Priority::High),
                            from: "link[rel=preload]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                        if let Some(srcset) = attr(attrs, "imagesrcset") {
                            // Stage 11 Rec 10: one selected
                            // candidate, not every candidate —
                            // `imagesizes` is this link's `sizes`.
                            let sizes = attr(attrs, "imagesizes");
                            if let Some(url) = select_srcset(
                                &parse_srcset(srcset),
                                sizes,
                                viewport_width,
                                dpr,
                            ) {
                                out.push(RawDiscovery {
                                    url,
                                    destination: Destination::Image,
                                    priority: fetch_priority(attrs, Priority::High),
                                    // Stage 9 Rec 6: a preload
                                    // `imagesrcset` candidate is an
                                    // `imageset` initiator (L2 §3.1).
                                    from: "imageset",
                                    integrity: integrity.clone(),
                                nonce: nonce.clone(),
                                is_module: false,
                                });
                            }
                        }
                    } else if rels.contains(&"modulepreload") {
                        out.push(RawDiscovery {
                            url: href.to_string(),
                            destination: Destination::Script,
                            priority: fetch_priority(attrs, Priority::Medium),
                            from: "link[rel=modulepreload]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    } else if rels.contains(&"icon")
                        || rels.contains(&"apple-touch-icon")
                        || rels.contains(&"shortcut")
                    {
                        out.push(RawDiscovery {
                            url: href.to_string(),
                            destination: Destination::Image,
                            priority: Priority::VeryLow,
                            from: "link[rel=icon]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
                    // preconnect / dns-prefetch are not fetches; no
                    // discovery. manifest / alternate / canonical:
                    // not subresources the parser needs early.
                }
        }
        "video" => {
            // Stage 16 (M8 Phase 2, Rec 4): the element's own
            // `src` is a media discovery (preload warming — the
            // bytes land in the shared HTTP cache, and the
            // binding's authoritative fetch serves from it when
            // storable; the binding still owns selection + load,
            // so a non-storable response downloads twice — the
            // same trade-off images already make).
            if let Some(src) = attr(attrs, "src")
                && !src.trim().is_empty()
                && !src.trim_start().starts_with("data:")
            {
                out.push(RawDiscovery {
                    url: src.to_string(),
                    destination: Destination::Video,
                    priority: Priority::Low,
                    from: "video[src]",
                    integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                });
            }
            if let Some(poster) = attr(attrs, "poster")
                && !poster.trim().is_empty() && !poster.trim_start().starts_with("data:") {
                    out.push(RawDiscovery {
                        url: poster.to_string(),
                        destination: Destination::Image,
                        priority: Priority::Low,
                        from: "video[poster]",
                        integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                    });
                }
        }
        "audio" => {
            // Stage 16 (M8 Phase 2, Rec 4): as `video[src]`
            // above, for `<audio>`.
            if let Some(src) = attr(attrs, "src")
                && !src.trim().is_empty()
                && !src.trim_start().starts_with("data:")
            {
                out.push(RawDiscovery {
                    url: src.to_string(),
                    destination: Destination::Audio,
                    priority: Priority::Low,
                    from: "audio[src]",
                    integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                });
            }
        }
        // Stage 4: `iframe[src]` is a nested browsing
        // context navigation. Discovered (destination
        // named end-to-end for CSP frame-src / blocker
        // subdocument), but the preload pipeline skips
        // fetching it — the frame's renderer process owns
        // the load under sandbox/allow policy.
        "iframe" => {
            if let Some(src) = attr(attrs, "src")
                && !src.trim().is_empty()
                && attr(attrs, "srcdoc").is_none()
            {
                out.push(RawDiscovery {
                    url: src.to_string(),
                    destination: Destination::Iframe,
                    priority: Priority::High,
                    from: "iframe[src]",
                    integrity: None,
                    nonce: None,
                    is_module: false,
                });
            }
        }
        "embed" => {
            if let Some(src) = attr(attrs, "src")
                && !src.trim().is_empty() {
                    out.push(RawDiscovery {
                        url: src.to_string(),
                        destination: Destination::Other,
                        priority: Priority::Low,
                        from: "embed[src]",
                        integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                    });
                }
        }
        "object" => {
            if let Some(data) = attr(attrs, "data")
                && !data.trim().is_empty() {
                    out.push(RawDiscovery {
                        url: data.to_string(),
                        destination: Destination::Other,
                        priority: Priority::Low,
                        from: "object[data]",
                        integrity: integrity.clone(),
                    nonce: nonce.clone(),
                    is_module: false,
                    });
                }
        }
        "input" => {
            if attr(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
                && let Some(src) = attr(attrs, "src")
                    && !src.trim().is_empty() {
                        out.push(RawDiscovery {
                            url: src.to_string(),
                            destination: Destination::Image,
                            priority: Priority::Low,
                            from: "input[type=image][src]",
                            integrity: integrity.clone(),
                        nonce: nonce.clone(),
                        is_module: false,
                        });
                    }
        }
        _ => {}
    }
    out
}

/// Select the image URL for an `<img>` node from the finished DOM
/// (Stage 11 Rec 10): the `<picture>` parent's `<source>` children
/// (media/type matching, in document order), then the img's own
/// `srcset`, then `src` — the same selection [`select_img_url`]
/// performs, read off the DOM instead of a tracked source list.
/// The streaming parser calls this when it creates an `<img>`,
/// so the parser path selects exactly one candidate too.
pub fn select_img_url_from_dom(
    dom: &crate::Dom,
    img: crate::NodeId,
    viewport_width: f32,
    dpr: f32,
) -> Option<(String, bool)> {
    let srcset = dom.attr(img, "srcset").map(str::to_string);
    let sizes = dom.attr(img, "sizes").map(str::to_string);
    let src = dom.attr(img, "src").map(str::to_string);
    let mut sources = Vec::new();
    if let Some(parent) = dom.get(img).and_then(|n| n.parent)
        && dom.tag(parent) == Some("picture")
    {
        for &child in dom.children(parent) {
            if dom.tag(child) == Some("source") {
                sources.push(PictureSource {
                    // A <source> with only `src` (no `srcset`)
                    // counts as a single bare candidate.
                    srcset: dom
                        .attr(child, "srcset")
                        .map(str::to_string)
                        .or_else(|| dom.attr(child, "src").map(str::to_string)),
                    media: dom.attr(child, "media").map(str::to_string),
                    type_: dom.attr(child, "type").map(str::to_string),
                });
            }
        }
    }
    select_img_url(
        &sources,
        srcset.as_deref(),
        sizes.as_deref(),
        src.as_deref(),
        viewport_width,
        dpr,
    )
}

/// Scan buffered HTML bytes for fetchable subresources, resolved
/// against `document_url` (and any `<base href>` in the scanned
/// prefix). Best-effort: undecodable bytes become U+FFFD (the
/// tokenizer's lossy path) and an incomplete trailing sequence is
/// ignored — the main parser re-reads the same bytes authoritatively.
///
/// The scanner emits in document order and does not dedup (the Stage
/// 5 scheduler dedups by URL + destination + epoch). It DOES select
/// (Stage 11 Rec 10): an `<img>` with a `srcset` / `<picture>`
/// emits exactly ONE discovery — the selected candidate — at the
/// default viewport (1024 px, DPR 1.0). Callers with the real
/// viewport use [`scan_with_viewport`].
pub fn scan(bytes: &[u8], document_url: &str) -> Vec<DiscoveredResource> {
    scan_with_viewport(bytes, document_url, 1024.0, 1.0)
}

/// Like [`scan`], with the layout viewport width (CSS px) and
/// device pixel ratio that `srcset` / `sizes` / `<picture>`
/// selection evaluates against. The preload path calls this with
/// the shell's real viewport, so a responsive image preloads the
/// candidate the page will actually use.
pub fn scan_with_viewport(
    bytes: &[u8],
    document_url: &str,
    viewport_width: f32,
    dpr: f32,
) -> Vec<DiscoveredResource> {
    let text = String::from_utf8_lossy(bytes);
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed_str(&text);
    tokenizer.set_eof();
    let mut discoveries: Vec<DiscoveredResource> = Vec::new();
    let mut base: Option<String> = None;
    let mut template_depth: usize = 0;
    let mut picture_depth: usize = 0;
    let mut media_stack: Vec<String> = Vec::new();
    // Foreign-content tracking (Stage 15, M7 Phase 1, Rec 11): the
    // raw tokenizer has no tree, so the scanner tracks `<svg>`
    // depth itself to know when a `<script>` is foreign (inert —
    // never fetched). `<foreignObject>` re-enters HTML content,
    // so a script inside it IS an HTML script again. A
    // self-closing `<svg/>` opens nothing, so it does not count.
    // This is a heuristic pre-scan, not tree construction: the
    // streaming parser classifies from the real `Dom` namespace.
    let mut svg_depth: usize = 0;
    let mut foreign_object_depth: usize = 0;
    // The current <picture>'s <source> elements, in document
    // order (Stage 11 Rec 10): an <img> inside the picture
    // selects from these, so they are tracked, not emitted.
    let mut picture_sources: Vec<PictureSource> = Vec::new();
    let effective_base = |base: &Option<String>| -> String {
        base.clone().unwrap_or_else(|| document_url.to_string())
    };
    while let Some(token) = tokenizer.next_token() {
        match token {
            Token::Eof => break,
            Token::StartTag(tag) => {
                let name = tag.name.clone();
                match name.as_str() {
                    "template" => template_depth += 1,
                    "picture" => {
                        picture_depth += 1;
                        picture_sources.clear();
                    }
                    "video" | "audio" => media_stack.push(name.clone()),
                    "svg" if !tag.self_closing => svg_depth += 1,
                    // Tag names arrive lowercased from the tokenizer
                    // (`foreignObject` -> `foreignobject`).
                    "foreignobject" if svg_depth > 0 && !tag.self_closing => {
                        foreign_object_depth += 1
                    }
                    _ => {}
                }
                if name == "base" {
                    if base.is_none()
                        && let Some(href) = attr(&tag.attrs, "href")
                            && !href.trim().is_empty() {
                                base = Some(resolve_url(document_url, href));
                            }
                    continue;
                }
                if template_depth == 0 {
                    let in_picture = picture_depth > 0;
                    let media_tag = media_stack.last().map(String::as_str);
                    let b = effective_base(&base);
                    if name == "source" && in_picture {
                        // Tracked for the <img>'s selection, not
                        // emitted (see `classify_element`).
                        picture_sources.push(PictureSource {
                            srcset: attr(&tag.attrs, "srcset")
                                .map(str::to_string)
                                .or_else(|| attr(&tag.attrs, "src").map(str::to_string)),
                            media: attr(&tag.attrs, "media").map(str::to_string),
                            type_: attr(&tag.attrs, "type").map(str::to_string),
                        });
                        continue;
                    }
                    if name == "img" && in_picture {
                        // Record 103: `loading="lazy"` — same
                        // deferral as `classify_element`'s img arm
                        // (the tab thread's lazy sweep fetches it
                        // when it nears the viewport).
                        if attr(&tag.attrs, "loading")
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"))
                        {
                            continue;
                        }
                        // Stage 11 Rec 10: one selected candidate
                        // for the whole <picture> (source media /
                        // type first, then the img's own srcset,
                        // then src).
                        let integrity = attr(&tag.attrs, "integrity").map(str::to_string);
                        let selected = select_img_url(
                            &picture_sources,
                            attr(&tag.attrs, "srcset"),
                            attr(&tag.attrs, "sizes"),
                            attr(&tag.attrs, "src"),
                            viewport_width,
                            dpr,
                        );
                        if let Some((url, is_imageset)) = selected {
                            discoveries.push(DiscoveredResource {
                                url: resolve_url(&b, &url),
                                destination: Destination::Image,
                                priority: Priority::Low,
                                from: if is_imageset { "imageset" } else { "img[src]" },
                                integrity,
                                nonce: None,
                                is_module: false,
                            });
                        }
                        continue;
                    }
                    for raw in classify_element(
                        &name,
                        // Foreign content (see the depth tracking
                        // above): an SVG `<script>` is inert.
                        if svg_depth > 0 && foreign_object_depth == 0 {
                            NS_SVG
                        } else {
                            ""
                        },
                        &tag.attrs,
                        in_picture,
                        media_tag,
                        viewport_width,
                        dpr,
                    ) {
                        discoveries.push(DiscoveredResource {
                            url: resolve_url(&b, &raw.url),
                            destination: raw.destination,
                            priority: raw.priority,
                            from: raw.from,
                            integrity: raw.integrity.clone(),
                            // A nonce only grants script/style
                            // fetches; an icon/preload-image
                            // discovery must not carry one into
                            // img-src.
                            nonce: match raw.destination {
                                Destination::Script | Destination::Stylesheet => {
                                    raw.nonce.clone()
                                }
                                _ => None,
                            },
                            is_module: raw.is_module,
                        });
                    }
                }
            }
            Token::EndTag(tag) => match tag.name.as_str() {
                "template" => template_depth = template_depth.saturating_sub(1),
                "picture" => {
                    picture_depth = picture_depth.saturating_sub(1);
                    if picture_depth == 0 {
                        picture_sources.clear();
                    }
                }
                "video" | "audio" => {
                    media_stack.pop();
                }
                "svg" => svg_depth = svg_depth.saturating_sub(1),
                "foreignobject" => {
                    foreign_object_depth = foreign_object_depth.saturating_sub(1)
                }
                _ => {}
            },
            _ => {}
        }
    }
    discoveries
}

#[cfg(test)]
mod tests {
    use super::*;
    // NS_MATHML is used only by the tests below (the top-level
    // import was removed as unused by clippy); keep it here so the
    // lib target stays clean.
    use crate::builder::NS_MATHML;

    const DOC: &str = "https://example.com/dir/page.html";

    fn urls(found: &[DiscoveredResource]) -> Vec<&str> {
        found.iter().map(|d| d.url.as_str()).collect()
    }

    #[test]
    fn classify_element_data_block_script_is_not_discovered() {
        // Round 1 (site-compat): a `<script type="application/json"
        // src>` is a data block, never a fetch — while a `module`
        // script and a plain classic script still discover.
        let json = vec![
            ("src".to_string(), "/data.json".to_string()),
            ("type".to_string(), "application/json".to_string()),
        ];
        assert!(
            classify_element("script", "", &json, false, None, 1024.0, 1.0).is_empty(),
            "JSON data-block src must classify to nothing"
        );
        let ld = vec![
            ("src".to_string(), "/data.json".to_string()),
            ("type".to_string(), "application/ld+json".to_string()),
        ];
        assert!(
            classify_element("script", "", &ld, false, None, 1024.0, 1.0).is_empty(),
            "ld+json data-block src must classify to nothing"
        );
        let module = vec![
            ("src".to_string(), "/m.js".to_string()),
            ("type".to_string(), "module".to_string()),
        ];
        let found = classify_element("script", "", &module, false, None, 1024.0, 1.0);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].destination, Destination::Script);
        assert!(found[0].is_module, "module script stays a module discovery");
        let classic = vec![("src".to_string(), "/s.js".to_string())];
        let found = classify_element("script", "", &classic, false, None, 1024.0, 1.0);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].destination, Destination::Script);
        assert!(!found[0].is_module);
    }

    #[test]    fn discovers_script_img_stylesheet() {
        let found = scan(
            br#"<link rel=stylesheet href="a.css"><script src="/s.js"></script><img src="i.png">"#,
            DOC,
        );
        assert_eq!(
            urls(&found),
            vec![
                "https://example.com/dir/a.css",
                "https://example.com/s.js",
                "https://example.com/dir/i.png",
            ]
        );
        assert_eq!(found[0].destination, Destination::Stylesheet);
        assert_eq!(found[0].priority, Priority::High);
        assert_eq!(found[1].destination, Destination::Script);
        assert_eq!(found[2].destination, Destination::Image);
        assert_eq!(found[2].priority, Priority::Low);
    }

    #[test]
    fn svg_script_src_is_not_discovered_but_html_script_is() {
        // Stage 15 (M7 Phase 1, Rec 11): an SVG <script> is inert
        // — its src must never become a Script discovery — while a
        // following HTML <script> still fetches.
        let found = scan(
            br#"<svg><script src="/svg.js"></script></svg><script src="/html.js"></script>"#,
            DOC,
        );
        assert_eq!(urls(&found), vec!["https://example.com/html.js"]);
        assert_eq!(found[0].destination, Destination::Script);
    }

    #[test]
    fn svg_image_href_is_discovered_as_image() {
        // Stage 15 (M7 Phase 3, Rec 10): `<svg><image href>` is
        // preloaded like an <img> (Destination::Image, same
        // gates); a fragment-only href is not a fetch, and
        // `xlink:href` works too.
        let found = scan(
            br##"<svg><image href="/a.png"/><image xlink:href="/b.png"/><image href="#frag"/></svg>"##,
            DOC,
        );
        assert_eq!(
            urls(&found),
            vec!["https://example.com/a.png", "https://example.com/b.png"]
        );
        assert!(found.iter().all(|d| d.destination == Destination::Image));
    }

    #[test]
    fn svg_script_in_foreign_object_is_discovered() {
        // Inside <foreignObject> content is HTML again, so a
        // <script> there IS an HTML script and fetches.
        let found = scan(
            br#"<svg><foreignObject><script src="/fo.js"></script></foreignObject></svg>"#,
            DOC,
        );
        assert_eq!(urls(&found), vec!["https://example.com/fo.js"]);
        assert_eq!(found[0].destination, Destination::Script);
    }

    #[test]
    fn classify_element_script_namespace_gate() {
        // Direct unit check of the classifier: same tag + attrs,
        // different namespace.
        let attrs = vec![("src".to_string(), "/s.js".to_string())];
        let svg = classify_element("script", NS_SVG, &attrs, false, None, 1024.0, 1.0);
        assert!(svg.is_empty(), "SVG script must classify to nothing");
        let html = classify_element("script", "", &attrs, false, None, 1024.0, 1.0);
        assert_eq!(html.len(), 1);
        assert_eq!(html[0].destination, Destination::Script);
        let mathml = classify_element("script", NS_MATHML, &attrs, false, None, 1024.0, 1.0);
        assert!(mathml.is_empty(), "MathML script must classify to nothing");
    }

    #[test]
    fn discovers_preload_srcset_poster() {
        // Stage 11 Rec 10: a srcset selects ONE candidate (dpr
        // 1.0 → the 1x), not every candidate.
        let found = scan(
            br#"<link rel=preload as=font href="f.woff2"><img srcset="a.png 1x, b.png 2x"><video poster="p.jpg"></video>"#,
            DOC,
        );
        assert_eq!(found[0].destination, Destination::Font);
        assert_eq!(found[0].url, "https://example.com/dir/f.woff2");
        assert_eq!(
            urls(&found[1..]),
            vec!["https://example.com/dir/a.png", "https://example.com/dir/p.jpg",]
        );
        assert_eq!(found[1].from, "imageset");
        assert_eq!(found[2].from, "video[poster]");
    }

    #[test]
    fn iframe_src_is_discovered_as_iframe_destination() {
        // Stage 4: an <iframe src> is a nested browsing
        // context navigation — discovered with the Iframe
        // destination (the preload pipeline skips fetching
        // it; the frame renderer owns the load). A srcdoc
        // iframe discovers nothing (no fetch at all).
        let found = scan(
            br#"<img src="i.png"><iframe src="https://frames.example.com/x"></iframe><iframe srcdoc="<p>hi</p>" src="https://frames.example.com/y"></iframe><script src="s.js"></script>"#,
            DOC,
        );
        let frames: Vec<_> = found
            .iter()
            .filter(|d| d.destination == Destination::Iframe)
            .collect();
        assert_eq!(frames.len(), 1, "one iframe discovery: {found:?}");
        assert_eq!(frames[0].url, "https://frames.example.com/x");
        assert_eq!(frames[0].from, "iframe[src]");
    }

    #[test]
    fn template_contents_are_skipped() {
        // Blind spot, by design: <template> is inert.
        let found = scan(
            br#"<template><img src="hidden.png"></template><img src="shown.png">"#,
            DOC,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/shown.png"]);
    }

    #[test]
    fn base_href_applies_after_it_appears() {
        // Base-resolution hazard: resources before the <base> resolve
        // against the document URL; later ones use the base.
        let found = scan(
            br#"<img src="a.png"><base href="https://cdn.example.com/x/"><img src="b.png">"#,
            DOC,
        );
        assert_eq!(
            urls(&found),
            vec![
                "https://example.com/dir/a.png",
                "https://cdn.example.com/x/b.png",
            ]
        );
    }

    #[test]
    fn entities_in_attribute_values_are_decoded() {
        // Attribute decoding is shared with the main parser: the
        // tokenizer decodes &amp; before the scanner ever sees it.
        let found = scan(br#"<img src="a.png?x=1&amp;y=2">"#, DOC);
        assert_eq!(urls(&found), vec!["https://example.com/dir/a.png?x=1&y=2"]);
    }

    #[test]
    fn data_urls_are_discovered_for_the_image_pipeline() {
        // On-box fixes round: a `data:` <img> src IS a
        // discovery — it goes to the image pipeline, which
        // decodes it inline; it never reaches the broker as a
        // network fetch. An empty src still discovers nothing.
        let found = scan(
            br#"<img src="data:image/png;base64,AAA"><img src=""><script src="s.js"></script>"#,
            DOC,
        );
        assert_eq!(
            urls(&found),
            vec![
                "data:image/png;base64,AAA",
                "https://example.com/dir/s.js"
            ]
        );
        assert_eq!(found[0].destination, Destination::Image);
    }

    #[test]
    fn source_in_picture_is_selected_by_the_img_in_video_is_other() {
        // Stage 11 Rec 10: a <picture> <source> emits nothing on
        // its own — the <img> selects from it. A <source> in a
        // <video> is Video (Stage 16 Phase 1, Rec 2: before this
        // it was `Other`, which capped media at 10 MiB).
        let found = scan(
            br#"<picture><source srcset="p.webp"><img src="fallback.png"></picture><video><source src="v.mp4"></video><audio><source src="a.mp3"></audio>"#,
            DOC,
        );
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0].destination, Destination::Image);
        assert_eq!(found[0].url, "https://example.com/dir/p.webp");
        assert_eq!(found[0].from, "imageset");
        assert_eq!(found[1].destination, Destination::Video);
        assert_eq!(found[1].url, "https://example.com/dir/v.mp4");
        assert_eq!(found[2].destination, Destination::Audio);
        assert_eq!(found[2].url, "https://example.com/dir/a.mp3");
        // And a <picture> with no <img> selects nothing.
        let found = scan(br#"<picture><source srcset="p.webp"></picture>"#, DOC);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn media_element_own_src_is_discovered() {
        // Stage 16 (M8 Phase 2, Rec 4): a `<video>` / `<audio>`
        // element's own `src` is a media discovery (before this
        // only the poster was discovered and the `src` fetched
        // nothing at all); a `data:` src is not a fetch.
        let found = scan(
            br#"<video src="v.mp4" poster="p.png"></video><audio src="a.mp3"></audio><video src="data:video/mp4;base64,AAA"></video>"#,
            DOC,
        );
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0].destination, Destination::Video);
        assert_eq!(found[0].url, "https://example.com/dir/v.mp4");
        assert_eq!(found[0].from, "video[src]");
        assert_eq!(found[1].destination, Destination::Image);
        assert_eq!(found[1].url, "https://example.com/dir/p.png");
        assert_eq!(found[1].from, "video[poster]");
        assert_eq!(found[2].destination, Destination::Audio);
        assert_eq!(found[2].url, "https://example.com/dir/a.mp3");
        assert_eq!(found[2].from, "audio[src]");
    }

    #[test]
    fn srcset_and_picture_candidates_are_labelled_imageset() {
        // Stage 9 Rec 6 (Mixed Content L2 §3.1): `srcset` /
        // `<picture>` image candidates carry the `imageset`
        // initiator label, so the mixed-content gate can block
        // them instead of auto-upgrading. Plain `img[src]` keeps
        // its own label (and keeps auto-upgrading). Stage 11 Rec
        // 10: each srcset selects ONE candidate, and a <picture>
        // with no <img> selects nothing.
        let found = scan(
            br#"<img src="plain.png"><img srcset="a.png 1x, b.png 2x"><picture><source src="p.jpg"><source srcset="q.webp"></picture><link rel="preload" as="image" href="h.png" imagesrcset="i.png 1x">"#,
            DOC,
        );
        let labels: Vec<&str> = found.iter().map(|d| d.from).collect();
        assert_eq!(
            labels,
            vec!["img[src]", "imageset", "link[rel=preload]", "imageset",],
            "srcset/picture candidates are imageset: {found:?}"
        );
        assert_eq!(
            urls(&found),
            vec![
                "https://example.com/dir/plain.png",
                "https://example.com/dir/a.png",
                "https://example.com/dir/h.png",
                "https://example.com/dir/i.png",
            ]
        );
        // And a `<source>` outside a `<picture>` is not.
        let found = scan(br#"<source src="s.jpg">"#, DOC);
        assert_eq!(found[0].from, "source[src]");
    }

    #[test]
    fn srcset_data_url_candidate_is_kept_whole() {
        // On-box fixes round: a `data:` candidate in a srcset
        // survives the comma split (its payload comma is not a
        // separator) and keeps its descriptor.
        let cands = parse_srcset("a.png 1x, data:image/png;base64,AAA 2x");
        assert_eq!(cands.len(), 2, "{cands:?}");
        assert_eq!(cands[0].url, "a.png");
        assert_eq!(cands[1].url, "data:image/png;base64,AAA");
        assert_eq!(cands[1].descriptor, SrcsetDescriptor::Density(2.0));
        let cands = parse_srcset("data:image/png;base64,AAA");
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].url, "data:image/png;base64,AAA");
    }

    #[test]
    fn integrity_attribute_lands_on_discoveries() {
        // Stage 9 Rec 14 (SRI): the `integrity` attribute on an
        // img / script / link rides its discovery verbatim.
        let found = scan(
            br#"<script src="s.js" integrity="sha256-abc"></script><img src="i.png" integrity="sha384-def"><link rel=stylesheet href="a.css" integrity="sha512-ghi">"#,
            DOC,
        );
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].integrity.as_deref(), Some("sha256-abc"));
        assert_eq!(found[0].from, "script[src]");
        assert_eq!(found[1].integrity.as_deref(), Some("sha384-def"));
        assert_eq!(found[1].from, "img[src]");
        assert_eq!(found[2].integrity.as_deref(), Some("sha512-ghi"));
        assert_eq!(found[2].from, "link[rel=stylesheet]");
        // A srcset candidate shares its <img>'s integrity value
        // (and only the selected candidate is emitted).
        let found = scan(
            br#"<img srcset="a.png 1x, b.png 2x" integrity="sha256-xyz">"#,
            DOC,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, "https://example.com/dir/a.png");
        assert_eq!(found[0].integrity.as_deref(), Some("sha256-xyz"));
        assert_eq!(found[0].from, "imageset");
    }

    #[test]
    fn integrity_absent_without_the_attribute() {
        // No `integrity` attribute: None, not an empty string.
        let found = scan(
            br#"<script src="s.js"></script><img src="i.png"><link rel=stylesheet href="a.css">"#,
            DOC,
        );
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|d| d.integrity.is_none()));
        // Elements that never carry integrity metadata per the
        // HTML spec don't get it even when the attribute is present.
        let found = scan(
            br#"<video poster="p.jpg" integrity="sha256-abc"></video><embed src="e.swf" integrity="sha256-abc"><source src="s.jpg" integrity="sha256-abc">"#,
            DOC,
        );
        assert!(!found.is_empty());
        assert!(found.iter().all(|d| d.integrity.is_none()), "{found:?}");
    }

    #[test]
    fn nonce_attribute_lands_on_script_and_stylesheet_discoveries() {
        // CSP strict-dynamic record: the `nonce` attribute on a
        // script / stylesheet link rides its discovery verbatim
        // (the fetch gate matches it under 'strict-dynamic');
        // other elements/destinations never carry one.
        let found = scan(
            br#"<script src="s.js" nonce="abc123"></script><link rel=stylesheet href="a.css" nonce="def456"><img src="i.png" nonce="ghi789"><link rel=icon href="f.ico" nonce="jkl012">"#,
            DOC,
        );
        assert_eq!(found.len(), 4);
        assert_eq!(found[0].nonce.as_deref(), Some("abc123"));
        assert_eq!(found[0].from, "script[src]");
        assert_eq!(found[1].nonce.as_deref(), Some("def456"));
        assert_eq!(found[1].from, "link[rel=stylesheet]");
        assert_eq!(found[2].nonce, None, "img nonce must not ride");
        assert_eq!(found[3].nonce, None, "icon nonce must not ride");
        // Absent attribute: None, not an empty string.
        let found = scan(br#"<script src="s.js"></script>"#, DOC);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].nonce, None);
    }

    #[test]
    fn resolve_url_shapes() {
        assert_eq!(
            resolve_url("https://example.com/dir/page.html", "a.css"),
            "https://example.com/dir/a.css"
        );
        assert_eq!(
            resolve_url("https://example.com/dir/page.html", "/abs.css"),
            "https://example.com/abs.css"
        );
        assert_eq!(
            resolve_url("https://example.com/dir/page.html", "https://cdn.example.com/x.css"),
            "https://cdn.example.com/x.css"
        );
        assert_eq!(
            resolve_url("https://example.com/dir/page.html", "../up.css"),
            "https://example.com/up.css"
        );
    }

    /// Record 106: the effective base URL — first `<base href>`
    /// in tree order wins, resolved against the document URL;
    /// no usable base means the document URL itself.
    #[test]
    fn record106_effective_base_url_first_base_wins() {
        let dom = crate::parse(
            "<html><head><base href=\"https://cdn.example/assets/\"></head>\
             <body><a href=\"page.html\">x</a></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://cdn.example/assets/"
        );
        // No base: the document URL.
        let dom = crate::parse("<html><head></head><body><a href=\"page.html\">x</a></body></html>");
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://example.com/dir/page.html"
        );
        // Second base ignored; empty href ignored; base without
        // href ignored.
        let dom = crate::parse(
            "<html><head><base href=\"https://first.example/\"><base href=\"https://second.example/\"></head><body></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://first.example/"
        );
        let dom = crate::parse(
            "<html><head><base href=\"   \"><base href=\"https://cdn.example/\"></head><body></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://cdn.example/"
        );
        let dom = crate::parse(
            "<html><head><base target=\"_blank\"><base href=\"https://cdn.example/\"></head><body></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://cdn.example/"
        );
        // Relative base href resolves against the document URL.
        let dom = crate::parse(
            "<html><head><base href=\"/assets/\"></head><body></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://example.com/assets/"
        );
        // A base after the link still applies to the finished
        // document (streaming discoveries made before it arrived
        // already resolved — see the scanner blind-spot note).
        let dom = crate::parse(
            "<html><head></head><body><a href=\"page.html\">x</a><base href=\"https://cdn.example/\"></body></html>",
        );
        assert_eq!(
            effective_base_url(&dom, "https://example.com/dir/page.html"),
            "https://cdn.example/"
        );
    }

    // Stage 11 Rec 10: srcset / sizes / <picture> selection.

    #[test]
    fn srcset_w_selection_uses_sizes_and_viewport() {
        // sizes="(max-width: 600px) 400px, 800px": at a 500px
        // viewport the source size is 400px → the smallest
        // candidate ≥ 400px (800w); at 1024px the source is
        // 800px → the 800w candidate exactly.
        let found = scan_with_viewport(
            br#"<img srcset="small.png 200w, medium.png 800w, large.png 1600w" sizes="(max-width: 600px) 400px, 800px">"#,
            DOC,
            500.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/medium.png"]);
        let found = scan_with_viewport(
            br#"<img srcset="small.png 200w, medium.png 800w, large.png 1600w" sizes="(max-width: 600px) 400px, 800px">"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/medium.png"]);
        // No candidate wide enough: the largest.
        let found = scan_with_viewport(
            br#"<img srcset="small.png 200w, medium.png 800w" sizes="2000px">"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/medium.png"]);
        // No sizes: 100vw.
        let found = scan_with_viewport(
            br#"<img srcset="small.png 200w, medium.png 800w, large.png 1600w">"#,
            DOC,
            500.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/medium.png"]);
    }

    #[test]
    fn srcset_x_selection_uses_device_pixel_ratio() {
        let html = br#"<img srcset="a.png 1x, b.png 2x, c.png 3x">"#;
        // DPR 1.0 → 1x; DPR 2.0 → 2x; DPR 2.5 → 3x (smallest ≥ dpr).
        assert_eq!(
            urls(&scan_with_viewport(html, DOC, 1024.0, 1.0)),
            vec!["https://example.com/dir/a.png"]
        );
        assert_eq!(
            urls(&scan_with_viewport(html, DOC, 1024.0, 2.0)),
            vec!["https://example.com/dir/b.png"]
        );
        assert_eq!(
            urls(&scan_with_viewport(html, DOC, 1024.0, 2.5)),
            vec!["https://example.com/dir/c.png"]
        );
        // DPR past the largest: the largest.
        assert_eq!(
            urls(&scan_with_viewport(html, DOC, 1024.0, 4.0)),
            vec!["https://example.com/dir/c.png"]
        );
    }

    #[test]
    fn media_matches_resolution_uses_dpr() {
        assert!(media_matches_with_dpr("(min-resolution: 2dppx)", 1024.0, 2.0));
        assert!(!media_matches_with_dpr("(min-resolution: 2dppx)", 1024.0, 1.0));
        assert!(media_matches_with_dpr("(max-resolution: 192dpi)", 1024.0, 1.5));
        assert!(media_matches_with_dpr(
            "(-webkit-min-device-pixel-ratio: 2)",
            1024.0,
            2.0
        ));
        assert!(media_matches_with_dpr(
            "screen and (min-width: 700px) and (min-resolution: 1.5x)",
            1024.0,
            2.0
        ));
        // Plain media_matches stays DPR 1.
        assert!(!media_matches("(min-resolution: 2dppx)", 1024.0));
    }

    #[test]
    fn media_matches_only_and_not_qualifiers() {
        // Apple's breakpoint queries: `only screen and
        // (max-width: …)` — the `only` qualifier is a no-op, so
        // the query matches exactly like the unqualified form.
        assert!(media_matches("only screen and (max-width: 734px)", 700.0));
        assert!(!media_matches("only screen and (max-width: 734px)", 1024.0));
        assert!(media_matches("only screen and (max-width: 1068px)", 1024.0));
        assert!(media_matches("only screen and (min-width: 1069px)", 1200.0));
        assert!(!media_matches("only screen and (min-width: 1069px)", 1024.0));
        // `not <type>` inverts the type match: `not print` holds
        // on screen, `not screen` does not.
        assert!(media_matches("not print", 1024.0));
        assert!(!media_matches("not screen", 1024.0));
        assert!(!media_matches("not screen and (max-width: 734px)", 700.0));
        // Unqualified forms are unchanged.
        assert!(media_matches("screen and (max-width: 734px)", 700.0));
        assert!(!media_matches("print", 1024.0));
        assert!(media_matches("all and (min-width: 1069px)", 1200.0));
    }

    #[test]
    fn picture_source_media_and_type_matching() {
        // The first source whose media matches AND whose type is
        // supported wins; a WebP source is picked on this build.
        // (Stage 15, M7 Phase 3, Rec 12: an SVG source is a
        // candidate too — see the tail of this test.)
        let found = scan_with_viewport(
            br#"<picture><source media="(max-width: 600px)" srcset="small.webp" type="image/webp"><source srcset="big.png"><img src="fallback.png"></picture>"#,
            DOC,
            500.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/small.webp"]);
        // At a wide viewport the first source's media fails, so
        // the second source wins.
        let found = scan_with_viewport(
            br#"<picture><source media="(max-width: 600px)" srcset="small.webp" type="image/webp"><source srcset="big.png"><img src="fallback.png"></picture>"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/big.png"]);
        // Record 103: BMP is a supported type now (pluto-paint
        // decodes it) — a BMP <source> wins over the img
        // fallback. AVIF is the unsupported type now (no AVIF
        // decoder exists in this tree).
        let found = scan_with_viewport(
            br#"<picture><source srcset="vector.bmp" type="image/bmp"><img src="fallback.png"></picture>"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/vector.bmp"]);
        let found = scan_with_viewport(
            br#"<picture><source srcset="photo.avif" type="image/avif"><img src="fallback.png"></picture>"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/fallback.png"]);
        // Stage 15 (M7 Phase 3, Rec 12): an SVG <source> IS a
        // candidate now (the M7 rasteriser decodes it) — with no
        // media gate it wins over the img fallback.
        let found = scan_with_viewport(
            br#"<picture><source srcset="vector.svg" type="image/svg+xml"><img src="fallback.png"></picture>"#,
            DOC,
            1024.0,
            1.0,
        );
        assert_eq!(urls(&found), vec!["https://example.com/dir/vector.svg"]);
        assert!(source_type_supported(Some("image/svg+xml")));
        assert!(!source_type_supported(Some("image/avif")));
    }

    #[test]
    fn select_img_url_from_dom_reads_picture_sources() {
        // The DOM path (streaming parser): same selection, read
        // off the finished DOM.
        let dom = crate::parse(
            r#"<picture><source media="(max-width: 600px)" srcset="small.webp"><img src="fallback.png"></picture>"#,
        );
        let img = {
            let mut found = None;
            let mut stack = vec![dom.root().unwrap()];
            while let Some(id) = stack.pop() {
                if dom.tag(id) == Some("img") {
                    found = Some(id);
                    break;
                }
                stack.extend(dom.children(id).iter().rev());
            }
            found.expect("img in DOM")
        };
        assert_eq!(
            select_img_url_from_dom(&dom, img, 500.0, 1.0),
            Some(("small.webp".to_string(), true))
        );
        assert_eq!(
            select_img_url_from_dom(&dom, img, 1024.0, 1.0),
            Some(("fallback.png".to_string(), false))
        );
    }

    // Stage 11 Rec 6: connection hints.

    #[test]
    fn scan_hints_finds_preconnect_and_dns_prefetch() {
        let hints = scan_hints(
            br#"<link rel="preconnect" href="https://cdn.example.com"><link rel="dns-prefetch" href="//fonts.example.com"><link rel="stylesheet" href="a.css">"#,
            DOC,
        );
        assert_eq!(hints.len(), 2);
        assert_eq!(hints[0].kind, HintKind::Preconnect);
        assert_eq!(hints[0].url, "https://cdn.example.com/");
        assert_eq!(hints[1].kind, HintKind::DnsPrefetch);
        assert_eq!(hints[1].url, "https://fonts.example.com/");
        // No hints on a page without them — and a stylesheet is
        // not a hint.
        assert!(scan_hints(br#"<link rel="stylesheet" href="a.css">"#, DOC).is_empty());
    }

    // --- Record 103 (images round) ---

    fn img_attrs(src: &str, loading: Option<&str>) -> Vec<(String, String)> {
        let mut attrs = vec![("src".to_string(), src.to_string())];
        if let Some(loading) = loading {
            attrs.push(("loading".to_string(), loading.to_string()));
        }
        attrs
    }

    fn raw_urls(found: &[RawDiscovery]) -> Vec<&str> {
        found.iter().map(|d| d.url.as_str()).collect()
    }

    #[test]
    fn record103_lazy_img_is_not_discovered() {
        // `loading="lazy"` defers the fetch to the tab thread's
        // lazy sweep — neither the preload scan nor the parser
        // report may discover it eagerly.
        assert!(
            classify_element("img", "", &img_attrs("/a.png", Some("lazy")), false, None, 1024.0, 1.0)
                .is_empty(),
            "lazy img classifies to nothing"
        );
        // Case-insensitive, and surrounding whitespace is trimmed.
        assert!(
            classify_element("img", "", &img_attrs("/a.png", Some(" LAZY ")), false, None, 1024.0, 1.0)
                .is_empty()
        );
        // A lazy img inside a <picture> is skipped by the scan path.
        let found = scan(
            br#"<picture><source srcset="/webp.webp" type="image/webp"><img src="/a.png" loading="lazy"></picture>"#,
            DOC,
        );
        assert!(found.is_empty(), "lazy picture img discovers nothing: {:?}", urls(&found));
        // Eager / absent / invalid loading still discovers.
        for loading in [None, Some("eager"), Some("auto"), Some("")] {
            let found = classify_element("img", "", &img_attrs("/a.png", loading), false, None, 1024.0, 1.0);
            assert_eq!(raw_urls(&found), vec!["/a.png"], "loading={loading:?} still discovers");
        }
        let found = scan(br#"<img src="/a.png" loading="lazy"><img src="/b.png">"#, DOC);
        assert_eq!(urls(&found), vec!["https://example.com/b.png"], "only the eager img scans");
    }

    #[test]
    fn record103_source_type_bmp_and_ico_select() {
        // BMP and ICO decode in pluto-paint but were missing from
        // the supported-type list, so a <source> naming them fell
        // through to the img fallback.
        assert!(source_type_supported(Some("image/bmp")));
        assert!(source_type_supported(Some("image/x-icon")));
        assert!(source_type_supported(Some("image/vnd.microsoft.icon")));
        assert!(source_type_supported(Some("image/webp")));
        assert!(!source_type_supported(Some("image/avif")), "no AVIF decoder exists");
        assert!(!source_type_supported(Some("image/tiff")));
        let dom = crate::parse(
            "<picture><source srcset=\"/icon.ico\" type=\"image/x-icon\"><img src=\"/fallback.png\"></picture>",
        );
        let img = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.tag(id) == Some("img"))
            .expect("img node");
        assert_eq!(
            select_img_url_from_dom(&dom, img, 1024.0, 1.0),
            Some(("/icon.ico".to_string(), true)),
            "ICO source wins over the fallback"
        );
    }
}

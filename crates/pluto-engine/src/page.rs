//! Page pipeline (M1.4, extended M2 / Stage 6 application):
//! fetch -> streaming parse -> layout -> paint.
//!
//! Fetch and parse happen once per navigation; layout is cheap and
//! repeatable, so the parsed [`Document`] is retained and re-laid-out
//! whenever the viewport changes — a resize never refetches.
//!
//! The layout viewport is a single stored value owned by the shell:
//! the page area of the window (window minus chrome), reported by the
//! viewport widget. It starts at [`DEFAULT_VIEWPORT`] (the default
//! window size in this libcosmic pin) and is corrected by the first
//! bounds report. There is no fixed layout size anymore — the old
//! 1024x768 constant was the mobile 980-1024px fallback applied to a
//! desktop window, and it left the canvas stopping at 1024px on a
//! maximised window.
//!
//! Errors never crash the app: a failed fetch or layout renders as a
//! real page (an error document run through the same pipeline), and the
//! status line says what happened.
//!
//! # M2 load path (R9 / R18)
//!
//! The document body is fed to the streaming parser
//! ([`pluto_html::Parser`]) in 4 KiB chunks, and the events each feed
//! surfaces drive subresource work while parsing continues:
//!
//! * `StylesheetDiscovered { href }` — the sheet is fetched through
//!   the worker's [`ResourceLoader`] as `Destination::Stylesheet`, in
//!   document order, before the next chunk is fed. The `media`
//!   attribute is honoured as a condition (like `@media`): the sheet
//!   is still fetched, but its rules only apply when the media query
//!   holds at layout time. `@import` inside a fetched sheet resolves
//!   against the *importing sheet's* URL, is fetched serially, and is
//!   inserted in place (its rules land before the importing sheet's
//!   own rules, layer preserved).
//! * Render-blocking: the first display list is not submitted until
//!   this load returns, and it only returns once every
//!   render-blocking stylesheet has loaded or errored — or the
//!   [`RENDER_BLOCKING_TIMEOUT`] (5 s total from the navigation
//!   fetch) fires, after which the page renders with whatever sheets
//!   arrived. A sheet that fails outright (network error, HTTP
//!   error status, blocked…) is skipped for first paint, never
//!   fatal — but, like a timed-out sheet, it is recorded as pending
//!   (`Document::pending_stylesheets`, Record 154) and the tab
//!   thread re-fetches it once after commit and applies it late
//!   (`Document::apply_late_stylesheets`), so one transient failure
//!   does not leave the page unstyled for the whole session (the
//!   github.com plain-list report). A late sheet restyles the page,
//!   like a real browser's (site-compat round: Facebook's 2.87 MB
//!   sheet timed out at 5 s and never landed).
//! * `ScriptPaused` — a classic parser-blocking script: an external
//!   `src` is fetched as `Destination::Script` and its bytes held
//!   (NOT executed — no JS engine until M4/Stage 7); an inline
//!   script's text is held the same way. The parser resumes after
//!   the fetch completes, or after [`SCRIPT_FETCH_GRACE`] (2 s,
//!   Fix 1 record 147) if the fetch has not landed — the script is
//!   then skipped, the same outcome as a fetch timeout. `defer`
//!   scripts queue in document order (run after parse — Stage 7,
//!   stored only); `async` scripts never stall the feed on their
//!   fetch (Fix 1): if their bytes are not already here they are
//!   fetched detached, settled concurrently at the end of the
//!   parse, and — Record 157 — executed on arrival after commit
//!   if still in flight then, never dropped. This is
//!   the documented M2 simplification: the parser resumes after
//!   fetch, scripts are not executed — do NOT read it as spec
//!   behaviour.
//! * `EncodingIndicator` — Pluto decodes UTF-8 lossy only. A UTF-8
//!   label (e.g. `<meta charset="utf-8">`) restarts the parse once
//!   from the buffered prefix (the restart path is exercised, and
//!   already-fetched sheets/scripts are deduped, never refetched).
//!   A non-UTF-8 label is logged and the parse continues lossy —
//!   honouring it needs a real decoder (an encoding crate), which is
//!   a documented follow-up, not done here.
//! * The preload scanner runs over the fetched body before parsing
//!   and fires off fetches for discovered resources through the
//!   loader; dedup is the Stage 5 scheduler's job (same
//!   URL + destination + credentials + top-level site coalesce), so
//!   scanner and parser fetches never double-download. Scanning the
//!   whole body post-fetch was the M2 simplification; Record 150
//!   landed the follow-up — true network streaming: the document
//!   fetch is an event stream (`FetchSource::fetch_stream`), chunks
//!   feed the parser as they arrive, the preload scan runs once
//!   over the first 64 KiB, and a snapshot of the document-so-far
//!   commits for first paint when `<body>` is created, so a page
//!   paints before its body finishes arriving.
//!
//! Stylesheet arrival is a full restyle (M2 rule): the merged sheet
//! is rebuilt from the document's style sources in document order —
//! UA sheet underneath (applied by layout), then inline `<style>` and
//! external sheets interleaved in document order — and the document
//! is re-laid-out from it. [`Document`] therefore carries its
//! `base_url` (the final URL after redirects), which relative URLs
//! resolve against.

use crate::images::ImageRequest;
use crate::renderer::LoadOutcome;use pluto_css::{MediaCondition, Stylesheet};
use pluto_html::DomEvent;
use pluto_html::{
    Dom, NodeId, Parser, resolve_url, scan_hints, scan_with_viewport,
};
use pluto_html::{Destination as HtmlDestination, Priority as HtmlPriority};
use pluto_ipc::{
    CredentialsMode, Destination, Origin, Priority, RendererToBrowser, RequestMode,
    ResourceEvent, ResourceRequest, origin_of,
};
use pluto_js::ModuleSources;
use pluto_layout::{ElementState, LayoutTree, Theme};
use pluto_net::csp::{PolicySet, Violation, inline_style_allowed};
use pluto_paint::DisplayList;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

/// Sinks a load reports into while it runs (Stage 11 Rec 1/9):
/// image discoveries go to the tab thread's image pipeline
/// (fetch + decode, owned by the tab thread — the load task
/// never fetches image bytes itself), and document-fetch
/// progress goes to the shell's progress bar. Both optional:
/// `None` keeps the old behaviour (images never fetched,
/// no progress reported). The senders are `UnboundedSender`s so
/// a slow tab thread never blocks the load.
pub struct LoadSinks {
    pub images: Option<UnboundedSender<ImageRequest>>,
    /// `(epoch, received, total)` — epoch-tagged so the shell can
    /// drop progress that lands after the commit (2026-12-20).
    pub progress: Option<UnboundedSender<(u64, u64, Option<u64>)>>,
    /// Stage 12 Rec 1: the tab's shared pre-fetched module
    /// sources. The load fills it while fetching module scripts
    /// (see `StreamingLoad::fetch_module_graph`); the realm's
    /// loader reads from it. `None` when no JS is attached.
    pub module_sources: Option<ModuleSources>,
    /// Record 124 (M10 Rec 2): the tab thread's event sender to
    /// the shell. The load reports a `<meta http-equiv=
    /// "Content-Security-Policy">` through it (`RendererToBrowser::MetaCsp`)
    /// so the shell can extend the broker's policy container in
    /// broker mode. `None` in tests / loads with no shell.
    pub events: Option<tokio::sync::mpsc::Sender<RendererToBrowser>>,
    /// Record 150: the tab thread's outcome sender for first-paint
    /// partial documents — the load sends a snapshot of the document
    /// as parsed so far when `<body>` is first created, so the tab
    /// paints before the body finishes arriving. `None` in tests /
    /// loads with no shell (the load just never sends one).
    pub partial_tx: Option<tokio::sync::mpsc::UnboundedSender<LoadOutcome>>,
    /// Record 171 (no-JS mode): whether scripting is enabled
    /// for this load. `false` parses with scripting off
    /// (`<noscript>` contents become real elements), never
    /// fetches an external script (parser-blocking, async,
    /// defer, module, preload — none of them), and never
    /// hands a script to the hooks. Defaults to `true`.
    pub scripting: bool,
    /// Stage 4 frame load context; None top-level.
    pub frame: Option<FrameLoadContext>,
}
#[derive(Debug, Clone, Default)]
pub struct FrameLoadContext {
    pub ancestor_origins: Vec<String>,
    pub resolution_base_url: Option<String>,
    pub document_origin: Option<String>,
    pub allow_downloads: bool,
}

impl Default for LoadSinks {
    fn default() -> Self {
        Self {
            images: None,
            progress: None,
            module_sources: None,
            events: None,
            partial_tx: None,
            scripting: true,
            frame: None,
        }
    }
}

impl LoadSinks {
    /// No sinks: the load behaves as before Stage 11.
    #[allow(dead_code)]
    pub fn none() -> Self {
        Self::default()
    }
}

/// Maximum preconnects per page (Stage 11 Rec 6): only the
/// critical-path origins get a full DNS+TCP+TLS warm; the rest
/// get DNS-only prefetch.
pub const MAX_PRECONNECTS_PER_PAGE: usize = 3;

/// Startup guess for the layout viewport: the default window size (record
/// 135 sets the real saved size via `Settings::size()` when there is one;
/// with none the window opens 1024x768). The viewport widget reports its
/// real bounds on the first frame and the shell corrects this; it is never
/// used as a layout size after that.
pub const DEFAULT_VIEWPORT: (f32, f32) = (1024.0, 768.0);

/// Total render-blocking budget for external stylesheets, from the
/// navigation fetch starting. When it fires, the page renders with
/// whatever sheets arrived; a sheet still in flight is recorded in
/// `StreamingLoad::sheet_retry` (not dropped) and the tab
/// thread fetches it after commit and applies it late
/// (`Document::apply_late_stylesheets`) — a late sheet restyles the
/// page like a real browser's, instead of never landing at all
/// (site-compat round: Facebook's 2.87 MB sheet). 5 s, matching the
/// rough browser convention of not holding first paint hostage to CSS.
pub const RENDER_BLOCKING_TIMEOUT: Duration = Duration::from_secs(5);

/// Fix 1 (perf, record 147): the longest one script fetch may
/// stall the parse. A parser-blocking script used to wait out the
/// scheduler's full 20 s total timeout before the parse resumed —
/// 3 slow scripts at ~10 s is ~30 s, 6 at 20 s is ~120 s, and
/// the parse just waited. Now a script fetch that has not landed
/// in 2 s is skipped (empty miss, logged) and the parse resumes:
/// the same outcome as the 20 s timeout, with a shorter fuse.
/// Trade-off, stated plainly: on a genuinely slow link a legit
/// script can be skipped that the old code would have waited for.
/// The preload scanner fires static scripts in parallel before
/// parsing, so by the time a pause is reached the bytes are
/// usually already here (or nearly) and the grace rarely fires —
/// it is a backstop for stalled fetches, not the common path.
pub const SCRIPT_FETCH_GRACE: Duration = Duration::from_secs(2);

/// Maximum `@import` nesting followed while loading stylesheets.
/// Cycles and pathological chains stop here instead of looping.
pub const MAX_IMPORT_DEPTH: usize = 5;

/// Maximum module import-graph depth followed while pre-fetching
/// (Stage 12 Rec 1). Module graphs run deeper than CSS `@import`
/// chains, so this is its own, larger cap; cycles and pathological
/// graphs stop here instead of looping.
pub const MAX_MODULE_IMPORT_DEPTH: usize = 16;

/// Bytes per streaming-parser feed: the first chunk of a real
/// document is typically ~14 KiB (TCP initcwnd); 4 KiB feeds exercise
/// the chunked path without drowning the event loop.
pub const FEED_CHUNK_BYTES: usize = 4096;

/// Record 150: total document-fetch budget from the moment the fetch
/// is requested — not when the scheduler dequeues it. The broker's
/// 30 s Document total (`pluto_net::total_timeout`) only starts at
/// dequeue, so a fetch starved behind the per-origin cap of 6 waited
/// forever with no timeout at all: the status line spun on
/// "Loading… N bytes" and nothing ever painted. The loader-side
/// deadline covers queue wait too; when it fires with bytes already
/// in hand the load finishes with the partial body instead of
/// erroring, and with no bytes at all it fails visibly (naming the
/// queue) instead of spinning forever.
pub const DOCUMENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Record 150: a body stream that delivers no event for this long
/// after the first event is stalled — finish with the bytes that
/// arrived instead of waiting for a `Done` that never comes. The
/// case that motivated it: good.com returned all 174,313 bytes and
/// the stream simply never ended, so the old code sat on a blank
/// white page forever ("Loading... 174313 bytes"). 10 s, matching
/// the net layer's time-to-first-byte bound. Before any event
/// arrives only the request timeout applies (the fetch may still be
/// queued, or the server still answering).
pub const DOCUMENT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Record 150: bytes of body to accumulate before the preload scan
/// fires once (the old code scanned the whole body after the fetch;
/// the stream feeds the parser as chunks arrive, so the scan runs
/// over the first 64 KiB instead — head + early body, where the
/// preloads live — and the parser's own discoveries cover the rest).
pub const PRELOAD_SCAN_BYTES: usize = 65536;

/// Record 150: bytes of body prefix the render/download sniff
/// decision reads (was a `1445` literal at the decision site).
pub const DOWNLOAD_DECISION_PREFIX: usize = 1445;

/// One `async` script whose fetch had not landed by the end of
/// the parse (Record 157). Before this record the end-of-parse
/// drain dropped such a script forever ("async script still
/// missing at end of parse; skipping") even when its fetch
/// completed a second later — on github.com, dozens of async
/// chunks queued behind the per-origin cap of 6 were still in
/// flight at end of parse and every one was dropped. Now the
/// script is recorded here and the tab thread fetches it after
/// commit (deduping onto the still-running detached fetch, or
/// hitting the HTTP cache) and executes it on arrival, in
/// arrival order — which is the whole point of `async`.
#[derive(Debug, Clone)]
pub struct PendingAsyncScript {
    /// The `<script>` element in the document.
    pub node: NodeId,
    /// Resolved absolute `src`.
    pub src: String,
    /// `type="module"` with `async`: the late fetch also walks
    /// the import graph into the module store before execution.
    pub is_module: bool,
    /// The element's `integrity` attribute (Stage 9 Rec 14 SRI),
    /// carried so the late fetch is gated exactly like the
    /// detached fetch it dedups onto.
    pub integrity: Option<String>,
    /// The element's `nonce` attribute (CSP strict-dynamic
    /// record), carried for the same reason: without it the
    /// late fetch of a nonce'd script is refused under
    /// `'strict-dynamic'` even though the detached fetch it
    /// dedups onto carried the nonce.
    pub nonce: Option<String>,
    /// Propagated `'strict-dynamic'` trust (CSP strict-dynamic
    /// record). Parser-inserted async scripts are never
    /// trusted; the field exists so the late fetch carries the
    /// same metadata shape as every other script fetch.
    pub trusted: bool,
}

/// The fetching element's CSP metadata, threaded through every
/// script/stylesheet fetch in this module exactly like
/// `integrity` was before the CSP strict-dynamic record:
/// `integrity` (Stage 9 Rec 14 SRI + hash-allowed scripts),
/// `nonce` (the element's `nonce` attribute — the only way a
/// parser-inserted external script passes `'strict-dynamic'`),
/// and `trusted` (propagated `'strict-dynamic'` trust for a
/// dynamically inserted script). Lands on
/// `ResourceRequest::{integrity, nonce, csp_trusted}` in
/// [`subresource_request`]; the fetch gate in `pluto-net`
/// decides. All-default is a plain subresource fetch.
#[derive(Debug, Clone, Default)]
pub(crate) struct FetchMeta {
    pub integrity: Option<String>,
    pub nonce: Option<String>,
    pub trusted: bool,
}

impl FetchMeta {
    /// Metadata from a scanner/parser discovery's element
    /// attributes (never trusted: discoveries are
    /// parser-inserted by construction).
    pub(crate) fn from_discovery(
        integrity: Option<String>,
        nonce: Option<String>,
    ) -> Self {
        Self {
            integrity,
            nonce,
            trusted: false,
        }
    }

    /// The gate-side view (`pluto_net::csp::FetchElement`) for
    /// the in-load `data:` script check, which runs the same
    /// decision the net layer runs for network fetches.
    pub(crate) fn element(&self) -> pluto_net::csp::FetchElement<'_> {
        pluto_net::csp::FetchElement {
            integrity: self.integrity.as_deref(),
            nonce: self.nonce.as_deref(),
            trusted: self.trusted,
        }
    }
}

/// A parsed page: the DOM plus its merged author stylesheet, the base
/// URL relative URLs resolve against, and the scripts the parse held
/// (fetched, never executed — Stage 7 runs them). Retained across
/// resizes so layout can re-run without refetching.
#[derive(Debug, Clone)]
pub struct Document {
    dom: Dom,
    sheet: Stylesheet,
    /// The document URL (final URL after redirects): the origin,
    /// referrer, and storage identity. Never the `<base>` URL.
    base_url: String,
    /// The effective base URL for resolving relative URLs (links,
    /// images, scripts, stylesheets, forms): the first `<base
    /// href>` in tree order, resolved against `base_url` — or
    /// `base_url` itself when there is no usable base (record
    /// 106; see `pluto_html::effective_base_url`). Computed at
    /// construction and recomputed by `with_dom` / `from_parts`
    /// from the DOM they carry, so a script-mutated `<base>` is
    /// honoured by the next sync.
    effective_base_url: String,
    /// Stage 4 resolution base override (srcdoc/blank embedder base); effective base computed against this when set.
    resolution_base_url: Option<String>,
    /// `defer` (and `type="module"`) scripts, in document order: run
    /// after the parse, before `DOMContentLoaded` (Stage 7).
    pub defer_scripts: Vec<NodeId>,
    /// `async` scripts, in document order: fetched and held (Stage 7
    /// executes each as soon as its fetch completes).
    pub async_scripts: Vec<NodeId>,
    /// Scripts fetched (external) or held (inline) during the parse,
    /// in the order their pauses / discoveries fired. Stage 7 matches
    /// these to `defer_scripts` / `async_scripts` by node.
    pub held_scripts: Vec<HeldScript>,
    /// The style sources the merge ran over (document order), kept
    /// so a late stylesheet can be re-merged without re-collecting
    /// (the CSP gate already ran at collection time, so a re-merge
    /// cannot re-admit a blocked inline `<style>`).
    style_sources: Vec<StyleSource>,
    /// Fetched sheet texts by resolved URL (includes `@import`
    /// targets): the merge's input cache, extended by late arrivals.
    sheet_cache: HashMap<String, String>,
    /// Resolved URLs of external stylesheets the page rendered
    /// without: still in flight when the render-blocking deadline
    /// fired (site-compat round), or failed outright during the
    /// load (Record 154 — network error / HTTP error status,
    /// `@import` targets included). The tab thread re-fetches each
    /// once after commit and applies it late via
    /// [`Document::apply_late_stylesheets`]; a sheet that fails
    /// that retry too is logged with its URL and reason and
    /// removed from this list, never silently dropped.
    pub pending_stylesheets: Vec<String>,
    /// The subset of `pending_stylesheets` that FAILED during the
    /// load (as opposed to timing out): their late retry waits a
    /// short backoff first (Record 154), because an immediate
    /// re-fetch usually meets the same transient failure (a 503,
    /// a reset connection) that killed the first attempt.
    pub failed_stylesheets: Vec<String>,
    /// `async` scripts still in flight at the end of the parse
    /// (Record 157): the tab thread fetches each after commit
    /// and executes it on arrival; one whose fetch genuinely
    /// fails is logged with the reason and removed. Loading is
    /// settled (document + defer + `DOMContentLoaded`, commit
    /// emitted) without waiting for these — a page whose async
    /// chunks are still arriving must not sit at
    /// "Loading… N bytes" while they queue behind the
    /// per-origin cap.
    pub pending_async_scripts: Vec<PendingAsyncScript>,
}

impl Document {
    pub fn dom(&self) -> &Dom {
        &self.dom
    }

    /// The merged author stylesheet of this document.
    pub fn sheet(&self) -> &Stylesheet {
        &self.sheet
    }

    /// The base URL relative URLs resolve against (final URL after
    /// redirects).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fetched stylesheet texts by resolved URL (Record 172):
    /// the subresource assets a capture can include from
    /// memory, without refetching. Includes `@import` targets.
    pub fn sheet_cache(&self) -> &HashMap<String, String> {
        &self.sheet_cache
    }

    /// Carry another document's fetched stylesheet texts into
    /// this one (Record 172): the host's `current_document`
    /// re-sync builds from parts with an empty cache, and the
    /// tab thread replaces its retained document with it on
    /// every re-layout — without this, the sheet texts the
    /// load fetched (the capture assets, and the late-sheet
    /// merge input) were silently dropped at the first
    /// re-layout. Only same-URL documents inherit; a new
    /// navigation starts clean.
    pub fn inherit_sheet_cache(&mut self, old: &Document) {
        if self.base_url == old.base_url {
            for (url, text) in &old.sheet_cache {
                self.sheet_cache
                    .entry(url.clone())
                    .or_insert_with(|| text.clone());
            }
        }
    }

    /// The effective base URL relative URLs resolve against: the
    /// first `<base href>` in tree order, resolved against
    /// [`Document::base_url`] — or the document URL itself when
    /// there is no usable base (record 106). Origin, referrer,
    /// and storage keep using `base_url`; only *resolution* uses
    /// this.
    pub fn effective_base_url(&self) -> &str { &self.effective_base_url }
    pub fn resolution_base_url(&self) -> Option<&str> { self.resolution_base_url.as_deref() }
    pub fn set_resolution_base_url(&mut self, base: Option<String>) {
        self.resolution_base_url = base;
        let fallback = self.resolution_base_url.as_deref().unwrap_or(&self.base_url).to_string();
        self.effective_base_url = pluto_html::effective_base_url(&self.dom, &fallback);
    }

    /// A copy of this document with `dom` swapped in (the wave-2b
    /// integration re-syncs the `Document` from the host's live
    /// `Dom` after scripts have mutated it). The effective base
    /// is recomputed from the new DOM, so a script-inserted or
    /// -changed `<base>` takes effect on the next sync.
    pub fn with_dom(&self, dom: Dom) -> Document {
        let mut doc = self.clone();
        let fallback = doc.resolution_base_url.clone().unwrap_or_else(|| doc.base_url.clone());
        doc.effective_base_url = pluto_html::effective_base_url(&dom, &fallback);
        doc.dom = dom;
        doc
    }

    /// A document from its parts (the JS host builds the document
    /// the layout actor should lay out from the live `Dom`). No
    /// external sheets were fetched on this path, so nothing is
    /// pending and the cache is empty. The effective base is
    /// computed from the DOM, so a live `<base>` is honoured.
    pub fn from_parts(dom: Dom, sheet: Stylesheet, base_url: &str) -> Document {
        Document {
            effective_base_url: pluto_html::effective_base_url(&dom, base_url),
            dom,
            sheet,
            base_url: base_url.to_string(),
            resolution_base_url: None,
            defer_scripts: Vec::new(),
            async_scripts: Vec::new(),
            held_scripts: Vec::new(),
            style_sources: Vec::new(),
            sheet_cache: HashMap::new(),
            pending_stylesheets: Vec::new(),
            failed_stylesheets: Vec::new(),
            pending_async_scripts: Vec::new(),
        }
    }

    /// Re-collect the style sources from the live DOM and
    /// re-merge the author sheet when they changed (record
    /// 175): a `<style>` element JS inserted or edited after
    /// the parse (the WPT harness's shared `@keyframes` sheet,
    /// SPA style injection) never reached the merged sheet
    /// before — the host re-synced the document from the live
    /// `Dom` but kept the finished parse's sheet, so dynamic
    /// rules and keyframes silently did not exist. External
    /// sources re-merge from the fetched-text cache, so a
    /// refresh never drops a loaded external sheet; a
    /// JS-inserted `<link>` whose text was never fetched
    /// contributes nothing (fetching it is the loader's job,
    /// not this re-merge's). The CSP inline-style gate runs
    /// at collection, like the parse path. Returns true when
    /// the sheet changed.
    pub fn refresh_style_sources(
        &mut self,
        csp: Option<(&PolicySet, &Origin)>,
    ) -> bool {
        let sources = collect_style_sources(&self.dom, csp);
        self.apply_style_sources(sources)
    }

    /// [`Self::refresh_style_sources`] against a live `Dom`
    /// other than this document's snapshot (record 175: the
    /// style flush refreshes the template's sheet from the
    /// live tree without cloning the whole document per read).
    pub fn refresh_style_sources_from(
        &mut self,
        dom: &Dom,
        csp: Option<(&PolicySet, &Origin)>,
    ) -> bool {
        let sources = collect_style_sources(dom, csp);
        self.apply_style_sources(sources)
    }

    fn apply_style_sources(&mut self, sources: Vec<StyleSource>) -> bool {
        if sources == self.style_sources {
            return false;
        }
        self.style_sources = sources;
        self.sheet = merge_sources(
            &self.style_sources,
            &self.sheet_cache,
            &self.effective_base_url,
        );
        true
    }

    /// Merge late-arriving stylesheet texts into the author sheet
    /// (site-compat round): a sheet that timed out during the load
    /// lands after commit, and the page restyles — like a real
    /// browser's, which applies a late stylesheet on arrival
    /// instead of painting unstyled forever. `fetched` maps resolved
    /// URL to sheet text (a sheet plus its `@import` chain, as
    /// `fetch_sheet_with_imports` returns); texts for URLs that are
    /// not pending are still cached, so an `@import` of a late sheet
    /// merges in place. Returns true when a pending stylesheet was
    /// satisfied (the merged sheet changed) — the caller re-lays
    /// out. A no-op returning false when nothing pending arrived.
    pub fn apply_late_stylesheets(&mut self, fetched: &HashMap<String, String>) -> bool {
        let mut applied = false;
        for (url, text) in fetched {
            if self.pending_stylesheets.iter().any(|p| p == url) {
                applied = true;
            }
            self.sheet_cache.insert(url.clone(), text.clone());
        }
        if !applied {
            return false;
        }
        self.pending_stylesheets
            .retain(|u| !fetched.contains_key(u));
        self.failed_stylesheets
            .retain(|u| !fetched.contains_key(u));
        self.sheet = merge_sources(&self.style_sources, &self.sheet_cache, &self.effective_base_url);
        true
    }

    /// Record a late-retry failure (Record 154): the sheet is no
    /// longer pending — it will not be fetched again this session —
    /// so it leaves both pending lists. Returns true when it was
    /// pending (the caller logs the permanent failure then; a
    /// duplicate outcome for an already-settled URL stays quiet).
    pub fn note_late_stylesheet_failed(&mut self, url: &str) -> bool {
        let was_pending = self.pending_stylesheets.iter().any(|p| p == url);
        self.pending_stylesheets.retain(|p| p != url);
        self.failed_stylesheets.retain(|p| p != url);
        was_pending
    }
}

/// One script the streaming parse held: fetched bytes for an external
/// script, the element text for an inline one. Not executed in M2.
#[derive(Debug, Clone)]
pub struct HeldScript {
    /// The `<script>` element in the document.
    pub node: NodeId,
    /// Resolved `src`, or `None` for an inline script.
    pub src: Option<String>,
    /// Fetched bytes (external) or element text (inline).
    pub bytes: Vec<u8>,
}

/// One style source in document order: an inline `<style>` block, or
/// an external `<link rel="stylesheet">` whose CSS arrives later.
#[derive(Debug, Clone, PartialEq)]
enum StyleSource {
    Inline {
        css: String,
        media: Option<String>,
    },
    External {
        href: String,
        media: Option<String>,
    },
}

/// The page loaded at startup and when the address bar is empty.
pub const DEFAULT_URL: &str = "https://example.com";

/// A search provider for address-bar queries (settings round,
/// 2026-11-28): every provider is just an https search URL the
/// normal fetch path can already reach — no new network code.
/// The provider is a persisted preference; DuckDuckGo is the
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchProvider {
    /// `https://duckduckgo.com/?q=…` (the default).
    #[default]
    DuckDuckGo,
    /// `https://www.google.com/search?q=…`.
    Google,
    /// `https://www.bing.com/search?q=…`.
    Bing,
    /// `https://search.brave.com/search?q=…`.
    Brave,
}

impl SearchProvider {
    /// All providers, in dialog order.
    pub fn all() -> [SearchProvider; 4] {
        [
            SearchProvider::DuckDuckGo,
            SearchProvider::Google,
            SearchProvider::Bing,
            SearchProvider::Brave,
        ]
    }

    /// The persisted key for this provider.
    pub fn key(self) -> &'static str {
        match self {
            SearchProvider::DuckDuckGo => "duckduckgo",
            SearchProvider::Google => "google",
            SearchProvider::Bing => "bing",
            SearchProvider::Brave => "brave",
        }
    }

    /// The provider from a persisted key (`None` = unknown key).
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "duckduckgo" => Some(SearchProvider::DuckDuckGo),
            "google" => Some(SearchProvider::Google),
            "bing" => Some(SearchProvider::Bing),
            "brave" => Some(SearchProvider::Brave),
            _ => None,
        }
    }

    /// The label the settings dialog shows.
    pub fn label(self) -> &'static str {
        match self {
            SearchProvider::DuckDuckGo => "DuckDuckGo",
            SearchProvider::Google => "Google",
            SearchProvider::Bing => "Bing",
            SearchProvider::Brave => "Brave",
        }
    }

    /// The search URL for `query` (trimmed, form-encoded).
    pub fn search_url(self, query: &str) -> String {
        let encoded: String =
            url::form_urlencoded::byte_serialize(query.trim().as_bytes()).collect();
        match self {
            SearchProvider::DuckDuckGo => format!("https://duckduckgo.com/?q={encoded}"),
            SearchProvider::Google => format!("https://www.google.com/search?q={encoded}"),
            SearchProvider::Bing => format!("https://www.bing.com/search?q={encoded}"),
            SearchProvider::Brave => format!("https://search.brave.com/search?q={encoded}"),
        }
    }
}

/// Whether address-bar input is a search query rather than a
/// URL or host (settings round, 2026-11-28): no scheme, and
/// either it contains whitespace ("rust browser") or it is a
/// single word with no dot ("rust"). A bare host ("example.com",
/// "localhost", "localhost:8080") is not a query — nor is
/// anything with a scheme (`https://…`, `about:blank`) or an
/// empty input (the caller sends that to the homepage).
pub fn is_search_query(input: &str) -> bool {
    let input = input.trim();
    if input.is_empty() {
        return false;
    }
    if url_scheme(input).is_some() {
        return false;
    }
    if input.contains(char::is_whitespace) {
        return true;
    }
    // A `host:port` is a host, not a query.
    if input.contains(':') {
        return false;
    }
    if input.contains('.') {
        return false;
    }
    if input.eq_ignore_ascii_case("localhost") {
        return false;
    }
    true
}

/// The scheme of `url` (lowercased), if it has one: the part before
/// the first `:` when it is valid scheme syntax — and not a
/// `host:port`. A colon followed only by digits up to a `/`, `?`,
/// `#`, or the end of the string is a port, not a scheme, so
/// `localhost:8080` and `example.com:8080/path` stay bare hosts
/// (Stage 9 Rec 7: without this, `localhost:8080` would read as the
/// unknown scheme `localhost` and be rejected).
fn url_scheme(url: &str) -> Option<String> {
    let (candidate, rest) = url.split_once(':')?;
    if candidate.is_empty()
        || !candidate
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let port_part = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(candidate.to_ascii_lowercase())
}

/// Turn address-bar input into a fetchable URL. A bare host gets
/// `https://`. Only `http:` / `https:` may navigate — plus the
/// internal `about:blank`. Anything else (`javascript:`, `data:`,
/// `file:`, `ftp:`, any other scheme) is rejected (Stage 9 Rec 7,
/// T11: the address bar used to pass "anything with a scheme"
/// through, so `javascript:alert(1)`, `data:text/html,…`, and
/// `file:///etc/passwd` all reached the fetch layer); `file:` stays
/// disallowed (Joel). The caller shows the error page for the `Err`
/// instead of fetching — the worker-side guard in
/// [`load_page_cancellable_with_hooks`] enforces the same allowlist
/// again, so a rejected scheme never reaches a fetch even from a
/// caller that bypasses this function. The scheme check is
/// case-insensitive (`JAVASCRIPT:` is rejected too).
pub fn normalize_url(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(DEFAULT_URL.to_string());
    }
    match url_scheme(input).as_deref() {
        None => Ok(format!("https://{input}")),
        Some("http") | Some("https") => Ok(input.to_string()),
        Some("about") if input.eq_ignore_ascii_case("about:blank") => {
            Ok("about:blank".to_string())
        }
        Some(scheme) => Err(format!(
            "Pluto cannot open {scheme}: URLs — only http:, https:, and about:blank are allowed for navigation"
        )),
    }
}

/// The load-path half of the navigation scheme allowlist: `url` must
/// already be normalized (see [`normalize_url`]) — `http:` / `https:`
/// or exactly `about:blank`. Anything else fails before any fetch.
fn check_navigation_url(url: &str) -> Result<(), String> {
    match url_scheme(url.trim()).as_deref() {
        Some("http") | Some("https") => Ok(()),
        Some("about") if url.trim().eq_ignore_ascii_case("about:blank") => Ok(()),
        Some(scheme) => Err(format!(
            "Pluto cannot open {scheme}: URLs — only http:, https:, and about:blank are allowed for navigation"
        )),
        None => Err(format!(
            "Pluto cannot open {url} — only http:, https:, and about:blank are allowed for navigation"
        )),
    }
}

/// A subresource ask against `base_url`'s origin: classic
/// (`NoCors`) mode, same-origin credentials — the same shape the
/// preload scanner's fetches use, so the Stage 5 scheduler dedups
/// scanner-discovered and parser-discovered fetches of one URL into
/// a single download (dedup key: URL + destination + credentials +
/// top-level site).
#[allow(clippy::too_many_arguments)]
fn subresource_request(
    url: &str,
    destination: Destination,
    priority: Priority,
    base_url: &str,
    is_imageset: bool,
    meta: FetchMeta,
    tab_id: u64,
    epoch: u64,
) -> ResourceRequest {
    let origin = origin_of(base_url);
    ResourceRequest {
        request_id: crate::broker::next_request_id(),
        tab_id,
        epoch,
        url: url.to_string(),
        method: "GET".to_string(),
        headers: Vec::new(),
        // Stage 9 Rec 2/6: the preload scanner's `from:
        // "imageset"` label rides the wire so the mixed-content
        // gate BLOCKS (never auto-upgrades) srcset / <picture>
        // images on a secure page.
        is_imageset,
        destination,
        priority,
        mode: RequestMode::NoCors,
        credentials: CredentialsMode::SameOrigin,
        origin: origin.clone(),
        top_level_site: origin,
        upgrade_insecure_requests: false,
        // Stage 9 Rec 14 (SRI): the element's `integrity`
        // attribute, verified over the decoded bytes in
        // `pluto-net` before `Done`. CSP strict-dynamic record:
        // `nonce` + `csp_trusted` ride along so the fetch gate
        // can pass a nonce'd / trusted script under
        // `'strict-dynamic'`, where no URL source matches.
        integrity: meta.integrity,
        nonce: meta.nonce,
        csp_trusted: meta.trusted,
        // Record 116: subresources always carry the document's
        // referrer — only navigations suppress it (`noreferrer`).
        no_referrer: false,
        // Stage 13 Rec 6: subresources never carry a body.
        body: None,
    }
}

/// Why a script download produced no usable bytes (Record 157:
/// the reason travels to the caller so a genuinely failed
/// async/defer script is logged with why, not "skipping" as if
/// that were normal).
pub(crate) enum ScriptDownloadError {
    /// Non-2xx response: the error body is not a script
    /// (compat round 1 — a 404's `not found` used to execute).
    Http(String),
    /// Network / scheduler / gate failure, with its message.
    Failed(String),
}

impl ScriptDownloadError {
    /// The one-line reason for the log.
    pub(crate) fn reason(&self) -> String {
        match self {
            ScriptDownloadError::Http(status) => format!("HTTP {status}"),
            ScriptDownloadError::Failed(message) => message.clone(),
        }
    }
}

/// Download one external script's bytes through the shared
/// loader (Record 157 extraction of `fetch_script_download`'s
/// network half, so the end-of-parse drain can settle many
/// parked scripts concurrently and the tab thread can fetch a
/// late async script after commit — one fetch path, never a
/// second). Returns `(final_url, bytes)`; a non-2xx response
/// and a network failure both return the reason. `data:`
/// scripts never come here — they decode inline in
/// `fetch_script_download` under the CSP gate, and settle
/// instantly, so they are never late.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn download_script_bytes(
    fetch: &crate::broker::FetchSource,
    src: &str,
    priority: Priority,
    meta: FetchMeta,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
    cancel: CancellationToken,
) -> Result<(String, Vec<u8>), ScriptDownloadError> {
    let request = subresource_request(
        src,
        Destination::Script,
        priority,
        base_url,
        false,
        meta,
        tab_id,
        epoch,
    );
    match fetch.fetch_with(request, cancel).await {
        Ok(response) => {
            if !response.status.is_success() {
                return Err(ScriptDownloadError::Http(response.status.to_string()));
            }
            Ok((response.final_url.to_string(), response.body))
        }
        Err(e) => Err(ScriptDownloadError::Failed(e.to_string())),
    }
}

/// Fetch one module source as text through the shared loader
/// (Record 157 extraction of `StreamingLoad::fetch_module_source`,
/// shared with the late async module path). `None` on any
/// failure. Returns the final URL (after redirects) with the
/// source.
#[allow(clippy::too_many_arguments)]
async fn fetch_module_source_from(
    fetch: &crate::broker::FetchSource,
    url: &str,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
    cancel: CancellationToken,
    trusted: bool,
) -> Option<(String, String)> {
    // CSP strict-dynamic record: an import of a trusted entry
    // module inherits trust (the entry vouched for its graph);
    // an import has no element, so no nonce/integrity of its
    // own. Without this every import of a nonce'd module entry
    // was refused under 'strict-dynamic'.
    let request = subresource_request(
        url,
        Destination::Script,
        Priority::Medium,
        base_url,
        false,
        FetchMeta {
            trusted,
            ..FetchMeta::default()
        },
        tab_id,
        epoch,
    );
    match fetch.fetch_with(request, cancel).await {
        Ok(response) => {
            // Compat round 1 (JS gaps, gap 3 — Apple): same rule
            // as `download_script_bytes` — an HTTP error body is
            // not a module source. A 404 import used to land in
            // the module store as `not found` and fail to compile
            // with `SyntaxError: expecting ';'`; now the import is
            // simply missing, and the loader rejects it cleanly at
            // link time.
            if !response.status.is_success() {
                eprintln!(
                    "[pluto] module import fetch HTTP {} ({url})",
                    response.status
                );
                return None;
            }
            let final_url = response.final_url.to_string();
            let text = String::from_utf8_lossy(&response.body).into_owned();
            Some((final_url, text))
        }
        Err(e) => {
            eprintln!("[pluto] module import fetch failed ({url}): {e}");
            None
        }
    }
}

/// Pre-fetch a module's import graph into the shared module
/// sources (Stage 12 Rec 1; Record 157 extraction of
/// `StreamingLoad::fetch_module_graph`, shared with the late
/// async module path). `entry_url` / `entry_source` are the
/// already-fetched entry module (absolute URL). Worklist,
/// iterative: specifiers resolve against the importing module's
/// URL, bare specifiers are skipped (no import maps in M4 — the
/// loader rejects them at link time), and every fetched source
/// is scanned for its own imports. A failed import fetch is
/// logged and skipped — the importing module rejects at link
/// time with a loader-miss error. `attempted` is the caller's
/// dedup set (the load's, across entries; a fresh one for a
/// late fetch, where the store's own contents dedup).
#[allow(clippy::too_many_arguments)]
async fn fetch_module_graph_into(
    fetch: &crate::broker::FetchSource,
    store: &ModuleSources,
    attempted: &mut HashSet<String>,
    entry_url: &str,
    entry_source: &str,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
    cancel: CancellationToken,
    trusted: bool,
) {
    store.insert(entry_url, entry_source.to_string());
    // The entry itself counts as attempted, so a circular
    // import back to it terminates instead of refetching.
    attempted.insert(entry_url.to_string());
    // Fix 1 (perf, record 147): the graph used to be walked
    // depth-first with one import awaited at a time — N imports
    // at up to 20 s each, serially, before the entry could link.
    // Now each depth level is scanned whole and its imports are
    // fetched concurrently (`join_all` over the level; the
    // scheduler's per-origin cap still bounds real parallelism),
    // and the next level is scanned from the level that just
    // landed. Execution order is untouched: this only pre-fetches
    // sources into the store, and the realm links them in import
    // order at link time. A failed import is still skipped and
    // the importing module still rejects at link time with a
    // loader-miss error, as before.
    let mut level = vec![(entry_url.to_string(), entry_source.to_string())];
    let mut depth = 0usize;
    while !level.is_empty() {
        if depth >= MAX_MODULE_IMPORT_DEPTH {
            eprintln!("[pluto] module import depth exceeded, skipping deeper imports");
            break;
        }
        // Scan the whole level first, so a failure / skip in one
        // module never hides its siblings.
        let mut wanted: Vec<String> = Vec::new();
        for (url, source) in &level {
            for spec in pluto_js::scan_module_imports(source) {
                // Record 174: import-map aware, same resolution
                // the realm resolver uses.
                let Ok(resolved) = store.resolve_specifier(url, &spec) else {
                    // Bare specifier — the loader rejects it
                    // at link time with the reason; nothing to fetch.
                    continue;
                };
                if !attempted.insert(resolved.clone()) {
                    continue;
                }
                if store.contains(&resolved) {
                    continue;
                }
                wanted.push(resolved);
            }
        }
        if wanted.is_empty() {
            break;
        }
        // data: imports decode inline — never broker-fetched
        // (Reddit's shreddit bootstrap is data: modules; the
        // broker fetch failed and the graph never linked).
        let mut next_level: Vec<(String, String)> = Vec::new();
        let mut network: Vec<String> = Vec::new();
        for resolved in wanted {
            if resolved.starts_with("data:") {
                if let Some(text) = pluto_js::decode_data_module(&resolved) {
                    store.insert(&resolved, text.clone());
                    next_level.push((resolved, text));
                }
            } else {
                network.push(resolved);
            }
        }
        let fetched: Vec<Option<(String, String)>> =
            futures_util::future::join_all(network.iter().map(|url| {
                fetch_module_source_from(
                    fetch,
                    url,
                    base_url,
                    tab_id,
                    epoch,
                    cancel.clone(),
                    trusted,
                )
            }))
            .await;
        for (resolved, result) in network.into_iter().zip(fetched) {
            let Some((final_url, text)) = result else {
                continue;
            };
            if final_url != resolved && store.contains(&final_url) {
                // A redirect landed on a module already walked.
                continue;
            }
            store.insert(&final_url, text.clone());
            next_level.push((final_url, text));
        }
        level = next_level;
        depth += 1;
    }
}

/// Fetch one late async script after commit (Record 157): the
/// tab thread spawns this per `Document::pending_async_scripts`
/// entry and executes the bytes on arrival, in arrival order.
/// The fetch dedups onto the detached fetch started during the
/// parse (same URL + destination + credentials + top-level
/// site) or hits the HTTP cache, so the bytes the parked fetch
/// was warming actually reach the executor — before this record
/// that fetch was fire-and-forget cache warming and the script
/// was dropped at end of parse. A module entry's import graph
/// is walked into the store before the bytes return, exactly
/// like the load path. A genuine failure returns the reason for
/// the log; it is never reported as a routine "skipping".
#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_late_async_script(
    fetch: &crate::broker::FetchSource,
    script: &PendingAsyncScript,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
    cancel: CancellationToken,
    module_sources: Option<ModuleSources>,
) -> Result<Vec<u8>, String> {
    let (final_url, bytes) = download_script_bytes(
        fetch,
        &script.src,
        Priority::Medium,
        FetchMeta {
            integrity: script.integrity.clone(),
            nonce: script.nonce.clone(),
            trusted: script.trusted,
        },
        base_url,
        tab_id,
        epoch,
        cancel.clone(),
    )
    .await
    .map_err(|e| e.reason())?;
    if script.is_module
        && let Some(store) = module_sources
    {
        let source = String::from_utf8_lossy(&bytes).into_owned();
        let mut attempted = HashSet::new();
        fetch_module_graph_into(
            fetch,
            &store,
            &mut attempted,
            &final_url,
            &source,
            base_url,
            tab_id,
            epoch,
            cancel,
            // Imports inherit the entry's trust (CSP
            // strict-dynamic record). A nonce'd entry is
            // trusted by its nonce; the policy itself lives in
            // the net layer here, so nonce presence is the
            // signal available — the gate still decides per
            // policy, and trust only counts under
            // 'strict-dynamic'.
            script.trusted || script.nonce.is_some(),
        )
        .await;
    }
    Ok(bytes)
}

/// A `@font-face` fetch request (M6 Phase 3, Rec 12): the same
/// loader, the same Stage 9 gates (CSP / referrer / HTTPS-only /
/// caps) as any other subresource — `Destination::Font`, low
/// priority, `NoCors` / `SameOrigin` like the other
/// [`subresource_request`] callers. Fonts are never fetched any
/// other way.
pub fn font_resource_request(
    url: &str,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
) -> ResourceRequest {
    subresource_request(
        url,
        Destination::Font,
        Priority::Low,
        base_url,
        false,
        FetchMeta::default(),
        tab_id,
        epoch,
    )
}

fn map_html_destination(d: HtmlDestination) -> Destination {
    match d {
        HtmlDestination::Document => Destination::Document,
        HtmlDestination::Stylesheet => Destination::Stylesheet,
        HtmlDestination::Script => Destination::Script,
        HtmlDestination::Image => Destination::Image,
        HtmlDestination::Font => Destination::Font,
        HtmlDestination::Fetch => Destination::Fetch,
        HtmlDestination::Audio => Destination::Audio,
        HtmlDestination::Video => Destination::Video,
        HtmlDestination::WebSocket => Destination::WebSocket,
        HtmlDestination::Other => Destination::Other,
        HtmlDestination::Iframe => Destination::Iframe,
    }
}

fn map_html_priority(p: HtmlPriority) -> Priority {
    match p {
        HtmlPriority::VeryHigh => Priority::VeryHigh,
        HtmlPriority::High => Priority::High,
        HtmlPriority::Medium => Priority::Medium,
        HtmlPriority::Low => Priority::Low,
        HtmlPriority::VeryLow => Priority::VeryLow,
    }
}

/// Map the document's referrer policy (captured by `pluto-html`
/// from `<meta name="referrer">`) onto the policy `pluto-net`
/// enforces when building the `Referer` header (Stage 9 Rec 15).
/// The two enums carry the same two values by design — neither
/// crate may depend on the other, so the mapping lives here.
fn map_html_referrer_policy(
    policy: pluto_html::ReferrerPolicy,
) -> pluto_net::ReferrerPolicy {
    match policy {
        pluto_html::ReferrerPolicy::NoReferrerWhenDowngrade => {
            pluto_net::ReferrerPolicy::NoReferrerWhenDowngrade
        }
        pluto_html::ReferrerPolicy::StrictOriginWhenCrossOrigin => {
            pluto_net::ReferrerPolicy::StrictOriginWhenCrossOrigin
        }
    }
}

/// The script-execution seams `StreamingLoad` calls into (wave 2b,
/// Stage 7 Rec 6): the integration wave's runner implements this
/// trait, and the load path calls it at each seam — a parser-blocking
/// pause, an async script becoming ready, an encoding restart
/// swapping the parser, and the end of the parse (defer drain +
/// `DOMContentLoaded`). Nothing here executes JavaScript; the trait
/// is the boundary between the parser (which knows *when* a script
/// runs) and the engine (which knows *how*).
///
/// All methods are synchronous and run on the tab thread (the
/// thread that owns the parser and the `TabJs`); the runner may
/// drive the event loop from them.
pub trait ScriptHooks {
    /// A parser-blocking `<script>` paused the parse. `bytes` is
    /// its fetched source (external) or its element text (inline);
    /// the parser resumes when this returns. Async because execution
    /// is delegated to the tab thread's main loop (the load runs as
    /// a `spawn_local` task and cannot borrow the `TabJs` — see
    /// `js_host::LoadHooks`). Boxed futures, not `async fn`: the
    /// trait is used behind `Box<dyn ScriptHooks>`, and `async fn`
    /// methods are not dyn-compatible.
    fn paused_script<'a>(
        &'a mut self,
        parser: &'a std::rc::Rc<std::cell::RefCell<Parser>>,
        paused: &'a pluto_html::ScriptPaused,
        bytes: &'a [u8],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;

    /// Async scripts whose fetches just completed, in arrival
    /// order. `bytes_by_src` is the load's fetched-bytes cache.
    fn async_ready<'a>(
        &'a mut self,
        parser: &'a std::rc::Rc<std::cell::RefCell<Parser>>,
        ready: Vec<pluto_html::QueuedScript>,
        bytes_by_src: &'a HashMap<String, Vec<u8>>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>>;

    /// The load created the parser for this navigation (after the
    /// fetch, so it carries the final URL): the runner must attach
    /// the host to its shared `Dom` before the first chunk is fed,
    /// or scripts see an empty document and `parse_finished` would
    /// re-sync the finished document from that empty arena. The
    /// load creates the parser — not the caller — because only the
    /// load knows the final URL; the runner's own parser handle is
    /// set here, never constructed separately (a second parser
    /// would be fed nothing and its `Dom` would stay empty).
    fn parser_created(&mut self, _parser: &std::rc::Rc<std::cell::RefCell<Parser>>) {}

    /// The document's final URL is known (after redirects), before
    /// the first chunk is fed: the runner must re-point the
    /// document origin / fetch backend at it. The navigation
    /// starts with the REQUESTED url's origin, so a redirect that
    /// crosses origins (`google.com` → `www.google.com`) otherwise
    /// leaves every same-origin `fetch()` looking cross-origin —
    /// preflighted, then CORS-blocked (Erin's log 2026-12-24:
    /// md=2 xjs preflight + client_204 check failed). Default
    /// no-op: a runner with no execution path has no origin.
    fn document_url_committed(&mut self, _final_url: &str) {}

    /// The document response's CSP policies (Stage 15, M7 Phase 1,
    /// Rec 11): the load calls this with the policies built from
    /// the response's `content-security-policy` headers, before
    /// the first chunk is fed — the runner stashes them where the
    /// tab thread's script gate can read them. Default no-op: a
    /// runner with no execution path has nothing to gate.
    fn set_document_csp(&mut self, _policies: PolicySet) {}

    /// A `<meta http-equiv="Content-Security-Policy">` (or
    /// `...-Report-Only`) was parsed (record 124, M10 Rec 2):
    /// extend the runner's document policies with it, so inline
    /// scripts / styles / `eval()` parsed after the meta are
    /// gated under it. Default no-op: a runner with no execution
    /// path has nothing to gate.
    fn extend_document_csp(&mut self, _policy: &str, _report_only: bool) {}

    /// The load (or the executor) refused something under CSP and
    /// produced a [`Violation`] (record 124, M10 Rec 2): the
    /// runner records it where the tab's console drain / violation
    /// event / report send can reach it. Default no-op.
    fn record_csp_violation(&mut self, _violation: Violation) {}

    /// An encoding restart replaced the parser (and its arena) with
    /// a fresh one: the runner must re-point the host at it.
    fn parser_restarted(&mut self, parser: &std::rc::Rc<std::cell::RefCell<Parser>>);

    /// The parse finished: drain the defer queue in document order
    /// from `document`, then fire `DOMContentLoaded`, then return
    /// the document re-synced from the host's live `Dom` (JS
    /// mutations made during the parse / defer drain live there).
    /// By value in both directions so the load task can hand the
    /// document to the tab thread's main loop and get it back.
    fn parse_finished<'a>(
        &'a mut self,
        document: Document,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Document> + 'a>>;
}

/// Fetch `url` (owned, so the future is `'static` for `Task::perform`)
/// and stream-parse the HTML. Layout happens separately in
/// [`layout_document_with_state`], at the shell's current viewport, so a resize
/// never refetches. Returns the parsed document and the final URL
/// after redirects. `loader` is the worker's loader (one per worker,
/// shared client + scheduler — Stage 5): the old fresh-loader-per-
/// navigation defeated pooling and resumption, so it is gone.
/// Cancelling `cancel` aborts the fetch (Stage 5 #5 — the worker
/// cancels the old navigation's token when a new one commits). The
/// request is a top-level navigation (VeryHigh priority, Document
/// destination) with the page's own URL as its origin, so the
/// mixed-content gate never blocks it.
///
/// The body is fed to the streaming parser in [`FEED_CHUNK_BYTES`]
/// chunks; stylesheet/script events are handled as they surface (see
/// the module docs). The old page stays visible until the new list
/// lands — this function only returns the document; submission is
/// the worker's job.
///
/// Logs each stage to stderr: the terminal is the only window into a
/// load that stalls (no logging framework is wired up yet).
/// A form-POST body for a navigation (Stage 13 Rec 6): the
/// encoded entry list plus its `Content-Type`. `None` means a
/// plain GET navigation.
#[derive(Debug, Clone)]
pub struct PostBody {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

/// Load a page, with an optional [`ScriptHooks`] runner attached:
/// What a navigation load produced (Record 138, M10 Rec 4):
/// either a parsed document ready to commit, or a download —
/// the response said "save", never "render". A download carries
/// the whole body: the shell's download manager streams it to
/// disk through `DownloadSink` (v1 — the body is already in
/// memory here; a chunked broker stream is the follow-up, not
/// this round). The bytes are never parsed and nothing is
/// written by the loader itself.
pub enum PageLoad {
    /// A parsed document plus its final URL (after redirects).
    /// Boxed: a `Document` is far larger than the `Download`
    /// variant's payloads (clippy `large_enum_variant`).
    Document(Box<Document>, String),
    /// A download: the prompt the shell shows (filename +
    /// origin + size + the "Keep" flag), the whole response
    /// body, and the final URL. The prompt's `size` is filled
    /// from the response's `Content-Length` (see the loader
    /// below) — no separate length rides along.
    Download {
        prompt: crate::downloads::DownloadPrompt,
        body: Vec<u8>,
        final_url: String,
    },
}

impl PageLoad {
    /// The loaded document + final URL, or panic: for tests
    /// whose fixture is a page, never a download.
    #[cfg(test)]
    fn expect_document(self) -> (Document, String) {
        match self {
            PageLoad::Document(document, url) => (*document, url),
            PageLoad::Download { prompt, .. } => {
                panic!("expected a document, got a download: {}", prompt.filename)
            }
        }
    }
}

/// parser-blocking scripts execute at their pause, async scripts on
/// arrival, defer scripts after the parse, and `DOMContentLoaded`
/// fires once the defer queue drains. `None` keeps the old
/// behaviour (scripts fetched and held, never executed).
#[allow(clippy::too_many_arguments)]
pub async fn load_page_cancellable_with_hooks(
    fetch: &crate::broker::FetchSource,
    url: String,
    cancel: CancellationToken,
    mut hooks: Option<Box<dyn ScriptHooks + '_>>,
    mut sinks: LoadSinks,
    tab_id: u64,
    epoch: u64,
    viewport: (f32, f32),
    post_body: Option<PostBody>,
    referrer_url: &str,
    // Record 116: the navigation came from a `window.open`
    // with `noreferrer` — the document fetch sends no
    // `Referer`. False for every other navigation (typed URL,
    // link click, reload, traversal).
    no_referrer: bool,
) -> Result<PageLoad, String> {
    // Stage 13 Rec 12c: the internal crash page renders locally
    // — no fetch, no gates — from the fixed crash document. It is
    // only ever reached by the shell navigating a crashed tab to
    // `about:crashed`; it is not a user-navigable URL.
    if url == "about:crashed" {
        return Ok(PageLoad::Document(
            Box::new(parse_document_with_base(
                &crash_document(),
                "about:crashed",
            )),
            "about:crashed".to_string(),
        ));
    }
    // Record 137: `about:blank` renders locally — no fetch, no
    // gates — from the fixed empty document. It is the browser's
    // blank page (new tabs, `window.open` with no URL), and an
    // internal `about:` page must never go through the network
    // fetch path: sending it through the broker made pluto-net
    // reject it with `invalid_url`, the worker rendered the error
    // page, and the status line reported a failed load (Joel's
    // Dec 7 screenshot). The fetch-API gate in `js_host` still
    // rejects non-http(s) schemes — that is the `fetch()` API,
    // not the document loader, and stays as is.
    if url == "about:blank" || url == "about:srcdoc" {
        if sinks.frame.is_some() {
            let base = sinks.frame.as_ref().and_then(|f| f.resolution_base_url.clone()).unwrap_or_else(|| url.clone());
            return load_html_document(fetch, "<!doctype html><html><head></head><body></body></html>".to_string(), url.clone(), base, cancel, hooks, sinks, tab_id, epoch, viewport).await;
        }
        return Ok(PageLoad::Document(Box::new(parse_document_with_base("<!doctype html><html><head></head><body></body></html>", "about:blank")), "about:blank".to_string()));
    }
    if url.to_ascii_lowercase().starts_with("data:") {
        if sinks.frame.is_none() { return Err("data: URLs are only allowed in frames".to_string()); }
        let html = decode_data_url_html(&url)?;
        return load_html_document(fetch, html, url.clone(), url.clone(), cancel, hooks, sinks, tab_id, epoch, viewport).await;
    }
    // Stage 9 Rec 7 (T11): scheme allowlist at the load entry
    // point — defence in depth behind `normalize_url` (link clicks
    // and other callers reach here without it). A disallowed scheme
    // fails here, before any fetch, and the caller renders the error
    // page from this `Err` (`LoadOutcome::Failed` → `error_document`).
    if let Err(reason) = check_navigation_url(&url) {
        eprintln!("[pluto] blocked navigation: {reason}");
        return Err(reason);
    }
    let mut request = ResourceRequest::navigate(crate::broker::next_request_id(), tab_id, epoch, &url);
    // Record 116: `noreferrer` — the opener must not leak as
    // the referrer for this navigation's document fetch.
    request.no_referrer = no_referrer;
    // Stage 13 Rec 6: a form POST rides the same loader (same
    // Stage 9 gates — mixed content, blocker, HSTS, cookie jar,
    // epoch cancellation) as a GET navigation; only the method,
    // body and `Content-Type` differ.
    if let Some(post) = post_body {
        request.method = "POST".to_string();
        request.body = Some(post.bytes);
        request
            .headers
            .push(("Content-Type".to_string(), post.content_type));
    }
    eprintln!("[pluto] fetching {url}");
    // Record 150: the document streams now — chunks feed the parser
    // as they arrive instead of buffering the whole body first (the
    // old code awaited the full `fetch_with_progress` response, so
    // nothing parsed — and nothing painted — until the last byte
    // landed, and a stream that never ended sat on a blank white
    // page forever: good.com, "Loading... 174313 bytes"). Two
    // bounds ride the stream: the request timeout starts when the
    // fetch is requested (the broker's 30 s Document total only
    // starts at dequeue, so queue wait behind the per-origin cap
    // was unbounded), and the idle timeout ends a stalled body
    // with the bytes that arrived.
    let requested_at = tokio::time::Instant::now();
    let total_deadline = requested_at + DOCUMENT_REQUEST_TIMEOUT;
    let (mut stream, stream_cancel) = fetch.fetch_stream(request, cancel.clone()).await;
    // Stage 11 Rec 9: the document fetch streams its progress
    // (bytes vs Content-Length) to the shell's progress bar via
    // the sink; without a sink the callback is a no-op.
    let progress_tx = sinks.progress.clone();
    // Stream state. `prefix` buffers bytes until the
    // render/download decision can run (1445 bytes or stream end);
    // `scanned` accumulates bytes for the one preload scan (64 KiB);
    // once parsing starts, chunks feed the parser directly and
    // neither buffer grows.
    let mut headers: Option<http::HeaderMap> = None;
    let mut csp: Option<PolicySet> = None;
    let mut final_url = String::new();
    let mut total: Option<u64> = None;
    let mut received: u64 = 0;
    let mut fed_chunks: usize = 0;
    let mut got_headers = false;
    let mut got_any_event = false;
    let mut last_event_at = requested_at;
    let mut ended = false;
    let mut stalled = false;
    let mut decided = false;
    let mut is_download = false;
    let mut download_prompt: Option<crate::downloads::DownloadPrompt> = None;
    let mut download_body: Vec<u8> = Vec::new();
    let mut prefix: Vec<u8> = Vec::new();
    let mut scanned: Vec<u8> = Vec::new();
    let mut scan_done = false;
    let mut load: Option<StreamingLoad<'_>> = None;
    let mut partial_generation: Option<u32> = None;
    // The stream loop: headers, then chunks, then Done — or a stall.
    // Everything the old code did after the whole-body fetch now
    // happens here, as events arrive: the CSP is built from the
    // headers (before the first chunk is fed), the render/download
    // decision runs once 1445 bytes are buffered (or the stream
    // ends), the preload scan fires once over the first 64 KiB, and
    // the parser is fed chunk by chunk. A first-paint snapshot
    // goes out when `<body>` is created.
    'stream: loop {
        if ended {
            break 'stream;
        }
        // The next deadline: the request timeout always applies; the
        // idle timeout only once an event has arrived (before that,
        // the fetch may still be queued or the server still
        // answering — the broker's own TTFB bound covers that leg).
        let deadline = if got_any_event {
            std::cmp::min(total_deadline, last_event_at + DOCUMENT_IDLE_TIMEOUT)
        } else {
            total_deadline
        };
        tokio::select! {
            _ = cancel.cancelled() => {
                stream_cancel.cancel().await;
                return Err("navigation cancelled".to_string());
            }
            _ = tokio::time::sleep_until(deadline) => {
                if tokio::time::Instant::now() >= total_deadline {
                    if received > 0 {
                        eprintln!("[pluto] document fetch hit the 30 s request timeout with {received} bytes in hand; finishing with the partial body");
                        stalled = true;
                        ended = true;
                        stream_cancel.cancel().await;
                    } else {
                        return Err(format!(
                            "document fetch timed out after 30 s with no response (still queued behind the per-origin cap, or the server never answered): {url}"
                        ));
                    }
                } else if received > 0 {
                    // Idle: no event for 10 s mid-body.
                    eprintln!("[pluto] document stream stalled after {received} bytes (no event for 10 s); finishing with the partial body");
                    stalled = true;
                    ended = true;
                    stream_cancel.cancel().await;
                } else {
                    return Err(format!(
                        "document stream stalled: headers arrived but no body bytes followed within 10 s: {url}"
                    ));
                }
            }
            event = stream.recv() => {
                let Some(event) = event else {
                    // The stream ended without a terminal event
                    // (the broker died or the forward broke): the
                    // old code errored here, and so does the new
                    // one — a partial body from a dead broker
                    // would paint over a fetch path that is gone.
                    return Err("broker stream ended".to_string());
                };
                got_any_event = true;
                last_event_at = tokio::time::Instant::now();
                match event {
                    ResourceEvent::ResponseHeaders { url: u, headers: h, content_length, .. } => {
                        let mut map = http::HeaderMap::new();
                        for (name, value) in h {
                            if let (Ok(n), Ok(v)) = (
                                http::header::HeaderName::from_bytes(name.as_bytes()),
                                http::header::HeaderValue::from_str(&value),
                            ) {
                                map.append(n, v);
                            }
                        }
                        // Stage 15 (M7 Phase 1, Rec 11): the
                        // document's CSP, built from its response
                        // headers (same extraction as the fetch-side
                        // gate in `pluto-net`). It is stashed on
                        // the shared host BEFORE the first chunk is
                        // fed — so a parser-blocking inline script
                        // is gated under the CURRENT document's
                        // policies — and carried into the streaming
                        // load for the inline-`<style>` gate at
                        // `finish_document`. Replaced
                        // unconditionally: a document with no CSP
                        // headers clears the previous document's
                        // policies. This is the execution-time
                        // source of truth in both fetch modes (in
                        // Broker mode the worker-side loader never
                        // sees the document response).
                        let enforce: Vec<&str> = map
                            .get_all("content-security-policy")
                            .iter()
                            .filter_map(|v| v.to_str().ok())
                            .collect();
                        let report_only: Vec<&str> = map
                            .get_all("content-security-policy-report-only")
                            .iter()
                            .filter_map(|v| v.to_str().ok())
                            .collect();
                        csp = Some(PolicySet::from_headers(&enforce, &report_only));
                        final_url = u;
                        total = content_length;
                        headers = Some(map);
                        got_headers = true;
                        if let Some(tx) = &progress_tx {
                            let _ = tx.send((epoch, 0, total));
                        }
                    }
                    ResourceEvent::BodyChunk { bytes, .. } => {
                        if !got_headers {
                            return Err("document stream delivered a body chunk before headers".to_string());
                        }
                        received += bytes.len() as u64;
                        if let Some(tx) = &progress_tx {
                            let _ = tx.send((epoch, received, total));
                        }
                        if is_download {
                            download_body.extend_from_slice(&bytes);
                        } else if let Some(load) = load.as_mut() {
                            if !scan_done {
                                scanned.extend_from_slice(&bytes);
                            }
                            load.drive(&bytes).await?;
                            fed_chunks += 1;
                        } else {
                            prefix.extend_from_slice(&bytes);
                            if !scan_done {
                                scanned.extend_from_slice(&bytes);
                            }
                        }
                    }
                    ResourceEvent::Done { .. } => {
                        ended = true;
                    }
                    ResourceEvent::Error { code, reason, .. } => {
                        eprintln!("[pluto] fetch failed: {code}: {reason}");
                        return Err(format!("{code}: {reason}"));
                    }
                    ResourceEvent::Cancelled { .. } => {
                        return Err("navigation cancelled".to_string());
                    }
                }
            }
        }
        // Stage 9 Rec 13 (downloads): decide render-vs-download
        // BEFORE parsing — a response that says "download" must
        // never render as a page (an attachment served as text/html
        // must not execute). The mixed-download block runs first
        // (the net layer already refused attachment-disposition
        // mixed downloads; this also catches an octet-stream
        // download served over http from a secure context).
        // Record 138 (M10 Rec 4): a download is a `PageLoad`
        // outcome, not an error — the worker routes the prompt +
        // body to the shell's download manager, which prompts first
        // (prompt always, no silent auto-save) and only then
        // streams the body through `DownloadSink`. The bytes are
        // never parsed and nothing is written here. Record 150:
        // the decision runs once 1445 bytes are buffered (or the
        // stream ends), not after the whole body — the bytes after
        // the decision keep arriving into the download body (or
        // the parser) as they land.
        if !decided && (prefix.len() >= DOWNLOAD_DECISION_PREFIX || ended) {
            let Some(headers) = headers.as_ref() else {
                return Err("document fetch ended without response headers".to_string());
            };
            decided = true;
            if let Some(frame) = &sinks.frame {
                let header_pairs: Vec<(String,String)> = headers.iter().filter_map(|(n,v)| v.to_str().ok().map(|v|(n.to_string(),v.to_string()))).collect();
                if let Err(reason) = crate::frames::framing_allowed(&header_pairs, &final_url, &frame.ancestor_origins) {
                    eprintln!("[pluto] framing refused: {reason}");
                    stream_cancel.cancel().await;
                    return Err(reason);
                }
            }
            {
                use crate::downloads::{DownloadDecision, decide_with_sniff, is_mixed_download_blocked};
                let disposition = headers
                    .get("content-disposition")
                    .and_then(|v| v.to_str().ok());
                let content_type = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok());
                let nosniff = headers
                    .get("x-content-type-options")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.eq_ignore_ascii_case("nosniff"));
                // The previous document is the secure context a mixed
                // download is judged against; a typed first navigation
                // has none, so the mixed check passes through to `decide`.
                // Stage 13 Rec 11: the referrer arrives as a parameter
                // — in broker mode the loader-side referrer context lives
                // in the broker, not in this process.
                let page_origin = referrer_url.to_string();
                if is_mixed_download_blocked(&page_origin, &final_url, disposition) {
                    return Err(format!("mixed download blocked: {final_url}"));
                }
                let prefix_len = prefix.len().min(DOWNLOAD_DECISION_PREFIX);
                match decide_with_sniff(
                    disposition,
                    content_type,
                    &final_url,
                    // `<a download>` forces download, but navigations
                    // carry no download attribute (the IPC shape has no
                    // such flag — threading it is a follow-up).
                    false,
                    &prefix[..prefix_len],
                    nosniff,
                ) {
                    DownloadDecision::RenderInline => {
                        // Wave 2b: the parser lives in an `Rc<RefCell>` so the script
                        // runner (via the host) can reach its `DocumentWriter` while
                        // the load drives it. Record 171: a no-JS load parses with
                        // scripting off, so `<noscript>` contents are real
                        // elements, not one raw-text node.
                        let parser_base = sinks.frame.as_ref().and_then(|f| f.resolution_base_url.clone()).unwrap_or_else(|| final_url.clone());
                        let parser = std::rc::Rc::new(std::cell::RefCell::new(Parser::with_opts(&parser_base, sinks.scripting)));
                        // Stage 11 Rec 10: the parser selects srcset / <picture>
                        // candidates against the real viewport, so its viewport must
                        // be the tab's, not the scanner default. DPR is 1.0: the
                        // worker has no HiDPI plumbing yet (the shell's scale factor
                        // never reaches it) — a follow-up threads it through.
                        parser.borrow_mut().set_viewport(viewport.0, 1.0);
                        // The runner attaches the host to this parser's shared `Dom`
                        // before the first chunk is fed (see `parser_created`), and
                        // the document's CSP is stashed on it before the first
                        // chunk is fed too (see the headers arm above).
                        let csp = csp.take().unwrap_or_default();
                        if let Some(h) = hooks.as_mut() {
                            h.set_document_csp(csp.clone());
                            h.document_url_committed(&final_url);
                            h.parser_created(&parser);
                        }
                        let frame_ctx = sinks.frame.clone();
                        let mut new_load = StreamingLoad::new(
                            fetch.clone(),
                            cancel.clone(),
                            final_url.clone(),
                            parser,
                            hooks.take(),
                            std::mem::take(&mut sinks),
                            tab_id,
                            epoch,
                            csp,
                        );
                        new_load.resolution_base_url = frame_ctx.as_ref().and_then(|f| f.resolution_base_url.clone());
                        new_load.document_origin = frame_ctx.as_ref().and_then(|f| f.document_origin.clone());
                        // Feed the buffered prefix in 4 KiB chunks,
                        // like the old whole-body feed.
                        let buffered = std::mem::take(&mut prefix);
                        for chunk in buffered.chunks(FEED_CHUNK_BYTES) {
                            if cancel.is_cancelled() {
                                return Err("navigation cancelled".to_string());
                            }
                            new_load.drive(chunk).await?;
                            fed_chunks += 1;
                        }
                        load = Some(new_load);
                    }
                    DownloadDecision::BlockMixed => {
                        return Err(format!("mixed download blocked: {final_url}"));
                    }
                    DownloadDecision::Download(mut prompt) => {
                        if sinks.frame.as_ref().is_some_and(|f| !f.allow_downloads) {
                            return Err("download blocked by sandbox (allow-downloads missing)".to_string());
                        }
                        // The decision inputs carry no length; the
                        // prompt's `size` is filled here from the
                        // response headers (see `DownloadPrompt`).
                        let content_length = headers
                            .get("content-length")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<u64>().ok());
                        prompt.size = content_length;
                        is_download = true;
                        download_prompt = Some(prompt);
                        download_body = std::mem::take(&mut prefix);
                    }
                }
            }
        }
        // Record 150: first paint — once `<body>` is created the
        // document-so-far snapshots to the tab thread, which lays it
        // out and paints it while the body keeps streaming. The
        // snapshot fires once per parser generation (an encoding
        // restart bumps the generation, so a restarted parse paints
        // again from its new body). The partial carries no history,
        // no DidCommit, no favicon/fonts — the final Loaded outcome
        // still does all of that. Gated on `!ended`: a partial is
        // only worth sending while the body is still streaming.
        // Once the stream has ended the final Loaded is imminent,
        // and a display list submitted before DidCommit would
        // break the navigation event order the tab thread (and
        // its tests) rely on — DidCommit first, then the display
        // list. A page that arrives whole therefore paints exactly
        // as before; only a page still in flight paints early.
        if let Some(load) = load.as_mut()
            && !ended
            && load.body_created()
            && partial_generation != Some(load.parser_generation())
        {
            let snapshot = load.snapshot_document();
            let generation = load.parser_generation();
            if let Some(tx) = &load.sinks.partial_tx {
                let _ = tx.send(LoadOutcome::Partial {
                    epoch,
                    document: Box::new(snapshot),
                });
            }
            partial_generation = Some(generation);
        }
        // Preload scan (R4): run ONCE over the first 64 KiB and
        // fire off fetches for what it finds. The scheduler dedups
        // these against the parser-driven fetches. The old code
        // scanned the whole body post-fetch; Record 150 scans the
        // first 64 KiB as they arrive (a subresource past 64 KiB
        // is still found by the parser's own discovery while the
        // body streams).
        if !scan_done
            && !is_download
            && (scanned.len() >= PRELOAD_SCAN_BYTES || ended)
            && let Some(load) = load.as_ref()
        {
            fire_preloads(
                fetch,
                &scanned,
                &final_url,
                cancel.clone(),
                &load.sinks,
                tab_id,
                epoch,
                viewport,
            );
            // Stage 11 Rec 6: warm the connection hints the scanner
            // recorded (`<link rel="preconnect">` / `dns-prefetch`) on a
            // detached task — the parse must not wait on a TLS handshake.
            fire_connection_hints(fetch, &scanned, &final_url);
            scan_done = true;
            scanned.clear();
        }
    }
    if cancel.is_cancelled() {
        return Err("navigation cancelled".to_string());
    }
    if is_download {
        // Record 138 (M10 Rec 4): a download is a `PageLoad`
        // outcome, not an error — the worker routes the prompt +
        // body to the shell's download manager, which prompts first
        // (prompt always, no silent auto-save) and only then
        // streams the body through `DownloadSink`. The bytes are
        // never parsed and nothing is written here.
        return Ok(PageLoad::Download {
            prompt: download_prompt.expect("download prompt set with the decision"),
            body: download_body,
            final_url,
        });
    }
    let Some(mut load) = load else {
        return Err("document load ended with no parse started".to_string());
    };
    eprintln!("[pluto-worker] parse fed url={} chunks={} bytes={} stalled={}", final_url, fed_chunks, received, stalled);
    // Fix 1 (perf, record 147): async / defer scripts parked
    // during the feed (their fetch had not landed when found)
    // get their end-of-parse settle here — before the defer
    // drain executes them — so a script whose detached fetch
    // completed during the parse still executes. Record 157:
    // the settle is concurrent (one grace window total for
    // async, defer awaited in full), and an async script still
    // in flight is handed to the document for post-commit
    // arrival execution instead of being dropped — loading
    // settles at document + defer + `DOMContentLoaded` below,
    // without waiting for async chunks queued behind the
    // per-origin cap.
    load.drain_pending_async_scripts().await;
    // Compat round 1 (JS gaps): deferred/async inline modules
    // need their import graphs pre-fetched before the document
    // finishes — the defer drain executes them right after.
    load.prefetch_inline_module_graphs().await;
    let mut hooks = load.take_hooks();
    let mut document = load.finish_document();
    // Wave 2b: with hooks attached, the defer drain +
    // `DOMContentLoaded` happen here (scripts execute; the old
    // "held, never executed" log below only applies without hooks).
    if let Some(hooks) = hooks.as_mut() {
        document = hooks.parse_finished(document).await;
    }
    // Stage 7 reads these: the parse held the scripts (fetched,
    // never executed) and queued defer/async in document order.
    // Logged, not executed — there is no JS engine yet.
    for held in &document.held_scripts {
        eprintln!(
            "[pluto] held script node {:?} src {:?} ({} bytes)",
            held.node,
            held.src,
            held.bytes.len()
        );
    }
    eprintln!(
        "[pluto] parsed {} ({} defer, {} async scripts held)",
        final_url,
        document.defer_scripts.len(),
        document.async_scripts.len()
    );
    eprintln!(
        "[pluto-worker] parse done url={} nodes={} defer={} async={}",
        final_url,
        document.dom().all_node_ids().len(),
        document.defer_scripts.len(),
        document.async_scripts.len()
    );
    Ok(PageLoad::Document(Box::new(document), final_url))
}


pub fn decode_data_url_html(url: &str) -> Result<String, String> {
    let rest = url.get(5..).ok_or_else(|| "invalid data URL".to_string())?;
    let (meta, data) = rest.split_once(',').ok_or_else(|| "invalid data URL".to_string())?;
    let mime = meta.split(';').next().unwrap_or("");
    if !(mime.is_empty() || mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("text/plain")) {
        return Err(format!("data: frame document type {mime} is not HTML"));
    }
    let bytes = if meta.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|e| format!("invalid data URL base64: {e}"))?
    } else {
        percent_decode_bytes(data)
    };
    if bytes.len() > 10 * 1024 * 1024 { return Err("data: frame document too large".to_string()); }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes(); let mut out = Vec::with_capacity(bytes.len()); let mut i=0;
    while i < bytes.len() {
        if bytes[i]==b'%' && i+2<bytes.len() {
            if let Ok(v)=u8::from_str_radix(std::str::from_utf8(&bytes[i+1..i+3]).unwrap_or(""),16) { out.push(v); i+=3; continue; }
        }
        out.push(bytes[i]); i+=1;
    } out
}
/// Load HTML from memory (srcdoc/data/blank frame) through streaming parser/hooks.
#[allow(clippy::too_many_arguments)]
pub async fn load_html_document(fetch: &crate::broker::FetchSource, html: String, document_url: String, resolution_base: String, cancel: CancellationToken, mut hooks: Option<Box<dyn ScriptHooks + '_>>, mut sinks: LoadSinks, tab_id: u64, epoch: u64, viewport: (f32,f32)) -> Result<PageLoad,String> {
    let parser = std::rc::Rc::new(std::cell::RefCell::new(Parser::with_opts(&resolution_base, sinks.scripting)));
    parser.borrow_mut().set_viewport(viewport.0, 1.0);
    if let Some(h)=hooks.as_mut() { h.set_document_csp(PolicySet::new()); h.document_url_committed(&document_url); h.parser_created(&parser); }
    let frame_ctx=sinks.frame.clone();
    let mut load=StreamingLoad::new(fetch.clone(), cancel.clone(), document_url.clone(), parser, hooks.take(), std::mem::take(&mut sinks), tab_id, epoch, PolicySet::new());
    load.resolution_base_url=Some(resolution_base);
    load.document_origin=frame_ctx.as_ref().and_then(|f| f.document_origin.clone());
    for chunk in html.as_bytes().chunks(FEED_CHUNK_BYTES) { if cancel.is_cancelled(){return Err("navigation cancelled".to_string());} load.drive(chunk).await?; }
    load.drain_pending_async_scripts().await;
    load.prefetch_inline_module_graphs().await;
    let mut hooks=load.take_hooks(); let mut document=load.finish_document();
    if let Some(hooks)=hooks.as_mut(){ document=hooks.parse_finished(document).await; }
    Ok(PageLoad::Document(Box::new(document), document_url))
}

/// Fire-and-forget fetches for the preload scanner's discoveries.
/// Non-image discoveries run on their own tasks and their bytes
/// are discarded: the point is warming the scheduler / connection
/// so the parser-driven fetch that follows dedups onto an
/// in-flight (or just-completed) request instead of starting
/// cold. Image discoveries are NOT fetched here: they go to the
/// tab thread's image pipeline via the sink (fetch + decode,
/// owned by the tab thread — fetching-and-discarding them here
/// would download the bytes twice). `data:` URLs are never
/// fetched (the scanner already skips most of them; this is the
/// belt). The scan runs at the tab's real viewport (Stage 11 Rec
/// 10), so a srcset candidate is selected for the actual page
/// width, not the 1024 px default.
#[allow(clippy::too_many_arguments)]
fn fire_preloads(
    fetch: &crate::broker::FetchSource,
    body: &[u8],
    base_url: &str,
    cancel: CancellationToken,
    sinks: &LoadSinks,
    tab_id: u64,
    epoch: u64,
    viewport: (f32, f32),
) {
    for found in scan_with_viewport(body, base_url, viewport.0, 1.0) {
        if found.url.trim_start().starts_with("data:") {
            continue;
        }
        // Record 171 (no-JS mode): the preload scanner does not
        // warm script fetches that will never run.
        if !sinks.scripting && found.destination == HtmlDestination::Script {
            continue;
        }
        // Stage 11 Rec 1/10: images are NOT fired here. The
        // streaming parser reports every `<img>` / `<picture>`
        // image exactly once, during the parse, through the same
        // `classify_element` selection — a scan report here would
        // be a duplicate of the parser's (the tab thread dedups
        // by URL, but the sink contract is one report per image).
        // The scan's job is the non-image preloads below.
        if found.destination == HtmlDestination::Image {
            continue;
        }
        // Stage 4: an iframe discovery is NOT warm-fetched
        // here — the frame's own renderer process owns the
        // navigation under sandbox/allow policy, and a
        // discarded preload would leak the URL and
        // double-load it outside that policy.
        if found.destination == HtmlDestination::Iframe {
            continue;
        }
        let fetch = fetch.clone();
        let cancel = cancel.clone();
        let request = subresource_request(
            &found.url,
            map_html_destination(found.destination),
            map_html_priority(found.priority),
            base_url,
            // Stage 9 Rec 6: the scanner labels srcset /
            // <picture> candidates `"imageset"`; the label rides
            // the wire so the mixed-content gate blocks (never
            // auto-upgrades) them on a secure page.
            found.from == "imageset",
            // Stage 9 Rec 14 (SRI) + CSP strict-dynamic record:
            // the scanner reads the element's `integrity` and
            // `nonce` attributes. The preload scan runs over the
            // whole body before parsing starts, so this request
            // is always first — the parser's later duplicate
            // dedups to it, metadata included. (A preload fetch
            // without the nonce would be refused under
            // 'strict-dynamic' and the deduped parser fetch
            // would inherit the refusal.)
            FetchMeta::from_discovery(found.integrity.clone(), found.nonce.clone()),
            tab_id,
            epoch,
        );
        tokio::spawn(async move {
            let _ = fetch.fetch_with(request, cancel).await;
        });
    }
}

/// Warm connection hints (Stage 11 Rec 6): the first
/// [`MAX_PRECONNECTS_PER_PAGE`] preconnect origins get a full
/// DNS+TCP+TLS warm through the shared client pool; every other
/// hint (further preconnects + all dns-prefetch) gets DNS-only.
/// Runs detached — a TLS handshake must never stall the parse —
/// on `tokio::spawn` (not `spawn_local`: tests drive this load
/// outside a `LocalSet`, and the hint task owns only `Send`
/// values). `preconnect` itself applies HSTS and refuses
/// blocker-blocked tracker origins, so this needs no extra
/// gating here.
fn fire_connection_hints(fetch: &crate::broker::FetchSource, body: &[u8], base_url: &str) {
    use pluto_html::HintKind;
    let fetch = fetch.clone();
    let hints = scan_hints(body, base_url);
    if hints.is_empty() {
        return;
    }
    tokio::task::spawn(async move {
        let mut preconnected = 0usize;
        for hint in hints {
            match hint.kind {
                HintKind::Preconnect if preconnected < MAX_PRECONNECTS_PER_PAGE => {
                    if fetch.preconnect(&hint.url).await {
                        preconnected += 1;
                    }
                }
                _ => {
                    let _ = fetch.dns_prefetch(&hint.url).await;
                }
            }
        }
    });
}

/// The streaming load's mutable state: the parser, the caches that
/// survive an encoding restart (so nothing is refetched), and the
/// render-blocking deadline.
/// Outcome of a deadline-bounded stylesheet fetch
/// (`StreamingLoad::fetch_text`): a failure and a timeout both
/// land the sheet on the late-retry list (Record 154) — the
/// caller still tells them apart because only the failure
/// carries a reason worth logging, and only failed sheets get
/// the retry backoff. Collapsing them to `Option` is what made
/// a slow sheet vanish instead of restyling the page on arrival,
/// and a failed sheet vanish for the whole session.
enum FetchTextOutcome {
    /// Bytes arrived before the deadline.
    Got(String),
    /// The fetch failed (network error, HTTP error status,
    /// blocked…); the string says why, for the log.
    Failed(String),
    /// The render-blocking deadline fired while the fetch was
    /// still in flight.
    TimedOut,
}

struct StreamingLoad<'h> {
    fetch: crate::broker::FetchSource,
    cancel: CancellationToken,
    base_url: String,
    resolution_base_url: Option<String>,
    document_origin: Option<String>,
    /// The parser, shared with the script runner (via the host) so
    /// a parser-blocking script's execution can raise the
    /// `DocumentWriter` nesting level and `document.write` can
    /// splice into the tokenizer.
    parser: std::rc::Rc<std::cell::RefCell<Parser>>,
    /// The script runner (wave 2b), if JS is attached to this load.
    hooks: Option<Box<dyn ScriptHooks + 'h>>,
    /// Where image discoveries and load progress are reported
    /// (Stage 11 Rec 1/9): the tab thread owns the image
    /// pipeline, so this load only reports URLs, never fetches.
    sinks: LoadSinks,
    /// The shell-assigned tab id + navigation epoch stamped on
    /// every subresource request (Stage 11 Rec 4).
    tab_id: u64,
    epoch: u64,
    /// Fetched stylesheet text by absolute URL (includes `@import`
    /// targets, fetched recursively when their parent sheet loaded).
    sheet_cache: HashMap<String, String>,
    /// URLs already attempted (loaded or failed): a re-feed after an
    /// encoding restart re-discovers them, and must not refetch.
    sheet_attempted: HashSet<String>,
    /// Stylesheet URLs the load rendered without but must not
    /// lose (site-compat round + Record 154), in discovery
    /// order, `@import` targets included: still in flight when
    /// the render-blocking deadline fired, OR failed outright
    /// (network error / HTTP error status). `finish_document`
    /// reports them as `Document::pending_stylesheets` so the
    /// tab thread re-fetches each once after commit and applies
    /// it late — before Record 154 a failed URL never landed
    /// here and the page stayed unstyled for the session.
    sheet_retry: Vec<String>,
    /// The subset of `sheet_retry` that failed (vs timed out):
    /// reported as `Document::failed_stylesheets` so the late
    /// retry backs off briefly before re-fetching.
    sheet_failed: Vec<String>,
    /// Fetched script bytes by resolved `src`.
    script_bytes: HashMap<String, Vec<u8>>,
    /// The document's CSP policies (Stage 15, M7 Phase 1, Rec 11),
    /// built from the document response's headers at the load site:
    /// `finish_document` gates inline `<style>` blocks against
    /// them. Carried here (not read back from the host) because
    /// the load owns the parse.
    csp: PolicySet,
    /// Module import URLs already attempted (loaded or failed),
    /// keyed by absolute URL (Stage 12 Rec 1): the same module
    /// imported from several spellings / several parents is
    /// fetched once, and circular imports terminate.
    module_attempted: HashSet<String>,
    /// Classic parser-blocking `<script>` nodes, in pause order.
    paused_scripts: Vec<NodeId>,
    /// Async / defer scripts discovered during the parse whose
    /// fetch had not landed when they were found (Fix 1, record
    /// 147): `(resolved src, is_module, element metadata)`. They are
    /// parked here instead of stalling the feed on their fetch,
    /// and settled at the end of the parse
    /// (`drain_pending_async_scripts`) — by then their detached
    /// fetch has had the whole parse to complete, so the drain
    /// usually hits the HTTP cache. Record 157: an async script
    /// still in flight after the drain's concurrent grace window
    /// is NOT dropped — it moves to `late_async_scripts` and
    /// executes on arrival after commit.
    pending_async_scripts: Vec<(String, bool, FetchMeta)>,
    /// Async scripts still in flight after the end-of-parse
    /// drain (Record 157), handed to the finished document as
    /// `Document::pending_async_scripts` for post-commit
    /// arrival execution.
    late_async_scripts: Vec<PendingAsyncScript>,
    /// Render-blocking deadline (navigation start + timeout).
    blocking_deadline: tokio::time::Instant,
    /// Whether the one encoding restart has already happened.
    restarted: bool,
    /// Whether the unsupported-encoding note has been logged once.
    encoding_logged: bool,
    /// Record 150: `<body>` has been created by the parse so far —
    /// the first-paint trigger (the head is parsed by then, so a
    /// snapshot has a title and stylesheets to paint with).
    body_created: bool,
    /// Record 150: parse generation, bumped on the one encoding
    /// restart — a snapshot taken before the restart is in the
    /// wrong encoding, so the load re-snapshots after one.
    parser_generation: u32,
}

impl<'h> StreamingLoad<'h> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        fetch: crate::broker::FetchSource,
        cancel: CancellationToken,
        base_url: String,
        parser: std::rc::Rc<std::cell::RefCell<Parser>>,
        hooks: Option<Box<dyn ScriptHooks + 'h>>,
        sinks: LoadSinks,
        tab_id: u64,
        epoch: u64,
        csp: PolicySet,
    ) -> Self {
        Self {
            fetch,
            cancel,
            base_url: base_url.clone(),
            resolution_base_url: None,
            document_origin: None,
            parser,
            hooks,
            sinks,
            tab_id,
            epoch,
            sheet_cache: HashMap::new(),
            sheet_attempted: HashSet::new(),
            sheet_retry: Vec::new(),
            sheet_failed: Vec::new(),
            script_bytes: HashMap::new(),
            pending_async_scripts: Vec::new(),
            late_async_scripts: Vec::new(),
            csp,
            module_attempted: HashSet::new(),
            paused_scripts: Vec::new(),
            blocking_deadline: tokio::time::Instant::now() + RENDER_BLOCKING_TIMEOUT,
            restarted: false,
            encoding_logged: false,
            body_created: false,
            parser_generation: 0,
        }
    }

    /// Take the script hooks out (called before `finish_document`
    /// consumes the load, so the caller can drain the defer queue
    /// from the finished document).
    fn take_hooks(&mut self) -> Option<Box<dyn ScriptHooks + 'h>> {
        self.hooks.take()
    }

    /// Whether `<body>` has been created by the parse so far
    /// (Record 150: the first-paint trigger).
    fn body_created(&self) -> bool {
        self.body_created
    }

    /// Parse generation, bumped on the one encoding restart
    /// (Record 150: the load re-snapshots after one).
    fn parser_generation(&self) -> u32 {
        self.parser_generation
    }

    /// Record 150: a first-paint snapshot of the document as parsed
    /// so far — the live DOM cloned out of the parser, merged with
    /// the sheets fetched so far. The load keeps parsing afterwards;
    /// the snapshot is a transient paint, replaced by the finished
    /// document at commit. Deferred/async/held scripts are empty
    /// here (scripts execute at the final parse, not at first
    /// paint), and no sheet is pending (a sheet still in flight
    /// simply is not in the snapshot — the final commit restyles
    /// with it, or the late-sheet path does).
    fn snapshot_document(&self) -> Document {
        let dom = self.parser.borrow().shared_dom();
        let dom = dom.lock().unwrap().clone();
        let origin = self.document_origin.as_deref().map(|o| if o=="null" { Origin::opaque() } else { Origin::from_url(o) }).unwrap_or_else(|| Origin::from_url(&self.base_url));
        let sources = collect_style_sources(&dom, Some((&self.csp, &origin)));
        let fallback = self.resolution_base_url.as_deref().unwrap_or(&self.base_url);
        let effective_base_url = pluto_html::effective_base_url(&dom, fallback);
        let sheet = merge_sources(&sources, &self.sheet_cache, &effective_base_url);
        let mut doc = Document::from_parts(dom, sheet, &self.base_url);
        doc.set_resolution_base_url(self.resolution_base_url.clone());
        doc
    }

    /// Feed one chunk and handle every event it surfaces, resuming
    /// past script pauses (feed empty to drain) until the chunk is
    /// fully consumed. A UTF-8 encoding indicator restarts the parse
    /// from the buffered prefix (once): the parser is swapped for a
    /// fresh one and the prefix is re-fed as the new input, so the
    /// caller must not feed the chunk's bytes again. (A single loop,
    /// not `drive`/`restart` recursion — async fns cannot recurse
    /// without boxing.)
    async fn drive(&mut self, chunk: &[u8]) -> Result<(), String> {
        let mut input: Vec<u8> = chunk.to_vec();
        'outer: loop {
            let mut next: Option<Vec<u8>> = Some(std::mem::take(&mut input));
            while let Some(bytes) = next.take() {
                if self.cancel.is_cancelled() {
                    return Err("navigation cancelled".to_string());
                }
                let events = self.parser.borrow_mut().feed(&bytes);
                // Stage 9 Rec 15: a `<meta name="referrer">` seen
                // in this chunk updates the loader's policy for
                // subresources discovered after it (last one seen
                // wins; the response header's policy was already
                // applied when the document response arrived).
                if let Some(policy) = self.parser.borrow().referrer_policy() {
                    self.fetch
                        .set_referrer_policy(map_html_referrer_policy(policy));
                }
                let mut resume = false;
                for event in events {
                    match event {
                        DomEvent::StylesheetDiscovered { href, nonce, .. } => {
                            self.fetch_stylesheet(&href, nonce).await;
                        }
                        DomEvent::ResourceDiscovered(found) => {
                            // Stage 11 Rec 1/10: images are
                            // reported to the tab thread's image
                            // pipeline (fetch + decode there) —
                            // never fetched here, and never fetched
                            // twice: the scheduler dedups this
                            // report against the preload scan's
                            // earlier one for the same URL.
                            // On-box fixes round: `data:` images
                            // are not excluded here — the image
                            // pipeline decodes them inline
                            // (`ImageStore::spawn_fetch`), exactly
                            // like `data:` scripts below, so a
                            // `data:` <img> actually paints.
                            if found.destination == HtmlDestination::Image {
                                if let Some(tx) = &self.sinks.images {
                                    let _ = tx.send(ImageRequest {
                                        url: found.url.clone(),
                                        base_url: self.base_url.clone(),
                                        is_imageset: found.from == "imageset",
                                        integrity: found.integrity.clone(),
                                    });
                                }
                                continue;
                            }
                            // Scripts are fetched (async/defer, and
                            // classic ones the pause below also reports).
                            // Everything else the preload scanner already
                            // fired off; the scheduler dedups the rest.
                            // Wave 2b: an async script whose fetch just
                            // completed becomes ready and executes now
                            // (arrival order — the queue ordered it).
                            // Round 1 (site-compat): `data:` scripts
                            // are not excluded here — `fetch_script_download`
                            // decodes them inline, so an async/defer
                            // `data:` script becomes ready like any
                            // other.
                            if found.destination == HtmlDestination::Script {
                                // Record 171 (no-JS mode): scripts are
                                // not fetched at all — not async, not
                                // defer, not module. The element stays
                                // in the DOM (hidden by the UA sheet);
                                // nothing parks, nothing executes.
                                if !self.sinks.scripting {
                                    continue;
                                }
                                // Fix 1 (perf, record 147): an async /
                                // defer script must never stall the feed
                                // on its fetch. The old code awaited
                                // `fetch_script` here — up to the
                                // scheduler's 20 s — before the next
                                // chunk was fed, so one slow async
                                // script held every later chunk (and
                                // every later discovery) hostage. Async
                                // scripts do not block parsing, so
                                // there is nothing to wait for: if the
                                // bytes are already here (the preload
                                // fetch landed, or an earlier discovery
                                // fetched them) a classic script
                                // becomes ready at once, as before. If
                                // not, the fetch is started detached
                                // (it dedups onto the preload fetch
                                // when there is one, and lands in the
                                // HTTP cache when it completes) and the
                                // src is parked for the end-of-parse
                                // drain, which settles it concurrently
                                // (Record 157): landed async scripts
                                // execute in arrival order, defer
                                // scripts are awaited in full, and an
                                // async script still in flight is
                                // handed to the tab thread to execute
                                // on arrival after commit — never
                                // dropped.
                                // A cached classic script becomes
                                // ready at once, as before. A module
                                // entry is parked even when cached:
                                // its import graph is walked by the
                                // drain's `fetch_script_grace`, and
                                // walking it here would stall the feed
                                // mid-parse (the graph walk used to be
                                // skipped entirely for cached entries
                                // — see `fetch_script_grace`).
                                if self.script_bytes.contains_key(&found.url)
                                    && !found.is_module
                                {
                                    if let Some(hooks) = self.hooks.as_mut() {
                                        let ready = self
                                            .parser
                                            .borrow_mut()
                                            .async_queue_mut()
                                            .mark_ready_by_src(&found.url);
                                        if !ready.is_empty() {
                                            hooks
                                                .async_ready(
                                                    &self.parser,
                                                    ready,
                                                    &self.script_bytes,
                                                )
                                                .await;
                                        }
                                    }
                                } else {
                                    if !self.script_bytes.contains_key(&found.url) {
                                        self.start_detached_script_fetch(
                                            &found.url,
                                            Priority::Medium,
                                            // Stage 9 Rec 14 (SRI) + CSP
                                            // strict-dynamic record: the
                                            // discovery carries the
                                            // element's `integrity` and
                                            // `nonce`; the preload
                                            // request for the same URL
                                            // already carries them too,
                                            // and the scheduler dedups
                                            // the two.
                                            FetchMeta::from_discovery(
                                                found.integrity.clone(),
                                                found.nonce.clone(),
                                            ),
                                        );
                                    }
                                    if !self
                                        .pending_async_scripts
                                        .iter()
                                        .any(|(url, _, _)| url == &found.url)
                                    {
                                        self.pending_async_scripts.push((
                                            found.url.clone(),
                                            found.is_module,
                                            FetchMeta::from_discovery(
                                                found.integrity.clone(),
                                                found.nonce.clone(),
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                        DomEvent::ScriptPaused(paused) => {
                            self.paused_scripts.push(paused.script);
                            // Record 171 (no-JS mode): a parser-blocking
                            // script neither fetches nor executes — the
                            // parse simply resumes past it. (The parser
                            // still pauses: script elements are inert
                            // DOM, exactly as in a scripting-off
                            // browser.)
                            if !self.sinks.scripting {
                                resume = true;
                                continue;
                            }
                            let mut bytes = Vec::new();
                            if let Some(src) = &paused.src {
                                // Stage 9 Rec 14 (SRI) + CSP
                                // strict-dynamic record: read the
                                // element's `integrity` / `nonce`
                                // from the live Dom (the parser is
                                // paused at it, so the element is
                                // complete). The preload request for
                                // the same `src` already carries
                                // them and the scheduler dedups this
                                // fetch to it — but a script the
                                // preload scan never saw (past its
                                // 64 KiB window, or document.write'n)
                                // needs its own nonce here or a
                                // 'strict-dynamic' policy refuses it.
                                let meta = {
                                    let dom = self.parser.borrow().shared_dom();
                                    let dom = dom.lock().unwrap();
                                    FetchMeta::from_discovery(
                                        dom.attr(paused.script, "integrity")
                                            .map(str::to_string),
                                        dom.attr(paused.script, "nonce")
                                            .map(str::to_string),
                                    )
                                };
                                // Round 1
                                // (site-compat): `data:` scripts are
                                // fetched here too — `fetch_script_grace`
                                // decodes them inline instead of
                                // fetching, so they no longer read as
                                // a failed fetch and get skipped.
                                // Fix 1 (perf, record 147): the fetch
                                // is bounded by `SCRIPT_FETCH_GRACE`
                                // (2 s), not the scheduler's 20 s —
                                // a stalled script no longer holds the
                                // parse hostage while later scripts
                                // (already fetched in parallel by the
                                // preload scanner) wait behind it. On
                                // grace expiry the script is skipped
                                // (empty miss, logged below via the
                                // `failed` check) and the parse
                                // resumes, exactly as on a fetch
                                // timeout today.
                                if !self
                                    .fetch_script_grace(src, Priority::High, meta, paused.is_module)
                                    .await
                                {
                                    eprintln!(
                                        "[pluto] script fetch grace expired ({src}) after {:?}; skipping script, parse resumes",
                                        SCRIPT_FETCH_GRACE
                                    );
                                }
                                bytes = self
                                    .script_bytes
                                    .get(src)
                                    .cloned()
                                    .unwrap_or_default();
                            } else if paused.src.is_none() {
                                // Inline script: read its text from the
                                // live Dom (the parser is paused at it,
                                // so the element is complete).
                                let dom = self.parser.borrow().shared_dom();
                                let dom = dom.lock().unwrap();
                                bytes = script_text(&dom, paused.script).into_bytes();
                            }
                            // Stylesheet gate (Rec 6): a
                            // parser-blocking script must wait for
                            // pending stylesheets. Sheets the parser
                            // discovered are resolved by `drive` itself
                            // (see `fetch_stylesheet`'s gate notes),
                            // so the gate is normally clear here; a
                            // sheet only the preload scanner knows
                            // about can still hold it — wait a bounded
                            // 500 ms, then execute and log (documented
                            // gap in `pluto-html/src/scripts.rs`).
                            if self.parser.borrow().stylesheets_pending() {
                                let deadline =
                                    tokio::time::Instant::now() + Duration::from_millis(500);
                                while self.parser.borrow().stylesheets_pending()
                                    && tokio::time::Instant::now() < deadline
                                {
                                    tokio::time::sleep(Duration::from_millis(10)).await;
                                }
                                if self.parser.borrow().stylesheets_pending() {
                                    eprintln!(
                                        "[pluto] stylesheet gate still pending at script pause; executing anyway"
                                    );
                                }
                            }
                            // Wave 2b: execute at the pause (or skip
                            // a failed external script — empty bytes
                            // under a `src`); without hooks the old
                            // behaviour holds (scripts fetched and
                            // held, never executed).
                            if let Some(hooks) = self.hooks.as_mut() {
                                let failed = paused.src.is_some() && bytes.is_empty();
                                if !failed {
                                    hooks
                                        .paused_script(&self.parser, &paused, &bytes)
                                        .await;
                                }
                            }
                            resume = true;
                        }
                        DomEvent::EncodingIndicator { label }
                            if self.maybe_restart(&label) =>
                        {
                            let prefix = self.parser.borrow().buffered_prefix().to_vec();
                            *self.parser.borrow_mut() =
                                Parser::with_opts(&self.base_url, self.sinks.scripting);
                            // Record 150: the new parser re-feeds
                            // the prefix, so `<body>` is created
                            // again — the first-paint snapshot
                            // goes out for the new generation.
                            self.body_created = false;
                            self.parser_generation += 1;
                            if let Some(hooks) = self.hooks.as_mut() {
                                hooks.parser_restarted(&self.parser);
                            }
                            input = prefix;
                            continue 'outer;
                        }
                        DomEvent::MetaCsp {
                            policy,
                            report_only,
                        } => {
                            // Record 124 (M10 Rec 2): the meta
                            // policy joins the load's set (the
                            // inline-`<style>` gate at
                            // `finish_document` and the `data:`
                            // script gate below read it), the
                            // host's set (inline script / style /
                            // `eval()` gates + sandbox), and the
                            // fetch-side scheduler — the in-process
                            // loader directly, the broker via the
                            // shell (it owns the broker's
                            // scheduler). Content parsed BEFORE the
                            // meta already ran under the old set;
                            // only content after it is gated.
                            self.csp.add_meta_policy(&policy, report_only);
                            if let Some(hooks) = self.hooks.as_mut() {
                                hooks.extend_document_csp(&policy, report_only);
                            }
                            match &self.fetch {
                                crate::broker::FetchSource::Direct(loader) => {
                                    loader
                                        .csp_policies()
                                        .lock()
                                        .unwrap()
                                        .add_meta_policy(&policy, report_only);
                                }
                                crate::broker::FetchSource::Broker(_) => {
                                    if let Some(events) = &self.sinks.events
                                        && let Err(e) = events.try_send(
                                            RendererToBrowser::MetaCsp {
                                                policy,
                                                report_only,
                                            },
                                        )
                                    {
                                        eprintln!(
                                            "[pluto] meta CSP report to shell failed: {e}"
                                        );
                                    }
                                }
                            }
                        }
                        DomEvent::ElementCreated { tag, .. } if tag == "body" => {
                            // Record 150: the head is parsed by
                            // now — the load snapshots the
                            // document-so-far for first paint.
                            self.body_created = true;
                        }
                        _ => {}
                    }
                }
                if resume {
                    next = Some(Vec::new());
                }
            }
            break;
        }
        Ok(())
    }

    /// Fetch a stylesheet and, serially, its `@import` chain (each
    /// import resolved against its importing sheet's URL). Results
    /// land in `sheet_cache`; a failure leaves nothing cached and
    /// the page renders without that sheet for first paint
    /// (render-blocking ends on error, per the module docs) — but
    /// the URL is recorded in `sheet_retry` (Record 154), exactly
    /// like a sheet still in flight when the render-blocking
    /// deadline fires: `finish_document` reports both as pending,
    /// and the tab thread re-fetches each once after commit and
    /// applies it late, instead of the page staying unstyled.
    /// The link's `media` attribute is NOT consulted here — it is
    /// read from the finished DOM at merge time and wraps the
    /// sheet's rules, so layout evaluates it per viewport.
    async fn fetch_stylesheet(&mut self, href: &str, nonce: Option<String>) {
        if href.trim_start().starts_with("data:") {
            return;
        }
        // Worklist (iterative, not recursive): imports resolve
        // against the sheet that imported them, depth-capped.
        // CSP strict-dynamic record: the link element's `nonce`
        // rides the root sheet's fetch (a nonce'd stylesheet
        // passes a nonce-only `style-src`); `@import` targets
        // have no element and carry no nonce.
        let mut stack = vec![(href.to_string(), 0usize, nonce)];
        while let Some((url, depth, nonce)) = stack.pop() {
            if depth > MAX_IMPORT_DEPTH {
                eprintln!("[pluto] @import depth exceeded at {url}, skipping");
                continue;
            }
            if !self.sheet_attempted.insert(url.clone()) {
                continue;
            }
            match self
                .fetch_text(
                    &url,
                    Destination::Stylesheet,
                    Priority::High,
                    FetchMeta::from_discovery(None, nonce),
                )
                .await
            {
                FetchTextOutcome::Got(text) => {
                    // Wave 2b: feed the parser's stylesheet gate — a
                    // parser-blocking script waits on this.
                    self.parser.borrow_mut().note_stylesheet_loaded(&url);
                    let sheet = Stylesheet::parse(&text);
                    for import in sheet.imports.iter().rev() {
                        if import.url.trim_start().starts_with("data:") {
                            continue;
                        }
                        stack.push((resolve_url(&url, &import.url), depth + 1, None));
                    }
                    self.sheet_cache.insert(url, text);
                }
                FetchTextOutcome::Failed(reason) => {
                    // Wave 2b: a failed / timed-out sheet no longer
                    // blocks parser-blocking scripts. Record 154:
                    // the failure is not the end of the sheet —
                    // it joins the late-retry list (with the
                    // reason in the log) so a transient error
                    // does not leave the page unstyled all session.
                    self.parser.borrow_mut().note_stylesheet_failed(&url);
                    eprintln!(
                        "[pluto] stylesheet failed, will retry after commit: {url}: {reason}"
                    );
                    self.sheet_retry.push(url.clone());
                    self.sheet_failed.push(url);
                }
                FetchTextOutcome::TimedOut => {
                    // Site-compat round: the sheet is still in
                    // flight (or just finished too late) — the
                    // parser gate releases like a failure, but the
                    // URL is recorded as pending so the tab thread
                    // fetches it after commit and applies it late
                    // instead of the page painting unstyled forever.
                    self.parser.borrow_mut().note_stylesheet_failed(&url);
                    self.sheet_retry.push(url);
                }
            }
        }
    }

    /// Fetch one URL as text, inside the render-blocking deadline.
    /// `Failed` on any fetch error, `TimedOut` when the deadline
    /// fires while the fetch is still in flight (the fetch itself
    /// is abandoned here — a later fetch by the tab thread dedups
    /// onto the still-running preload task, or hits the HTTP cache
    /// once it lands).
    async fn fetch_text(
        &self,
        url: &str,
        destination: Destination,
        priority: Priority,
        meta: FetchMeta,
    ) -> FetchTextOutcome {
        let request = subresource_request(
            url,
            destination,
            priority,
            &self.base_url,
            false,
            meta,
            self.tab_id,
            self.epoch,
        );
        let fetch = self.fetch.fetch_with(request, self.cancel.clone());
        match tokio::time::timeout_at(self.blocking_deadline, fetch).await {
            Ok(Ok(response)) => {
                // Record 154: an HTTP error body is not a
                // stylesheet — the same rule scripts already
                // follow. A 404/503 used to be cached as sheet
                // text (its error body parsed as CSS, no rules)
                // and never retried; now it is a failure, so it
                // joins the late-retry list with the status as
                // the reason.
                if !response.status.is_success() {
                    return FetchTextOutcome::Failed(format!(
                        "HTTP {}",
                        response.status
                    ));
                }
                FetchTextOutcome::Got(response.text())
            }
            Ok(Err(e)) => FetchTextOutcome::Failed(e.to_string()),
            Err(_) => {
                eprintln!("[pluto] render-blocking timeout, skipping stylesheet {url}");
                FetchTextOutcome::TimedOut
            }
        }
    }

    /// Fetch a script, but never stall the caller longer than
    /// `SCRIPT_FETCH_GRACE` on the download (Fix 1, record 147).
    /// Returns true when the download completed before the grace
    /// (bytes landed in `script_bytes` — including a `data:`
    /// decode and an already-cached fetch, both instant); false
    /// when the grace expired, in which case the src is recorded
    /// as the same empty miss a failed fetch records, so the
    /// parse resumes and the script is skipped. The underlying
    /// fetch is NOT cancelled by the timeout: the preload task's
    /// waiter still holds it (or it lands in the HTTP cache), so
    /// a later re-fetch does not pay for the download again.
    /// When the download lands and the entry is a module, its
    /// import graph is walked AFTER the race — the walk is
    /// parallel per level now, and cutting it short halfway
    /// would leave the store half-filled. (The cached case used
    /// to skip the walk entirely when the preload fetch landed
    /// first — the module test caught it: a cached entry still
    /// gets its graph walked here.)
    /// Whether a module entry with this metadata is
    /// `'strict-dynamic'`-trusted, so its imports inherit trust
    /// (CSP strict-dynamic record): trusted by inheritance, or
    /// its own nonce/integrity matches the document policy.
    fn entry_trusted(&self, meta: &FetchMeta) -> bool {
        meta.trusted
            || pluto_net::csp::script_element_trusted(
                &self.csp,
                meta.nonce.as_deref(),
                meta.integrity.as_deref(),
                None,
            )
    }

    async fn fetch_script_grace(
        &mut self,
        src: &str,
        priority: Priority,
        meta: FetchMeta,
        is_module: bool,
    ) -> bool {
        let trusted = self.entry_trusted(&meta);
        if self.script_bytes.contains_key(src) {
            if is_module {
                self.walk_module_graph(src, src, trusted).await;
            }
            return true;
        }
        match tokio::time::timeout(
            SCRIPT_FETCH_GRACE,
            self.fetch_script_download(src, priority, meta),
        )
        .await
        {
            Ok(Some(final_url)) => {
                if is_module {
                    self.walk_module_graph(&final_url, src, trusted).await;
                }
                true
            }
            Ok(None) => true,
            Err(_) => {
                self.script_bytes.entry(src.to_string()).or_default();
                false
            }
        }
    }

    /// Start a script fetch on a detached task and discard the
    /// bytes (Fix 1, record 147): the point is warming the
    /// scheduler / HTTP cache so the end-of-parse drain (or a
    /// later parser-driven fetch) dedups onto an in-flight
    /// request or hits the cache, exactly like `fire_preloads`'
    /// tasks. `data:` scripts are never started here — they
    /// carry their source in the URL and `fetch_script_grace` decodes
    /// them inline, so the drain handles them with no fetch.
    fn start_detached_script_fetch(
        &self,
        src: &str,
        priority: Priority,
        meta: FetchMeta,
    ) {
        if src.trim_start().starts_with("data:") {
            return;
        }
        let fetch = self.fetch.clone();
        let cancel = self.cancel.clone();
        let request = subresource_request(
            src,
            Destination::Script,
            priority,
            &self.base_url,
            false,
            meta,
            self.tab_id,
            self.epoch,
        );
        tokio::spawn(async move {
            let _ = fetch.fetch_with(request, cancel).await;
        });
    }

    /// End-of-parse settle for async / defer scripts parked by
    /// `drive` (Fix 1, record 147; reworked Record 157).
    ///
    /// Before Record 157 this looped over the parked scripts
    /// SERIALLY, giving each one grace-bounded fetch attempt,
    /// and dropped any async script whose bytes had not landed
    /// ("async script still missing at end of parse; skipping")
    /// — forever, even if the fetch completed a second later.
    /// On github.com dozens of async chunks queue behind the
    /// per-origin cap of 6, so most were still in flight here:
    /// each serial grace held the load (and the "Loading… N
    /// bytes" status) for up to 2 s, minutes in total, and the
    /// scripts never executed at all.
    ///
    /// Now the parked downloads settle CONCURRENTLY (the
    /// scheduler's per-origin cap still bounds real
    /// parallelism; the detached fetches started during the
    /// parse are deduped onto, not restarted):
    ///
    /// * `defer` (and non-async module) scripts are awaited in
    ///   full — document order before `DOMContentLoaded` is
    ///   their contract, and a concurrent wait is bounded by
    ///   the slowest fetch, not the sum of graces.
    /// * `async` scripts get one concurrent grace window
    ///   (`SCRIPT_FETCH_GRACE` total, not per script): those
    ///   that land execute in arrival order before commit;
    ///   those still in flight move to `late_async_scripts`
    ///   and execute on arrival after commit (the tab thread
    ///   fetches them via `fetch_late_async_script`). Loading
    ///   settles at document + defer + `DOMContentLoaded`
    ///   without waiting for them.
    /// * A fetch that genuinely fails (network error, HTTP
    ///   error status) is logged with its reason and settled —
    ///   never "skipping" as if that were normal, and never
    ///   retried late (a 404 will still be a 404).
    /// * Parser-blocking discoveries parked here were already
    ///   settled at their pause (record 147's 2 s grace); they
    ///   are not re-fetched.
    ///
    /// Called from `load_document` after the feed loop, before
    /// the defer drain.
    async fn drain_pending_async_scripts(&mut self) {
        if self.pending_async_scripts.is_empty() {
            return;
        }
        let parked = std::mem::take(&mut self.pending_async_scripts);
        // The parser queues are authoritative for kind/node:
        // a parked src can be async, defer, both (two elements,
        // one URL), or a parser-blocking discovery.
        let (async_pending, defer_srcs): (
            Vec<pluto_html::scripts::QueuedScript>,
            HashSet<String>,
        ) = {
            let parser = self.parser.borrow();
            (
                parser.async_queue().pending().to_vec(),
                parser
                    .defer_queue()
                    .scripts()
                    .iter()
                    .filter_map(|q| q.src.clone())
                    .collect(),
            )
        };
        let async_srcs: HashSet<String> = async_pending
            .iter()
            .filter_map(|q| q.src.clone())
            .collect();
        // `data:` scripts settle inline under the CSP gate
        // (instant — they are never late); everything else
        // downloads concurrently below.
        // Element metadata by src, kept for the module-graph
        // trust decision and the late-async handoff below (CSP
        // strict-dynamic record).
        let parked_meta: HashMap<String, FetchMeta> = parked
            .iter()
            .map(|(src, _, meta)| (src.clone(), meta.clone()))
            .collect();
        let mut wanted: Vec<(String, bool, FetchMeta)> = Vec::new();
        for (src, is_module, meta) in parked {
            if self.script_bytes.contains_key(&src) {
                continue;
            }
            if src.trim_start().starts_with("data:") {
                self.fetch_script_download(&src, Priority::Medium, meta)
                    .await;
                continue;
            }
            if defer_srcs.contains(&src) || async_srcs.contains(&src) {
                wanted.push((src, is_module, meta));
            }
            // A parked src in neither queue is a parser-blocking
            // discovery: settled at its pause, not re-fetched.
        }
        // Settle the wanted downloads concurrently. Defer srcs
        // (including one shared with an async element — the
        // defer contract wins) are awaited in full at High
        // priority; async-only srcs share one grace window.
        // Each future reports its own elapsed time so landed
        // async scripts execute in arrival order, not document
        // order. A grace expiry does NOT record the empty miss
        // a failure records: that miss poisoned every later
        // attempt (the old "skipping" drop).
        enum Settled {
            Landed(String, bool, String, Vec<u8>, Duration, FetchMeta),
            Failed(String, bool, String),
            StillInFlight(String, bool),
        }
        let fetch = self.fetch.clone();
        let base_url = self.base_url.clone();
        let cancel = self.cancel.clone();
        let (tab_id, epoch) = (self.tab_id, self.epoch);
        let settled: Vec<Settled> = futures_util::future::join_all(
            wanted.into_iter().map(|(src, is_module, meta)| {
                let fetch = fetch.clone();
                let base_url = base_url.clone();
                let cancel = cancel.clone();
                let is_defer = defer_srcs.contains(&src);
                async move {
                    let started = tokio::time::Instant::now();
                    let download = download_script_bytes(
                        &fetch,
                        &src,
                        if is_defer {
                            Priority::High
                        } else {
                            Priority::Medium
                        },
                        meta.clone(),
                        &base_url,
                        tab_id,
                        epoch,
                        cancel,
                    );
                    let outcome = if is_defer {
                        Ok(download.await)
                    } else {
                        tokio::time::timeout(SCRIPT_FETCH_GRACE, download).await
                    };
                    match outcome {
                        Ok(Ok((final_url, bytes))) => Settled::Landed(
                            src,
                            is_module,
                            final_url,
                            bytes,
                            started.elapsed(),
                            meta,
                        ),
                        Ok(Err(e)) => Settled::Failed(src, is_module, e.reason()),
                        Err(_) => Settled::StillInFlight(src, is_module),
                    }
                }
            }),
        )
        .await;
        let mut landed: Vec<(String, bool, String, Duration, FetchMeta)> = Vec::new();
        let mut still_in_flight: HashSet<String> = HashSet::new();
        for outcome in settled {
            match outcome {
                Settled::Landed(src, is_module, final_url, bytes, elapsed, meta) => {
                    self.script_bytes.insert(src.clone(), bytes);
                    landed.push((src, is_module, final_url, elapsed, meta));
                }
                Settled::Failed(src, _is_module, reason) => {
                    // Genuine failure: logged with the reason,
                    // settled with the empty miss, never handed
                    // to the late path.
                    if defer_srcs.contains(&src) && !async_srcs.contains(&src) {
                        eprintln!("[pluto] defer script failed ({src}): {reason}");
                    } else {
                        eprintln!("[pluto] async script failed ({src}): {reason}");
                    }
                    self.script_bytes.insert(src, Vec::new());
                }
                Settled::StillInFlight(src, _is_module) => {
                    still_in_flight.insert(src);
                }
            }
        }
        // Module entries that landed get their import graph
        // walked before execution (record 147), including
        // cached entries parked for exactly this.
        for (src, is_module, final_url, _, meta) in &landed {
            if *is_module {
                let trusted = self.entry_trusted(meta);
                self.walk_module_graph(final_url, src, trusted).await;
            }
        }
        // Cached module entries were parked for exactly this
        // walk (their bytes landed during the parse, so no
        // download settled above) — walk them too, as the old
        // drain's `fetch_script_grace` did.
        let cached_modules: Vec<String> = {
            let parser = self.parser.borrow();
            parser
                .async_queue()
                .pending()
                .iter()
                .chain(parser.defer_queue().scripts().iter())
                .filter(|q| q.is_module)
                .filter_map(|q| q.src.clone())
                .filter(|src| {
                    self.script_bytes
                        .get(src)
                        .is_some_and(|bytes| !bytes.is_empty())
                        && !landed.iter().any(|(s, _, _, _, _)| s == src)
                })
                .collect()
        };
        for src in cached_modules {
            let trusted = parked_meta
                .get(&src)
                .is_some_and(|meta| self.entry_trusted(meta));
            self.walk_module_graph(&src.clone(), &src, trusted).await;
        }
        // Async scripts whose bytes are here (landed in the
        // window, cached from the parse, or `data:`) execute
        // now, in arrival order: landed srcs by elapsed time,
        // already-cached srcs first (they arrived during the
        // parse). A failed async script is settled above and
        // does not execute; one still in flight is handed late
        // below, not marked ready.
        if self.hooks.is_some() {
            let mut ready_srcs: Vec<(Duration, String)> = landed
                .iter()
                .filter(|(src, _, _, _, _)| async_srcs.contains(src))
                .map(|(src, _, _, elapsed, _)| (*elapsed, src.clone()))
                .collect();
            for queued in &async_pending {
                if let Some(src) = &queued.src
                    && !still_in_flight.contains(src)
                    && self
                        .script_bytes
                        .get(src)
                        .is_some_and(|bytes| !bytes.is_empty())
                    && !ready_srcs.iter().any(|(_, s)| s == src)
                {
                    ready_srcs.push((Duration::ZERO, src.clone()));
                }
            }
            ready_srcs.sort_by_key(|(elapsed, _)| *elapsed);
            for (_, src) in ready_srcs {
                if let Some(hooks) = self.hooks.as_mut() {
                    let ready = self
                        .parser
                        .borrow_mut()
                        .async_queue_mut()
                        .mark_ready_by_src(&src);
                    if !ready.is_empty() {
                        hooks
                            .async_ready(&self.parser, ready, &self.script_bytes)
                            .await;
                    }
                }
            }
        }
        // Whatever async script is still pending and unsettled
        // (in flight past the grace window, or never parked)
        // is handed to the document for post-commit arrival
        // execution — never dropped. A settled failure (empty
        // miss recorded) and an executed script (no longer
        // pending in the queue) are excluded; an inline async
        // script has no fetch to arrive and stays as before.
        let executed: HashSet<pluto_html::NodeId> = {
            let parser = self.parser.borrow();
            let still_pending: HashSet<pluto_html::NodeId> = parser
                .async_queue()
                .pending()
                .iter()
                .map(|q| q.script)
                .collect();
            async_pending
                .iter()
                .map(|q| q.script)
                .filter(|node| !still_pending.contains(node))
                .collect()
        };
        for queued in &async_pending {
            let Some(src) = &queued.src else {
                continue;
            };
            if executed.contains(&queued.script) {
                continue;
            }
            if self.script_bytes.get(src).is_some_and(|b| b.is_empty())
                && !still_in_flight.contains(src)
            {
                // Settled failure (or CSP-refused `data:`): the
                // reason was logged; not retried late.
                continue;
            }
            if self
                .script_bytes
                .get(src)
                .is_some_and(|b| !b.is_empty())
            {
                // Bytes landed but no hooks executed it (a load
                // without JS attached): held, not late.
                continue;
            }
            let meta = parked_meta.get(src).cloned().unwrap_or_default();
            self.late_async_scripts.push(PendingAsyncScript {
                node: queued.script,
                src: src.clone(),
                is_module: queued.is_module,
                // `integrity` / `nonce` are re-read from the
                // element in `finish_document` (the parked
                // metadata is the same element's, kept here as
                // the fallback shape).
                integrity: meta.integrity,
                nonce: meta.nonce,
                trusted: meta.trusted,
            });
        }
    }

    /// Download a script's bytes and hold them (never execute).
    /// Deduped by `src`: a classic script's `ResourceDiscovered`
    /// and its `ScriptPaused` both ask, but only the first
    /// downloads. Returns the entry's final URL after redirects
    /// (`Some`) when usable bytes landed, `None` when the fetch
    /// failed / was not a 2xx (the empty miss is recorded in
    /// `script_bytes`, as before). Script fetches are NOT
    /// render-blocking — the scheduler's own timeouts bound them,
    /// so no deadline applies here; the caller (`fetch_script_grace`)
    /// bounds the wait instead. This is the download half of the
    /// old `fetch_script` (Fix 1, record 147): the module import
    /// graph walk moved out, so the grace can bound the download
    /// without cutting a parallel graph walk short halfway.
    async fn fetch_script_download(
        &mut self,
        src: &str,
        priority: Priority,
        meta: FetchMeta,
    ) -> Option<String> {
        if self.script_bytes.contains_key(src) {
            // Already downloaded (e.g. the preload fetch landed
            // first): no re-download. The entry URL is the
            // requested one — there was no redirect to learn
            // about, or it was already followed by the first
            // fetch and the bytes are keyed under `src` either
            // way.
            return Some(src.to_string());
        }
        // Round 1 (site-compat): a `data:` script carries its
        // source in the URL — decode it inline, no network fetch
        // (the broker is HTTP(S)-only). Facebook's login page
        // boots entirely from `data:text/javascript;base64,…`
        // stubs (`requireLazy`, the deferred-scripts loader);
        // before this fix every one was skipped as a "failed"
        // fetch (empty bytes under a `src`) and no Facebook JS
        // ran at all. A malformed `data:` URL records the same
        // empty miss as a failed fetch. Record 124 (M10 Rec 2)
        // closes the known gap noted here: unlike a network fetch
        // this path ran no CSP fetch gate — now the load's
        // `script-src` is consulted first (a `data:` script is
        // allowed only when the source list says so, e.g.
        // `script-src data:`), and a refused one records the
        // empty miss of a failed fetch plus the violation on the
        // host (console drain / event / report endpoint).
        if src.trim_start().starts_with("data:") {
            let origin = Origin::from_url(&self.base_url);
            if let Some(violation) = self.csp.check_violation(
                "script-src",
                src,
                &origin,
                &self.base_url,
                meta.element(),
            ) {
                if let Some(hooks) = self.hooks.as_mut() {
                    hooks.record_csp_violation(violation);
                }
                self.script_bytes.insert(src.to_string(), Vec::new());
                return None;
            }
            match crate::renderer::decode_data_url(src) {
                Some(bytes) => {
                    self.script_bytes.insert(src.to_string(), bytes);
                    return Some(src.to_string());
                }
                None => {
                    eprintln!("[pluto] malformed data: script ({src})");
                    self.script_bytes.insert(src.to_string(), Vec::new());
                    return None;
                }
            }
        }
        // Record 157: the network half is the shared
        // `download_script_bytes` (the drain settles parked
        // scripts concurrently through it, and the tab thread
        // fetches late async scripts through it after commit).
        // The log lines and the empty-miss recording are this
        // caller's, unchanged: compat round 1 (JS gaps, gap 3 —
        // Apple) — an HTTP error is not a script. A 404's error
        // body (`not found`, 9 bytes) used to be stored as the
        // script source and executed, so the console filled with
        // `SyntaxError: expecting ';'`. Per the fetch spec only a
        // 2xx response is a usable script: anything else records
        // the same empty miss as a failed fetch, and a module
        // entry that errored never has its import graph walked.
        match download_script_bytes(
            &self.fetch,
            src,
            priority,
            meta,
            &self.base_url,
            self.tab_id,
            self.epoch,
            self.cancel.clone(),
        )
        .await
        {
            Ok((final_url, bytes)) => {
                self.script_bytes.insert(src.to_string(), bytes);
                Some(final_url)
            }
            Err(ScriptDownloadError::Http(status)) => {
                eprintln!("[pluto] script fetch HTTP {status} ({src})");
                self.script_bytes.insert(src.to_string(), Vec::new());
                None
            }
            Err(ScriptDownloadError::Failed(message)) => {
                eprintln!("[pluto] script fetch failed ({src}): {message}");
                // Record the miss so a re-feed after an encoding
                // restart does not retry a failing URL forever.
                self.script_bytes.insert(src.to_string(), Vec::new());
                None
            }
        }
    }

    /// Walk a module entry's import graph from bytes already in
    /// `script_bytes` (Fix 1, record 147 — the graph half of the
    /// old `fetch_script`). `entry_url` is the entry's final URL
    /// after redirects; `src` is the `script_bytes` key the bytes
    /// were stored under (usually the same). No-op for an empty /
    /// missing entry — a module entry that errored never has its
    /// import graph walked, as before.
    async fn walk_module_graph(&mut self, entry_url: &str, src: &str, trusted: bool) {
        let Some(bytes) = self.script_bytes.get(src) else {
            return;
        };
        if bytes.is_empty() {
            return;
        }
        let source = String::from_utf8_lossy(bytes).into_owned();
        self.fetch_module_graph(entry_url, &source, trusted).await;
    }

    /// Pre-fetch a module's import graph into the shared module
    /// sources (Stage 12 Rec 1). `entry_url` / `entry_source` are
    /// the already-fetched entry module (absolute URL). Worklist,
    /// iterative like `fetch_stylesheet`'s `@import` walk:
    /// specifiers resolve against the importing module's URL, bare
    /// specifiers are skipped (no import maps in M4 — the loader
    /// rejects them at link time), and every fetched source is
    /// scanned for its own imports. A failed import fetch is
    /// logged and skipped — the importing module rejects at link
    /// time with a loader-miss error. No-op when no module store
    /// is attached (no JS on this load).
    /// Record 174: (re)read `<script type="importmap">`
    /// elements from the DOM so far and merge them into the
    /// shared module store. Called before every module-graph
    /// walk: an import map in the head is parsed before any
    /// module that uses it (spec requires maps before module
    /// loads), and merging is idempotent, so re-scanning is
    /// safe. A malformed map is logged and skipped.
    fn refresh_import_map(&self) {
        let Some(store) = self.sinks.module_sources.clone() else {
            return;
        };
        if !self.sinks.scripting {
            return;
        }
        let texts: Vec<String> = {
            let parser = self.parser.borrow();
            let dom = parser.shared_dom();
            let dom = dom.lock().unwrap();
            dom.all_node_ids()
                .into_iter()
                .filter(|&node| {
                    dom.tag(node) == Some("script")
                        && dom.attr(node, "type").is_some_and(|t| {
                            pluto_html::scripts::classify_script_type(Some(t))
                                == pluto_html::scripts::ScriptTypeKind::ImportMap
                        })
                })
                .map(|node| script_text(&dom, node))
                .collect()
        };
        for text in texts {
            match pluto_js::ImportMap::parse(&text, &self.base_url) {
                Ok(map) => store.add_import_map(map),
                Err(e) => eprintln!("[pluto] import map ignored: {e}"),
            }
        }
    }

    async fn fetch_module_graph(
        &mut self,
        entry_url: &str,
        entry_source: &str,
        trusted: bool,
    ) {
        let Some(store) = self.sinks.module_sources.clone() else {
            return;
        };
        self.refresh_import_map();
        // Record 157: the walk itself is the shared
        // `fetch_module_graph_into`, so a late async module
        // fetched after commit gets its graph walked the same
        // way (one walk, never a second implementation).
        fetch_module_graph_into(
            &self.fetch,
            &store,
            &mut self.module_attempted,
            entry_url,
            entry_source,
            &self.base_url,
            self.tab_id,
            self.epoch,
            self.cancel.clone(),
            trusted,
        )
        .await;
    }

    /// Pre-fetch the import graphs of deferred/async INLINE
    /// modules before the document finishes (compat round 1, JS
    /// gaps): only external modules went through `fetch_script_grace`'s
    /// graph walk, so an inline module with an import failed at
    /// link time with "not pre-fetched" — its imports were never
    /// fetched at all. Called after the last chunk is fed and
    /// before `finish_document` (the defer drain executes them).
    /// The entry itself is evaluated directly by the realm, not
    /// via the loader; it is still recorded under the document
    /// URL in the store (like an external entry), which only
    /// matters if a page ever imported its own document URL as
    /// a module — not a real case.
    async fn prefetch_inline_module_graphs(&mut self) {
        // Record 171 (no-JS mode): no module graph is fetched
        // for scripts that will never run.
        if !self.sinks.scripting {
            return;
        }
        let mut sources: Vec<(String, bool)> = Vec::new();
        {
            let parser = self.parser.borrow();
            let dom = parser.shared_dom();
            let dom = dom.lock().unwrap();
            for &node in parser
                .defer_scripts()
                .iter()
                .chain(parser.async_scripts().iter())
            {
                let Some(element) = dom.get(node) else {
                    continue;
                };
                if element
                    .attr("src")
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    continue;
                }
                let is_module = element.attr("type").is_some_and(|t| {
                    pluto_html::scripts::classify_script_type(Some(t))
                        == pluto_html::scripts::ScriptTypeKind::Module
                });
                if is_module {
                    let source = script_text(&dom, node);
                    // CSP strict-dynamic record: a nonce/hash-
                    // trusted inline module's imports inherit
                    // trust, like an external entry's.
                    let trusted = pluto_net::csp::script_element_trusted(
                        &self.csp,
                        element.attr("nonce"),
                        None,
                        Some(source.as_bytes()),
                    );
                    sources.push((source, trusted));
                }
            }
        }
        let base_url = self.base_url.clone();
        for (source, trusted) in sources {
            self.fetch_module_graph(&base_url, &source, trusted).await;
        }
    }

    /// Decide an encoding restart. Only a UTF-8 label restarts, and
    /// only once: the re-feed fires the indicator again, and a second
    /// restart would loop. A non-UTF-8 label is logged once and the
    /// parse continues lossy UTF-8 (documented follow-up: honouring
    /// it needs an encoding crate).
    fn maybe_restart(&mut self, label: &str) -> bool {
        let normalised = label.trim().to_ascii_lowercase();
        if normalised == "utf-8" || normalised == "utf8" {
            if !self.restarted {
                self.restarted = true;
                eprintln!("[pluto] encoding indicator ({label}): restarting parse from buffered prefix");
                return true;
            }
            return false;
        }
        if !self.encoding_logged {
            self.encoding_logged = true;
            eprintln!(
                "[pluto] encoding indicator ({label}): non-UTF-8 unsupported, continuing lossy UTF-8 (follow-up: encoding crate)"
            );
        }
        false
    }

    /// End of input: finish the parse and assemble the [`Document`]
    /// — merged sheet from the finished DOM's style sources in
    /// document order (imports expanded from the fetch cache), plus
    /// the held scripts matched to their nodes.
    fn finish_document(self) -> Document {
        let parser = std::mem::replace(
            &mut *self.parser.borrow_mut(),
            Parser::with_document_url(&self.base_url),
        );
        let parsed = parser.finish();
        let dom = parsed.output.dom;
        // Stage 15 (M7 Phase 1, Rec 11): inline `<style>` blocks
        // are gated by the document's CSP (`style-src-elem` →
        // `style-src` → `default-src`) at collection time — a
        // blocked block never reaches the merged sheet. The
        // policies are the load's own (built from the document
        // response's headers at the load site), so the gate holds
        // in both fetch modes.
        let origin = self.document_origin.as_deref().map(|o| if o=="null" { Origin::opaque() } else { Origin::from_url(o) }).unwrap_or_else(|| Origin::from_url(&self.base_url));
        let sources = collect_style_sources(&dom, Some((&self.csp, &origin)));
        // Record 106: external stylesheet hrefs resolve against
        // the effective base (the `<base>` URL), not the document
        // URL — the fetch cache is keyed by the resolved URL the
        // streaming discoveries used, so resolving here against
        // anything else would miss the cache and drop the sheet.
        let fallback = self.resolution_base_url.as_deref().unwrap_or(&self.base_url);
        let effective_base_url = pluto_html::effective_base_url(&dom, fallback);
        let sheet = merge_sources(&sources, &self.sheet_cache, &effective_base_url);
        // Site-compat round + Record 154: sheets the load
        // rendered without — timed out at the render-blocking
        // deadline OR failed outright — are pending: the tab
        // thread re-fetches each once after commit and applies
        // it late. Document order first (the `<link>` sources),
        // then any `@import` targets in discovery order; a URL
        // already in the cache (landed via another path) is not
        // pending, and no URL is listed twice.
        let mut pending_stylesheets: Vec<String> = Vec::new();
        for source in &sources {
            if let StyleSource::External { href, .. } = source {
                let resolved = resolve_url(&effective_base_url, href);
                if self.sheet_retry.contains(&resolved)
                    && !self.sheet_cache.contains_key(&resolved)
                    && !pending_stylesheets.contains(&resolved)
                {
                    pending_stylesheets.push(resolved);
                }
            }
        }
        for url in &self.sheet_retry {
            if !self.sheet_cache.contains_key(url)
                && !pending_stylesheets.contains(url)
            {
                pending_stylesheets.push(url.clone());
            }
        }
        let failed_stylesheets: Vec<String> = pending_stylesheets
            .iter()
            .filter(|url| self.sheet_failed.contains(url))
            .cloned()
            .collect();
        let held_scripts = held_scripts(
            &dom,
            &effective_base_url,
            &parsed.defer_scripts,
            &parsed.async_scripts,
            &self.paused_scripts,
            &self.script_bytes,
        );
        // Record 157: async scripts still in flight at end of
        // parse ride the document to the tab thread, which
        // fetches and executes each on arrival after commit.
        // The element's `integrity` (and, CSP strict-dynamic
        // record, its `nonce`) is read here so the late fetch
        // carries the same gates as the detached one.
        let mut pending_async_scripts = self.late_async_scripts;
        for script in &mut pending_async_scripts {
            script.integrity = dom
                .get(script.node)
                .and_then(|element| element.attr("integrity"))
                .map(str::to_string);
            script.nonce = dom
                .get(script.node)
                .and_then(|element| element.attr("nonce"))
                .map(str::to_string);
        }
        Document {
            dom,
            sheet,
            base_url: self.base_url,
            resolution_base_url: self.resolution_base_url,
            effective_base_url,
            defer_scripts: parsed.defer_scripts,
            async_scripts: parsed.async_scripts,
            held_scripts,
            style_sources: sources,
            sheet_cache: self.sheet_cache,
            pending_stylesheets,
            failed_stylesheets,
            pending_async_scripts,
        }
    }
}

/// The result of one late stylesheet fetch (Record 154): the
/// fetched texts by resolved URL, plus every failure with its
/// reason — the root sheet's and each `@import` target's. Before
/// this record the failures were discarded (`continue` on error),
/// so a sheet that failed its late retry vanished with at most a
/// bare "late stylesheet failed" and no why.
pub(crate) struct LateSheetFetch {
    /// Fetched sheet texts by resolved URL (root + imports).
    pub sheets: HashMap<String, String>,
    /// `(url, reason)` for every fetch that failed: network
    /// error, HTTP error status, or the `@import` depth cap.
    pub failures: Vec<(String, String)>,
}

/// Fetch one stylesheet plus its `@import` chain WITHOUT the
/// render-blocking deadline (site-compat round: the late path for a
/// sheet that timed out during the load — Record 154: or failed
/// outright — called by the tab thread after commit). Bounded by
/// the scheduler's own total timeout (20 s for stylesheets)
/// instead — a sheet that never arrives still ends in an error,
/// never a hang. Same gates as the load path (CSP / referrer /
/// HTTPS-only / caps, via `subresource_request` + the shared
/// loader) — one fetch path, never a second. Usually a cache hit
/// or a dedup waiter: the preload task's copy of the same URL is
/// still in flight or just completed when this runs.
pub(crate) async fn fetch_sheet_with_imports(
    fetch: &crate::broker::FetchSource,
    url: &str,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
    cancel: CancellationToken,
) -> LateSheetFetch {
    let mut out = HashMap::new();
    let mut failures: Vec<(String, String)> = Vec::new();
    let mut attempted = HashSet::new();
    let mut stack = vec![(url.to_string(), 0usize)];
    while let Some((url, depth)) = stack.pop() {
        if depth > MAX_IMPORT_DEPTH {
            failures.push((
                url,
                format!("@import depth cap ({MAX_IMPORT_DEPTH}) exceeded"),
            ));
            continue;
        }
        if !attempted.insert(url.clone()) {
            continue;
        }
        let request = subresource_request(
            &url,
            Destination::Stylesheet,
            Priority::High,
            base_url,
            false,
            // Late retry carries no element nonce (pending
            // sheets are URLs only) — a nonce-only style-src
            // sheet that timed out at load can still be refused
            // here; the preload fetch that carried the nonce
            // usually landed it in cache first. Known gap, CSP
            // strict-dynamic record.
            FetchMeta::default(),
            tab_id,
            epoch,
        );
        let response = match fetch.fetch_with(request, cancel.clone()).await {
            Ok(response) => response,
            Err(e) => {
                failures.push((url, e.to_string()));
                continue;
            }
        };
        // Record 154: same rule as the load path — an HTTP error
        // body is not a stylesheet, and the status is the reason
        // the permanent-failure log names.
        if !response.status.is_success() {
            failures.push((url, format!("HTTP {}", response.status)));
            continue;
        }
        let text = response.text();
        let sheet = Stylesheet::parse(&text);
        for import in sheet.imports.iter().rev() {
            if import.url.trim_start().starts_with("data:") {
                continue;
            }
            stack.push((resolve_url(&url, &import.url), depth + 1));
        }
        out.insert(url, text);
    }
    LateSheetFetch {
        sheets: out,
        failures,
    }
}


/// Match held script bytes to their nodes: every paused classic
/// script plus the defer/async queues, in first-seen order. An
/// external script's bytes come from the fetch cache (empty when its
/// fetch failed); an inline script's bytes are its element text.
/// `src` is stored resolved against the document base, matching the
/// fetch cache's keys.
fn held_scripts(
    dom: &Dom,
    base_url: &str,
    defer: &[NodeId],
    async_scripts: &[NodeId],
    paused: &[NodeId],
    bytes_by_src: &HashMap<String, Vec<u8>>,
) -> Vec<HeldScript> {
    let mut seen: HashSet<NodeId> = HashSet::new();
    let mut out = Vec::new();
    for &node in paused.iter().chain(defer.iter()).chain(async_scripts.iter()) {
        if !seen.insert(node) {
            continue;
        }
        let src = dom
            .attr(node, "src")
            .filter(|s| !s.trim().is_empty())
            .map(|s| resolve_url(base_url, s));
        let bytes = match &src {
            Some(src) => bytes_by_src.get(src).cloned().unwrap_or_default(),
            None => script_text(dom, node).into_bytes(),
        };
        out.push(HeldScript {
            node,
            src,
            bytes,
        });
    }
    out
}

/// The text content of a `<script>` element (its inline source).
pub(crate) fn script_text(dom: &Dom, id: NodeId) -> String {
    let mut text = String::new();
    for &child in dom.children(id) {
        if let Some(t) = dom.text(child) {
            text.push_str(t);
        }
    }
    text
}

/// Parse HTML and collect its `<style>` rules into a [`Document`].
/// External `<link rel="stylesheet">` has no fetched CSS on this
/// path, so it contributes nothing to the merged sheet (same as the
/// old M1 behaviour). The base URL is empty: relative URLs resolve
/// against nothing. For a loaded page, use
/// [`parse_document_with_base`] or the streaming load path, which
/// fills external sheets from the fetch cache.
pub fn parse_document(html: &str) -> Document {
    parse_document_with_base(html, "")
}

/// Like [`parse_document`], with the base URL relative URLs resolve
/// against (the document's final URL after redirects). The
/// effective base is computed from the parsed DOM's first
/// `<base href>` (record 106).
pub fn parse_document_with_base(html: &str, base_url: &str) -> Document {
    let dom = pluto_html::parse(html);
    // No policies known on this path (see `collect_style_sources`):
    // inline `<style>` blocks are allowed, as before.
    let sources = collect_style_sources(&dom, None);
    let effective_base_url = pluto_html::effective_base_url(&dom, base_url);
    let sheet = merge_sources(&sources, &HashMap::new(), &effective_base_url);
    Document {
        dom,
        sheet,
        base_url: base_url.to_string(),
        resolution_base_url: None,
        effective_base_url,
        defer_scripts: Vec::new(),
        async_scripts: Vec::new(),
        held_scripts: Vec::new(),
        style_sources: sources,
        sheet_cache: HashMap::new(),
        pending_stylesheets: Vec::new(),
        failed_stylesheets: Vec::new(),
        pending_async_scripts: Vec::new(),
    }
}

/// Lay `doc` out at `viewport` (CSS px, logical — the page area of
/// the window) and build the display list, with dynamic pseudo-class
/// state (`:hover` / `:active` / `:focus`) for this pass. The canvas
/// background is painted over the whole viewport by the display list,
/// so a short page on a wide window is covered to the edge. A layout
/// failure renders as an error page at the same viewport instead of
/// an empty viewport. The returned [`LayoutTree`] is `!Send` (it owns
/// a `FontSystem`), so it never crosses an await: the renderer's
/// layout-actor thread owns it (see renderer.rs).
// The convenience entry point; the renderer drives layout through
// the layout-actor thread instead, so only tests call this.
#[allow(dead_code)]
pub fn layout_document_with_state(
    doc: &Document,
    viewport: (f32, f32),
    state: &ElementState,
) -> (Arc<DisplayList>, LayoutTree) {
    match LayoutTree::build_with_state(&doc.dom, &doc.sheet, viewport.0, viewport.1, state, Theme::Light) {
        Ok(tree) => (Arc::new(DisplayList::build(&tree)), tree),
        Err(e) => {
            let err_doc = parse_document(&error_document(
                "about:blank",
                &format!("layout failed: {e}"),
            ));
            let tree = LayoutTree::build_with_state(
                &err_doc.dom,
                &err_doc.sheet,
                viewport.0,
                viewport.1,
                state,
                Theme::Light,
            )
            .unwrap_or_default();
            (Arc::new(DisplayList::build(&tree)), tree)
        }
    }
}

/// Walk `id` and its ancestors for the nearest `<a href>`, and
/// resolve the href against the document's base URL. The click target
/// the worker's hit-test hands back is usually the link itself, but a
/// click on a child (an `<img>` or `<span>` inside the link) must
/// still navigate — hence the ancestor walk.
///
/// Namespace-aware (Stage 15, M7 Phase 1, Rec 1): an HTML `<a>`
/// links through `href` only; an SVG `<a>` links through `href`
/// (SVG2) or the legacy `xlink:href`. A same-spelled `<a>` in any
/// other namespace links through neither.
pub fn find_link_href(doc: &Document, mut id: NodeId) -> Option<String> {
    loop {
        if doc.dom.tag(id) == Some("a") {
            let href = match doc.dom.namespace(id) {
                Some(ns) if ns == pluto_html::NS_SVG => doc
                    .dom
                    .attr(id, "href")
                    .or_else(|| doc.dom.attr(id, "xlink:href")),
                _ => doc.dom.attr(id, "href"),
            };
            if let Some(href) = href
                && !href.trim().is_empty()
            {
                // Record 106: a click resolves against the
                // effective base (the `<base>` URL), not the
                // document URL.
                return Some(resolve_url(doc.effective_base_url(), href));
            }
            return None;
        }
        let parent = doc.dom.get(id).and_then(|n| n.parent)?;
        id = parent;
    }
}

/// The first `<meta http-equiv="refresh">` in the document, if
/// any: `(delay, url)` — the delay in whole milliseconds and the
/// URL to navigate to, resolved against the document's effective
/// base URL (record 106: the `<base>` URL when one is present,
/// else the document URL).
///
/// Parsing follows the WHATWG refresh algorithm: leading
/// whitespace, a number (digits and at most one `.`, seconds as a
/// float), then either end-of-input (reload the document URL) or
/// `;`, optional whitespace, `url` (ASCII case-insensitive),
/// optional whitespace, optional `=`, optional whitespace, and
/// the URL (optionally quoted with `'` or `"`). Anything else —
/// no digits, junk after the number, a `;` not followed by `url`
/// — is not a refresh. The first refresh meta in tree order wins;
/// the delay is capped at one day so an absurd value cannot park
/// a navigation forever.
pub fn find_meta_refresh(doc: &Document) -> Option<(u64, String)> {
    let root = doc.dom.root()?;
    let mut stack = vec![root];
    let mut meta: Option<NodeId> = None;
    while let Some(id) = stack.pop() {
        if doc.dom.tag(id) == Some("meta")
            && doc
                .dom
                .attr(id, "http-equiv")
                .is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
            && doc.dom.attr(id, "content").is_some()
        {
            meta = Some(id);
            break;
        }
        // Push children reversed so the pop order is tree order.
        for &child in doc.dom.children(id).iter().rev() {
            stack.push(child);
        }
    }
    let content = doc.dom.attr(meta?, "content")?;
    let (delay_ms, url) = parse_meta_refresh_content(content)?;
    let target = match url {
        Some(u) if !u.is_empty() => resolve_url(doc.effective_base_url(), &u),
        _ => doc.base_url().to_string(),
    };
    Some((delay_ms, target))
}

/// Parse a meta-refresh `content` value: `(delay_ms, url)` where
/// `url` is `None` for a bare delay (reload). `None` when the
/// value is not a refresh at all.
fn parse_meta_refresh_content(content: &str) -> Option<(u64, Option<String>)> {
    let bytes = content.as_bytes();
    let mut i = 0;
    let is_ws = |c: u8| matches!(c, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ');
    while i < bytes.len() && is_ws(bytes[i]) {
        i += 1;
    }
    // The delay: ASCII digits with at most one '.'; at least one
    // digit required.
    let num_start = i;
    let mut seen_dot = false;
    let mut seen_digit = false;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                seen_digit = true;
                i += 1;
            }
            b'.' if !seen_dot => {
                seen_dot = true;
                i += 1;
            }
            _ => break,
        }
    }
    if !seen_digit {
        return None;
    }
    let delay_secs: f64 = content[num_start..i].parse().ok()?;
    if !delay_secs.is_finite() || delay_secs < 0.0 {
        return None;
    }
    // Cap at one day: an absurd delay must not park a navigation
    // for longer than the tab can plausibly live.
    let delay_ms = (delay_secs * 1000.0).min(86_400_000.0) as u64;
    while i < bytes.len() && is_ws(bytes[i]) {
        i += 1;
    }
    if i >= bytes.len() {
        return Some((delay_ms, None));
    }
    if bytes[i] != b';' {
        return None;
    }
    i += 1;
    while i < bytes.len() && is_ws(bytes[i]) {
        i += 1;
    }
    // `url`, ASCII case-insensitive.
    if i + 3 > bytes.len() || !content[i..i + 3].eq_ignore_ascii_case("url") {
        return None;
    }
    i += 3;
    while i < bytes.len() && is_ws(bytes[i]) {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'=' {
        i += 1;
        while i < bytes.len() && is_ws(bytes[i]) {
            i += 1;
        }
    }
    if i >= bytes.len() {
        return Some((delay_ms, None));
    }
    let rest = &content[i..];
    let url = if rest.starts_with('"') || rest.starts_with('\'') {
        let quote = rest.as_bytes()[0];
        match rest[1..].find(quote as char) {
            Some(end) => rest[1..1 + end].to_string(),
            None => rest[1..].to_string(),
        }
    } else {
        rest.trim_end_matches(['\t', '\n', '\x0c', '\r', ' ']).to_string()
    };
    Some((delay_ms, Some(url)))
}

/// Collect the document's style sources in document order: inline
/// `<style>` text (with its `media` attribute, if any) and external
/// `<link rel="stylesheet">` (href + media). `data:` hrefs and links
/// without an href contribute nothing.
///
/// `csp` gates inline `<style>` blocks (Stage 15, M7 Phase 1,
/// Rec 11): `Some((policies, origin))` drops a block the document's
/// CSP forbids; `None` (no policies known — the `parse_document*`
/// paths) allows everything, preserving the old behaviour.
fn collect_style_sources(
    dom: &Dom,
    csp: Option<(&PolicySet, &Origin)>,
) -> Vec<StyleSource> {
    let mut sources = Vec::new();
    if let Some(root) = dom.root() {
        collect_style_sources_from(dom, root, csp, &mut sources);
    }
    sources
}

fn collect_style_sources_from(
    dom: &Dom,
    id: NodeId,
    csp: Option<(&PolicySet, &Origin)>,
    out: &mut Vec<StyleSource>,
) {
    if dom.tag(id) == Some("style") {
        let mut css = String::new();
        for &child in dom.children(id) {
            if let Some(text) = dom.text(child) {
                css.push_str(text);
                css.push('\n');
            }
        }
        // Stage 15 (M7 Phase 1, Rec 11): a CSP-blocked inline
        // `<style>` contributes nothing — it never reaches the
        // merged sheet. The nonce rides the element, the content
        // is the exact block bytes (tags excluded).
        if let Some((policies, origin)) = csp
            && !inline_style_allowed(
                policies,
                origin,
                dom.attr(id, "nonce"),
                css.as_bytes(),
            )
        {
            return;
        }
        let media = dom.attr(id, "media").map(str::to_string);
        out.push(StyleSource::Inline { css, media });
        return;
    }
    if dom.tag(id) == Some("link") {
        let rel = dom.attr(id, "rel").unwrap_or("");
        let is_stylesheet = rel
            .split_whitespace()
            .any(|r| r.eq_ignore_ascii_case("stylesheet"));
        if is_stylesheet
            && let Some(href) = dom.attr(id, "href")
            && !href.trim().is_empty()
            && !href.trim_start().starts_with("data:")
        {
            let media = dom.attr(id, "media").map(str::to_string);
            out.push(StyleSource::External {
                href: href.to_string(),
                media,
            });
        }
        // A <link> has no element children worth walking, but its
        // siblings do — fall through to the child walk below.
    }
    for &child in dom.children(id) {
        collect_style_sources_from(dom, child, csp, out);
    }
}

/// Merge style sources into one author stylesheet, in document order.
/// Each source's rules get a global `source_order` (0, 1, 2, … across
/// the merge, so document order holds across sheets — the layout
/// index offsets UA rules past nothing and author rules by this).
/// External sheets expand their `@import`s from `sheet_cache`
/// (fetched at load time, resolved against the importing sheet's URL,
/// inserted in place before the importing sheet's own rules, layer
/// preserved). An import with no cached text was never fetched
/// (failed, timed out, or over the depth cap) and is skipped.
/// A source's `media` condition wraps its rules (combined with any
/// `@media` on the rule itself), so layout evaluates it per viewport
/// instead of the loader deciding once.
fn merge_sources(
    sources: &[StyleSource],
    sheet_cache: &HashMap<String, String>,
    base_url: &str,
) -> Stylesheet {
    let mut merged = Stylesheet::default();
    let mut order = 0u32;
    for source in sources {
        match source {
            StyleSource::Inline { css, media } => {
                expand_sheet(
                    css,
                    media.as_deref(),
                    None,
                    None,
                    Some(base_url),
                    sheet_cache,
                    &mut merged,
                    &mut order,
                    0,
                );
            }
            StyleSource::External { href, media } => {
                // `href` is raw (as written in the document); the
                // fetch cache is keyed by resolved absolute URL.
                let resolved = resolve_url(base_url, href);
                if let Some(css) = sheet_cache.get(&resolved) {
                    let css = css.clone();
                    expand_sheet(
                        &css,
                        media.as_deref(),
                        None,
                        None,
                        Some(&resolved),
                        sheet_cache,
                        &mut merged,
                        &mut order,
                        0,
                    );
                }
                // No cached text: the sheet failed to load, timed out,
                // or this document never went through the load path
                // (parse_document) — the page renders without it.
            }
        }
    }
    // The merge pushes rules by hand, so the pseudo-class index
    // (Stage 8 Rec 9) is rebuilt here, not at parse time.
    merged.rebuild_pseudo_class_index();
    merged
}

/// Parse one sheet's CSS into `merged`, expanding its `@import`s from
/// the cache first (in place, before its own rules). `media` /
/// `layer` / `supports` are the conditions the sheet was imported
/// under (or the `<link>` / `<style>` media); they wrap every rule
/// the sheet contributes. `sheet_url` is what the sheet's own
/// relative `@import` URLs resolve against.
#[allow(clippy::too_many_arguments)]
fn expand_sheet(
    css: &str,
    media: Option<&str>,
    layer: Option<&str>,
    supports: Option<&str>,
    sheet_url: Option<&str>,
    sheet_cache: &HashMap<String, String>,
    merged: &mut Stylesheet,
    order: &mut u32,
    depth: usize,
) {
    let mut sheet = Stylesheet::parse(css);
    // Record 123: rewrite the sheet's relative `url()`s against
    // the sheet's own URL before its rules merge — an external
    // sheet's `url(images/bg.png)` resolves against the sheet
    // (`.../css/images/bg.png`), not the document base; an
    // inline sheet passes the document's effective base here, so
    // its urls keep resolving against it; an `@import`ed sheet
    // passes its own resolved URL on the recursive call below.
    // Fragment-only `#id` references are never rewritten (they
    // name same-document SVG paint servers / clip targets).
    if let Some(url) = sheet_url {
        let resolve = |u: &str| resolve_url(url, u);
        sheet.resolve_urls(&resolve);
    }
    if depth <= MAX_IMPORT_DEPTH {
        for import in &sheet.imports {
            if import.url.trim_start().starts_with("data:") {
                continue;
            }
            let base = sheet_url.unwrap_or("");
            let resolved = resolve_url(base, &import.url);
            if let Some(imported) = sheet_cache.get(&resolved) {
                let imported = imported.clone();
                expand_sheet(
                    &imported,
                    import.media.as_deref().or(media),
                    import.layer.as_deref().or(layer),
                    import.supports.as_deref().or(supports),
                    Some(&resolved),
                    sheet_cache,
                    merged,
                    order,
                    depth + 1,
                );
            }
            // Uncached import: never fetched — skipped, per merge_sources.
        }
    }
    for mut rule in sheet.rules {
        if let Some(condition) = combine_media(media, rule.media.take()) {
            rule.media = Some(condition);
        }
        if rule.layer.is_none() {
            rule.layer = layer.map(str::to_string);
        }
        if rule.supports.is_none() {
            rule.supports = supports.map(str::to_string);
        }
        rule.source_order = *order;
        *order += 1;
        merged.rules.push(rule);
    }
    for layer_name in sheet.layers {
        if !merged.layers.contains(&layer_name) {
            merged.layers.push(layer_name);
        }
    }
    merged.font_faces.extend(sheet.font_faces);
    merged.keyframes.extend(sheet.keyframes);
    merged.errors.extend(sheet.errors);
}

/// Combine an outer media condition (from `<link media>` / `<style
/// media>` / `@import`) with a rule's own `@media`: both must hold.
/// Empty conditions are no condition at all (`media=""` means "all").
fn combine_media(outer: Option<&str>, inner: Option<MediaCondition>) -> Option<MediaCondition> {
    let outer = outer.map(str::trim).filter(|s| !s.is_empty());
    match outer {
        None => inner,
        Some(outer) => {
            let outer = MediaCondition::parse(outer);
            match inner {
                None => Some(outer),
                Some(inner) => Some(MediaCondition::And(vec![outer, inner])),
            }
        }
    }
}

/// The sad-tab crash page (Stage 13 Rec 12c), rendered through
/// the same pipeline as a real page. Reached only via the
/// internal `about:crashed` URL the shell navigates a crashed
/// tab to — never fetched, never in history, never user-typed.
/// It has no links: the only way out is the shell's Reload.
pub fn crash_document() -> String {
    r#"<!doctype html>
<html>
<head>
    <title>Pluto: renderer crashed</title>
    <style type="text/css">
    body {
        background-color: #ffffff;
        margin: 0;
        padding: 2em;
    }
    h1 {
        font-size: 24px;
    }
    p {
        font-size: 16px;
    }
    </style>
</head>
<body>
    <h1>Aw, snap! The renderer crashed.</h1>
    <p>This page stopped responding. Press Reload to try again.</p>
</body>
</html>"#
        .to_string()
}

/// A small error page, rendered through the same pipeline as a real one.
///
/// Site-compat Round 3: the heading holds the failed URL, which can
/// be ~1KB of unbroken characters (a search URL). `overflow-wrap`
/// (compat round 2) breaks it across lines inside the page — without
/// it the URL prints as one line running off the right edge.
/// `/* */` comments are fine inside this `<style>` block — the
/// CSS parser strips them in preprocessing (CSS Syntax §3.3;
/// fixed in the comment-parser round after Round 3 found they
/// folded into the following declaration's property name).
pub fn error_document(url: &str, err: &str) -> String {
    format!(
        r#"<!doctype html>
<html>
<head>
    <title>Pluto: could not load page</title>
    <style type="text/css">
    body {{
        background-color: #ffffff;
        margin: 0;
        padding: 2em;
    }}
    h1 {{
        font-size: 24px;
        overflow-wrap: break-word;
    }}
    p {{
        font-size: 16px;
    }}
    </style>
</head>
<body>
    <h1>Could not load {url}</h1>
    <p>{err}</p>
    <p><a href="https://example.com">Go to example.com</a></p>
</body>
</html>"#,
        url = escape_html(url),
        err = escape_html(err),
    )
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    // Test-only: the top-level import was removed by `cargo clippy --fix`
    // (unused in lib code) but the tests below need it.
    use pluto_net::ResourceLoader;
    use pluto_paint::DisplayItem;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const EXAMPLE_COM: &str = r#"<!doctype html>
<html>
<head>
    <title>Example Domain</title>
    <meta charset="utf-8" />
    <style type="text/css">
    body {
        background-color: #f0f0f2;
        margin: 0;
        padding: 0;
    }
    div {
        width: 600px;
        margin: 5em auto;
        padding: 2em;
        background-color: #fdfdff;
    }
    a:link, a:visited {
        color: #38488f;
    }
    </style>
</head>
<body>
<div>
    <h1>Example Domain</h1>
    <p>This domain is for use in illustrative examples in documents. You may use this
    domain in literature without prior coordination or asking for permission.</p>
    <p><a href="https://www.iana.org/domains/example">More information...</a></p>
</div>
</body>
</html>"#;

    /// Parse HTML and lay it out at `viewport` (test helper — the
    /// production path lays out on the layout-actor thread in
    /// renderer.rs, not here).
    fn display_list_for(html: &str, viewport: (f32, f32)) -> (Arc<DisplayList>, Document) {
        let doc = parse_document(html);
        let display = layout_for(&doc, viewport);
        (display, doc)
    }

    fn layout_for(doc: &Document, viewport: (f32, f32)) -> Arc<DisplayList> {
        layout_document_with_state(doc, viewport, &ElementState::default()).0
    }

    #[test]
    fn normalize_url_cases() {
        assert_eq!(
            normalize_url("example.com").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_url("https://example.com").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_url("http://localhost:8080/").unwrap(),
            "http://localhost:8080/"
        );
        assert_eq!(
            normalize_url("  example.com  ").unwrap(),
            "https://example.com"
        );
        assert_eq!(normalize_url("").unwrap(), DEFAULT_URL);
        // A bare `host:port` is a host, not a scheme.
        assert_eq!(
            normalize_url("localhost:8080").unwrap(),
            "https://localhost:8080"
        );
        assert_eq!(
            normalize_url("example.com:8080/path").unwrap(),
            "https://example.com:8080/path"
        );
        // The internal blank page is allowed.
        assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
        assert_eq!(normalize_url("ABOUT:BLANK").unwrap(), "about:blank");
    }

    #[test]
    fn search_provider_urls() {
        assert_eq!(
            SearchProvider::DuckDuckGo.search_url("rust browser"),
            "https://duckduckgo.com/?q=rust+browser"
        );
        assert_eq!(
            SearchProvider::Google.search_url("  hello world  "),
            "https://www.google.com/search?q=hello+world"
        );
        assert_eq!(
            SearchProvider::Bing.search_url("a&b=c"),
            "https://www.bing.com/search?q=a%26b%3Dc"
        );
        assert_eq!(
            SearchProvider::Brave.search_url("rust"),
            "https://search.brave.com/search?q=rust"
        );
        // Keys round-trip.
        for provider in SearchProvider::all() {
            assert_eq!(SearchProvider::from_key(provider.key()), Some(provider));
        }
        assert_eq!(SearchProvider::from_key("nope"), None);
    }

    #[test]
    fn is_search_query_cases() {
        assert!(is_search_query("rust browser"));
        assert!(is_search_query("rust"));
        assert!(is_search_query("  how do i  "));
        assert!(!is_search_query("example.com"));
        assert!(!is_search_query("localhost"));
        assert!(!is_search_query("localhost:8080"));
        assert!(!is_search_query("example.com:8080/path"));
        assert!(!is_search_query("https://example.com"));
        assert!(!is_search_query("about:blank"));
        assert!(!is_search_query(""));
        assert!(!is_search_query("   "));
    }

    /// Stage 9 Rec 7 (T11): every non-http(s) scheme is rejected —
    /// `javascript:`, `data:`, `file:`, `ftp:`, and anything else —
    /// whatever the case, and whether or not it carries `://`.
    #[test]
    fn normalize_url_rejects_other_schemes() {
        for input in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "DATA:text/html,<h1>hi</h1>",
            "file:///etc/passwd",
            "FILE:///etc/passwd",
            "ftp://example.com/file.txt",
            "mailto:someone@example.com",
            "blob:https://example.com/1234",
            "view-source:https://example.com/",
            "about:config",
            "chrome://settings",
        ] {
            assert!(
                normalize_url(input).is_err(),
                "{input} must be rejected, got {:?}",
                normalize_url(input)
            );
        }
    }

    #[test]
    fn build_display_list_example_com() {
        let (list, _doc) = display_list_for(EXAMPLE_COM, (1024.0, 768.0));
        assert!(!list.is_empty());
        // Canvas background first, then the div fill, then glyph runs.
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect {
                width: 1024.0,
                height: 768.0,
                ..
            }
        ));
        assert!(list.0.iter().any(|i| matches!(
            i,
            DisplayItem::Glyphs { glyphs, .. } if !glyphs.is_empty()
        )));
    }

    /// The live example.com page as served 2026-11-23 (577 bytes):
    /// the paragraph wraps at the viewport width (its `max-width`
    /// is beyond M1, so the body is full-width). Regression for the
    /// resize fix: the canvas must cover the viewport at any size,
    /// and the text must rewrap when the viewport narrows.
    const NEW_EXAMPLE_COM: &str = "<!doctype html><html lang=en><head><meta charset=utf-8><link rel=icon href=data:,><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>Example Domain</title><style>html{color-scheme:light dark;background:light-dark(#eee,#222)}body{font:16px/1.6 system-ui,sans-serif;max-width:26em;margin:auto;padding:25vh 2em 2em;text-align:center}</style></head><body><p>This domain is for use in documentation examples without needing permission. This is not a service; avoid relying on it for testing and monitoring purposes.</p><script src=/s.js></script></body></html>";

    /// Number of text lines in a display list, counted as distinct
    /// glyph Y values. Glyphs on one line share a Y; a rewrap adds a
    /// line, so this is the direct measure of "wraps into more lines".
    fn line_count(list: &DisplayList) -> usize {
        let mut ys: Vec<f32> = list
            .0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Glyphs { glyphs, .. } => Some(glyphs.iter().map(|g| g.y)),
                _ => None,
            })
            .flatten()
            .collect();
        ys.sort_by(|a, b| a.total_cmp(b));
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        ys.len()
    }

    #[test]
    fn display_list_reflows_with_viewport_width() {
        let (wide, _doc) = display_list_for(NEW_EXAMPLE_COM, (1024.0, 768.0));
        let (narrow, _doc) = display_list_for(NEW_EXAMPLE_COM, (400.0, 768.0));
        // The canvas covers each viewport exactly — no 1024px seam
        // on a wide window, no shortfall on a narrow one.
        for (list, w) in [(&wide, 1024.0), (&narrow, 400.0)] {
            assert!(matches!(
                list.0[0],
                DisplayItem::FillRect {
                    width,
                    height: 768.0,
                    ..
                } if width == w
            ));
        }
        // NOTE (2026-11-24): this test used to assert
        // `glyph_total(&narrow) < glyph_total(&wide)` and a 150..=160
        // range for the wide total. Both assumed the sandbox font's
        // wrap points and failed on the CI runner (ubuntu-24.04) while
        // passing in the sandbox: the runner shapes with a different
        // system font, so the text wraps at different points.
        // Reproduced in-sandbox by shaping with DejaVu Sans only
        // (FONTCONFIG_FILE pointing at a DejaVu-only config): wide and
        // narrow both wrap into 4 lines and the totals are equal
        // (153 == 153), so the strict `<` fails — and the old
        // max-glyph-Y assertion would fail too, since equal line
        // counts put the lowest glyph at the same height.
        // What is actually invariant across fonts: the glyph total is
        // (non-space glyphs, constant across wraps for a fixed font)
        // + (surviving spaces), and each line break consumes the
        // space at the break — so the narrow layout, which wraps into
        // at least as many lines as the wide one (a narrower box can
        // never fit more words per line), has at most as many glyphs,
        // with equality when both viewports wrap into the same number
        // of lines. So the font-independent statements are `<=` on
        // totals and `>=` on line counts, not the strict versions.
        let glyph_total = |list: &DisplayList| {
            list.0.iter().fold(0, |acc, item| match item {
                DisplayItem::Glyphs { glyphs, .. } => acc + glyphs.len(),
                _ => acc,
            })
        };
        let wide_total = glyph_total(&wide);
        let narrow_total = glyph_total(&narrow);
        assert!(wide_total > 0, "wide layout shaped no glyphs");
        assert!(narrow_total > 0, "narrow layout shaped no glyphs");
        assert!(
            narrow_total <= wide_total,
            "narrow layout ({narrow_total} glyphs) must not gain glyphs over wide ({wide_total})"
        );
        assert!(
            line_count(&narrow) >= line_count(&wide),
            "narrow layout must wrap into at least as many lines as wide"
        );
    }

    #[test]
    fn layout_at_same_viewport_is_deterministic() {
        // Re-laying out at the same size must produce the identical
        // display list — so the shell's skip-if-unchanged is safe,
        // and a redundant re-layout would be invisible anyway.
        let doc = parse_document(NEW_EXAMPLE_COM);
        let first = layout_for(&doc, (1024.0, 768.0));
        let second = layout_for(&doc, (1024.0, 768.0));
        assert_eq!(first.0.len(), second.0.len());
        for (a, b) in first.0.iter().zip(second.0.iter()) {
            match (a, b) {
                (
                    DisplayItem::FillRect {
                        x: ax,
                        y: ay,
                        width: aw,
                        height: ah,
                        color: ac,
                    },
                    DisplayItem::FillRect {
                        x: bx,
                        y: by,
                        width: bw,
                        height: bh,
                        color: bc,
                    },
                ) => {
                    assert_eq!((*ax, *ay, *aw, *ah, *ac), (*bx, *by, *bw, *bh, *bc));
                }
                (
                    DisplayItem::Glyphs {
                        color: ac,
                        glyphs: ag,
                    },
                    DisplayItem::Glyphs {
                        color: bc,
                        glyphs: bg,
                    },
                ) => {
                    assert_eq!(ac, bc);
                    assert_eq!(ag.len(), bg.len());
                    for (g, h) in ag.iter().zip(bg.iter()) {
                        assert_eq!((g.x, g.y), (h.x, h.y));
                        assert_eq!(g.key, h.key);
                    }
                }
                _ => panic!("display list items differ between identical layouts"),
            }
        }
    }

    #[test]
    fn error_document_escapes() {
        let doc = error_document("https://x/?a=1&b=2", "oops <b>bold</b>");
        assert!(doc.contains("https://x/?a=1&amp;b=2"));
        assert!(doc.contains("oops &lt;b&gt;bold&lt;/b&gt;"));
        assert!(!doc.contains("<b>bold</b>"));
        // And the escaped doc still builds a display list.
        assert!(!display_list_for(&doc, (1024.0, 768.0)).0.is_empty());
    }

    #[test]
    fn error_document_wraps_long_url() {
        // Site-compat Round 3: a ~1KB search URL used to print as
        // one unwrapped line running off the right edge. The h1
        // wraps it, so every glyph stays inside the viewport and
        // the heading spans several lines instead of one.
        let mut url =
            String::from("https://www.google.com/search?q=pluto+browser");
        while url.len() < 1000 {
            url.push_str("+compatibility");
        }
        assert!(url.len() >= 1000, "test URL is ~1KB: {}", url.len());
        let doc = error_document(&url, "connection refused");
        assert!(
            doc.contains("overflow-wrap"),
            "error page carries a wrap rule"
        );
        let (list, _) = display_list_for(&doc, (800.0, 600.0));
        let mut glyphs: Vec<&pluto_paint::PaintGlyph> = Vec::new();
        for item in list.0.iter() {
            if let DisplayItem::Glyphs { glyphs: gs, .. } = item {
                glyphs.extend(gs.iter());
            }
        }
        assert!(!glyphs.is_empty(), "error page paints text");
        // No glyph starts past the text area's right edge (the
        // body has 2em padding, so the text ends near x=768).
        let max_x = glyphs.iter().map(|g| g.x).fold(0.0f32, f32::max);
        assert!(
            max_x < 775.0,
            "no glyph runs off the right edge, max x {max_x}"
        );
        // And the URL actually wraps across lines — it is not
        // just clipped to one line. (Unwrapped, the page would
        // have exactly 3 glyph rows: h1 + two paragraphs.)
        let mut ys: Vec<f32> = glyphs.iter().map(|g| g.y).collect();
        ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        assert!(
            ys.len() >= 5,
            "long URL wraps across lines, got {} rows",
            ys.len()
        );
    }

    /// Local server returning the example.com document, same pattern as
    /// pluto-net's tests. Proves fetch -> parse -> layout -> paint
    /// end to end without the internet (hyper has no proxy support).
    async fn serve(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let _ = n;
                let body = EXAMPLE_COM;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    #[tokio::test]
    async fn load_page_from_local_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (doc, final_url) =
            load_page_cancellable_with_hooks(&fetch, url.clone(), CancellationToken::new(), None, LoadSinks::none(), 0, 0, DEFAULT_VIEWPORT, None, "", false)
                .await
                .expect("page loads").expect_document();
        assert_eq!(final_url, url);
        // Layout at a non-default viewport: the viewport flows
        // through the fetch path, and the canvas covers it exactly.
        let display = layout_for(&doc, (800.0, 600.0));
        assert!(!display.is_empty());
        assert!(matches!(
            display.0[0],
            DisplayItem::FillRect {
                width: 800.0,
                height: 600.0,
                ..
            }
        ));
    }

    /// Record 150: the document-so-far, as plain text — the
    /// partial snapshot and the final document both carry it.
    fn doc_text(doc: &Document) -> String {
        let dom = doc.dom();
        dom.root().map(|r| dom.descendant_text(r)).unwrap_or_default()
    }

    /// Record 150: a server that dribbles the body in two chunks
    /// with a real delay between them — the good.com shape (bytes
    /// arriving, page not finished). The first chunk carries the
    /// head + the start of the body and is deliberately larger
    /// than the 1445-byte render/download decision prefix, so the
    /// decision — and the first-paint snapshot — fire on it, while
    /// the second chunk is still to come.
    async fn serve_dribbled(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(_) = stream.read(&mut buf).await else {
                    return;
                };
                let first = format!(
                    "<html><head><title>slow</title></head><body><p>first{}",
                    " filler".repeat(300)
                );
                let rest = " second</p></body></html>";
                let total = first.len() + rest.len();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n{first}"
                );
                if stream.write_all(response.as_bytes()).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = stream.write_all(rest.as_bytes()).await;
            });
        }
    }

    #[tokio::test]
    async fn record150_partial_arrives_before_the_body_finishes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_dribbled(listener));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (partial_tx, mut partial_rx) = tokio::sync::mpsc::unbounded_channel();
        let sinks = LoadSinks {
            partial_tx: Some(partial_tx),
            ..LoadSinks::default()
        };
        let load = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            sinks,
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        );
        tokio::pin!(load);
        // The partial must arrive while the body is still
        // streaming — if the load finished first, first paint
        // waited for the last byte, which is the bug.
        let partial = tokio::select! {
            p = partial_rx.recv() => p.expect("channel stays open until the load ends"),
            outcome = &mut load => {
                let _ = outcome;
                panic!("load finished before any partial arrived")
            }
        };
        let LoadOutcome::Partial { document, .. } = partial else {
            panic!("expected a Partial outcome, got a terminal one");
        };
        let partial_text = doc_text(&document);
        assert!(
            partial_text.contains("first"),
            "partial carries the first chunk: {partial_text:?}"
        );
        assert!(
            !partial_text.contains("second"),
            "partial must not carry bytes that had not arrived: {partial_text:?}"
        );
        // The final document is still whole.
        let (doc, _) = load
            .await
            .expect("page loads")
            .expect_document();
        let text = doc_text(&doc);
        assert!(
            text.contains("first") && text.contains("second"),
            "final document is complete: {text:?}"
        );
    }

    /// Record 150: a server that sends the head + the first body
    /// chunk, then holds the connection open forever — the
    /// good.com shape (bytes arrived, stream never ends). The load
    /// must NOT hang: the 10 s idle timeout ends it with the
    /// partial body, and the page paints what arrived.
    async fn serve_stalled(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(_) = stream.read(&mut buf).await else {
                    return;
                };
                let body = "<html><head><title>stalled</title></head><body><p>hello";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n{body}"
                );
                if stream.write_all(response.as_bytes()).await.is_err() {
                    return;
                }
                // Hold the connection open with no more bytes.
                std::future::pending::<()>().await;
            });
        }
    }

    #[tokio::test]
    async fn record150_idle_stall_finishes_with_partial_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_stalled(listener));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        // Real time (tokio's `test-util` paused clock is not
        // enabled in this workspace): the idle timeout is 10 s,
        // so 25 s is a generous bound for the load to end — the
        // net layer's 30 s total is still running, so the idle
        // timeout is the only timer that can end this load.
        let outcome = tokio::time::timeout(
            Duration::from_secs(25),
            load_page_cancellable_with_hooks(
                &fetch,
                url,
                CancellationToken::new(),
                None,
                LoadSinks::none(),
                0,
                0,
                DEFAULT_VIEWPORT,
                None,
                "",
                false,
            ),
        )
        .await
        .expect("load finishes within 25 s (idle timeout is 10 s)");
        let (doc, _) = outcome
            .expect("stalled load finishes with the partial body")
            .expect_document();
        let text = doc_text(&doc);
        assert!(
            text.contains("hello"),
            "partial body paints what arrived: {text:?}"
        );
    }

    /// Record 150: a server with a hanging stream endpoint
    /// (headers at once, body never) and a fast page. Six
    /// `Stream` fetches (600 s net total) fill the per-origin cap
    /// of 6, so the document fetch behind them never dequeues —
    /// the net layer's own 30 s total never starts for it, and
    /// only the load's 30 s request timeout can end it.
    async fn serve_hang_and_fast(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                if request.contains("/hang") {
                    // Headers at once (TTFB passes), body never.
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nConnection: close\r\n\r\n")
                        .await;
                    std::future::pending::<()>().await;
                } else {
                    let body = "<html><body><p>fast</p></body></html>";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            });
        }
    }

    #[tokio::test]
    async fn record150_queued_fetch_fails_visibly_at_the_request_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_hang_and_fast(listener));
        let loader = std::sync::Arc::new(ResourceLoader::new());
        let fetch = crate::broker::FetchSource::Direct(loader.clone());
        // Fill the per-origin cap (6) with hanging Stream fetches.
        let mut holders = Vec::new();
        for i in 0..6u64 {
            let l = loader.clone();
            let url = format!("http://127.0.0.1:{}/hang?id={i}", addr.port());
            let mut req = ResourceRequest::navigate(i + 1, 0, 0, &url);
            req.destination = Destination::Stream;
            holders.push(tokio::spawn(async move {
                l.fetch_with(req, CancellationToken::new()).await
            }));
        }
        // Give the holders a moment to dequeue and start, so the
        // cap is really full before the document fetch is
        // submitted behind them.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // Real time (tokio's `test-util` paused clock is not
        // enabled in this workspace): the request timeout is 30 s,
        // so 45 s is a generous bound — and the only timer that
        // can end this load, since the fetch never dequeues.
        let outcome = tokio::time::timeout(
            Duration::from_secs(45),
            load_page_cancellable_with_hooks(
                &fetch,
                url,
                CancellationToken::new(),
                None,
                LoadSinks::none(),
                0,
                0,
                DEFAULT_VIEWPORT,
                None,
                "",
                false,
            ),
        )
        .await
        .expect("load ends within 45 s (request timeout is 30 s)");
        let err = match outcome {
            Ok(_) => panic!("queued fetch must fail visibly instead of hanging"),
            Err(e) => e,
        };
        assert!(
            err.contains("timed out after 30 s"),
            "error names the request timeout: {err}"
        );
        // The queue never drained: the holders are still hanging.
        assert!(
            holders.iter().all(|h| !h.is_finished()),
            "a holder finished early — the cap was not full"
        );
        for h in holders {
            h.abort();
        }
    }

    /// Stage 9 Rec 13 (downloads): a navigation whose response
    /// says "download" (`Content-Disposition: attachment`) is
    /// never parsed as a page — the load fails with the filename
    /// instead of rendering the bytes.
    async fn serve_attachment(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let _ = n;
                let body = b"<html><body><script>alert(1)</script></body></html>";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=\"evil.html\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(body).await;
            });
        }
    }

    #[tokio::test]
    async fn load_page_attachment_is_not_parsed_as_a_page() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_attachment(listener));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        // Record 138 (M10 Rec 4): an attachment is a download
        // outcome now, not a load error — the prompt + body go
        // to the shell's download manager, and the bytes are
        // never parsed as a page.
        let loaded = load_page_cancellable_with_hooks(&fetch, url, CancellationToken::new(), None, LoadSinks::none(), 0, 0, DEFAULT_VIEWPORT, None, "", false)
            .await
            .expect("an attachment load resolves to a download, not an error");
        let PageLoad::Download {
            prompt, body, ..
        } = loaded
        else {
            panic!("an attachment must load as a download, never as a page");
        };
        assert_eq!(prompt.filename, "evil.html");
        assert_eq!(prompt.origin, format!("http://127.0.0.1:{}", addr.port()));
        assert_eq!(prompt.size, Some(body.len() as u64));
        assert!(!body.is_empty(), "the body rides along for the sink");
    }

    /// Stage 11 Rec 1/9/10: a load reports image discoveries to
    /// the image sink (exactly ONE — the selected srcset
    /// candidate, never every candidate) and document-fetch
    /// progress to the progress sink (bytes vs Content-Length).
    #[tokio::test]
    async fn load_page_reports_images_and_progress_via_sinks() {
        const BODY: &str = "<!doctype html><title>Sink page</title>\
            <img src=\"/a.png\" srcset=\"/small.png 1x, /big.png 2x\" alt=\"pic\">";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(_) = stream.read(&mut buf).await else {
                        return;
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        BODY.len(),
                        BODY
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (img_tx, mut img_rx) = tokio::sync::mpsc::unbounded_channel();
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel();
        let sinks = LoadSinks {
            images: Some(img_tx),
            progress: Some(prog_tx),
            module_sources: None,
            events: None,
            partial_tx: None,
            scripting: true,
            frame: None,
        };
        let _ = load_page_cancellable_with_hooks(
            &fetch,
            url.clone(),
            CancellationToken::new(),
            None,
            sinks,
            3,
            1,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads").expect_document();
        // Exactly one image report: the 1x candidate for DPR 1.0 —
        // the 2x candidate and the plain src are never reported.
        let req = img_rx.try_recv().expect("one image report");
        assert_eq!(req.url, format!("http://127.0.0.1:{}/small.png", addr.port()));
        assert!(req.is_imageset, "srcset selection rides the imageset label");
        assert!(img_rx.try_recv().is_err(), "no second image report");
        // Progress: (epoch, 0, total) on headers, then the full
        // body (epoch-tagged since 2026-12-20 so late progress
        // cannot resurrect the shell loading overlay).
        let (epoch, first, total) = prog_rx.try_recv().expect("progress on headers");
        assert_eq!((first, total), (0, Some(BODY.len() as u64)));
        let mut last = (epoch, first, total);
        while let Ok(p) = prog_rx.try_recv() {
            last = p;
        }
        assert_eq!(
            last,
            (epoch, BODY.len() as u64, Some(BODY.len() as u64))
        );
    }

    /// Stage 13 Rec 12c: the internal crash page renders
    /// locally — no fetch, no gates — and commits as
    /// `about:crashed` so the shell can show it on a dead tab
    /// while the address bar keeps the real URL.
    #[tokio::test]
    async fn load_page_about_blank_renders_blank_page_without_a_fetch() {
        // Record 137: the blank page is synthesised locally — a
        // fetch of `about:blank` would fail `invalid_url` in
        // pluto-net, so returning `Ok` here with an empty document
        // proves the loader never fetched. (The `Direct` loader
        // has no server behind it; any fetch attempt errors.)
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (document, final_url) = load_page_cancellable_with_hooks(
            &fetch,
            "about:blank".to_string(),
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("about:blank loads without a fetch").expect_document();
        assert_eq!(final_url, "about:blank");
        assert_eq!(document.base_url(), "about:blank");
        let dom = document.dom();
        let root = dom.root().expect("blank page has a root");
        assert!(
            dom.descendant_text(root).trim().is_empty(),
            "blank page has no text content"
        );
    }

    #[tokio::test]
    async fn load_page_about_crashed_renders_crash_page() {
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (document, final_url) = load_page_cancellable_with_hooks(
            &fetch,
            "about:crashed".to_string(),
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("about:crashed loads without a fetch").expect_document();
        assert_eq!(final_url, "about:crashed");
        let dom = document.dom();
        let root = dom.root().expect("crash page has a root");
        let text = dom.descendant_text(root);
        assert!(
            text.to_lowercase().contains("renderer crashed"),
            "crash page says the renderer crashed: {text}"
        );
    }

    #[tokio::test]
    async fn load_page_invalid_url_errors() {
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        // Stage 9 Rec 7 (T11): disallowed schemes fail in the load
        // entry point, before any fetch — the caller renders the
        // error page from this `Err`.
        for url in [
            "ftp://example.com/",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "file:///etc/passwd",
        ] {
            assert!(
                load_page_cancellable_with_hooks(
                    &fetch,
                    url.to_string(),
                    CancellationToken::new(),
                    None,
                    LoadSinks::none(),
                    0,
                    0,
                    DEFAULT_VIEWPORT,
                    None,
                    "",
                    false,
                )
                .await
                .is_err(),
                "{url} must fail before fetching"
            );
        }
    }

    /// Multi-route local server for the external-CSS / script tests:
    /// every request path is recorded in `hits` (in arrival order),
    /// so a test can prove a subresource was actually fetched.
    async fn serve_tracked(listener: TcpListener, hits: Arc<Mutex<Vec<String>>>) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let hits = Arc::clone(&hits);
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                hits.lock().unwrap().push(path.clone());
                let (content_type, body) = match path.as_str() {
                    "/" => (
                        "text/html",
                        "<!doctype html><html><head><meta charset=\"utf-8\">\
                         <link rel=\"stylesheet\" href=\"/a.css\">\
                         <link rel=\"stylesheet\" href=\"/print.css\" media=\"print\">\
                         <script src=\"/s.js\"></script>\
                         <script defer src=\"/d.js\"></script></head>\
                         <body><p>Hello</p></body></html>"
                            .to_string(),
                    ),
                    "/a.css" => (
                        "text/css",
                        "@import url(\"/b.css\"); body { background-color: #112233; }".to_string(),
                    ),
                    "/b.css" => ("text/css", "p { color: #123456; }".to_string()),
                    "/print.css" => (
                        "text/css",
                        "body { background-color: #ff0000; }".to_string(),
                    ),
                    "/s.js" => ("text/javascript", "var x = 1;".to_string()),
                    "/d.js" => ("text/javascript", "var d = 1;".to_string()),
                    _ => ("text/plain", "not found".to_string()),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    fn fill_near(color: [f32; 4], rgb: (u8, u8, u8)) -> bool {
        (color[0] - rgb.0 as f32 / 255.0).abs() < 0.01
            && (color[1] - rgb.1 as f32 / 255.0).abs() < 0.01
            && (color[2] - rgb.2 as f32 / 255.0).abs() < 0.01
    }

    /// External CSS (R9) + script fetch-and-pause (R18), end to end
    /// against a local server: the external sheet (and its `@import`)
    /// must restyle the page, the `media="print"` sheet must not, the
    /// classic script must be fetched and held (not executed — there
    /// is no JS engine yet), and the defer script must be queued.
    #[tokio::test]
    async fn load_page_external_css_and_scripts() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(serve_tracked(listener, Arc::clone(&hits)));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (doc, _final_url) =
            load_page_cancellable_with_hooks(&fetch, url.clone(), CancellationToken::new(), None, LoadSinks::none(), 0, 0, DEFAULT_VIEWPORT, None, "", false)
                .await
                .expect("page loads").expect_document();
        assert_eq!(doc.base_url, url);
        let hits = hits.lock().unwrap();
        // The document, both sheets, the import, and both scripts
        // were all fetched (the scanner fires some, the parser the
        // rest — dedup makes the count at most one per URL here, and
        // at least one: what matters is every URL was requested).
        for want in ["/", "/a.css", "/b.css", "/print.css", "/s.js", "/d.js"] {
            assert!(hits.contains(&want.to_string()), "expected a fetch of {want}: {hits:?}");
        }
        // Site-compat round: the preload scan and the parser both
        // ask for the render-blocking sheet, but the scheduler
        // dedups them — exactly one network fetch for it, not two.
        // (Joel's Facebook log showed two broker ids for one CSS
        // file; the second was a dedup waiter on the still-running
        // first fetch, and this pins that behaviour at the load
        // level.) Boundary, found while writing this test: dedup
        // is in-flight-only, and a stored response with no
        // freshness and no validator is a cache MISS (cache.rs,
        // correct per RFC 9111 — it can neither be served nor
        // revalidated). So a FAST subresource on a bare server
        // (no Cache-Control / ETag / Last-Modified, like this
        // test server) whose preload fetch already finished IS
        // fetched twice — /print.css, /s.js, /d.js all show two
        // hits here. That is not the Facebook case: the 2.87 MB
        // sheet took >5 s, so the parser's request overlapped the
        // preload's and deduped. No fix in this round — the HTTP
        // cache is the second-request path by design, and real
        // static assets carry cache headers.
        assert_eq!(
            hits.iter().filter(|h| h.as_str() == "/a.css").count(),
            1,
            "/a.css fetched exactly once: {hits:?}"
        );
        drop(hits);
        // The external sheet's body background is the canvas fill…
        let display = layout_for(&doc, (800.0, 600.0));
        assert!(matches!(
            display.0[0],
            DisplayItem::FillRect { color, .. } if fill_near(color, (0x11, 0x22, 0x33))
        ));
        // …the print sheet's red background did NOT win…
        assert!(!display.0.iter().any(|i| matches!(
            i,
            DisplayItem::FillRect { color, .. } if fill_near(*color, (0xff, 0x00, 0x00))
        )));
        // …and the @import'd sheet's paragraph color applies.
        assert!(display.0.iter().any(|i| matches!(
            i,
            DisplayItem::Glyphs { color, .. } if fill_near(*color, (0x12, 0x34, 0x56))
        )));
        // Scripts were fetched and held, never executed: the classic
        // script's bytes are held, the defer script is queued in
        // document order, and the page text still rendered.
        assert_eq!(doc.defer_scripts.len(), 1, "defer script queued");
        assert!(doc.async_scripts.is_empty());
        let classic = doc
            .held_scripts
            .iter()
            .find(|h| h.src.as_deref() == Some(&format!("http://127.0.0.1:{}/s.js", addr.port())))
            .expect("classic script held");
        assert_eq!(classic.bytes, b"var x = 1;");
        let deferred = doc
            .held_scripts
            .iter()
            .find(|h| h.src.as_deref() == Some(&format!("http://127.0.0.1:{}/d.js", addr.port())))
            .expect("defer script held");
        assert_eq!(deferred.bytes, b"var d = 1;");
        assert!(display.0.iter().any(|i| matches!(
            i,
            DisplayItem::Glyphs { glyphs, .. } if !glyphs.is_empty()
        )));
    }

    /// An inline classic script pauses the parser and is held (its
    /// text), and the content after it still parses — the resume
    /// path, without any network involved.
    #[tokio::test]
    async fn load_page_inline_script_pauses_and_resumes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let _ = n;
                    let body = "<!doctype html><html><head></head><body>\
                        <p>before</p><script>var y = 2;</script><p>after</p></body></html>";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (doc, _) = load_page_cancellable_with_hooks(&fetch, url, CancellationToken::new(), None, LoadSinks::none(), 0, 0, DEFAULT_VIEWPORT, None, "", false)
            .await
            .expect("page loads").expect_document();
        // Both paragraphs rendered (the parser resumed past the
        // inline script), and the script text was held.
        let display = layout_for(&doc, (800.0, 600.0));
        let glyphs: usize = display.0.iter().fold(0, |acc, item| match item {
            DisplayItem::Glyphs { glyphs, .. } => acc + glyphs.len(),
            _ => acc,
        });
        assert!(glyphs >= 10, "before + after text renders: {glyphs} glyphs");
        let inline = doc
            .held_scripts
            .iter()
            .find(|h| h.src.is_none())
            .expect("inline script held");
        assert_eq!(inline.bytes, b"var y = 2;");
    }

    /// A missing external stylesheet must not fail the load: the page
    /// renders with its inline styles — and since Record 154 the
    /// failed sheet is pending for one late retry after commit,
    /// not dropped for the session.
    #[tokio::test]
    async fn load_page_missing_stylesheet_renders_anyway() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    // Any stylesheet 404s; the document itself loads.
                    let (status, body) = if path == "/missing.css" {
                        ("HTTP/1.1 404 Not Found", "")
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            "<!doctype html><html><head><link rel=\"stylesheet\" href=\"/missing.css\">\
                             <style>body { background-color: #00ff00; }</style></head>\
                             <body><p>hi</p></body></html>",
                        )
                    };
                    let response = format!(
                        "{status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let (doc, _) = load_page_cancellable_with_hooks(&fetch, url, CancellationToken::new(), None, LoadSinks::none(), 0, 0, DEFAULT_VIEWPORT, None, "", false)
            .await
            .expect("page loads despite the missing sheet").expect_document();
        let display = layout_for(&doc, (800.0, 600.0));
        assert!(matches!(
            display.0[0],
            DisplayItem::FillRect { color, .. } if fill_near(color, (0x00, 0xff, 0x00))
        ));
        // Record 154: the 404 sheet is pending (and marked
        // failed, so its retry backs off), not silently dropped.
        let missing_url = format!("http://127.0.0.1:{}/missing.css", addr.port());
        assert_eq!(doc.pending_stylesheets, vec![missing_url.clone()]);
        assert_eq!(doc.failed_stylesheets, vec![missing_url]);
    }

    /// A render-blocking stylesheet that arrives after the 5 s
    /// deadline (site-compat round: Facebook's 2.87 MB sheet):
    /// the load must NOT wait for it — the page commits unstyled
    /// with the URL pending — and applying the late text must
    /// restyle the page, instead of the sheet vanishing.
    #[tokio::test]
    async fn load_page_slow_stylesheet_applies_late() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    // The sheet takes 6 s — past the 5 s
                    // render-blocking deadline.
                    if path == "/slow.css" {
                        tokio::time::sleep(Duration::from_secs(6)).await;
                    }
                    let (content_type, body) = match path.as_str() {
                        "/" => (
                            "text/html",
                            "<!doctype html><html><head><meta charset=\"utf-8\">\
                             <link rel=\"stylesheet\" href=\"/slow.css\"></head>\
                             <body><p>Hello</p></body></html>"
                                .to_string(),
                        ),
                        "/slow.css" => ("text/css", "p { color: #123456; }".to_string()),
                        _ => ("text/plain", "not found".to_string()),
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(std::sync::Arc::new(loader));
        let started = std::time::Instant::now();
        let (mut doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite the slow sheet").expect_document();
        // The load committed at the 5 s deadline, not at the 6 s
        // sheet: it did not wait the sheet out.
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "load returned before the slow sheet arrived: {:?}",
            started.elapsed()
        );
        let slow_url = format!("http://127.0.0.1:{}/slow.css", addr.port());
        assert_eq!(
            doc.pending_stylesheets,
            vec![slow_url.clone()],
            "slow sheet is pending, not failed"
        );
        // Unstyled at commit…
        let display = layout_for(&doc, (800.0, 600.0));
        assert!(
            !display.0.iter().any(|i| matches!(
                i,
                DisplayItem::Glyphs { color, .. } if fill_near(*color, (0x12, 0x34, 0x56))
            )),
            "unstyled at commit"
        );
        // …and the late text restyles it.
        let mut fetched = HashMap::new();
        fetched.insert(slow_url, "p { color: #123456; }".to_string());
        assert!(doc.apply_late_stylesheets(&fetched), "late sheet applies");
        assert!(
            doc.pending_stylesheets.is_empty(),
            "pending clears on apply"
        );
        let display = layout_for(&doc, (800.0, 600.0));
        assert!(
            display.0.iter().any(|i| matches!(
                i,
                DisplayItem::Glyphs { color, .. } if fill_near(*color, (0x12, 0x34, 0x56))
            )),
            "late sheet restyles the paragraph"
        );
    }

    /// Fix 1 (perf, record 147): local server with per-path
    /// response delays, so script-fetch timing is measurable
    /// without the internet. `routes`: path -> (delay before
    /// responding, content-type, body). A path not in the map
    /// 404s.
    async fn serve_delayed(
        listener: TcpListener,
        routes: HashMap<String, (Duration, &'static str, String)>,
    ) {
        let routes = Arc::new(routes);
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let Some((delay, content_type, body)) = routes.get(&path) else {
                    let response = "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                    let _ = stream.write_all(response.as_bytes()).await;
                    return;
                };
                if !delay.is_zero() {
                    tokio::time::sleep(*delay).await;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Fix 1 (perf, record 147): a classic parser-blocking
    /// script that takes 6 s. The old code waited it out (up to
    /// the scheduler's 20 s); now the parse resumes after the
    /// 2 s grace and the script is skipped.
    #[tokio::test]
    async fn load_page_slow_parser_blocking_script_skipped_after_grace() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            (
                Duration::ZERO,
                "text/html",
                "<!doctype html><html><head><meta charset=\"utf-8\">\
                 <script src=\"/slow.js\"></script></head>\
                 <body><p>Hello</p></body></html>"
                    .to_string(),
            ),
        );
        routes.insert(
            "/slow.js".to_string(),
            (
                Duration::from_secs(6),
                "text/javascript",
                "window.__slow = 1;".to_string(),
            ),
        );
        tokio::spawn(serve_delayed(listener, routes));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(Arc::new(loader));
        let started = std::time::Instant::now();
        let (doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite the slow script")
        .expect_document();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "parse resumed at the grace, not at the 6 s script: {:?}",
            started.elapsed()
        );
        // The parse completed past the script: the paragraph
        // after it is in the DOM.
        assert!(
            find_node(&doc, |dom, id| dom.tag(id) == Some("p")).is_some(),
            "paragraph after the slow script parsed"
        );
    }

    /// Fix 1 (perf, record 147): an async script taking 10 s.
    /// The old code awaited its fetch mid-feed (up to 20 s)
    /// before feeding the next chunk; now it is parked and
    /// settled at the end of the parse, so the parse itself
    /// finishes at the drain's grace. Record 157: the script
    /// is NOT skipped — it rides the document as pending so
    /// the tab thread executes it on arrival after commit.
    #[tokio::test]
    async fn load_page_slow_async_script_does_not_stall_parse() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            (
                Duration::ZERO,
                "text/html",
                "<!doctype html><html><head><meta charset=\"utf-8\">\
                 <script async src=\"/slow-async.js\"></script></head>\
                 <body><p>Hello</p></body></html>"
                    .to_string(),
            ),
        );
        routes.insert(
            "/slow-async.js".to_string(),
            (
                Duration::from_secs(10),
                "text/javascript",
                "window.__slow_async = 1;".to_string(),
            ),
        );
        tokio::spawn(serve_delayed(listener, routes));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(Arc::new(loader));
        let started = std::time::Instant::now();
        let (doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite the slow async script")
        .expect_document();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "parse was not stalled by the 10 s async script: {:?}",
            started.elapsed()
        );
        assert!(
            find_node(&doc, |dom, id| dom.tag(id) == Some("p")).is_some(),
            "paragraph after the slow async script parsed"
        );
        // Record 157: still in flight at end of parse means
        // pending for post-commit arrival execution — the old
        // drain dropped it here ("skipping") and it never ran.
        assert_eq!(
            doc.pending_async_scripts.len(),
            1,
            "slow async script is pending, not dropped: {:?}",
            doc.pending_async_scripts
        );
        assert!(
            doc.pending_async_scripts[0]
                .src
                .ends_with("/slow-async.js"),
            "pending script is the slow one: {:?}",
            doc.pending_async_scripts[0].src
        );
    }

    /// Record 157: many async scripts queued behind the
    /// per-origin cap of 6 (the github.com shape). Twelve
    /// scripts at 1.5 s each land in two waves; the old serial
    /// drain held the load for up to 2 s PER script and dropped
    /// the second wave. Now the drain settles concurrently in
    /// one grace window: the first wave lands, the second is
    /// handed over pending, and the load returns in ~2 s.
    #[tokio::test]
    async fn load_page_many_queued_async_scripts_settle_concurrently() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut routes = HashMap::new();
        let mut head = String::new();
        for i in 0..12 {
            head.push_str(&format!("<script async src=\"/chunk-{i}.js\"></script>"));
            routes.insert(
                format!("/chunk-{i}.js"),
                (
                    Duration::from_millis(1500),
                    "text/javascript",
                    format!("window.__chunk_{i} = 1;"),
                ),
            );
        }
        routes.insert(
            "/".to_string(),
            (
                Duration::ZERO,
                "text/html",
                format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\">{head}</head>\
                     <body><p>Hello</p></body></html>"
                ),
            ),
        );
        tokio::spawn(serve_delayed(listener, routes));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(Arc::new(loader));
        let started = std::time::Instant::now();
        let (doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite queued async scripts")
        .expect_document();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "one concurrent grace window, not 12 serial ones: {:?}",
            started.elapsed()
        );
        // First wave (cap 6) landed inside the window; second
        // wave is pending for arrival execution — none dropped,
        // none settled as failed.
        assert_eq!(
            doc.pending_async_scripts.len(),
            6,
            "second wave pending, first wave landed: {:?}",
            doc.pending_async_scripts
                .iter()
                .map(|s| &s.src)
                .collect::<Vec<_>>()
        );
    }

    /// Record 157: an async script whose fetch genuinely fails
    /// (404) settles at the drain — logged with the reason,
    /// NOT handed to the late path to fail again after commit,
    /// and the load does not wait on it.
    #[tokio::test]
    async fn load_page_failed_async_script_settles_not_pending() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            (
                Duration::ZERO,
                "text/html",
                "<!doctype html><html><head><meta charset=\"utf-8\">\
                 <script async src=\"/missing.js\"></script></head>\
                 <body><p>Hello</p></body></html>"
                    .to_string(),
            ),
        );
        // No /missing.js route: serve_delayed answers 404.
        tokio::spawn(serve_delayed(listener, routes));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(Arc::new(loader));
        let started = std::time::Instant::now();
        let (doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            LoadSinks::none(),
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite the failed async script")
        .expect_document();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "failed async script does not stall the load: {:?}",
            started.elapsed()
        );
        assert!(
            doc.pending_async_scripts.is_empty(),
            "genuine failure settles, never pending: {:?}",
            doc.pending_async_scripts
        );
    }

    /// Fix 1 (perf, record 147): a module entry importing four
    /// modules, each taking 2 s. Serially that is 8 s of graph
    /// walking; the level is now fetched concurrently, so the
    /// whole graph lands in ~2 s — and every import is in the
    /// module store afterwards.
    #[tokio::test]
    async fn load_page_module_graph_fetches_imports_in_parallel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut routes = HashMap::new();
        routes.insert(
            "/".to_string(),
            (
                Duration::ZERO,
                "text/html",
                "<!doctype html><html><head><meta charset=\"utf-8\">\
                 <script type=\"module\" src=\"/entry.js\"></script></head>\
                 <body><p>Hello</p></body></html>"
                    .to_string(),
            ),
        );
        routes.insert(
            "/entry.js".to_string(),
            (
                Duration::ZERO,
                "text/javascript",
                "import './a.js';\nimport './b.js';\nimport './c.js';\nimport './d.js';\n"
                    .to_string(),
            ),
        );
        for name in ["a", "b", "c", "d"] {
            routes.insert(
                format!("/{name}.js"),
                (
                    Duration::from_secs(2),
                    "text/javascript",
                    format!("export const {name} = 1;"),
                ),
            );
        }
        tokio::spawn(serve_delayed(listener, routes));
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let loader = ResourceLoader::new();
        let fetch = crate::broker::FetchSource::Direct(Arc::new(loader));
        let store = ModuleSources::new();
        let mut sinks = LoadSinks::none();
        sinks.module_sources = Some(store.clone());
        let started = std::time::Instant::now();
        let (_doc, _) = load_page_cancellable_with_hooks(
            &fetch,
            url,
            CancellationToken::new(),
            None,
            sinks,
            0,
            0,
            DEFAULT_VIEWPORT,
            None,
            "",
            false,
        )
        .await
        .expect("page loads despite the slow module graph")
        .expect_document();
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "four 2 s imports fetched in parallel, not serially (8 s): {:?}",
            started.elapsed()
        );
        let base = format!("http://127.0.0.1:{}", addr.port());
        assert!(
            store.contains(&format!("{base}/entry.js")),
            "entry module in the store"
        );
        for name in ["a", "b", "c", "d"] {
            assert!(
                store.contains(&format!("{base}/{name}.js")),
                "import {name}.js in the store"
            );
        }
    }

    /// Walk the DOM for the first node matching `pred` (test helper).
    fn find_node(doc: &Document, pred: impl Fn(&Dom, NodeId) -> bool) -> Option<NodeId> {
        let mut stack = vec![doc.dom.root()?];
        while let Some(id) = stack.pop() {
            if pred(&doc.dom, id) {
                return Some(id);
            }
            stack.extend(doc.dom.children(id).iter().rev());
        }
        None
    }

    /// Stage 15 (M7 Phase 1, Rec 1): `find_link_href` reads an SVG
    /// `<a>`'s `href`, falling back to the legacy `xlink:href` —
    /// and an HTML `<a>` never falls back to `xlink:href`.
    #[test]
    fn find_link_href_svg_anchor_uses_xlink_href() {
        let doc = parse_document_with_base(
            "<svg><a xlink:href=\"/svg-page\"><text>link</text></a></svg>",
            "https://example.com/",
        );
        let text = find_node(&doc, |dom, id| dom.tag(id) == Some("text")).expect("svg text");
        assert_eq!(
            find_link_href(&doc, text).as_deref(),
            Some("https://example.com/svg-page")
        );
        // Plain href wins over xlink:href on an SVG anchor.
        let doc = parse_document_with_base(
            "<svg><a href=\"/plain\" xlink:href=\"/legacy\">x</a></svg>",
            "https://example.com/",
        );
        let a = find_node(&doc, |dom, id| dom.tag(id) == Some("a")).expect("svg a");
        assert_eq!(
            find_link_href(&doc, a).as_deref(),
            Some("https://example.com/plain")
        );
        // An HTML <a> with only xlink:href is not a link.
        let doc = parse_document_with_base(
            "<a xlink:href=\"/legacy\">x</a>",
            "https://example.com/",
        );
        let a = find_node(&doc, |dom, id| dom.tag(id) == Some("a")).expect("html a");
        assert_eq!(find_link_href(&doc, a), None);
    }

    /// Stage 15 (M7 Phase 1, Rec 11): `collect_style_sources`
    /// drops an inline `<style>` the document's CSP forbids, keeps
    /// one its nonce allows, and keeps everything when no policies
    /// are known.
    #[test]
    fn collect_style_sources_csp_blocks_inline_style() {
        let dom = pluto_html::parse(
            "<html><head><style>div { color: red; }</style><style nonce=\"abc\">p { color: blue; }</style></head><body></body></html>",
        );
        let origin = Origin::from_url("https://example.com/");
        let blocked = PolicySet::from_headers(&["style-src 'none'"], &[]);
        assert!(collect_style_sources(&dom, Some((&blocked, &origin))).is_empty());
        let nonce_ok = PolicySet::from_headers(&["style-src 'nonce-abc'"], &[]);
        assert_eq!(
            collect_style_sources(&dom, Some((&nonce_ok, &origin))).len(),
            1
        );
        let empty = PolicySet::from_headers(&[], &[]);
        assert_eq!(
            collect_style_sources(&dom, Some((&empty, &origin))).len(),
            2
        );
        assert_eq!(collect_style_sources(&dom, None).len(), 2);
    }

    /// Record 100: `<meta http-equiv="refresh">` — the delay and
    /// URL parse, the first meta wins, and non-refresh values are
    /// not refreshes.
    #[test]
    fn record100_meta_refresh_parses_delay_and_url() {
        let doc = parse_document_with_base(
            "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"5; url=/next\"></head><body></body></html>",
            "https://example.com/start",
        );
        assert_eq!(
            find_meta_refresh(&doc),
            Some((5000, "https://example.com/next".to_string()))
        );
        // Bare delay reloads the document URL.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"0\"></head><body></body></html>",
            "https://example.com/start",
        );
        assert_eq!(
            find_meta_refresh(&doc),
            Some((0, "https://example.com/start".to_string()))
        );
        // Case-insensitive `http-equiv` and `URL`, quoted URL,
        // fractional delay.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><meta HTTP-EQUIV=\"Refresh\" content=\" 2.5 ; URL = 'https://other.example/x' \"></head><body></body></html>",
            "https://example.com/start",
        );
        assert_eq!(
            find_meta_refresh(&doc),
            Some((2500, "https://other.example/x".to_string()))
        );
        // First refresh meta wins.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"1;url=/first\"><meta http-equiv=\"refresh\" content=\"2;url=/second\"></head><body></body></html>",
            "https://example.com/start",
        );
        assert_eq!(
            find_meta_refresh(&doc),
            Some((1000, "https://example.com/first".to_string()))
        );
        // Not refreshes: no digits, junk after the number, `;`
        // not followed by `url`, wrong http-equiv.
        for bad in [
            "<meta http-equiv=\"refresh\" content=\"soon\">",
            "<meta http-equiv=\"refresh\" content=\"5 foo\">",
            "<meta http-equiv=\"refresh\" content=\"5; http://example.com/x\">",
            "<meta http-equiv=\"refresh\" content=\"\">",
            "<meta http-equiv=\"content-type\" content=\"5;url=/x\">",
            "<meta http-equiv=\"refresh\">",
        ] {
            let doc = parse_document_with_base(
                &format!("<!doctype html><html><head>{bad}</head><body></body></html>"),
                "https://example.com/start",
            );
            assert_eq!(find_meta_refresh(&doc), None, "{bad}");
        }
        // No meta at all.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><title>t</title></head><body></body></html>",
            "https://example.com/start",
        );
        assert_eq!(find_meta_refresh(&doc), None);
    }

    /// Record 106: `<base href>` — the document carries both
    /// URLs: `base_url()` stays the document URL (origin /
    /// referrer / storage) while `effective_base_url()` is the
    /// `<base>` URL, and every resolution site uses it.
    #[test]
    fn record106_base_href_splits_document_and_effective_base() {
        // The record-100 probe case, verbatim: a link that
        // resolved against the document URL before this round.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><base href=\"https://cdn.example/assets/\"></head>\
             <body><a href=\"page.html\">x</a></body></html>",
            "https://example.com/dir/page.html",
        );
        assert_eq!(doc.base_url(), "https://example.com/dir/page.html");
        assert_eq!(doc.effective_base_url(), "https://cdn.example/assets/");
        let a = find_node(&doc, |dom, id| dom.tag(id) == Some("a")).expect("a");
        assert_eq!(
            find_link_href(&doc, a).as_deref(),
            Some("https://cdn.example/assets/page.html")
        );
        // No base: the effective base IS the document URL, and
        // resolution is unchanged.
        let doc = parse_document_with_base(
            "<!doctype html><html><head></head><body><a href=\"page.html\">x</a></body></html>",
            "https://example.com/dir/page.html",
        );
        assert_eq!(doc.base_url(), "https://example.com/dir/page.html");
        assert_eq!(doc.effective_base_url(), "https://example.com/dir/page.html");
        let a = find_node(&doc, |dom, id| dom.tag(id) == Some("a")).expect("a");
        assert_eq!(
            find_link_href(&doc, a).as_deref(),
            Some("https://example.com/dir/page.html")
        );
        // Second base ignored; meta refresh resolves against the
        // effective base too; a bare delay still reloads the
        // document URL, not the base.
        let doc = parse_document_with_base(
            "<!doctype html><html><head><base href=\"https://cdn.example/\"><base href=\"https://other.example/\">\
             <meta http-equiv=\"refresh\" content=\"0;url=next\"></head><body></body></html>",
            "https://example.com/dir/page.html",
        );
        assert_eq!(doc.effective_base_url(), "https://cdn.example/");
        assert_eq!(
            find_meta_refresh(&doc),
            Some((0, "https://cdn.example/next".to_string()))
        );
        let doc = parse_document_with_base(
            "<!doctype html><html><head><base href=\"https://cdn.example/\">\
             <meta http-equiv=\"refresh\" content=\"0\"></head><body></body></html>",
            "https://example.com/dir/page.html",
        );
        assert_eq!(
            find_meta_refresh(&doc),
            Some((0, "https://example.com/dir/page.html".to_string()))
        );
        // An external stylesheet href resolves against the
        // effective base when the merge looks it up in the fetch
        // cache (the streaming discoveries fetch it from there).
        let dom = pluto_html::parse(
            "<!doctype html><html><head><base href=\"https://cdn.example/assets/\">\
             <link rel=\"stylesheet\" href=\"main.css\"></head><body></body></html>",
        );
        let sources = collect_style_sources(&dom, None);
        let mut cache = HashMap::new();
        cache.insert(
            "https://cdn.example/assets/main.css".to_string(),
            "p { color: red; }".to_string(),
        );
        let sheet = merge_sources(
            &sources,
            &cache,
            &pluto_html::effective_base_url(&dom, "https://example.com/dir/page.html"),
        );
        assert_eq!(
            sheet.rules.len(),
            1,
            "sheet from the base-resolved URL merges"
        );
        // The same cache keyed under the document-URL resolution
        // would NOT merge — the pre-106 behaviour that dropped
        // the sheet.
        let sheet = merge_sources(&sources, &cache, "https://example.com/dir/page.html");
        assert!(
            sheet.rules.is_empty(),
            "document-URL resolution misses the cache"
        );
    }

    /// Record 123: `url()` inside an external stylesheet resolves
    /// against the SHEET's URL, not the document (or `<base>`) URL;
    /// an inline `<style>` url keeps resolving against the
    /// document's effective base. The sheet sits in a subdirectory
    /// of the base so the two resolutions differ — the pre-123
    /// merge resolved the sheet's url against the base and fetched
    /// the wrong path (`.../assets/images/bg.png` instead of
    /// `.../assets/css/images/bg.png`).
    #[test]
    fn record123_external_sheet_urls_resolve_against_sheet_url() {
        let dom = pluto_html::parse(
            "<!doctype html><html><head><base href=\"https://cdn.example/assets/\">\
             <link rel=\"stylesheet\" href=\"css/main.css\">\
             <style>span { background-image: url(inline.png); }</style></head><body></body></html>",
        );
        let sources = collect_style_sources(&dom, None);
        let mut cache = HashMap::new();
        cache.insert(
            "https://cdn.example/assets/css/main.css".to_string(),
            "div { background-image: url(images/bg.png); } \
             @font-face { font-family: 'F'; src: url(fonts/f.woff2) format('woff2'); }"
                .to_string(),
        );
        let sheet = merge_sources(
            &sources,
            &cache,
            &pluto_html::effective_base_url(&dom, "https://example.com/dir/page.html"),
        );
        let urls = sheet.background_image_urls();
        assert_eq!(urls.len(), 2, "one external + one inline url: {urls:?}");
        assert!(
            urls.contains(&"https://cdn.example/assets/css/images/bg.png".to_string()),
            "external url resolves against the sheet's directory: {urls:?}"
        );
        assert!(
            urls.contains(&"https://cdn.example/assets/inline.png".to_string()),
            "inline url resolves against the effective base: {urls:?}"
        );
        assert!(
            !urls.iter().any(|u| u
                == "https://cdn.example/assets/images/bg.png"),
            "the pre-123 base-relative resolution must not appear: {urls:?}"
        );
        assert!(
            !urls.iter().any(|u| u
                == "https://example.com/dir/images/bg.png"),
            "the document-URL resolution must not appear: {urls:?}"
        );
        let face = sheet.font_faces.first().expect("font face merges");
        assert_eq!(
            face.src.as_deref(),
            Some("url(https://cdn.example/assets/css/fonts/f.woff2) format('woff2')"),
            "font-face src resolves against the sheet too"
        );
    }

    /// Record 106: `with_dom` / `from_parts` recompute the
    /// effective base from the DOM they carry, so a
    /// script-inserted `<base>` takes effect on the next sync
    /// while the document URL never moves.
    #[test]
    fn record106_with_dom_recomputes_effective_base() {
        let doc = parse_document_with_base(
            "<!doctype html><html><head></head><body></body></html>",
            "https://example.com/dir/page.html",
        );
        assert_eq!(doc.effective_base_url(), "https://example.com/dir/page.html");
        let dom = pluto_html::parse(
            "<!doctype html><html><head><base href=\"https://cdn.example/\"></head><body></body></html>",
        );
        // Simulate a script mutation: the live DOM gains a base
        // after the parse — `with_dom` must see it.
        let doc = doc.with_dom(dom);
        assert_eq!(doc.base_url(), "https://example.com/dir/page.html");
        assert_eq!(doc.effective_base_url(), "https://cdn.example/");
        let doc = Document::from_parts(
            pluto_html::parse(
                "<!doctype html><html><head><base href=\"/assets/\"></head><body></body></html>",
            ),
            Stylesheet::default(),
            "https://example.com/dir/page.html",
        );
        assert_eq!(doc.effective_base_url(), "https://example.com/assets/");
    }
}

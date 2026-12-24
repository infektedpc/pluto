//! The network service (Stage 5 #3): one shared client, a
//! priority scheduler, dedup, caps, timeouts, and the streaming
//! fetch path.
//!
//! There is no long-lived scheduler *task*: the scheduler is shared
//! state (`Arc<Mutex<SchedulerState>>`) plus a `pump` that runs
//! whenever state changes (enqueue, cancel, fetch completion).
//! Every fetch runs as its own spawned task, so a dead runtime
//! cannot strand a loop task — and tests can own a fresh service
//! per test runtime. The shared hyper client (pool, resumption,
//! DNS cache) is process-wide regardless; only the scheduler state
//! is per-`ResourceLoader` — one per worker (per tab) in the app,
//! so caps and dedup are per-tab until M3 multi-tab promotes the
//! loader to a shared handle.
//!
//! Cancellation: every in-flight request owns a child
//! `CancellationToken` of the caller's token. Cancelling the
//! caller's token cancels the fetch; dropping it does *not*
//! (tokio-util only propagates explicit `cancel()`), so the worker
//! must cancel on navigation, not just drop. `Scheduler::cancel`
//! is the explicit path for `CancelResource` messages.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http::{Method, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::header;
use pluto_ipc::{
    CredentialsMode, Destination, Origin, Priority, RequestMode, ResourceEvent, ResourceRequest,
};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::NetError;
use crate::cache::{CachedEntry, HttpCache, Lookup, is_storable};
use crate::client::{HttpsClient, shared_client};
use crate::blocker::{Blocker, profile_list_dir};
use crate::cors::{
    PreflightCache, PreflightCacheKey, ResponseTainting, classify_request_headers,
    cors_check, cors_check_is_skipped, filter_basic_response_headers,
    filter_cors_response_headers, is_forbidden_request_header, origin_header_for,
    redirect_url_has_credentials, run_preflight, strip_request_body_headers,
    strip_sensitive_headers_on_redirect, tainting_for,
};
use crate::csp::{PolicySet, Violation, directive_for_destination};
use crate::decode::Decoder;
use crate::hsts::HstsStore;
use crate::https_only::HttpsOnly;
use crate::jar::{CookieJar, url_is_secure_str};
use crate::mixed::{Initiator, MixedContentDecision, is_mixed_download, mixed_content_decision};
use crate::redirect::{RedirectDecision, next_hop};
use crate::referrer::{ReferrerContext, ReferrerPolicy, referer_for};
use crate::sri::SriVerifier;

/// Maximum concurrent fetches per origin (scheme + authority).
/// Matches the HTTP/1.1 connection limit; for HTTP/2 the
/// connection multiplexes, but the scheduler cap still applies so
/// low-priority work cannot starve the document.
pub const MAX_IN_FLIGHT_PER_ORIGIN: usize = 6;
/// Maximum concurrent fetches overall, as a safety bound.
pub const MAX_IN_FLIGHT_TOTAL: usize = 64;
/// Maximum requests waiting in the scheduler queue. Beyond this,
/// a new ask is answered with an error immediately instead of
/// growing the queue without bound.
pub const MAX_QUEUED: usize = 256;
/// Bounded channel for streaming events to one waiter (report:
/// 8–16 chunks in flight). A full channel is the backpressure
/// signal: the fetch task stops polling the body until the
/// consumer drains it.
pub const EVENT_CHANNEL_CAP: usize = 16;
/// Time to first byte (connect + headers) per request.
pub const TTFB_TIMEOUT: Duration = Duration::from_secs(10);

/// Per-destination cap on *decoded* body bytes. A gzip bomb is
/// caught by the decoded cap, not the encoded one.
///
/// Stage 16 Phase 1, Rec 2: media gets a streaming-scale cap
/// (2 GiB) instead of the 10 MiB `Other` cap, which would
/// silently truncate any real audio/video file. This is an
/// interim bound, not a design: bodies are still buffered whole
/// today, so a 2 GiB media load still holds 2 GiB in memory —
/// true streaming delivery (Rec 12) replaces the buffer with a
/// chunk channel and the cap with a per-chunk / idle bound.
///
/// Stage 16 Phase 3, Rec 12: `Stream` (a `fetch()` whose body
/// is consumed as a `ReadableStream`, or an `EventSource`) gets
/// 1 GiB / 600 s — its own caps, not the 10 MiB / 20 s `Fetch`
/// limits that would kill any long-lived stream. The 10 MiB bound
/// still applies where a body is *buffered whole* (`.text()` /
/// `.json()` / `.blob()` / `.arrayBuffer()`), enforced in the
/// realm at the buffering point — the cap always protected memory,
/// and a streaming reader that never buffers is not that risk.
/// Backpressure is the real control: the chunk channel is bounded
/// (64 in flight), so a reader that stops reading stalls the
/// network read instead of growing memory.
pub fn byte_cap(destination: Destination) -> usize {
    const MIB: usize = 1024 * 1024;
    match destination {
        Destination::Image => 50 * MIB,
        Destination::Audio | Destination::Video => 2048 * MIB,
        Destination::Stream => 1024 * MIB,
        _ => 10 * MIB,
    }
}

/// Per-destination total timeout for a fetch (connect + headers +
/// body).
///
/// Stage 16 Phase 1, Rec 2: media gets 10 minutes instead of
/// 20 s — a progressive media load over a slow link legitimately
/// runs long, and the 20 s fetch timeout would kill it. Interim
/// like the cap above: Rec 12 replaces the total timeout for
/// streams with an idle timeout. `WebSocket` keeps the fetch
/// treatment (20 s) for the handshake only in the sense that the
/// WS connect path (`connect_websocket`) does not go through this
/// timeout at all — the handshake owns its own lifetime (a
/// connect timeout on the socket, then the socket lives until
/// close), so this function's `WebSocket` arm is unreachable in
/// practice and stays conservative.
///
/// Stage 16 Phase 3, Rec 12: `Stream` gets the media treatment
/// (600 s total). A per-chunk idle timeout is the follow-up —
/// the total bound still kills a stream that stalls for 10
/// minutes straight, which is the bound that matters for a hung
/// connection; an SSE stream that trickles inside the bound runs
/// until the server or the page closes it.
pub fn total_timeout(destination: Destination) -> Duration {
    match destination {
        Destination::Document => Duration::from_secs(30),
        Destination::Audio | Destination::Video | Destination::Stream => {
            Duration::from_secs(600)
        }
        _ => Duration::from_secs(20),
    }
}

/// The dedup key: same URL + destination + credentials + top-level
/// site is one fetch, fanned out to all waiters (the preload
/// scanner and the parser discovering the same URL must not double
/// the traffic).
type DedupKey = (String, Destination, CredentialsMode, String);

/// Record 105: the identity of one fetch in the shared scheduler —
/// (tab, per-tab request id). Each tab's worker mints request ids
/// from its own counter starting at 1, so the bare id collides
/// across tabs in broker mode (one scheduler serves every tab);
/// the pair is unambiguous. In direct mode each tab owns its
/// scheduler, so the tab half is constant there and nothing
/// changes.
type RequestKey = (u64, u64);

fn request_key(request: &ResourceRequest) -> RequestKey {
    (request.tab_id, request.request_id)
}

fn dedup_key(request: &ResourceRequest) -> DedupKey {
    (
        request.url.clone(),
        request.destination,
        request.credentials,
        request.top_level_site.clone(),
    )
}

/// The origin (scheme + authority) of a URL, for per-origin caps.
/// Unparseable URLs have no origin and never reach the scheduler
/// (they fail validation first).
fn origin_of_url(url: &str) -> String {
    pluto_ipc::origin_of(url)
}

struct Queued {
    request: ResourceRequest,
    cancel: CancellationToken,
    replies: Vec<mpsc::Sender<ResourceEvent>>,
    sequence: u64,
}

struct InFlight {
    cancel: CancellationToken,
    origin: String,
    priority: Priority,
    dedup_key: DedupKey,
    replies: Vec<mpsc::Sender<ResourceEvent>>,
}

struct SchedulerState {
    queue: Vec<Queued>,
    in_flight: HashMap<RequestKey, InFlight>,
    by_origin: HashMap<String, usize>,
    dedup: HashMap<DedupKey, RequestKey>,
    next_sequence: u64,
}

impl SchedulerState {
    fn new() -> Self {
        Self {
            queue: Vec::new(),
            in_flight: HashMap::new(),
            by_origin: HashMap::new(),
            dedup: HashMap::new(),
            next_sequence: 0,
        }
    }
}

/// The scheduler: shared client + shared state. Cloneable (all
/// state is behind `Arc`s); `ResourceLoader` owns one.
///
/// Stage 9 Rec 5 / 15: the scheduler also owns the security
/// policy consulted at the very front of every fetch — the HSTS
/// store, the HTTPS-only preference + exceptions, and the
/// referrer context for the current document. They live behind
/// plain `std::sync::Mutex`es (short critical sections, never
/// held across an await) and are shared with the `ResourceLoader`
/// so `pluto-browser` can load them from the profile and save
/// them back.
///
/// Stage 9 Rec 2: the scheduler also owns the CORS preflight cache
/// (5 s default, 7200 s cap), shared the same way.
pub struct Scheduler {
    state: Arc<Mutex<SchedulerState>>,
    client: HttpsClient,
    max_redirects: usize,
    hsts: Arc<std::sync::Mutex<HstsStore>>,
    https_only: Arc<std::sync::Mutex<HttpsOnly>>,
    referrer: Arc<std::sync::Mutex<ReferrerContext>>,
    preflight: Arc<PreflightCache>,
    // Stage 9 Rec 3: the cookie jar, shared across tabs via the
    // `SharedLoader` handle (Stage 11 Rec 5) — partitioned by
    // top-level site, so sharing never leaks one site's cookies
    // into another's partition.
    jar: Arc<std::sync::Mutex<CookieJar>>,
    // Stage 9 Rec 8: the current document's CSP policy
    // container, stored when the document response arrives and
    // cleared when the next navigation starts.
    csp: Arc<std::sync::Mutex<PolicySet>>,
    // Stage 9 Rec 12: the tracker blocker (Round 1 basic),
    // loaded from the profile list dir at construction and
    // refreshed in the background by the tab thread.
    blocker: Arc<std::sync::Mutex<Blocker>>,
    // M10 Rec 1: CSP violations recorded by the fetch gate, per
    // asking tab — drained by the loader's owner into the tab's
    // console (the broker in broker mode, the tab thread
    // in-process). A plain Vec behind a std Mutex: the gate runs
    // on fetch tasks, the drain runs on the shell / tab thread,
    // and neither side awaits while holding it.
    csp_violations: Arc<std::sync::Mutex<Vec<(u64, Violation)>>>,
    // Record 124 (M10 Rec 2): where violation reports go — the
    // resolved `report-uri` URLs + `report-to` group URLs from
    // the current document's policy (plus its
    // `Reporting-Endpoints` header), captured when the document
    // policy is stored and cleared at navigation start. The
    // report POSTs bypass the fetch pipeline entirely (reports
    // are exempt from CSP).
    report_endpoints: Arc<std::sync::Mutex<Vec<ReportEndpoint>>>,
    // Record 124: reports queued while no async runtime was
    // available (a sync caller recorded a violation) — drained
    // by the next `execute_fetch`, which always runs on a
    // runtime.
    pending_reports: Arc<std::sync::Mutex<Vec<PendingReport>>>,
    // Stage 10 Rec 1: the in-memory partitioned HTTP cache
    // (`cache.rs`), shared across tabs via the `SharedLoader`
    // handle (Stage 11 Rec 5); the key already carries the
    // partition, so sharing needs no key-scheme change. Sharing
    // across renderer *processes* is deferred to the M5 broker —
    // in-process, two loaders from one handle share one cache.
    cache: Arc<std::sync::Mutex<HttpCache>>,
}

/// One resolved CSP report endpoint (record 124, M10 Rec 2): the
/// URL to POST to, and which body shape it takes — `report-uri`
/// endpoints get the `{"csp-report": …}` body, `report-to`
/// endpoints the Reporting API envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportEndpoint {
    pub url: String,
    pub is_report_to: bool,
}

/// One violation report waiting for a runtime to send it
/// (record 124): the endpoint URL plus the already-built JSON
/// body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingReport {
    pub url: String,
    pub body: String,
}

/// The shared half of a loader (Stage 11 Rec 5, report §2.3):
/// the stores tabs share — HSTS, the tracker blocker, the cookie
/// jar, and the partitioned HTTP cache. One handle per process:
/// the shell owns it and hands a clone to each tab's worker, and
/// [`Scheduler::with_shared`] / [`ResourceLoader::from_shared`]
/// build per-tab loaders that clone these Arcs instead of
/// building private ones. CSP, referrer, HTTPS-only, the
/// preflight cache and the caps/dedup state stay per tab —
/// per-document state that must not leak across tabs.
///
/// Out-of-process reality: renderer children are separate
/// processes, so these Arcs cannot literally cross tabs — what
/// crosses processes is the profile-dir persistence (HSTS
/// persists to disk and is re-read per tab; cookies persist too
/// since Stage 13 Rec 9, `cookies.json` via the browser's
/// cookie store; the in-memory HTTP cache is per-process until
/// the M5 broker shares it). The handle is still the one
/// construction site for the shared stores, and the tests prove
/// the sharing semantics in-process: two loaders from one handle
/// see each other's cookies, HSTS entries and cache entries,
/// while the jar's partition keying keeps one top-level site's
/// cookies out of another's.
#[derive(Clone)]
pub struct SharedLoader {
    pub hsts: Arc<std::sync::Mutex<HstsStore>>,
    pub blocker: Arc<std::sync::Mutex<Blocker>>,
    pub jar: Arc<std::sync::Mutex<CookieJar>>,
    pub cache: Arc<std::sync::Mutex<HttpCache>>,
}

impl SharedLoader {
    pub fn new() -> Self {
        Self {
            hsts: Arc::new(std::sync::Mutex::new(HstsStore::new())),
            blocker: Arc::new(std::sync::Mutex::new(
                profile_list_dir()
                    .map(|dir| Blocker::load_from_dir(&dir))
                    .unwrap_or_default(),
            )),
            jar: Arc::new(std::sync::Mutex::new(CookieJar::new())),
            cache: Arc::new(std::sync::Mutex::new(HttpCache::new())),
        }
    }
}

impl Default for SharedLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub fn new(client: HttpsClient, max_redirects: usize) -> Self {
        Self::with_shared(client, max_redirects, &SharedLoader::new())
    }

    /// Build a per-tab scheduler sharing the stores of `shared`
    /// (Stage 11 Rec 5): HSTS, blocker, cookie jar and HTTP cache
    /// are the handle's Arcs; CSP, referrer, HTTPS-only, the
    /// preflight cache and the caps/dedup state are private to
    /// this tab.
    pub fn with_shared(
        client: HttpsClient,
        max_redirects: usize,
        shared: &SharedLoader,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(SchedulerState::new())),
            client,
            max_redirects,
            hsts: Arc::clone(&shared.hsts),
            https_only: Arc::new(std::sync::Mutex::new(HttpsOnly::new())),
            referrer: Arc::new(std::sync::Mutex::new(ReferrerContext::new())),
            preflight: Arc::new(PreflightCache::new()),
            jar: Arc::clone(&shared.jar),
            csp: Arc::new(std::sync::Mutex::new(PolicySet::new())),
            blocker: Arc::clone(&shared.blocker),
            csp_violations: Arc::new(std::sync::Mutex::new(Vec::new())),
            report_endpoints: Arc::new(std::sync::Mutex::new(Vec::new())),
            pending_reports: Arc::new(std::sync::Mutex::new(Vec::new())),
            cache: Arc::clone(&shared.cache),
        }
    }

    /// The HSTS store consulted at the front of the pipeline.
    pub fn hsts_store(&self) -> Arc<std::sync::Mutex<HstsStore>> {
        Arc::clone(&self.hsts)
    }

    /// The HTTPS-only preference + per-site exceptions.
    pub fn https_only(&self) -> Arc<std::sync::Mutex<HttpsOnly>> {
        Arc::clone(&self.https_only)
    }

    /// The referrer context for the current document.
    pub fn referrer_context(&self) -> Arc<std::sync::Mutex<ReferrerContext>> {
        Arc::clone(&self.referrer)
    }

    /// The CORS preflight cache (Stage 9 Rec 2).
    pub fn preflight_cache(&self) -> Arc<PreflightCache> {
        Arc::clone(&self.preflight)
    }

    /// The cookie jar for this loader (Stage 9 Rec 3).
    pub fn jar(&self) -> Arc<std::sync::Mutex<CookieJar>> {
        Arc::clone(&self.jar)
    }

    /// The current document's CSP policy container (Stage 9
    /// Rec 8): empty until a document response stores one.
    pub fn csp_policies(&self) -> Arc<std::sync::Mutex<PolicySet>> {
        Arc::clone(&self.csp)
    }

    /// The tracker blocker for this loader (Stage 9 Rec 12,
    /// Round 1 basic).
    pub fn blocker(&self) -> Arc<std::sync::Mutex<Blocker>> {
        Arc::clone(&self.blocker)
    }

    /// CSP violations recorded by the fetch gate (M10 Rec 1):
    /// `(tab_id, violation)` pairs, oldest first. The drain is
    /// `ResourceLoader::drain_csp_violations`.
    pub fn csp_violations(&self) -> Arc<std::sync::Mutex<Vec<(u64, Violation)>>> {
        Arc::clone(&self.csp_violations)
    }

    /// Record one CSP violation against the tab that asked (M10
    /// Rec 1): the fetch gate is the only place `Violation`
    /// records are produced, and the loader's owner drains them
    /// into the tab's console (see
    /// `ResourceLoader::drain_csp_violations`).
    ///
    /// Record 124 (M10 Rec 2): recording ALSO sends the violation
    /// report to every captured endpoint (enforce and report-only
    /// alike — both report). The POST bypasses the fetch pipeline
    /// entirely (reports are exempt from CSP, the blocker, and
    /// HSTS): a raw client request, fire-and-forget. When no
    /// async runtime is available (a sync caller), the report is
    /// queued for the next `execute_fetch` instead — never lost,
    /// never panicking.
    pub(crate) fn record_csp_violation(&self, tab_id: u64, violation: Violation) {
        self.csp_violations
            .lock()
            .unwrap()
            .push((tab_id, violation.clone()));
        let endpoints = self.report_endpoints.lock().unwrap().clone();
        if endpoints.is_empty() {
            return;
        }
        for endpoint in endpoints {
            let body = if endpoint.is_report_to {
                violation.report_to_json()
            } else {
                violation.report_json()
            };
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    let client = self.client.clone();
                    let url = endpoint.url.clone();
                    handle.spawn(async move {
                        send_csp_report(&client, &url, body).await;
                    });
                }
                Err(_) => {
                    self.pending_reports.lock().unwrap().push(PendingReport {
                        url: endpoint.url,
                        body,
                    });
                }
            }
        }
    }

    /// Replace the captured report endpoints (record 124): called
    /// when a document response stores its policy — the endpoints
    /// come from that policy's `report-uri` / `report-to` plus the
    /// response's `Reporting-Endpoints` header (see
    /// [`resolve_report_endpoints`]).
    pub(crate) fn set_report_endpoints(&self, endpoints: Vec<ReportEndpoint>) {
        *self.report_endpoints.lock().unwrap() = endpoints;
    }

    /// Clear the captured report endpoints (record 124): called
    /// when a navigation starts, next to the policy-container
    /// clear — the old document's endpoints must not report the
    /// new document's violations.
    pub(crate) fn clear_report_endpoints(&self) {
        self.report_endpoints.lock().unwrap().clear();
    }

    /// Drain reports queued while no runtime was available and
    /// send them (record 124): called at the top of every
    /// `execute_fetch`, which always runs on a runtime. A report
    /// whose send cannot start (still no runtime — a caller
    /// outside one) stays queued.
    pub(crate) fn drain_pending_reports(&self) {
        let queued: Vec<PendingReport> =
            std::mem::take(&mut *self.pending_reports.lock().unwrap());
        if queued.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            *self.pending_reports.lock().unwrap() = queued;
            return;
        };
        for report in queued {
            let client = self.client.clone();
            handle.spawn(async move {
                send_csp_report(&client, &report.url, report.body).await;
            });
        }
    }

    /// The in-memory partitioned HTTP cache for this loader
    /// (Stage 10 Rec 1). Tests use it to set a small byte cap
    /// (LRU eviction) and to read hit/miss statistics.
    pub fn http_cache(&self) -> Arc<std::sync::Mutex<HttpCache>> {
        Arc::clone(&self.cache)
    }

    /// Cache hit / miss / store / revalidation counts.
    pub fn cache_stats(&self) -> crate::cache::CacheStats {
        self.cache.lock().unwrap().stats()
    }

    /// Front-of-pipeline secure upgrade (Stage 9 Rec 5): HSTS
    /// first, then HTTPS-only for hosts with no HSTS entry. Runs
    /// BEFORE the mixed-content gate and before CSP sees the URL,
    /// so an HSTS host's `http` subresource is upgraded, not
    /// blocked as mixed content. Returns true when the URL was
    /// rewritten by HTTPS-only (not HSTS) — the caller maps a
    /// later failure of a top-level navigation to
    /// [`NetError::HttpsOnlyFailed`].
    fn apply_secure_upgrade(&self, url: &mut Uri) -> bool {
        if url.scheme_str() != Some("http") {
            return false;
        }
        let now = SystemTime::now();
        if let Some(rewritten) = self.hsts.lock().unwrap().rewrite_http_uri(url, now) {
            *url = rewritten;
            return false;
        }
        if let Some(rewritten) = self.https_only.lock().unwrap().rewrite_http_uri(url) {
            *url = rewritten;
            return true;
        }
        false
    }

    /// Record an STS header from a response received over a secure
    /// transport with no TLS errors (RFC 6797 §8.1). Called for
    /// every response — including redirect responses — as soon as
    /// the headers arrive; a transport failure never reaches here,
    /// so reaching here *is* the error-free signal. Only the first
    /// STS header is processed (`HeaderMap::get` returns it).
    fn record_hsts(&self, url: &Uri, headers: &header::HeaderMap) {
        let Some(host) = url.host() else {
            return;
        };
        let value = headers
            .get(header::STRICT_TRANSPORT_SECURITY)
            .and_then(|v| v.to_str().ok());
        self.hsts
            .lock()
            .unwrap()
            .record(host, true, value, SystemTime::now());
    }

    /// A document response (not a redirect) arrived: it becomes
    /// the referrer context's document, and its `Referrer-Policy`
    /// header — or the default when it carries none — becomes the
    /// policy in effect for it. A later `<meta name="referrer">`
    /// during the parse overrides this (last one seen wins).
    fn note_document_response(&self, url: &Uri, headers: &header::HeaderMap) {
        let mut ctx = self.referrer.lock().unwrap();
        ctx.document_url = Some(url.to_string());
        ctx.policy = headers
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok())
            .and_then(ReferrerPolicy::parse)
            .unwrap_or_default();
    }

    /// Submit a resource ask. Returns the event receiver; the
    /// terminal event (`Done`, `Error` or `Cancelled`) always
    /// arrives exactly once. `cancel` is the caller's token — the
    /// fetch is cancelled when it is cancelled (explicitly).
    pub async fn submit(
        self: &Arc<Self>,
        request: ResourceRequest,
        cancel: CancellationToken,
    ) -> mpsc::Receiver<ResourceEvent> {
        eprintln!("[pluto-broker] scheduler submit id={} url={}", request.request_id, request.url);
        let (reply_tx, reply_rx) = mpsc::channel(EVENT_CHANNEL_CAP);
        let key = dedup_key(&request);
        let mut state = self.state.lock().await;
        // Dedup: an identical request already in flight gets a
        // second waiter instead of a second fetch.
        if let Some(&primary) = state.dedup.get(&key)
            && let Some(entry) = state.in_flight.get_mut(&primary)
        {
            entry.replies.push(reply_tx);
            return reply_rx;
        }
        // …or already queued.
        if let Some(queued) = state
            .queue
            .iter_mut()
            .find(|q| dedup_key(&q.request) == key)
        {
            queued.replies.push(reply_tx);
            return reply_rx;
        }
        if state.queue.len() >= MAX_QUEUED {
            drop(state);
            let _ = reply_tx
                .send(ResourceEvent::Error {
                    request_id: request.request_id,
                    code: "too_many_queued".to_string(),
                    reason: "scheduler queue is full".to_string(),
                })
                .await;
            return reply_rx;
        }
        let sequence = state.next_sequence;
        state.next_sequence += 1;
        state.queue.push(Queued {
            request,
            cancel,
            replies: vec![reply_tx],
            sequence,
        });
        self.pump(&mut state);
        reply_rx
    }

    /// Cancel a queued or in-flight request by (tab, id). A queued
    /// ask is answered `Cancelled` at once; an in-flight one has
    /// its token cancelled and the fetch task sends `Cancelled`
    /// itself. The tab half matters: two tabs mint the same bare
    /// id, and cancelling one tab's fetch must never cancel the
    /// other's (record 105).
    pub async fn cancel(self: &Arc<Self>, tab_id: u64, request_id: u64) {
        let key = (tab_id, request_id);
        let mut state = self.state.lock().await;
        if let Some(pos) = state.queue.iter().position(|q| {
            q.request.tab_id == tab_id && q.request.request_id == request_id
        }) {
            let queued = state.queue.remove(pos);
            let replies = queued.replies;
            drop(state);
            send_all(replies, ResourceEvent::Cancelled { request_id }).await;
            return;
        }
        if let Some(entry) = state.in_flight.get(&key) {
            entry.cancel.cancel();
        }
    }

    /// Start queued work while the caps allow. Scans in priority
    /// order and starts the first startable ask, skipping (not
    /// blocking on) asks whose origin is saturated — a slow origin
    /// must not head-block the queue. Delayable asks (Low/VeryLow)
    /// start only when no non-delayable ask is queued or in flight
    /// for their origin.
    fn pump(self: &Arc<Self>, state: &mut SchedulerState) {
        state.queue.sort_by(|a, b| {
            a.request
                .priority
                .cmp(&b.request.priority)
                .then_with(|| a.sequence.cmp(&b.sequence))
        });
        let mut i = 0;
        while i < state.queue.len() {
            if state.in_flight.len() >= MAX_IN_FLIGHT_TOTAL {
                return;
            }
            let queued = &state.queue[i];
            if queued.cancel.is_cancelled() {
                let queued = state.queue.remove(i);
                let request_id = queued.request.request_id;
                let replies = queued.replies;
                tokio::spawn(async move {
                    send_all(replies, ResourceEvent::Cancelled { request_id }).await;
                });
                continue;
            }
            let origin = origin_of_url(&queued.request.url);
            if state.by_origin.get(&origin).copied().unwrap_or(0) >= MAX_IN_FLIGHT_PER_ORIGIN {
                i += 1;
                continue;
            }
            if queued.request.priority.is_delayable() && origin_has_non_delayable(state, &origin) {
                i += 1;
                continue;
            }
            let queued = state.queue.remove(i);
            self.start(state, queued);
            // Do not advance: the next ask shifted into place.
        }
    }

    fn start(self: &Arc<Self>, state: &mut SchedulerState, queued: Queued) {
        let origin = origin_of_url(&queued.request.url);
        *state.by_origin.entry(origin.clone()).or_insert(0) += 1;
        let child = queued.cancel.child_token();
        let key = dedup_key(&queued.request);
        state
            .dedup
            .insert(key.clone(), request_key(&queued.request));
        state.in_flight.insert(
            request_key(&queued.request),
            InFlight {
                cancel: child.clone(),
                origin,
                priority: queued.request.priority,
                dedup_key: key,
                replies: queued.replies,
            },
        );
        let scheduler = Arc::clone(self);
        let request = queued.request;
        tokio::spawn(async move {
            run_fetch(&scheduler, &request, &child).await;
            scheduler.finish(request_key(&request)).await;
        });
    }

    /// A fetch ended (any outcome): release its caps and dedup
    /// entry, then pump the queue.
    async fn finish(self: &Arc<Self>, key: RequestKey) {
        let mut state = self.state.lock().await;
        if let Some(entry) = state.in_flight.remove(&key) {
            if let Some(count) = state.by_origin.get_mut(&entry.origin) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.by_origin.remove(&entry.origin);
                }
            }
            state.dedup.remove(&entry.dedup_key);
        }
        self.pump(&mut state);
    }

    /// Send one event to every waiter of `key` (the primary's
    /// (tab, id) — deduped waiters from other tabs are fanned out
    /// from the primary's entry, and their serve tasks re-tag the
    /// events to their own ids). Returns false when nobody is
    /// listening anymore (the fetch should stop: its bytes have
    /// no consumer). Dead senders are pruned.
    async fn emit(&self, key: RequestKey, event: ResourceEvent) -> bool {
        let senders = {
            let state = self.state.lock().await;
            match state.in_flight.get(&key) {
                Some(entry) => entry.replies.clone(),
                None => return false,
            }
        };
        if senders.is_empty() {
            return false;
        }
        let mut alive = Vec::with_capacity(senders.len());
        for sender in senders {
            match sender.send(event.clone()).await {
                Ok(()) => alive.push(sender),
                Err(_) => { /* receiver dropped: prune it */ }
            }
        }
        if alive.is_empty() {
            return false;
        }
        let mut state = self.state.lock().await;
        if let Some(entry) = state.in_flight.get_mut(&key) {
            entry.replies = alive;
        }
        true
    }
}

fn origin_has_non_delayable(state: &SchedulerState, origin: &str) -> bool {
    state
        .queue
        .iter()
        .any(|q| !q.request.priority.is_delayable() && origin_of_url(&q.request.url) == origin)
        || state
            .in_flight
            .values()
            .any(|f| !f.priority.is_delayable() && f.origin == origin)
}

/// Send one event to every sender, ignoring dropped receivers.
async fn send_all(senders: Vec<mpsc::Sender<ResourceEvent>>, event: ResourceEvent) {
    for sender in senders {
        let _ = sender.send(event.clone()).await;
    }
}

/// Run one fetch to completion, emitting its events. The terminal
/// event is always sent (unless nobody is listening): `Done` comes
/// from `execute_fetch`, `Error`/`Cancelled` from here.
async fn run_fetch(
    scheduler: &Arc<Scheduler>,
    request: &ResourceRequest,
    cancel: &CancellationToken,
) {
    eprintln!("[pluto-broker] run_fetch start id={} url={}", request.request_id, request.url);
    let total = total_timeout(request.destination);
    let outcome = tokio::time::timeout(total, execute_fetch(scheduler, request, cancel)).await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            if matches!(e, NetError::Cancelled) {
                let delivered = scheduler
                    .emit(
                        request_key(request),
                        ResourceEvent::Cancelled {
                            request_id: request.request_id,
                        },
                    )
                    .await;
                eprintln!("[pluto-broker] run_fetch error emit id={} cancelled delivered={}", request.request_id, delivered);
            } else {
                let code = e.code().to_string();
                let reason = e.to_string();
                let delivered = scheduler
                    .emit(
                        request_key(request),
                        ResourceEvent::Error {
                            request_id: request.request_id,
                            code: code.clone(),
                            reason,
                        },
                    )
                    .await;
                eprintln!("[pluto-broker] run_fetch error emit id={} code={} delivered={} reason={}", request.request_id, code, delivered, e);
            }
        }
        Err(_) => {
            eprintln!("[pluto-broker] run_fetch timeout id={} after {:?}", request.request_id, total);
            let delivered = scheduler
                .emit(
                    request_key(request),
                    ResourceEvent::Error {
                        request_id: request.request_id,
                        code: "timeout".to_string(),
                        reason: format!("fetch timed out after {total:?}"),
                    },
                )
                .await;
            eprintln!("[pluto-broker] run_fetch timeout emit id={} delivered={}", request.request_id, delivered);
        }
    }
}

/// CSP pre-request check (Stage 9 Rec 8): the current
/// document's policy container gates the fetch by destination
/// directive (`default-src` / `script-src` / `style-src` /
/// `img-src` / `connect-src` / `font-src` / … via
/// [`directive_for_destination`]). A `false` blocks the fetch —
/// a network error, no request sent. It slots in BEFORE CORS per
/// the frozen gate order (HSTS/mixed → blocker → CSP fetch →
/// CORS → cache → network) and runs on every redirect hop too,
/// against the hop URL.
///
/// Navigations carry no fetch directive (`directive_for_destination`
/// returns `None` for `Document`) and always pass here:
/// `frame-ancestors` has no call site yet — iframes don't render,
/// so there is no framed document to check against an ancestor
/// chain. `base-uri` / `form-action` likewise have no call site
/// yet (no `<base>` handling in the parser, no forms until M5).
///
/// With no policy stored (no document response yet, or a document
/// with no CSP headers) every fetch passes — a policy container's
/// CSP list "is empty unless otherwise specified", so there is no
/// implicit policy. Do NOT invent a default `default-src 'self'`.
///
/// Deliberately NOT here, per the report:
/// * no `block-all-mixed-content` — Mixed Content L2 renders it
///   obsolete ("all mixed content is now blocked if it can't be
///   autoupgraded"); parse-and-ignore at most, never enforce;
/// * no report sending — `Violation` records are console-report
///   only in v1 (no `report-uri` / `report-to` network sends).
///
/// Stage 16 Phase 3 (Rec 11): `pub(crate)` so the WebSocket
/// connect path (`websocket.rs`) can run the same pre-request CSP
/// check as the fetch path — one gate, not two copies.
pub(crate) fn csp_pre_request_check(
    scheduler: &Scheduler,
    request: &ResourceRequest,
    url: &str,
) -> bool {
    let Some(directive) = directive_for_destination(request.destination) else {
        return true;
    };
    let policies_arc = scheduler.csp_policies();
    let policies = policies_arc.lock().unwrap();
    if policies.is_empty() {
        return true;
    }
    // `request.origin` is the document origin — the `'self'`
    // against which source expressions match.
    let origin = Origin::from_url(&request.origin);
    // M10 Rec 1: record the violations before deciding — the
    // enforce one when the fetch is refused, and the report-only
    // ones either way (they never block, so they are recorded
    // even when the fetch goes ahead). `document_url` is the
    // document origin: the request does not carry the full
    // document URL, so the origin stands in for it.
    let document_url = request.top_level_site.as_str();
    let mut allowed = true;
    // Record 124 + CSP strict-dynamic record: the element's
    // metadata rides the decision — a hash source matching
    // `integrity`, a nonce source matching `nonce`, or
    // propagated `'strict-dynamic'` trust (`csp_trusted`, set
    // when a trusted script dynamically inserted this one)
    // allows the fetch, enforce and report-only alike. Under
    // `'strict-dynamic'` these are the only ways in: host
    // sources are ignored, so a nonce'd first-party script
    // (YouTube/Bing) was refused outright before the nonce
    // threaded through.
    let element = crate::csp::FetchElement {
        integrity: request.integrity.as_deref(),
        nonce: request.nonce.as_deref(),
        trusted: request.csp_trusted,
    };
    if let Some(violation) =
        policies.check_violation(directive, url, &origin, document_url, element)
    {
        scheduler.record_csp_violation(request.tab_id, violation);
        allowed = false;
    }
    for violation in
        policies.report_only_violations(directive, url, &origin, document_url, element)
    {
        scheduler.record_csp_violation(request.tab_id, violation);
    }
    allowed
}

/// The CSP post-request check (record 124, M10 Rec 2): re-check
/// the response's FINAL URL against the policy, at response
/// delivery. The pre-request check runs on the URL as written —
/// but the HSTS / HTTPS-only upgrade rewrites a redirect hop's
/// URL AFTER its hop check (and only the initial URL is upgraded
/// before its check), so the URL actually fetched can differ
/// from every URL checked. A final URL the policy refuses is a
/// network error, exactly as if the pre-request check had
/// refused it — this is the safety net for that divergence, not
/// a second opinion: when the checks agree (the common case) it
/// is a no-op re-check. Report-only violations are recorded
/// either way. `false` blocks the response.
pub(crate) fn csp_post_request_check(
    scheduler: &Scheduler,
    request: &ResourceRequest,
    final_url: &str,
) -> bool {
    let Some(directive) = directive_for_destination(request.destination) else {
        return true;
    };
    let policies_arc = scheduler.csp_policies();
    let policies = policies_arc.lock().unwrap();
    if policies.is_empty() {
        return true;
    }
    let origin = Origin::from_url(&request.origin);
    let document_url = request.top_level_site.as_str();
    // Same element metadata as the pre-request check (record
    // 124 + CSP strict-dynamic record): a nonce/trusted script
    // redirected to its final URL must not be refused at
    // delivery for lacking a URL match strict-dynamic ignores.
    let element = crate::csp::FetchElement {
        integrity: request.integrity.as_deref(),
        nonce: request.nonce.as_deref(),
        trusted: request.csp_trusted,
    };
    let mut allowed = true;
    if let Some(violation) =
        policies.check_violation(directive, final_url, &origin, document_url, element)
    {
        scheduler.record_csp_violation(request.tab_id, violation);
        allowed = false;
    }
    for violation in
        policies.report_only_violations(directive, final_url, &origin, document_url, element)
    {
        scheduler.record_csp_violation(request.tab_id, violation);
    }
    allowed
}

/// Resolve the document's report endpoints from its stored
/// policy plus its `Reporting-Endpoints` header (record 124,
/// M10 Rec 2): every `report-uri` URL as-is, and every
/// `report-to` group name resolved through the header's JSON
/// (`{"group": {"url": "https://…"}}`). A group with no header
/// entry, or a malformed header, contributes nothing — reporting
/// degrades silently, never blocks the fetch.
pub(crate) fn resolve_report_endpoints(
    policies: &PolicySet,
    headers: &header::HeaderMap,
) -> Vec<ReportEndpoint> {
    let mut out: Vec<ReportEndpoint> = policies
        .report_uris()
        .into_iter()
        .map(|url| ReportEndpoint {
            url,
            is_report_to: false,
        })
        .collect();
    let groups = policies.report_tos();
    if !groups.is_empty() {
        let endpoints_json: Option<serde_json::Value> = headers
            .get("reporting-endpoints")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| serde_json::from_str(s).ok());
        if let Some(json) = endpoints_json {
            for group in groups {
                if let Some(url) = json
                    .get(&group)
                    .and_then(|g| g.get("url"))
                    .and_then(|u| u.as_str())
                {
                    out.push(ReportEndpoint {
                        url: url.to_string(),
                        is_report_to: true,
                    });
                }
            }
        }
    }
    out
}

/// POST one violation report (record 124, M10 Rec 2):
/// fire-and-forget over the raw client — no CSP gate, no blocker,
/// no HSTS, no redirect following (a report endpoint that
/// redirects is not followed; the report is simply lost). A
/// transport failure is logged, never fatal. `url` is trusted
/// here: it came from the document's own policy / endpoints
/// header, and the POST carries only the violation JSON.
async fn send_csp_report(client: &HttpsClient, url: &str, body: String) {
    let Ok(uri) = url.parse::<Uri>() else {
        return;
    };
    let Ok(request) = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/csp-report")
        .body(Full::new(Bytes::from(body)))
    else {
        return;
    };
    if let Err(e) = client.request(request).await {
        eprintln!("[pluto] CSP report send failed to {url}: {e}");
    }
}

/// The CORS pre-request decision (Stage 9 Rec 2): runs before any
/// network traffic for the actual request.
///
/// * `SameOrigin` mode to another origin fails here — the M4
///   refusal, kept as the fallback for a request the CORS code
///   cannot classify (fail closed, never fail open).
/// * `Cors` mode to another origin: an opaque request origin can
///   never pass a CORS check, so it fails here; otherwise the
///   request is classified and, when it needs a preflight, the
///   cache is consulted first and a missing entry is fetched
///   (OPTIONS round-trip) and stored. On preflight failure the
///   whole fetch returns a network error and the preflight cache
///   entries for the request are cleared.
/// * `Navigate` / `NoCors` need no pre-request CORS decision
///   (their response handling — including the opaque filter for a
///   `no-cors` fetch() — runs after the headers arrive).
///
/// The wire carries the real method and headers
/// (`ResourceRequest.method` / `.headers`, threaded from
/// `fetch()` `init` — Stage 9 Rec 2), so a script-set `PUT` /
/// `Authorization` / `Content-Type: application/json`
/// classifies as non-simple and fires a preflight on live
/// traffic; the `service.rs` live-traffic test proves the
/// OPTIONS round-trip end to end (M10 Rec 1).
async fn cors_pre_request(
    scheduler: &Arc<Scheduler>,
    request: &ResourceRequest,
    url: &Uri,
) -> Result<(), NetError> {
    let request_origin = Origin::from_url(&request.origin);
    let url_origin = Origin::from_url(&url.to_string());
    let same_origin = request_origin.is_same_origin(&url_origin);
    match request.mode {
        RequestMode::Navigate | RequestMode::NoCors => Ok(()),
        RequestMode::SameOrigin => {
            if same_origin {
                Ok(())
            } else {
                Err(NetError::CorsBlocked(format!(
                    "same-origin fetch to cross-origin URL {url}"
                )))
            }
        }
        RequestMode::Cors => {
            if same_origin {
                return Ok(());
            }
            if request_origin.is_opaque() {
                return Err(NetError::CorsBlocked(
                    "opaque origin cannot make a CORS request".to_string(),
                ));
            }
            // Stage 9 Rec 2: the preflight classifies the ACTUAL
            // request method + headers — a script-set `PUT`,
            // `Authorization`, or `Content-Type: application/json`
            // is what forces a preflight, so the request must
            // carry them (they ride `ResourceRequest` now).
            let classification =
                classify_request_headers(&request.method, &request.headers)
                    .map_err(NetError::CorsBlocked)?;
            if !classification.needs_preflight {
                return Ok(());
            }
            let credentials_include = request.credentials == CredentialsMode::Include;
            let key = PreflightCacheKey {
                partition_key: request.top_level_site.clone(),
                origin: request_origin.serialize(),
                url: url.to_string(),
                credentials_include,
                method: request.method.clone(),
                headers: classification.unsafe_headers.clone(),
            };
            if scheduler.preflight_cache().lookup(&key) {
                return Ok(());
            }
            match run_preflight(
                &scheduler.client,
                &request_origin,
                url,
                &request.method,
                &classification.unsafe_headers,
                request.credentials,
            )
            .await
            {
                Ok(max_age) => {
                    scheduler.preflight_cache().store(key, max_age);
                    Ok(())
                }
                Err(reason) => {
                    scheduler.preflight_cache().clear_for_request(
                        &request.top_level_site,
                        &request_origin.serialize(),
                        &url.to_string(),
                        credentials_include,
                    );
                    Err(NetError::CorsBlocked(reason))
                }
            }
        }
    }
}

/// The fetch itself: gates, redirect chain, headers, streaming
/// body with decoding and caps. Emits `ResponseHeaders`, `BodyChunk`s
/// and `Done`; any error returns early and `run_fetch` emits the
/// terminal `Error`/`Cancelled`.
async fn execute_fetch(
    scheduler: &Arc<Scheduler>,
    request: &ResourceRequest,
    cancel: &CancellationToken,
) -> Result<(), NetError> {
    // Record 124: send any violation reports queued while no
    // runtime was available — this always runs on a runtime.
    scheduler.drain_pending_reports();
    let mut current: Uri = request
        .url
        .parse()
        .map_err(|_| NetError::InvalidUrl(request.url.clone()))?;
    if !matches!(current.scheme_str(), Some("http") | Some("https")) {
        return Err(NetError::InvalidUrl(request.url.clone()));
    }
    // Stage 9 Rec 5, front of the pipeline: HSTS / HTTPS-only
    // rewrite BEFORE the mixed-content gate (and before CSP sees
    // the URL). `https_only_rewrote` tracks whether the initial
    // URL was rewritten by HTTPS-only, so a later failure of a
    // top-level navigation maps to `HttpsOnlyFailed`.
    let mut https_only_rewrote = scheduler.apply_secure_upgrade(&mut current);
    // Record 124 (M10 Rec 2): the last URL the CSP pre-request
    // check evaluated, if it evaluated one at all. The
    // post-request check is the safety net for a final URL the
    // hop check never saw (an HSTS / HTTPS-only upgrade, or a
    // mixed-content upgrade, rewrote it after the check) — when
    // the final URL IS the checked URL, re-running the check
    // would record the same violation a second time (a
    // report-only policy allows the fetch, so both checks fire).
    // Document navigations never get a pre-request check
    // (`directive_for_destination(Document)` is None), so their
    // post-request check always runs.
    let csp_applies = directive_for_destination(request.destination).is_some();
    let mut csp_checked_url: Option<String> = None;
    eprintln!("[pluto-broker] gate hsts ok id={} url={}", request.request_id, current);
    // Stage 9 Rec 8: a navigation starts a fresh document — the
    // previous document's policy container must not govern this
    // fetch or its subresources; the new policy is stored when
    // the document response arrives (below). Subresource fetches
    // of the old document are cancelled on navigation, so the
    // only fetch that can race the clear is already dying.
    if request.destination == Destination::Document {
        *scheduler.csp_policies().lock().unwrap() = PolicySet::new();
        // Record 124: the old document's report endpoints go with
        // its policy — a navigation must not report the new
        // document's violations to the old document's collector.
        scheduler.clear_report_endpoints();
    }
    // Stage 9 Rec 8: `upgrade-insecure-requests` from the current
    // document's policy upgrades this fetch's mixed-content gate
    // (the request flag is what the tab thread set). For a
    // navigation the stored policy was just cleared, so the old
    // document's UIR cannot leak into the new one.
    let upgrade_insecure_requests = request.upgrade_insecure_requests
        || scheduler
            .csp_policies()
            .lock()
            .unwrap()
            .upgrade_insecure_requests();
    // Mixed-content gate on the initial URL (and again per hop).
    // The initiator rides `ResourceRequest.is_imageset`, threaded
    // from the preload scanner's `from: "imageset"` label through
    // `page.rs::subresource_request` (Stage 9 Rec 2/6): an
    // imageset image BLOCKS on a secure page, never auto-upgrades.
    // The CORS-mode half is live too: `request.mode` rides the
    // wire.
    current = match mixed_content_decision(
        &request.origin,
        &current,
        request.destination,
        upgrade_insecure_requests,
        request.mode,
        if request.is_imageset {
            Initiator::Imageset
        } else {
            Initiator::Normal
        },
    ) {
        MixedContentDecision::Allow => current,
        MixedContentDecision::Block => {
            return Err(NetError::MixedContentBlocked(request.url.clone()));
        }
        MixedContentDecision::Upgrade(upgraded) => upgraded,
    };
    eprintln!("[pluto-broker] gate mixed ok id={} url={}", request.request_id, current);
    // Blocker (Stage 9 Rec 12, Round 1 basic): EasyList /
    // EasyPrivacy network rules, before CSP per the frozen gate
    // order. An empty blocker (no lists on disk yet) allows
    // everything — never blocks page loads. The matched rule is
    // copied out while the lock is held; the error carries the
    // list, line, and pattern for the status line. A `$redirect`
    // rule (Round 3, M10 Rec 10) is answered with the named
    // built-in resource instead of an error — except for
    // documents (a redirected document would show an empty
    // page with no explanation) and unknown resource names
    // (fail closed: a plain block). The synthetic response is
    // browser-generated, so it skips the rest of the gates
    // (CSP / CORS / cache): a content script is exempt from
    // page CSP in every real browser, and the redirect
    // resource is the browser's own bytes, not the network's.
    {
        let blocker_arc = scheduler.blocker();
        let outcome = {
            let blocker = blocker_arc.lock().unwrap();
            blocker
                .is_blocked(
                    &current.to_string(),
                    request.destination,
                    &request.top_level_site,
                )
                .map(|rule| {
                    // A `$redirect` rides the matched rule; the
                    // name is copied out while the lock is held
                    // so the guard is dropped before any await
                    // below (a std `MutexGuard` is not `Send`).
                    let redirect = if request.destination != Destination::Document {
                        rule.redirect.clone()
                    } else {
                        None
                    };
                    (
                        redirect,
                        format!("{:?}:{}: {}", rule.source, rule.line, rule.pattern),
                    )
                })
        };
        if let Some((redirect, text)) = outcome {
            if let Some(name) = redirect
                && let Some((content_type, body)) = crate::blocker::redirect_resource(&name)
            {
                return serve_redirect(scheduler, request, &current, content_type, body).await;
            }
            return Err(NetError::BlockedByFilter(text));
        }
    }
    eprintln!("[pluto-broker] gate blocker ok id={}", request.request_id);
    // Frozen gate order (Stage 5): HSTS/mixed → blocker → CSP fetch
    // → CORS → cache → network. The blocker gate ran above; the
    // cache gate runs after CORS, below.
    //
    // CSP pre-request check (Stage 9 Rec 8): the current
    // document's policy container gates the fetch by destination
    // directive. It slots in BEFORE CORS and runs on every
    // redirect hop too (the hop path calls it again below, with
    // the hop URL).
    if !csp_pre_request_check(scheduler, request, &current.to_string()) {
        return Err(NetError::CorsBlocked(
            "CSP pre-request check refused the fetch".to_string(),
        ));
    }
    if csp_applies {
        csp_checked_url = Some(current.to_string());
    }
    eprintln!("[pluto-broker] gate csp ok id={}", request.request_id);
    eprintln!("[pluto-broker] gate cors start id={}", request.request_id);
    cors_pre_request(scheduler, request, &current).await?;
    eprintln!("[pluto-broker] gate cors ok id={}", request.request_id);
    // Cache (Stage 10 Rec 1): the last gate before the network,
    // per the frozen order (HSTS/mixed → blocker → CSP → CORS →
    // cache → network). The blocker already ran above, so a
    // blocked resource is neither served from cache nor cached.
    // Only `GET` asks consult the cache (a non-GET script fetch
    // must not be served a cached GET response — the wire method
    // is the script-declared method for a CORS fetch, GET
    // otherwise). A fresh hit is served here and returns — no network traffic, no re-layout, no style
    // re-resolution: the consumer sees the same event shape as
    // a network fetch. A stale entry with a validator becomes
    // the conditional request below; anything else fetches
    // unconditionally.
    let effective_headers =
        cache_request_headers(request, scheduler, &current.to_string());
    let mut revalidate: Option<CachedEntry> = None;
    if request.method.eq_ignore_ascii_case("GET") {
        // The lock is scoped to this block: the guard must be
        // dropped before the `await` in `serve_cached` below —
        // a `std::sync::MutexGuard` held across an await makes
        // the fetch future non-`Send` (and would block every
        // other fetch on this scheduler for the whole serve).
        let outcome = {
            let cache_arc = scheduler.http_cache();
            let mut cache = cache_arc.lock().unwrap();
            cache.lookup(
                &request.top_level_site,
                &request.method,
                &current.to_string(),
                &effective_headers,
            )
        };
        match outcome {
            Lookup::Fresh(entry) => {
                eprintln!("[pluto-broker] cache lookup id={} fresh", request.request_id);
                return serve_cached(scheduler, request, &current, &entry).await;
            }
            Lookup::Stale(entry) => {
                eprintln!("[pluto-broker] cache lookup id={} stale", request.request_id);
                revalidate = Some(entry)
            }
            Lookup::Miss => {
                eprintln!("[pluto-broker] cache lookup id={} miss", request.request_id);
            }
        }
    }
    // M10 Rec 1: the wire sends the script-declared method for a
    // CORS fetch — the preflight classified that method, so the
    // real request must carry it. Before this fix the wire always
    // sent GET, which made the preflight fire for a PUT that
    // never arrived (the live-traffic test proved it: the server
    // saw OPTIONS then GET). Other modes are GET by construction
    // (navigations and classic subresources never set a method).
    // An unparseable method fails the fetch instead of silently
    // becoming GET — the CORS layer already rejected forbidden
    // methods, so reaching here with one is a bug, not input.
    let mut method = if request.mode == RequestMode::Cors {
        request.method.parse().map_err(|_| {
            NetError::CorsBlocked(format!("unparseable fetch method: {}", request.method))
        })?
    } else {
        Method::GET
    };
    // Whether the request body has been dropped by a redirect
    // method conversion (301/302 + POST → GET, 303 + non-GET/HEAD →
    // GET). Once dropped it stays dropped, and the request-body
    // headers go with it (`build_request` strips them). Pluto sends
    // no body today, so this is vacuous until M5 forms — but the
    // tracking is written now, so the strip stays correct when a
    // body exists.
    let mut body_dropped = false;
    let mut redirects = 0usize;
    loop {
        // Whether the URL being fetched is cross-origin with the
        // request origin: on such a hop the redirect strip removes
        // `Authorization` (and `Cookie`, when it exists).
        let crossed_origin = !Origin::from_url(&request.origin)
            .is_same_origin(&Origin::from_url(&current.to_string()));
        eprintln!("[pluto-broker] network request start id={} hop={} url={}", request.request_id, redirects, current);
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(NetError::Cancelled),
            result = tokio::time::timeout(
                TTFB_TIMEOUT,
                scheduler.client.request(build_request(
                    &method,
                    &current,
                    request,
                    scheduler,
                    crossed_origin,
                    body_dropped,
                    revalidate.as_ref(),
                )?),
            ) => match result {
                Ok(Ok(response)) => response,
                Ok(Err(e)) => {
                    eprintln!("[pluto-broker] network request error id={} err={}", request.request_id, e);
                    // Stage 9 Rec 5 / RFC 6797 §8.4: a transport
                    // failure talking to a Known HSTS Host is
                    // fatal — no click-through, no HTTP fallback.
                    if current.scheme_str() == Some("https")
                        && let Some(host) = current.host()
                        && scheduler
                            .hsts
                            .lock()
                            .unwrap()
                            .is_known_shared(host, SystemTime::now())
                    {
                        return Err(NetError::HstsTlsFailure(current.to_string()));
                    }
                    if https_only_rewrote && request.destination == Destination::Document {
                        return Err(NetError::HttpsOnlyFailed(request.url.clone()));
                    }
                    return Err(NetError::Request(e.to_string()));
                }
                Err(_) => {
                    eprintln!("[pluto-broker] network ttfb timeout id={}", request.request_id);
                    return Err(NetError::Timeout("time to first byte".to_string()));
                }
            },
        };
        let status = response.status();
        eprintln!("[pluto-broker] network headers id={} status={}", request.request_id, status);
        // HSTS recording (RFC 6797 §8.1): any response received
        // over a secure transport with no TLS errors — including
        // redirect responses — may carry a `Strict-Transport-
        // Security` header. A plain-HTTP response is ignored by
        // `record` (the `secure_transport` argument is false
        // there); here the scheme tells us which it is.
        if current.scheme_str() == Some("https") {
            scheduler.record_hsts(&current, response.headers());
        }
        // Whether this response is a redirect hop, computed here
        // because the CSP store below needs it: a redirect
        // response is not a document, so its policy must not
        // govern the final document.
        let is_redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        // CSP policy container (Stage 9 Rec 8): a document
        // response stores its `Content-Security-Policy` (+
        // report-only) headers as the current document's policy
        // container on the scheduler; subresource fetches are
        // gated against it. Record 118: a REDIRECT response must
        // NOT store — its policy is not the final document's.
        // The old code stored redirect responses too, trusting
        // the final response to replace them; it only replaces
        // them when it carries CSP headers of its own, so a
        // CSP-less final document inherited the redirect's policy
        // — on-box, Google's /search 302 (`script-src 'nonce-…'
        // 'strict-dynamic' …`) refused the sorry page's
        // reCAPTCHA script, which carries no nonce. Per CSP3,
        // only the final response's headers constitute the
        // document's policy.
        if request.destination == Destination::Document && !is_redirect {
            let enforce: Vec<&str> = response
                .headers()
                .get_all("content-security-policy")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect();
            let report_only: Vec<&str> = response
                .headers()
                .get_all("content-security-policy-report-only")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .collect();
            if !enforce.is_empty() || !report_only.is_empty() {
                let policies = PolicySet::from_headers(&enforce, &report_only);
                // Record 124: capture the report endpoints with
                // the policy — `report-uri` URLs plus `report-to`
                // groups resolved through this response's
                // `Reporting-Endpoints` header.
                let endpoints = resolve_report_endpoints(&policies, response.headers());
                scheduler.set_report_endpoints(endpoints);
                *scheduler.csp_policies().lock().unwrap() = policies;
            }
        }
        // Cookie-jar intake (Stage 9 Rec 3, Fetch §3.3.6):
        // `Set-Cookie` survives CORS failure, so the jar reads it
        // here — on EVERY response, redirects included — BEFORE
        // the CORS exposure decision and BEFORE the strip below.
        // `current` is the URL the response came from.
        {
            let set_cookies: Vec<String> = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok().map(str::to_string))
                .collect();
            if !set_cookies.is_empty() {
                scheduler.jar().lock().unwrap().store_set_cookie(
                    &current.to_string(),
                    &request.top_level_site,
                    &set_cookies,
                );
            }
        }
        // The document response (not a redirect hop) sets the
        // referrer context for the document being fetched.
        // (`is_redirect` was computed above, for the CSP store.)
        if request.destination == Destination::Document && !is_redirect {
            scheduler.note_document_response(&current, response.headers());
        }
        // Cache revalidation (Stage 10 Rec 1, RFC 9111 §4.3.4):
        // a `304 Not Modified` to a conditional request keeps
        // the stored body and refreshes the stored headers (and
        // the stored time, so freshness is recomputed from the
        // new headers). HSTS / CSP / cookie intake above already
        // ran on the 304's headers, so the update below only
        // touches the cache. An unsolicited 304 (no conditional
        // was sent — `revalidate` is `None`) falls through to
        // the normal path and is delivered as an empty 304, as
        // before; it is never stored (it has no body).
        if status == StatusCode::NOT_MODIFIED
            && let Some(entry) = revalidate.take()
        {
            let updated = scheduler.http_cache().lock().unwrap().update_after_304(
                &entry,
                response.headers(),
                SystemTime::now(),
            );
            match updated {
                Some(updated) => {
                    return serve_cached(scheduler, request, &current, &updated).await;
                }
                None => {
                    // The 304 itself made the entry unusable
                    // (e.g. a new `Vary: *`): refetch
                    // unconditionally rather than serve a body
                    // whose headers just changed under it.
                    return Err(NetError::Request(
                        "revalidation returned 304 but the cached entry is no longer usable"
                            .to_string(),
                    ));
                }
            }
        }
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            if redirects >= scheduler.max_redirects {
                return Err(NetError::TooManyRedirects(scheduler.max_redirects));
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| NetError::Request("redirect without Location".into()))?
                .to_string();
            let decision = next_hop(&current, status, &location, &method)?;
            // Re-run the mixed-content gate on the hop target: a
            // redirect to http from an https page is gated exactly
            // like a direct ask (the downgrade itself is already
            // refused by next_hop).
            let RedirectDecision::Follow {
                url: hop_url,
                method: hop_method,
            } = decision;
            // CORS redirect traps (Stage 9 Rec 2): redirects re-run
            // the whole decision — tainting is recomputed for the
            // new URL, so a same-origin `fetch()` that 302s
            // cross-origin becomes a CORS request mid-flight (the
            // final response is CORS-checked below, against the
            // final URL). Two hard failures here:
            //
            // * `SameOrigin` mode redirected cross-origin: the M4
            //   refusal, re-applied per hop.
            // * a CORS redirect whose Location URL carries
            //   credentials (`user:pass@`): a network error when
            //   the hop origin is not same-origin — and when the
            //   tainting is already `cors`, when it carries
            //   credentials at all.
            //
            // `Authorization` stripping itself happens in
            // `build_request` (via `crossed_origin`, computed at
            // the top of the loop from the new URL).
            {
                let request_origin = Origin::from_url(&request.origin);
                let hop_origin = Origin::from_url(&hop_url.to_string());
                let hop_same_origin = request_origin.is_same_origin(&hop_origin);
                if request.mode == RequestMode::SameOrigin && !hop_same_origin {
                    return Err(NetError::CorsBlocked(format!(
                        "same-origin fetch redirected cross-origin: {current} -> {hop_url}"
                    )));
                }
                if request.mode == RequestMode::Cors
                    && redirect_url_has_credentials(&hop_url)
                {
                    let current_origin = Origin::from_url(&current.to_string());
                    let tainting_is_cors = !request_origin.is_same_origin(&current_origin);
                    if !hop_same_origin || tainting_is_cors {
                        return Err(NetError::CorsBlocked(format!(
                            "CORS redirect to a URL with credentials: {hop_url}"
                        )));
                    }
                }
            }
            // The CSP pre-request check re-runs on every redirect
            // hop, against the hop URL (a redirect to a
            // policy-forbidden host is refused, not followed).
            if !csp_pre_request_check(scheduler, request, &hop_url.to_string()) {
                return Err(NetError::CorsBlocked(
                    "CSP pre-request check refused the redirect".to_string(),
                ));
            }
            if csp_applies {
                csp_checked_url = Some(hop_url.to_string());
            }
            // 301/302 + POST → GET, 303 + non-GET/HEAD → GET: the
            // body is dropped, and the request-body headers go with
            // it (see `build_request`).
            if (method != Method::GET && method != Method::HEAD) && hop_method == Method::GET
            {
                body_dropped = true;
            }
            // RFC 6797 §8.3: the HSTS / HTTPS-only rewrite applies
            // whenever the UA prepares to load any `http` URI,
            // including following redirects — before the gate.
            let mut hop_url = hop_url;
            https_only_rewrote |= scheduler.apply_secure_upgrade(&mut hop_url);
            current = match mixed_content_decision(
                &request.origin,
                &hop_url,
                request.destination,
                upgrade_insecure_requests,
                request.mode,
                if request.is_imageset {
                    Initiator::Imageset
                } else {
                    Initiator::Normal
                },
            ) {
                MixedContentDecision::Allow => hop_url,
                MixedContentDecision::Block => {
                    return Err(NetError::MixedContentBlocked(hop_url.to_string()));
                }
                MixedContentDecision::Upgrade(upgraded) => upgraded,
            };
            // The conditional headers belonged to the original
            // URL, not the hop target: a redirect ends the
            // revalidation (the hop is fetched unconditionally,
            // and a 304 from it is unsolicited).
            revalidate = None;
            method = hop_method;
            redirects += 1;
            continue;
        }

        // Record 124 (M10 Rec 2): the post-request check — the
        // response is NOT a redirect, so `current` is the final
        // URL (after any HSTS / HTTPS-only upgrade the hop check
        // never saw). A final URL the policy refuses is a network
        // error, exactly as if the pre-request check had refused
        // it. Document navigations pass (no fetch directive).
        // Skipped when the final URL is the one the pre-request
        // check already evaluated — re-checking it would record
        // the same violation twice (a report-only fetch proceeds,
        // so both checks would fire on the same URL).
        if csp_checked_url.as_deref() != Some(current.to_string().as_str())
            && !csp_post_request_check(scheduler, request, &current.to_string())
        {
            return Err(NetError::CorsBlocked(
                "CSP post-request check refused the final URL".to_string(),
            ));
        }

        // Mixed-download block (Stage 9 Rec 6, L2 §5.2): a download
        // from a secure context over a non-trustworthy URL is
        // blocked, not auto-upgraded — decided here, at the
        // response-headers point, against `Content-Disposition:
        // attachment`. (A top-level navigation reaches this point
        // because navigations are never mixed content at the
        // request gate; the response is what makes it a download.)
        if is_mixed_download(&request.origin, &current, response.headers()) {
            return Err(NetError::MixedContentBlocked(format!(
                "mixed download blocked: {current}"
            )));
        }
        // CORS response decision (Stage 9 Rec 2): tainting is
        // recomputed for the FINAL url (redirects re-ran the
        // decision per hop above). The CORS check runs on the
        // response headers — skipped for 304/407 — and script sees
        // ONLY the filtered response, never the internal one. A
        // failed check is a network error. (`Set-Cookie` intake
        // already ran above, before this decision — it survives
        // CORS failure.)
        let request_origin = Origin::from_url(&request.origin);
        let tainting = tainting_for(
            request.mode,
            &request_origin,
            &current,
            request.destination,
        );
        if tainting == ResponseTainting::Opaque {
            // SRI (Stage 9 Rec 14): integrity metadata + an
            // opaque response is a network error (Fetch §4.7) —
            // the bytes cannot be verified, so the resource is
            // not used.
            if request
                .integrity
                .as_deref()
                .is_some_and(|i| !i.trim().is_empty())
            {
                return Err(NetError::SriFailed(
                    "integrity metadata present but the response is opaque (cross-origin, no CORS)"
                        .to_string(),
                ));
            }
            // Opaque: type `"opaque"`, status 0, empty headers,
            // null body — nearly indistinguishable from a network
            // error; `response.type` is the only signal (and
            // Pluto's M4 `Response` has no `type` property yet, so
            // script sees status 0 with an empty body). No bytes
            // are streamed at all.
            if !scheduler
                .emit(
                    request_key(request),
                    ResourceEvent::ResponseHeaders {
                        request_id: request.request_id,
                        status: 0,
                        url: String::new(),
                        headers: Vec::new(),
                        content_length: None,
                    },
                )
                .await
            {
                return Err(NetError::Cancelled);
            }
            scheduler
                .emit(
                    request_key(request),
                    ResourceEvent::Done {
                        request_id: request.request_id,
                    },
                )
                .await;
            return Ok(());
        }
        let headers: Vec<(String, String)> = match tainting {
            ResponseTainting::Cors => {
                if !cors_check_is_skipped(status)
                    && !cors_check(&request_origin, request.credentials, response.headers())
                {
                    return Err(NetError::CorsBlocked(format!(
                        "CORS check failed for {current} (request origin {})",
                        request_origin.serialize()
                    )));
                }
                filter_cors_response_headers(response.headers(), request.credentials)
            }
            ResponseTainting::Basic => filter_basic_response_headers(response.headers()),
            ResponseTainting::Opaque => unreachable!("opaque handled above"),
        };
        let content_length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let encoding = response
            .headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        // Cache store decision (Stage 10 Rec 1): only a final,
        // non-opaque, CORS-passing GET response is a candidate
        // — an opaque response returned above, a redirect never
        // reaches here as a final response, and CORS / SRI
        // failures return before the store below. The raw
        // headers are cloned here because `response` is consumed
        // by `into_body()` below. `store` re-checks storability
        // with the real body length, so this is only the
        // buffering decision (a body that turns out larger than
        // the cache cap is buffered, then not stored — bounded
        // by the per-destination byte cap that already applies).
        let raw_headers = response.headers().clone();
        let maybe_store = request.method.eq_ignore_ascii_case("GET")
            && is_storable(
                &request.method,
                status.as_u16(),
                &effective_headers,
                &raw_headers,
                0,
                scheduler.http_cache().lock().unwrap().max_bytes(),
            );
        let mut cached_body: Vec<u8> = Vec::new();
        if !scheduler
            .emit(
                request_key(request),
                ResourceEvent::ResponseHeaders {
                    request_id: request.request_id,
                    status: status.as_u16(),
                    url: current.to_string(),
                    headers,
                    content_length,
                },
            )
            .await
        {
            return Err(NetError::Cancelled);
        }
        let mut decoder = Decoder::from_encoding(encoding.as_deref())?;
        // SRI (Stage 9 Rec 14): when the element carried an
        // `integrity` attribute, the DECODED bytes are hashed
        // incrementally as they stream; a mismatch at the end
        // fails the fetch instead of `Done`. Malformed metadata
        // parses to no entries and is ignored, per spec (the
        // fetch proceeds unverified).
        let mut sri = request
            .integrity
            .as_deref()
            .map(SriVerifier::from_attribute)
            .filter(|v| !v.is_empty());
        let mut body = response.into_body();
        let mut decoded_total = 0usize;
        let cap = byte_cap(request.destination);
        loop {
            let frame = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(NetError::Cancelled),
                frame = body.frame() => frame,
            };
            let Some(frame) = frame else { break };
            let frame = frame.map_err(|e| NetError::Body(e.to_string()))?;
            if let Some(data) = frame.data_ref() {
                let decoded = decoder.feed(data)?;
                if let Some(sri) = sri.as_mut() {
                    sri.update(&decoded);
                }
                decoded_total += decoded.len();
                if decoded_total > cap {
                    return Err(NetError::TooLarge {
                        destination: request.destination,
                        cap,
                    });
                }
                if maybe_store {
                    cached_body.extend_from_slice(&decoded);
                }
                if !decoded.is_empty()
                    && !scheduler
                        .emit(
                            request_key(request),
                            ResourceEvent::BodyChunk {
                                request_id: request.request_id,
                                bytes: decoded,
                            },
                        )
                        .await
                {
                    return Err(NetError::Cancelled);
                }
            }
        }
        let tail = decoder.finish()?;
        if let Some(sri) = sri.as_mut() {
            sri.update(&tail);
        }
        decoded_total += tail.len();
        if decoded_total > cap {
            return Err(NetError::TooLarge {
                destination: request.destination,
                cap,
            });
        }
        if maybe_store {
            cached_body.extend_from_slice(&tail);
        }
        if !tail.is_empty()
            && !scheduler
                .emit(
                    request_key(request),
                    ResourceEvent::BodyChunk {
                        request_id: request.request_id,
                        bytes: tail,
                    },
                )
                .await
        {
            return Err(NetError::Cancelled);
        }
        // SRI (Stage 9 Rec 14): the stream is complete — verify
        // before `Done`. A mismatch fails the fetch (network
        // error); the consumer only acts on the completed body,
        // so it never uses tainted bytes.
        if let Some(sri) = sri.as_ref()
            && !sri.verify()
        {
            return Err(NetError::SriFailed(format!(
                "integrity check failed for {current}"
            )));
        }
        // Cache store (Stage 10 Rec 1): only after the stream
        // is complete AND SRI verified, so a failed or tampered
        // fetch never lands in the cache. The stored URL is the
        // FINAL url (after redirects); the stored body is the
        // decoded body. A redirect chain's intermediate responses
        // are never stored (they never reach this point).
        if maybe_store {
            scheduler.http_cache().lock().unwrap().store(
                &request.top_level_site,
                &request.method,
                &current.to_string(),
                status.as_u16(),
                &raw_headers,
                &effective_headers,
                Bytes::from(cached_body),
            );
        }
        scheduler
            .emit(
                request_key(request),
                ResourceEvent::Done {
                    request_id: request.request_id,
                },
            )
            .await;
        return Ok(());
    }
}

/// The initiator for Fetch-Metadata purposes: a navigation's
/// initiator is the previous document (the referrer context —
/// the same source `Referer` is derived from, so the two
/// never disagree; `no_referrer` navigations and a first
/// navigation with no previous document have NO initiator,
/// `Sec-Fetch-Site: none`); every other request's initiator
/// is its document origin. Known deviation, shared with
/// `Referer`: a typed-URL navigation cannot be told apart
/// from a link navigation on this wire shape, so it reports
/// the previous document as initiator when one exists.
fn initiator_for_request(
    request: &ResourceRequest,
    scheduler: &Scheduler,
) -> Option<String> {
    if request.destination == Destination::Document {
        if request.no_referrer {
            return None;
        }
        scheduler
            .referrer_context()
            .lock()
            .unwrap()
            .document_url
            .clone()
    } else {
        Some(request.origin.clone())
    }
}

/// The EFFECTIVE request headers for cache purposes (Stage 10
/// Rec 1): the `Accept` default for the destination plus
/// `Accept-Encoding`, plus the script's headers with forbidden
/// names stripped — the same set `build_request` sends, minus
/// `Referer` and `Cookie`. `Origin` IS included, with exactly
/// the value the wire carries: CORS-mode requests send it (see
/// `origin_header_for`), no-cors requests send none — so a
/// server `Vary: Origin` selects the variant the wire actually
/// got. Stage 1D: the identity headers (`User-Agent`,
/// `Accept-Language`, `Sec-Fetch-*`, Chromium-profile `Sec-CH-UA*`)
/// are included with exactly the wire values too, so a
/// `Vary: User-Agent` / `Vary: Accept-Language` / client-hint
/// variant is selected honestly instead of matching on
/// "absent" across a UA-profile switch. A stored `Vary` naming
/// one of the remaining UA-added headers never matches (see
/// `cache.rs`).
fn cache_request_headers(
    request: &ResourceRequest,
    scheduler: &Scheduler,
    target_url: &str,
) -> header::HeaderMap {
    let accept = match request.destination {
        Destination::Document => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        Destination::Stylesheet => "text/css,*/*;q=0.1",
        Destination::Script => "*/*",
        Destination::Image => "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
        Destination::Font => "font/*,*/*;q=0.1",
        // Stage 16 Phase 1, Rec 2: media advertises what it is;
        // WebSocket never goes through this builder (its
        // handshake owns its headers, Rec 11) but the match must
        // stay total.
        Destination::Audio => "audio/*,*/*;q=0.8",
        Destination::Video => "video/*,*/*;q=0.8",
        Destination::Fetch
        | Destination::Stream
        | Destination::WebSocket
        | Destination::Other => "*/*",
        // Stage 4: a frame navigation asks for HTML like
        // a top-level document.
        Destination::Iframe => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
        }
    };
    let mut headers = header::HeaderMap::new();
    if let Ok(value) = accept.parse() {
        headers.insert(header::ACCEPT, value);
    }
    headers.insert(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("gzip, deflate"),
    );
    // Duplicate-fetch round (2026-11-30): `Origin` rides the
    // effective headers with exactly the value `build_request`
    // would send — CORS mode only, via `origin_header_for`;
    // every other mode sends none, so the header stays absent
    // and a `Vary: Origin` selects the "absent" variant. An
    // unparseable URL skips it (the fetch fails validation
    // before any lookup could use it).
    if request.mode == RequestMode::Cors
        && let Ok(uri) = request.url.parse::<Uri>()
    {
        let request_origin = Origin::from_url(&request.origin);
        if let Ok(value) =
            origin_header_for(&request_origin, &uri, request.credentials).parse()
        {
            headers.insert(header::ORIGIN, value);
        }
    }
    for (name, value) in &request.headers {
        if is_forbidden_request_header(&name.to_ascii_lowercase(), value) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            header::HeaderValue::from_str(value),
        ) {
            headers.insert(name, value);
        }
    }
    // Stage 1D: identity headers last, exactly as
    // `build_request` sends them (script-set `User-Agent` /
    // `Accept-Language` never wins over the browser's own).
    let initiator = initiator_for_request(request, scheduler);
    for (name, value) in identity_headers(
        target_url,
        initiator.as_deref(),
        request.destination,
        request.mode,
    ) {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

/// Serve a cached entry (Stage 10 Rec 1): the same event shape
/// as a network fetch — `ResponseHeaders`, `BodyChunk`s, `Done`
/// — so the consumer cannot tell a hit from a fetch, and no
/// re-layout or style re-resolution is triggered by one. The
/// post-headers decisions of the network path are re-run here
/// against the STORED headers, so a hit is gated exactly like
/// a fetch: a cached document stores its CSP and becomes the
/// referrer context; a mixed download is still blocked; the
/// CORS check still runs (a cached `Access-Control-Allow-Origin:
/// *` must still fail an `include` request); an opaque
/// tainting still delivers status 0 with a null body; and SRI
/// still verifies the stored bytes before anything is emitted.
async fn serve_cached(
    scheduler: &Arc<Scheduler>,
    request: &ResourceRequest,
    url: &Uri,
    entry: &CachedEntry,
) -> Result<(), NetError> {
    if request.destination == Destination::Document {
        let enforce: Vec<&str> = entry
            .headers
            .get_all("content-security-policy")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        let report_only: Vec<&str> = entry
            .headers
            .get_all("content-security-policy-report-only")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        if !enforce.is_empty() || !report_only.is_empty() {
            let policies = PolicySet::from_headers(&enforce, &report_only);
            // Record 124: capture the report endpoints with the
            // policy (same as the network path above).
            let endpoints = resolve_report_endpoints(&policies, &entry.headers);
            scheduler.set_report_endpoints(endpoints);
            *scheduler.csp_policies().lock().unwrap() = policies;
        }
        scheduler.note_document_response(url, &entry.headers);
    }
    if is_mixed_download(&request.origin, url, &entry.headers) {
        return Err(NetError::MixedContentBlocked(format!(
            "mixed download blocked: {url}"
        )));
    }
    let request_origin = Origin::from_url(&request.origin);
    let tainting = tainting_for(request.mode, &request_origin, url, request.destination);
    if tainting == ResponseTainting::Opaque {
        if request
            .integrity
            .as_deref()
            .is_some_and(|i| !i.trim().is_empty())
        {
            return Err(NetError::SriFailed(
                "integrity metadata present but the response is opaque (cross-origin, no CORS)"
                    .to_string(),
            ));
        }
        if !scheduler
            .emit(
                request_key(request),
                ResourceEvent::ResponseHeaders {
                    request_id: request.request_id,
                    status: 0,
                    url: String::new(),
                    headers: Vec::new(),
                    content_length: None,
                },
            )
            .await
        {
            return Err(NetError::Cancelled);
        }
        scheduler
            .emit(
                request_key(request),
                ResourceEvent::Done {
                    request_id: request.request_id,
                },
            )
            .await;
        return Ok(());
    }
    let status = StatusCode::from_u16(entry.status).unwrap_or(StatusCode::OK);
    let headers: Vec<(String, String)> = match tainting {
        ResponseTainting::Cors => {
            if !cors_check_is_skipped(status)
                && !cors_check(&request_origin, request.credentials, &entry.headers)
            {
                return Err(NetError::CorsBlocked(format!(
                    "CORS check failed for {url} (request origin {})",
                    request_origin.serialize()
                )));
            }
            filter_cors_response_headers(&entry.headers, request.credentials)
        }
        ResponseTainting::Basic => filter_basic_response_headers(&entry.headers),
        ResponseTainting::Opaque => unreachable!("opaque handled above"),
    };
    // SRI on the stored bytes, before anything is emitted.
    if let Some(mut sri) = request
        .integrity
        .as_deref()
        .map(SriVerifier::from_attribute)
        .filter(|v| !v.is_empty())
    {
        sri.update(&entry.body);
        if !sri.verify() {
            return Err(NetError::SriFailed(format!(
                "integrity check failed for {url}"
            )));
        }
    }
    if !scheduler
        .emit(
            request_key(request),
            ResourceEvent::ResponseHeaders {
                request_id: request.request_id,
                status: entry.status,
                url: url.to_string(),
                headers,
                content_length: Some(entry.body.len() as u64),
            },
        )
        .await
    {
        return Err(NetError::Cancelled);
    }
    for chunk in entry.body.chunks(64 * 1024) {
        if !scheduler
            .emit(
                request_key(request),
                ResourceEvent::BodyChunk {
                    request_id: request.request_id,
                    bytes: chunk.to_vec(),
                },
            )
            .await
        {
            return Err(NetError::Cancelled);
        }
    }
    scheduler
        .emit(
            request_key(request),
            ResourceEvent::Done {
                request_id: request.request_id,
            },
        )
        .await;
    eprintln!(
        "[pluto-broker] cache serve done id={} bytes={}",
        request.request_id,
        entry.body.len()
    );
    Ok(())
}

/// Serve a `$redirect` resource (Round 3, M10 Rec 10): the
/// blocked fetch is answered with browser-generated bytes —
/// the same event shape as a cache hit (headers, then chunks,
/// then done), so the consumer cannot tell it apart from a
/// real 200 response with those bytes. The URL in the headers
/// is the requested URL (the final URL, as a cache hit
/// reports), and the status is 200.
async fn serve_redirect(
    scheduler: &Arc<Scheduler>,
    request: &ResourceRequest,
    url: &Uri,
    content_type: &str,
    body: &[u8],
) -> Result<(), NetError> {
    if !scheduler
        .emit(
            request_key(request),
            ResourceEvent::ResponseHeaders {
                request_id: request.request_id,
                status: 200,
                url: url.to_string(),
                headers: vec![
                    ("content-type".to_string(), content_type.to_string()),
                    ("content-length".to_string(), body.len().to_string()),
                ],
                content_length: Some(body.len() as u64),
            },
        )
        .await
    {
        return Err(NetError::Cancelled);
    }
    if !body.is_empty()
        && !scheduler
            .emit(
                request_key(request),
                ResourceEvent::BodyChunk {
                    request_id: request.request_id,
                    bytes: body.to_vec(),
                },
            )
            .await
    {
        return Err(NetError::Cancelled);
    }
    scheduler
        .emit(
            request_key(request),
            ResourceEvent::Done {
                request_id: request.request_id,
            },
        )
        .await;
    Ok(())
}

/// Build one request. The header set is rebuilt fresh on every hop
/// and then stripped for that hop: `crossed_origin` removes
/// `Authorization` (and `Cookie`, when the jar exists) the moment
/// another origin is seen, and `body_dropped` removes the
/// request-body headers when a redirect dropped the body. The
/// rebuild *is* the header-stripping point; Pluto sends no
/// `Authorization` and no `Cookie` today, so the strip calls are
/// no-ops on the current header set — they are written explicitly
/// so the point stays correct when a sensitive header is ever
/// added.
///
/// CORS-mode requests also carry the UA-appended `Origin` header
/// (see `origin_header_for` in `cors.rs`): script never sets it —
/// it is a forbidden request-header name.
/// Record 95: the User-Agent for one request. Google serves
/// Pluto's `Pluto/0.10.46` UA a legacy fallback homepage (89 KB, no
/// textarea, no modern JS bundles) while the same URL with a
/// Chrome UA returns the modern page (219 KB, textarea search
/// box, xjs bundles) — proven by byte comparison against the
/// live site (round95). Joel's call: use a Chrome UA on Google's
/// own search pages only; every other host keeps `Pluto/0.10.46`.
/// Host-scoped, never global. (The probe's Chrome 131 string has
/// since been bumped with the catalog to Chrome 159, same shape.)
/// (Record 101 closed the JS side too:
/// `navigator.userAgent` now reports the same per-origin string
/// through `user_agent_for_url`, so wire and script agree.)
/// Record 101: the UA decision as a string function, so the JS
/// side (`navigator.userAgent` in pluto-js) can ask the same
/// question the wire asks — one decision, two readers, no drift.
/// An unparseable URL is not Google: it gets `Pluto/0.10.46`.
/// Record 174: switchable User-Agent. Joel's standing order
/// was to check loads after switching user agents; until now
/// there was nothing to switch — `Pluto/<version>` everywhere
/// except Google's hardcoded Chrome string, and evidence
/// (2026-12-14 probe) showed sites do answer differently by
/// UA (github.com served Pluto's UA roughly half the bytes
/// it served Chrome's). Originally three modes (`Pluto`
/// default with the Google exception kept, `Chrome`,
/// `Firefox`); now the full [`UaProfile`] switcher catalog
/// (desktop + mobile), plus per-host overrides that win over
/// the global profile. The legacy mode API remains as a
/// compat wrapper. Wire and `navigator.userAgent` read the
/// same decision through [`user_agent_for_url`].
///
/// State is process-wide, initialised from `PLUTO_UA_PROFILE`
/// (falling back to legacy `PLUTO_UA_MODE`) /
/// `PLUTO_UA_OVERRIDES` (`host=windows-chrome;host2=firefox`) so a
/// renderer child inherits the shell's setting at spawn;
/// the shell updates both the live state and the env on a
/// settings change, so the wire switches immediately and
/// new tabs' `navigator.userAgent` matches. An already-open
/// tab's navigator keeps its spawn-time value until reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserAgentMode {
    #[default]
    Pluto,
    Chrome,
    Firefox,
}

impl UserAgentMode {
    pub fn key(self) -> &'static str {
        match self {
            UserAgentMode::Pluto => "pluto",
            UserAgentMode::Chrome => "chrome",
            UserAgentMode::Firefox => "firefox",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "pluto" => Some(UserAgentMode::Pluto),
            "chrome" => Some(UserAgentMode::Chrome),
            "firefox" => Some(UserAgentMode::Firefox),
            _ => None,
        }
    }

    /// The catalog profile this legacy mode selects.
    pub fn profile(self) -> UaProfile {
        match self {
            UserAgentMode::Pluto => UaProfile::Pluto,
            UserAgentMode::Chrome => UaProfile::ChromeLinux,
            UserAgentMode::Firefox => UaProfile::FirefoxLinux,
        }
    }

}

/// One selectable User-Agent identity from the switcher catalog:
/// the Pluto default, twelve desktop profiles and eight mobile
/// profiles, in menu order ([`UaProfile::ALL`]). The profile is
/// the single source for the wire `User-Agent`, the low-entropy
/// client hints, and the script-visible identity
/// (`navigator.userAgent` / `platform` / `vendor`), so the three
/// can never claim different browsers. Versions follow Erin's
/// reference menu: Chrome 159, Firefox 161 (153 ESR), Safari 26,
/// Edge 145.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UaProfile {
    #[default]
    Pluto,
    // Desktop, menu order.
    FirefoxWindows,
    FirefoxLinux,
    FirefoxFreeBsd,
    SafariMacOs,
    EdgeWindows,
    ChromeWindows,
    FirefoxEsrWindows,
    ChromeMacOs,
    ChromeLinux,
    FirefoxMacOs,
    WebKitLinux,
    WebKitWindows,
    // Mobile, menu order.
    FirefoxAndroidPhone,
    ChromeAndroidPhone,
    FirefoxAndroidTablet,
    ChromeAndroidTablet,
    SafariIPhone,
    SafariIPad,
    ChromeIPhone,
    FirefoxIPhone,
}

/// Low-entropy client hints (`Sec-CH-UA` / `-Mobile` /
/// `-Platform`) for a Chromium-family profile. `platform` is the
/// bare token (`"Windows"`); the header form quotes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientHints {
    pub brands: &'static str,
    pub mobile: bool,
    pub platform: &'static str,
}

impl UaProfile {
    /// Every profile, in menu order: default, desktop, mobile.
    pub const ALL: &'static [UaProfile] = &[
        UaProfile::Pluto,
        UaProfile::FirefoxWindows,
        UaProfile::FirefoxLinux,
        UaProfile::FirefoxFreeBsd,
        UaProfile::SafariMacOs,
        UaProfile::EdgeWindows,
        UaProfile::ChromeWindows,
        UaProfile::FirefoxEsrWindows,
        UaProfile::ChromeMacOs,
        UaProfile::ChromeLinux,
        UaProfile::FirefoxMacOs,
        UaProfile::WebKitLinux,
        UaProfile::WebKitWindows,
        UaProfile::FirefoxAndroidPhone,
        UaProfile::ChromeAndroidPhone,
        UaProfile::FirefoxAndroidTablet,
        UaProfile::ChromeAndroidTablet,
        UaProfile::SafariIPhone,
        UaProfile::SafariIPad,
        UaProfile::ChromeIPhone,
        UaProfile::FirefoxIPhone,
    ];

    /// Stable persistence key (prefs / env / overrides).
    pub fn key(self) -> &'static str {
        match self {
            UaProfile::Pluto => "pluto",
            UaProfile::FirefoxWindows => "windows-firefox",
            UaProfile::FirefoxLinux => "linux-firefox",
            UaProfile::FirefoxFreeBsd => "freebsd-firefox",
            UaProfile::SafariMacOs => "macos-safari",
            UaProfile::EdgeWindows => "windows-edge",
            UaProfile::ChromeWindows => "windows-chrome",
            UaProfile::FirefoxEsrWindows => "windows-firefox-esr",
            UaProfile::ChromeMacOs => "macos-chrome",
            UaProfile::ChromeLinux => "linux-chrome",
            UaProfile::FirefoxMacOs => "macos-firefox",
            UaProfile::WebKitLinux => "linux-webkit",
            UaProfile::WebKitWindows => "windows-webkit",
            UaProfile::FirefoxAndroidPhone => "android-phone-firefox",
            UaProfile::ChromeAndroidPhone => "android-phone-chrome",
            UaProfile::FirefoxAndroidTablet => "android-tablet-firefox",
            UaProfile::ChromeAndroidTablet => "android-tablet-chrome",
            UaProfile::SafariIPhone => "iphone-safari",
            UaProfile::SafariIPad => "ipad-safari",
            UaProfile::ChromeIPhone => "iphone-chrome",
            UaProfile::FirefoxIPhone => "iphone-firefox",
        }
    }

    /// Parse a [`UaProfile::key`], plus the legacy mode keys
    /// (`"chrome"` / `"firefox"` / `"pluto"`) so old prefs, env
    /// and override strings keep working.
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key.trim().to_ascii_lowercase().as_str() {
            "pluto" => UaProfile::Pluto,
            "chrome" => UaProfile::ChromeLinux,
            "firefox" => UaProfile::FirefoxLinux,
            "windows-firefox" => UaProfile::FirefoxWindows,
            "linux-firefox" => UaProfile::FirefoxLinux,
            "freebsd-firefox" => UaProfile::FirefoxFreeBsd,
            "macos-safari" => UaProfile::SafariMacOs,
            "windows-edge" => UaProfile::EdgeWindows,
            "windows-chrome" => UaProfile::ChromeWindows,
            "windows-firefox-esr" => UaProfile::FirefoxEsrWindows,
            "macos-chrome" => UaProfile::ChromeMacOs,
            "linux-chrome" => UaProfile::ChromeLinux,
            "macos-firefox" => UaProfile::FirefoxMacOs,
            "linux-webkit" => UaProfile::WebKitLinux,
            "windows-webkit" => UaProfile::WebKitWindows,
            "android-phone-firefox" => UaProfile::FirefoxAndroidPhone,
            "android-phone-chrome" => UaProfile::ChromeAndroidPhone,
            "android-tablet-firefox" => UaProfile::FirefoxAndroidTablet,
            "android-tablet-chrome" => UaProfile::ChromeAndroidTablet,
            "iphone-safari" => UaProfile::SafariIPhone,
            "ipad-safari" => UaProfile::SafariIPad,
            "iphone-chrome" => UaProfile::ChromeIPhone,
            "iphone-firefox" => UaProfile::FirefoxIPhone,
            _ => return None,
        })
    }

    /// Menu label, exactly as shown in the switcher.
    pub fn label(self) -> &'static str {
        match self {
            UaProfile::Pluto => "Default",
            UaProfile::FirefoxWindows => "Windows / Firefox 161",
            UaProfile::FirefoxLinux => "Linux / Firefox 161",
            UaProfile::FirefoxFreeBsd => "FreeBSD / Firefox 161",
            UaProfile::SafariMacOs => "Mac OS X / Safari 26",
            UaProfile::EdgeWindows => "Windows / Edge 145",
            UaProfile::ChromeWindows => "Windows / Chrome 159",
            UaProfile::FirefoxEsrWindows => "Windows / Firefox 153 ESR",
            UaProfile::ChromeMacOs => "Mac OS X / Chrome 159",
            UaProfile::ChromeLinux => "Linux / Chrome 159",
            UaProfile::FirefoxMacOs => "Mac OS X / Firefox 161",
            UaProfile::WebKitLinux => "Linux / WebKit",
            UaProfile::WebKitWindows => "Windows / WebKit (legacy Safari)",
            UaProfile::FirefoxAndroidPhone => "Android Phone / Firefox 161",
            UaProfile::ChromeAndroidPhone => "Android Phone / Chrome 159",
            UaProfile::FirefoxAndroidTablet => "Android Tablet / Firefox 161",
            UaProfile::ChromeAndroidTablet => "Android Tablet / Chrome 159",
            UaProfile::SafariIPhone => "iPhone / Safari 26",
            UaProfile::SafariIPad => "iPad / Safari 26",
            UaProfile::ChromeIPhone => "iPhone / Chrome 159",
            UaProfile::FirefoxIPhone => "iPhone / Firefox 161",
        }
    }

    /// Menu section: `"default"`, `"desktop"` or `"mobile"`.
    pub fn section(self) -> &'static str {
        match self {
            UaProfile::Pluto => "default",
            UaProfile::FirefoxAndroidPhone
            | UaProfile::ChromeAndroidPhone
            | UaProfile::FirefoxAndroidTablet
            | UaProfile::ChromeAndroidTablet
            | UaProfile::SafariIPhone
            | UaProfile::SafariIPad
            | UaProfile::ChromeIPhone
            | UaProfile::FirefoxIPhone => "mobile",
            _ => "desktop",
        }
    }

    /// Browser family key: `"pluto"`, `"chrome"`, `"firefox"`,
    /// `"safari"`, `"edge"` or `"webkit"`.
    pub fn family(self) -> &'static str {
        match self {
            UaProfile::Pluto => "pluto",
            UaProfile::FirefoxWindows
            | UaProfile::FirefoxLinux
            | UaProfile::FirefoxFreeBsd
            | UaProfile::FirefoxEsrWindows
            | UaProfile::FirefoxMacOs
            | UaProfile::FirefoxAndroidPhone
            | UaProfile::FirefoxAndroidTablet
            | UaProfile::FirefoxIPhone => "firefox",
            UaProfile::SafariMacOs | UaProfile::SafariIPhone | UaProfile::SafariIPad => {
                "safari"
            }
            UaProfile::EdgeWindows => "edge",
            UaProfile::ChromeWindows
            | UaProfile::ChromeMacOs
            | UaProfile::ChromeLinux
            | UaProfile::ChromeAndroidPhone
            | UaProfile::ChromeAndroidTablet
            | UaProfile::ChromeIPhone => "chrome",
            UaProfile::WebKitLinux | UaProfile::WebKitWindows => "webkit",
        }
    }

    /// OS key: `"windows"`, `"linux"`, `"freebsd"`, `"macos"`,
    /// `"android"`, `"ios"`, or `"pluto"` for the default.
    pub fn os(self) -> &'static str {
        match self {
            UaProfile::Pluto => "pluto",
            UaProfile::FirefoxWindows
            | UaProfile::EdgeWindows
            | UaProfile::ChromeWindows
            | UaProfile::FirefoxEsrWindows
            | UaProfile::WebKitWindows => "windows",
            UaProfile::FirefoxLinux | UaProfile::ChromeLinux | UaProfile::WebKitLinux => {
                "linux"
            }
            UaProfile::FirefoxFreeBsd => "freebsd",
            UaProfile::SafariMacOs | UaProfile::ChromeMacOs | UaProfile::FirefoxMacOs => {
                "macos"
            }
            UaProfile::FirefoxAndroidPhone
            | UaProfile::ChromeAndroidPhone
            | UaProfile::FirefoxAndroidTablet
            | UaProfile::ChromeAndroidTablet => "android",
            UaProfile::SafariIPhone
            | UaProfile::SafariIPad
            | UaProfile::ChromeIPhone
            | UaProfile::FirefoxIPhone => "ios",
        }
    }

    /// The wire `User-Agent` / `navigator.userAgent` string.
    pub fn ua_string(self) -> &'static str {
        match self {
            // Record 133: flows from the workspace version, so
            // it can never drift from the `version` output.
            UaProfile::Pluto => concat!("Pluto/", env!("CARGO_PKG_VERSION")),
            UaProfile::FirefoxWindows => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:161.0) Gecko/20100101 Firefox/161.0"
            }
            UaProfile::FirefoxLinux => {
                "Mozilla/5.0 (X11; Linux x86_64; rv:161.0) Gecko/20100101 Firefox/161.0"
            }
            UaProfile::FirefoxFreeBsd => {
                "Mozilla/5.0 (X11; FreeBSD amd64; rv:161.0) Gecko/20100101 Firefox/161.0"
            }
            UaProfile::SafariMacOs => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"
            }
            UaProfile::EdgeWindows => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.0.0"
            }
            UaProfile::ChromeWindows => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
            }
            UaProfile::FirefoxEsrWindows => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:153.0) Gecko/20100101 Firefox/153.0"
            }
            UaProfile::ChromeMacOs => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
            }
            UaProfile::ChromeLinux => {
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
            }
            UaProfile::FirefoxMacOs => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0"
            }
            UaProfile::WebKitLinux => {
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"
            }
            // Legacy Safari for Windows, as it last shipped.
            UaProfile::WebKitWindows => {
                "Mozilla/5.0 (Windows NT 6.1; WOW64) AppleWebKit/534.57.2 (KHTML, like Gecko) Version/5.1.7 Safari/534.57.2"
            }
            UaProfile::FirefoxAndroidPhone => {
                "Mozilla/5.0 (Android 16; Mobile; rv:161.0) Gecko/161.0 Firefox/161.0"
            }
            UaProfile::ChromeAndroidPhone => {
                "Mozilla/5.0 (Linux; Android 16; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Mobile Safari/537.36"
            }
            UaProfile::FirefoxAndroidTablet => {
                "Mozilla/5.0 (Android 16; Tablet; rv:161.0) Gecko/161.0 Firefox/161.0"
            }
            UaProfile::ChromeAndroidTablet => {
                "Mozilla/5.0 (Linux; Android 16; SM-X710) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36"
            }
            UaProfile::SafariIPhone => {
                "Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/605.1.15"
            }
            UaProfile::SafariIPad => {
                "Mozilla/5.0 (iPad; CPU OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/605.1.15"
            }
            UaProfile::ChromeIPhone => {
                "Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/159.0.0.0 Mobile/15E148 Safari/605.1.15"
            }
            UaProfile::FirefoxIPhone => {
                "Mozilla/5.0 (iPhone; CPU iPhone OS 26_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/161.0 Mobile/15E148 Safari/605.1.15"
            }
        }
    }

    /// True for the mobile section (phones and tablets). Note
    /// the client-hints `mobile` flag is narrower: tablets
    /// report `?0`, as real Chrome tablets do.
    pub fn is_mobile(self) -> bool {
        self.section() == "mobile"
    }

    /// `navigator.platform` for this profile.
    pub fn navigator_platform(self) -> &'static str {
        match self.os() {
            "windows" => "Win32",
            "macos" => "MacIntel",
            "linux" => "Linux x86_64",
            "freebsd" => "FreeBSD amd64",
            "android" => "Linux armv8l",
            "ios" => match self {
                UaProfile::SafariIPad => "iPad",
                _ => "iPhone",
            },
            // Pluto claims no platform of its own.
            _ => "",
        }
    }

    /// `navigator.vendor` for this profile.
    pub fn vendor(self) -> &'static str {
        match self.family() {
            "chrome" | "edge" => "Google Inc.",
            "safari" | "webkit" => "Apple Computer, Inc.",
            // Firefox and Pluto report an empty vendor.
            _ => "",
        }
    }

    /// Compact toolbar label, e.g. `"Chrome/Win"`.
    pub fn short_label(self) -> &'static str {
        match self {
            UaProfile::Pluto => "Pluto",
            UaProfile::FirefoxWindows => "Firefox/Win",
            UaProfile::FirefoxLinux => "Firefox/Linux",
            UaProfile::FirefoxFreeBsd => "Firefox/FreeBSD",
            UaProfile::SafariMacOs => "Safari/Mac",
            UaProfile::EdgeWindows => "Edge/Win",
            UaProfile::ChromeWindows => "Chrome/Win",
            UaProfile::FirefoxEsrWindows => "Firefox ESR/Win",
            UaProfile::ChromeMacOs => "Chrome/Mac",
            UaProfile::ChromeLinux => "Chrome/Linux",
            UaProfile::FirefoxMacOs => "Firefox/Mac",
            UaProfile::WebKitLinux => "WebKit/Linux",
            UaProfile::WebKitWindows => "WebKit/Win",
            UaProfile::FirefoxAndroidPhone => "Firefox/Android",
            UaProfile::ChromeAndroidPhone => "Chrome/Android",
            UaProfile::FirefoxAndroidTablet => "Firefox/Android Tab",
            UaProfile::ChromeAndroidTablet => "Chrome/Android Tab",
            UaProfile::SafariIPhone => "Safari/iPhone",
            UaProfile::SafariIPad => "Safari/iPad",
            UaProfile::ChromeIPhone => "Chrome/iPhone",
            UaProfile::FirefoxIPhone => "Firefox/iPhone",
        }
    }

    /// Low-entropy client hints, for Chromium-family desktop
    /// and Android profiles only. Firefox, Safari/WebKit and
    /// Pluto send no `Sec-CH-UA*`; neither does iOS Chrome
    /// (CriOS is WebKit underneath and sends none).
    pub fn client_hints(self) -> Option<ClientHints> {
        const CHROME_BRANDS: &str =
            "\"Chromium\";v=\"159\", \"Google Chrome\";v=\"159\", \"Not-A.Brand\";v=\"99\"";
        const EDGE_BRANDS: &str =
            "\"Chromium\";v=\"145\", \"Microsoft Edge\";v=\"145\", \"Not-A.Brand\";v=\"99\"";
        Some(match self {
            UaProfile::ChromeWindows => ClientHints {
                brands: CHROME_BRANDS,
                mobile: false,
                platform: "Windows",
            },
            UaProfile::ChromeMacOs => ClientHints {
                brands: CHROME_BRANDS,
                mobile: false,
                platform: "macOS",
            },
            UaProfile::ChromeLinux => ClientHints {
                brands: CHROME_BRANDS,
                mobile: false,
                platform: "Linux",
            },
            UaProfile::EdgeWindows => ClientHints {
                brands: EDGE_BRANDS,
                mobile: false,
                platform: "Windows",
            },
            UaProfile::ChromeAndroidPhone => ClientHints {
                brands: CHROME_BRANDS,
                mobile: true,
                platform: "Android",
            },
            UaProfile::ChromeAndroidTablet => ClientHints {
                brands: CHROME_BRANDS,
                mobile: false,
                platform: "Android",
            },
            _ => return None,
        })
    }

    /// The legacy three-mode view of this profile, for compat
    /// callers only: Chromium family (Chrome, Edge) reads as
    /// `Chrome`, Firefox as `Firefox`, and Pluto / Safari /
    /// WebKit collapse to `Pluto`. The profile itself is the
    /// authoritative identity.
    pub fn mode(self) -> UserAgentMode {
        match self.family() {
            "chrome" | "edge" => UserAgentMode::Chrome,
            "firefox" => UserAgentMode::Firefox,
            _ => UserAgentMode::Pluto,
        }
    }
}

/// A deterministic pseudo-random catalog profile for `seed`,
/// never [`UaProfile::Pluto`] (the switcher's "Random" pick).
/// SplitMix64, so the same seed always picks the same profile
/// and no new dependency is needed.
pub fn random_ua_profile(seed: u64) -> UaProfile {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let pool = &UaProfile::ALL[1..];
    pool[(z % pool.len() as u64) as usize]
}

/// Stage 1D (UA/wire coherence): the ONE language source.
/// `navigator.language` / `navigator.languages` in pluto-js
/// read [`LANGUAGE`] / [`LANGUAGES`] and the wire sends
/// [`ACCEPT_LANGUAGE`] on every request Pluto builds
/// (navigations, subresources, `fetch()`, CORS preflights,
/// WebSocket handshakes), so script and wire can never claim
/// different locales. Pluto has no locale plumbing yet; when
/// it lands, this is the single place that changes.
pub const LANGUAGE: &str = "en-US";
pub const LANGUAGES: [&str; 2] = ["en-US", "en"];
pub const ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

struct UserAgentState {
    profile: UaProfile,
    overrides: HashMap<String, UaProfile>,
}

fn user_agent_state() -> &'static std::sync::RwLock<UserAgentState> {
    static STATE: std::sync::OnceLock<std::sync::RwLock<UserAgentState>> =
        std::sync::OnceLock::new();
    STATE.get_or_init(|| {
        // `PLUTO_UA_PROFILE` (catalog key) wins; the legacy
        // `PLUTO_UA_MODE` (`chrome` / `firefox` / `pluto`) is
        // the fallback so older shells keep working.
        let profile = std::env::var("PLUTO_UA_PROFILE")
            .ok()
            .and_then(|v| UaProfile::from_key(&v))
            .or_else(|| {
                std::env::var("PLUTO_UA_MODE")
                    .ok()
                    .and_then(|v| UserAgentMode::from_key(&v))
                    .map(UserAgentMode::profile)
            })
            .unwrap_or_default();
        let overrides = std::env::var("PLUTO_UA_OVERRIDES")
            .map(|v| parse_ua_overrides(&v))
            .unwrap_or_default();
        std::sync::RwLock::new(UserAgentState { profile, overrides })
    })
}

/// Parse `host=windows-chrome;other.example=firefox` override
/// lists. Legacy mode values (`chrome` / `firefox` / `pluto`)
/// parse to their catalog profiles.
pub fn parse_ua_overrides(text: &str) -> HashMap<String, UaProfile> {
    let mut out = HashMap::new();
    for entry in text.split(';') {
        if let Some((host, profile)) = entry.split_once('=')
            && let Some(profile) = UaProfile::from_key(profile)
        {
            out.insert(host.trim().to_ascii_lowercase(), profile);
        }
    }
    out
}

/// Serialise overrides back to the env/prefs string form,
/// sorted for stable files. Values are catalog keys, so a
/// legacy `host=chrome` round-trips as `host=linux-chrome`.
pub fn format_ua_overrides(overrides: &HashMap<String, UaProfile>) -> String {
    let mut entries: Vec<String> = overrides
        .iter()
        .map(|(host, profile)| format!("{host}={}", profile.key()))
        .collect();
    entries.sort();
    entries.join(";")
}

pub fn set_user_agent_profile(profile: UaProfile) {
    user_agent_state().write().unwrap().profile = profile;
}

pub fn user_agent_profile() -> UaProfile {
    user_agent_state().read().unwrap().profile
}

/// Compat wrapper: select the legacy mode's catalog profile.
pub fn set_user_agent_mode(mode: UserAgentMode) {
    set_user_agent_profile(mode.profile());
}

/// Compat wrapper: the legacy mode view of the live profile
/// (see [`UaProfile::mode`]).
pub fn user_agent_mode() -> UserAgentMode {
    user_agent_profile().mode()
}

pub fn set_user_agent_overrides(overrides: HashMap<String, UaProfile>) {
    user_agent_state().write().unwrap().overrides = overrides;
}

pub fn user_agent_overrides() -> HashMap<String, UaProfile> {
    user_agent_state().read().unwrap().overrides.clone()
}

/// The UA decision, pure: per-host override (exact host or a
/// parent domain of it) wins, then the global profile; the
/// `Pluto` profile keeps the record-95 Google exception
/// (claiming Windows Chrome there). Returns the EFFECTIVE
/// profile actually claimed for this URL, so every identity
/// surface — wire UA, client hints, `navigator.*` — derives
/// from the same decision and cannot disagree.
pub fn user_agent_profile_for_url_with(
    url: &str,
    profile: UaProfile,
    overrides: &HashMap<String, UaProfile>,
) -> UaProfile {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
    if let Some(host) = &host {
        // Longest matching override host wins.
        let mut best: Option<(&String, &UaProfile)> = None;
        for (override_host, override_profile) in overrides {
            if (host == override_host
                || host
                    .strip_suffix(override_host.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.')))
                && best.is_none_or(|(h, _)| override_host.len() > h.len())
            {
                best = Some((override_host, override_profile));
            }
        }
        if let Some((_, override_profile)) = best {
            return *override_profile;
        }
    }
    // Erin 2026-12-23: Google + sister domains claim Windows
    // Chrome latest (159.0.8154.113 stable, reduced UA
    // Chrome/159.0.0.0) so wire, hints and navigator.* agree.
    const GOOGLE_FAMILY: [&str; 5] = [
        "google.com", "gstatic.com", "googleapis.com",
        "googleusercontent.com", "recaptcha.net",
    ];
    if profile == UaProfile::Pluto
        && host.as_deref().is_some_and(|h| {
            GOOGLE_FAMILY
                .iter()
                .any(|d| h == *d || h.ends_with(&format!(".{d}")))
        })
    {
        UaProfile::ChromeWindows
    } else {
        profile
    }
}

/// The effective profile claimed for `url` under the live
/// global profile + overrides (see
/// [`user_agent_profile_for_url_with`]).
pub fn user_agent_profile_for_url(url: &str) -> UaProfile {
    let state = user_agent_state().read().unwrap();
    user_agent_profile_for_url_with(url, state.profile, &state.overrides)
}

pub fn user_agent_for_url_with(
    url: &str,
    profile: UaProfile,
    overrides: &HashMap<String, UaProfile>,
) -> &'static str {
    user_agent_profile_for_url_with(url, profile, overrides).ua_string()
}

pub fn user_agent_for_url(url: &str) -> &'static str {
    user_agent_profile_for_url(url).ua_string()
}

/// The legacy mode view of the effective profile for `url`
/// (see [`UaProfile::mode`]).
pub fn user_agent_mode_for_url_with(
    url: &str,
    profile: UaProfile,
    overrides: &HashMap<String, UaProfile>,
) -> UserAgentMode {
    user_agent_profile_for_url_with(url, profile, overrides).mode()
}

pub fn user_agent_mode_for_url(url: &str) -> UserAgentMode {
    user_agent_profile_for_url(url).mode()
}

/// Client hints for `url`, pure form: derived from the same
/// effective profile as the UA, so a per-host override or the
/// Google exception moves the hints with the UA.
pub fn client_hints_for_url_with(
    url: &str,
    profile: UaProfile,
    overrides: &HashMap<String, UaProfile>,
) -> Option<ClientHints> {
    user_agent_profile_for_url_with(url, profile, overrides).client_hints()
}

/// Client hints for `url` under the live global profile +
/// overrides; `None` when the claimed profile sends none.
pub fn client_hints_for_url(url: &str) -> Option<ClientHints> {
    user_agent_profile_for_url(url).client_hints()
}

#[cfg(test)]
fn user_agent_for(url: &Uri) -> &'static str {
    user_agent_for_url(&url.to_string())
}

/// Stage 1D: the browser-identity headers for one request —
/// `User-Agent`, `Accept-Language`, Fetch-Metadata
/// (`Sec-Fetch-Dest` / `-Mode` / `-Site`, plus `-User: ?1`
/// on navigations), and — ONLY when the effective UA profile
/// for the target is Chromium-family desktop/Android — the
/// low-entropy client hints (`Sec-CH-UA` / `-Mobile` /
/// `-Platform`) matching the claimed profile and the JS
/// `navigator.userAgentData` brands. Firefox, Safari/WebKit
/// and Pluto profiles send no client hints. No other
/// identity is invented: no fake `window.chrome`, no fake
/// plugins.
///
/// `initiator` is the URL/origin that caused the request:
/// the document origin for subresources / `fetch()` /
/// preflights / WebSockets, the previous document URL for a
/// navigation, or `None` for a browser-initiated navigation
/// with no initiator (`Sec-Fetch-Site: none`). An opaque or
/// unparseable initiator is `cross-site`, never same-origin.
///
/// Pure form (explicit profile + overrides) so tests never
/// mutate the process-global UA state.
pub fn identity_headers_with(
    target_url: &str,
    initiator: Option<&str>,
    destination: Destination,
    mode: RequestMode,
    profile: UaProfile,
    overrides: &HashMap<String, UaProfile>,
) -> Vec<(&'static str, String)> {
    let effective = user_agent_profile_for_url_with(target_url, profile, overrides);
    let mut headers = vec![
        ("user-agent", effective.ua_string().to_string()),
        ("accept-language", ACCEPT_LANGUAGE.to_string()),
        (
            "sec-fetch-dest",
            sec_fetch_dest(destination).to_string(),
        ),
        (
            "sec-fetch-mode",
            sec_fetch_mode(destination, mode).to_string(),
        ),
        (
            "sec-fetch-site",
            sec_fetch_site(target_url, initiator).to_string(),
        ),
    ];
    if destination == Destination::Document && mode == RequestMode::Navigate {
        headers.push(("sec-fetch-user", "?1".to_string()));
    }
    if let Some(hints) = effective.client_hints() {
        headers.push(("sec-ch-ua", hints.brands.to_string()));
        headers.push((
            "sec-ch-ua-mobile",
            if hints.mobile { "?1" } else { "?0" }.to_string(),
        ));
        headers.push((
            "sec-ch-ua-platform",
            format!("\"{}\"", hints.platform),
        ));
    }
    headers
}

/// [`identity_headers_with`] under the live global UA
/// profile + overrides — the form every wire path calls.
pub fn identity_headers(
    target_url: &str,
    initiator: Option<&str>,
    destination: Destination,
    mode: RequestMode,
) -> Vec<(&'static str, String)> {
    let state = user_agent_state().read().unwrap();
    identity_headers_with(
        target_url,
        initiator,
        destination,
        mode,
        state.profile,
        &state.overrides,
    )
}

/// Fetch-Metadata destination for Pluto's `Destination`:
/// the spec token for the resource kind actually being
/// fetched. `fetch()` / streams / WebSocket handshakes /
/// anything else are `empty` (the WebSocket-ness rides
/// `Sec-Fetch-Mode: websocket`, as Chrome sends it).
fn sec_fetch_dest(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => "document",
        Destination::Stylesheet => "style",
        Destination::Script => "script",
        Destination::Image => "image",
        Destination::Font => "font",
        Destination::Audio => "audio",
        Destination::Video => "video",
        Destination::Fetch
        | Destination::Stream
        | Destination::WebSocket
        | Destination::Other => "empty",
        Destination::Iframe => "iframe",
    }
}

fn sec_fetch_mode(destination: Destination, mode: RequestMode) -> &'static str {
    if destination == Destination::WebSocket {
        return "websocket";
    }
    match mode {
        RequestMode::Navigate => "navigate",
        RequestMode::NoCors => "no-cors",
        RequestMode::SameOrigin => "same-origin",
        RequestMode::Cors => "cors",
    }
}

/// Schemeful site relation between the initiator and the
/// target: `none` (no initiator — browser-initiated
/// navigation), `same-origin`, `same-site` (same scheme,
/// same registrable domain via the PSL — the jar's rule),
/// else `cross-site`. `ws`/`wss` targets compare as
/// `http`/`https` against the document origin.
fn sec_fetch_site(target_url: &str, initiator: Option<&str>) -> &'static str {
    let Some(initiator) = initiator else {
        return "none";
    };
    let (Ok(target), Ok(source)) = (Url::parse(target_url), Url::parse(initiator)) else {
        return "cross-site";
    };
    let (Some(target_host), Some(source_host)) = (target.host_str(), source.host_str())
    else {
        return "cross-site";
    };
    let target_scheme = match target.scheme() {
        "ws" => "http",
        "wss" => "https",
        other => other,
    };
    let source_scheme = match source.scheme() {
        "ws" => "http",
        "wss" => "https",
        other => other,
    };
    let target_port = target
        .port()
        .or(match target_scheme {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        });
    let source_port = source
        .port()
        .or(match source_scheme {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        });
    if target_scheme == source_scheme
        && target_host.eq_ignore_ascii_case(source_host)
        && target_port == source_port
    {
        return "same-origin";
    }
    if target_scheme == source_scheme
        && registrable_domain(target_host) == registrable_domain(source_host)
    {
        return "same-site";
    }
    "cross-site"
}

/// Registrable domain (eTLD+1) via the Public Suffix List;
/// the bare lowercased host when the PSL has none (IPs,
/// `localhost`) — the same rule `jar.rs` uses for same-site.
fn registrable_domain(host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    psl::domain_str(&lower).unwrap_or(&lower).to_string()
}

fn build_request(
    method: &Method,
    url: &Uri,
    request: &ResourceRequest,
    scheduler: &Scheduler,
    crossed_origin: bool,
    body_dropped: bool,
    // Stage 10 Rec 1: the entry being revalidated, if any —
    // `Some` only on the FIRST hop (the caller clears it when a
    // redirect is followed). Its validators become the
    // conditional-request headers.
    revalidate: Option<&CachedEntry>,
) -> Result<Request<Full<Bytes>>, NetError> {
    let accept = match request.destination {
        Destination::Document => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        Destination::Stylesheet => "text/css,*/*;q=0.1",
        Destination::Script => "*/*",
        Destination::Image => "image/avif,image/webp,image/apng,image/*,*/*;q=0.8",
        Destination::Font => "font/*,*/*;q=0.1",
        // Stage 16 Phase 1, Rec 2: media advertises what it is;
        // WebSocket never goes through this builder (its
        // handshake owns its headers, Rec 11) but the match must
        // stay total.
        Destination::Audio => "audio/*,*/*;q=0.8",
        Destination::Video => "video/*,*/*;q=0.8",
        Destination::Fetch
        | Destination::Stream
        | Destination::WebSocket
        | Destination::Other => "*/*",
        // Stage 4: a frame navigation asks for HTML like
        // a top-level document.
        Destination::Iframe => {
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
        }
    };
    let mut headers = header::HeaderMap::new();
    // Stage 1D: `User-Agent` is NOT inserted here — the whole
    // identity set (UA, Accept-Language, Sec-Fetch-*,
    // Chromium-profile Sec-CH-UA*) goes in AFTER the script
    // headers below, so a script-set `User-Agent` /
    // `Accept-Language` can never override the browser's own
    // claim (`Sec-*` names are already forbidden to script).
    headers.insert(
        header::ACCEPT,
        accept
            .parse()
            .map_err(|e| NetError::Request(format!("bad Accept header: {e}")))?,
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("gzip, deflate"),
    );
    // Record 174: plain-http through a proxy carries
    // Proxy-Authorization on the request itself (https auth
    // rides the CONNECT tunnel in the connector and must never
    // appear inside TLS to the origin). Inserted after script
    // headers below would let a script override it, so it goes
    // in here and script headers are forbidden from the name.
    if let Some(auth) = crate::proxy::proxy_authorization_for(url) {
        headers.insert(header::PROXY_AUTHORIZATION, auth);
    }
    if let Some(referer) = referer_for_request(request, url, scheduler)
        && let Ok(value) = referer.parse::<header::HeaderValue>()
    {
        headers.insert(header::REFERER, value);
    }
    if request.mode == RequestMode::Cors {
        let request_origin = Origin::from_url(&request.origin);
        if let Ok(value) =
            origin_header_for(&request_origin, url, request.credentials).parse()
        {
            headers.insert(header::ORIGIN, value);
        }
    }
    // Stage 9 Rec 2: the script's own headers ride the request
    // (they were classified — forbidden names rejected — by the
    // CORS preflight path for `Cors` mode). Forbidden names can
    // never be sent, so a same-origin fetch — where the classifier
    // never runs — cannot smuggle `Cookie` / `Host` / `Referer`
    // / `Origin` past it. Script headers override the defaults
    // above (a script-set `Accept` wins over the destination
    // default); unparseable names/values are dropped, never
    // fatal.
    for (name, value) in &request.headers {
        if is_forbidden_request_header(&name.to_ascii_lowercase(), value) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            header::HeaderValue::from_str(value),
        ) {
            headers.insert(name, value);
        }
    }
    // Stage 1D: browser-identity headers, derived fresh for
    // THIS hop's URL (a cross-origin redirect hop re-derives
    // `Sec-Fetch-Site` and the effective UA profile for the new
    // host) and inserted after script headers so they always
    // win. See `identity_headers`.
    {
        let initiator = initiator_for_request(request, scheduler);
        for (name, value) in identity_headers(
            &url.to_string(),
            initiator.as_deref(),
            request.destination,
            request.mode,
        ) {
            if let (Ok(name), Ok(value)) = (
                header::HeaderName::from_bytes(name.as_bytes()),
                header::HeaderValue::from_str(&value),
            ) {
                headers.insert(name, value);
            }
        }
    }
    // Stage 10 Rec 1: revalidation — the stored entry's
    // validators become conditional headers, so the server can
    // answer 304 instead of resending the body. Both when both
    // exist: the server may honour either.
    if let Some(entry) = revalidate {
        let (etag, last_modified) = entry.revalidation_headers();
        if let Some(etag) = etag
            && let Ok(value) = header::HeaderValue::from_str(&etag)
        {
            headers.insert(header::IF_NONE_MATCH, value);
        }
        if let Some(last_modified) = last_modified
            && let Ok(value) = header::HeaderValue::from_str(&last_modified)
        {
            headers.insert(header::IF_MODIFIED_SINCE, value);
        }
    }
    // Stage 9 Rec 3: the `Cookie` header comes from the jar —
    // never from script headers (forbidden above). Credentials
    // mode gates sending entirely: `omit` sends nothing,
    // `same-origin` only to the document's own origin, `include`
    // always (SameSite rules still apply inside the jar).
    // Computed for the URL actually being fetched, so a
    // cross-origin redirect hop looks its own cookies up fresh;
    // the redirect strip below still removes it when the hop
    // crossed origins.
    {
        let credentials_allow_cookies = match request.credentials {
            CredentialsMode::Omit => false,
            CredentialsMode::SameOrigin => Origin::from_url(&request.origin)
                .is_same_origin(&Origin::from_url(&url.to_string())),
            CredentialsMode::Include => true,
        };
        if credentials_allow_cookies {
            let method_is_safe = matches!(
                *method,
                Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
            );
            let is_top_level_navigation = request.destination == Destination::Document;
            if let Some(cookie) = scheduler.jar().lock().unwrap().cookie_header(
                &url.to_string(),
                &request.top_level_site,
                url_is_secure_str(&url.to_string()),
                method_is_safe,
                is_top_level_navigation,
            ) && let Ok(value) = header::HeaderValue::from_str(&cookie)
            {
                headers.insert(header::COOKIE, value);
            }
        }
    }
    // Redirect stripping (Stage 9 Rec 2): cross-origin hop, and
    // body-drop — see the doc comment above.
    strip_sensitive_headers_on_redirect(&mut headers, crossed_origin);
    if body_dropped {
        strip_request_body_headers(&mut headers);
    }
    let mut builder = Request::builder().method(method.clone()).uri(url.clone());
    for (name, value) in headers.iter() {
        builder = builder.header(name, value);
    }
    // Stage 13 Rec 6: a request body (form POST) rides here;
    // a redirect that converted the method to GET already dropped
    // it (`body_dropped`), and the body headers went with it.
    let body_bytes = if body_dropped {
        Bytes::new()
    } else {
        request
            .body
            .as_ref()
            .map(|b| Bytes::copy_from_slice(b))
            .unwrap_or_default()
    };
    builder
        .body(Full::new(body_bytes))
        .map_err(|e| NetError::Request(e.to_string()))
}

/// The `Referer` value for one request, or `None` when the policy
/// sends nothing (Stage 9 Rec 15).
///
/// The referrer source is the loader's context document URL when
/// it belongs to this request — for a subresource, the context
/// document's origin must equal the request's `origin`; for a
/// navigation, the context document *is* the referrer (the page
/// the navigation came from). With no usable context, the
/// request's `origin` string is the source: same-origin requests
/// then send the origin, not the full document URL (the frozen
/// wire shape carries no document URL — see `referrer.rs`).
/// Known deviation: a typed-URL navigation cannot be told apart
/// from a link navigation here (both arrive as `CommitNavigation`
/// with no signal), so a typed navigation also sends the previous
/// document as its referrer; telling them apart needs an IPC
/// change, deferred.
fn referer_for_request(
    request: &ResourceRequest,
    url: &Uri,
    scheduler: &Scheduler,
) -> Option<String> {
    // Record 116: a navigation committed from a `window.open`
    // with `noreferrer` sends no `Referer` at all — the opener
    // must not leak, whatever the loader's referrer context or
    // the policy says. This is checked first, before the
    // context is even read.
    if request.no_referrer {
        return None;
    }
    let request_url = Url::parse(&url.to_string()).ok()?;
    let ctx = scheduler.referrer_context().lock().unwrap().clone();
    let context_doc = ctx
        .document_url
        .as_deref()
        .and_then(|doc| Url::parse(doc).ok())
        .filter(|doc| {
            if request.destination == Destination::Document {
                true
            } else {
                pluto_ipc::origin_of(doc.as_str()) == request.origin
            }
        });
    // A navigation with no previous document sends no Referer at
    // all (a typed URL has no referrer); the `origin` fallback
    // below is only for subresources, whose `origin` *is* the
    // referring document's origin.
    let source = match context_doc {
        Some(doc) => doc,
        None if request.destination == Destination::Document => return None,
        None => Url::parse(&request.origin).ok()?,
    };
    referer_for(&source, &request_url, ctx.policy)
}

/// The shared client accessor, for `ResourceLoader`.
pub fn shared() -> &'static HttpsClient {
    shared_client()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Record 95: the UA override is host-scoped to google.com.
    /// google.com and its subdomains get the Chrome UA; everything
    /// else — including lookalike hosts — keeps `Pluto/0.10.46`.
    #[test]
    fn record95_user_agent_scoped_to_google_com() {
        let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
        let google = "https://www.google.com/".parse::<Uri>().unwrap();
        assert_eq!(user_agent_for(&google), chrome);
        let bare = "https://google.com/search?q=x".parse::<Uri>().unwrap();
        assert_eq!(user_agent_for(&bare), chrome);
        let sub = "https://maps.google.com/".parse::<Uri>().unwrap();
        assert_eq!(user_agent_for(&sub), chrome);
        for other in [
            "https://example.com/",
            "https://www.wikipedia.org/",
            "https://google.com.evil.com/",
            "https://notgoogle.com/",
        ] {
            let uri = other.parse::<Uri>().unwrap();
            assert_eq!(
                user_agent_for(&uri),
                concat!("Pluto/", env!("CARGO_PKG_VERSION")),
                "{other}"
            );
        }
    }

    /// Record 101: the string form answers the same question, so
    /// `navigator.userAgent` and the wire agree. Unparseable input
    /// is not Google.
    #[test]
    fn record101_user_agent_for_url_matches_wire() {
        let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
        assert_eq!(user_agent_for_url("https://www.google.com/"), chrome);
        assert_eq!(user_agent_for_url("https://google.com/search?q=x"), chrome);
        assert_eq!(user_agent_for_url("https://maps.google.com/"), chrome);
        for other in [
            "https://example.com/",
            "https://www.wikipedia.org/",
            "https://google.com.evil.com/",
            "https://notgoogle.com/",
            "not a url",
            "",
        ] {
            assert_eq!(
                user_agent_for_url(other),
                concat!("Pluto/", env!("CARGO_PKG_VERSION")),
                "{other}"
            );
        }
    }

    /// Record 133: the non-Google UA flows from the workspace
    /// version (`env!("CARGO_PKG_VERSION")`), so a version bump
    /// can never leave the UA behind again.
    #[test]
    fn record133_user_agent_tracks_crate_version() {
        let expected = format!("Pluto/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(user_agent_for_url("https://example.com/"), expected);
        assert_eq!(user_agent_for_url("not a url"), expected);
    }

    /// Record 174: UA switching — global modes, per-host
    /// overrides (exact + parent domain, longest wins), the
    /// Google exception only in Pluto mode, and the
    /// env/prefs override string round-trip. Pure function,
    /// so no process-global state is mutated under parallel
    /// tests.
    #[test]
    fn record174_user_agent_modes_and_overrides() {
        let none = HashMap::new();
        let pluto = format!("Pluto/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            user_agent_for_url_with("https://example.com/", UaProfile::Pluto, &none),
            pluto
        );
        assert!(
            user_agent_for_url_with("https://www.google.com/", UaProfile::Pluto, &none)
                .contains("Chrome/"),
            "record-95 Google exception stays in the Pluto profile"
        );
        assert!(
            user_agent_for_url_with("https://example.com/", UaProfile::ChromeLinux, &none)
                .contains("Chrome/")
        );
        assert!(
            user_agent_for_url_with("https://www.google.com/", UaProfile::FirefoxLinux, &none)
                .contains("Firefox/"),
            "explicit profile wins over the Google exception"
        );

        let overrides = parse_ua_overrides("github.com=chrome;example.com=firefox;bad=nope");
        assert_eq!(overrides.len(), 2, "invalid profile entry skipped");
        assert!(
            user_agent_for_url_with(
                "https://api.github.com/",
                UaProfile::Pluto,
                &overrides
            )
            .contains("Chrome/"),
            "parent-domain override applies to subdomains"
        );
        assert!(
            user_agent_for_url_with(
                "https://notgithub.com/",
                UaProfile::Pluto,
                &overrides
            )
            .starts_with("Pluto/"),
            "suffix without a dot boundary does not match"
        );
        assert_eq!(
            format_ua_overrides(&overrides),
            "example.com=linux-firefox;github.com=linux-chrome"
        );
        assert_eq!(UserAgentMode::from_key("CHROME"), Some(UserAgentMode::Chrome));
        assert_eq!(UserAgentMode::from_key("safari"), None);
    }

    /// UA switcher catalog: keys, menu labels and sections in
    /// menu order, unique keys/labels, key round-trip, and the
    /// legacy mode keys.
    #[test]
    fn ua_profile_catalog_keys_labels_sections() {
        let expected: [(&str, &str, &str); 21] = [
            ("pluto", "Default", "default"),
            ("windows-firefox", "Windows / Firefox 161", "desktop"),
            ("linux-firefox", "Linux / Firefox 161", "desktop"),
            ("freebsd-firefox", "FreeBSD / Firefox 161", "desktop"),
            ("macos-safari", "Mac OS X / Safari 26", "desktop"),
            ("windows-edge", "Windows / Edge 145", "desktop"),
            ("windows-chrome", "Windows / Chrome 159", "desktop"),
            ("windows-firefox-esr", "Windows / Firefox 153 ESR", "desktop"),
            ("macos-chrome", "Mac OS X / Chrome 159", "desktop"),
            ("linux-chrome", "Linux / Chrome 159", "desktop"),
            ("macos-firefox", "Mac OS X / Firefox 161", "desktop"),
            ("linux-webkit", "Linux / WebKit", "desktop"),
            ("windows-webkit", "Windows / WebKit (legacy Safari)", "desktop"),
            ("android-phone-firefox", "Android Phone / Firefox 161", "mobile"),
            ("android-phone-chrome", "Android Phone / Chrome 159", "mobile"),
            ("android-tablet-firefox", "Android Tablet / Firefox 161", "mobile"),
            ("android-tablet-chrome", "Android Tablet / Chrome 159", "mobile"),
            ("iphone-safari", "iPhone / Safari 26", "mobile"),
            ("ipad-safari", "iPad / Safari 26", "mobile"),
            ("iphone-chrome", "iPhone / Chrome 159", "mobile"),
            ("iphone-firefox", "iPhone / Firefox 161", "mobile"),
        ];
        assert_eq!(UaProfile::ALL.len(), expected.len());
        let mut keys = std::collections::HashSet::new();
        let mut labels = std::collections::HashSet::new();
        for (profile, (key, label, section)) in UaProfile::ALL.iter().zip(expected) {
            assert_eq!(profile.key(), key);
            assert_eq!(profile.label(), label);
            assert_eq!(profile.section(), section);
            assert_eq!(profile.is_mobile(), section == "mobile", "{key}");
            assert!(keys.insert(key), "duplicate key {key}");
            assert!(labels.insert(label), "duplicate label {label}");
            assert_eq!(UaProfile::from_key(key), Some(*profile), "{key}");
            assert!(!profile.short_label().is_empty(), "{key}");
            assert!(!profile.family().is_empty(), "{key}");
            assert!(!profile.os().is_empty(), "{key}");
        }
        // Legacy keys from the three-mode era.
        assert_eq!(UaProfile::from_key("chrome"), Some(UaProfile::ChromeLinux));
        assert_eq!(UaProfile::from_key("firefox"), Some(UaProfile::FirefoxLinux));
        assert_eq!(UaProfile::from_key("pluto"), Some(UaProfile::Pluto));
        assert_eq!(UaProfile::from_key(" Chrome "), Some(UaProfile::ChromeLinux));
        assert_eq!(UaProfile::from_key("safari"), None);
        assert_eq!(UaProfile::from_key(""), None);
        // Compat mode derivation.
        assert_eq!(UaProfile::ChromeWindows.mode(), UserAgentMode::Chrome);
        assert_eq!(UaProfile::EdgeWindows.mode(), UserAgentMode::Chrome);
        assert_eq!(UaProfile::FirefoxIPhone.mode(), UserAgentMode::Firefox);
        assert_eq!(UaProfile::SafariMacOs.mode(), UserAgentMode::Pluto);
        assert_eq!(UserAgentMode::Chrome.profile(), UaProfile::ChromeLinux);
        assert_eq!(UserAgentMode::Firefox.profile(), UaProfile::FirefoxLinux);
        assert_eq!(UaProfile::ChromeWindows.short_label(), "Chrome/Win");
    }

    /// Every profile's UA carries its family token and the
    /// version/platform tokens its label promises.
    #[test]
    fn ua_profile_ua_strings_carry_family_tokens() {
        for profile in UaProfile::ALL {
            let ua = profile.ua_string();
            let token = match (profile.family(), profile.os()) {
                ("pluto", _) => "Pluto/",
                ("chrome", "ios") => "CriOS/159.0.0.0",
                ("chrome", _) => "Chrome/159.0.0.0",
                ("firefox", "ios") => "FxiOS/161.0",
                ("firefox", _) if *profile == UaProfile::FirefoxEsrWindows => {
                    "Firefox/153.0"
                }
                ("firefox", _) => "Firefox/161.0",
                ("safari", "ios") => "Version/26.0 Mobile/15E148 Safari/605.1.15",
                ("safari", _) => "Version/26.0 Safari/605.1.15",
                ("edge", _) => "Edg/145.0.0.0",
                ("webkit", _) => "AppleWebKit/",
                other => panic!("unexpected family/os {other:?}"),
            };
            assert!(ua.contains(token), "{}: {ua} lacks {token}", profile.key());
        }
        assert!(UaProfile::FirefoxEsrWindows.ua_string().contains("rv:153.0"));
        assert!(UaProfile::FirefoxWindows.ua_string().contains("rv:161.0"));
        assert!(UaProfile::FirefoxFreeBsd
            .ua_string()
            .contains("(X11; FreeBSD amd64; rv:161.0)"));
        assert!(UaProfile::ChromeAndroidPhone
            .ua_string()
            .contains("Mobile Safari/537.36"));
        assert!(UaProfile::FirefoxAndroidPhone.ua_string().contains("; Mobile;"));
        assert!(UaProfile::FirefoxAndroidTablet.ua_string().contains("; Tablet;"));
        assert!(
            !UaProfile::ChromeAndroidTablet.ua_string().contains("Mobile"),
            "tablet Chrome sends no Mobile token"
        );
        // Script-visible identity agrees with the profile.
        assert_eq!(UaProfile::ChromeWindows.navigator_platform(), "Win32");
        assert_eq!(UaProfile::ChromeWindows.vendor(), "Google Inc.");
        assert_eq!(UaProfile::SafariIPhone.navigator_platform(), "iPhone");
        assert_eq!(UaProfile::SafariIPad.navigator_platform(), "iPad");
        assert_eq!(UaProfile::SafariMacOs.vendor(), "Apple Computer, Inc.");
        assert_eq!(UaProfile::FirefoxLinux.vendor(), "");
        assert_eq!(UaProfile::FirefoxLinux.navigator_platform(), "Linux x86_64");
    }

    /// Client hints exist exactly for Chromium desktop/Android
    /// and agree with the profile's OS and form factor.
    #[test]
    fn ua_profile_client_hints_agree_with_profile() {
        let win = UaProfile::ChromeWindows.client_hints().unwrap();
        assert_eq!(win.platform, "Windows");
        assert!(!win.mobile);
        assert_eq!(
            win.brands,
            "\"Chromium\";v=\"159\", \"Google Chrome\";v=\"159\", \"Not-A.Brand\";v=\"99\""
        );
        assert_eq!(UaProfile::ChromeMacOs.client_hints().unwrap().platform, "macOS");
        assert_eq!(UaProfile::ChromeLinux.client_hints().unwrap().platform, "Linux");
        let edge = UaProfile::EdgeWindows.client_hints().unwrap();
        assert_eq!(edge.platform, "Windows");
        assert!(edge.brands.contains("\"Microsoft Edge\";v=\"145\""), "{}", edge.brands);
        let phone = UaProfile::ChromeAndroidPhone.client_hints().unwrap();
        assert_eq!(phone.platform, "Android");
        assert!(phone.mobile);
        let tablet = UaProfile::ChromeAndroidTablet.client_hints().unwrap();
        assert_eq!(tablet.platform, "Android");
        assert!(!tablet.mobile, "tablet Chrome reports ?0");
        for profile in UaProfile::ALL {
            let chromium_hints = matches!(
                profile,
                UaProfile::ChromeWindows
                    | UaProfile::ChromeMacOs
                    | UaProfile::ChromeLinux
                    | UaProfile::EdgeWindows
                    | UaProfile::ChromeAndroidPhone
                    | UaProfile::ChromeAndroidTablet
            );
            assert_eq!(
                profile.client_hints().is_some(),
                chromium_hints,
                "{}",
                profile.key()
            );
        }
    }

    /// Overrides and the Google exception move UA and hints
    /// together, through the one profile decision.
    #[test]
    fn ua_override_and_google_exception_drive_hints() {
        let none = HashMap::new();
        // Google exception only in the Pluto profile, claiming
        // Windows Chrome with matching hints.
        assert_eq!(
            user_agent_profile_for_url_with(
                "https://www.google.com/",
                UaProfile::Pluto,
                &none
            ),
            UaProfile::ChromeWindows
        );
        for sister in [
            "https://www.gstatic.com/x.js",
            "https://fonts.googleapis.com/css",
            "https://lh3.googleusercontent.com/x",
            "https://www.recaptcha.net/recaptcha/api.js",
            "https://api.google.com/x",
        ] {
            assert_eq!(
                user_agent_profile_for_url_with(sister, UaProfile::Pluto, &none),
                UaProfile::ChromeWindows,
                "{sister}"
            );
        }
        let google_hints =
            client_hints_for_url_with("https://www.google.com/", UaProfile::Pluto, &none)
                .unwrap();
        assert_eq!(google_hints.platform, "Windows");
        assert!(!google_hints.mobile);
        assert_eq!(
            client_hints_for_url_with("https://example.com/", UaProfile::Pluto, &none),
            None
        );
        for profile in [UaProfile::FirefoxLinux, UaProfile::SafariMacOs] {
            assert_eq!(
                user_agent_profile_for_url_with(
                    "https://www.google.com/",
                    profile,
                    &none
                ),
                profile,
                "no Google exception outside Pluto"
            );
            assert_eq!(
                client_hints_for_url_with(
                    "https://www.google.com/",
                    profile,
                    &none
                ),
                None
            );
        }

        // Per-host override wins over the global profile for
        // both UA and hints, in both directions.
        let overrides =
            parse_ua_overrides("example.com=windows-chrome;google.com=linux-firefox");
        assert_eq!(
            user_agent_profile_for_url_with(
                "https://www.example.com/",
                UaProfile::Pluto,
                &overrides
            ),
            UaProfile::ChromeWindows
        );
        assert_eq!(
            client_hints_for_url_with(
                "https://www.example.com/",
                UaProfile::Pluto,
                &overrides
            )
            .unwrap()
            .platform,
            "Windows"
        );
        assert!(
            user_agent_for_url_with(
                "https://www.google.com/",
                UaProfile::ChromeWindows,
                &overrides
            )
            .contains("Firefox/161.0"),
            "override beats global profile and Google exception"
        );
        assert_eq!(
            client_hints_for_url_with(
                "https://www.google.com/",
                UaProfile::ChromeWindows,
                &overrides
            ),
            None,
            "Firefox override sends no hints"
        );

        // The wire identity set carries the same hints.
        let headers = identity_headers_with(
            "https://example.com/",
            None,
            Destination::Document,
            RequestMode::Navigate,
            UaProfile::ChromeAndroidPhone,
            &none,
        );
        let get = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("user-agent"), Some(UaProfile::ChromeAndroidPhone.ua_string()));
        assert_eq!(get("sec-ch-ua-mobile"), Some("?1"));
        assert_eq!(get("sec-ch-ua-platform"), Some("\"Android\""));
        assert!(get("sec-ch-ua").is_some_and(|b| b.contains("Google Chrome")));
        let headers = identity_headers_with(
            "https://example.com/",
            None,
            Destination::Document,
            RequestMode::Navigate,
            UaProfile::FirefoxWindows,
            &none,
        );
        assert!(
            headers.iter().all(|(n, _)| !n.starts_with("sec-ch-ua")),
            "Firefox profile sends no client hints: {headers:?}"
        );
    }

    /// Stage 1D: the identity set on every wire path —
    /// Accept-Language from the one language source (the
    /// same constants `navigator.language(s)` read),
    /// truthful Fetch-Metadata per destination/mode/site,
    /// `Sec-Fetch-User` only on navigations, and client
    /// hints only for Chromium claims. Pure form: no
    /// process-global UA state is touched.
    #[test]
    fn stage1d_identity_headers_coherent() {
        let none = HashMap::new();
        let get = |headers: &[(&str, String)], name: &str| {
            headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };

        // Browser-initiated navigation, Pluto profile: site
        // `none`, user `?1`, no client hints, Pluto UA.
        let headers = identity_headers_with(
            "https://example.com/",
            None,
            Destination::Document,
            RequestMode::Navigate,
            UaProfile::Pluto,
            &none,
        );
        assert_eq!(
            get(&headers, "user-agent").as_deref(),
            Some(UaProfile::Pluto.ua_string())
        );
        assert_eq!(
            get(&headers, "accept-language").as_deref(),
            Some("en-US,en;q=0.9")
        );
        assert_eq!(ACCEPT_LANGUAGE, "en-US,en;q=0.9");
        assert_eq!(LANGUAGE, "en-US");
        assert_eq!(LANGUAGES, ["en-US", "en"]);
        assert_eq!(get(&headers, "sec-fetch-dest").as_deref(), Some("document"));
        assert_eq!(get(&headers, "sec-fetch-mode").as_deref(), Some("navigate"));
        assert_eq!(get(&headers, "sec-fetch-site").as_deref(), Some("none"));
        assert_eq!(get(&headers, "sec-fetch-user").as_deref(), Some("?1"));
        assert!(headers.iter().all(|(n, _)| !n.starts_with("sec-ch-ua")));

        // Link navigation from another site, Chrome profile:
        // cross-site, hints match the claimed UA version.
        let headers = identity_headers_with(
            "https://example.com/page",
            Some("https://news.example.org/article"),
            Destination::Document,
            RequestMode::Navigate,
            UaProfile::ChromeLinux,
            &none,
        );
        assert_eq!(get(&headers, "sec-fetch-site").as_deref(), Some("cross-site"));
        assert_eq!(get(&headers, "sec-fetch-user").as_deref(), Some("?1"));
        let ua = get(&headers, "user-agent").unwrap();
        let major = ua
            .split("Chrome/")
            .nth(1)
            .and_then(|rest| rest.split('.').next())
            .unwrap()
            .to_string();
        assert!(
            get(&headers, "sec-ch-ua")
                .is_some_and(|b| b.contains(&format!("\"Google Chrome\";v=\"{major}\""))),
            "hint version must match claimed UA: {headers:?}"
        );
        assert_eq!(get(&headers, "sec-ch-ua-mobile").as_deref(), Some("?0"));
        assert_eq!(
            get(&headers, "sec-ch-ua-platform").as_deref(),
            Some("\"Linux\"")
        );

        // Subresource destinations + modes + site relations.
        for (destination, mode, target, initiator, dest, fetch_mode, site) in [
            (
                Destination::Stylesheet,
                RequestMode::NoCors,
                "https://example.com/app.css",
                "https://example.com",
                "style",
                "no-cors",
                "same-origin",
            ),
            (
                Destination::Script,
                RequestMode::NoCors,
                "https://cdn.example.com/app.js",
                "https://example.com",
                "script",
                "no-cors",
                "same-site",
            ),
            (
                Destination::Image,
                RequestMode::NoCors,
                "https://images.other.net/x.png",
                "https://example.com",
                "image",
                "no-cors",
                "cross-site",
            ),
            (
                Destination::Font,
                RequestMode::Cors,
                "https://example.com/f.woff2",
                "https://example.com",
                "font",
                "cors",
                "same-origin",
            ),
            (
                Destination::Fetch,
                RequestMode::Cors,
                "https://api.example.com/data",
                "https://example.com",
                "empty",
                "cors",
                "same-site",
            ),
            (
                Destination::Audio,
                RequestMode::NoCors,
                "https://example.com/a.mp3",
                "https://example.com",
                "audio",
                "no-cors",
                "same-origin",
            ),
            (
                Destination::Video,
                RequestMode::NoCors,
                "https://example.com/v.mp4",
                "https://example.com",
                "video",
                "no-cors",
                "same-origin",
            ),
            // Schemeful same-site: https page -> http target
            // on the SAME host is cross-site, not same-origin.
            (
                Destination::Image,
                RequestMode::NoCors,
                "http://example.com/x.png",
                "https://example.com",
                "image",
                "no-cors",
                "cross-site",
            ),
            // Opaque initiator: never same-origin.
            (
                Destination::Fetch,
                RequestMode::Cors,
                "https://example.com/data",
                "null",
                "empty",
                "cors",
                "cross-site",
            ),
            // WebSocket handshake: dest empty, mode websocket,
            // wss compares as https against the document.
            (
                Destination::WebSocket,
                RequestMode::Cors,
                "wss://example.com/socket",
                "https://example.com",
                "empty",
                "websocket",
                "same-origin",
            ),
        ] {
            let headers = identity_headers_with(
                target,
                Some(initiator),
                destination,
                mode,
                UaProfile::FirefoxLinux,
                &none,
            );
            assert_eq!(
                get(&headers, "sec-fetch-dest").as_deref(),
                Some(dest),
                "{destination:?} {target}"
            );
            assert_eq!(
                get(&headers, "sec-fetch-mode").as_deref(),
                Some(fetch_mode),
                "{destination:?} {target}"
            );
            assert_eq!(
                get(&headers, "sec-fetch-site").as_deref(),
                Some(site),
                "{destination:?} {target} from {initiator}"
            );
            assert_eq!(
                get(&headers, "sec-fetch-user"),
                None,
                "Sec-Fetch-User is navigation-only"
            );
            assert!(
                get(&headers, "user-agent")
                    .is_some_and(|ua| ua.contains("Firefox/")),
                "Firefox profile UA: {headers:?}"
            );
            assert!(
                headers.iter().all(|(n, _)| !n.starts_with("sec-ch-ua")),
                "Firefox sends no client hints: {headers:?}"
            );
            assert_eq!(
                get(&headers, "accept-language").as_deref(),
                Some(ACCEPT_LANGUAGE)
            );
        }

        // Google exception: Pluto profile claims Chrome on
        // google.com, so hints ride along there — and only
        // there.
        let headers = identity_headers_with(
            "https://www.google.com/",
            None,
            Destination::Document,
            RequestMode::Navigate,
            UaProfile::Pluto,
            &none,
        );
        assert!(
            get(&headers, "user-agent")
                .is_some_and(|ua| ua.contains("Chrome/")),
            "Google exception UA: {headers:?}"
        );
        assert!(get(&headers, "sec-ch-ua").is_some());
    }

    /// Random pick: deterministic per seed, never Pluto, and
    /// actually spreads across the catalog.
    #[test]
    fn ua_random_profile_deterministic_never_pluto() {
        let mut seen = std::collections::HashSet::new();
        for seed in 0..10_000u64 {
            let pick = random_ua_profile(seed);
            assert_ne!(pick, UaProfile::Pluto, "seed {seed}");
            assert_eq!(pick, random_ua_profile(seed), "seed {seed} not deterministic");
            seen.insert(pick);
        }
        assert!(seen.len() > 10, "only {} distinct picks", seen.len());
    }

    /// Local server: every request gets a canned response by path.
    /// Slow paths sleep, so scheduler behaviour (caps, priority,
    /// cancellation) is observable. The response includes a
    /// `Connection: close` so hyper does not pool across requests
    /// in these tests (pooling is covered by the shared-client
    /// tests, not by the scheduler tests).
    async fn serve(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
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
                    .unwrap_or("/");
                let has_gzip_accept = request.to_ascii_lowercase().contains("accept-encoding:")
                    && request.to_ascii_lowercase().contains("gzip");
                let (status, headers, body): (&str, String, Vec<u8>) = match path {
                    "/ok" => (
                        "200 OK",
                        "Content-Type: text/html".into(),
                        b"hello".to_vec(),
                    ),
                    p if p.starts_with("/slow") => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        ("200 OK", "Content-Type: text/html".into(), b"slow".to_vec())
                    }
                    "/gzip" => {
                        let plain = b"gzipped body".to_vec();
                        let mut e = flate2::write::GzEncoder::new(
                            Vec::new(),
                            flate2::Compression::default(),
                        );
                        use std::io::Write as _;
                        e.write_all(&plain).unwrap();
                        let compressed = e.finish().unwrap();
                        (
                            "200 OK",
                            format!(
                                "Content-Type: text/html\r\nContent-Encoding: gzip\r\nX-Saw-Gzip-Accept: {}",
                                has_gzip_accept
                            ),
                            compressed,
                        )
                    }
                    "/deflate" => {
                        let plain = b"deflated body".to_vec();
                        let mut e = flate2::write::ZlibEncoder::new(
                            Vec::new(),
                            flate2::Compression::default(),
                        );
                        use std::io::Write as _;
                        e.write_all(&plain).unwrap();
                        let compressed = e.finish().unwrap();
                        (
                            "200 OK",
                            "Content-Type: text/html\r\nContent-Encoding: deflate".into(),
                            compressed,
                        )
                    }
                    "/big" => {
                        // 1 MiB of 'a' — over the test cap path only
                        // when a small destination cap is set; the
                        // document cap is 10 MiB, so this stays
                        // under it. Used for streaming checks.
                        (
                            "200 OK",
                            "Content-Type: text/html".into(),
                            vec![b'a'; 1024 * 1024],
                        )
                    }
                    "/redirect303" => ("303 See Other", "Location: /ok".into(), Vec::new()),
                    "/loop" => ("302 Found", "Location: /loop".into(), Vec::new()),
                    // Stage 9 Rec 2 (CORS): canned CORS responses.
                    // `/cors-ok` grants any origin; `/cors-none`
                    // grants none; `/cors-echo` grants exactly
                    // `http://example.com` with credentials;
                    // `/cors-star-cred` grants `*` with credentials
                    // (which must still fail for `include`);
                    // `/cors-expose` exposes one custom header.
                    "/cors-ok" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nX-Custom: secret"
                            .into(),
                        b"cors-body".to_vec(),
                    ),
                    "/cors-none" => (
                        "200 OK",
                        "Content-Type: text/plain".into(),
                        b"no-cors".to_vec(),
                    ),
                    "/cors-echo" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nAccess-Control-Allow-Origin: http://example.com\r\nAccess-Control-Allow-Credentials: true"
                            .into(),
                        b"echo".to_vec(),
                    ),
                    "/cors-star-cred" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Credentials: true"
                            .into(),
                        b"star".to_vec(),
                    ),
                    "/cors-expose" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: X-Custom\r\nX-Custom: shown\r\nX-Hidden: no"
                            .into(),
                        b"exposed".to_vec(),
                    ),
                    // Stage 9 Rec 6: a download response.
                    "/download" => (
                        "200 OK",
                        "Content-Type: application/zip\r\nContent-Disposition: attachment; filename=\"f.zip\""
                            .into(),
                        b"zipbytes".to_vec(),
                    ),
                    // Stage 9 Rec 3 (cookie jar): sets one cookie;
                    // the intake runs before the `Set-Cookie`
                    // strip, so the jar keeps it while the
                    // renderer never sees the header.
                    "/set-cookie" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nSet-Cookie: session=abc123; Path=/"
                            .into(),
                        b"set".to_vec(),
                    ),
                    // Stage 9 Rec 3: echoes the request's `Cookie:`
                    // header value back as the body (`(none)` when
                    // the request carried none).
                    "/echo-cookie" => {
                        let cookie = request
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                            .map(|l| l[7..].trim().to_string())
                            .unwrap_or_else(|| "(none)".to_string());
                        ("200 OK", "Content-Type: text/plain".into(), cookie.into_bytes())
                    }
                    // Stage 9 Rec 8 (CSP): a document whose policy
                    // forbids every image (`img-src 'none'`).
                    "/csp-doc" => (
                        "200 OK",
                        "Content-Type: text/html\r\nContent-Security-Policy: img-src 'none'"
                            .into(),
                        b"doc".to_vec(),
                    ),
                    // M10 Rec 1: the same policy, report-only — a
                    // fetch that would violate it goes ahead, but
                    // the violation is still recorded.
                    "/csp-doc-report" => (
                        "200 OK",
                        "Content-Type: text/html\r\nContent-Security-Policy-Report-Only: img-src 'none'"
                            .into(),
                        b"doc".to_vec(),
                    ),
                    // Record 118: Google's /search 302 carries an
                    // ENFORCE CSP (`script-src 'nonce-…'
                    // 'strict-dynamic' …`) while the final document
                    // it redirects to carries none — the redirect's
                    // policy must not govern the final document's
                    // subresources (on-box it refused the sorry
                    // page's reCAPTCHA script).
                    "/csp-redirect-doc" => (
                        "302 Found",
                        "Location: /ok\r\nContent-Security-Policy: object-src 'none';base-uri 'self';script-src 'nonce-7Aiell3W8OAi_kLnNlwR2g' 'strict-dynamic' 'report-sample' 'unsafe-eval' 'unsafe-inline' https: http:"
                            .into(),
                        Vec::new(),
                    ),
                    // Record 118 control: the same strict-dynamic
                    // policy delivered WITH the document itself
                    // must still refuse the script.
                    "/csp-doc-strict" => (
                        "200 OK",
                        "Content-Type: text/html\r\nContent-Security-Policy: object-src 'none';base-uri 'self';script-src 'nonce-7Aiell3W8OAi_kLnNlwR2g' 'strict-dynamic' 'report-sample' 'unsafe-eval' 'unsafe-inline' https: http:"
                            .into(),
                        b"doc".to_vec(),
                    ),
                    // A redirect to an explicit target: the test
                    // passes the absolute target URL as
                    // `/redir?to=<url>` so one server can redirect
                    // onto a second server (a different origin).
                    p if p.starts_with("/redir?to=") => {
                        let target = p.trim_start_matches("/redir?to=");
                        (
                            "302 Found",
                            format!("Location: {target}"),
                            Vec::new(),
                        )
                    }
                    _ => ("404 Not Found", String::new(), Vec::new()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    }

    async fn test_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        format!("http://127.0.0.1:{}/", addr.port())
    }

    // --- Stage 10 Rec 1 (HTTP cache): a counting test server ---
    //
    // Every request it serves is recorded (path, conditional
    // headers, the `Vary`-selected header), so a test can prove
    // a second fetch issued NO network traffic at all — the
    // server simply never saw it.

    #[derive(Debug, Clone, Default)]
    struct CacheRequestRecord {
        path: String,
        if_none_match: Option<String>,
        if_modified_since: Option<String>,
        x_flavor: Option<String>,
    }

    #[derive(Default)]
    struct CacheServerState {
        requests: std::sync::Mutex<Vec<CacheRequestRecord>>,
    }

    impl CacheServerState {
        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn records(&self) -> Vec<CacheRequestRecord> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn header_value(request: &str, name: &str) -> Option<String> {
        request.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case(name) {
                Some(v.trim().to_string())
            } else {
                None
            }
        })
    }

    async fn cache_serve(listener: TcpListener, state: Arc<CacheServerState>) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let record = CacheRequestRecord {
                    path: path.clone(),
                    if_none_match: header_value(&request, "if-none-match"),
                    if_modified_since: header_value(&request, "if-modified-since"),
                    x_flavor: header_value(&request, "x-flavor"),
                };
                state.requests.lock().unwrap().push(record);
                let (status, headers, body): (&str, String, Vec<u8>) = match path.as_str() {
                    "/cacheable" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nCache-Control: max-age=60".into(),
                        b"cached-v1".to_vec(),
                    ),
                    "/revalidate" => {
                        if header_value(&request, "if-none-match").as_deref() == Some("\"v1\"") {
                            (
                                "304 Not Modified",
                                "Cache-Control: max-age=60\r\nETag: \"v1\"\r\nX-Version: 2".into(),
                                Vec::new(),
                            )
                        } else {
                            (
                                "200 OK",
                                "Content-Type: text/plain\r\nCache-Control: max-age=0\r\nETag: \"v1\"\r\nX-Version: 1"
                                    .into(),
                                b"v1-body".to_vec(),
                            )
                        }
                    }
                    "/nostore" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nCache-Control: no-store".into(),
                        b"ns".to_vec(),
                    ),
                    "/nocache" => {
                        if header_value(&request, "if-none-match").as_deref() == Some("\"nc1\"") {
                            (
                                "304 Not Modified",
                                "Cache-Control: no-cache\r\nETag: \"nc1\"".into(),
                                Vec::new(),
                            )
                        } else {
                            (
                                "200 OK",
                                "Content-Type: text/plain\r\nCache-Control: no-cache\r\nETag: \"nc1\""
                                    .into(),
                                b"nc-body".to_vec(),
                            )
                        }
                    }
                    "/private" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nCache-Control: private, max-age=60".into(),
                        b"priv".to_vec(),
                    ),
                    "/vary" => {
                        let flavor = header_value(&request, "x-flavor")
                            .unwrap_or_else(|| "default".to_string());
                        (
                            "200 OK",
                            "Content-Type: text/plain\r\nCache-Control: max-age=60\r\nVary: X-Flavor"
                                .into(),
                            format!("flavor-{flavor}").into_bytes(),
                        )
                    }
                    // Google's main stylesheet, verbatim header
                    // shape (live `curl -I`, 2026-11-30): a
                    // year-long max-age AND `Vary: Origin`. A
                    // conditional request revalidates to 304.
                    "/vary-origin" => {
                        if header_value(&request, "if-modified-since").as_deref()
                            == Some("Wed, 25 Nov 2026 18:24:10 GMT")
                        {
                            (
                                "304 Not Modified",
                                "Cache-Control: public, immutable, max-age=31536000\r\nVary: Origin\r\nLast-Modified: Wed, 25 Nov 2026 18:24:10 GMT"
                                    .into(),
                                Vec::new(),
                            )
                        } else {
                            (
                                "200 OK",
                                "Content-Type: text/css\r\nCache-Control: public, immutable, max-age=31536000\r\nVary: Origin\r\nLast-Modified: Wed, 25 Nov 2026 18:24:10 GMT"
                                    .into(),
                                b"css-v1".to_vec(),
                            )
                        }
                    }
                    // A response carrying no caching headers at
                    // all (the sandbox mirror's shape): no
                    // freshness, no validator.
                    "/bare" => (
                        "200 OK",
                        "Content-Type: text/plain".into(),
                        b"bare-body".to_vec(),
                    ),
                    p if p.starts_with("/fill?") => {
                        let size = p
                            .split("size=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0)
                            .min(10_000);
                        (
                            "200 OK",
                            "Content-Type: text/plain\r\nCache-Control: max-age=60".into(),
                            vec![b'x'; size],
                        )
                    }
                    _ => ("404 Not Found", String::new(), Vec::new()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    }

    async fn cache_test_server() -> (String, Arc<CacheServerState>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(CacheServerState::default());
        tokio::spawn(cache_serve(listener, Arc::clone(&state)));
        (format!("http://127.0.0.1:{}/", addr.port()), state)
    }

    /// A subresource ask from an explicit top-level site, for
    /// partition tests (the `request()` helper always uses the
    /// URL's own origin as the site).
    fn partitioned_request(
        id: u64,
        url: &str,
        site: &str,
        headers: Vec<(String, String)>,
    ) -> ResourceRequest {
        ResourceRequest {
            request_id: id,
            tab_id: 0,
            epoch: 1,
            url: url.to_string(),
            method: "GET".to_string(),
            headers,
            is_imageset: false,
            destination: Destination::Image,
            priority: Priority::Medium,
            mode: pluto_ipc::RequestMode::NoCors,
            credentials: CredentialsMode::SameOrigin,
            origin: site.to_string(),
            top_level_site: site.to_string(),
            upgrade_insecure_requests: false,
            integrity: None,
            nonce: None,
            csp_trusted: false,
            no_referrer: false,
            body: None,
        }
    }

    fn scheduler() -> Arc<Scheduler> {
        Arc::new(Scheduler::new(shared_client().clone(), 5))
    }

    fn request(
        id: u64,
        url: &str,
        destination: Destination,
        priority: Priority,
    ) -> ResourceRequest {
        let origin = origin_of_url(url);
        ResourceRequest {
            request_id: id,
            tab_id: 0,
            epoch: 1,
            url: url.to_string(),
                method: "GET".to_string(),
                headers: Vec::new(),
                is_imageset: false,
            destination,
            priority,
            mode: pluto_ipc::RequestMode::NoCors,
            credentials: CredentialsMode::SameOrigin,
            origin: origin.clone(),
            top_level_site: origin,
            upgrade_insecure_requests: false,
            integrity: None,
            nonce: None,
            csp_trusted: false,
            no_referrer: false,
            body: None,
        }
    }

    /// A request with an explicit document origin / mode /
    /// credentials — the CORS tests' requests are cross-origin
    /// with the local test server by construction (the document
    /// origin is `http://example.com`, the server is
    /// `http://127.0.0.1:<port>`).
    fn cors_request(
        id: u64,
        url: &str,
        origin: &str,
        mode: pluto_ipc::RequestMode,
        credentials: CredentialsMode,
        destination: Destination,
    ) -> ResourceRequest {
        ResourceRequest {
            request_id: id,
            tab_id: 0,
            epoch: 1,
            url: url.to_string(),
                method: "GET".to_string(),
                headers: Vec::new(),
                is_imageset: false,
            destination,
            priority: Priority::Medium,
            mode,
            credentials,
            origin: origin.to_string(),
            top_level_site: origin.to_string(),
            upgrade_insecure_requests: false,
            integrity: None,
            nonce: None,
            csp_trusted: false,
            no_referrer: false,
            body: None,
        }
    }

    async fn collect(
        mut rx: mpsc::Receiver<ResourceEvent>,
    ) -> (u16, Vec<(String, String)>, Vec<u8>, Option<String>) {
        let mut status = 0;
        let mut headers = Vec::new();
        let mut body = Vec::new();
        let mut terminal: Option<String> = None;
        while let Some(event) = rx.recv().await {
            match event {
                ResourceEvent::ResponseHeaders {
                    status: s,
                    headers: h,
                    ..
                } => {
                    status = s;
                    headers = h;
                }
                ResourceEvent::BodyChunk { bytes, .. } => body.extend_from_slice(&bytes),
                ResourceEvent::Done { .. } => break,
                ResourceEvent::Error { code, reason, .. } => {
                    terminal = Some(format!("{code}: {reason}"));
                    break;
                }
                ResourceEvent::Cancelled { .. } => {
                    terminal = Some("cancelled".to_string());
                    break;
                }
            }
        }
        (status, headers, body, terminal)
    }

    #[tokio::test]
    async fn fetch_streams_a_document_and_collects() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}ok"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        assert!(terminal.is_none());
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "content-type" && v == "text/html"),
            "headers arrive: {headers:?}"
        );
    }

    #[tokio::test]
    async fn gzip_body_is_decoded_and_accept_advertised() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}gzip"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"gzipped body", "gzip must decode, not arrive raw");
        assert!(terminal.is_none());
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "x-saw-gzip-accept" && v == "true"),
            "Accept-Encoding: gzip must be sent: {headers:?}"
        );
    }

    #[tokio::test]
    async fn deflate_body_is_decoded() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}deflate"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (_, _, body, terminal) = collect(rx).await;
        assert_eq!(body, b"deflated body");
        assert!(terminal.is_none());
    }

    #[tokio::test]
    async fn dedup_fans_one_fetch_out_to_two_waiters() {
        let base = test_server().await;
        let sched = scheduler();
        let url = format!("{base}slow");
        let rx1 = sched
            .submit(
                request(1, &url, Destination::Image, Priority::Low),
                CancellationToken::new(),
            )
            .await;
        let rx2 = sched
            .submit(
                request(2, &url, Destination::Image, Priority::Low),
                CancellationToken::new(),
            )
            .await;
        let (r1, r2) = tokio::join!(collect(rx1), collect(rx2));
        assert_eq!(r1.2, b"slow");
        assert_eq!(r2.2, b"slow");
        assert!(r1.3.is_none() && r2.3.is_none());
        // If dedup failed, the second request would have taken a
        // second 300 ms — the join above bounds the total time,
        // but the real proof is the server saw one request: the
        // slow path sleeps per request, so two fetches would take
        // ~600 ms sequential on one connection… (timing is not
        // asserted; the shared body + single Done is the signal).
    }

    #[tokio::test]
    async fn cancellation_by_token_ends_the_fetch() {
        let base = test_server().await;
        let sched = scheduler();
        let token = CancellationToken::new();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}slow"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                token.clone(),
            )
            .await;
        // Cancel while the server is still sleeping.
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
        let (_, _, _, terminal) = collect(rx).await;
        assert_eq!(terminal.as_deref(), Some("cancelled"));
    }

    #[tokio::test]
    async fn cancel_command_cancels_a_queued_request() {
        let base = test_server().await;
        let sched = scheduler();
        // Saturate the origin with 6 slow fetches, then queue a 7th.
        // Distinct query strings: identical asks would dedup into
        // one fetch (by design), which would defeat the saturation.
        let mut rxs = Vec::new();
        for id in 1..=6u64 {
            rxs.push(
                sched
                    .submit(
                        request(
                            id,
                            &format!("{base}slow?id={id}"),
                            Destination::Image,
                            Priority::Low,
                        ),
                        CancellationToken::new(),
                    )
                    .await,
            );
        }
        let queued = sched
            .submit(
                request(7, &format!("{base}ok"), Destination::Image, Priority::Low),
                CancellationToken::new(),
            )
            .await;
        sched.cancel(0, 7).await;
        let (_, _, _, terminal) = collect(queued).await;
        assert_eq!(terminal.as_deref(), Some("cancelled"));
        // Drain the saturating fetches so the test runtime ends clean.
        for rx in rxs {
            let _ = collect(rx).await;
        }
    }

    #[tokio::test]
    async fn record105_same_id_different_tabs_are_distinct_fetches() {
        // Record 105 at the scheduler level: two tabs minting the
        // same bare id are two distinct fetches, not one entry
        // overwriting the other — both complete with their own
        // bytes. Before the fix `in_flight` was keyed by the bare
        // id, so the second tab's `start` overwrote the first
        // tab's entry and the first tab starved (empty body, no
        // Done).
        let base = test_server().await;
        let sched = scheduler();
        let mut req1 = request(
            1,
            &format!("{base}slow?id=a"),
            Destination::Image,
            Priority::Low,
        );
        req1.tab_id = 1;
        let mut req2 = request(
            1,
            &format!("{base}slow?id=b"),
            Destination::Image,
            Priority::Low,
        );
        req2.tab_id = 2;
        let rx1 = sched.submit(req1, CancellationToken::new()).await;
        // The second tab's ask arrives while the first is still
        // in flight (the server holds /slow 300 ms).
        tokio::time::sleep(Duration::from_millis(50)).await;
        let rx2 = sched.submit(req2, CancellationToken::new()).await;
        let (r1, r2) = tokio::join!(collect(rx1), collect(rx2));
        assert_eq!(r1.2, b"slow", "tab 1 completes with its bytes");
        assert!(r1.3.is_none(), "tab 1 ends Done, not an error");
        assert_eq!(r2.2, b"slow", "tab 2 completes with its bytes");
        assert!(r2.3.is_none(), "tab 2 ends Done, not an error");
    }

    #[tokio::test]
    async fn record105_cancel_by_tab_and_id_leaves_the_other_tab_alone() {
        // Record 105 at the scheduler level: `cancel` takes the
        // (tab, id) pair, so cancelling tab 1's fetch never
        // touches tab 2's fetch with the same bare id.
        let base = test_server().await;
        let sched = scheduler();
        let mut req1 = request(
            1,
            &format!("{base}slow?id=a"),
            Destination::Image,
            Priority::Low,
        );
        req1.tab_id = 1;
        let mut req2 = request(
            1,
            &format!("{base}slow?id=b"),
            Destination::Image,
            Priority::Low,
        );
        req2.tab_id = 2;
        let rx1 = sched.submit(req1, CancellationToken::new()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let rx2 = sched.submit(req2, CancellationToken::new()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        sched.cancel(1, 1).await;
        let (r1, r2) = tokio::join!(collect(rx1), collect(rx2));
        assert_eq!(
            r1.3.as_deref(),
            Some("cancelled"),
            "tab 1's fetch is cancelled"
        );
        assert_eq!(r2.2, b"slow", "tab 2 completes with its bytes");
        assert!(r2.3.is_none(), "tab 2 ends Done, not an error");
    }

    #[tokio::test]
    async fn per_origin_cap_serialises_the_seventh_request() {
        let base = test_server().await;
        let sched = scheduler();
        let start = tokio::time::Instant::now();
        let mut rxs = Vec::new();
        for id in 1..=7u64 {
            rxs.push(
                sched
                    .submit(
                        request(
                            id,
                            &format!("{base}slow?id={id}"),
                            Destination::Image,
                            Priority::Low,
                        ),
                        CancellationToken::new(),
                    )
                    .await,
            );
        }
        for rx in rxs {
            let _ = collect(rx).await;
        }
        // 6 run concurrently (~300 ms); the 7th waits for one to
        // finish, so the total is ~600 ms, not ~300 ms.
        assert!(
            start.elapsed() >= Duration::from_millis(550),
            "7th request must wait for a slot: elapsed {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn redirect_303_is_followed() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}redirect303"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        assert!(terminal.is_none());
    }

    #[tokio::test]
    async fn redirect_loop_errors() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}loop"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("too_many_redirects")),
            "expected too_many_redirects, got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn mixed_content_blocks_a_script_on_an_https_page() {
        let base = test_server().await;
        let sched = scheduler();
        let mut req = request(1, &format!("{base}ok"), Destination::Script, Priority::High);
        // The page is https, the ask is http: blockable.
        req.origin = "https://example.com".to_string();
        req.top_level_site = "https://example.com".to_string();
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("mixed_content")),
            "expected mixed_content block, got {terminal:?}"
        );
    }

    // --- Stage 9 Rec 2: CORS through the live pipeline ---

    #[tokio::test]
    async fn cors_simple_cross_origin_fetch_succeeds_and_filters_headers() {
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-ok"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"cors-body");
        assert!(terminal.is_none(), "CORS fetch must succeed: {terminal:?}");
        // The filtered response keeps CORS-safelisted headers...
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "content-type" && v == "text/plain"),
            "content-type is safelisted: {headers:?}"
        );
        // ...and hides unexposed ones from script.
        assert!(
            headers.iter().all(|(k, _)| k != "x-custom"),
            "unexposed x-custom must be filtered: {headers:?}"
        );
    }

    /// Local server that records every request method + path, in
    /// order (M10 Rec 1): the preflight proof needs to see the
    /// OPTIONS round-trip before the real request. OPTIONS on
    /// `/api` grants the preflight (PUT + Authorization, Max-Age
    /// 60); PUT on `/api` answers 200 with the CORS grant.
    async fn recording_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_task = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen_task);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let mut parts = request.lines().next().unwrap_or("").split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("/").to_string();
                    seen.lock()
                        .unwrap()
                        .push(format!("{method} {path}"));
                    let response = if method == "OPTIONS" && path == "/api" {
                        "HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: PUT\r\nAccess-Control-Allow-Headers: Authorization\r\nAccess-Control-Max-Age: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else if method == "PUT" && path == "/api" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 6\r\nConnection: close\r\n\r\nput-ok"
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), seen)
    }

    #[tokio::test]
    async fn cors_preflight_fires_on_live_cross_origin_fetch() {
        // M10 Rec 1: the stale comment said a preflight never
        // fires on live traffic — the wire now carries the real
        // method + headers, so a script-set PUT with an
        // Authorization header must send OPTIONS before the PUT,
        // through the full fetch pipeline (not just the
        // preflight builder).
        let (base, seen) = recording_server().await;
        let sched = scheduler();
        let url = format!("{base}api");
        let mut req = cors_request(
            1,
            &url,
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        req.method = "PUT".to_string();
        req.headers = vec![("Authorization".to_string(), "Bearer test".to_string())];
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200, "terminal: {terminal:?}");
        assert_eq!(body, b"put-ok");
        assert!(terminal.is_none(), "preflighted fetch must succeed: {terminal:?}");
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["OPTIONS /api".to_string(), "PUT /api".to_string()],
            "the preflight must fire before the real request"
        );
        // The second identical fetch hits the preflight cache
        // (Max-Age 60): a PUT, no second OPTIONS.
        let mut req2 = cors_request(
            2,
            &url,
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        req2.method = "PUT".to_string();
        req2.headers = vec![("Authorization".to_string(), "Bearer test".to_string())];
        let rx2 = sched.submit(req2, CancellationToken::new()).await;
        let (status2, _, body2, terminal2) = collect(rx2).await;
        assert_eq!(status2, 200);
        assert_eq!(body2, b"put-ok");
        assert!(terminal2.is_none());
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "OPTIONS /api".to_string(),
                "PUT /api".to_string(),
                "PUT /api".to_string(),
            ],
            "the second fetch must reuse the cached preflight"
        );
    }

    #[tokio::test]
    async fn cors_fetch_without_allow_origin_fails() {
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-none"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("cors_blocked")),
            "expected cors_blocked, got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn cors_wildcard_plus_include_credentials_fails() {
        // `Access-Control-Allow-Origin: *` with `credentials:
        // include` ALWAYS fails, even with `Allow-Credentials:
        // true` (trap 1).
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-star-cred"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::Include,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("cors_blocked")),
            "expected cors_blocked, got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn cors_exact_origin_plus_include_credentials_succeeds() {
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-echo"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::Include,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"echo");
        assert!(terminal.is_none(), "exact-origin + include must pass: {terminal:?}");
    }

    #[tokio::test]
    async fn cors_expose_headers_filtering() {
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-expose"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"exposed");
        assert!(terminal.is_none());
        assert!(
            headers.iter().any(|(k, v)| k == "x-custom" && v == "shown"),
            "exposed x-custom must be visible: {headers:?}"
        );
        assert!(
            headers.iter().all(|(k, _)| k != "x-hidden"),
            "unexposed x-hidden must stay hidden: {headers:?}"
        );
    }

    #[tokio::test]
    async fn nocors_cross_origin_fetch_is_opaque() {
        // A `no-cors` fetch() cross-origin delivers the opaque
        // shape even when the server would grant CORS: status 0,
        // empty headers, null body — not the real response.
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}cors-ok"),
            "http://example.com",
            pluto_ipc::RequestMode::NoCors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 0);
        assert!(headers.is_empty(), "opaque headers must be empty: {headers:?}");
        assert!(body.is_empty(), "opaque body must be null/empty");
        assert!(terminal.is_none(), "opaque is a Done, not an error: {terminal:?}");
    }

    #[tokio::test]
    async fn cors_redirect_recomputes_tainting() {
        // A same-origin CORS fetch that 302s cross-origin becomes
        // a CORS request mid-flight: the final response is checked
        // against the final URL's origin.
        let target_base = test_server().await;
        let base = test_server().await;
        let sched = scheduler();
        // Redirect onto the second server's granting endpoint.
        let req = cors_request(
            1,
            &format!("{base}redir?to={target_base}cors-ok"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"cors-body");
        assert!(terminal.is_none(), "redirect to a granting origin must pass: {terminal:?}");
        // Redirect onto the second server's non-granting endpoint:
        // the recomputed check fails.
        let req = cors_request(
            2,
            &format!("{base}redir?to={target_base}cors-none"),
            "http://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("cors_blocked")),
            "expected cors_blocked after cross-origin redirect, got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn same_origin_mode_redirect_cross_origin_fails() {
        // The initial fetch is same-origin (the document origin IS
        // the first server's origin), so the pre-request gate
        // passes — but the 302 onto a second server (a different
        // origin: different port) re-runs the decision and fails.
        let target_base = test_server().await;
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}redir?to={target_base}ok"),
            base.trim_end_matches('/'),
            pluto_ipc::RequestMode::SameOrigin,
            CredentialsMode::SameOrigin,
            Destination::Fetch,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("cors_blocked")),
            "expected cors_blocked, got {terminal:?}"
        );
    }

    // --- Stage 9 Rec 6: mixed download + CORS-mode image ---

    #[tokio::test]
    async fn mixed_download_blocked_at_response() {
        // A top-level navigation (never mixed content at the
        // request gate) whose response says `attachment` is a
        // download from a secure context over http: blocked, not
        // auto-upgraded.
        let base = test_server().await;
        let sched = scheduler();
        let req = cors_request(
            1,
            &format!("{base}download"),
            "https://example.com",
            pluto_ipc::RequestMode::Navigate,
            CredentialsMode::SameOrigin,
            Destination::Document,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("mixed_content")),
            "expected mixed_content (download) block, got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn cors_mode_image_blocked_but_plain_image_upgrades() {
        // HTTPS-only would rewrite both URLs before the mixed gate
        // sees them — disable it to isolate the gate.
        let base = test_server().await;
        let sched = scheduler();
        sched.https_only().lock().unwrap().enabled = false;
        // `localhost` (a hostname, not an IP literal) so the gate
        // — not the IP rule — decides.
        let port = base
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches('/');
        let image_url = format!("http://localhost:{port}/x.png");
        // CORS-mode image: BLOCKED, never upgraded.
        let req = cors_request(
            1,
            &image_url,
            "https://example.com",
            pluto_ipc::RequestMode::Cors,
            CredentialsMode::SameOrigin,
            Destination::Image,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal
                .as_deref()
                .is_some_and(|t| t.starts_with("mixed_content")),
            "expected mixed_content block for a CORS-mode image, got {terminal:?}"
        );
        // Plain image: UPGRADED to https — the fetch then fails at
        // TLS (the test server speaks plain HTTP), which proves the
        // gate upgraded instead of blocking: the error is a
        // transport error, not a mixed-content block.
        let req = cors_request(
            2,
            &image_url,
            "https://example.com",
            pluto_ipc::RequestMode::NoCors,
            CredentialsMode::SameOrigin,
            Destination::Image,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal.as_deref().is_some_and(|t| t.starts_with("request")),
            "plain image must upgrade (TLS failure), not block: got {terminal:?}"
        );
    }

    #[tokio::test]
    async fn large_body_streams_in_chunks() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}big"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (_, _, body, terminal) = collect(rx).await;
        assert_eq!(body.len(), 1024 * 1024);
        assert!(terminal.is_none());
    }

    // --- Stage 9 Rec 5 / 15: front-of-pipeline upgrades + Referer ---

    fn scheduler_with_hsts(host: &str, header: &str) -> Arc<Scheduler> {
        let sched = scheduler();
        sched
            .hsts_store()
            .lock()
            .unwrap()
            .record(host, true, Some(header), SystemTime::now());
        sched
    }

    #[test]
    fn hsts_rewrite_runs_before_the_mixed_content_gate() {
        // An https page loading an http script would be BLOCKED
        // by the mixed-content gate — unless the host is a Known
        // HSTS Host, in which case the front-of-pipeline rewrite
        // upgrades it first and the gate then allows it.
        let sched = scheduler_with_hsts("example.com", "max-age=31536000");
        let mut url: Uri = "http://example.com/x.js".parse().unwrap();
        assert!(!sched.apply_secure_upgrade(&mut url));
        assert_eq!(url.to_string(), "https://example.com/x.js");
        assert_eq!(
            mixed_content_decision(
                "https://example.com",
                &url,
                Destination::Script,
                false,
                pluto_ipc::RequestMode::NoCors,
                Initiator::Normal
            ),
            MixedContentDecision::Allow
        );
        // Without the HSTS entry the same ask is blocked.
        let plain = scheduler();
        let mut url2: Uri = "http://example.com/x.js".parse().unwrap();
        // HTTPS-only is off by default (record 149), so a bare
        // http host would NOT be rewritten by it either — the
        // explicit disable below only pins that down, to
        // isolate the HSTS path from the preference.
        plain.https_only().lock().unwrap().enabled = false;
        assert!(!plain.apply_secure_upgrade(&mut url2));
        assert_eq!(
            mixed_content_decision(
                "https://example.com",
                &url2,
                Destination::Script,
                false,
                pluto_ipc::RequestMode::NoCors,
                Initiator::Normal
            ),
            MixedContentDecision::Block
        );
    }

    #[test]
    fn https_only_rewrite_applies_where_hsts_does_not() {
        let sched = scheduler();
        // Record 149: the mode is off by default, so a default
        // scheduler must NOT rewrite — and turning it on must
        // restore the old behaviour exactly.
        let mut plain_url: Uri = "http://example.com/x".parse().unwrap();
        assert!(!sched.apply_secure_upgrade(&mut plain_url));
        assert_eq!(plain_url.to_string(), "http://example.com/x");
        sched.https_only().lock().unwrap().enabled = true;
        let mut url: Uri = "http://example.com:80/x".parse().unwrap();
        assert!(sched.apply_secure_upgrade(&mut url));
        assert_eq!(url.to_string(), "https://example.com:443/x");
        // An exception bypasses it.
        sched
            .https_only()
            .lock()
            .unwrap()
            .add_exception("example.com");
        let mut url2: Uri = "http://example.com/x".parse().unwrap();
        assert!(!sched.apply_secure_upgrade(&mut url2));
        assert_eq!(url2.to_string(), "http://example.com/x");
        // IP literals never rewrite (no certificate to upgrade to).
        let mut ip: Uri = "http://127.0.0.1:8080/x".parse().unwrap();
        assert!(!sched.apply_secure_upgrade(&mut ip));
    }

    #[test]
    fn hsts_beats_https_only_for_the_same_host() {
        // Both would rewrite to the same URL; the point is the
        // HSTS path is consulted first (and the return value says
        // the rewrite was HSTS, not HTTPS-only, so a later failure
        // is not misreported as an HTTPS-only failure).
        let sched = scheduler_with_hsts("example.com", "max-age=31536000");
        let mut url: Uri = "http://example.com/x".parse().unwrap();
        assert!(!sched.apply_secure_upgrade(&mut url));
        assert_eq!(url.to_string(), "https://example.com/x");
    }

    #[test]
    fn referer_uses_the_context_document_url() {
        let sched = scheduler();
        sched
            .referrer_context()
            .lock()
            .unwrap()
            .document_url = Some("https://example.com/page?q=1".to_string());
        // Same-origin subresource: full URL.
        let req = request(1, "https://example.com/x.png", Destination::Image, Priority::Low);
        let referer = referer_for_request(
            &req,
            &"https://example.com/x.png".parse().unwrap(),
            &sched,
        );
        assert_eq!(referer.as_deref(), Some("https://example.com/page?q=1"));
        // Cross-origin subresource: origin only.
        let referer = referer_for_request(
            &req,
            &"https://cdn.example.org/x.png".parse().unwrap(),
            &sched,
        );
        assert_eq!(referer.as_deref(), Some("https://example.com"));
        // Downgrade: nothing.
        let referer = referer_for_request(
            &req,
            &"http://cdn.example.org/x.png".parse().unwrap(),
            &sched,
        );
        assert_eq!(referer, None);
    }

    #[test]
    fn referer_navigation_without_a_previous_document_is_none() {
        let sched = scheduler();
        let req = request(
            1,
            "https://example.com/",
            Destination::Document,
            Priority::VeryHigh,
        );
        assert_eq!(
            referer_for_request(&req, &"https://example.com/".parse().unwrap(), &sched),
            None
        );
    }

    #[test]
    fn referer_without_context_falls_back_to_the_origin() {
        // A subresource ask with no context (fresh loader, JS
        // fetch): the request's origin is the referrer source, so
        // same-origin sends the origin, not a full URL — the
        // documented wire-shape limitation.
        let sched = scheduler();
        let mut req = request(1, "https://example.com/x.js", Destination::Script, Priority::High);
        req.origin = "https://example.com".to_string();
        let referer = referer_for_request(
            &req,
            &"https://example.com/x.js".parse().unwrap(),
            &sched,
        );
        // The origin serialises with its (empty) path: the
        // referrer source here is the bare origin URL.
        assert_eq!(referer.as_deref(), Some("https://example.com/"));
    }

    #[test]
    fn referer_policy_header_is_recorded_from_document_responses() {
        let sched = scheduler();
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::REFERRER_POLICY,
            "strict-origin-when-cross-origin".parse().unwrap(),
        );
        sched.note_document_response(
            &"https://example.com/page".parse().unwrap(),
            &headers,
        );
        let ctx = sched.referrer_context().lock().unwrap().clone();
        assert_eq!(
            ctx.document_url.as_deref(),
            Some("https://example.com/page")
        );
        assert_eq!(
            ctx.policy,
            ReferrerPolicy::StrictOriginWhenCrossOrigin
        );
        // A document with no header resets to the default.
        let empty = header::HeaderMap::new();
        sched.note_document_response(&"https://other.com/".parse().unwrap(), &empty);
        let ctx = sched.referrer_context().lock().unwrap().clone();
        assert_eq!(ctx.policy, ReferrerPolicy::NoReferrerWhenDowngrade);
    }

    /// A local server that records the full request head of
    /// every request it sees (record 116): the test asserts
    /// on the exact bytes the fetch sent, not on a helper's
    /// return value.
    async fn header_recording_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_task = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen_task);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    seen.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf[..n]).to_string());
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                        )
                        .await;
                });
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), seen)
    }

    #[tokio::test]
    async fn record116_noreferrer_navigation_sends_no_referer_header() {
        // Record 116: a navigation committed from a
        // `window.open` with `noreferrer` must send no
        // `Referer` header on its document fetch — even
        // though the loader's referrer context still holds
        // the opener's URL (which WOULD send one without
        // the flag: the control below proves it). The
        // assertion is on the bytes the server received,
        // through the real `submit` path.
        //
        // The opener is `http`, not `https`: an https
        // opener to this http test server would suppress
        // the Referer by the downgrade policy alone and
        // the test would pass vacuously.
        let (base, seen) = header_recording_server().await;
        let sched = scheduler();
        sched
            .referrer_context()
            .lock()
            .unwrap()
            .document_url = Some("http://opener.example/page".to_string());
        let mut req = request(
            1,
            &format!("{base}page"),
            Destination::Document,
            Priority::VeryHigh,
        );
        req.no_referrer = true;
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _headers, body, _terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one document fetch, got: {seen:?}");
        assert!(
            !seen[0].to_ascii_lowercase().contains("referer:"),
            "noreferrer fetch must send no Referer header, got:\n{}",
            seen[0]
        );
    }

    #[tokio::test]
    async fn record116_same_navigation_without_noreferrer_sends_referer() {
        // Control for the test above: the identical fetch
        // with the flag off DOES send a `Referer` (the
        // opener's origin — cross-origin, so the full URL
        // is trimmed to the origin). Without this the
        // `noreferrer` test could pass vacuously.
        let (base, seen) = header_recording_server().await;
        let sched = scheduler();
        sched
            .referrer_context()
            .lock()
            .unwrap()
            .document_url = Some("http://opener.example/page".to_string());
        let req = request(
            1,
            &format!("{base}page"),
            Destination::Document,
            Priority::VeryHigh,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _headers, body, _terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one document fetch, got: {seen:?}");
        assert!(
            seen[0]
                .to_ascii_lowercase()
                .contains("referer: http://opener.example"),
            "plain navigation must send the opener as Referer, got:\n{}",
            seen[0]
        );
    }

    // --- record 124 (M10 Rec 2) ------------------------------------

    /// A local server for the record-124 report tests: serves
    /// `/doc` with the given extra response headers (`{BASE}` is
    /// replaced by the server's own base URL, so the test can
    /// point `report-uri` / `Reporting-Endpoints` at it),
    /// `/x.js` (body `hello`), and records the body of every
    /// POST to `/report` — the violation-report endpoint.
    /// Returns the base URL and the recorded report bodies.
    async fn report_recording_server(
        doc_headers_template: &str,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_task = Arc::clone(&seen);
        let doc_headers_template = doc_headers_template.to_string();
        let base_for_task = base.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen_task);
                let doc_headers_template = doc_headers_template.clone();
                let base = base_for_task.clone();
                tokio::spawn(async move {
                    // Read the head, then the body by
                    // Content-Length (a report POST carries one).
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let Ok(n) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head_end =
                        buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let content_length: usize = head.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse().ok()
                        } else {
                            None
                        }
                    }).unwrap_or(0);
                    while buf.len() < head_end + content_length {
                        let Ok(n) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                    let path = head
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    if path == "/report" {
                        seen.lock().unwrap().push(body);
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                            )
                            .await;
                        return;
                    }
                    let (status, headers, resp_body): (&str, String, &[u8]) =
                        if path == "/doc" {
                            let doc_headers =
                                doc_headers_template.replace("{BASE}", &base);
                            (
                                "200 OK",
                                format!("Content-Type: text/html\r\n{doc_headers}"),
                                b"hello",
                            )
                        } else {
                            (
                                "200 OK",
                                "Content-Type: application/javascript".to_string(),
                                b"hello",
                            )
                        };
                    let response = format!(
                        "HTTP/1.1 {status}\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(resp_body).await;
                });
            }
        });
        (base, seen)
    }

    /// Wait (polling) for the first recorded report body, up to
    /// `timeout` — the report send is a spawned fire-and-forget
    /// task, so the test cannot read it synchronously.
    async fn wait_for_report(
        seen: &Arc<std::sync::Mutex<Vec<String>>>,
        timeout: Duration,
    ) -> Option<String> {
        let start = tokio::time::Instant::now();
        loop {
            if let Some(body) = seen.lock().unwrap().first().cloned() {
                return Some(body);
            }
            if start.elapsed() > timeout {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn record124_hash_listed_script_passes_fetch_gate() {
        use base64::Engine as _;
        let (base, _seen) = header_recording_server().await;
        let sched = scheduler();
        let digest = ring::digest::digest(&ring::digest::SHA256, b"hello");
        let hash = base64::engine::general_purpose::STANDARD.encode(digest.as_ref());
        let integrity = format!("sha256-{hash}");
        *sched.csp_policies().lock().unwrap() =
            PolicySet::from_headers(&[&format!("script-src 'sha256-{hash}'")], &[]);
        // Matching integrity: the fetch goes through (200 + bytes;
        // SRI verifies the same digest on the response).
        let mut req = request(
            1,
            &format!("{base}app.js"),
            Destination::Script,
            Priority::High,
        );
        req.integrity = Some(integrity.clone());
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _headers, body, terminal) = collect(rx).await;
        assert_eq!(
            status, 200,
            "hash-listed script must load, terminal: {terminal:?}"
        );
        assert_eq!(body, b"hello");
        // No integrity attribute: the same script is refused.
        let req = request(
            2,
            &format!("{base}app.js"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_status, _headers, _body, terminal) = collect(rx).await;
        let terminal = terminal.expect("unlisted script must fail");
        assert!(
            terminal.contains("CSP"),
            "expected a CSP refusal, got: {terminal}"
        );
        // Wrong digest: refused too.
        let mut req = request(
            3,
            &format!("{base}app.js"),
            Destination::Script,
            Priority::High,
        );
        req.integrity = Some(
            "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_string(),
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_status, _headers, _body, terminal) = collect(rx).await;
        let terminal = terminal.expect("wrong-digest script must fail");
        assert!(
            terminal.contains("CSP"),
            "expected a CSP refusal, got: {terminal}"
        );
    }

    #[test]
    fn record124_post_request_check_rechecks_final_url() {
        let sched = scheduler();
        *sched.csp_policies().lock().unwrap() =
            PolicySet::from_headers(&["script-src 'self'"], &[]);
        let req = request(
            1,
            "https://example.com/x.js",
            Destination::Script,
            Priority::High,
        );
        // The final URL the hop check never saw: a disallowed
        // host fails the post-request check, and the violation is
        // recorded (this is the check's own proof — the redirect
        // e2e below exercises the pipeline, where the hop check
        // fires first).
        assert!(!csp_post_request_check(&sched, &req, "https://evil.com/x.js"));
        let violations = sched.csp_violations().lock().unwrap().clone();
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].1.effective_directive, "script-src");
        // An allowed final URL passes with no new violation.
        assert!(csp_post_request_check(&sched, &req, "https://example.com/x.js"));
        assert_eq!(sched.csp_violations().lock().unwrap().len(), 1);
        // Navigations are never fetch-gated.
        let nav = request(
            2,
            "https://evil.com/",
            Destination::Document,
            Priority::VeryHigh,
        );
        assert!(csp_post_request_check(&sched, &nav, "https://evil.com/"));
    }

    #[tokio::test]
    async fn record124_redirect_to_disallowed_url_is_blocked() {
        let base = test_server().await;
        let sched = scheduler();
        *sched.csp_policies().lock().unwrap() =
            PolicySet::from_headers(&["script-src 'self'"], &[]);
        // The redirect target is cross-origin: the pipeline
        // refuses it (hop check first, post-request check as the
        // safety net — the unit test above proves the latter
        // fires on its own).
        let req = request(
            1,
            &format!("{base}redir?to=http://evil.example/x.js"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_status, _headers, _body, terminal) = collect(rx).await;
        let terminal = terminal.expect("redirect to a disallowed URL must fail");
        assert!(
            terminal.contains("CSP"),
            "expected a CSP refusal, got: {terminal}"
        );
        // Control: a redirect onto an allowed URL loads.
        let req = request(
            2,
            &format!("{base}redir?to={base}ok"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _headers, body, terminal) = collect(rx).await;
        assert_eq!(
            status, 200,
            "allowed redirect must load, terminal: {terminal:?}"
        );
        assert_eq!(body, b"hello");
    }

    #[tokio::test]
    async fn record124_report_uri_receives_violation_post() {
        // The document stores `script-src 'none'` + a report-uri;
        // the refused script fetch must POST a csp-report to it.
        let (base, seen) = report_recording_server(
            "Content-Security-Policy: script-src 'none'; report-uri {BASE}report\r\n",
        )
        .await;
        let sched = scheduler();
        let doc = request(1, &format!("{base}doc"), Destination::Document, Priority::VeryHigh);
        let rx = sched.submit(doc, CancellationToken::new()).await;
        let (status, _headers, _body, terminal) = collect(rx).await;
        assert_eq!(status, 200, "document must load, terminal: {terminal:?}");
        let req = request(
            2,
            &format!("{base}x.js"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_status, _headers, _body, terminal) = collect(rx).await;
        let terminal = terminal.expect("script-src 'none' must refuse the script");
        assert!(terminal.contains("CSP"), "expected a CSP refusal, got: {terminal}");
        let report = wait_for_report(&seen, Duration::from_secs(5))
            .await
            .expect("the violation report must arrive at the report-uri endpoint");
        let json: serde_json::Value =
            serde_json::from_str(&report).expect("the report body is JSON");
        let csp = &json["csp-report"];
        assert_eq!(csp["violated-directive"], "script-src");
        assert_eq!(csp["effective-directive"], "script-src");
        assert_eq!(csp["disposition"], "enforce");
        assert!(
            csp["blocked-uri"]
                .as_str()
                .is_some_and(|u| u.contains("x.js")),
            "blocked-uri names the script, got: {report}"
        );
    }

    #[tokio::test]
    async fn record124_report_only_violation_reports_without_blocking() {
        // Report-only: the script fetch SUCCEEDS, and the
        // violation still reports.
        let (base, seen) = report_recording_server(
            "Content-Security-Policy-Report-Only: script-src 'none'; report-uri {BASE}report\r\n",
        )
        .await;
        let sched = scheduler();
        let doc = request(1, &format!("{base}doc"), Destination::Document, Priority::VeryHigh);
        let rx = sched.submit(doc, CancellationToken::new()).await;
        let (status, _headers, _body, terminal) = collect(rx).await;
        assert_eq!(status, 200, "document must load, terminal: {terminal:?}");
        let req = request(
            2,
            &format!("{base}x.js"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (status, _headers, body, terminal) = collect(rx).await;
        assert_eq!(
            status, 200,
            "report-only must not block, terminal: {terminal:?}"
        );
        assert_eq!(body, b"hello");
        let report = wait_for_report(&seen, Duration::from_secs(5))
            .await
            .expect("the report-only violation must still report");
        let json: serde_json::Value =
            serde_json::from_str(&report).expect("the report body is JSON");
        assert_eq!(json["csp-report"]["disposition"], "report");
        assert_eq!(json["csp-report"]["violated-directive"], "script-src");
    }

    #[tokio::test]
    async fn record124_report_to_resolves_via_reporting_endpoints() {
        // `report-to` groups resolve through the document's
        // `Reporting-Endpoints` header; the POST carries the
        // Reporting API envelope.
        let (base, seen) = report_recording_server(
            "Content-Security-Policy: script-src 'none'; report-to grp\r\nReporting-Endpoints: {\"grp\": {\"url\": \"{BASE}report\"}}\r\n",
        )
        .await;
        let sched = scheduler();
        let doc = request(1, &format!("{base}doc"), Destination::Document, Priority::VeryHigh);
        let rx = sched.submit(doc, CancellationToken::new()).await;
        let (status, _headers, _body, terminal) = collect(rx).await;
        assert_eq!(status, 200, "document must load, terminal: {terminal:?}");
        let req = request(
            2,
            &format!("{base}x.js"),
            Destination::Script,
            Priority::High,
        );
        let rx = sched.submit(req, CancellationToken::new()).await;
        let (_status, _headers, _body, terminal) = collect(rx).await;
        assert!(
            terminal.expect("script must be refused").contains("CSP"),
            "expected a CSP refusal"
        );
        let report = wait_for_report(&seen, Duration::from_secs(5))
            .await
            .expect("the report-to endpoint must receive the violation");
        let json: serde_json::Value =
            serde_json::from_str(&report).expect("the report body is JSON");
        assert_eq!(json["type"], "csp-violation");
        assert_eq!(json["body"]["violated-directive"], "script-src");
    }

    // Stage 9 Rec 14 (SRI): the `integrity` attribute rides the
    // request; matching bytes pass, tampered bytes fail the fetch
    // (network error, no `Done`).
    #[tokio::test]
    async fn sri_match_passes_and_mismatch_fails() {
        use base64::Engine as _;
        let base = test_server().await;
        let sched = scheduler();
        let sha256_b64 = |bytes: &[u8]| {
            let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
            format!(
                "sha256-{}",
                base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
            )
        };
        // `/ok` serves `hello`.
        let mut good = request(
            1,
            &format!("{base}ok"),
            Destination::Script,
            Priority::High,
        );
        good.integrity = Some(sha256_b64(b"hello"));
        let rx = sched.submit(good, CancellationToken::new()).await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        assert!(terminal.is_none(), "matching integrity passes: {terminal:?}");

        let mut bad = request(
            2,
            &format!("{base}ok"),
            Destination::Script,
            Priority::High,
        );
        bad.integrity = Some(sha256_b64(b"tampered"));
        let rx = sched.submit(bad, CancellationToken::new()).await;
        let (_, _, _, terminal) = collect(rx).await;
        let terminal = terminal.expect("mismatching integrity fails the fetch");
        assert!(
            terminal.starts_with("sri_failed:"),
            "SRI mismatch is an sri_failed network error: {terminal}"
        );
    }

    // Stage 9 Rec 3 (cookie jar): a `Set-Cookie` response stores
    // the cookie (intake before the strip), the next fetch sends
    // it back, and the renderer never sees `Set-Cookie`.
    #[tokio::test]
    async fn cookie_jar_round_trip_through_fetch() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}set-cookie"),
                    Destination::Document,
                    Priority::High,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"set");
        assert!(terminal.is_none());
        assert!(
            !headers.iter().any(|(k, _)| k == "set-cookie"),
            "Set-Cookie is stripped before the renderer sees it: {headers:?}"
        );
        let rx = sched
            .submit(
                request(
                    2,
                    &format!("{base}echo-cookie"),
                    Destination::Fetch,
                    Priority::High,
                ),
                CancellationToken::new(),
            )
            .await;
        let (_, _, body, terminal) = collect(rx).await;
        assert!(terminal.is_none());
        assert_eq!(body, b"session=abc123", "jar sends the stored cookie back");
    }

    // Stage 9 Rec 8 (CSP): a document response stores its policy
    // container; a later subresource fetch against a forbidden
    // directive is refused before any network traffic, while an
    // ungoverned directive still fetches.
    #[tokio::test]
    async fn csp_document_policy_blocks_subresource() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}csp-doc"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, _, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert!(terminal.is_none());
        assert!(
            !sched.csp_policies().lock().unwrap().is_empty(),
            "the document response stored its policy container"
        );
        // `img-src 'none'` refuses the image fetch.
        let rx = sched
            .submit(
                request(2, &format!("{base}ok"), Destination::Image, Priority::High),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        let terminal = terminal.expect("img-src 'none' blocks the image fetch");
        assert!(
            terminal.starts_with("cors_blocked:")
                && terminal.contains("CSP pre-request check refused"),
            "CSP refusal is a cors_blocked network error: {terminal}"
        );
        // A stylesheet is not governed by `img-src` (no
        // `style-src` / `default-src` in the policy) — it fetches.
        let rx = sched
            .submit(
                request(
                    3,
                    &format!("{base}ok"),
                    Destination::Stylesheet,
                    Priority::High,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        assert!(terminal.is_none());
    }

    /// Record 118: a redirect response's CSP must not govern the
    /// final document. Google's /search 302 carries an ENFORCE
    /// `script-src 'nonce-…' 'strict-dynamic' …` policy; the
    /// sorry page it redirects to carries no CSP at all — yet
    /// on-box the sorry page's reCAPTCHA script was refused by
    /// the stale redirect policy (`cors_blocked: CSP pre-request
    /// check refused the fetch`). The final document's own
    /// (empty) policy is what governs its subresources.
    #[tokio::test]
    async fn record118_redirect_csp_does_not_govern_final_document() {
        let base = test_server().await;
        let sched = scheduler();
        // Navigate through the CSP-carrying 302 to the bare /ok page.
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}csp-redirect-doc"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, _, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert!(terminal.is_none());
        assert!(
            sched.csp_policies().lock().unwrap().is_empty(),
            "the redirect response's CSP must not survive into the final document's policy container"
        );
        // The reCAPTCHA case: a same-origin script of the final
        // document fetches.
        let rx = sched
            .submit(
                request(2, &format!("{base}ok"), Destination::Script, Priority::High),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(
            terminal.is_none(),
            "the final document has no CSP — its script must fetch, got {terminal:?}"
        );
    }

    /// Record 118 control: the same strict-dynamic policy
    /// delivered WITH the document itself still refuses the
    /// script — the fix narrows which response's policy applies,
    /// it does not weaken the check.
    #[tokio::test]
    async fn record118_document_strict_dynamic_still_blocks_script() {
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}csp-doc-strict"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, _, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert!(terminal.is_none());
        assert!(
            !sched.csp_policies().lock().unwrap().is_empty(),
            "the document response stored its policy container"
        );
        let rx = sched
            .submit(
                request(2, &format!("{base}ok"), Destination::Script, Priority::High),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        let terminal = terminal.expect("a document's own strict-dynamic script-src blocks the script");
        assert!(
            terminal.starts_with("cors_blocked:")
                && terminal.contains("CSP pre-request check refused"),
            "CSP refusal is a cors_blocked network error: {terminal}"
        );
    }

    #[tokio::test]
    async fn csp_blocked_fetch_records_violation_in_sink() {
        // M10 Rec 1: the fetch gate refused the image — the
        // violation must land in the sink (tab 0 here), not
        // vanish with the bool.
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}csp-doc"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, _, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert!(terminal.is_none());
        let rx = sched
            .submit(
                request(2, &format!("{base}ok"), Destination::Image, Priority::High),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        assert!(terminal.is_some(), "img-src 'none' blocks the image fetch");
        let violations = sched.csp_violations().lock().unwrap().clone();
        assert_eq!(violations.len(), 1, "one violation recorded: {violations:?}");
        let (tab_id, violation) = &violations[0];
        assert_eq!(*tab_id, 0);
        assert_eq!(violation.effective_directive, "img-src");
        assert_eq!(
            violation.disposition,
            crate::csp::Disposition::Enforce
        );
        let (level, message) = violation.console_line();
        assert_eq!(level, "error");
        assert!(
            message.contains("img-src"),
            "console line names the directive: {message}"
        );
    }

    #[tokio::test]
    async fn csp_report_only_fetch_records_warning_and_succeeds() {
        // M10 Rec 1: a report-only violation never blocks — the
        // fetch goes ahead AND the violation is recorded as a
        // warning.
        let base = test_server().await;
        let sched = scheduler();
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}csp-doc-report"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (status, _, _, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert!(terminal.is_none());
        let rx = sched
            .submit(
                request(2, &format!("{base}ok"), Destination::Image, Priority::High),
                CancellationToken::new(),
            )
            .await;
        let (status, _, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");
        assert!(terminal.is_none(), "report-only never blocks: {terminal:?}");
        let violations = sched.csp_violations().lock().unwrap().clone();
        assert_eq!(
            violations.len(),
            1,
            "one report-only violation recorded: {violations:?}"
        );
        let (_, violation) = &violations[0];
        assert_eq!(violation.effective_directive, "img-src");
        assert_eq!(violation.disposition, crate::csp::Disposition::Report);
        let (level, message) = violation.console_line();
        assert_eq!(level, "warn");
        assert!(
            message.contains("report-only"),
            "console line says it went ahead: {message}"
        );
    }

    // Stage 9 Rec 12 (blocker, Round 1 basic): a loaded rule
    // refuses the matching fetch before any network traffic.
    #[tokio::test]
    async fn blocker_gate_refuses_matching_fetch() {
        let base = test_server().await;
        let sched = scheduler();
        sched
            .blocker()
            .lock()
            .unwrap()
            .load_list(crate::blocker::ListSource::EasyList, "||127.0.0.1^\n");
        let rx = sched
            .submit(
                request(
                    1,
                    &format!("{base}ok"),
                    Destination::Document,
                    Priority::VeryHigh,
                ),
                CancellationToken::new(),
            )
            .await;
        let (_, _, _, terminal) = collect(rx).await;
        let terminal = terminal.expect("the blocker refuses the matching fetch");
        assert!(
            terminal.starts_with("blocked_by_filter:"),
            "blocker refusal is a blocked_by_filter network error: {terminal}"
        );
    }

    // Stage 9 Rec 2/3 (`build_request`): the script's own headers
    // ride the request, forbidden names never do, and the `Cookie`
    // header comes from the jar — gated by credentials mode.
    #[test]
    fn build_request_forwards_script_headers_but_not_forbidden_ones() {
        let sched = scheduler();
        let url: Uri = "http://127.0.0.1:9/ok".parse().unwrap();
        let mut req = request(
            1,
            "http://127.0.0.1:9/ok",
            Destination::Fetch,
            Priority::High,
        );
        req.mode = pluto_ipc::RequestMode::Cors;
        req.headers = vec![
            ("X-Custom".to_string(), "yes".to_string()),
            ("Cookie".to_string(), "injected=1".to_string()),
            ("Host".to_string(), "evil.example.com".to_string()),
        ];
        // A cookie in the jar, for the same URL.
        sched.jar().lock().unwrap().store_set_cookie(
            "http://127.0.0.1:9/ok",
            "http://127.0.0.1:9",
            &["session=abc123; Path=/".to_string()],
        );
        let built = build_request(&Method::GET, &url, &req, &sched, false, false, None).unwrap();
        let headers = built.headers();
        assert_eq!(
            headers.get("x-custom").and_then(|v| v.to_str().ok()),
            Some("yes"),
            "a script-set safelisted header rides the request"
        );
        assert_eq!(
            headers.get("cookie").and_then(|v| v.to_str().ok()),
            Some("session=abc123"),
            "the jar's cookie is sent — the script's Cookie never reaches the wire"
        );
        assert!(
            headers.get("host").is_none(),
            "a script-set Host never reaches the wire"
        );
        // `omit` credentials send no cookies at all, even with a
        // jar entry for the URL.
        let mut omit = req.clone();
        omit.credentials = CredentialsMode::Omit;
        let built = build_request(&Method::GET, &url, &omit, &sched, false, false, None).unwrap();
        assert!(
            built.headers().get("cookie").is_none(),
            "credentials omit sends no Cookie header"
        );
    }

    // --- Stage 10 Rec 1 (HTTP cache) through the live pipeline ---

    #[tokio::test]
    async fn cache_second_navigation_issues_no_network_fetch() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}cacheable");
        for id in 1..=2u64 {
            let rx = sched
                .submit(
                    request(id, &url, Destination::Document, Priority::VeryHigh),
                    CancellationToken::new(),
                )
                .await;
            let (status, _, body, terminal) = collect(rx).await;
            assert_eq!(status, 200);
            assert_eq!(body, b"cached-v1");
            assert!(terminal.is_none());
        }
        assert_eq!(
            state.count(),
            1,
            "the second navigation must not reach the server at all"
        );
        let stats = sched.cache_stats();
        assert_eq!(stats.stores, 1);
        assert_eq!(stats.hits, 1, "one store, one hit: {stats:?}");
    }

    #[tokio::test]
    async fn cache_stale_entry_revalidates_with_304() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}revalidate");
        let rx = sched
            .submit(
                request(1, &url, Destination::Document, Priority::VeryHigh),
                CancellationToken::new(),
            )
            .await;
        let (_, _, body, terminal) = collect(rx).await;
        assert_eq!(body, b"v1-body");
        assert!(terminal.is_none());
        // `max-age=0` makes the entry stale at once, so the
        // second fetch must revalidate — and the 304 keeps the
        // body while refreshing the headers.
        let rx = sched
            .submit(
                request(2, &url, Destination::Document, Priority::VeryHigh),
                CancellationToken::new(),
            )
            .await;
        let (status, headers, body, terminal) = collect(rx).await;
        assert_eq!(status, 200);
        assert_eq!(body, b"v1-body", "the 304 keeps the stored body");
        assert!(terminal.is_none());
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "x-version" && v == "2"),
            "the 304's headers refresh the stored entry: {headers:?}"
        );
        assert_eq!(state.count(), 2, "stale means one revalidation fetch");
        let records = state.records();
        assert_eq!(records[1].path, "/revalidate");
        assert_eq!(
            records[1].if_none_match.as_deref(),
            Some("\"v1\""),
            "revalidation sends If-None-Match from the stored ETag"
        );
        assert!(
            records[1].if_modified_since.is_none(),
            "no Last-Modified was stored, so no If-Modified-Since is sent"
        );
        assert_eq!(sched.cache_stats().revalidations, 1);
    }

    #[tokio::test]
    async fn cache_partition_isolation() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}cacheable");
        let site_a = "http://site-a.example";
        let site_b = "http://site-b.example";
        for (id, site) in [(1u64, site_a), (2, site_b), (3, site_a)] {
            let rx = sched
                .submit(
                    partitioned_request(id, &url, site, Vec::new()),
                    CancellationToken::new(),
                )
                .await;
            let (status, _, body, terminal) = collect(rx).await;
            assert_eq!(status, 200);
            assert_eq!(body, b"cached-v1");
            assert!(terminal.is_none());
        }
        assert_eq!(
            state.count(),
            2,
            "same URL, two top-level sites: one fetch per partition, then a hit"
        );
        assert_eq!(sched.cache_stats().hits, 1);
    }

    #[tokio::test]
    async fn cache_no_store_never_cached_and_no_cache_revalidates() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        // `no-store`: two fetches, two network requests, nothing
        // stored.
        for id in 1..=2u64 {
            let rx = sched
                .submit(
                    request(id, &format!("{base}nostore"), Destination::Image, Priority::Medium),
                    CancellationToken::new(),
                )
                .await;
            let (_, _, body, terminal) = collect(rx).await;
            assert_eq!(body, b"ns");
            assert!(terminal.is_none());
        }
        assert_eq!(state.count(), 2);
        assert_eq!(sched.http_cache().lock().unwrap().len(), 0);
        // `no-cache`: stored, but revalidated before every reuse.
        for id in 3..=4u64 {
            let rx = sched
                .submit(
                    request(id, &format!("{base}nocache"), Destination::Image, Priority::Medium),
                    CancellationToken::new(),
                )
                .await;
            let (_, _, body, terminal) = collect(rx).await;
            assert_eq!(body, b"nc-body");
            assert!(terminal.is_none());
        }
        assert_eq!(state.count(), 4, "no-cache must revalidate, not serve fresh");
        assert_eq!(
            state.records()[3].if_none_match.as_deref(),
            Some("\"nc1\""),
            "no-cache revalidation sends If-None-Match"
        );
    }

    #[tokio::test]
    async fn cache_private_cached_within_partition_not_across() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}private");
        let site_a = "http://site-a.example";
        let site_b = "http://site-b.example";
        for (id, site) in [(1u64, site_a), (2, site_a), (3, site_b), (4, site_a)] {
            let rx = sched
                .submit(
                    partitioned_request(id, &url, site, Vec::new()),
                    CancellationToken::new(),
                )
                .await;
            let (_, _, body, terminal) = collect(rx).await;
            assert_eq!(body, b"priv");
            assert!(terminal.is_none());
        }
        assert_eq!(
            state.count(),
            2,
            "private is cached inside its partition (hits) but never served across partitions"
        );
        assert_eq!(sched.cache_stats().hits, 2);
    }

    #[tokio::test]
    async fn cache_vary_selects_variants() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}vary");
        let fetch = |sched: &Arc<Scheduler>, id: u64, flavor: &str| {
            let sched = Arc::clone(sched);
            let url = url.clone();
            let flavor = flavor.to_string();
            async move {
                let rx = sched
                    .submit(
                        partitioned_request(
                            id,
                            &url,
                            "http://site-a.example",
                            vec![("X-Flavor".to_string(), flavor)],
                        ),
                        CancellationToken::new(),
                    )
                    .await;
                collect(rx).await
            }
        };
        let (_, _, body, _) = fetch(&sched, 1, "a").await;
        assert_eq!(body, b"flavor-a");
        let (_, _, body, _) = fetch(&sched, 2, "b").await;
        assert_eq!(body, b"flavor-b");
        let (_, _, body, _) = fetch(&sched, 3, "a").await;
        assert_eq!(body, b"flavor-a", "the first variant is served again from cache");
        assert_eq!(
            state.count(),
            2,
            "two variants stored, the third fetch is a hit on the first"
        );
        assert_eq!(
            state
                .records()
                .iter()
                .map(|r| r.x_flavor.clone())
                .collect::<Vec<_>>(),
            vec![Some("a".to_string()), Some("b".to_string())],
            "only the two distinct variants ever reached the server"
        );
    }

    #[tokio::test]
    async fn cache_vary_origin_stylesheet_fetched_once_per_page_load() {
        // Duplicate Google stylesheet fetch (on-box, 2026-11-30):
        // Google's main CSS was fetched 3x for the exact same
        // URL (broker ids 9, 10, 11 — preload scanner, parser,
        // late stylesheet), each returning 304. The response
        // carries `Vary: Origin` + `max-age=31536000`, and the
        // cache treated `Origin` as unobservable, so every
        // lookup came back Stale and every consumer revalidated.
        // Three sequential asks of one URL must cost one
        // network fetch.
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}vary-origin");
        for id in 1..=3u64 {
            let rx = sched
                .submit(
                    request(id, &url, Destination::Stylesheet, Priority::High),
                    CancellationToken::new(),
                )
                .await;
            let (status, _, body, terminal) = collect(rx).await;
            assert_eq!(status, 200);
            assert_eq!(body, b"css-v1");
            assert!(terminal.is_none());
        }
        assert_eq!(
            state.count(),
            1,
            "one network fetch for three sequential asks of one URL"
        );
        assert_eq!(
            sched.cache_stats().hits,
            2,
            "the 2nd and 3rd asks are cache hits: {:?}",
            sched.cache_stats()
        );
    }

    #[tokio::test]
    async fn cache_recently_fetched_bare_response_reused_once() {
        // A response carrying no freshness guidance at all is
        // stale the moment it is stored — but a second ask for
        // the same URL a moment later (the parser following the
        // preload scanner) must reuse the just-fetched bytes
        // instead of fetching again.
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        let url = format!("{base}bare");
        for id in 1..=2u64 {
            let rx = sched
                .submit(
                    request(id, &url, Destination::Stylesheet, Priority::High),
                    CancellationToken::new(),
                )
                .await;
            let (status, _, body, terminal) = collect(rx).await;
            assert_eq!(status, 200);
            assert_eq!(body, b"bare-body");
            assert!(terminal.is_none());
        }
        assert_eq!(
            state.count(),
            1,
            "the just-fetched response is reused, not refetched"
        );
    }

    #[tokio::test]
    async fn cache_lru_evicts_under_a_small_cap() {
        let (base, state) = cache_test_server().await;
        let sched = scheduler();
        sched.http_cache().lock().unwrap().set_max_bytes(100);
        // Three 60-byte bodies under a 100-byte cap: storing the
        // second evicts the first.
        for (id, n) in [(1u64, 1), (2, 2)] {
            let rx = sched
                .submit(
                    request(
                        id,
                        &format!("{base}fill?size=60&n={n}"),
                        Destination::Image,
                        Priority::Medium,
                    ),
                    CancellationToken::new(),
                )
                .await;
            let (_, _, body, terminal) = collect(rx).await;
            assert_eq!(body.len(), 60);
            assert!(terminal.is_none());
        }
        assert_eq!(sched.http_cache().lock().unwrap().total_bytes(), 60);
        let rx = sched
            .submit(
                request(3, &format!("{base}fill?size=60&n=1"), Destination::Image, Priority::Medium),
                CancellationToken::new(),
            )
            .await;
        let (_, _, body, terminal) = collect(rx).await;
        assert_eq!(body.len(), 60);
        assert!(terminal.is_none());
        assert_eq!(
            state.count(),
            3,
            "the evicted entry must be fetched from the network again"
        );
    }

    // ---- Stage 11 Rec 5: the shared loader handle ----

    #[test]
    fn shared_loader_shares_stores_but_not_document_state() {
        let shared = SharedLoader::new();
        let a = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        let b = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        // The §2.3 sharing map: these four are the same Arcs.
        assert!(Arc::ptr_eq(&a.hsts_store(), &b.hsts_store()));
        assert!(Arc::ptr_eq(&a.blocker(), &b.blocker()));
        assert!(Arc::ptr_eq(&a.jar(), &b.jar()));
        assert!(Arc::ptr_eq(&a.http_cache(), &b.http_cache()));
        // Per-tab state stays private: CSP, referrer, HTTPS-only
        // and the preflight cache are different Arcs.
        assert!(!Arc::ptr_eq(&a.csp_policies(), &b.csp_policies()));
        assert!(!Arc::ptr_eq(&a.referrer_context(), &b.referrer_context()));
        assert!(!Arc::ptr_eq(&a.https_only(), &b.https_only()));
        assert!(!Arc::ptr_eq(&a.preflight_cache(), &b.preflight_cache()));
        // And a loader built the old way gets its own stores.
        let solo = Scheduler::new(shared_client().clone(), 5);
        assert!(!Arc::ptr_eq(&a.jar(), &solo.jar()));
        assert!(!Arc::ptr_eq(&a.http_cache(), &solo.http_cache()));
    }

    #[test]
    fn shared_loader_cookie_visible_across_tabs_partition_isolated() {
        let shared = SharedLoader::new();
        let a = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        let b = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        // A Set-Cookie stored through tab A's jar is sent by tab B
        // under the same top-level-site partition ...
        a.jar().lock().unwrap().store_set_cookie(
            "https://example.com/",
            "https://example.com",
            &["sessionid=abc; Path=/".to_string()],
        );
        let header = b.jar().lock().unwrap().cookie_header(
            "https://example.com/",
            "https://example.com",
            true,
            true,
            true,
        );
        assert_eq!(header.as_deref(), Some("sessionid=abc"));
        // ... but never under another site's partition.
        let other = b.jar().lock().unwrap().cookie_header(
            "https://example.com/",
            "https://other.example",
            true,
            true,
            true,
        );
        assert_eq!(other, None);
    }

    #[test]
    fn shared_loader_hsts_and_cache_visible_across_tabs() {
        let shared = SharedLoader::new();
        let a = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        let b = Scheduler::with_shared(shared_client().clone(), 5, &shared);
        // HSTS learned in one tab applies in the other.
        a.hsts_store().lock().unwrap().record(
            "example.com",
            true,
            Some("max-age=31536000"),
            SystemTime::now(),
        );
        assert!(b
            .hsts_store()
            .lock()
            .unwrap()
            .is_known("example.com", SystemTime::now()));
        // A fresh cache entry stored by one tab hits in the other.
        let mut resp_headers = http::HeaderMap::new();
        resp_headers.insert(header::CACHE_CONTROL, "max-age=60".parse().unwrap());
        resp_headers.insert(header::CONTENT_TYPE, "text/html".parse().unwrap());
        let stored = a.http_cache().lock().unwrap().store(
            "https://example.com",
            "GET",
            "https://example.com/page",
            200,
            &resp_headers,
            &http::HeaderMap::new(),
            Bytes::from_static(b"hello"),
        );
        assert!(stored, "the response is storable");
        let lookup = b.http_cache().lock().unwrap().lookup(
            "https://example.com",
            "GET",
            "https://example.com/page",
            &http::HeaderMap::new(),
        );
        assert!(
            matches!(lookup, Lookup::Fresh(_)),
            "shared cache hits across tabs: {lookup:?}"
        );
    }
}

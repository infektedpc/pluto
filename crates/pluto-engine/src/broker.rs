//! Browser-side network broker (Stage 13 Rec 11).
//!
//! The broker owns the `ResourceLoader` in the browser process
//! and answers renderer `RequestResource` messages over IPC by
//! calling `loader.fetch_stream` and forwarding the
//! `ResourceEvent`s. The renderer never opens a socket itself in
//! broker mode — so a landed chroot no longer silently discards
//! persistence writes into a dying tmpfs root, and a renderer
//! with `socket`/`connect` removed from its seccomp allow-list
//! still loads a real HTTPS page end-to-end.
//!
//! Two halves live here:
//!
//! * [`NetworkBroker`] — browser side: one `ResourceLoader`
//!   shared by every tab, serving `RequestResource` asks and
//!   persisting the cookie jar after each fetch (a login taken
//!   in survives a crash mid-session).
//! * [`FetchSource`] / [`BrokerHandle`] — renderer side: the
//!   fetch abstraction `page.rs` and `PlutoFetchBackend` use.
//!   `Direct` keeps the old in-process behaviour (tests, the
//!   in-process fallback worker); `Broker` routes every fetch
//!   through IPC to the browser-side broker. In broker mode the
//!   renderer skips profile writes (`security` / `cookies` /
//!   blocker refresh) — the broker owns them.

use pluto_ipc::{
    CredentialsMode, Destination, RendererToBrowser, ResourceEvent, ResourceRequest,
    WebSocketEvent,
};
use pluto_net::{NetError, ResourceLoader, Response};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

// ------------------------------------------------------------------ broker

/// A browser-owned network service: one `ResourceLoader` shared
/// by every tab, answering `RequestResource` over IPC.
pub struct NetworkBroker {
    loader: Arc<ResourceLoader>,
    /// In-flight fetch cancellation tokens, by (tab, request
    /// id). Record 105: each tab's worker mints request ids from
    /// its own counter starting at 1, so the bare id collides
    /// across tabs — keyed by id alone, the second tab's token
    /// overwrote the first's, and cancelling one tab's fetch
    /// cancelled (or could never cancel) the other's. A std
    /// mutex, not a tokio one: `cancel` must be callable from
    /// the shell's synchronous `update()` (no await there), and
    /// the lock is never held across an await.
    pending: std::sync::Mutex<HashMap<(u64, u64), CancellationToken>>,
    /// DevTools network log (Stage 20, M9 stage 5): per-tab
    /// request records for the waterfall. A std Mutex for the
    /// same reason as `pending` — the shell's synchronous
    /// `view()` reads it while rendering the Network tab.
    network: std::sync::Mutex<NetworkLog>,
}

impl NetworkBroker {
    pub fn new(loader: Arc<ResourceLoader>) -> Self {
        Self {
            loader,
            pending: std::sync::Mutex::new(HashMap::new()),
            network: std::sync::Mutex::new(NetworkLog::default()),
        }
    }

    /// The DevTools network records for one tab (Stage 20, M9
    /// stage 5): finished rows (oldest first, capped at
    /// [`NETWORK_RECORDS_CAP`]) plus in-flight rows, sorted by
    /// start — a snapshot for the panel to render. Cloned; the
    /// panel reads it on every frame while the Network tab is
    /// open.
    pub fn network_records(&self, tab_id: u64) -> Vec<NetworkRecord> {
        self.network.lock().unwrap().records_for(tab_id)
    }

    /// Drop one tab's whole network log (Stage 21, M9 stage 6):
    /// the `network clear` terminal command. Takes `&self` — the
    /// log sits behind the same std Mutex `network_records`
    /// reads through, so the shell's synchronous `update()` can
    /// clear it without an await.
    pub fn clear_tab(&self, tab_id: u64) {
        self.network.lock().unwrap().clear_tab(tab_id)
    }

    /// Test-only seed (Stage 20, M9 stage 5): push a record
    /// straight into the tab's log, so the shell's Network-view
    /// tests can exercise the read path without a live fetch.
    /// Finished records go through the same ring buffer — and
    /// its 200 cap — as production rows; an in-flight record
    /// lands in the in-flight map instead, so `records_for`
    /// merges it exactly as it would a live one.
    pub fn seed_network_record(&self, record: NetworkRecord) {
        let mut log = self.network.lock().unwrap();
        if record.outcome == NetworkOutcome::InFlight {
            log.in_flight
                .insert((record.tab_id, record.request_id), record);
        } else {
            log.push_finished(record);
        }
    }

    pub fn loader(&self) -> &Arc<ResourceLoader> {
        &self.loader
    }

    /// Drain the CSP violations the shared loader recorded
    /// since the last call (M10 Rec 1): `(tab_id, violation)`
    /// pairs, oldest first. The shell drains this in the
    /// `RendererEvent` arm and pushes each violation into the
    /// matching tab's console (see `Violation::console_line`).
    pub fn drain_csp_violations(&self) -> Vec<(u64, pluto_net::Violation)> {
        self.loader.drain_csp_violations()
    }

    /// Serve one resource request: run the fetch on the shared
    /// loader and forward every `ResourceEvent` to `events`.
    /// The receiver closes when the fetch completes (or errors);
    /// the caller maps the channel end to the IPC stream.
    /// Afterwards the cookie jar is persisted — a `Set-Cookie`
    /// taken in during this fetch survives a crash.
    pub async fn serve(&self, request: ResourceRequest, events: mpsc::Sender<ResourceEvent>) {
        eprintln!("[pluto-broker] serve start id={} url={}", request.request_id, request.url);
        let cancel = CancellationToken::new();
        let request_id = request.request_id;
        // Record 105: keyed by (tab, id) — the bare id collides
        // across tabs (each worker mints from 1). Captured here:
        // `request` moves into `fetch_stream` below.
        let tab_id = request.tab_id;
        self.pending
            .lock()
            .unwrap()
            .insert((tab_id, request_id), cancel.clone());
        // Stage 20 (M9 stage 5): the record this task updates —
        // its own, or the primary's when this ask is a duplicate
        // waiter for an identical in-flight fetch (the scheduler
        // dedups globally, so the second task shares the first
        // task's row instead of opening a second one for the
        // same bytes). A Document ask always opens a fresh record
        // and clears the tab's log first: the list clears on
        // navigation, and the clear rides the document request —
        // not DidCommit — so the document row itself survives.
        let record_key = self.network.lock().unwrap().start(&request);
        let mut stream = self.loader.fetch_stream(request, cancel).await;
        while let Some(event) = stream.recv().await {
            // Record BEFORE forwarding: a forwarding failure
            // breaks the loop, and the terminal event must
            // already be in the log. Recording is a brief std
            // Mutex hold with no await — the forward path is
            // never blocked on it.
            self.network
                .lock()
                .unwrap()
                .record_event(record_key, &event);
            // Record 90 (render-blocking-timeout loss): the
            // scheduler dedups identical asks, so a second
            // waiter for an in-flight fetch receives the FIRST
            // waiter's events, still tagged with the first
            // waiter's id. The renderer routes deliveries by
            // that id alone (`BrokerHandle::deliver`), so a
            // late stylesheet that deduped onto its own timed-out
            // render-blocking fetch starved — its bytes arrived
            // tagged with the dead id and were dropped, and the
            // late fetch waited forever on a token that never
            // fires. Re-tag to this waiter's own id before
            // forwarding: a no-op for the primary waiter, and
            // the deduped waiter's fetch completes normally.
            // The network log above already recorded the event
            // under the shared record key, so the re-tag does
            // not disturb the DevTools row.
            if events.send(event.with_request_id(request_id)).await.is_err() {
                break;
            }
        }
        // The stream ended without a terminal event (the forward
        // broke first, so the fetch was aborted mid-flight): close
        // the record as cancelled instead of leaving it in flight
        // forever. A no-op when the record already finished, or
        // was cleared by a navigation.
        self.network.lock().unwrap().finish_orphan(record_key);
        self.pending
            .lock()
            .unwrap()
            .remove(&(tab_id, request_id));
        crate::cookies::save_from(&self.loader);
    }

    /// Cancel an in-flight (or queued) fetch by (tab, request
    /// id) (`RendererToBrowser::CancelResource`). Synchronous by
    /// design (see the `pending` field note). The tab half is
    /// load-bearing: two tabs mint the same bare id, and a
    /// cancel for one tab must never touch the other's fetch
    /// (record 105).
    pub fn cancel(&self, tab_id: u64, request_id: u64) {
        if let Some(token) = self
            .pending
            .lock()
            .unwrap()
            .remove(&(tab_id, request_id))
        {
            token.cancel();
        }
    }

    /// Serve one WebSocket (Stage 16 Phase 3, Rec 11): run the
    /// handshake on the shared loader and pump the socket — the
    /// renderer never opens a socket itself. `commands` carries
    /// the shell-forwarded `Send` / `Close` asks; socket lifecycle
    /// (open / message / close / error) goes to `events`, with
    /// exactly one terminal event. Returns when the socket ends
    /// (close frame, error, or the command channel closing — a
    /// dropped command channel means the tab went away, so the
    /// socket is closed, not left dangling).
    pub async fn serve_websocket(
        &self,
        socket_id: u64,
        url: String,
        protocols: Vec<String>,
        origin: String,
        mut commands: mpsc::Receiver<WsCommand>,
        events: mpsc::Sender<WebSocketEvent>,
    ) {
        // The handshake runs through the loader's gated path
        // (HSTS / mixed-content / blocker / CSP `connect-src` /
        // `Origin` header) with a `WebSocket` destination — the
        // same gates as `fetch()`, never a raw socket.
        let request = ResourceRequest {
            request_id: socket_id,
            tab_id: 0,
            epoch: 0,
            url: url.clone(),
            destination: Destination::WebSocket,
            priority: pluto_ipc::Priority::Medium,
            method: "GET".to_string(),
            headers: Vec::new(),
            is_imageset: false,
            mode: pluto_ipc::RequestMode::Cors,
            credentials: pluto_ipc::CredentialsMode::Include,
            origin: origin.clone(),
            top_level_site: origin,
            upgrade_insecure_requests: false,
            integrity: None,
            nonce: None,
            csp_trusted: false,
            no_referrer: false,
            body: None,
        };
        let cancel = CancellationToken::new();
        let connected = self
            .loader
            .connect_websocket(request, protocols, cancel.clone())
            .await;
        let (stream, protocol) = match connected {
            Ok(pair) => pair,
            Err(e) => {
                let _ = events
                    .send(WebSocketEvent::Error {
                        socket_id,
                        message: e.to_string(),
                    })
                    .await;
                return;
            }
        };
        let (mut write, mut read) = stream.split();
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        let _ = events
            .send(WebSocketEvent::Opened {
                socket_id,
                protocol,
            })
            .await;
        loop {
            tokio::select! {
                cmd = commands.recv() => {
                    let Some(cmd) = cmd else {
                        // Tab gone: close the socket and end.
                        let _ = write.send(Message::Close(None)).await;
                        break;
                    };
                    match cmd {
                        WsCommand::Send { data, is_binary } => {
                            let msg = if is_binary {
                                Message::Binary(data.into())
                            } else {
                                match String::from_utf8(data) {
                                    Ok(text) => Message::Text(text.into()),
                                    Err(_) => continue, // Not UTF-8 text: drop, stay open.
                                }
                            };
                            if write.send(msg).await.is_err() {
                                break;
                            }
                        }
                        WsCommand::Close { code, reason } => {
                            let frame = CloseFrame {
                                code: code
                                    .map(CloseCode::from)
                                    .unwrap_or(CloseCode::Normal),
                                reason: reason.into(),
                            };
                            let _ = write.send(Message::Close(Some(frame))).await;
                            let _ = write.close().await;
                            // The peer's close reply (or the socket
                            // end) delivers the terminal `Closed`
                            // event below; if the socket is already
                            // gone the read arm ends the pump.
                        }
                    }
                }
                msg = read.next() => {
                    let Some(msg) = msg else {
                        let _ = events
                            .send(WebSocketEvent::Closed {
                                socket_id,
                                code: Some(1006),
                                reason: String::new(),
                                clean: false,
                            })
                            .await;
                        break;
                    };
                    match msg {
                        Ok(Message::Text(text)) => {
                            if events
                                .send(WebSocketEvent::Message {
                                    socket_id,
                                    // `Utf8Bytes`: no `into_bytes` —
                                    // borrow the bytes and copy them.
                                    data: text.as_bytes().to_vec(),
                                    is_binary: false,
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(Message::Binary(data)) => {
                            if events
                                .send(WebSocketEvent::Message {
                                    socket_id,
                                    data: data.into(),
                                    is_binary: true,
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(Message::Close(frame)) => {
                            let (code, reason) = match frame {
                                Some(f) => (Some(u16::from(f.code)), f.reason.to_string()),
                                None => (Some(1005), String::new()),
                            };
                            let _ = events
                                .send(WebSocketEvent::Closed {
                                    socket_id,
                                    code,
                                    reason,
                                    clean: true,
                                })
                                .await;
                            break;
                        }
                        // Ping: tungstenite queues the Pong in its
                        // read path (RFC 6455 §5.5.2) — polling
                        // the stream is the reply. Pong / raw
                        // frames are not application messages.
                        Ok(Message::Ping(_)) => {}
                        Ok(Message::Pong(_)) => {}
                        Ok(Message::Frame(_)) => {}
                        Err(e) => {
                            let _ = events
                                .send(WebSocketEvent::Closed {
                                    socket_id,
                                    code: Some(1006),
                                    reason: e.to_string(),
                                    clean: false,
                                })
                                .await;
                            break;
                        }
                    }
                }
            }
        }
        cancel.cancel();
    }
}

/// Refresh the shared blocker's lists (M10 Rec 1): the
/// broker-mode twin of the in-process refresh in `tab_main`
/// (`renderer.rs`) — same shape (load a fresh copy from the
/// profile dir, refresh it, swap it in behind the lock so page
/// loads never see an empty blocker mid-refresh), but on the
/// broker's shared loader, so every tab gets the new lists at
/// once. Returns `None` when there is no profile list dir (no
/// home / no profile) — the caller reports that instead of a
/// refresh. The outcome's `summary()` is the terminal line.
/// The freshness gate inside `Blocker::refresh` (~4 h) still
/// applies, so a startup call that finds fresh lists is a
/// no-op and the manual command is the way to force a check —
/// `refresh` itself never forces; there is no force flag.
pub async fn refresh_blocker(loader: &Arc<ResourceLoader>) -> Option<pluto_net::RefreshOutcome> {
    let dir = pluto_net::blocker::profile_list_dir()?;
    let mut fresh = pluto_net::blocker::Blocker::load_from_dir(&dir);
    let outcome = fresh.refresh(&dir).await;
    *loader.blocker().lock().unwrap() = fresh;
    Some(outcome)
}

// ------------------------------------------------------------------ network log

/// Cap for the DevTools network waterfall (Stage 20, M9 stage 5):
/// the last 200 finished requests per tab, oldest evicted. The
/// cap is a Joel question (see the Stage 20 note in
/// ARCHITECTURE.md) — 200 is the interim default.
pub const NETWORK_RECORDS_CAP: usize = 200;

/// What a network request ended as (Stage 20, M9 stage 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkOutcome {
    /// Still in flight (no terminal event yet).
    InFlight,
    /// Body complete.
    Done,
    /// The fetch failed: machine-readable `code` (e.g.
    /// `blocked_by_filter`, `cors_blocked`, `mixed_content`,
    /// `timeout`) plus the human-readable `reason` — a blocked
    /// request shows *why* it never hit the network.
    Error { code: String, reason: String },
    /// Cancelled (renderer `CancelResource`, navigation epoch
    /// bump, tab close, timeout, or the broker stopping its
    /// forward when the tab went away).
    Cancelled { reason: String },
}

/// One request's DevTools network row (Stage 20, M9 stage 5):
/// everything the waterfall needs, built shell-side in
/// `NetworkBroker::serve` from the `ResourceEvent` stream —
/// no IPC, no renderer involvement. Timing is broker-side
/// `Instant`s: `started` at `serve` entry (so scheduler queue
/// time is inside the waiting phase, honestly), `ttfb` when
/// `ResponseHeaders` arrives, `ended` on the terminal event.
/// DNS / connect / TLS are NOT split out — hyper hides them,
/// and the broker cannot see them at all; the waiting phase
/// (start → TTFB) is one block. A cache hit is likewise not
/// flagged: the broker cannot tell a fresh-cache serve from a
/// fast network fetch (same event shape) — its TTFB ≈ 0 is the
/// tell. Both are honest limits of the broker-side record,
/// noted in the Stage 20 ARCHITECTURE.md note.
#[derive(Debug, Clone)]
pub struct NetworkRecord {
    /// The ask's id (unique per tab — each tab's worker numbers
    /// its own asks from 1).
    pub request_id: u64,
    pub tab_id: u64,
    pub method: String,
    pub url: String,
    /// The URL the bytes actually came from, after redirects
    /// (`ResponseHeaders.url`); `None` until headers arrive.
    pub final_url: Option<String>,
    pub destination: Destination,
    pub status: Option<u16>,
    pub content_length: Option<u64>,
    pub bytes_received: u64,
    /// Script-set request headers, SANITISED at record time:
    /// `Cookie` / `Authorization` values never reach the panel
    /// (the name is kept with the value `(redacted)` — the
    /// report's §6.5 rule, applied at the source, not hidden
    /// in the view).
    pub request_headers: Vec<(String, String)>,
    /// Response headers, sanitised the same way (`Set-Cookie`
    /// is already stripped upstream; this is defence in depth).
    pub response_headers: Vec<(String, String)>,
    pub started: Instant,
    /// Headers arrival minus `started`.
    pub ttfb: Option<Duration>,
    /// Terminal event minus `started`.
    pub ended: Option<Duration>,
    pub outcome: NetworkOutcome,
    /// The scheduler dedup key (not rendered): lets a duplicate
    /// waiter find the record it aliases.
    dedup: (String, Destination, CredentialsMode, String),
}

impl NetworkRecord {
    /// Build a record for one ask. `pub(crate)` (not private)
    /// so the shell's Network-view tests can construct records
    /// the production way — request headers are sanitised here,
    /// at record time — and seed them into the broker.
    pub fn new(request: &ResourceRequest) -> Self {
        Self {
            request_id: request.request_id,
            tab_id: request.tab_id,
            method: request.method.clone(),
            url: request.url.clone(),
            final_url: None,
            destination: request.destination,
            status: None,
            content_length: None,
            bytes_received: 0,
            request_headers: sanitize_headers(&request.headers),
            response_headers: Vec::new(),
            started: Instant::now(),
            ttfb: None,
            ended: None,
            outcome: NetworkOutcome::InFlight,
            dedup: (
                request.url.clone(),
                request.destination,
                request.credentials,
                request.top_level_site.clone(),
            ),
        }
    }

    /// Total duration: to the terminal event when ended, to now
    /// while in flight (the waterfall's provisional end).
    pub fn total(&self) -> Duration {
        self.ended.unwrap_or_else(|| self.started.elapsed())
    }
}

/// Strip sensitive header values at the source (Stage 20, M9
/// stage 5 — the report's §6.5 rule): `Cookie`, `Set-Cookie`
/// and `Authorization` values never reach the panel. The header
/// NAME is kept with the value `(redacted)`, so the detail view
/// shows the header exists without leaking the secret.
/// (`Set-Cookie` is already stripped upstream before the
/// renderer sees it — this is defence in depth, so no path
/// that ever leaks one into the event stream can show it.)
/// Case-insensitive name match; everything else passes through
/// verbatim.
fn sanitize_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            if name.eq_ignore_ascii_case("cookie")
                || name.eq_ignore_ascii_case("set-cookie")
                || name.eq_ignore_ascii_case("authorization")
            {
                (name.clone(), "(redacted)".to_string())
            } else {
                (name.clone(), value.clone())
            }
        })
        .collect()
}

/// The per-tab network record store (Stage 20, M9 stage 5):
/// in-flight records by (tab, request) plus a finished ring
/// buffer per tab, capped at [`NETWORK_RECORDS_CAP`]. Lives
/// behind a std Mutex on `NetworkBroker` (same reason as
/// `pending`: the shell's synchronous `view()` reads it
/// without awaiting).
#[derive(Debug, Default)]
struct NetworkLog {
    in_flight: HashMap<(u64, u64), NetworkRecord>,
    finished: HashMap<u64, VecDeque<NetworkRecord>>,
}

impl NetworkLog {
    /// Open a record for one ask; returns the key the serving
    /// task updates for the rest of the fetch. A Document ask
    /// always opens a fresh record and clears the tab's log
    /// first (the list clears on navigation). Any other ask
    /// whose scheduler dedup key matches an in-flight record
    /// (same URL + destination + credentials + top-level site,
    /// any tab — the scheduler dedups globally) is a duplicate
    /// waiter: it aliases the first task's record instead of
    /// opening a second row for the same bytes, and the key
    /// returned is the primary's.
    fn start(&mut self, request: &ResourceRequest) -> (u64, u64) {
        let tab_id = request.tab_id;
        if request.destination == Destination::Document {
            self.clear_tab(tab_id);
        } else if let Some((&key, _)) = self.in_flight.iter().find(|(_, r)| {
            r.dedup.0 == request.url
                && r.dedup.1 == request.destination
                && r.dedup.2 == request.credentials
                && r.dedup.3 == request.top_level_site
        }) {
            return key;
        }
        let key = (tab_id, request.request_id);
        self.in_flight.insert(key, NetworkRecord::new(request));
        key
    }

    /// Fold one event into the record at `key`. Unknown keys
    /// are ignored, never created: the record finished already
    /// (the other waiter got the terminal event first), or a
    /// navigation cleared it — a late event must never
    /// resurrect a row.
    fn record_event(&mut self, key: (u64, u64), event: &ResourceEvent) {
        let Some(record) = self.in_flight.get_mut(&key) else {
            return;
        };
        let mut terminal = false;
        match event {
            ResourceEvent::ResponseHeaders {
                status,
                url,
                headers,
                content_length,
                ..
            } => {
                if record.ttfb.is_none() {
                    record.ttfb = Some(record.started.elapsed());
                }
                record.status = Some(*status);
                record.final_url = Some(url.clone());
                record.response_headers = sanitize_headers(headers);
                record.content_length = *content_length;
            }
            ResourceEvent::BodyChunk { bytes, .. } => {
                record.bytes_received += bytes.len() as u64;
            }
            ResourceEvent::Done { .. } => {
                record.ended = Some(record.started.elapsed());
                record.outcome = NetworkOutcome::Done;
                terminal = true;
            }
            ResourceEvent::Error { code, reason, .. } => {
                record.ended = Some(record.started.elapsed());
                record.outcome = NetworkOutcome::Error {
                    code: code.clone(),
                    reason: reason.clone(),
                };
                terminal = true;
            }
            ResourceEvent::Cancelled { .. } => {
                record.ended = Some(record.started.elapsed());
                record.outcome = NetworkOutcome::Cancelled {
                    reason: "cancelled".to_string(),
                };
                terminal = true;
            }
        }
        if terminal {
            self.finish(key);
        }
    }

    /// Close a record that is still in flight (the stream ended
    /// without a terminal event — the forward broke first). A
    /// no-op when the record already finished or was cleared.
    fn finish_orphan(&mut self, key: (u64, u64)) {
        let Some(mut record) = self.in_flight.remove(&key) else {
            return;
        };
        record.ended = Some(record.started.elapsed());
        record.outcome = NetworkOutcome::Cancelled {
            reason: "forwarding stopped (tab closed)".to_string(),
        };
        self.push_finished(record);
    }

    /// Move a finished record into its tab's ring buffer,
    /// evicting the oldest past the cap.
    fn finish(&mut self, key: (u64, u64)) {
        let Some(record) = self.in_flight.remove(&key) else {
            return;
        };
        self.push_finished(record);
    }

    fn push_finished(&mut self, record: NetworkRecord) {
        let finished = self.finished.entry(record.tab_id).or_default();
        finished.push_back(record);
        while finished.len() > NETWORK_RECORDS_CAP {
            finished.pop_front();
        }
    }

    /// Finished rows (oldest first) plus in-flight rows for one
    /// tab, sorted by start — the panel's snapshot.
    fn records_for(&self, tab_id: u64) -> Vec<NetworkRecord> {
        let mut out: Vec<NetworkRecord> = self
            .finished
            .get(&tab_id)
            .map(|d| d.iter().cloned().collect())
            .unwrap_or_default();
        out.extend(
            self.in_flight
                .values()
                .filter(|r| r.tab_id == tab_id)
                .cloned(),
        );
        out.sort_by_key(|r| r.started);
        out
    }

    /// Drop a tab's whole log (in-flight + finished) — the
    /// navigation clear, driven by the tab's Document ask.
    fn clear_tab(&mut self, tab_id: u64) {
        self.in_flight.retain(|(t, _), _| *t != tab_id);
        self.finished.remove(&tab_id);
    }
}

/// Commands the shell forwards to a browser-side WebSocket pump
/// (Stage 16 Phase 3, Rec 11): one message, or the close
/// handshake. The pump owns the socket; the shell only routes.
#[derive(Debug, Clone)]
pub enum WsCommand {
    Send { data: Vec<u8>, is_binary: bool },
    Close { code: Option<u16>, reason: String },
}

// ------------------------------------------------------------------ handle

/// The renderer side of the broker: sends `RequestResource` over
/// Record 92 item 1: ONE process-wide request-id counter for
/// every fetch pipeline — the document/preload fetches in
/// `page.rs`, the image fetches in `images.rs`, the media fetches
/// in `renderer.rs`, and this handle's `fetch` /
/// `fetch_with_progress` / `fetch_stream`. Separate per-module
/// counters all starting at 1 collided within one process: in
/// the Wikipedia worker probe the @2x globe fetch (images id 3)
/// was cancelled by the gt-ie9.js script fetch (page id 3), and
/// index.js starved against the favicon (id 2). Every mint site
/// draws from this counter. Record 105: the counter is
/// per-PROCESS, so two tabs (two renderer processes) still mint
/// the same ids — the browser-side maps key by (tab, id) to
/// disambiguate, while this handle's own `pending` stays
/// per-process and id-keyed (its renderer routes by id alone
/// within its own process).
static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// The next process-wide request id (see `NEXT_REQUEST_ID`).
pub(crate) fn next_request_id() -> u64 {
    NEXT_REQUEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// the tab thread's event channel (which the transport loop
/// forwards to the browser) and delivers inbound
/// `ResourceEvent`s to the waiting fetch by request id.
pub struct BrokerHandle {
    pending: Mutex<HashMap<u64, mpsc::Sender<ResourceEvent>>>,
    out: mpsc::Sender<RendererToBrowser>,
}

/// Short kind tag for a `ResourceEvent`, for the `[pluto-worker]` phase log.
fn event_kind(event: &ResourceEvent) -> &'static str {
    match event {
        ResourceEvent::ResponseHeaders { .. } => "headers",
        ResourceEvent::BodyChunk { .. } => "chunk",
        ResourceEvent::Done { .. } => "done",
        ResourceEvent::Error { .. } => "error",
        ResourceEvent::Cancelled { .. } => "cancelled",
    }
}

impl BrokerHandle {
    pub fn new(out: mpsc::Sender<RendererToBrowser>) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(HashMap::new()),
            out,
        })
    }

    /// Deliver one inbound `ResourceEvent` to its waiting fetch
    /// (no-op when the id is unknown — a late event for a
    /// cancelled fetch).
    pub async fn deliver(&self, event: ResourceEvent) {
        let request_id = match &event {
            ResourceEvent::ResponseHeaders { request_id, .. }
            | ResourceEvent::BodyChunk { request_id, .. }
            | ResourceEvent::Done { request_id }
            | ResourceEvent::Error { request_id, .. }
            | ResourceEvent::Cancelled { request_id } => *request_id,
        };
        let Some(sender) = self.pending.lock().await.get(&request_id).cloned() else {
            // [pluto-worker] phase log: an event the shell
            // forwarded but no fetch is waiting on — a dropped
            // Done here is a load that never completes.
            eprintln!(
                "[pluto-worker] broker deliver dropped id={} kind={}",
                request_id,
                event_kind(&event)
            );
            return;
        };
        if sender.send(event).await.is_err() {
            self.pending.lock().await.remove(&request_id);
        }
    }

    /// Stream one request through the broker (Stage 16 Phase 3,
    /// Rec 12): send the ask and return the event receiver,
    /// uncollapsed — headers, then chunks, then exactly one
    /// terminal event. No byte-cap enforcement here (the 10 MiB
    /// whole-response cap lives in `fetch`, not in the stream):
    /// the service's `Stream` caps (1 GiB / 600 s) bound the
    /// stream, and the realm buffers only what the page actually
    /// reads. The second return value is the broker request id,
    /// for [`BrokerHandle::cancel_stream`].
    pub async fn fetch_stream(
        self: &Arc<Self>,
        mut request: ResourceRequest,
        cancel: CancellationToken,
    ) -> (mpsc::Receiver<ResourceEvent>, u64) {
        // Record 92 item 1: ids come from the process-wide
        // counter, not a per-handle one (see `NEXT_REQUEST_ID`).
        let request_id = next_request_id();
        request.request_id = request_id;
        let (tx, rx) = mpsc::channel::<ResourceEvent>(64);
        self.pending.lock().await.insert(request_id, tx);
        let sent = self
            .out
            .send(RendererToBrowser::RequestResource(request.clone()))
            .await
            .is_ok();
        if !sent {
            self.pending.lock().await.remove(&request_id);
            return (rx, request_id);
        }
        // The caller owns cancellation: it watches `cancel` and
        // calls `cancel_stream` when it fires (the token is the
        // same one `PlutoFetchBackend` stores per fetch id, so
        // `controller.abort()` reaches the broker).
        let _ = cancel;
        (rx, request_id)
    }

    /// Cancel a streaming fetch by broker request id (Stage 16
    /// Phase 3, Rec 12): send `CancelResource` and forget the
    /// pending entry. No-op when the fetch already ended.
    pub async fn cancel_stream(&self, request_id: u64) {
        let _ = self
            .out
            .send(RendererToBrowser::CancelResource { request_id })
            .await;
        self.pending.lock().await.remove(&request_id);
    }

    /// Forget a streaming fetch's pending entry (Stage 16 Phase 3,
    /// Rec 12): the forwarding task calls this when the stream
    /// ends, so a completed stream does not leak its sender in
    /// `pending` (no more events arrive after the terminal one,
    /// so nothing else would ever remove it).
    pub async fn finish_stream(&self, request_id: u64) {
        self.pending.lock().await.remove(&request_id);
    }

    /// Fetch one request through the broker: send the ask, then
    /// assemble the `Response` from the event stream. The
    /// per-destination byte cap is enforced here (the broker
    /// streams without a cap — the renderer is the one that must
    /// not buffer unboundedly). Cancellation sends
    /// `CancelResource` and returns `NetError::Cancelled`.
    pub async fn fetch(
        self: &Arc<Self>,
        request: ResourceRequest,
        cancel: CancellationToken,
    ) -> Result<Response, NetError> {
        self.fetch_with_progress(request, cancel, |_, _| {})
            .await
    }

    /// Fetch with byte progress (document loads drive the shell's
    /// progress bar — and the address-bar glow — through this):
    /// `(0, total)` on headers, then `(received, total)` per
    /// body chunk, mirroring `ResourceLoader::fetch_with_progress`
    /// (the Direct path). Broker mode used to report progress
    /// only once, at the end (the assembled body), so on-box the
    /// glow never traced a load — `tab.progress` jumped straight
    /// from `None` to ~100% and the commit followed at once, so
    /// only the post-load flash could ever show.
    pub async fn fetch_with_progress(
        self: &Arc<Self>,
        mut request: ResourceRequest,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<Response, NetError> {
        // Record 92 item 1: ids come from the process-wide
        // counter, not a per-handle one (see `NEXT_REQUEST_ID`).
        let request_id = next_request_id();
        request.request_id = request_id;
        let cap = pluto_net::service::byte_cap(request.destination);
        let (tx, mut rx) = mpsc::channel::<ResourceEvent>(64);
        self.pending.lock().await.insert(request_id, tx);
        let sent = self
            .out
            .send(RendererToBrowser::RequestResource(request.clone()))
            .await
            .is_ok();
        if !sent {
            self.pending.lock().await.remove(&request_id);
            return Err(NetError::Request("broker channel closed".to_string()));
        }
        eprintln!("[pluto-worker] broker fetch start id={} url={}", request_id, request.url);
        let mut status = http::StatusCode::OK;
        let mut headers = http::header::HeaderMap::new();
        let mut body: Vec<u8> = Vec::new();
        let mut total: Option<u64> = None;
        let mut final_url: Option<http::Uri> = None;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    eprintln!("[pluto-worker] broker fetch cancelled id={}", request_id);
                    let _ = self.out.send(RendererToBrowser::CancelResource { request_id }).await;
                    self.pending.lock().await.remove(&request_id);
                    return Err(NetError::Cancelled);
                }
                event = rx.recv() => {
                    let Some(event) = event else {
                        eprintln!("[pluto-worker] broker stream ended id={} body_bytes={}", request_id, body.len());
                        self.pending.lock().await.remove(&request_id);
                        return Err(NetError::Request("broker stream ended".to_string()));
                    };
                    match event {
                        ResourceEvent::ResponseHeaders { status: s, url, headers: h, .. } => {
                            status = http::StatusCode::from_u16(s)
                                .unwrap_or(http::StatusCode::BAD_GATEWAY);
                            final_url = url.parse().ok();
                            for (name, value) in h {
                                if let (Ok(n), Ok(v)) = (
                                    http::header::HeaderName::from_bytes(name.as_bytes()),
                                    http::header::HeaderValue::from_str(&value),
                                ) {
                                    if n == http::header::CONTENT_LENGTH {
                                        total = v.to_str().ok().and_then(|s| s.parse().ok());
                                    }
                                    headers.append(n, v);
                                }
                            }
                            on_progress(0, total);
                        }
                        ResourceEvent::BodyChunk { bytes, .. } => {
                            body.extend_from_slice(&bytes);
                            eprintln!("[pluto-worker] broker chunk id={} bytes={} total={}", request_id, bytes.len(), body.len());
                            on_progress(body.len() as u64, total);
                            if body.len() > cap {
                                let _ = self.out.send(RendererToBrowser::CancelResource { request_id }).await;
                                self.pending.lock().await.remove(&request_id);
                                return Err(NetError::TooLarge { destination: request.destination, cap });
                            }
                        }
                        ResourceEvent::Done { .. } => {
                            eprintln!("[pluto-worker] broker done id={} total_bytes={}", request_id, body.len());
                            break;
                        }
                        ResourceEvent::Error { code, reason, .. } => {
                            eprintln!("[pluto-worker] broker error id={} code={} reason={}", request_id, code, reason);
                            self.pending.lock().await.remove(&request_id);
                            return Err(NetError::Request(format!("{code}: {reason}")));
                        }
                        ResourceEvent::Cancelled { .. } => {
                            self.pending.lock().await.remove(&request_id);
                            return Err(NetError::Cancelled);
                        }
                    }
                }
            }
        }
        self.pending.lock().await.remove(&request_id);
        Ok(Response {
            status,
            headers,
            body,
            final_url: final_url.unwrap_or_else(|| {
                request
                    .url
                    .parse()
                    .unwrap_or_else(|_| http::Uri::from_static("http://127.0.0.1/"))
            }),
        })
    }
}

// ------------------------------------------------------------------ source

/// The caller-side cancel for a [`FetchSource::fetch_stream`]
/// (Record 150): in broker mode the stream's broker id must be
/// cancelled explicitly (`CancelResource`); in direct mode
/// dropping the receiver prunes the fetch, so there is nothing
/// to send and the caller's `cancel` token is the stop.
#[derive(Clone)]
pub enum StreamCancel {
    Broker {
        handle: Arc<BrokerHandle>,
        request_id: u64,
    },
    Direct,
}

impl StreamCancel {
    /// Forget the stream's pending entry after it ended
    /// normally (broker mode; direct mode is a no-op).
    pub async fn finish(&self) {
        if let StreamCancel::Broker { handle, request_id } = self {
            handle.finish_stream(*request_id).await;
        }
    }

    pub async fn cancel(&self) {
        if let StreamCancel::Broker { handle, request_id } = self {
            handle.cancel_stream(*request_id).await;
        }
    }
}

/// Where a renderer-side fetch goes (Stage 13 Rec 11): straight
/// at a `ResourceLoader` (`Direct`, in-process worker + tests)
/// or through IPC to the browser-side broker (`Broker`,
/// out-of-process child). `page.rs` and `PlutoFetchBackend`
/// only ever see this enum — the fetch path is one call either
/// way, so a landed chroot cannot silently lose persistence.
#[derive(Clone)]
pub enum FetchSource {
    Direct(Arc<ResourceLoader>),
    Broker(Arc<BrokerHandle>),
}

impl FetchSource {
    /// Service worker fetch-event interception (record 166):
    /// renderer-side, before the broker IPC / direct loader,
    /// so controlled pages route document + subresource +
    /// `fetch()` loads through the active worker in both
    /// process models. `None` = not intercepted (or the
    /// worker did not call `respondWith`): go to the network.
    /// `Some(Err)` = `respondWith` rejected: a network error.
    async fn sw_intercept(
        &self,
        request: &ResourceRequest,
        cancel: &CancellationToken,
    ) -> Option<Result<Response, NetError>> {
        use pluto_js::bindings::service_worker::{SwFetchOutcome, SwManager};
        let (tx, rx) = tokio::sync::oneshot::channel::<SwFetchOutcome>();
        let manager = SwManager::global();
        let dispatched = manager.intercept(
            request,
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        );
        if !dispatched {
            return None;
        }
        // The worker replies from its own thread; awaiting
        // here (not blocking) keeps the tab runtime free for
        // the worker's own bypass fetches. The manager bounds
        // respondWith at 30 s; this backstop is longer and
        // falls through to the network rather than wedging a
        // load on a hung worker.
        let outcome = tokio::select! {
            _ = cancel.cancelled() => return Some(Err(NetError::Cancelled)),
            result = tokio::time::timeout(Duration::from_secs(40), rx) => {
                match result {
                    Ok(Ok(outcome)) => outcome,
                    _ => return None,
                }
            }
        };
        match outcome {
            SwFetchOutcome::Fallthrough => None,
            SwFetchOutcome::Error(message) => Some(Err(NetError::Request(format!(
                "service worker fetch failed: {message}"
            )))),
            SwFetchOutcome::Response {
                status,
                status_text: _,
                headers,
                body,
            } => {
                let mut header_map = http::HeaderMap::new();
                for (name, value) in &headers {
                    if let (Ok(name), Ok(value)) = (
                        http::header::HeaderName::from_bytes(name.as_bytes()),
                        http::header::HeaderValue::from_str(value),
                    ) {
                        header_map.append(name, value);
                    }
                }
                Some(Ok(Response {
                    status: http::StatusCode::from_u16(status)
                        .unwrap_or(http::StatusCode::OK),
                    headers: header_map,
                    body,
                    final_url: request
                        .url
                        .parse()
                        .unwrap_or_else(|_| http::Uri::from_static("about:blank")),
                }))
            }
        }
    }

    /// Fetch a whole response (no progress reporting).
    pub async fn fetch_with(
        &self,
        request: ResourceRequest,
        cancel: CancellationToken,
    ) -> Result<Response, NetError> {
        if let Some(outcome) = self.sw_intercept(&request, &cancel).await {
            return outcome;
        }
        match self {
            FetchSource::Direct(loader) => loader.fetch_with(request, cancel).await,
            FetchSource::Broker(handle) => handle.fetch(request, cancel).await,
        }
    }

    /// Fetch with byte progress (document loads drive the shell's
    /// progress bar through this; broker mode reports the same
    /// numbers as chunks arrive).
    pub async fn fetch_with_progress(
        &self,
        request: ResourceRequest,
        cancel: CancellationToken,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<Response, NetError> {
        if let Some(outcome) = self.sw_intercept(&request, &cancel).await {
            if let Ok(response) = &outcome {
                on_progress(response.body.len() as u64, Some(response.body.len() as u64));
            }
            return outcome;
        }
        match self {
            FetchSource::Direct(loader) => {
                loader
                    .fetch_with_progress(request, cancel, on_progress)
                    .await
            }
            FetchSource::Broker(handle) => {
                // Broker mode reports progress per chunk now
                // (`BrokerHandle::fetch_with_progress`) — the old
                // single terminal report meant the shell's glow
                // never traced a broker-mode load.
                handle
                    .fetch_with_progress(request, cancel, on_progress)
                    .await
            }
        }
    }

    /// Stream one request as its events (Record 150): headers,
    /// then `BodyChunk`s, then exactly one terminal event — the
    /// caller reads bytes as they arrive instead of waiting for
    /// the whole body to be buffered first (the document load
    /// parses incrementally off this). The second value cancels
    /// the fetch from the caller's side: in broker mode it sends
    /// `CancelResource` for the broker id; in direct mode
    /// dropping the receiver prunes the fetch, so it is a no-op
    /// and the caller's `cancel` token is the stop.
    pub async fn fetch_stream(
        &self,
        request: ResourceRequest,
        cancel: CancellationToken,
    ) -> (mpsc::Receiver<ResourceEvent>, StreamCancel) {
        // Record 166: an intercepted stream synthesizes its
        // events from the worker's buffered response (headers,
        // one chunk, done) — the document load parses it
        // exactly like a network stream.
        if let Some(outcome) = self.sw_intercept(&request, &cancel).await {
            let (tx, rx) = mpsc::channel(4);
            let request_id = request.request_id;
            tokio::spawn(async move {
                match outcome {
                    Ok(response) => {
                        let headers: Vec<(String, String)> = response
                            .headers
                            .iter()
                            .map(|(name, value)| {
                                (
                                    name.to_string(),
                                    value.to_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect();
                        let _ = tx
                            .send(ResourceEvent::ResponseHeaders {
                                request_id,
                                status: response.status.as_u16(),
                                url: response.final_url.to_string(),
                                headers,
                                content_length: Some(response.body.len() as u64),
                            })
                            .await;
                        if !response.body.is_empty() {
                            let _ = tx
                                .send(ResourceEvent::BodyChunk {
                                    request_id,
                                    bytes: response.body,
                                })
                                .await;
                        }
                        let _ = tx.send(ResourceEvent::Done { request_id }).await;
                    }
                    Err(error) => {
                        let _ = tx
                            .send(ResourceEvent::Error {
                                request_id,
                                code: "request".to_string(),
                                reason: error.to_string(),
                            })
                            .await;
                    }
                }
            });
            return (rx, StreamCancel::Direct);
        }
        match self {
            FetchSource::Direct(loader) => {
                let rx = loader.fetch_stream(request, cancel).await;
                (rx, StreamCancel::Direct)
            }
            FetchSource::Broker(handle) => {
                let (rx, id) = handle.fetch_stream(request, cancel).await;
                (
                    rx,
                    StreamCancel::Broker {
                        handle: Arc::clone(handle),
                        request_id: id,
                    },
                )
            }
        }
    }

    /// Warm a connection (`<link rel="preconnect">`): a no-op in
    /// broker mode — the broker's shared client pool already
    /// reuses connections, and the renderer must not open any.
    pub async fn preconnect(&self, url: &str) -> bool {
        match self {
            FetchSource::Direct(loader) => loader.preconnect(url).await,
            FetchSource::Broker(_) => false,
        }
    }

    /// DNS-only warm (`dns-prefetch`): same no-op in broker mode.
    pub async fn dns_prefetch(&self, url: &str) -> bool {
        match self {
            FetchSource::Direct(loader) => loader.dns_prefetch(url).await,
            FetchSource::Broker(_) => false,
        }
    }

    /// The current document URL the loader holds as the referrer
    /// source (`None` in broker mode — the referrer context lives
    /// in the broker; the shell sets it on commit).
    pub fn referrer_document_url(&self) -> Option<String> {
        match self {
            FetchSource::Direct(loader) => loader
                .referrer_context()
                .lock()
                .unwrap()
                .document_url
                .clone(),
            FetchSource::Broker(_) => None,
        }
    }

    /// Point the referrer context at a document URL (no-op in
    /// broker mode — the shell owns the broker's context).
    pub fn set_referrer_document(&self, url: &str) {
        if let FetchSource::Direct(loader) = self {
            loader.set_referrer_document(url);
        }
    }

    /// Apply a `<meta name="referrer">` policy (no-op in broker
    /// mode — the policy lives in the broker; threading it over
    /// IPC is a follow-up).
    pub fn set_referrer_policy(&self, policy: pluto_net::ReferrerPolicy) {
        if let FetchSource::Direct(loader) = self {
            loader.set_referrer_policy(policy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn request(
        id: u64,
        tab_id: u64,
        url: &str,
        destination: Destination,
    ) -> ResourceRequest {
        let mut req = ResourceRequest::navigate(id, tab_id, 0, url);
        req.destination = destination;
        req
    }

    fn headers_event(
        id: u64,
        status: u16,
        headers: Vec<(String, String)>,
    ) -> ResourceEvent {
        ResourceEvent::ResponseHeaders {
            request_id: id,
            status,
            url: "https://example.com/app.js".to_string(),
            headers,
            content_length: Some(5),
        }
    }

    #[test]
    fn log_records_timing_start_ttfb_end() {
        // Stage 20 (M9 stage 5): start → headers (TTFB) →
        // chunks (bytes) → Done (end + outcome), in order.
        let mut log = NetworkLog::default();
        let req = request(1, 7, "https://example.com/app.js", Destination::Script);
        let key = log.start(&req);
        assert_eq!(key, (7, 1));
        assert_eq!(log.records_for(7).len(), 1);
        assert!(matches!(
            log.records_for(7)[0].outcome,
            NetworkOutcome::InFlight
        ));
        log.record_event(key, &headers_event(1, 200, vec![]));
        let row = &log.records_for(7)[0];
        assert!(row.ttfb.is_some(), "headers set TTFB");
        assert_eq!(row.status, Some(200));
        assert_eq!(row.content_length, Some(5));
        assert!(row.ended.is_none());
        log.record_event(
            key,
            &ResourceEvent::BodyChunk {
                request_id: 1,
                bytes: b"hello".to_vec(),
            },
        );
        assert_eq!(log.records_for(7)[0].bytes_received, 5);
        log.record_event(key, &ResourceEvent::Done { request_id: 1 });
        let row = &log.records_for(7)[0];
        assert!(row.ended.is_some(), "Done sets the end");
        assert!(row.total() >= row.ttfb.unwrap(), "total covers TTFB");
        assert_eq!(row.outcome, NetworkOutcome::Done);
    }

    #[test]
    fn log_caps_finished_at_200_oldest_evicted() {
        // Stage 20 (M9 stage 5): the ring buffer caps at 200
        // finished rows per tab, oldest first.
        let mut log = NetworkLog::default();
        for i in 0..NETWORK_RECORDS_CAP + 5 {
            let req = request(
                i as u64 + 1,
                3,
                &format!("https://example.com/r{i}.js"),
                Destination::Script,
            );
            let key = log.start(&req);
            log.record_event(key, &ResourceEvent::Done { request_id: i as u64 + 1 });
        }
        let rows = log.records_for(3);
        assert_eq!(rows.len(), NETWORK_RECORDS_CAP);
        assert_eq!(
            rows.first().unwrap().url,
            "https://example.com/r5.js",
            "the oldest five are evicted first"
        );
        assert_eq!(
            rows.last().unwrap().url,
            format!("https://example.com/r{}.js", NETWORK_RECORDS_CAP + 4)
        );
    }

    #[test]
    fn log_document_request_clears_the_tab() {
        // Stage 20 (M9 stage 5): a Document ask clears the
        // tab's whole log (in-flight + finished) before opening
        // its own fresh record — the list clears on navigation,
        // and the document row itself survives.
        let mut log = NetworkLog::default();
        let sub = request(1, 9, "https://example.com/a.js", Destination::Script);
        let key = log.start(&sub);
        log.record_event(key, &ResourceEvent::Done { request_id: 1 });
        assert_eq!(log.records_for(9).len(), 1);
        let doc = request(2, 9, "https://example.com/", Destination::Document);
        let doc_key = log.start(&doc);
        let rows = log.records_for(9);
        assert_eq!(rows.len(), 1, "only the new document row remains");
        assert_eq!(rows[0].request_id, 2);
        assert!(matches!(rows[0].outcome, NetworkOutcome::InFlight));
        // The old tab's in-flight key is dead: its late events
        // are ignored, never resurrecting a row.
        log.record_event(key, &ResourceEvent::Done { request_id: 1 });
        assert_eq!(log.records_for(9).len(), 1);
        let _ = doc_key;
    }

    #[test]
    fn log_duplicate_waiter_aliases_the_primary_record() {
        // Stage 20 (M9 stage 5): two identical asks share one
        // fetch (the scheduler dedups), so the second serve task
        // aliases the first task's record — one row, not two.
        let mut log = NetworkLog::default();
        let first = request(1, 5, "https://example.com/logo.png", Destination::Image);
        let second = request(2, 5, "https://example.com/logo.png", Destination::Image);
        let key1 = log.start(&first);
        let key2 = log.start(&second);
        assert_eq!(key1, key2, "the duplicate waiter aliases the primary");
        assert_eq!(log.records_for(5).len(), 1);
        log.record_event(key1, &headers_event(1, 200, vec![]));
        log.record_event(key2, &ResourceEvent::Done { request_id: 1 });
        let rows = log.records_for(5);
        assert_eq!(rows.len(), 1, "one finished row, not two");
        assert_eq!(rows[0].outcome, NetworkOutcome::Done);
        assert_eq!(rows[0].status, Some(200));
    }

    #[test]
    fn log_sanitises_cookie_and_authorization_at_record_time() {
        // Stage 20 (M9 stage 5): sensitive header VALUES never
        // reach the panel — the names stay with `(redacted)`.
        // The strip happens at record time, not in the view.
        let mut log = NetworkLog::default();
        let mut req = request(1, 4, "https://example.com/api", Destination::Fetch);
        req.headers = vec![
            ("Cookie".to_string(), "session=abc123".to_string()),
            ("AUTHORIZATION".to_string(), "Bearer secret".to_string()),
            ("X-Custom".to_string(), "visible".to_string()),
        ];
        let key = log.start(&req);
        log.record_event(
            key,
            &headers_event(
                1,
                200,
                vec![
                    ("Set-Cookie".to_string(), "x=1".to_string()),
                    ("Content-Type".to_string(), "text/html".to_string()),
                ],
            ),
        );
        let row = &log.records_for(4)[0];
        assert_eq!(
            row.request_headers,
            vec![
                ("Cookie".to_string(), "(redacted)".to_string()),
                ("AUTHORIZATION".to_string(), "(redacted)".to_string()),
                ("X-Custom".to_string(), "visible".to_string()),
            ]
        );
        assert!(
            row.response_headers
                .iter()
                .any(|(n, v)| n == "Set-Cookie" && v == "(redacted)"),
            "response headers are sanitised too: {:?}",
            row.response_headers
        );
        assert!(
            !row.request_headers
                .iter()
                .any(|(_, v)| v.contains("abc123") || v.contains("secret")),
            "no secret value survives: {:?}",
            row.request_headers
        );
    }

    #[test]
    fn log_error_outcome_carries_code_and_reason() {
        // Stage 20 (M9 stage 5): a blocked request shows WHY
        // it never hit the network — the Error event's code and
        // reason land on the row.
        let mut log = NetworkLog::default();
        let req = request(1, 2, "https://tracker.example/x.js", Destination::Script);
        let key = log.start(&req);
        log.record_event(
            key,
            &ResourceEvent::Error {
                request_id: 1,
                code: "blocked_by_filter".to_string(),
                reason: "EasyList:42: ||tracker.example^".to_string(),
            },
        );
        let row = &log.records_for(2)[0];
        assert_eq!(
            row.outcome,
            NetworkOutcome::Error {
                code: "blocked_by_filter".to_string(),
                reason: "EasyList:42: ||tracker.example^".to_string(),
            }
        );
        assert!(row.ended.is_some());
        assert!(row.ttfb.is_none(), "no headers, no TTFB");
    }

    #[test]
    fn log_orphan_finish_marks_cancelled_and_late_events_ignored() {
        // Stage 20 (M9 stage 5): a stream that ends without a
        // terminal event closes as cancelled; a terminal event
        // for a finished record is ignored, never duplicated.
        let mut log = NetworkLog::default();
        let req = request(1, 6, "https://example.com/slow.js", Destination::Script);
        let key = log.start(&req);
        log.finish_orphan(key);
        let row = &log.records_for(6)[0];
        assert_eq!(
            row.outcome,
            NetworkOutcome::Cancelled {
                reason: "forwarding stopped (tab closed)".to_string(),
            }
        );
        log.record_event(key, &ResourceEvent::Done { request_id: 1 });
        assert_eq!(log.records_for(6).len(), 1, "no duplicate row");
        log.record_event((6, 999), &ResourceEvent::Done { request_id: 999 });
        assert_eq!(log.records_for(6).len(), 1, "unknown keys create nothing");
        log.finish_orphan(key);
        assert_eq!(log.records_for(6).len(), 1, "orphan finish is idempotent");
    }

    /// Local server for the serve-level tests: every request
    /// gets `200 OK` with a 5-byte body, then the connection
    /// closes (mirrors the `service.rs` test server).
    async fn local_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    // M10 Rec 1: the CSP drain test needs a
                    // document whose policy forbids every image;
                    // every other path answers the plain hello.
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    // Record 90: `/slow` answers after 500 ms,
                    // so a second identical ask can dedup onto
                    // the first while it is still in flight.
                    // Record 105: `/slow-a` and `/slow-b` are
                    // the same slow shape with distinct bodies,
                    // so two tabs asking at the same time with
                    // colliding ids can be told apart by bytes.
                    if path == "/slow" || path == "/slow-a" || path == "/slow-b" {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    let response = if path == "/csp-doc" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: img-src 'none'\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndoc"
                    } else if path == "/slow-a" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: 5\r\nConnection: close\r\n\r\nalpha"
                    } else if path == "/slow-b" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: 5\r\nConnection: close\r\n\r\nbravo"
                    } else if path == "/slow" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        format!("http://127.0.0.1:{}/", addr.port())
    }

    async fn drain(
        mut rx: tokio::sync::mpsc::Receiver<ResourceEvent>,
    ) -> Vec<ResourceEvent> {
        let mut out = Vec::new();
        while let Some(event) = rx.recv().await {
            let terminal = matches!(
                event,
                ResourceEvent::Done { .. }
                    | ResourceEvent::Error { .. }
                    | ResourceEvent::Cancelled { .. }
            );
            out.push(event);
            if terminal {
                break;
            }
        }
        out
    }

    #[tokio::test]
    // The lock is held across `serve.await` on purpose (see the
    // note below): no task on this test's runtime takes the lock,
    // other test threads only block on it, so the hold cannot
    // deadlock the executor.
    #[allow(clippy::await_holding_lock)]
    async fn serve_records_a_completed_fetch() {
        // CI cookie failure (run 46268590321): `serve` persists
        // the cookie jar to the profile dir resolved from ambient
        // `HOME` at serve-completion time (broker.rs:160), so a
        // serving broker test is a HOME-mutating test even though
        // it never touches `HOME` itself — without this lock, its
        // trailing save can land in another test's temp profile
        // dir and clobber that test's `cookies.json` (see
        // `TEST_HOME_LOCK`).
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Stage 20 (M9 stage 5): a real fetch through a real
        // broker lands one finished row — status, bytes, TTFB,
        // end, Done — with no IPC involved in the recording.
        let base = local_server().await;
        let broker = NetworkBroker::new(Arc::new(ResourceLoader::new()));
        let req = request(1, 11, &base, Destination::Document);
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let serve = broker.serve(req, tx);
        let events = tokio::spawn(async move { drain(rx).await });
        serve.await;
        let events = events.await.unwrap();
        assert!(
            events.iter().any(|e| matches!(
                e,
                ResourceEvent::ResponseHeaders { status: 200, .. }
            )),
            "headers arrive: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(e, ResourceEvent::Done { .. })),
            "Done arrives: {events:?}"
        );
        let rows = broker.network_records(11);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.status, Some(200));
        assert_eq!(row.bytes_received, 5);
        assert!(row.ttfb.is_some(), "TTFB recorded");
        assert!(row.ended.is_some(), "end recorded");
        assert!(row.total() >= row.ttfb.unwrap());
        assert_eq!(row.outcome, NetworkOutcome::Done);
        assert_eq!(row.final_url.as_deref(), Some(base.as_str()));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn serve_retags_deduped_events_to_the_waiters_own_id() {
        // Record 90 (render-blocking-timeout loss): a late
        // stylesheet that dedups onto its own timed-out
        // render-blocking fetch used to starve — the scheduler
        // fanned the first waiter's events out to the second
        // waiter still tagged with the FIRST waiter's id, and
        // the renderer's id-keyed delivery dropped them as
        // late events for a dead fetch (`broker deliver dropped
        // id=434/461/473` on-box), while the late fetch waited
        // forever. The second waiter must see every event
        // tagged with ITS OWN id, including the terminal Done.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let base = local_server().await;
        let broker = Arc::new(NetworkBroker::new(Arc::new(ResourceLoader::new())));
        let url = format!("{base}slow");
        let first = request(434, 11, &url, Destination::Stylesheet);
        let second = request(435, 11, &url, Destination::Stylesheet);
        let (tx1, rx1) = tokio::sync::mpsc::channel(64);
        let (tx2, rx2) = tokio::sync::mpsc::channel(64);
        let b1 = Arc::clone(&broker);
        let serve1 = tokio::spawn(async move { b1.serve(first, tx1).await });
        // The first fetch is in flight (the server holds
        // `/slow` 500 ms) before the identical second ask
        // arrives, so the scheduler dedups it onto the first.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let b2 = Arc::clone(&broker);
        let serve2 = tokio::spawn(async move { b2.serve(second, tx2).await });
        let drain1 = tokio::spawn(async move { drain(rx1).await });
        let drain2 = tokio::spawn(async move { drain(rx2).await });
        serve1.await.unwrap();
        serve2.await.unwrap();
        let events1 = drain1.await.unwrap();
        let events2 = drain2.await.unwrap();
        assert!(
            events1.iter().any(|e| matches!(e, ResourceEvent::Done { .. })),
            "first waiter completes: {events1:?}"
        );
        assert!(
            events2.iter().any(|e| matches!(e, ResourceEvent::Done { .. })),
            "deduped waiter completes: {events2:?}"
        );
        assert!(
            events1.iter().all(|e| e.request_id() == 434),
            "first waiter's events keep its id: {events1:?}"
        );
        assert!(
            events2.iter().all(|e| e.request_id() == 435),
            "deduped waiter's events are re-tagged to its id: {events2:?}"
        );
        // One shared network row proves the second ask really
        // deduped onto the first — without dedup this test
        // would pass vacuously (two independent fetches).
        assert_eq!(
            broker.network_records(11).len(),
            1,
            "duplicate waiter shares the primary's row"
        );
    }

    /// Fold a drained event stream into its body bytes plus the
    /// terminal kind: "done" / "error" / "cancelled", or "ended"
    /// when the channel closed with no terminal event — a
    /// starved fetch (its events went to another waiter's
    /// receiver, or its entry was overwritten).
    fn body_and_terminal(events: Vec<ResourceEvent>) -> (Vec<u8>, &'static str) {
        let mut body = Vec::new();
        let mut terminal = "ended";
        for event in events {
            match event {
                ResourceEvent::BodyChunk { bytes, .. } => body.extend_from_slice(&bytes),
                ResourceEvent::Done { .. } => terminal = "done",
                ResourceEvent::Error { .. } => terminal = "error",
                ResourceEvent::Cancelled { .. } => terminal = "cancelled",
                ResourceEvent::ResponseHeaders { .. } => {}
            }
        }
        (body, terminal)
    }

    /// Local server that counts how many times `/slow` was
    /// actually fetched (record 105 dedup probe): the counter is
    /// the proof the second tab's identical ask shared the first
    /// tab's fetch instead of opening a second one.
    async fn counting_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let hits = Arc::clone(&hits_clone);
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
                    if path == "/slow" {
                        hits.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (
            format!("http://127.0.0.1:{}/", addr.port()),
            hits,
        )
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn record105_two_tabs_with_colliding_ids_get_their_own_bodies() {
        // Record 105: two tabs' workers mint request ids from
        // their own counters starting at 1, so tab 1 and tab 2
        // both ask with request id 1 at the same time. Before
        // the fix the browser-side maps (`NetworkBroker::pending`,
        // the scheduler's `in_flight`) were keyed by request id
        // alone, so the second tab's fetch overwrote the first's:
        // the first tab starved (channel ends, no terminal) and
        // the second tab received the first tab's bytes. Keyed by
        // (tab, id), each tab receives exactly its own response.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let base = local_server().await;
        let broker = Arc::new(NetworkBroker::new(Arc::new(ResourceLoader::new())));
        let first = request(1, 1, &format!("{base}slow-a"), Destination::Stylesheet);
        let second = request(1, 2, &format!("{base}slow-b"), Destination::Stylesheet);
        let (tx1, rx1) = tokio::sync::mpsc::channel(64);
        let (tx2, rx2) = tokio::sync::mpsc::channel(64);
        let b1 = Arc::clone(&broker);
        let serve1 = tokio::spawn(async move { b1.serve(first, tx1).await });
        // The second tab's ask arrives while the first is still
        // in flight (the server holds /slow-a 500 ms).
        tokio::time::sleep(Duration::from_millis(100)).await;
        let b2 = Arc::clone(&broker);
        let serve2 = tokio::spawn(async move { b2.serve(second, tx2).await });
        let drain1 = tokio::spawn(async move { drain(rx1).await });
        let drain2 = tokio::spawn(async move { drain(rx2).await });
        let done = tokio::time::timeout(Duration::from_secs(10), async {
            serve1.await.unwrap();
            serve2.await.unwrap();
            (drain1.await.unwrap(), drain2.await.unwrap())
        })
        .await;
        let (events1, events2) = done.expect("both serves finish within the timeout");
        let (body1, term1) = body_and_terminal(events1);
        let (body2, term2) = body_and_terminal(events2);
        assert_eq!(term1, "done", "tab 1's fetch completes");
        assert_eq!(body1, b"alpha", "tab 1 receives its own bytes");
        assert_eq!(term2, "done", "tab 2's fetch completes");
        assert_eq!(body2, b"bravo", "tab 2 receives its own bytes, not tab 1's");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn record105_two_tabs_same_url_dedup_to_one_fetch() {
        // Record 105: the cross-tab dedup must SURVIVE the
        // re-keying — two tabs asking for the same URL at the
        // same time still share one fetch (the server sees one
        // hit), and BOTH tabs receive the bytes. The hit counter
        // is the proof: two independent fetches would hit twice.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (base, hits) = counting_server().await;
        let broker = Arc::new(NetworkBroker::new(Arc::new(ResourceLoader::new())));
        let url = format!("{base}slow");
        let first = request(1, 1, &url, Destination::Stylesheet);
        let second = request(1, 2, &url, Destination::Stylesheet);
        let (tx1, rx1) = tokio::sync::mpsc::channel(64);
        let (tx2, rx2) = tokio::sync::mpsc::channel(64);
        let b1 = Arc::clone(&broker);
        let serve1 = tokio::spawn(async move { b1.serve(first, tx1).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let b2 = Arc::clone(&broker);
        let serve2 = tokio::spawn(async move { b2.serve(second, tx2).await });
        let drain1 = tokio::spawn(async move { drain(rx1).await });
        let drain2 = tokio::spawn(async move { drain(rx2).await });
        let done = tokio::time::timeout(Duration::from_secs(10), async {
            serve1.await.unwrap();
            serve2.await.unwrap();
            (drain1.await.unwrap(), drain2.await.unwrap())
        })
        .await;
        let (events1, events2) = done.expect("both serves finish within the timeout");
        let (body1, term1) = body_and_terminal(events1);
        let (body2, term2) = body_and_terminal(events2);
        assert_eq!(term1, "done", "first waiter completes");
        assert_eq!(body1, b"hello", "first waiter gets the bytes");
        assert_eq!(term2, "done", "deduped waiter completes");
        assert_eq!(body2, b"hello", "deduped waiter gets the bytes too");
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one fetch served both tabs"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn record105_cancel_affects_only_the_cancelling_tab() {
        // Record 105: cancelling tab 1's fetch must not touch
        // tab 2's fetch with the same bare id. Before the fix
        // the broker's `pending` map held one token per bare id,
        // so the cancel landed on the other tab's token instead
        // (and the cancelled tab's own token was unreachable).
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let base = local_server().await;
        let broker = Arc::new(NetworkBroker::new(Arc::new(ResourceLoader::new())));
        let first = request(1, 1, &format!("{base}slow-a"), Destination::Stylesheet);
        let second = request(1, 2, &format!("{base}slow-b"), Destination::Stylesheet);
        let (tx1, rx1) = tokio::sync::mpsc::channel(64);
        let (tx2, rx2) = tokio::sync::mpsc::channel(64);
        let b1 = Arc::clone(&broker);
        let serve1 = tokio::spawn(async move { b1.serve(first, tx1).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let b2 = Arc::clone(&broker);
        let serve2 = tokio::spawn(async move { b2.serve(second, tx2).await });
        // Both fetches are in flight (the server holds each slow
        // path 500 ms): cancel tab 1's only.
        tokio::time::sleep(Duration::from_millis(100)).await;
        broker.cancel(1, 1);
        let drain1 = tokio::spawn(async move { drain(rx1).await });
        let drain2 = tokio::spawn(async move { drain(rx2).await });
        let done = tokio::time::timeout(Duration::from_secs(10), async {
            serve1.await.unwrap();
            serve2.await.unwrap();
            (drain1.await.unwrap(), drain2.await.unwrap())
        })
        .await;
        let (events1, events2) = done.expect("both serves finish within the timeout");
        let (body1, term1) = body_and_terminal(events1);
        let (body2, term2) = body_and_terminal(events2);
        assert_eq!(term1, "cancelled", "tab 1's fetch is cancelled");
        assert!(body1.is_empty(), "tab 1 receives no bytes after cancel");
        assert_eq!(term2, "done", "tab 2's fetch completes untouched");
        assert_eq!(body2, b"bravo", "tab 2 receives its own bytes");
    }

    #[test]
    fn resource_event_with_request_id_retags_every_variant() {
        // Record 90: the re-tag helper `serve` relies on —
        // every variant carries the new id and keeps its
        // payload, so a deduped error is still an error for
        // the waiter (a failed late sheet must NOT apply).
        let headers = ResourceEvent::ResponseHeaders {
            request_id: 434,
            status: 200,
            url: "https://example.com/a.css".to_string(),
            headers: vec![("content-length".to_string(), "5".to_string())],
            content_length: Some(5),
        };
        let retagged = headers.with_request_id(435);
        assert_eq!(retagged.request_id(), 435);
        assert!(matches!(
            retagged,
            ResourceEvent::ResponseHeaders { status: 200, .. }
        ));
        let chunk = ResourceEvent::BodyChunk {
            request_id: 434,
            bytes: vec![1, 2, 3],
        }
        .with_request_id(435);
        assert_eq!(chunk.request_id(), 435);
        assert!(matches!(
            chunk,
            ResourceEvent::BodyChunk { bytes, .. } if bytes == vec![1, 2, 3]
        ));
        assert_eq!(
            ResourceEvent::Done { request_id: 434 }
                .with_request_id(435)
                .request_id(),
            435
        );
        let error = ResourceEvent::Error {
            request_id: 434,
            code: "request".to_string(),
            reason: "boom".to_string(),
        }
        .with_request_id(435);
        assert_eq!(error.request_id(), 435);
        assert!(matches!(
            error,
            ResourceEvent::Error { code, reason, .. }
                if code == "request" && reason == "boom"
        ));
        assert_eq!(
            ResourceEvent::Cancelled { request_id: 434 }
                .with_request_id(435)
                .request_id(),
            435
        );
    }

    #[tokio::test]
    async fn broker_handle_fetch_with_progress_reports_per_chunk() {
        // Address-bar glow fix (2026-11-30): `BrokerHandle::fetch`
        // used to report progress only once, at the end (the
        // assembled body), so on-box — broker mode — the glow
        // never traced a load: `tab.progress` jumped straight
        // from `None` to ~100%. Now it reports `(0, total)` on
        // headers and `(received, total)` per body chunk,
        // mirroring the Direct path.
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(16);
        let handle = BrokerHandle::new(out_tx);
        let req = request(1, 21, "https://example.com/app.js", Destination::Script);
        // The callback's report log, shared with the spawned
        // fetch (a named alias, not an inline
        // `Arc<Mutex<Vec<...>>>` — clippy's `type_complexity`
        // lint fires on the inline form).
        type ProgressLog = Arc<std::sync::Mutex<Vec<(u64, Option<u64>)>>>;
        let seen: ProgressLog = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let handle_clone = Arc::clone(&handle);
        let fetch = tokio::spawn(async move {
            handle_clone
                .fetch_with_progress(req, CancellationToken::new(), move |received, total| {
                    seen_clone.lock().unwrap().push((received, total));
                })
                .await
        });
        // The fetch asks the broker side for the resource: read
        // the ask to learn the request id, then deliver headers
        // + chunks + Done as the broker would.
        let request_id = match out_rx.recv().await.expect("fetch asks") {
            RendererToBrowser::RequestResource(r) => r.request_id,
            other => panic!("expected RequestResource, got {other:?}"),
        };
        handle
            .deliver(headers_event(
                request_id,
                200,
                vec![("content-length".to_string(), "10".to_string())],
            ))
            .await;
        handle
            .deliver(ResourceEvent::BodyChunk {
                request_id,
                bytes: vec![0; 4],
            })
            .await;
        handle
            .deliver(ResourceEvent::BodyChunk {
                request_id,
                bytes: vec![0; 6],
            })
            .await;
        handle
            .deliver(ResourceEvent::Done { request_id })
            .await;
        let response = fetch.await.unwrap().expect("fetch succeeds");
        assert_eq!(response.body.len(), 10);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(0, Some(10)), (4, Some(10)), (10, Some(10))]
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn serve_records_a_failed_fetch() {
        // Same HOME hazard as `serve_records_a_completed_fetch`
        // (CI run 46268590321): `serve`'s trailing cookie save
        // resolves the profile dir from ambient `HOME`.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Stage 20 (M9 stage 5): a fetch that fails at connect
        // lands one finished row with the Error outcome — the
        // panel shows the failure, not a hole.
        let broker = NetworkBroker::new(Arc::new(ResourceLoader::new()));
        let req = request(
            1,
            12,
            "http://127.0.0.1:9/unreachable",
            Destination::Document,
        );
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let serve = broker.serve(req, tx);
        let events = tokio::spawn(async move { drain(rx).await });
        serve.await;
        let events = events.await.unwrap();
        assert!(
            events.iter().any(|e| matches!(e, ResourceEvent::Error { .. })),
            "an Error event arrives: {events:?}"
        );
        let rows = broker.network_records(12);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(matches!(row.outcome, NetworkOutcome::Error { .. }));
        assert!(row.ended.is_some());
        assert_eq!(row.status, None, "no headers, no status");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn serve_document_request_clears_the_tab_log() {
        // Same HOME hazard as `serve_records_a_completed_fetch`
        // (CI run 46268590321): `serve`'s trailing cookie save
        // resolves the profile dir from ambient `HOME`.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Stage 20 (M9 stage 5): a second Document serve for
        // the same tab replaces the log — the new navigation's
        // rows, not the old page's.
        let base = local_server().await;
        let broker = NetworkBroker::new(Arc::new(ResourceLoader::new()));
        for (id, url) in [
            (1u64, format!("{base}first")),
            (2u64, format!("{base}second")),
        ] {
            let req = request(id, 13, &url, Destination::Document);
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            let serve = broker.serve(req, tx);
            let events = tokio::spawn(async move { drain(rx).await });
            serve.await;
            let _ = events.await.unwrap();
        }
        let rows = broker.network_records(13);
        assert_eq!(rows.len(), 1, "only the second navigation's row remains");
        assert_eq!(rows[0].request_id, 2);
        assert_eq!(rows[0].url, format!("{base}second"));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // held across `serve.await` on purpose; see `serve_records_a_completed_fetch`.
    async fn broker_drains_csp_violations_with_tab_id() {
        // Same HOME hazard as `serve_records_a_completed_fetch`
        // (CI run 46268590321): `serve`'s trailing cookie save
        // resolves the profile dir from ambient `HOME`.
        let _home_lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // M10 Rec 1: a CSP refusal on the shared loader lands
        // in the broker drain as a (tab_id, violation) pair —
        // the shell's RendererEvent arm pushes it into the
        // tab's console. The drain empties the sink: a second
        // drain returns nothing.
        let base = local_server().await;
        let broker = NetworkBroker::new(Arc::new(ResourceLoader::new()));
        // Document with `img-src 'none'` for tab 21.
        let doc = request(1, 21, &format!("{base}csp-doc"), Destination::Document);
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let serve = broker.serve(doc, tx);
        let events = tokio::spawn(async move { drain(rx).await });
        serve.await;
        let _ = events.await.unwrap();
        // The image fetch is refused by the policy (a classic
        // subresource: NoCors, like the real renderer sends).
        let mut img = request(2, 21, &format!("{base}ok"), Destination::Image);
        img.mode = pluto_ipc::RequestMode::NoCors;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let serve = broker.serve(img, tx);
        let events = tokio::spawn(async move { drain(rx).await });
        serve.await;
        let events = events.await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ResourceEvent::Error { .. })),
            "the image fetch errors: {events:?}"
        );
        let violations = broker.drain_csp_violations();
        assert_eq!(
            violations.len(),
            1,
            "one violation drained: {violations:?}"
        );
        let (tab_id, violation) = &violations[0];
        assert_eq!(*tab_id, 21);
        assert_eq!(violation.effective_directive, "img-src");
        assert!(
            broker.drain_csp_violations().is_empty(),
            "the drain empties the sink"
        );
    }
}

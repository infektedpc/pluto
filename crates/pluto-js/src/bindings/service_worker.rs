//! Service workers + Cache Storage (record 166, first slice).
//!
//! # Where service workers live
//!
//! A service worker is a thread inside the renderer process,
//! next to the tab thread — the same model as dedicated
//! workers (record 165): its own [`TabRealm`] (own QuickJS
//! runtime + global) on its own thread, inheriting the tab
//! renderer's sandbox. Tok-js tabs instead run the worker
//! as a child process (one tok realm per process; see
//! `tok_worker.rs` and [`SwManager::set_worker_engine`]),
//! behind the same handle interface, with logged QuickJS
//! deopt on spawn/parse failure. One [`SwManager`] per process owns the
//! registrations, the client (tab) registry, and the worker
//! threads; in broker mode each renderer child process has its
//! own manager, in-process tabs share one.
//!
//! Registrations (scope, script URL, active/waiting script
//! source) and Cache Storage persist in the profile through
//! the [`SwBackend`] trait (implemented by `pluto-engine` over
//! profile files; [`MemorySwBackend`] is the default/tests).
//! The worker *realm* does not survive the registering tab or
//! the process: after a restart (or in a fresh renderer
//! process) the realm is respawned from the persisted script
//! source on the first navigation / fetch event / register
//! that needs it. Respawn re-runs the script top level but
//! does not re-fire `install`/`activate` (those fire once per
//! version, as in a browser). Workers are always-alive while
//! their process lives — there is no idle stop yet; a waiting
//! or redundant worker's thread is terminated when it is
//! replaced or unregistered.
//!
//! # Fetch interception
//!
//! Interception hooks the real load path renderer-side:
//! `pluto-engine`'s `FetchSource` (the one funnel for document,
//! subresource, and `fetch()` loads, direct or through the
//! broker) asks [`SwManager::intercept`] before going to the
//! network. Intercepted: every `ResourceRequest` destination
//! except `WebSocket` (Document, Stylesheet, Script, Image,
//! Font, Fetch, Audio, Video, Stream, Other) for a controlled
//! client, and Document navigations whose URL is under an
//! active registration's scope. Not intercepted: WebSocket
//! handshakes (broker-side), the service worker's own
//! `fetch()` / `importScripts`, Cache Storage `add`/`addAll`
//! fetches, and registration/update script fetches (all ride a
//! bypass fetch backend), favicon fetches from the shell, and
//! anything from a tab the manager does not know as a client.
//! No `respondWith` falls through to the network; a rejected
//! `respondWith` promise is a network error; a handler that
//! throws before calling `respondWith` falls through.
//!
//! # Security posture
//!
//! Real browsers require a secure context for service workers.
//! Pluto has no secure-context gating anywhere yet
//! (`crypto.subtle`, record 164, is likewise ungated), so this
//! record matches existing behavior: registration works on
//! plain http too. Cross-origin script/scope registration
//! rejects with `SecurityError`; scope broader than the
//! script's directory rejects unless the script response
//! carries a `Service-Worker-Allowed` header widening it.
//!
//! # Shape (round R10)
//!
//! The JS faces are spec-shaped by
//! `service_worker_family.js` (one implementation verbatim
//! in both engines; tok-js prelude part 22): container /
//! registration / worker / cache / clients / managers /
//! ExtendableEvent family with illegal ctors, interface
//! prototypes, tags, descriptors and brand checks over the
//! native objects this module creates. Cache matching is
//! Vary-aware in the backend (stored request headers;
//! `ignoreSearch` / `ignoreMethod` / `ignoreVary` honoured,
//! multiple same-URL entries differing by Vary coexist), and
//! dedicated workers get Cache Storage sharing the tab's
//! store. `isSecureContext` reports the truth for the
//! current location; gating is still not enforced (above).
//!
//! # What is NOT built (named, not faked)
//!
//! Push notifications, background/periodic sync, navigation
//! preload (`event.preloadResponse` is a promise of
//! `undefined`; the managers exist with honest
//! `NotSupportedError` rejections), notifications,
//! `clients.openWindow`, `WindowClient.focus` /
//! `client.navigate()`, module service workers (classic
//! only; registering one rejects), `updateViaCache`
//! (validated, host always behaves as `imports`), idle
//! worker stop/restart, `waitUntil` lifetime extension on
//! fetch/message events (the response is not held for it),
//! message-port transfer (`event.ports` is `[]`), redirect
//! following for `respondWith` 3xx responses, Cache
//! `addAll` atomicity against quota failure mid-batch, and
//! cross-process coordination (two renderer processes with
//! the same scope each run their own realm; the profile
//! files are last-writer-wins).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use pluto_ipc::{CredentialsMode, Destination, Origin, RequestMode, ResourceRequest};
use rquickjs::function::Opt;
use rquickjs::{Array, ArrayBuffer, Ctx, FromJs, Function, Object, Value};

use crate::bindings::dom::host_of;
use crate::bindings::fetch::{
    FetchBackend, FetchCompletion, FetchRequest, FetchResponse, ResponseType,
};
use crate::bindings::worker::{
    CloneValue, clone_from_js, clone_to_js, detach_transfers, fetch_blocking,
    fetch_blocking_with_headers, install_message_event_globals,
};
use crate::bindings::{
    BindingState, js, js_null, map_delete, map_get, map_set, registry, registry_map, throw_dom,
    throw_type_error, to_dom_string,
};
use crate::engine::{EvalKind, JsEngine};
use crate::error::JsError;
use crate::realm::{RealmConfig, TabRealm};

/// Cache Storage bound: total cached body bytes per origin
/// across all caches. A `put` that would cross it rejects
/// with `QuotaExceededError` and stores nothing.
pub const CACHE_QUOTA_BYTES: usize = 32 * 1024 * 1024;

/// Tab id that marks a fetch as service-worker-internal
/// (registration script, update check, Cache Storage `add`,
/// the worker's own `fetch`): never intercepted. The engine's
/// bypass fetch backend stamps it on every request it builds.
pub const SW_BYPASS_TAB_ID: u64 = u64::MAX;

/// How long install/activate `waitUntil` may run, and how long
/// a `respondWith` promise may take to settle, before the
/// operation fails (install/activate error, fetch network
/// error). Generous: offline cache fills on slow networks are
/// the point of the API.
const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(30);
const RESPOND_TIMEOUT: Duration = Duration::from_secs(30);

/// One persisted registration: everything needed to respawn
/// the worker realm after a restart without the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRegistration {
    pub scope: String,
    pub script_url: String,
    /// Source of the active worker, if one ever activated.
    pub active_source: Option<String>,
    /// Source of a waiting (installed, not yet active) worker.
    pub waiting_source: Option<String>,
}

/// One Cache Storage entry: a stored request/response pair.
/// The request method is always GET (`put` rejects non-GET,
/// per spec); its headers are kept so `Vary` matching (round
/// R10) compares the stored request against the query
/// request in Rust, never in page JS. Entries persisted
/// before R10 load with empty request headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedResponseData {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub request_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// One Cache Storage query (`CacheQueryOptions` plus the
/// query request's headers for `Vary` matching).
/// `ignore_method` is resolved JS-side (a non-GET query
/// never reaches the backend unless it is set).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheQuery {
    pub ignore_search: bool,
    pub ignore_vary: bool,
    pub request_headers: Vec<(String, String)>,
}

impl CacheQuery {
    pub fn exact() -> Self {
        Self::default()
    }
}

/// Why a cache write failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheError {
    QuotaExceeded,
}

/// The persistence boundary: registrations + Cache Storage.
/// Implemented by `pluto-engine` over profile files and by
/// [`MemorySwBackend`] here. All cache operations are keyed by
/// serialized origin (`https://example.com`); the binding
/// derives it from the document / script URL, never from JS.
pub trait SwBackend: Send + Sync {
    fn load_registrations(&self) -> Vec<PersistedRegistration>;
    fn save_registrations(&self, registrations: &[PersistedRegistration]);

    fn cache_names(&self, origin: &str) -> Vec<String>;
    fn cache_open(&self, origin: &str, name: &str);
    fn cache_has(&self, origin: &str, name: &str) -> bool;
    fn cache_delete(&self, origin: &str, name: &str) -> bool;
    fn cache_put(
        &self,
        origin: &str,
        name: &str,
        entry: CachedResponseData,
    ) -> Result<(), CacheError>;
    /// `name: None` searches every cache of the origin in
    /// creation order (`caches.match`).
    fn cache_match(
        &self,
        origin: &str,
        name: Option<&str>,
        url: &str,
        query: &CacheQuery,
    ) -> Option<CachedResponseData>;
    fn cache_match_all(
        &self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        query: &CacheQuery,
    ) -> Vec<CachedResponseData>;
    fn cache_delete_entry(&self, origin: &str, name: &str, url: &str, query: &CacheQuery) -> bool;
    fn cache_keys(&self, origin: &str, name: &str) -> Vec<String>;
}

/// URL equality for cache matching: exact, or equal with the
/// query string stripped when `ignore_search` is set.
pub fn cache_url_matches(stored: &str, query: &str, ignore_search: bool) -> bool {
    if stored == query {
        return true;
    }
    if !ignore_search {
        return false;
    }
    let strip = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_string();
    strip(stored) == strip(query)
}

/// Combined value of `name` in a header list (duplicates
/// join with ", ", names case-insensitive), or `None` when
/// absent — absent and present-but-empty stay distinct for
/// `Vary` comparison.
fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    let mut values = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim());
    let first = values.next()?;
    let mut combined = first.to_string();
    for value in values {
        combined.push_str(", ");
        combined.push_str(value);
    }
    Some(combined)
}

/// `Vary` matching: the stored response's `Vary` field
/// names must read identically on the stored request and
/// the query request. `Vary: *` never matches (`put`
/// rejects storing it; a persisted entry could carry it).
pub fn cache_vary_matches(entry: &CachedResponseData, query_headers: &[(String, String)]) -> bool {
    let Some(vary) = header_value(&entry.headers, "vary") else {
        return true;
    };
    for field in vary.split(',') {
        let field = field.trim().to_ascii_lowercase();
        if field.is_empty() {
            continue;
        }
        if field == "*" {
            return false;
        }
        if header_value(&entry.request_headers, &field) != header_value(query_headers, &field) {
            return false;
        }
    }
    true
}

/// Full query match for one entry: URL (with
/// `ignore_search`) plus `Vary` (unless `ignore_vary`).
pub fn cache_entry_matches(entry: &CachedResponseData, url: &str, query: &CacheQuery) -> bool {
    cache_url_matches(&entry.url, url, query.ignore_search)
        && (query.ignore_vary || cache_vary_matches(entry, &query.request_headers))
}

/// Whether `cache_put` replaces `old` with `entry`: same
/// URL and the stored response's `Vary` matches the new
/// request (spec batch-cache delete-then-add, so entries
/// for one URL that differ only by `Vary` coexist).
pub fn cache_put_replaces(old: &CachedResponseData, entry: &CachedResponseData) -> bool {
    old.url == entry.url && cache_vary_matches(old, &entry.request_headers)
}

/// The in-memory [`SwBackend`]: the default until the engine
/// attaches the profile backend, and the backend tests use
/// (a fresh instance per test is fully isolated; two managers
/// over one instance model a browser restart).
pub struct MemorySwBackend {
    inner: Mutex<MemoryInner>,
}

#[derive(Default)]
struct MemoryInner {
    registrations: Vec<PersistedRegistration>,
    /// origin → caches in creation order.
    caches: HashMap<String, Vec<(String, Vec<CachedResponseData>)>>,
}

impl MemorySwBackend {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemoryInner::default()),
        }
    }

    /// The process-wide shared instance behind the global
    /// manager's default backend.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<MemorySwBackend>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| Arc::new(MemorySwBackend::new())))
    }
}

impl Default for MemorySwBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SwBackend for MemorySwBackend {
    fn load_registrations(&self) -> Vec<PersistedRegistration> {
        self.inner.lock().unwrap().registrations.clone()
    }

    fn save_registrations(&self, registrations: &[PersistedRegistration]) {
        self.inner.lock().unwrap().registrations = registrations.to_vec();
    }

    fn cache_names(&self, origin: &str) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .caches
            .get(origin)
            .map(|caches| caches.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default()
    }

    fn cache_open(&self, origin: &str, name: &str) {
        let mut inner = self.inner.lock().unwrap();
        let caches = inner.caches.entry(origin.to_string()).or_default();
        if !caches.iter().any(|(n, _)| n == name) {
            caches.push((name.to_string(), Vec::new()));
        }
    }

    fn cache_has(&self, origin: &str, name: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .caches
            .get(origin)
            .is_some_and(|caches| caches.iter().any(|(n, _)| n == name))
    }

    fn cache_delete(&self, origin: &str, name: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        match inner.caches.get_mut(origin) {
            Some(caches) => {
                let before = caches.len();
                caches.retain(|(n, _)| n != name);
                caches.len() != before
            }
            None => false,
        }
    }

    fn cache_put(
        &self,
        origin: &str,
        name: &str,
        entry: CachedResponseData,
    ) -> Result<(), CacheError> {
        let mut inner = self.inner.lock().unwrap();
        let caches = inner.caches.entry(origin.to_string()).or_default();
        if !caches.iter().any(|(n, _)| n == name) {
            caches.push((name.to_string(), Vec::new()));
        }
        // Quota: total body bytes for the origin, with the
        // entries being replaced not double-counted.
        let mut total: usize = caches
            .iter()
            .flat_map(|(_, entries)| entries.iter())
            .map(|e| e.body.len())
            .sum();
        if let Some((_, entries)) = caches.iter().find(|(n, _)| n == name) {
            for old in entries.iter().filter(|e| cache_put_replaces(e, &entry)) {
                total -= old.body.len();
            }
        }
        if total + entry.body.len() > CACHE_QUOTA_BYTES {
            return Err(CacheError::QuotaExceeded);
        }
        let entries = &mut caches
            .iter_mut()
            .find(|(n, _)| n == name)
            .expect("cache created above")
            .1;
        entries.retain(|e| !cache_put_replaces(e, &entry));
        entries.push(entry);
        Ok(())
    }

    fn cache_match(
        &self,
        origin: &str,
        name: Option<&str>,
        url: &str,
        query: &CacheQuery,
    ) -> Option<CachedResponseData> {
        let inner = self.inner.lock().unwrap();
        let caches = inner.caches.get(origin)?;
        for (cache_name, entries) in caches {
            if name.is_some_and(|n| n != cache_name) {
                continue;
            }
            if let Some(entry) = entries.iter().find(|e| cache_entry_matches(e, url, query)) {
                return Some(entry.clone());
            }
        }
        None
    }

    fn cache_match_all(
        &self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        query: &CacheQuery,
    ) -> Vec<CachedResponseData> {
        let inner = self.inner.lock().unwrap();
        let Some(caches) = inner.caches.get(origin) else {
            return Vec::new();
        };
        let Some((_, entries)) = caches.iter().find(|(n, _)| n == name) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter(|e| url.is_none_or(|u| cache_entry_matches(e, u, query)))
            .cloned()
            .collect()
    }

    fn cache_delete_entry(&self, origin: &str, name: &str, url: &str, query: &CacheQuery) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(caches) = inner.caches.get_mut(origin) else {
            return false;
        };
        let Some((_, entries)) = caches.iter_mut().find(|(n, _)| n == name) else {
            return false;
        };
        let before = entries.len();
        entries.retain(|e| !cache_entry_matches(e, url, query));
        entries.len() != before
    }

    fn cache_keys(&self, origin: &str, name: &str) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        inner
            .caches
            .get(origin)
            .and_then(|caches| caches.iter().find(|(n, _)| n == name))
            .map(|(_, entries)| entries.iter().map(|e| e.url.clone()).collect())
            .unwrap_or_default()
    }
}

// ------------------------------------------------------------- manager

/// A worker's lifecycle state, as `ServiceWorker.state`
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

impl WorkerState {
    pub fn as_str(&self) -> &'static str {
        match self {
            WorkerState::Installing => "installing",
            WorkerState::Installed => "installed",
            WorkerState::Activating => "activating",
            WorkerState::Activated => "activated",
            WorkerState::Redundant => "redundant",
        }
    }
}

/// Plain-data snapshot of one worker, for the page binding.
#[derive(Debug, Clone)]
pub struct WorkerInfo {
    /// Instance id: distinct per worker version, so the page
    /// binding keeps distinct `ServiceWorker` objects for the
    /// active and waiting versions of one script URL.
    pub id: u64,
    pub script_url: String,
    pub state: WorkerState,
}

/// Plain-data snapshot of one registration.
#[derive(Debug, Clone)]
pub struct RegistrationInfo {
    pub scope: String,
    pub installing: Option<WorkerInfo>,
    pub waiting: Option<WorkerInfo>,
    pub active: Option<WorkerInfo>,
}

impl RegistrationInfo {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        let worker = |w: &Option<WorkerInfo>| match w {
            Some(w) => serde_json::json!({
                "id": w.id,
                "scriptURL": w.script_url,
                "state": w.state.as_str(),
            }),
            None => serde_json::Value::Null,
        };
        serde_json::json!({
            "scope": self.scope,
            "installing": worker(&self.installing),
            "waiting": worker(&self.waiting),
            "active": worker(&self.active),
        })
    }
}

/// A register/update failure, as the DOMException the promise
/// rejects with.
#[derive(Debug, Clone)]
pub struct SwError {
    pub name: String,
    pub message: String,
}

impl SwError {
    fn new(name: &str, message: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            message: message.into(),
        }
    }
}

/// The outcome of one intercepted fetch, delivered to the
/// engine's load path exactly once.
#[derive(Debug)]
pub enum SwFetchOutcome {
    /// No `respondWith`: the engine goes to the network.
    Fallthrough,
    /// `respondWith` settled with this response.
    Response {
        status: u16,
        status_text: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// `respondWith` rejected / timed out: a network error.
    Error(String),
}

/// One event from the manager to a client tab's realm.
/// Drained by `TabJs` into Networking-source tasks, like
/// worker events.
#[derive(Debug)]
pub enum SwClientEvent {
    /// A register/update/unregister/bypass-fetch operation the
    /// page started has finished. `payload` is JSON the page
    /// shim parses (registration info, boolean, response data).
    OpResult { id: u64, ok: bool, payload: String },
    /// The client's controller changed (claim, activation of a
    /// new version, unregister). The shim re-reads the
    /// controller through the host function and fires
    /// `controllerchange`.
    ControllerChange,
    /// A worker's state changed; the shim updates its
    /// `ServiceWorker` object and fires `statechange`.
    StateChange {
        scope: String,
        worker_id: u64,
        script_url: String,
        state: WorkerState,
    },
    /// A new worker was found for a registration (update
    /// installed): fire `updatefound` on the registration.
    UpdateFound { scope: String },
    /// An active registration now exists for this scope:
    /// resolve parked `navigator.serviceWorker.ready` promises.
    Ready { scope: String },
    /// `client.postMessage(data)` from the worker.
    Message { data: CloneValue, scope: String },
    /// A bypass fetch (Cache Storage `add`) finished with a
    /// buffered response the dispatch turns into a real
    /// `Response` object.
    BypassFetch {
        id: u64,
        result: Result<FetchResponse, String>,
    },
}

/// One registered client tab.
struct Client {
    url: String,
    /// Scope of the controlling registration, if controlled.
    controller_scope: Option<String>,
    event_tx: mpsc::Sender<SwClientEvent>,
}

/// One registration in memory: persisted shape plus live
/// worker handles (spawned lazily).
struct Registration {
    scope: String,
    script_url: String,
    active_source: Option<String>,
    waiting_source: Option<String>,
    active: Option<Arc<SwWorkerHandle>>,
    waiting: Option<Arc<SwWorkerHandle>>,
    installing: Option<Arc<SwWorkerHandle>>,
    /// Fetch backend for the worker realm + update checks
    /// (the bypass backend of whoever registered/updated).
    fetch_backend: Option<Arc<dyn FetchBackend>>,
    /// An update check is already running for this scope.
    update_in_flight: bool,
}

impl Registration {
    fn info(&self) -> RegistrationInfo {
        let info = |handle: &Option<Arc<SwWorkerHandle>>, source: &Option<String>| {
            match (handle, source) {
                (Some(h), _) => Some(WorkerInfo {
                    id: h.id,
                    script_url: h.script_url.clone(),
                    state: *h.state.lock().unwrap(),
                }),
                // Persisted but realm not spawned yet (after a
                // restart): report the state it will resume in.
                (None, Some(_)) => Some(WorkerInfo {
                    id: 0,
                    script_url: self.script_url.clone(),
                    state: WorkerState::Activated,
                }),
                (None, None) => None,
            }
        };
        RegistrationInfo {
            scope: self.scope.clone(),
            installing: self.installing.as_ref().map(|h| WorkerInfo {
                id: h.id,
                script_url: h.script_url.clone(),
                state: *h.state.lock().unwrap(),
            }),
            waiting: match (&self.waiting, &self.waiting_source) {
                (Some(h), _) => Some(WorkerInfo {
                    id: h.id,
                    script_url: h.script_url.clone(),
                    state: *h.state.lock().unwrap(),
                }),
                (None, Some(_)) => Some(WorkerInfo {
                    id: 0,
                    script_url: self.script_url.clone(),
                    state: WorkerState::Installed,
                }),
                (None, None) => None,
            },
            active: info(&self.active, &self.active_source),
        }
    }

    fn persisted(&self) -> PersistedRegistration {
        PersistedRegistration {
            scope: self.scope.clone(),
            script_url: self.script_url.clone(),
            active_source: self.active_source.clone(),
            waiting_source: self.waiting_source.clone(),
        }
    }
}

/// Which engine runs service worker realms. QuickJS
/// (default) is the in-process worker thread; Tok is a
/// child-process realm per worker (tok_worker.rs, feature
/// `tok-js`), with logged deopt to QuickJS on spawn
/// failure or a parse gap before execution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwWorkerEngine {
    #[default]
    Quick,
    Tok,
}

struct ManagerInner {
    backend: Arc<dyn SwBackend>,
    worker_engine: SwWorkerEngine,
    /// Registrations loaded from the backend at least once.
    loaded: bool,
    registrations: HashMap<String, Registration>,
    clients: HashMap<u64, Client>,
    /// Default bypass fetch backend (engine-attached), used
    /// when a registration has none of its own.
    fetch_backend: Option<Arc<dyn FetchBackend>>,
}

/// The per-process service worker manager. All methods are
/// safe to call from any thread; the blocking ones
/// (`register`, `update`) must not run on the tab thread
/// (script fetch + install wait) — the page binding runs them
/// on a helper thread.
pub struct SwManager {
    inner: Mutex<ManagerInner>,
}

impl SwManager {
    /// A manager over `backend` (tests; the engine uses
    /// [`SwManager::global`] and attaches the profile backend).
    pub fn new(backend: Arc<dyn SwBackend>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ManagerInner {
                backend,
                worker_engine: SwWorkerEngine::Quick,
                loaded: false,
                registrations: HashMap::new(),
                clients: HashMap::new(),
                fetch_backend: None,
            }),
        })
    }

    /// The process-wide manager (in-process tabs share it; a
    /// broker renderer child has its own process, hence its
    /// own). Default backend is in-memory until the engine
    /// attaches the profile backend via
    /// [`SwManager::set_backend`].
    pub fn global() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<SwManager>> = OnceLock::new();
        Arc::clone(
            GLOBAL.get_or_init(|| SwManager::new(MemorySwBackend::shared() as Arc<dyn SwBackend>)),
        )
    }

    /// Attach the persistence backend (engine, at first tab
    /// creation). If registrations were already loaded from a
    /// previous backend they are kept and re-saved to the new
    /// one; otherwise the next use loads from it.
    pub fn set_backend(&self, backend: Arc<dyn SwBackend>) {
        let mut inner = self.inner.lock().unwrap();
        inner.backend = backend;
        if inner.loaded {
            let persisted: Vec<PersistedRegistration> = inner
                .registrations
                .values()
                .map(|r| r.persisted())
                .collect();
            inner.backend.save_registrations(&persisted);
        }
    }

    pub fn backend(&self) -> Arc<dyn SwBackend> {
        Arc::clone(&self.inner.lock().unwrap().backend)
    }

    /// Attach the default bypass fetch backend (engine).
    pub fn set_fetch_backend(&self, backend: Arc<dyn FetchBackend>) {
        self.inner.lock().unwrap().fetch_backend = Some(backend);
    }

    /// Select the service worker realm engine (renderer:
    /// Tok when the resolved tab engine is tok-js; tests
    /// set it explicitly). Default QuickJS; existing live
    /// handles keep their engine, new spawns use the new
    /// one.
    pub fn set_worker_engine(&self, engine: SwWorkerEngine) {
        self.inner.lock().unwrap().worker_engine = engine;
    }

    pub fn worker_engine(&self) -> SwWorkerEngine {
        self.inner.lock().unwrap().worker_engine
    }

    /// Load persisted registrations once (caller holds lock).
    fn ensure_loaded(inner: &mut ManagerInner) {
        if inner.loaded {
            return;
        }
        inner.loaded = true;
        for persisted in inner.backend.load_registrations() {
            inner.registrations.insert(
                persisted.scope.clone(),
                Registration {
                    scope: persisted.scope,
                    script_url: persisted.script_url,
                    active_source: persisted.active_source,
                    waiting_source: persisted.waiting_source,
                    active: None,
                    waiting: None,
                    installing: None,
                    fetch_backend: None,
                    update_in_flight: false,
                },
            );
        }
    }

    fn persist(inner: &ManagerInner) {
        let persisted: Vec<PersistedRegistration> = inner
            .registrations
            .values()
            .map(|r| r.persisted())
            .collect();
        inner.backend.save_registrations(&persisted);
    }

    // ------------------------------------------------------ clients

    /// Register (or re-register, on navigation) a client tab:
    /// its event channel for manager → page events.
    pub fn register_client(&self, tab_id: u64, event_tx: mpsc::Sender<SwClientEvent>) {
        let mut inner = self.inner.lock().unwrap();
        let entry = inner.clients.entry(tab_id).or_insert_with(|| Client {
            url: String::new(),
            controller_scope: None,
            event_tx: event_tx.clone(),
        });
        entry.event_tx = event_tx;
    }

    /// Drop a client (tab closed).
    pub fn unregister_client(&self, tab_id: u64) {
        self.inner.lock().unwrap().clients.remove(&tab_id);
    }

    /// A navigation started in `tab_id` to `url`: record the
    /// client URL, set its controller from the active
    /// registration matching the URL (longest scope wins), and
    /// kick an update check for that registration (byte-compare
    /// on a helper thread; a changed script installs and waits
    /// unless it calls `skipWaiting`).
    pub fn note_navigation(
        self: &Arc<Self>,
        tab_id: u64,
        url: &str,
        fetch_backend: Option<Arc<dyn FetchBackend>>,
    ) {
        let update_scope = {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            let controller = matching_scope(&inner, url);
            if let Some(client) = inner.clients.get_mut(&tab_id) {
                client.url = url.to_string();
                client.controller_scope = controller.clone();
            } else {
                // Navigation before the realm registered its
                // client (first load): record what we can; the
                // event channel arrives with register_client.
                let (tx, _rx) = mpsc::channel();
                inner.clients.insert(
                    tab_id,
                    Client {
                        url: url.to_string(),
                        controller_scope: controller.clone(),
                        event_tx: tx,
                    },
                );
            }
            // Only update-check when an active worker exists and
            // no check is already running for the scope.
            match controller {
                Some(scope) => {
                    let reg = inner.registrations.get_mut(&scope);
                    match reg {
                        Some(reg) if reg.active_source.is_some() && !reg.update_in_flight => {
                            reg.update_in_flight = true;
                            if fetch_backend.is_some() {
                                reg.fetch_backend = fetch_backend;
                            }
                            Some(scope)
                        }
                        _ => None,
                    }
                }
                None => None,
            }
        };
        if let Some(scope) = update_scope {
            let manager = Arc::clone(self);
            std::thread::Builder::new()
                .name("pluto-sw-update".to_string())
                .spawn(move || {
                    let _ = manager.update(&scope, None);
                    if let Some(reg) = manager.inner.lock().unwrap().registrations.get_mut(&scope) {
                        reg.update_in_flight = false;
                    }
                })
                .ok();
        }
    }

    /// Update a client's URL + controller without an update
    /// check (navigation commit: redirects landed on the final
    /// URL).
    pub fn set_client_url(&self, tab_id: u64, url: &str) {
        let mut inner = self.inner.lock().unwrap();
        Self::ensure_loaded(&mut inner);
        let controller = matching_scope(&inner, url);
        if let Some(client) = inner.clients.get_mut(&tab_id) {
            client.url = url.to_string();
            client.controller_scope = controller;
        }
    }

    /// The controlling worker for a client URL, if the client
    /// is controlled (claim or navigation set it).
    pub fn controller_for(&self, tab_id: Option<u64>, url: &str) -> Option<WorkerInfo> {
        let inner = self.inner.lock().unwrap();
        let scope = match tab_id.and_then(|id| inner.clients.get(&id)) {
            Some(client) => client.controller_scope.clone()?,
            None => matching_scope(&inner, url)?,
        };
        let reg = inner.registrations.get(&scope)?;
        reg.info().active
    }

    /// `clients.claim()`: every client under `scope` becomes
    /// controlled by its active worker; `controllerchange`
    /// fires on those whose controller actually changed.
    /// Returns false when the scope has no active worker.
    pub fn claim(&self, scope: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        Self::ensure_loaded(&mut inner);
        let has_active = inner
            .registrations
            .get(scope)
            .is_some_and(|r| r.active_source.is_some());
        if !has_active {
            return false;
        }
        let mut changed = Vec::new();
        for client in inner.clients.values_mut() {
            if url_under_scope(&client.url, scope)
                && client.controller_scope.as_deref() != Some(scope)
            {
                client.controller_scope = Some(scope.to_string());
                changed.push(client.event_tx.clone());
            }
        }
        drop(inner);
        for tx in changed {
            let _ = tx.send(SwClientEvent::ControllerChange);
        }
        true
    }

    /// Clients under `scope` (plus same-origin uncontrolled
    /// ones when `include_uncontrolled`), for
    /// `clients.matchAll()`. Ids are the tab ids as strings.
    pub fn match_clients(&self, scope: &str, include_uncontrolled: bool) -> Vec<(String, String)> {
        let inner = self.inner.lock().unwrap();
        let scope_origin = Origin::from_url(scope);
        let mut clients: Vec<(u64, String)> = inner
            .clients
            .iter()
            .filter(|(_, client)| {
                url_under_scope(&client.url, scope)
                    || (include_uncontrolled
                        && Origin::from_url(&client.url).is_same_origin(&scope_origin))
            })
            .map(|(id, client)| (*id, client.url.clone()))
            .collect();
        // Deterministic order (the map is unordered): by
        // client id, the tab creation order the ids encode.
        clients.sort_by_key(|(id, _)| *id);
        clients
            .into_iter()
            .map(|(id, url)| (id.to_string(), url))
            .collect()
    }

    /// `client.postMessage(data)` from a worker.
    pub fn post_to_client(&self, client_id: &str, scope: &str, data: CloneValue) {
        let inner = self.inner.lock().unwrap();
        if let Ok(id) = client_id.parse::<u64>()
            && let Some(client) = inner.clients.get(&id)
        {
            let _ = client.event_tx.send(SwClientEvent::Message {
                data,
                scope: scope.to_string(),
            });
        }
    }

    // ------------------------------------------------- registration

    /// `navigator.serviceWorker.register()` — blocking; run on
    /// a helper thread. Fetches the script through the bypass
    /// backend, validates scope (default: script directory;
    /// broader needs `Service-Worker-Allowed`), installs a new
    /// version when the bytes differ, activates it when there
    /// is no active worker, it called `skipWaiting`, or no
    /// client is controlled by the old one.
    pub fn register(
        self: &Arc<Self>,
        fetch_backend: &Arc<dyn FetchBackend>,
        script_url: &str,
        scope_opt: Option<&str>,
    ) -> Result<RegistrationInfo, SwError> {
        let fetched = fetch_script(fetch_backend, script_url)?;
        let max_scope = max_scope_for(script_url, &fetched.headers);
        let scope = match scope_opt {
            Some(scope) => scope.to_string(),
            None => default_scope(script_url),
        };
        if !Origin::from_url(&scope).is_same_origin(&Origin::from_url(script_url)) {
            return Err(SwError::new(
                "SecurityError",
                "service worker scope is not same-origin with the script",
            ));
        }
        if !url_under_scope(&scope, &max_scope) {
            return Err(SwError::new(
                "SecurityError",
                format!(
                    "scope {scope} is broader than the maximum scope {max_scope} \
                     allowed for the script (Service-Worker-Allowed can widen it)"
                ),
            ));
        }
        self.install_version(fetch_backend, &scope, script_url, fetched.source, true)
    }

    /// `registration.update()` / navigation update check —
    /// blocking; run on a helper thread. Byte-compare: an
    /// unchanged script installs nothing.
    pub fn update(
        self: &Arc<Self>,
        scope: &str,
        fetch_backend: Option<&Arc<dyn FetchBackend>>,
    ) -> Result<RegistrationInfo, SwError> {
        let (script_url, backend) = {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            let reg = inner.registrations.get(scope).ok_or_else(|| {
                SwError::new("InvalidStateError", "registration no longer exists")
            })?;
            let backend = fetch_backend
                .cloned()
                .or_else(|| reg.fetch_backend.clone())
                .or_else(|| inner.fetch_backend.clone())
                .ok_or_else(|| SwError::new("TypeError", "no fetch backend for update check"))?;
            (reg.script_url.clone(), backend)
        };
        let fetched = fetch_script(&backend, &script_url)?;
        self.install_version(&backend, scope, &script_url, fetched.source, false)
    }

    /// Shared register/update tail: install `source` as the
    /// registration's next version unless it is byte-identical
    /// to the active or waiting one.
    fn install_version(
        self: &Arc<Self>,
        fetch_backend: &Arc<dyn FetchBackend>,
        scope: &str,
        script_url: &str,
        source: String,
        is_register: bool,
    ) -> Result<RegistrationInfo, SwError> {
        // Fast path: identical bytes already active/waiting.
        {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            if let Some(reg) = inner.registrations.get_mut(scope) {
                reg.fetch_backend = Some(Arc::clone(fetch_backend));
                if reg.script_url == script_url
                    && (reg.active_source.as_deref() == Some(source.as_str())
                        || reg.waiting_source.as_deref() == Some(source.as_str()))
                {
                    return Ok(reg.info());
                }
            }
        }
        // Spawn + install the new worker (outside the lock:
        // install may fetch/cache for a while).
        let handle = SwWorkerHandle::spawn(
            Arc::clone(self),
            scope.to_string(),
            script_url.to_string(),
            source.clone(),
            Some(Arc::clone(fetch_backend)),
            self.worker_engine(),
        );
        {
            let mut inner = self.inner.lock().unwrap();
            let reg = inner
                .registrations
                .entry(scope.to_string())
                .or_insert_with(|| Registration {
                    scope: scope.to_string(),
                    script_url: script_url.to_string(),
                    active_source: None,
                    waiting_source: None,
                    active: None,
                    waiting: None,
                    installing: None,
                    fetch_backend: Some(Arc::clone(fetch_backend)),
                    update_in_flight: false,
                });
            reg.script_url = script_url.to_string();
            reg.installing = Some(Arc::clone(&handle));
        }
        self.notify_state_id(scope, handle.id, script_url, WorkerState::Installing);
        if !is_register {
            self.notify_update_found(scope);
        }
        let skip_waiting = match handle.install() {
            Ok(skip) => skip,
            Err(message) => {
                handle.terminate();
                let mut inner = self.inner.lock().unwrap();
                if let Some(reg) = inner.registrations.get_mut(scope) {
                    reg.installing = None;
                    // A first registration whose install fails
                    // leaves no registration behind.
                    if reg.active_source.is_none() && reg.waiting_source.is_none() {
                        inner.registrations.remove(scope);
                    }
                }
                Self::persist(&inner);
                drop(inner);
                self.notify_state_id(scope, handle.id, script_url, WorkerState::Redundant);
                return Err(SwError::new(
                    "TypeError",
                    format!("service worker install failed: {message}"),
                ));
            }
        };
        // Installed: decide waiting vs activate.
        let activate_now = {
            let mut inner = self.inner.lock().unwrap();
            let controlled_clients = inner
                .clients
                .values()
                .any(|c| c.controller_scope.as_deref() == Some(scope));
            let reg = inner
                .registrations
                .get_mut(scope)
                .expect("registration exists during install");
            reg.installing = None;
            let no_active = reg.active_source.is_none();
            if no_active || skip_waiting || !controlled_clients {
                true
            } else {
                // Replace any older waiting worker.
                if let Some(old) = reg.waiting.take() {
                    old.terminate();
                }
                *handle.state.lock().unwrap() = WorkerState::Installed;
                reg.waiting = Some(Arc::clone(&handle));
                reg.waiting_source = Some(source.clone());
                Self::persist(&inner);
                false
            }
        };
        if activate_now {
            self.activate(scope, handle, source)?;
        } else {
            self.notify_state_id(scope, handle.id, script_url, WorkerState::Installed);
            if is_register {
                self.notify_update_found(scope);
            }
        }
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .registrations
            .get(scope)
            .map(|r| r.info())
            .unwrap_or(RegistrationInfo {
                scope: scope.to_string(),
                installing: None,
                waiting: None,
                active: None,
            }))
    }

    /// Activate `handle` as the registration's active worker:
    /// swap it in (state `activating`), fire `activate`, mark
    /// `activated`, retire the old worker, persist, and notify
    /// clients (statechange, ready, controllerchange for
    /// clients the old version controlled).
    fn activate(
        self: &Arc<Self>,
        scope: &str,
        handle: Arc<SwWorkerHandle>,
        source: String,
    ) -> Result<(), SwError> {
        let (old_active, script_url) = {
            let mut inner = self.inner.lock().unwrap();
            let reg = inner
                .registrations
                .get_mut(scope)
                .ok_or_else(|| SwError::new("InvalidStateError", "registration gone"))?;
            *handle.state.lock().unwrap() = WorkerState::Activating;
            let old = reg.active.replace(Arc::clone(&handle));
            reg.active_source = Some(source);
            if reg
                .waiting
                .as_ref()
                .is_some_and(|w| Arc::ptr_eq(w, &handle))
            {
                reg.waiting = None;
                reg.waiting_source = None;
            }
            let script_url = reg.script_url.clone();
            Self::persist(&inner);
            (old, script_url)
        };
        // Clients already controlled by this scope get one
        // controllerchange for the new version; clients the
        // activate handler claims get theirs from claim().
        let previously_controlled: Vec<mpsc::Sender<SwClientEvent>> = {
            let inner = self.inner.lock().unwrap();
            inner
                .clients
                .values()
                .filter(|c| c.controller_scope.as_deref() == Some(scope))
                .map(|c| c.event_tx.clone())
                .collect()
        };
        self.notify_state_id(scope, handle.id, &script_url, WorkerState::Activating);
        if let Err(message) = handle.activate() {
            // Activation failure: the worker stays active in
            // browsers only if activate resolves; on rejection
            // it becomes redundant and the old worker (if any)
            // keeps control. Restore the old state.
            handle.terminate();
            let mut inner = self.inner.lock().unwrap();
            if let Some(reg) = inner.registrations.get_mut(scope) {
                reg.active = old_active;
                if reg.active.is_none() {
                    reg.active_source = None;
                }
            }
            Self::persist(&inner);
            drop(inner);
            self.notify_state_id(scope, handle.id, &script_url, WorkerState::Redundant);
            return Err(SwError::new(
                "TypeError",
                format!("service worker activation failed: {message}"),
            ));
        }
        *handle.state.lock().unwrap() = WorkerState::Activated;
        if let Some(old) = old_active {
            *old.state.lock().unwrap() = WorkerState::Redundant;
            old.terminate();
        }
        self.notify_state_id(scope, handle.id, &script_url, WorkerState::Activated);
        self.notify_ready(scope);
        for tx in previously_controlled {
            let _ = tx.send(SwClientEvent::ControllerChange);
        }
        Ok(())
    }

    /// `skipWaiting()` called after install (waiting worker):
    /// activate it now, on a helper thread (the caller is the
    /// waiting worker's own thread).
    pub fn skip_waiting(self: &Arc<Self>, scope: &str) {
        let waiting = {
            let inner = self.inner.lock().unwrap();
            inner
                .registrations
                .get(scope)
                .and_then(|r| r.waiting.clone().map(|h| (h, r.waiting_source.clone())))
        };
        if let Some((handle, Some(source))) = waiting {
            let manager = Arc::clone(self);
            let scope = scope.to_string();
            std::thread::Builder::new()
                .name("pluto-sw-activate".to_string())
                .spawn(move || {
                    let _ = manager.activate(&scope, handle, source);
                })
                .ok();
        }
    }

    /// `registration.unregister()`: remove the registration,
    /// terminate its workers, clear controllers (with
    /// `controllerchange`). Returns whether one existed.
    pub fn unregister(&self, scope: &str) -> bool {
        let (removed, clients) = {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            let removed = inner.registrations.remove(scope);
            let mut clients = Vec::new();
            if removed.is_some() {
                for client in inner.clients.values_mut() {
                    if client.controller_scope.as_deref() == Some(scope) {
                        client.controller_scope = None;
                        clients.push(client.event_tx.clone());
                    }
                }
                Self::persist(&inner);
            }
            (removed, clients)
        };
        match removed {
            Some(reg) => {
                for handle in [reg.active, reg.waiting, reg.installing]
                    .into_iter()
                    .flatten()
                {
                    *handle.state.lock().unwrap() = WorkerState::Redundant;
                    handle.terminate();
                }
                for tx in clients {
                    let _ = tx.send(SwClientEvent::ControllerChange);
                }
                true
            }
            None => false,
        }
    }

    /// The registration whose scope matches `url` (longest
    /// scope), for `getRegistration()`.
    pub fn registration_for_url(&self, url: &str) -> Option<RegistrationInfo> {
        let mut inner = self.inner.lock().unwrap();
        Self::ensure_loaded(&mut inner);
        let scope = matching_scope(&inner, url)?;
        inner.registrations.get(&scope).map(|r| r.info())
    }

    pub fn all_registrations(&self) -> Vec<RegistrationInfo> {
        let mut inner = self.inner.lock().unwrap();
        Self::ensure_loaded(&mut inner);
        // Deterministic order (the map is unordered): by
        // scope. Registration order is not tracked.
        let mut infos: Vec<RegistrationInfo> =
            inner.registrations.values().map(|r| r.info()).collect();
        infos.sort_by(|a, b| a.scope.cmp(&b.scope));
        infos
    }

    /// `navigator.serviceWorker.ready`: the active registration
    /// for `url`, if one is already active.
    pub fn ready_registration(&self, url: &str) -> Option<RegistrationInfo> {
        let info = self.registration_for_url(url)?;
        info.active.as_ref()?;
        Some(info)
    }

    /// Post a message to a registration's worker
    /// (`registration.active.postMessage(data)` page-side;
    /// `state` picks waiting vs active so a waiting worker can
    /// be told to `skipWaiting()`).
    pub fn post_to_worker(
        self: &Arc<Self>,
        scope: &str,
        state: &str,
        tab_id: Option<u64>,
        data: CloneValue,
    ) {
        let handle = {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            if state == "installed" || state == "installing" {
                inner
                    .registrations
                    .get(scope)
                    .and_then(|reg| reg.waiting.clone().or_else(|| reg.installing.clone()))
            } else {
                match inner.registrations.get(scope) {
                    Some(reg) if reg.active_source.is_some() => {
                        self.ensure_active_handle(&mut inner, scope)
                    }
                    _ => None,
                }
            }
        };
        if let Some(handle) = handle {
            handle.post_message(tab_id, data);
        }
    }

    // --------------------------------------------------- interception

    /// Ask whether `request` is intercepted by an active
    /// service worker. Returns true when the fetch event was
    /// dispatched; `reply` is then called exactly once with
    /// the outcome (possibly from the worker thread). False
    /// means: go to the network as usual.
    pub fn intercept(
        self: &Arc<Self>,
        request: &ResourceRequest,
        reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
    ) -> bool {
        if request.tab_id == SW_BYPASS_TAB_ID {
            return false;
        }
        if !request.url.starts_with("http://") && !request.url.starts_with("https://") {
            return false;
        }
        if matches!(request.destination, Destination::WebSocket) {
            return false;
        }
        let handle = {
            let mut inner = self.inner.lock().unwrap();
            Self::ensure_loaded(&mut inner);
            let scope = if matches!(request.destination, Destination::Document) {
                // Navigation: controlled by the active
                // registration matching the target URL.
                match matching_scope(&inner, &request.url) {
                    Some(scope) => scope,
                    None => return false,
                }
            } else {
                // Subresource / fetch(): only when the client
                // is controlled.
                match inner
                    .clients
                    .get(&request.tab_id)
                    .and_then(|c| c.controller_scope.clone())
                {
                    Some(scope) => scope,
                    None => return false,
                }
            };
            let has_active = inner
                .registrations
                .get(&scope)
                .is_some_and(|r| r.active_source.is_some());
            if !has_active {
                return false;
            }
            match self.ensure_active_handle(&mut inner, &scope) {
                Some(handle) => handle,
                None => return false,
            }
        };
        handle.dispatch_fetch(request, reply)
    }

    /// The live active worker handle for `scope`, respawning
    /// the realm from the persisted source when needed
    /// (restart / new renderer process). Caller holds the lock;
    /// spawning is thread creation only, the script runs on the
    /// new thread.
    fn ensure_active_handle(
        self: &Arc<Self>,
        inner: &mut ManagerInner,
        scope: &str,
    ) -> Option<Arc<SwWorkerHandle>> {
        let reg = inner.registrations.get_mut(scope)?;
        if let Some(handle) = &reg.active
            && handle.is_alive()
        {
            return Some(Arc::clone(handle));
        }
        let source = reg.active_source.clone()?;
        let backend = reg
            .fetch_backend
            .clone()
            .or_else(|| inner.fetch_backend.clone());
        // Caller holds the manager lock: pass the engine
        // from `inner` — spawn must not re-lock it.
        let engine = inner.worker_engine;
        let handle = SwWorkerHandle::spawn(
            Arc::clone(self),
            scope.to_string(),
            reg.script_url.clone(),
            source,
            backend,
            engine,
        );
        *handle.state.lock().unwrap() = WorkerState::Activated;
        reg.active = Some(Arc::clone(&handle));
        Some(handle)
    }

    // ----------------------------------------------------- notify

    fn client_txs_under(&self, scope: &str) -> Vec<mpsc::Sender<SwClientEvent>> {
        let inner = self.inner.lock().unwrap();
        inner
            .clients
            .values()
            .filter(|c| url_under_scope(&c.url, scope))
            .map(|c| c.event_tx.clone())
            .collect()
    }

    fn notify_state_id(&self, scope: &str, worker_id: u64, script_url: &str, state: WorkerState) {
        for tx in self.client_txs_under(scope) {
            let _ = tx.send(SwClientEvent::StateChange {
                scope: scope.to_string(),
                worker_id,
                script_url: script_url.to_string(),
                state,
            });
        }
    }

    fn notify_update_found(&self, scope: &str) {
        for tx in self.client_txs_under(scope) {
            let _ = tx.send(SwClientEvent::UpdateFound {
                scope: scope.to_string(),
            });
        }
    }

    fn notify_ready(&self, scope: &str) {
        for tx in self.client_txs_under(scope) {
            let _ = tx.send(SwClientEvent::Ready {
                scope: scope.to_string(),
            });
        }
    }
}

/// The longest registration scope `url` falls under, if any.
fn matching_scope(inner: &ManagerInner, url: &str) -> Option<String> {
    inner
        .registrations
        .keys()
        .filter(|scope| url_under_scope(url, scope))
        .max_by_key(|scope| scope.len())
        .cloned()
}

/// True when `url` is same-origin with `scope` and its path
/// starts with the scope's path (scope matching per spec:
/// path prefix, no segment-boundary requirement).
pub fn url_under_scope(url: &str, scope: &str) -> bool {
    if !Origin::from_url(url).is_same_origin(&Origin::from_url(scope)) {
        return false;
    }
    let (Ok(url), Ok(scope)) = (url::Url::parse(url), url::Url::parse(scope)) else {
        return false;
    };
    url.path().starts_with(scope.path())
}

/// The default scope: the script's directory.
fn default_scope(script_url: &str) -> String {
    match url::Url::parse(script_url) {
        Ok(mut url) => {
            let path = url.path().to_string();
            let dir = match path.rfind('/') {
                Some(i) => &path[..=i],
                None => "/",
            };
            url.set_path(dir);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        Err(_) => script_url.to_string(),
    }
}

/// The maximum scope for a script: its directory, widened by
/// a `Service-Worker-Allowed` response header (resolved
/// against the script URL, same-origin only).
fn max_scope_for(script_url: &str, headers: &[(String, String)]) -> String {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("service-worker-allowed")
            && let Ok(base) = url::Url::parse(script_url)
            && let Ok(allowed) = base.join(value.trim())
            && Origin::from_url(allowed.as_str()).is_same_origin(&Origin::from_url(script_url))
        {
            return allowed.to_string();
        }
    }
    default_scope(script_url)
}

struct FetchedScript {
    source: String,
    headers: Vec<(String, String)>,
}

/// Fetch a service worker script through the bypass backend
/// (blocking; helper-thread callers only).
fn fetch_script(
    backend: &Arc<dyn FetchBackend>,
    script_url: &str,
) -> Result<FetchedScript, SwError> {
    let terminate = AtomicBool::new(false);
    // Worker-id namespace 0x5eed: distinct from dedicated
    // workers' ids in the backend token map; the sequence is
    // a process counter so concurrent script fetches never
    // collide in the backend token map.
    static SCRIPT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let (status, _, headers, body) = fetch_blocking_with_headers(
        backend,
        0x5eed,
        seq,
        script_url,
        RequestMode::SameOrigin,
        &terminate,
        vec![
            ("cache-control".to_string(), "no-cache".to_string()),
            ("service-worker".to_string(), "script".to_string()),
        ],
    )
    .map_err(|e| {
        SwError::new(
            "TypeError",
            format!("service worker script failed to load: {e}"),
        )
    })?;
    if !(200..300).contains(&status) {
        return Err(SwError::new(
            "TypeError",
            format!("service worker script failed to load: HTTP {status}"),
        ));
    }
    // Spec: the script must be served with a JavaScript MIME
    // type. A missing header is tolerated (some test servers
    // omit it); a wrong one rejects.
    if let Some((_, content_type)) = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !mime.is_empty() && !mime.contains("javascript") && !mime.contains("ecmascript") {
            return Err(SwError::new(
                "TypeError",
                format!("service worker script has an unsupported MIME type: {mime}"),
            ));
        }
    }
    Ok(FetchedScript {
        source: String::from_utf8_lossy(&body).into_owned(),
        headers,
    })
}

// ---------------------------------------------------------- worker side

/// One command to a service worker thread.
enum SwCommand {
    Install {
        reply: mpsc::Sender<Result<bool, String>>,
    },
    Activate {
        reply: mpsc::Sender<Result<(), String>>,
    },
    Fetch {
        request: Box<ResourceRequest>,
        client_id: String,
        reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
    },
    Message {
        client_id: Option<String>,
        data: CloneValue,
    },
    Terminate,
}

/// Manager-side handle for one service worker version.
/// The backend is the QuickJS worker thread (default) or
/// a tok-js child process; a tok parse gap before
/// execution swaps the backend to QuickJS in place
/// (logged deopt), so manager logic above the handle
/// never sees the engine.
#[cfg_attr(not(feature = "tok-js"), allow(dead_code))]
pub struct SwWorkerHandle {
    pub id: u64,
    backend: Mutex<SwHandleBackend>,
    /// Spawn context retained for the tok->QuickJS deopt
    /// swap and respawn.
    manager: Arc<SwManager>,
    source: String,
    fetch_backend: Option<Arc<dyn FetchBackend>>,
    pub scope: String,
    pub script_url: String,
    pub state: Mutex<WorkerState>,
}

enum SwHandleBackend {
    Quick {
        tx: mpsc::Sender<SwCommand>,
        terminate: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
    },
    #[cfg(feature = "tok-js")]
    Tok(Arc<crate::tok_worker::TokSwWorker>),
}

impl SwWorkerHandle {
    fn spawn(
        manager: Arc<SwManager>,
        scope: String,
        script_url: String,
        source: String,
        fetch_backend: Option<Arc<dyn FetchBackend>>,
        engine: SwWorkerEngine,
    ) -> Arc<Self> {
        static NEXT_WORKER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let backend = Self::spawn_backend(
            &manager,
            &scope,
            &script_url,
            &source,
            &fetch_backend,
            engine,
        );
        Arc::new(Self {
            id: NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed),
            backend: Mutex::new(backend),
            manager,
            source,
            fetch_backend,
            scope,
            script_url,
            state: Mutex::new(WorkerState::Installing),
        })
    }

    fn spawn_backend(
        manager: &Arc<SwManager>,
        scope: &str,
        script_url: &str,
        source: &str,
        fetch_backend: &Option<Arc<dyn FetchBackend>>,
        engine: SwWorkerEngine,
    ) -> SwHandleBackend {
        #[cfg(feature = "tok-js")]
        if engine == SwWorkerEngine::Tok {
            match crate::tok_worker::TokSwWorker::spawn(
                Arc::clone(manager),
                scope.to_string(),
                script_url.to_string(),
                source.to_string(),
                fetch_backend.clone(),
            ) {
                Ok(worker) => return SwHandleBackend::Tok(worker),
                Err(message) => {
                    tracing::warn!(
                        target: "pluto_sw",
                        "tok service worker spawn failed for {script_url}: {message}; \
                         deopting to QuickJS worker thread"
                    );
                    eprintln!(
                        "[pluto] tok-js service worker spawn failed for {script_url}: \
                         {message}; deopting to QuickJS"
                    );
                }
            }
        }
        #[cfg(not(feature = "tok-js"))]
        if engine == SwWorkerEngine::Tok {
            tracing::warn!(
                target: "pluto_sw",
                "tok service worker engine selected without the tok-js feature; \
                 using QuickJS worker thread"
            );
        }
        Self::spawn_quick(manager, scope, script_url, source, fetch_backend)
    }

    fn spawn_quick(
        manager: &Arc<SwManager>,
        scope: &str,
        script_url: &str,
        source: &str,
        fetch_backend: &Option<Arc<dyn FetchBackend>>,
    ) -> SwHandleBackend {
        let (tx, rx) = mpsc::channel::<SwCommand>();
        let terminate = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let start = SwStart {
            manager: Arc::clone(manager),
            scope: scope.to_string(),
            script_url: script_url.to_string(),
            source: source.to_string(),
            fetch_backend: fetch_backend.clone(),
            terminate: Arc::clone(&terminate),
            alive: Arc::clone(&alive),
        };
        let spawn = std::thread::Builder::new()
            .name("pluto-service-worker".to_string())
            .spawn(move || sw_main(start, rx));
        if spawn.is_err() {
            alive.store(false, Ordering::SeqCst);
        }
        SwHandleBackend::Quick {
            tx,
            terminate,
            alive,
        }
    }

    /// Swap a tok backend that parse-deopted to QuickJS
    /// (script never executed in the child). Returns the
    /// live backend kind after any swap.
    #[cfg(feature = "tok-js")]
    fn deopt_to_quick(&self, reason: &str) {
        tracing::warn!(
            target: "pluto_sw",
            "tok service worker {} parse deopt: {reason}; \
             re-running on QuickJS worker thread",
            self.script_url
        );
        eprintln!(
            "[pluto] tok-js service worker {} parse deopt: {reason}; \
             re-running on QuickJS",
            self.script_url
        );
        let quick = Self::spawn_quick(
            &self.manager,
            &self.scope,
            &self.script_url,
            &self.source,
            &self.fetch_backend,
        );
        let old = std::mem::replace(&mut *self.backend.lock().unwrap(), quick);
        if let SwHandleBackend::Tok(worker) = old {
            worker.terminate();
        }
    }

    pub fn is_alive(&self) -> bool {
        match &*self.backend.lock().unwrap() {
            SwHandleBackend::Quick { alive, .. } => alive.load(Ordering::SeqCst),
            #[cfg(feature = "tok-js")]
            SwHandleBackend::Tok(worker) => worker.is_alive(),
        }
    }

    pub fn terminate(&self) {
        match &*self.backend.lock().unwrap() {
            SwHandleBackend::Quick { tx, terminate, .. } => {
                terminate.store(true, Ordering::SeqCst);
                let _ = tx.send(SwCommand::Terminate);
            }
            #[cfg(feature = "tok-js")]
            SwHandleBackend::Tok(worker) => worker.terminate(),
        }
    }

    /// Fire `install`, wait for `waitUntil` to settle.
    /// Returns whether the worker called `skipWaiting()`.
    fn install(&self) -> Result<bool, String> {
        #[cfg(feature = "tok-js")]
        {
            let tok = match &*self.backend.lock().unwrap() {
                SwHandleBackend::Tok(worker) => Some(Arc::clone(worker)),
                _ => None,
            };
            if let Some(worker) = tok {
                return match worker.install() {
                    Ok(skip) => Ok(skip),
                    Err(crate::tok_worker::TokSwFailure::ParseDeopt(reason)) => {
                        self.deopt_to_quick(&reason);
                        self.install()
                    }
                    Err(crate::tok_worker::TokSwFailure::Failed(message)) => Err(message),
                };
            }
        }
        let (tx, rx) = {
            let backend = self.backend.lock().unwrap();
            match &*backend {
                SwHandleBackend::Quick { tx, .. } => {
                    let (reply_tx, reply_rx) = mpsc::channel();
                    tx.send(SwCommand::Install { reply: reply_tx })
                        .map_err(|_| "service worker thread is gone".to_string())?;
                    ((), reply_rx)
                }
                #[cfg(feature = "tok-js")]
                SwHandleBackend::Tok(_) => unreachable!("tok handled above"),
            }
        };
        let _ = tx;
        rx.recv_timeout(LIFECYCLE_TIMEOUT + Duration::from_secs(5))
            .map_err(|_| "service worker install timed out".to_string())?
    }

    /// Fire `activate`, wait for `waitUntil` to settle.
    fn activate(&self) -> Result<(), String> {
        #[cfg(feature = "tok-js")]
        {
            let tok = match &*self.backend.lock().unwrap() {
                SwHandleBackend::Tok(worker) => Some(Arc::clone(worker)),
                _ => None,
            };
            if let Some(worker) = tok {
                return match worker.activate() {
                    Ok(()) => Ok(()),
                    Err(crate::tok_worker::TokSwFailure::ParseDeopt(reason)) => {
                        self.deopt_to_quick(&reason);
                        self.activate()
                    }
                    Err(crate::tok_worker::TokSwFailure::Failed(message)) => Err(message),
                };
            }
        }
        let rx = {
            let backend = self.backend.lock().unwrap();
            match &*backend {
                SwHandleBackend::Quick { tx, .. } => {
                    let (reply_tx, reply_rx) = mpsc::channel();
                    tx.send(SwCommand::Activate { reply: reply_tx })
                        .map_err(|_| "service worker thread is gone".to_string())?;
                    reply_rx
                }
                #[cfg(feature = "tok-js")]
                SwHandleBackend::Tok(_) => unreachable!("tok handled above"),
            }
        };
        rx.recv_timeout(LIFECYCLE_TIMEOUT + Duration::from_secs(5))
            .map_err(|_| "service worker activation timed out".to_string())?
    }

    fn dispatch_fetch(
        self: &Arc<Self>,
        request: &ResourceRequest,
        reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
    ) -> bool {
        if !self.is_alive() {
            return false;
        }
        #[cfg(feature = "tok-js")]
        {
            let tok = match &*self.backend.lock().unwrap() {
                SwHandleBackend::Tok(worker) => Some(Arc::clone(worker)),
                _ => None,
            };
            if let Some(worker) = tok {
                match worker.ready_outcome() {
                    Some(crate::tok_worker::ReadyOutcome::Ready) => {
                        return worker.dispatch_fetch(request, reply);
                    }
                    Some(crate::tok_worker::ReadyOutcome::ParseError(reason)) => {
                        self.deopt_to_quick(&reason);
                    }
                    Some(crate::tok_worker::ReadyOutcome::Exited(_)) => {
                        return false;
                    }
                    None => {
                        // Respawn still starting: queue behind
                        // the startup verdict so a parse gap
                        // deopts instead of erroring the fetch.
                        let handle = Arc::clone(self);
                        let request = request.clone();
                        std::thread::Builder::new()
                            .name("pluto-tok-sw-fetch-queue".to_string())
                            .spawn(move || {
                                // Exactly-once reply cell:
                                // dispatch_fetch consumes its
                                // reply even when it returns
                                // false (not dispatched).
                                let cell = Arc::new(Mutex::new(Some(reply)));
                                let settle = {
                                    let cell = Arc::clone(&cell);
                                    move |outcome: SwFetchOutcome| {
                                        if let Some(reply) = cell.lock().unwrap().take() {
                                            reply(outcome);
                                        }
                                    }
                                };
                                match worker.wait_ready(Duration::from_secs(15)) {
                                    crate::tok_worker::ReadyOutcome::Ready => {
                                        if !worker
                                            .dispatch_fetch(&request, Box::new(settle.clone()))
                                        {
                                            settle(SwFetchOutcome::Error(
                                                "service worker unavailable".to_string(),
                                            ));
                                        }
                                    }
                                    crate::tok_worker::ReadyOutcome::ParseError(reason) => {
                                        handle.deopt_to_quick(&reason);
                                        if !handle
                                            .dispatch_fetch(&request, Box::new(settle.clone()))
                                        {
                                            settle(SwFetchOutcome::Error(
                                                "service worker unavailable".to_string(),
                                            ));
                                        }
                                    }
                                    crate::tok_worker::ReadyOutcome::Exited(message) => {
                                        settle(SwFetchOutcome::Error(message));
                                    }
                                }
                            })
                            .ok();
                        return true;
                    }
                }
            }
        }
        let client_id = request.tab_id.to_string();
        let backend = self.backend.lock().unwrap();
        match &*backend {
            SwHandleBackend::Quick { tx, .. } => tx
                .send(SwCommand::Fetch {
                    request: Box::new(request.clone()),
                    client_id,
                    reply,
                })
                .is_ok(),
            #[cfg(feature = "tok-js")]
            SwHandleBackend::Tok(_) => false,
        }
    }

    fn post_message(self: &Arc<Self>, tab_id: Option<u64>, data: CloneValue) {
        #[cfg(feature = "tok-js")]
        {
            let tok = match &*self.backend.lock().unwrap() {
                SwHandleBackend::Tok(worker) => Some(Arc::clone(worker)),
                _ => None,
            };
            if let Some(worker) = tok {
                match worker.ready_outcome() {
                    Some(crate::tok_worker::ReadyOutcome::Ready) => {
                        worker.post_message(tab_id, data);
                        return;
                    }
                    Some(crate::tok_worker::ReadyOutcome::ParseError(reason)) => {
                        self.deopt_to_quick(&reason);
                    }
                    Some(crate::tok_worker::ReadyOutcome::Exited(_)) => return,
                    None => {
                        let handle = Arc::clone(self);
                        std::thread::Builder::new()
                            .name("pluto-tok-sw-message-queue".to_string())
                            .spawn(move || match worker.wait_ready(Duration::from_secs(15)) {
                                crate::tok_worker::ReadyOutcome::Ready => {
                                    worker.post_message(tab_id, data);
                                }
                                crate::tok_worker::ReadyOutcome::ParseError(reason) => {
                                    handle.deopt_to_quick(&reason);
                                    handle.post_message(tab_id, data);
                                }
                                crate::tok_worker::ReadyOutcome::Exited(_) => {}
                            })
                            .ok();
                        return;
                    }
                }
            }
        }
        let backend = self.backend.lock().unwrap();
        #[allow(irrefutable_let_patterns)]
        if let SwHandleBackend::Quick { tx, .. } = &*backend {
            let _ = tx.send(SwCommand::Message {
                client_id: tab_id.map(|id| id.to_string()),
                data,
            });
        }
    }
}

/// What the worker thread needs to start. Plain Rust data.
struct SwStart {
    manager: Arc<SwManager>,
    scope: String,
    script_url: String,
    source: String,
    fetch_backend: Option<Arc<dyn FetchBackend>>,
    terminate: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

/// Per-worker loop state shared with host-function closures
/// (single thread — `Rc` is fine).
struct SwLoop {
    timers: Vec<SwTimer>,
    next_timer_id: u64,
    pending_fetches: std::collections::HashSet<u64>,
    next_fetch_seq: u64,
    started: Instant,
    /// `skipWaiting()` was called in this realm.
    skip_waiting: Cell<bool>,
}

struct SwTimer {
    id: u64,
    deadline: Instant,
    interval: Option<Duration>,
}

/// A lifecycle/fetch operation waiting on a JS promise slot.
enum PendingOp {
    Install {
        slot: u64,
        deadline: Instant,
        reply: mpsc::Sender<Result<bool, String>>,
    },
    Activate {
        slot: u64,
        deadline: Instant,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Fetch {
        slot: u64,
        deadline: Instant,
        reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
    },
}

/// The worker thread body: build the realm +
/// `ServiceWorkerGlobalScope`, evaluate the script, then run
/// the event loop until terminated.
fn sw_main(start: SwStart, cmd_rx: mpsc::Receiver<SwCommand>) {
    struct AliveGuard(Arc<AtomicBool>);
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _alive = AliveGuard(Arc::clone(&start.alive));

    let (rejection_tx, rejection_rx) = mpsc::channel::<String>();
    let config = RealmConfig {
        rejection_sink: Some(rejection_tx),
        interrupt_flag: Some(Arc::clone(&start.terminate)),
        ..RealmConfig::default()
    };
    let mut realm = match TabRealm::new(&config) {
        Ok(realm) => realm,
        Err(e) => {
            tracing::warn!(target: "pluto_sw", "realm failed to start: {e}");
            return;
        }
    };
    let loop_state = Rc::new(RefCell::new(SwLoop {
        timers: Vec::new(),
        next_timer_id: 1,
        pending_fetches: std::collections::HashSet::new(),
        next_fetch_seq: 1,
        started: Instant::now(),
        skip_waiting: Cell::new(false),
    }));
    let bindings = Rc::new(RefCell::new(BindingState::new()));
    let (fetch_tx, fetch_rx) = mpsc::channel::<FetchCompletion>();
    let (op_tx, op_rx) = mpsc::channel::<(u64, bool, String)>();
    if let Err(e) = install_sw_globals(
        &mut realm,
        &start,
        &loop_state,
        &bindings,
        &fetch_tx,
        &op_tx,
    ) {
        tracing::warn!(target: "pluto_sw", "globals failed to install: {e}");
        return;
    }
    // Evaluate the script. A top-level throw is recorded; the
    // install event will still fire (handlers registered
    // before the throw exist), matching how a dedicated worker
    // reports but stays alive. If nothing registered, install
    // resolves trivially — a script that throws at top level
    // with no install handler still activates in browsers only
    // if evaluation succeeded; here the throw is logged and
    // the worker activates empty. Named limit.
    if let Err(e) = realm.eval(EvalKind::Classic, &start.source, &start.script_url)
        && !start.terminate.load(Ordering::SeqCst)
    {
        tracing::warn!(
            target: "pluto_sw",
            "service worker {} top-level error: {}",
            start.script_url,
            error_text(&e)
        );
    }
    let _ = realm.drain_jobs();

    let mut queued: VecDeque<SwCommand> = VecDeque::new();
    let mut pending: Option<PendingOp> = None;
    loop {
        if start.terminate.load(Ordering::SeqCst) {
            return;
        }
        // Commands: drain everything waiting.
        loop {
            match cmd_rx.try_recv() {
                Ok(SwCommand::Terminate) => return,
                Ok(cmd) => queued.push_back(cmd),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        // Start the next queued operation when idle. Message
        // events dispatch immediately (they never block).
        if pending.is_none() {
            while let Some(cmd) = queued.pop_front() {
                match cmd {
                    SwCommand::Install { reply } => {
                        pending = Some(begin_lifecycle(
                            &mut realm,
                            &loop_state,
                            "install",
                            PendingKind::Install(reply),
                        ));
                        break;
                    }
                    SwCommand::Activate { reply } => {
                        pending = Some(begin_lifecycle(
                            &mut realm,
                            &loop_state,
                            "activate",
                            PendingKind::Activate(reply),
                        ));
                        break;
                    }
                    SwCommand::Fetch {
                        request,
                        client_id,
                        reply,
                    } => match begin_fetch(&mut realm, &request, &client_id, reply) {
                        BeginFetch::Pending(op) => {
                            pending = Some(op);
                            break;
                        }
                        BeginFetch::Done => continue,
                    },
                    SwCommand::Message { client_id, data } => {
                        dispatch_sw_message(&mut realm, &start, client_id, data);
                        let _ = realm.drain_jobs();
                    }
                    SwCommand::Terminate => return,
                }
            }
        }
        // Timers due.
        let due: Vec<u64> = {
            let mut state = loop_state.borrow_mut();
            let now = Instant::now();
            let mut due = Vec::new();
            let mut i = 0;
            while i < state.timers.len() {
                if state.timers[i].deadline <= now {
                    let timer = state.timers.remove(i);
                    due.push(timer.id);
                    if let Some(interval) = timer.interval {
                        state.timers.push(SwTimer {
                            id: timer.id,
                            deadline: now + interval,
                            interval: Some(interval),
                        });
                    }
                } else {
                    i += 1;
                }
            }
            due
        };
        for timer_id in due {
            fire_sw_timer(&mut realm, timer_id);
            let _ = realm.drain_jobs();
        }
        // Fetch completions -> resolve/reject promises.
        while let Ok(completion) = fetch_rx.try_recv() {
            resolve_sw_fetch(&mut realm, &loop_state, completion);
            let _ = realm.drain_jobs();
        }
        // registration.update()/unregister() completions.
        while let Ok((id, ok, payload)) = op_rx.try_recv() {
            realm.with_ctx(|ctx| {
                if let Ok(f) = ctx.globals().get::<_, Function>("__pluto_sw_op_result") {
                    let _: rquickjs::Result<Value> = f.call((id as f64, ok, payload));
                }
            });
            let _ = realm.drain_jobs();
        }
        // Unhandled rejections: logged, never fatal.
        while let Ok(text) = rejection_rx.try_recv() {
            tracing::warn!(target: "pluto_sw", "unhandled rejection: {text}");
        }
        // BroadcastChannel delivery (record 182).
        if crate::bindings::broadcast::has_pending(&bindings) {
            let bc_bindings = Rc::clone(&bindings);
            realm.with_ctx(|ctx| {
                crate::bindings::broadcast::dispatch_pending(&ctx, &bc_bindings);
            });
            let _ = realm.drain_jobs();
        }
        // Poll the pending operation's promise slot.
        if let Some(op) = pending.take() {
            match poll_pending(&mut realm, &loop_state, op) {
                Some(still) => pending = Some(still),
                None => {
                    let _ = realm.drain_jobs();
                    continue;
                }
            }
        }
        if start.terminate.load(Ordering::SeqCst) {
            return;
        }
        // Sleep until the next wake: a command, the next
        // timer, or a short poll while an op/fetch is out.
        // 50 ms cap: BroadcastChannel polls (see worker loop).
        let mut wait = Duration::from_millis(50);
        {
            let state = loop_state.borrow();
            if let Some(next) = state.timers.iter().map(|t| t.deadline).min() {
                wait = wait.min(next.saturating_duration_since(Instant::now()));
            }
            if pending.is_some() || !state.pending_fetches.is_empty() {
                wait = wait.min(Duration::from_millis(5));
            }
        }
        match cmd_rx.recv_timeout(wait) {
            Ok(SwCommand::Terminate) => return,
            Ok(cmd) => queued.push_back(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

enum PendingKind {
    Install(mpsc::Sender<Result<bool, String>>),
    Activate(mpsc::Sender<Result<(), String>>),
}

/// Dispatch an install/activate event and arm its slot.
fn begin_lifecycle(
    realm: &mut TabRealm,
    loop_state: &Rc<RefCell<SwLoop>>,
    event_type: &str,
    kind: PendingKind,
) -> PendingOp {
    let slot = next_slot();
    realm.arm_budget(realm.script_budget());
    let result = realm.with_ctx(|ctx| -> Result<(), String> {
        let dispatch: Function = ctx
            .globals()
            .get("__pluto_sw_dispatch_lifecycle")
            .map_err(|e| e.to_string())?;
        dispatch
            .call::<_, Value>((event_type, slot as f64))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(())
    });
    realm.disarm_budget();
    let _ = realm.drain_jobs();
    if let Err(message) = result {
        // Handler threw synchronously: lifecycle fails.
        return match kind {
            PendingKind::Install(reply) => {
                let _ = reply.send(Err(message));
                PendingOp::Install {
                    slot: u64::MAX,
                    deadline: Instant::now(),
                    reply: mpsc::channel().0,
                }
            }
            PendingKind::Activate(reply) => {
                let _ = reply.send(Err(message));
                PendingOp::Activate {
                    slot: u64::MAX,
                    deadline: Instant::now(),
                    reply: mpsc::channel().0,
                }
            }
        };
    }
    let _ = loop_state;
    match kind {
        PendingKind::Install(reply) => PendingOp::Install {
            slot,
            deadline: Instant::now() + LIFECYCLE_TIMEOUT,
            reply,
        },
        PendingKind::Activate(reply) => PendingOp::Activate {
            slot,
            deadline: Instant::now() + LIFECYCLE_TIMEOUT,
            reply,
        },
    }
}

enum BeginFetch {
    Pending(PendingOp),
    Done,
}

/// Dispatch a fetch event. No `respondWith` (or a handler
/// throw before it) replies Fallthrough at once; a
/// `respondWith` promise becomes the pending op.
fn begin_fetch(
    realm: &mut TabRealm,
    request: &ResourceRequest,
    client_id: &str,
    reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
) -> BeginFetch {
    let slot = next_slot();
    let init = serde_json::json!({
        "url": request.url,
        "method": request.method,
        "headers": request.headers,
        "mode": mode_str(request.mode),
        "credentials": credentials_str(request.credentials),
        "destination": destination_str(request.destination),
        "clientId": client_id,
        "body": request.body.as_ref().map(|b| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(b)
        }),
    });
    realm.arm_budget(realm.script_budget());
    let result = realm.with_ctx(|ctx| -> Result<bool, String> {
        let dispatch: Function = ctx
            .globals()
            .get("__pluto_sw_dispatch_fetch")
            .map_err(|e| e.to_string())?;
        let responded: bool = dispatch
            .call((init.to_string(), slot as f64))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(responded)
    });
    realm.disarm_budget();
    let _ = realm.drain_jobs();
    match result {
        Ok(true) => BeginFetch::Pending(PendingOp::Fetch {
            slot,
            deadline: Instant::now() + RESPOND_TIMEOUT,
            reply,
        }),
        Ok(false) => {
            reply(SwFetchOutcome::Fallthrough);
            BeginFetch::Done
        }
        Err(message) => {
            // Handler threw before respondWith: fall through
            // to the network (spec behavior), log the error.
            tracing::warn!(target: "pluto_sw", "fetch handler error: {message}");
            reply(SwFetchOutcome::Fallthrough);
            BeginFetch::Done
        }
    }
}

/// Poll a pending op's JS slot; `None` when it settled (the
/// reply has been sent).
fn poll_pending(
    realm: &mut TabRealm,
    loop_state: &Rc<RefCell<SwLoop>>,
    op: PendingOp,
) -> Option<PendingOp> {
    let (slot, deadline) = match &op {
        PendingOp::Install { slot, deadline, .. } => (*slot, *deadline),
        PendingOp::Activate { slot, deadline, .. } => (*slot, *deadline),
        PendingOp::Fetch { slot, deadline, .. } => (*slot, *deadline),
    };
    if slot == u64::MAX {
        return None; // already replied (sync throw)
    }
    let settled = realm.with_ctx(|ctx| -> Option<Result<SlotValue, String>> {
        let poll: Function = ctx.globals().get("__pluto_sw_poll_slot").ok()?;
        let value: Value = poll.call((slot as f64,)).ok()?;
        let obj = value.as_object()?;
        if !obj.get::<_, bool>("done").unwrap_or(false) {
            return None;
        }
        if let Ok(error) = obj.get::<_, String>("error") {
            return Some(Err(error));
        }
        let value_obj = obj.get::<_, Object>("value").ok();
        let slot_value = match value_obj {
            Some(v) => SlotValue {
                status: v.get::<_, f64>("status").unwrap_or(200.0) as u16,
                status_text: v.get::<_, String>("statusText").unwrap_or_default(),
                headers: parse_headers_json(&v.get::<_, String>("headersJson").unwrap_or_default()),
                body: v
                    .get::<_, Value>("bodyBuffer")
                    .ok()
                    .and_then(|b| ArrayBuffer::from_js(&ctx, b).ok())
                    .and_then(|buf| {
                        // SAFETY: synchronous copy; no JS runs
                        // while the slice is alive.
                        unsafe { buf.as_bytes() }.map(|bytes| bytes.to_vec())
                    })
                    .unwrap_or_default(),
            },
            None => SlotValue::default(),
        };
        Some(Ok(slot_value))
    });
    match settled {
        Some(Ok(value)) => {
            match op {
                PendingOp::Install { reply, .. } => {
                    let _ = reply.send(Ok(loop_state.borrow().skip_waiting.get()));
                }
                PendingOp::Activate { reply, .. } => {
                    let _ = reply.send(Ok(()));
                }
                PendingOp::Fetch { reply, .. } => {
                    reply(SwFetchOutcome::Response {
                        status: value.status,
                        status_text: value.status_text,
                        headers: value.headers,
                        body: value.body,
                    });
                }
            }
            None
        }
        Some(Err(message)) => {
            match op {
                PendingOp::Install { reply, .. } => {
                    let _ = reply.send(Err(message));
                }
                PendingOp::Activate { reply, .. } => {
                    let _ = reply.send(Err(message));
                }
                PendingOp::Fetch { reply, .. } => {
                    reply(SwFetchOutcome::Error(message));
                }
            }
            None
        }
        None => {
            if Instant::now() >= deadline {
                match op {
                    PendingOp::Install { reply, .. } => {
                        let _ = reply.send(Err("install waitUntil timed out".to_string()));
                    }
                    PendingOp::Activate { reply, .. } => {
                        let _ = reply.send(Err("activate waitUntil timed out".to_string()));
                    }
                    PendingOp::Fetch { reply, .. } => {
                        reply(SwFetchOutcome::Error("respondWith timed out".to_string()));
                    }
                }
                None
            } else {
                Some(op)
            }
        }
    }
}

#[derive(Default)]
struct SlotValue {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn parse_headers_json(json: &str) -> Vec<(String, String)> {
    serde_json::from_str::<Vec<(String, String)>>(json).unwrap_or_default()
}

fn next_slot() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn mode_str(mode: RequestMode) -> &'static str {
    match mode {
        RequestMode::Navigate => "navigate",
        RequestMode::SameOrigin => "same-origin",
        RequestMode::NoCors => "no-cors",
        RequestMode::Cors => "cors",
    }
}

fn credentials_str(credentials: CredentialsMode) -> &'static str {
    match credentials {
        CredentialsMode::Omit => "omit",
        CredentialsMode::SameOrigin => "same-origin",
        CredentialsMode::Include => "include",
    }
}

fn destination_str(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => "document",
        Destination::Stylesheet => "style",
        Destination::Script => "script",
        Destination::Image => "image",
        Destination::Font => "font",
        Destination::Fetch => "",
        Destination::Audio => "audio",
        Destination::Video => "video",
        Destination::WebSocket => "",
        Destination::Stream => "",
        Destination::Other => "",
        Destination::Iframe => "iframe",
    }
}

/// Dispatch a `message` event from a client page.
fn dispatch_sw_message(
    realm: &mut TabRealm,
    start: &SwStart,
    client_id: Option<String>,
    data: CloneValue,
) {
    realm.arm_budget(realm.script_budget());
    let result = realm.with_ctx(|ctx| -> Result<(), String> {
        let event_obj: Object = ctx
            .eval("new MessageEvent('message')")
            .map_err(|e| e.to_string())?;
        event_obj
            .set("data", clone_to_js(&ctx, &data).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        event_obj
            .set("origin", Origin::from_url(&start.script_url).serialize())
            .map_err(|e| e.to_string())?;
        // `source` is the client object (with postMessage
        // back to the page), built by the shim.
        let make_source: Function = ctx
            .globals()
            .get("__pluto_sw_make_client")
            .map_err(|e| e.to_string())?;
        let client_url = client_id
            .as_deref()
            .and_then(|id| {
                start
                    .manager
                    .match_clients(&start.scope, true)
                    .into_iter()
                    .find(|(client_id, _)| client_id == id)
                    .map(|(_, url)| url)
            })
            .unwrap_or_default();
        let source: Value = make_source
            .call((client_id.clone().unwrap_or_default(), client_url))
            .map_err(|e| e.to_string())?;
        event_obj.set("source", source).map_err(|e| e.to_string())?;
        let dispatch: Function = ctx
            .globals()
            .get("__pluto_sw_dispatch")
            .map_err(|e| e.to_string())?;
        dispatch
            .call::<_, Value>((event_obj,))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(())
    });
    realm.disarm_budget();
    if let Err(message) = result {
        tracing::warn!(target: "pluto_sw", "message handler error: {message}");
    }
}

fn fire_sw_timer(realm: &mut TabRealm, timer_id: u64) {
    realm.arm_budget(realm.script_budget());
    let result = realm.with_ctx(|ctx| -> Result<(), String> {
        let fire: Function = ctx
            .globals()
            .get("__pluto_sw_fire_timer")
            .map_err(|e| e.to_string())?;
        fire.call::<_, Value>((timer_id as f64,))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(())
    });
    realm.disarm_budget();
    if let Err(message) = result {
        tracing::warn!(target: "pluto_sw", "timer error: {message}");
    }
}

/// Resolve/reject one worker `fetch()` promise (same shape as
/// dedicated workers, but the response is a real shim
/// `Response` so `respondWith(fetch(...))` and cache `put`
/// compose).
fn resolve_sw_fetch(
    realm: &mut TabRealm,
    loop_state: &Rc<RefCell<SwLoop>>,
    completion: FetchCompletion,
) {
    let seq = completion.id & 0xffff_ffff;
    loop_state.borrow_mut().pending_fetches.remove(&seq);
    realm.with_ctx(|ctx| {
        let Ok(map) = registry_map(&ctx, "workerFetches") else {
            return;
        };
        let Ok(entry) = map_get(&ctx, &map, seq) else {
            return;
        };
        map_delete(&ctx, &map, seq);
        let Some(entry) = entry.as_object() else {
            return;
        };
        match completion.result {
            Ok(resp) => {
                let Ok(resolve) = entry.get::<_, Function>("resolve") else {
                    return;
                };
                let headers_json =
                    serde_json::to_string(&resp.headers).unwrap_or_else(|_| "[]".into());
                let Ok(body) = ArrayBuffer::new_copy(ctx.clone(), resp.body.as_slice()) else {
                    return;
                };
                if let Ok(make) = ctx.globals().get::<_, Function>("__pluto_sw_make_response")
                    && let Ok(response) = make.call::<_, Value>((
                        resp.status as f64,
                        resp.status_text,
                        headers_json,
                        body.into_value(),
                        entry.get::<_, String>("url").unwrap_or_default(),
                    ))
                {
                    let _: rquickjs::Result<Value> = resolve.call((response,));
                }
            }
            Err(error) => {
                let Ok(reject) = entry.get::<_, Function>("reject") else {
                    return;
                };
                let message = error.to_string();
                if let Ok(err) = ctx.eval::<Value, _>(format!("new TypeError({message:?})")) {
                    let _: rquickjs::Result<Value> = reject.call((err,));
                }
            }
        }
    });
}

fn error_text(err: &JsError) -> String {
    let text = err.to_string();
    let first = text.lines().next().unwrap_or_default();
    first
        .strip_prefix("JS exception: ")
        .unwrap_or(first)
        .to_string()
}

fn caught_text(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
    let caught = ctx.catch();
    if !caught.is_undefined() && !caught.is_null() {
        let text = crate::bindings::format_error_value(ctx, &caught);
        return text.lines().next().unwrap_or_default().to_string();
    }
    err.to_string()
}

// ---------------------------------------------------------- Cache Storage

/// The Cache Storage JS shim, shared by the page realm and
/// the service worker realm. Host primitives live on
/// `registry.cacheHost` (origin derived Rust-side, never from
/// JS); `add`/`addAll` fetch through the host's bypass fetch
/// so a service worker never intercepts its own cache fill.
const CACHE_SHIM_JS: &str = r#"
(() => {
  const host = () => globalThis[Symbol.for('pluto.registry')].cacheHost;
  const resolveUrl = (input) => {
    const raw = typeof input === 'string' ? input : String(input && input.url);
    return new URL(raw, host().baseUrl()).href;
  };
  const reqInfo = (input) => ({
    url: resolveUrl(input),
    method: (input && typeof input === 'object' && input.method)
      ? String(input.method).toUpperCase() : 'GET',
    headers: (input && typeof input === 'object' && input.headers)
      ? headersJson(input.headers) : '[]',
  });
  const headersJson = (headers) => {
    const out = [];
    if (headers) {
      if (typeof headers.forEach === 'function') {
        headers.forEach((v, k) => out.push([String(k), String(v)]));
      } else if (typeof headers.entries === 'function') {
        for (const [k, v] of headers.entries()) out.push([String(k), String(v)]);
      }
    }
    return JSON.stringify(out);
  };
  class Cache {
    constructor(name) { this._name = name; }
    async add(request) { return this.addAll([request]); }
    async addAll(requests) {
      const infos = Array.from(requests, reqInfo);
      for (const info of infos) {
        if (info.method !== 'GET') {
          throw new TypeError('Cache.addAll: request method must be GET');
        }
      }
      const responses = [];
      for (const info of infos) {
        const response = await host().bypassFetch(info.url);
        if (!response || !(response.status >= 200 && response.status < 300)) {
          throw new TypeError('Cache.addAll: failed to fetch ' + info.url +
            (response ? ' (HTTP ' + response.status + ')' : ''));
        }
        responses.push([info, response]);
      }
      for (const [info, response] of responses) {
        await this._put(info, response);
      }
    }
    async put(request, response) {
      const info = reqInfo(request);
      if (info.method !== 'GET') {
        throw new TypeError('Cache.put: request method must be GET');
      }
      if (!response || typeof response.arrayBuffer !== 'function') {
        throw new TypeError('Cache.put: response expected');
      }
      if (response.status === 206) {
        throw new TypeError('Cache.put: partial responses cannot be stored');
      }
      const vary = response.headers && response.headers.get
        ? response.headers.get('vary') : null;
      if (vary && vary.split(',').map((s) => s.trim()).includes('*')) {
        throw new TypeError('Cache.put: Vary: * responses cannot be stored');
      }
      return this._put(info, response);
    }
    async _put(info, response) {
      const body = await response.arrayBuffer();
      const ok = host().put(this._name, info.url, response.status | 0,
        String(response.statusText || ''),
        JSON.stringify({
          headers: JSON.parse(headersJson(response.headers)),
          requestHeaders: JSON.parse(info.headers || '[]'),
        }), body);
      if (!ok) {
        throw new DOMException('Cache Storage quota exceeded', 'QuotaExceededError');
      }
    }
    async match(request, options) {
      const info = reqInfo(request);
      if (info.method !== 'GET' && !(options && options.ignoreMethod)) {
        return undefined;
      }
      const found = host().match(this._name, info.url,
        !!(options && options.ignoreSearch),
        !!(options && options.ignoreVary), info.headers);
      return found === null || found === undefined ? undefined : found;
    }
    async matchAll(request, options) {
      if (request === undefined) {
        return host().matchAll(this._name, null, false, false, '[]');
      }
      const info = reqInfo(request);
      if (info.method !== 'GET' && !(options && options.ignoreMethod)) {
        return [];
      }
      return host().matchAll(this._name, info.url,
        !!(options && options.ignoreSearch),
        !!(options && options.ignoreVary), info.headers);
    }
    async delete(request, options) {
      const info = reqInfo(request);
      if (info.method !== 'GET' && !(options && options.ignoreMethod)) {
        return false;
      }
      return host().deleteEntry(this._name, info.url,
        !!(options && options.ignoreSearch),
        !!(options && options.ignoreVary), info.headers);
    }
    async keys(request, options) {
      let urls;
      if (request === undefined) {
        urls = JSON.parse(host().keys(this._name, null, false, false, '[]'));
      } else {
        const info = reqInfo(request);
        if (info.method !== 'GET' && !(options && options.ignoreMethod)) {
          return [];
        }
        urls = JSON.parse(host().keys(this._name, info.url,
          !!(options && options.ignoreSearch),
          !!(options && options.ignoreVary), info.headers));
      }
      return urls.map((entry) => {
        // Stored requests carry their headers (Vary
        // entries differ only by them).
        try {
          return new Request(entry.url,
            { headers: entry.headers });
        } catch (e) {
          return host().makeRequest(entry.url);
        }
      });
    }
  }
  class CacheStorage {
    async open(name) {
      name = String(name);
      host().open(name);
      return new Cache(name);
    }
    async has(name) { return host().has(String(name)); }
    async delete(name) { return host().delete(String(name)); }
    async keys() { return JSON.parse(host().names()); }
    async match(request, options) {
      const info = reqInfo(request);
      if (info.method !== 'GET' && !(options && options.ignoreMethod)) {
        return undefined;
      }
      const cacheName = options && options.cacheName !== undefined
        ? String(options.cacheName) : null;
      const found = host().match(cacheName, info.url,
        !!(options && options.ignoreSearch),
        !!(options && options.ignoreVary), info.headers);
      return found === null || found === undefined ? undefined : found;
    }
  }
  globalThis.Cache = Cache;
  globalThis.CacheStorage = CacheStorage;
  globalThis.caches = new CacheStorage();
})();
"#;

/// Where cache operations get their origin + base URL.
enum CacheOrigin {
    /// Page realm: derived from the document at call time.
    Page(Rc<RefCell<BindingState>>),
    /// Service worker realm: the script origin, fixed.
    Fixed { origin: String, base_url: String },
}

impl CacheOrigin {
    fn origin_and_base(&self) -> (String, String) {
        match self {
            CacheOrigin::Page(bindings) => {
                let doc_url = host_of(bindings)
                    .ok()
                    .and_then(|host| host.borrow().document_url())
                    .unwrap_or_default();
                (Origin::from_url(&doc_url).serialize(), doc_url)
            }
            CacheOrigin::Fixed { origin, base_url } => (origin.clone(), base_url.clone()),
        }
    }
}

/// Where cache operations get the manager. Page realm reads
/// it from the bindings at call time (the engine/tests may
/// attach a manager after the realm is installed); the
/// service worker realm's manager is fixed at spawn.
#[derive(Clone)]
enum ManagerSource {
    Fixed(Arc<SwManager>),
    Page(Rc<RefCell<BindingState>>),
}

impl ManagerSource {
    fn manager(&self) -> Arc<SwManager> {
        match self {
            ManagerSource::Fixed(manager) => Arc::clone(manager),
            ManagerSource::Page(bindings) => Arc::clone(&bindings.borrow().sw_manager),
        }
    }
}

/// Install `caches` + `Cache`/`CacheStorage` in a realm.
/// `make_response` builds the realm's Response object from a
/// stored entry (real page Response vs SW shim Response);
/// `bypass_fetch` is the realm's un-intercepted fetch.
fn install_caches<'js>(
    ctx: &Ctx<'js>,
    manager: ManagerSource,
    origin: CacheOrigin,
    make_response: impl Fn(&Ctx<'js>, &CachedResponseData) -> rquickjs::Result<Value<'js>> + Clone + 'js,
    bypass_fetch: Function<'js>,
    make_request: Function<'js>,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
    let origin = Rc::new(origin);

    macro_rules! host_fn {
        ($name:literal, $closure:expr) => {{
            let f = Function::new(ctx.clone(), $closure)
                .map_err(|e| format!("cacheHost.{}: {e}", $name))?;
            host.set($name, f)
                .map_err(|e| format!("cacheHost.{}: {e}", $name))?;
        }};
    }

    {
        let origin = Rc::clone(&origin);
        host_fn!("baseUrl", move || -> String { origin.origin_and_base().1 });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("names", move || -> String {
            let (origin, _) = origin.origin_and_base();
            serde_json::to_string(&manager.manager().backend().cache_names(&origin))
                .unwrap_or_else(|_| "[]".to_string())
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("open", move |name: String| {
            let (origin, _) = origin.origin_and_base();
            manager.manager().backend().cache_open(&origin, &name);
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("has", move |name: String| -> bool {
            let (origin, _) = origin.origin_and_base();
            manager.manager().backend().cache_has(&origin, &name)
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("delete", move |name: String| -> bool {
            let (origin, _) = origin.origin_and_base();
            manager.manager().backend().cache_delete(&origin, &name)
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("put", move |ctx: Ctx<'js>,
                              name: String,
                              url: String,
                              status: f64,
                              status_text: String,
                              headers_json: String,
                              body: Value<'js>|
              -> bool {
            let (origin, _) = origin.origin_and_base();
            let bytes = ArrayBuffer::from_js(&ctx, body)
                .ok()
                .and_then(|buf| {
                    // SAFETY: synchronous copy.
                    unsafe { buf.as_bytes() }.map(|b| b.to_vec())
                })
                .unwrap_or_default();
            let headers_value: serde_json::Value =
                serde_json::from_str(&headers_json).unwrap_or_default();
            manager
                .manager()
                .backend()
                .cache_put(
                    &origin,
                    &name,
                    CachedResponseData {
                        url,
                        status: status as u16,
                        status_text,
                        headers: parse_headers_json(&headers_value["headers"].to_string()),
                        request_headers: parse_headers_json(
                            &headers_value["requestHeaders"].to_string(),
                        ),
                        body: bytes,
                    },
                )
                .is_ok()
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        let make_response = make_response.clone();
        host_fn!("match", move |ctx: Ctx<'js>,
                                name: Value<'js>,
                                url: String,
                                ignore_search: bool,
                                ignore_vary: bool,
                                request_headers_json: String|
              -> rquickjs::Result<Value<'js>> {
            let (origin, _) = origin.origin_and_base();
            let name = name.as_string().and_then(|s| s.to_string().ok());
            let query = CacheQuery {
                ignore_search,
                ignore_vary,
                request_headers: parse_headers_json(&request_headers_json),
            };
            match manager
                .manager()
                .backend()
                .cache_match(&origin, name.as_deref(), &url, &query)
            {
                Some(entry) => make_response(&ctx, &entry),
                None => Ok(js_null(&ctx)),
            }
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        let make_response = make_response.clone();
        host_fn!("matchAll", move |ctx: Ctx<'js>,
                                   name: String,
                                   url: Value<'js>,
                                   ignore_search: bool,
                                   ignore_vary: bool,
                                   request_headers_json: String|
              -> rquickjs::Result<Value<'js>> {
            let (origin, _) = origin.origin_and_base();
            let url = url.as_string().and_then(|s| s.to_string().ok());
            let query = CacheQuery {
                ignore_search,
                ignore_vary,
                request_headers: parse_headers_json(&request_headers_json),
            };
            let entries =
                manager
                    .manager()
                    .backend()
                    .cache_match_all(&origin, &name, url.as_deref(), &query);
            let arr = Array::new(ctx.clone())?;
            for (i, entry) in entries.iter().enumerate() {
                arr.set(i, make_response(&ctx, entry)?)?;
            }
            Ok(Value::from(arr))
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("deleteEntry", move |name: String,
                                      url: String,
                                      ignore_search: bool,
                                      ignore_vary: bool,
                                      request_headers_json: String|
              -> bool {
            let (origin, _) = origin.origin_and_base();
            let query = CacheQuery {
                ignore_search,
                ignore_vary,
                request_headers: parse_headers_json(&request_headers_json),
            };
            manager
                .manager()
                .backend()
                .cache_delete_entry(&origin, &name, &url, &query)
        });
    }
    {
        let manager = manager.clone();
        let origin = Rc::clone(&origin);
        host_fn!("keys", move |name: String,
                               url: Value<'js>,
                               ignore_search: bool,
                               ignore_vary: bool,
                               request_headers_json: String|
              -> String {
            let (origin, _) = origin.origin_and_base();
            let backend = manager.manager().backend();
            // Stored requests with their headers, in
            // insertion order; filtered keys are the
            // entries the query matches (Vary included).
            let query = CacheQuery {
                ignore_search,
                ignore_vary,
                request_headers: parse_headers_json(&request_headers_json),
            };
            let url_text = url.as_string().and_then(|s| s.to_string().ok());
            let entries = backend.cache_match_all(&origin, &name, url_text.as_deref(), &query);
            let keys: Vec<serde_json::Value> = entries
                .into_iter()
                .map(|entry| {
                    serde_json::json!({
                        "url": entry.url,
                        "headers": entry.request_headers,
                    })
                })
                .collect();
            serde_json::to_string(&keys).unwrap_or_else(|_| "[]".to_string())
        });
    }
    host.set("bypassFetch", bypass_fetch)
        .map_err(|e| format!("cacheHost.bypassFetch: {e}"))?;
    host.set("makeRequest", make_request)
        .map_err(|e| format!("cacheHost.makeRequest: {e}"))?;
    reg.set("cacheHost", host)
        .map_err(|e| format!("install cacheHost: {e}"))?;
    ctx.eval::<(), _>(CACHE_SHIM_JS)
        .map_err(|e| format!("cache shim: {e}"))?;
    Ok(())
}

/// Install `caches` in a dedicated-worker realm (round
/// R10: the tok worker realm always had the prelude
/// caches; QuickJS workers had none). Origin is the
/// creator origin and the manager is the tab's, both
/// Rust-side; `add`/`addAll` ride the worker `fetch`
/// (the tab backend, so a controlling service worker
/// intercepts exactly as it intercepts worker fetch).
/// The family shape is applied by the caller afterwards
/// (`__plutoSwFamilyApplyWorker`).
pub fn install_worker_caches<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    creator_origin: &str,
    script_url: &str,
) -> Result<(), String> {
    let bypass_fetch: Function = ctx
        .eval("(url) => fetch(url, { headers: { 'cache-control': 'no-cache' } })")
        .map_err(|e| format!("worker cache bypass fetch: {e}"))?;
    let make_request: Function = ctx
        .eval("(url) => new Request(url)")
        .map_err(|e| format!("worker cache makeRequest: {e}"))?;
    install_caches(
        ctx,
        ManagerSource::Page(Rc::clone(bindings)),
        CacheOrigin::Fixed {
            origin: creator_origin.to_string(),
            base_url: script_url.to_string(),
        },
        |ctx: &Ctx<'js>, entry: &CachedResponseData| {
            let make: Function = ctx.globals().get("__pluto_worker_response")?;
            let body = ArrayBuffer::new_copy(ctx.clone(), entry.body.as_slice())?;
            make.call((
                entry.status as f64,
                entry.status_text.clone(),
                serde_json::to_string(&entry.headers).unwrap_or_else(|_| "[]".to_string()),
                body.into_value(),
            ))
        },
        bypass_fetch,
        make_request,
    )
}

// ------------------------------------------------- SW global scope

/// The `ServiceWorkerGlobalScope` JS shim: Headers/Request/
/// Response, ExtendableEvent/FetchEvent, listener registry,
/// promise slots for install/activate/fetch, registration +
/// clients objects over `registry.swHost`.
const SW_SCOPE_SHIM_JS: &str = r#"
(() => {
  const host = () => globalThis[Symbol.for('pluto.registry')].swHost;
  // Record 173: the real TextEncoder/TextDecoder.
  const utf8Encode = (s) => new globalThis.TextEncoder().encode(String(s));
  const utf8Decode = (bytes) => new globalThis.TextDecoder().decode(bytes);
  const bodyBytes = (body) => {
    if (body === null || body === undefined) return new Uint8Array(0);
    if (typeof body === 'string') return utf8Encode(body);
    if (body instanceof ArrayBuffer) return new Uint8Array(body.slice(0));
    if (ArrayBuffer.isView(body)) {
      return new Uint8Array(body.buffer, body.byteOffset, body.byteLength).slice();
    }
    if (typeof URLSearchParams !== 'undefined' && body instanceof URLSearchParams) {
      return utf8Encode(body.toString());
    }
    throw new TypeError('unsupported body type');
  };

  class Headers {
    constructor(init) {
      this._list = [];
      if (init) {
        if (init instanceof Headers) {
          this._list = init._list.map(([k, v]) => [k, v]);
        } else if (Array.isArray(init)) {
          for (const pair of init) this.append(pair[0], pair[1]);
        } else if (typeof init.forEach === 'function') {
          init.forEach((v, k) => this.append(k, v));
        } else {
          for (const k of Object.keys(init)) this.append(k, init[k]);
        }
      }
    }
    get(name) {
      const want = String(name).toLowerCase();
      const values = this._list.filter(([k]) => k === want).map(([, v]) => v);
      return values.length ? values.join(', ') : null;
    }
    has(name) { return this.get(name) !== null; }
    set(name, value) {
      const key = String(name).toLowerCase();
      this._list = this._list.filter(([k]) => k !== key);
      this._list.push([key, String(value)]);
    }
    append(name, value) {
      this._list.push([String(name).toLowerCase(), String(value)]);
    }
    delete(name) {
      const key = String(name).toLowerCase();
      this._list = this._list.filter(([k]) => k !== key);
    }
    forEach(cb) { for (const [k, v] of this._list) cb(v, k, this); }
    *entries() { yield* this._list.map(([k, v]) => [k, v]); }
    *keys() { for (const [k] of this._list) yield k; }
    *values() { for (const [, v] of this._list) yield v; }
    [Symbol.iterator]() { return this.entries(); }
  }

  class Response {
    constructor(body, init) {
      init = init || {};
      this.status = init.status !== undefined ? init.status | 0 : 200;
      this.statusText = init.statusText !== undefined ? String(init.statusText) : '';
      this.headers = new Headers(init.headers);
      this.url = init.url ? String(init.url) : '';
      this.type = 'default';
      this.redirected = false;
      this.bodyUsed = false;
      this._body = bodyBytes(body);
      if (typeof body === 'string' &&
          !this.headers.has('content-type')) {
        this.headers.set('content-type',
          'text/plain;charset=UTF-8');
      }
    }
    get ok() { return this.status >= 200 && this.status < 300; }
    async text() { this.bodyUsed = true; return utf8Decode(this._body); }
    async json() { return JSON.parse(await this.text()); }
    async arrayBuffer() {
      this.bodyUsed = true;
      return this._body.slice().buffer;
    }
    async blob() {
      this.bodyUsed = true;
      const type = this.headers.get('content-type') || '';
      return new Blob([this._body.slice()], { type });
    }
    clone() {
      const copy = new Response(this._body.slice(), {
        status: this.status, statusText: this.statusText,
        headers: this.headers, url: this.url,
      });
      copy.type = this.type;
      return copy;
    }
    static error() {
      const r = new Response(null, { status: 0, statusText: '' });
      r.type = 'error';
      return r;
    }
    static redirect(url, status) {
      const r = new Response(null, { status: status || 302 });
      r.headers.set('location', new URL(String(url), location.href).href);
      return r;
    }
  }

  class Request {
    constructor(input, init) {
      init = init || {};
      let url, method = 'GET', headers = null, body = null;
      let mode = 'cors', credentials = 'same-origin', destination = '';
      if (typeof input === 'string' || input instanceof URL) {
        url = new URL(String(input), location.href).href;
      } else if (input && typeof input === 'object') {
        url = input.url;
        method = input.method || 'GET';
        headers = input.headers;
        body = input._body !== undefined ? input._body : null;
        mode = input.mode || mode;
        credentials = input.credentials || credentials;
        destination = input.destination || '';
      } else {
        throw new TypeError('Request: input expected');
      }
      if (init.method) method = String(init.method);
      if (init.headers) headers = init.headers;
      if (init.body !== undefined) body = bodyBytes(init.body);
      if (init.mode) mode = String(init.mode);
      if (init.credentials) credentials = String(init.credentials);
      this.url = url;
      this.method = String(method).toUpperCase();
      this.headers = new Headers(headers);
      this.mode = mode;
      this.credentials = credentials;
      this.destination = destination;
      this.referrer = '';
      this.bodyUsed = false;
      this._body = body;
    }
    clone() {
      const copy = new Request(this.url, {
        method: this.method, headers: this.headers,
        mode: this.mode, credentials: this.credentials,
      });
      copy.destination = this.destination;
      copy._body = this._body ? this._body.slice() : null;
      return copy;
    }
    async text() {
      this.bodyUsed = true;
      return this._body ? utf8Decode(this._body) : '';
    }
    async json() { return JSON.parse(await this.text()); }
    async arrayBuffer() {
      this.bodyUsed = true;
      return this._body ? this._body.slice().buffer : new ArrayBuffer(0);
    }
  }

  class ExtendableEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this._slot = init && init._slot !== undefined ? init._slot : null;
    }
    waitUntil(promise) {
      const slot = __slots.get(this._slot);
      if (slot) slot.waitUntil.push(Promise.resolve(promise));
    }
  }
  class FetchEvent extends ExtendableEvent {
    constructor(type, init) {
      super(type, init);
      this.request = init.request;
      this.clientId = init.clientId || '';
      this.resultingClientId = init.resultingClientId || '';
      this.preloadResponse = Promise.resolve(undefined);
      this.handled = Promise.resolve(undefined);
    }
    respondWith(response) {
      const slot = __slots.get(this._slot);
      if (!slot) throw new DOMException('respondWith: event is not active', 'InvalidStateError');
      if (slot.responded) {
        throw new DOMException('respondWith: already called', 'InvalidStateError');
      }
      slot.responded = true;
      slot.responsePromise = Promise.resolve(response);
    }
  }

  const __listeners = {};
  const __slots = new Map();
  globalThis.__pluto_sw_slots = __slots;
  globalThis.addEventListener = function (type, fn) {
    if (typeof fn !== 'function') return;
    const list = __listeners[type] || (__listeners[type] = []);
    if (!list.some((e) => e.fn === fn)) list.push({ fn, handler: false });
  };
  globalThis.removeEventListener = function (type, fn) {
    const list = __listeners[type];
    if (list) __listeners[type] = list.filter((e) => e.fn !== fn);
  };
  globalThis.dispatchEvent = function (event) {
    return __pluto_sw_dispatch(event);
  };
  globalThis.__pluto_sw_dispatch = function (event) {
    const list = (__listeners[event.type] || []).slice();
    event.target = globalThis;
    event.currentTarget = globalThis;
    event.eventPhase = 2;
    for (const entry of list) entry.fn.call(globalThis, event);
    return !event.defaultPrevented;
  };
  for (const type of ['install', 'activate', 'fetch', 'message']) {
    Object.defineProperty(globalThis, 'on' + type, {
      configurable: true,
      enumerable: true,
      get() {
        const entry = (__listeners[type] || []).find((e) => e.handler);
        return entry ? entry.fn : null;
      },
      set(fn) {
        __listeners[type] = (__listeners[type] || []).filter((e) => !e.handler);
        if (typeof fn === 'function') __listeners[type].push({ fn, handler: true });
      },
    });
  }

  globalThis.__pluto_sw_dispatch_lifecycle = function (type, slotId) {
    const slot = { done: false, error: null, value: null, waitUntil: [],
                   responded: false, responsePromise: null };
    __slots.set(slotId, slot);
    const event = new ExtendableEvent(type, { _slot: slotId });
    __pluto_sw_dispatch(event);
    Promise.all(slot.waitUntil).then(
      () => { slot.done = true; },
      (err) => {
        slot.done = true;
        slot.error = String(err && err.message ? err.message : err);
      });
  };

  globalThis.__pluto_sw_dispatch_fetch = function (initJson, slotId) {
    const init = JSON.parse(initJson);
    const slot = { done: false, error: null, value: null, waitUntil: [],
                   responded: false, responsePromise: null };
    __slots.set(slotId, slot);
    const request = new Request(init.url, {
      method: init.method, headers: init.headers,
      mode: init.mode, credentials: init.credentials,
    });
    request.destination = init.destination || '';
    if (init.body) {
      const bin = atob(init.body);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      request._body = bytes;
    }
    const event = new FetchEvent('fetch', {
      _slot: slotId,
      request,
      clientId: init.clientId || '',
      resultingClientId: init.mode === 'navigate' ? (init.clientId || '') : '',
    });
    __pluto_sw_dispatch(event);
    if (!slot.responded) {
      __slots.delete(slotId);
      return false;
    }
    slot.responsePromise.then(async (response) => {
      if (!response || typeof response.arrayBuffer !== 'function' ||
          typeof response.status !== 'number') {
        throw new TypeError('respondWith: a Response was expected');
      }
      const bodyBuffer = await response.arrayBuffer();
      const headers = [];
      if (response.headers && typeof response.headers.forEach === 'function') {
        response.headers.forEach((v, k) => headers.push([String(k), String(v)]));
      }
      slot.value = {
        status: response.status | 0,
        statusText: String(response.statusText || ''),
        headersJson: JSON.stringify(headers),
        bodyBuffer,
      };
      slot.done = true;
    }).catch((err) => {
      slot.done = true;
      slot.error = String(err && err.message ? err.message : err);
    });
    // waitUntil promises are tracked so rejections are not
    // unhandled, but they do not extend the response lifetime
    // in this slice.
    for (const p of slot.waitUntil) p.catch(() => {});
    return true;
  };

  globalThis.__pluto_sw_poll_slot = function (slotId) {
    const slot = __slots.get(slotId);
    if (!slot) return { done: true, error: 'slot gone' };
    if (!slot.done) return { done: false };
    __slots.delete(slotId);
    return slot;
  };

  globalThis.__pluto_sw_make_response = function (status, statusText, headersJson, bodyBuffer, url) {
    const response = new Response(new Uint8Array(bodyBuffer), {
      status, statusText, headers: JSON.parse(headersJson), url: url || '',
    });
    response.type = 'basic';
    return response;
  };

  globalThis.__pluto_sw_request_info = function (input, init) {
    const request = new Request(input, init || {});
    const headers = [];
    request.headers.forEach((v, k) => headers.push([k, v]));
    let body = null;
    if (request._body && request._body.length) {
      let bin = '';
      const bytes = request._body;
      const CHUNK = 8192;
      for (let i = 0; i < bytes.length; i += CHUNK) {
        bin += String.fromCharCode.apply(null, bytes.subarray(i, i + CHUNK));
      }
      body = btoa(bin);
    }
    return JSON.stringify({
      url: request.url, method: request.method, headers,
      mode: request.mode, credentials: request.credentials, body,
    });
  };

  const makeClient = (id, url) => ({
    id: String(id),
    url: String(url || ''),
    type: 'window',
    frameType: 'top-level',
    focused: true,
    visibilityState: 'visible',
    postMessage(data, transfer) {
      host().clientPostMessage(String(id), data, transfer);
    },
  });
  globalThis.__pluto_sw_make_client = makeClient;

  const pendingOps = new Map();
  globalThis.__pluto_sw_op_result = function (id, ok, payloadJson) {
    const entry = pendingOps.get(id);
    if (!entry) return;
    pendingOps.delete(id);
    let payload = null;
    try { payload = JSON.parse(payloadJson); } catch (e) { /* keep null */ }
    if (ok) entry.resolve(payload);
    else entry.reject(new TypeError(String(payload && payload.message || payload || 'operation failed')));
  };
  const hostOp = (start) => new Promise((resolve, reject) => {
    const id = start();
    pendingOps.set(id, { resolve, reject });
  });

  globalThis.Headers = Headers;
  globalThis.Request = Request;
  globalThis.Response = Response;
  globalThis.ExtendableEvent = ExtendableEvent;
  globalThis.FetchEvent = FetchEvent;
  globalThis.InstallEvent = ExtendableEvent;
  globalThis.ActivateEvent = ExtendableEvent;
  globalThis.ServiceWorkerGlobalScope = function ServiceWorkerGlobalScope() {};
  globalThis.WorkerGlobalScope = function WorkerGlobalScope() {};

  globalThis.registration = {
    scope: __PLUTO_SW_SCOPE__,
    installing: null,
    waiting: null,
    active: {
      scriptURL: __PLUTO_SW_SCRIPT_URL__,
      state: 'activated',
      addEventListener() {}, removeEventListener() {},
      postMessage() {},
    },
    update() { return hostOp(() => host().regUpdate()); },
    unregister() { return hostOp(() => host().regUnregister()); },
    addEventListener() {}, removeEventListener() {},
    onupdatefound: null,
  };
  globalThis.clients = {
    async matchAll(options) {
      const includeUncontrolled = !!(options && options.includeUncontrolled);
      const list = JSON.parse(host().matchAll(includeUncontrolled));
      return list.map(([id, url]) => makeClient(id, url));
    },
    async get(id) {
      const found = host().clientGet(String(id));
      if (!found) return undefined;
      const [clientId, url] = JSON.parse(found);
      return makeClient(clientId, url);
    },
    async claim() {
      if (!host().claim()) {
        throw new DOMException(
          'clients.claim: no active service worker for this scope',
          'InvalidStateError');
      }
    },
  };
  globalThis.skipWaiting = function () {
    host().skipWaiting();
    return Promise.resolve(undefined);
  };
})();
"#;

/// Install `ServiceWorkerGlobalScope` in the worker realm.
fn install_sw_globals(
    realm: &mut TabRealm,
    start: &SwStart,
    loop_state: &Rc<RefCell<SwLoop>>,
    bindings: &Rc<RefCell<BindingState>>,
    fetch_tx: &mpsc::Sender<FetchCompletion>,
    op_tx: &mpsc::Sender<(u64, bool, String)>,
) -> Result<(), String> {
    let loop_state = Rc::clone(loop_state);
    let bindings = Rc::clone(bindings);
    let fetch_tx = fetch_tx.clone();
    let op_tx = op_tx.clone();
    let manager = Arc::clone(&start.manager);
    let scope = start.scope.clone();
    let script_url = start.script_url.clone();
    let fetch_backend = start.fetch_backend.clone();
    let terminate = Arc::clone(&start.terminate);
    realm.with_ctx(|ctx| {
        install_sw_globals_in(
            ctx,
            manager,
            scope,
            script_url,
            fetch_backend,
            terminate,
            loop_state,
            bindings,
            fetch_tx,
            op_tx,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn install_sw_globals_in<'js>(
    ctx: Ctx<'js>,
    manager: Arc<SwManager>,
    scope: String,
    script_url: String,
    fetch_backend: Option<Arc<dyn FetchBackend>>,
    terminate: Arc<AtomicBool>,
    loop_state: Rc<RefCell<SwLoop>>,
    bindings: Rc<RefCell<BindingState>>,
    fetch_tx: mpsc::Sender<FetchCompletion>,
    op_tx: mpsc::Sender<(u64, bool, String)>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let _ = registry(&ctx).map_err(|e| format!("registry: {e}"))?;
    let started = loop_state.borrow().started;
    let now_fn = Function::new(ctx.clone(), move || -> f64 {
        started.elapsed().as_secs_f64() * 1000.0
    })
    .map_err(|e| format!("performance.now: {e}"))?;
    let performance = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
    performance
        .set("now", now_fn)
        .map_err(|e| format!("performance.now: {e}"))?;
    performance
        .set(
            "timeOrigin",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0),
        )
        .map_err(|e| format!("performance.timeOrigin: {e}"))?;
    globals
        .set("performance", performance)
        .map_err(|e| format!("install performance: {e}"))?;

    crate::bindings::performance::install_performance(&ctx)
        .map_err(|e| format!("install performance timeline: {e}"))?;
    crate::bindings::events::install_events(&ctx, &bindings)
        .map_err(|e| format!("install events: {e}"))?;
    install_message_event_globals(&ctx)?;
    crate::bindings::blob::install_blob(&ctx, &bindings)
        .map_err(|e| format!("install Blob: {e}"))?;
    crate::bindings::dom::install_url(&ctx, &bindings).map_err(|e| format!("install URL: {e}"))?;
    crate::bindings::dom::install_clone_helpers(&ctx, &bindings)
        .map_err(|e| format!("install structuredClone: {e}"))?;
    crate::bindings::dom::install_crypto(&ctx).map_err(|e| format!("install crypto: {e}"))?;
    crate::bindings::text_encoding::install_text_encoding(&ctx)
        .map_err(|e| format!("install TextEncoder/TextDecoder: {e}"))?;
    // Record 169: IndexedDB, keyed by the script origin,
    // sharing the process-global backend with the page.
    crate::bindings::indexed_db::install_indexed_db(
        &ctx,
        &bindings,
        crate::bindings::indexed_db::IdbOrigin::Fixed(Origin::from_url(&script_url).serialize()),
    )
    .map_err(|e| format!("install indexedDB: {e}"))?;
    crate::bindings::opfs::install_opfs_host(
        &ctx,
        &bindings,
        crate::bindings::indexed_db::IdbOrigin::Fixed(Origin::from_url(&script_url).serialize()),
    )
    .map_err(|e| format!("install OPFS host: {e}"))?;
    crate::bindings::webcodecs::install_webcodecs_host(&ctx)
        .map_err(|e| format!("install WebCodecs host: {e}"))?;
    crate::bindings::host_completion::install_host_completion(&ctx, &bindings)
        .map_err(|e| format!("install host completion: {e}"))?;

    // --- scope shape shim (self/location/navigator/console) ---
    let parsed = url::Url::parse(&script_url).ok();
    let loc =
        |f: &dyn Fn(&url::Url) -> String| -> String { parsed.as_ref().map(f).unwrap_or_default() };
    let origin = Origin::from_url(&script_url).serialize();
    let location_json = serde_json::json!({
        "href": script_url,
        "origin": origin,
        "protocol": loc(&|u| format!("{}:", u.scheme())),
        "host": loc(&|u| u.host_str().map(|h| match u.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_string(),
        }).unwrap_or_default()),
        "hostname": loc(&|u| u.host_str().unwrap_or_default().to_string()),
        "port": loc(&|u| u.port().map(|p| p.to_string()).unwrap_or_default()),
        "pathname": loc(&|u| u.path().to_string()),
        "search": loc(&|u| u.query().map(|q| format!("?{q}")).unwrap_or_default()),
        "hash": loc(&|u| u.fragment().map(|f| format!("#{f}")).unwrap_or_default()),
    });
    let shim = format!(
        r#"
globalThis.self = globalThis;
globalThis.location = Object.assign({location}, {{
  toString() {{ return this.href; }},
}});
globalThis.navigator = {{
  userAgent: {ua:?},
  language: 'en-US',
  languages: ['en-US', 'en'],
  hardwareConcurrency: {cores},
  onLine: true,
  platform: 'Linux x86_64',
  vendor: '',
}};
globalThis.queueMicrotask = function (cb) {{
  if (typeof cb !== 'function') throw new TypeError('queueMicrotask: argument is not a function');
  Promise.resolve().then(cb);
}};
globalThis.__pluto_sw_fire_timer = function (id) {{
  const reg = globalThis[Symbol.for('pluto.registry')];
  const entry = reg.timers.get(id);
  if (!entry) return;
  if (!entry.repeat) reg.timers.delete(id);
  entry.cb.apply(globalThis, entry.args);
}};
globalThis.console = (() => {{
  const fmt = (args) => args.map((a) => {{
    if (typeof a === 'string') return a;
    try {{ return JSON.stringify(a); }} catch (e) {{ return String(a); }}
  }}).join(' ');
  const make = (level) => (...args) =>
    globalThis[Symbol.for('pluto.registry')].swConsole(level, fmt(args));
  return {{
    log: make('log'), info: make('info'), warn: make('warn'),
    error: make('error'), debug: make('debug'),
    trace: make('trace'), dir: make('dir'),
    count() {{}}, countReset() {{}}, time() {{}}, timeEnd() {{}},
    group() {{}}, groupEnd() {{}}, assert() {{}}, clear() {{}},
  }};
}})();
globalThis.atob = function (input) {{
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=';
  let str = String(input).replace(/[\t\n\f\r ]/g, '');
  if (str.length % 4 === 1) throw new DOMException('atob: invalid base64', 'InvalidCharacterError');
  let out = '';
  let buffer = 0, bits = 0;
  for (const ch of str) {{
    if (ch === '=') break;
    const val = chars.indexOf(ch);
    if (val === -1) throw new DOMException('atob: invalid base64', 'InvalidCharacterError');
    buffer = (buffer << 6) | val;
    bits += 6;
    if (bits >= 8) {{
      bits -= 8;
      out += String.fromCharCode((buffer >> bits) & 0xff);
    }}
  }}
  return out;
}};
globalThis.btoa = function (input) {{
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const str = String(input);
  let out = '';
  for (let i = 0; i < str.length; i += 3) {{
    const a = str.charCodeAt(i);
    const b = i + 1 < str.length ? str.charCodeAt(i + 1) : undefined;
    const c = i + 2 < str.length ? str.charCodeAt(i + 2) : undefined;
    if (a > 255 || (b !== undefined && b > 255) || (c !== undefined && c > 255)) {{
      throw new DOMException('btoa: string contains characters outside Latin1', 'InvalidCharacterError');
    }}
    out += chars[a >> 2];
    out += chars[((a & 3) << 4) | ((b || 0) >> 4)];
    out += b === undefined ? '=' : chars[((b & 15) << 2) | ((c || 0) >> 6)];
    out += c === undefined ? '=' : chars[c & 63];
  }}
  return out;
}};
"#,
        location = location_json,
        ua = pluto_net::user_agent_for_url(&script_url),
        cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    );
    ctx.eval::<(), _>(shim.as_str())
        .map_err(|e| format!("sw scope shim: {e}"))?;
    bindings.borrow_mut().bc_fixed_origin =
        Some(crate::bindings::blob::origin_of(&scope).unwrap_or_else(|| "null".to_string()));
    crate::bindings::broadcast::install_broadcast(&ctx, &bindings)
        .map_err(|e| format!("install BroadcastChannel bridge: {e}"))?;
    // Round R12: navigator.permissions/storage in the
    // SW realm, same adoption path as workers.
    if fetch_backend.is_some() {
        bindings.borrow_mut().fetch_backend = fetch_backend.clone();
    }
    crate::bindings::permissions::install_navigator_permissions_storage(&ctx, &bindings)
        .map_err(|e| format!("install sw permissions/storage: {e}"))?;
    crate::bindings::api178::install_api178(&ctx, "sw")
        .map_err(|e| format!("install record-178 API surface: {e}"))?;

    let reg = registry(&ctx).map_err(|e| format!("registry: {e}"))?;
    let fetches_map: Object = ctx.eval("new Map()").map_err(|e| e.to_string())?;
    reg.set("workerFetches", fetches_map)
        .map_err(|e| format!("workerFetches map: {e}"))?;
    let console_fn = Function::new(ctx.clone(), move |level: String, text: String| {
        tracing::info!(target: "pluto_sw", "[{level}] {text}");
    })
    .map_err(|e| format!("sw console: {e}"))?;
    reg.set("swConsole", console_fn)
        .map_err(|e| format!("sw console: {e}"))?;

    // --- swHost primitives ---
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
    {
        let state = Rc::clone(&loop_state);
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let f = Function::new(ctx.clone(), move || {
            state.borrow().skip_waiting.set(true);
            // Late skipWaiting (already waiting): activate now.
            // During install this is a no-op — the install
            // reply carries the flag.
            manager.skip_waiting(&scope);
        })
        .map_err(|e| format!("swHost.skipWaiting: {e}"))?;
        host.set("skipWaiting", f)
            .map_err(|e| format!("swHost.skipWaiting: {e}"))?;
    }
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let f = Function::new(ctx.clone(), move || -> bool { manager.claim(&scope) })
            .map_err(|e| format!("swHost.claim: {e}"))?;
        host.set("claim", f)
            .map_err(|e| format!("swHost.claim: {e}"))?;
    }
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let f = Function::new(ctx.clone(), move |include_uncontrolled: bool| -> String {
            serde_json::to_string(&manager.match_clients(&scope, include_uncontrolled))
                .unwrap_or_else(|_| "[]".to_string())
        })
        .map_err(|e| format!("swHost.matchAll: {e}"))?;
        host.set("matchAll", f)
            .map_err(|e| format!("swHost.matchAll: {e}"))?;
    }
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let f = Function::new(ctx.clone(), move |id: String| -> Option<String> {
            manager
                .match_clients(&scope, true)
                .into_iter()
                .find(|(client_id, _)| *client_id == id)
                .and_then(|pair| serde_json::to_string(&pair).ok())
        })
        .map_err(|e| format!("swHost.clientGet: {e}"))?;
        host.set("clientGet", f)
            .map_err(|e| format!("swHost.clientGet: {e}"))?;
    }
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  id: String,
                  data: Value<'js>,
                  transfer: Opt<Value<'js>>|
                  -> rquickjs::Result<()> {
                let cloned = clone_from_js(&ctx, &data)
                    .map_err(|m| throw_dom(&ctx, "DataCloneError", &m))?;
                detach_transfers(&ctx, transfer.0.as_ref())?;
                manager.post_to_client(&id, &scope, cloned);
                Ok(())
            },
        )
        .map_err(|e| format!("swHost.clientPostMessage: {e}"))?;
        host.set("clientPostMessage", f)
            .map_err(|e| format!("swHost.clientPostMessage: {e}"))?;
    }
    // registration.update()/unregister() from inside the worker:
    // helper thread + completion channel (blocking here would
    // deadlock when the update installs this same scope).
    let next_op_id = Rc::new(Cell::new(1u64));
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let op_tx = op_tx.clone();
        let next_op_id = Rc::clone(&next_op_id);
        let f = Function::new(ctx.clone(), move || -> f64 {
            let id = next_op_id.get();
            next_op_id.set(id + 1);
            let manager = Arc::clone(&manager);
            let scope = scope.clone();
            let op_tx = op_tx.clone();
            std::thread::Builder::new()
                .name("pluto-sw-reg-update".to_string())
                .spawn(move || {
                    let (ok, payload) = match manager.update(&scope, None) {
                        Ok(info) => (true, info.to_json().to_string()),
                        Err(e) => (
                            false,
                            serde_json::json!({"name": e.name, "message": e.message}).to_string(),
                        ),
                    };
                    let _ = op_tx.send((id, ok, payload));
                })
                .ok();
            id as f64
        })
        .map_err(|e| format!("swHost.regUpdate: {e}"))?;
        host.set("regUpdate", f)
            .map_err(|e| format!("swHost.regUpdate: {e}"))?;
    }
    {
        let manager = Arc::clone(&manager);
        let scope = scope.clone();
        let op_tx = op_tx.clone();
        let next_op_id = Rc::clone(&next_op_id);
        let f = Function::new(ctx.clone(), move || -> f64 {
            let id = next_op_id.get();
            next_op_id.set(id + 1);
            let removed = manager.unregister(&scope);
            let _ = op_tx.send((id, true, removed.to_string()));
            id as f64
        })
        .map_err(|e| format!("swHost.regUnregister: {e}"))?;
        host.set("regUnregister", f)
            .map_err(|e| format!("swHost.regUnregister: {e}"))?;
    }
    reg.set("swHost", host)
        .map_err(|e| format!("install swHost: {e}"))?;

    // --- scope shim (classes, events, registration, clients) ---
    let scope_shim = SW_SCOPE_SHIM_JS
        .replace("__PLUTO_SW_SCOPE__", &format!("{scope:?}"))
        .replace("__PLUTO_SW_SCRIPT_URL__", &format!("{script_url:?}"));
    ctx.eval::<(), _>(scope_shim.as_str())
        .map_err(|e| format!("sw scope classes: {e}"))?;

    // --- timers ---
    for (global_name, repeat) in [("setTimeout", false), ("setInterval", true)] {
        let state = Rc::clone(&loop_state);
        let set_timer = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  cb: Value<'js>,
                  delay: Opt<rquickjs::Coerced<f64>>,
                  args: rquickjs::function::Rest<Value<'js>>|
                  -> rquickjs::Result<f64> {
                if !cb.is_function() {
                    return Err(throw_type_error(&ctx, "timer callback is not a function"));
                }
                let ms = delay.0.map(|c| c.0).unwrap_or(0.0);
                let duration = if ms.is_finite() && ms > 0.0 {
                    Duration::from_millis(ms.min(2_147_483_647.0) as u64)
                } else {
                    Duration::ZERO
                };
                let id = {
                    let mut s = state.borrow_mut();
                    let id = s.next_timer_id;
                    s.next_timer_id += 1;
                    s.timers.push(SwTimer {
                        id,
                        deadline: Instant::now() + duration,
                        interval: if repeat {
                            Some(duration.max(Duration::from_millis(1)))
                        } else {
                            None
                        },
                    });
                    id
                };
                let entry = Object::new(ctx.clone())?;
                entry.set("cb", cb)?;
                entry.set("repeat", repeat)?;
                let args_arr = Array::new(ctx.clone())?;
                for (i, arg) in args.0.into_iter().enumerate() {
                    args_arr.set(i, arg)?;
                }
                entry.set("args", args_arr)?;
                let map = registry_map(&ctx, "timers")?;
                map_set(&ctx, &map, id, Value::from(entry))?;
                Ok(id as f64)
            },
        )
        .map_err(|e| format!("sw {global_name}: {e}"))?;
        globals
            .set(global_name, set_timer)
            .map_err(|e| format!("sw {global_name}: {e}"))?;
    }
    for global_name in ["clearTimeout", "clearInterval"] {
        let state = Rc::clone(&loop_state);
        let clear = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, id: rquickjs::Coerced<f64>| -> rquickjs::Result<()> {
                let id = id.0 as u64;
                state.borrow_mut().timers.retain(|t| t.id != id);
                if let Ok(map) = registry_map(&ctx, "timers") {
                    map_delete(&ctx, &map, id);
                }
                Ok(())
            },
        )
        .map_err(|e| format!("sw {global_name}: {e}"))?;
        globals
            .set(global_name, clear)
            .map_err(|e| format!("sw {global_name}: {e}"))?;
    }

    // --- importScripts (classic only, same-origin, bypass) ---
    {
        let backend = fetch_backend.clone();
        let script_url = script_url.clone();
        let terminate = Arc::clone(&terminate);
        let import_scripts = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  urls: rquickjs::function::Rest<Value<'js>>|
                  -> rquickjs::Result<()> {
                let Some(backend) = &backend else {
                    return Err(throw_type_error(
                        &ctx,
                        "importScripts: no fetch backend attached",
                    ));
                };
                for (i, url_value) in urls.0.into_iter().enumerate() {
                    let text = to_dom_string(&ctx, &url_value)?;
                    let resolved = url::Url::parse(&script_url)
                        .ok()
                        .and_then(|base| base.join(&text).ok())
                        .ok_or_else(|| {
                            throw_dom(
                                &ctx,
                                "SyntaxError",
                                "importScripts: the URL could not be parsed",
                            )
                        })?;
                    if !Origin::from_url(resolved.as_str())
                        .is_same_origin(&Origin::from_url(&script_url))
                    {
                        return Err(throw_dom(
                            &ctx,
                            "SecurityError",
                            "importScripts: script is not same-origin with the worker",
                        ));
                    }
                    let (status, _, _, body) = fetch_blocking(
                        backend,
                        0x5eed,
                        0xf000 + i as u64,
                        resolved.as_str(),
                        RequestMode::SameOrigin,
                        &terminate,
                    )
                    .map_err(|e| {
                        throw_dom(
                            &ctx,
                            "NetworkError",
                            &format!("importScripts: failed to load: {e}"),
                        )
                    })?;
                    if !(200..300).contains(&status) {
                        return Err(throw_dom(
                            &ctx,
                            "NetworkError",
                            &format!("importScripts: failed to load: HTTP {status}"),
                        ));
                    }
                    let source = String::from_utf8_lossy(&body).into_owned();
                    let mut opts = rquickjs::context::EvalOptions::default();
                    opts.strict = false;
                    ctx.eval_with_options::<Value, _>(source.as_str(), opts)
                        .map_err(|_| ctx.catch())
                        .map(|_| ())
                        .map_err(|caught| ctx.throw(caught))?;
                }
                Ok(())
            },
        )
        .map_err(|e| format!("sw importScripts: {e}"))?;
        globals
            .set("importScripts", import_scripts)
            .map_err(|e| format!("sw importScripts: {e}"))?;
    }

    // --- fetch (bypass backend; never intercepted) ---
    {
        let backend = fetch_backend.clone();
        let state = Rc::clone(&loop_state);
        let fetch_tx = fetch_tx.clone();
        let fetch_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  input: Value<'js>,
                  init: Opt<Value<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let (promise, resolve, reject) = ctx.promise()?;
                let reject_with = |ctx: &Ctx<'js>, msg: &str| -> rquickjs::Result<Value<'js>> {
                    let err: Value = ctx.eval(format!("new TypeError({msg:?})"))?;
                    let _: Value = reject.call((err,))?;
                    Ok(promise.clone().into_value())
                };
                let Some(backend) = &backend else {
                    return reject_with(&ctx, "fetch: no fetch backend attached");
                };
                // Extract url/method/headers/body through the
                // shim Request class (handles string | Request
                // | init uniformly).
                let info_fn: Function = ctx.globals().get("__pluto_sw_request_info")?;
                let init_value = init.0.unwrap_or_else(|| js_null(&ctx));
                let info_json: String = match info_fn.call((input, init_value)) {
                    Ok(json) => json,
                    Err(e) => return reject_with(&ctx, &caught_text(&ctx, e)),
                };
                let info: serde_json::Value = serde_json::from_str(&info_json).unwrap_or_default();
                let url = info["url"].as_str().unwrap_or_default().to_string();
                let method = info["method"].as_str().unwrap_or("GET").to_string();
                let headers: Vec<(String, String)> =
                    serde_json::from_value(info["headers"].clone()).unwrap_or_default();
                let body = info["body"].as_str().and_then(|b64| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.decode(b64).ok()
                });
                let mode = match info["mode"].as_str() {
                    Some("same-origin") => RequestMode::SameOrigin,
                    Some("no-cors") => RequestMode::NoCors,
                    _ => RequestMode::Cors,
                };
                let credentials = match info["credentials"].as_str() {
                    Some("omit") => CredentialsMode::Omit,
                    Some("include") => CredentialsMode::Include,
                    _ => CredentialsMode::SameOrigin,
                };
                let seq = {
                    let mut s = state.borrow_mut();
                    let seq = s.next_fetch_seq;
                    s.next_fetch_seq += 1;
                    s.pending_fetches.insert(seq);
                    seq
                };
                let entry = Object::new(ctx.clone())?;
                entry.set("resolve", resolve)?;
                entry.set("reject", reject)?;
                entry.set("url", url.clone())?;
                let map = registry_map(&ctx, "workerFetches")?;
                map_set(&ctx, &map, seq, Value::from(entry))?;
                let id = 0x8000_0000_0000_0000u64 | (0x5eed_u64 << 32) | seq;
                backend.start_fetch(
                    FetchRequest {
                        id,
                        url,
                        method,
                        headers,
                        body,
                        mode,
                        credentials,
                    },
                    fetch_tx.clone(),
                );
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("sw fetch: {e}"))?;
        globals
            .set("fetch", fetch_fn)
            .map_err(|e| format!("sw fetch: {e}"))?;
    }

    // --- caches (origin = script origin) ---
    {
        // Cache add/addAll fetches bypass the HTTP cache
        // (spec: cache mode "reload" for the fill fetch).
        let fetch_global: Function = ctx
            .eval("(url) => fetch(url, { headers: { 'cache-control': 'no-cache' } })")
            .map_err(|e| format!("sw fetch global: {e}"))?;
        let make_request: Function = ctx
            .eval("(url) => new Request(url)")
            .map_err(|e| format!("sw makeRequest: {e}"))?;
        install_caches(
            &ctx,
            ManagerSource::Fixed(Arc::clone(&manager)),
            CacheOrigin::Fixed {
                origin: Origin::from_url(&script_url).serialize(),
                base_url: script_url.clone(),
            },
            |ctx: &Ctx<'js>, entry: &CachedResponseData| {
                let make: Function = ctx.globals().get("__pluto_sw_make_response")?;
                let body = ArrayBuffer::new_copy(ctx.clone(), entry.body.as_slice())?;
                make.call((
                    entry.status as f64,
                    entry.status_text.clone(),
                    serde_json::to_string(&entry.headers).unwrap_or_else(|_| "[]".to_string()),
                    body.into_value(),
                    entry.url.clone(),
                ))
            },
            fetch_global,
            make_request,
        )?;
    }
    // Round R10 shape family (service_worker_family.js,
    // installed by api178 before the SW globals existed):
    // adopt registration/clients/caches + the event
    // classes now that the native objects are in place.
    ctx.eval::<(), _>(
        "globalThis.__plutoSwFamilyApplySw && \
         globalThis.__plutoSwFamilyApplySw()",
    )
    .map_err(|e| format!("sw family apply: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------- page side

/// The page-side shim: `navigator.serviceWorker` container,
/// registration/worker object identity caches, ready parking,
/// and the client-event entry point Rust dispatch calls.
const PAGE_SHIM_JS: &str = r#"
(() => {
  const host = () => globalThis[Symbol.for('pluto.registry')].swHost;
  const registrations = new Map(); // scope -> registration object
  const workers = new Map(); // scope + '\n' + scriptURL -> worker object
  const readyWaiters = [];

  const makeWorker = (scope, info) => {
    if (!info) return null;
    const key = scope + '\n' + (info.id || info.scriptURL);
    let worker = workers.get(key);
    if (!worker) {
      const listeners = { statechange: [] };
      worker = {
        scriptURL: info.scriptURL,
        state: info.state,
        _scope: scope,
        _listeners: listeners,
        postMessage(data, transfer) {
          host().workerPostMessage(scope, worker.state, data, transfer);
        },
        addEventListener(type, fn) {
          if (typeof fn !== 'function') return;
          const list = listeners[type] || (listeners[type] = []);
          if (!list.some((e) => e.fn === fn)) list.push({ fn, handler: false });
        },
        removeEventListener(type, fn) {
          const list = listeners[type];
          if (list) listeners[type] = list.filter((e) => e.fn !== fn);
        },
      };
      Object.defineProperty(worker, 'onstatechange', {
        configurable: true, enumerable: true,
        get() {
          const entry = listeners.statechange.find((e) => e.handler);
          return entry ? entry.fn : null;
        },
        set(fn) {
          listeners.statechange =
            listeners.statechange.filter((e) => !e.handler);
          if (typeof fn === 'function') {
            listeners.statechange.push({ fn, handler: true });
          }
        },
      });
      workers.set(key, worker);
    }
    // defineProperty, not assignment: the round-R10
    // family prototype has getter-only state, and its
    // getter absorbs this own value.
    Object.defineProperty(worker, 'state', {
      value: info.state, writable: true,
      configurable: true, enumerable: true,
    });
    return worker;
  };

  const refreshRegistration = (registration, info) => {
    // defineProperty for the same getter-only reason.
    const set = (prop, value) => Object.defineProperty(
      registration, prop, {
        value, writable: true, configurable: true,
        enumerable: true,
      });
    set('scope', info.scope);
    set('installing', makeWorker(info.scope, info.installing));
    set('waiting', makeWorker(info.scope, info.waiting));
    set('active', makeWorker(info.scope, info.active));
    return registration;
  };

  const makeRegistration = (info) => {
    if (!info) return undefined;
    let registration = registrations.get(info.scope);
    if (!registration) {
      const listeners = { updatefound: [] };
      registration = {
        scope: info.scope,
        installing: null, waiting: null, active: null,
        _listeners: listeners,
        update() { return host().update(info.scope); },
        unregister() { return host().unregister(info.scope); },
        addEventListener(type, fn) {
          if (typeof fn !== 'function') return;
          const list = listeners[type] || (listeners[type] = []);
          if (!list.some((e) => e.fn === fn)) list.push({ fn, handler: false });
        },
        removeEventListener(type, fn) {
          const list = listeners[type];
          if (list) listeners[type] = list.filter((e) => e.fn !== fn);
        },
      };
      Object.defineProperty(registration, 'onupdatefound', {
        configurable: true, enumerable: true,
        get() {
          const entry = listeners.updatefound.find((e) => e.handler);
          return entry ? entry.fn : null;
        },
        set(fn) {
          listeners.updatefound =
            listeners.updatefound.filter((e) => !e.handler);
          if (typeof fn === 'function') {
            listeners.updatefound.push({ fn, handler: true });
          }
        },
      });
      registrations.set(info.scope, registration);
    }
    return refreshRegistration(registration, info);
  };
  globalThis.__pluto_sw_make_registration = (infoJson) =>
    makeRegistration(JSON.parse(infoJson));

  const refreshScope = (scope) => {
    const infoJson = host().registrationInfo(scope);
    if (!infoJson || infoJson === 'null') return null;
    return makeRegistration(JSON.parse(infoJson));
  };

  const containerListeners = { controllerchange: [], message: [] };
  const fireContainer = (type, event) => {
    event.target = container;
    event.currentTarget = container;
    for (const entry of (containerListeners[type] || []).slice()) {
      entry.fn.call(container, event);
    }
  };

  const container = {
    _controller: null,
    register(scriptURL, options) {
      const scope = options && options.scope !== undefined
        ? String(options.scope) : null;
      return host().register(String(scriptURL), scope);
    },
    async getRegistration(url) {
      const infoJson = host().getRegistration(
        url === undefined ? null : String(url));
      if (!infoJson || infoJson === 'null') return undefined;
      return makeRegistration(JSON.parse(infoJson));
    },
    async getRegistrations() {
      return JSON.parse(host().getRegistrations())
        .map((info) => makeRegistration(info));
    },
    get ready() {
      const infoJson = host().readyInfo();
      if (infoJson && infoJson !== 'null') {
        return Promise.resolve(makeRegistration(JSON.parse(infoJson)));
      }
      return new Promise((resolve) => readyWaiters.push(resolve));
    },
    get controller() {
      const infoJson = host().controllerInfo();
      if (!infoJson || infoJson === 'null') {
        container._controller = null;
        return null;
      }
      const info = JSON.parse(infoJson);
      container._controller = makeWorker(info.scope, info.worker);
      return container._controller;
    },
    startMessages() {},
    addEventListener(type, fn) {
      if (typeof fn !== 'function') return;
      const list = containerListeners[type] ||
        (containerListeners[type] = []);
      if (!list.some((e) => e.fn === fn)) list.push({ fn, handler: false });
    },
    removeEventListener(type, fn) {
      const list = containerListeners[type];
      if (list) {
        containerListeners[type] = list.filter((e) => e.fn !== fn);
      }
    },
  };
  for (const type of ['controllerchange', 'message']) {
    Object.defineProperty(container, 'on' + type, {
      configurable: true, enumerable: true,
      get() {
        const entry = containerListeners[type].find((e) => e.handler);
        return entry ? entry.fn : null;
      },
      set(fn) {
        containerListeners[type] =
          containerListeners[type].filter((e) => !e.handler);
        if (typeof fn === 'function') {
          containerListeners[type].push({ fn, handler: true });
        }
      },
    });
  }

  globalThis.__pluto_sw_client_event = function (kind, payloadJson, data) {
    const payload = payloadJson ? JSON.parse(payloadJson) : null;
    if (kind === 'controllerchange') {
      const before = container._controller;
      const after = container.controller;
      fireContainer('controllerchange', new Event('controllerchange'));
      void before; void after;
    } else if (kind === 'statechange') {
      const worker = makeWorker(payload.scope, {
        id: payload.id, scriptURL: payload.scriptURL, state: payload.state,
      });
      refreshScope(payload.scope);
      const event = new Event('statechange');
      event.target = worker;
      event.currentTarget = worker;
      for (const entry of worker._listeners.statechange.slice()) {
        entry.fn.call(worker, event);
      }
    } else if (kind === 'updatefound') {
      const registration = refreshScope(payload.scope);
      if (registration) {
        const event = new Event('updatefound');
        event.target = registration;
        event.currentTarget = registration;
        for (const entry of registration._listeners.updatefound.slice()) {
          entry.fn.call(registration, event);
        }
      }
    } else if (kind === 'ready') {
      const infoJson = host().readyInfo();
      if (infoJson && infoJson !== 'null' && readyWaiters.length) {
        const registration = makeRegistration(JSON.parse(infoJson));
        for (const resolve of readyWaiters.splice(0)) resolve(registration);
      }
    } else if (kind === 'message') {
      const event = new MessageEvent('message');
      event.data = data;
      event.origin = payload.origin || '';
      const registration = refreshScope(payload.scope);
      event.source = registration ? registration.active : null;
      fireContainer('message', event);
    }
  };

  globalThis.ServiceWorkerContainer = function ServiceWorkerContainer() {
    throw new TypeError('Illegal constructor');
  };
  globalThis.ServiceWorkerRegistration =
    function ServiceWorkerRegistration() {
      throw new TypeError('Illegal constructor');
    };
  globalThis.ServiceWorker = function ServiceWorker() {
    throw new TypeError('Illegal constructor');
  };
  if (globalThis.navigator) {
    globalThis.navigator.serviceWorker = container;
  }
})();
"#;

/// Install `navigator.serviceWorker` + `caches` in the page
/// realm. Called from `install_bindings` after
/// `install_permissions` (navigator exists) and
/// `install_worker` (MessageEvent exists).
pub fn install_service_worker<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    sw_tx: mpsc::Sender<SwClientEvent>,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let pending: Object = ctx.eval("new Map()").map_err(|e| e.to_string())?;
    reg.set("swPending", pending)
        .map_err(|e| format!("swPending map: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

    // register(scriptURL, scopeOrNull) -> Promise<Registration>
    {
        let b = Rc::clone(bindings);
        let sw_tx = sw_tx.clone();
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  script_url: String,
                  scope: Value<'js>|
                  -> rquickjs::Result<Value<'js>> {
                let scope = scope.as_string().and_then(|s| s.to_string().ok());
                let (promise, resolve, reject) = ctx.promise()?;
                let reject_with =
                    |ctx: &Ctx<'js>, name: &str, msg: &str| -> rquickjs::Result<Value<'js>> {
                        let err: Value = ctx.eval(format!(
                        "(() => {{ const e = new Error({msg:?}); e.name = {name:?}; return e; }})()"
                    ))?;
                        let _: Value = reject.call((err,))?;
                        Ok(promise.clone().into_value())
                    };
                let (doc_url, base) = document_urls(&b);
                let Some(script) = resolve_against(&base, &script_url) else {
                    return reject_with(
                        &ctx,
                        "TypeError",
                        "service worker script URL could not be parsed",
                    );
                };
                if !script.starts_with("http://") && !script.starts_with("https://") {
                    return reject_with(
                        &ctx,
                        "TypeError",
                        "service worker script URL must be http(s)",
                    );
                }
                if !Origin::from_url(&script).is_same_origin(&Origin::from_url(&doc_url)) {
                    return reject_with(
                        &ctx,
                        "SecurityError",
                        "service worker script is not same-origin with the document",
                    );
                }
                let scope = match scope {
                    Some(scope) => match resolve_against(&base, &scope) {
                        Some(resolved) => {
                            if !Origin::from_url(&resolved)
                                .is_same_origin(&Origin::from_url(&doc_url))
                            {
                                return reject_with(
                                    &ctx,
                                    "SecurityError",
                                    "service worker scope is not same-origin with the document",
                                );
                            }
                            Some(resolved)
                        }
                        None => {
                            return reject_with(
                                &ctx,
                                "TypeError",
                                "service worker scope URL could not be parsed",
                            );
                        }
                    },
                    None => None,
                };
                let Some(backend) = bypass_backend(&b) else {
                    return reject_with(
                        &ctx,
                        "TypeError",
                        "no fetch backend attached; service worker cannot register",
                    );
                };
                let manager = Arc::clone(&b.borrow().sw_manager);
                let id = next_op_id(&b);
                store_pending(&ctx, &b, id, resolve, reject, "register")?;
                let sw_tx = sw_tx.clone();
                std::thread::Builder::new()
                    .name("pluto-sw-register".to_string())
                    .spawn(move || {
                        let (ok, payload) =
                            match manager.register(&backend, &script, scope.as_deref()) {
                                Ok(info) => (true, info.to_json().to_string()),
                                Err(e) => (
                                    false,
                                    serde_json::json!({
                                        "name": e.name, "message": e.message
                                    })
                                    .to_string(),
                                ),
                            };
                        let _ = sw_tx.send(SwClientEvent::OpResult { id, ok, payload });
                    })
                    .ok();
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("swHost.register: {e}"))?;
        host.set("register", f)
            .map_err(|e| format!("swHost.register: {e}"))?;
    }

    // update(scope) -> Promise<Registration>
    {
        let b = Rc::clone(bindings);
        let sw_tx = sw_tx.clone();
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, scope: String| -> rquickjs::Result<Value<'js>> {
                let (promise, resolve, reject) = ctx.promise()?;
                let manager = Arc::clone(&b.borrow().sw_manager);
                let backend = bypass_backend(&b);
                let id = next_op_id(&b);
                store_pending(&ctx, &b, id, resolve, reject, "update")?;
                let sw_tx = sw_tx.clone();
                std::thread::Builder::new()
                    .name("pluto-sw-update".to_string())
                    .spawn(move || {
                        let (ok, payload) = match manager.update(&scope, backend.as_ref()) {
                            Ok(info) => (true, info.to_json().to_string()),
                            Err(e) => (
                                false,
                                serde_json::json!({
                                    "name": e.name, "message": e.message
                                })
                                .to_string(),
                            ),
                        };
                        let _ = sw_tx.send(SwClientEvent::OpResult { id, ok, payload });
                    })
                    .ok();
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("swHost.update: {e}"))?;
        host.set("update", f)
            .map_err(|e| format!("swHost.update: {e}"))?;
    }

    // unregister(scope) -> Promise<boolean>
    {
        let b = Rc::clone(bindings);
        let sw_tx = sw_tx.clone();
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, scope: String| -> rquickjs::Result<Value<'js>> {
                let (promise, resolve, reject) = ctx.promise()?;
                let manager = Arc::clone(&b.borrow().sw_manager);
                let id = next_op_id(&b);
                store_pending(&ctx, &b, id, resolve, reject, "unregister")?;
                let removed = manager.unregister(&scope);
                let _ = sw_tx.send(SwClientEvent::OpResult {
                    id,
                    ok: true,
                    payload: removed.to_string(),
                });
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("swHost.unregister: {e}"))?;
        host.set("unregister", f)
            .map_err(|e| format!("swHost.unregister: {e}"))?;
    }

    // Synchronous info reads (the shim wraps them in promises
    // where the spec is async).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(ctx.clone(), move |url: Value<'js>| -> String {
            let (doc_url, base) = document_urls(&b);
            let target = url
                .as_string()
                .and_then(|s| s.to_string().ok())
                .and_then(|u| resolve_against(&base, &u))
                .unwrap_or(doc_url);
            let manager = Arc::clone(&b.borrow().sw_manager);
            match manager.registration_for_url(&target) {
                Some(info) => info.to_json().to_string(),
                None => "null".to_string(),
            }
        })
        .map_err(|e| format!("swHost.getRegistration: {e}"))?;
        host.set("getRegistration", f)
            .map_err(|e| format!("swHost.getRegistration: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(ctx.clone(), move || -> String {
            let manager = Arc::clone(&b.borrow().sw_manager);
            let infos: Vec<serde_json::Value> = manager
                .all_registrations()
                .iter()
                .map(|info| info.to_json())
                .collect();
            serde_json::Value::Array(infos).to_string()
        })
        .map_err(|e| format!("swHost.getRegistrations: {e}"))?;
        host.set("getRegistrations", f)
            .map_err(|e| format!("swHost.getRegistrations: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(ctx.clone(), move |scope: String| -> String {
            let manager = Arc::clone(&b.borrow().sw_manager);
            match manager
                .all_registrations()
                .into_iter()
                .find(|info| info.scope == scope)
            {
                Some(info) => info.to_json().to_string(),
                None => "null".to_string(),
            }
        })
        .map_err(|e| format!("swHost.registrationInfo: {e}"))?;
        host.set("registrationInfo", f)
            .map_err(|e| format!("swHost.registrationInfo: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(ctx.clone(), move || -> String {
            let (doc_url, _) = document_urls(&b);
            let manager = Arc::clone(&b.borrow().sw_manager);
            match manager.ready_registration(&doc_url) {
                Some(info) => info.to_json().to_string(),
                None => "null".to_string(),
            }
        })
        .map_err(|e| format!("swHost.readyInfo: {e}"))?;
        host.set("readyInfo", f)
            .map_err(|e| format!("swHost.readyInfo: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(ctx.clone(), move || -> String {
            let (doc_url, _) = document_urls(&b);
            let (manager, tab_id) = {
                let state = b.borrow();
                (Arc::clone(&state.sw_manager), state.sw_tab_id)
            };
            // The scope is needed for the shim's worker cache;
            // recover it from the matching registration.
            match manager.controller_for(tab_id, &doc_url) {
                Some(worker) => {
                    let scope = manager
                        .registration_for_url(&doc_url)
                        .map(|info| info.scope)
                        .unwrap_or_default();
                    serde_json::json!({
                        "scope": scope,
                        "worker": {
                            "id": worker.id,
                            "scriptURL": worker.script_url,
                            "state": worker.state.as_str(),
                        },
                    })
                    .to_string()
                }
                None => "null".to_string(),
            }
        })
        .map_err(|e| format!("swHost.controllerInfo: {e}"))?;
        host.set("controllerInfo", f)
            .map_err(|e| format!("swHost.controllerInfo: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  scope: String,
                  state: String,
                  data: Value<'js>,
                  transfer: Opt<Value<'js>>|
                  -> rquickjs::Result<()> {
                let cloned = clone_from_js(&ctx, &data)
                    .map_err(|m| throw_dom(&ctx, "DataCloneError", &m))?;
                detach_transfers(&ctx, transfer.0.as_ref())?;
                let (manager, tab_id) = {
                    let state = b.borrow();
                    (Arc::clone(&state.sw_manager), state.sw_tab_id)
                };
                manager.post_to_worker(&scope, &state, tab_id, cloned);
                Ok(())
            },
        )
        .map_err(|e| format!("swHost.workerPostMessage: {e}"))?;
        host.set("workerPostMessage", f)
            .map_err(|e| format!("swHost.workerPostMessage: {e}"))?;
    }
    reg.set("swHost", host)
        .map_err(|e| format!("install swHost: {e}"))?;

    ctx.eval::<(), _>(PAGE_SHIM_JS)
        .map_err(|e| format!("service worker page shim: {e}"))?;

    // caches (origin from the document at call time; add/
    // addAll ride the bypass fetch so the worker never
    // intercepts its own cache fill).
    {
        let b = Rc::clone(bindings);
        let sw_tx = sw_tx.clone();
        let bypass_fetch = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, url: String| -> rquickjs::Result<Value<'js>> {
                let (promise, resolve, reject) = ctx.promise()?;
                let Some(backend) = bypass_backend(&b) else {
                    let err: Value =
                        ctx.eval("new TypeError('cache add: no fetch backend attached')")?;
                    let _: Value = reject.call((err,))?;
                    return Ok(promise.into_value());
                };
                let id = next_op_id(&b);
                store_pending(&ctx, &b, id, resolve, reject, "bypass")?;
                let sw_tx = sw_tx.clone();
                std::thread::Builder::new()
                    .name("pluto-sw-cache-add".to_string())
                    .spawn(move || {
                        let terminate = AtomicBool::new(false);
                        let result = fetch_blocking_with_headers(
                            &backend,
                            0x5eed,
                            id,
                            &url,
                            RequestMode::Cors,
                            &terminate,
                            vec![("cache-control".to_string(), "no-cache".to_string())],
                        )
                        .map(|(status, status_text, headers, body)| FetchResponse {
                            status,
                            status_text,
                            headers,
                            body,
                            response_type: ResponseType::Basic,
                        });
                        let _ = sw_tx.send(SwClientEvent::BypassFetch { id, result });
                    })
                    .ok();
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("cache bypass fetch: {e}"))?;
        let make_request: Function = ctx
            .eval("(url) => new Request(url)")
            .map_err(|e| format!("cache makeRequest: {e}"))?;
        let b2 = Rc::clone(bindings);
        install_caches(
            ctx,
            ManagerSource::Page(Rc::clone(bindings)),
            CacheOrigin::Page(Rc::clone(bindings)),
            move |ctx: &Ctx<'js>, entry: &CachedResponseData| {
                let response = FetchResponse {
                    status: entry.status,
                    status_text: entry.status_text.clone(),
                    headers: entry.headers.clone(),
                    body: entry.body.clone(),
                    response_type: ResponseType::Basic,
                };
                crate::bindings::fetch::make_response(ctx, &b2, &response, &entry.url, false)
                    .map(Value::from)
            },
            bypass_fetch,
            make_request,
        )?;
    }
    Ok(())
}

/// `(document_url, effective_base_url)` for resolution.
fn document_urls(bindings: &Rc<RefCell<BindingState>>) -> (String, String) {
    match host_of(bindings) {
        Ok(host) => {
            let host = host.borrow();
            let doc = host.document_url().unwrap_or_default();
            let base = host.effective_base_url().unwrap_or_else(|| doc.clone());
            (doc, base)
        }
        Err(_) => (String::new(), String::new()),
    }
}

fn resolve_against(base: &str, url: &str) -> Option<String> {
    if let Ok(parsed) = url::Url::parse(url) {
        return Some(parsed.to_string());
    }
    url::Url::parse(base)
        .ok()?
        .join(url)
        .ok()
        .map(|u| u.to_string())
}

/// The backend service-worker-internal fetches ride: the
/// engine's bypass backend when attached, else the page fetch
/// backend (tests, where interception is manager-direct).
fn bypass_backend(bindings: &Rc<RefCell<BindingState>>) -> Option<Arc<dyn FetchBackend>> {
    let state = bindings.borrow();
    state
        .sw_bypass_backend
        .clone()
        .or_else(|| state.fetch_backend.clone())
}

fn next_op_id(bindings: &Rc<RefCell<BindingState>>) -> u64 {
    let mut state = bindings.borrow_mut();
    let id = state.next_sw_op_id;
    state.next_sw_op_id += 1;
    state.sw_ops_pending += 1;
    id
}

/// Park a promise's halves in the registry until the manager
/// event lands. `kind`: register/update/unregister/bypass.
fn store_pending<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    id: u64,
    resolve: Function<'js>,
    reject: Function<'js>,
    kind: &str,
) -> rquickjs::Result<()> {
    let _ = bindings;
    let entry = Object::new(ctx.clone())?;
    entry.set("resolve", resolve)?;
    entry.set("reject", reject)?;
    entry.set("kind", kind)?;
    let map = registry_map(ctx, "swPending")?;
    map_set(ctx, &map, id, Value::from(entry))
}

/// Dispatch one manager → client event into the page realm
/// (called from `TabJs`'s Networking task).
pub fn dispatch_sw_client_event<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    event: SwClientEvent,
) -> rquickjs::Result<()> {
    match event {
        SwClientEvent::OpResult { id, ok, payload } => {
            {
                let mut state = bindings.borrow_mut();
                state.sw_ops_pending = state.sw_ops_pending.saturating_sub(1);
            }
            let map = registry_map(ctx, "swPending")?;
            let entry = map_get(ctx, &map, id)?;
            map_delete(ctx, &map, id);
            let Some(entry) = entry.as_object() else {
                return Ok(());
            };
            let kind: String = entry.get("kind").unwrap_or_default();
            if ok {
                let resolve: Function = entry.get("resolve")?;
                let value: Value = match kind.as_str() {
                    "register" | "update" => {
                        let make: Function = ctx.globals().get("__pluto_sw_make_registration")?;
                        make.call((payload,))?
                    }
                    "unregister" => js(ctx, payload == "true"),
                    _ => js_null(ctx),
                };
                let _: Value = resolve.call((value,))?;
            } else {
                let reject: Function = entry.get("reject")?;
                let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap_or_default();
                let name = parsed["name"].as_str().unwrap_or("TypeError");
                let message = parsed["message"]
                    .as_str()
                    .unwrap_or("service worker operation failed");
                let err: Value = ctx.eval(format!(
                    "(() => {{ const e = new Error({message:?}); e.name = {name:?}; return e; }})()"
                ))?;
                let _: Value = reject.call((err,))?;
            }
            Ok(())
        }
        SwClientEvent::BypassFetch { id, result } => {
            {
                let mut state = bindings.borrow_mut();
                state.sw_ops_pending = state.sw_ops_pending.saturating_sub(1);
            }
            let map = registry_map(ctx, "swPending")?;
            let entry = map_get(ctx, &map, id)?;
            map_delete(ctx, &map, id);
            let Some(entry) = entry.as_object() else {
                return Ok(());
            };
            match result {
                Ok(response) => {
                    let resolve: Function = entry.get("resolve")?;
                    let url = String::new();
                    let obj = crate::bindings::fetch::make_response(
                        ctx, bindings, &response, &url, false,
                    )?;
                    let _: Value = resolve.call((Value::from(obj),))?;
                }
                Err(message) => {
                    let reject: Function = entry.get("reject")?;
                    let err: Value = ctx.eval(format!("new TypeError({message:?})"))?;
                    let _: Value = reject.call((err,))?;
                }
            }
            Ok(())
        }
        SwClientEvent::ControllerChange => {
            call_client_event(ctx, "controllerchange", None, js_null(ctx))
        }
        SwClientEvent::StateChange {
            scope,
            worker_id,
            script_url,
            state,
        } => call_client_event(
            ctx,
            "statechange",
            Some(
                serde_json::json!({
                    "scope": scope,
                    "id": worker_id,
                    "scriptURL": script_url,
                    "state": state.as_str(),
                })
                .to_string(),
            ),
            js_null(ctx),
        ),
        SwClientEvent::UpdateFound { scope } => call_client_event(
            ctx,
            "updatefound",
            Some(serde_json::json!({ "scope": scope }).to_string()),
            js_null(ctx),
        ),
        SwClientEvent::Ready { scope } => call_client_event(
            ctx,
            "ready",
            Some(serde_json::json!({ "scope": scope }).to_string()),
            js_null(ctx),
        ),
        SwClientEvent::Message { data, scope } => {
            let origin = Origin::from_url(&scope).serialize();
            call_client_event(
                ctx,
                "message",
                Some(serde_json::json!({ "scope": scope, "origin": origin }).to_string()),
                clone_to_js(ctx, &data)?,
            )
        }
    }
}

fn call_client_event<'js>(
    ctx: &Ctx<'js>,
    kind: &str,
    payload: Option<String>,
    data: Value<'js>,
) -> rquickjs::Result<()> {
    let f: Function = ctx.globals().get("__pluto_sw_client_event")?;
    let payload_value: Value = match payload {
        Some(payload) => js(ctx, payload),
        None => js_null(ctx),
    };
    let _: Value = f.call((kind, payload_value, data))?;
    Ok(())
}

/// True while a page-started service worker operation
/// (register/update/unregister/cache-add) is outstanding —
/// the tab loop's idle check.
pub fn sw_ops_pending(bindings: &Rc<RefCell<BindingState>>) -> bool {
    bindings.borrow().sw_ops_pending > 0
}

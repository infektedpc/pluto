//! The wasmtime extension host (Record 148, M10 Rec 11).
//!
//! One `ExtensionHost` owns a wasmtime `Engine` (fuel +
//! epoch interruption on, component model on) and one `Store`
//! per loaded extension. Each store holds its own `HostState`
//! (extension id, locked-down `WasiCtx`, `ResourceTable`, the
//! tab provider, and the last popup tree the guest pushed).
//!
//! Sandboxing, stated plainly:
//! - **Fuel**: every guest call gets a fixed fuel budget
//!   (`DEFAULT_FUEL_PER_CALL`); a looping extension traps with
//!   fuel exhausted instead of freezing the thread.
//! - **Epoch**: the engine has epoch interruption on. Fuel is
//!   the per-call bound; the epoch is the watchdog bound — the
//!   browser ticks it from a watchdog thread and a guest that
//!   outlives its epoch deadline traps. `tick_epoch()` is the
//!   tick; the host does not spawn a thread of its own.
//! - **Memory**: `StoreLimits` caps linear memory at 16 MiB per
//!   extension (plus small instance/table caps).
//! - **WASI**: linked, but the `WasiCtx` is the default
//!   locked-down one — stdin closed, stdout/stderr sink, no env,
//!   no args, no preopened directories, sockets denied. An
//!   extension gets zero ambient authority unless a later slice
//!   grants a capability.
//! - **Capability-gated linker**: `tabs`, `ui`, `archive`,
//!   and `identity` are linked
//!   into an extension's `Linker` only when the manifest's
//!   permissions include them. An extension that imports `tabs`
//!   without the permission cannot instantiate at all —
//!   instantiation fails, it does not fail at first use.
//!
//! The host API is synchronous: wasmtime's async calls run on a
//! current-thread tokio runtime owned by the host, so the
//! (synchronous) browser shell can call it from a terminal
//! command without async plumbing of its own.

use crate::manifest::{Capabilities, ExtensionManifest, ManifestError, verify_extension};
use crate::popup::{NativeWidget, PopupError, map_popup};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use wasmtime::component::{ResourceTable, bindgen};
use wasmtime::{Config, Engine, Store, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

bindgen!({
    path: "wit/browser.wit",
    world: "browser-extension",
    imports: { default: async },
    exports: { default: async },
});

/// Re-export the generated `ui` types so `popup.rs` and the
/// shell can name them without re-running bindgen.
pub use pluto::browser::ui;

#[derive(Debug, Error)]
pub enum HostError {
    #[error("manifest/signature: {0}")]
    Manifest(#[from] ManifestError),
    #[error("popup: {0}")]
    Popup(#[from] PopupError),
    #[error("wasmtime: {0}")]
    Wasmtime(#[from] wasmtime::Error),
    #[error("no extension loaded with id {0:?}")]
    NotLoaded(String),
    #[error("guest call failed: {0}")]
    GuestCall(String),
}

/// Fuel budget per guest call. wasmtime fuel is roughly one
/// unit per wasm instruction; 5M is far above what a popup
/// render needs and far below "freeze the thread".
pub const DEFAULT_FUEL_PER_CALL: u64 = 5_000_000;

/// Per-extension linear-memory cap.
pub const MAX_EXTENSION_MEMORY: usize = 16 * 1024 * 1024;

/// One tab, as the extension sees it — a plain record, never a
/// live handle into browser state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub active: bool,
}

/// The browser side of the `tabs` interface. The host never
/// touches browser state directly; it calls this trait, and the
/// browser shell (or a test fake) implements it. `create_tab`
/// really opens a tab in the shell implementation — there is no
/// "not wired" arm in the real provider.
pub trait TabProvider: Send + Sync {
    fn active_tab(&self) -> Option<TabInfo>;
    fn list_tabs(&self) -> Vec<TabInfo>;
    fn create_tab(&self, url: &str) -> Result<TabInfo, String>;
}

/// An in-memory tab provider for tests and the `pluto-ext`
/// CLI: starts with one tab, `create_tab` appends and
/// activates the new tab.
#[derive(Debug, Default)]
pub struct MemoryTabs {
    tabs: Mutex<Vec<TabInfo>>,
    next_id: Mutex<u64>,
}

impl MemoryTabs {
    pub fn new(first_url: &str, first_title: &str) -> Self {
        Self {
            tabs: Mutex::new(vec![TabInfo {
                id: 1,
                url: first_url.to_string(),
                title: first_title.to_string(),
                active: true,
            }]),
            next_id: Mutex::new(2),
        }
    }
}

impl TabProvider for MemoryTabs {
    fn active_tab(&self) -> Option<TabInfo> {
        self.tabs
            .lock()
            .ok()?
            .iter()
            .find(|t| t.active)
            .cloned()
    }

    fn list_tabs(&self) -> Vec<TabInfo> {
        self.tabs.lock().map(|t| t.clone()).unwrap_or_default()
    }

    fn create_tab(&self, url: &str) -> Result<TabInfo, String> {
        if url.is_empty() {
            return Err("empty URL".to_string());
        }
        let mut tabs = self.tabs.lock().map_err(|e| e.to_string())?;
        let mut next = self.next_id.lock().map_err(|e| e.to_string())?;
        for tab in tabs.iter_mut() {
            tab.active = false;
        }
        let tab = TabInfo {
            id: *next,
            url: url.to_string(),
            title: url.to_string(),
            active: true,
        };
        *next += 1;
        tabs.push(tab.clone());
        Ok(tab)
    }
}

/// One subresource asset in a captured page (Record 172).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedAsset {
    pub url: String,
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// A captured live page (Record 172, M10 Rec 12): serialised
/// post-JS DOM, title, URL, capture timestamp, and the
/// subresource assets the renderer held in memory. Omits
/// shadow-root contents, canvas bitmaps, iframe documents,
/// and computed styles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSnapshot {
    pub url: String,
    pub title: String,
    pub serialized_html: String,
    pub assets: Vec<CapturedAsset>,
    pub captured_at_unix_ms: u64,
}

/// The browser side of the `archive` interface (Record 172).
/// Linked only when the signed manifest asks for the
/// `archive` permission — an extension without it cannot
/// instantiate against the interface at all.
pub trait ArchiveProvider: Send + Sync {
    fn capture_active_tab(&self) -> Result<PageSnapshot, String>;
    fn post_json(
        &self,
        url: &str,
        bearer_token: &str,
        json_body: &str,
    ) -> Result<String, String>;
}

/// The default provider when the host was given none: every
/// call is an honest error, never a fabricated snapshot.
#[derive(Debug, Default)]
pub struct DenyArchive;

impl ArchiveProvider for DenyArchive {
    fn capture_active_tab(&self) -> Result<PageSnapshot, String> {
        Err("this host provides no tab capture".to_string())
    }

    fn post_json(
        &self,
        _url: &str,
        _bearer_token: &str,
        _json_body: &str,
    ) -> Result<String, String> {
        Err("this host provides no vault upload".to_string())
    }
}

/// One User-Agent profile in the host's catalog, as the
/// extension sees it. `section` groups profiles in the popup
/// ("Default" / "Desktop" / "Mobile" in the first-party
/// catalog); `active` marks the currently selected profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UaProfileInfo {
    pub key: String,
    pub label: String,
    pub section: String,
    pub active: bool,
}

/// The browser's current identity state: active profile key,
/// the per-domain override and random-mode switches, the
/// current tab's domain, and the User-Agent string actually
/// being sent right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityState {
    pub active_key: String,
    pub override_for_domain: bool,
    pub random_mode: bool,
    pub current_domain: String,
    pub current_ua: String,
}

/// The browser side of the `identity` interface (User-Agent
/// switching). Linked only when the signed manifest asks for
/// the `identity` permission — an extension without it cannot
/// instantiate against the interface at all. The host owns
/// the catalog and the wire User-Agent; setters return a
/// human-readable confirmation, and an unknown key (or any
/// other refusal) is an honest error, never a silent no-op.
pub trait IdentityProvider: Send + Sync {
    fn profiles(&self) -> Vec<UaProfileInfo>;
    fn state(&self) -> IdentityState;
    fn set_active(&self, key: &str) -> Result<String, String>;
    fn set_override_for_domain(&self, enabled: bool) -> Result<String, String>;
    fn set_random_mode(&self, enabled: bool) -> Result<String, String>;
    fn open_preferences(&self) -> Result<String, String>;
}

/// The default provider when the host was given none: no
/// profiles, an empty state, and every setter an honest
/// error — never a fabricated switch.
#[derive(Debug, Default)]
pub struct DenyIdentity;

impl IdentityProvider for DenyIdentity {
    fn profiles(&self) -> Vec<UaProfileInfo> {
        Vec::new()
    }

    fn state(&self) -> IdentityState {
        IdentityState::default()
    }

    fn set_active(&self, _key: &str) -> Result<String, String> {
        Err("this host provides no User-Agent switching".to_string())
    }

    fn set_override_for_domain(&self, _enabled: bool) -> Result<String, String> {
        Err("this host provides no User-Agent switching".to_string())
    }

    fn set_random_mode(&self, _enabled: bool) -> Result<String, String> {
        Err("this host provides no User-Agent switching".to_string())
    }

    fn open_preferences(&self) -> Result<String, String> {
        Err("this host provides no identity preferences".to_string())
    }
}

/// POST JSON to a loopback HTTP endpoint (Record 172): the
/// vault is a localhost service, so `post-json` is restricted
/// to plain HTTP on 127.0.0.1 / localhost / [::1] — an
/// extension gets no general network egress. Returns the
/// response body on 2xx; anything else is an error carrying
/// the status and body.
pub fn post_json_loopback(
    url: &str,
    bearer_token: &str,
    json_body: &str,
) -> Result<String, String> {
    use std::io::{Read, Write};
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("post-json: only http:// loopback URLs are allowed, got {url:?}"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(stripped) = authority.strip_prefix("[::1]") {
        ("::1", stripped.strip_prefix(':').unwrap_or("80"))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, p),
            None => (authority, "80"),
        }
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err(format!(
            "post-json: host {host:?} is not loopback — extensions may only post to a local vault"
        ));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| format!("post-json: bad port in {url:?}"))?;
    let mut stream = std::net::TcpStream::connect((host, port))
        .map_err(|e| format!("post-json: cannot connect to {authority}: {e}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(30)))
        .ok();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {bearer_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
        json_body.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("post-json: write failed: {e}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("post-json: read failed: {e}"))?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "post-json: malformed HTTP response".to_string())?;
    let status: u32 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "post-json: malformed HTTP status line".to_string())?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err(format!("post-json: vault answered HTTP {status}: {body}"))
    }
}

/// Minimal chunked-transfer decoder for `post_json_loopback`.
fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size_line.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let take = size.min(after.len());
        out.push_str(&after[..take]);
        rest = after[take..].strip_prefix("\r\n").unwrap_or(&after[take..]);
    }
    out
}

struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    limiter: wasmtime::StoreLimits,
    tabs: Arc<dyn TabProvider>,
    archive: Arc<dyn ArchiveProvider>,
    identity: Arc<dyn IdentityProvider>,
    /// The last popup tree the guest pushed, raw nodes.
    popup: Arc<Mutex<Option<Vec<ui::UiNode>>>>,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl pluto::browser::tabs::Host for HostState {
    async fn get_active(&mut self) -> Option<pluto::browser::tabs::TabInfo> {
        self.tabs.active_tab().map(|t| pluto::browser::tabs::TabInfo {
            id: t.id,
            url: t.url,
            title: t.title,
            active: t.active,
        })
    }

    async fn list_tabs(&mut self) -> Vec<pluto::browser::tabs::TabInfo> {
        self.tabs
            .list_tabs()
            .into_iter()
            .map(|t| pluto::browser::tabs::TabInfo {
                id: t.id,
                url: t.url,
                title: t.title,
                active: t.active,
            })
            .collect()
    }

    async fn create(
        &mut self,
        url: String,
    ) -> Result<pluto::browser::tabs::TabInfo, String> {
        self.tabs.create_tab(&url).map(|t| {
            pluto::browser::tabs::TabInfo {
                id: t.id,
                url: t.url,
                title: t.title,
                active: t.active,
            }
        })
    }
}

impl pluto::browser::ui::Host for HostState {
    async fn render_popup(&mut self, nodes: Vec<ui::UiNode>) {
        if let Ok(mut popup) = self.popup.lock() {
            *popup = Some(nodes);
        }
    }
}

impl pluto::browser::archive::Host for HostState {
    async fn capture_active_tab(
        &mut self,
    ) -> Result<pluto::browser::archive::PageSnapshot, String> {
        self.archive.capture_active_tab().map(|snap| {
            pluto::browser::archive::PageSnapshot {
                url: snap.url,
                title: snap.title,
                serialized_html: snap.serialized_html,
                assets: snap
                    .assets
                    .into_iter()
                    .map(|a| pluto::browser::archive::CapturedAsset {
                        url: a.url,
                        mime_type: a.mime_type,
                        data: a.data,
                    })
                    .collect(),
                captured_at_unix_ms: snap.captured_at_unix_ms,
            }
        })
    }

    async fn post_json(
        &mut self,
        url: String,
        bearer_token: String,
        json_body: String,
    ) -> Result<String, String> {
        self.archive.post_json(&url, &bearer_token, &json_body)
    }
}

impl pluto::browser::identity::Host for HostState {
    async fn list_profiles(&mut self) -> Vec<pluto::browser::identity::UaProfile> {
        self.identity
            .profiles()
            .into_iter()
            .map(|p| pluto::browser::identity::UaProfile {
                key: p.key,
                label: p.label,
                section: p.section,
                active: p.active,
            })
            .collect()
    }

    async fn get_state(&mut self) -> pluto::browser::identity::IdentityState {
        let state = self.identity.state();
        pluto::browser::identity::IdentityState {
            active_key: state.active_key,
            override_for_domain: state.override_for_domain,
            random_mode: state.random_mode,
            current_domain: state.current_domain,
            current_ua: state.current_ua,
        }
    }

    async fn set_active(&mut self, key: String) -> Result<String, String> {
        self.identity.set_active(&key)
    }

    async fn set_override_for_domain(
        &mut self,
        enabled: bool,
    ) -> Result<String, String> {
        self.identity.set_override_for_domain(enabled)
    }

    async fn set_random_mode(&mut self, enabled: bool) -> Result<String, String> {
        self.identity.set_random_mode(enabled)
    }

    async fn open_preferences(&mut self) -> Result<String, String> {
        self.identity.open_preferences()
    }
}

struct LoadedExtension {
    manifest: ExtensionManifest,
    bindings: BrowserExtension,
    store: Store<HostState>,
}

/// The extension host. Single-threaded by construction: the
/// wasmtime `Store`s live here and are only touched on the
/// thread that calls `load` / `dispatch_ui_event` (the browser
/// shell thread, or a test thread).
pub struct ExtensionHost {
    rt: tokio::runtime::Runtime,
    engine: Engine,
    loaded: HashMap<String, LoadedExtension>,
    fuel_per_call: u64,
}

impl ExtensionHost {
    pub fn new() -> Result<Self, HostError> {
        Self::with_fuel(DEFAULT_FUEL_PER_CALL)
    }

    /// Test hook: build a host with a custom per-call fuel
    /// budget (a budget of 1 proves the limiter trips).
    pub fn with_fuel(fuel_per_call: u64) -> Result<Self, HostError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| HostError::GuestCall(format!("cannot start host runtime: {e}")))?;
        Ok(Self {
            rt,
            engine,
            loaded: HashMap::new(),
            fuel_per_call,
        })
    }

    /// The watchdog tick: advance the engine epoch. A guest
    /// call whose epoch deadline has passed traps. The browser
    /// runs this from its watchdog thread; tests call it
    /// directly.
    pub fn tick_epoch(&self) {
        self.engine.increment_epoch();
    }

    /// Fuel left in an extension's store after its last call
    /// (None when the extension is not loaded).
    pub fn fuel_remaining(&mut self, id: &str) -> Option<u64> {
        self.loaded
            .get_mut(id)
            .and_then(|ext| ext.store.get_fuel().ok())
    }

    /// Load, verify, instantiate, and run `on-load` for the
    /// extension in `dir`. Returns the extension id. An
    /// unsigned, tampered, or over-permissioned extension fails
    /// here and is never registered.
    pub fn load(
        &mut self,
        dir: &Path,
        tabs: Arc<dyn TabProvider>,
    ) -> Result<String, HostError> {
        self.load_full(
            dir,
            tabs,
            Arc::new(DenyArchive),
            Arc::new(DenyIdentity),
        )
    }

    /// Like [`ExtensionHost::load`], with a real capture /
    /// vault-upload provider for extensions whose signed
    /// manifest asks for the `archive` permission (Record 172).
    pub fn load_with_archive(
        &mut self,
        dir: &Path,
        tabs: Arc<dyn TabProvider>,
        archive: Arc<dyn ArchiveProvider>,
    ) -> Result<String, HostError> {
        self.load_full(dir, tabs, archive, Arc::new(DenyIdentity))
    }

    /// Like [`ExtensionHost::load`], with a real User-Agent
    /// identity provider for extensions whose signed manifest
    /// asks for the `identity` permission.
    pub fn load_with_identity(
        &mut self,
        dir: &Path,
        tabs: Arc<dyn TabProvider>,
        identity: Arc<dyn IdentityProvider>,
    ) -> Result<String, HostError> {
        self.load_full(dir, tabs, Arc::new(DenyArchive), identity)
    }

    /// Load with every provider explicit. Providers for
    /// interfaces the manifest did not grant are never linked
    /// (see `linker_for`), so passing a real one for an
    /// ungranted interface grants nothing.
    pub fn load_full(
        &mut self,
        dir: &Path,
        tabs: Arc<dyn TabProvider>,
        archive: Arc<dyn ArchiveProvider>,
        identity: Arc<dyn IdentityProvider>,
    ) -> Result<String, HostError> {
        let verified = verify_extension(dir)?;
        let manifest = verified.manifest;
        let id = manifest.extension.id.clone();
        let caps = manifest.capabilities()?;
        if self.loaded.contains_key(&id) {
            return Err(HostError::GuestCall(format!(
                "extension {id:?} is already loaded"
            )));
        }
        let component =
            wasmtime::component::Component::new(&self.engine, &verified.wasm_bytes)?;
        let linker = self.linker_for(&caps)?;
        let popup: Arc<Mutex<Option<Vec<ui::UiNode>>>> =
            Arc::new(Mutex::new(None));
        let state = HostState {
            // Locked-down by default: stdin closed, stdout/stderr
            // sink, no env, no args, no preopens, sockets denied.
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            limiter: StoreLimitsBuilder::new()
                .memory_size(MAX_EXTENSION_MEMORY)
                .table_elements(10_000)
                .instances(4)
                .tables(4)
                .memories(2)
                .build(),
            tabs,
            archive,
            identity,
            popup: Arc::clone(&popup),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limiter);
        // Fuel and the epoch deadline go on BEFORE instantiation:
        // a store with fuel unset has zero fuel, so instantiating
        // first would trap with "all fuel consumed" before
        // on-load ever ran. Every guest call gets fresh fuel and
        // a one-tick epoch deadline; the watchdog tick (or the
        // next call's increment) is what ends a runaway guest,
        // fuel is what ends it within a call.
        store.set_fuel(self.fuel_per_call)?;
        self.engine.increment_epoch();
        store.set_epoch_deadline(1);
        let bindings = self
            .rt
            .block_on(BrowserExtension::instantiate_async(
                &mut store, &component, &linker,
            ))?;
        store.set_fuel(self.fuel_per_call)?;
        self.engine.increment_epoch();
        store.set_epoch_deadline(1);
        let result = self
            .rt
            .block_on(bindings.call_on_load(&mut store));
        if let Err(e) = result {
            return Err(HostError::GuestCall(format!("on-load failed: {e:#}")));
        }
        self.loaded.insert(
            id.clone(),
            LoadedExtension {
                manifest,
                bindings,
                store,
            },
        );
        Ok(id)
    }

    /// The last popup the extension rendered, mapped to native
    /// widgets. `None` when it never rendered one; `Some(Err)`
    /// when the tree it pushed was malformed (and was dropped).
    pub fn popup(&self, id: &str) -> Option<Result<NativeWidget, PopupError>> {
        let ext = self.loaded.get(id)?;
        let nodes = ext.store.data().popup.lock().ok()?.clone()?;
        Some(map_popup(&nodes))
    }

    /// Dispatch a user event on a popup widget back into the
    /// guest (`on-ui-event`), refuelling first, and return the
    /// re-rendered popup — the round-trip. `Ok(None)` when the
    /// guest did not re-render.
    pub fn dispatch_ui_event(
        &mut self,
        id: &str,
        widget_id: &str,
        event_type: &str,
        value: &str,
    ) -> Result<Option<NativeWidget>, HostError> {
        let ext = self
            .loaded
            .get_mut(id)
            .ok_or_else(|| HostError::NotLoaded(id.to_string()))?;
        ext.store.set_fuel(self.fuel_per_call)?;
        self.engine.increment_epoch();
        ext.store.set_epoch_deadline(1);
        let before = ext
            .store
            .data()
            .popup
            .lock()
            .ok()
            .and_then(|p| p.clone());
        let result = self.rt.block_on(ext.bindings.call_on_ui_event(
            &mut ext.store,
            widget_id,
            event_type,
            value,
        ));
        if let Err(e) = result {
            return Err(HostError::GuestCall(format!(
                "on-ui-event failed: {e:#}"
            )));
        }
        let after = ext
            .store
            .data()
            .popup
            .lock()
            .ok()
            .and_then(|p| p.clone());
        // UiNode has no PartialEq (generated bindings); compare
        // the Debug rendering instead — a re-render that changes
        // nothing still counts as no re-render.
        let same = match (&before, &after) {
            (Some(a), Some(b)) => format!("{a:?}") == format!("{b:?}"),
            (None, None) => true,
            _ => false,
        };
        if same {
            return Ok(None);
        }
        match after {
            Some(nodes) => Ok(Some(map_popup(&nodes)?)),
            None => Ok(None),
        }
    }

    pub fn loaded_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.loaded.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn manifest(&self, id: &str) -> Option<&ExtensionManifest> {
        self.loaded.get(id).map(|ext| &ext.manifest)
    }

    /// Capability-gated linker: WASI is always linked (with the
    /// locked-down ctx above), `tabs`/`ui`/`archive`/`identity`
    /// only when granted.
    /// An ungranted interface is absent from the linker, so a
    /// component importing it fails instantiation.
    fn linker_for(
        &self,
        caps: &Capabilities,
    ) -> Result<wasmtime::component::Linker<HostState>, HostError> {
        let mut linker = wasmtime::component::Linker::new(&self.engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        if caps.tabs {
            pluto::browser::tabs::add_to_linker::<
                HostState,
                wasmtime::component::HasSelf<HostState>,
            >(&mut linker, |state| state)?;
        }
        if caps.ui {
            pluto::browser::ui::add_to_linker::<
                HostState,
                wasmtime::component::HasSelf<HostState>,
            >(&mut linker, |state| state)?;
        }
        if caps.archive {
            pluto::browser::archive::add_to_linker::<
                HostState,
                wasmtime::component::HasSelf<HostState>,
            >(&mut linker, |state| state)?;
        }
        if caps.identity {
            pluto::browser::identity::add_to_linker::<
                HostState,
                wasmtime::component::HasSelf<HostState>,
            >(&mut linker, |state| state)?;
        }
        Ok(linker)
    }
}

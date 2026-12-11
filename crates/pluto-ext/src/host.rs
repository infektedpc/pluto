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
//! - **Capability-gated linker**: `tabs` and `ui` are linked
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

struct HostState {
    wasi: WasiCtx,
    table: ResourceTable,
    limiter: wasmtime::StoreLimits,
    tabs: Arc<dyn TabProvider>,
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
    /// locked-down ctx above), `tabs`/`ui` only when granted.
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
        Ok(linker)
    }
}

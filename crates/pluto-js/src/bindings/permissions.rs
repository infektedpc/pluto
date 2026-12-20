//! `navigator.permissions` + the deferred-device stubs
//! (Stage 9 Rec 11).
//!
//! The JS surface lives here; the grant store is the
//! [`PermissionsBackend`] trait, implemented by the integration
//! wave in `pluto-browser` (profile-persisted) and by
//! [`MemoryPermissionsBackend`] here (the default: in-memory,
//! used until the browser attaches its backend, and by tests).
//!
//! # Model (report §h, W3C Permissions)
//!
//! * `navigator.permissions.query({name})` → `Promise<
//!   PermissionStatus>` with `.state ∈ {"granted", "prompt",
//!   "denied"}` and an `onchange` event. **Query never prompts
//!   and never requests** — it only reports recorded state.
//! * Unknown permission names throw `TypeError` (not a
//!   rejection) — synchronously, from `query()` itself.
//! * Permissions are per-origin, per feature. **Deny by
//!   default** for every powerful feature. `query()` for a
//!   never-asked origin returns `prompt`.
//! * There is no generic `permissions.request()` in the spec:
//!   each feature owns its request. Pluto has no prompt UI yet,
//!   so when state is `prompt` and no UI exists, the feature
//!   call FAILS — never ship a prompt that grants nothing.
//! * Persistent grants expire after ~90 days of non-visit
//!   (Joel's decision); a visit refreshes the clock.
//! * `persistent-storage` ships with the store (needed by §f):
//!   `navigator.storage.persist()` may grant it, and
//!   `persisted()` reports it.
//!
//! # Deferred device access
//!
//! Geolocation (no location provider), camera/mic (no capture
//! pipeline), notifications (no backend), MIDI, and
//! clipboard-read: the feature call fails with
//! `NotAllowedError` (`getUserMedia`,
//! `clipboard.readText`/`writeText` reject; `geolocation`
//! invokes the error callback). No device access is implemented
//! here — the stubs exist only so a page gets the honest failure
//! instead of a silent nothing. Round R12
//! (permissions_devices_family.js) presents `query()` for
//! these as `denied`, matching the failing feature call,
//! instead of this backend's raw `prompt` record; only
//! `persistent-storage` surfaces the recorded state.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use pluto_ipc::Origin;
use rquickjs::function::{Opt, This};
use rquickjs::object::{Accessor, Property};
use rquickjs::{Array, Ctx, FromJs, Function, Object, Value};

use crate::bindings::dom::host_of;
use crate::bindings::{
    BindingState, map_get, map_set, registry_map, throw_type_error, to_dom_string,
};

/// Persistent grants expire after this long without a visit to
/// the origin (Joel's decision, Stage 9 Rec 11).
pub const GRANT_TTL: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// A powerful feature, by its Permissions-registry name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionName {
    Geolocation,
    Notifications,
    Camera,
    Microphone,
    PersistentStorage,
    ClipboardRead,
    ClipboardWrite,
    Midi,
}

impl PermissionName {
    /// Parse a `query({name})` descriptor name. `None` means the
    /// name is unknown — the binding throws `TypeError`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "geolocation" => Some(Self::Geolocation),
            "notifications" => Some(Self::Notifications),
            "camera" => Some(Self::Camera),
            "microphone" => Some(Self::Microphone),
            "persistent-storage" => Some(Self::PersistentStorage),
            "clipboard-read" => Some(Self::ClipboardRead),
            "clipboard-write" => Some(Self::ClipboardWrite),
            "midi" => Some(Self::Midi),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Geolocation => "geolocation",
            Self::Notifications => "notifications",
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::PersistentStorage => "persistent-storage",
            Self::ClipboardRead => "clipboard-read",
            Self::ClipboardWrite => "clipboard-write",
            Self::Midi => "midi",
        }
    }

    /// Whether the feature's device access is deferred (report
    /// §h): no provider / pipeline / backend exists yet, so the
    /// feature call always fails even if a grant were somehow
    /// recorded. `clipboard-write` is deferred too — there is no
    /// clipboard backend at all — even though the report names
    /// only `clipboard-read` among the deferred set.
    pub fn is_device_deferred(self) -> bool {
        matches!(
            self,
            Self::Geolocation
                | Self::Notifications
                | Self::Camera
                | Self::Microphone
                | Self::ClipboardRead
                | Self::ClipboardWrite
                | Self::Midi
        )
    }
}

/// The state `query()` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    Granted,
    Prompt,
    Denied,
}

impl PermissionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Prompt => "prompt",
            Self::Denied => "denied",
        }
    }
}

/// The per-origin permission store behind
/// `navigator.permissions`. Implemented by the integration wave
/// with the profile-persisted store (`pluto-browser`); the
/// default [`MemoryPermissionsBackend`] is in-memory only.
///
/// Contract: `query` NEVER prompts and never requests — it only
/// reports recorded state, expiring a `granted` entry whose
/// origin has not been visited within [`GRANT_TTL`] back to
/// `prompt`. Grants for an opaque origin are never recorded and
/// always read as `prompt` (an opaque origin has no stable
/// identity to attach a grant to). Backends are `Send + Sync`.
pub trait PermissionsBackend: Send + Sync {
    /// The recorded state for (`origin`, `name`, `sysex`),
    /// expiring stale grants to `prompt`. `sysex` only matters
    /// for `midi` (the `query({name: "midi", sysex: true})`
    /// descriptor is a separate permission from plain `midi`).
    fn query(&self, origin: &Origin, name: PermissionName, sysex: bool) -> PermissionState;

    /// Record `state` for (`origin`, `name`, `sysex`) — the
    /// host/UI seam (and the test seam). A `granted` record
    /// starts the ~90-day clock now. Returns false when nothing
    /// was recorded (opaque origin).
    fn set_state(
        &self,
        origin: &Origin,
        name: PermissionName,
        sysex: bool,
        state: PermissionState,
    ) -> bool;

    /// Grant `persistent-storage` for `origin` (the
    /// `navigator.storage.persist()` path). Returns false when
    /// nothing was recorded (opaque origin).
    fn grant_persistent_storage(&self, origin: &Origin) -> bool;

    /// Record a visit to `origin`: refreshes the ~90-day clock
    /// on all of the origin's grants. The browser calls this on
    /// navigation; the binding never calls it.
    fn note_visit(&self, origin: &Origin);
}

/// One recorded grant: its state, when it was granted (grants
/// only), and when the origin was last visited (the expiry
/// clock).
#[derive(Debug, Clone, Copy)]
struct PermissionEntry {
    state: PermissionState,
    granted_at: Option<SystemTime>,
    last_visit: SystemTime,
}

/// The in-memory [`PermissionsBackend`]: the default until the
/// browser attaches its profile-persisted store, and the backend
/// tests use.
pub struct MemoryPermissionsBackend {
    entries: Mutex<HashMap<(String, PermissionName, bool), PermissionEntry>>,
}

impl MemoryPermissionsBackend {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Test/host seam: move an entry's clocks (e.g. to simulate
    /// a grant whose origin has not been visited for 91 days).
    /// Returns false when no entry exists.
    pub fn set_entry_times(
        &self,
        origin: &Origin,
        name: PermissionName,
        sysex: bool,
        granted_at: Option<SystemTime>,
        last_visit: SystemTime,
    ) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(&(origin.serialize(), name, sysex)) else {
            return false;
        };
        entry.granted_at = granted_at;
        entry.last_visit = last_visit;
        true
    }

    fn is_expired(entry: &PermissionEntry, now: SystemTime) -> bool {
        entry.state == PermissionState::Granted
            && now
                .duration_since(entry.last_visit)
                .map(|d| d > GRANT_TTL)
                .unwrap_or(false)
    }
}

impl Default for MemoryPermissionsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PermissionsBackend for MemoryPermissionsBackend {
    fn query(&self, origin: &Origin, name: PermissionName, sysex: bool) -> PermissionState {
        if origin.is_opaque() {
            return PermissionState::Prompt;
        }
        let entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get(&(origin.serialize(), name, sysex)) else {
            return PermissionState::Prompt;
        };
        if Self::is_expired(entry, SystemTime::now()) {
            return PermissionState::Prompt;
        }
        entry.state
    }

    fn set_state(
        &self,
        origin: &Origin,
        name: PermissionName,
        sysex: bool,
        state: PermissionState,
    ) -> bool {
        if origin.is_opaque() {
            return false;
        }
        let now = SystemTime::now();
        let mut entries = self.entries.lock().unwrap();
        entries.insert(
            (origin.serialize(), name, sysex),
            PermissionEntry {
                state,
                granted_at: if state == PermissionState::Granted {
                    Some(now)
                } else {
                    None
                },
                last_visit: now,
            },
        );
        true
    }

    fn grant_persistent_storage(&self, origin: &Origin) -> bool {
        self.set_state(
            origin,
            PermissionName::PersistentStorage,
            false,
            PermissionState::Granted,
        )
    }

    fn note_visit(&self, origin: &Origin) {
        if origin.is_opaque() {
            return;
        }
        let now = SystemTime::now();
        let mut entries = self.entries.lock().unwrap();
        for ((serialized, _, _), entry) in entries.iter_mut() {
            if *serialized == origin.serialize() {
                entry.last_visit = now;
            }
        }
    }
}

/// The document origin for permissions, from the attached fetch
/// backend (the realm-side source of the document origin).
/// `None` means no backend is attached yet.
fn document_origin(bindings: &Rc<RefCell<BindingState>>) -> Option<Origin> {
    bindings
        .borrow()
        .fetch_backend
        .as_ref()
        .and_then(|backend| backend.document_origin())
}

/// A `NotAllowedError` DOMException value (deferred device
/// features fail with this — report §h — never with a fake
/// success).
fn not_allowed_error<'js>(ctx: &Ctx<'js>, msg: &str) -> rquickjs::Result<Value<'js>> {
    let value: Value = ctx.eval(format!(
        "(() => {{ const e = new Error({msg:?}); e.name = 'NotAllowedError'; return e; }})()"
    ))?;
    Ok(value)
}

/// Reject a promise with a `NotAllowedError`.
fn reject_not_allowed<'js>(
    ctx: &Ctx<'js>,
    reject: &Function<'js>,
    msg: &str,
) -> rquickjs::Result<()> {
    let reason = not_allowed_error(ctx, msg)?;
    let _: Value = reject.call((reason,))?;
    Ok(())
}

/// Dispatch `onchange` to every live `PermissionStatus` for
/// (`name`, `sysex`) — called after a state change the binding
/// itself made (`navigator.storage.persist()`). The status
/// objects' `state` is a live accessor, so dispatch only has to
/// call the handlers; the value they read is already current.
/// The `permissionStatuses` registry map (id → status object)
/// and [`BindingState::permission_status_features`] (id →
/// (name, sysex)) are the bookkeeping.
fn dispatch_permission_change<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    name: PermissionName,
    sysex: bool,
) -> rquickjs::Result<()> {
    let features: Vec<(u64, (PermissionName, bool))> = bindings
        .borrow()
        .permission_status_features
        .iter()
        .map(|(id, f)| (*id, *f))
        .collect();
    let statuses = registry_map(ctx, "permissionStatuses")?;
    for (id, (feature, want_sysex)) in features {
        if feature != name || want_sysex != sysex {
            continue;
        }
        let entry = map_get(ctx, &statuses, id)?;
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let handler: Value = match obj.get("onchange") {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !handler.is_function() {
            continue;
        }
        let func = Function::from_js(ctx, handler)?;
        let event = Object::new(ctx.clone())?;
        event.set("type", "change")?;
        let _: Value = func.call((This(obj.clone()), Value::from(event)))?;
    }
    Ok(())
}

/// Build one `PermissionStatus` object: a live `state` accessor
/// (it re-reads the backend on every access, so it never goes
/// stale) and a writable `onchange` property (initially `null`).
/// Registered in the `permissionStatuses` registry map under a
/// fresh id so later state changes can dispatch to it.
fn make_permission_status<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    origin: Origin,
    name: PermissionName,
    sysex: bool,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let backend = Arc::clone(&bindings.borrow().permissions_backend);
    let origin_for_state = origin.clone();
    let get_state =
        move |_ctx: Ctx<'js>, This(_this): This<Value<'js>>| -> rquickjs::Result<String> {
            Ok(backend
                .query(&origin_for_state, name, sysex)
                .as_str()
                .to_string())
        };
    obj.prop(
        "state",
        Accessor::from(get_state).enumerable().configurable(),
    )?;
    obj.prop("onchange", Property::from(rquickjs::Null).writable())?;
    let id = {
        let mut b = bindings.borrow_mut();
        let id = b.next_permission_status_id;
        b.next_permission_status_id += 1;
        b.permission_status_features.insert(id, (name, sysex));
        id
    };
    let statuses = registry_map(ctx, "permissionStatuses")?;
    map_set(ctx, &statuses, id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// Install `navigator` on the global object: `permissions`,
/// `storage` (`persist` / `persisted`), and the deferred-device
/// stubs (`geolocation`, `mediaDevices.getUserMedia`,
/// `clipboard.readText` / `writeText`).
pub fn install_permissions<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let navigator = Object::new(ctx.clone()).map_err(|e| format!("navigator: {e}"))?;

    // `navigator.language` / `navigator.languages` (site-compat
    // round, example.com's s.js reorders by preferred language):
    // Pluto has no locale plumbing yet, so the default locale is
    // en-US. Stage 1D: the values come from pluto-net's single
    // language source (`LANGUAGE` / `LANGUAGES`), the same
    // constants the wire's `Accept-Language: en-US,en;q=0.9`
    // derives from — script and wire cannot disagree.
    // `languages` is a plain (not frozen) array for now — a page
    // could mutate it; the values are the default only.
    navigator
        .set("language", pluto_net::LANGUAGE)
        .map_err(|e| format!("navigator.language: {e}"))?;
    let languages = Array::new(ctx.clone()).map_err(|e| format!("navigator.languages: {e}"))?;
    for (index, language) in pluto_net::LANGUAGES.iter().enumerate() {
        languages
            .set(index, *language)
            .map_err(|e| format!("navigator.languages: {e}"))?;
    }
    navigator
        .set("languages", languages)
        .map_err(|e| format!("navigator.languages: {e}"))?;

    // `navigator.userAgent` / `vendor` / `platform` (compat
    // round 1: Apple's UA-sniffing library reads
    // `window.navigator.userAgent` to build its detection
    // object, and Pluto exposed no `userAgent` at all — every
    // `test(e)` that called `e.ua.indexOf(…)` threw "cannot
    // read property 'indexOf' of undefined"). Record 101: the
    // UA is a LIVE getter, not a frozen string — it asks the
    // same per-origin question the wire asks
    // (`pluto_net::user_agent_for_url` on the host's current
    // document URL), so wire and script agree on google.com
    // (Chrome UA) and everywhere else (`Pluto/0.10.46`). A realm
    // with no document URL reads `Pluto/0.10.46`. Stage 1D:
    // `vendor` follows the same effective-mode decision —
    // `Google Inc.` exactly when the claimed UA is Chrome
    // (Chrome mode, a Chrome per-host override, or the
    // google.com exception), empty for Pluto and Firefox
    // claims (Firefox reports `""`). It is a live getter for
    // the same reason `userAgent` is. `platform` is the build
    // platform.
    let b = Rc::clone(bindings);
    navigator
        .prop(
            "userAgent",
            Accessor::from(move |_ctx: Ctx<'js>| -> rquickjs::Result<String> {
                let url = host_of(&b)
                    .ok()
                    .and_then(|h| h.borrow().document_url())
                    .unwrap_or_default();
                Ok(pluto_net::user_agent_for_url(&url).to_string())
            })
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("navigator.userAgent: {e}"))?;
    let b = Rc::clone(bindings);
    navigator
        .prop(
            "vendor",
            Accessor::from(move |_ctx: Ctx<'js>| -> rquickjs::Result<String> {
                let url = host_of(&b)
                    .ok()
                    .and_then(|h| h.borrow().document_url())
                    .unwrap_or_default();
                // The effective profile's own vendor string
                // (Chrome/Edge: "Google Inc.", Safari/WebKit:
                // "Apple Computer, Inc.", Firefox/Pluto: "").
                Ok(pluto_net::user_agent_profile_for_url(&url)
                    .vendor()
                    .to_string())
            })
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("navigator.vendor: {e}"))?;
    let b = Rc::clone(bindings);
    navigator
        .prop(
            "platform",
            Accessor::from(move |_ctx: Ctx<'js>| -> rquickjs::Result<String> {
                let url = host_of(&b)
                    .ok()
                    .and_then(|h| h.borrow().document_url())
                    .unwrap_or_default();
                Ok(pluto_net::user_agent_profile_for_url(&url)
                    .navigator_platform()
                    .to_string())
            })
            .enumerable()
            .configurable(),
        )
        .map_err(|e| format!("navigator.platform: {e}"))?;

    // `navigator.onLine` (record 102, 7 uses): Pluto has no
    // offline mode — the browser is always online while it runs,
    // so this is a plain `true`. If an offline toggle ever lands,
    // this becomes a live getter over the same flag.
    navigator
        .set("onLine", true)
        .map_err(|e| format!("navigator.onLine: {e}"))?;

    install_permissions_object(ctx, bindings, &navigator)?;
    install_storage_object(ctx, bindings, &navigator)?;
    install_geolocation_stub(ctx, bindings, &navigator)?;
    install_media_devices_stub(ctx, bindings, &navigator)?;
    install_clipboard_stub(ctx, bindings, &navigator)?;
    install_user_activation_object(ctx, bindings, &navigator)?;

    globals
        .set("navigator", navigator)
        .map_err(|e| format!("install navigator: {e}"))?;
    Ok(())
}

/// Install `navigator.userActivation` (Stage 16 Phase 1, Rec 7):
/// the spec's read-only view of the tab's activation state —
/// `isActive` (transient activation alive right now) and
/// `hasBeenActive` (any gesture ever in this tab). The getters
/// read the shared state through `BindingState`, so they track
/// gestures the renderer records without any JS round-trip.
fn install_user_activation_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let ua = Object::new(ctx.clone()).map_err(|e| format!("userActivation: {e}"))?;
    let b = Rc::clone(bindings);
    let get_active = move |_ctx: Ctx<'js>| -> rquickjs::Result<bool> {
        Ok(b.borrow().user_activation.borrow().is_active())
    };
    ua.prop(
        "isActive",
        Accessor::from(get_active).enumerable().configurable(),
    )
    .map_err(|e| format!("userActivation.isActive: {e}"))?;
    let b = Rc::clone(bindings);
    let get_been = move |_ctx: Ctx<'js>| -> rquickjs::Result<bool> {
        Ok(b.borrow().user_activation.borrow().has_been_active())
    };
    ua.prop(
        "hasBeenActive",
        Accessor::from(get_been).enumerable().configurable(),
    )
    .map_err(|e| format!("userActivation.hasBeenActive: {e}"))?;
    navigator
        .set("userActivation", ua)
        .map_err(|e| format!("install userActivation: {e}"))?;
    Ok(())
}

/// Install `navigator.permissions` + `navigator.storage`
/// onto an existing navigator object (dedicated-worker
/// and service-worker realms, round R12): the same
/// backend objects the page gets, so the shared
/// permissions/devices family can adopt them there.
/// The origin comes from the realm's fetch backend
/// (creator/scope origin); the permission store is
/// this realm's `BindingState` backend.
pub fn install_navigator_permissions_storage<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let navigator: Object = globals
        .get("navigator")
        .map_err(|e| format!("navigator: {e}"))?;
    install_permissions_object(ctx, bindings, &navigator)?;
    install_storage_object(ctx, bindings, &navigator)?;
    Ok(())
}

fn install_permissions_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let permissions = Object::new(ctx.clone()).map_err(|e| format!("permissions: {e}"))?;
    let b = Rc::clone(bindings);
    let query_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, descriptor: Value<'js>| -> rquickjs::Result<Value<'js>> {
            // Unknown names throw TypeError synchronously — NOT a
            // rejection (report §h).
            let Some(obj) = descriptor.as_object() else {
                return Err(throw_type_error(
                    &ctx,
                    "permissions.query: descriptor must be an object",
                ));
            };
            let name_value: Value = obj.get("name").map_err(|_| {
                throw_type_error(&ctx, "permissions.query: descriptor.name is required")
            })?;
            let name = to_dom_string(&ctx, &name_value)?;
            let Some(feature) = PermissionName::parse(&name) else {
                return Err(throw_type_error(
                    &ctx,
                    &format!("permissions.query: unknown permission name '{name}'"),
                ));
            };
            // `sysex` only matters for `midi`; read it whenever
            // present so `{name: "midi", sysex: true}` is a
            // distinct permission from plain `midi`.
            let sysex = obj
                .get::<_, Value>("sysex")
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let origin = document_origin(&b).unwrap_or_else(Origin::opaque);
            // Query never prompts: resolve at once with the
            // recorded state.
            let (promise, resolve, _reject) = ctx.promise()?;
            let status = make_permission_status(&ctx, &b, origin, feature, sysex)?;
            let _: Value = resolve.call((Value::from(status),))?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("permissions.query: {e}"))?;
    permissions
        .set("query", query_fn)
        .map_err(|e| format!("permissions.query: {e}"))?;
    navigator
        .set("permissions", permissions)
        .map_err(|e| format!("navigator.permissions: {e}"))?;
    Ok(())
}

fn install_storage_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let storage = Object::new(ctx.clone()).map_err(|e| format!("navigator.storage: {e}"))?;

    // `navigator.storage.persist()`: grant `persistent-storage`
    // for the document origin and resolve `true`; an opaque
    // origin cannot persist, so it resolves `false`. Dispatches
    // `onchange` to live `persistent-storage` statuses.
    let b = Rc::clone(bindings);
    let persist_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let (promise, resolve, _reject) = ctx.promise()?;
            let granted = match document_origin(&b) {
                Some(origin) if !origin.is_opaque() => {
                    let backend = Arc::clone(&b.borrow().permissions_backend);
                    let granted = backend.grant_persistent_storage(&origin);
                    if granted {
                        let _ = dispatch_permission_change(
                            &ctx,
                            &b,
                            PermissionName::PersistentStorage,
                            false,
                        );
                    }
                    granted
                }
                _ => false,
            };
            let _: Value = resolve.call((granted,))?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("storage.persist: {e}"))?;
    storage
        .set("persist", persist_fn)
        .map_err(|e| format!("storage.persist: {e}"))?;

    // `navigator.storage.persisted()`: resolve whether
    // `persistent-storage` is currently granted.
    let b = Rc::clone(bindings);
    let persisted_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let (promise, resolve, _reject) = ctx.promise()?;
            let persisted = match document_origin(&b) {
                Some(origin) => {
                    let backend = Arc::clone(&b.borrow().permissions_backend);
                    backend.query(&origin, PermissionName::PersistentStorage, false)
                        == PermissionState::Granted
                }
                None => false,
            };
            let _: Value = resolve.call((persisted,))?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("storage.persisted: {e}"))?;
    storage
        .set("persisted", persisted_fn)
        .map_err(|e| format!("storage.persisted: {e}"))?;

    // `navigator.storage.estimate()`: resolve `{ usage, quota }`
    // from the storage backend (Stage 13 Rec 10d). The browser
    // backend reports the shared `localStorage` store's bytes
    // against the global cap; the in-memory default reports
    // `(0, 0)` until a backend is attached.
    let b = Rc::clone(bindings);
    let estimate_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let (promise, resolve, _reject) = ctx.promise()?;
            let backend = Arc::clone(&b.borrow().storage_backend);
            let (usage, quota) = backend.usage_bytes();
            let estimate = Object::new(ctx.clone())
                .map_err(|_| rquickjs::Error::new_from_js("TypeError", "storage.estimate"))?;
            estimate.set("usage", usage as f64)?;
            estimate.set("quota", quota as f64)?;
            let _: Value = resolve.call((estimate,))?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("storage.estimate: {e}"))?;
    storage
        .set("estimate", estimate_fn)
        .map_err(|e| format!("storage.estimate: {e}"))?;

    navigator
        .set("storage", storage)
        .map_err(|e| format!("navigator.storage: {e}"))?;
    Ok(())
}

/// `navigator.geolocation` — deferred (no location provider):
/// `getCurrentPosition` / `watchPosition` invoke the error
/// callback with a `NotAllowedError` (code 1,
/// `PERMISSION_DENIED`) and never call success.
fn install_geolocation_stub<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let geolocation =
        Object::new(ctx.clone()).map_err(|e| format!("navigator.geolocation: {e}"))?;
    let b = Rc::clone(bindings);
    let get_current = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              _success: Opt<Value<'js>>,
              error: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let _ = &b;
            if let Some(cb) = error.0
                && cb.is_function()
            {
                let func = Function::from_js(&ctx, cb)?;
                let err = Object::new(ctx.clone())?;
                err.set("code", 1)?;
                err.set("name", "NotAllowedError")?;
                err.set(
                    "message",
                    "geolocation is not available in this build (no location provider)",
                )?;
                let _: Value = func.call((Value::from(err),))?;
            }
            Ok(())
        },
    )
    .map_err(|e| format!("geolocation.getCurrentPosition: {e}"))?;
    geolocation
        .set("getCurrentPosition", get_current)
        .map_err(|e| format!("geolocation.getCurrentPosition: {e}"))?;
    let watch = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              _success: Opt<Value<'js>>,
              error: Opt<Value<'js>>|
              -> rquickjs::Result<f64> {
            if let Some(cb) = error.0
                && cb.is_function()
            {
                let func = Function::from_js(&ctx, cb)?;
                let err = Object::new(ctx.clone())?;
                err.set("code", 1)?;
                err.set("name", "NotAllowedError")?;
                err.set(
                    "message",
                    "geolocation is not available in this build (no location provider)",
                )?;
                let _: Value = func.call((Value::from(err),))?;
            }
            // No watch is ever registered: 0 is the (unused) id.
            Ok(0.0)
        },
    )
    .map_err(|e| format!("geolocation.watchPosition: {e}"))?;
    geolocation
        .set("watchPosition", watch)
        .map_err(|e| format!("geolocation.watchPosition: {e}"))?;
    navigator
        .set("geolocation", geolocation)
        .map_err(|e| format!("navigator.geolocation: {e}"))?;
    Ok(())
}

/// `navigator.mediaDevices.getUserMedia` — deferred (no capture
/// pipeline until M8): always rejects with `NotAllowedError`.
fn install_media_devices_stub<'js>(
    ctx: &Ctx<'js>,
    _bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let media = Object::new(ctx.clone()).map_err(|e| format!("navigator.mediaDevices: {e}"))?;
    let get_user_media = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, _constraints: Opt<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            let (promise, _resolve, reject) = ctx.promise()?;
            reject_not_allowed(
                &ctx,
                &reject,
                "camera/microphone capture is not available in this build (no capture pipeline until M8)",
            )?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("mediaDevices.getUserMedia: {e}"))?;
    media
        .set("getUserMedia", get_user_media)
        .map_err(|e| format!("mediaDevices.getUserMedia: {e}"))?;
    navigator
        .set("mediaDevices", media)
        .map_err(|e| format!("navigator.mediaDevices: {e}"))?;
    Ok(())
}

/// `navigator.clipboard.readText` / `writeText` — deferred (no
/// clipboard backend): always reject with `NotAllowedError`.
fn install_clipboard_stub<'js>(
    ctx: &Ctx<'js>,
    _bindings: &Rc<RefCell<BindingState>>,
    navigator: &Object<'js>,
) -> Result<(), String> {
    let clipboard = Object::new(ctx.clone()).map_err(|e| format!("navigator.clipboard: {e}"))?;
    let read_text = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let (promise, _resolve, reject) = ctx.promise()?;
            reject_not_allowed(
                &ctx,
                &reject,
                "clipboard read is not available in this build (no clipboard backend)",
            )?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("clipboard.readText: {e}"))?;
    clipboard
        .set("readText", read_text)
        .map_err(|e| format!("clipboard.readText: {e}"))?;
    let write_text = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, _text: Opt<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            let (promise, _resolve, reject) = ctx.promise()?;
            reject_not_allowed(
                &ctx,
                &reject,
                "clipboard write is not available in this build (no clipboard backend)",
            )?;
            Ok(promise.into_value())
        },
    )
    .map_err(|e| format!("clipboard.writeText: {e}"))?;
    clipboard
        .set("writeText", write_text)
        .map_err(|e| format!("clipboard.writeText: {e}"))?;
    navigator
        .set("clipboard", clipboard)
        .map_err(|e| format!("navigator.clipboard: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    use crate::bindings::fetch::{FetchBackend, FetchCompletion, FetchError, FetchRequest};
    use crate::bindings::test_host::TestHost;
    use crate::engine::JsValue;
    use crate::realm::RealmConfig;
    use crate::tab::TabJs;

    const DOC: &str = "<!doctype html><html><head><title>t</title></head><body></body></html>";

    struct OriginBackend {
        origin: Option<Origin>,
    }

    impl FetchBackend for OriginBackend {
        fn document_origin(&self) -> Option<Origin> {
            self.origin.clone()
        }

        fn start_fetch(&self, request: FetchRequest, done: mpsc::Sender<FetchCompletion>) {
            let _ = done.send(FetchCompletion {
                id: request.id,
                result: Err(FetchError::Network(
                    "no network in permission tests".to_string(),
                )),
            });
        }
    }

    fn tab_with_origin(origin: Option<Origin>) -> TabJs {
        let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
        tab.set_dom_host(Box::new(TestHost::from_html(DOC)));
        tab.set_fetch_backend(Arc::new(OriginBackend { origin }));
        tab
    }

    fn run(tab: &mut TabJs, source: &str) {
        tab.eval_script(source, "test.js").unwrap();
        tab.run_until_idle().unwrap();
    }

    fn read_str(tab: &mut TabJs, source: &str) -> String {
        match tab.eval_value(source).unwrap() {
            JsValue::String(s) => s,
            other => panic!("expected a string from `{source}`, got {other:?}"),
        }
    }

    fn read_bool(tab: &mut TabJs, source: &str) -> bool {
        match tab.eval_value(source).unwrap() {
            JsValue::Bool(b) => b,
            other => panic!("expected a bool from `{source}`, got {other:?}"),
        }
    }

    fn example_origin() -> Origin {
        Origin::from_url("https://perm.example/page")
    }

    // ------------------------------------------------------------ backend

    #[test]
    fn query_states_granted_prompt_denied() {
        let backend = MemoryPermissionsBackend::new();
        let origin = example_origin();
        // Never asked: prompt.
        assert_eq!(
            backend.query(&origin, PermissionName::Geolocation, false),
            PermissionState::Prompt
        );
        backend.set_state(
            &origin,
            PermissionName::Geolocation,
            false,
            PermissionState::Granted,
        );
        assert_eq!(
            backend.query(&origin, PermissionName::Geolocation, false),
            PermissionState::Granted
        );
        backend.set_state(
            &origin,
            PermissionName::Geolocation,
            false,
            PermissionState::Denied,
        );
        assert_eq!(
            backend.query(&origin, PermissionName::Geolocation, false),
            PermissionState::Denied
        );
        // `midi` with `sysex` is a separate permission from plain
        // `midi`.
        backend.set_state(
            &origin,
            PermissionName::Midi,
            true,
            PermissionState::Granted,
        );
        assert_eq!(
            backend.query(&origin, PermissionName::Midi, true),
            PermissionState::Granted
        );
        assert_eq!(
            backend.query(&origin, PermissionName::Midi, false),
            PermissionState::Prompt
        );
        // Another origin is unaffected.
        assert_eq!(
            backend.query(
                &Origin::from_url("https://other.example/"),
                PermissionName::Geolocation,
                false
            ),
            PermissionState::Prompt
        );
    }

    #[test]
    fn opaque_origin_never_records_a_grant() {
        let backend = MemoryPermissionsBackend::new();
        let opaque = Origin::opaque();
        assert!(!backend.set_state(
            &opaque,
            PermissionName::Geolocation,
            false,
            PermissionState::Granted
        ));
        assert_eq!(
            backend.query(&opaque, PermissionName::Geolocation, false),
            PermissionState::Prompt
        );
        assert!(!backend.grant_persistent_storage(&opaque));
    }

    #[test]
    fn grant_expires_after_ninety_days_without_a_visit() {
        let backend = MemoryPermissionsBackend::new();
        let origin = example_origin();
        backend.set_state(
            &origin,
            PermissionName::Notifications,
            false,
            PermissionState::Granted,
        );
        assert_eq!(
            backend.query(&origin, PermissionName::Notifications, false),
            PermissionState::Granted
        );
        // 89 days without a visit: still granted.
        let now = SystemTime::now();
        let past = now - Duration::from_secs(89 * 24 * 60 * 60);
        assert!(backend.set_entry_times(
            &origin,
            PermissionName::Notifications,
            false,
            Some(past),
            past
        ));
        assert_eq!(
            backend.query(&origin, PermissionName::Notifications, false),
            PermissionState::Granted
        );
        // 91 days: expired back to prompt.
        let older = now - Duration::from_secs(91 * 24 * 60 * 60);
        assert!(backend.set_entry_times(
            &origin,
            PermissionName::Notifications,
            false,
            Some(older),
            older
        ));
        assert_eq!(
            backend.query(&origin, PermissionName::Notifications, false),
            PermissionState::Prompt
        );
        // A visit refreshes the clock: granted again.
        backend.note_visit(&origin);
        assert_eq!(
            backend.query(&origin, PermissionName::Notifications, false),
            PermissionState::Granted
        );
        // Denied does not expire into prompt (only grants do).
        backend.set_state(
            &origin,
            PermissionName::Notifications,
            false,
            PermissionState::Denied,
        );
        assert!(backend.set_entry_times(
            &origin,
            PermissionName::Notifications,
            false,
            None,
            older
        ));
        assert_eq!(
            backend.query(&origin, PermissionName::Notifications, false),
            PermissionState::Denied
        );
    }

    // ------------------------------------------------------------ JS surface

    #[test]
    fn query_never_asked_returns_prompt() {
        let mut tab = tab_with_origin(Some(example_origin()));
        // Round R12: ungrantable features report
        // "denied" at the JS surface, matching the
        // failing feature call (no prompt UI exists).
        run(
            &mut tab,
            "navigator.permissions.query({name: 'geolocation'}).then(s => { globalThis.__r = s.state; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "denied");
        run(
            &mut tab,
            "navigator.permissions.query({name: 'midi', sysex: true}).then(s => { globalThis.__r = s.state; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "denied");
    }

    #[test]
    fn query_unknown_name_throws_type_error_not_rejection() {
        let mut tab = tab_with_origin(Some(example_origin()));
        // The exception's `name` is read in JS (the `JsError`
        // rendering only carries the message — the established
        // pattern from the other binding tests).
        run(
            &mut tab,
            "try { navigator.permissions.query({name: 'teleportation'}); globalThis.__r = 'no-throw'; } \
             catch (e) { globalThis.__r = e.name; }",
        );
        assert_eq!(read_str(&mut tab, "__r"), "TypeError");
        // A missing descriptor throws too.
        run(
            &mut tab,
            "try { navigator.permissions.query('geolocation'); globalThis.__r = 'no-throw'; } \
             catch (e) { globalThis.__r = e.name; }",
        );
        assert_eq!(read_str(&mut tab, "__r"), "TypeError");
    }

    #[test]
    fn persist_grants_persistent_storage_and_fires_onchange() {
        let mut tab = tab_with_origin(Some(example_origin()));
        run(
            &mut tab,
            "globalThis.__changed = 0; \
             navigator.permissions.query({name: 'persistent-storage'}).then(s => { \
               globalThis.__status = s; \
               s.onchange = () => { globalThis.__changed = 1; }; \
               globalThis.__before = s.state; \
             });",
        );
        assert_eq!(read_str(&mut tab, "__before"), "prompt");
        run(
            &mut tab,
            "navigator.storage.persist().then(v => { globalThis.__persisted = v; });",
        );
        assert!(read_bool(&mut tab, "__persisted"));
        // The live `state` accessor already reads granted, and the
        // onchange handler fired.
        assert_eq!(read_str(&mut tab, "__status.state"), "granted");
        assert_eq!(read_str(&mut tab, "String(__changed)"), "1");
        run(
            &mut tab,
            "navigator.storage.persisted().then(v => { globalThis.__r = String(v); });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "true");
    }

    #[test]
    fn persisted_is_false_before_persist() {
        let mut tab = tab_with_origin(Some(Origin::from_url("https://perm-fresh.example/page")));
        run(
            &mut tab,
            "navigator.storage.persisted().then(v => { globalThis.__r = String(v); });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "false");
    }

    #[test]
    fn deferred_geolocation_fails_with_not_allowed_error() {
        let mut tab = tab_with_origin(Some(example_origin()));
        run(
            &mut tab,
            "navigator.geolocation.getCurrentPosition(\
               () => { globalThis.__r = 'success'; }, \
               (e) => { globalThis.__r = e.name + ':' + e.code; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "NotAllowedError:1");
        // ...and query() reports denied for it (R12).
        run(
            &mut tab,
            "navigator.permissions.query({name: 'geolocation'}).then(s => { globalThis.__r = s.state; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "denied");
    }

    #[test]
    fn deferred_get_user_media_rejects_clipboard_round_trips() {
        let mut tab = tab_with_origin(Some(example_origin()));
        run(
            &mut tab,
            "navigator.mediaDevices.getUserMedia({video: true}) \
               .then(() => { globalThis.__r = 'success'; }) \
               .catch(e => { globalThis.__r = e.name; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "NotAllowedError");
        // Stage 5b: clipboard has a real host backend
        // (host_completion; in-process memory fallback when
        // no system clipboard command answers), so write +
        // read round-trip instead of rejecting.
        run(
            &mut tab,
            "navigator.clipboard.writeText('clip-x') \
               .then(() => navigator.clipboard.readText()) \
               .then(v => { globalThis.__r = v; }) \
               .catch(e => { globalThis.__r = e.name; });",
        );
        assert_eq!(read_str(&mut tab, "__r"), "clip-x");
    }
}

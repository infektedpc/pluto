//! IndexedDB first slice (record 169): the Rust host behind
//! the JS shim in `indexed_db.js`.
//!
//! # Split of responsibilities
//!
//! The shim owns the API semantics — databases, object
//! stores, indexes, transactions, cursors, key ordering,
//! structured-clone encoding — over one JSON document per
//! origin. This module owns persistence and origin
//! derivation. The shim talks to a host object with four
//! operations (`origin` / `load` / `begin` / `commit` /
//! `abort`); the origin is derived Rust-side from the
//! document (page realm), the creator origin (dedicated
//! worker), or the script origin (service worker) and never
//! comes from JS, so a page cannot name another origin's
//! databases.
//!
//! # Concurrency model (the record-167/168 discipline)
//!
//! Every transaction — and every open/delete — runs between
//! `begin` and `commit`/`abort` against a fresh copy of the
//! origin state, under an exclusive per-origin lock.
//! `begin` is non-blocking: it returns `None` when another
//! realm or process holds the lock and the shim retries on a
//! timer, so a realm never blocks its own thread against a
//! transaction whose commit needs that thread. Two tabs (or
//! a tab and its worker, or two renderer processes) therefore
//! serialize at transaction grain and can never overwrite
//! each other's writes with a stale whole-snapshot — the
//! data-loss mechanism records 167–168 removed from the
//! other profile stores. A readonly transaction holds the
//! same exclusive lock; transactions are short, and the
//! simpler model is stated rather than hidden.
//!
//! # Quota
//!
//! [`IDB_QUOTA_BYTES`] of serialized state per origin. A
//! commit past it fails with `QuotaExceededError` and writes
//! nothing; the shim also pre-checks writes against the same
//! bound so the common case errors the request, not the
//! whole transaction at commit.
//!
//! # Realms
//!
//! Installed in the page realm (via `install_bindings`), in
//! dedicated workers, and in service workers — all three
//! share the process-global backend unless a tab overrides
//! it (tests). The engine attaches the profile backend at
//! startup, like the service worker manager.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rquickjs::{Ctx, Function, Object, Value};

use crate::bindings::{BindingState, registry};

/// Serialized-state bound per origin (64 MiB). The shim
/// hardcodes the same number for its write pre-check; keep
/// them in sync.
pub const IDB_QUOTA_BYTES: usize = 64 * 1024 * 1024;

/// Why a commit failed, as the DOMException name the shim
/// surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdbError {
    QuotaExceeded,
    Unknown,
}

impl IdbError {
    pub fn name(self) -> &'static str {
        match self {
            IdbError::QuotaExceeded => "QuotaExceededError",
            IdbError::Unknown => "UnknownError",
        }
    }
}

/// The persistence boundary: one JSON state document per
/// serialized origin, transaction-locked.
///
/// `begin` acquires the per-origin lock and returns
/// `(token, current state)`; it returns `None` immediately
/// when the lock is held elsewhere (the shim retries).
/// `commit` writes the new state (`None` deletes the
/// origin's state entirely) and releases the lock; `abort`
/// releases without writing. `load` is an unlocked read for
/// `databases()` and the open peek — atomic writes make it
/// consistent.
pub trait IdbBackend: Send + Sync {
    fn load(&self, origin: &str) -> Option<String>;
    fn begin(&self, origin: &str) -> Option<(u64, Option<String>)>;
    fn commit(
        &self,
        token: u64,
        origin: &str,
        state: Option<String>,
    ) -> Result<(), IdbError>;
    fn abort(&self, token: u64, origin: &str);
}

/// The in-memory [`IdbBackend`]: the default until the engine
/// attaches the profile backend, and the backend tests use
/// (a fresh instance per test is fully isolated; two realms
/// over one instance model two tabs).
pub struct MemoryIdbBackend {
    inner: Mutex<MemoryInner>,
}

#[derive(Default)]
struct MemoryInner {
    states: HashMap<String, String>,
    /// Origins whose lock is held, and the token holding it.
    locks: HashMap<String, u64>,
    next_token: u64,
}

impl MemoryIdbBackend {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemoryInner::default()),
        }
    }
}

impl Default for MemoryIdbBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl IdbBackend for MemoryIdbBackend {
    fn load(&self, origin: &str) -> Option<String> {
        self.inner.lock().unwrap().states.get(origin).cloned()
    }

    fn begin(&self, origin: &str) -> Option<(u64, Option<String>)> {
        let mut inner = self.inner.lock().unwrap();
        if inner.locks.contains_key(origin) {
            return None;
        }
        inner.next_token += 1;
        let token = inner.next_token;
        inner.locks.insert(origin.to_string(), token);
        Some((token, inner.states.get(origin).cloned()))
    }

    fn commit(
        &self,
        token: u64,
        origin: &str,
        state: Option<String>,
    ) -> Result<(), IdbError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.locks.get(origin) != Some(&token) {
            return Err(IdbError::Unknown);
        }
        inner.locks.remove(origin);
        match state {
            Some(json) => {
                if json.len() > IDB_QUOTA_BYTES {
                    return Err(IdbError::QuotaExceeded);
                }
                inner.states.insert(origin.to_string(), json);
            }
            None => {
                inner.states.remove(origin);
            }
        }
        Ok(())
    }

    fn abort(&self, token: u64, origin: &str) {
        let mut inner = self.inner.lock().unwrap();
        if inner.locks.get(origin) == Some(&token) {
            inner.locks.remove(origin);
        }
    }
}

/// The process-global backend every realm shares unless a tab
/// overrides it. Defaults to a shared in-memory backend; the
/// engine swaps in the profile backend at startup (the
/// service-worker-manager pattern, record 166).
fn global_slot() -> &'static RwLock<Arc<dyn IdbBackend>> {
    static SLOT: OnceLock<RwLock<Arc<dyn IdbBackend>>> = OnceLock::new();
    SLOT.get_or_init(|| {
        RwLock::new(Arc::new(MemoryIdbBackend::new()) as Arc<dyn IdbBackend>)
    })
}

pub fn global_backend() -> Arc<dyn IdbBackend> {
    Arc::clone(&global_slot().read().unwrap())
}

pub fn set_global_backend(backend: Arc<dyn IdbBackend>) {
    *global_slot().write().unwrap() = backend;
}

/// Where a realm's origin comes from.
pub enum IdbOrigin {
    /// Page realm: the document origin the fetch backend
    /// tracks, read at call time (navigation recreates the
    /// realm, but the backend's origin is the authority).
    Document,
    /// Worker / service-worker realm: a fixed serialized
    /// origin (`"null"` for opaque).
    Fixed(String),
}

/// Install `indexedDB` + the IDB constructors into a realm.
/// The host object lives in the registry under `idbHost`,
/// reachable only through the symbol, like the other
/// registries.
pub fn install_indexed_db<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<std::cell::RefCell<BindingState>>,
    origin: IdbOrigin,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

    // Resolve (backend, origin) at call time: the backend may
    // be swapped by the engine after realm creation, and the
    // document origin is the fetch backend's to name.
    let resolve = {
        let bindings = Rc::clone(bindings);
        let fixed = match &origin {
            IdbOrigin::Document => None,
            IdbOrigin::Fixed(serialized) => Some(serialized.clone()),
        };
        move || -> (Arc<dyn IdbBackend>, Option<String>) {
            let state = bindings.borrow();
            let backend = match &state.idb_backend {
                Some(backend) => Arc::clone(backend),
                None => global_backend(),
            };
            let origin = match &fixed {
                Some(serialized) => {
                    if serialized == "null" {
                        None
                    } else {
                        Some(serialized.clone())
                    }
                }
                None => state
                    .fetch_backend
                    .as_ref()
                    .and_then(|backend| backend.document_origin())
                    .filter(|origin| !origin.is_opaque())
                    .map(|origin| origin.serialize()),
            };
            (backend, origin)
        }
    };
    let resolve = Rc::new(resolve);

    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move || -> Option<String> {
            resolve().1
        })
        .map_err(|e| format!("idbHost.origin: {e}"))?;
        host.set("origin", f)
            .map_err(|e| format!("idbHost.origin: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move || -> Option<String> {
            let (backend, origin) = resolve();
            origin.and_then(|origin| backend.load(&origin))
        })
        .map_err(|e| format!("idbHost.load: {e}"))?;
        host.set("load", f).map_err(|e| format!("idbHost.load: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                let (backend, origin) = resolve();
                let Some(origin) = origin else {
                    return Ok(Value::new_null(ctx.clone()));
                };
                match backend.begin(&origin) {
                    Some((token, state)) => {
                        let obj = Object::new(ctx.clone())?;
                        obj.set("token", token.to_string())?;
                        match state {
                            Some(json) => obj.set("state", json)?,
                            None => obj.set("state", Value::new_null(ctx.clone()))?,
                        }
                        Ok(obj.into_value())
                    }
                    None => Ok(Value::new_null(ctx.clone())),
                }
            },
        )
        .map_err(|e| format!("idbHost.begin: {e}"))?;
        host.set("begin", f)
            .map_err(|e| format!("idbHost.begin: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(
            ctx.clone(),
            move |token: String, state: Option<String>| -> String {
                let (backend, origin) = resolve();
                let Some(origin) = origin else {
                    return IdbError::Unknown.name().to_string();
                };
                let Ok(token) = token.parse::<u64>() else {
                    return IdbError::Unknown.name().to_string();
                };
                match backend.commit(token, &origin, state) {
                    Ok(()) => String::new(),
                    Err(error) => error.name().to_string(),
                }
            },
        )
        .map_err(|e| format!("idbHost.commit: {e}"))?;
        host.set("commit", f)
            .map_err(|e| format!("idbHost.commit: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move |token: String| {
            let (backend, origin) = resolve();
            if let (Some(origin), Ok(token)) = (origin, token.parse::<u64>()) {
                backend.abort(token, &origin);
            }
        })
        .map_err(|e| format!("idbHost.abort: {e}"))?;
        host.set("abort", f)
            .map_err(|e| format!("idbHost.abort: {e}"))?;
    }

    reg.set("idbHost", host)
        .map_err(|e| format!("idbHost registry: {e}"))?;
    ctx.eval::<(), _>(include_str!("indexed_db.js"))
        .map_err(|e| format!("indexedDB shim: {e}"))?;
    Ok(())
}

/// Origins with a live lock in this process, for tests that
/// assert no lock leaks after abort/commit.
#[cfg(test)]
pub fn memory_lock_origins(backend: &MemoryIdbBackend) -> HashSet<String> {
    backend
        .inner
        .lock()
        .unwrap()
        .locks
        .keys()
        .cloned()
        .collect()
}

//! Origin Private File System host (round R16).
//!
//! The JS surface lives in `file_payment_family.js` (one
//! implementation verbatim in both engines). This module
//! owns persistence and origin derivation, exactly like
//! IndexedDB (`indexed_db.rs`): the family talks to a host
//! object (`registry.opfsHost`) with `origin` / `load` /
//! `begin` / `commit` / `abort` over one JSON state
//! document per origin (the OPFS tree; file bytes base64).
//! The origin is derived Rust-side from the document (page
//! realm), the creator origin (dedicated worker), or the
//! script origin (service worker) and never comes from JS,
//! so a page cannot name another origin's files. An opaque
//! origin has no OPFS: `origin` answers `null` and the
//! family rejects `SecurityError`.
//!
//! The backend is the same whole-state, transaction-locked
//! [`IdbBackend`] trait IndexedDB uses, but a separate
//! store: the process-global slot below defaults to memory
//! (session only) and the engine attaches the profile
//! backend (`<profile>/opfs/`, atomic rename + fsync per
//! commit, flock per origin) at startup, like IndexedDB.
//! Every OPFS mutation runs between `begin` and
//! `commit`/`abort` against a fresh copy of the origin
//! state under the exclusive per-origin lock, so two tabs
//! (or a tab and its worker) serialize at mutation grain
//! and can never overwrite each other's writes with a
//! stale snapshot. `begin` is non-blocking; the family
//! retries on a timer.
//!
//! Quota: [`OPFS_QUOTA_BYTES`] of serialized state per
//! origin (the same 64 MiB bound as IndexedDB). A commit
//! past it fails with `QuotaExceededError` and writes
//! nothing; the family also pre-checks so the common case
//! errors the operation, not the commit.

use std::rc::Rc;
use std::sync::{Arc, OnceLock, RwLock};

use rquickjs::{Ctx, Function, Object, Value};

use crate::bindings::indexed_db::{IdbBackend, IdbError, IdbOrigin, MemoryIdbBackend};
use crate::bindings::{BindingState, registry};

/// Serialized-state bound per origin (64 MiB). The family
/// hardcodes the same number for its write pre-check and
/// `storage.estimate()` quota; keep them in sync.
pub const OPFS_QUOTA_BYTES: usize = 64 * 1024 * 1024;

fn global_slot() -> &'static RwLock<Arc<dyn IdbBackend>> {
    static SLOT: OnceLock<RwLock<Arc<dyn IdbBackend>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(MemoryIdbBackend::new())))
}

/// The process-global OPFS backend (memory until the
/// engine attaches the profile backend).
pub fn global_backend() -> Arc<dyn IdbBackend> {
    Arc::clone(&global_slot().read().unwrap())
}

/// Install the profile OPFS backend as the process-global
/// store (the engine calls this at startup, like
/// `indexed_db::set_global_backend`).
pub fn set_global_backend(backend: Arc<dyn IdbBackend>) {
    *global_slot().write().unwrap() = backend;
}

/// Install the `registry.opfsHost` object into a realm.
/// The family file (api178 / tok prelude part 27) reads it
/// from the registry; tok-js seeds the same shape over
/// host op 1104 in `tok/dom_prelude.js`.
pub fn install_opfs_host<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<std::cell::RefCell<BindingState>>,
    origin: IdbOrigin,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

    // Resolve (backend, origin) at call time: the backend
    // may be swapped by the engine after realm creation,
    // and the document origin is the fetch backend's to
    // name (the indexed_db.rs discipline).
    let resolve = {
        let bindings = Rc::clone(bindings);
        let fixed = match &origin {
            IdbOrigin::Document => None,
            IdbOrigin::Fixed(serialized) => Some(serialized.clone()),
        };
        move || -> (Arc<dyn IdbBackend>, Option<String>) {
            let state = bindings.borrow();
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
            (global_backend(), origin)
        }
    };
    let resolve = Rc::new(resolve);

    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move || -> Option<String> { resolve().1 })
            .map_err(|e| format!("opfsHost.origin: {e}"))?;
        host.set("origin", f)
            .map_err(|e| format!("opfsHost.origin: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move || -> Option<String> {
            let (backend, origin) = resolve();
            origin.and_then(|origin| backend.load(&origin))
        })
        .map_err(|e| format!("opfsHost.load: {e}"))?;
        host.set("load", f)
            .map_err(|e| format!("opfsHost.load: {e}"))?;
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
        .map_err(|e| format!("opfsHost.begin: {e}"))?;
        host.set("begin", f)
            .map_err(|e| format!("opfsHost.begin: {e}"))?;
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
        .map_err(|e| format!("opfsHost.commit: {e}"))?;
        host.set("commit", f)
            .map_err(|e| format!("opfsHost.commit: {e}"))?;
    }
    {
        let resolve = Rc::clone(&resolve);
        let f = Function::new(ctx.clone(), move |token: String| {
            let (backend, origin) = resolve();
            if let (Some(origin), Ok(token)) = (origin, token.parse::<u64>()) {
                backend.abort(token, &origin);
            }
        })
        .map_err(|e| format!("opfsHost.abort: {e}"))?;
        host.set("abort", f)
            .map_err(|e| format!("opfsHost.abort: {e}"))?;
    }

    reg.set("opfsHost", host)
        .map_err(|e| format!("opfsHost registry: {e}"))?;
    Ok(())
}

//! BroadcastChannel host bridge (record 182), QuickJS side.
//!
//! The JS class lives in `api178.js` (shared by page/worker/
//! SW realms); this module installs the two host hooks it
//! calls when present:
//! - `__pluto_bc_post(name, data, objectId)` — structured-
//!   clones `data` (the worker `CloneValue` path, so cycles
//!   and functions throw `DataCloneError` exactly like worker
//!   postMessage), serializes to tagged clone JSON, and
//!   publishes on the process bus (`crate::broadcast`) under
//!   this realm's origin. Delivery back into every realm —
//!   including this one — goes through the endpoint queue
//!   and the realm's task loop, never synchronously.
//! - dispatch: realm loops call [`dispatch_pending`] each
//!   turn; it invokes `__pluto_bc_deliver(name, data, origin,
//!   ownEndpoint, sourceObject, isError)` from api178.js,
//!   which fires `message` (or `messageerror` when the
//!   payload cannot be revived) on every local channel object
//!   except the sender.
//!
//! Origin: page realms read the live document URL (so
//! navigation re-partitions); worker/SW realms carry a fixed
//! origin stamped into `BindingState::bc_fixed_origin` before
//! install.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{Ctx, Function, Value};

use super::BindingState;
use super::worker::{clone_from_js, clone_to_js};
use crate::broadcast::{self, BroadcastEndpoint, BroadcastMessage};

/// This realm's serialized origin for broadcast keying.
pub fn realm_origin(bindings: &Rc<RefCell<BindingState>>) -> String {
    let state = bindings.borrow();
    if let Some(origin) = &state.bc_fixed_origin {
        return origin.clone();
    }
    match &state.host {
        Some(host) => {
            match host.borrow().document_url() {
                Some(url) => super::blob::origin_of(&url)
                    .unwrap_or_else(|| "null".to_string()),
                None => "null".to_string(),
            }
        }
        None => "null".to_string(),
    }
}

/// Register this realm's endpoint (once) and install the
/// post hook. Call before `install_api178` so the JS class
/// sees the bridge.
pub fn install_broadcast<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let endpoint_id = {
        let mut state = bindings.borrow_mut();
        if state.bc_endpoint.is_none() {
            let origin = state.bc_fixed_origin.clone().unwrap_or_else(|| {
                match &state.host {
                    Some(host) => match host.borrow().document_url() {
                        Some(url) => super::blob::origin_of(&url)
                            .unwrap_or_else(|| "null".to_string()),
                        None => "null".to_string(),
                    },
                    None => "null".to_string(),
                }
            });
            state.bc_endpoint = Some(BroadcastEndpoint::register(&origin));
        }
        state.bc_endpoint.as_ref().map(|e| e.id).unwrap_or(0)
    };
    let post_bindings = Rc::clone(bindings);
    let post = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, name: String, data: Value<'js>, object_id: f64| -> rquickjs::Result<()> {
            // api178.js structuredClones first (proper
            // DataCloneError); this clone only serializes.
            let value = clone_from_js(&ctx, &data)
                .map_err(|message| rquickjs::Error::new_from_js_message("clone", "broadcast", message))?;
            let data_json = crate::tok_host::clone_value_json(&value).to_string();
            refresh_origin(&post_bindings);
            let origin = realm_origin(&post_bindings);
            broadcast::publish(
                &origin,
                &name,
                data_json,
                endpoint_id,
                object_id as u64,
                0,
            );
            Ok(())
        },
    )
    .map_err(|e| e.to_string())?;
    ctx.globals()
        .set("__pluto_bc_post", post)
        .map_err(|e| e.to_string())?;
    ctx.globals()
        .set("__pluto_bc_endpoint", endpoint_id as f64)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Re-partition the endpoint to the realm's current origin
/// (host attach / navigation / each drain): bus delivery is
/// keyed at publish time, so a stale origin would miss
/// messages entirely.
pub fn refresh_origin(bindings: &Rc<RefCell<BindingState>>) {
    let origin = realm_origin(bindings);
    if let Some(endpoint) = bindings.borrow().bc_endpoint.as_ref() {
        endpoint.set_origin(&origin);
    }
}

/// Drain this realm's endpoint and fire the JS delivery for
/// each message. Realm loops call this once per turn (page:
/// as a Networking host task; worker/SW: in their poll loop),
/// which is what makes delivery a task, not a microtask.
/// Returns how many messages were dispatched.
pub fn dispatch_pending<'js>(ctx: &Ctx<'js>, bindings: &Rc<RefCell<BindingState>>) -> usize {
    // Keep the endpoint partition current across navigation.
    let origin = realm_origin(bindings);
    let (endpoint_id, messages) = {
        let state = bindings.borrow();
        match &state.bc_endpoint {
            Some(endpoint) => {
                endpoint.set_origin(&origin);
                (endpoint.id, endpoint.drain())
            }
            None => return 0,
        }
    };
    let count = messages.len();
    for message in messages {
        dispatch_one(ctx, endpoint_id, &message);
    }
    count
}

fn dispatch_one<'js>(ctx: &Ctx<'js>, endpoint_id: u64, message: &BroadcastMessage) {
    let Ok(deliver) = ctx.globals().get::<_, Function>("__pluto_bc_deliver") else {
        return;
    };
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(&message.data_json);
    let (data, is_error) = match parsed {
        Ok(json) => {
            let value = crate::tok_host::clone_value_from_json(&json);
            match clone_to_js(ctx, &value) {
                Ok(js) => (js, false),
                Err(_) => (Value::new_null(ctx.clone()), true),
            }
        }
        Err(_) => (Value::new_null(ctx.clone()), true),
    };
    let own = message.source_endpoint == endpoint_id && endpoint_id != 0;
    let _ = deliver.call::<_, ()>((
        message.channel.clone(),
        data,
        message.origin.clone(),
        own,
        message.source_object as f64,
        is_error,
    ));
}

/// Whether this realm has a broadcast endpoint with queued
/// messages (worker/SW loops shorten their poll while true).
pub fn has_pending(bindings: &Rc<RefCell<BindingState>>) -> bool {
    bindings
        .borrow()
        .bc_endpoint
        .as_ref()
        .is_some_and(|endpoint| endpoint.has_pending())
}

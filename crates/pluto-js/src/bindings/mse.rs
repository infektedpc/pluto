//! `MediaSource` / `SourceBuffer` bindings (MSE record,
//! v0.10.52) — QuickJS side.
//!
//! The JS surface is the shim in `mse.js` (objects, async
//! `updating` queue, events); this module is its host:
//! `registry.mseHost` functions over the shared
//! [`pluto_media::MseState`]s in [`BindingState`], plus the
//! attach/detach wiring the media element drives
//! (`video.src = URL.createObjectURL(mediaSource)` and
//! `video.srcObject = mediaSource`). The tok-js prelude
//! implements the identical shim over op 1099
//! (`tok_host.rs::mse_op`).
//!
//! Attach semantics: attaching sets the MediaSource
//! `readyState` to `open` and queues `sourceopen` (the shim
//! fires it as a task); detaching (src changed away,
//! `srcObject = null`, `load()` with a non-MSE candidate)
//! sets `closed` and queues `sourceclose`. Every mutation
//! (append/remove/duration/endOfStream) re-syncs the
//! attached element's session and drains its events, so
//! `loadedmetadata` / `canplay` / `waiting` recovery fire
//! from the append task that caused them.

use std::cell::RefCell;
use std::rc::Rc;

use pluto_media::mse::{AppendMode, MseReadyState, MseState, SourceBufferState};
use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Value};

use crate::bindings::events::mint_standalone_target;
use crate::bindings::media::drain_and_fire;
use crate::bindings::{
    BindingState, js, js_null, registry, throw_dom, throw_type_error, to_dom_string,
};
use crate::host::DomKey;

/// Symbol key stamping a `MediaSource` id on its JS object
/// is unnecessary (the shim's WeakMap holds it); this helper
/// reads it back through the shim for `createObjectURL` /
/// `srcObject`.
pub fn media_source_id_of<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<u64> {
    let reg = registry(ctx).ok()?;
    let lookup: Function = reg.get("mseIdOfObject").ok()?;
    let id: Value = lookup.call((value.clone(),)).ok()?;
    id.as_number().map(|n| n as u64)
}

/// The JS `MediaSource` object for `id` (for `srcObject`).
pub fn media_source_object<'js>(
    ctx: &Ctx<'js>,
    id: u64,
) -> rquickjs::Result<Value<'js>> {
    let reg = registry(ctx)?;
    let lookup: Function = reg.get("mseObjectForId")?;
    lookup.call((id as f64,))
}

/// Notify the shim of an attach/detach transition
/// (`sourceopen` / `sourceclose`, fired as a task there).
fn notify<'js>(ctx: &Ctx<'js>, id: u64, event: &str) {
    if let Ok(reg) = registry(ctx)
        && let Ok(notify) = reg.get::<_, Function>("mseNotify")
    {
        let _: rquickjs::Result<Value> = notify.call((id as f64, event.to_string()));
    }
}

/// Re-sync the element attached to MediaSource `id` (if any)
/// and fire its drained media events.
fn sync_attached_element<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    mse_id: u64,
) -> rquickjs::Result<()> {
    let key = state.borrow().mse_attached_element.get(&mse_id).copied();
    if let Some(key) = key {
        if let Some(ms) = state.borrow_mut().media_states.get_mut(&key) {
            ms.session.sync_mse();
        }
        drain_and_fire(ctx, state, key)?;
    }
    Ok(())
}

/// Attach MediaSource `mse_id` to element `key`: detach any
/// other MediaSource first (`sourceclose`), open this one
/// (`sourceopen` queued by the shim), and point the session
/// at the shared state.
pub fn attach_mse<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    mse_id: u64,
) -> rquickjs::Result<()> {
    let current = state
        .borrow()
        .media_states
        .get(&key)
        .and_then(|ms| ms.mse_id);
    if current == Some(mse_id) {
        sync_attached_element(ctx, state, mse_id)?;
        return Ok(());
    }
    if current.is_some() {
        detach_mse(ctx, state, key)?;
    }
    // A MediaSource attached to another element detaches
    // there first (one element per MediaSource).
    let other = state
        .borrow()
        .mse_attached_element
        .get(&mse_id)
        .copied()
        .filter(|other| *other != key);
    if let Some(other) = other {
        detach_mse(ctx, state, other)?;
    }
    let mse_state = {
        let s = state.borrow();
        s.media_sources.get(&mse_id).cloned()
    };
    let Some(mse_state) = mse_state else {
        return Err(throw_type_error(ctx, "unknown MediaSource"));
    };
    mse_state.borrow_mut().ready_state = MseReadyState::Open;
    mse_state.borrow_mut().end_error = None;
    {
        let mut s = state.borrow_mut();
        s.mse_attached_element.insert(mse_id, key);
        let ms = s.media_states.entry(key).or_default();
        ms.mse_id = Some(mse_id);
        ms.candidates.clear();
        ms.candidate_idx = None;
        ms.loading = false;
        ms.session.attach_mse(mse_state);
    }
    notify(ctx, mse_id, "sourceopen");
    drain_and_fire(ctx, state, key)
}

/// Detach whatever MediaSource element `key` holds (if
/// any): `readyState` → `closed`, `sourceclose` queued.
pub fn detach_mse<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
) -> rquickjs::Result<()> {
    let mse_id = state
        .borrow()
        .media_states
        .get(&key)
        .and_then(|ms| ms.mse_id);
    let Some(mse_id) = mse_id else {
        return Ok(());
    };
    {
        let mut s = state.borrow_mut();
        s.mse_attached_element.remove(&mse_id);
        if let Some(ms) = s.media_states.get_mut(&key) {
            ms.mse_id = None;
            if ms.src_object_id == Some(mse_id) {
                ms.src_object_id = None;
            }
            ms.session.detach_mse();
        }
        if let Some(mse_state) = s.media_sources.get(&mse_id) {
            mse_state.borrow_mut().ready_state = MseReadyState::Closed;
        }
    }
    notify(ctx, mse_id, "sourceclose");
    Ok(())
}

/// Extract bytes from an ArrayBuffer / typed array / DataView
/// (the `blob.rs` part-bytes shape, without Blob/string
/// coercion: `appendBuffer` takes a BufferSource only).
fn buffer_source_bytes<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> rquickjs::Result<Vec<u8>> {
    if let Ok(buf) = rquickjs::ArrayBuffer::from_js(ctx, value.clone()) {
        // Synchronous copy; the slice cannot be invalidated.
        let bytes = unsafe { buf.as_bytes() }.unwrap_or(&[]);
        return Ok(bytes.to_vec());
    }
    if let Some(obj) = value.as_object()
        && let Ok(buffer) = obj
            .get::<_, Value>("buffer")
            .and_then(|b| rquickjs::ArrayBuffer::from_js(ctx, b))
    {
        let offset = obj
            .get::<_, Value>("byteOffset")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as usize;
        let len = obj
            .get::<_, Value>("byteLength")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as usize;
        let bytes = unsafe { buffer.as_bytes() }.unwrap_or(&[]);
        let start = offset.min(bytes.len());
        let end = offset.saturating_add(len).min(bytes.len());
        return Ok(bytes[start..end].to_vec());
    }
    Err(throw_type_error(
        ctx,
        "appendBuffer requires an ArrayBuffer or typed array",
    ))
}

use rquickjs::FromJs as _;

/// Install `registry.mseHost` + eval the `mse.js` shim.
pub fn install_mse<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let host = Object::new(ctx.clone()).map_err(|e| format!("mseHost: {e}"))?;
    macro_rules! host_fn {
        ($name:literal, $body:expr) => {{
            let b = Rc::clone(bindings);
            let f = Function::new(ctx.clone(), $body(b))
                .map_err(|e| format!("mseHost.{}: {e}", $name))?;
            host.set($name, f)
                .map_err(|e| format!("mseHost.{}: {e}", $name))?;
        }};
    }

    host_fn!("mintTarget", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, obj: Object<'js>| -> rquickjs::Result<()> {
            mint_standalone_target(&ctx, &b, &obj)?;
            Ok(())
        }
    });
    host_fn!("create", |b: Rc<RefCell<BindingState>>| {
        move |_ctx: Ctx<'js>| -> rquickjs::Result<f64> {
            let mut s = b.borrow_mut();
            let id = s.next_mse_id;
            s.next_mse_id += 1;
            s.media_sources
                .insert(id, Rc::new(RefCell::new(MseState::new())));
            Ok(id as f64)
        }
    });
    host_fn!("isTypeSupported", |_b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, mime: Value<'js>| -> rquickjs::Result<bool> {
            let mime = to_dom_string(&ctx, &mime)?;
            Ok(pluto_media::mse_is_type_supported(&mime))
        }
    });
    host_fn!("state", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, id: f64| -> rquickjs::Result<Value<'js>> {
            let obj = Object::new(ctx.clone())?;
            let s = b.borrow();
            match s.media_sources.get(&(id as u64)) {
                Some(state) => {
                    let state = state.borrow();
                    obj.set("readyState", state.ready_state.as_str())?;
                    match state.duration {
                        Some(d) => obj.set("duration", d)?,
                        None => obj.set("duration", js_null(&ctx))?,
                    }
                }
                None => {
                    obj.set("readyState", "closed")?;
                    obj.set("duration", js_null(&ctx))?;
                }
            }
            Ok(Value::from(obj))
        }
    });
    host_fn!("addSourceBuffer", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, id: f64, mime: Value<'js>| -> rquickjs::Result<f64> {
            let mime = to_dom_string(&ctx, &mime)?;
            let buffer = SourceBufferState::new(&mime)
                .map_err(|e| throw_dom(&ctx, e.name, &e.message))?;
            let mut s = b.borrow_mut();
            let Some(state) = s.media_sources.get(&(id as u64)).cloned() else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown MediaSource"));
            };
            if state.borrow().ready_state == MseReadyState::Closed {
                return Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "MediaSource readyState is closed",
                ));
            }
            let sb_id = s.next_source_buffer_id;
            s.next_source_buffer_id += 1;
            s.source_buffer_owner.insert(sb_id, id as u64);
            state
                .borrow_mut()
                .buffers
                .push((sb_id, Rc::new(RefCell::new(buffer))));
            Ok(sb_id as f64)
        }
    });
    host_fn!("removeSourceBuffer", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, id: f64, sb_id: f64| -> rquickjs::Result<()> {
            let mut s = b.borrow_mut();
            s.source_buffer_owner.remove(&(sb_id as u64));
            if let Some(state) = s.media_sources.get(&(id as u64)) {
                state
                    .borrow_mut()
                    .buffers
                    .retain(|(bid, _)| *bid != sb_id as u64);
            }
            drop(s);
            sync_attached_element(&ctx, &b, id as u64)
        }
    });
    host_fn!("setDuration", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, id: f64, value: f64| -> rquickjs::Result<()> {
            if value.is_nan() || value < 0.0 {
                return Err(throw_type_error(
                    &ctx,
                    "duration must be a non-negative number or Infinity",
                ));
            }
            {
                let s = b.borrow();
                let Some(state) = s.media_sources.get(&(id as u64)) else {
                    return Err(throw_dom(&ctx, "InvalidStateError", "unknown MediaSource"));
                };
                let mut state = state.borrow_mut();
                if state.ready_state == MseReadyState::Closed {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidStateError",
                        "MediaSource readyState is closed",
                    ));
                }
                state.duration = Some(value);
                if state.ready_state == MseReadyState::Ended {
                    // Setting duration after endOfStream
                    // reopens per spec.
                    state.ready_state = MseReadyState::Open;
                }
            }
            sync_attached_element(&ctx, &b, id as u64)
        }
    });
    host_fn!("endOfStream", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, id: f64, error: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let error = match error.0 {
                Some(v) if !v.is_null() && !v.is_undefined() => {
                    Some(to_dom_string(&ctx, &v)?)
                }
                _ => None,
            };
            {
                let s = b.borrow();
                let Some(state) = s.media_sources.get(&(id as u64)) else {
                    return Err(throw_dom(&ctx, "InvalidStateError", "unknown MediaSource"));
                };
                let mut state = state.borrow_mut();
                if state.ready_state == MseReadyState::Closed {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidStateError",
                        "MediaSource readyState is closed",
                    ));
                }
                state.ready_state = MseReadyState::Ended;
                state.end_error = error;
                if state.duration.is_none() {
                    state.duration = Some(state.max_buffered_end());
                }
            }
            sync_attached_element(&ctx, &b, id as u64)
        }
    });
    host_fn!("setLiveSeekableRange", |b: Rc<RefCell<BindingState>>| {
        move |_ctx: Ctx<'js>, id: f64, start: Opt<Value<'js>>, end: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let range = match (start.0, end.0) {
                (Some(s), Some(e)) if !s.is_null() && !e.is_null() => Some((
                    s.as_number().unwrap_or(0.0),
                    e.as_number().unwrap_or(0.0),
                )),
                _ => None,
            };
            let s = b.borrow();
            if let Some(state) = s.media_sources.get(&(id as u64)) {
                state.borrow_mut().live_seekable = range;
            }
            Ok(())
        }
    });

    // --- SourceBuffer host calls ---
    // Resolve (owner mse id, buffer) for a SourceBuffer id.
    fn resolve(
        b: &Rc<RefCell<BindingState>>,
        sb_id: u64,
    ) -> Option<(u64, Rc<RefCell<SourceBufferState>>)> {
        let s = b.borrow();
        let owner = *s.source_buffer_owner.get(&sb_id)?;
        let state = s.media_sources.get(&owner)?;
        let buffer = state.borrow().buffer(sb_id)?;
        Some((owner, buffer))
    }
    /// Reopen an ended MediaSource on append/remove/abort
    /// (spec); returns whether `sourceopen` should fire.
    fn reopen_if_ended(b: &Rc<RefCell<BindingState>>, owner: u64) -> bool {
        let s = b.borrow();
        if let Some(state) = s.media_sources.get(&owner) {
            let mut state = state.borrow_mut();
            if state.ready_state == MseReadyState::Ended {
                state.ready_state = MseReadyState::Open;
                state.end_error = None;
                return true;
            }
        }
        false
    }

    host_fn!("sbState", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64| -> rquickjs::Result<Value<'js>> {
            let obj = Object::new(ctx.clone())?;
            let Some((_, buffer)) = resolve(&b, sb_id as u64) else {
                obj.set("mode", "segments")?;
                obj.set("timestampOffset", 0.0)?;
                obj.set("appendWindowStart", 0.0)?;
                obj.set("appendWindowEnd", f64::INFINITY)?;
                obj.set("initSeen", false)?;
                obj.set("buffered", Value::from(Array::new(ctx.clone())?))?;
                obj.set("tracks", Value::from(Array::new(ctx.clone())?))?;
                return Ok(Value::from(obj));
            };
            let buffer = buffer.borrow();
            obj.set("mode", buffer.mode.as_str())?;
            obj.set("timestampOffset", buffer.timestamp_offset)?;
            obj.set("appendWindowStart", buffer.append_window_start)?;
            obj.set("appendWindowEnd", buffer.append_window_end)?;
            obj.set("initSeen", buffer.init_seen)?;
            let ranges = Array::new(ctx.clone())?;
            for (i, (start, end)) in buffer.buffered().iter().enumerate() {
                let pair = Array::new(ctx.clone())?;
                pair.set(0, *start)?;
                pair.set(1, *end)?;
                ranges.set(i, Value::from(pair))?;
            }
            obj.set("buffered", Value::from(ranges))?;
            let tracks = Array::new(ctx.clone())?;
            for (i, track) in buffer.tracks.iter().enumerate() {
                let t = Object::new(ctx.clone())?;
                t.set("id", track.id as f64)?;
                t.set(
                    "kind",
                    match track.kind {
                        pluto_media::MseTrackKind::Video => "video",
                        pluto_media::MseTrackKind::Audio => "audio",
                    },
                )?;
                t.set("language", track.language.clone())?;
                t.set("label", "")?;
                tracks.set(i, Value::from(t))?;
            }
            obj.set("tracks", Value::from(tracks))?;
            Ok(Value::from(obj))
        }
    });
    host_fn!("sbQuotaExceeded", |b: Rc<RefCell<BindingState>>| {
        move |_ctx: Ctx<'js>, sb_id: f64, len: f64| -> rquickjs::Result<bool> {
            Ok(resolve(&b, sb_id as u64)
                .map(|(_, buffer)| buffer.borrow().would_exceed_quota(len as usize))
                .unwrap_or(false))
        }
    });
    host_fn!("sbAppend", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, data: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let bytes = buffer_source_bytes(&ctx, &data)?;
            let Some((owner, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            let reopened = reopen_if_ended(&b, owner);
            let result = buffer.borrow_mut().append(&bytes);
            // Sync the element even on error (readyState /
            // buffered may have moved before the failure).
            sync_attached_element(&ctx, &b, owner)?;
            match result {
                Ok(_) => {
                    let obj = Object::new(ctx.clone())?;
                    obj.set("reopened", reopened)?;
                    Ok(Value::from(obj))
                }
                Err(e) => Err(throw_dom(&ctx, e.name, &e.message)),
            }
        }
    });
    host_fn!("sbRemove", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, start: f64, end: f64| -> rquickjs::Result<Value<'js>> {
            let Some((owner, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            let reopened = reopen_if_ended(&b, owner);
            buffer.borrow_mut().remove(start, end);
            sync_attached_element(&ctx, &b, owner)?;
            let obj = Object::new(ctx.clone())?;
            obj.set("reopened", reopened)?;
            Ok(Value::from(obj))
        }
    });
    host_fn!("sbAbort", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64| -> rquickjs::Result<Value<'js>> {
            let Some((owner, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            let reopened = reopen_if_ended(&b, owner);
            buffer.borrow_mut().abort_parser();
            sync_attached_element(&ctx, &b, owner)?;
            let obj = Object::new(ctx.clone())?;
            obj.set("reopened", reopened)?;
            Ok(Value::from(obj))
        }
    });
    host_fn!("sbSetMode", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, mode: Value<'js>| -> rquickjs::Result<()> {
            let mode = to_dom_string(&ctx, &mode)?;
            let Some((_, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            buffer.borrow_mut().mode = if mode == "sequence" {
                AppendMode::Sequence
            } else {
                AppendMode::Segments
            };
            Ok(())
        }
    });
    host_fn!("sbSetTimestampOffset", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, value: f64| -> rquickjs::Result<()> {
            let Some((_, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            buffer.borrow_mut().timestamp_offset = value;
            Ok(())
        }
    });
    host_fn!("sbSetAppendWindow", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, start: f64, end: f64| -> rquickjs::Result<()> {
            let Some((_, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            let mut buffer = buffer.borrow_mut();
            buffer.append_window_start = start;
            buffer.append_window_end = end;
            Ok(())
        }
    });
    host_fn!("sbChangeType", |b: Rc<RefCell<BindingState>>| {
        move |ctx: Ctx<'js>, sb_id: f64, mime: Value<'js>| -> rquickjs::Result<()> {
            let mime = to_dom_string(&ctx, &mime)?;
            let Some((owner, buffer)) = resolve(&b, sb_id as u64) else {
                return Err(throw_dom(&ctx, "InvalidStateError", "unknown SourceBuffer"));
            };
            buffer
                .borrow_mut()
                .change_type(&mime)
                .map_err(|e| throw_dom(&ctx, e.name, &e.message))?;
            sync_attached_element(&ctx, &b, owner)
        }
    });

    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("mseHost", host)
        .map_err(|e| format!("install mseHost: {e}"))?;
    ctx.eval::<(), _>(include_str!("mse.js"))
        .map_err(|e| format!("install MediaSource shim: {e}"))?;
    let _ = js::<i32>;
    Ok(())
}

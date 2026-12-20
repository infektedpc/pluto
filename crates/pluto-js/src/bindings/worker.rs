//! Dedicated Web Workers (record 165): `new Worker(url)` on the
//! page side, `DedicatedWorkerGlobalScope` on the worker side.
//!
//! # Where workers live
//!
//! A worker is a thread inside the renderer process, next to the
//! tab thread — the same process the tab's realm already runs
//! in, so the sandbox/process model is unchanged (one sandboxed
//! renderer process per tab; workers inherit that sandbox).
//! Each worker owns its own [`TabRealm`] (its own QuickJS
//! runtime + global) on its own thread, fully isolated from the
//! tab realm: no JS value ever crosses — messages cross as
//! [`CloneValue`], plain Rust data, over mpsc channels, exactly
//! like the fetch/WebSocket bridges. Rust holds ids and handles
//! only; the `Worker` JS object holds only its id (under a
//! symbol) plus its standalone-target registration.
//!
//! # Lifecycle / bounding
//!
//! `worker.terminate()` (and tab navigation / tab close, via
//! [`WorkerHandle`]'s `Drop`) sets an atomic flag the realm's
//! interrupt handler checks on every VM tick, so even a worker
//! stuck in `while (true) {}` aborts promptly and its thread
//! exits; the tab thread never blocks on it. A worker task
//! that merely runs long (not terminated) is bounded by the
//! realm's per-evaluation script budget (5 s), like a page
//! script: the task is interrupted, an `error` event fires on
//! the `Worker` object, and the worker stays alive for the
//! next message. Script load failures and uncaught errors
//! (top-level, message handler, timer, unhandled rejection)
//! likewise surface as `error` events, never silent death.
//!
//! # What is NOT built (named, not faked)
//!
//! Nested workers (`Worker` is undefined inside a worker),
//! `SharedWorker`, service workers (a later record),
//! `MessageChannel`/`MessagePort`, transferables other than
//! `ArrayBuffer`, cyclic/shared-reference structured clone
//! (a cycle throws `DataCloneError`; a shared reference is
//! duplicated), `worker-src` CSP enforcement (the script
//! fetch rides the fetch backend as a same-origin fetch).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rquickjs::function::{Opt, This};
use rquickjs::{Array, ArrayBuffer, Ctx, FromJs, Function, Object, Type, Value};

use crate::bindings::dom::host_of;
use crate::bindings::events::{
    dispatch_to_target, install_event_handler_property, mint_standalone_target,
};
use crate::bindings::fetch::{FetchBackend, FetchCompletion, FetchError, FetchRequest};
use crate::bindings::{
    BindingState, js, map_get, map_set, registry, registry_map, throw_dom, throw_type_error,
    to_dom_string,
};
use crate::engine::{EvalKind, JsEngine};
use crate::error::JsError;
use crate::module_loader::{ModuleSources, resolve_module_specifier, scan_module_imports};
use crate::realm::{RealmConfig, TabRealm};
use pluto_ipc::{CredentialsMode, Origin, RequestMode};

/// The worker id stored on a `Worker` object.
pub const WORKER_SYMBOL: &str = "pluto.worker";

/// How long the worker thread waits for one script/import fetch
/// before reporting a load error (the backend has its own caps;
/// this bounds a backend that never answers).
const FETCH_WAIT: Duration = Duration::from_secs(30);

/// Structured-clone payload, as plain Rust data. This is the
/// only shape that crosses between the tab realm and a worker
/// realm (in either direction).
#[derive(Debug, Clone)]
pub enum CloneValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    /// A `BigInt`, as its decimal string.
    BigInt(String),
    /// A `Date`, as milliseconds since the epoch (NaN = invalid).
    Date(f64),
    RegExp {
        source: String,
        flags: String,
    },
    Array(Vec<CloneValue>),
    Object(Vec<(String, CloneValue)>),
    Map(Vec<(CloneValue, CloneValue)>),
    Set(Vec<CloneValue>),
    ArrayBuffer(Vec<u8>),
    /// A typed-array view: constructor name + the viewed bytes.
    TypedArray {
        name: String,
        bytes: Vec<u8>,
    },
    DataView(Vec<u8>),
    Error {
        name: String,
        message: String,
    },
}

/// One event from a worker thread to the tab loop. Drained by
/// `TabJs` into Networking-source tasks, like fetch completions.
#[derive(Debug)]
pub enum WorkerEvent {
    Message {
        id: u64,
        data: CloneValue,
        origin: String,
    },
    Error {
        id: u64,
        message: String,
        filename: String,
    },
}

/// One command from the tab to a worker thread.
enum WorkerCommand {
    Message(CloneValue),
    Terminate,
}

/// The tab-side handle for one worker (plain Rust data in
/// [`BindingState::workers`]). Dropping it terminates the
/// worker, so tab navigation (fresh `BindingState`) and tab
/// close both tear workers down.
pub struct WorkerHandle {
    tx: mpsc::Sender<WorkerCommand>,
    terminate: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    /// The standalone-target registry id (for dispatch).
    pub target_id: u64,
    pub name: String,
    pub url: String,
    /// When the worker spawned (the tab loop's idle grace
    /// window starts here, before any event has drained).
    pub spawned_at: Instant,
}

impl WorkerHandle {
    /// Terminate the worker: set the interrupt flag (aborts
    /// running JS on the next VM tick) and wake the thread.
    /// Fire-and-forget — the tab thread never joins it.
    pub fn terminate(&self) {
        self.terminate.store(true, Ordering::SeqCst);
        let _ = self.tx.send(WorkerCommand::Terminate);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn is_terminated(&self) -> bool {
        self.terminate.load(Ordering::SeqCst)
    }

    fn post(&self, data: CloneValue) {
        if !self.is_terminated() {
            let _ = self.tx.send(WorkerCommand::Message(data));
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.terminate();
    }
}

// ------------------------------------------------------- structured clone

/// The typed-array constructor names structured clone carries.
const TYPED_ARRAYS: &[&str] = &[
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
];

/// Classify a JS object for structured clone, via the
/// `Object.prototype.toString` tag (realm-proof, unlike
/// `instanceof` against this realm's constructors — the value
/// always comes from this realm anyway, but the tag also
/// separates `ArrayBuffer` from views uniformly).
fn clone_tag<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    let Ok(to_string) = ctx.eval::<Function, _>("Object.prototype.toString") else {
        return String::new();
    };
    let Ok(tag) = to_string.call::<_, String>((This(value.clone()),)) else {
        return String::new();
    };
    tag.trim_start_matches("[object ")
        .trim_end_matches(']')
        .to_string()
}

/// Clone a JS value into [`CloneValue`]. `Err` is the
/// `DataCloneError` message. Cycles throw (named limit);
/// functions, symbols, DOM nodes, and host objects throw.
pub fn clone_from_js<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<CloneValue, String> {
    let mut stack: Vec<Value<'js>> = Vec::new();
    clone_inner(ctx, value, &mut stack, 0)
}

fn clone_inner<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    stack: &mut Vec<Value<'js>>,
    depth: usize,
) -> Result<CloneValue, String> {
    if depth > 512 {
        return Err("value is nested too deeply to clone".to_string());
    }
    match value.type_of() {
        Type::Undefined => return Ok(CloneValue::Undefined),
        Type::Null => return Ok(CloneValue::Null),
        Type::Bool => return Ok(CloneValue::Bool(value.as_bool().unwrap_or(false))),
        Type::Int | Type::Float => {
            return Ok(CloneValue::Number(value.as_number().unwrap_or(f64::NAN)));
        }
        Type::String => {
            return Ok(CloneValue::String(
                value
                    .as_string()
                    .and_then(|s| s.to_string().ok())
                    .unwrap_or_default(),
            ));
        }
        Type::Function | Type::Constructor | Type::Symbol => {
            return Err("value cannot be cloned".to_string());
        }
        _ => {}
    }
    // BigInt has no dedicated Type arm we can rely on across
    // engine versions; the tag/typeof check in JS is exact.
    if value.is_object() {
        // fall through to object handling below
    } else {
        // BigInt (or anything else primitive-shaped): render via
        // String() and tag it if typeof says bigint.
        let ty: String = ctx
            .eval::<Function, _>("(v) => typeof v")
            .and_then(|f| f.call((value.clone(),)))
            .unwrap_or_default();
        if ty == "bigint" {
            let text: String = ctx
                .eval::<Function, _>("(v) => v.toString()")
                .and_then(|f| f.call((value.clone(),)))
                .unwrap_or_default();
            return Ok(CloneValue::BigInt(text));
        }
        if ty == "symbol" || ty == "function" {
            return Err("value cannot be cloned".to_string());
        }
        return Ok(CloneValue::Undefined);
    }
    let obj = value.as_object().expect("object checked above");
    if stack.iter().any(|v| v == value) {
        return Err("cyclic values cannot be cloned".to_string());
    }
    // Host objects (DOM nodes, Blob, URL, Worker, …) carry a
    // pluto.* symbol id; none of them are cloneable in v1.
    for sym_name in [
        crate::bindings::DOMKEY_SYMBOL,
        "pluto.blob",
        crate::bindings::URL_SYMBOL,
        WORKER_SYMBOL,
    ] {
        if let Ok(sym) = rquickjs::Symbol::new_global(ctx.clone(), sym_name)
            && let Ok(v) = obj.get::<_, Value>(sym.as_atom())
            && !v.is_undefined()
        {
            return Err("host objects cannot be cloned".to_string());
        }
    }
    let tag = clone_tag(ctx, value);
    stack.push(value.clone());
    let result = (|| -> Result<CloneValue, String> {
        match tag.as_str() {
            "Array" => {
                let arr = obj
                    .clone()
                    .into_array()
                    .ok_or_else(|| "array expected".to_string())?;
                let mut out = Vec::with_capacity(arr.len());
                for i in 0..arr.len() {
                    let item: Value = arr.get(i).map_err(|e| e.to_string())?;
                    out.push(clone_inner(ctx, &item, stack, depth + 1)?);
                }
                Ok(CloneValue::Array(out))
            }
            "Date" => {
                let ms: f64 = obj
                    .get::<_, Function>("getTime")
                    .and_then(|f| f.call((This(obj.clone()),)))
                    .unwrap_or(f64::NAN);
                Ok(CloneValue::Date(ms))
            }
            "RegExp" => Ok(CloneValue::RegExp {
                source: obj.get("source").unwrap_or_default(),
                flags: obj.get("flags").unwrap_or_default(),
            }),
            "Map" => {
                let entries: Array = obj
                    .get::<_, Function>("entries")
                    .and_then(|f| f.call((This(obj.clone()),)))
                    .and_then(|v: Value| {
                        v.as_object()
                            .and_then(|o| o.clone().into_array())
                            .ok_or_else(|| {
                                rquickjs::Error::new_from_js_message(
                                    "TypeError",
                                    "Map",
                                    "entries not iterable to array",
                                )
                            })
                    })
                    .or_else(|_| -> rquickjs::Result<Array> {
                        // Map iterator is not an Array; materialise
                        // through Array.from in JS.
                        let from: Function = ctx.eval("Array.from")?;
                        let v: Value = from.call((value.clone(),))?;
                        v.as_object()
                            .and_then(|o| o.clone().into_array())
                            .ok_or_else(|| {
                                rquickjs::Error::new_from_js_message(
                                    "TypeError",
                                    "Map",
                                    "Array.from failed",
                                )
                            })
                    })
                    .map_err(|e: rquickjs::Error| e.to_string())?;
                let mut out = Vec::with_capacity(entries.len());
                for i in 0..entries.len() {
                    let pair: Value = entries.get(i).map_err(|e| e.to_string())?;
                    let pair = pair
                        .as_object()
                        .and_then(|o| o.clone().into_array())
                        .ok_or_else(|| "map entry expected".to_string())?;
                    let k: Value = pair.get(0).map_err(|e| e.to_string())?;
                    let v: Value = pair.get(1).map_err(|e| e.to_string())?;
                    out.push((
                        clone_inner(ctx, &k, stack, depth + 1)?,
                        clone_inner(ctx, &v, stack, depth + 1)?,
                    ));
                }
                Ok(CloneValue::Map(out))
            }
            "Set" => {
                let from: Function = ctx.eval("Array.from").map_err(|e| e.to_string())?;
                let v: Value = from.call((value.clone(),)).map_err(|e| e.to_string())?;
                let arr = v
                    .as_object()
                    .and_then(|o| o.clone().into_array())
                    .ok_or_else(|| "set expected".to_string())?;
                let mut out = Vec::with_capacity(arr.len());
                for i in 0..arr.len() {
                    let item: Value = arr.get(i).map_err(|e| e.to_string())?;
                    out.push(clone_inner(ctx, &item, stack, depth + 1)?);
                }
                Ok(CloneValue::Set(out))
            }
            "ArrayBuffer" | "SharedArrayBuffer" => {
                let buf = ArrayBuffer::from_js(ctx, value.clone())
                    .map_err(|_| "detached ArrayBuffer cannot be cloned".to_string())?;
                // SAFETY: synchronous copy; no JS runs while the
                // slice is alive.
                let bytes = unsafe { buf.as_bytes() }
                    .ok_or_else(|| "detached ArrayBuffer cannot be cloned".to_string())?;
                Ok(CloneValue::ArrayBuffer(bytes.to_vec()))
            }
            "DataView" => Ok(CloneValue::DataView(view_bytes(ctx, obj)?)),
            name if TYPED_ARRAYS.contains(&name) => Ok(CloneValue::TypedArray {
                name: name.to_string(),
                bytes: view_bytes(ctx, obj)?,
            }),
            "Error" => Ok(CloneValue::Error {
                name: obj.get("name").unwrap_or_else(|_| "Error".to_string()),
                message: obj.get("message").unwrap_or_default(),
            }),
            "Object" => {
                let keys_fn: Function = ctx.eval("Object.keys").map_err(|e| e.to_string())?;
                let keys_val: Value = keys_fn.call((value.clone(),)).map_err(|e| e.to_string())?;
                let keys = keys_val
                    .as_object()
                    .and_then(|o| o.clone().into_array())
                    .ok_or_else(|| "keys expected".to_string())?;
                let mut out = Vec::with_capacity(keys.len());
                for i in 0..keys.len() {
                    let key: String = keys.get(i).map_err(|e| e.to_string())?;
                    let item: Value = obj.get(key.as_str()).map_err(|e| e.to_string())?;
                    out.push((key, clone_inner(ctx, &item, stack, depth + 1)?));
                }
                Ok(CloneValue::Object(out))
            }
            other => Err(format!("{other} cannot be cloned")),
        }
    })();
    stack.pop();
    result
}

/// The viewed bytes of a typed array / DataView.
fn view_bytes<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<Vec<u8>, String> {
    let buffer_val: Value = obj.get("buffer").map_err(|e| e.to_string())?;
    let buffer = ArrayBuffer::from_js(ctx, buffer_val)
        .map_err(|_| "detached buffer cannot be cloned".to_string())?;
    let offset = obj.get::<_, f64>("byteOffset").unwrap_or(0.0) as usize;
    let len = obj.get::<_, f64>("byteLength").unwrap_or(0.0) as usize;
    // SAFETY: synchronous copy; no JS runs while the slice lives.
    let bytes = unsafe { buffer.as_bytes() }
        .ok_or_else(|| "detached buffer cannot be cloned".to_string())?;
    let start = offset.min(bytes.len());
    let end = offset.saturating_add(len).min(bytes.len());
    Ok(bytes[start..end].to_vec())
}

/// Materialise a [`CloneValue`] as a JS value in `ctx`'s realm.
pub fn clone_to_js<'js>(ctx: &Ctx<'js>, value: &CloneValue) -> rquickjs::Result<Value<'js>> {
    match value {
        CloneValue::Undefined => Ok(js(ctx, rquickjs::Undefined)),
        CloneValue::Null => Ok(js(ctx, rquickjs::Null)),
        CloneValue::Bool(b) => Ok(js(ctx, *b)),
        CloneValue::Number(n) => Ok(js(ctx, *n)),
        CloneValue::String(s) => Ok(js(ctx, s.clone())),
        CloneValue::BigInt(text) => {
            let ctor: Function = ctx.globals().get("BigInt")?;
            ctor.call((text.clone(),))
        }
        CloneValue::Date(ms) => {
            let ctor: Function = ctx.globals().get("Date")?;
            // `new Date(ms)` via Reflect.construct (a plain call
            // ignores the argument).
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let args = Array::new(ctx.clone())?;
            args.set(0, *ms)?;
            construct.call((ctor, args))
        }
        CloneValue::RegExp { source, flags } => {
            let ctor: Function = ctx.globals().get("RegExp")?;
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let args = Array::new(ctx.clone())?;
            args.set(0, source.clone())?;
            args.set(1, flags.clone())?;
            construct.call((ctor, args))
        }
        CloneValue::Array(items) => {
            let arr = Array::new(ctx.clone())?;
            for (i, item) in items.iter().enumerate() {
                arr.set(i, clone_to_js(ctx, item)?)?;
            }
            Ok(Value::from(arr))
        }
        CloneValue::Object(entries) => {
            let obj = Object::new(ctx.clone())?;
            for (key, item) in entries {
                obj.set(key.as_str(), clone_to_js(ctx, item)?)?;
            }
            Ok(Value::from(obj))
        }
        CloneValue::Map(entries) => {
            let ctor: Function = ctx.globals().get("Map")?;
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let empty = Array::new(ctx.clone())?;
            let map: Object = construct.call((ctor, empty))?;
            let set: Function = map.get("set")?;
            for (k, v) in entries {
                let _: Value = set.call((
                    This(map.clone()),
                    clone_to_js(ctx, k)?,
                    clone_to_js(ctx, v)?,
                ))?;
            }
            Ok(Value::from(map))
        }
        CloneValue::Set(items) => {
            let ctor: Function = ctx.globals().get("Set")?;
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let empty = Array::new(ctx.clone())?;
            let set_obj: Object = construct.call((ctor, empty))?;
            let add: Function = set_obj.get("add")?;
            for item in items {
                let _: Value = add.call((This(set_obj.clone()), clone_to_js(ctx, item)?))?;
            }
            Ok(Value::from(set_obj))
        }
        CloneValue::ArrayBuffer(bytes) => {
            let buf = ArrayBuffer::new_copy(ctx.clone(), bytes.as_slice())?;
            Ok(buf.into_value())
        }
        CloneValue::TypedArray { name, bytes } => {
            let buf = ArrayBuffer::new_copy(ctx.clone(), bytes.as_slice())?;
            let ctor: Function = ctx.globals().get(name.as_str())?;
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let args = Array::new(ctx.clone())?;
            args.set(0, buf.into_value())?;
            construct.call((ctor, args))
        }
        CloneValue::DataView(bytes) => {
            let buf = ArrayBuffer::new_copy(ctx.clone(), bytes.as_slice())?;
            let ctor: Function = ctx.globals().get("DataView")?;
            let reflect: Object = ctx.globals().get("Reflect")?;
            let construct: Function = reflect.get("construct")?;
            let args = Array::new(ctx.clone())?;
            args.set(0, buf.into_value())?;
            construct.call((ctor, args))
        }
        CloneValue::Error { name, message } => {
            let err: Object = ctx.eval(format!("new Error({message:?})"))?;
            err.set("name", name.clone())?;
            Ok(Value::from(err))
        }
    }
}

/// Parse a `postMessage` transfer argument (an array, or an
/// options object with a `transfer` array) and detach every
/// `ArrayBuffer` in it. Called AFTER the payload cloned
/// successfully, so a failed clone leaves buffers intact.
/// Non-ArrayBuffer transferables throw `DataCloneError`.
pub(crate) fn detach_transfers<'js>(
    ctx: &Ctx<'js>,
    transfer: Option<&Value<'js>>,
) -> rquickjs::Result<()> {
    let Some(transfer) = transfer else {
        return Ok(());
    };
    if transfer.is_undefined() || transfer.is_null() {
        return Ok(());
    }
    let list: Value = if transfer
        .as_object()
        .and_then(|o| o.clone().into_array())
        .is_some()
    {
        transfer.clone()
    } else if let Some(obj) = transfer.as_object() {
        match obj.get::<_, Value>("transfer") {
            Ok(v) if !v.is_undefined() && !v.is_null() => v,
            _ => return Ok(()),
        }
    } else {
        return Ok(());
    };
    let Some(arr) = list.as_object().and_then(|o| o.clone().into_array()) else {
        return Err(throw_dom(
            ctx,
            "DataCloneError",
            "transfer must be an array of transferable objects",
        ));
    };
    // Validate first, detach second: a bad entry must not leave
    // earlier buffers detached when the call throws.
    let mut buffers: Vec<ArrayBuffer<'js>> = Vec::with_capacity(arr.len());
    for i in 0..arr.len() {
        let item: Value = arr.get(i)?;
        match ArrayBuffer::from_js(ctx, item) {
            Ok(buf) => buffers.push(buf),
            Err(_) => {
                return Err(throw_dom(
                    ctx,
                    "DataCloneError",
                    "only ArrayBuffer transferables are supported",
                ));
            }
        }
    }
    for buf in &mut buffers {
        buf.detach();
    }
    Ok(())
}

// ------------------------------------------------------------- tab side

/// Install `Worker` (+ `MessageEvent` / `ErrorEvent` if absent)
/// on the page global. `worker_tx` carries worker events to the
/// tab loop.
pub fn install_worker<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    worker_tx: mpsc::Sender<WorkerEvent>,
) -> Result<(), String> {
    let globals = ctx.globals();
    install_message_event_globals(ctx)?;
    install_worker_prototype(ctx, bindings)?;
    let b = Rc::clone(bindings);
    let factory = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              url: Value<'js>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            worker_new(&ctx, &b, &worker_tx, url, options.0)
        },
    )
    .map_err(|e| format!("Worker factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("workerFactory", factory)
        .map_err(|e| format!("install Worker factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.Worker = function Worker(url, options) { \
           if (!(this instanceof Worker)) throw new TypeError('Worker constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].workerFactory(url, options); \
         };",
    )
    .map_err(|e| format!("install Worker: {e}"))?;
    let ctor: Object = globals.get("Worker").map_err(|e| e.to_string())?;
    ctor.set(
        "prototype",
        registry_map(ctx, "prototypes")
            .map_err(|e| e.to_string())?
            .get::<_, Object>("worker")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Worker.prototype: {e}"))?;
    Ok(())
}

/// `MessageEvent` / `ErrorEvent` globals (shared by the page
/// realm and worker realms): real constructors over `Event`,
/// carrying the spec fields.
pub fn install_message_event_globals<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    ctx.eval::<(), _>(
        "if (typeof globalThis.MessageEvent !== 'function') { \
           globalThis.MessageEvent = function MessageEvent(type, init) { \
             if (!(this instanceof MessageEvent)) throw new TypeError('MessageEvent constructor requires new'); \
             Event.call(this, type, init); \
             this.data = (init && 'data' in init) ? init.data : null; \
             this.origin = (init && 'origin' in init) ? String(init.origin) : ''; \
             this.lastEventId = (init && 'lastEventId' in init) ? String(init.lastEventId) : ''; \
             this.source = (init && 'source' in init) ? init.source : null; \
             this.ports = (init && init.ports) ? init.ports : []; \
           }; \
           MessageEvent.prototype = Object.create(Event.prototype); \
           MessageEvent.prototype.constructor = MessageEvent; \
         } \
         if (typeof globalThis.ErrorEvent !== 'function') { \
           globalThis.ErrorEvent = function ErrorEvent(type, init) { \
             if (!(this instanceof ErrorEvent)) throw new TypeError('ErrorEvent constructor requires new'); \
             Event.call(this, type, init); \
             this.message = (init && 'message' in init) ? String(init.message) : ''; \
             this.filename = (init && 'filename' in init) ? String(init.filename) : ''; \
             this.lineno = (init && 'lineno' in init) ? Number(init.lineno) : 0; \
             this.colno = (init && 'colno' in init) ? Number(init.colno) : 0; \
             this.error = (init && 'error' in init) ? init.error : null; \
           }; \
           ErrorEvent.prototype = Object.create(Event.prototype); \
           ErrorEvent.prototype.constructor = ErrorEvent; \
         }",
    )
    .map_err(|e| format!("install MessageEvent/ErrorEvent: {e}"))?;
    Ok(())
}

fn install_worker_prototype<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    let event_target_proto: Object = protos
        .get("eventTarget")
        .map_err(|e| format!("EventTarget proto: {e}"))?;
    let proto = Object::new_proto(ctx.clone(), Some(&event_target_proto))
        .map_err(|e| format!("Worker proto: {e}"))?;

    let b = Rc::clone(bindings);
    let post_message = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Value<'js>>,
              data: Value<'js>,
              transfer: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let id = worker_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "postMessage called on a non-Worker"))?;
            let cloned =
                clone_from_js(&ctx, &data).map_err(|m| throw_dom(&ctx, "DataCloneError", &m))?;
            detach_transfers(&ctx, transfer.0.as_ref())?;
            if let Some(handle) = b.borrow().workers.get(&id) {
                handle.post(cloned);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("Worker.postMessage: {e}"))?;
    proto
        .set("postMessage", post_message)
        .map_err(|e| format!("Worker.postMessage: {e}"))?;

    let b = Rc::clone(bindings);
    let terminate = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Value<'js>>| -> rquickjs::Result<()> {
            let id = worker_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "terminate called on a non-Worker"))?;
            if let Some(handle) = b.borrow().workers.get(&id) {
                handle.terminate();
            }
            Ok(())
        },
    )
    .map_err(|e| format!("Worker.terminate: {e}"))?;
    proto
        .set("terminate", terminate)
        .map_err(|e| format!("Worker.terminate: {e}"))?;

    protos
        .set("worker", proto)
        .map_err(|e| format!("prototypes worker: {e}"))?;
    Ok(())
}

/// The worker id stored on a `Worker` object.
fn worker_id_of<'js>(ctx: &Ctx<'js>, this: &Value<'js>) -> Option<u64> {
    let obj = this.as_object()?;
    let sym = rquickjs::Symbol::new_global(ctx.clone(), WORKER_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// What the worker thread needs to start. Plain Rust data.
struct WorkerStart {
    id: u64,
    /// The resolved script URL (`location.href`).
    url: String,
    /// Inline source for `blob:` / `data:` workers; `None`
    /// means fetch `url` through the backend.
    source: Option<String>,
    module: bool,
    name: String,
    /// The creator document's serialized origin.
    creator_origin: String,
    backend: Option<Arc<dyn FetchBackend>>,
    /// The tab's service worker manager (round R10:
    /// worker Cache Storage shares the page store).
    sw_manager: Arc<crate::bindings::service_worker::SwManager>,
    event_tx: mpsc::Sender<WorkerEvent>,
    terminate: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

/// `new Worker(url, options?)`.
fn worker_new<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    worker_tx: &mpsc::Sender<WorkerEvent>,
    url: Value<'js>,
    options: Option<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let url_str = to_dom_string(ctx, &url)?;
    let mut module = false;
    let mut name = String::new();
    if let Some(opts) = options.as_ref().and_then(|v| v.as_object()) {
        if let Ok(ty) = opts.get::<_, String>("type") {
            match ty.as_str() {
                "classic" | "" => {}
                "module" => module = true,
                other => {
                    return Err(throw_type_error(
                        ctx,
                        &format!("Worker: unsupported type {other:?}"),
                    ));
                }
            }
        }
        if let Ok(n) = opts.get::<_, String>("name") {
            name = n;
        }
    }
    let host = host_of(bindings).map_err(|e| throw_type_error(ctx, &e))?;
    let base = host
        .borrow()
        .effective_base_url()
        .unwrap_or_else(|| "about:blank".to_string());
    let doc_url = host.borrow().document_url().unwrap_or_default();
    let creator_origin = Origin::from_url(&doc_url);
    let parsed = url::Url::parse(&url_str)
        .ok()
        .or_else(|| url::Url::parse(&base).ok()?.join(&url_str).ok())
        .ok_or_else(|| throw_dom(ctx, "SyntaxError", "Worker: the URL could not be parsed"))?;

    // Resolve the script source shape + same-origin rule.
    // Classic and module worker scripts are same-origin only
    // (HTML spec); a cross-origin URL throws SecurityError
    // synchronously from the constructor. `blob:` / `data:`
    // inherit the creator origin and carry inline source.
    let (script_url, source) = match parsed.scheme() {
        "http" | "https" => {
            let script_origin = Origin::from_url(parsed.as_str());
            if !script_origin.is_same_origin(&creator_origin) {
                return Err(throw_dom(
                    ctx,
                    "SecurityError",
                    "Worker: script is not same-origin with the document",
                ));
            }
            (parsed.to_string(), None)
        }
        "blob" => {
            let blob_id = bindings.borrow().blob_urls.get(parsed.as_str()).copied();
            let bytes =
                blob_id.and_then(|bid| bindings.borrow().blobs.get(&bid).map(|d| d.bytes.clone()));
            match bytes {
                Some(bytes) => (
                    parsed.to_string(),
                    Some(String::from_utf8_lossy(&bytes).into_owned()),
                ),
                None => {
                    return Err(throw_dom(
                        ctx,
                        "SecurityError",
                        "Worker: blob URL is not known to this document",
                    ));
                }
            }
        }
        "data" => {
            let text = parse_data_url(parsed.as_str())
                .ok_or_else(|| throw_dom(ctx, "SyntaxError", "Worker: malformed data: URL"))?;
            (parsed.to_string(), Some(text))
        }
        scheme => {
            return Err(throw_dom(
                ctx,
                "SecurityError",
                &format!("Worker: unsupported URL scheme {scheme}:"),
            ));
        }
    };

    let id = {
        let mut s = bindings.borrow_mut();
        let id = s.next_worker_id;
        s.next_worker_id += 1;
        id
    };
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get("worker")?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = rquickjs::Symbol::new_global(ctx.clone(), WORKER_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let target_id = mint_standalone_target(ctx, bindings, &obj)?;
    let workers_map = registry_map(ctx, "workers")?;
    map_set(ctx, &workers_map, id, Value::from(obj.clone()))?;
    for event_name in ["message", "messageerror", "error"] {
        install_event_handler_property(ctx, bindings, &obj, target_id, event_name)
            .map_err(|e| throw_type_error(ctx, &e))?;
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
    let terminate = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let start = WorkerStart {
        id,
        url: script_url.clone(),
        source,
        module,
        name: name.clone(),
        creator_origin: creator_origin.serialize(),
        backend: bindings.borrow().fetch_backend.clone(),
        sw_manager: Arc::clone(&bindings.borrow().sw_manager),
        event_tx: worker_tx.clone(),
        terminate: Arc::clone(&terminate),
        alive: Arc::clone(&alive),
    };
    bindings.borrow_mut().workers.insert(
        id,
        WorkerHandle {
            tx: cmd_tx,
            terminate,
            alive,
            target_id,
            name,
            url: script_url,
            spawned_at: Instant::now(),
        },
    );
    let thread_name = format!("pluto-worker-{id}");
    let spawn = std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || worker_main(start, cmd_rx));
    if let Err(e) = spawn {
        // Thread spawn failure is a load failure, reported as
        // an error event like any other.
        let _ = worker_tx.send(WorkerEvent::Error {
            id,
            message: format!("Worker: could not start worker thread: {e}"),
            filename: String::new(),
        });
        if let Some(handle) = bindings.borrow().workers.get(&id) {
            handle.alive.store(false, Ordering::SeqCst);
        }
    }
    Ok(Value::from(obj))
}

/// Parse a `data:` URL into its text payload (percent-decoded,
/// or base64 when `;base64` is present).
fn parse_data_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.to_ascii_lowercase().ends_with(";base64") {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .ok()?;
        String::from_utf8(bytes).ok()
    } else {
        percent_decode(data)
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Dispatch one worker event into the tab realm (called from
/// `TabJs`'s Networking task). A worker that was terminated or
/// navigated away from simply has no object to dispatch on.
pub fn dispatch_worker_event<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    event: WorkerEvent,
) -> rquickjs::Result<()> {
    match event {
        WorkerEvent::Message { id, data, origin } => {
            let Some(target_id) = bindings.borrow().workers.get(&id).map(|h| h.target_id) else {
                return Ok(());
            };
            let workers_map = registry_map(ctx, "workers")?;
            let worker_obj = map_get(ctx, &workers_map, id)?;
            let event_obj: Object = ctx.eval("new MessageEvent('message')")?;
            event_obj.set("data", clone_to_js(ctx, &data)?)?;
            event_obj.set("origin", origin)?;
            event_obj.set("source", worker_obj)?;
            dispatch_to_target(ctx, bindings, target_id, &event_obj, "message")?;
            Ok(())
        }
        WorkerEvent::Error {
            id,
            message,
            filename,
        } => {
            let Some(target_id) = bindings.borrow().workers.get(&id).map(|h| h.target_id) else {
                return Ok(());
            };
            let event_obj: Object = ctx.eval("new ErrorEvent('error')")?;
            event_obj.set("message", message)?;
            event_obj.set("filename", filename)?;
            dispatch_to_target(ctx, bindings, target_id, &event_obj, "error")?;
            Ok(())
        }
    }
}

/// Terminate every live worker (tab navigation). Handles stay
/// in the map (queued events dispatch harmlessly); the fresh
/// `BindingState` on navigation drops them anyway.
pub fn terminate_all_workers(bindings: &Rc<RefCell<BindingState>>) {
    for handle in bindings.borrow().workers.values() {
        handle.terminate();
    }
}

/// True while any worker thread is alive.
pub fn any_worker_alive(bindings: &Rc<RefCell<BindingState>>) -> bool {
    bindings.borrow().workers.values().any(|h| h.is_alive())
}

/// True while a live worker spawned within `window` — the tab
/// loop's idle grace before the first event drains.
pub fn any_worker_recently_spawned(bindings: &Rc<RefCell<BindingState>>, window: Duration) -> bool {
    bindings
        .borrow()
        .workers
        .values()
        .any(|h| h.is_alive() && h.spawned_at.elapsed() < window)
}

// ---------------------------------------------------------- worker side

/// Per-worker loop state, shared with the host-function
/// closures installed in the worker realm (single thread —
/// `Rc` is fine, nothing here crosses threads).
struct WorkerLoop {
    timers: Vec<WorkerTimer>,
    next_timer_id: u64,
    closed: Cell<bool>,
    /// In-flight `fetch()` ids (completions arrive on the
    /// fetch channel; the promise halves live JS-side).
    pending_fetches: std::collections::HashSet<u64>,
    next_fetch_seq: u64,
    started: Instant,
}

struct WorkerTimer {
    id: u64,
    deadline: Instant,
    interval: Option<Duration>,
}

/// A blocking fetch through the backend, from the worker
/// thread. Returns `(status, status_text, headers, body)`.
/// The request id lives in a high-bit namespace so it can
/// never collide with the tab's fetch ids in the backend's
/// token map.
/// `(status, status_text, headers, body)` from a blocking
/// backend fetch.
type BlockingFetch = Result<(u16, String, Vec<(String, String)>, Vec<u8>), String>;

pub(crate) fn fetch_blocking(
    backend: &Arc<dyn FetchBackend>,
    worker_id: u64,
    seq: u64,
    url: &str,
    mode: RequestMode,
    terminate: &AtomicBool,
) -> BlockingFetch {
    fetch_blocking_with_headers(backend, worker_id, seq, url, mode, terminate, Vec::new())
}

/// `fetch_blocking` with extra request headers (record 166:
/// service worker script fetches send `Cache-Control:
/// no-cache` so an update check never byte-compares against
/// a stale HTTP-cache copy, matching the spec's script
/// update fetch).
pub(crate) fn fetch_blocking_with_headers(
    backend: &Arc<dyn FetchBackend>,
    worker_id: u64,
    seq: u64,
    url: &str,
    mode: RequestMode,
    terminate: &AtomicBool,
    headers: Vec<(String, String)>,
) -> BlockingFetch {
    let (tx, rx) = mpsc::channel::<FetchCompletion>();
    let id = 0x8000_0000_0000_0000u64 | (worker_id << 32) | (seq & 0xffff_ffff);
    backend.start_fetch(
        FetchRequest {
            id,
            url: url.to_string(),
            method: "GET".to_string(),
            headers,
            body: None,
            mode,
            credentials: CredentialsMode::SameOrigin,
        },
        tx,
    );
    let deadline = Instant::now() + FETCH_WAIT;
    loop {
        if terminate.load(Ordering::SeqCst) {
            backend.cancel_fetch(id);
            return Err("worker terminated".to_string());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(completion) => {
                return match completion.result {
                    Ok(resp) => Ok((resp.status, resp.status_text, resp.headers, resp.body)),
                    Err(FetchError::Network(m)) => Err(m),
                    Err(FetchError::InvalidUrl(m)) => Err(m),
                    Err(FetchError::Cancelled) => Err("fetch cancelled".to_string()),
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    backend.cancel_fetch(id);
                    return Err(format!("fetch timed out: {url}"));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("fetch backend went away".to_string());
            }
        }
    }
}

/// Send an error event to the tab (unless terminating — a
/// terminated worker reports nothing further).
fn report_error(start: &WorkerStart, message: String) {
    if !start.terminate.load(Ordering::SeqCst) {
        let _ = start.event_tx.send(WorkerEvent::Error {
            id: start.id,
            message,
            filename: start.url.clone(),
        });
    }
}

/// The worker thread body: fetch (or take inline) the script,
/// build the realm + `DedicatedWorkerGlobalScope`, evaluate,
/// then run the worker event loop until terminate/close.
fn worker_main(start: WorkerStart, cmd_rx: mpsc::Receiver<WorkerCommand>) {
    // `alive` clears on every exit path.
    struct AliveGuard(Arc<AtomicBool>);
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _alive = AliveGuard(Arc::clone(&start.alive));

    // 1. Script source.
    let source = match &start.source {
        Some(source) => source.clone(),
        None => {
            let Some(backend) = &start.backend else {
                report_error(
                    &start,
                    "Worker: no fetch backend attached; script cannot load".to_string(),
                );
                return;
            };
            match fetch_blocking(
                backend,
                start.id,
                0,
                &start.url,
                RequestMode::SameOrigin,
                &start.terminate,
            ) {
                Ok((status, _, _, body)) if (200..300).contains(&status) => {
                    String::from_utf8_lossy(&body).into_owned()
                }
                Ok((status, _, _, _)) => {
                    report_error(
                        &start,
                        format!("Worker: script failed to load: HTTP {status}"),
                    );
                    return;
                }
                Err(e) => {
                    report_error(&start, format!("Worker: script failed to load: {e}"));
                    return;
                }
            }
        }
    };
    if start.terminate.load(Ordering::SeqCst) {
        return;
    }

    // 2. Realm + globals.
    let (rejection_tx, rejection_rx) = mpsc::channel::<String>();
    let config = RealmConfig {
        rejection_sink: Some(rejection_tx),
        interrupt_flag: Some(Arc::clone(&start.terminate)),
        ..RealmConfig::default()
    };
    let mut realm = match TabRealm::new(&config) {
        Ok(realm) => realm,
        Err(e) => {
            report_error(&start, format!("Worker: realm failed to start: {e}"));
            return;
        }
    };
    let loop_state = Rc::new(RefCell::new(WorkerLoop {
        timers: Vec::new(),
        next_timer_id: 1,
        closed: Cell::new(false),
        pending_fetches: std::collections::HashSet::new(),
        next_fetch_seq: 1,
        started: Instant::now(),
    }));
    // A fresh BindingState for the reused installs (Blob, URL,
    // structuredClone): its maps are this realm's alone.
    let bindings = Rc::new(RefCell::new(BindingState::new()));
    bindings.borrow_mut().sw_manager = Arc::clone(&start.sw_manager);
    let (fetch_tx, fetch_rx) = mpsc::channel::<FetchCompletion>();
    if let Err(e) = install_worker_globals(&mut realm, &start, &loop_state, &bindings, &fetch_tx) {
        report_error(&start, format!("Worker: globals failed to install: {e}"));
        return;
    }

    // 3. Evaluate the script. Module workers prefetch their
    // import graph (same-origin only, first slice) into the
    // module loader, then start loop-driven evaluation so
    // top-level await settles across loop turns.
    let mut pending_module: Option<u64> = None;
    if start.module {
        match prefetch_module_graph(
            &start.url,
            &start.creator_origin,
            start.backend.as_ref(),
            start.id,
            &start.terminate,
            &source,
        ) {
            Ok(sources) => {
                if let Err(e) = realm.install_module_loader(sources) {
                    report_error(&start, format!("Worker: module loader failed: {e}"));
                    return;
                }
                match realm.start_module(&start.url, &source, 1) {
                    Ok(()) => pending_module = Some(1),
                    Err(e) => {
                        if !start.terminate.load(Ordering::SeqCst) {
                            report_error(&start, error_text(&e));
                        }
                    }
                }
            }
            Err(e) => {
                report_error(&start, e);
                return;
            }
        }
    } else {
        match realm.eval(EvalKind::Classic, &source, &start.url) {
            Ok(_) => {}
            Err(e) => {
                if !start.terminate.load(Ordering::SeqCst) {
                    report_error(&start, error_text(&e));
                }
            }
        }
    }
    let _ = realm.drain_jobs();

    // 4. Event loop.
    let mut queued: VecDeque<CloneValue> = VecDeque::new();
    loop {
        if start.terminate.load(Ordering::SeqCst) || loop_state.borrow().closed.get() {
            return;
        }
        // Commands: drain everything waiting.
        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCommand::Message(data)) => queued.push_back(data),
                Ok(WorkerCommand::Terminate) => return,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        // Dispatch queued messages once a handler exists
        // (messages posted before the script set `onmessage`
        // queue, per the brief; a handler set later in a timer
        // still receives them).
        if !queued.is_empty() && worker_has_message_handler(&mut realm) {
            while let Some(data) = queued.pop_front() {
                dispatch_worker_message(&mut realm, &start, data);
                if start.terminate.load(Ordering::SeqCst) || loop_state.borrow().closed.get() {
                    return;
                }
                let _ = realm.drain_jobs();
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
                        state.timers.push(WorkerTimer {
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
            fire_worker_timer(&mut realm, &start, timer_id);
            if start.terminate.load(Ordering::SeqCst) || loop_state.borrow().closed.get() {
                return;
            }
            let _ = realm.drain_jobs();
        }
        // Fetch completions -> resolve/reject promises.
        while let Ok(completion) = fetch_rx.try_recv() {
            resolve_worker_fetch(&mut realm, &loop_state, completion);
            let _ = realm.drain_jobs();
        }
        // Unhandled rejections -> error events.
        while let Ok(text) = rejection_rx.try_recv() {
            report_error(&start, text);
        }
        // BroadcastChannel delivery (record 182).
        if crate::bindings::broadcast::has_pending(&bindings) {
            let bc_bindings = Rc::clone(&bindings);
            let _ = realm.with_ctx(|ctx| {
                crate::bindings::broadcast::dispatch_pending(&ctx, &bc_bindings);
            });
            let _ = realm.drain_jobs();
        }
        // Module settlement.
        if let Some(module_id) = pending_module
            && let Some(result) = realm.poll_module(module_id)
        {
            pending_module = None;
            if let Err(reason) = result
                && !start.terminate.load(Ordering::SeqCst)
            {
                report_error(&start, reason);
            }
            let _ = realm.drain_jobs();
        }
        if start.terminate.load(Ordering::SeqCst) || loop_state.borrow().closed.get() {
            return;
        }
        // Sleep until the next thing that can wake us: a
        // command (channel), the next timer, or a short poll
        // while fetches/module/handler-wait are outstanding.
        // 50 ms cap: BroadcastChannel messages arrive on the
        // bus, not cmd_rx, so the loop polls for them.
        let mut wait = Duration::from_millis(50);
        {
            let state = loop_state.borrow();
            if let Some(next) = state.timers.iter().map(|t| t.deadline).min() {
                wait = wait.min(next.saturating_duration_since(Instant::now()));
            }
            if !state.pending_fetches.is_empty() || pending_module.is_some() {
                wait = wait.min(Duration::from_millis(10));
            }
            if !queued.is_empty() {
                wait = wait.min(Duration::from_millis(5));
            }
        }
        match cmd_rx.recv_timeout(wait) {
            Ok(WorkerCommand::Message(data)) => queued.push_back(data),
            Ok(WorkerCommand::Terminate) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Prefetch a module worker's import graph (recursive,
/// same-origin only) into [`ModuleSources`] for the loader.
/// Prefetch a module worker's import graph (shared with
/// the tok-js child-process parent in tok_worker.rs, which
/// passes the sources to the child realm).
pub(crate) fn prefetch_module_graph(
    url: &str,
    creator_origin: &str,
    backend: Option<&Arc<dyn FetchBackend>>,
    worker_id: u64,
    terminate: &AtomicBool,
    entry_source: &str,
) -> Result<ModuleSources, String> {
    let sources = ModuleSources::new();
    sources.insert(url, entry_source.to_string());
    let mut queue: Vec<(String, String)> = vec![(url.to_string(), entry_source.to_string())];
    let mut seen: std::collections::HashSet<String> =
        std::collections::HashSet::from([url.to_string()]);
    let mut seq = 1u64;
    while let Some((base, source)) = queue.pop() {
        for spec in scan_module_imports(&source) {
            let resolved = resolve_module_specifier(&base, &spec)
                .map_err(|e| format!("Worker: cannot resolve import {spec:?}: {e}"))?;
            if !seen.insert(resolved.clone()) {
                continue;
            }
            if !Origin::from_url(&resolved).is_same_origin(&Origin::from_url(creator_origin))
                && !resolved.starts_with("data:")
            {
                return Err(format!(
                    "Worker: cross-origin module import is not supported: {resolved}"
                ));
            }
            let text = if let Some(data) = resolved.strip_prefix("data:") {
                let _ = data;
                parse_data_url(&resolved)
                    .ok_or_else(|| format!("Worker: malformed data: import {resolved}"))?
            } else {
                let Some(backend) = backend else {
                    return Err(
                        "Worker: no fetch backend attached; imports cannot load".to_string()
                    );
                };
                seq += 1;
                let (status, _, _, body) = fetch_blocking(
                    backend,
                    worker_id,
                    seq,
                    &resolved,
                    RequestMode::SameOrigin,
                    terminate,
                )
                .map_err(|e| format!("Worker: import failed to load: {e}"))?;
                if !(200..300).contains(&status) {
                    return Err(format!(
                        "Worker: import failed to load: HTTP {status} {resolved}"
                    ));
                }
                String::from_utf8_lossy(&body).into_owned()
            };
            sources.insert(&resolved, text.clone());
            queue.push((resolved, text));
        }
    }
    Ok(sources)
}

/// The error text for an `error` event: the exception message
/// without the engine's prefix/stack noise where possible.
fn error_text(err: &JsError) -> String {
    let text = err.to_string();
    let first = text.lines().next().unwrap_or_default();
    first
        .strip_prefix("JS exception: ")
        .unwrap_or(first)
        .to_string()
}

/// True once the worker script registered a message handler
/// (`onmessage` or `addEventListener('message')`).
fn worker_has_message_handler(realm: &mut TabRealm) -> bool {
    realm.with_ctx(|ctx| {
        ctx.eval::<bool, _>(
            "!!globalThis.__pluto_worker_has_handler && globalThis.__pluto_worker_has_handler()",
        )
        .unwrap_or(false)
    })
}

/// Dispatch one message into the worker realm, budgeted.
/// Handler throws become `error` events on the tab side.
fn dispatch_worker_message(realm: &mut TabRealm, start: &WorkerStart, data: CloneValue) {
    realm.arm_budget(realm.script_budget());
    let origin = start.creator_origin.clone();
    let result = realm.with_ctx(|ctx: Ctx<'_>| -> Result<(), String> {
        let event_obj: Object = ctx
            .eval("new MessageEvent('message')")
            .map_err(|e| e.to_string())?;
        event_obj
            .set("data", clone_to_js(&ctx, &data).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        event_obj.set("origin", origin).map_err(|e| e.to_string())?;
        event_obj
            .set("source", Value::from(ctx.globals()))
            .map_err(|e| e.to_string())?;
        let dispatch: Function = ctx
            .globals()
            .get("__pluto_worker_dispatch")
            .map_err(|e| e.to_string())?;
        dispatch
            .call::<_, Value>((event_obj,))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(())
    });
    realm.disarm_budget();
    if let Err(message) = result
        && !start.terminate.load(Ordering::SeqCst)
    {
        report_error(start, message);
    }
}

/// Fire one timer callback (stored JS-side in the registry's
/// `timers` map as `{cb, args}`), budgeted.
fn fire_worker_timer(realm: &mut TabRealm, start: &WorkerStart, timer_id: u64) {
    realm.arm_budget(realm.script_budget());
    let result = realm.with_ctx(|ctx| -> Result<(), String> {
        let fire: Function = ctx
            .globals()
            .get("__pluto_worker_fire_timer")
            .map_err(|e| e.to_string())?;
        fire.call::<_, Value>((timer_id as f64,))
            .map_err(|e| caught_text(&ctx, e))?;
        Ok(())
    });
    realm.disarm_budget();
    if let Err(message) = result
        && !start.terminate.load(Ordering::SeqCst)
    {
        report_error(start, message);
    }
}

/// Resolve/reject one worker `fetch()` promise.
fn resolve_worker_fetch(
    realm: &mut TabRealm,
    loop_state: &Rc<RefCell<WorkerLoop>>,
    completion: FetchCompletion,
) {
    // The completion id is the namespaced backend id; the
    // JS-side map is keyed by the small sequence number.
    let seq = completion.id & 0xffff_ffff;
    loop_state.borrow_mut().pending_fetches.remove(&seq);
    realm.with_ctx(|ctx| {
        let map = match registry_map(&ctx, "workerFetches") {
            Ok(map) => map,
            Err(_) => return,
        };
        let entry = match map_get(&ctx, &map, seq) {
            Ok(v) => v,
            Err(_) => return,
        };
        crate::bindings::map_delete(&ctx, &map, seq);
        let Some(entry) = entry.as_object() else {
            return;
        };
        match completion.result {
            Ok(resp) => {
                let Ok(resolve) = entry.get::<_, Function>("resolve") else {
                    return;
                };
                let headers_json =
                    serde_json::to_string(&resp.headers).unwrap_or_else(|_| "[]".to_string());
                let body = match ArrayBuffer::new_copy(ctx.clone(), resp.body.as_slice()) {
                    Ok(buf) => buf.into_value(),
                    Err(_) => return,
                };
                if let Ok(make) = ctx.globals().get::<_, Function>("__pluto_worker_response")
                    && let Ok(response) = make.call::<_, Value>((
                        resp.status as f64,
                        resp.status_text,
                        headers_json,
                        body,
                    ))
                {
                    let _: rquickjs::Result<Value> = resolve.call((response,));
                }
            }
            Err(error) => {
                let Ok(reject) = entry.get::<_, Function>("reject") else {
                    return;
                };
                let message = match error {
                    FetchError::Network(m) => m,
                    FetchError::InvalidUrl(m) => m,
                    FetchError::Cancelled => "fetch cancelled".to_string(),
                };
                if let Ok(err) = ctx.eval::<Value, _>(format!("new TypeError({message:?})")) {
                    let _: rquickjs::Result<Value> = reject.call((err,));
                }
            }
        }
    });
}

/// The caught exception's message (first line, no stack).
fn caught_text(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
    let caught = ctx.catch();
    if !caught.is_undefined() && !caught.is_null() {
        let text = crate::bindings::format_error_value(ctx, &caught);
        // Error objects stringify as "Name: message" already.
        return text.lines().next().unwrap_or_default().to_string();
    }
    err.to_string()
}

/// Install `DedicatedWorkerGlobalScope`: `self`, `name`,
/// `location`, `navigator`, `console`, timers, `postMessage`,
/// `onmessage`/`addEventListener`, `close`, `importScripts`
/// (classic), `fetch`, `performance`, `queueMicrotask`,
/// `atob`/`btoa`, plus the reused installs (`Event`, `Blob`,
/// `URL`, `structuredClone`, `crypto` incl. `subtle`).
/// Deliberately absent: `document`/`window` (a worker touching
/// them gets `undefined`, like a browser), nested `Worker`.
fn install_worker_globals(
    realm: &mut TabRealm,
    start: &WorkerStart,
    loop_state: &Rc<RefCell<WorkerLoop>>,
    bindings: &Rc<RefCell<BindingState>>,
    fetch_tx: &mpsc::Sender<FetchCompletion>,
) -> Result<(), String> {
    let loop_state = Rc::clone(loop_state);
    let bindings = Rc::clone(bindings);
    let fetch_tx = fetch_tx.clone();
    // Plain data the closures capture.
    let worker_id = start.id;
    let script_url = start.url.clone();
    let name = start.name.clone();
    let creator_origin = start.creator_origin.clone();
    let module = start.module;
    let backend = start.backend.clone();
    let event_tx = start.event_tx.clone();
    let terminate = Arc::clone(&start.terminate);
    let params = WorkerGlobals {
        loop_state,
        bindings,
        fetch_tx,
        worker_id,
        script_url,
        name,
        creator_origin,
        module,
        backend,
        event_tx,
        terminate,
    };
    realm.with_ctx(|ctx| install_worker_globals_in(ctx, params))
}

/// Plain-data parameters for [`install_worker_globals_in`]
/// (split out so the `'js` lifetime binds like the other
/// `install_*` functions).
struct WorkerGlobals {
    loop_state: Rc<RefCell<WorkerLoop>>,
    bindings: Rc<RefCell<BindingState>>,
    fetch_tx: mpsc::Sender<FetchCompletion>,
    worker_id: u64,
    script_url: String,
    name: String,
    creator_origin: String,
    module: bool,
    backend: Option<Arc<dyn FetchBackend>>,
    event_tx: mpsc::Sender<WorkerEvent>,
    terminate: Arc<AtomicBool>,
}

fn install_worker_globals_in<'js>(ctx: Ctx<'js>, params: WorkerGlobals) -> Result<(), String> {
    let WorkerGlobals {
        loop_state,
        bindings,
        fetch_tx,
        worker_id,
        script_url,
        name,
        creator_origin,
        module,
        backend,
        event_tx,
        terminate,
    } = params;
    let globals = ctx.globals();
    let _ = registry(&ctx).map_err(|e| format!("registry: {e}"))?;
    // performance first: install_events wires its listener
    // methods when present.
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

    crate::bindings::events::install_events(&ctx, &bindings)
        .map_err(|e| format!("install events: {e}"))?;
    crate::bindings::performance::install_performance(&ctx)
        .map_err(|e| format!("install performance timeline: {e}"))?;
    install_message_event_globals(&ctx)?;
    crate::bindings::blob::install_blob(&ctx, &bindings)
        .map_err(|e| format!("install Blob: {e}"))?;
    crate::bindings::dom::install_url(&ctx, &bindings).map_err(|e| format!("install URL: {e}"))?;
    crate::bindings::dom::install_clone_helpers(&ctx, &bindings)
        .map_err(|e| format!("install structuredClone: {e}"))?;
    crate::bindings::dom::install_crypto(&ctx).map_err(|e| format!("install crypto: {e}"))?;
    crate::bindings::text_encoding::install_text_encoding(&ctx)
        .map_err(|e| format!("install TextEncoder/TextDecoder: {e}"))?;
    // Record 169: IndexedDB, keyed by the creator origin,
    // sharing the process-global backend with the page.
    crate::bindings::indexed_db::install_indexed_db(
        &ctx,
        &bindings,
        crate::bindings::indexed_db::IdbOrigin::Fixed(creator_origin.clone()),
    )
    .map_err(|e| format!("install indexedDB: {e}"))?;
    crate::bindings::opfs::install_opfs_host(
        &ctx,
        &bindings,
        crate::bindings::indexed_db::IdbOrigin::Fixed(creator_origin.clone()),
    )
    .map_err(|e| format!("install OPFS host: {e}"))?;
    crate::bindings::webcodecs::install_webcodecs_host(&ctx)
        .map_err(|e| format!("install WebCodecs host: {e}"))?;
    crate::bindings::host_completion::install_host_completion(&ctx, &bindings)
        .map_err(|e| format!("install host completion: {e}"))?;

    // --- JS shim: scope shape, listeners, console, atob/btoa ---
    let parsed = url::Url::parse(&script_url).ok();
    let loc =
        |f: &dyn Fn(&url::Url) -> String| -> String { parsed.as_ref().map(f).unwrap_or_default() };
    let location_json = serde_json::json!({
        "href": script_url,
        "origin": creator_origin,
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
globalThis.name = {name:?};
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
globalThis.DedicatedWorkerGlobalScope = function DedicatedWorkerGlobalScope() {{}};
globalThis.WorkerGlobalScope = function WorkerGlobalScope() {{}};
const __listeners = {{ message: [], messageerror: [], error: [] }};
globalThis.__pluto_worker_listeners = __listeners;
globalThis.addEventListener = function (type, fn) {{
  if (typeof fn !== 'function') return;
  const list = __listeners[type] || (__listeners[type] = []);
  if (!list.some((e) => e.fn === fn)) list.push({{ fn, handler: false }});
}};
globalThis.removeEventListener = function (type, fn) {{
  const list = __listeners[type];
  if (list) __listeners[type] = list.filter((e) => e.fn !== fn);
}};
globalThis.dispatchEvent = function (event) {{
  const list = (__listeners[event.type] || []).slice();
  event.target = globalThis;
  event.currentTarget = globalThis;
  for (const entry of list) entry.fn.call(globalThis, event);
  return !event.defaultPrevented;
}};
for (const type of ['message', 'messageerror', 'error']) {{
  Object.defineProperty(globalThis, 'on' + type, {{
    configurable: true,
    enumerable: true,
    get() {{
      const entry = (__listeners[type] || []).find((e) => e.handler);
      return entry ? entry.fn : null;
    }},
    set(fn) {{
      __listeners[type] = (__listeners[type] || []).filter((e) => !e.handler);
      if (typeof fn === 'function') __listeners[type].push({{ fn, handler: true }});
    }},
  }});
}}
globalThis.__pluto_worker_has_handler = function () {{
  return (__listeners.message || []).length > 0;
}};
globalThis.__pluto_worker_dispatch = function (event) {{
  const list = (__listeners[event.type] || []).slice();
  event.target = globalThis;
  event.currentTarget = globalThis;
  event.eventPhase = 2;
  for (const entry of list) entry.fn.call(globalThis, event);
}};
globalThis.__pluto_worker_fire_timer = function (id) {{
  const reg = globalThis[Symbol.for('pluto.registry')];
  const entry = reg.timers.get(id);
  if (!entry) return;
  if (!entry.repeat) reg.timers.delete(id);
  entry.cb.apply(globalThis, entry.args);
}};
globalThis.__pluto_worker_response = function (status, statusText, headersJson, bodyBuffer) {{
  const headers = JSON.parse(headersJson);
  const bytes = new Uint8Array(bodyBuffer);
  return {{
    status,
    statusText,
    ok: status >= 200 && status < 300,
    redirected: false,
    url: '',
    type: 'basic',
    headers: {{
      get(name) {{
        const lower = String(name).toLowerCase();
        for (const [k, v] of headers) if (k.toLowerCase() === lower) return v;
        return null;
      }},
      has(name) {{ return this.get(name) !== null; }},
    }},
    async text() {{ return new globalThis.TextDecoder().decode(bytes); }},
    async json() {{ return JSON.parse(await this.text()); }},
    async arrayBuffer() {{ return bytes.slice().buffer; }},
  }};
}};
globalThis.console = (() => {{
  const fmt = (args) => args.map((a) => {{
    if (typeof a === 'string') return a;
    try {{ return JSON.stringify(a); }} catch (e) {{ return String(a); }}
  }}).join(' ');
  const make = (level) => (...args) =>
    globalThis[Symbol.for('pluto.registry')].workerConsole(level, fmt(args));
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
        name = name,
        location = location_json,
        ua = pluto_net::user_agent_for_url(&script_url),
        cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    );
    ctx.eval::<(), _>(shim.as_str())
        .map_err(|e| format!("worker shim: {e}"))?;
    bindings.borrow_mut().bc_fixed_origin = Some(creator_origin.clone());
    crate::bindings::broadcast::install_broadcast(&ctx, &bindings)
        .map_err(|e| format!("install BroadcastChannel bridge: {e}"))?;
    // Round R12: navigator.permissions/storage in the
    // worker realm (tok workers share the page objects;
    // QuickJS workers had neither). Origin is the
    // creator origin via the fetch backend; the store
    // is this realm's memory backend.
    if backend.is_some() {
        bindings.borrow_mut().fetch_backend = backend.clone();
    }
    crate::bindings::permissions::install_navigator_permissions_storage(&ctx, &bindings)
        .map_err(|e| format!("install worker permissions/storage: {e}"))?;
    crate::bindings::api178::install_api178(&ctx, "worker")
        .map_err(|e| format!("install record-178 API surface: {e}"))?;

    let reg = registry(&ctx).map_err(|e| format!("registry: {e}"))?;
    // workerFetches promise halves, by sequence id.
    let fetches_map: Object = ctx.eval("new Map()").map_err(|e| e.to_string())?;
    reg.set("workerFetches", fetches_map)
        .map_err(|e| format!("workerFetches map: {e}"))?;

    // console sink
    let console_name = name.clone();
    let console_fn = Function::new(ctx.clone(), move |level: String, text: String| {
        tracing::info!(target: "pluto_worker", worker = %console_name, "[{level}] {text}");
    })
    .map_err(|e| format!("worker console: {e}"))?;
    reg.set("workerConsole", console_fn)
        .map_err(|e| format!("worker console: {e}"))?;

    // postMessage(data, transfer?)
    {
        let event_tx = event_tx.clone();
        let origin = creator_origin.clone();
        let closed_state = Rc::clone(&loop_state);
        let post = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  data: Value<'js>,
                  transfer: Opt<Value<'js>>|
                  -> rquickjs::Result<()> {
                if closed_state.borrow().closed.get() {
                    return Ok(());
                }
                let cloned = clone_from_js(&ctx, &data)
                    .map_err(|m| throw_dom(&ctx, "DataCloneError", &m))?;
                detach_transfers(&ctx, transfer.0.as_ref())?;
                let _ = event_tx.send(WorkerEvent::Message {
                    id: worker_id,
                    data: cloned,
                    origin: origin.clone(),
                });
                Ok(())
            },
        )
        .map_err(|e| format!("worker postMessage: {e}"))?;
        globals
            .set("postMessage", post)
            .map_err(|e| format!("worker postMessage: {e}"))?;
    }

    // close()
    {
        let closed_state = Rc::clone(&loop_state);
        let close = Function::new(ctx.clone(), move || {
            closed_state.borrow().closed.set(true);
        })
        .map_err(|e| format!("worker close: {e}"))?;
        globals
            .set("close", close)
            .map_err(|e| format!("worker close: {e}"))?;
    }

    // Timers: callbacks + args live JS-side in the registry
    // timers map; Rust holds only (id, deadline, interval).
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
                    s.timers.push(WorkerTimer {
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
        .map_err(|e| format!("worker {global_name}: {e}"))?;
        globals
            .set(global_name, set_timer)
            .map_err(|e| format!("worker {global_name}: {e}"))?;
    }
    for global_name in ["clearTimeout", "clearInterval"] {
        let state = Rc::clone(&loop_state);
        let clear = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, id: rquickjs::Coerced<f64>| -> rquickjs::Result<()> {
                let id = id.0 as u64;
                state.borrow_mut().timers.retain(|t| t.id != id);
                if let Ok(map) = registry_map(&ctx, "timers") {
                    crate::bindings::map_delete(&ctx, &map, id);
                }
                Ok(())
            },
        )
        .map_err(|e| format!("worker {global_name}: {e}"))?;
        globals
            .set(global_name, clear)
            .map_err(|e| format!("worker {global_name}: {e}"))?;
    }

    // importScripts(...urls) — classic workers only.
    {
        let backend = backend.clone();
        let script_url = script_url.clone();
        let creator_origin = creator_origin.clone();
        let terminate = Arc::clone(&terminate);
        let import_scripts = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  urls: rquickjs::function::Rest<Value<'js>>|
                  -> rquickjs::Result<()> {
                if module {
                    return Err(throw_type_error(
                        &ctx,
                        "importScripts is not available in module workers",
                    ));
                }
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
                        .is_same_origin(&Origin::from_url(&creator_origin))
                    {
                        return Err(throw_dom(
                            &ctx,
                            "SecurityError",
                            "importScripts: script is not same-origin with the worker",
                        ));
                    }
                    let (status, _, _, body) = fetch_blocking(
                        backend,
                        worker_id,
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
                        .map_err(|e| {
                            let _ = e;
                            ctx.catch()
                        })
                        .map(|_| ())
                        .map_err(|caught| ctx.throw(caught))?;
                }
                Ok(())
            },
        )
        .map_err(|e| format!("worker importScripts: {e}"))?;
        globals
            .set("importScripts", import_scripts)
            .map_err(|e| format!("worker importScripts: {e}"))?;
    }

    // fetch(url, init?) — minimal Response (status/ok/
    // headers.get/text/json/arrayBuffer), through the same
    // backend (and its CORS gate) as page fetch.
    {
        let backend = backend.clone();
        let script_url = script_url.clone();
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
                let url_text = to_dom_string(&ctx, &input)?;
                let resolved = match url::Url::parse(&script_url)
                    .ok()
                    .and_then(|base| base.join(&url_text).ok())
                {
                    Some(u) => u.to_string(),
                    None => return reject_with(&ctx, "fetch: invalid URL"),
                };
                let mut method = "GET".to_string();
                let mut headers: Vec<(String, String)> = Vec::new();
                let mut body: Option<Vec<u8>> = None;
                if let Some(init_obj) = init.0.as_ref().and_then(|v| v.as_object()) {
                    if let Ok(m) = init_obj.get::<_, String>("method") {
                        method = m.to_ascii_uppercase();
                    }
                    if let Ok(h) = init_obj.get::<_, Value>("headers")
                        && let Some(hobj) = h.as_object()
                        && let Ok(keys_fn) = ctx.eval::<Function, _>("Object.keys")
                        && let Ok(keys_val) = keys_fn.call::<_, Value>((h.clone(),))
                        && let Some(keys) =
                            keys_val.as_object().and_then(|o| o.clone().into_array())
                    {
                        for i in 0..keys.len() {
                            if let Ok(key) = keys.get::<String>(i)
                                && let Ok(val) = hobj.get::<_, String>(key.as_str())
                            {
                                headers.push((key, val));
                            }
                        }
                    }
                    if let Ok(b) = init_obj.get::<_, Value>("body")
                        && !b.is_undefined()
                        && !b.is_null()
                    {
                        if let Some(s) = b.as_string() {
                            body = Some(s.to_string().unwrap_or_default().into_bytes());
                        } else if let Ok(cloned) = clone_from_js(&ctx, &b) {
                            body = match cloned {
                                CloneValue::ArrayBuffer(bytes)
                                | CloneValue::TypedArray { bytes, .. }
                                | CloneValue::DataView(bytes) => Some(bytes),
                                _ => None,
                            };
                        }
                    }
                }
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
                let map = registry_map(&ctx, "workerFetches")?;
                map_set(&ctx, &map, seq, Value::from(entry))?;
                let id = 0x8000_0000_0000_0000u64 | (worker_id << 32) | seq;
                backend.start_fetch(
                    FetchRequest {
                        id,
                        url: resolved,
                        method,
                        headers,
                        body,
                        mode: RequestMode::Cors,
                        credentials: CredentialsMode::SameOrigin,
                    },
                    fetch_tx.clone(),
                );
                Ok(promise.into_value())
            },
        )
        .map_err(|e| format!("worker fetch: {e}"))?;
        globals
            .set("fetch", fetch_fn)
            .map_err(|e| format!("worker fetch: {e}"))?;
    }

    // Round R10: Cache Storage in the dedicated-worker
    // realm (tok workers always had the prelude caches;
    // QuickJS workers had none), then the family shape
    // over caches/fetch.
    crate::bindings::service_worker::install_worker_caches(
        &ctx,
        &bindings,
        &creator_origin,
        &script_url,
    )
    .map_err(|e| format!("install worker caches: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.__plutoSwFamilyApplyWorker && \
         globalThis.__plutoSwFamilyApplyWorker('worker')",
    )
    .map_err(|e| format!("worker sw family apply: {e}"))?;
    Ok(())
}

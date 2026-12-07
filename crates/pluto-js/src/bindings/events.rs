//! `EventTarget`, `Event`, `CustomEvent`, and dispatch (binding item 4).
//!
//! Listener storage lives on the realm, in the registry's `listeners`
//! `Map` (key `"<target-id>:<type>"` → `Array` of `{ func, capture,
//! once }` records) — never in the DOM, so navigation drops listeners
//! with the realm. `removeEventListener` compares by JS function
//! identity (`Value` pointer equality). `dispatchEvent` from JS runs
//! synchronously (DOM spec); dispatch of an external event (a shell
//! click) arrives as a task on the user-interaction source — see
//! [`dispatch_external`], driven by `TabJs::dispatch_event`.
//!
//! Each listener callback runs with a microtask checkpoint after it
//! (the engine's pending-job queue is drained from inside the
//! dispatch, one job at a time). A throwing listener is reported
//! into [`BindingState::errors`] and dispatch continues with the
//! next listener.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::function::{Opt, This};
use rquickjs::{Array, Coerced, Ctx, FromJs, Function, Object, Value};

use crate::bindings::{
    BindingState, TARGET_ID_SYMBOL, WINDOW_TARGET_ID, dom_key_of_this, js, js_null,
    map_delete_str, map_get_str, map_set_str, registry_map, throw_dom, throw_type_error,
    to_dom_string, wrapper_id_of,
};
use crate::host::DomKey;

/// Install `EventTarget.prototype`, `Event`, and `CustomEvent` and
/// store their prototypes in the registry.
pub fn install_events<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();

    // --- EventTarget.prototype ---
    let target_proto = Object::new(ctx.clone()).map_err(|e| format!("EventTarget proto: {e}"))?;
    let (add, remove, dispatch) = make_listener_functions(ctx, bindings)?;
    target_proto
        .set("addEventListener", add)
        .map_err(|e| format!("addEventListener: {e}"))?;
    target_proto
        .set("removeEventListener", remove)
        .map_err(|e| format!("removeEventListener: {e}"))?;
    target_proto
        .set("dispatchEvent", dispatch)
        .map_err(|e| format!("dispatchEvent: {e}"))?;

    // --- Event / CustomEvent (JS constructors; the objects are pure
    // JS, the dispatch walk in Rust reads/writes their properties) ---
    ctx.eval::<(), _>(
        "globalThis.Event = function Event(type, eventInit) { \
           if (!(this instanceof Event)) throw new TypeError('Event constructor requires new'); \
           this.type = String(type); \
           this.bubbles = !!(eventInit && eventInit.bubbles); \
           this.cancelable = !!(eventInit && eventInit.cancelable); \
           this.composed = !!(eventInit && eventInit.composed); \
           this.target = null; this.currentTarget = null; this.eventPhase = 0; \
           this.defaultPrevented = false; this.cancelBubble = false; \
           this.timeStamp = performance.now(); \
         }; \
         Event.prototype.preventDefault = function () { \
           if (this.cancelable) this.defaultPrevented = true; \
         }; \
         Event.prototype.stopPropagation = function () { this.cancelBubble = true; }; \
         Event.prototype.stopImmediatePropagation = function () { \
           this.cancelBubble = true; this.__pluto_stop_immediate = true; \
         }; \
         Event.prototype.initEvent = function (type, bubbles, cancelable) { \
           this.type = String(type); \
           this.bubbles = !!bubbles; \
           this.cancelable = !!cancelable; \
           this.target = null; this.currentTarget = null; this.eventPhase = 0; \
           this.defaultPrevented = false; \
         }; \
         Event.prototype.initUIEvent = function (type, bubbles, cancelable, view, detail) { \
           this.initEvent(type, bubbles, cancelable); \
           this.view = (view === undefined) ? null : view; \
           this.detail = (detail === undefined) ? 0 : Number(detail); \
         }; \
         globalThis.CustomEvent = function CustomEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.detail = (eventInit && 'detail' in eventInit) ? eventInit.detail : null; \
         }; \
         CustomEvent.prototype = Object.create(Event.prototype); \
         CustomEvent.prototype.constructor = CustomEvent; \
         CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) { \
           this.initEvent(type, bubbles, cancelable); \
           this.detail = (detail === undefined) ? null : detail; \
         }; \
         globalThis.KeyboardEvent = function KeyboardEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.key = (eventInit && 'key' in eventInit) ? String(eventInit.key) : ''; \
           this.code = (eventInit && 'code' in eventInit) ? String(eventInit.code) : ''; \
           this.repeat = !!(eventInit && eventInit.repeat); \
         }; \
         KeyboardEvent.prototype = Object.create(Event.prototype); \
         KeyboardEvent.prototype.constructor = KeyboardEvent; \
         globalThis.MouseEvent = function MouseEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.clientX = (eventInit && 'clientX' in eventInit) ? Number(eventInit.clientX) : 0; \
           this.clientY = (eventInit && 'clientY' in eventInit) ? Number(eventInit.clientY) : 0; \
           this.button = (eventInit && 'button' in eventInit) ? Number(eventInit.button) : 0; \
           this.buttons = (eventInit && 'buttons' in eventInit) ? Number(eventInit.buttons) : 0; \
         }; \
         MouseEvent.prototype = Object.create(Event.prototype); \
         MouseEvent.prototype.constructor = MouseEvent; \
         MouseEvent.prototype.initMouseEvent = function (type, bubbles, cancelable, view, detail, screenX, screenY, clientX, clientY, ctrlKey, altKey, shiftKey, metaKey, button, relatedTarget) { \
           this.initUIEvent(type, bubbles, cancelable, view, detail); \
           this.screenX = Number(screenX) || 0; this.screenY = Number(screenY) || 0; \
           this.clientX = Number(clientX) || 0; this.clientY = Number(clientY) || 0; \
           this.ctrlKey = !!ctrlKey; this.altKey = !!altKey; this.shiftKey = !!shiftKey; this.metaKey = !!metaKey; \
           this.button = Number(button) || 0; \
           this.relatedTarget = (relatedTarget === undefined) ? null : relatedTarget; \
         }; \
         globalThis.InputEvent = function InputEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.data = (eventInit && 'data' in eventInit) ? eventInit.data : null; \
           this.inputType = (eventInit && 'inputType' in eventInit) ? String(eventInit.inputType) : ''; \
         }; \
         InputEvent.prototype = Object.create(Event.prototype); \
         InputEvent.prototype.constructor = InputEvent; \
         globalThis.PopStateEvent = function PopStateEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.state = (eventInit && 'state' in eventInit) ? eventInit.state : null; \
         }; \
         PopStateEvent.prototype = Object.create(Event.prototype); \
         PopStateEvent.prototype.constructor = PopStateEvent; \
         globalThis.HashChangeEvent = function HashChangeEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.oldURL = (eventInit && 'oldURL' in eventInit) ? String(eventInit.oldURL) : ''; \
           this.newURL = (eventInit && 'newURL' in eventInit) ? String(eventInit.newURL) : ''; \
         }; \
         HashChangeEvent.prototype = Object.create(Event.prototype); \
         HashChangeEvent.prototype.constructor = HashChangeEvent; \
         globalThis.SecurityPolicyViolationEvent = function SecurityPolicyViolationEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.blockedURI = (eventInit && 'blockedURI' in eventInit) ? String(eventInit.blockedURI) : ''; \
           this.violatedDirective = (eventInit && 'violatedDirective' in eventInit) ? String(eventInit.violatedDirective) : ''; \
           this.effectiveDirective = (eventInit && 'effectiveDirective' in eventInit) ? String(eventInit.effectiveDirective) : ''; \
           this.originalPolicy = (eventInit && 'originalPolicy' in eventInit) ? String(eventInit.originalPolicy) : ''; \
           this.documentURI = (eventInit && 'documentURI' in eventInit) ? String(eventInit.documentURI) : ''; \
           this.disposition = (eventInit && 'disposition' in eventInit) ? String(eventInit.disposition) : 'enforce'; \
           this.sourceFile = (eventInit && 'sourceFile' in eventInit) ? String(eventInit.sourceFile) : ''; \
           this.lineNumber = (eventInit && 'lineNumber' in eventInit) ? Number(eventInit.lineNumber) : 0; \
           this.columnNumber = (eventInit && 'columnNumber' in eventInit) ? Number(eventInit.columnNumber) : 0; \
           this.statusCode = (eventInit && 'statusCode' in eventInit) ? Number(eventInit.statusCode) : 0; \
           this.referrer = (eventInit && 'referrer' in eventInit) ? String(eventInit.referrer) : ''; \
         }; \
         SecurityPolicyViolationEvent.prototype = Object.create(Event.prototype); \
         SecurityPolicyViolationEvent.prototype.constructor = SecurityPolicyViolationEvent;",
    )
    .map_err(|e| format!("install Event: {e}"))?;

    // Prototypes into the registry for the wrappers to chain from.
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    protos
        .set("eventTarget", target_proto)
        .map_err(|e| format!("prototypes eventTarget: {e}"))?;
    let event_proto: Object = ctx
        .eval("Event.prototype")
        .map_err(|e| format!("Event.prototype: {e}"))?;
    protos
        .set("event", event_proto)
        .map_err(|e| format!("prototypes event: {e}"))?;
    let custom_proto: Object = ctx
        .eval("CustomEvent.prototype")
        .map_err(|e| format!("CustomEvent.prototype: {e}"))?;
    protos
        .set("customEvent", custom_proto)
        .map_err(|e| format!("prototypes customEvent: {e}"))?;
    let _ = globals;
    Ok(())
}

/// Build the three `EventTarget` host functions (shared by the
/// prototype and by `window`, whose global object does not inherit
/// the prototype chain).
fn make_listener_functions<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(Function<'js>, Function<'js>, Function<'js>), String> {
    let b = Rc::clone(bindings);
    let add = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Value<'js>>, ty: Coerced<String>, listener: Value<'js>, options: Opt<Value<'js>>| -> rquickjs::Result<()> {
            add_event_listener(&ctx, &b, this, &ty, listener, options.0)
        },
    )
    .map_err(|e| format!("addEventListener: {e}"))?;
    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Value<'js>>, ty: Coerced<String>, listener: Value<'js>, options: Opt<Value<'js>>| -> rquickjs::Result<()> {
            remove_event_listener(&ctx, &b, this, &ty, listener, options.0)
        },
    )
    .map_err(|e| format!("removeEventListener: {e}"))?;
    let b = Rc::clone(bindings);
    let dispatch = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Value<'js>>, event: Value<'js>| -> rquickjs::Result<bool> {
            dispatch_event(&ctx, &b, this, event)
        },
    )
    .map_err(|e| format!("dispatchEvent: {e}"))?;
    Ok((add, remove, dispatch))
}

/// Install the `EventTarget` methods directly on `globalThis`
/// (`window` is an `EventTarget`, but the global object does not
/// inherit `EventTarget.prototype`).
pub fn install_window_listeners<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let (add, remove, dispatch) = make_listener_functions(ctx, bindings)?;
    globals
        .set("addEventListener", add)
        .map_err(|e| format!("window addEventListener: {e}"))?;
    globals
        .set("removeEventListener", remove)
        .map_err(|e| format!("window removeEventListener: {e}"))?;
    globals
        .set("dispatchEvent", dispatch)
        .map_err(|e| format!("window dispatchEvent: {e}"))?;
    Ok(())
}

/// Resolve the listener-registry target id for a `this` value:
/// the window (global or `undefined`, for bare calls) or a wrapper.
fn target_id_of_this<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: &Value<'js>,
) -> rquickjs::Result<u64> {
    if this.is_undefined() || this.is_null() {
        return Ok(WINDOW_TARGET_ID);
    }
    if let Some(obj) = this.as_object() {
        let globals = ctx.globals();
        if Value::from(obj.clone()) == Value::from(globals) {
            return Ok(WINDOW_TARGET_ID);
        }
        if let Some(id) = wrapper_id_of(ctx, obj) {
            // The wrapper must still be in the cache (a stale wrapper
            // has no live key; dispatching on it is a no-op target).
            if state.borrow().wrapper_keys.contains_key(&id) {
                return Ok(id);
            }
        }
        // Stage 16 Phase 3 (Rec 11/12): a standalone `EventTarget`
        // (`WebSocket` / `EventSource`) carries its registry id
        // under the target-id symbol instead of a `DomKey`.
        if let Some(id) = standalone_target_id_of(ctx, obj)
            && standalone_target(ctx, id)?.is_some()
        {
            return Ok(id);
        }
        return Err(throw_type_error(
            ctx,
            "called on an object that is not an EventTarget",
        ));
    }
    Err(throw_type_error(
        ctx,
        "called on an object that is not an EventTarget",
    ))
}

/// The registry key for one target's listeners of one type.
fn listeners_key(target: u64, ty: &str) -> String {
    format!("{target}:{ty}")
}

/// Read the listener array for a key, if any.
fn listener_array<'js>(
    ctx: &Ctx<'js>,
    key: &str,
) -> rquickjs::Result<Option<Array<'js>>> {
    let map = registry_map(ctx, "listeners")?;
    let value = map_get_str(ctx, &map, key)?;
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    Ok(value.as_object().and_then(|o| o.clone().into_array()))
}

/// Parse `addEventListener` options: `true` → capture; an object →
/// `{ capture, once, passive }`. M4: `passive` is stored but the
/// dispatch does not consult it (no scrolling to cancel yet).
fn parse_options(
    ctx: &Ctx<'_>,
    options: Option<Value<'_>>,
) -> rquickjs::Result<(bool, bool, bool)> {
    let Some(options) = options else {
        return Ok((false, false, false));
    };
    if let Some(b) = options.as_bool() {
        return Ok((b, false, false));
    }
    if let Some(obj) = options.as_object() {
        let capture: bool = obj.get("capture").unwrap_or(false);
        let once: bool = obj.get("once").unwrap_or(false);
        let passive: bool = obj.get("passive").unwrap_or(false);
        return Ok((capture, once, passive));
    }
    let _ = ctx;
    Ok((false, false, false))
}

fn add_event_listener<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: Value<'js>,
    ty: &str,
    listener: Value<'js>,
    options: Option<Value<'js>>,
) -> rquickjs::Result<()> {
    // A null listener is ignored per DOM (not an error).
    if listener.is_null() || listener.is_undefined() || !listener.is_function() {
        return Ok(());
    }
    let (capture, once, passive) = parse_options(ctx, options)?;
    let target = target_id_of_this(ctx, state, &this)?;
    let key = listeners_key(target, ty);
    let map = registry_map(ctx, "listeners")?;
    let mut records: Vec<Value> = Vec::new();
    if let Some(arr) = listener_array(ctx, &key)? {
        let len: usize = arr.len();
        for i in 0..len {
            if let Ok(v) = arr.get::<Value>(i) {
                records.push(v);
            }
        }
    }
    // Duplicate (same function, same capture) is ignored.
    for record in &records {
        if let Some(obj) = record.as_object() {
            let func: Value = obj.get("func")?;
            let cap: bool = obj.get("capture").unwrap_or(false);
            if func == listener && cap == capture {
                return Ok(());
            }
        }
    }
    let record = Object::new(ctx.clone())?;
    record.set("func", listener)?;
    record.set("capture", capture)?;
    record.set("once", once)?;
    record.set("passive", passive)?;
    record.set("type", ty)?;
    records.push(Value::from(record));
    let arr = Array::new(ctx.clone())?;
    for (i, value) in records.into_iter().enumerate() {
        arr.set(i, value)?;
    }
    map_set_str(ctx, &map, &key, Value::from(arr))?;
    Ok(())
}

fn remove_event_listener<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: Value<'js>,
    ty: &str,
    listener: Value<'js>,
    options: Option<Value<'js>>,
) -> rquickjs::Result<()> {
    if listener.is_null() || listener.is_undefined() || !listener.is_function() {
        return Ok(());
    }
    let (capture, _, _) = parse_options(ctx, options)?;
    let target = target_id_of_this(ctx, state, &this)?;
    let key = listeners_key(target, ty);
    let Some(arr) = listener_array(ctx, &key)? else {
        return Ok(());
    };
    let map = registry_map(ctx, "listeners")?;
    let mut kept: Vec<Value> = Vec::new();
    let len: usize = arr.len();
    for i in 0..len {
        let Ok(record) = arr.get::<Value>(i) else {
            continue;
        };
        let mut drop_it = false;
        if let Some(obj) = record.as_object() {
            let func: Value = obj.get("func").unwrap_or_else(|_| js(ctx, ()));
            let cap: bool = obj.get("capture").unwrap_or(false);
            if func == listener && cap == capture {
                drop_it = true;
            }
        }
        if !drop_it {
            kept.push(record);
        }
    }
    if kept.is_empty() {
        map_delete_str(ctx, &map, &key);
    } else {
        let out = Array::new(ctx.clone())?;
        for (i, value) in kept.into_iter().enumerate() {
            out.set(i, value)?;
        }
        map_set_str(ctx, &map, &key, Value::from(out))?;
    }
    Ok(())
}

/// The `type` of an event object, or a `TypeError` if it is not an
/// `Event`-shaped object.
fn event_type<'js>(ctx: &Ctx<'js>, event: &Value<'js>) -> rquickjs::Result<String> {
    let Some(obj) = event.as_object() else {
        return Err(throw_type_error(ctx, "dispatchEvent: argument is not an Event"));
    };
    let ty: Value = obj.get("type").unwrap_or_else(|_| js(ctx, ()));
    if ty.is_undefined() || ty.is_null() {
        return Err(throw_type_error(
            ctx,
            "dispatchEvent: event has no type",
        ));
    }
    to_dom_string(ctx, &ty)
}

/// Synchronous `dispatchEvent` (DOM spec: listeners run during the
/// call). Returns `false` when the event was canceled.
fn dispatch_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: Value<'js>,
    event: Value<'js>,
) -> rquickjs::Result<bool> {
    let ty = event_type(ctx, &event)?;
    let Some(event_obj) = event.as_object() else {
        return Err(throw_type_error(ctx, "dispatchEvent: argument is not an Event"));
    };
    if event_obj
        .get::<_, bool>("__pluto_dispatching")
        .unwrap_or(false)
    {
        return Err(throw_dom(
            ctx,
            "InvalidStateError",
            "dispatchEvent: the event is already being dispatched",
        ));
    }
    let target = target_id_of_this(ctx, state, &this)?;
    dispatch_to_target(ctx, state, target, event_obj, &ty)
}

/// Dispatch `event` (already validated) to `target`, walking the
/// propagation path. Shared by `dispatchEvent` and `click()`.
pub fn dispatch_to_target<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: u64,
    event_obj: &Object<'js>,
    ty: &str,
) -> rquickjs::Result<bool> {
    let bubbles: bool = event_obj.get("bubbles").unwrap_or(false);
    let cancelable: bool = event_obj.get("cancelable").unwrap_or(false);
    event_obj.set("target", target_object(ctx, state, target)?)?;
    event_obj.set("__pluto_dispatching", true)?;
    let path = propagation_path(ctx, state, target);
    // Phases: capture (window → parent), target, bubble (parent → window).
    let mut stop_after_target = false;
    // Capture: path[0] is the window, path[last] is the target.
    for (i, &node) in path.iter().enumerate() {
        let at_target = i + 1 == path.len();
        let phase: u32 = if at_target { 2 } else { 1 };
        event_obj.set("eventPhase", phase)?;
        event_obj.set(
            "currentTarget",
            target_object(ctx, state, node)?,
        )?;
        let capture_only = !at_target;
        invoke_listeners(ctx, state, node, event_obj, ty, capture_only, at_target)?;
        if event_obj
            .get::<_, bool>("__pluto_stop_immediate")
            .unwrap_or(false)
        {
            stop_after_target = true;
            break;
        }
        if event_obj.get::<_, bool>("cancelBubble").unwrap_or(false) {
            stop_after_target = true;
            break;
        }
        if at_target {
            break;
        }
    }
    if !stop_after_target && bubbles {
        // Bubble: ancestors from the target's parent back to the window.
        for (i, &node) in path.iter().rev().enumerate() {
            if i == 0 {
                continue; // the target already ran (both phases).
            }
            event_obj.set("eventPhase", 3)?;
            event_obj.set("currentTarget", target_object(ctx, state, node)?)?;
            invoke_listeners(ctx, state, node, event_obj, ty, false, false)?;
            if event_obj
                .get::<_, bool>("__pluto_stop_immediate")
                .unwrap_or(false)
            {
                break;
            }
            if event_obj.get::<_, bool>("cancelBubble").unwrap_or(false) {
                break;
            }
        }
    }
    event_obj.set("currentTarget", rquickjs::Null)?;
    event_obj.set("eventPhase", 0)?;
    event_obj.set("__pluto_dispatching", false)?;
    let default_prevented: bool = event_obj.get("defaultPrevented").unwrap_or(false);
    Ok(!(cancelable && default_prevented))
}

/// The JS object that is `currentTarget` for a registry target id:
/// the window (`globalThis`), a standalone `EventTarget`
/// (`WebSocket` / `EventSource`, held in the registry's
/// `standaloneTargets` map), or the node's wrapper.
fn target_object<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: u64,
) -> rquickjs::Result<Value<'js>> {
    if target == WINDOW_TARGET_ID {
        return Ok(Value::from(ctx.globals()));
    }
    if let Some(obj) = standalone_target(ctx, target)? {
        return Ok(Value::from(obj));
    }
    let Some(key) = state.borrow().wrapper_keys.get(&target).copied() else {
        return Ok(Value::from(ctx.globals()));
    };
    match crate::bindings::dom::wrap_node(ctx, state, key) {
        Ok(obj) => Ok(Value::from(obj)),
        Err(_) => Ok(Value::from(ctx.globals())),
    }
}

/// The standalone `EventTarget` object for `id`, if one is
/// registered (Stage 16 Phase 3, Rec 11/12).
fn standalone_target<'js>(
    ctx: &Ctx<'js>,
    id: u64,
) -> rquickjs::Result<Option<Object<'js>>> {
    let map = registry_map(ctx, "standaloneTargets")?;
    let value = crate::bindings::map_get(ctx, &map, id)?;
    Ok(value.as_object().cloned())
}

/// Mint a registry target id for a standalone `EventTarget` object
/// (`WebSocket` / `EventSource` — no `DomKey`), stamp it on the
/// object under the target-id symbol, and register the object so
/// dispatch can find it. Ids come from the same counter as wrapper
/// ids, so the two id spaces can never collide.
pub fn mint_standalone_target<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    obj: &Object<'js>,
) -> rquickjs::Result<u64> {
    let id = mint_wrapper_id(state);
    let sym = rquickjs::Symbol::new_global(ctx.clone(), TARGET_ID_SYMBOL)
        .map_err(|e| crate::bindings::throw_type_error(ctx, &format!("target id: {e}")))?;
    obj.set(sym.as_atom(), id as f64)?;
    let map = registry_map(ctx, "standaloneTargets")?;
    crate::bindings::map_set(ctx, &map, id, Value::from(obj.clone()))?;
    Ok(id)
}

/// The standalone target id stamped on `obj`, if any.
pub fn standalone_target_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Option<u64> {
    let sym = rquickjs::Symbol::new_global(ctx.clone(), TARGET_ID_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// The propagation path for `target`: window first, then ancestors
/// from the document root down to the target. The window is always
/// path[0]; the target is always path[last].
///
/// Stage 16 Phase 3 (Rec 9): a window target is just `[window]` —
/// the old code built `[window, window]`, so a capture listener on
/// the window ran twice (capture phase + target phase) and a bubble
/// listener on a bubbling window event ran twice (target phase +
/// bubble phase). A standalone target (`WebSocket` / `EventSource`)
/// is just `[target]` — its events never propagate to the window
/// (a window `message` listener must not see WebSocket messages).
fn propagation_path(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<BindingState>>,
    target: u64,
) -> Vec<u64> {
    if target == WINDOW_TARGET_ID {
        return vec![WINDOW_TARGET_ID];
    }
    if let Ok(Some(_)) = standalone_target(ctx, target) {
        return vec![target];
    }
    let mut chain: Vec<u64> = vec![target];
    if target != WINDOW_TARGET_ID {
        let key = state.borrow().wrapper_keys.get(&target).copied();
        if let Some(key) = key {
            let host = state.borrow().host.clone();
            if let Some(host) = host {
                let mut cur = host.borrow().parent(key);
                // Guard against a corrupt parent chain looping.
                let mut guard = 0;
                while let Some(parent) = cur {
                    guard += 1;
                    if guard > 10_000 {
                        break;
                    }
                    // The lookup borrow must end before minting: a
                    // borrow in an `if let` scrutinee lives for the
                    // whole statement, so minting in the else branch
                    // would panic on the still-held borrow.
                    let existing = state.borrow().wrapper_ids.get(&parent).copied();
                    if let Some(id) = existing {
                        chain.push(id);
                    } else {
                        // Ancestor has no wrapper yet — give it one so
                        // listeners registered on it can run. The id
                        // is minted here (wrapping validates the key).
                        let id = mint_wrapper_id(state);
                        state.borrow_mut().wrapper_keys.insert(id, parent);
                        state.borrow_mut().wrapper_ids.insert(parent, id);
                        chain.push(id);
                    }
                    cur = host.borrow().parent(parent);
                }
            }
        }
    }
    // Chain is target → … → root; reverse to root → target, then put
    // the window first.
    chain.reverse();
    let mut path = vec![WINDOW_TARGET_ID];
    path.extend(chain);
    // The document node is the root's wrapper; the window sits above
    // it. If the target IS the document, path is [window, document].
    let _ = ctx;
    path
}

/// Mint a fresh wrapper id (and record nothing yet — the caller fills
/// in the key mapping).
fn mint_wrapper_id(state: &Rc<RefCell<BindingState>>) -> u64 {
    let mut s = state.borrow_mut();
    let id = s.next_wrapper_id;
    s.next_wrapper_id += 1;
    id
}

/// Run the listeners registered on `node` for `ty`. `capture_only`
/// selects the capture listeners (capture phase); `at_target` selects
/// both capture and bubble listeners, in registration order (target
/// phase). A microtask checkpoint runs after each listener.
fn invoke_listeners<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    node: u64,
    event_obj: &Object<'js>,
    ty: &str,
    capture_only: bool,
    at_target: bool,
) -> rquickjs::Result<()> {
    let key = listeners_key(node, ty);
    let Some(arr) = listener_array(ctx, &key)? else {
        return Ok(());
    };
    let len: usize = arr.len();
    let mut records: Vec<(Value, bool, bool)> = Vec::new();
    for i in 0..len {
        let Ok(record) = arr.get::<Value>(i) else {
            continue;
        };
        if let Some(obj) = record.as_object() {
            let func: Value = obj.get("func").unwrap_or_else(|_| js(ctx, ()));
            let capture: bool = obj.get("capture").unwrap_or(false);
            let once: bool = obj.get("once").unwrap_or(false);
            if !func.is_function() {
                continue;
            }
            if at_target || capture == capture_only {
                records.push((func, capture, once));
            }
        }
    }
    let mut ran_once: Vec<Value> = Vec::new();
    for (func, _capture, once) in records {
        if event_obj
            .get::<_, bool>("__pluto_stop_immediate")
            .unwrap_or(false)
        {
            break;
        }
        let func = match Function::from_js(ctx, func) {
            Ok(f) => f,
            Err(_) => continue,
        };
        // `this` is the currentTarget.
        let this: Value = event_obj.get("currentTarget")?;
        let result: rquickjs::Result<Value> =
            func.call((This(this), Value::from(event_obj.clone())));
        if once {
            ran_once.push(Value::from(func.clone()));
        }
        match result {
            Ok(_) => {}
            Err(_) => {
                // A throwing listener is reported and dispatch
                // continues with the next listener (DOM "invoke").
                // The pending exception carries the real message;
                // rquickjs's `Error` rendering alone is generic.
                let caught = ctx.catch();
                let msg = caught
                    .as_object()
                    .and_then(|o| o.get::<_, String>("message").ok())
                    .unwrap_or_else(|| "listener threw".to_string());
                state
                    .borrow_mut()
                    .errors
                    .push(format!("event listener threw: {msg}"));
            }
        }
        // Microtask checkpoint after each listener: drain the
        // engine's pending jobs (promise reactions the listener
        // queued) before the next listener runs.
        while ctx.execute_pending_job() {}
    }
    // `once` listeners fire at most once: drop the ones that ran.
    if !ran_once.is_empty() {
        let map = registry_map(ctx, "listeners")?;
        let Some(arr) = listener_array(ctx, &key)? else {
            return Ok(());
        };
        let mut kept: Vec<Value> = Vec::new();
        let len: usize = arr.len();
        for i in 0..len {
            let Ok(record) = arr.get::<Value>(i) else {
                continue;
            };
            let mut drop_it = false;
            if let Some(obj) = record.as_object() {
                let func: Value = obj.get("func").unwrap_or_else(|_| js(ctx, ()));
                let once: bool = obj.get("once").unwrap_or(false);
                if once && ran_once.contains(&func) {
                    drop_it = true;
                }
            }
            if !drop_it {
                kept.push(record);
            }
        }
        if kept.is_empty() {
            map_delete_str(ctx, &map, &key);
        } else {
            let out = Array::new(ctx.clone())?;
            for (i, value) in kept.into_iter().enumerate() {
                out.set(i, value)?;
            }
            map_set_str(ctx, &map, &key, Value::from(out))?;
        }
    }
    Ok(())
}

/// Dispatch an external event (a shell click, a key press) to a node:
/// builds an `Event` of `ty` and runs the dispatch walk. Called from
/// a `UserInteraction`-source Host task via `TabJs::dispatch_event`.
pub fn dispatch_external<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
    ty: &str,
    bubbles: bool,
) -> rquickjs::Result<()> {
    // The lookup borrow must end before minting: a `borrow()` in
    // the method chain lives through `unwrap_or_else`, so minting
    // inside it would panic on the still-held borrow.
    let existing = state.borrow().wrapper_ids.get(&target).copied();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, target);
            state.borrow_mut().wrapper_ids.insert(target, id);
            id
        }
    };
    let event: Object = ctx.eval::<Object, _>(format!(
        "new Event({ty:?}, {{ bubbles: {bubbles}, cancelable: true }})"
    ))?;
    dispatch_to_target(ctx, state, id, &event, ty)?;
    Ok(())
}

/// Dispatch a `SecurityPolicyViolationEvent` to a node (record
/// 124, M10 Rec 2): builds the event with the violation's fields
/// and runs the dispatch walk. The fields are set as properties
/// (not interpolated into an eval string) so URLs and policies —
/// which may contain quotes — cannot break the eval.
/// `violatedDirective` is the effective directive: Pluto does not
/// record the as-written directive separately. `statusCode` is 0
/// and `referrer` empty: neither is tracked on the violation.
pub fn dispatch_security_policy_violation<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
    violation: &pluto_net::csp::Violation,
) -> rquickjs::Result<()> {
    // The lookup borrow must end before minting: a `borrow()` in
    // the method chain lives through `unwrap_or_else`, so minting
    // inside it would panic on the still-held borrow.
    let existing = state.borrow().wrapper_ids.get(&target).copied();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, target);
            state.borrow_mut().wrapper_ids.insert(target, id);
            id
        }
    };
    let event: Object = ctx.eval::<Object, _>(
        "new SecurityPolicyViolationEvent('securitypolicyviolation', {})",
    )?;
    event.set("blockedURI", violation.blocked_url.clone())?;
    event.set(
        "violatedDirective",
        violation.effective_directive.clone(),
    )?;
    event.set(
        "effectiveDirective",
        violation.effective_directive.clone(),
    )?;
    event.set("originalPolicy", violation.original_policy.clone())?;
    event.set("documentURI", violation.document_url.clone())?;
    event.set("disposition", violation.disposition.as_str())?;
    event.set(
        "sourceFile",
        violation.source_file.clone().unwrap_or_default(),
    )?;
    event.set("lineNumber", violation.line_number.unwrap_or(0))?;
    event.set("columnNumber", 0)?;
    event.set("statusCode", 0)?;
    event.set("referrer", "")?;
    dispatch_to_target(ctx, state, id, &event, "securitypolicyviolation")?;
    Ok(())
}

/// Like [`dispatch_external`], but returns whether the event's
/// default action was NOT prevented (`dispatch_to_target`'s bool):
/// the renderer needs the answer synchronously for `keydown`
/// (suppress the following `input` / insertion) and `submit`
/// (block the navigation). Stage 13 Rec 2/7.
pub fn dispatch_external_bool<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
    ty: &str,
    bubbles: bool,
) -> rquickjs::Result<bool> {
    let existing = state.borrow().wrapper_ids.get(&target).copied();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, target);
            state.borrow_mut().wrapper_ids.insert(target, id);
            id
        }
    };
    let event: Object = ctx.eval::<Object, _>(format!(
        "new Event({ty:?}, {{ bubbles: {bubbles}, cancelable: true }})"
    ))?;
    dispatch_to_target(ctx, state, id, &event, ty)
}

/// Like [`dispatch_typed_external`], but returns whether the
/// event's default action was NOT prevented. Stage 13 Rec 2.
pub fn dispatch_typed_external_bool<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
    ty: &str,
    bubbles: bool,
    kind: &TypedEventKind,
) -> rquickjs::Result<bool> {
    let existing = state.borrow().wrapper_ids.get(&target).copied();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, target);
            state.borrow_mut().wrapper_ids.insert(target, id);
            id
        }
    };
    let event: Object = match kind {
        TypedEventKind::Keyboard { key, code } => ctx.eval::<Object, _>(format!(
            "new KeyboardEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, key: {key:?}, code: {code:?} }})"
        ))?,
        TypedEventKind::Mouse {
            client_x,
            client_y,
            button,
        } => ctx.eval::<Object, _>(format!(
            "new MouseEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, clientX: {client_x}, clientY: {client_y}, button: {button} }})"
        ))?,
        TypedEventKind::Input { data } => {
            let data_js = match data {
                Some(d) => format!("{d:?}"),
                None => "null".to_string(),
            };
            ctx.eval::<Object, _>(format!(
                "new InputEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: false, data: {data_js} }})"
            ))?
        }
    };
    dispatch_to_target(ctx, state, id, &event, ty)
}

/// Dispatch a `storage` event to the window (Stage 13 Rec 10d):
/// `key` / `oldValue` / `newValue` / `url` as event properties.
/// `storage` does not bubble and is not cancelable; the event is
/// constructed as a plain `Event` with the StorageEvent fields
/// attached (there is no `StorageEvent` constructor in the realm
/// yet — a dedicated class is Stage 14 work).
pub fn dispatch_storage_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: Option<&str>,
    old_value: Option<&str>,
    new_value: Option<&str>,
    url: &str,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval::<Object, _>(
        "new Event('storage', { bubbles: false, cancelable: false })",
    )?;
    // `Option<&str>` converts to a JS string or `null`.
    event.set("key", key)?;
    event.set("oldValue", old_value)?;
    event.set("newValue", new_value)?;
    event.set("url", url)?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, "storage")?;
    Ok(())
}

/// Install an `on<name>` event-handler property on `obj` (Stage 16
/// Phase 3, Rec 9/11/12): the WebIDL event-handler attribute shape.
/// Getting reads the registered handler (or `null`); setting to a
/// function replaces the previous handler in the listener registry
/// — the same `"<target-id>:<type>"` key `addEventListener` uses,
/// so the handler runs through the normal dispatch walk, in
/// registration order, with `once` never set; setting to `null` /
/// `undefined` removes it; any other value is ignored (WebIDL:
/// a non-callable handler is treated as `null`).
pub fn install_event_handler_property<'js>(
    _ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    obj: &Object<'js>,
    target_id: u64,
    name: &str,
) -> Result<(), String> {
    use rquickjs::object::Accessor;
    let prop = format!("on{name}");
    let key = format!("{target_id}:{name}");
    let b = Rc::clone(bindings);
    let key_get = key.clone();
    let get = move |ctx: Ctx<'js>, This(_this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
        let _ = &b;
        let map = registry_map(&ctx, "onhandlers")?;
        let value = map_get_str(&ctx, &map, &key_get)?;
        if value.is_undefined() {
            Ok(js_null(&ctx))
        } else {
            Ok(value)
        }
    };
    let b = Rc::clone(bindings);
    let key_set = key.clone();
    let name_set = name.to_string();
    let set = move |ctx: Ctx<'js>, This(_this): This<Value<'js>>, value: Value<'js>| -> rquickjs::Result<()> {
        let _ = &b;
        let handlers = registry_map(&ctx, "onhandlers")?;
        let old = map_get_str(&ctx, &handlers, &key_set)?;
        if old.is_function() {
            remove_listener_record(&ctx, target_id, &name_set, &old)?;
        }
        if value.is_function() {
            add_listener_record(&ctx, target_id, &name_set, value.clone())?;
            map_set_str(&ctx, &handlers, &key_set, value)?;
        } else {
            map_delete_str(&ctx, &handlers, &key_set);
        }
        Ok(())
    };
    obj.prop(
        prop.as_str(),
        Accessor::new(get, set).enumerable().configurable(),
    )
    .map_err(|e| format!("on{name} property: {e}"))?;
    Ok(())
}

/// Append one listener record to the registry array for
/// `"<target-id>:<type>"` (the `on*` setter path — no `this`
/// resolution, no dedup: the caller removed the previous handler
/// first).
fn add_listener_record<'js>(
    ctx: &Ctx<'js>,
    target: u64,
    ty: &str,
    func: Value<'js>,
) -> rquickjs::Result<()> {
    let key = listeners_key(target, ty);
    let map = registry_map(ctx, "listeners")?;
    let mut records: Vec<Value> = Vec::new();
    if let Some(arr) = listener_array(ctx, &key)? {
        let len: usize = arr.len();
        for i in 0..len {
            if let Ok(v) = arr.get::<Value>(i) {
                records.push(v);
            }
        }
    }
    let record = Object::new(ctx.clone())?;
    record.set("func", func)?;
    record.set("capture", false)?;
    record.set("once", false)?;
    record.set("passive", false)?;
    record.set("type", ty)?;
    records.push(Value::from(record));
    let arr = Array::new(ctx.clone())?;
    for (i, value) in records.into_iter().enumerate() {
        arr.set(i, value)?;
    }
    map_set_str(ctx, &map, &key, Value::from(arr))?;
    Ok(())
}

/// Drop every record for `func` from the registry array for
/// `"<target-id>:<type>"` (the `on*` setter path).
fn remove_listener_record<'js>(
    ctx: &Ctx<'js>,
    target: u64,
    ty: &str,
    func: &Value<'js>,
) -> rquickjs::Result<()> {
    let key = listeners_key(target, ty);
    let Some(arr) = listener_array(ctx, &key)? else {
        return Ok(());
    };
    let map = registry_map(ctx, "listeners")?;
    let mut kept: Vec<Value> = Vec::new();
    let len: usize = arr.len();
    for i in 0..len {
        let Ok(record) = arr.get::<Value>(i) else {
            continue;
        };
        let mut drop_it = false;
        if let Some(obj) = record.as_object() {
            let f: Value = obj.get("func").unwrap_or_else(|_| js(ctx, ()));
            if &f == func {
                drop_it = true;
            }
        }
        if !drop_it {
            kept.push(record);
        }
    }
    if kept.is_empty() {
        map_delete_str(ctx, &map, &key);
    } else {
        let out = Array::new(ctx.clone())?;
        for (i, value) in kept.into_iter().enumerate() {
            out.set(i, value)?;
        }
        map_set_str(ctx, &map, &key, Value::from(out))?;
    }
    Ok(())
}

/// Dispatch a `load` event to the window (record 126, M10 Rec 13):
/// a plain non-bubbling, non-cancelable `Event('load')`, like the
/// storage/popstate window events. Fired by the script host when
/// the parse finishes (see `ScriptHooks::finish_page`).
pub fn dispatch_window_load_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval("new Event('load', { bubbles: false, cancelable: false })")?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, "load")?;
    Ok(())
}

/// Dispatch a `popstate` event to the window (Stage 16 Phase 3,
/// Rec 8/9): a `PopStateEvent` carrying the restored session
/// state (`state_json` parsed back — `null` when there is no
/// state, or when the stored JSON cannot parse). Never bubbles,
/// never cancelable, per spec.
pub fn dispatch_popstate_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    state_json: Option<&str>,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval("new PopStateEvent('popstate', {})")?;
    let state_value: Value = match state_json {
        Some(json) => {
            let json_obj: Object = ctx.globals().get("JSON")?;
            let parse: Function = json_obj.get("parse")?;
            parse
                .call::<_, Value>((json,))
                .unwrap_or_else(|_| js_null(ctx))
        }
        None => js_null(ctx),
    };
    event.set("state", state_value)?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, "popstate")?;
    Ok(())
}

/// Dispatch a `hashchange` event to the window (Stage 16 Phase 3,
/// Rec 9): a `HashChangeEvent` carrying the old and new URLs.
/// Never bubbles, never cancelable, per spec.
pub fn dispatch_hashchange_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    old_url: &str,
    new_url: &str,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval("new HashChangeEvent('hashchange', {})")?;
    event.set("oldURL", old_url)?;
    event.set("newURL", new_url)?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, "hashchange")?;
    Ok(())
}

/// The typed payload of a shell-dispatched event: which `Event`
/// subclass to construct, and its fields. `TabJs` builds one of
/// these from the shell's input event; the shell call-site wiring
/// (renderer input dispatch) is outside `pluto-js` — see
/// `TabJs::dispatch_typed_event`.
#[derive(Debug, Clone)]
pub enum TypedEventKind {
    /// `KeyboardEvent`: `key` (e.g. `"a"`, `"Enter"`) and `code`
    /// (e.g. `"KeyA"`).
    Keyboard {
        key: String,
        code: String,
    },
    /// `MouseEvent`: viewport coordinates and the button pressed.
    Mouse {
        client_x: f64,
        client_y: f64,
        button: i64,
    },
    /// `InputEvent`: the inserted text (`None` = `null`, e.g. a
    /// deletion). Listeners read the value off `event.target`
    /// (an `<input>`'s `value` is M5 form work — the event itself
    /// carries `data` here).
    Input { data: Option<String> },
}

/// Dispatch an external *typed* event to a node: builds the right
/// `Event` subclass (`KeyboardEvent` / `MouseEvent` / `InputEvent`)
/// with its fields and runs the dispatch walk. Called from a
/// `UserInteraction`-source Host task via
/// `TabJs::dispatch_typed_event`.
pub fn dispatch_typed_external<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
    ty: &str,
    bubbles: bool,
    kind: &TypedEventKind,
) -> rquickjs::Result<()> {
    let existing = state.borrow().wrapper_ids.get(&target).copied();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, target);
            state.borrow_mut().wrapper_ids.insert(target, id);
            id
        }
    };
    let event: Object = match kind {
        TypedEventKind::Keyboard { key, code } => ctx.eval::<Object, _>(format!(
            "new KeyboardEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, key: {key:?}, code: {code:?} }})"
        ))?,
        TypedEventKind::Mouse {
            client_x,
            client_y,
            button,
        } => ctx.eval::<Object, _>(format!(
            "new MouseEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, clientX: {client_x}, clientY: {client_y}, button: {button} }})"
        ))?,
        TypedEventKind::Input { data } => {
            let data_js = match data {
                Some(d) => format!("{d:?}"),
                None => "null".to_string(),
            };
            ctx.eval::<Object, _>(format!(
                "new InputEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: false, data: {data_js} }})"
            ))?
        }
    };
    dispatch_to_target(ctx, state, id, &event, ty)?;
    Ok(())
}

/// `this` validation helper shared with `dom.rs`: the `DomKey` for a
/// node wrapper, or a `TypeError`.
pub fn node_key_of_this<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
) -> rquickjs::Result<DomKey> {
    dom_key_of_this(ctx, state, this)
}

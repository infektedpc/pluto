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
//! Each listener callback runs without a microtask checkpoint
//! after it (record 129): DOM "inner invoke" performs none
//! between listeners — microtasks run after the dispatch
//! completes, at the task's checkpoint. A throwing listener is
//! reported into [`BindingState::errors`] and dispatch continues
//! with the next listener.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::function::{Opt, This};
use rquickjs::{Array, Coerced, Ctx, FromJs, Function, Object, Value};

use crate::bindings::{
    BindingState, TARGET_ID_SYMBOL, WINDOW_TARGET_ID, dom_key_of_this, js, js_null, map_delete_str,
    map_get_str, map_set_str, registry_map, throw_dom, throw_type_error, to_dom_string,
    wrapper_id_of,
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

    // --- `EventTarget` constructor (record 129) ---
    // `new EventTarget()` mints a registry target id on the
    // instance (the same mechanism `WebSocket` / `EventSource`
    // use, via `mint_standalone_target`); the prototype above
    // carries the three listener methods. Calling it without
    // `new` throws, per WebIDL.
    let b = Rc::clone(bindings);
    let event_target_ctor = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(obj) = this.as_object() else {
                return Err(throw_type_error(
                    &ctx,
                    "EventTarget constructor requires new",
                ));
            };
            if Value::from(obj.clone()) == Value::from(ctx.globals()) {
                return Err(throw_type_error(
                    &ctx,
                    "EventTarget constructor requires new",
                ));
            }
            mint_standalone_target(&ctx, &b, obj)?;
            // Set the instance's prototype explicitly: the
            // "prototype" property set below does not take
            // effect for a Rust function, so without this the
            // instance chains to `Object.prototype` and has no
            // listener methods. The prototype is looked up from
            // the registry on each call — capturing the `Object`
            // in this closure would be a GC-invisible root and
            // abort the process at `JS_FreeRuntime` (the same
            // hazard `install_dom_constructors` documents).
            let protos = registry_map(&ctx, "prototypes")?;
            let proto: Object = protos.get("eventTarget")?;
            obj.set_prototype(Some(&proto))?;
            // Return `this` explicitly: a constructor that
            // returns `undefined` makes `new EventTarget()`
            // evaluate to `undefined` here (the Rust-function
            // constructor path does not fall back to the fresh
            // instance the way a JS function does).
            Ok(this)
        },
    )
    // A plain `Function::new` is not constructable — `new
    // EventTarget()` throws "not a constructor" without the
    // constructor bit (record 129).
    .map(|f| f.with_constructor(true))
    .map_err(|e| format!("EventTarget constructor: {e}"))?;
    target_proto
        .set("constructor", event_target_ctor.clone())
        .map_err(|e| format!("EventTarget.prototype.constructor: {e}"))?;
    event_target_ctor
        .set("prototype", target_proto.clone())
        .map_err(|e| format!("EventTarget.prototype: {e}"))?;
    globals
        .set("EventTarget", event_target_ctor)
        .map_err(|e| format!("install EventTarget: {e}"))?;

    // `performance` is an `EventTarget` (record 129): it is a
    // plain object, so it gets the three listener methods
    // directly. It is installed by the realm globals before the
    // bindings run, so it exists by now.
    if let Ok(perf) = globals.get::<_, Object>("performance") {
        install_event_target_methods(ctx, bindings, &perf)?;
    }

    // `window.event` starts as `undefined` (record 129): the
    // WPT `event-global` file asserts the own property exists.
    // Dispatch sets it for the duration and restores it after.
    globals
        .set("event", js(ctx, ()))
        .map_err(|e| format!("install window.event: {e}"))?;

    // --- Event / CustomEvent (JS constructors; the objects are pure
    // JS, the dispatch walk in Rust reads/writes their properties) ---
    // Record 180 (YouTube): the constructors close over LOCAL
    // Event/UIEvent/MouseEvent references, never the globals.
    // ShadyDOM wraps window.Event with a factory that returns a
    // fresh event and ignores `this`; Pluto's CustomEvent doing
    // `Event.call(this, ...)` through the global then never got
    // its `type` set, and dispatchEvent(WebComponentsReady)
    // threw "event has no type", stalling the app upgrade.
    ctx.eval::<(), _>(
        "(function () { \
           var Event = globalThis.Event = function Event(type, eventInit) { \
           if (!(this instanceof Event)) throw new TypeError('Event constructor requires new'); \
           this.type = String(type); \
           this.bubbles = !!(eventInit && eventInit.bubbles); \
           this.cancelable = !!(eventInit && eventInit.cancelable); \
           this.composed = !!(eventInit && eventInit.composed); \
           this.isTrusted = false; \
           this.target = null; this.currentTarget = null; this.eventPhase = 0; \
           this.srcElement = null; \
           this.defaultPrevented = false; this.__pluto_cancel_bubble = false; \
           this.__pluto_initialized = true; \
           this.timeStamp = performance.now(); \
         }; \
         Event.NONE = 0; Event.CAPTURING_PHASE = 1; Event.AT_TARGET = 2; Event.BUBBLING_PHASE = 3; \
         Event.prototype.preventDefault = function () { \
           if (this.cancelable && !this.__pluto_in_passive) this.defaultPrevented = true; \
         }; \
         Event.prototype.stopPropagation = function () { this.cancelBubble = true; }; \
         Event.prototype.stopImmediatePropagation = function () { \
           this.cancelBubble = true; this.__pluto_stop_immediate = true; \
         }; \
         // Record 130: `cancelBubble` is a set-true-only latch
         // (DOM: assigning `false` has no effect — only
         // `stopPropagation` sets it, and dispatch clears it).
         // The internal flag is `__pluto_cancel_bubble`; the
         // Rust walk reads the accessor and clears the flag.
         Object.defineProperty(Event.prototype, 'cancelBubble', { \
           get: function () { return !!this.__pluto_cancel_bubble; }, \
           set: function (v) { if (v) this.__pluto_cancel_bubble = true; }, \
           configurable: true, enumerable: true \
         }); \
         Event.prototype.initEvent = function (type, bubbles, cancelable) { \
           if (this.__pluto_dispatching) return; \
           if (arguments.length < 1) throw new TypeError('Not enough arguments to Event.initEvent'); \
           this.type = String(type); \
           this.bubbles = !!bubbles; \
           this.cancelable = !!cancelable; \
           this.target = null; this.currentTarget = null; this.eventPhase = 0; \
           this.defaultPrevented = false; \
           this.__pluto_cancel_bubble = false; this.__pluto_stop_immediate = false; \
           this.__pluto_initialized = true; \
         }; \
         Object.defineProperty(Event.prototype, 'returnValue', { \
           get: function () { return !this.defaultPrevented; }, \
           set: function (v) { if (!v) this.preventDefault(); }, \
           configurable: true, enumerable: true \
         }); \
         Event.prototype.composedPath = function () { \
           var p = this.__pluto_path; \
           return Array.isArray(p) ? p.slice() : []; \
         }; \
         Event.prototype.initUIEvent = function (type, bubbles, cancelable, view, detail) { \
           if (this.__pluto_dispatching) return; \
           this.initEvent(type, bubbles, cancelable); \
           this.view = (view === undefined) ? null : view; \
           this.detail = (detail === undefined) ? 0 : Number(detail); \
         }; \
         var CustomEvent = globalThis.CustomEvent = function CustomEvent(type, eventInit) { \
           Event.call(this, type, eventInit); \
           this.detail = (eventInit && 'detail' in eventInit) ? eventInit.detail : null; \
         }; \
         CustomEvent.prototype = Object.create(Event.prototype); \
         CustomEvent.prototype.constructor = CustomEvent; \
         CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) { \
           if (this.__pluto_dispatching) return; \
           this.initEvent(type, bubbles, cancelable); \
           this.detail = (detail === undefined) ? null : detail; \
         }; \
         var UIEvent = globalThis.UIEvent = function UIEvent(type, eventInit) { \
           if (!(this instanceof UIEvent)) throw new TypeError('UIEvent constructor requires new'); \
           Event.call(this, type, eventInit); \
           var view = (eventInit && 'view' in eventInit) ? eventInit.view : null; \
           if (view !== null && view !== undefined && view !== window) throw new TypeError('UIEvent view must be a Window or null'); \
           this.view = (view === undefined || view === null) ? null : view; \
           this.detail = (eventInit && 'detail' in eventInit) ? Number(eventInit.detail) : 0; \
         }; \
         UIEvent.prototype = Object.create(Event.prototype); \
         UIEvent.prototype.constructor = UIEvent; \
         globalThis.FocusEvent = function FocusEvent(type, eventInit) { \
           if (!(this instanceof FocusEvent)) throw new TypeError('FocusEvent constructor requires new'); \
           UIEvent.call(this, type, eventInit); \
           this.relatedTarget = (eventInit && 'relatedTarget' in eventInit) ? eventInit.relatedTarget : null; \
         }; \
         FocusEvent.prototype = Object.create(UIEvent.prototype); \
         FocusEvent.prototype.constructor = FocusEvent; \
         var MouseEvent = globalThis.MouseEvent = function MouseEvent(type, eventInit) { \
           if (!(this instanceof MouseEvent)) throw new TypeError('MouseEvent constructor requires new'); \
           UIEvent.call(this, type, eventInit); \
           this.__pluto_mouse_event = true; \
           this.screenX = (eventInit && 'screenX' in eventInit) ? Number(eventInit.screenX) : 0; \
           this.screenY = (eventInit && 'screenY' in eventInit) ? Number(eventInit.screenY) : 0; \
           this.clientX = (eventInit && 'clientX' in eventInit) ? Number(eventInit.clientX) : 0; \
           this.clientY = (eventInit && 'clientY' in eventInit) ? Number(eventInit.clientY) : 0; \
           this.ctrlKey = !!(eventInit && eventInit.ctrlKey); \
           this.shiftKey = !!(eventInit && eventInit.shiftKey); \
           this.altKey = !!(eventInit && eventInit.altKey); \
           this.metaKey = !!(eventInit && eventInit.metaKey); \
           this.button = (eventInit && 'button' in eventInit) ? Number(eventInit.button) : 0; \
           this.buttons = (eventInit && 'buttons' in eventInit) ? Number(eventInit.buttons) : 0; \
           this.relatedTarget = (eventInit && 'relatedTarget' in eventInit) ? eventInit.relatedTarget : null; \
         }; \
         MouseEvent.prototype = Object.create(UIEvent.prototype); \
         MouseEvent.prototype.constructor = MouseEvent; \
         MouseEvent.prototype.getModifierState = function (key) { \
           switch (key) { \
             case 'Control': return !!this.ctrlKey; \
             case 'Shift': return !!this.shiftKey; \
             case 'Alt': return !!this.altKey; \
             case 'Meta': return !!this.metaKey; \
             default: return false; \
           } \
         }; \
         MouseEvent.prototype.initMouseEvent = function (type, bubbles, cancelable, view, detail, screenX, screenY, clientX, clientY, ctrlKey, altKey, shiftKey, metaKey, button, relatedTarget) { \
           if (this.__pluto_dispatching) return; \
           this.initUIEvent(type, bubbles, cancelable, view, detail); \
           this.screenX = Number(screenX) || 0; this.screenY = Number(screenY) || 0; \
           this.clientX = Number(clientX) || 0; this.clientY = Number(clientY) || 0; \
           this.ctrlKey = !!ctrlKey; this.altKey = !!altKey; this.shiftKey = !!shiftKey; this.metaKey = !!metaKey; \
           this.button = Number(button) || 0; \
           this.relatedTarget = (relatedTarget === undefined) ? null : relatedTarget; \
         }; \
         globalThis.WheelEvent = function WheelEvent(type, eventInit) { \
           if (!(this instanceof WheelEvent)) throw new TypeError('WheelEvent constructor requires new'); \
           MouseEvent.call(this, type, eventInit); \
           this.deltaX = (eventInit && 'deltaX' in eventInit) ? Number(eventInit.deltaX) : 0; \
           this.deltaY = (eventInit && 'deltaY' in eventInit) ? Number(eventInit.deltaY) : 0; \
           this.deltaZ = (eventInit && 'deltaZ' in eventInit) ? Number(eventInit.deltaZ) : 0; \
           this.deltaMode = (eventInit && 'deltaMode' in eventInit) ? Number(eventInit.deltaMode) : 0; \
         }; \
         WheelEvent.prototype = Object.create(MouseEvent.prototype); \
         WheelEvent.prototype.constructor = WheelEvent; \
         globalThis.KeyboardEvent = function KeyboardEvent(type, eventInit) { \
           if (!(this instanceof KeyboardEvent)) throw new TypeError('KeyboardEvent constructor requires new'); \
           UIEvent.call(this, type, eventInit); \
           this.key = (eventInit && 'key' in eventInit) ? String(eventInit.key) : ''; \
           this.code = (eventInit && 'code' in eventInit) ? String(eventInit.code) : ''; \
           this.location = (eventInit && 'location' in eventInit) ? Number(eventInit.location) : 0; \
           this.repeat = !!(eventInit && eventInit.repeat); \
           this.isComposing = !!(eventInit && eventInit.isComposing); \
           this.ctrlKey = !!(eventInit && eventInit.ctrlKey); \
           this.shiftKey = !!(eventInit && eventInit.shiftKey); \
           this.altKey = !!(eventInit && eventInit.altKey); \
           this.metaKey = !!(eventInit && eventInit.metaKey); \
           this.charCode = (eventInit && 'charCode' in eventInit) ? Number(eventInit.charCode) : 0; \
           this.keyCode = (eventInit && 'keyCode' in eventInit) ? Number(eventInit.keyCode) : 0; \
           this.which = (eventInit && 'which' in eventInit) ? Number(eventInit.which) : 0; \
         }; \
         KeyboardEvent.prototype = Object.create(UIEvent.prototype); \
         KeyboardEvent.prototype.constructor = KeyboardEvent; \
         KeyboardEvent.prototype.getModifierState = MouseEvent.prototype.getModifierState; \
         KeyboardEvent.prototype.initKeyboardEvent = function (type, bubbles, cancelable, view, key, location, modifiersList, repeat, locale) { \
           if (this.__pluto_dispatching) return; \
           this.initUIEvent(type, bubbles, cancelable, view, 0); \
           this.key = (key === undefined) ? '' : String(key); \
           this.location = Number(location) || 0; \
           var mods = (modifiersList === undefined || modifiersList === null) ? [] : String(modifiersList).split(' '); \
           this.ctrlKey = mods.indexOf('Control') !== -1; \
           this.shiftKey = mods.indexOf('Shift') !== -1; \
           this.altKey = mods.indexOf('Alt') !== -1; \
           this.metaKey = mods.indexOf('Meta') !== -1; \
           this.repeat = !!repeat; \
           this.locale = (locale === undefined) ? '' : String(locale); \
         }; \
         globalThis.CompositionEvent = function CompositionEvent(type, eventInit) { \
           if (!(this instanceof CompositionEvent)) throw new TypeError('CompositionEvent constructor requires new'); \
           UIEvent.call(this, type, eventInit); \
           this.data = (eventInit && 'data' in eventInit) ? String(eventInit.data) : ''; \
         }; \
         CompositionEvent.prototype = Object.create(UIEvent.prototype); \
         CompositionEvent.prototype.constructor = CompositionEvent; \
         globalThis.TouchEvent = function TouchEvent(type, eventInit) { \
           if (!(this instanceof TouchEvent)) throw new TypeError('TouchEvent constructor requires new'); \
           UIEvent.call(this, type, eventInit); \
           this.touches = (eventInit && 'touches' in eventInit && eventInit.touches) ? eventInit.touches : []; \
           this.targetTouches = (eventInit && 'targetTouches' in eventInit && eventInit.targetTouches) ? eventInit.targetTouches : []; \
           this.changedTouches = (eventInit && 'changedTouches' in eventInit && eventInit.changedTouches) ? eventInit.changedTouches : []; \
           this.ctrlKey = !!(eventInit && eventInit.ctrlKey); \
           this.shiftKey = !!(eventInit && eventInit.shiftKey); \
           this.altKey = !!(eventInit && eventInit.altKey); \
           this.metaKey = !!(eventInit && eventInit.metaKey); \
         }; \
         TouchEvent.prototype = Object.create(UIEvent.prototype); \
         TouchEvent.prototype.constructor = TouchEvent; \
         globalThis.GamepadEvent = function GamepadEvent(type, eventInit) { \
           if (!(this instanceof GamepadEvent)) throw new TypeError('GamepadEvent constructor requires new'); \
           Event.call(this, type, eventInit); \
           this.gamepad = (eventInit && 'gamepad' in eventInit) ? eventInit.gamepad : null; \
         }; \
         GamepadEvent.prototype = Object.create(Event.prototype); \
         GamepadEvent.prototype.constructor = GamepadEvent; \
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
         // Record 130: `PageTransitionEvent` (HTML Standard) —
         // the `pageshow` / `pagehide` event, carrying
         // `persisted` (true when the page is restored from the
         // back-forward cache). The WPT history-traversal file
         // constructs one and reads `persisted`.
         globalThis.PageTransitionEvent = function PageTransitionEvent(type, eventInit) { \
           if (!(this instanceof PageTransitionEvent)) throw new TypeError('PageTransitionEvent constructor requires new'); \
           Event.call(this, type, eventInit); \
           this.persisted = !!(eventInit && eventInit.persisted); \
         }; \
         PageTransitionEvent.prototype = Object.create(Event.prototype); \
         PageTransitionEvent.prototype.constructor = PageTransitionEvent; \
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
         SecurityPolicyViolationEvent.prototype.constructor = SecurityPolicyViolationEvent; })();",
    )
    .map_err(|e| format!("install Event: {e}"))?;

    // --- DOMException (record 130) ---
    // A real `DOMException` global: the constructor sets the own
    // `message` / `name` / legacy `code` (from the WebIDL code
    // table — `InvalidStateError` is 11, `HierarchyRequestError`
    // is 3, unknown names get 0), and instances have
    // `constructor === DOMException`, which is what WPT's
    // `assert_throws_dom` checks. `throw_dom` builds these;
    // without the global it falls back to a plain `Error`.
    // (QuickJS ships no `DOMException`, hence the JS shim.)
    ctx.eval::<(), _>(
        "globalThis.DOMException = function DOMException(message, name) { \
           if (!(this instanceof DOMException)) throw new TypeError('DOMException constructor requires new'); \
           this.message = (message === undefined) ? '' : String(message); \
           this.name = (name === undefined) ? 'Error' : String(name); \
           var codes = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, \
             InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, \
             NotSupportedError: 9, InUseAttributeError: 10, InvalidStateError: 11, \
             SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, \
             InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, \
             NetworkError: 19, AbortError: 20, URLMismatchError: 21, TimeoutError: 23, \
             InvalidNodeTypeError: 24, DataCloneError: 25 }; \
           this.code = (this.name in codes) ? codes[this.name] : 0; \
         }; \
         DOMException.INDEX_SIZE_ERR = 1; DOMException.HIERARCHY_REQUEST_ERR = 3; \
         DOMException.WRONG_DOCUMENT_ERR = 4; DOMException.INVALID_CHARACTER_ERR = 5; \
         DOMException.NO_MODIFICATION_ALLOWED_ERR = 7; DOMException.NOT_FOUND_ERR = 8; \
         DOMException.NOT_SUPPORTED_ERR = 9; DOMException.INUSE_ATTRIBUTE_ERR = 10; \
         DOMException.INVALID_STATE_ERR = 11; DOMException.SYNTAX_ERR = 12; \
         DOMException.INVALID_MODIFICATION_ERR = 13; DOMException.NAMESPACE_ERR = 14; \
         DOMException.INVALID_ACCESS_ERR = 15; DOMException.TYPE_MISMATCH_ERR = 17; \
         DOMException.SECURITY_ERR = 18; DOMException.NETWORK_ERR = 19; \
         DOMException.ABORT_ERR = 20; DOMException.URL_MISMATCH_ERR = 21; \
         DOMException.TIMEOUT_ERR = 23; DOMException.INVALID_NODE_TYPE_ERR = 24; \
         DOMException.DATA_CLONE_ERR = 25; \
         DOMException.prototype.name = 'Error'; DOMException.prototype.message = ''; \
         DOMException.prototype.code = 0;",
    )
    .map_err(|e| format!("install DOMException: {e}"))?;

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
        move |ctx: Ctx<'js>,
              This(this): This<Value<'js>>,
              ty: Coerced<String>,
              listener: Value<'js>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            add_event_listener(&ctx, &b, this, &ty, listener, options.0)
        },
    )
    .map_err(|e| format!("addEventListener: {e}"))?;
    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Value<'js>>,
              ty: Coerced<String>,
              listener: Value<'js>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            remove_event_listener(&ctx, &b, this, &ty, listener, options.0)
        },
    )
    .map_err(|e| format!("removeEventListener: {e}"))?;
    let b = Rc::clone(bindings);
    let dispatch = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Value<'js>>,
              event: Value<'js>|
              -> rquickjs::Result<bool> { dispatch_event(&ctx, &b, this, event) },
    )
    .map_err(|e| format!("dispatchEvent: {e}"))?;
    Ok((add, remove, dispatch))
}

/// Install the three `EventTarget` methods on an arbitrary object
/// (record 129): the `performance` object is an `EventTarget`
/// but a plain object, so it gets the methods directly instead
/// of inheriting a prototype.
pub fn install_event_target_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    obj: &Object<'js>,
) -> Result<(), String> {
    // The object needs a registry target id of its own, or
    // `target_id_of_this` throws "not an EventTarget" when the
    // methods run (the `performance` object has no DomKey).
    mint_standalone_target(ctx, bindings, obj)
        .map_err(|e| format!("mint standalone target: {e}"))?;
    let (add, remove, dispatch) = make_listener_functions(ctx, bindings)?;
    obj.set("addEventListener", add)
        .map_err(|e| format!("addEventListener: {e}"))?;
    obj.set("removeEventListener", remove)
        .map_err(|e| format!("removeEventListener: {e}"))?;
    obj.set("dispatchEvent", dispatch)
        .map_err(|e| format!("dispatchEvent: {e}"))?;
    Ok(())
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
fn listener_array<'js>(ctx: &Ctx<'js>, key: &str) -> rquickjs::Result<Option<Array<'js>>> {
    let map = registry_map(ctx, "listeners")?;
    let value = map_get_str(ctx, &map, key)?;
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    Ok(value.as_object().and_then(|o| o.clone().into_array()))
}

/// JS `ToBoolean` for an options value (record 129): the old
/// code only recognised real booleans, so `addEventListener(t,
/// h, 2.3)` and `{capture: 2}` silently became `capture: false`
/// (the WPT `EventListenerOptions-capture` file fails all four
/// of its tests on that alone).
fn to_boolean(value: &Value<'_>) -> bool {
    if let Some(b) = value.as_bool() {
        return b;
    }
    if value.is_undefined() || value.is_null() {
        return false;
    }
    if let Some(n) = value.as_number() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(s) = value.as_string() {
        // ToBoolean for strings: only "" is false. A string
        // that fails UTF-8 conversion is still non-empty.
        return s.to_string().map(|s| !s.is_empty()).unwrap_or(true);
    }
    // Objects, functions, symbols, bigints are truthy.
    true
}

/// Parse `addEventListener` options: `true` → capture; an object
/// → `{ capture, once, passive }`. Returns
/// `(capture, once, passive)` where `passive` is `None` when the
/// option was omitted (or explicitly `undefined`) — the caller
/// fills the DOM "default passive value" in that case. Record
/// 129: the old code read `passive` as a plain bool (so
/// `{passive: undefined}` collapsed to `false`, breaking the
/// `passive-by-default` file) and never consulted it at
/// dispatch; both are fixed here and in `invoke_listeners`.
fn parse_options<'js>(
    ctx: &Ctx<'js>,
    options: Option<Value<'js>>,
) -> rquickjs::Result<(bool, bool, Option<bool>)> {
    let Some(options) = options else {
        return Ok((false, false, None));
    };
    if options.is_undefined() || options.is_null() {
        return Ok((false, false, None));
    }
    if options.is_bool() || options.is_number() || options.is_string() {
        return Ok((to_boolean(&options), false, None));
    }
    if let Some(obj) = options.as_object() {
        let capture: Value = obj.get("capture").unwrap_or_else(|_| js(ctx, ()));
        let once: Value = obj.get("once").unwrap_or_else(|_| js(ctx, ()));
        let passive: Value = obj.get("passive").unwrap_or_else(|_| js(ctx, ()));
        let passive = if passive.is_undefined() || passive.is_null() {
            None
        } else {
            Some(to_boolean(&passive))
        };
        return Ok((to_boolean(&capture), to_boolean(&once), passive));
    }
    Ok((false, false, None))
}

/// Whether `ty` is passive by default on `target` (DOM spec
/// "default passive value", record 129): `touchstart` /
/// `touchmove` / `wheel` / `mousewheel` are passive by default
/// on the window, the document, the document element, and the
/// body — and nowhere else (a `div`, a standalone `EventTarget`,
/// `performance` are all non-passive by default).
fn default_passive(state: &Rc<RefCell<BindingState>>, target: u64, ty: &str) -> bool {
    if !matches!(ty, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    if target == WINDOW_TARGET_ID {
        return true;
    }
    let Some(key) = state.borrow().wrapper_keys.get(&target).copied() else {
        return false;
    };
    let Some(host) = state.borrow().host.clone() else {
        return false;
    };
    let host = host.borrow();
    let Some(doc) = host.document_node() else {
        return false;
    };
    if key == doc {
        return true;
    }
    let html = host
        .children(doc)
        .into_iter()
        .find(|k| host.node_type(*k) == Some(1));
    if let Some(html) = html {
        if key == html {
            return true;
        }
        for kid in host.children(html) {
            if host.tag_name(kid).as_deref() == Some("body") && key == kid {
                return true;
            }
        }
    }
    false
}

fn add_event_listener<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    this: Value<'js>,
    ty: &str,
    listener: Value<'js>,
    options: Option<Value<'js>>,
) -> rquickjs::Result<()> {
    // The options are read FIRST, even for a null listener: the
    // WPT `EventListenerOptions-capture` file registers `null`
    // with a getter-bearing options object and asserts the
    // `capture` getter ran.
    let (capture, once, passive_opt) = parse_options(ctx, options)?;
    // A null / undefined listener is ignored per DOM (not an
    // error). An object listener is accepted — its `handleEvent`
    // is read at dispatch time, so it may be added later (the
    // WPT `EventTarget-this-of-listener` file requires this).
    if listener.is_null() || listener.is_undefined() {
        return Ok(());
    }
    if !listener.is_function() && listener.as_object().is_none() {
        return Ok(());
    }
    let target = target_id_of_this(ctx, state, &this)?;
    // An omitted `passive` fills the default-passive rule for
    // this target; an explicit value wins.
    let passive = passive_opt.unwrap_or_else(|| default_passive(state, target, ty));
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
    // Duplicate (same function/object, same capture) is ignored.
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
    // The options are read first, as in `add_event_listener`
    // (the capture-getter test covers removal too).
    let (capture, _, _) = parse_options(ctx, options)?;
    if listener.is_null() || listener.is_undefined() {
        return Ok(());
    }
    if !listener.is_function() && listener.as_object().is_none() {
        return Ok(());
    }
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
        return Err(throw_type_error(
            ctx,
            "dispatchEvent: argument is not an Event",
        ));
    };
    let ty: Value = obj.get("type").unwrap_or_else(|_| js(ctx, ()));
    if ty.is_undefined() || ty.is_null() {
        // Record 180: name the shape that arrived (a typeless
        // event usually means a wrapped Event constructor —
        // see the IIFE note at install).
        let ctor: String = obj
            .get::<_, Object>("constructor")
            .ok()
            .and_then(|c| c.get::<_, String>("name").ok())
            .unwrap_or_else(|| "?".to_string());
        let keys: Vec<String> = obj.keys::<String>().flatten().take(12).collect();
        eprintln!(
            "[pluto] dispatchEvent: event has no type (ctor={ctor}, keys={keys:?})"
        );
        return Err(throw_type_error(ctx, "dispatchEvent: event has no type"));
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
        return Err(throw_type_error(
            ctx,
            "dispatchEvent: argument is not an Event",
        ));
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
    // Record 130: an event that was never initialized — one from
    // `document.createEvent` before any `initEvent` call, or an
    // event whose init was never run — cannot be dispatched
    // (DOM: `InvalidStateError`). Events from the constructors
    // carry `__pluto_initialized = true`.
    if !event_obj
        .get::<_, bool>("__pluto_initialized")
        .unwrap_or(false)
    {
        return Err(throw_dom(
            ctx,
            "InvalidStateError",
            "dispatchEvent: the event is not initialized",
        ));
    }
    let target = target_id_of_this(ctx, state, &this)?;
    dispatch_to_target(ctx, state, target, event_obj, &ty)
}

/// Whether path node `node` is visible in `composedPath()` to a
/// listener on `current` (Shadow DOM completion): nodes inside
/// a closed shadow tree are hidden from listeners outside that
/// tree (the host is the first visible node); open trees expose
/// their internals, as in browsers.
fn composed_path_visible(state: &Rc<RefCell<BindingState>>, node: u64, current: u64) -> bool {
    if node == WINDOW_TARGET_ID {
        return true;
    }
    let Some(node_key) = state.borrow().wrapper_keys.get(&node).copied() else {
        return true;
    };
    let Some(host) = state.borrow().host.clone() else {
        return true;
    };
    let tree_root = |mut key: DomKey| -> DomKey {
        let mut guard = 0;
        while let Some(parent) = host.borrow().parent(key) {
            guard += 1;
            if guard > 10_000 {
                break;
            }
            key = parent;
        }
        key
    };
    // Tree roots containing the current listener, innermost first.
    let mut current_roots: Vec<DomKey> = Vec::new();
    if current != WINDOW_TARGET_ID
        && let Some(mut key) = state.borrow().wrapper_keys.get(&current).copied()
    {
        loop {
            let root = tree_root(key);
            current_roots.push(root);
            match host.borrow().shadow_host(root) {
                Some(h) => key = h,
                None => break,
            }
        }
    }
    let mut key = node_key;
    loop {
        let root = tree_root(key);
        let Some(shadow_host) = host.borrow().shadow_host(root) else {
            return true;
        };
        if host.borrow().shadow_mode(root).as_deref() == Some("closed")
            && !current_roots.contains(&root)
        {
            return false;
        }
        key = shadow_host;
    }
}

/// Set `__pluto_path` for a listener on `current`: target-first,
/// closed-shadow internals filtered per listener.
fn set_composed_path<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    event_obj: &Object<'js>,
    path: &[u64],
    current: u64,
) -> rquickjs::Result<()> {
    let arr = Array::new(ctx.clone())?;
    let mut i = 0usize;
    for &node in path.iter().rev() {
        if composed_path_visible(state, node, current) {
            arr.set(i, target_object(ctx, state, node)?)?;
            i += 1;
        }
    }
    event_obj.set("__pluto_path", Value::from(arr))?;
    Ok(())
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
    let composed: bool = event_obj.get("composed").unwrap_or(false);
    event_obj.set("target", target_object(ctx, state, target)?)?;
    event_obj.set("srcElement", target_object(ctx, state, target)?)?;
    event_obj.set("__pluto_dispatching", true)?;
    // `window.event` is the event being dispatched, for the
    // duration of the dispatch (record 129). The previous value
    // is restored on exit — including through nested dispatches
    // (the outer event is restored, not `undefined`) — via the
    // drop guard below. But a script-replaced value (e.g. the
    // string `"foo"`) must survive the dispatch untouched:
    // `window.event` is `[Replaceable]`, so once script assigns
    // it, dispatch no longer takes it over
    // (event-global-replaceable). Only take over when the current
    // value is unset or already an event object.
    let globals = ctx.globals();
    let prev_window_event: Value = globals.get("event").unwrap_or_else(|_| js(ctx, ()));
    let take_over = prev_window_event.is_undefined() || is_event_object(ctx, &prev_window_event);
    let _guard = if take_over {
        let _ = globals.set("event", Value::from(event_obj.clone()));
        Some(RestoreWindowEvent {
            ctx: ctx.clone(),
            prev: prev_window_event,
        })
    } else {
        None
    };
    let path = propagation_path(ctx, state, target, composed);
    // `composedPath()` (record 129): the path, target-first, for
    // the duration of the dispatch; cleared to `[]` below so a
    // post-click handler sees an empty path.
    set_composed_path(ctx, state, event_obj, &path, WINDOW_TARGET_ID)?;
    // Pre-click activation (record 129, HTML "activation
    // behavior"): a `click` that is a real mouse event toggles
    // the nearest activatable checkbox/radio BEFORE the walk, so
    // handlers already see the new state. A plain `Event('click')`
    // (wrong event class) does not activate; neither does a
    // non-bubbling event dispatched on a descendant (the parent
    // is never reached). The pre-click state is snapshotted so a
    // canceled click can undo it below.
    let pre_click = if ty == "click"
        && event_obj
            .get::<_, bool>("__pluto_mouse_event")
            .unwrap_or(false)
    {
        pre_click_activation(state, &path, bubbles)?
    } else {
        None
    };
    // Phases: capture (window → parent), target, bubble (parent → window).
    // Record 130: a propagation flag set BEFORE dispatch starts
    // (a handler from an earlier dispatch called
    // `stopPropagation` and the event is re-dispatched, or
    // `cancelBubble` was set directly) means no listener runs
    // at all — the walk is skipped, but the cleanup below still
    // runs (flags cleared, `window.event` restored).
    let stopped_before = event_obj.get::<_, bool>("cancelBubble").unwrap_or(false)
        || event_obj
            .get::<_, bool>("__pluto_stop_immediate")
            .unwrap_or(false);
    let mut stop_after_target = false;
    // Capture: path[0] is the window, path[last] is the target.
    for (i, &node) in path.iter().enumerate() {
        if stopped_before {
            break;
        }
        let at_target = i + 1 == path.len();
        let phase: u32 = if at_target { 2 } else { 1 };
        event_obj.set("eventPhase", phase)?;
        event_obj.set("currentTarget", target_object(ctx, state, node)?)?;
        // Record 160: retarget — a listener outside the target's
        // shadow tree sees the host as `target`.
        let seen = retargeted_target(state, target, node);
        event_obj.set("target", target_object(ctx, state, seen)?)?;
        event_obj.set("srcElement", target_object(ctx, state, seen)?)?;
        set_composed_path(ctx, state, event_obj, &path, node)?;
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
    if !stop_after_target && !stopped_before && bubbles {
        // Bubble: ancestors from the target's parent back to the window.
        for (i, &node) in path.iter().rev().enumerate() {
            if i == 0 {
                continue; // the target already ran (both phases).
            }
            event_obj.set("eventPhase", 3)?;
            event_obj.set("currentTarget", target_object(ctx, state, node)?)?;
            let seen = retargeted_target(state, target, node);
            event_obj.set("target", target_object(ctx, state, seen)?)?;
            event_obj.set("srcElement", target_object(ctx, state, seen)?)?;
            set_composed_path(ctx, state, event_obj, &path, node)?;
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
    let seen = retargeted_target(state, target, WINDOW_TARGET_ID);
    event_obj.set("target", target_object(ctx, state, seen)?)?;
    event_obj.set("srcElement", target_object(ctx, state, seen)?)?;
    event_obj.set("eventPhase", 0)?;
    event_obj.set("__pluto_dispatching", false)?;
    event_obj.set("__pluto_in_passive", false)?;
    // Record 130: dispatch clears the propagation flags, so
    // `cancelBubble` reads `false` after dispatch and a
    // re-dispatched event starts clean. The `cancelBubble`
    // accessor reads `__pluto_cancel_bubble`, so the internal
    // flag is cleared (assigning `cancelBubble = false` would
    // be a no-op under the set-true-only latch).
    event_obj.set("__pluto_cancel_bubble", false)?;
    event_obj.set("__pluto_stop_immediate", false)?;
    event_obj.set("__pluto_path", Value::from(Array::new(ctx.clone())?))?;
    // Post-click (record 129): a canceled click runs the
    // "canceled activation steps" — undo the pre-click toggle,
    // restoring the radio group too. Otherwise the "post-click"
    // steps fire `input` then `change`. Neither step re-checks
    // the type or the disabled flag: a handler that morphs the
    // type or disables the control mid-dispatch must not change
    // the outcome (legacy-canceled-activation behavior; disabling
    // in `onclick` must not suppress `oninput` / `onchange`).
    let default_prevented: bool = event_obj.get("defaultPrevented").unwrap_or(false);
    if let Some(pre) = pre_click {
        if cancelable && default_prevented {
            restore_pre_click(state, &pre);
        } else {
            for ev_ty in ["input", "change"] {
                let event: Object = ctx.eval(format!(
                    "new Event('{ev_ty}', {{ bubbles: true, cancelable: false, composed: true }})"
                ))?;
                let _ = dispatch_to_target(ctx, state, pre.target_id, &event, ev_ty);
            }
        }
    }
    Ok(!(cancelable && default_prevented))
}

/// Whether `value` looks like one of our Event objects (record 129):
/// an object with a string `type`, a boolean `isTrusted`, and a
/// numeric `timeStamp` — all three set by every event constructor.
/// Tells a script-replaced `window.event` (e.g. `"foo"`) from the
/// current event being dispatched.
fn is_event_object<'js>(_ctx: &Ctx<'js>, value: &Value<'js>) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get::<_, String>("type").is_ok()
        && obj.get::<_, bool>("isTrusted").is_ok()
        && obj.get::<_, f64>("timeStamp").is_ok()
}

/// Restores `globalThis.event` when the dispatch that set it
/// returns (record 129): nested dispatches restore the outer
/// event, not `undefined`.
struct RestoreWindowEvent<'js> {
    ctx: Ctx<'js>,
    prev: Value<'js>,
}

impl Drop for RestoreWindowEvent<'_> {
    fn drop(&mut self) {
        let globals = self.ctx.globals();
        let _ = globals.set("event", self.prev.clone());
    }
}

/// The pre-click snapshot (record 129): the activation target's
/// registry id plus the checked state of every radio in its group
/// before the toggle, so a canceled click restores it exactly.
struct PreClickState {
    target_id: u64,
    group_before: Vec<(u64, bool)>,
}

/// Pre-click activation for a `click` (record 129): find the
/// nearest activatable checkbox/radio on the propagation path —
/// the target itself, else (when the event bubbles) the nearest
/// activatable ancestor — toggle it, and snapshot the radio
/// group first. Runs before the dispatch walk, so handlers see
/// the toggled state. Disconnected controls activate too (the
/// WPT detached-click tests require it); `click()` on a disabled
/// control never reaches here (it returns early in `click()`),
/// while `dispatchEvent` activates even a disabled control
/// (legacy-canceled-activation behavior).
fn pre_click_activation(
    state: &Rc<RefCell<BindingState>>,
    path: &[u64],
    bubbles: bool,
) -> rquickjs::Result<Option<PreClickState>> {
    let candidates: Vec<u64> = if bubbles {
        path.iter().rev().copied().collect()
    } else {
        // A non-bubbling event never reaches the ancestors.
        path.last().copied().into_iter().collect()
    };
    let Some(host) = state.borrow().host.clone() else {
        return Ok(None);
    };
    for id in candidates {
        let Some(key) = state.borrow().wrapper_keys.get(&id).copied() else {
            continue;
        };
        let (is_input, ty) = {
            let host = host.borrow();
            let tag = host.tag_name(key);
            (
                tag.as_deref() == Some("input"),
                host.input_type(key).unwrap_or_else(|| "text".to_string()),
            )
        };
        if !is_input || !matches!(ty.as_str(), "checkbox" | "radio") {
            continue;
        }
        // First activatable wins; ancestors past it never run.
        let group_before = if ty == "radio" {
            radio_group_members(state, key)
                .into_iter()
                .map(|(k, id)| {
                    let checked = host.borrow().form_checked(k).unwrap_or(false);
                    (id, checked)
                })
                .collect()
        } else {
            vec![(id, host.borrow().form_checked(key).unwrap_or(false))]
        };
        {
            let mut host = host.borrow_mut();
            if ty == "radio" {
                for (k, _) in &group_before {
                    let _ = host.set_form_checked(
                        state.borrow().wrapper_keys.get(k).copied().unwrap_or(key),
                        false,
                    );
                }
                let _ = host.set_form_checked(key, true);
            } else {
                let checked = host.form_checked(key).unwrap_or(false);
                let _ = host.set_form_checked(key, !checked);
            }
        }
        return Ok(Some(PreClickState {
            target_id: id,
            group_before,
        }));
    }
    Ok(None)
}

/// The radio group of `key` (record 129): radios with the same
/// `name` in the same document tree and the same form owner,
/// as `(DomKey, registry id)` pairs. A disconnected control's
/// group is itself alone.
fn radio_group_members(state: &Rc<RefCell<BindingState>>, key: DomKey) -> Vec<(DomKey, u64)> {
    let Some(host) = state.borrow().host.clone() else {
        return Vec::new();
    };
    let name = host.borrow().get_attribute(key, "name").unwrap_or_default();
    let owner = host.borrow().form_owner(key);
    let mut members: Vec<(DomKey, u64)> = Vec::new();
    if let Some(doc) = host.borrow().document_node() {
        // DFS the document tree in document order.
        let mut stack = vec![doc];
        while let Some(cur) = stack.pop() {
            let children = host.borrow().children(cur);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
            if cur == doc {
                continue;
            }
            let (is_radio, same_name, same_owner) = {
                let host = host.borrow();
                let tag = host.tag_name(cur);
                let is_radio = tag.as_deref() == Some("input")
                    && host.input_type(cur).as_deref() == Some("radio");
                let same_name = host.get_attribute(cur, "name").unwrap_or_default() == name;
                let same_owner = host.form_owner(cur) == owner;
                (is_radio, same_name, same_owner)
            };
            if is_radio
                && same_name
                && same_owner
                && let Some(id) = state.borrow().wrapper_ids.get(&cur).copied()
            {
                members.push((cur, id));
            }
        }
    }
    if members.iter().any(|(k, _)| *k == key) {
        members
    } else {
        // Disconnected (or never wrapped): the group is itself.
        match state.borrow().wrapper_ids.get(&key).copied() {
            Some(id) => vec![(key, id)],
            None => Vec::new(),
        }
    }
}

/// Canceled activation steps (record 129): restore every group
/// member's pre-click checked state, by registry id. Runs even
/// when a handler morphed the type mid-dispatch — the snapshot
/// is keyed by id, not by the current type.
fn restore_pre_click(state: &Rc<RefCell<BindingState>>, pre: &PreClickState) {
    let Some(host) = state.borrow().host.clone() else {
        return;
    };
    let mut host = host.borrow_mut();
    for (id, checked) in &pre.group_before {
        if let Some(key) = state.borrow().wrapper_keys.get(id).copied() {
            let _ = host.set_form_checked(key, *checked);
        }
    }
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
fn standalone_target<'js>(ctx: &Ctx<'js>, id: u64) -> rquickjs::Result<Option<Object<'js>>> {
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
    composed: bool,
) -> Vec<u64> {
    if target == WINDOW_TARGET_ID {
        return vec![WINDOW_TARGET_ID];
    }
    if let Ok(Some(_)) = standalone_target(ctx, target) {
        return vec![target];
    }
    // Record 160: walk the flattened tree (assigned node -> slot
    // -> shadow ancestors -> shadow root -> host -> ...). A
    // non-composed event stops at the first shadow root it would
    // cross; a composed event continues to the document/window.
    let mut chain_keys: Vec<DomKey> = Vec::new();
    let mut reaches_document = false;
    let mut saw_shadow = false;
    if let Some(key) = state.borrow().wrapper_keys.get(&target).copied() {
        let host = state.borrow().host.clone();
        if let Some(host) = host {
            let mut cur = Some(key);
            let mut guard = 0;
            while let Some(node) = cur {
                guard += 1;
                if guard > 10_000 {
                    break;
                }
                if host.borrow().is_shadow_root(node) {
                    saw_shadow = true;
                }
                chain_keys.push(node);
                if host.borrow().node_type(node) == Some(9) {
                    reaches_document = true;
                    break;
                }
                if !composed && host.borrow().is_shadow_root(node) {
                    break;
                }
                cur = crate::bindings::dom::composed_parent(&host, node);
            }
        }
    }
    if chain_keys.is_empty() {
        return vec![WINDOW_TARGET_ID, target];
    }
    let mut chain: Vec<u64> = Vec::with_capacity(chain_keys.len());
    for key in chain_keys {
        let existing = state.borrow().wrapper_ids.get(&key).copied();
        let id = match existing {
            Some(id) => id,
            None => {
                let id = mint_wrapper_id(state);
                state.borrow_mut().wrapper_keys.insert(id, key);
                state.borrow_mut().wrapper_ids.insert(key, id);
                id
            }
        };
        chain.push(id);
    }
    chain.reverse();
    if reaches_document {
        let mut path = vec![WINDOW_TARGET_ID];
        path.extend(chain);
        path
    } else if saw_shadow {
        // Detached shadow tree (or a non-composed event stopped
        // at its root): no window above it.
        chain
    } else {
        // Plain detached element: keep the historical
        // window-first path.
        let mut path = vec![WINDOW_TARGET_ID];
        path.extend(chain);
        path
    }
}

/// Record 160: the `target` a listener on `current` sees for an
/// event dispatched to `target`: climb out of shadow trees until
/// the target's tree is the listener's tree. A window/document
/// listener sees the outermost host; a listener inside the same
/// shadow tree sees the real target.
fn retargeted_target(state: &Rc<RefCell<BindingState>>, target: u64, current: u64) -> u64 {
    let Some(target_key) = state.borrow().wrapper_keys.get(&target).copied() else {
        return target;
    };
    let Some(host) = state.borrow().host.clone() else {
        return target;
    };
    let tree_root = |mut key: DomKey| -> DomKey {
        let mut guard = 0;
        while let Some(parent) = host.borrow().parent(key) {
            guard += 1;
            if guard > 10_000 {
                break;
            }
            key = parent;
        }
        key
    };
    let current_root = if current == WINDOW_TARGET_ID {
        None
    } else {
        state
            .borrow()
            .wrapper_keys
            .get(&current)
            .copied()
            .map(tree_root)
    };
    let mut seen_key = target_key;
    loop {
        let root = tree_root(seen_key);
        if Some(root) == current_root {
            break;
        }
        match host.borrow().shadow_host(root) {
            Some(h) => seen_key = h,
            None => break,
        }
    }
    if seen_key == target_key {
        return target;
    }
    let existing = state.borrow().wrapper_ids.get(&seen_key).copied();
    match existing {
        Some(id) => id,
        None => {
            let id = mint_wrapper_id(state);
            state.borrow_mut().wrapper_keys.insert(id, seen_key);
            state.borrow_mut().wrapper_ids.insert(seen_key, id);
            id
        }
    }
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
/// phase). No microtask checkpoint runs between listeners (record
/// 129 — see the note at the end of the listener loop).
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
    let mut records: Vec<(Value, bool, bool, bool)> = Vec::new();
    for i in 0..len {
        let Ok(record) = arr.get::<Value>(i) else {
            continue;
        };
        if let Some(obj) = record.as_object() {
            let func: Value = obj.get("func").unwrap_or_else(|_| js(ctx, ()));
            let capture: bool = obj.get("capture").unwrap_or(false);
            let once: bool = obj.get("once").unwrap_or(false);
            let passive: bool = obj.get("passive").unwrap_or(false);
            if (func.is_function() || func.as_object().is_some())
                && (at_target || capture == capture_only)
            {
                records.push((func, capture, once, passive));
            }
        }
    }
    let mut ran_once: Vec<Value> = Vec::new();
    for (func_value, _capture, once, passive) in records {
        if event_obj
            .get::<_, bool>("__pluto_stop_immediate")
            .unwrap_or(false)
        {
            break;
        }
        // `preventDefault()` is a no-op while a passive listener
        // runs (DOM "in passive listener" flag): the flag lives
        // on the event so the JS `preventDefault` can read it,
        // and the previous value is restored afterwards so a
        // nested dispatch does not leak it.
        let prev_passive: bool = event_obj.get("__pluto_in_passive").unwrap_or(false);
        let _ = event_obj.set("__pluto_in_passive", passive);
        // A function listener runs with `this` = the
        // currentTarget. An object listener runs its CURRENT
        // `handleEvent` (looked up now, not at registration)
        // with `this` = the object itself — and a function that
        // merely HAS a `handleEvent` property still runs as a
        // function (the WPT `EventTarget-this-of-listener` file
        // asserts both). An object with no callable
        // `handleEvent` is skipped, not an error.
        let result: rquickjs::Result<Value> = if func_value.is_function() {
            match Function::from_js(ctx, func_value.clone()) {
                Ok(func) => {
                    let this: Value = event_obj.get("currentTarget")?;
                    func.call((This(this), Value::from(event_obj.clone())))
                }
                Err(_) => Ok(js(ctx, ())),
            }
        } else if let Some(obj) = func_value.as_object() {
            let handler: Value = obj.get("handleEvent").unwrap_or_else(|_| js(ctx, ()));
            match Function::from_js(ctx, handler) {
                Ok(func) => func.call((
                    This(Value::from(obj.clone())),
                    Value::from(event_obj.clone()),
                )),
                Err(_) => Ok(js(ctx, ())),
            }
        } else {
            Ok(js(ctx, ()))
        };
        if once {
            ran_once.push(func_value);
        }
        let _ = event_obj.set("__pluto_in_passive", prev_passive);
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
                // Record 180: keep the stack — a bare message
                // from a minified bundle is undebuggable.
                let msg = match caught
                    .as_object()
                    .and_then(|o| o.get::<_, String>("stack").ok())
                {
                    Some(stack) if !stack.is_empty() => {
                        format!("{msg}\n{stack}")
                    }
                    _ => msg,
                };
                state
                    .borrow_mut()
                    .errors
                    .push(format!("event listener threw: {msg}"));
            }
        }
        // No microtask checkpoint here (record 129): DOM "inner
        // invoke" performs none between listeners — microtasks run
        // after the dispatch completes, at the task's checkpoint.
        // Draining jobs after each listener was observably wrong:
        // a microtask queued by a click handler ran mid-dispatch
        // and saw the pre-click state before the canceled-activation
        // steps restored it (legacy-canceled-activation behavior).
        // The loop's `microtask_checkpoint` still drains jobs at
        // task boundaries.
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
/// Whether a native event of this type crosses shadow
/// boundaries (record 160). User-input and activation events are
/// composed; load/error/media and `slotchange` are not.
fn external_composed(ty: &str) -> bool {
    !matches!(
        ty,
        "load"
            | "error"
            | "abort"
            | "slotchange"
            | "canplay"
            | "canplaythrough"
            | "durationchange"
            | "emptied"
            | "ended"
            | "loadeddata"
            | "loadedmetadata"
            | "loadstart"
            | "pause"
            | "play"
            | "playing"
            | "progress"
            | "ratechange"
            | "seeked"
            | "seeking"
            | "stalled"
            | "suspend"
            | "timeupdate"
            | "volumechange"
            | "waiting"
    )
}

/// Dispatch a `slotchange` event to a `<slot>` (record 160):
/// bubbles, not cancelable, not composed.
pub fn dispatch_slotchange<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    target: DomKey,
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
    let event: Object = ctx.eval::<Object, _>(
        "new Event('slotchange', { bubbles: true, cancelable: false, composed: false })",
    )?;
    dispatch_to_target(ctx, state, id, &event, "slotchange")?;
    Ok(())
}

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
        "new Event({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: {} }})",
        external_composed(ty)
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
    let event: Object =
        ctx.eval::<Object, _>("new SecurityPolicyViolationEvent('securitypolicyviolation', {})")?;
    event.set("blockedURI", violation.blocked_url.clone())?;
    event.set("violatedDirective", violation.effective_directive.clone())?;
    event.set("effectiveDirective", violation.effective_directive.clone())?;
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
        "new Event({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: {} }})",
        external_composed(ty)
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
            "new KeyboardEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: true, key: {key:?}, code: {code:?} }})"
        ))?,
        TypedEventKind::Mouse {
            client_x,
            client_y,
            button,
        } => ctx.eval::<Object, _>(format!(
            "new MouseEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: true, clientX: {client_x}, clientY: {client_y}, button: {button} }})"
        ))?,
        TypedEventKind::Input { data } => {
            let data_js = match data {
                Some(d) => format!("{d:?}"),
                None => "null".to_string(),
            };
            ctx.eval::<Object, _>(format!(
                "new InputEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: false, composed: true, data: {data_js} }})"
            ))?
        }
    };
    dispatch_to_target(ctx, state, id, &event, ty)
}

/// Dispatch a `storage` event to the window (Stage 13 Rec 10d):
/// a real `StorageEvent` (round R4) with `key` / `oldValue` /
/// `newValue` / `url` / `storageArea` (the cross-tab store is
/// `localStorage`; session storage never crosses tabs).
/// `storage` does not bubble and is not cancelable.
pub fn dispatch_storage_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: Option<&str>,
    old_value: Option<&str>,
    new_value: Option<&str>,
    url: &str,
) -> rquickjs::Result<()> {
    // R17: StorageEvent fields are readonly accessors;
    // pass them through the init dict, never assign.
    // `Option<&str>` converts to a JS string or `null`.
    let init = Object::new(ctx.clone())?;
    init.set("bubbles", false)?;
    init.set("cancelable", false)?;
    init.set("key", key)?;
    init.set("oldValue", old_value)?;
    init.set("newValue", new_value)?;
    init.set("url", url)?;
    let storage_area: Value = ctx.globals().get("localStorage")?;
    init.set("storageArea", storage_area)?;
    let ctor: Function = ctx.globals().get("StorageEvent")?;
    let event = construct_event(ctx, ctor, "storage", init)?;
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
/// The `on*` handler names of `GlobalEventHandlers` (record 129):
/// installed on the Element and Document prototypes so assigning
/// e.g. `el.onclick = fn` registers a listener under the same
/// `"<target-id>:<type>"` key `addEventListener` uses.
pub const GLOBAL_EVENT_HANDLER_NAMES: &[&str] = &[
    "abort",
    "auxclick",
    "beforeinput",
    "blur",
    "cancel",
    "canplay",
    "canplaythrough",
    "change",
    "click",
    "close",
    "contextmenu",
    "cuechange",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "durationchange",
    "emptied",
    "ended",
    "error",
    "focus",
    "focusin",
    "focusout",
    "formdata",
    "input",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "load",
    "loadeddata",
    "loadedmetadata",
    "loadstart",
    "message",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "mousewheel",
    "pause",
    "play",
    "playing",
    "progress",
    "ratechange",
    "reset",
    "resize",
    "scroll",
    "seeked",
    "seeking",
    "select",
    "slotchange",
    "stalled",
    "submit",
    "suspend",
    "timeupdate",
    "toggle",
    "volumechange",
    "waiting",
    "wheel",
];

/// An `on*` handler property on a shared prototype (record 129):
/// like [`install_event_handler_property`], but the target id is
/// resolved from `this` at call time — the prototype is shared
/// across elements, so no single id can be captured. Assigning a
/// function registers it as a listener (replacing the previous
/// handler); assigning anything else removes it. A `this` with no
/// live target (the prototype itself) is a no-op.
pub fn install_element_event_handler_property<'js>(
    _ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    obj: &Object<'js>,
    name: &str,
) -> Result<(), String> {
    use rquickjs::object::Accessor;
    let prop = format!("on{name}");
    let b = Rc::clone(bindings);
    let name_get = name.to_string();
    let get = move |ctx: Ctx<'js>, This(this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
        let Ok(id) = target_id_of_this(&ctx, &b, &this) else {
            return Ok(js_null(&ctx));
        };
        let map = registry_map(&ctx, "onhandlers")?;
        let value = map_get_str(&ctx, &map, &format!("{id}:{name_get}"))?;
        if value.is_undefined() {
            Ok(js_null(&ctx))
        } else {
            Ok(value)
        }
    };
    let b = Rc::clone(bindings);
    let name_set = name.to_string();
    let set = move |ctx: Ctx<'js>,
                    This(this): This<Value<'js>>,
                    value: Value<'js>|
          -> rquickjs::Result<()> {
        let Ok(id) = target_id_of_this(&ctx, &b, &this) else {
            return Ok(());
        };
        let handlers = registry_map(&ctx, "onhandlers")?;
        let key = format!("{id}:{name_set}");
        let old = map_get_str(&ctx, &handlers, &key)?;
        if old.is_function() {
            remove_listener_record(&ctx, id, &name_set, &old)?;
        }
        if value.is_function() {
            add_listener_record(&ctx, id, &name_set, value.clone())?;
            map_set_str(&ctx, &handlers, &key, value)?;
        } else {
            map_delete_str(&ctx, &handlers, &key);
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
    let set = move |ctx: Ctx<'js>,
                    This(_this): This<Value<'js>>,
                    value: Value<'js>|
          -> rquickjs::Result<()> {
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
/// Dispatch a plain `Event` of `event_type` on the window
/// (resize / scroll shell driving; production wiring
/// 2026-12-16 — the renderer updated the viewport but never
/// fired the event, on either engine).
pub fn dispatch_window_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    event_type: &str,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval(format!(
        "new Event({event_type:?}, {{ bubbles: false, cancelable: false }})"
    ))?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, event_type)?;
    Ok(())
}

pub fn dispatch_window_load_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<()> {
    let event: Object = ctx.eval("new Event('load', { bubbles: false, cancelable: false })")?;
    dispatch_to_target(ctx, state, WINDOW_TARGET_ID, &event, "load")?;
    Ok(())
}

/// Reflect.construct an event constructor with an init
/// dict (R17 event fields are readonly accessors).
fn construct_event<'js>(
    ctx: &Ctx<'js>,
    ctor: Function<'js>,
    event_type: &str,
    init: Object<'js>,
) -> rquickjs::Result<Object<'js>> {
    let reflect: Object = ctx.globals().get("Reflect")?;
    let construct: Function = reflect.get("construct")?;
    let args = Array::new(ctx.clone())?;
    args.set(0, event_type)?;
    args.set(1, init)?;
    construct.call((ctor, args))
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
    // R17: PopStateEvent.state is a readonly accessor;
    // pass it through the init dict, never assign.
    let init = Object::new(ctx.clone())?;
    init.set("state", state_value)?;
    let ctor: Function = ctx.globals().get("PopStateEvent")?;
    let event = construct_event(ctx, ctor, "popstate", init)?;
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
    // R17: HashChangeEvent fields are readonly
    // accessors; pass them through the init dict.
    let init = Object::new(ctx.clone())?;
    init.set("oldURL", old_url)?;
    init.set("newURL", new_url)?;
    let ctor: Function = ctx.globals().get("HashChangeEvent")?;
    let event = construct_event(ctx, ctor, "hashchange", init)?;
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
    Keyboard { key: String, code: String },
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
            "new KeyboardEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: true, key: {key:?}, code: {code:?} }})"
        ))?,
        TypedEventKind::Mouse {
            client_x,
            client_y,
            button,
        } => ctx.eval::<Object, _>(format!(
            "new MouseEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: true, composed: true, clientX: {client_x}, clientY: {client_y}, button: {button} }})"
        ))?,
        TypedEventKind::Input { data } => {
            let data_js = match data {
                Some(d) => format!("{d:?}"),
                None => "null".to_string(),
            };
            ctx.eval::<Object, _>(format!(
                "new InputEvent({ty:?}, {{ bubbles: {bubbles}, cancelable: false, composed: true, data: {data_js} }})"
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

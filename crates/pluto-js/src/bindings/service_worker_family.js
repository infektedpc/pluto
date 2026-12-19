// ServiceWorker + Cache Storage family (round R10,
// Erin 2026-12-18 "continue to do rounds and rounds of
// js api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — ServiceWorker 54, Cache 55).
//
// ONE implementation, run verbatim in both engines (the
// xml/dom_core/css_obs/worker_canvas/wintertc/wasm/
// webaudio/selection/animation precedent): QuickJS
// installs it after animation_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// part 22 (build.rs). The tok worker overlay re-invokes
// __plutoSwFamilyApplyWorker(kind) after turning the
// page realm into a worker/SW realm; the QuickJS SW
// realm re-invokes __plutoSwFamilyApplySw() once the
// native SW globals exist (api178 runs before them
// there), and the QuickJS dedicated-worker realm
// re-invokes applyWorker after caches/fetch install.
//
// What already existed (record 166, both engines): a
// real SwManager in Rust (registrations, lifecycle,
// fetch interception, clients, profile persistence)
// with plain-object JS faces — navigator.serviceWorker
// was an Object-proto literal in both engines,
// registration/worker/cache instances carried own
// properties and no interface prototype, Cache's ctor
// took a name (spec: illegal), CacheStorage/Cache tags
// were missing in QuickJS, clients/registration in the
// SW realm were literals, ExtendableEvent/FetchEvent
// existed only in the SW realm with alias
// Install/Activate in QuickJS and none in tok, and
// dedicated workers had caches only in tok. This
// family is the spec shape over that manager,
// identical in both engines:
//
// * ServiceWorkerContainer / ServiceWorkerRegistration
//   / ServiceWorker (illegal ctors, EventTarget chain,
//   navigator.serviceWorker getter on
//   Navigator.prototype), Cache / CacheStorage
//   (illegal ctors), Clients / Client / WindowClient,
//   NavigationPreloadManager / PushManager /
//   PushSubscription / SyncManager /
//   PeriodicSyncManager, ExtendableEvent / FetchEvent /
//   InstallEvent / ActivateEvent /
//   ExtendableMessageEvent (legal ctors, subclassable),
//   ServiceWorkerGlobalScope / WorkerGlobalScope /
//   DedicatedWorkerGlobalScope chain in worker realms.
// * Native objects are adopted (identity preserved):
//   own properties move into family slots, prototypes
//   become the interface prototypes, methods/getters
//   live on the prototypes with WebIDL descriptors,
//   brand checks on every member. Listener registries
//   are family-side; one native listener per type
//   forwards manager events (controllerchange, message,
//   statechange, updatefound, install/activate/fetch)
//   into the family dispatch with isTrusted, target/
//   currentTarget/eventPhase and handler ordering.
// * Behaviour validation is WebIDL-shaped and identical
//   (required args, enum/dictionary conversion, brand
//   errors throw synchronously; operational failures
//   reject). Origin/scope/CSP decisions stay in Rust
//   (register cross-origin/scope widening, cache origin
//   keying, Vary matching over stored request headers
//   in the backend) — page JS cannot widen them here.
//
// Honest partials (named, not faked): navigation
// preload is not implemented (getState reports
// disabled, enable/disable/setHeaderValue reject
// NotSupportedError, FetchEvent.preloadResponse
// resolves undefined); push/sync/periodic-sync have no
// backend (subscribe/register reject
// NotSupportedError, permissionState "denied",
// getSubscription null, getTags []); notifications
// have no backend (showNotification rejects
// NotSupportedError, getNotifications []);
// clients.openWindow / WindowClient.focus/navigate
// reject NotSupportedError; module service workers
// reject (classic only); updateViaCache is validated
// but the host always behaves as "imports";
// registration.update() from inside the worker
// resolves with the registration itself; the SW
// realm's registration.installing/waiting read null
// and active reads activated (the realm is not told
// its lifecycle phase); WindowClient.focused reads
// false (the manager does not track focus);
// ExtendableMessageEvent.waitUntil and FetchEvent
// waitUntil collect promises but do not extend the
// host lifetime (install/activate waitUntil is real);
// message ports are not transferred (event.ports is
// []); Cache.addAll is not atomic against quota
// failure mid-batch; secure-context gating is not
// enforced anywhere in Pluto yet (registration and
// caches work on plain http, matching the existing
// record-166 posture) while isSecureContext reports
// the truth for the current location; getRegistrations
// order is scope-sorted (registration order is not
// tracked). Dedicated-worker Headers/Request/Response
// (absent in QuickJS workers, deleted in tok workers
// by the R5 shape) are restored by this family so
// Cache works there; QuickJS worker fetch responses
// are converted, keeping only content-type of the
// response headers (the native worker Response has no
// header enumeration).
(function () {
  "use strict";
  var G = globalThis;

  // ---------- helpers (animation/selection pattern) --
  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: false
    });
  }
  function defDataGlobal(name, value) {
    // Global-scope attributes (caches, registration,
    // clients, skipWaiting, isSecureContext): spec
    // getter-only, but tok-js reports typeof on an
    // accessor as "function", so these stay data
    // properties (the IndexedDB precedent).
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: true
    });
  }
  function setTag(proto, name) {
    try {
      Object.defineProperty(proto, Symbol.toStringTag, {
        value: name, configurable: true
      });
    } catch (e) { /* frozen proto */ }
  }
  function finishCtor(ctor, name, length, proto) {
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: length });
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: true, enumerable: false,
        configurable: false
      });
    } catch (e) {
      try { ctor.prototype = proto; } catch (e2) {}
    }
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    setTag(proto, name);
    return ctor;
  }
  function illegalCtor(name, proto) {
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    return finishCtor(ctor, name, 0, proto);
  }
  function defGetter(proto, prop, get) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + prop });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, prop, {
      get: get, enumerable: true, configurable: true
    });
  }
  function defAccessor(proto, prop, get, set) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + prop });
    } catch (e) { /* ignore */ }
    try {
      Object.defineProperty(set, "name",
        { value: "set " + prop });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, prop, {
      get: get, set: set, enumerable: true,
      configurable: true
    });
  }
  function defMethod(proto, prop, fn, length) {
    if (length !== undefined) {
      try {
        Object.defineProperty(fn, "length",
          { value: length });
      } catch (e) { /* ignore */ }
    }
    try {
      Object.defineProperty(fn, "name", { value: prop });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, prop, {
      value: fn, writable: true, enumerable: true,
      configurable: true
    });
    return fn;
  }
  function domError(name, message) {
    var e;
    try {
      e = new G.DOMException(message, name);
    } catch (err) {
      e = new Error(message);
      e.name = name;
    }
    return e;
  }
  function domString(value) {
    if (typeof value === "symbol") {
      throw new TypeError(
        "Cannot convert a Symbol value to a string");
    }
    return String(value);
  }
  function requireArgs(args, count, iface, member) {
    if (args.length < count) {
      throw new TypeError("Failed to execute '" + member +
        "' on '" + iface + "': " + count +
        " argument" + (count === 1 ? "" : "s") +
        " required, but only " + args.length + " present.");
    }
  }
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
  }
  function dictOf(value, iface, member) {
    if (value === undefined || value === null) return {};
    if (typeof value !== "object" &&
        typeof value !== "function") {
      throw new TypeError("Failed to execute '" + member +
        "' on '" + iface +
        "': The provided value is not of type 'Object'.");
    }
    return value;
  }
  function enumOf(value, allowed, iface, member, prop) {
    var text = domString(value);
    if (allowed.indexOf(text) < 0) {
      throw new TypeError("Failed to execute '" + member +
        "' on '" + iface + "': The provided value '" +
        text + "' is not a valid enum value of type " +
        prop + ".");
    }
    return text;
  }
  function protoIncludes(proto, obj) {
    var cur = obj && typeof obj === "object"
      ? Object.getPrototypeOf(obj) : null;
    var guard = 0;
    while (cur && guard++ < 100) {
      if (cur === proto) return true;
      cur = Object.getPrototypeOf(cur);
    }
    return false;
  }
  function ownValue(obj, prop) {
    var desc = Object.getOwnPropertyDescriptor(obj, prop);
    if (!desc) return { present: false, value: undefined };
    if ("value" in desc) {
      return { present: true, value: desc.value };
    }
    return { present: true, value: obj[prop] };
  }
  function stripOwn(obj, names) {
    names.forEach(function (name) {
      try { delete obj[name]; } catch (e) { /* locked */ }
    });
  }
  // Native internals the host shims still read/write
  // after adoption (_listeners, _controller, _name):
  // keep them, hidden from enumeration.
  function hideOwn(obj, names) {
    names.forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(obj,
        name);
      if (!desc) return;
      try {
        Object.defineProperty(obj, name, {
          value: "value" in desc ? desc.value : obj[name],
          writable: true, configurable: true,
          enumerable: false
        });
      } catch (e) { /* locked */ }
    });
  }
  function setProto(obj, proto) {
    try { Object.setPrototypeOf(obj, proto); }
    catch (e) { /* locked */ }
  }
  function chainCtor(ctor, base) {
    if (base && typeof base === "function") {
      try { Object.setPrototypeOf(ctor, base); }
      catch (e) { /* locked */ }
    }
  }
  function rejectWith(name, message) {
    return Promise.reject(domError(name, message));
  }
  // postMessage transfer argument: an Array (legacy) or
  // { transfer: [...] } options.
  function transferOf(value) {
    if (value === undefined || value === null) {
      return undefined;
    }
    if (Array.isArray(value)) return value;
    if (typeof value === "object") {
      var transfer = value.transfer;
      if (transfer === undefined || transfer === null) {
        return undefined;
      }
      return Array.from(transfer);
    }
    throw new TypeError(
      "postMessage: transfer argument is not an object");
  }

  var EventTargetProto = G.EventTarget &&
    G.EventTarget.prototype
    ? G.EventTarget.prototype : Object.prototype;
  var EventProto = G.Event && G.Event.prototype
    ? G.Event.prototype : Object.prototype;
  var MessageEventProto = G.MessageEvent &&
    G.MessageEvent.prototype
    ? G.MessageEvent.prototype : EventProto;

  // Captured fetch classes (tok page phase: the real
  // prelude classes, deleted again in worker realms by
  // the R5 shape; QuickJS page: the Rust bindings).
  var capturedHeaders = typeof G.Headers === "function"
    ? G.Headers : null;
  var capturedRequest = typeof G.Request === "function"
    ? G.Request : null;
  var capturedResponse = typeof G.Response === "function"
    ? G.Response : null;

  // ---------- slots + listener registry -------------
  var slots = new WeakMap();
  function slotOf(obj, kind, iface, member) {
    var slot = obj && (typeof obj === "object" ||
      typeof obj === "function") ? slots.get(obj) : null;
    if (!slot || (kind && slot.kind !== kind)) {
      throw brandError(iface, member);
    }
    return slot;
  }
  function newSlot(obj, kind) {
    var slot = {
      kind: kind, native: {}, listeners: {},
      nativeTypes: {}, nativeAdd: null
    };
    slots.set(obj, slot);
    return slot;
  }
  function listenerEntries(slot, type) {
    var list = slot.listeners[type];
    if (!list) list = slot.listeners[type] = [];
    return list;
  }
  function ensureNativeListener(obj, slot, type) {
    if (!slot.nativeAdd || slot.nativeTypes[type]) return;
    slot.nativeTypes[type] = true;
    try {
      slot.nativeAdd.call(obj, type, function (event) {
        forwardEvent(obj, slot, type, event);
      });
    } catch (e) { /* native registry refused */ }
  }
  function parseListenerOptions(options) {
    if (typeof options === "boolean") {
      return { capture: options, once: false,
               passive: false, signal: null };
    }
    var dict = dictOf(options, "EventTarget",
      "addEventListener");
    return {
      capture: !!dict.capture,
      once: !!dict.once,
      passive: !!dict.passive,
      signal: dict.signal || null
    };
  }
  function addListener(obj, slot, type, callback, options) {
    type = domString(type);
    if (callback === null || callback === undefined) {
      return;
    }
    if (typeof callback !== "function" &&
        typeof callback !== "object") {
      throw new TypeError("Failed to execute " +
        "'addEventListener' on 'EventTarget': The " +
        "callback provided as parameter 2 is not an " +
        "object.");
    }
    var opts = parseListenerOptions(options);
    if (opts.signal && opts.signal.aborted) return;
    var list = listenerEntries(slot, type);
    for (var i = 0; i < list.length; i++) {
      if (!list[i].handler && list[i].fn === callback &&
          list[i].capture === opts.capture) {
        return;
      }
    }
    var entry = { fn: callback, capture: opts.capture,
                  once: opts.once, passive: opts.passive,
                  handler: false };
    list.push(entry);
    if (opts.signal &&
        typeof opts.signal.addEventListener === "function") {
      opts.signal.addEventListener("abort", function () {
        removeListenerEntry(slot, type, entry);
      }, { once: true });
    }
    ensureNativeListener(obj, slot, type);
  }
  function removeListenerEntry(slot, type, entry) {
    var list = slot.listeners[type] || [];
    var index = list.indexOf(entry);
    if (index >= 0) list.splice(index, 1);
  }
  function removeListener(obj, slot, type, callback,
                          options) {
    type = domString(type);
    if (callback === null || callback === undefined) {
      return;
    }
    var capture = typeof options === "boolean"
      ? options
      : !!(options && typeof options === "object" &&
           options.capture);
    var list = slot.listeners[type] || [];
    for (var i = 0; i < list.length; i++) {
      if (!list[i].handler && list[i].fn === callback &&
          list[i].capture === capture) {
        list.splice(i, 1);
        return;
      }
    }
  }
  function getHandler(slot, type) {
    var list = slot.listeners[type] || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].handler) return list[i].fn;
    }
    return null;
  }
  function setHandler(obj, slot, type, fn) {
    var list = listenerEntries(slot, type);
    for (var i = 0; i < list.length; i++) {
      if (list[i].handler) {
        if (typeof fn === "function") {
          list[i].fn = fn;
        } else {
          list.splice(i, 1);
        }
        return;
      }
    }
    if (typeof fn === "function") {
      list.push({ fn: fn, capture: false, once: false,
                  passive: false, handler: true });
      ensureNativeListener(obj, slot, type);
    }
  }
  function defHandler(proto, iface, type) {
    defAccessor(proto, "on" + type,
      function () {
        return getHandler(slotOf(this, null, iface,
          "on" + type), type);
      },
      function (fn) {
        setHandler(this, slotOf(this, null, iface,
          "on" + type), type, fn);
      });
  }
  function defEventTargetMethods(proto, iface) {
    defMethod(proto, "addEventListener",
      function (type, callback, options) {
        requireArgs(arguments, 2, iface,
          "addEventListener");
        addListener(this, slotOf(this, null, iface,
          "addEventListener"), type, callback, options);
      }, 2);
    defMethod(proto, "removeEventListener",
      function (type, callback, options) {
        requireArgs(arguments, 2, iface,
          "removeEventListener");
        removeListener(this, slotOf(this, null, iface,
          "removeEventListener"), type, callback,
          options);
      }, 2);
    defMethod(proto, "dispatchEvent", function (event) {
      requireArgs(arguments, 1, iface, "dispatchEvent");
      var slot = slotOf(this, null, iface,
        "dispatchEvent");
      if (!event || typeof event.type !== "string") {
        throw new TypeError("Failed to execute " +
          "'dispatchEvent' on '" + iface +
          "': parameter 1 is not of type 'Event'.");
      }
      adoptDispatchedEvent(this, slot, event.type, event,
        false);
      var eslot = eventSlots.get(event);
      if (eslot) eslot.active = true;
      try {
        dispatchToListeners(this, slot, event);
      } finally {
        if (eslot && !eslot.nativeWaitUntil) {
          eslot.active = false;
        }
      }
      return !event.defaultPrevented;
    }, 1);
  }
  var dispatchedEvents = new WeakSet();
  function dispatchToListeners(obj, slot, event) {
    var type = event.type;
    var list = (slot.listeners[type] || []).slice();
    var stopImmediate = false;
    var originalStopImmediate =
      event.stopImmediatePropagation;
    var originalStop = event.stopPropagation;
    try {
      Object.defineProperty(event,
        "stopImmediatePropagation", {
          value: function () {
            stopImmediate = true;
            if (originalStopImmediate) {
              originalStopImmediate.call(event);
            }
          },
          writable: true, configurable: true
        });
    } catch (e) { /* locked event */ }
    try {
      Object.defineProperty(event, "target", {
        value: obj, writable: true, configurable: true,
        enumerable: true
      });
      Object.defineProperty(event, "currentTarget", {
        value: obj, writable: true, configurable: true,
        enumerable: true
      });
      Object.defineProperty(event, "eventPhase", {
        value: 2, writable: true, configurable: true,
        enumerable: true
      });
    } catch (e) { /* locked event */ }
    var firstError = null;
    for (var i = 0; i < list.length; i++) {
      if (stopImmediate) break;
      var entry = list[i];
      if (entry.once) {
        removeListenerEntry(slot, type, entry);
      }
      try {
        if (typeof entry.fn === "function") {
          entry.fn.call(obj, event);
        } else if (entry.fn &&
            typeof entry.fn.handleEvent === "function") {
          entry.fn.handleEvent(event);
        }
      } catch (err) {
        if (!firstError) firstError = err;
      }
    }
    try {
      Object.defineProperty(event, "currentTarget", {
        value: null, writable: true, configurable: true,
        enumerable: true
      });
      Object.defineProperty(event, "eventPhase", {
        value: 0, writable: true, configurable: true,
        enumerable: true
      });
    } catch (e) { /* locked event */ }
    void originalStop;
    if (firstError) throw firstError;
  }
  function forwardEvent(obj, slot, type, event) {
    if (!event || typeof event.type !== "string") return;
    if (dispatchedEvents.has(event)) return;
    dispatchedEvents.add(event);
    try {
      Object.defineProperty(event, "isTrusted", {
        value: true, configurable: true, enumerable: true
      });
    } catch (e) { /* locked event */ }
    adoptDispatchedEvent(obj, slot, type, event, true);
    dispatchToListeners(obj, slot, event);
  }

  // ---------- interface prototypes + constructors ---
  var ContainerProto = Object.create(EventTargetProto);
  var RegistrationProto = Object.create(EventTargetProto);
  var WorkerProto = Object.create(EventTargetProto);
  var CacheProto = Object.create(Object.prototype);
  var CacheStorageProto = Object.create(Object.prototype);
  var ClientsProto = Object.create(Object.prototype);
  var ClientProto = Object.create(Object.prototype);
  var WindowClientProto = Object.create(ClientProto);
  var NavigationPreloadProto =
    Object.create(Object.prototype);
  var PushManagerProto = Object.create(Object.prototype);
  var PushSubscriptionProto =
    Object.create(Object.prototype);
  var SyncManagerProto = Object.create(Object.prototype);
  var PeriodicSyncManagerProto =
    Object.create(Object.prototype);
  var ExtendableEventProto = Object.create(EventProto);
  var FetchEventProto = Object.create(ExtendableEventProto);
  var InstallEventProto =
    Object.create(ExtendableEventProto);
  var ActivateEventProto =
    Object.create(ExtendableEventProto);
  var ExtendableMessageEventProto =
    Object.create(MessageEventProto);

  var ContainerCtor = illegalCtor(
    "ServiceWorkerContainer", ContainerProto);
  var RegistrationCtor = illegalCtor(
    "ServiceWorkerRegistration", RegistrationProto);
  var WorkerCtor = illegalCtor("ServiceWorker", WorkerProto);
  var CacheCtor = illegalCtor("Cache", CacheProto);
  var CacheStorageCtor = illegalCtor(
    "CacheStorage", CacheStorageProto);
  var ClientsCtor = illegalCtor("Clients", ClientsProto);
  var ClientCtor = illegalCtor("Client", ClientProto);
  var WindowClientCtor = illegalCtor(
    "WindowClient", WindowClientProto);
  var NavigationPreloadCtor = illegalCtor(
    "NavigationPreloadManager", NavigationPreloadProto);
  var PushManagerCtor = illegalCtor(
    "PushManager", PushManagerProto);
  var PushSubscriptionCtor = illegalCtor(
    "PushSubscription", PushSubscriptionProto);
  var SyncManagerCtor = illegalCtor(
    "SyncManager", SyncManagerProto);
  var PeriodicSyncManagerCtor = illegalCtor(
    "PeriodicSyncManager", PeriodicSyncManagerProto);
  chainCtor(ContainerCtor, G.EventTarget);
  chainCtor(RegistrationCtor, G.EventTarget);
  chainCtor(WorkerCtor, G.EventTarget);
  chainCtor(WindowClientCtor, ClientCtor);

  // ---------- ExtendableEvent family ----------------
  var eventSlots = new WeakMap();
  function eventSlotOf(obj, iface, member) {
    var slot = obj && typeof obj === "object"
      ? eventSlots.get(obj) : null;
    if (!slot) throw brandError(iface, member);
    return slot;
  }
  function copyEventFields(from, to) {
    ["type", "bubbles", "cancelable", "composed",
     "isTrusted", "eventPhase", "defaultPrevented",
     "timeStamp", "data", "origin", "lastEventId",
     "source", "ports"].forEach(function (field) {
      try {
        if (from[field] !== undefined) to[field] = from[field];
      } catch (e) { /* read-only field */ }
    });
  }
  function makeEventCtor(name, proto, baseCtor, fillSlot) {
    var ctor = function (type, init) {
      if (!this || typeof this !== "object" ||
          !(this instanceof ctor)) {
        throw new TypeError("Failed to construct '" +
          name + "': Please use the 'new' operator, " +
          "this DOM object constructor cannot be " +
          "called as a function.");
      }
      requireArgs(arguments, 1, name, name);
      var dict = dictOf(init, name, name);
      var slot = {
        kind: name, active: false, waits: [],
        nativeWaitUntil: null, nativeRespondWith: null,
        responded: false,
        request: null, clientId: "",
        resultingClientId: "",
        preloadResponse: Promise.resolve(undefined),
        handled: Promise.resolve(undefined),
        data: null, origin: "", lastEventId: "",
        source: null, ports: []
      };
      fillSlot(slot, dict);
      var ev;
      if (name === "ExtendableMessageEvent" &&
          typeof G.MessageEvent === "function") {
        ev = new G.MessageEvent(domString(type), dict);
      } else {
        ev = new G.Event(domString(type), dict);
      }
      setProto(ev, Object.getPrototypeOf(this));
      eventSlots.set(ev, slot);
      if (this !== ev) {
        // tok-js derived constructors ignore the
        // return-override event; initialise `this` too
        // (animation/selection precedent).
        eventSlots.set(this, slot);
        copyEventFields(ev, this);
      }
      return ev;
    };
    finishCtor(ctor, name, 1, proto);
    chainCtor(ctor, baseCtor);
    return ctor;
  }
  var ExtendableEventCtor = makeEventCtor(
    "ExtendableEvent", ExtendableEventProto, G.Event,
    function () {});
  var InstallEventCtor = makeEventCtor(
    "InstallEvent", InstallEventProto,
    ExtendableEventCtor, function () {});
  var ActivateEventCtor = makeEventCtor(
    "ActivateEvent", ActivateEventProto,
    ExtendableEventCtor, function () {});
  var FetchEventCtor = makeEventCtor(
    "FetchEvent", FetchEventProto, ExtendableEventCtor,
    function (slot, dict) {
      if (dict.request === undefined ||
          dict.request === null ||
          typeof dict.request !== "object" ||
          typeof dict.request.url !== "string") {
        throw new TypeError("Failed to construct " +
          "'FetchEvent': The provided value is not of " +
          "type 'Request'.");
      }
      slot.request = dict.request;
      slot.clientId = dict.clientId === undefined
        ? "" : domString(dict.clientId);
      slot.resultingClientId =
        dict.resultingClientId === undefined
          ? "" : domString(dict.resultingClientId);
    });
  var ExtendableMessageEventCtor = makeEventCtor(
    "ExtendableMessageEvent", ExtendableMessageEventProto,
    G.MessageEvent, function (slot, dict) {
      slot.data = dict.data === undefined ? null : dict.data;
      slot.origin = dict.origin === undefined
        ? "" : domString(dict.origin);
      slot.lastEventId = dict.lastEventId === undefined
        ? "" : domString(dict.lastEventId);
      slot.source = dict.source === undefined
        ? null : dict.source;
      slot.ports = dict.ports === undefined
        ? [] : Array.from(dict.ports);
    });
  function waitUntilImpl(iface) {
    return function (promise) {
      requireArgs(arguments, 1, iface, "waitUntil");
      var slot = eventSlotOf(this, iface, "waitUntil");
      if (!slot.active) {
        throw domError("InvalidStateError",
          "waitUntil: event is not active");
      }
      if (slot.nativeWaitUntil) {
        slot.nativeWaitUntil(promise);
      } else {
        var tracked = Promise.resolve(promise);
        tracked.catch(function () {});
        slot.waits.push(tracked);
      }
      return undefined;
    };
  }
  defMethod(ExtendableEventProto, "waitUntil",
    waitUntilImpl("ExtendableEvent"), 1);
  defMethod(ExtendableMessageEventProto, "waitUntil",
    waitUntilImpl("ExtendableMessageEvent"), 1);
  defMethod(FetchEventProto, "respondWith",
    function (response) {
      requireArgs(arguments, 1, "FetchEvent",
        "respondWith");
      var slot = eventSlotOf(this, "FetchEvent",
        "respondWith");
      if (!slot.active || !slot.nativeRespondWith) {
        throw domError("InvalidStateError",
          "respondWith: event is not active");
      }
      if (slot.responded) {
        throw domError("InvalidStateError",
          "respondWith: already called");
      }
      slot.responded = true;
      slot.nativeRespondWith(response);
      return undefined;
    }, 1);
  ["request", "clientId", "resultingClientId",
   "preloadResponse", "handled"].forEach(function (prop) {
    defGetter(FetchEventProto, prop, function () {
      return eventSlotOf(this, "FetchEvent", prop)[prop];
    });
  });
  ["data", "origin", "lastEventId", "source", "ports"]
    .forEach(function (prop) {
      defGetter(ExtendableMessageEventProto, prop,
        function () {
          return eventSlotOf(this,
            "ExtendableMessageEvent", prop)[prop];
        });
    });

  // Adopt a host-dispatched event: interface prototype,
  // slot fields captured from the native own properties,
  // native waitUntil/respondWith preserved for the host
  // slot machinery.
  function adoptDispatchedEvent(obj, slot, type, event,
                                native) {
    if (slot.kind === "container" && type === "message") {
      var source = null;
      try { source = event.source; } catch (e) {}
      if (source && typeof source === "object") {
        adoptWorker(source);
      }
      var portsValue = null;
      try { portsValue = event.ports; } catch (e) {}
      if (!Array.isArray(portsValue)) {
        try {
          Object.defineProperty(event, "ports", {
            value: [], writable: true,
            configurable: true, enumerable: true
          });
        } catch (e) { /* locked */ }
      }
      return;
    }
    if (slot.kind !== "swglobal" || !native) return;
    var proto = null;
    if (type === "install") proto = InstallEventProto;
    else if (type === "activate") {
      proto = ActivateEventProto;
    } else if (type === "fetch") proto = FetchEventProto;
    else if (type === "message") {
      proto = ExtendableMessageEventProto;
    }
    if (!proto) return;
    var existing = eventSlots.get(event);
    if (existing && existing.nativeWaitUntil) return;
    var eslot = existing || {
      kind: type, waits: [], responded: false,
      preloadResponse: Promise.resolve(undefined),
      handled: Promise.resolve(undefined), ports: []
    };
    eslot.active = true;
    var nativeWait = event.waitUntil;
    if (typeof nativeWait === "function" &&
        !protoIncludes(ExtendableEventProto, event)) {
      eslot.nativeWaitUntil = function (promise) {
        return nativeWait.call(event, promise);
      };
    } else if (typeof nativeWait === "function" &&
        ownValue(event, "waitUntil").present) {
      eslot.nativeWaitUntil = function (promise) {
        return nativeWait.call(event, promise);
      };
    }
    if (type === "fetch") {
      var nativeRespond = event.respondWith;
      if (typeof nativeRespond === "function") {
        eslot.nativeRespondWith = function (response) {
          return nativeRespond.call(event, response);
        };
      }
      eslot.request = event.request || null;
      eslot.clientId = event.clientId || "";
      var resulting = event.resultingClientId || "";
      eslot.resultingClientId = eslot.request &&
        eslot.request.mode === "navigate" ? resulting : "";
      if (event.preloadResponse &&
          typeof event.preloadResponse.then ===
            "function") {
        eslot.preloadResponse = event.preloadResponse;
      }
      if (event.handled &&
          typeof event.handled.then === "function") {
        eslot.handled = event.handled;
      }
      stripOwn(event, ["waitUntil", "respondWith",
        "request", "clientId", "resultingClientId",
        "preloadResponse", "handled"]);
      hideOwn(event, ["_slot"]);
    } else if (type === "message") {
      // MessageEvent fields live in a hidden slot behind
      // prototype accessors in both engines; read them
      // through the accessors, not own properties.
      eslot.data = event.data === undefined
        ? null : event.data;
      eslot.origin = event.origin || "";
      eslot.lastEventId = event.lastEventId || "";
      var client = null;
      try { client = event.source; } catch (e) {}
      eslot.source = client && typeof client === "object"
        ? adoptClient(client) : null;
      var ports = null;
      try { ports = event.ports; } catch (e) {}
      eslot.ports = Array.isArray(ports) ? ports : [];
      stripOwn(event, ["waitUntil", "data", "origin",
        "lastEventId", "source", "ports"]);
    } else {
      stripOwn(event, ["waitUntil"]);
      hideOwn(event, ["_slot"]);
    }
    eventSlots.set(event, eslot);
    setProto(event, proto);
    // waitUntil stays legal through the microtask after
    // dispatch (handlers commonly chain it); the host
    // slot machinery decides what it still honours.
    Promise.resolve().then(function () {
      eslot.active = false;
    });
  }

  // ---------- registration managers (honest) --------
  function managerInstance(proto, kind, registration) {
    var obj = Object.create(proto);
    var slot = newSlot(obj, kind);
    slot.registration = registration;
    return obj;
  }
  defMethod(NavigationPreloadProto, "enable", function () {
    slotOf(this, "navigationPreload", 
      "NavigationPreloadManager", "enable");
    return rejectWith("NotSupportedError",
      "Navigation preload is not supported");
  }, 0);
  defMethod(NavigationPreloadProto, "disable",
    function () {
      slotOf(this, "navigationPreload",
        "NavigationPreloadManager", "disable");
      return rejectWith("NotSupportedError",
        "Navigation preload is not supported");
    }, 0);
  defMethod(NavigationPreloadProto, "setHeaderValue",
    function (value) {
      requireArgs(arguments, 1,
        "NavigationPreloadManager", "setHeaderValue");
      slotOf(this, "navigationPreload",
        "NavigationPreloadManager", "setHeaderValue");
      domString(value);
      return rejectWith("NotSupportedError",
        "Navigation preload is not supported");
    }, 1);
  defMethod(NavigationPreloadProto, "getState",
    function () {
      slotOf(this, "navigationPreload",
        "NavigationPreloadManager", "getState");
      return Promise.resolve({
        enabled: false, headerValue: "true"
      });
    }, 0);
  defMethod(PushManagerProto, "subscribe",
    function (options) {
      slotOf(this, "pushManager", "PushManager",
        "subscribe");
      dictOf(options, "PushManager", "subscribe");
      return rejectWith("NotSupportedError",
        "Push notifications are not supported");
    }, 0);
  defMethod(PushManagerProto, "getSubscription",
    function () {
      slotOf(this, "pushManager", "PushManager",
        "getSubscription");
      return Promise.resolve(null);
    }, 0);
  defMethod(PushManagerProto, "permissionState",
    function (options) {
      slotOf(this, "pushManager", "PushManager",
        "permissionState");
      dictOf(options, "PushManager", "permissionState");
      return Promise.resolve("denied");
    }, 0);
  try {
    Object.defineProperty(PushManagerCtor,
      "supportedContentEncodings", {
        value: Object.freeze([]), writable: true,
        enumerable: true, configurable: true
      });
  } catch (e) { /* locked */ }
  ["endpoint", "expirationTime", "options"]
    .forEach(function (prop) {
      defGetter(PushSubscriptionProto, prop, function () {
        return slotOf(this, "pushSubscription",
          "PushSubscription", prop)[prop];
      });
    });
  defMethod(PushSubscriptionProto, "unsubscribe",
    function () {
      slotOf(this, "pushSubscription",
        "PushSubscription", "unsubscribe");
      return Promise.resolve(false);
    }, 0);
  defMethod(PushSubscriptionProto, "getKey",
    function (name) {
      requireArgs(arguments, 1, "PushSubscription",
        "getKey");
      slotOf(this, "pushSubscription",
        "PushSubscription", "getKey");
      enumOf(name, ["p256dh", "auth"],
        "PushSubscription", "getKey", "PushEncryptionKeyName");
      return null;
    }, 1);
  defMethod(PushSubscriptionProto, "toJSON",
    function () {
      var slot = slotOf(this, "pushSubscription",
        "PushSubscription", "toJSON");
      return { endpoint: slot.endpoint,
               expirationTime: slot.expirationTime,
               keys: {} };
    }, 0);
  defMethod(SyncManagerProto, "register",
    function (tag) {
      requireArgs(arguments, 1, "SyncManager",
        "register");
      slotOf(this, "syncManager", "SyncManager",
        "register");
      domString(tag);
      return rejectWith("NotSupportedError",
        "Background sync is not supported");
    }, 1);
  defMethod(SyncManagerProto, "getTags", function () {
    slotOf(this, "syncManager", "SyncManager", "getTags");
    return Promise.resolve([]);
  }, 0);
  defMethod(PeriodicSyncManagerProto, "register",
    function (tag, options) {
      requireArgs(arguments, 1, "PeriodicSyncManager",
        "register");
      slotOf(this, "periodicSyncManager",
        "PeriodicSyncManager", "register");
      domString(tag);
      dictOf(options, "PeriodicSyncManager", "register");
      return rejectWith("NotSupportedError",
        "Periodic background sync is not supported");
    }, 1);
  defMethod(PeriodicSyncManagerProto, "getTags",
    function () {
      slotOf(this, "periodicSyncManager",
        "PeriodicSyncManager", "getTags");
      return Promise.resolve([]);
    }, 0);
  defMethod(PeriodicSyncManagerProto, "unregister",
    function (tag) {
      requireArgs(arguments, 1, "PeriodicSyncManager",
        "unregister");
      slotOf(this, "periodicSyncManager",
        "PeriodicSyncManager", "unregister");
      domString(tag);
      return Promise.resolve(undefined);
    }, 1);

  // ---------- Clients / Client / WindowClient -------
  function adoptClient(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "client") {
      return native;
    }
    var slot = newSlot(native, "client");
    slot.id = domString(ownValue(native, "id").value ||
      "");
    slot.url = domString(ownValue(native, "url").value ||
      "");
    slot.type = ownValue(native, "type").value ||
      "window";
    slot.frameType = ownValue(native, "frameType").value ||
      "top-level";
    // The manager does not track focus; report false
    // rather than the QuickJS shim's hardcoded true.
    slot.focused = false;
    slot.visibilityState =
      ownValue(native, "visibilityState").value ||
      "visible";
    slot.native.postMessage = native.postMessage;
    stripOwn(native, ["id", "url", "type", "frameType",
      "focused", "visibilityState", "postMessage",
      "constructor"]);
    setProto(native, slot.type === "window"
      ? WindowClientProto : ClientProto);
    return native;
  }
  ["id", "url", "type", "frameType"].forEach(
    function (prop) {
      defGetter(ClientProto, prop, function () {
        return slotOf(this, "client", "Client", prop)[prop];
      });
    });
  defMethod(ClientProto, "postMessage",
    function (message, transfer) {
      requireArgs(arguments, 1, "Client", "postMessage");
      var slot = slotOf(this, "client", "Client",
        "postMessage");
      var list = transferOf(transfer);
      if (typeof slot.native.postMessage === "function") {
        slot.native.postMessage.call(this, message, list);
      }
      return undefined;
    }, 1);
  defGetter(WindowClientProto, "focused", function () {
    return slotOf(this, "client", "WindowClient",
      "focused").focused;
  });
  defGetter(WindowClientProto, "visibilityState",
    function () {
      return slotOf(this, "client", "WindowClient",
        "visibilityState").visibilityState;
    });
  defMethod(WindowClientProto, "focus", function () {
    slotOf(this, "client", "WindowClient", "focus");
    return rejectWith("NotSupportedError",
      "WindowClient.focus is not supported");
  }, 0);
  defMethod(WindowClientProto, "navigate",
    function (url) {
      requireArgs(arguments, 1, "WindowClient",
        "navigate");
      slotOf(this, "client", "WindowClient", "navigate");
      domString(url);
      return rejectWith("NotSupportedError",
        "WindowClient.navigate is not supported");
    }, 1);

  function adoptClients(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "clients") {
      return native;
    }
    var slot = newSlot(native, "clients");
    slot.native.matchAll = native.matchAll;
    slot.native.get = native.get;
    slot.native.claim = native.claim;
    slot.native.openWindow = native.openWindow;
    stripOwn(native, ["matchAll", "get", "claim",
      "openWindow", "constructor"]);
    setProto(native, ClientsProto);
    return native;
  }
  defMethod(ClientsProto, "get", function (id) {
    requireArgs(arguments, 1, "Clients", "get");
    var slot = slotOf(this, "clients", "Clients", "get");
    var text = domString(id);
    var self = this;
    return Promise.resolve(
      slot.native.get.call(self, text)).then(
      function (client) {
        return client ? adoptClient(client) : undefined;
      });
  }, 1);
  defMethod(ClientsProto, "matchAll", function (options) {
    var slot = slotOf(this, "clients", "Clients",
      "matchAll");
    var dict = dictOf(options, "Clients", "matchAll");
    var type = dict.type === undefined ? "window"
      : enumOf(dict.type,
          ["window", "worker", "sharedworker", "all"],
          "Clients", "matchAll", "ClientTypes");
    var self = this;
    return Promise.resolve(slot.native.matchAll.call(self, {
      includeUncontrolled: !!dict.includeUncontrolled
    })).then(function (list) {
      var out = [];
      (list || []).forEach(function (client) {
        var adopted = adoptClient(client);
        var clientSlot = slots.get(adopted);
        if (type === "all" ||
            (clientSlot && clientSlot.type === type)) {
          out.push(adopted);
        }
      });
      return out;
    });
  }, 0);
  defMethod(ClientsProto, "claim", function () {
    var slot = slotOf(this, "clients", "Clients",
      "claim");
    var self = this;
    return Promise.resolve(
      slot.native.claim.call(self)).then(function () {
        return undefined;
      });
  }, 0);
  defMethod(ClientsProto, "openWindow", function (url) {
    requireArgs(arguments, 1, "Clients", "openWindow");
    slotOf(this, "clients", "Clients", "openWindow");
    domString(url);
    return rejectWith("NotSupportedError",
      "clients.openWindow is not supported");
  }, 1);

  // ---------- Cache / CacheStorage ------------------
  function requestInfoOf(input, iface, member) {
    if (typeof input === "string") {
      return { input: input, url: input, method: "GET" };
    }
    if (input && typeof input === "object") {
      if (typeof G.URL === "function" &&
          input instanceof G.URL) {
        return { input: String(input),
                 url: String(input), method: "GET" };
      }
      if (typeof input.url === "string") {
        return {
          input: input, url: input.url,
          method: input.method
            ? String(input.method).toUpperCase() : "GET"
        };
      }
    }
    throw new TypeError("Failed to execute '" + member +
      "' on '" + iface + "': The provided value is " +
      "not of type 'RequestInfo'.");
  }
  function resolvedUrlOf(info) {
    try {
      var base = G.location && G.location.href
        ? G.location.href : undefined;
      return new G.URL(info.url, base);
    } catch (e) {
      return null;
    }
  }
  function cacheOptionsOf(options, iface, member) {
    var dict = dictOf(options, iface, member);
    return {
      ignoreSearch: !!dict.ignoreSearch,
      ignoreMethod: !!dict.ignoreMethod,
      ignoreVary: !!dict.ignoreVary,
      cacheName: dict.cacheName === undefined
        ? undefined : domString(dict.cacheName)
    };
  }
  function adoptResponseValue(value) {
    if (!value || typeof value !== "object") return value;
    if (typeof G.Response === "function" &&
        value instanceof G.Response) {
      return value;
    }
    // QuickJS dedicated-worker cache responses are plain
    // objects from __pluto_worker_response; convert to
    // the family Response installed in that realm.
    if (familyResponseCtor &&
        typeof value.arrayBuffer === "function" &&
        typeof value.status === "number") {
      return value.arrayBuffer().then(function (buffer) {
        var headers = [];
        if (value.headers &&
            typeof value.headers.get === "function") {
          var contentType =
            value.headers.get("content-type");
          if (contentType) {
            headers.push(["content-type", contentType]);
          }
        }
        return new familyResponseCtor(
          new Uint8Array(buffer), {
            status: value.status,
            statusText: value.statusText || "",
            headers: headers,
            url: value.url || ""
          });
      });
    }
    return value;
  }
  function adoptCache(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "cache") {
      return native;
    }
    var slot = newSlot(native, "cache");
    slot.name = ownValue(native, "_name").value;
    ["match", "matchAll", "add", "addAll", "put",
     "delete", "keys"].forEach(function (name) {
      slot.native[name] = native[name];
    });
    // The native shim methods read this._name and call
    // this._put after awaits; keep both hidden.
    hideOwn(native, ["_name"]);
    if (typeof native._put === "function") {
      try {
        Object.defineProperty(native, "_put", {
          value: native._put, writable: true,
          configurable: true, enumerable: false
        });
      } catch (e) { /* locked */ }
    }
    stripOwn(native, ["constructor"]);
    setProto(native, CacheProto);
    return native;
  }
  function cacheSlot(obj, member) {
    return slotOf(obj, "cache", "Cache", member);
  }
  defMethod(CacheProto, "match",
    function (request, options) {
      requireArgs(arguments, 1, "Cache", "match");
      var slot = cacheSlot(this, "match");
      var info = requestInfoOf(request, "Cache", "match");
      var opts = cacheOptionsOf(options, "Cache",
        "match");
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.resolve(undefined);
      }
      var self = this;
      return Promise.resolve(slot.native.match.call(
        self, info.input, opts)).then(adoptResponseValue);
    }, 1);
  defMethod(CacheProto, "matchAll",
    function (request, options) {
      var slot = cacheSlot(this, "matchAll");
      var opts = cacheOptionsOf(options, "Cache",
        "matchAll");
      var self = this;
      if (request === undefined) {
        return Promise.resolve(slot.native.matchAll.call(
          self, undefined, opts)).then(function (list) {
            return Promise.all((list || []).map(
              adoptResponseValue));
          });
      }
      var info = requestInfoOf(request, "Cache",
        "matchAll");
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.resolve([]);
      }
      return Promise.resolve(slot.native.matchAll.call(
        self, info.input, opts)).then(function (list) {
          return Promise.all((list || []).map(
            adoptResponseValue));
        });
    }, 0);
  defMethod(CacheProto, "add", function (request) {
    requireArgs(arguments, 1, "Cache", "add");
    cacheSlot(this, "add");
    requestInfoOf(request, "Cache", "add");
    return this.addAll([request]);
  }, 1);
  defMethod(CacheProto, "addAll", function (requests) {
    requireArgs(arguments, 1, "Cache", "addAll");
    var slot = cacheSlot(this, "addAll");
    var list;
    try {
      list = Array.from(requests);
    } catch (e) {
      throw new TypeError("Failed to execute 'addAll' " +
        "on 'Cache': The provided value is not of " +
        "type 'sequence'.");
    }
    var seen = {};
    for (var i = 0; i < list.length; i++) {
      var info = requestInfoOf(list[i], "Cache",
        "addAll");
      if (info.method !== "GET") {
        return Promise.reject(new TypeError(
          "Cache.addAll: request method must be GET"));
      }
      var resolved = resolvedUrlOf(info);
      var key = resolved ? resolved.href : info.url;
      if (seen[key]) {
        return Promise.reject(domError(
          "InvalidStateError",
          "Cache.addAll: duplicate request " + key));
      }
      seen[key] = true;
    }
    var self = this;
    return Promise.resolve(slot.native.addAll.call(
      self, list)).then(function () {
        return undefined;
      });
  }, 1);
  defMethod(CacheProto, "put",
    function (request, response) {
      requireArgs(arguments, 2, "Cache", "put");
      var slot = cacheSlot(this, "put");
      var info = requestInfoOf(request, "Cache", "put");
      if (info.method !== "GET") {
        return Promise.reject(new TypeError(
          "Cache.put: request method must be GET"));
      }
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.reject(new TypeError(
          "Cache.put: request URL scheme must be " +
          "http or https"));
      }
      if (!response || typeof response !== "object" ||
          typeof response.arrayBuffer !== "function" ||
          typeof response.status !== "number" ||
          (typeof G.Response === "function" &&
           !(response instanceof G.Response) &&
           !(response.constructor &&
             response.constructor.name === "Response"))) {
        return Promise.reject(new TypeError(
          "Cache.put: response expected"));
      }
      if (response.type === "error") {
        return Promise.reject(new TypeError(
          "Cache.put: error responses cannot be stored"));
      }
      if (response.status === 206) {
        return Promise.reject(new TypeError(
          "Cache.put: partial responses cannot be " +
          "stored"));
      }
      var vary = response.headers &&
        typeof response.headers.get === "function"
        ? response.headers.get("vary") : null;
      if (vary && vary.split(",").map(function (part) {
            return part.trim();
          }).indexOf("*") >= 0) {
        return Promise.reject(new TypeError(
          "Cache.put: Vary: * responses cannot be " +
          "stored"));
      }
      if (response.bodyUsed) {
        return Promise.reject(new TypeError(
          "Cache.put: response body is already used"));
      }
      var self = this;
      return Promise.resolve(slot.native.put.call(
        self, info.input, response)).then(function () {
          return undefined;
        });
    }, 2);
  defMethod(CacheProto, "delete",
    function (request, options) {
      requireArgs(arguments, 1, "Cache", "delete");
      var slot = cacheSlot(this, "delete");
      var info = requestInfoOf(request, "Cache",
        "delete");
      var opts = cacheOptionsOf(options, "Cache",
        "delete");
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.resolve(false);
      }
      var self = this;
      return Promise.resolve(slot.native.delete.call(
        self, info.input, opts));
    }, 1);
  defMethod(CacheProto, "keys",
    function (request, options) {
      var slot = cacheSlot(this, "keys");
      var opts = cacheOptionsOf(options, "Cache", "keys");
      var self = this;
      if (request === undefined) {
        return Promise.resolve(slot.native.keys.call(
          self, undefined, opts));
      }
      var info = requestInfoOf(request, "Cache", "keys");
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.resolve([]);
      }
      return Promise.resolve(slot.native.keys.call(
        self, info.input, opts));
    }, 0);

  function adoptCacheStorage(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "cacheStorage") {
      return native;
    }
    var slot = newSlot(native, "cacheStorage");
    ["open", "has", "delete", "keys", "match"]
      .forEach(function (name) {
        slot.native[name] = native[name];
      });
    stripOwn(native, ["constructor"]);
    setProto(native, CacheStorageProto);
    return native;
  }
  function storageSlot(obj, member) {
    return slotOf(obj, "cacheStorage", "CacheStorage",
      member);
  }
  defMethod(CacheStorageProto, "open", function (name) {
    requireArgs(arguments, 1, "CacheStorage", "open");
    var slot = storageSlot(this, "open");
    var text = domString(name);
    var self = this;
    return Promise.resolve(
      slot.native.open.call(self, text)).then(
      function (cache) { return adoptCache(cache); });
  }, 1);
  defMethod(CacheStorageProto, "has", function (name) {
    requireArgs(arguments, 1, "CacheStorage", "has");
    var slot = storageSlot(this, "has");
    return Promise.resolve(slot.native.has.call(
      this, domString(name)));
  }, 1);
  defMethod(CacheStorageProto, "delete", function (name) {
    requireArgs(arguments, 1, "CacheStorage", "delete");
    var slot = storageSlot(this, "delete");
    return Promise.resolve(slot.native.delete.call(
      this, domString(name)));
  }, 1);
  defMethod(CacheStorageProto, "keys", function () {
    var slot = storageSlot(this, "keys");
    return Promise.resolve(
      slot.native.keys.call(this));
  }, 0);
  defMethod(CacheStorageProto, "match",
    function (request, options) {
      requireArgs(arguments, 1, "CacheStorage",
        "match");
      var slot = storageSlot(this, "match");
      var info = requestInfoOf(request, "CacheStorage",
        "match");
      var opts = cacheOptionsOf(options, "CacheStorage",
        "match");
      var resolved = resolvedUrlOf(info);
      if (resolved && resolved.protocol !== "http:" &&
          resolved.protocol !== "https:") {
        return Promise.resolve(undefined);
      }
      var self = this;
      return Promise.resolve(slot.native.match.call(
        self, info.input, opts)).then(adoptResponseValue);
    }, 1);

  // ---------- ServiceWorker -------------------------
  function adoptWorker(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "worker") {
      return native;
    }
    var slot = newSlot(native, "worker");
    slot.scriptURL = ownValue(native, "scriptURL").value ||
      "";
    slot.state = ownValue(native, "state").value ||
      "activated";
    slot.native.postMessage = native.postMessage;
    slot.nativeAdd = native.addEventListener;
    trackAdopted(native);
    hideOwn(native, ["_scope", "_listeners"]);
    stripOwn(native, ["scriptURL", "state",
      "postMessage", "addEventListener",
      "removeEventListener", "onstatechange",
      "constructor"]);
    setProto(native, WorkerProto);
    return native;
  }
  defGetter(WorkerProto, "scriptURL", function () {
    var slot = slotOf(this, "worker", "ServiceWorker",
      "scriptURL");
    var own = ownValue(this, "scriptURL");
    if (own.present) {
      slot.scriptURL = own.value;
      stripOwn(this, ["scriptURL"]);
    }
    return slot.scriptURL;
  });
  defGetter(WorkerProto, "state", function () {
    var slot = slotOf(this, "worker", "ServiceWorker",
      "state");
    // The native refresh writes worker.state directly.
    var own = ownValue(this, "state");
    if (own.present) {
      slot.state = own.value;
      stripOwn(this, ["state"]);
    }
    return slot.state;
  });
  defMethod(WorkerProto, "postMessage",
    function (message, transfer) {
      requireArgs(arguments, 1, "ServiceWorker",
        "postMessage");
      var slot = slotOf(this, "worker", "ServiceWorker",
        "postMessage");
      var list = transferOf(transfer);
      if (typeof slot.native.postMessage === "function") {
        slot.native.postMessage.call(this, message, list);
      }
      return undefined;
    }, 1);
  defEventTargetMethods(WorkerProto, "ServiceWorker");
  defHandler(WorkerProto, "ServiceWorker", "statechange");
  defHandler(WorkerProto, "ServiceWorker", "error");

  // ---------- ServiceWorkerRegistration -------------
  function adoptRegistration(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "registration") {
      return native;
    }
    var slot = newSlot(native, "registration");
    slot.scope = ownValue(native, "scope").value || "";
    slot.installing = ownValue(native, "installing").value ||
      null;
    slot.waiting = ownValue(native, "waiting").value ||
      null;
    slot.active = ownValue(native, "active").value || null;
    slot.native.update = native.update;
    slot.native.unregister = native.unregister;
    slot.nativeAdd = native.addEventListener;
    slot.managers = {};
    trackAdopted(native);
    hideOwn(native, ["_listeners"]);
    stripOwn(native, ["scope", "installing", "waiting",
      "active", "update", "unregister",
      "addEventListener", "removeEventListener",
      "onupdatefound", "constructor"]);
    setProto(native, RegistrationProto);
    return native;
  }
  function registrationSlot(obj, member) {
    return slotOf(obj, "registration",
      "ServiceWorkerRegistration", member);
  }
  function refreshRegistrationSlot(obj, slot) {
    // The native refresh writes scope/installing/
    // waiting/active directly on the object.
    ["scope", "installing", "waiting", "active"]
      .forEach(function (prop) {
        var own = ownValue(obj, prop);
        if (own.present) {
          slot[prop] = own.value;
          stripOwn(obj, [prop]);
        }
      });
  }
  defGetter(RegistrationProto, "scope", function () {
    var slot = registrationSlot(this, "scope");
    refreshRegistrationSlot(this, slot);
    return slot.scope;
  });
  ["installing", "waiting", "active"].forEach(
    function (prop) {
      defGetter(RegistrationProto, prop, function () {
        var slot = registrationSlot(this, prop);
        refreshRegistrationSlot(this, slot);
        var worker = slot[prop];
        return worker ? adoptWorker(worker) : null;
      });
    });
  defGetter(RegistrationProto, "updateViaCache",
    function () {
      registrationSlot(this, "updateViaCache");
      return "imports";
    });
  function managerGetter(prop, proto, kind) {
    defGetter(RegistrationProto, prop, function () {
      var slot = registrationSlot(this, prop);
      if (!slot.managers[prop]) {
        slot.managers[prop] =
          managerInstance(proto, kind, this);
      }
      return slot.managers[prop];
    });
  }
  managerGetter("navigationPreload",
    NavigationPreloadProto, "navigationPreload");
  managerGetter("pushManager", PushManagerProto,
    "pushManager");
  managerGetter("sync", SyncManagerProto, "syncManager");
  managerGetter("periodicSync",
    PeriodicSyncManagerProto, "periodicSyncManager");
  defMethod(RegistrationProto, "update", function () {
    var slot = registrationSlot(this, "update");
    var self = this;
    return Promise.resolve(
      slot.native.update.call(self)).then(
      function (result) {
        if (result && typeof result === "object" &&
            slots.get(result) &&
            slots.get(result).kind === "registration") {
          return result;
        }
        if (result && typeof result === "object" &&
            typeof result.scope === "string") {
          // SW-realm native update resolves with the
          // registration info; fold it into this
          // registration and resolve with it (spec).
          slot.scope = result.scope;
          slot.installing = result.installing || null;
          slot.waiting = result.waiting || null;
          slot.active = result.active || null;
          if (slot.active &&
              typeof slot.active === "object" &&
              !slots.get(slot.active)) {
            slot.active = {
              scriptURL: slot.active.scriptURL || "",
              state: slot.active.state || "activated",
              postMessage: function () {},
              addEventListener: function () {},
              removeEventListener: function () {}
            };
          }
          return self;
        }
        return adoptRegistration(result);
      });
  }, 0);
  defMethod(RegistrationProto, "unregister",
    function () {
      var slot = registrationSlot(this, "unregister");
      return Promise.resolve(
        slot.native.unregister.call(this));
    }, 0);
  defMethod(RegistrationProto, "showNotification",
    function (title, options) {
      requireArgs(arguments, 1,
        "ServiceWorkerRegistration", "showNotification");
      registrationSlot(this, "showNotification");
      domString(title);
      dictOf(options, "ServiceWorkerRegistration",
        "showNotification");
      return rejectWith("NotSupportedError",
        "Notifications are not supported");
    }, 1);
  defMethod(RegistrationProto, "getNotifications",
    function (options) {
      registrationSlot(this, "getNotifications");
      dictOf(options, "ServiceWorkerRegistration",
        "getNotifications");
      return Promise.resolve([]);
    }, 0);
  defEventTargetMethods(RegistrationProto,
    "ServiceWorkerRegistration");
  defHandler(RegistrationProto,
    "ServiceWorkerRegistration", "updatefound");

  // ---------- ServiceWorkerContainer ----------------
  function adoptContainer(native) {
    if (!native || typeof native !== "object") {
      return native;
    }
    var existing = slots.get(native);
    if (existing && existing.kind === "container") {
      return native;
    }
    var slot = newSlot(native, "container");
    slot.native.register = native.register;
    slot.native.getRegistration = native.getRegistration;
    slot.native.getRegistrations =
      native.getRegistrations;
    slot.native.startMessages = native.startMessages;
    var readyDesc = Object.getOwnPropertyDescriptor(
      native, "ready");
    var controllerDesc = Object.getOwnPropertyDescriptor(
      native, "controller");
    slot.native.readyGet = readyDesc && readyDesc.get
      ? readyDesc.get : null;
    slot.native.controllerGet =
      controllerDesc && controllerDesc.get
        ? controllerDesc.get : null;
    slot.nativeAdd = native.addEventListener;
    slot.readyPromise = null;
    trackAdopted(native);
    hideOwn(native, ["_controller"]);
    stripOwn(native, ["register",
      "getRegistration", "getRegistrations", "ready",
      "controller", "startMessages", "addEventListener",
      "removeEventListener", "oncontrollerchange",
      "onmessage", "constructor"]);
    setProto(native, ContainerProto);
    return native;
  }
  function containerSlot(obj, member) {
    return slotOf(obj, "container",
      "ServiceWorkerContainer", member);
  }
  defGetter(ContainerProto, "controller", function () {
    var slot = containerSlot(this, "controller");
    var worker = slot.native.controllerGet
      ? slot.native.controllerGet.call(this) : null;
    return worker ? adoptWorker(worker) : null;
  });
  defGetter(ContainerProto, "ready", function () {
    var slot = containerSlot(this, "ready");
    if (!slot.readyPromise) {
      var self = this;
      slot.readyPromise = Promise.resolve(
        slot.native.readyGet
          ? slot.native.readyGet.call(self)
          : undefined).then(function (registration) {
            return adoptRegistration(registration);
          });
    }
    return slot.readyPromise;
  });
  defMethod(ContainerProto, "register",
    function (scriptURL, options) {
      requireArgs(arguments, 1,
        "ServiceWorkerContainer", "register");
      var slot = containerSlot(this, "register");
      var url = domString(scriptURL);
      var dict = dictOf(options,
        "ServiceWorkerContainer", "register");
      var scope = dict.scope === undefined
        ? undefined : domString(dict.scope);
      var type = dict.type === undefined ? "classic"
        : enumOf(dict.type, ["classic", "module"],
            "ServiceWorkerContainer", "register",
            "WorkerType");
      if (dict.updateViaCache !== undefined) {
        enumOf(dict.updateViaCache,
          ["imports", "all", "none"],
          "ServiceWorkerContainer", "register",
          "ServiceWorkerUpdateViaCache");
      }
      if (type === "module") {
        return Promise.reject(new TypeError(
          "Module service workers are not supported"));
      }
      var self = this;
      var result;
      try {
        result = slot.native.register.call(self, url,
          scope === undefined ? undefined
            : { scope: scope });
      } catch (err) {
        return Promise.reject(err);
      }
      return Promise.resolve(result).then(
        function (registration) {
          return adoptRegistration(registration);
        });
    }, 1);
  defMethod(ContainerProto, "getRegistration",
    function (url) {
      var slot = containerSlot(this, "getRegistration");
      var self = this;
      var arg = url === undefined ? undefined
        : domString(url);
      return Promise.resolve(
        slot.native.getRegistration.call(self, arg)).then(
        function (registration) {
          return registration
            ? adoptRegistration(registration) : undefined;
        });
    }, 0);
  defMethod(ContainerProto, "getRegistrations",
    function () {
      var slot = containerSlot(this, "getRegistrations");
      var self = this;
      return Promise.resolve(
        slot.native.getRegistrations.call(self)).then(
        function (list) {
          return (list || []).map(adoptRegistration);
        });
    }, 0);
  defMethod(ContainerProto, "startMessages",
    function () {
      var slot = containerSlot(this, "startMessages");
      if (typeof slot.native.startMessages === "function") {
        slot.native.startMessages.call(this);
      }
      return undefined;
    }, 0);
  defEventTargetMethods(ContainerProto,
    "ServiceWorkerContainer");
  defHandler(ContainerProto, "ServiceWorkerContainer",
    "controllerchange");
  defHandler(ContainerProto, "ServiceWorkerContainer",
    "message");
  defHandler(ContainerProto, "ServiceWorkerContainer",
    "messageerror");

  // ---------- worker/SW fetch classes ---------------
  // Dedicated workers: Headers/Request/Response are
  // absent in QuickJS and deleted in tok by the R5
  // shape, but Cache needs them. Restore the captured
  // tok classes when there are any; otherwise install
  // minimal family classes (QuickJS worker). The
  // QuickJS SW shim classes are reshaped in place.
  var familyHeadersCtor = null;
  var familyRequestCtor = null;
  var familyResponseCtor = null;
  var headerSlots = new WeakMap();
  var fetchSlots = new WeakMap();
  function headerPairsOf(init) {
    var pairs = [];
    if (!init) return pairs;
    if (headerSlots.get(init)) {
      return headerSlots.get(init).list.map(
        function (pair) { return [pair[0], pair[1]]; });
    }
    if (Array.isArray(init)) {
      init.forEach(function (pair) {
        pairs.push([domString(pair[0]).toLowerCase(),
                    domString(pair[1])]);
      });
      return pairs;
    }
    if (typeof init.forEach === "function" &&
        typeof init.get === "function") {
      init.forEach(function (value, key) {
        pairs.push([String(key).toLowerCase(),
                    String(value)]);
      });
      return pairs;
    }
    Object.keys(init).forEach(function (key) {
      pairs.push([key.toLowerCase(),
                  domString(init[key])]);
    });
    return pairs;
  }
  function bodyBytesOf(body) {
    if (body === null || body === undefined) return null;
    if (typeof body === "string") {
      return new G.TextEncoder().encode(body);
    }
    if (body instanceof ArrayBuffer) {
      return new Uint8Array(body.slice(0));
    }
    if (ArrayBuffer.isView(body)) {
      return new Uint8Array(body.buffer, body.byteOffset,
        body.byteLength).slice();
    }
    if (typeof G.URLSearchParams === "function" &&
        body instanceof G.URLSearchParams) {
      return new G.TextEncoder().encode(body.toString());
    }
    if (typeof G.Blob === "function" &&
        body instanceof G.Blob) {
      return body;
    }
    throw new TypeError("Unsupported body type");
  }
  function bodyBufferOf(slot) {
    if (!slot.body) return Promise.resolve(new ArrayBuffer(0));
    if (typeof G.Blob === "function" &&
        slot.body instanceof G.Blob) {
      return slot.body.arrayBuffer();
    }
    return Promise.resolve(slot.body.slice().buffer);
  }
  function consumeBody(obj, iface) {
    var slot = fetchSlots.get(obj);
    if (!slot) throw brandError(iface, "body");
    if (slot.bodyUsed) {
      return Promise.reject(new TypeError(
        "Body has already been consumed"));
    }
    slot.bodyUsed = true;
    return bodyBufferOf(slot);
  }
  function installFamilyFetchClasses() {
    if (familyHeadersCtor) {
      defGlobal("Headers", familyHeadersCtor);
      defGlobal("Request", familyRequestCtor);
      defGlobal("Response", familyResponseCtor);
      return;
    }
    var HeadersProto = Object.create(Object.prototype);
    var HeadersCtor = function (init) {
      if (!this || !(this instanceof HeadersCtor)) {
        throw new TypeError("Failed to construct " +
          "'Headers': Please use the 'new' operator.");
      }
      headerSlots.set(this, { list: headerPairsOf(init) });
      return this;
    };
    finishCtor(HeadersCtor, "Headers", 1, HeadersProto);
    function headersSlot(obj, member) {
      var slot = headerSlots.get(obj);
      if (!slot) throw brandError("Headers", member);
      return slot;
    }
    defMethod(HeadersProto, "append",
      function (name, value) {
        requireArgs(arguments, 2, "Headers", "append");
        headersSlot(this, "append").list.push(
          [domString(name).toLowerCase(),
           domString(value)]);
      }, 2);
    defMethod(HeadersProto, "delete", function (name) {
      requireArgs(arguments, 1, "Headers", "delete");
      var slot = headersSlot(this, "delete");
      var key = domString(name).toLowerCase();
      slot.list = slot.list.filter(function (pair) {
        return pair[0] !== key;
      });
    }, 1);
    defMethod(HeadersProto, "get", function (name) {
      requireArgs(arguments, 1, "Headers", "get");
      var slot = headersSlot(this, "get");
      var key = domString(name).toLowerCase();
      var values = slot.list.filter(function (pair) {
        return pair[0] === key;
      }).map(function (pair) { return pair[1]; });
      return values.length ? values.join(", ") : null;
    }, 1);
    defMethod(HeadersProto, "getSetCookie",
      function () {
        var slot = headersSlot(this, "getSetCookie");
        return slot.list.filter(function (pair) {
          return pair[0] === "set-cookie";
        }).map(function (pair) { return pair[1]; });
      }, 0);
    defMethod(HeadersProto, "has", function (name) {
      requireArgs(arguments, 1, "Headers", "has");
      return this.get(name) !== null;
    }, 1);
    defMethod(HeadersProto, "set",
      function (name, value) {
        requireArgs(arguments, 2, "Headers", "set");
        var slot = headersSlot(this, "set");
        var key = domString(name).toLowerCase();
        slot.list = slot.list.filter(function (pair) {
          return pair[0] !== key;
        });
        slot.list.push([key, domString(value)]);
      }, 2);
    defMethod(HeadersProto, "forEach",
      function (callback, thisArg) {
        requireArgs(arguments, 1, "Headers", "forEach");
        var slot = headersSlot(this, "forEach");
        var self = this;
        slot.list.slice().forEach(function (pair) {
          callback.call(thisArg, pair[1], pair[0], self);
        });
      }, 1);
    function headerIterator(list, mode) {
      var index = 0;
      var iterator = {
        next: function () {
          if (index >= list.length) {
            return { value: undefined, done: true };
          }
          var pair = list[index++];
          return {
            value: mode === "keys" ? pair[0]
              : mode === "values" ? pair[1]
              : [pair[0], pair[1]],
            done: false
          };
        }
      };
      try {
        Object.defineProperty(iterator, Symbol.iterator, {
          value: function () { return iterator; }
        });
      } catch (e) { /* locked */ }
      return iterator;
    }
    ["entries", "keys", "values"].forEach(
      function (mode) {
        defMethod(HeadersProto, mode, function () {
          return headerIterator(
            headersSlot(this, mode).list.slice(), mode);
        }, 0);
      });
    try {
      Object.defineProperty(HeadersProto, Symbol.iterator, {
        value: HeadersProto.entries, writable: true,
        configurable: true
      });
    } catch (e) { /* locked */ }

    function fetchGetters(proto, iface, props) {
      props.forEach(function (prop) {
        defGetter(proto, prop, function () {
          var slot = fetchSlots.get(this);
          if (!slot) throw brandError(iface, prop);
          return slot[prop];
        });
      });
    }
    function bodyMethods(proto, iface) {
      defMethod(proto, "text", function () {
        return consumeBody(this, iface).then(
          function (buffer) {
            return new G.TextDecoder().decode(
              new Uint8Array(buffer));
          });
      }, 0);
      defMethod(proto, "json", function () {
        return this.text().then(function (text) {
          return JSON.parse(text);
        });
      }, 0);
      defMethod(proto, "arrayBuffer", function () {
        return consumeBody(this, iface);
      }, 0);
      defMethod(proto, "bytes", function () {
        return consumeBody(this, iface).then(
          function (buffer) {
            return new Uint8Array(buffer);
          });
      }, 0);
      defMethod(proto, "blob", function () {
        var slot = fetchSlots.get(this);
        var type = slot && slot.headers
          ? slot.headers.get("content-type") || "" : "";
        return consumeBody(this, iface).then(
          function (buffer) {
            return new G.Blob([buffer], { type: type });
          });
      }, 0);
      defMethod(proto, "formData", function () {
        return this.text().then(function (text) {
          var data = new G.FormData();
          new G.URLSearchParams(text).forEach(
            function (value, key) {
              data.append(key, value);
            });
          return data;
        });
      }, 0);
      defGetter(proto, "body", function () {
        var slot = fetchSlots.get(this);
        if (!slot) throw brandError(iface, "body");
        if (!slot.body) return null;
        if (slot.bodyStream) return slot.bodyStream;
        if (typeof G.ReadableStream !== "function") {
          return null;
        }
        var body = slot.body;
        slot.bodyStream = new G.ReadableStream({
          start: function (controller) {
            if (typeof G.Blob === "function" &&
                body instanceof G.Blob) {
              body.arrayBuffer().then(function (buffer) {
                controller.enqueue(new Uint8Array(buffer));
                controller.close();
              });
            } else {
              controller.enqueue(body.slice());
              controller.close();
            }
          }
        });
        return slot.bodyStream;
      });
    }

    var RequestProto = Object.create(Object.prototype);
    var RequestCtor = function (input, init) {
      if (!this || !(this instanceof RequestCtor)) {
        throw new TypeError("Failed to construct " +
          "'Request': Please use the 'new' operator.");
      }
      requireArgs(arguments, 1, "Request", "Request");
      var dict = dictOf(init, "Request", "Request");
      var slot = {
        url: "", method: "GET", headers: null,
        mode: "cors", credentials: "same-origin",
        destination: "", referrer: "", cache: "default",
        redirect: "follow", integrity: "",
        keepalive: false, body: null, bodyUsed: false,
        bodyStream: null
      };
      if (typeof input === "string" ||
          (typeof G.URL === "function" &&
           input instanceof G.URL)) {
        var base = G.location && G.location.href;
        slot.url = new G.URL(String(input), base).href;
        slot.headers = new HeadersCtor();
      } else if (input && fetchSlots.get(input) &&
          input instanceof RequestCtor) {
        var other = fetchSlots.get(input);
        ["url", "method", "mode", "credentials",
         "destination", "referrer", "cache", "redirect",
         "integrity", "keepalive"].forEach(
          function (prop) { slot[prop] = other[prop]; });
        slot.headers = new HeadersCtor(other.headers);
        slot.body = other.body;
        if (other.bodyUsed && dict.body === undefined) {
          throw new TypeError("Failed to construct " +
            "'Request': body has already been used");
        }
      } else if (input && typeof input.url === "string") {
        slot.url = input.url;
        slot.method = input.method || "GET";
        slot.headers = new HeadersCtor(input.headers);
        slot.mode = input.mode || slot.mode;
        slot.credentials = input.credentials ||
          slot.credentials;
        slot.destination = input.destination || "";
      } else {
        throw new TypeError("Failed to construct " +
          "'Request': The provided value is not of " +
          "type 'RequestInfo'.");
      }
      if (dict.method !== undefined) {
        slot.method = domString(dict.method);
      }
      var upper = slot.method.toUpperCase();
      if (["DELETE", "GET", "HEAD", "OPTIONS", "POST",
           "PUT"].indexOf(upper) >= 0) {
        slot.method = upper;
      }
      if (dict.headers !== undefined) {
        slot.headers = new HeadersCtor(dict.headers);
      }
      ["mode", "credentials", "cache", "redirect",
       "referrer", "integrity"].forEach(function (prop) {
        if (dict[prop] !== undefined) {
          slot[prop] = domString(dict[prop]);
        }
      });
      if (dict.keepalive !== undefined) {
        slot.keepalive = !!dict.keepalive;
      }
      if (dict.body !== undefined && dict.body !== null) {
        if (slot.method === "GET" ||
            slot.method === "HEAD") {
          throw new TypeError("Failed to construct " +
            "'Request': GET/HEAD requests cannot have " +
            "a body");
        }
        slot.body = bodyBytesOf(dict.body);
        if (typeof dict.body === "string" &&
            !slot.headers.has("content-type")) {
          slot.headers.set("content-type",
            "text/plain;charset=UTF-8");
        }
      }
      fetchSlots.set(this, slot);
      return this;
    };
    finishCtor(RequestCtor, "Request", 2, RequestProto);
    fetchGetters(RequestProto, "Request",
      ["url", "method", "headers", "mode", "credentials",
       "destination", "referrer", "cache", "redirect",
       "integrity", "keepalive", "bodyUsed"]);
    bodyMethods(RequestProto, "Request");
    defMethod(RequestProto, "clone", function () {
      var slot = fetchSlots.get(this);
      if (!slot) throw brandError("Request", "clone");
      if (slot.bodyUsed) {
        throw new TypeError(
          "Request.clone: body has already been used");
      }
      return new RequestCtor(this);
    }, 0);

    var ResponseProto = Object.create(Object.prototype);
    var ResponseCtor = function (body, init) {
      if (!this || !(this instanceof ResponseCtor)) {
        throw new TypeError("Failed to construct " +
          "'Response': Please use the 'new' operator.");
      }
      var dict = dictOf(init, "Response", "Response");
      var status = dict.status === undefined
        ? 200 : Number(dict.status);
      if (!(status >= 200 && status <= 599)) {
        throw new RangeError("Failed to construct " +
          "'Response': The status provided (" + status +
          ") is outside the range [200, 599].");
      }
      var slot = {
        status: status | 0,
        statusText: dict.statusText === undefined
          ? "" : domString(dict.statusText),
        headers: new HeadersCtor(dict.headers),
        url: dict.url === undefined
          ? "" : domString(dict.url),
        type: "default", redirected: false,
        body: bodyBytesOf(body), bodyUsed: false,
        bodyStream: null
      };
      if (typeof body === "string" &&
          !slot.headers.has("content-type")) {
        slot.headers.set("content-type",
          "text/plain;charset=UTF-8");
      }
      fetchSlots.set(this, slot);
      return this;
    };
    finishCtor(ResponseCtor, "Response", 2, ResponseProto);
    fetchGetters(ResponseProto, "Response",
      ["status", "statusText", "headers", "url", "type",
       "redirected", "bodyUsed"]);
    defGetter(ResponseProto, "ok", function () {
      var slot = fetchSlots.get(this);
      if (!slot) throw brandError("Response", "ok");
      return slot.status >= 200 && slot.status < 300;
    });
    bodyMethods(ResponseProto, "Response");
    defMethod(ResponseProto, "clone", function () {
      var slot = fetchSlots.get(this);
      if (!slot) throw brandError("Response", "clone");
      if (slot.bodyUsed) {
        throw new TypeError(
          "Response.clone: body has already been used");
      }
      var copy = Object.create(ResponseProto);
      fetchSlots.set(copy, {
        status: slot.status, statusText: slot.statusText,
        headers: new HeadersCtor(slot.headers),
        url: slot.url, type: slot.type,
        redirected: slot.redirected, body: slot.body,
        bodyUsed: false, bodyStream: null
      });
      return copy;
    }, 0);
    function responseStatic(name, fn, length) {
      try {
        Object.defineProperty(fn, "name", { value: name });
        Object.defineProperty(fn, "length",
          { value: length });
      } catch (e) { /* locked */ }
      Object.defineProperty(ResponseCtor, name, {
        value: fn, writable: true, enumerable: true,
        configurable: true
      });
    }
    responseStatic("error", function () {
      var obj = Object.create(ResponseProto);
      fetchSlots.set(obj, {
        status: 0, statusText: "",
        headers: new HeadersCtor(), url: "",
        type: "error", redirected: false, body: null,
        bodyUsed: false, bodyStream: null
      });
      return obj;
    }, 0);
    responseStatic("redirect", function (url, status) {
      var code = status === undefined ? 302 : Number(status);
      if ([301, 302, 303, 307, 308].indexOf(code) < 0) {
        throw new RangeError("Failed to execute " +
          "'redirect' on 'Response': Invalid status " +
          "code " + code);
      }
      var base = G.location && G.location.href;
      return new ResponseCtor(null, {
        status: code,
        headers: { location: new G.URL(
          domString(url), base).href }
      });
    }, 1);
    responseStatic("json", function (data, init) {
      var dict = dictOf(init, "Response", "json");
      var response = new ResponseCtor(
        JSON.stringify(data), dict);
      var slot = fetchSlots.get(response);
      if (!slot.headers.has("content-type")) {
        slot.headers.set("content-type",
          "application/json");
      }
      return response;
    }, 1);

    familyHeadersCtor = HeadersCtor;
    familyRequestCtor = RequestCtor;
    familyResponseCtor = ResponseCtor;
    defGlobal("Headers", HeadersCtor);
    defGlobal("Request", RequestCtor);
    defGlobal("Response", ResponseCtor);
  }
  function restoreCapturedFetchClasses() {
    // Restore only the classes the worker shape deleted:
    // the tok overlay's Request wrapper resolves relative
    // URLs against the worker script and must not be
    // overwritten by the captured page-phase Request
    // (which resolves against the document).
    if (capturedHeaders &&
        typeof G.Headers !== "function") {
      defGlobal("Headers", capturedHeaders);
    }
    if (capturedRequest &&
        typeof G.Request !== "function") {
      defGlobal("Request", capturedRequest);
    }
    if (capturedResponse &&
        typeof G.Response !== "function") {
      defGlobal("Response", capturedResponse);
    }
    return !!(capturedHeaders && capturedRequest &&
      capturedResponse);
  }
  var fetchWrapped = false;
  function wrapWorkerFetch() {
    if (fetchWrapped || typeof G.fetch !== "function" ||
        !familyResponseCtor) {
      return;
    }
    fetchWrapped = true;
    var nativeFetch = G.fetch;
    var wrapped = function (input, init) {
      var url;
      var dict = dictOf(init, "Window", "fetch");
      var method = "GET";
      var headers = {};
      var body = undefined;
      if (typeof input === "string" ||
          (typeof G.URL === "function" &&
           input instanceof G.URL)) {
        url = String(input);
      } else if (input && typeof input.url === "string") {
        url = input.url;
        method = input.method || method;
        if (input.headers &&
            typeof input.headers.forEach === "function") {
          input.headers.forEach(function (value, key) {
            headers[key] = value;
          });
        }
      } else {
        return Promise.reject(new TypeError(
          "fetch: The provided value is not of type " +
          "'RequestInfo'."));
      }
      if (dict.method !== undefined) {
        method = domString(dict.method);
      }
      if (dict.headers !== undefined) {
        headers = {};
        headerPairsOf(dict.headers).forEach(
          function (pair) { headers[pair[0]] = pair[1]; });
      }
      if (dict.body !== undefined) body = dict.body;
      var nativeInit = { method: method,
                         headers: headers };
      if (body !== undefined) nativeInit.body = body;
      return Promise.resolve(
        nativeFetch(url, nativeInit)).then(
        adoptResponseValue);
    };
    try {
      Object.defineProperty(wrapped, "name",
        { value: "fetch" });
      Object.defineProperty(wrapped, "length",
        { value: 1 });
    } catch (e) { /* locked */ }
    defDataGlobal("fetch", wrapped);
  }
  // Reshape the QuickJS SW shim Headers/Request/Response
  // (own-property classes, no tags) onto spec-shaped
  // prototypes. Tok SW classes already carry tags and
  // are left alone.
  function reshapeSwFetchClasses() {
    ["Headers", "Request", "Response"].forEach(
      function (name) {
        if (typeof G[name] === "function") {
          defGlobal(name, G[name]);
        }
      });
    [["Headers", ["append", "delete", "get", "has",
                   "set", "forEach", "entries", "keys",
                   "values"], []],
     ["Request", ["clone", "text", "json",
                  "arrayBuffer"],
      ["url", "method", "headers", "mode", "credentials",
       "destination", "referrer", "bodyUsed"]],
     ["Response", ["clone", "text", "json",
                   "arrayBuffer", "blob"],
      ["status", "statusText", "headers", "url", "type",
       "redirected", "bodyUsed"]]].forEach(
      function (spec) {
        var name = spec[0];
        var ctor = G[name];
        if (typeof ctor !== "function" || !ctor.prototype ||
            ctor.prototype[Symbol.toStringTag] === name) {
          return;
        }
        var proto = ctor.prototype;
        setTag(proto, name);
        try {
          Object.defineProperty(proto, "constructor", {
            value: ctor, writable: true,
            configurable: true
          });
        } catch (e) { /* locked */ }
        spec[1].forEach(function (method) {
          var native = proto[method];
          if (typeof native !== "function") return;
          defMethod(proto, method, function () {
            return native.apply(this, arguments);
          }, native.length);
        });
        spec[2].forEach(function (prop) {
          defAccessor(proto, prop,
            function () {
              var slot = fetchSlots.get(this);
              if (!slot) {
                slot = {};
                fetchSlots.set(this, slot);
              }
              if (!(prop in slot)) {
                var own = ownValue(this, prop);
                slot[prop] = own.present ? own.value
                  : prop === "bodyUsed" ? false
                  : prop === "redirected" ? false
                  : prop === "status" ? 200 : "";
                stripOwn(this, [prop]);
              }
              return slot[prop];
            },
            function (value) {
              var slot = fetchSlots.get(this);
              if (!slot) {
                slot = {};
                fetchSlots.set(this, slot);
              }
              slot[prop] = value;
            });
        });
        if (name === "Headers") {
          defMethod(proto, "getSetCookie", function () {
            var value = this.get("set-cookie");
            return value ? [value] : [];
          }, 0);
        }
        if (name === "Response") {
          defGetter(proto, "ok", function () {
            return this.status >= 200 &&
              this.status < 300;
          });
          defGetter(proto, "body", function () {
            return null;
          });
          defMethod(proto, "bytes", function () {
            return this.arrayBuffer().then(
              function (buffer) {
                return new Uint8Array(buffer);
              });
          }, 0);
          defMethod(proto, "formData", function () {
            return this.text().then(function (text) {
              var data = new G.FormData();
              new G.URLSearchParams(text).forEach(
                function (value, key) {
                  data.append(key, value);
                });
              return data;
            });
          }, 0);
        }
        if (name === "Request") {
          ["cache", "redirect", "integrity", "keepalive"]
            .forEach(function (prop) {
              defGetter(proto, prop, function () {
                return prop === "cache" ? "default"
                  : prop === "redirect" ? "follow"
                  : prop === "keepalive" ? false : "";
              });
            });
          defGetter(proto, "body", function () {
            return null;
          });
          defMethod(proto, "bytes", function () {
            return this.arrayBuffer().then(
              function (buffer) {
                return new Uint8Array(buffer);
              });
          }, 0);
          defMethod(proto, "blob", function () {
            return this.arrayBuffer().then(
              function (buffer) {
                return new G.Blob([buffer]);
              });
          }, 0);
          defMethod(proto, "formData", function () {
            return this.text().then(function (text) {
              var data = new G.FormData();
              new G.URLSearchParams(text).forEach(
                function (value, key) {
                  data.append(key, value);
                });
              return data;
            });
          }, 0);
        }
      });
  }

  // ---------- realm install -------------------------
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm
    : typeof G.document !== "undefined" ? "page"
    : "worker";
  var containerSingleton = null;
  var cachesSingleton = null;
  var registrationSingleton = null;
  var clientsSingleton = null;
  var swGlobalSlot = null;
  var adoptedObjects = [];
  function trackAdopted(obj) {
    if (adoptedObjects.indexOf(obj) < 0) {
      adoptedObjects.push(obj);
    }
  }
  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function refreshSecureContext() {
    var secure = false;
    try {
      var loc = G.location;
      var proto = loc && loc.protocol;
      var host = loc && loc.hostname;
      secure = proto === "https:" || proto === "file:" ||
        host === "localhost" || host === "127.0.0.1" ||
        host === "[::1]";
    } catch (e) { /* no location yet */ }
    defDataGlobal("isSecureContext", secure);
    return secure;
  }
  function fixEventTargetShape() {
    var ctor = G.EventTarget;
    if (typeof ctor !== "function") return;
    if (ctor.name !== "EventTarget") {
      try {
        Object.defineProperty(ctor, "name",
          { value: "EventTarget" });
        Object.defineProperty(ctor, "length",
          { value: 0 });
      } catch (e) { /* locked */ }
    }
    if (ctor.prototype &&
        ctor.prototype[Symbol.toStringTag] !==
          "EventTarget") {
      setTag(ctor.prototype, "EventTarget");
    }
    var desc = Object.getOwnPropertyDescriptor(G,
      "EventTarget");
    if (desc && desc.enumerable) {
      defGlobal("EventTarget", ctor);
    }
  }
  var workerScopeProto = null;
  var scopeProto = null;
  function ensureScopeChain(kind) {
    if (!workerScopeProto) {
      workerScopeProto = Object.create(EventTargetProto);
      scopeProto = Object.create(workerScopeProto);
    }
    var scopeName = kind === "sw"
      ? "ServiceWorkerGlobalScope"
      : "DedicatedWorkerGlobalScope";
    setTag(workerScopeProto, "WorkerGlobalScope");
    setTag(scopeProto, scopeName);
    var wgsCtor = illegalCtor("WorkerGlobalScope",
      workerScopeProto);
    var scopeCtor = illegalCtor(scopeName, scopeProto);
    chainCtor(wgsCtor, G.EventTarget);
    chainCtor(scopeCtor, wgsCtor);
    [wgsCtor, scopeCtor].forEach(function (ctor) {
      try {
        Object.defineProperty(ctor, Symbol.hasInstance, {
          value: function (instance) {
            if (instance === G) return true;
            if (!instance ||
                typeof instance !== "object") {
              return false;
            }
            return protoIncludes(this.prototype, instance);
          },
          writable: true, configurable: true
        });
      } catch (e) { /* locked */ }
    });
    defGlobal("WorkerGlobalScope", wgsCtor);
    defGlobal(scopeName, scopeCtor);
    deleteGlobals([kind === "sw"
      ? "DedicatedWorkerGlobalScope"
      : "ServiceWorkerGlobalScope"]);
    try {
      Object.defineProperty(G, Symbol.toStringTag, {
        value: scopeName, configurable: true
      });
    } catch (e) { /* locked */ }
    // Scope accessors carry absorbing setters: the
    // native layer assigns caches/registration/clients/
    // location/... on the global after this family first
    // installs (QuickJS SW/worker realms), and a
    // getter-only prototype accessor would make that
    // assignment throw instead of creating the own
    // global the apply hook then adopts.
    function scopeAccessor(proto, name, get) {
      defAccessor(proto, name, get, function (value) {
        try {
          Object.defineProperty(this, name, {
            value: value, writable: true,
            configurable: true, enumerable: true
          });
        } catch (e) { /* locked global */ }
      });
    }
    scopeAccessor(workerScopeProto, "caches", function () {
      return cachesSingleton;
    });
    // The global object's prototype is the scope
    // prototype (the worker-canvas family may have left
    // a DedicatedWorkerGlobalScope proto in the SW
    // realm, where it misdetected the realm before the
    // native SW globals existed). Scope members
    // delegate to the own globals the native layer
    // installed, read at call time.
    ["self", "name", "location", "navigator", "console",
     "performance", "origin"].forEach(function (name) {
      scopeAccessor(workerScopeProto, name, function () {
        if (name === "self") return G;
        var own = Object.getOwnPropertyDescriptor(G,
          name);
        return own && "value" in own ? own.value
          : undefined;
      });
    });
    [["addEventListener", 2], ["removeEventListener", 2],
     ["dispatchEvent", 1], ["postMessage", 1],
     ["close", 0], ["importScripts", 0]].forEach(
      function (spec) {
        defMethod(workerScopeProto, spec[0],
          function () {
            var fn = G[spec[0]];
            if (typeof fn !== "function") {
              throw brandError(scopeName, spec[0]);
            }
            return fn.apply(G, arguments);
          }, spec[1]);
      });
    try {
      Object.setPrototypeOf(G, scopeProto);
    } catch (e) { /* hasInstance still answers */ }
    if (kind === "sw") {
      scopeAccessor(scopeProto, "registration",
        function () { return registrationSingleton; });
      scopeAccessor(scopeProto, "clients", function () {
        return clientsSingleton;
      });
      defMethod(scopeProto, "skipWaiting", function () {
        return G.skipWaiting();
      }, 0);
    }
  }
  function installSwGlobalListeners() {
    if (swGlobalSlot) {
      // Re-apply after the native SW shim installed its
      // own registry (QuickJS: api178 runs before
      // SW_SCOPE_SHIM, which overwrites the family
      // globals). Recapture the native registry,
      // re-register forwarders for types that already
      // have listeners, and reinstall the family
      // globals + handler accessors over it.
      var existing = swGlobalSlot;
      if (typeof G.addEventListener === "function" &&
          G.addEventListener !== existing.familyAdd) {
        existing.nativeAdd = G.addEventListener;
        existing.nativeTypes = {};
        Object.keys(existing.listeners).forEach(
          function (type) {
            if (existing.listeners[type].length) {
              ensureNativeListener(G, existing, type);
            }
          });
      }
      [["addEventListener", existing.familyAdd],
       ["removeEventListener", existing.familyRemove],
       ["dispatchEvent", existing.familyDispatch]
      ].forEach(function (spec) {
        if (spec[1]) defDataGlobal(spec[0], spec[1]);
      });
      ["install", "activate", "fetch", "message",
       "messageerror"].forEach(function (type) {
        defAccessor(G, "on" + type,
          function () {
            return getHandler(existing, type);
          },
          function (fn) {
            setHandler(G, existing, type, fn);
          });
      });
      return;
    }
    swGlobalSlot = newSlot(G, "swglobal");
    swGlobalSlot.nativeAdd = G.addEventListener;
    var slot = swGlobalSlot;
    function checkThis(self, member) {
      if (self !== G) {
        throw brandError("ServiceWorkerGlobalScope",
          member);
      }
    }
    var add = function (type, callback, options) {
      requireArgs(arguments, 2,
        "ServiceWorkerGlobalScope", "addEventListener");
      checkThis(this, "addEventListener");
      addListener(G, slot, type, callback, options);
    };
    var remove = function (type, callback, options) {
      requireArgs(arguments, 2,
        "ServiceWorkerGlobalScope",
        "removeEventListener");
      checkThis(this, "removeEventListener");
      removeListener(G, slot, type, callback, options);
    };
    var dispatch = function (event) {
      requireArgs(arguments, 1,
        "ServiceWorkerGlobalScope", "dispatchEvent");
      checkThis(this, "dispatchEvent");
      if (!event || typeof event.type !== "string") {
        throw new TypeError("Failed to execute " +
          "'dispatchEvent' on " +
          "'ServiceWorkerGlobalScope': parameter 1 " +
          "is not of type 'Event'.");
      }
      adoptDispatchedEvent(G, slot, event.type, event,
        false);
      var eslot = eventSlots.get(event);
      if (eslot) eslot.active = true;
      try {
        dispatchToListeners(G, slot, event);
      } finally {
        if (eslot && !eslot.nativeWaitUntil) {
          eslot.active = false;
        }
      }
      return !event.defaultPrevented;
    };
    slot.familyAdd = add;
    slot.familyRemove = remove;
    slot.familyDispatch = dispatch;
    [["addEventListener", add, 2],
     ["removeEventListener", remove, 2],
     ["dispatchEvent", dispatch, 1]].forEach(
      function (spec) {
        try {
          Object.defineProperty(spec[1], "name",
            { value: spec[0] });
          Object.defineProperty(spec[1], "length",
            { value: spec[2] });
        } catch (e) { /* locked */ }
        defDataGlobal(spec[0], spec[1]);
      });
    ["install", "activate", "fetch", "message",
     "messageerror"].forEach(function (type) {
      defAccessor(G, "on" + type,
        function () { return getHandler(slot, type); },
        function (fn) { setHandler(G, slot, type, fn); });
    });
  }
  function adoptCachesGlobal() {
    var native = null;
    try { native = G.caches; } catch (e) { native = null; }
    if (native && typeof native === "object") {
      cachesSingleton = adoptCacheStorage(native);
      trackAdopted(cachesSingleton);
      defDataGlobal("caches", cachesSingleton);
    }
  }
  function installPage() {
    defGlobal("ServiceWorkerContainer", ContainerCtor);
    defGlobal("ServiceWorkerRegistration",
      RegistrationCtor);
    defGlobal("ServiceWorker", WorkerCtor);
    defGlobal("Cache", CacheCtor);
    defGlobal("CacheStorage", CacheStorageCtor);
    defGlobal("NavigationPreloadManager",
      NavigationPreloadCtor);
    defGlobal("PushManager", PushManagerCtor);
    defGlobal("PushSubscription", PushSubscriptionCtor);
    defGlobal("SyncManager", SyncManagerCtor);
    defGlobal("PeriodicSyncManager",
      PeriodicSyncManagerCtor);
    deleteGlobals(["Clients", "Client", "WindowClient",
      "ExtendableEvent", "FetchEvent", "InstallEvent",
      "ActivateEvent", "ExtendableMessageEvent",
      "ServiceWorkerGlobalScope", "WorkerGlobalScope",
      "DedicatedWorkerGlobalScope", "registration",
      "clients", "skipWaiting"]);
    var nav = null;
    try { nav = G.navigator; } catch (e) { nav = null; }
    if (nav && nav.serviceWorker) {
      containerSingleton = adoptContainer(
        nav.serviceWorker);
      trackAdopted(containerSingleton);
      try { delete nav.serviceWorker; } catch (e) {}
    }
    if (typeof G.Navigator === "function" &&
        G.Navigator.prototype) {
      defGetter(G.Navigator.prototype, "serviceWorker",
        function () {
          if (this !== nav &&
              !protoIncludes(G.Navigator.prototype,
                this)) {
            throw brandError("Navigator",
              "serviceWorker");
          }
          return containerSingleton;
        });
    }
    adoptCachesGlobal();
    if (typeof G.Window === "function" &&
        G.Window.prototype) {
      defGetter(G.Window.prototype, "caches",
        function () {
          if (this !== G &&
              !protoIncludes(G.Window.prototype, this)) {
            throw brandError("Window", "caches");
          }
          return cachesSingleton;
        });
    }
  }
  function installWorker(kind) {
    defGlobal("Cache", CacheCtor);
    defGlobal("CacheStorage", CacheStorageCtor);
    defGlobal("ServiceWorkerRegistration",
      RegistrationCtor);
    defGlobal("NavigationPreloadManager",
      NavigationPreloadCtor);
    defGlobal("PushManager", PushManagerCtor);
    defGlobal("PushSubscription", PushSubscriptionCtor);
    defGlobal("SyncManager", SyncManagerCtor);
    defGlobal("PeriodicSyncManager",
      PeriodicSyncManagerCtor);
    deleteGlobals(["ServiceWorkerContainer",
      "ServiceWorker", "Navigator"]);
    containerSingleton = null;
    if (kind === "sw") {
      defGlobal("Clients", ClientsCtor);
      defGlobal("Client", ClientCtor);
      defGlobal("WindowClient", WindowClientCtor);
      defGlobal("ExtendableEvent", ExtendableEventCtor);
      defGlobal("FetchEvent", FetchEventCtor);
      defGlobal("InstallEvent", InstallEventCtor);
      defGlobal("ActivateEvent", ActivateEventCtor);
      defGlobal("ExtendableMessageEvent",
        ExtendableMessageEventCtor);
      reshapeSwFetchClasses();
      var nativeRegistration = null;
      var nativeClients = null;
      try {
        nativeRegistration = G.registration;
      } catch (e) { nativeRegistration = null; }
      try { nativeClients = G.clients; }
      catch (e) { nativeClients = null; }
      if (nativeRegistration &&
          typeof nativeRegistration === "object") {
        registrationSingleton =
          adoptRegistration(nativeRegistration);
        trackAdopted(registrationSingleton);
        var regSlot = slots.get(registrationSingleton);
        refreshRegistrationSlot(registrationSingleton,
          regSlot);
        if (!regSlot.scope && G.location) {
          regSlot.scope = G.location.href;
        }
        if (!regSlot.active) {
          // The realm is not told its lifecycle phase;
          // report itself as the active worker (the
          // QuickJS shim shape) rather than tok's nulls.
          regSlot.active = {
            scriptURL: G.location ? G.location.href : "",
            state: "activated",
            postMessage: function () {},
            addEventListener: function () {},
            removeEventListener: function () {}
          };
        }
        defDataGlobal("registration",
          registrationSingleton);
      }
      if (nativeClients &&
          typeof nativeClients === "object") {
        clientsSingleton = adoptClients(nativeClients);
        trackAdopted(clientsSingleton);
        defDataGlobal("clients", clientsSingleton);
      }
      var nativeSkip = null;
      try { nativeSkip = G.skipWaiting; }
      catch (e) { nativeSkip = null; }
      if (typeof nativeSkip === "function" &&
          !nativeSkip.__plutoSwFamily) {
        var skip = function () {
          var result = nativeSkip.call(G);
          return Promise.resolve(result).then(
            function () { return undefined; });
        };
        skip.__plutoSwFamily = true;
        try {
          Object.defineProperty(skip, "name",
            { value: "skipWaiting" });
          Object.defineProperty(skip, "length",
            { value: 0 });
        } catch (e) { /* locked */ }
        defDataGlobal("skipWaiting", skip);
      }
      installSwGlobalListeners();
    } else {
      deleteGlobals(["Clients", "Client", "WindowClient",
        "ExtendableEvent", "FetchEvent", "InstallEvent",
        "ActivateEvent", "ExtendableMessageEvent",
        "registration", "clients", "skipWaiting"]);
      registrationSingleton = null;
      clientsSingleton = null;
      if (!restoreCapturedFetchClasses()) {
        installFamilyFetchClasses();
      }
      wrapWorkerFetch();
    }
    ensureScopeChain(kind);
    adoptCachesGlobal();
  }
  function installRealm(kind) {
    realmKind = kind;
    fixEventTargetShape();
    if (kind === "page") installPage();
    else installWorker(kind);
    refreshSecureContext();
  }
  installRealm(realmKind);

  Object.defineProperty(G, "__plutoSwFamilyApplyWorker", {
    value: function (kind) {
      installRealm(kind === "sw" ? "sw" : "worker");
    },
    writable: true, configurable: true
  });
  Object.defineProperty(G, "__plutoSwFamilyApplySw", {
    value: function () { installRealm("sw"); },
    writable: true, configurable: true
  });
  Object.defineProperty(G,
    "__plutoSwRefreshSecureContext", {
      value: refreshSecureContext,
      writable: true, configurable: true
    });
  // Test/navigation reset: drop family listener
  // registries + cached ready promise. The realm reset
  // reinstalls/restores the family anyway; this is for
  // differential harnesses swapping managers in-place.
  Object.defineProperty(G, "__plutoResetServiceWorker", {
    value: function () {
      adoptedObjects.forEach(function (obj) {
        var slot = slots.get(obj);
        if (slot) {
          slot.listeners = {};
          if (slot.kind === "container") {
            slot.readyPromise = null;
          }
          if (slot.kind === "registration") {
            slot.managers = {};
          }
        }
      });
      if (swGlobalSlot) swGlobalSlot.listeners = {};
      refreshSecureContext();
    },
    writable: true, configurable: true
  });
})();

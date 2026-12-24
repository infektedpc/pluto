// Permissions + devices family (round R12, Erin
// 2026-12-18 "continue to do rounds and rounds of js
// api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — MediaDevices 67, Notification 68,
// Geolocation 69, Permissions 70, Touch 71, Gamepad
// 74, WakeLock 75, Share 76, Fullscreen 81,
// PointerLock 82, Battery 83, NetworkInformation 84).
//
// ONE implementation, run verbatim in both engines
// (the xml/dom_core/css_obs/worker_canvas/wintertc/
// wasm/webaudio/selection/animation/service-worker/
// media-components precedent): QuickJS installs it
// after media_components_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// part 24 (build.rs), and the tok worker overlay
// re-invokes __plutoPermissionsDevicesApplyWorker
// after turning the page realm into a worker/SW realm.
//
// What already existed (probed 2026-12-18, both
// engines identical): navigator.permissions /
// geolocation / mediaDevices / storage /
// userAgentData / userActivation were plain objects
// ([object Object], own-property methods, no
// constructors at all for Permissions/
// PermissionStatus/Geolocation(+Position/
// Coordinates/PositionError)/Notification/
// MediaDevices/MediaDeviceInfo/InputDeviceInfo/
// Gamepad/GamepadButton/BatteryManager/
// NetworkInformation/WakeLock/WakeLockSentinel/
// Touch/TouchList/NavigatorUAData/UserActivation/
// CredentialsContainer/Credential); GamepadEvent/
// TouchEvent/DeviceOrientationEvent/
// DeviceMotionEvent ctors existed with own-property
// fields and no validation (TouchEvent.touches was
// the raw init array); navigator.connection /
// getBattery / getGamepads / wakeLock / credentials
// / deviceMemory were absent; document.
// pointerLockElement / exitPointerLock and the
// fullscreen/pointerlock/gamepad/deviceorientation/
// devicemotion/touch handler properties were absent;
// identity getters (language, hardwareConcurrency,
// ...) were own properties of the navigator instance
// shadowing the dom_core delegating prototype.
// The real backends underneath: permissions.rs /
// tok op 1093 (per-origin PermissionsBackend +
// storage.persist/persisted/estimate), which this
// family adopts — persistent-storage state and
// onchange dispatch stay backend-authoritative.
//
// HONESTY RULE for this round: Pluto has no prompt
// UI and no location/camera/mic/notification/
// gamepad/battery/wake-lock/share/clipboard/MIDI
// backend, so no fake grants and no fake devices.
// permissions.query() therefore reports "denied"
// for every powerful feature that cannot actually
// be granted (the feature call fails the same way:
// NotAllowedError / error callback / false), and
// only "persistent-storage" reports the backend's
// real prompt/granted/denied state, because
// storage.persist() really can grant it. This
// supersedes the old deferred-set "prompt" report
// (permissions.rs / selection R7), which promised a
// prompt that never appears. Notification.
// permission is "denied" and requestPermission()
// resolves "denied"; the constructor creates the
// object and queues an error event, never shows.
// enumerateDevices() is [], getGamepads() is [],
// getBattery() rejects NotSupportedError, wakeLock
// .request() rejects NotAllowedError, share()
// rejects NotAllowedError after spec validation,
// vibrate() returns false, fullscreen/pointer-lock
// requests reject NotSupportedError and queue the
// error events. If a host capability lands, its
// name leaves the denied set and the feature wires
// to it; until then query state and feature
// behaviour agree.
//
// Remaining partials: Stage 1C hides
// navigator.connection, navigator.deviceMemory and
// the NetworkInformation name entirely (Firefox shape):
// the values were unmeasured placeholders
// (effectiveType/downlink/rtt/deviceMemory=8) that
// sites used for real adaptation decisions. The
// internal instance stays for host wiring; userAgentData brands are
// derived from the live userAgent string, high-
// entropy values are the platform constants both
// engines already reported; QuickJS worker/SW
// permission stores are per-realm memory (tok
// workers share the host store via op 1093), so a
// grant recorded in one QuickJS realm is not seen
// in another; credentials is shape + honest
// rejections only (WebAuthn depth is R16);
// DeviceMotionEvent acceleration/rotationRate are
// plain {x,y,z}/{alpha,beta,gamma} objects, not
// branded interfaces; handler properties register
// their listener on first set (position is set-time,
// not spec activation order in every edge);
// navigator.locks/scheduling stay own-property
// surface until R17.
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";

  var WINDOW_ONLY = ["Geolocation",
    "GeolocationPosition", "GeolocationCoordinates",
    "GeolocationPositionError", "MediaDevices",
    "MediaDeviceInfo", "InputDeviceInfo", "Gamepad",
    "GamepadButton", "GamepadEvent", "BatteryManager",
    "WakeLock", "WakeLockSentinel", "Touch",
    "TouchList", "TouchEvent", "DeviceOrientationEvent",
    "DeviceMotionEvent", "UserActivation",
    // Stage 1D: plugins surface is Window-only.
    "PluginArray", "MimeTypeArray", "Plugin",
    "MimeType"];
  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }

  // ---------- helpers (house pattern) ----------
  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: false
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
    Object.defineProperty(ctor, "length",
      { value: length });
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
  function defConst(obj, prop, value) {
    Object.defineProperty(obj, prop, {
      value: value, writable: false, enumerable: true,
      configurable: false
    });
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
  function toDouble(value) { return Number(value); }
  function toLong(value) {
    var n = Number(value);
    if (!isFinite(n)) return 0;
    n = Math.trunc(n) % 4294967296;
    if (n >= 2147483648) n -= 4294967296;
    if (n < -2147483648) n += 4294967296;
    return n;
  }
  function toUint32(value) {
    var n = Number(value);
    if (!isFinite(n)) return 0;
    n = Math.trunc(n) % 4294967296;
    return n < 0 ? n + 4294967296 : n;
  }
  function requireNew(self, ctor, name) {
    if (!self || typeof self !== "object" ||
        !(self instanceof ctor)) {
      throw new TypeError("Failed to construct '" +
        name + "': Please use the 'new' operator, " +
        "this DOM object constructor cannot be " +
        "called as a function.");
    }
  }
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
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
  function fixHasInstance(ctor) {
    try {
      Object.defineProperty(ctor, Symbol.hasInstance, {
        value: function (instance) {
          return protoIncludes(ctor.prototype, instance);
        },
        writable: true, configurable: true
      });
    } catch (e) { /* locked */ }
  }
  function chainCtor(ctor, parent) {
    if (parent) {
      try { Object.setPrototypeOf(ctor, parent); }
      catch (e) { /* locked */ }
    }
    fixHasInstance(ctor);
  }
  function queueTask(fn) {
    if (typeof G.setTimeout === "function") {
      G.setTimeout(fn, 0);
    } else {
      Promise.resolve().then(fn);
    }
  }
  // Own listener plumbing for family-owned EventTarget
  // interfaces (plain objects are not native
  // EventTargets in QuickJS, subclass `this` is not
  // minted either).
  function fireEvent(obj, slot, ev) {
    try {
      Object.defineProperty(ev, "target", {
        value: obj, configurable: true, enumerable: true
      });
    } catch (e) {
      try { ev.target = obj; } catch (e2) {}
    }
    try {
      Object.defineProperty(ev, "currentTarget", {
        value: obj, configurable: true, enumerable: true
      });
    } catch (e) {
      try { ev.currentTarget = obj; } catch (e2) {}
    }
    var list = slot.listeners.slice();
    for (var i = 0; i < list.length; i++) {
      var entry = list[i];
      if (entry.type !== ev.type) continue;
      if (entry.once) {
        slot.listeners = slot.listeners.filter(
          function (e2) { return e2 !== entry; });
      }
      try {
        if (typeof entry.fn === "function") {
          entry.fn.call(obj, ev);
        } else if (entry.fn &&
                   typeof entry.fn.handleEvent ===
                     "function") {
          entry.fn.handleEvent(ev);
        }
      } catch (e) { /* listener errors stay local */ }
      if (ev.cancelBubble) break;
    }
    try {
      Object.defineProperty(ev, "currentTarget", {
        value: null, configurable: true, enumerable: true
      });
    } catch (e) {}
    return !ev.defaultPrevented;
  }
  function defEventMethods(proto, iface, slotFn) {
    defMethod(proto, "addEventListener",
      function (type, fn, options) {
        var slot = slotFn(this, "addEventListener");
        if (typeof fn !== "function" &&
            !(fn && typeof fn === "object" &&
              typeof fn.handleEvent === "function")) {
          return undefined;
        }
        var capture = !!(options && (options === true ||
          (typeof options === "object" &&
           options.capture)));
        var t = domString(type);
        for (var i = 0; i < slot.listeners.length; i++) {
          var e = slot.listeners[i];
          if (e.type === t && e.fn === fn &&
              e.capture === capture && !e.handler) {
            return undefined;
          }
        }
        slot.listeners.push({ type: t, fn: fn,
          capture: capture,
          once: !!(options &&
            typeof options === "object" && options.once),
          handler: false });
        return undefined;
      }, 2);
    defMethod(proto, "removeEventListener",
      function (type, fn, options) {
        var slot = slotFn(this, "removeEventListener");
        var capture = !!(options && (options === true ||
          (typeof options === "object" &&
           options.capture)));
        var t = domString(type);
        slot.listeners = slot.listeners.filter(
          function (e) {
            return !(e.type === t && e.fn === fn &&
                     e.capture === capture && !e.handler);
          });
        return undefined;
      }, 2);
    defMethod(proto, "dispatchEvent", function (ev) {
      var slot = slotFn(this, "dispatchEvent");
      if (!ev || typeof ev.type !== "string") {
        throw new TypeError(iface +
          ".dispatchEvent: argument is not an Event");
      }
      return fireEvent(this, slot, ev);
    }, 1);
  }
  function defHandler(proto, slotFn, prop) {
    var type = prop.slice(2);
    defAccessor(proto, prop,
      function () {
        var slot = slotFn(this, prop);
        return slot.handlers[prop] || null;
      },
      function (fn) {
        var slot = slotFn(this, prop);
        var old = slot.handlers[prop];
        if (old) {
          slot.listeners = slot.listeners.filter(
            function (e) {
              return !(e.handler && e.type === type);
            });
        }
        slot.handlers[prop] =
          typeof fn === "function" ? fn : null;
        if (slot.handlers[prop]) {
          slot.listeners.push({ type: type,
            fn: slot.handlers[prop], capture: false,
            once: false, handler: true });
        }
      });
  }
  function newSlot(extra) {
    var slot = { listeners: [], handlers: {} };
    if (extra) {
      Object.keys(extra).forEach(function (k) {
        slot[k] = extra[k];
      });
    }
    return slot;
  }
  function slotGetter(slots, iface) {
    return function (obj, member) {
      var slot = slots.get(obj);
      if (!slot) throw brandError(iface, member);
      return slot;
    };
  }
  // Simple illegal-ctor interface with getter fields.
  function fieldInterface(name, fields, parentProto,
                          parentCtor, extra) {
    var proto = Object.create(parentProto ||
      Object.prototype);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor = illegalCtor(name, proto);
    if (parentCtor) chainCtor(ctor, parentCtor);
    else fixHasInstance(ctor);
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor, slots: slots,
      slot: slotFn,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, newSlot(values));
        return obj;
      },
      extra: extra
    };
  }
  var EventTargetProto =
    typeof G.EventTarget === "function"
      ? G.EventTarget.prototype : Object.prototype;
  function eventTargetInterface(name, fields) {
    var iface = fieldInterface(name, fields,
      EventTargetProto, G.EventTarget);
    defEventMethods(iface.proto, name, iface.slot);
    return iface;
  }

  // Shared family helpers for later rounds (R16
  // file_payment_family.js imports these instead of
  // duplicating ~450 lines; cumulative prelude size
  // in tok-js is a real budget — react_proof timed
  // out when R16 duplicated them).
  Object.defineProperty(G, "__plutoFamilyHelpers", {
    value: {
      defGlobal: defGlobal, setTag: setTag,
      finishCtor: finishCtor, illegalCtor: illegalCtor,
      defGetter: defGetter, defAccessor: defAccessor,
      defMethod: defMethod, defConst: defConst,
      domError: domError, domString: domString,
      requireNew: requireNew, brandError: brandError,
      protoIncludes: protoIncludes,
      fixHasInstance: fixHasInstance,
      chainCtor: chainCtor, queueTask: queueTask,
      fireEvent: fireEvent,
      defEventMethods: defEventMethods,
      defHandler: defHandler, newSlot: newSlot,
      slotGetter: slotGetter,
      EventTargetProto: EventTargetProto
    },
    writable: true, configurable: true
  });

  var nav = null;
  try { nav = G.navigator || null; } catch (e) {}
  if (!nav || typeof nav !== "object") return;

  // Capture native navigator surface before reshaping.
  function ownDesc(obj, name) {
    return Object.getOwnPropertyDescriptor(obj, name);
  }
  function captureValue(name) {
    var desc = ownDesc(nav, name);
    if (!desc) return undefined;
    if ("value" in desc) return desc.value;
    if (desc.get) {
      try { return desc.get.call(nav); }
      catch (e) { return undefined; }
    }
    return undefined;
  }
  function captureGetter(name) {
    var desc = ownDesc(nav, name);
    if (desc && desc.get) return desc.get;
    var value = captureValue(name);
    return function () { return value; };
  }
  var nativePermissions = captureValue("permissions");
  var nativeQuery = nativePermissions &&
    typeof nativePermissions.query === "function"
    ? nativePermissions.query : null;
  var nativeStorage = captureValue("storage");
  var nativeUserActivation =
    captureValue("userActivation");
  var nativeSendBeacon = captureValue("sendBeacon");
  var getUserAgent = captureGetter("userAgent");
  var getLanguage = captureGetter("language");
  var getLanguages = captureGetter("languages");
  var getOnLine = captureGetter("onLine");
  var getCores = captureGetter("hardwareConcurrency");
  var platformValue = captureValue("platform") ||
    "Linux x86_64";
  var vendorValue = captureValue("vendor") || "";

  // ---------- Permissions / PermissionStatus ----------
  // Registry names (W3C Permissions + shipped Chrome
  // names). Every name Pluto cannot grant reports
  // "denied" (see header); persistent-storage is the
  // one backend-backed name.
  var PERMISSION_NAMES = ["accelerometer",
    "ambient-light-sensor", "background-sync",
    "bluetooth", "camera", "clipboard-read",
    "clipboard-write", "display-capture", "geolocation",
    "gyroscope", "idle-detection", "local-fonts",
    "magnetometer", "microphone", "midi", "nfc",
    "notifications", "payment-handler",
    "periodic-background-sync", "persistent-storage",
    "push", "screen-wake-lock", "speaker-selection",
    "storage-access", "window-management",
    "xr-spatial-tracking"];
  var permissionStatusSlots = new WeakMap();
  var PermissionStatusProto =
    Object.create(EventTargetProto);
  var PermissionStatusCtor = illegalCtor(
    "PermissionStatus", PermissionStatusProto);
  chainCtor(PermissionStatusCtor, G.EventTarget);
  var permissionStatusSlot = slotGetter(
    permissionStatusSlots, "PermissionStatus");
  defGetter(PermissionStatusProto, "name", function () {
    return permissionStatusSlot(this, "name").name;
  });
  defGetter(PermissionStatusProto, "state", function () {
    var slot = permissionStatusSlot(this, "state");
    if (slot.nativeStatus) {
      try { return slot.nativeStatus.state; }
      catch (e) { /* fall through */ }
    }
    return slot.state;
  });
  defHandler(PermissionStatusProto,
    permissionStatusSlot, "onchange");
  defEventMethods(PermissionStatusProto,
    "PermissionStatus", permissionStatusSlot);
  defGlobal("PermissionStatus", PermissionStatusCtor);
  var livePermissionStatuses = [];
  function makePermissionStatus(name, nativeStatus) {
    var obj = Object.create(PermissionStatusProto);
    var slot = newSlot({
      name: name,
      // Stage 5b: clipboard has a real host backend
      // (registry.hostCompletion), so it reports granted
      // instead of the old deferred "denied".
      state: name === "persistent-storage" ? "prompt"
        : (name === "clipboard-read" ||
           name === "clipboard-write") ? "granted"
        : "denied",
      nativeStatus: nativeStatus || null
    });
    permissionStatusSlots.set(obj, slot);
    livePermissionStatuses.push(obj);
    if (nativeStatus) {
      try {
        nativeStatus.onchange = function () {
          fireEvent(obj, slot, new G.Event("change"));
        };
      } catch (e) { /* native status locked */ }
    }
    return obj;
  }
  var PermissionsProto = Object.create(Object.prototype);
  var PermissionsCtor = illegalCtor("Permissions",
    PermissionsProto);
  fixHasInstance(PermissionsCtor);
  var permissionsSlots = new WeakMap();
  var permissionsSlot = slotGetter(permissionsSlots,
    "Permissions");
  defMethod(PermissionsProto, "query",
    function (descriptor) {
      permissionsSlot(this, "query");
      if (!descriptor ||
          typeof descriptor !== "object") {
        throw new TypeError("permissions.query: " +
          "descriptor must be an object");
      }
      var name = domString(descriptor.name);
      if (PERMISSION_NAMES.indexOf(name) < 0) {
        throw new TypeError("permissions.query: " +
          "unknown permission name '" + name + "'");
      }
      if (name !== "persistent-storage" ||
          !nativeQuery) {
        return Promise.resolve(
          makePermissionStatus(name, null));
      }
      var nativePromise;
      try {
        nativePromise = nativeQuery.call(
          nativePermissions, { name: name });
      } catch (e) {
        return Promise.resolve(
          makePermissionStatus(name, null));
      }
      return Promise.resolve(nativePromise).then(
        function (nativeStatus) {
          return makePermissionStatus(name,
            nativeStatus);
        }, function () {
          return makePermissionStatus(name, null);
        });
    }, 1);
  defGlobal("Permissions", PermissionsCtor);
  var permissionsInstance =
    Object.create(PermissionsProto);
  permissionsSlots.set(permissionsInstance, newSlot({}));

  // ---------- StorageManager (adopt native) ----------
  // css_obs defined the ctor + a proto manager whose
  // persist() always resolved false, shadowed by the
  // native own object. The family singleton delegates
  // to the native backend object so persist() really
  // grants persistent-storage in both engines.
  var StorageManagerProto;
  var StorageManagerCtor;
  if (typeof G.StorageManager === "function" &&
      G.StorageManager.prototype) {
    StorageManagerCtor = G.StorageManager;
    StorageManagerProto = StorageManagerCtor.prototype;
  } else {
    StorageManagerProto =
      Object.create(Object.prototype);
    StorageManagerCtor = illegalCtor("StorageManager",
      StorageManagerProto);
    defGlobal("StorageManager", StorageManagerCtor);
  }
  var storageSlots = new WeakMap();
  var storageSlot = slotGetter(storageSlots,
    "StorageManager");
  ["estimate", "persisted", "persist"].forEach(
    function (name) {
      defMethod(StorageManagerProto, name, function () {
        storageSlot(this, name);
        if (nativeStorage &&
            typeof nativeStorage[name] === "function") {
          return nativeStorage[name].apply(
            nativeStorage, arguments);
        }
        return Promise.resolve(
          name === "estimate"
            ? { usage: 0, quota: 0 } : false);
      }, 0);
    });
  defMethod(StorageManagerProto, "getDirectory",
    function () {
      storageSlot(this, "getDirectory");
      return Promise.reject(domError(
        "NotSupportedError",
        "origin private file system is not available " +
        "in this build"));
    }, 0);
  var storageInstance =
    Object.create(StorageManagerProto);
  storageSlots.set(storageInstance, newSlot({}));

  // ---------- Geolocation ----------
  var coordsIface = fieldInterface(
    "GeolocationCoordinates",
    ["latitude", "longitude", "altitude", "accuracy",
     "altitudeAccuracy", "heading", "speed"]);
  defMethod(coordsIface.proto, "toJSON", function () {
    var slot = coordsIface.slot(this, "toJSON");
    return {
      latitude: slot.latitude,
      longitude: slot.longitude,
      altitude: slot.altitude, accuracy: slot.accuracy,
      altitudeAccuracy: slot.altitudeAccuracy,
      heading: slot.heading, speed: slot.speed
    };
  }, 0);
  var positionIface = fieldInterface(
    "GeolocationPosition", ["coords", "timestamp"]);
  defMethod(positionIface.proto, "toJSON", function () {
    var slot = positionIface.slot(this, "toJSON");
    return {
      coords: slot.coords && slot.coords.toJSON
        ? slot.coords.toJSON() : slot.coords,
      timestamp: slot.timestamp
    };
  }, 0);
  var positionErrorIface = fieldInterface(
    "GeolocationPositionError", ["code", "message"]);
  // Compat: the old plain-object stub carried
  // name="NotAllowedError" and page/test code reads
  // it; keep it as a getter (non-spec extra).
  defGetter(positionErrorIface.proto, "name",
    function () {
      positionErrorIface.slot(this, "name");
      return "NotAllowedError";
    });
  [["PERMISSION_DENIED", 1],
   ["POSITION_UNAVAILABLE", 2], ["TIMEOUT", 3]
  ].forEach(function (pair) {
    defConst(positionErrorIface.ctor, pair[0], pair[1]);
    defConst(positionErrorIface.proto, pair[0], pair[1]);
  });
  var GEO_MESSAGE = "geolocation is not available " +
    "in this build (no location provider)";
  var GeolocationProto = Object.create(Object.prototype);
  var GeolocationCtor = illegalCtor("Geolocation",
    GeolocationProto);
  fixHasInstance(GeolocationCtor);
  var geolocationSlots = new WeakMap();
  var geolocationSlot = slotGetter(geolocationSlots,
    "Geolocation");
  var nextWatchId = 1;
  var liveWatches = {};
  function geoValidate(success, error, options) {
    if (typeof success !== "function") {
      throw new TypeError("Failed to execute " +
        "'getCurrentPosition' on 'Geolocation': " +
        "parameter 1 is not of type 'Function'.");
    }
    if (error !== undefined && error !== null &&
        typeof error !== "function") {
      throw new TypeError("Failed to execute " +
        "'getCurrentPosition' on 'Geolocation': " +
        "parameter 2 is not of type 'Function'.");
    }
    if (options !== undefined &&
        (options === null ||
         typeof options !== "object")) {
      throw new TypeError("Failed to execute " +
        "'getCurrentPosition' on 'Geolocation': " +
        "parameter 3 is not of type 'object'.");
    }
  }
  function geoFail(error) {
    if (typeof error !== "function") return;
    queueTask(function () {
      try {
        error(positionErrorIface.make({
          code: 1, message: GEO_MESSAGE
        }));
      } catch (e) { /* callback errors stay local */ }
    });
  }
  defMethod(GeolocationProto, "getCurrentPosition",
    function (success, error, options) {
      geolocationSlot(this, "getCurrentPosition");
      geoValidate(success, error, options);
      geoFail(error);
      return undefined;
    }, 1);
  defMethod(GeolocationProto, "watchPosition",
    function (success, error, options) {
      geolocationSlot(this, "watchPosition");
      geoValidate(success, error, options);
      var id = nextWatchId++;
      liveWatches[id] = true;
      geoFail(error);
      return id;
    }, 1);
  defMethod(GeolocationProto, "clearWatch",
    function (id) {
      geolocationSlot(this, "clearWatch");
      delete liveWatches[toLong(id)];
      return undefined;
    }, 1);
  defGlobal("Geolocation", GeolocationCtor);
  var geolocationInstance =
    Object.create(GeolocationProto);
  geolocationSlots.set(geolocationInstance, newSlot({}));

  // ---------- Notification ----------
  var notificationSlots = new WeakMap();
  var NotificationProto = Object.create(EventTargetProto);
  var notificationSlot = slotGetter(notificationSlots,
    "Notification");
  var NotificationCtor = function Notification(title,
                                               options) {
    requireNew(this, NotificationCtor, "Notification");
    if (arguments.length < 1) {
      throw new TypeError("Failed to construct " +
        "'Notification': 1 argument required, but " +
        "only 0 present.");
    }
    var opts = options === undefined ? {} : options;
    if (opts === null || typeof opts !== "object") {
      throw new TypeError("Failed to construct " +
        "'Notification': parameter 2 is not of " +
        "type 'object'.");
    }
    var dir = opts.dir === undefined ? "auto"
      : domString(opts.dir);
    if (["auto", "ltr", "rtl"].indexOf(dir) < 0) {
      throw new TypeError("Failed to construct " +
        "'Notification': The provided value '" + dir +
        "' is not a valid enum value of type " +
        "NotificationDirection.");
    }
    if (opts.silent && opts.vibrate !== undefined) {
      throw new TypeError("Failed to construct " +
        "'Notification': Silent notifications must " +
        "not specify vibration patterns.");
    }
    var data = null;
    if (opts.data !== undefined) {
      try {
        data = typeof G.structuredClone === "function"
          ? G.structuredClone(opts.data) : opts.data;
      } catch (e) {
        throw domError("DataCloneError",
          "notification data could not be cloned");
      }
    }
    var slot = newSlot({
      title: domString(title), dir: dir,
      lang: opts.lang === undefined ? ""
        : domString(opts.lang),
      body: opts.body === undefined ? ""
        : domString(opts.body),
      tag: opts.tag === undefined ? ""
        : domString(opts.tag),
      icon: opts.icon === undefined ? ""
        : domString(opts.icon),
      badge: opts.badge === undefined ? ""
        : domString(opts.badge),
      image: opts.image === undefined ? ""
        : domString(opts.image),
      data: data,
      vibrate: opts.vibrate === undefined ? []
        : (Array.isArray(opts.vibrate)
          ? opts.vibrate.map(function (v) {
              return toUint32(v);
            }) : [toUint32(opts.vibrate)]),
      timestamp: opts.timestamp === undefined
        ? Date.now() : toDouble(opts.timestamp),
      renotify: !!opts.renotify,
      silent: !!opts.silent,
      requireInteraction: !!opts.requireInteraction,
      actions: []
    });
    notificationSlots.set(this, slot);
    // Permission is denied and there is no backend:
    // the notification is never shown; queue error.
    var self = this;
    queueTask(function () {
      fireEvent(self, slot, new G.Event("error"));
    });
    return this;
  };
  ["title", "dir", "lang", "body", "tag", "icon",
   "badge", "image", "data", "timestamp", "renotify",
   "silent", "requireInteraction"].forEach(
    function (field) {
      defGetter(NotificationProto, field, function () {
        return notificationSlot(this, field)[field];
      });
    });
  defGetter(NotificationProto, "vibrate", function () {
    return notificationSlot(this, "vibrate")
      .vibrate.slice();
  });
  defGetter(NotificationProto, "actions", function () {
    notificationSlot(this, "actions");
    return [];
  });
  ["onclick", "onshow", "onerror", "onclose"].forEach(
    function (prop) {
      defHandler(NotificationProto, notificationSlot,
        prop);
    });
  defMethod(NotificationProto, "close", function () {
    notificationSlot(this, "close");
    return undefined;
  }, 0);
  defEventMethods(NotificationProto, "Notification",
    notificationSlot);
  finishCtor(NotificationCtor, "Notification", 1,
    NotificationProto);
  chainCtor(NotificationCtor, G.EventTarget);
  defGetter(NotificationCtor, "permission",
    function () { return "denied"; });
  defGetter(NotificationCtor, "maxActions",
    function () { return 0; });
  defMethod(NotificationCtor, "requestPermission",
    function (callback) {
      if (callback !== undefined &&
          typeof callback !== "function") {
        throw new TypeError("Failed to execute " +
          "'requestPermission' on 'Notification': " +
          "parameter 1 is not of type 'Function'.");
      }
      var promise = Promise.resolve("denied");
      if (typeof callback === "function") {
        promise.then(function (result) {
          try { callback(result); } catch (e) {}
        });
      }
      return promise;
    }, 0);
  defGlobal("Notification", NotificationCtor);

  // ---------- MediaDevices ----------
  var mediaDeviceInfoIface = fieldInterface(
    "MediaDeviceInfo",
    ["deviceId", "kind", "label", "groupId"]);
  defMethod(mediaDeviceInfoIface.proto, "toJSON",
    function () {
      var slot = mediaDeviceInfoIface.slot(this,
        "toJSON");
      return {
        deviceId: slot.deviceId, kind: slot.kind,
        label: slot.label, groupId: slot.groupId
      };
    }, 0);
  var inputDeviceInfoIface = fieldInterface(
    "InputDeviceInfo", [],
    mediaDeviceInfoIface.proto,
    mediaDeviceInfoIface.ctor);
  defMethod(inputDeviceInfoIface.proto,
    "getCapabilities", function () {
      mediaDeviceInfoIface.slot(this, "getCapabilities");
      return {};
    }, 0);
  var MediaDevicesProto =
    Object.create(EventTargetProto);
  var MediaDevicesCtor = illegalCtor("MediaDevices",
    MediaDevicesProto);
  chainCtor(MediaDevicesCtor, G.EventTarget);
  var mediaDevicesSlots = new WeakMap();
  var mediaDevicesSlot = slotGetter(mediaDevicesSlots,
    "MediaDevices");
  defMethod(MediaDevicesProto, "enumerateDevices",
    function () {
      mediaDevicesSlot(this, "enumerateDevices");
      return Promise.resolve([]);
    }, 0);
  defMethod(MediaDevicesProto,
    "getSupportedConstraints", function () {
      mediaDevicesSlot(this, "getSupportedConstraints");
      return {};
    }, 0);
  defMethod(MediaDevicesProto, "getUserMedia",
    function (constraints) {
      mediaDevicesSlot(this, "getUserMedia");
      if (!constraints ||
          typeof constraints !== "object" ||
          (!constraints.audio && !constraints.video)) {
        return Promise.reject(new TypeError(
          "Failed to execute 'getUserMedia' on " +
          "'MediaDevices': At least one of audio " +
          "and video must be requested."));
      }
      return Promise.reject(domError("NotAllowedError",
        "camera/microphone capture is not available " +
        "in this build (no capture device or " +
        "permission)"));
    }, 0);
  defMethod(MediaDevicesProto, "getDisplayMedia",
    function (options) {
      mediaDevicesSlot(this, "getDisplayMedia");
      if (options !== undefined &&
          (options === null ||
           typeof options !== "object")) {
        return Promise.reject(new TypeError(
          "Failed to execute 'getDisplayMedia' on " +
          "'MediaDevices': parameter 1 is not of " +
          "type 'object'."));
      }
      return Promise.reject(domError("NotAllowedError",
        "display capture is not available in this " +
        "build (no capture device or permission)"));
    }, 0);
  defMethod(MediaDevicesProto, "selectAudioOutput",
    function () {
      mediaDevicesSlot(this, "selectAudioOutput");
      return Promise.reject(domError("NotAllowedError",
        "audio output selection is not available " +
        "in this build"));
    }, 0);
  defHandler(MediaDevicesProto, mediaDevicesSlot,
    "ondevicechange");
  defEventMethods(MediaDevicesProto, "MediaDevices",
    mediaDevicesSlot);
  defGlobal("MediaDevices", MediaDevicesCtor);
  var mediaDevicesInstance =
    Object.create(MediaDevicesProto);
  mediaDevicesSlots.set(mediaDevicesInstance,
    newSlot({}));

  // ---------- Gamepad / Battery / Network ----------
  var gamepadButtonIface = fieldInterface(
    "GamepadButton", ["pressed", "touched", "value"]);
  var gamepadIface = fieldInterface("Gamepad",
    ["id", "index", "connected", "timestamp",
     "mapping", "axes", "buttons"]);
  var batteryIface = eventTargetInterface(
    "BatteryManager",
    ["charging", "chargingTime", "dischargingTime",
     "level"]);
  ["onchargingchange", "onchargingtimechange",
   "ondischargingtimechange", "onlevelchange"].forEach(
    function (prop) {
      defHandler(batteryIface.proto, batteryIface.slot,
        prop);
    });
  var networkIface = eventTargetInterface(
    "NetworkInformation",
    ["type", "effectiveType", "downlinkMax",
     "downlink", "rtt", "saveData"]);
  defHandler(networkIface.proto, networkIface.slot,
    "onchange");
  var connectionInstance = networkIface.make({
    type: "unknown", effectiveType: "4g",
    downlinkMax: Infinity, downlink: 10, rtt: 50,
    saveData: false
  });
  // Stage 1C: NetworkInformation name hidden with
  // navigator.connection (fake values, Firefox shape).
  deleteGlobals(["NetworkInformation"]);
  void connectionInstance;

  // ---------- WakeLock ----------
  var wakeLockSentinelIface = eventTargetInterface(
    "WakeLockSentinel", ["type", "released"]);
  defHandler(wakeLockSentinelIface.proto,
    wakeLockSentinelIface.slot, "onrelease");
  defMethod(wakeLockSentinelIface.proto, "release",
    function () {
      var slot = wakeLockSentinelIface.slot(this,
        "release");
      if (!slot.released) {
        slot.released = true;
        var self = this;
        queueTask(function () {
          fireEvent(self, slot, new G.Event("release"));
        });
      }
      return Promise.resolve(undefined);
    }, 0);
  var WakeLockProto = Object.create(Object.prototype);
  var WakeLockCtor = illegalCtor("WakeLock",
    WakeLockProto);
  fixHasInstance(WakeLockCtor);
  var wakeLockSlots = new WeakMap();
  var wakeLockSlot = slotGetter(wakeLockSlots,
    "WakeLock");
  defMethod(WakeLockProto, "request", function (type) {
    wakeLockSlot(this, "request");
    var kind = type === undefined ? "screen"
      : domString(type);
    if (kind !== "screen") {
      return Promise.reject(new TypeError(
        "Failed to execute 'request' on 'WakeLock': " +
        "The provided value '" + kind + "' is not a " +
        "valid enum value of type WakeLockType."));
    }
    return Promise.reject(domError("NotAllowedError",
      "screen wake lock is not available in this " +
      "build"));
  }, 0);
  defGlobal("WakeLock", WakeLockCtor);
  var wakeLockInstance = Object.create(WakeLockProto);
  wakeLockSlots.set(wakeLockInstance, newSlot({}));

  // ---------- NavigatorUAData ----------
  // Stage 1D identity coherence: every identity surface
  // derives LIVE from the claimed userAgent string (the
  // same per-origin decision the wire makes), so a Chrome
  // claim (mode / override / google.com exception), a
  // Firefox claim and a Pluto claim each present the
  // matching JS identity. Firefox implements no UA-CH:
  // navigator.userAgentData reads undefined under a
  // Firefox UA, never a Pluto-branded object.
  function uaString() {
    try { return String(getUserAgent.call(nav) || ""); }
    catch (e) { return ""; }
  }
  function isFirefoxUa() {
    var ua = uaString();
    return /Firefox\/\d/.test(ua) &&
      !/Chrome\/\d|CriOS\/\d|Edg\/\d/.test(ua);
  }
  function isChromeUa() {
    return /Chrome\/\d|CriOS\/\d|Edg\/\d/.test(uaString());
  }
  // UA-CH exists exactly for Chromium (desktop/Android
  // Chrome, Edge) and Pluto claims. Firefox, Safari/
  // WebKit, CriOS and FxiOS (WebKit underneath on iOS)
  // implement no userAgentData — matching the wire,
  // where those profiles send no Sec-CH-UA*.
  function hasUserAgentData() {
    return /Chrome\/\d|Edg\/\d|Pluto\//.test(uaString());
  }
  // The real full version from the claimed UA itself,
  // never the old fabricated "0.0.0.0". ([0-9.] not
  // [\d.]: the tok-js regex engine stops at the dot
  // inside a \d class — differential-proven.)
  function uaFullVersion() {
    var ua = uaString();
    var m = /Edg\/([0-9.]+)/.exec(ua) ||
      /Chrome\/([0-9.]+)/.exec(ua) ||
      /CriOS\/([0-9.]+)/.exec(ua) ||
      /Pluto\/([0-9.]+)/.exec(ua);
    return m ? m[1] : "0";
  }
  function uaBrands() {
    var ua = uaString();
    var chrome = /Chrome\/(\d+)/.exec(ua) ||
      /CriOS\/(\d+)/.exec(ua);
    var edge = /Edg\/(\d+)/.exec(ua);
    var brands;
    if (edge) {
      brands = [
        { brand: "Chromium", version: edge[1] },
        { brand: "Microsoft Edge", version: edge[1] },
        { brand: "Not-A.Brand", version: "99" }];
    } else if (chrome) {
      brands = [
        { brand: "Chromium", version: chrome[1] },
        { brand: "Google Chrome", version: chrome[1] },
        { brand: "Not-A.Brand", version: "99" }];
    } else {
      var pluto = /Pluto\/([0-9.]+)/.exec(ua);
      brands = [
        { brand: "Pluto",
          version: pluto ? pluto[1].split(".")[0] : "0" },
        { brand: "Not-A.Brand", version: "99" }];
    }
    brands.forEach(function (b) {
      try { Object.freeze(b); } catch (e) {}
    });
    try { Object.freeze(brands); } catch (e) {}
    return brands;
  }
  function uaPlatform() {
    // Derived from the claimed UA (matching the wire
    // Sec-CH-UA-Platform for Chromium profiles), not the
    // install-time platform capture: a Windows/Android
    // claim must not report "Linux" here. Pluto claims
    // the build platform.
    var ua = uaString();
    if (/Windows NT/.test(ua)) return "Windows";
    if (/iPhone|iPad/.test(ua)) return "iOS";
    if (/Android/.test(ua)) return "Android";
    if (/Macintosh|Mac OS X/.test(ua)) return "macOS";
    if (/FreeBSD/.test(ua)) return "FreeBSD";
    if (/Linux|X11/.test(ua)) return "Linux";
    return String(platformValue).split(" ")[0] ||
      "Linux";
  }
  function uaMobile() {
    // Phone claims carry Mobile/iPhone; tablets report
    // false, matching Sec-CH-UA-Mobile ?0 for tablets.
    return /Mobile|iPhone/.test(uaString());
  }
  var NavigatorUADataProto =
    Object.create(Object.prototype);
  var NavigatorUADataCtor = illegalCtor(
    "NavigatorUAData", NavigatorUADataProto);
  fixHasInstance(NavigatorUADataCtor);
  var uaDataSlots = new WeakMap();
  var uaDataSlot = slotGetter(uaDataSlots,
    "NavigatorUAData");
  defGetter(NavigatorUADataProto, "brands", function () {
    uaDataSlot(this, "brands");
    return uaBrands();
  });
  defGetter(NavigatorUADataProto, "mobile", function () {
    uaDataSlot(this, "mobile");
    return uaMobile();
  });
  defGetter(NavigatorUADataProto, "platform",
    function () {
      uaDataSlot(this, "platform");
      return uaPlatform();
    });
  defMethod(NavigatorUADataProto,
    "getHighEntropyValues", function (hints) {
      uaDataSlot(this, "getHighEntropyValues");
      if (!hints || typeof hints.length !== "number" ||
          typeof hints === "string") {
        return Promise.reject(new TypeError(
          "Failed to execute 'getHighEntropyValues' " +
          "on 'NavigatorUAData': parameter 1 is not " +
          "a sequence."));
      }
      var brands = uaBrands();
      var out = {
        brands: brands, mobile: uaMobile(),
        platform: uaPlatform()
      };
      for (var i = 0; i < hints.length; i++) {
        var hint = domString(hints[i]);
        if (hint === "architecture") {
          out.architecture = "x86";
        } else if (hint === "bitness") {
          out.bitness = "64";
        } else if (hint === "model") {
          out.model = "";
        } else if (hint === "platformVersion") {
          out.platformVersion = "";
        } else if (hint === "uaFullVersion") {
          out.uaFullVersion = uaFullVersion();
        } else if (hint === "fullVersionList") {
          var full = uaFullVersion();
          out.fullVersionList = brands.map(
            function (b) {
              return { brand: b.brand,
                version: b.brand === "Not-A.Brand"
                  ? "99.0.0.0" : full };
            });
        } else if (hint === "wow64") {
          out.wow64 = false;
        } else if (hint === "formFactors") {
          out.formFactors = [uaMobile()
            ? "Mobile" : "Desktop"];
        }
      }
      return Promise.resolve(out);
    }, 1);
  defMethod(NavigatorUADataProto, "toJSON", function () {
    uaDataSlot(this, "toJSON");
    return {
      brands: uaBrands(), mobile: uaMobile(),
      platform: uaPlatform()
    };
  }, 0);
  defGlobal("NavigatorUAData", NavigatorUADataCtor);
  var uaDataInstance =
    Object.create(NavigatorUADataProto);
  uaDataSlots.set(uaDataInstance, newSlot({}));

  // ---------- PluginArray / MimeTypeArray ----------
  // Stage 1D: Pluto has no plugins and no PDF viewer, so
  // navigator.plugins / mimeTypes are EMPTY array-likes
  // with the real interface shape (length 0, item() /
  // namedItem() -> null, refresh() on PluginArray,
  // iterable) and pdfViewerEnabled stays false — present
  // so feature-detection (`navigator.plugins.length`)
  // does not throw, never populated with fake PDF
  // plugins. Window-Navigator only (installed pageShape
  // below); the constructors exist with illegal-
  // constructor semantics like the other interfaces.
  function emptyPluginLike(name, withRefresh) {
    var proto = Object.create(Object.prototype);
    var ctor = illegalCtor(name, proto);
    fixHasInstance(ctor);
    var slots = new WeakMap();
    var slot = slotGetter(slots, name);
    defGetter(proto, "length", function () {
      slot(this, "length");
      return 0;
    });
    defMethod(proto, "item", function () {
      slot(this, "item");
      return null;
    }, 1);
    defMethod(proto, "namedItem", function () {
      slot(this, "namedItem");
      return null;
    }, 1);
    if (withRefresh) {
      defMethod(proto, "refresh", function () {
        slot(this, "refresh");
        return undefined;
      }, 0);
    }
    try {
      Object.defineProperty(proto, Symbol.iterator, {
        value: function () {
          slot(this, "Symbol.iterator");
          return {
            next: function () {
              return { value: undefined, done: true };
            }
          };
        },
        writable: true, configurable: true
      });
    } catch (e) { /* no Symbol.iterator host */ }
    defGlobal(name, ctor);
    var instance = Object.create(proto);
    slots.set(instance, newSlot({}));
    return instance;
  }
  var pluginsInstance =
    emptyPluginLike("PluginArray", true);
  var mimeTypesInstance =
    emptyPluginLike("MimeTypeArray", false);
  // Plugin / MimeType interfaces exist (empty arrays
  // contain none, but the names are part of the surface
  // feature-detection reads).
  ["Plugin", "MimeType"].forEach(function (name) {
    var proto = Object.create(Object.prototype);
    var ctor = illegalCtor(name, proto);
    fixHasInstance(ctor);
    defGlobal(name, ctor);
  });

  // ---------- Credentials (shape only; R16 depth) --
  var credentialSlots = new WeakMap();
  var CredentialProto = Object.create(Object.prototype);
  var CredentialCtor = illegalCtor("Credential",
    CredentialProto);
  fixHasInstance(CredentialCtor);
  var credentialSlot = slotGetter(credentialSlots,
    "Credential");
  defGetter(CredentialProto, "id", function () {
    return credentialSlot(this, "id").id;
  });
  defGetter(CredentialProto, "type", function () {
    return credentialSlot(this, "type").type;
  });
  defGlobal("Credential", CredentialCtor);
  function credentialCtor(name, type, required,
                          fields) {
    var proto = Object.create(CredentialProto);
    var ctor = function (init) {
      requireNew(this, ctor, name);
      if (!init || typeof init !== "object") {
        throw new TypeError("Failed to construct '" +
          name + "': parameter 1 is not of type " +
          "'object'.");
      }
      var slot = { type: type, id: "" };
      required.forEach(function (field) {
        if (init[field] === undefined) {
          throw new TypeError("Failed to construct '" +
            name + "': member " + field + " is " +
            "required.");
        }
      });
      fields.forEach(function (field) {
        slot[field] = init[field] === undefined
          ? (field === "iconURL" ? "" : "")
          : domString(init[field]);
      });
      slot.id = domString(init.id);
      credentialSlots.set(this, slot);
      return this;
    };
    fields.forEach(function (field) {
      if (field === "id") return;
      defGetter(proto, field, function () {
        return credentialSlot(this, field)[field];
      });
    });
    finishCtor(ctor, name, 1, proto);
    chainCtor(ctor, CredentialCtor);
    defGlobal(name, ctor);
    return ctor;
  }
  credentialCtor("PasswordCredential", "password",
    ["id", "password"],
    ["id", "password", "name", "iconURL"]);
  credentialCtor("FederatedCredential", "federated",
    ["id", "provider"],
    ["id", "provider", "name", "iconURL"]);
  var PublicKeyCredentialProto =
    Object.create(CredentialProto);
  var PublicKeyCredentialCtor = illegalCtor(
    "PublicKeyCredential", PublicKeyCredentialProto);
  chainCtor(PublicKeyCredentialCtor, CredentialCtor);
  ["response", "authenticatorAttachment"].forEach(
    function (field) {
      defGetter(PublicKeyCredentialProto, field,
        function () {
          return credentialSlot(this, field)[field];
        });
    });
  defMethod(PublicKeyCredentialProto,
    "getClientExtensionResults", function () {
      credentialSlot(this, "getClientExtensionResults");
      return {};
    }, 0);
  defMethod(PublicKeyCredentialCtor,
    "isUserVerifyingPlatformAuthenticatorAvailable",
    function () { return Promise.resolve(false); }, 0);
  defMethod(PublicKeyCredentialCtor,
    "isConditionalMediationAvailable",
    function () { return Promise.resolve(false); }, 0);
  defGlobal("PublicKeyCredential",
    PublicKeyCredentialCtor);
  var CredentialsContainerProto =
    Object.create(Object.prototype);
  var CredentialsContainerCtor = illegalCtor(
    "CredentialsContainer", CredentialsContainerProto);
  fixHasInstance(CredentialsContainerCtor);
  var credentialsSlots = new WeakMap();
  var credentialsSlot = slotGetter(credentialsSlots,
    "CredentialsContainer");
  ["get", "store", "create"].forEach(function (name) {
    defMethod(CredentialsContainerProto, name,
      function () {
        credentialsSlot(this, name);
        return Promise.reject(domError(
          "NotSupportedError",
          "credential management is not available " +
          "in this build"));
      }, name === "store" ? 1 : 0);
  });
  defMethod(CredentialsContainerProto,
    "preventSilentAccess", function () {
      credentialsSlot(this, "preventSilentAccess");
      return Promise.resolve(undefined);
    }, 0);
  defGlobal("CredentialsContainer",
    CredentialsContainerCtor);
  var credentialsInstance =
    Object.create(CredentialsContainerProto);
  credentialsSlots.set(credentialsInstance, newSlot({}));

  // ---------- UserActivation ----------
  var UserActivationProto =
    Object.create(Object.prototype);
  var UserActivationCtor = illegalCtor("UserActivation",
    UserActivationProto);
  fixHasInstance(UserActivationCtor);
  var userActivationSlots = new WeakMap();
  var userActivationSlot = slotGetter(
    userActivationSlots, "UserActivation");
  ["isActive", "hasBeenActive"].forEach(
    function (field) {
      defGetter(UserActivationProto, field, function () {
        userActivationSlot(this, field);
        if (nativeUserActivation) {
          try {
            return !!nativeUserActivation[field];
          } catch (e) { /* fall through */ }
        }
        return false;
      });
    });
  defGlobal("UserActivation", UserActivationCtor);
  var userActivationInstance =
    Object.create(UserActivationProto);
  userActivationSlots.set(userActivationInstance,
    newSlot({}));

  // ---------- Touch / TouchList ----------
  var touchSlots = new WeakMap();
  var TouchProto = Object.create(Object.prototype);
  var touchSlot = slotGetter(touchSlots, "Touch");
  var TouchCtor = function Touch(init) {
    requireNew(this, TouchCtor, "Touch");
    if (!init || typeof init !== "object") {
      throw new TypeError("Failed to construct " +
        "'Touch': parameter 1 is not of type " +
        "'object'.");
    }
    if (init.identifier === undefined) {
      throw new TypeError("Failed to construct " +
        "'Touch': member identifier is required.");
    }
    if (!init.target ||
        typeof init.target !== "object") {
      throw new TypeError("Failed to construct " +
        "'Touch': member target is required.");
    }
    function num(field, dflt) {
      return init[field] === undefined ? dflt
        : toDouble(init[field]);
    }
    touchSlots.set(this, {
      identifier: toLong(init.identifier),
      target: init.target,
      clientX: num("clientX", 0),
      clientY: num("clientY", 0),
      screenX: num("screenX", 0),
      screenY: num("screenY", 0),
      pageX: num("pageX", 0), pageY: num("pageY", 0),
      radiusX: num("radiusX", 0),
      radiusY: num("radiusY", 0),
      rotationAngle: num("rotationAngle", 0),
      force: num("force", 0),
      altitudeAngle: num("altitudeAngle", Math.PI / 2),
      azimuthAngle: num("azimuthAngle", 0),
      touchType: init.touchType === undefined
        ? "direct" : domString(init.touchType)
    });
    if (["direct", "stylus"].indexOf(
          touchSlots.get(this).touchType) < 0) {
      throw new TypeError("Failed to construct " +
        "'Touch': The provided value '" +
        touchSlots.get(this).touchType + "' is not " +
        "a valid enum value of type TouchType.");
    }
    return this;
  };
  ["identifier", "target", "clientX", "clientY",
   "screenX", "screenY", "pageX", "pageY", "radiusX",
   "radiusY", "rotationAngle", "force",
   "altitudeAngle", "azimuthAngle", "touchType"
  ].forEach(function (field) {
    defGetter(TouchProto, field, function () {
      return touchSlot(this, field)[field];
    });
  });
  finishCtor(TouchCtor, "Touch", 1, TouchProto);
  fixHasInstance(TouchCtor);
  defGlobal("Touch", TouchCtor);
  var TouchListProto = Object.create(Object.prototype);
  var TouchListCtor = illegalCtor("TouchList",
    TouchListProto);
  fixHasInstance(TouchListCtor);
  var touchListSlots = new WeakMap();
  var touchListSlot = slotGetter(touchListSlots,
    "TouchList");
  defGetter(TouchListProto, "length", function () {
    return touchListSlot(this, "length").items.length;
  });
  defMethod(TouchListProto, "item", function (index) {
    var items = touchListSlot(this, "item").items;
    var i = toUint32(index);
    return i < items.length ? items[i] : null;
  }, 1);
  try {
    Object.defineProperty(TouchListProto,
      Symbol.iterator, {
        value: function () {
          var items = touchListSlot(this,
            "Symbol.iterator").items;
          var index = 0;
          var iterator = {
            next: function () {
              if (index >= items.length) {
                return { value: undefined, done: true };
              }
              return { value: items[index++],
                       done: false };
            }
          };
          iterator[Symbol.iterator] = function () {
            return this;
          };
          return iterator;
        },
        writable: true, configurable: true
      });
  } catch (e) { /* locked */ }
  defGlobal("TouchList", TouchListCtor);
  function makeTouchList(items) {
    var obj = Object.create(TouchListProto);
    touchListSlots.set(obj, { items: items.slice() });
    items.forEach(function (item, i) {
      Object.defineProperty(obj, String(i), {
        value: item, enumerable: true,
        configurable: true
      });
    });
    return obj;
  }
  function toTouchList(value, field) {
    if (value === undefined) return makeTouchList([]);
    if (value && touchListSlots.get(value)) {
      return value;
    }
    if (!value || typeof value.length !== "number") {
      throw new TypeError("Failed to construct " +
        "'TouchEvent': " + field + " is not a " +
        "sequence.");
    }
    var items = [];
    for (var i = 0; i < value.length; i++) {
      if (!touchSlots.get(value[i])) {
        throw new TypeError("Failed to construct " +
          "'TouchEvent': " + field + " entries must " +
          "be Touch objects.");
      }
      items.push(value[i]);
    }
    return makeTouchList(items);
  }

  // ---------- event constructors ----------
  // Wrap the core ctors (events.rs / tok prelude /
  // api178 eventClass): validated init, spec chains,
  // slot-backed getters. Instances keep the core
  // prototype so host-dispatched events stay
  // instanceof.
  function wrapEventCtor(name, baseName, fields,
                         validate) {
    var original = G[name];
    if (typeof original !== "function" ||
        !original.prototype) return null;
    var proto = original.prototype;
    var base = typeof G[baseName] === "function"
      ? G[baseName] : G.Event;
    if (base && base.prototype &&
        Object.getPrototypeOf(proto) !== base.prototype) {
      try { Object.setPrototypeOf(proto, base.prototype); }
      catch (e) { /* locked */ }
    }
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor = function (type, init) {
      requireNew(this, ctor, name);
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct '" +
          name + "': 1 argument required, but only " +
          "0 present.");
      }
      var checked = validate(
        init && typeof init === "object" ? init : {});
      var ev = new original(type, checked.init);
      var thisProto = Object.getPrototypeOf(this);
      if (thisProto && thisProto !== proto) {
        try { Object.setPrototypeOf(ev, thisProto); }
        catch (e) { /* locked */ }
      }
      function apply(target) {
        slots.set(target, checked.fields);
        fields.forEach(function (field) {
          try { delete target[field]; } catch (e) {}
        });
      }
      apply(ev);
      if (this !== ev) {
        apply(this);
        ["type", "bubbles", "cancelable", "composed",
         "isTrusted", "eventPhase", "defaultPrevented",
         "timeStamp", "view", "detail"].forEach(
          function (field) {
            try {
              if (ev[field] !== undefined) {
                this[field] = ev[field];
              }
            } catch (e) { /* read-only field */ }
          }.bind(this));
      }
      return ev;
    };
    finishCtor(ctor, name, 1, proto);
    if (base) chainCtor(ctor, base);
    defGlobal(name, ctor);
    return ctor;
  }
  wrapEventCtor("TouchEvent", "UIEvent",
    ["touches", "targetTouches", "changedTouches",
     "altKey", "ctrlKey", "metaKey", "shiftKey"],
    function (init) {
      return {
        init: init,
        fields: {
          touches: toTouchList(init.touches, "touches"),
          targetTouches: toTouchList(
            init.targetTouches, "targetTouches"),
          changedTouches: toTouchList(
            init.changedTouches, "changedTouches"),
          altKey: !!init.altKey, ctrlKey: !!init.ctrlKey,
          metaKey: !!init.metaKey,
          shiftKey: !!init.shiftKey
        }
      };
    });
  wrapEventCtor("GamepadEvent", "Event", ["gamepad"],
    function (init) {
      if (!init.gamepad ||
          !gamepadIface.slots.get(init.gamepad)) {
        throw new TypeError("Failed to construct " +
          "'GamepadEvent': member gamepad is " +
          "required and must be a Gamepad.");
      }
      return { init: init,
               fields: { gamepad: init.gamepad } };
    });
  function nullableDouble(value) {
    return value === undefined || value === null
      ? null : toDouble(value);
  }
  var DeviceOrientationEventCtor = wrapEventCtor(
    "DeviceOrientationEvent", "Event",
    ["alpha", "beta", "gamma", "absolute"],
    function (init) {
      return {
        init: init,
        fields: {
          alpha: nullableDouble(init.alpha),
          beta: nullableDouble(init.beta),
          gamma: nullableDouble(init.gamma),
          absolute: !!init.absolute
        }
      };
    });
  function motionDict(value, fields) {
    if (value === undefined || value === null) {
      return null;
    }
    if (typeof value !== "object") {
      throw new TypeError("Failed to construct " +
        "'DeviceMotionEvent': parameter is not of " +
        "type 'object'.");
    }
    var out = {};
    fields.forEach(function (field) {
      out[field] = nullableDouble(value[field]);
    });
    return out;
  }
  var DeviceMotionEventCtor = wrapEventCtor(
    "DeviceMotionEvent", "Event",
    ["acceleration", "accelerationIncludingGravity",
     "rotationRate", "interval"],
    function (init) {
      return {
        init: init,
        fields: {
          acceleration: motionDict(init.acceleration,
            ["x", "y", "z"]),
          accelerationIncludingGravity: motionDict(
            init.accelerationIncludingGravity,
            ["x", "y", "z"]),
          rotationRate: motionDict(init.rotationRate,
            ["alpha", "beta", "gamma"]),
          interval: init.interval === undefined ? 0
            : toDouble(init.interval)
        }
      };
    });
  [DeviceOrientationEventCtor,
   DeviceMotionEventCtor].forEach(function (ctor) {
    if (!ctor) return;
    defMethod(ctor, "requestPermission", function () {
      return Promise.resolve("denied");
    }, 0);
  });

  // ---------- handler properties on host objects ----
  var hostHandlerSlots = new WeakMap();
  function hostHandlerSlot(obj) {
    var slot = hostHandlerSlots.get(obj);
    if (!slot) {
      slot = { handlers: {}, wrappers: {} };
      hostHandlerSlots.set(obj, slot);
    }
    return slot;
  }
  function defHostHandler(proto, prop, brandProtos,
                          iface) {
    var type = prop.slice(2);
    defAccessor(proto, prop,
      function () {
        var ok = brandProtos.some(function (p) {
          return p && protoIncludes(p, this);
        }.bind(this));
        if (!ok && this !== G) {
          throw brandError(iface, prop);
        }
        return hostHandlerSlot(this).handlers[prop] ||
          null;
      },
      function (fn) {
        var ok = brandProtos.some(function (p) {
          return p && protoIncludes(p, this);
        }.bind(this));
        if (!ok && this !== G) {
          throw brandError(iface, prop);
        }
        var slot = hostHandlerSlot(this);
        slot.handlers[prop] =
          typeof fn === "function" ? fn : null;
        if (slot.handlers[prop] &&
            !slot.wrappers[prop] &&
            typeof this.addEventListener ===
              "function") {
          var self = this;
          var wrapper = function (ev) {
            var handler =
              hostHandlerSlot(self).handlers[prop];
            if (handler) handler.call(self, ev);
          };
          slot.wrappers[prop] = wrapper;
          this.addEventListener(type, wrapper);
        }
      });
  }
  function queueEventOn(obj, type) {
    queueTask(function () {
      try {
        obj.dispatchEvent(new G.Event(type,
          { bubbles: true }));
      } catch (e) { /* no dispatch path */ }
    });
  }

  // ---------- Fullscreen / PointerLock ----------
  var DocumentProto = typeof G.Document === "function"
    ? G.Document.prototype : null;
  var ElementProto = typeof G.Element === "function"
    ? G.Element.prototype : null;
  if (isPage && DocumentProto && ElementProto) {
    function docBrand(self, member) {
      if (!protoIncludes(DocumentProto, self)) {
        throw brandError("Document", member);
      }
    }
    defGetter(DocumentProto, "fullscreenElement",
      function () {
        docBrand(this, "fullscreenElement");
        return null;
      });
    defGetter(DocumentProto, "fullscreenEnabled",
      function () {
        docBrand(this, "fullscreenEnabled");
        return false;
      });
    defGetter(DocumentProto, "pointerLockElement",
      function () {
        docBrand(this, "pointerLockElement");
        return null;
      });
    defMethod(DocumentProto, "exitFullscreen",
      function () {
        docBrand(this, "exitFullscreen");
        return Promise.resolve(undefined);
      }, 0);
    defMethod(DocumentProto, "exitPointerLock",
      function () {
        docBrand(this, "exitPointerLock");
        return undefined;
      }, 0);
    defMethod(ElementProto, "requestFullscreen",
      function (options) {
        if (!protoIncludes(ElementProto, this)) {
          throw brandError("Element",
            "requestFullscreen");
        }
        if (options !== undefined) {
          if (options === null ||
              typeof options !== "object") {
            return Promise.reject(new TypeError(
              "Failed to execute 'requestFullscreen' " +
              "on 'Element': parameter 1 is not of " +
              "type 'object'."));
          }
          if (options.navigationUI !== undefined) {
            var ui = domString(options.navigationUI);
            if (["auto", "show", "hide"].indexOf(ui) <
                0) {
              return Promise.reject(new TypeError(
                "Failed to execute " +
                "'requestFullscreen' on 'Element': " +
                "The provided value '" + ui + "' is " +
                "not a valid enum value of type " +
                "NavigationUI."));
            }
          }
        }
        queueEventOn(this, "fullscreenerror");
        return Promise.reject(domError(
          "NotSupportedError",
          "Fullscreen is not supported"));
      }, 0);
    defMethod(ElementProto, "requestPointerLock",
      function (options) {
        if (!protoIncludes(ElementProto, this)) {
          throw brandError("Element",
            "requestPointerLock");
        }
        if (options !== undefined &&
            (options === null ||
             typeof options !== "object")) {
          return Promise.reject(new TypeError(
            "Failed to execute 'requestPointerLock' " +
            "on 'Element': parameter 1 is not of " +
            "type 'object'."));
        }
        var doc = null;
        try { doc = G.document; } catch (e) {}
        if (doc) queueEventOn(doc, "pointerlockerror");
        return Promise.reject(domError(
          "NotSupportedError",
          "Pointer lock is not supported"));
      }, 0);
    ["onfullscreenchange", "onfullscreenerror",
     "onpointerlockchange", "onpointerlockerror",
     "ontouchstart", "ontouchmove", "ontouchend",
     "ontouchcancel"].forEach(function (prop) {
      defHostHandler(DocumentProto, prop,
        [DocumentProto], "Document");
      defHostHandler(ElementProto, prop,
        [ElementProto], "Element");
    });
    var WindowProto = typeof G.Window === "function"
      ? G.Window.prototype : null;
    if (WindowProto) {
      ["ongamepadconnected", "ongamepaddisconnected",
       "ondeviceorientation",
       "ondeviceorientationabsolute", "ondevicemotion",
       "ontouchstart", "ontouchmove", "ontouchend",
       "ontouchcancel"].forEach(function (prop) {
        defHostHandler(WindowProto, prop,
          [WindowProto], "Window");
      });
    }
  }

  // ---------- Navigator / WorkerNavigator ----------
  var languagesCache = null;
  function languagesValue() {
    // FrozenArray identity is stable while the host
    // language list is unchanged; a host language
    // change mints a fresh frozen array.
    var list = null;
    try { list = getLanguages.call(nav); }
    catch (e) {}
    if (!list || typeof list.length !== "number") {
      var lang = "en-US";
      try { lang = String(getLanguage.call(nav) ||
        lang); } catch (e) {}
      list = [lang];
    }
    var same = languagesCache &&
      languagesCache.length === list.length;
    if (same) {
      for (var i = 0; i < list.length; i++) {
        if (languagesCache[i] !== String(list[i])) {
          same = false;
          break;
        }
      }
    }
    if (!same) {
      languagesCache = [];
      for (var j = 0; j < list.length; j++) {
        languagesCache.push(String(list[j]));
      }
      try { Object.freeze(languagesCache); }
      catch (e) {}
    }
    return languagesCache;
  }
  function installNavigator(proto, iface, pageShape) {
    if (!proto) return;
    // Stage 1C: drop connection/deviceMemory getters
    // an earlier install may have left on this proto.
    try { delete proto.connection; } catch (e) {}
    try { delete proto.deviceMemory; } catch (e) {}
    function brand(self, member) {
      if (self !== nav) throw brandError(iface, member);
    }
    function getter(name, fn) {
      defGetter(proto, name, function () {
        brand(this, name);
        return fn();
      });
    }
    function method(name, fn, length) {
      defMethod(proto, name, function () {
        brand(this, name);
        return fn.apply(null, arguments);
      }, length);
    }
    getter("userAgent", function () {
      return String(getUserAgent.call(nav) || "");
    });
    getter("appVersion", function () {
      return String(getUserAgent.call(nav) || "")
        .replace(/^Mozilla\//, "");
    });
    getter("language", function () {
      return String(getLanguage.call(nav) || "en-US");
    });
    getter("languages", languagesValue);
    getter("onLine", function () {
      try { return !!getOnLine.call(nav); }
      catch (e) { return true; }
    });
    getter("platform", function () {
      // Live from the claimed UA, like vendor below: the
      // install-time capture is the default (Linux) profile,
      // so a per-origin flip (google.com -> Windows Chrome)
      // reported platform "Linux x86_64" under a Windows UA
      // (2026-12-23) — exactly the mismatch BotGuard checks.
      var ua = uaString();
      if (/Windows NT/.test(ua)) return "Win32";
      if (/iPhone/.test(ua)) return "iPhone";
      if (/iPad/.test(ua)) return "iPad";
      if (/Android/.test(ua)) return "Linux armv8l";
      if (/Macintosh|Mac OS X/.test(ua)) return "MacIntel";
      if (/FreeBSD/.test(ua)) return "FreeBSD amd64";
      return platformValue;
    });
    // Stage 1D: vendor derives live from the claimed UA
    // ("Google Inc." for a Chrome claim, "" for Pluto /
    // Firefox) instead of the install-time capture, so a
    // per-origin UA flip (google.com exception, override)
    // stays coherent. vendorValue is only the fallback
    // for a UA string that claims neither.
    getter("vendor", function () {
      if (isChromeUa()) return "Google Inc.";
      if (isFirefoxUa() || /Pluto\//.test(uaString()) ||
          /FxiOS\//.test(uaString())) {
        return "";
      }
      if (/Safari\/|AppleWebKit\//.test(uaString())) {
        return "Apple Computer, Inc.";
      }
      return vendorValue;
    });
    getter("hardwareConcurrency", function () {
      var cores = 0;
      try { cores = Number(getCores.call(nav)); }
      catch (e) {}
      return cores > 0 ? Math.trunc(cores) : 4;
    });
    // Stage 1C: deviceMemory hidden (was a fake 8).
    getter("maxTouchPoints", function () { return 0; });
    getter("cookieEnabled", function () { return true; });
    getter("webdriver", function () { return false; });
    getter("permissions", function () {
      return permissionsInstance;
    });
    getter("storage", function () {
      return storageInstance;
    });
    // Stage 1C: connection hidden (fake values).
    getter("credentials", function () {
      return credentialsInstance;
    });
    getter("userAgentData", function () {
      // Stage 1D: Firefox/Safari/CriOS/FxiOS claims ->
      // undefined (no UA-CH there); Chrome/Edge/Pluto
      // claims -> the object, whose brands/full versions
      // derive live above.
      return hasUserAgentData() ? uaDataInstance : undefined;
    });
    method("javaEnabled", function () { return false; },
      0);
    if (pageShape) {
      getter("appName", function () {
        return "Netscape";
      });
      getter("appCodeName", function () {
        return "Mozilla";
      });
      getter("product", function () { return "Gecko"; });
      getter("productSub", function () {
        return "20030107";
      });
      getter("vendorSub", function () { return ""; });
      getter("doNotTrack", function () { return null; });
      getter("pdfViewerEnabled", function () {
        return false;
      });
      // Stage 1D: empty PluginArray/MimeTypeArray (no
      // plugins, no PDF viewer — consistent with
      // pdfViewerEnabled false above).
      getter("plugins", function () {
        return pluginsInstance;
      });
      getter("mimeTypes", function () {
        return mimeTypesInstance;
      });
      getter("geolocation", function () {
        return geolocationInstance;
      });
      getter("mediaDevices", function () {
        return mediaDevicesInstance;
      });
      getter("wakeLock", function () {
        return wakeLockInstance;
      });
      getter("userActivation", function () {
        return userActivationInstance;
      });
      method("vibrate", function (pattern) {
        if (arguments.length < 1) {
          throw new TypeError("Failed to execute " +
            "'vibrate' on 'Navigator': 1 argument " +
            "required, but only 0 present.");
        }
        if (pattern && typeof pattern === "object" &&
            typeof pattern.length === "number") {
          for (var i = 0; i < pattern.length; i++) {
            toUint32(pattern[i]);
          }
        } else {
          toUint32(pattern);
        }
        return false;
      }, 1);
      method("canShare", function (data) {
        if (data === null ||
            (data !== undefined &&
             typeof data !== "object")) {
          throw new TypeError("Failed to execute " +
            "'canShare' on 'Navigator': parameter 1 " +
            "is not of type 'object'.");
        }
        return false;
      }, 0);
      method("share", function (data) {
        if (!data || typeof data !== "object") {
          return Promise.reject(new TypeError(
            "Failed to execute 'share' on " +
            "'Navigator': parameter 1 is not of " +
            "type 'object'."));
        }
        var hasTitle = data.title !== undefined;
        var hasText = data.text !== undefined;
        var hasUrl = data.url !== undefined;
        var hasFiles = data.files !== undefined &&
          data.files && data.files.length > 0;
        if (!hasTitle && !hasText && !hasUrl &&
            !hasFiles) {
          return Promise.reject(new TypeError(
            "Failed to execute 'share' on " +
            "'Navigator': Must be handling a user " +
            "gesture to perform a share request."));
        }
        if (hasUrl) {
          var urlText = domString(data.url);
          var valid = true;
          try { new G.URL(urlText, G.location.href); }
          catch (e) { valid = false; }
          if (!valid) {
            return Promise.reject(new TypeError(
              "Failed to execute 'share' on " +
              "'Navigator': Invalid URL '" + urlText +
              "'."));
          }
        }
        if (hasFiles) {
          return Promise.reject(new TypeError(
            "Failed to execute 'share' on " +
            "'Navigator': File sharing is not " +
            "supported."));
        }
        return Promise.reject(domError(
          "NotAllowedError",
          "No share target available"));
      }, 1);
      method("getGamepads", function () { return []; },
        0);
      method("getBattery", function () {
        return Promise.reject(domError(
          "NotSupportedError",
          "battery status is not available in this " +
          "build"));
      }, 0);
      if (typeof nativeSendBeacon === "function") {
        method("sendBeacon", function (url, data) {
          return nativeSendBeacon.call(nav, url, data);
        }, 1);
      }
    }
    // Own-property shadows leave; the prototype
    // getters above are the spec home. locks /
    // scheduling stay own until R17.
    ["userAgent", "appVersion", "appName",
     "appCodeName", "product", "productSub", "vendor",
     "vendorSub", "platform", "language", "languages",
     "onLine", "cookieEnabled", "doNotTrack",
     "hardwareConcurrency", "deviceMemory",
     "maxTouchPoints", "pdfViewerEnabled", "webdriver",
     "plugins", "mimeTypes",
     "permissions", "storage", "connection",
     "credentials", "userAgentData", "geolocation",
     "mediaDevices", "wakeLock", "userActivation",
     "vibrate", "canShare", "share", "getGamepads",
     "getBattery", "sendBeacon"].forEach(
      function (name) {
        try { delete nav[name]; } catch (e) {}
      });
  }
  var NavigatorProto = typeof G.Navigator === "function"
    ? G.Navigator.prototype : null;
  var WorkerNavigatorProto =
    typeof G.WorkerNavigator === "function"
    ? G.WorkerNavigator.prototype : null;
  if (isPage) {
    installNavigator(NavigatorProto, "Navigator", true);
  } else {
    installNavigator(WorkerNavigatorProto,
      "WorkerNavigator", false);
  }

  // ---------- worker / SW shaping ----------
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    if (mode !== "sw") deleteGlobals(["Notification"]);
    // Tok overlay: navigator is now the worker
    // navigator object (own copied values); capture
    // them, then shape WorkerNavigator.prototype the
    // way the QuickJS worker install did.
    try { nav = G.navigator || nav; } catch (e) {}
    if (nav && typeof nav === "object") {
      var livePermissions = null;
      var liveStorage = null;
      try { livePermissions = nav.permissions; }
      catch (e) {}
      try { liveStorage = nav.storage; } catch (e) {}
      if (livePermissions &&
          permissionsSlots.get(livePermissions)) {
        permissionsInstance = livePermissions;
      }
      if (liveStorage && storageSlots.get(liveStorage)) {
        storageInstance = liveStorage;
      }
      // Recapture identity from the worker navigator
      // when it carries its own values (tok copy);
      // QuickJS worker already shaped the proto.
      var proto = typeof G.WorkerNavigator ===
        "function" ? G.WorkerNavigator.prototype : null;
      if (proto &&
          !Object.getOwnPropertyDescriptor(proto,
            "permissions")) {
        var captured = {};
        ["userAgent", "language", "languages",
         "onLine", "hardwareConcurrency", "platform",
         "vendor"].forEach(function (name) {
          captured[name] = captureValue(name);
        });
        getUserAgent = function () {
          return captured.userAgent || "";
        };
        getLanguage = function () {
          return captured.language || "en-US";
        };
        getLanguages = function () {
          return captured.languages || ["en-US", "en"];
        };
        getOnLine = function () {
          return captured.onLine !== false;
        };
        getCores = function () {
          return captured.hardwareConcurrency || 4;
        };
        platformValue = captured.platform ||
          platformValue;
        vendorValue = captured.vendor || "";
        languagesCache = null;
        installNavigator(proto, "WorkerNavigator",
          false);
      } else if (proto) {
        // Already shaped (QuickJS worker): just drop
        // any page-only own shadows.
        ["geolocation", "mediaDevices", "wakeLock",
         "userActivation", "vibrate", "canShare",
         "share", "getGamepads", "getBattery",
         "sendBeacon", "doNotTrack", "appName",
         "appCodeName", "product", "productSub",
         "vendorSub", "pdfViewerEnabled", "plugins",
         "mimeTypes"].forEach(
          function (name) {
            try { delete nav[name]; } catch (e) {}
          });
      }
    }
  }
  Object.defineProperty(G,
    "__plutoPermissionsDevicesApplyWorker", {
      value: applyWorkerShape, writable: true,
      configurable: true
    });
  if (!isPage) applyWorkerShape(realmKind);

  // Test/navigation reset: drop watch/status state.
  // The realm reset reinstalls the family anyway;
  // this is for differential harnesses swapping
  // hosts in-place.
  Object.defineProperty(G,
    "__plutoResetPermissionsDevices", {
      value: function () {
        liveWatches = {};
        livePermissionStatuses = [];
      },
      writable: true, configurable: true
    });
})();

// IndexedDB (record 169; shape/behaviour depth round
// R9, Erin 2026-12-18 "continue to do rounds and rounds
// of js api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — IDBFactory/IndexedDB 53).
//
// ONE implementation, run verbatim in both engines:
// QuickJS installs it from bindings/indexed_db.rs in
// page, dedicated-worker and service-worker realms;
// tok-js evals it as prelude part 9 (build.rs), and the
// tok worker overlay inherits it (IndexedDB is
// Window+Worker per spec, so nothing is dropped there).
//
// The data model, transaction scheduling, request/
// cursor semantics, key ordering and structured-clone
// encoding live here; persistence is the Rust host's
// job. The host (registry `idbHost`, installed by
// indexed_db.rs / the tok prelude over host ops) offers
// exactly four operations, keyed by the realm's origin
// — derived Rust-side, never from JS, so a page cannot
// name another origin's databases; an opaque origin
// gets SecurityError (open/deleteDatabase throw,
// databases() rejects):
//
//   host.origin()            -> serialized origin or null
//   host.load()              -> origin state JSON or null
//   host.begin()             -> { token, state } under an
//                               exclusive per-origin lock
//   host.commit(token, json) -> "" or an error name; writes
//                               and releases the lock
//   host.abort(token)        -> releases the lock, no write
//
// Persistence is real, not faked: the production host
// (pluto-engine ProfileIdbBackend) writes one file per
// origin under <profile>/indexeddb/, atomically
// (temp + rename + fsync) on every transaction commit,
// so the commit is durable before `complete` fires.
// Every durability hint ("default"/"strict"/"relaxed")
// therefore gets strict behaviour. With no profile dir
// (or in tests) the backend is in-memory for the
// session. Quota is 64 MiB of serialized state per
// origin; a commit past it fails QuotaExceededError
// and writes nothing.
//
// Every transaction (and every open/delete) runs
// between begin and commit/abort against a fresh copy
// of the origin state, so two tabs — or two renderer
// processes — can never overwrite each other's writes
// with a stale snapshot (the record-167/168 discipline
// at transaction grain). Transactions on one database
// serialize within a realm; the host lock serializes
// across realms/processes (begin is non-blocking and
// the shim retries on a timer, so a realm never blocks
// its own thread). A readonly transaction holds the
// same exclusive lock and releases it without writing.
//
// R9 shape/behaviour (Indexed Database API 3.0):
// IDBFactory / IDBDatabase / IDBTransaction /
// IDBObjectStore / IDBIndex / IDBRequest /
// IDBOpenDBRequest / IDBCursor / IDBCursorWithValue /
// IDBKeyRange / IDBRecord / IDBVersionChangeEvent /
// DOMStringList with spec ctor name/length, prototype
// chains (EventTarget/Event where the IDL says so),
// toStringTags, WebIDL descriptors, illegal ctors,
// brand errors and handler attributes as ordered
// listeners. Real Event / IDBVersionChangeEvent
// objects with spec bubbles/cancelable; request error
// bubbles request -> transaction -> database and an
// unprevented error (or a throwing handler) aborts.
// Request result/error throw InvalidStateError while
// pending (open-request result is readable during
// upgradeneeded). Transaction activity follows the
// spec lifetime: requests may be placed synchronously,
// in event handlers, or in microtasks chained from
// them; after a timer the transaction is inactive
// (TransactionInactiveError). commit()/abort(),
// blocked/versionchange, close-pending, store/index
// rename in upgrade, getAll/getAllKeys options form
// ({query,count,direction}), getAllRecords/IDBRecord,
// cursor continuePrimaryKey + got-value flag + live
// position-based iteration. Structured clone covers
// cycles and shared identity, Blob/File (bytes via the
// __plutoBodyBytes host hook both engines install),
// ImageData, Map/Set, Date/RegExp/Error/DOMException,
// ArrayBuffer/views/DataView, wrappers, holes.
//
// Honest partials: versionchange/blocked are delivered
// only to connections in this realm (a connection in
// another tab/worker/process still blocks the upgrade
// through the host lock once it transacts, but gets no
// event and an idle foreign connection does not block
// an upgrade at all — the upgrade proceeds under the
// lock and the foreign connection's next transaction
// fails InvalidStateError); index entries are derived
// from records on each use (no separate index storage,
// so large stores pay O(n) per index operation);
// quota pre-check is approximate (exact at commit);
// the `close` event never fires (no abnormal-close
// path yet); structured clone rejects host objects
// other than Blob/File/ImageData (CryptoKey, canvas,
// nodes) with DataCloneError; transaction scheduling
// is one-at-a-time per database (no readonly overlap).
//
// State JSON shape (per origin):
//   { databases: [ { name, version, stores: [
//       { name, keyPath, autoIncrement, gen,
//         indexes: [ { name, keyPath, unique, multiEntry } ],
//         records: [ [encodedKey, encodedValue], ... ] } ] } ] }
// Records are kept sorted by encoded key. Encoded
// values are tagged structured-clone data (see
// encodeValue; pre-R9 encodings still decode); encoded
// keys are tagged per the IDB key types (see
// encodeKey).
(function () {
  "use strict";
  var G = globalThis;
  var host = G[Symbol.for("pluto.registry")].idbHost;
  var QUOTA_BYTES = 64 * 1024 * 1024;

  // ---------------------------------------------------------- helpers
  function domErr(name, msg) {
    try {
      return new G.DOMException(msg, name);
    } catch (e) {
      var err = new Error(msg);
      err.name = name;
      return err;
    }
  }
  function throwErr(name, msg) {
    throw domErr(name, msg);
  }
  function typeErr(msg) {
    throw new TypeError(msg);
  }
  function domString(value) {
    if (typeof value === "symbol") {
      typeErr("Cannot convert a Symbol value to a string");
    }
    if (Array.isArray(value)) {
      // Array.prototype.toString overflows tok-js;
      // join is the same conversion for DOMString.
      return value.map(function (item) {
        return item === null || item === undefined
          ? "" : domString(item);
      }).join(",");
    }
    return String(value);
  }
  function requireArgs(args, n, what) {
    if (args.length < n) {
      typeErr(what + ": " + n + " argument" +
        (n === 1 ? "" : "s") + " required, but only " +
        args.length + " present");
    }
  }
  // WebIDL [EnforceRange] unsigned long long / unsigned
  // long: NaN, infinities and out-of-range throw
  // TypeError; fractions truncate toward zero.
  function enforceRange(value, max, what) {
    var n = Number(value);
    if (!isFinite(n)) {
      typeErr(what + ": The provided value is non-finite");
    }
    n = n < 0 ? Math.ceil(n) : Math.floor(n);
    if (n < 0 || n > max) {
      typeErr(what + ": The provided value is out of range");
    }
    return n;
  }
  // [EnforceRange] unsigned long long: the JS-number
  // bound is 2^64 exclusive (2^64 - 1 is not
  // representable); values past 2^53 lose integer
  // precision, as in every JS engine.
  function enforceRangeULL(value, what) {
    var n = Number(value);
    if (!isFinite(n)) {
      typeErr(what + ": The provided value is non-finite");
    }
    n = n < 0 ? Math.ceil(n) : Math.floor(n);
    if (n < 0 || n >= 18446744073709551616) {
      typeErr(what + ": The provided value is out of range");
    }
    return n;
  }
  function enumValue(value, allowed, what) {
    var text = domString(value);
    if (allowed.indexOf(text) < 0) {
      typeErr(what + ": The provided value '" + text +
        "' is not a valid enum value");
    }
    return text;
  }
  function dictArg(value, what) {
    if (value === undefined || value === null) return {};
    if (typeof value !== "object" && typeof value !== "function") {
      typeErr(what + ": The provided value is not an object");
    }
    return value;
  }
  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: false
    });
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
    try {
      Object.defineProperty(proto, Symbol.toStringTag, {
        value: name, configurable: true
      });
    } catch (e) {}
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
    } catch (e) {}
    Object.defineProperty(proto, prop, {
      get: get, enumerable: true, configurable: true
    });
  }
  function defAccessor(proto, prop, get, set) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + prop });
    } catch (e) {}
    try {
      Object.defineProperty(set, "name",
        { value: "set " + prop });
    } catch (e) {}
    Object.defineProperty(proto, prop, {
      get: get, set: set, enumerable: true,
      configurable: true
    });
  }
  function defMethod(proto, prop, fn, length) {
    if (length !== undefined) {
      try {
        Object.defineProperty(fn, "length", { value: length });
      } catch (e) {}
    }
    try {
      Object.defineProperty(fn, "name", { value: prop });
    } catch (e) {}
    Object.defineProperty(proto, prop, {
      value: fn, writable: true, enumerable: true,
      configurable: true
    });
    return fn;
  }
  function defStatic(ctor, prop, fn, length) {
    if (length !== undefined) {
      try {
        Object.defineProperty(fn, "length", { value: length });
      } catch (e) {}
    }
    try {
      Object.defineProperty(fn, "name", { value: prop });
    } catch (e) {}
    Object.defineProperty(ctor, prop, {
      value: fn, writable: true, enumerable: true,
      configurable: true
    });
    return fn;
  }

  // Internal slots, keyed by the public object. Brand
  // checks read `kind`; a forged Object.create(proto)
  // has no slot and every member throws TypeError.
  var slots = new WeakMap();
  function makeObj(proto, kind, fields) {
    var obj = Object.create(proto);
    var slot = fields || {};
    slot.kind = kind;
    slot.listeners = [];
    slot.handlers = {};
    slot.parent = null;
    slots.set(obj, slot);
    return obj;
  }
  function slotOf(obj, kind, member) {
    var slot = (obj && (typeof obj === "object" ||
      typeof obj === "function")) ? slots.get(obj) : undefined;
    if (!slot || (kind && slot.kind !== kind)) {
      throw new TypeError((kind || "IndexedDB") + "." + member +
        " called on incompatible receiver");
    }
    return slot;
  }
  function anySlot(obj) {
    return (obj && typeof obj === "object")
      ? slots.get(obj) : undefined;
  }

  // ---------------------------------------------------------- events
  // Own listener list per object (the family precedent:
  // EventTarget chain for instanceof, plumbing here so
  // request -> transaction -> database bubbling and
  // handler ordering are identical in both engines).
  var eventState = new WeakMap();
  function reportListenerError(e) {
    try {
      console.error("IndexedDB handler error: " +
        (e && e.message ? e.message : e));
    } catch (ignored) {}
  }
  function addListener(slot, type, fn, options) {
    if (typeof fn !== "function" &&
        !(fn && typeof fn === "object" &&
          typeof fn.handleEvent === "function")) return;
    var capture = options === true ||
      !!(options && typeof options === "object" &&
        options.capture);
    var t = domString(type);
    for (var i = 0; i < slot.listeners.length; i++) {
      var e = slot.listeners[i];
      if (!e.handler && e.type === t && e.fn === fn &&
          e.capture === capture) return;
    }
    slot.listeners.push({
      type: t, fn: fn, capture: capture, handler: false,
      once: !!(options && typeof options === "object" &&
        options.once)
    });
  }
  function removeListener(slot, type, fn, options) {
    var capture = options === true ||
      !!(options && typeof options === "object" &&
        options.capture);
    var t = domString(type);
    slot.listeners = slot.listeners.filter(function (e) {
      return e.handler || !(e.type === t && e.fn === fn &&
        e.capture === capture);
    });
  }
  function setHandler(obj, slot, type, fn) {
    var entry = slot.handlers[type];
    if (typeof fn !== "function") {
      if (entry) {
        slot.listeners = slot.listeners.filter(function (e) {
          return e !== entry;
        });
        delete slot.handlers[type];
      }
      return;
    }
    if (entry) {
      // Replacing a handler keeps its listener position.
      entry.fn = fn;
      return;
    }
    entry = {
      type: type, fn: fn, capture: false, handler: true,
      once: false
    };
    slot.handlers[type] = entry;
    slot.listeners.push(entry);
  }
  function defineHandlers(proto, kind, types) {
    types.forEach(function (type) {
      defAccessor(proto, "on" + type,
        function () {
          var slot = slotOf(this, kind, "on" + type);
          var entry = slot.handlers[type];
          return entry ? entry.fn : null;
        },
        function (fn) {
          setHandler(this, slotOf(this, kind, "on" + type),
            type, fn);
        });
    });
  }
  function defineEventTargetMethods(proto, kind) {
    defMethod(proto, "addEventListener",
      function (type, fn, options) {
        addListener(slotOf(this, kind, "addEventListener"),
          type, fn, options);
        return undefined;
      }, 2);
    defMethod(proto, "removeEventListener",
      function (type, fn, options) {
        removeListener(
          slotOf(this, kind, "removeEventListener"),
          type, fn, options);
        return undefined;
      }, 2);
    defMethod(proto, "dispatchEvent", function (event) {
      slotOf(this, kind, "dispatchEvent");
      if (!event || typeof event !== "object" ||
          typeof event.type !== "string" ||
          (typeof G.Event === "function" &&
            !(event instanceof G.Event))) {
        typeErr(kind + ".dispatchEvent: argument is not an Event");
      }
      var state = eventState.get(event);
      if (state && state.dispatching) {
        throwErr("InvalidStateError",
          "event is already being dispatched");
      }
      return dispatchAt(this, event).notPrevented;
    }, 1);
  }
  function setEventField(event, prop, value) {
    try {
      Object.defineProperty(event, prop, {
        value: value, configurable: true, enumerable: true
      });
    } catch (e) {
      try { event[prop] = value; } catch (e2) {}
    }
  }
  // Dispatch `event` at `target`, walking the parent
  // chain (request -> transaction -> database) for the
  // capture and (when bubbles) bubble phases. Returns
  // { notPrevented, threw } — threw is the spec's
  // legacyOutputDidListenersThrowFlag.
  function dispatchAt(target, event) {
    var path = [target];
    var cur = target;
    var guard = 0;
    while (guard++ < 10) {
      var slot = anySlot(cur);
      if (!slot || !slot.parent) break;
      cur = slot.parent;
      path.push(cur);
    }
    var state = { dispatching: true, stop: false, stopNow: false };
    eventState.set(event, state);
    setEventField(event, "target", target);
    var threw = false;
    function invoke(obj, phase) {
      var slot = anySlot(obj);
      if (!slot) return;
      setEventField(event, "currentTarget", obj);
      setEventField(event, "eventPhase", phase);
      var list = slot.listeners.slice();
      for (var i = 0; i < list.length; i++) {
        if (state.stopNow) break;
        var entry = list[i];
        if (entry.type !== event.type) continue;
        if (phase === 1 && !entry.capture) continue;
        if (phase === 3 && entry.capture) continue;
        if (entry.once) {
          slot.listeners = slot.listeners.filter(function (e) {
            return e !== entry;
          });
        }
        // Wrap preventDefault/stopPropagation once so the
        // flags are visible even when the host Event
        // implementation keeps its own.
        try {
          if (typeof entry.fn === "function") {
            entry.fn.call(obj, event);
          } else {
            entry.fn.handleEvent(event);
          }
        } catch (e) {
          threw = true;
          reportListenerError(e);
        }
      }
    }
    // Intercept stopPropagation/stopImmediatePropagation:
    // host Event objects track their own flags, which we
    // cannot read back, so shadow them for the dispatch.
    var origStop = event.stopPropagation;
    var origStopNow = event.stopImmediatePropagation;
    try {
      Object.defineProperty(event, "stopPropagation", {
        value: function () {
          state.stop = true;
          if (origStop) {
            try { origStop.call(event); } catch (e) {}
          }
        },
        configurable: true, writable: true
      });
      Object.defineProperty(event, "stopImmediatePropagation", {
        value: function () {
          state.stop = true;
          state.stopNow = true;
          if (origStopNow) {
            try { origStopNow.call(event); } catch (e) {}
          }
        },
        configurable: true, writable: true
      });
    } catch (e) {}
    var i;
    for (i = path.length - 1; i >= 1 && !state.stop; i--) {
      invoke(path[i], 1);
    }
    if (!state.stop) invoke(target, 2);
    if (event.bubbles) {
      for (i = 1; i < path.length && !state.stop; i++) {
        invoke(path[i], 3);
      }
    }
    setEventField(event, "currentTarget", null);
    setEventField(event, "eventPhase", 0);
    state.dispatching = false;
    return { notPrevented: !event.defaultPrevented, threw: threw };
  }
  function makeEvent(type, bubbles, cancelable) {
    var event;
    try {
      event = new G.Event(type, {
        bubbles: !!bubbles, cancelable: !!cancelable
      });
    } catch (e) {
      event = { type: type, bubbles: !!bubbles,
        cancelable: !!cancelable, defaultPrevented: false,
        preventDefault: function () {
          event.defaultPrevented = true;
        } };
    }
    setEventField(event, "isTrusted", true);
    return event;
  }
  function fireAt(target, type, bubbles, cancelable) {
    return dispatchAt(target, makeEvent(type, bubbles, cancelable));
  }

  // ------------------------------------------------- structured clone
  var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  function bytesToB64(bytes) {
    var out = "";
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i];
      var b = i + 1 < bytes.length ? bytes[i + 1] : 0;
      var c = i + 2 < bytes.length ? bytes[i + 2] : 0;
      out += B64[a >> 2];
      out += B64[((a & 3) << 4) | (b >> 4)];
      out += i + 1 < bytes.length ? B64[((b & 15) << 2) | (c >> 6)] : "=";
      out += i + 2 < bytes.length ? B64[c & 63] : "=";
    }
    return out;
  }
  function b64ToBytes(text) {
    var clean = text.replace(/=+$/, "");
    var out = [];
    var buffer = 0;
    var bits = 0;
    for (var i = 0; i < clean.length; i++) {
      var val = B64.indexOf(clean[i]);
      if (val < 0) continue;
      buffer = (buffer << 6) | val;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out.push((buffer >> bits) & 0xff);
      }
    }
    return new Uint8Array(out);
  }
  var TYPED_ARRAYS = [
    "Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array",
    "Uint16Array", "Int32Array", "Uint32Array", "Float16Array",
    "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array"
  ];
  function tagOf(value) {
    return Object.prototype.toString.call(value).slice(8, -1);
  }
  function isNegZero(value) {
    return value === 0 && 1 / value === -Infinity;
  }
  // Encode a value as tagged JSON-safe structured-clone
  // data. Every object encoding carries an id (`i`) and
  // repeat occurrences encode as { t: 16, r: id }, so
  // cycles and shared identity survive the round trip.
  // Pre-R9 encodings have no ids and still decode.
  // Throws DataCloneError for functions, symbols,
  // WeakMap/WeakSet/WeakRef, Promise and host objects
  // other than Blob/File/ImageData.
  function encodeValue(value) {
    var seen = new Map();
    var nextId = 1;
    function enc(v) {
      if (v === undefined) return { t: 0 };
      if (v === null) return { t: 1 };
      var kind = typeof v;
      if (kind === "boolean") return { t: 2, v: v };
      if (kind === "number") {
        if (v !== v) return { t: 3, v: "NaN" };
        if (v === Infinity) return { t: 3, v: "Infinity" };
        if (v === -Infinity) return { t: 3, v: "-Infinity" };
        if (isNegZero(v)) return { t: 3, v: "-0" };
        return { t: 3, v: v };
      }
      if (kind === "string") return { t: 4, v: v };
      if (kind === "bigint") return { t: 5, v: String(v) };
      if (kind !== "object") {
        throwErr("DataCloneError", "value could not be cloned");
      }
      if (seen.has(v)) return { t: 16, r: seen.get(v) };
      var id = nextId++;
      seen.set(v, id);
      var tag = tagOf(v);
      if (tag === "Date") {
        var ms = v.getTime();
        return { t: 6, i: id, v: ms !== ms ? "NaN" : ms };
      }
      if (tag === "RegExp") {
        return { t: 7, i: id, s: v.source, f: v.flags,
          l: v.lastIndex || 0 };
      }
      if (tag === "ArrayBuffer") {
        return { t: 12, i: id,
          v: bytesToB64(new Uint8Array(v)) };
      }
      if (tag === "DataView") {
        return { t: 14, i: id, v: bytesToB64(
          new Uint8Array(v.buffer, v.byteOffset, v.byteLength)) };
      }
      if (TYPED_ARRAYS.indexOf(tag) >= 0) {
        return { t: 13, i: id, n: tag, v: bytesToB64(
          new Uint8Array(v.buffer, v.byteOffset, v.byteLength)) };
      }
      if (tag === "Blob" || tag === "File") {
        var hook = G.__plutoBodyBytes;
        var got = typeof hook === "function" ? hook(v) : null;
        if (!got) {
          throwErr("DataCloneError",
            tag + " could not be cloned into IndexedDB");
        }
        if (tag === "File") {
          return { t: 18, i: id, name: String(v.name || ""),
            type: String(v.type || ""),
            lm: Number(v.lastModified) || 0,
            v: bytesToB64(got.bytes) };
        }
        return { t: 17, i: id, type: String(v.type || ""),
          v: bytesToB64(got.bytes) };
      }
      if (tag === "ImageData") {
        return { t: 19, i: id, w: v.width, h: v.height,
          v: bytesToB64(new Uint8Array(
            v.data.buffer, v.data.byteOffset, v.data.byteLength)) };
      }
      if (tag === "Number" || tag === "String" ||
          tag === "Boolean" || tag === "BigInt") {
        return { t: 20, i: id, n: tag,
          v: tag === "BigInt" ? String(v.valueOf()) : v.valueOf() };
      }
      if (tag === "Promise" || tag === "WeakMap" ||
          tag === "WeakSet" || tag === "WeakRef" ||
          tag === "SharedArrayBuffer" || tag === "CryptoKey" ||
          tag.indexOf("IDB") === 0 ||
          (typeof G.EventTarget === "function" &&
            v instanceof G.EventTarget) ||
          (typeof G.Node === "function" && v instanceof G.Node)) {
        throwErr("DataCloneError",
          tag + " could not be cloned into IndexedDB");
      }
      if (Array.isArray(v)) {
        var arr = [];
        for (var i = 0; i < v.length; i++) {
          arr.push(i in v ? enc(v[i]) : { t: 21 });
        }
        return { t: 8, i: id, v: arr };
      }
      if (tag === "Map") {
        var entries = [];
        v.forEach(function (val, key) {
          entries.push([key, val]);
        });
        return { t: 10, i: id, v: entries.map(function (pair) {
          return [enc(pair[0]), enc(pair[1])];
        }) };
      }
      if (tag === "Set") {
        var items = [];
        v.forEach(function (item) { items.push(item); });
        return { t: 11, i: id, v: items.map(enc) };
      }
      if (tag === "Error" || tag === "DOMException" ||
          v instanceof Error) {
        var out = { t: 15, i: id,
          n: String(v.name || "Error"),
          m: String(v.message || ""),
          d: tag === "DOMException" ? 1 : 0 };
        if (v.stack) out.s = String(v.stack);
        if ("cause" in v) out.c = enc(v.cause);
        return out;
      }
      // Plain objects (and class instances, which
      // structured clone also flattens to their own
      // enumerable string-keyed properties).
      var pairs = [];
      var keys = Object.keys(v);
      for (var j = 0; j < keys.length; j++) {
        pairs.push([keys[j], enc(v[keys[j]])]);
      }
      return { t: 9, i: id, v: pairs };
    }
    return enc(value);
  }
  var ERROR_CTORS = ["Error", "EvalError", "RangeError",
    "ReferenceError", "SyntaxError", "TypeError", "URIError",
    "AggregateError"];
  function decodeValue(enc) {
    var memo = new Map();
    function dec(e) {
      if (!e || typeof e !== "object") return undefined;
      var out;
      switch (e.t) {
        case 0: return undefined;
        case 1: return null;
        case 2: return e.v;
        case 3:
          if (e.v === "NaN") return NaN;
          if (e.v === "Infinity") return Infinity;
          if (e.v === "-Infinity") return -Infinity;
          if (e.v === "-0") return -0;
          return e.v;
        case 4: return e.v;
        case 5: return BigInt(e.v);
        case 16: return memo.get(e.r);
        case 21: return undefined;
        case 6:
          out = new Date(e.v === "NaN" ? NaN : e.v);
          break;
        case 7:
          out = new RegExp(e.s, e.f);
          if (e.l) {
            try { out.lastIndex = e.l; } catch (err) {}
          }
          break;
        case 8:
          out = [];
          if (e.i) memo.set(e.i, out);
          e.v.forEach(function (item, idx) {
            if (item.t !== 21) out[idx] = dec(item);
          });
          out.length = e.v.length;
          return out;
        case 9:
          out = {};
          if (e.i) memo.set(e.i, out);
          e.v.forEach(function (pair) {
            // defineProperty so a "__proto__" key stays data.
            Object.defineProperty(out, pair[0], {
              value: dec(pair[1]), enumerable: true,
              writable: true, configurable: true
            });
          });
          return out;
        case 10:
          out = new Map();
          if (e.i) memo.set(e.i, out);
          e.v.forEach(function (pair) {
            out.set(dec(pair[0]), dec(pair[1]));
          });
          return out;
        case 11:
          out = new Set();
          if (e.i) memo.set(e.i, out);
          e.v.forEach(function (item) { out.add(dec(item)); });
          return out;
        case 12:
          out = b64ToBytes(e.v).buffer;
          break;
        case 13: {
          var bytes = b64ToBytes(e.v);
          var Ctor = G[e.n] || Uint8Array;
          out = new Ctor(bytes.buffer, 0,
            bytes.byteLength / Ctor.BYTES_PER_ELEMENT);
          break;
        }
        case 14:
          out = new DataView(b64ToBytes(e.v).buffer);
          break;
        case 15: {
          if (e.d) {
            try {
              out = new G.DOMException(e.m, e.n);
            } catch (err) {
              out = new Error(e.m);
              out.name = e.n;
            }
          } else if (ERROR_CTORS.indexOf(e.n) >= 0 &&
              typeof G[e.n] === "function") {
            out = new G[e.n](e.m);
          } else {
            out = new Error(e.m);
            out.name = e.n;
          }
          if (e.i) memo.set(e.i, out);
          if (e.s) {
            try { out.stack = e.s; } catch (err) {}
          }
          if (e.c) out.cause = dec(e.c);
          return out;
        }
        case 17:
          out = new G.Blob([b64ToBytes(e.v)],
            { type: e.type || "" });
          break;
        case 18:
          if (typeof G.File === "function") {
            out = new G.File([b64ToBytes(e.v)], e.name || "",
              { type: e.type || "", lastModified: e.lm || 0 });
          } else {
            out = new G.Blob([b64ToBytes(e.v)],
              { type: e.type || "" });
          }
          break;
        case 19: {
          var px = b64ToBytes(e.v);
          out = new G.ImageData(
            new Uint8ClampedArray(px.buffer, 0, px.byteLength),
            e.w, e.h);
          break;
        }
        case 20:
          out = e.n === "BigInt"
            ? Object(BigInt(e.v)) : new G[e.n](e.v);
          break;
        default:
          return undefined;
      }
      if (e.i) memo.set(e.i, out);
      return out;
    }
    return dec(enc);
  }
  function cloneValue(value) {
    return decodeValue(encodeValue(value));
  }

  // ------------------------------------------------------------ keys
  // Encoded key: { k: type, v: payload } with type order
  // per spec: number(0) < date(1) < string(2) <
  // binary(3) < array(4).
  function encodeKey(value, ancestors) {
    if (typeof value === "number") {
      if (value !== value) return null;
      return { k: 0, v: value === 0 ? 0 : value };
    }
    if (typeof value === "string") return { k: 2, v: value };
    if (value !== null && typeof value === "object") {
      var tag = tagOf(value);
      if (tag === "Date") {
        var ms = value.getTime();
        if (ms !== ms) return null;
        return { k: 1, v: ms };
      }
      if (tag === "ArrayBuffer") {
        return { k: 3, v: bytesToB64(new Uint8Array(value)) };
      }
      if (tag === "DataView" || TYPED_ARRAYS.indexOf(tag) >= 0) {
        return { k: 3, v: bytesToB64(new Uint8Array(
          value.buffer, value.byteOffset, value.byteLength)) };
      }
      if (Array.isArray(value)) {
        ancestors = ancestors || [];
        if (ancestors.indexOf(value) >= 0) return null;
        ancestors.push(value);
        var parts = [];
        for (var i = 0; i < value.length; i++) {
          var part = encodeKey(value[i], ancestors);
          if (part === null) {
            ancestors.pop();
            return null;
          }
          parts.push(part);
        }
        ancestors.pop();
        return { k: 4, v: parts };
      }
    }
    return null;
  }
  function decodeKey(enc) {
    switch (enc.k) {
      case 0: return enc.v;
      case 1: return new Date(enc.v);
      case 2: return enc.v;
      case 3: return b64ToBytes(enc.v).buffer;
      case 4: return enc.v.map(decodeKey);
      default: return undefined;
    }
  }
  function compareEncKeys(a, b) {
    if (a.k !== b.k) return a.k < b.k ? -1 : 1;
    if (a.k === 0 || a.k === 1) {
      return a.v < b.v ? -1 : a.v > b.v ? 1 : 0;
    }
    if (a.k === 2) {
      // JS string comparison is UTF-16 code-unit order,
      // which is the spec's string key order.
      return a.v < b.v ? -1 : a.v > b.v ? 1 : 0;
    }
    if (a.k === 3) {
      var ab = b64ToBytes(a.v);
      var bb = b64ToBytes(b.v);
      var n = Math.min(ab.length, bb.length);
      for (var i = 0; i < n; i++) {
        if (ab[i] !== bb[i]) return ab[i] < bb[i] ? -1 : 1;
      }
      return ab.length < bb.length ? -1
        : ab.length > bb.length ? 1 : 0;
    }
    var m = Math.min(a.v.length, b.v.length);
    for (var j = 0; j < m; j++) {
      var c = compareEncKeys(a.v[j], b.v[j]);
      if (c !== 0) return c;
    }
    return a.v.length < b.v.length ? -1
      : a.v.length > b.v.length ? 1 : 0;
  }
  var IDENT = /^[A-Za-z_$\u0080-\uffff][A-Za-z0-9_$\u0080-\uffff]*$/;
  function validKeyPath(keyPath) {
    if (typeof keyPath === "string") {
      if (keyPath === "") return true;
      return keyPath.split(".").every(function (seg) {
        return IDENT.test(seg);
      });
    }
    if (Array.isArray(keyPath)) {
      return keyPath.length > 0 && keyPath.every(function (p) {
        return typeof p === "string" && p !== "" &&
          validKeyPath(p);
      });
    }
    return false;
  }
  // Convert a keyPath option: null/undefined -> null,
  // string -> string, sequence -> array of strings.
  // Throws TypeError for non-string sequence members
  // (WebIDL sequence<DOMString> conversion).
  function convertKeyPath(value) {
    if (value === undefined || value === null) return null;
    if (typeof value === "string") return value;
    if (value && typeof value === "object" &&
        typeof value[Symbol.iterator] === "function") {
      var out = [];
      var it = value[Symbol.iterator]();
      var step;
      while (!(step = it.next()).done) {
        out.push(domString(step.value));
      }
      return out;
    }
    typeErr("keyPath is not a string or sequence of strings");
  }
  // Extract the value at a key path. Returns
  // { found, value }.
  function extractKeyPath(value, keyPath) {
    if (Array.isArray(keyPath)) {
      var parts = [];
      for (var i = 0; i < keyPath.length; i++) {
        var one = extractKeyPath(value, keyPath[i]);
        if (!one.found) return { found: false };
        parts.push(one.value);
      }
      return { found: true, value: parts };
    }
    if (keyPath === "") return { found: true, value: value };
    var cur = value;
    var segs = keyPath.split(".");
    for (var j = 0; j < segs.length; j++) {
      if (cur === null ||
          (typeof cur !== "object" && typeof cur !== "function")) {
        return { found: false };
      }
      if (!(segs[j] in cur)) return { found: false };
      cur = cur[segs[j]];
    }
    return { found: true, value: cur };
  }
  function setKeyPath(value, keyPath, key) {
    var segs = keyPath.split(".");
    var cur = value;
    for (var i = 0; i < segs.length - 1; i++) {
      var next = cur[segs[i]];
      if (next === undefined) {
        next = {};
        cur[segs[i]] = next;
      } else if (next === null || typeof next !== "object") {
        throwErr("DataError",
          "cannot set key at keyPath through a primitive value");
      }
      cur = next;
    }
    cur[segs[segs.length - 1]] = key;
  }

  // ------------------------------------------------------ DOMStringList
  var DOMStringListProto = {};
  var DOMStringListCtor = illegalCtor("DOMStringList",
    DOMStringListProto);
  defGetter(DOMStringListProto, "length", function () {
    return slotOf(this, "DOMStringList", "length").names.length;
  });
  defMethod(DOMStringListProto, "item", function (index) {
    var slot = slotOf(this, "DOMStringList", "item");
    requireArgs(arguments, 1, "DOMStringList.item");
    var i = enforceRange(index, 4294967295,
      "DOMStringList.item index");
    return i < slot.names.length ? slot.names[i] : null;
  }, 1);
  defMethod(DOMStringListProto, "contains", function (name) {
    var slot = slotOf(this, "DOMStringList", "contains");
    requireArgs(arguments, 1, "DOMStringList.contains");
    return slot.names.indexOf(domString(name)) >= 0;
  }, 1);
  (function () {
    var values = function () {
      var slot = slotOf(this, "DOMStringList", "values");
      return slot.names.slice()[Symbol.iterator]();
    };
    Object.defineProperty(values, "name", { value: "values" });
    Object.defineProperty(DOMStringListProto, "values", {
      value: values, writable: true, configurable: true
    });
    Object.defineProperty(DOMStringListProto, Symbol.iterator, {
      value: values, writable: true, configurable: true
    });
  })();
  function stringList(names) {
    var sorted = names.slice().sort();
    var list = makeObj(DOMStringListProto, "DOMStringList",
      { names: sorted });
    sorted.forEach(function (name, i) {
      Object.defineProperty(list, i, {
        value: name, enumerable: true, configurable: true
      });
    });
    return list;
  }

  // ------------------------------------------------------ key ranges
  var IDBKeyRangeProto = {};
  var IDBKeyRangeCtor = illegalCtor("IDBKeyRange",
    IDBKeyRangeProto);
  function makeRange(lower, upper, lowerOpen, upperOpen) {
    return makeObj(IDBKeyRangeProto, "IDBKeyRange", {
      lower: lower, upper: upper,
      lowerOpen: !!lowerOpen, upperOpen: !!upperOpen,
      lowerValue: lower ? decodeKey(lower) : undefined,
      upperValue: upper ? decodeKey(upper) : undefined
    });
  }
  function rangeKeyArg(value) {
    var enc = encodeKey(value);
    if (enc === null) {
      throwErr("DataError", "value is not a valid key");
    }
    return enc;
  }
  defStatic(IDBKeyRangeCtor, "only", function (value) {
    requireArgs(arguments, 1, "IDBKeyRange.only");
    var enc = rangeKeyArg(value);
    return makeRange(enc, enc, false, false);
  }, 1);
  defStatic(IDBKeyRangeCtor, "lowerBound",
    function (lower, open) {
      requireArgs(arguments, 1, "IDBKeyRange.lowerBound");
      return makeRange(rangeKeyArg(lower), null, open, true);
    }, 1);
  defStatic(IDBKeyRangeCtor, "upperBound",
    function (upper, open) {
      requireArgs(arguments, 1, "IDBKeyRange.upperBound");
      return makeRange(null, rangeKeyArg(upper), true, open);
    }, 1);
  defStatic(IDBKeyRangeCtor, "bound",
    function (lower, upper, lowerOpen, upperOpen) {
      requireArgs(arguments, 2, "IDBKeyRange.bound");
      var lo = rangeKeyArg(lower);
      var hi = rangeKeyArg(upper);
      if (compareEncKeys(lo, hi) > 0) {
        throwErr("DataError",
          "lower bound is greater than upper bound");
      }
      return makeRange(lo, hi, lowerOpen, upperOpen);
    }, 2);
  defGetter(IDBKeyRangeProto, "lower", function () {
    return slotOf(this, "IDBKeyRange", "lower").lowerValue;
  });
  defGetter(IDBKeyRangeProto, "upper", function () {
    return slotOf(this, "IDBKeyRange", "upper").upperValue;
  });
  defGetter(IDBKeyRangeProto, "lowerOpen", function () {
    return slotOf(this, "IDBKeyRange", "lowerOpen").lowerOpen;
  });
  defGetter(IDBKeyRangeProto, "upperOpen", function () {
    return slotOf(this, "IDBKeyRange", "upperOpen").upperOpen;
  });
  defMethod(IDBKeyRangeProto, "includes", function (key) {
    var slot = slotOf(this, "IDBKeyRange", "includes");
    requireArgs(arguments, 1, "IDBKeyRange.includes");
    return rangeIncludes(slot, rangeKeyArg(key));
  }, 1);
  function rangeIncludes(rangeSlot, encKey) {
    if (rangeSlot.lower) {
      var c = compareEncKeys(encKey, rangeSlot.lower);
      if (c < 0 || (c === 0 && rangeSlot.lowerOpen)) return false;
    }
    if (rangeSlot.upper) {
      var d = compareEncKeys(encKey, rangeSlot.upper);
      if (d > 0 || (d === 0 && rangeSlot.upperOpen)) return false;
    }
    return true;
  }
  function isKeyRange(value) {
    var slot = anySlot(value);
    return !!slot && slot.kind === "IDBKeyRange";
  }
  // A query argument: IDBKeyRange, a bare key, or
  // null/undefined for "all" unless nullDisallowed.
  // Returns a range slot or null (all).
  function queryRange(query, nullDisallowed) {
    if (query === undefined || query === null) {
      if (nullDisallowed) {
        throwErr("DataError", "query is not a valid key");
      }
      return null;
    }
    if (isKeyRange(query)) return anySlot(query);
    var enc = encodeKey(query);
    if (enc === null) {
      throwErr("DataError", "query is not a valid key");
    }
    return { lower: enc, upper: enc,
      lowerOpen: false, upperOpen: false };
  }
  // IDB 3.0 getAll: a first argument that could be a key
  // range is one; anything else is IDBGetAllOptions.
  function potentiallyValidKeyRange(value) {
    if (value === undefined || value === null) return true;
    if (isKeyRange(value)) return true;
    var kind = typeof value;
    if (kind === "number" || kind === "string") return true;
    if (kind !== "object") return false;
    var tag = tagOf(value);
    return tag === "Date" || tag === "ArrayBuffer" ||
      tag === "DataView" || Array.isArray(value) ||
      TYPED_ARRAYS.indexOf(tag) >= 0;
  }
  var DIRECTIONS = ["next", "nextunique", "prev", "prevunique"];
  function countArg(value) {
    if (value === undefined) return Infinity;
    return enforceRange(value, 4294967295, "count");
  }
  // Parse getAll(queryOrOptions, count) /
  // getAllRecords(options). Returns
  // { range, count, direction }.
  function getAllArgs(queryOrOptions, count, recordsForm) {
    if (!recordsForm && potentiallyValidKeyRange(queryOrOptions)) {
      return { range: queryRange(queryOrOptions, false),
        count: countArg(count), direction: "next" };
    }
    var options = dictArg(queryOrOptions, "IDBGetAllOptions");
    var direction = options.direction === undefined
      ? "next"
      : enumValue(options.direction, DIRECTIONS,
          "IDBGetAllOptions.direction");
    var limit = options.count === undefined
      ? (recordsForm ? Infinity : countArg(count))
      : enforceRange(options.count, 4294967295,
          "IDBGetAllOptions.count");
    if (!recordsForm && count !== undefined &&
        options.count === undefined) {
      limit = countArg(count);
    }
    return {
      range: queryRange(
        options.query === undefined ? null : options.query,
        false),
      count: limit, direction: direction
    };
  }
  // Order entries [{key, pkey, record}] by direction,
  // deduping keys for the unique directions, then limit.
  function orderEntries(entries, direction, limit) {
    var list = entries.slice();
    if (direction === "prev" || direction === "prevunique") {
      list.reverse();
    }
    if (direction === "nextunique" ||
        direction === "prevunique") {
      var deduped = [];
      list.forEach(function (entry) {
        var last = deduped[deduped.length - 1];
        if (!last || compareEncKeys(last.key, entry.key) !== 0) {
          deduped.push(entry);
        }
      });
      list = deduped;
    }
    if (limit !== Infinity) {
      list = list.filter(function (_, i) { return i < limit; });
    }
    return list;
  }

  // -------------------------------------------------------- state ops
  function parseState(json) {
    if (!json) return { databases: [] };
    try {
      var state = JSON.parse(json);
      if (state && Array.isArray(state.databases)) return state;
    } catch (e) {}
    return { databases: [] };
  }
  function findDb(state, name) {
    for (var i = 0; i < state.databases.length; i++) {
      if (state.databases[i].name === name) {
        return state.databases[i];
      }
    }
    return null;
  }
  function findStore(dbRecord, name) {
    for (var i = 0; i < dbRecord.stores.length; i++) {
      if (dbRecord.stores[i].name === name) {
        return dbRecord.stores[i];
      }
    }
    return null;
  }
  function findIndex(storeRecord, name) {
    for (var i = 0; i < storeRecord.indexes.length; i++) {
      if (storeRecord.indexes[i].name === name) {
        return storeRecord.indexes[i];
      }
    }
    return null;
  }
  function sortedNames(items) {
    return items.map(function (i) { return i.name; }).sort();
  }
  function refreshSchema(dbSlot, dbRecord) {
    dbSlot.schema = {};
    dbSlot.storeNames = sortedNames(dbRecord.stores);
    dbRecord.stores.forEach(function (store) {
      dbSlot.schema[store.name] = {
        keyPath: store.keyPath,
        autoIncrement: !!store.autoIncrement,
        indexes: store.indexes.map(function (i) {
          return { name: i.name, keyPath: i.keyPath,
            unique: !!i.unique, multiEntry: !!i.multiEntry };
        })
      };
    });
  }
  function recordPos(storeRecord, encKey) {
    var lo = 0;
    var hi = storeRecord.records.length;
    while (lo < hi) {
      var mid = (lo + hi) >> 1;
      if (compareEncKeys(storeRecord.records[mid][0], encKey) < 0) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    return lo;
  }
  function recordAt(storeRecord, encKey) {
    var pos = recordPos(storeRecord, encKey);
    if (pos < storeRecord.records.length &&
        compareEncKeys(storeRecord.records[pos][0], encKey) === 0) {
      return pos;
    }
    return -1;
  }
  // Index keys one record contributes (multiEntry
  // arrays deduped, invalid keys skipped).
  function indexKeysFor(indexRecord, value) {
    var extracted = extractKeyPath(value, indexRecord.keyPath);
    if (!extracted.found) return [];
    var keys = [];
    function push(item) {
      var enc = encodeKey(item);
      if (enc === null) return;
      for (var i = 0; i < keys.length; i++) {
        if (compareEncKeys(keys[i], enc) === 0) return;
      }
      keys.push(enc);
    }
    if (indexRecord.multiEntry && Array.isArray(extracted.value)) {
      extracted.value.forEach(push);
    } else {
      push(extracted.value);
    }
    return keys;
  }
  // Index entries [{key, pkey, record}] sorted by
  // (index key, primary key), derived from the records
  // on every use — no separate index storage.
  function indexEntries(storeRecord, indexRecord, rangeSlot) {
    var entries = [];
    storeRecord.records.forEach(function (record) {
      var value = decodeValue(record[1]);
      indexKeysFor(indexRecord, value).forEach(function (ikey) {
        if (!rangeSlot || rangeIncludes(rangeSlot, ikey)) {
          entries.push({ key: ikey, pkey: record[0],
            record: record });
        }
      });
    });
    entries.sort(function (a, b) {
      var c = compareEncKeys(a.key, b.key);
      return c !== 0 ? c : compareEncKeys(a.pkey, b.pkey);
    });
    return entries;
  }
  function storeEntries(storeRecord, rangeSlot) {
    var entries = [];
    storeRecord.records.forEach(function (record) {
      if (!rangeSlot || rangeIncludes(rangeSlot, record[0])) {
        entries.push({ key: record[0], pkey: record[0],
          record: record });
      }
    });
    return entries;
  }
  // Would writing `value` at `encKey` violate a unique
  // index?
  function uniqueViolation(storeRecord, encKey, value) {
    for (var i = 0; i < storeRecord.indexes.length; i++) {
      var index = storeRecord.indexes[i];
      if (!index.unique) continue;
      var mine = indexKeysFor(index, value);
      if (mine.length === 0) continue;
      var entries = indexEntries(storeRecord, index, null);
      for (var j = 0; j < entries.length; j++) {
        if (compareEncKeys(entries[j].pkey, encKey) === 0) {
          continue;
        }
        for (var k = 0; k < mine.length; k++) {
          if (compareEncKeys(entries[j].key, mine[k]) === 0) {
            return true;
          }
        }
      }
    }
    return false;
  }
  function hasUniqueDuplicates(storeRecord, indexRecord) {
    var entries = indexEntries(storeRecord, indexRecord, null);
    for (var i = 1; i < entries.length; i++) {
      if (compareEncKeys(entries[i].key, entries[i - 1].key) === 0) {
        return true;
      }
    }
    return false;
  }

  // --------------------------------------------------------- requests
  var EventTargetProto = typeof G.EventTarget === "function"
    ? G.EventTarget.prototype : Object.prototype;
  var IDBRequestProto = Object.create(EventTargetProto);
  var IDBRequestCtor = illegalCtor("IDBRequest", IDBRequestProto);
  try {
    Object.setPrototypeOf(IDBRequestCtor, G.EventTarget);
  } catch (e) {}
  var IDBOpenDBRequestProto = Object.create(IDBRequestProto);
  var IDBOpenDBRequestCtor = illegalCtor("IDBOpenDBRequest",
    IDBOpenDBRequestProto);
  try {
    Object.setPrototypeOf(IDBOpenDBRequestCtor, IDBRequestCtor);
  } catch (e) {}
  function makeRequest(source, tx, openRequest) {
    var req = makeObj(
      openRequest ? IDBOpenDBRequestProto : IDBRequestProto,
      openRequest ? "IDBOpenDBRequest" : "IDBRequest",
      { result: undefined, error: null, source: source || null,
        tx: tx || null, done: false, resultAvailable: false });
    var slot = anySlot(req);
    slot.parent = tx || null;
    return req;
  }
  function requestSlot(obj, member) {
    var slot = anySlot(obj);
    if (!slot || (slot.kind !== "IDBRequest" &&
        slot.kind !== "IDBOpenDBRequest")) {
      throw new TypeError("IDBRequest." + member +
        " called on incompatible receiver");
    }
    return slot;
  }
  defGetter(IDBRequestProto, "result", function () {
    var slot = requestSlot(this, "result");
    if (!slot.done && !slot.resultAvailable) {
      throwErr("InvalidStateError",
        "request has not completed");
    }
    return slot.result;
  });
  defGetter(IDBRequestProto, "error", function () {
    var slot = requestSlot(this, "error");
    if (!slot.done) {
      throwErr("InvalidStateError",
        "request has not completed");
    }
    return slot.error;
  });
  defGetter(IDBRequestProto, "source", function () {
    return requestSlot(this, "source").source;
  });
  defGetter(IDBRequestProto, "transaction", function () {
    return requestSlot(this, "transaction").tx;
  });
  defGetter(IDBRequestProto, "readyState", function () {
    return requestSlot(this, "readyState").done
      ? "done" : "pending";
  });
  defineHandlers(IDBRequestProto, "IDBRequest",
    ["success", "error"]);
  defineHandlers(IDBOpenDBRequestProto, "IDBOpenDBRequest",
    ["blocked", "upgradeneeded"]);
  defineEventTargetMethods(IDBRequestProto, "IDBRequest");
  // Handler accessors above check the exact kind; the
  // open-request kind must pass IDBRequest members too.
  // (defineHandlers/defineEventTargetMethods use slotOf
  // with an exact kind, so rebind the inherited members
  // through requestSlot-tolerant wrappers.)
  (function () {
    ["onsuccess", "onerror"].forEach(function (prop) {
      var type = prop.slice(2);
      defAccessor(IDBRequestProto, prop,
        function () {
          var entry = requestSlot(this, prop).handlers[type];
          return entry ? entry.fn : null;
        },
        function (fn) {
          setHandler(this, requestSlot(this, prop), type, fn);
        });
    });
    defMethod(IDBRequestProto, "addEventListener",
      function (type, fn, options) {
        addListener(requestSlot(this, "addEventListener"),
          type, fn, options);
        return undefined;
      }, 2);
    defMethod(IDBRequestProto, "removeEventListener",
      function (type, fn, options) {
        removeListener(requestSlot(this, "removeEventListener"),
          type, fn, options);
        return undefined;
      }, 2);
    defMethod(IDBRequestProto, "dispatchEvent", function (event) {
      requestSlot(this, "dispatchEvent");
      if (!event || typeof event !== "object" ||
          typeof event.type !== "string" ||
          (typeof G.Event === "function" &&
            !(event instanceof G.Event))) {
        typeErr("IDBRequest.dispatchEvent: argument is not an Event");
      }
      return dispatchAt(this, event).notPrevented;
    }, 1);
  })();

  function succeedRequest(req, result) {
    var slot = anySlot(req);
    slot.result = result;
    slot.error = null;
    slot.done = true;
    slot.resultAvailable = true;
    var tx = slot.tx;
    var txSlot = tx ? anySlot(tx) : null;
    if (txSlot) {
      txSlot.dispatching = true;
      if (txSlot.state === "inactive") txSlot.state = "active";
      removePending(txSlot, req);
    }
    var outcome = fireAt(req, "success", false, false);
    if (txSlot) {
      txSlot.dispatching = false;
      activity(txSlot);
      if (outcome.threw && !txSlot.finished &&
          txSlot.state !== "committing") {
        abortTransaction(tx,
          domErr("AbortError", "transaction aborted"));
        return;
      }
      requestDone(tx);
    }
  }
  // Fail a request: error event on the request, bubbling
  // to the transaction and database; unless a handler
  // calls preventDefault (and the transaction is not
  // already committing), the transaction aborts. A
  // throwing handler aborts regardless.
  function failRequest(req, error) {
    var slot = anySlot(req);
    slot.result = undefined;
    slot.error = error;
    slot.done = true;
    slot.resultAvailable = true;
    var tx = slot.tx;
    var txSlot = tx ? anySlot(tx) : null;
    if (txSlot) {
      txSlot.dispatching = true;
      if (txSlot.state === "inactive") txSlot.state = "active";
      removePending(txSlot, req);
    }
    // tx.error is readable while the error bubbles
    // through the transaction; cleared again if a
    // handler prevents the abort.
    var setTxError = false;
    if (txSlot && !txSlot.error) {
      txSlot.error = error;
      setTxError = true;
    }
    var outcome = fireAt(req, "error", true, true);
    if (txSlot) {
      txSlot.dispatching = false;
      activity(txSlot);
      if (!txSlot.finished) {
        if (outcome.threw || outcome.notPrevented ||
            txSlot.state === "committing") {
          abortTransaction(tx, error);
          return;
        }
        if (setTxError) txSlot.error = null;
        requestDone(tx);
      }
    }
  }
  function removePending(txSlot, req) {
    var i = txSlot.pendingRequests.indexOf(req);
    if (i >= 0) txSlot.pendingRequests.splice(i, 1);
  }

  // ------------------------------------------------------ connections
  var connections = []; // live IDBDatabase objects, this realm
  var waiters = []; // blocked open/delete retries
  var factoryOps = {}; // db name -> { queue: [], busy: bool }
  function retryWaiters() {
    var pending = waiters;
    waiters = [];
    pending.forEach(function (fn) {
      queueMicrotask(fn);
    });
  }
  function otherConnections(name, except) {
    return connections.filter(function (db) {
      var slot = anySlot(db);
      return db !== except && slot.name === name && !slot.closed;
    });
  }
  // Open/delete operations on one database name run one
  // at a time (the spec connection queue), so two
  // upgrades cannot interleave in this realm.
  function enqueueFactoryOp(name, attempt) {
    var entry = factoryOps[name] ||
      (factoryOps[name] = { queue: [], busy: false });
    entry.queue.push(attempt);
    pumpFactoryOps(name);
  }
  function pumpFactoryOps(name) {
    var entry = factoryOps[name];
    if (!entry || entry.busy || entry.queue.length === 0) return;
    entry.busy = true;
    var attempt = entry.queue.shift();
    queueMicrotask(function () {
      attempt(function () {
        entry.busy = false;
        pumpFactoryOps(name);
      });
    });
  }

  // -------------------------------------------------------- database
  var IDBDatabaseProto = Object.create(EventTargetProto);
  var IDBDatabaseCtor = illegalCtor("IDBDatabase",
    IDBDatabaseProto);
  try {
    Object.setPrototypeOf(IDBDatabaseCtor, G.EventTarget);
  } catch (e) {}
  function makeDatabase(name, version, storeNames) {
    return makeObj(IDBDatabaseProto, "IDBDatabase", {
      name: name, version: version, storeNames: storeNames,
      schema: {}, closed: false, closePending: false,
      upgradeTx: null, txQueue: [], activeTx: null
    });
  }
  defGetter(IDBDatabaseProto, "name", function () {
    return slotOf(this, "IDBDatabase", "name").name;
  });
  defGetter(IDBDatabaseProto, "version", function () {
    return slotOf(this, "IDBDatabase", "version").version;
  });
  defGetter(IDBDatabaseProto, "objectStoreNames", function () {
    return stringList(
      slotOf(this, "IDBDatabase", "objectStoreNames").storeNames);
  });
  defineHandlers(IDBDatabaseProto, "IDBDatabase",
    ["abort", "close", "error", "versionchange"]);
  defineEventTargetMethods(IDBDatabaseProto, "IDBDatabase");
  defMethod(IDBDatabaseProto, "close", function () {
    var slot = slotOf(this, "IDBDatabase", "close");
    if (slot.closePending) return undefined;
    slot.closePending = true;
    maybeFinalizeClose(this);
    return undefined;
  }, 0);
  function maybeFinalizeClose(db) {
    var slot = anySlot(db);
    if (!slot.closePending || slot.closed) return;
    if (slot.activeTx || slot.txQueue.length > 0) return;
    slot.closed = true;
    var i = connections.indexOf(db);
    if (i >= 0) connections.splice(i, 1);
    retryWaiters();
  }
  function upgradeTxOf(db, member) {
    var slot = slotOf(db, "IDBDatabase", member);
    var tx = slot.upgradeTx;
    if (!tx || anySlot(tx).finished) {
      throwErr("InvalidStateError",
        member + " called outside a versionchange transaction");
    }
    if (!txIsActive(anySlot(tx))) {
      throwErr("TransactionInactiveError",
        "versionchange transaction is not active");
    }
    return tx;
  }
  defMethod(IDBDatabaseProto, "createObjectStore",
    function (name, options) {
      var tx = upgradeTxOf(this, "createObjectStore");
      requireArgs(arguments, 1, "IDBDatabase.createObjectStore");
      var opts = dictArg(options,
        "IDBDatabase.createObjectStore options");
      var keyPath = convertKeyPath(opts.keyPath);
      if (keyPath !== null && !validKeyPath(keyPath)) {
        throwErr("SyntaxError", "invalid keyPath");
      }
      var storeName = domString(name);
      var txSlot = anySlot(tx);
      var dbRecord = txDbRecord(txSlot);
      if (findStore(dbRecord, storeName)) {
        throwErr("ConstraintError",
          "object store already exists: " + storeName);
      }
      var autoIncrement = !!opts.autoIncrement;
      if (autoIncrement &&
          (keyPath === "" || Array.isArray(keyPath))) {
        throwErr("InvalidAccessError",
          "autoIncrement with an empty or array keyPath");
      }
      var record = {
        name: storeName, keyPath: keyPath,
        autoIncrement: autoIncrement, gen: 1,
        indexes: [], records: []
      };
      dbRecord.stores.push(record);
      refreshSchema(anySlot(this), dbRecord);
      if (txSlot.storeNames.indexOf(storeName) < 0) {
        txSlot.storeNames.push(storeName);
      }
      return makeObjectStore(tx, storeName, record);
    }, 1);
  defMethod(IDBDatabaseProto, "deleteObjectStore",
    function (name) {
      var tx = upgradeTxOf(this, "deleteObjectStore");
      requireArgs(arguments, 1, "IDBDatabase.deleteObjectStore");
      var storeName = domString(name);
      var txSlot = anySlot(tx);
      var dbRecord = txDbRecord(txSlot);
      var record = findStore(dbRecord, storeName);
      if (!record) {
        throwErr("NotFoundError",
          "object store not found: " + storeName);
      }
      dbRecord.stores = dbRecord.stores.filter(function (s) {
        return s !== record;
      });
      txSlot.storeNames = txSlot.storeNames.filter(function (n) {
        return n !== storeName;
      });
      delete txSlot.storeCache[storeName];
      // Handles to the deleted store throw InvalidState
      // from now on; requests already queued keep their
      // captured record and still run.
      txSlot.handles.forEach(function (handle) {
        var hs = anySlot(handle);
        if (hs && hs.kind === "IDBObjectStore" &&
            hs.record === record) {
          hs.deleted = true;
        }
        if (hs && hs.kind === "IDBIndex" &&
            anySlot(hs.store).record === record) {
          hs.deleted = true;
        }
      });
      refreshSchema(anySlot(this), dbRecord);
      return undefined;
    }, 1);
  defMethod(IDBDatabaseProto, "transaction",
    function (storeNames, mode, options) {
      var slot = slotOf(this, "IDBDatabase", "transaction");
      requireArgs(arguments, 1, "IDBDatabase.transaction");
      // WebIDL conversion (mode/durability enums, scope
      // sequence) happens before the method steps.
      var modeText = mode === undefined ? "readonly"
        : enumValue(mode, ["readonly", "readwrite"],
            "IDBDatabase.transaction mode");
      var opts = dictArg(options,
        "IDBDatabase.transaction options");
      var durability = opts.durability === undefined
        ? "default"
        : enumValue(opts.durability,
            ["default", "strict", "relaxed"],
            "IDBTransactionOptions.durability");
      var names;
      if (typeof storeNames === "string") {
        names = [storeNames];
      } else if (storeNames && typeof storeNames === "object" &&
          typeof storeNames[Symbol.iterator] === "function") {
        names = [];
        var it = storeNames[Symbol.iterator]();
        var step;
        while (!(step = it.next()).done) {
          names.push(domString(step.value));
        }
      } else {
        typeErr("storeNames is not a string or sequence");
      }
      if (slot.upgradeTx && !anySlot(slot.upgradeTx).finished) {
        throwErr("InvalidStateError",
          "a versionchange transaction is in progress");
      }
      if (slot.closePending) {
        throwErr("InvalidStateError",
          "database connection is closed");
      }
      var unique = [];
      names.forEach(function (n) {
        if (unique.indexOf(n) < 0) unique.push(n);
      });
      for (var i = 0; i < unique.length; i++) {
        if (slot.storeNames.indexOf(unique[i]) < 0) {
          throwErr("NotFoundError",
            "object store not found: " + unique[i]);
        }
      }
      if (unique.length === 0) {
        throwErr("InvalidAccessError",
          "transaction scope is empty");
      }
      var tx = makeTransaction(this, unique, modeText, durability);
      enqueueTransaction(tx);
      return tx;
    }, 1);

  // ----------------------------------------------------- transactions
  var IDBTransactionProto = Object.create(EventTargetProto);
  var IDBTransactionCtor = illegalCtor("IDBTransaction",
    IDBTransactionProto);
  try {
    Object.setPrototypeOf(IDBTransactionCtor, G.EventTarget);
  } catch (e) {}
  function makeTransaction(db, storeNames, mode, durability) {
    var tx = makeObj(IDBTransactionProto, "IDBTransaction", {
      db: db, mode: mode, durability: durability,
      error: null, storeNames: storeNames.slice(),
      state: "active", started: false, finished: false,
      dispatching: false, pending: 0, pendingRequests: [],
      queued: [], running: false, seq: 0, token: null,
      stateJson: null, data: null, approxSize: 0,
      onFinish: null, storeCache: {}, handles: []
    });
    anySlot(tx).parent = db;
    scheduleDeactivate(tx);
    return tx;
  }
  defGetter(IDBTransactionProto, "objectStoreNames", function () {
    var slot = slotOf(this, "IDBTransaction", "objectStoreNames");
    if (slot.mode === "versionchange" && slot.data) {
      var dbRecord = txDbRecord(slot);
      if (dbRecord) return stringList(sortedNames(dbRecord.stores));
    }
    return stringList(slot.storeNames);
  });
  defGetter(IDBTransactionProto, "mode", function () {
    return slotOf(this, "IDBTransaction", "mode").mode;
  });
  defGetter(IDBTransactionProto, "durability", function () {
    return slotOf(this, "IDBTransaction", "durability").durability;
  });
  defGetter(IDBTransactionProto, "db", function () {
    return slotOf(this, "IDBTransaction", "db").db;
  });
  defGetter(IDBTransactionProto, "error", function () {
    return slotOf(this, "IDBTransaction", "error").error;
  });
  defineHandlers(IDBTransactionProto, "IDBTransaction",
    ["abort", "complete", "error"]);
  defineEventTargetMethods(IDBTransactionProto, "IDBTransaction");
  defMethod(IDBTransactionProto, "objectStore", function (name) {
    var slot = slotOf(this, "IDBTransaction", "objectStore");
    requireArgs(arguments, 1, "IDBTransaction.objectStore");
    var storeName = domString(name);
    if (slot.storeNames.indexOf(storeName) < 0) {
      throwErr("NotFoundError",
        "object store not in transaction scope: " + storeName);
    }
    if (slot.storeCache[storeName]) {
      return slot.storeCache[storeName];
    }
    var record = null;
    if (slot.data) {
      var dbRecord = txDbRecord(slot);
      record = dbRecord ? findStore(dbRecord, storeName) : null;
    }
    var store = makeObjectStore(this, storeName, record);
    slot.storeCache[storeName] = store;
    return store;
  }, 1);
  defMethod(IDBTransactionProto, "abort", function () {
    var slot = slotOf(this, "IDBTransaction", "abort");
    if (slot.finished || slot.state === "aborting") {
      throwErr("InvalidStateError",
        "transaction is already finished");
    }
    slot.state = "aborting";
    var tx = this;
    queueMicrotask(function () {
      if (!anySlot(tx).finished) {
        abortTransaction(tx,
          domErr("AbortError", "transaction aborted"));
      }
    });
    return undefined;
  }, 0);
  defMethod(IDBTransactionProto, "commit", function () {
    var slot = slotOf(this, "IDBTransaction", "commit");
    if (slot.finished || slot.state === "committing" ||
        !txIsActive(slot)) {
      throwErr("InvalidStateError",
        "transaction is not active");
    }
    slot.state = "committing";
    maybeCommit(this);
    return undefined;
  }, 0);
  function txDbRecord(txSlot) {
    return txSlot.data ? findDb(txSlot.data, anySlot(txSlot.db).name)
      : null;
  }
  // Activity: the transaction stays active while
  // requests are placed or events dispatched in this
  // task/microtask chain. Each placement/dispatch bumps
  // seq; a deactivation check queued now only fires if
  // seq is unchanged when it runs (i.e. a full microtask
  // turn passed with no activity — a timer, say).
  function activity(txSlot) {
    txSlot.seq++;
  }
  function scheduleDeactivate(tx) {
    var slot = anySlot(tx);
    // One pending check per transaction: an unbounded
    // chain of rescheduling checks would grow the
    // microtask queue quadratically over a long
    // transaction (and overflow tok-js's checkpoint).
    if (slot.deactivateQueued) return;
    slot.deactivateQueued = true;
    var seq = slot.seq;
    queueMicrotask(function () {
      slot.deactivateQueued = false;
      if (slot.finished || slot.state !== "active") return;
      if (slot.seq !== seq) {
        scheduleDeactivate(tx);
        return;
      }
      if (!slot.dispatching) slot.state = "inactive";
    });
  }
  function txIsActive(txSlot) {
    return !txSlot.finished &&
      (txSlot.state === "active" || txSlot.dispatching);
  }
  function checkActive(txSlot) {
    if (!txIsActive(txSlot)) {
      throwErr("TransactionInactiveError",
        "transaction is not active");
    }
  }
  function checkWritable(txSlot) {
    checkActive(txSlot);
    if (txSlot.mode === "readonly") {
      throwErr("ReadOnlyError", "transaction is readonly");
    }
  }
  function enqueueTransaction(tx) {
    var dbSlot = anySlot(anySlot(tx).db);
    dbSlot.txQueue.push(tx);
    pumpTransactions(anySlot(tx).db);
  }
  function pumpTransactions(db) {
    var dbSlot = anySlot(db);
    if (dbSlot.activeTx || dbSlot.txQueue.length === 0) return;
    var tx = dbSlot.txQueue.shift();
    dbSlot.activeTx = tx;
    queueMicrotask(function () {
      startTransaction(tx);
    });
  }
  function finishTxSlot(tx) {
    var db = anySlot(tx).db;
    var dbSlot = anySlot(db);
    if (dbSlot.activeTx === tx) dbSlot.activeTx = null;
    pumpTransactions(db);
    maybeFinalizeClose(db);
  }
  // Acquire the host lock without blocking this realm's
  // thread: begin() returns null when another
  // realm/process holds it, and we retry on a timer.
  function beginWhenFree(cb) {
    var begun = host.begin();
    if (begun) {
      cb(begun);
      return;
    }
    setTimeout(function () { beginWhenFree(cb); }, 1);
  }
  function startTransaction(tx) {
    var slot = anySlot(tx);
    if (slot.finished) {
      finishTxSlot(tx);
      return;
    }
    beginWhenFree(function (begun) {
      if (slot.finished) {
        host.abort(begun.token);
        finishTxSlot(tx);
        return;
      }
      slot.token = begun.token;
      slot.stateJson = begun.state;
      slot.data = parseState(begun.state);
      slot.approxSize = begun.state ? begun.state.length : 0;
      var dbSlot = anySlot(slot.db);
      var dbRecord = txDbRecord(slot);
      if (!dbRecord || dbRecord.version !== dbSlot.version) {
        // Deleted or upgraded by another realm since this
        // connection opened; fail instead of writing
        // against a stale schema.
        var err = domErr("InvalidStateError",
          "database was deleted or upgraded by another connection");
        slot.error = err;
        fireAt(tx, "error", true, false);
        abortTransaction(tx, err);
        return;
      }
      for (var i = 0; i < slot.storeNames.length; i++) {
        if (!findStore(dbRecord, slot.storeNames[i])) {
          var nf = domErr("NotFoundError",
            "object store not found: " + slot.storeNames[i]);
          slot.error = nf;
          fireAt(tx, "error", true, false);
          abortTransaction(tx, nf);
          return;
        }
      }
      refreshSchema(dbSlot, dbRecord);
      // Resolve record refs for handles created while
      // the transaction was queued.
      slot.handles.forEach(function (handle) {
        var hs = anySlot(handle);
        if (hs.kind === "IDBObjectStore" && !hs.record) {
          hs.record = findStore(dbRecord, hs.name);
        }
        if (hs.kind === "IDBIndex" && !hs.record) {
          var storeRec = anySlot(hs.store).record ||
            findStore(dbRecord, anySlot(hs.store).name);
          hs.record = storeRec
            ? findIndex(storeRec, hs.name) : null;
        }
      });
      slot.started = true;
      runQueued(tx);
      maybeCommit(tx);
    });
  }
  function requestDone(tx) {
    var slot = anySlot(tx);
    slot.pending--;
    activity(slot);
    scheduleDeactivate(tx);
    maybeCommit(tx);
  }
  function maybeCommit(tx) {
    var slot = anySlot(tx);
    // Not deduped: the check queued by requestDone must
    // run after promise handlers queued during the
    // dispatch, or the transaction would commit before
    // an awaited handler places its next request. Each
    // check runs once and stale ones return on seq.
    var seq = slot.seq;
    queueMicrotask(function () {
      if (slot.finished || !slot.started) return;
      if (slot.seq !== seq) return;
      if (slot.pending > 0 || slot.dispatching) return;
      commitTransaction(tx);
    });
  }
  function commitTransaction(tx) {
    var slot = anySlot(tx);
    if (slot.finished) return;
    slot.finished = true;
    slot.state = "finished";
    var errorName = "";
    if (slot.mode === "readonly") {
      // Nothing to write; release the lock.
      if (slot.token !== null) host.abort(slot.token);
    } else {
      errorName = host.commit(slot.token,
        JSON.stringify(slot.data));
    }
    slot.token = null;
    if (errorName) {
      var err = domErr(errorName,
        "transaction commit failed: " + errorName);
      slot.error = err;
      fireAt(tx, "error", true, false);
      fireAt(tx, "abort", true, false);
      if (slot.onFinish) slot.onFinish(err);
    } else {
      fireAt(tx, "complete", false, false);
      if (slot.onFinish) slot.onFinish(null);
    }
    finishTxSlot(tx);
  }
  function abortTransaction(tx, error) {
    var slot = anySlot(tx);
    if (slot.finished) return;
    slot.finished = true;
    slot.state = "finished";
    if (slot.token !== null) {
      host.abort(slot.token);
      slot.token = null;
    }
    if (!slot.error) slot.error = error;
    // Pending requests fail with AbortError.
    var pending = slot.pendingRequests.slice();
    slot.pendingRequests = [];
    slot.queued = [];
    pending.forEach(function (req) {
      var rs = anySlot(req);
      if (rs.done) return;
      rs.result = undefined;
      rs.error = domErr("AbortError", "transaction aborted");
      rs.done = true;
      rs.resultAvailable = true;
      fireAt(req, "error", true, true);
    });
    slot.pending = 0;
    fireAt(tx, "abort", true, false);
    if (slot.onFinish) slot.onFinish(slot.error);
    finishTxSlot(tx);
  }
  // Queue one request operation. `op` runs when the
  // transaction has started and earlier requests have
  // completed; it returns the result or throws a
  // DOMException for the request error path. A cursor
  // op returns { __cursorStep } and drives its own
  // success events.
  function queueRequest(tx, source, op) {
    var slot = anySlot(tx);
    var req = makeRequest(source, tx, false);
    slot.pending++;
    slot.pendingRequests.push(req);
    activity(slot);
    slot.queued.push({ req: req, op: op });
    if (slot.started) runQueued(tx);
    return req;
  }
  // Queue an internal operation (unique-index creation
  // check): no request object, a throw aborts the
  // transaction with that error.
  function queueInternal(tx, op) {
    var slot = anySlot(tx);
    slot.pending++;
    activity(slot);
    slot.queued.push({ req: null, op: op });
    if (slot.started) runQueued(tx);
  }
  function runQueued(tx) {
    var slot = anySlot(tx);
    if (slot.running) return;
    slot.running = true;
    var step = function () {
      if (slot.finished) {
        slot.running = false;
        return;
      }
      var item = slot.queued.shift();
      if (!item) {
        slot.running = false;
        return;
      }
      queueMicrotask(function () {
        if (slot.finished) {
          slot.running = false;
          return;
        }
        var result;
        try {
          result = item.op();
        } catch (e) {
          slot.running = false;
          var err = e && e.name
            ? e : domErr("UnknownError", String(e));
          if (item.req) {
            failRequest(item.req, err);
          } else {
            slot.pending--;
            if (!slot.error) slot.error = err;
            abortTransaction(tx, err);
            return;
          }
          if (!slot.finished) runQueued(tx);
          return;
        }
        slot.running = false;
        if (result && result.__cursorStep) {
          result.__cursorStep(item.req);
        } else if (item.req) {
          succeedRequest(item.req, result);
        } else {
          slot.pending--;
          activity(slot);
          maybeCommit(tx);
        }
        if (!slot.finished) runQueued(tx);
      });
    };
    step();
  }

  // ----------------------------------------------------- object stores
  var IDBObjectStoreProto = {};
  var IDBObjectStoreCtor = illegalCtor("IDBObjectStore",
    IDBObjectStoreProto);
  function makeObjectStore(tx, name, record) {
    var txSlot = anySlot(tx);
    var cached = anySlot(txSlot.db).schema[name];
    var store = makeObj(IDBObjectStoreProto, "IDBObjectStore", {
      tx: tx, name: name, record: record || null,
      deleted: false,
      cachedKeyPath: cached ? cached.keyPath : undefined,
      cachedAutoIncrement: cached ? cached.autoIncrement : false,
      cachedIndexes: cached ? cached.indexes : null
    });
    txSlot.handles.push(store);
    return store;
  }
  function storeSlot(obj, member) {
    return slotOf(obj, "IDBObjectStore", member);
  }
  function storeRecord(slot) {
    if (slot.record) return slot.record;
    var txSlot = anySlot(slot.tx);
    if (!txSlot.data) return null;
    var dbRecord = txDbRecord(txSlot);
    slot.record = dbRecord ? findStore(dbRecord, slot.name) : null;
    return slot.record;
  }
  function requireStoreRecord(slot) {
    var record = storeRecord(slot);
    if (!record) {
      throwErr("InvalidStateError",
        "object store has been deleted: " + slot.name);
    }
    return record;
  }
  function checkStoreUsable(slot) {
    if (slot.deleted) {
      throwErr("InvalidStateError",
        "object store has been deleted: " + slot.name);
    }
  }
  defAccessor(IDBObjectStoreProto, "name",
    function () {
      return storeSlot(this, "name").name;
    },
    function (value) {
      var slot = storeSlot(this, "name");
      var newName = domString(value);
      var txSlot = anySlot(slot.tx);
      if (slot.deleted) {
        throwErr("InvalidStateError",
          "object store has been deleted: " + slot.name);
      }
      if (txSlot.mode !== "versionchange") {
        throwErr("InvalidStateError",
          "object store rename outside a versionchange transaction");
      }
      if (!txIsActive(txSlot)) {
        throwErr("TransactionInactiveError",
          "versionchange transaction is not active");
      }
      if (newName === slot.name) return;
      var dbRecord = txDbRecord(txSlot);
      if (findStore(dbRecord, newName)) {
        throwErr("ConstraintError",
          "object store already exists: " + newName);
      }
      var oldName = slot.name;
      var record = requireStoreRecord(slot);
      record.name = newName;
      txSlot.storeNames = txSlot.storeNames.map(function (n) {
        return n === oldName ? newName : n;
      });
      if (txSlot.storeCache[oldName]) {
        txSlot.storeCache[newName] = txSlot.storeCache[oldName];
        delete txSlot.storeCache[oldName];
      }
      txSlot.handles.forEach(function (handle) {
        var hs = anySlot(handle);
        if (hs.kind === "IDBObjectStore" && hs.record === record) {
          hs.name = newName;
        }
      });
      refreshSchema(anySlot(txSlot.db), dbRecord);
    });
  defGetter(IDBObjectStoreProto, "keyPath", function () {
    var slot = storeSlot(this, "keyPath");
    var record = storeRecord(slot);
    if (record) {
      return Array.isArray(record.keyPath)
        ? record.keyPath.slice() : record.keyPath;
    }
    if (slot.cachedKeyPath === undefined) return null;
    return Array.isArray(slot.cachedKeyPath)
      ? slot.cachedKeyPath.slice() : slot.cachedKeyPath;
  });
  defGetter(IDBObjectStoreProto, "indexNames", function () {
    var slot = storeSlot(this, "indexNames");
    var record = storeRecord(slot);
    if (record) return stringList(sortedNames(record.indexes));
    return stringList((slot.cachedIndexes || []).map(
      function (i) { return i.name; }));
  });
  defGetter(IDBObjectStoreProto, "transaction", function () {
    return storeSlot(this, "transaction").tx;
  });
  defGetter(IDBObjectStoreProto, "autoIncrement", function () {
    var slot = storeSlot(this, "autoIncrement");
    var record = storeRecord(slot);
    return record ? !!record.autoIncrement
      : !!slot.cachedAutoIncrement;
  });
  defMethod(IDBObjectStoreProto, "createIndex",
    function (name, keyPath, options) {
      var slot = storeSlot(this, "createIndex");
      requireArgs(arguments, 2, "IDBObjectStore.createIndex");
      var txSlot = anySlot(slot.tx);
      if (txSlot.mode !== "versionchange" || txSlot.finished) {
        throwErr("InvalidStateError",
          "createIndex outside a versionchange transaction");
      }
      checkStoreUsable(slot);
      if (!txIsActive(txSlot)) {
        throwErr("TransactionInactiveError",
          "versionchange transaction is not active");
      }
      var indexName = domString(name);
      var record = requireStoreRecord(slot);
      if (findIndex(record, indexName)) {
        throwErr("ConstraintError",
          "index already exists: " + indexName);
      }
      var converted = convertKeyPath(keyPath);
      if (converted === null || !validKeyPath(converted)) {
        throwErr("SyntaxError", "invalid index keyPath");
      }
      var opts = dictArg(options,
        "IDBObjectStore.createIndex options");
      var unique = !!opts.unique;
      var multiEntry = !!opts.multiEntry;
      if (multiEntry && Array.isArray(converted)) {
        throwErr("InvalidAccessError",
          "multiEntry with an array keyPath");
      }
      var indexRecord = {
        name: indexName, keyPath: converted,
        unique: unique, multiEntry: multiEntry
      };
      record.indexes.push(indexRecord);
      refreshSchema(anySlot(txSlot.db), txDbRecord(txSlot));
      if (unique) {
        // Index creation is an asynchronous request in
        // the upgrade transaction: duplicates present
        // when it executes abort the transaction with
        // ConstraintError.
        queueInternal(slot.tx, function () {
          if (hasUniqueDuplicates(record, indexRecord)) {
            throwErr("ConstraintError",
              "unique index constraint violated: " + indexName);
          }
          return undefined;
        });
      }
      return makeIndex(this, indexName, indexRecord);
    }, 2);
  defMethod(IDBObjectStoreProto, "deleteIndex", function (name) {
    var slot = storeSlot(this, "deleteIndex");
    requireArgs(arguments, 1, "IDBObjectStore.deleteIndex");
    var txSlot = anySlot(slot.tx);
    if (txSlot.mode !== "versionchange" || txSlot.finished) {
      throwErr("InvalidStateError",
        "deleteIndex outside a versionchange transaction");
    }
    checkStoreUsable(slot);
    if (!txIsActive(txSlot)) {
      throwErr("TransactionInactiveError",
        "versionchange transaction is not active");
    }
    var indexName = domString(name);
    var record = requireStoreRecord(slot);
    var indexRecord = findIndex(record, indexName);
    if (!indexRecord) {
      throwErr("NotFoundError", "index not found: " + indexName);
    }
    record.indexes = record.indexes.filter(function (i) {
      return i !== indexRecord;
    });
    txSlot.handles.forEach(function (handle) {
      var hs = anySlot(handle);
      if (hs.kind === "IDBIndex" && hs.record === indexRecord) {
        hs.deleted = true;
      }
    });
    refreshSchema(anySlot(txSlot.db), txDbRecord(txSlot));
    return undefined;
  }, 1);
  defMethod(IDBObjectStoreProto, "index", function (name) {
    var slot = storeSlot(this, "index");
    requireArgs(arguments, 1, "IDBObjectStore.index");
    var indexName = domString(name);
    var record = storeRecord(slot);
    var indexRecord = record ? findIndex(record, indexName) : null;
    if (record && !indexRecord) {
      throwErr("NotFoundError", "index not found: " + indexName);
    }
    if (!record && slot.cachedIndexes &&
        !slot.cachedIndexes.some(function (i) {
          return i.name === indexName;
        })) {
      throwErr("NotFoundError", "index not found: " + indexName);
    }
    return makeIndex(this, indexName, indexRecord);
  }, 1);
  // Shared put/add preparation: clone the value, resolve
  // the key. Throws synchronously per spec (DataError /
  // DataCloneError / ReadOnlyError /
  // TransactionInactiveError / InvalidStateError).
  function prepareWrite(slot, value, key, hasKey) {
    checkStoreUsable(slot);
    var txSlot = anySlot(slot.tx);
    checkWritable(txSlot);
    var record = storeRecord(slot);
    var keyPath = record ? record.keyPath : slot.cachedKeyPath;
    var autoIncrement = record
      ? record.autoIncrement : slot.cachedAutoIncrement;
    if (keyPath === undefined && !record) {
      // Schema unknown until the transaction starts;
      // defer key resolution to execution.
      return { cloned: cloneValue(value), encKey: null,
        generated: false, deferred: true, hasKey: hasKey,
        key: key };
    }
    if (hasKey && keyPath !== null && keyPath !== undefined) {
      throwErr("DataError", "object store uses in-line keys");
    }
    var cloned = cloneValue(value);
    var encKey = null;
    var generated = false;
    if (hasKey) {
      encKey = encodeKey(key);
      if (encKey === null) {
        throwErr("DataError", "key is not a valid key");
      }
    } else if (keyPath !== null && keyPath !== undefined) {
      var extracted = extractKeyPath(cloned, keyPath);
      if (extracted.found) {
        encKey = encodeKey(extracted.value);
        if (encKey === null) {
          throwErr("DataError",
            "value at keyPath is not a valid key");
        }
      } else if (autoIncrement) {
        generated = true;
        checkGeneratedPath(cloned, keyPath);
      } else {
        throwErr("DataError", "value has no key at the keyPath");
      }
    } else if (autoIncrement) {
      generated = true;
    } else {
      throwErr("DataError",
        "no key provided and store has no key generator");
    }
    return { cloned: cloned, encKey: encKey,
      generated: generated, deferred: false };
  }
  function checkGeneratedPath(cloned, keyPath) {
    if (typeof keyPath !== "string" || keyPath === "") return;
    if (cloned === null || typeof cloned !== "object") {
      throwErr("DataError",
        "cannot set key at keyPath on a primitive value");
    }
    var segs = keyPath.split(".");
    var cur = cloned;
    for (var i = 0; i < segs.length - 1; i++) {
      var next = cur[segs[i]];
      if (next === undefined) return;
      if (next === null || typeof next !== "object") {
        throwErr("DataError",
          "cannot set key at keyPath through a primitive value");
      }
      cur = next;
    }
  }
  function executeWrite(slot, prepared, isAdd) {
    var txSlot = anySlot(slot.tx);
    var record = requireStoreRecord(slot);
    var encKey = prepared.encKey;
    var value = prepared.cloned;
    if (prepared.deferred) {
      if (prepared.hasKey && record.keyPath !== null) {
        throwErr("DataError", "object store uses in-line keys");
      }
      if (prepared.hasKey) {
        encKey = encodeKey(prepared.key);
        if (encKey === null) {
          throwErr("DataError", "key is not a valid key");
        }
      } else if (record.keyPath !== null) {
        var extracted = extractKeyPath(value, record.keyPath);
        if (extracted.found) {
          encKey = encodeKey(extracted.value);
          if (encKey === null) {
            throwErr("DataError",
              "value at keyPath is not a valid key");
          }
        } else if (record.autoIncrement) {
          prepared.generated = true;
        } else {
          throwErr("DataError", "value has no key at the keyPath");
        }
      } else if (record.autoIncrement) {
        prepared.generated = true;
      } else {
        throwErr("DataError",
          "no key provided and store has no key generator");
      }
    }
    var pos = prepared.generated ? -1 : recordAt(record, encKey);
    if (isAdd && pos >= 0) {
      throwErr("ConstraintError", "key already exists");
    }
    if (prepared.generated) {
      if (record.gen > 9007199254740992) {
        throwErr("ConstraintError", "key generator exhausted");
      }
      encKey = { k: 0, v: record.gen };
      // Unique check before consuming the generator, so
      // a failed insert does not burn a key.
      if (uniqueViolation(record, encKey, value)) {
        throwErr("ConstraintError",
          "unique index constraint violated");
      }
      record.gen += 1;
      if (typeof record.keyPath === "string" &&
          record.keyPath !== "") {
        setKeyPath(value, record.keyPath, encKey.v);
      }
    } else {
      if (uniqueViolation(record, encKey, value)) {
        throwErr("ConstraintError",
          "unique index constraint violated");
      }
      if (encKey.k === 0 && record.autoIncrement) {
        var next = Math.min(Math.floor(encKey.v),
          9007199254740992) + 1;
        if (next > record.gen) record.gen = next;
      }
    }
    var encValue = encodeValue(value);
    var approx = JSON.stringify(encValue).length;
    if (txSlot.approxSize + approx > QUOTA_BYTES) {
      throwErr("QuotaExceededError",
        "IndexedDB quota exceeded for this origin");
    }
    txSlot.approxSize += approx;
    if (pos >= 0) {
      record.records[pos] = [encKey, encValue];
    } else {
      record.records.splice(recordPos(record, encKey), 0,
        [encKey, encValue]);
    }
    return decodeKey(encKey);
  }
  function writeMethod(isAdd) {
    return function (value, key) {
      var slot = storeSlot(this, isAdd ? "add" : "put");
      requireArgs(arguments, 1,
        "IDBObjectStore." + (isAdd ? "add" : "put"));
      var hasKey = arguments.length >= 2 && key !== undefined;
      var prepared = prepareWrite(slot, value, key, hasKey);
      return queueRequest(slot.tx, this, function () {
        return executeWrite(slot, prepared, isAdd);
      });
    };
  }
  defMethod(IDBObjectStoreProto, "put", writeMethod(false), 1);
  defMethod(IDBObjectStoreProto, "add", writeMethod(true), 1);
  function readCheck(slot, member) {
    checkStoreUsable(slot);
    checkActive(anySlot(slot.tx));
  }
  defMethod(IDBObjectStoreProto, "get", function (query) {
    var slot = storeSlot(this, "get");
    requireArgs(arguments, 1, "IDBObjectStore.get");
    readCheck(slot, "get");
    var range = queryRange(query, true);
    return queueRequest(slot.tx, this, function () {
      var hits = storeEntries(requireStoreRecord(slot), range);
      return hits.length ? decodeValue(hits[0].record[1])
        : undefined;
    });
  }, 1);
  defMethod(IDBObjectStoreProto, "getKey", function (query) {
    var slot = storeSlot(this, "getKey");
    requireArgs(arguments, 1, "IDBObjectStore.getKey");
    readCheck(slot, "getKey");
    var range = queryRange(query, true);
    return queueRequest(slot.tx, this, function () {
      var hits = storeEntries(requireStoreRecord(slot), range);
      return hits.length ? decodeKey(hits[0].pkey) : undefined;
    });
  }, 1);
  function getAllMethod(kind) {
    // kind: "value" | "key" | "record"
    return function (queryOrOptions, count) {
      var slot = storeSlot(this,
        kind === "record" ? "getAllRecords"
          : kind === "key" ? "getAllKeys" : "getAll");
      readCheck(slot, "getAll");
      var args = getAllArgs(queryOrOptions, count,
        kind === "record");
      return queueRequest(slot.tx, this, function () {
        var entries = orderEntries(
          storeEntries(requireStoreRecord(slot), args.range),
          args.direction, args.count);
        return entries.map(function (entry) {
          if (kind === "value") {
            return decodeValue(entry.record[1]);
          }
          if (kind === "key") return decodeKey(entry.pkey);
          return makeRecord(entry);
        });
      });
    };
  }
  defMethod(IDBObjectStoreProto, "getAll",
    getAllMethod("value"), 0);
  defMethod(IDBObjectStoreProto, "getAllKeys",
    getAllMethod("key"), 0);
  defMethod(IDBObjectStoreProto, "getAllRecords",
    getAllMethod("record"), 0);
  defMethod(IDBObjectStoreProto, "count", function (query) {
    var slot = storeSlot(this, "count");
    readCheck(slot, "count");
    var range = queryRange(query, false);
    return queueRequest(slot.tx, this, function () {
      return storeEntries(requireStoreRecord(slot), range).length;
    });
  }, 0);
  defMethod(IDBObjectStoreProto, "delete", function (query) {
    var slot = storeSlot(this, "delete");
    requireArgs(arguments, 1, "IDBObjectStore.delete");
    checkStoreUsable(slot);
    checkWritable(anySlot(slot.tx));
    var range = queryRange(query, true);
    return queueRequest(slot.tx, this, function () {
      var record = requireStoreRecord(slot);
      record.records = record.records.filter(function (rec) {
        return !rangeIncludes(range, rec[0]);
      });
      return undefined;
    });
  }, 1);
  defMethod(IDBObjectStoreProto, "clear", function () {
    var slot = storeSlot(this, "clear");
    checkStoreUsable(slot);
    checkWritable(anySlot(slot.tx));
    return queueRequest(slot.tx, this, function () {
      requireStoreRecord(slot).records = [];
      return undefined;
    });
  }, 0);
  defMethod(IDBObjectStoreProto, "openCursor",
    function (query, direction) {
      return openCursor(this, null, query, direction, true);
    }, 0);
  defMethod(IDBObjectStoreProto, "openKeyCursor",
    function (query, direction) {
      return openCursor(this, null, query, direction, false);
    }, 0);

  // ----------------------------------------------------------- records
  var IDBRecordProto = {};
  var IDBRecordCtor = illegalCtor("IDBRecord", IDBRecordProto);
  function makeRecord(entry) {
    return makeObj(IDBRecordProto, "IDBRecord", {
      key: decodeKey(entry.key),
      primaryKey: decodeKey(entry.pkey),
      value: decodeValue(entry.record[1])
    });
  }
  defGetter(IDBRecordProto, "key", function () {
    return slotOf(this, "IDBRecord", "key").key;
  });
  defGetter(IDBRecordProto, "primaryKey", function () {
    return slotOf(this, "IDBRecord", "primaryKey").primaryKey;
  });
  defGetter(IDBRecordProto, "value", function () {
    return slotOf(this, "IDBRecord", "value").value;
  });

  // ----------------------------------------------------------- indexes
  var IDBIndexProto = {};
  var IDBIndexCtor = illegalCtor("IDBIndex", IDBIndexProto);
  function makeIndex(store, name, record) {
    var storeSlotObj = anySlot(store);
    var txSlot = anySlot(storeSlotObj.tx);
    var cached = null;
    var schema = anySlot(txSlot.db).schema[storeSlotObj.name];
    if (schema) {
      schema.indexes.forEach(function (i) {
        if (i.name === name) cached = i;
      });
    }
    var index = makeObj(IDBIndexProto, "IDBIndex", {
      store: store, name: name, record: record || null,
      deleted: false, cached: cached
    });
    txSlot.handles.push(index);
    return index;
  }
  function indexSlot(obj, member) {
    return slotOf(obj, "IDBIndex", member);
  }
  function indexRecordOf(slot) {
    if (slot.record) return slot.record;
    var storeRec = storeRecord(anySlot(slot.store));
    slot.record = storeRec ? findIndex(storeRec, slot.name) : null;
    return slot.record;
  }
  function checkIndexUsable(slot) {
    if (slot.deleted || anySlot(slot.store).deleted) {
      throwErr("InvalidStateError",
        "index has been deleted: " + slot.name);
    }
  }
  function indexEntriesFor(slot, range) {
    var storeRec = requireStoreRecord(anySlot(slot.store));
    var indexRec = indexRecordOf(slot);
    if (!indexRec) {
      throwErr("InvalidStateError",
        "index has been deleted: " + slot.name);
    }
    return indexEntries(storeRec, indexRec, range);
  }
  defAccessor(IDBIndexProto, "name",
    function () {
      return indexSlot(this, "name").name;
    },
    function (value) {
      var slot = indexSlot(this, "name");
      var newName = domString(value);
      var txSlot = anySlot(anySlot(slot.store).tx);
      if (txSlot.mode !== "versionchange") {
        throwErr("InvalidStateError",
          "index rename outside a versionchange transaction");
      }
      if (!txIsActive(txSlot)) {
        throwErr("TransactionInactiveError",
          "versionchange transaction is not active");
      }
      checkIndexUsable(slot);
      if (newName === slot.name) return;
      var storeRec = requireStoreRecord(anySlot(slot.store));
      if (findIndex(storeRec, newName)) {
        throwErr("ConstraintError",
          "index already exists: " + newName);
      }
      var record = indexRecordOf(slot);
      record.name = newName;
      txSlot.handles.forEach(function (handle) {
        var hs = anySlot(handle);
        if (hs.kind === "IDBIndex" && hs.record === record) {
          hs.name = newName;
        }
      });
      refreshSchema(anySlot(txSlot.db), txDbRecord(txSlot));
    });
  defGetter(IDBIndexProto, "objectStore", function () {
    return indexSlot(this, "objectStore").store;
  });
  defGetter(IDBIndexProto, "keyPath", function () {
    var slot = indexSlot(this, "keyPath");
    var record = indexRecordOf(slot);
    var kp = record ? record.keyPath
      : slot.cached ? slot.cached.keyPath : null;
    return Array.isArray(kp) ? kp.slice() : kp;
  });
  defGetter(IDBIndexProto, "unique", function () {
    var slot = indexSlot(this, "unique");
    var record = indexRecordOf(slot);
    return record ? !!record.unique
      : !!(slot.cached && slot.cached.unique);
  });
  defGetter(IDBIndexProto, "multiEntry", function () {
    var slot = indexSlot(this, "multiEntry");
    var record = indexRecordOf(slot);
    return record ? !!record.multiEntry
      : !!(slot.cached && slot.cached.multiEntry);
  });
  function indexReadCheck(slot) {
    checkIndexUsable(slot);
    checkActive(anySlot(anySlot(slot.store).tx));
  }
  defMethod(IDBIndexProto, "get", function (query) {
    var slot = indexSlot(this, "get");
    requireArgs(arguments, 1, "IDBIndex.get");
    indexReadCheck(slot);
    var range = queryRange(query, true);
    return queueRequest(anySlot(slot.store).tx, this, function () {
      var hits = indexEntriesFor(slot, range);
      return hits.length ? decodeValue(hits[0].record[1])
        : undefined;
    });
  }, 1);
  defMethod(IDBIndexProto, "getKey", function (query) {
    var slot = indexSlot(this, "getKey");
    requireArgs(arguments, 1, "IDBIndex.getKey");
    indexReadCheck(slot);
    var range = queryRange(query, true);
    return queueRequest(anySlot(slot.store).tx, this, function () {
      var hits = indexEntriesFor(slot, range);
      return hits.length ? decodeKey(hits[0].pkey) : undefined;
    });
  }, 1);
  function indexGetAllMethod(kind) {
    return function (queryOrOptions, count) {
      var slot = indexSlot(this,
        kind === "record" ? "getAllRecords"
          : kind === "key" ? "getAllKeys" : "getAll");
      indexReadCheck(slot);
      var args = getAllArgs(queryOrOptions, count,
        kind === "record");
      return queueRequest(anySlot(slot.store).tx, this,
        function () {
          var entries = orderEntries(
            indexEntriesFor(slot, args.range),
            args.direction, args.count);
          return entries.map(function (entry) {
            if (kind === "value") {
              return decodeValue(entry.record[1]);
            }
            if (kind === "key") return decodeKey(entry.pkey);
            return makeRecord(entry);
          });
        });
    };
  }
  defMethod(IDBIndexProto, "getAll",
    indexGetAllMethod("value"), 0);
  defMethod(IDBIndexProto, "getAllKeys",
    indexGetAllMethod("key"), 0);
  defMethod(IDBIndexProto, "getAllRecords",
    indexGetAllMethod("record"), 0);
  defMethod(IDBIndexProto, "count", function (query) {
    var slot = indexSlot(this, "count");
    indexReadCheck(slot);
    var range = queryRange(query, false);
    return queueRequest(anySlot(slot.store).tx, this, function () {
      return indexEntriesFor(slot, range).length;
    });
  }, 0);
  defMethod(IDBIndexProto, "openCursor",
    function (query, direction) {
      var slot = indexSlot(this, "openCursor");
      return openCursor(slot.store, this, query, direction, true);
    }, 0);
  defMethod(IDBIndexProto, "openKeyCursor",
    function (query, direction) {
      var slot = indexSlot(this, "openKeyCursor");
      return openCursor(slot.store, this, query, direction, false);
    }, 0);

  // ----------------------------------------------------------- cursors
  var IDBCursorProto = {};
  var IDBCursorCtor = illegalCtor("IDBCursor", IDBCursorProto);
  var IDBCursorWithValueProto = Object.create(IDBCursorProto);
  var IDBCursorWithValueCtor = illegalCtor(
    "IDBCursorWithValue", IDBCursorWithValueProto);
  try {
    Object.setPrototypeOf(IDBCursorWithValueCtor, IDBCursorCtor);
  } catch (e) {}
  function cursorSlot(obj, member) {
    var slot = anySlot(obj);
    if (!slot || (slot.kind !== "IDBCursor" &&
        slot.kind !== "IDBCursorWithValue")) {
      throw new TypeError("IDBCursor." + member +
        " called on incompatible receiver");
    }
    return slot;
  }
  defGetter(IDBCursorProto, "source", function () {
    return cursorSlot(this, "source").source;
  });
  defGetter(IDBCursorProto, "direction", function () {
    return cursorSlot(this, "direction").direction;
  });
  defGetter(IDBCursorProto, "key", function () {
    var slot = cursorSlot(this, "key");
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is advancing or has finished");
    }
    return slot.keyValue;
  });
  defGetter(IDBCursorProto, "primaryKey", function () {
    var slot = cursorSlot(this, "primaryKey");
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is advancing or has finished");
    }
    return slot.primaryKeyValue;
  });
  defGetter(IDBCursorProto, "request", function () {
    return cursorSlot(this, "request").req;
  });
  defGetter(IDBCursorWithValueProto, "value", function () {
    var slot = slotOf(this, "IDBCursorWithValue", "value");
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is advancing or has finished");
    }
    return slot.value;
  });
  function openCursor(store, index, query, direction, withValue) {
    var storeSlotObj = anySlot(store);
    if (index) {
      checkIndexUsable(anySlot(index));
    } else {
      checkStoreUsable(storeSlotObj);
    }
    checkActive(anySlot(storeSlotObj.tx));
    var range = queryRange(query, false);
    var directionText = direction === undefined
      ? "next"
      : enumValue(direction, DIRECTIONS, "cursor direction");
    var source = index || store;
    var cursor = makeObj(
      withValue ? IDBCursorWithValueProto : IDBCursorProto,
      withValue ? "IDBCursorWithValue" : "IDBCursor",
      { store: store, index: index, source: source,
        direction: directionText, range: range,
        withValue: withValue, gotValue: false,
        position: null, // { key, pkey } encoded, last yielded
        keyValue: undefined, primaryKeyValue: undefined,
        value: undefined, req: null });
    return queueRequest(storeSlotObj.tx, source, function () {
      return {
        __cursorStep: function (req) {
          var slot = anySlot(cursor);
          slot.req = req;
          stepCursor(cursor, { advance: 1 });
        }
      };
    });
  }
  // Live position-based iteration: entries are recomputed
  // at each step, so records inserted ahead of the
  // cursor are seen and deleted records are skipped.
  // `move` is { advance: n } | { key: enc } |
  // { key: enc, pkey: enc }.
  function stepCursor(cursor, move) {
    var slot = anySlot(cursor);
    var tx = anySlot(slot.store).tx;
    var txSlot = anySlot(tx);
    var forward = slot.direction === "next" ||
      slot.direction === "nextunique";
    var unique = slot.direction === "nextunique" ||
      slot.direction === "prevunique";
    var entry = null;
    var remaining = move.advance || 1;
    while (remaining > 0) {
      var entries;
      try {
        entries = slot.index
          ? indexEntriesFor(anySlot(slot.index), slot.range)
          : storeEntries(
              requireStoreRecord(anySlot(slot.store)), slot.range);
      } catch (e) {
        failCursorRequest(cursor, e);
        return;
      }
      if (!forward) entries.reverse();
      entry = null;
      for (var i = 0; i < entries.length; i++) {
        var candidate = entries[i];
        if (slot.position) {
          var kc = compareEncKeys(candidate.key,
            slot.position.key);
          var pc = compareEncKeys(candidate.pkey,
            slot.position.pkey);
          if (unique) {
            // Skip every record sharing the yielded key.
            if (forward ? kc <= 0 : kc >= 0) continue;
          } else if (kc === 0) {
            if (forward ? pc <= 0 : pc >= 0) continue;
          } else if (forward ? kc < 0 : kc > 0) {
            continue;
          }
        }
        if (move.key) {
          var mk = compareEncKeys(candidate.key, move.key);
          if (forward ? mk < 0 : mk > 0) continue;
          if (move.pkey && mk === 0) {
            var mp = compareEncKeys(candidate.pkey, move.pkey);
            if (forward ? mp < 0 : mp > 0) continue;
          }
        }
        entry = candidate;
        break;
      }
      if (!entry) break;
      slot.position = { key: entry.key, pkey: entry.pkey };
      remaining--;
      move = { advance: remaining };
    }
    var req = slot.req;
    var reqSlot = anySlot(req);
    if (!entry) {
      slot.gotValue = false;
      slot.keyValue = undefined;
      slot.primaryKeyValue = undefined;
      slot.value = undefined;
      reqSlot.result = null;
      reqSlot.error = null;
      reqSlot.done = true;
      reqSlot.resultAvailable = true;
      removePending(txSlot, req);
      txSlot.dispatching = true;
      if (txSlot.state === "inactive") txSlot.state = "active";
      var endOutcome = fireAt(req, "success", false, false);
      txSlot.dispatching = false;
      activity(txSlot);
      if (endOutcome.threw && !txSlot.finished &&
          txSlot.state !== "committing") {
        abortTransaction(tx,
          domErr("AbortError", "transaction aborted"));
        return;
      }
      requestDone(tx);
      return;
    }
    slot.keyValue = decodeKey(entry.key);
    slot.primaryKeyValue = decodeKey(entry.pkey);
    if (slot.withValue) {
      slot.value = decodeValue(entry.record[1]);
    }
    slot.gotValue = true;
    reqSlot.result = cursor;
    reqSlot.error = null;
    reqSlot.done = true;
    reqSlot.resultAvailable = true;
    removePending(txSlot, req);
    txSlot.dispatching = true;
    if (txSlot.state === "inactive") txSlot.state = "active";
    var outcome = fireAt(req, "success", false, false);
    txSlot.dispatching = false;
    activity(txSlot);
    if (outcome.threw && !txSlot.finished &&
        txSlot.state !== "committing") {
      abortTransaction(tx,
        domErr("AbortError", "transaction aborted"));
      return;
    }
    requestDone(tx);
  }
  function failCursorRequest(cursor, error) {
    var slot = anySlot(cursor);
    slot.gotValue = false;
    failRequest(slot.req, error);
  }
  function cursorAdvanceCheck(slot, member) {
    var txSlot = anySlot(anySlot(slot.store).tx);
    checkActive(txSlot);
    if (slot.index) {
      checkIndexUsable(anySlot(slot.index));
    } else {
      checkStoreUsable(anySlot(slot.store));
    }
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is advancing or has finished");
    }
    return txSlot;
  }
  function queueCursorStep(cursor, move) {
    var slot = anySlot(cursor);
    var tx = anySlot(slot.store).tx;
    var txSlot = anySlot(tx);
    slot.gotValue = false;
    var reqSlot = anySlot(slot.req);
    reqSlot.done = false;
    reqSlot.resultAvailable = false;
    txSlot.pending++;
    txSlot.pendingRequests.push(slot.req);
    activity(txSlot);
    queueMicrotask(function () {
      if (txSlot.finished) return;
      stepCursor(cursor, move);
    });
  }
  defMethod(IDBCursorProto, "continue", function (key) {
    var slot = cursorSlot(this, "continue");
    var txSlot = cursorAdvanceCheck(slot, "continue");
    var move = { advance: 1 };
    if (arguments.length >= 1 && key !== undefined) {
      var enc = encodeKey(key);
      if (enc === null) {
        throwErr("DataError", "key is not a valid key");
      }
      var forward = slot.direction === "next" ||
        slot.direction === "nextunique";
      var c = compareEncKeys(enc, slot.position.key);
      if (forward ? c <= 0 : c >= 0) {
        throwErr("DataError",
          "continue key does not advance the cursor");
      }
      move = { key: enc };
    }
    queueCursorStep(this, move);
    return undefined;
  }, 0);
  defMethod(IDBCursorProto, "advance", function (count) {
    var slot = cursorSlot(this, "advance");
    requireArgs(arguments, 1, "IDBCursor.advance");
    var n = enforceRange(count, 4294967295,
      "IDBCursor.advance count");
    if (n === 0) {
      typeErr("IDBCursor.advance: count must not be 0");
    }
    cursorAdvanceCheck(slot, "advance");
    queueCursorStep(this, { advance: n });
    return undefined;
  }, 1);
  defMethod(IDBCursorProto, "continuePrimaryKey",
    function (key, primaryKey) {
      var slot = cursorSlot(this, "continuePrimaryKey");
      requireArgs(arguments, 2, "IDBCursor.continuePrimaryKey");
      var txSlot = anySlot(anySlot(slot.store).tx);
      checkActive(txSlot);
      if (slot.index) {
        checkIndexUsable(anySlot(slot.index));
      } else {
        checkStoreUsable(anySlot(slot.store));
      }
      if (!slot.index) {
        throwErr("InvalidAccessError",
          "continuePrimaryKey requires an index cursor");
      }
      if (slot.direction !== "next" && slot.direction !== "prev") {
        throwErr("InvalidAccessError",
          "continuePrimaryKey requires a next/prev cursor");
      }
      if (!slot.gotValue) {
        throwErr("InvalidStateError",
          "cursor is advancing or has finished");
      }
      var encKey = encodeKey(key);
      if (encKey === null) {
        throwErr("DataError", "key is not a valid key");
      }
      var encPkey = encodeKey(primaryKey);
      if (encPkey === null) {
        throwErr("DataError", "primaryKey is not a valid key");
      }
      var forward = slot.direction === "next";
      var kc = compareEncKeys(encKey, slot.position.key);
      if (forward ? kc < 0 : kc > 0) {
        throwErr("DataError",
          "continuePrimaryKey key does not advance the cursor");
      }
      if (kc === 0) {
        var pc = compareEncKeys(encPkey, slot.position.pkey);
        if (forward ? pc <= 0 : pc >= 0) {
          throwErr("DataError",
            "continuePrimaryKey primaryKey does not advance the cursor");
        }
      }
      queueCursorStep(this, { key: encKey, pkey: encPkey });
      return undefined;
    }, 2);
  defMethod(IDBCursorProto, "update", function (value) {
    var slot = cursorSlot(this, "update");
    requireArgs(arguments, 1, "IDBCursor.update");
    var txSlot = anySlot(anySlot(slot.store).tx);
    checkActive(txSlot);
    if (txSlot.mode === "readonly") {
      throwErr("ReadOnlyError", "transaction is readonly");
    }
    if (slot.index) {
      checkIndexUsable(anySlot(slot.index));
    } else {
      checkStoreUsable(anySlot(slot.store));
    }
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is not positioned on a record");
    }
    if (!slot.withValue) {
      throwErr("InvalidStateError",
        "key cursor cannot update records");
    }
    var cloned = cloneValue(value);
    var storeSlotObj = anySlot(slot.store);
    var pkey = slot.position.pkey;
    return queueRequest(storeSlotObj.tx, this, function () {
      var record = requireStoreRecord(storeSlotObj);
      var pos = recordAt(record, pkey);
      if (pos < 0) {
        throwErr("InvalidStateError",
          "record has been deleted");
      }
      if (record.keyPath !== null) {
        var extracted = extractKeyPath(cloned, record.keyPath);
        var enc = extracted.found
          ? encodeKey(extracted.value) : null;
        if (enc === null || compareEncKeys(enc, pkey) !== 0) {
          throwErr("DataError",
            "value key does not match the cursor key");
        }
      }
      if (uniqueViolation(record, pkey, cloned)) {
        throwErr("ConstraintError",
          "unique index constraint violated");
      }
      record.records[pos] = [pkey, encodeValue(cloned)];
      return decodeKey(pkey);
    });
  }, 1);
  defMethod(IDBCursorProto, "delete", function () {
    var slot = cursorSlot(this, "delete");
    var txSlot = anySlot(anySlot(slot.store).tx);
    checkActive(txSlot);
    if (txSlot.mode === "readonly") {
      throwErr("ReadOnlyError", "transaction is readonly");
    }
    if (slot.index) {
      checkIndexUsable(anySlot(slot.index));
    } else {
      checkStoreUsable(anySlot(slot.store));
    }
    if (!slot.gotValue) {
      throwErr("InvalidStateError",
        "cursor is not positioned on a record");
    }
    if (!slot.withValue) {
      throwErr("InvalidStateError",
        "key cursor cannot delete records");
    }
    var storeSlotObj = anySlot(slot.store);
    var pkey = slot.position.pkey;
    return queueRequest(storeSlotObj.tx, this, function () {
      var record = requireStoreRecord(storeSlotObj);
      var pos = recordAt(record, pkey);
      if (pos >= 0) record.records.splice(pos, 1);
      return undefined;
    });
  }, 0);

  // ------------------------------------------- IDBVersionChangeEvent
  var EventProto = typeof G.Event === "function"
    ? G.Event.prototype : Object.prototype;
  var IDBVersionChangeEventProto = Object.create(EventProto);
  var versionChangeSlots = new WeakMap();
  function IDBVersionChangeEventCtor(type, init) {
    if (!this || typeof this !== "object" ||
        !(this instanceof IDBVersionChangeEventCtor)) {
      throw new TypeError(
        "Failed to construct 'IDBVersionChangeEvent': " +
        "Please use the 'new' operator, this DOM object " +
        "constructor cannot be called as a function.");
    }
    requireArgs(arguments, 1, "IDBVersionChangeEvent");
    var dict = dictArg(init, "IDBVersionChangeEventInit");
    var oldVersion = dict.oldVersion === undefined
      ? 0
      : enforceRangeULL(dict.oldVersion,
          "IDBVersionChangeEventInit.oldVersion");
    var newVersion = dict.newVersion === undefined ||
        dict.newVersion === null
      ? null
      : enforceRangeULL(dict.newVersion,
          "IDBVersionChangeEventInit.newVersion");
    // Initialise the Event base in place (tok-js derived
    // constructors ignore a base ctor's return override,
    // so family ctors initialise `this`).
    var base = new G.Event(domString(type), {
      bubbles: !!dict.bubbles, cancelable: !!dict.cancelable,
      composed: !!dict.composed
    });
    Object.keys(base).forEach(function (key) {
      try { this[key] = base[key]; } catch (e) {}
    }.bind(this));
    // Event fields are usually prototype getters over
    // internal slots; shadow the ones this instance
    // must answer for.
    setEventField(this, "type", domString(type));
    setEventField(this, "bubbles", !!dict.bubbles);
    setEventField(this, "cancelable", !!dict.cancelable);
    setEventField(this, "composed", !!dict.composed);
    setEventField(this, "defaultPrevented", false);
    setEventField(this, "isTrusted", false);
    setEventField(this, "target", null);
    setEventField(this, "currentTarget", null);
    setEventField(this, "eventPhase", 0);
    var self = this;
    setEventField(this, "preventDefault", function () {
      if (self.cancelable) {
        setEventField(self, "defaultPrevented", true);
      }
    });
    versionChangeSlots.set(this, {
      oldVersion: oldVersion, newVersion: newVersion
    });
    return this;
  }
  finishCtor(IDBVersionChangeEventCtor,
    "IDBVersionChangeEvent", 1, IDBVersionChangeEventProto);
  try {
    Object.setPrototypeOf(IDBVersionChangeEventCtor, G.Event);
  } catch (e) {}
  function versionChangeSlot(obj, member) {
    var slot = (obj && typeof obj === "object")
      ? versionChangeSlots.get(obj) : undefined;
    if (!slot) {
      throw new TypeError("IDBVersionChangeEvent." + member +
        " called on incompatible receiver");
    }
    return slot;
  }
  defGetter(IDBVersionChangeEventProto, "oldVersion",
    function () {
      return versionChangeSlot(this, "oldVersion").oldVersion;
    });
  defGetter(IDBVersionChangeEventProto, "newVersion",
    function () {
      return versionChangeSlot(this, "newVersion").newVersion;
    });
  function fireVersionChange(target, type, oldVersion, newVersion) {
    var event = new IDBVersionChangeEventCtor(type, {
      oldVersion: oldVersion, newVersion: newVersion
    });
    setEventField(event, "isTrusted", true);
    return dispatchAt(target, event);
  }

  // ------------------------------------------------------------ factory
  var IDBFactoryProto = {};
  var IDBFactoryCtor = illegalCtor("IDBFactory", IDBFactoryProto);
  function requireOrigin() {
    var origin = host.origin();
    if (!origin) {
      throwErr("SecurityError",
        "IndexedDB is unavailable for an opaque origin");
    }
    return origin;
  }
  defMethod(IDBFactoryProto, "open", function (name, version) {
    slotOf(this, "IDBFactory", "open");
    requireArgs(arguments, 1, "IDBFactory.open");
    var dbName = domString(name);
    var wantVersion;
    if (version !== undefined) {
      wantVersion = enforceRangeULL(version,
        "IDBFactory.open version");
      if (wantVersion === 0) {
        typeErr("IDBFactory.open: version must not be 0");
      }
    }
    requireOrigin();
    var req = makeRequest(null, null, true);
    var reqSlot = anySlot(req);
    var notified = [];
    var blockedFired = false;
    enqueueFactoryOp(dbName, function (finish) {
      var attempt = function () {
        // Peek without the lock to decide whether an
        // upgrade is needed (and thus whether other
        // connections block).
        var state = parseState(host.load());
        var existing = findDb(state, dbName);
        var target = wantVersion === undefined
          ? (existing ? existing.version : 1) : wantVersion;
        if (existing && target < existing.version) {
          failRequest(req, domErr("VersionError",
            "requested version is lower than the existing version"));
          finish();
          return;
        }
        var needsUpgrade = !existing || target > existing.version;
        if (needsUpgrade) {
          var others = otherConnections(dbName, null);
          others.forEach(function (db) {
            if (notified.indexOf(db) >= 0) return;
            if (anySlot(db).closePending) return;
            notified.push(db);
            fireVersionChange(db, "versionchange",
              existing ? existing.version : 0, target);
          });
          if (otherConnections(dbName, null).length > 0) {
            if (!blockedFired) {
              blockedFired = true;
              fireVersionChange(req, "blocked",
                existing ? existing.version : 0, target);
            }
            // The blocked handler may have closed the
            // last other connection synchronously.
            if (otherConnections(dbName, null).length > 0) {
              waiters.push(attempt);
              return;
            }
          }
        }
        beginWhenFree(function (begun) {
          var lockedState = parseState(begun.state);
          var locked = findDb(lockedState, dbName);
          // Re-decide under the lock: another realm may
          // have created/upgraded/deleted since the peek.
          if (locked && wantVersion !== undefined &&
              wantVersion < locked.version) {
            host.abort(begun.token);
            failRequest(req, domErr("VersionError",
              "requested version is lower than the existing version"));
            finish();
            return;
          }
          var finalVersion = wantVersion === undefined
            ? (locked ? locked.version : 1) : wantVersion;
          if (locked && finalVersion === locked.version) {
            host.abort(begun.token);
            var db = makeDatabase(dbName, locked.version,
              sortedNames(locked.stores));
            refreshSchema(anySlot(db), locked);
            connections.push(db);
            succeedRequest(req, db);
            finish();
            return;
          }
          var oldVersion = locked ? locked.version : 0;
          var snapshot = locked
            ? JSON.parse(JSON.stringify(locked)) : null;
          if (!locked) {
            locked = { name: dbName, version: finalVersion,
              stores: [] };
            lockedState.databases.push(locked);
          } else {
            locked.version = finalVersion;
          }
          var conn = makeDatabase(dbName, finalVersion,
            sortedNames(locked.stores));
          var connSlot = anySlot(conn);
          refreshSchema(connSlot, locked);
          var tx = makeTransaction(conn,
            sortedNames(locked.stores), "versionchange",
            "default");
          var txSlot = anySlot(tx);
          txSlot.token = begun.token;
          txSlot.stateJson = begun.state;
          txSlot.data = lockedState;
          txSlot.approxSize = begun.state ? begun.state.length : 0;
          txSlot.started = true;
          connSlot.upgradeTx = tx;
          connSlot.activeTx = tx;
          reqSlot.result = conn;
          reqSlot.resultAvailable = true;
          reqSlot.tx = tx;
          reqSlot.parent = tx;
          txSlot.onFinish = function (error) {
            connSlot.upgradeTx = null;
            reqSlot.tx = null;
            reqSlot.parent = null;
            if (error) {
              // Restore the connection's pre-upgrade view.
              connSlot.version = oldVersion;
              if (snapshot) {
                refreshSchema(connSlot, snapshot);
              } else {
                connSlot.storeNames = [];
                connSlot.schema = {};
              }
              failRequest(req, domErr("AbortError",
                "database upgrade aborted"));
            } else {
              connections.push(conn);
              succeedRequest(req, conn);
            }
            finish();
          };
          txSlot.dispatching = true;
          var outcome = fireVersionChange(req, "upgradeneeded",
            oldVersion, finalVersion);
          txSlot.dispatching = false;
          activity(txSlot);
          scheduleDeactivate(tx);
          if (outcome.threw && !txSlot.finished) {
            abortTransaction(tx,
              domErr("AbortError", "transaction aborted"));
            return;
          }
          runQueued(tx);
          maybeCommit(tx);
        });
      };
      attempt();
    });
    return req;
  }, 1);
  defMethod(IDBFactoryProto, "deleteDatabase", function (name) {
    slotOf(this, "IDBFactory", "deleteDatabase");
    requireArgs(arguments, 1, "IDBFactory.deleteDatabase");
    var dbName = domString(name);
    requireOrigin();
    var req = makeRequest(null, null, true);
    var notified = [];
    var blockedFired = false;
    enqueueFactoryOp(dbName, function (finish) {
      var attempt = function () {
        var others = otherConnections(dbName, null);
        others.forEach(function (db) {
          if (notified.indexOf(db) >= 0) return;
          if (anySlot(db).closePending) return;
          notified.push(db);
          fireVersionChange(db, "versionchange",
            anySlot(db).version, null);
        });
        if (otherConnections(dbName, null).length > 0) {
          if (!blockedFired) {
            blockedFired = true;
            var state = parseState(host.load());
            var existing = findDb(state, dbName);
            fireVersionChange(req, "blocked",
              existing ? existing.version : 0, null);
          }
          if (otherConnections(dbName, null).length > 0) {
            waiters.push(attempt);
            return;
          }
        }
        beginWhenFree(function (begun) {
          var state = parseState(begun.state);
          var existing = findDb(state, dbName);
          var oldVersion = existing ? existing.version : 0;
          state.databases = state.databases.filter(function (d) {
            return d.name !== dbName;
          });
          var errorName = host.commit(begun.token,
            state.databases.length ? JSON.stringify(state) : null);
          if (errorName) {
            failRequest(req, domErr(errorName,
              "deleteDatabase failed: " + errorName));
            finish();
            return;
          }
          var reqSlot = anySlot(req);
          reqSlot.result = undefined;
          reqSlot.error = null;
          reqSlot.done = true;
          reqSlot.resultAvailable = true;
          fireVersionChange(req, "success", oldVersion, null);
          finish();
        });
      };
      attempt();
    });
    return req;
  }, 1);
  defMethod(IDBFactoryProto, "databases", function () {
    slotOf(this, "IDBFactory", "databases");
    if (!host.origin()) {
      return Promise.reject(domErr("SecurityError",
        "IndexedDB is unavailable for an opaque origin"));
    }
    var state = parseState(host.load());
    var list = state.databases
      .filter(function (d) { return d.version > 0; })
      .map(function (d) {
        return { name: d.name, version: d.version };
      })
      .sort(function (a, b) {
        return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
      });
    return Promise.resolve(list);
  }, 0);
  defMethod(IDBFactoryProto, "cmp", function (first, second) {
    slotOf(this, "IDBFactory", "cmp");
    requireArgs(arguments, 2, "IDBFactory.cmp");
    var a = encodeKey(first);
    var b = encodeKey(second);
    if (a === null || b === null) {
      throwErr("DataError", "cmp arguments must be valid keys");
    }
    return compareEncKeys(a, b);
  }, 2);

  var factory = makeObj(IDBFactoryProto, "IDBFactory", {});
  // indexedDB is a [SameObject] readonly attribute on
  // WindowOrWorkerGlobalScope. It is installed as an
  // enumerable, non-writable data property rather than
  // an accessor because tok-js reports typeof on a
  // global accessor as "function" without invoking it;
  // the observable difference is the descriptor shape.
  Object.defineProperty(G, "indexedDB", {
    value: factory, writable: false,
    enumerable: true, configurable: true
  });
  defGlobal("IDBFactory", IDBFactoryCtor);
  defGlobal("IDBDatabase", IDBDatabaseCtor);
  defGlobal("IDBTransaction", IDBTransactionCtor);
  defGlobal("IDBObjectStore", IDBObjectStoreCtor);
  defGlobal("IDBIndex", IDBIndexCtor);
  defGlobal("IDBRequest", IDBRequestCtor);
  defGlobal("IDBOpenDBRequest", IDBOpenDBRequestCtor);
  defGlobal("IDBCursor", IDBCursorCtor);
  defGlobal("IDBCursorWithValue", IDBCursorWithValueCtor);
  defGlobal("IDBKeyRange", IDBKeyRangeCtor);
  defGlobal("IDBRecord", IDBRecordCtor);
  defGlobal("IDBVersionChangeEvent", IDBVersionChangeEventCtor);
  defGlobal("DOMStringList", DOMStringListCtor);
  // Realm-reuse reset for the tok differential harness:
  // force-close every connection and drop blocked
  // waiters so the next script starts clean.
  Object.defineProperty(G, "__plutoResetIndexedDB", {
    value: function () {
      connections.slice().forEach(function (db) {
        var slot = anySlot(db);
        slot.closePending = true;
        slot.closed = true;
      });
      connections = [];
      waiters = [];
      factoryOps = {};
    },
    writable: true, configurable: true
  });
})();

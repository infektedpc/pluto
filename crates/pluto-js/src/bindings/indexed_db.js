// IndexedDB first slice (record 169): the JS surface.
//
// The data model, transaction scheduling, request/cursor
// semantics, key ordering, and structured-clone encoding live
// here; persistence is the Rust host's job. The host
// (registry `idbHost`, installed by `indexed_db.rs`) offers
// exactly four operations, keyed by the realm's origin —
// derived Rust-side, never from JS:
//
//   host.origin()            -> serialized origin or null
//   host.load()              -> origin state JSON or null
//   host.begin()             -> { token, state } under an
//                               exclusive per-origin lock
//   host.commit(token, json) -> "" or an error name; writes
//                               and releases the lock
//   host.abort(token)        -> releases the lock, no write
//
// Every transaction (and every open/delete) runs between
// begin and commit/abort against a fresh copy of the origin
// state, so two tabs — or two renderer processes — can never
// overwrite each other's writes with a stale snapshot (the
// record-167/168 discipline, applied at transaction grain).
// Transactions on one database serialize within a realm; the
// host lock serializes across realms/processes. A readonly
// transaction holds the same exclusive lock (first slice:
// simpler, and transactions are short).
//
// State JSON shape (per origin):
//   { databases: [ { name, version, stores: [
//       { name, keyPath, autoIncrement, gen,
//         indexes: [ { name, keyPath, unique, multiEntry } ],
//         records: [ [encodedKey, encodedValue], ... ] } ] } ] }
// Records are kept sorted by encoded key. Encoded values are
// tagged structured-clone data (see encodeValue); encoded
// keys are tagged per the IDB key types (see encodeKey).
(function () {
  'use strict';
  var host = globalThis[Symbol.for('pluto.registry')].idbHost;
  var QUOTA_BYTES = 64 * 1024 * 1024;

  function domErr(name, msg) {
    try {
      return new DOMException(msg, name);
    } catch (e) {
      var err = new Error(msg);
      err.name = name;
      return err;
    }
  }
  function throwErr(name, msg) {
    throw domErr(name, msg);
  }

  // ---------------------------------------------------------- events
  function Emitter() {
    this._listeners = {};
  }
  Emitter.prototype.addEventListener = function (type, fn) {
    if (typeof fn !== 'function') return;
    var list = this._listeners[type] || (this._listeners[type] = []);
    if (list.indexOf(fn) < 0) list.push(fn);
  };
  Emitter.prototype.removeEventListener = function (type, fn) {
    var list = this._listeners[type];
    if (!list) return;
    var i = list.indexOf(fn);
    if (i >= 0) list.splice(i, 1);
  };
  Emitter.prototype.dispatchEvent = function (event) {
    if (!event || typeof event.type !== 'string') {
      throw new TypeError('dispatchEvent: event has no type');
    }
    return this._fire(event.type, event);
  };
  // Fire `type` on this target. `extra` fields are copied onto
  // the event object. Returns false when a handler called
  // preventDefault (the IDB error-bubbling signal).
  Emitter.prototype._fire = function (type, extra) {
    var event = extra && typeof extra === 'object' ? extra : {};
    event.type = type;
    event.target = this;
    event.currentTarget = this;
    event.eventPhase = 2;
    event.bubbles = type === 'error' || type === 'abort';
    event.cancelable = true;
    event.defaultPrevented = false;
    event.preventDefault = function () {
      event.defaultPrevented = true;
    };
    event.stopPropagation = function () {
      event._stop = true;
    };
    event.stopImmediatePropagation = function () {
      event._stop = true;
      event._stopImmediate = true;
    };
    var handler = this['on' + type];
    if (typeof handler === 'function') {
      try {
        handler.call(this, event);
      } catch (e) {
        reportError(e);
      }
    }
    var list = (this._listeners[type] || []).slice();
    for (var i = 0; i < list.length; i++) {
      if (event._stopImmediate) break;
      try {
        list[i].call(this, event);
      } catch (e) {
        reportError(e);
      }
    }
    event.currentTarget = null;
    return !event.defaultPrevented;
  };
  function reportError(e) {
    // A throwing handler is reported, never fatal (and never
    // aborts the transaction by itself).
    try {
      console.error('IndexedDB handler error: ' + (e && e.message ? e.message : e));
    } catch (ignored) {}
  }
  function defineHandlers(proto, types) {
    types.forEach(function (type) {
      Object.defineProperty(proto, 'on' + type, {
        configurable: true,
        enumerable: true,
        get: function () {
          return this['_on' + type] || null;
        },
        set: function (fn) {
          this['_on' + type] = typeof fn === 'function' ? fn : null;
        },
      });
    });
  }

  // ------------------------------------------------- structured clone
  var B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  function bytesToB64(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i];
      var b = i + 1 < bytes.length ? bytes[i + 1] : 0;
      var c = i + 2 < bytes.length ? bytes[i + 2] : 0;
      out += B64[a >> 2];
      out += B64[((a & 3) << 4) | (b >> 4)];
      out += i + 1 < bytes.length ? B64[((b & 15) << 2) | (c >> 6)] : '=';
      out += i + 2 < bytes.length ? B64[c & 63] : '=';
    }
    return out;
  }
  function b64ToBytes(text) {
    var clean = text.replace(/=+$/, '');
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
    'Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array',
    'Uint16Array', 'Int32Array', 'Uint32Array', 'Float16Array',
    'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array',
  ];
  function tagOf(value) {
    return Object.prototype.toString.call(value).slice(8, -1);
  }
  // Encode a value as tagged JSON-safe structured-clone data.
  // Throws DataCloneError for functions, symbols, Blob/File,
  // Promise/WeakMap/WeakSet, and cyclic graphs. Shared
  // (non-cyclic) references are duplicated, like the worker
  // clone (record 165).
  function encodeValue(value, ancestors) {
    if (value === undefined) return { t: 0 };
    if (value === null) return { t: 1 };
    var kind = typeof value;
    if (kind === 'boolean') return { t: 2, v: value };
    if (kind === 'number') {
      if (Number.isNaN(value)) return { t: 3, v: 'NaN' };
      if (value === Infinity) return { t: 3, v: 'Infinity' };
      if (value === -Infinity) return { t: 3, v: '-Infinity' };
      if (Object.is(value, -0)) return { t: 3, v: '-0' };
      return { t: 3, v: value };
    }
    if (kind === 'string') return { t: 4, v: value };
    if (kind === 'bigint') return { t: 5, v: String(value) };
    if (kind !== 'object') {
      throwErr('DataCloneError', 'value could not be cloned');
    }
    ancestors = ancestors || new Set();
    if (ancestors.has(value)) {
      throwErr('DataCloneError', 'cyclic value could not be cloned');
    }
    var tag = tagOf(value);
    if (tag === 'Date') {
      var ms = value.getTime();
      return { t: 6, v: Number.isNaN(ms) ? 'NaN' : ms };
    }
    if (tag === 'RegExp') return { t: 7, s: value.source, f: value.flags };
    if (tag === 'ArrayBuffer') {
      return { t: 12, v: bytesToB64(new Uint8Array(value)) };
    }
    if (tag === 'DataView') {
      return {
        t: 14,
        v: bytesToB64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
      };
    }
    if (TYPED_ARRAYS.indexOf(tag) >= 0) {
      return {
        t: 13,
        n: tag,
        v: bytesToB64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
      };
    }
    if (
      tag === 'Blob' || tag === 'File' || tag === 'Promise' ||
      tag === 'WeakMap' || tag === 'WeakSet' || tag === 'WeakRef'
    ) {
      throwErr('DataCloneError', tag + ' could not be cloned into IndexedDB');
    }
    ancestors.add(value);
    try {
      if (Array.isArray(value)) {
        var arr = [];
        for (var i = 0; i < value.length; i++) {
          arr.push(encodeValue(value[i], ancestors));
        }
        return { t: 8, v: arr };
      }
      if (tag === 'Map') {
        var entries = [];
        value.forEach(function (v, k) {
          entries.push([encodeValue(k, ancestors), encodeValue(v, ancestors)]);
        });
        return { t: 10, v: entries };
      }
      if (tag === 'Set') {
        var items = [];
        value.forEach(function (v) {
          items.push(encodeValue(v, ancestors));
        });
        return { t: 11, v: items };
      }
      if (tag === 'Error' || value instanceof Error) {
        return {
          t: 15,
          n: String(value.name || 'Error'),
          m: String(value.message || ''),
        };
      }
      // Plain objects (and class instances, which structured
      // clone also flattens to their own enumerable string-keyed
      // properties).
      var pairs = [];
      var keys = Object.keys(value);
      for (var j = 0; j < keys.length; j++) {
        pairs.push([keys[j], encodeValue(value[keys[j]], ancestors)]);
      }
      return { t: 9, v: pairs };
    } finally {
      ancestors.delete(value);
    }
  }
  function decodeValue(enc) {
    switch (enc.t) {
      case 0: return undefined;
      case 1: return null;
      case 2: return enc.v;
      case 3:
        if (enc.v === 'NaN') return NaN;
        if (enc.v === 'Infinity') return Infinity;
        if (enc.v === '-Infinity') return -Infinity;
        if (enc.v === '-0') return -0;
        return enc.v;
      case 4: return enc.v;
      case 5: return BigInt(enc.v);
      case 6: return new Date(enc.v === 'NaN' ? NaN : enc.v);
      case 7: return new RegExp(enc.s, enc.f);
      case 8: return enc.v.map(decodeValue);
      case 9: {
        var obj = {};
        enc.v.forEach(function (pair) {
          // defineProperty so a "__proto__" key stays data.
          Object.defineProperty(obj, pair[0], {
            value: decodeValue(pair[1]),
            enumerable: true,
            writable: true,
            configurable: true,
          });
        });
        return obj;
      }
      case 10:
        return new Map(enc.v.map(function (pair) {
          return [decodeValue(pair[0]), decodeValue(pair[1])];
        }));
      case 11:
        return new Set(enc.v.map(decodeValue));
      case 12:
        return b64ToBytes(enc.v).buffer;
      case 13: {
        var bytes = b64ToBytes(enc.v);
        var Ctor = globalThis[enc.n];
        return new Ctor(bytes.buffer, 0, bytes.byteLength / Ctor.BYTES_PER_ELEMENT);
      }
      case 14:
        return new DataView(b64ToBytes(enc.v).buffer);
      case 15: {
        var err = new Error(enc.m);
        err.name = enc.n;
        return err;
      }
      default:
        return undefined;
    }
  }
  function cloneValue(value) {
    return decodeValue(encodeValue(value));
  }

  // ------------------------------------------------------------ keys
  // Encoded key: { k: type, v: payload } with type order per
  // spec: number(0) < date(1) < string(2) < binary(3) <
  // array(4).
  function encodeKey(value) {
    if (typeof value === 'number') {
      if (Number.isNaN(value)) return null;
      return { k: 0, v: value === 0 ? 0 : value };
    }
    if (typeof value === 'string') return { k: 2, v: value };
    if (value !== null && typeof value === 'object') {
      var tag = tagOf(value);
      if (tag === 'Date') {
        var ms = value.getTime();
        if (Number.isNaN(ms)) return null;
        return { k: 1, v: ms };
      }
      if (tag === 'ArrayBuffer') {
        return { k: 3, v: bytesToB64(new Uint8Array(value)) };
      }
      if (tag === 'DataView' || TYPED_ARRAYS.indexOf(tag) >= 0) {
        return {
          k: 3,
          v: bytesToB64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
        };
      }
      if (Array.isArray(value)) {
        var parts = [];
        for (var i = 0; i < value.length; i++) {
          var part = encodeKey(value[i]);
          if (part === null) return null;
          parts.push(part);
        }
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
      // JS string comparison is UTF-16 code-unit order, which
      // is the spec's string key order.
      return a.v < b.v ? -1 : a.v > b.v ? 1 : 0;
    }
    if (a.k === 3) {
      var ab = b64ToBytes(a.v);
      var bb = b64ToBytes(b.v);
      var n = Math.min(ab.length, bb.length);
      for (var i = 0; i < n; i++) {
        if (ab[i] !== bb[i]) return ab[i] < bb[i] ? -1 : 1;
      }
      return ab.length < bb.length ? -1 : ab.length > bb.length ? 1 : 0;
    }
    var m = Math.min(a.v.length, b.v.length);
    for (var j = 0; j < m; j++) {
      var c = compareEncKeys(a.v[j], b.v[j]);
      if (c !== 0) return c;
    }
    return a.v.length < b.v.length ? -1 : a.v.length > b.v.length ? 1 : 0;
  }
  function validKeyPath(keyPath) {
    if (typeof keyPath === 'string') {
      if (keyPath === '') return true;
      return keyPath.split('.').every(function (seg) {
        return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(seg);
      });
    }
    if (Array.isArray(keyPath)) {
      return keyPath.length > 0 && keyPath.every(validKeyPath) &&
        keyPath.every(function (p) { return typeof p === 'string'; });
    }
    return false;
  }
  // Extract the value at a key path. Returns { found, value }.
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
    if (keyPath === '') return { found: true, value: value };
    var cur = value;
    var segs = keyPath.split('.');
    for (var j = 0; j < segs.length; j++) {
      if (cur === null || (typeof cur !== 'object' && typeof cur !== 'function')) {
        return { found: false };
      }
      if (!(segs[j] in cur)) return { found: false };
      cur = cur[segs[j]];
    }
    return { found: true, value: cur };
  }
  function setKeyPath(value, keyPath, key) {
    var segs = keyPath.split('.');
    var cur = value;
    for (var i = 0; i < segs.length - 1; i++) {
      if (cur[segs[i]] === null || typeof cur[segs[i]] !== 'object') {
        cur[segs[i]] = {};
      }
      cur = cur[segs[i]];
    }
    cur[segs[segs.length - 1]] = key;
  }

  // ------------------------------------------------------ key ranges
  function IDBKeyRange() {
    throw new TypeError('Illegal constructor');
  }
  function makeRange(lower, upper, lowerOpen, upperOpen) {
    var range = Object.create(IDBKeyRange.prototype);
    range._lower = lower; // encoded or null
    range._upper = upper;
    range._lowerOpen = !!lowerOpen;
    range._upperOpen = !!upperOpen;
    return range;
  }
  function rangeKeyArg(value) {
    var enc = encodeKey(value);
    if (enc === null) throwErr('DataError', 'value is not a valid key');
    return enc;
  }
  IDBKeyRange.only = function (value) {
    var enc = rangeKeyArg(value);
    return makeRange(enc, enc, false, false);
  };
  IDBKeyRange.lowerBound = function (lower, open) {
    return makeRange(rangeKeyArg(lower), null, open, false);
  };
  IDBKeyRange.upperBound = function (upper, open) {
    return makeRange(null, rangeKeyArg(upper), false, open);
  };
  IDBKeyRange.bound = function (lower, upper, lowerOpen, upperOpen) {
    var lo = rangeKeyArg(lower);
    var hi = rangeKeyArg(upper);
    var cmp = compareEncKeys(lo, hi);
    if (cmp > 0 || (cmp === 0 && (lowerOpen || upperOpen))) {
      throwErr('DataError', 'lower bound is greater than upper bound');
    }
    return makeRange(lo, hi, lowerOpen, upperOpen);
  };
  Object.defineProperties(IDBKeyRange.prototype, {
    lower: { get: function () { return this._lower ? decodeKey(this._lower) : null; } },
    upper: { get: function () { return this._upper ? decodeKey(this._upper) : null; } },
    lowerOpen: { get: function () { return this._lowerOpen; } },
    upperOpen: { get: function () { return this._upperOpen; } },
  });
  IDBKeyRange.prototype.includes = function (key) {
    var enc = rangeKeyArg(key);
    return rangeIncludes(this, enc);
  };
  function rangeIncludes(range, encKey) {
    if (range._lower) {
      var c = compareEncKeys(encKey, range._lower);
      if (c < 0 || (c === 0 && range._lowerOpen)) return false;
    }
    if (range._upper) {
      var d = compareEncKeys(encKey, range._upper);
      if (d > 0 || (d === 0 && range._upperOpen)) return false;
    }
    return true;
  }
  // A query argument: undefined/null = all, IDBKeyRange, or a
  // bare key. Returns a range or null (all). Throws DataError
  // for an invalid key.
  function queryRange(query) {
    if (query === undefined || query === null) return null;
    if (query instanceof IDBKeyRange) return query;
    var enc = encodeKey(query);
    if (enc === null) throwErr('DataError', 'query is not a valid key');
    return makeRange(enc, enc, false, false);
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
      if (state.databases[i].name === name) return state.databases[i];
    }
    return null;
  }
  function findStore(db, name) {
    for (var i = 0; i < db.stores.length; i++) {
      if (db.stores[i].name === name) return db.stores[i];
    }
    return null;
  }
  function findIndex(store, name) {
    for (var i = 0; i < store.indexes.length; i++) {
      if (store.indexes[i].name === name) return store.indexes[i];
    }
    return null;
  }
  function sortedNames(items) {
    return items.map(function (i) { return i.name; }).sort();
  }
  function stringList(names) {
    var list = names.slice();
    list.contains = function (name) { return list.indexOf(String(name)) >= 0; };
    list.item = function (i) {
      return i >= 0 && i < list.length ? list[i] : null;
    };
    return list;
  }
  function refreshSchema(db, dbRecord) {
    db._schema = {};
    dbRecord.stores.forEach(function (store) {
      db._schema[store.name] = {
        keyPath: store.keyPath,
        autoIncrement: !!store.autoIncrement,
        indexes: store.indexes.map(function (i) {
          return {
            name: i.name, keyPath: i.keyPath,
            unique: !!i.unique, multiEntry: !!i.multiEntry,
          };
        }),
      };
    });
  }
  // Binary search: first record index whose key >= encKey.
  function recordPos(store, encKey) {
    var lo = 0;
    var hi = store.records.length;
    while (lo < hi) {
      var mid = (lo + hi) >> 1;
      if (compareEncKeys(store.records[mid][0], encKey) < 0) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }
  function recordAt(store, encKey) {
    var pos = recordPos(store, encKey);
    if (pos < store.records.length &&
        compareEncKeys(store.records[pos][0], encKey) === 0) {
      return pos;
    }
    return -1;
  }
  // Index entries for a store: [{ ikey, pkey, record }] sorted
  // by (index key, primary key). Derived from the records on
  // every use — first slice, no separate index storage.
  function indexEntries(store, index) {
    var entries = [];
    store.records.forEach(function (record) {
      var value = decodeValue(record[1]);
      var extracted = extractKeyPath(value, index.keyPath);
      if (!extracted.found) return;
      var keys = [];
      if (index.multiEntry && Array.isArray(extracted.value)) {
        extracted.value.forEach(function (item) {
          var enc = encodeKey(item);
          if (enc !== null) keys.push(enc);
        });
      } else {
        var enc = encodeKey(extracted.value);
        if (enc !== null) keys.push(enc);
      }
      keys.forEach(function (ikey) {
        entries.push({ ikey: ikey, pkey: record[0], record: record });
      });
    });
    entries.sort(function (a, b) {
      var c = compareEncKeys(a.ikey, b.ikey);
      return c !== 0 ? c : compareEncKeys(a.pkey, b.pkey);
    });
    return entries;
  }
  // Would writing `value` at `encKey` violate a unique index?
  function uniqueViolation(store, encKey, value) {
    for (var i = 0; i < store.indexes.length; i++) {
      var index = store.indexes[i];
      if (!index.unique) continue;
      var extracted = extractKeyPath(value, index.keyPath);
      if (!extracted.found) continue;
      var mine = [];
      if (index.multiEntry && Array.isArray(extracted.value)) {
        extracted.value.forEach(function (item) {
          var enc = encodeKey(item);
          if (enc !== null) mine.push(enc);
        });
      } else {
        var enc = encodeKey(extracted.value);
        if (enc !== null) mine.push(enc);
      }
      if (mine.length === 0) continue;
      var entries = indexEntries(store, index);
      for (var j = 0; j < entries.length; j++) {
        if (compareEncKeys(entries[j].pkey, encKey) === 0) continue;
        for (var k = 0; k < mine.length; k++) {
          if (compareEncKeys(entries[j].ikey, mine[k]) === 0) return true;
        }
      }
    }
    return false;
  }

  // --------------------------------------------------------- requests
  function IDBRequest() {
    throw new TypeError('Illegal constructor');
  }
  IDBRequest.prototype = Object.create(Emitter.prototype);
  IDBRequest.prototype.constructor = IDBRequest;
  defineHandlers(IDBRequest.prototype, ['success', 'error']);
  function IDBOpenDBRequest() {
    throw new TypeError('Illegal constructor');
  }
  IDBOpenDBRequest.prototype = Object.create(IDBRequest.prototype);
  IDBOpenDBRequest.prototype.constructor = IDBOpenDBRequest;
  defineHandlers(IDBOpenDBRequest.prototype, ['upgradeneeded', 'blocked']);
  function makeRequest(source, tx, openRequest) {
    var req = Object.create(
      openRequest ? IDBOpenDBRequest.prototype : IDBRequest.prototype
    );
    Emitter.call(req);
    req.result = undefined;
    req.error = null;
    req.source = source || null;
    req.transaction = tx || null;
    req.readyState = 'pending';
    return req;
  }
  function succeedRequest(req, result) {
    req.result = result;
    req.readyState = 'done';
    var tx = req.transaction;
    if (tx) tx._dispatching = true;
    try {
      req._fire('success');
    } finally {
      if (tx) {
        tx._dispatching = false;
        tx._requestDone();
      }
    }
  }
  // Fail a request: error event on the request, bubbling to
  // the transaction and database unless preventDefault stops
  // it; an unprevented error aborts the transaction.
  function failRequest(req, error) {
    req.error = error;
    req.readyState = 'done';
    var tx = req.transaction;
    if (tx) tx._dispatching = true;
    var proceed;
    try {
      proceed = req._fire('error');
      if (proceed && tx && !tx._finished) {
        tx.error = error;
        proceed = tx._fire('error');
        if (proceed && tx.db) {
          proceed = tx.db._fire('error');
        }
      }
    } finally {
      if (tx) tx._dispatching = false;
    }
    if (tx && !tx._finished) {
      if (proceed) {
        abortTransaction(tx, error);
      } else {
        tx._requestDone();
      }
    }
  }

  // ------------------------------------------------------ connections
  var connections = new Set(); // live IDBDatabase objects, this realm
  var waiters = []; // blocked open/delete retries
  function retryWaiters() {
    var pending = waiters;
    waiters = [];
    pending.forEach(function (fn) {
      queueMicrotask(fn);
    });
  }
  function otherConnections(name, except) {
    var out = [];
    connections.forEach(function (db) {
      if (db !== except && db.name === name && !db._closed) out.push(db);
    });
    return out;
  }

  function IDBDatabase() {
    throw new TypeError('Illegal constructor');
  }
  IDBDatabase.prototype = Object.create(Emitter.prototype);
  IDBDatabase.prototype.constructor = IDBDatabase;
  defineHandlers(IDBDatabase.prototype, ['close', 'versionchange', 'error', 'abort']);
  function makeDatabase(name, version, storeNames) {
    var db = Object.create(IDBDatabase.prototype);
    Emitter.call(db);
    db.name = name;
    db.version = version;
    db._closed = false;
    db._storeNames = storeNames;
    db._schema = {};
    db._txQueue = [];
    db._activeTx = null;
    return db;
  }
  Object.defineProperty(IDBDatabase.prototype, 'objectStoreNames', {
    get: function () {
      return stringList(this._storeNames.slice().sort());
    },
  });
  IDBDatabase.prototype.close = function () {
    if (this._closed) return;
    this._closed = true;
    connections.delete(this);
    retryWaiters();
  };
  IDBDatabase.prototype.createObjectStore = function (name, options) {
    var tx = this._upgradeTx;
    if (!tx || tx._finished) {
      throwErr('InvalidStateError', 'createObjectStore outside a versionchange transaction');
    }
    return tx._createObjectStore(String(name), options || {});
  };
  IDBDatabase.prototype.deleteObjectStore = function (name) {
    var tx = this._upgradeTx;
    if (!tx || tx._finished) {
      throwErr('InvalidStateError', 'deleteObjectStore outside a versionchange transaction');
    }
    tx._deleteObjectStore(String(name));
  };
  IDBDatabase.prototype.transaction = function (storeNames, mode, options) {
    if (this._closed) {
      throwErr('InvalidStateError', 'database connection is closed');
    }
    mode = mode === undefined ? 'readonly' : String(mode);
    if (mode !== 'readonly' && mode !== 'readwrite') {
      throw new TypeError('invalid transaction mode: ' + mode);
    }
    var durability = 'default';
    if (options && options.durability !== undefined) {
      durability = String(options.durability);
      if (['default', 'strict', 'relaxed'].indexOf(durability) < 0) {
        throw new TypeError('invalid durability: ' + durability);
      }
    }
    var names;
    if (typeof storeNames === 'string') {
      names = [storeNames];
    } else if (storeNames && typeof storeNames[Symbol.iterator] === 'function') {
      names = Array.from(storeNames, String);
    } else {
      throw new TypeError('storeNames is not a string or sequence');
    }
    if (names.length === 0) {
      throwErr('InvalidAccessError', 'transaction scope is empty');
    }
    names = Array.from(new Set(names));
    for (var i = 0; i < names.length; i++) {
      if (this._storeNames.indexOf(names[i]) < 0) {
        throwErr('NotFoundError', 'object store not found: ' + names[i]);
      }
    }
    var tx = makeTransaction(this, names, mode, durability);
    enqueueTransaction(tx);
    return tx;
  };

  // ----------------------------------------------------- transactions
  function IDBTransaction() {
    throw new TypeError('Illegal constructor');
  }
  IDBTransaction.prototype = Object.create(Emitter.prototype);
  IDBTransaction.prototype.constructor = IDBTransaction;
  defineHandlers(IDBTransaction.prototype, ['complete', 'error', 'abort']);
  function makeTransaction(db, storeNames, mode, durability) {
    var tx = Object.create(IDBTransaction.prototype);
    Emitter.call(tx);
    tx.db = db;
    tx.mode = mode;
    tx.durability = durability || 'default';
    tx.error = null;
    tx._storeNames = storeNames;
    tx._pending = 0;
    tx._started = false;
    tx._finished = false;
    tx._active = true;
    tx._dispatching = false;
    tx._commitRequested = false;
    tx._token = null;
    tx._state = null;
    tx._stateJson = null;
    tx._approxSize = 0;
    tx._onFinish = null; // open/delete completion hook
    return tx;
  }
  Object.defineProperty(IDBTransaction.prototype, 'objectStoreNames', {
    get: function () {
      return stringList(this._storeNames.slice().sort());
    },
  });
  IDBTransaction.prototype.objectStore = function (name) {
    name = String(name);
    if (this._storeNames.indexOf(name) < 0) {
      throwErr('NotFoundError', 'object store not in transaction scope: ' + name);
    }
    return makeObjectStore(this, name);
  };
  IDBTransaction.prototype.abort = function () {
    if (this._finished) {
      throwErr('InvalidStateError', 'transaction is already finished');
    }
    var tx = this;
    queueMicrotask(function () {
      if (!tx._finished) abortTransaction(tx, domErr('AbortError', 'transaction aborted'));
    });
  };
  IDBTransaction.prototype.commit = function () {
    if (this._finished || !this._active) {
      throwErr('InvalidStateError', 'transaction is not active');
    }
    this._commitRequested = true;
    this._active = false;
    this._maybeCommit();
  };
  IDBTransaction.prototype._requestDone = function () {
    this._pending--;
    this._seq = (this._seq || 0) + 1;
    this._maybeCommit();
  };
  IDBTransaction.prototype._maybeCommit = function () {
    var tx = this;
    // Capture the activity sequence: if any request was
    // placed or completed after this check was queued (an
    // awaited request promise resuming and placing the next
    // request is the common case), a later check owns the
    // commit decision.
    var seq = tx._seq || 0;
    queueMicrotask(function () {
      if (tx._finished || !tx._started) return;
      if ((tx._seq || 0) !== seq) return;
      if (tx._pending > 0 || tx._dispatching) return;
      commitTransaction(tx);
    });
  };
  IDBTransaction.prototype._checkActive = function () {
    if (this._finished || !this._active) {
      throwErr('TransactionInactiveError', 'transaction is not active');
    }
  };
  IDBTransaction.prototype._checkWritable = function () {
    this._checkActive();
    if (this.mode === 'readonly') {
      throwErr('ReadOnlyError', 'transaction is readonly');
    }
  };
  // The working database record inside the transaction state.
  IDBTransaction.prototype._dbRecord = function () {
    return findDb(this._state, this.db.name);
  };
  IDBTransaction.prototype._createObjectStore = function (name, options) {
    var dbRecord = this._dbRecord();
    if (findStore(dbRecord, name)) {
      throwErr('ConstraintError', 'object store already exists: ' + name);
    }
    var keyPath = options.keyPath === undefined ? null : options.keyPath;
    if (keyPath !== null && !validKeyPath(keyPath)) {
      throwErr('SyntaxError', 'invalid keyPath');
    }
    var autoIncrement = !!options.autoIncrement;
    if (autoIncrement && Array.isArray(keyPath)) {
      throwErr('InvalidAccessError', 'autoIncrement with an array keyPath');
    }
    dbRecord.stores.push({
      name: name,
      keyPath: keyPath,
      autoIncrement: autoIncrement,
      gen: 1,
      indexes: [],
      records: [],
    });
    this.db._storeNames = sortedNames(dbRecord.stores);
    refreshSchema(this.db, dbRecord);
    if (this._storeNames.indexOf(name) < 0) this._storeNames.push(name);
    return makeObjectStore(this, name);
  };
  IDBTransaction.prototype._deleteObjectStore = function (name) {
    var dbRecord = this._dbRecord();
    var store = findStore(dbRecord, name);
    if (!store) {
      throwErr('NotFoundError', 'object store not found: ' + name);
    }
    dbRecord.stores = dbRecord.stores.filter(function (s) {
      return s.name !== name;
    });
    this.db._storeNames = sortedNames(dbRecord.stores);
    refreshSchema(this.db, dbRecord);
  };

  function enqueueTransaction(tx) {
    tx.db._txQueue.push(tx);
    pumpTransactions(tx.db);
  }
  function pumpTransactions(db) {
    if (db._activeTx || db._txQueue.length === 0) return;
    var tx = db._txQueue.shift();
    db._activeTx = tx;
    queueMicrotask(function () {
      startTransaction(tx);
    });
  }
  function startTransaction(tx) {
    if (tx._finished) {
      finishTxSlot(tx);
      return;
    }
    beginWhenFree(function (begun) {
    if (tx._finished) {
      host.abort(begun.token);
      finishTxSlot(tx);
      return;
    }
    tx._token = begun.token;
    tx._stateJson = begun.state;
    tx._state = parseState(begun.state);
    tx._approxSize = begun.state ? begun.state.length : 0;
    var dbRecord = tx._dbRecord();
    if (!dbRecord || dbRecord.version !== tx.db.version) {
      // Deleted or upgraded by another realm since this
      // connection opened. The versionchange event cannot be
      // delivered cross-realm (stated limit); the transaction
      // fails instead of writing against a stale schema.
      var err = domErr(
        'InvalidStateError',
        'database was deleted or upgraded by another connection'
      );
      tx.error = err;
      tx._fire('error');
      abortTransaction(tx, err);
      return;
    }
    for (var i = 0; i < tx._storeNames.length; i++) {
      if (!findStore(dbRecord, tx._storeNames[i])) {
        var nf = domErr('NotFoundError', 'object store not found: ' + tx._storeNames[i]);
        tx.error = nf;
        tx._fire('error');
        abortTransaction(tx, nf);
        return;
      }
    }
    tx.db._storeNames = sortedNames(dbRecord.stores);
    refreshSchema(tx.db, dbRecord);
    tx._started = true;
    runQueuedRequests(tx);
    tx._maybeCommit();
    });
  }
  function finishTxSlot(tx) {
    if (tx.db._activeTx === tx) tx.db._activeTx = null;
    pumpTransactions(tx.db);
  }
  function commitTransaction(tx) {
    if (tx._finished) return;
    tx._finished = true;
    tx._active = false;
    var json = JSON.stringify(tx._state);
    var errorName = host.commit(tx._token, json);
    tx._token = null;
    if (errorName) {
      var err = domErr(errorName, 'transaction commit failed: ' + errorName);
      tx.error = err;
      tx._fire('error');
      if (tx.db) tx.db._fire('error');
      tx._fire('abort');
      if (tx.db) tx.db._fire('abort');
      if (tx._onFinish) tx._onFinish(err);
    } else {
      tx._fire('complete');
      if (tx._onFinish) tx._onFinish(null);
    }
    finishTxSlot(tx);
  }
  function abortTransaction(tx, error) {
    if (tx._finished) return;
    tx._finished = true;
    tx._active = false;
    if (tx._token !== null) {
      host.abort(tx._token);
      tx._token = null;
    }
    if (!tx.error) tx.error = error;
    // Pending requests fail with AbortError.
    var queued = tx._queuedRequests || [];
    tx._queuedRequests = [];
    queued.forEach(function (item) {
      item.req.error = domErr('AbortError', 'transaction aborted');
      item.req.readyState = 'done';
      item.req._fire('error');
    });
    tx._pending = 0;
    tx._fire('abort');
    if (tx.db) tx.db._fire('abort');
    if (tx._onFinish) tx._onFinish(tx.error);
    finishTxSlot(tx);
  }
  // Queue one request operation on the transaction. `op` runs
  // when the transaction has started and earlier requests have
  // completed; it returns the result or throws a DOMException
  // for the request error path.
  function queueRequest(tx, source, op) {
    var req = makeRequest(source, tx, false);
    tx._pending++;
    tx._seq = (tx._seq || 0) + 1;
    var item = { req: req, op: op };
    (tx._queuedRequests = tx._queuedRequests || []).push(item);
    if (tx._started) runQueuedRequests(tx);
    return req;
  }
  function runQueuedRequests(tx) {
    if (tx._runningRequests) return;
    tx._runningRequests = true;
    var step = function () {
      if (tx._finished) {
        tx._runningRequests = false;
        return;
      }
      var item = (tx._queuedRequests || []).shift();
      if (!item) {
        tx._runningRequests = false;
        return;
      }
      queueMicrotask(function () {
        if (tx._finished) {
          tx._runningRequests = false;
          return;
        }
        var result;
        try {
          result = item.op();
        } catch (e) {
          tx._runningRequests = false;
          failRequest(item.req, e && e.name ? e : domErr('UnknownError', String(e)));
          if (!tx._finished) runQueuedRequests(tx);
          return;
        }
        if (result && result.__cursorStep) {
          // Cursor requests stay pending across steps; the
          // cursor object drives succeedRequest itself.
          tx._runningRequests = false;
          result.__cursorStep(item.req);
          if (!tx._finished) runQueuedRequests(tx);
          return;
        }
        tx._runningRequests = false;
        succeedRequest(item.req, result);
        if (!tx._finished) runQueuedRequests(tx);
      });
    };
    step();
  }

  // ----------------------------------------------------- object stores
  function IDBObjectStore() {
    throw new TypeError('Illegal constructor');
  }
  function makeObjectStore(tx, name) {
    var store = Object.create(IDBObjectStore.prototype);
    store._tx = tx;
    store._name = name;
    var cached = tx.db._schema[name];
    store._cachedKeyPath = cached ? cached.keyPath : undefined;
    store._cachedAutoIncrement = cached ? cached.autoIncrement : false;
    store._cachedIndexes = cached ? cached.indexes : null;
    return store;
  }
  Object.defineProperties(IDBObjectStore.prototype, {
    name: { get: function () { return this._name; } },
    transaction: { get: function () { return this._tx; } },
    keyPath: {
      get: function () {
        var rec = this._record();
        if (rec) return rec.keyPath;
        return this._cachedKeyPath === undefined ? null : this._cachedKeyPath;
      },
    },
    autoIncrement: {
      get: function () {
        var rec = this._record();
        return rec ? !!rec.autoIncrement : !!this._cachedAutoIncrement;
      },
    },
    indexNames: {
      get: function () {
        var rec = this._record();
        if (rec) return stringList(sortedNames(rec.indexes));
        return stringList(
          (this._cachedIndexes || []).map(function (i) { return i.name; }).sort()
        );
      },
    },
  });
  IDBObjectStore.prototype._record = function () {
    if (!this._tx._state) return null;
    var dbRecord = this._tx._dbRecord();
    return dbRecord ? findStore(dbRecord, this._name) : null;
  };
  IDBObjectStore.prototype._requireRecord = function () {
    var rec = this._record();
    if (!rec) {
      throwErr('InvalidStateError', 'object store has been deleted: ' + this._name);
    }
    return rec;
  };
  IDBObjectStore.prototype.createIndex = function (name, keyPath, options) {
    var tx = this._tx;
    if (tx.mode !== 'versionchange' || tx._finished) {
      throwErr('InvalidStateError', 'createIndex outside a versionchange transaction');
    }
    name = String(name);
    var rec = this._requireRecord();
    if (findIndex(rec, name)) {
      throwErr('ConstraintError', 'index already exists: ' + name);
    }
    if (!validKeyPath(keyPath)) {
      throwErr('SyntaxError', 'invalid index keyPath');
    }
    options = options || {};
    rec.indexes.push({
      name: name,
      keyPath: keyPath,
      unique: !!options.unique,
      multiEntry: !!options.multiEntry,
    });
    refreshSchema(this._tx.db, this._tx._dbRecord());
    return makeIndex(this, name);
  };
  IDBObjectStore.prototype.deleteIndex = function (name) {
    var tx = this._tx;
    if (tx.mode !== 'versionchange' || tx._finished) {
      throwErr('InvalidStateError', 'deleteIndex outside a versionchange transaction');
    }
    name = String(name);
    var rec = this._requireRecord();
    if (!findIndex(rec, name)) {
      throwErr('NotFoundError', 'index not found: ' + name);
    }
    rec.indexes = rec.indexes.filter(function (i) { return i.name !== name; });
    refreshSchema(this._tx.db, this._tx._dbRecord());
  };
  IDBObjectStore.prototype.index = function (name) {
    name = String(name);
    var rec = this._record();
    if (rec && !findIndex(rec, name)) {
      throwErr('NotFoundError', 'index not found: ' + name);
    }
    if (!rec && this._cachedIndexes &&
        !this._cachedIndexes.some(function (i) { return i.name === name; })) {
      throwErr('NotFoundError', 'index not found: ' + name);
    }
    return makeIndex(this, name);
  };
  // Shared put/add preparation: clone the value, resolve the
  // key. Throws synchronously per spec (DataError /
  // DataCloneError / ReadOnlyError / TransactionInactiveError).
  function prepareWrite(store, value, key, hasKey) {
    var tx = store._tx;
    tx._checkWritable();
    var rec = store._record();
    // Schema may not be loaded yet if the transaction is still
    // queued; keyPath/autoIncrement are then read from the
    // connection cache snapshot taken at open. The queued
    // transaction revalidates against fresh state at start.
    var keyPath = rec ? rec.keyPath : store._cachedKeyPath;
    var autoIncrement = rec ? rec.autoIncrement : store._cachedAutoIncrement;
    if (keyPath === undefined && !rec) {
      // Schema unknown until the transaction starts; defer
      // key resolution to execution by treating the value as
      // out-of-line only when a key was supplied.
      if (!hasKey) {
        return { cloned: cloneValue(value), encKey: null, generated: false, deferred: true };
      }
    }
    if (hasKey && keyPath !== null && keyPath !== undefined) {
      throwErr('DataError', 'object store uses in-line keys');
    }
    var cloned = cloneValue(value);
    var encKey = null;
    var generated = false;
    if (hasKey) {
      encKey = encodeKey(key);
      if (encKey === null) throwErr('DataError', 'key is not a valid key');
    } else if (keyPath !== null && keyPath !== undefined) {
      var extracted = extractKeyPath(cloned, keyPath);
      if (extracted.found) {
        encKey = encodeKey(extracted.value);
        if (encKey === null) {
          throwErr('DataError', 'value at keyPath is not a valid key');
        }
      } else if (autoIncrement) {
        generated = true; // resolved at execution, against gen
      } else {
        throwErr('DataError', 'value has no key at the keyPath');
      }
    } else if (autoIncrement) {
      generated = true;
    } else {
      throwErr('DataError', 'no key provided and store has no key generator');
    }
    return { cloned: cloned, encKey: encKey, generated: generated };
  }
  function executeWrite(store, prepared, isAdd) {
    var tx = store._tx;
    var rec = store._requireRecord();
    var encKey = prepared.encKey;
    var value = prepared.cloned;
    if (prepared.deferred) {
      if (rec.keyPath !== null) {
        var extracted = extractKeyPath(value, rec.keyPath);
        if (extracted.found) {
          encKey = encodeKey(extracted.value);
          if (encKey === null) {
            throwErr('DataError', 'value at keyPath is not a valid key');
          }
        } else if (rec.autoIncrement) {
          prepared.generated = true;
        } else {
          throwErr('DataError', 'value has no key at the keyPath');
        }
      } else if (rec.autoIncrement) {
        prepared.generated = true;
      } else {
        throwErr('DataError', 'no key provided and store has no key generator');
      }
    }
    if (prepared.generated) {
      if (rec.gen > 9007199254740991) {
        throwErr('ConstraintError', 'key generator exhausted');
      }
      encKey = { k: 0, v: rec.gen };
      rec.gen += 1;
      if (rec.keyPath !== null && typeof rec.keyPath === 'string' && rec.keyPath !== '') {
        setKeyPath(value, rec.keyPath, encKey.v);
      }
    } else if (encKey.k === 0 && rec.autoIncrement) {
      // Explicit numeric key bumps the generator past it.
      var next = Math.floor(encKey.v) + 1;
      if (next > rec.gen && next <= 9007199254740992) rec.gen = next;
    }
    var pos = recordAt(rec, encKey);
    if (isAdd && pos >= 0) {
      throwErr('ConstraintError', 'key already exists');
    }
    if (uniqueViolation(rec, encKey, value)) {
      throwErr('ConstraintError', 'unique index constraint violated');
    }
    var encValue = encodeValue(value);
    var approx = JSON.stringify(encValue).length;
    if (tx._approxSize + approx > QUOTA_BYTES) {
      throwErr('QuotaExceededError', 'IndexedDB quota exceeded for this origin');
    }
    tx._approxSize += approx;
    if (pos >= 0) {
      rec.records[pos] = [encKey, encValue];
    } else {
      rec.records.splice(recordPos(rec, encKey), 0, [encKey, encValue]);
    }
    return decodeKey(encKey);
  }
  IDBObjectStore.prototype.put = function (value, key) {
    var prepared = prepareWrite(this, value, key, arguments.length >= 2);
    var store = this;
    return queueRequest(this._tx, this, function () {
      return executeWrite(store, prepared, false);
    });
  };
  IDBObjectStore.prototype.add = function (value, key) {
    var prepared = prepareWrite(this, value, key, arguments.length >= 2);
    var store = this;
    return queueRequest(this._tx, this, function () {
      return executeWrite(store, prepared, true);
    });
  };
  function matchingRecords(rec, range) {
    return rec.records.filter(function (record) {
      return !range || rangeIncludes(range, record[0]);
    });
  }
  function countArg(count) {
    if (count === undefined) return Infinity;
    var n = Number(count);
    if (Number.isNaN(n) || n < 0) return 0;
    return Math.floor(n);
  }
  IDBObjectStore.prototype.get = function (query) {
    this._tx._checkActive();
    var range = queryRange(query);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      var hits = matchingRecords(rec, range);
      return hits.length ? decodeValue(hits[0][1]) : undefined;
    });
  };
  IDBObjectStore.prototype.getKey = function (query) {
    this._tx._checkActive();
    var range = queryRange(query);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      var hits = matchingRecords(rec, range);
      return hits.length ? decodeKey(hits[0][0]) : undefined;
    });
  };
  IDBObjectStore.prototype.getAll = function (query, count) {
    this._tx._checkActive();
    var range = queryRange(query);
    var limit = countArg(count);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      return matchingRecords(rec, range)
        .slice(0, limit)
        .map(function (r) { return decodeValue(r[1]); });
    });
  };
  IDBObjectStore.prototype.getAllKeys = function (query, count) {
    this._tx._checkActive();
    var range = queryRange(query);
    var limit = countArg(count);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      return matchingRecords(rec, range)
        .slice(0, limit)
        .map(function (r) { return decodeKey(r[0]); });
    });
  };
  IDBObjectStore.prototype.count = function (query) {
    this._tx._checkActive();
    var range = queryRange(query);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      return matchingRecords(rec, range).length;
    });
  };
  IDBObjectStore.prototype.delete = function (query) {
    this._tx._checkWritable();
    var range = queryRange(query);
    var store = this;
    return queueRequest(this._tx, this, function () {
      var rec = store._requireRecord();
      rec.records = rec.records.filter(function (record) {
        return range && !rangeIncludes(range, record[0]);
      });
      return undefined;
    });
  };
  IDBObjectStore.prototype.clear = function () {
    this._tx._checkWritable();
    var store = this;
    return queueRequest(this._tx, this, function () {
      store._requireRecord().records = [];
      return undefined;
    });
  };
  IDBObjectStore.prototype.openCursor = function (query, direction) {
    return openCursor(this, null, query, direction, true);
  };
  IDBObjectStore.prototype.openKeyCursor = function (query, direction) {
    return openCursor(this, null, query, direction, false);
  };

  // ----------------------------------------------------------- indexes
  function IDBIndex() {
    throw new TypeError('Illegal constructor');
  }
  function makeIndex(store, name) {
    var index = Object.create(IDBIndex.prototype);
    index._store = store;
    index._name = name;
    return index;
  }
  Object.defineProperties(IDBIndex.prototype, {
    name: { get: function () { return this._name; } },
    objectStore: { get: function () { return this._store; } },
    keyPath: {
      get: function () {
        var rec = this._record();
        return rec ? rec.keyPath : null;
      },
    },
    unique: {
      get: function () {
        var rec = this._record();
        return rec ? !!rec.unique : false;
      },
    },
    multiEntry: {
      get: function () {
        var rec = this._record();
        return rec ? !!rec.multiEntry : false;
      },
    },
  });
  IDBIndex.prototype._record = function () {
    var storeRec = this._store._record();
    return storeRec ? findIndex(storeRec, this._name) : null;
  };
  IDBIndex.prototype._entries = function (range) {
    var storeRec = this._store._requireRecord();
    var indexRec = findIndex(storeRec, this._name);
    if (!indexRec) {
      throwErr('InvalidStateError', 'index has been deleted: ' + this._name);
    }
    return indexEntries(storeRec, indexRec).filter(function (entry) {
      return !range || rangeIncludes(range, entry.ikey);
    });
  };
  IDBIndex.prototype.get = function (query) {
    this._store._tx._checkActive();
    var range = queryRange(query);
    var index = this;
    return queueRequest(this._store._tx, this, function () {
      var hits = index._entries(range);
      return hits.length ? decodeValue(hits[0].record[1]) : undefined;
    });
  };
  IDBIndex.prototype.getKey = function (query) {
    this._store._tx._checkActive();
    var range = queryRange(query);
    var index = this;
    return queueRequest(this._store._tx, this, function () {
      var hits = index._entries(range);
      return hits.length ? decodeKey(hits[0].pkey) : undefined;
    });
  };
  IDBIndex.prototype.getAll = function (query, count) {
    this._store._tx._checkActive();
    var range = queryRange(query);
    var limit = countArg(count);
    var index = this;
    return queueRequest(this._store._tx, this, function () {
      return index._entries(range)
        .slice(0, limit)
        .map(function (e) { return decodeValue(e.record[1]); });
    });
  };
  IDBIndex.prototype.getAllKeys = function (query, count) {
    this._store._tx._checkActive();
    var range = queryRange(query);
    var limit = countArg(count);
    var index = this;
    return queueRequest(this._store._tx, this, function () {
      return index._entries(range)
        .slice(0, limit)
        .map(function (e) { return decodeKey(e.pkey); });
    });
  };
  IDBIndex.prototype.count = function (query) {
    this._store._tx._checkActive();
    var range = queryRange(query);
    var index = this;
    return queueRequest(this._store._tx, this, function () {
      return index._entries(range).length;
    });
  };
  IDBIndex.prototype.openCursor = function (query, direction) {
    return openCursor(this._store, this, query, direction, true);
  };
  IDBIndex.prototype.openKeyCursor = function (query, direction) {
    return openCursor(this._store, this, query, direction, false);
  };

  // ----------------------------------------------------------- cursors
  function IDBCursor() {
    throw new TypeError('Illegal constructor');
  }
  function IDBCursorWithValue() {
    throw new TypeError('Illegal constructor');
  }
  IDBCursorWithValue.prototype = Object.create(IDBCursor.prototype);
  IDBCursorWithValue.prototype.constructor = IDBCursorWithValue;
  var DIRECTIONS = ['next', 'nextunique', 'prev', 'prevunique'];
  function openCursor(store, index, query, direction, withValue) {
    store._tx._checkActive();
    var range = queryRange(query);
    direction = direction === undefined ? 'next' : String(direction);
    if (DIRECTIONS.indexOf(direction) < 0) {
      throw new TypeError('invalid cursor direction: ' + direction);
    }
    var source = index || store;
    return queueRequest(store._tx, source, function () {
      // Snapshot the (key, primaryKey) walk at open; values
      // are read live at each step, deleted records skipped.
      var entries;
      if (index) {
        entries = index._entries(range).map(function (e) {
          return { key: e.ikey, pkey: e.pkey };
        });
      } else {
        var rec = store._requireRecord();
        entries = matchingRecords(rec, range).map(function (r) {
          return { key: r[0], pkey: r[0] };
        });
      }
      if (direction === 'prev' || direction === 'prevunique') {
        entries.reverse();
      }
      if (direction === 'nextunique' || direction === 'prevunique') {
        var deduped = [];
        entries.forEach(function (entry) {
          var last = deduped[deduped.length - 1];
          if (!last || compareEncKeys(last.key, entry.key) !== 0) {
            deduped.push(entry);
          }
        });
        entries = deduped;
      }
      var cursor = Object.create(
        withValue ? IDBCursorWithValue.prototype : IDBCursor.prototype
      );
      cursor._store = store;
      cursor._index = index;
      cursor._entries = entries;
      cursor._pos = -1;
      cursor._direction = direction;
      cursor._withValue = withValue;
      cursor.source = source;
      cursor.direction = direction;
      cursor.key = undefined;
      cursor.primaryKey = undefined;
      if (withValue) cursor.value = undefined;
      return {
        __cursorStep: function (req) {
          cursor.request = req;
          cursor._req = req;
          stepCursor(cursor, 1, null);
        },
      };
    });
  }
  function stepCursor(cursor, advanceBy, continueKey) {
    var tx = cursor._store._tx;
    var entries = cursor._entries;
    var pos = cursor._pos;
    var forward =
      cursor._direction === 'next' || cursor._direction === 'nextunique';
    if (continueKey !== null) {
      // First entry at-or-past continueKey in walk direction,
      // strictly past the current position.
      pos = entries.length;
      for (var i = cursor._pos + 1; i < entries.length; i++) {
        var c = compareEncKeys(entries[i].key, continueKey);
        if (forward ? c >= 0 : c <= 0) {
          pos = i;
          break;
        }
      }
    } else {
      pos = cursor._pos + advanceBy;
    }
    // Skip records deleted since the snapshot.
    var rec = cursor._store._record();
    while (pos < entries.length) {
      if (rec && recordAt(rec, entries[pos].pkey) >= 0) break;
      pos++;
    }
    cursor._pos = pos;
    var req = cursor._req;
    if (pos >= entries.length) {
      cursor.key = undefined;
      cursor.primaryKey = undefined;
      if (cursor._withValue) cursor.value = undefined;
      // The cursor request completes with null; it was counted
      // pending once at openCursor, balanced here.
      req.result = null;
      req.readyState = 'done';
      tx._dispatching = true;
      try {
        req._fire('success');
      } finally {
        tx._dispatching = false;
        tx._requestDone();
      }
      return;
    }
    var entry = entries[pos];
    cursor.key = decodeKey(entry.key);
    cursor.primaryKey = decodeKey(entry.pkey);
    if (cursor._withValue) {
      var at = recordAt(rec, entry.pkey);
      cursor.value = decodeValue(rec.records[at][1]);
    }
    req.result = cursor;
    req.readyState = 'done';
    // Balanced by the pending count from openCursor /
    // continue / advance; a continue() inside the handler
    // re-increments before _requestDone runs.
    tx._dispatching = true;
    try {
      req._fire('success');
    } finally {
      tx._dispatching = false;
      tx._requestDone();
    }
  }
  IDBCursor.prototype.continue = function (key) {
    var tx = this._store._tx;
    tx._checkActive();
    var encKey = null;
    if (arguments.length >= 1 && key !== undefined) {
      encKey = encodeKey(key);
      if (encKey === null) throwErr('DataError', 'key is not a valid key');
      if (this._pos >= 0 && this._pos < this._entries.length) {
        var c = compareEncKeys(encKey, this._entries[this._pos].key);
        var forward =
          this._direction === 'next' || this._direction === 'nextunique';
        if (forward ? c <= 0 : c >= 0) {
          throwErr('DataError', 'continue key does not advance the cursor');
        }
      }
    }
    var cursor = this;
    tx._pending++;
    tx._seq = (tx._seq || 0) + 1;
    queueMicrotask(function () {
      if (tx._finished) return;
      stepCursor(cursor, 1, encKey);
    });
  };
  IDBCursor.prototype.advance = function (count) {
    var tx = this._store._tx;
    tx._checkActive();
    var n = Number(count);
    if (!Number.isFinite(n) || Math.floor(n) !== n || n <= 0) {
      throw new TypeError('advance count must be a positive integer');
    }
    var cursor = this;
    tx._pending++;
    tx._seq = (tx._seq || 0) + 1;
    queueMicrotask(function () {
      if (tx._finished) return;
      stepCursor(cursor, n, null);
    });
  };
  IDBCursor.prototype.update = function (value) {
    var tx = this._store._tx;
    tx._checkWritable();
    if (this._pos < 0 || this._pos >= this._entries.length) {
      throwErr('InvalidStateError', 'cursor is not positioned on a record');
    }
    var cloned = cloneValue(value);
    var store = this._store;
    var pkey = this._entries[this._pos].pkey;
    return queueRequest(tx, this, function () {
      var rec = store._requireRecord();
      var pos = recordAt(rec, pkey);
      if (pos < 0) {
        throwErr('InvalidStateError', 'record has been deleted');
      }
      // In-line key must still match the cursor's primary key.
      if (rec.keyPath !== null) {
        var extracted = extractKeyPath(cloned, rec.keyPath);
        var enc = extracted.found ? encodeKey(extracted.value) : null;
        if (enc === null || compareEncKeys(enc, pkey) !== 0) {
          throwErr('DataError', 'value key does not match the cursor key');
        }
      }
      if (uniqueViolation(rec, pkey, cloned)) {
        throwErr('ConstraintError', 'unique index constraint violated');
      }
      rec.records[pos] = [pkey, encodeValue(cloned)];
      return decodeKey(pkey);
    });
  };
  IDBCursor.prototype.delete = function () {
    var tx = this._store._tx;
    tx._checkWritable();
    if (this._pos < 0 || this._pos >= this._entries.length) {
      throwErr('InvalidStateError', 'cursor is not positioned on a record');
    }
    var store = this._store;
    var pkey = this._entries[this._pos].pkey;
    return queueRequest(tx, this, function () {
      var rec = store._requireRecord();
      var pos = recordAt(rec, pkey);
      if (pos >= 0) rec.records.splice(pos, 1);
      return undefined;
    });
  };

  // Acquire the host lock without blocking this realm's
  // thread: begin() returns null when another realm/process
  // holds it, and we retry on a timer. Blocking here would
  // deadlock against a transaction in this same realm whose
  // commit needs the thread.
  function beginWhenFree(cb) {
    var begun = host.begin();
    if (begun) {
      cb(begun);
      return;
    }
    setTimeout(function () { beginWhenFree(cb); }, 1);
  }

  // ------------------------------------------------------------ factory
  function IDBFactory() {
    throw new TypeError('Illegal constructor');
  }
  function requireOrigin() {
    var origin = host.origin();
    if (!origin) {
      throwErr('SecurityError', 'IndexedDB is unavailable for an opaque origin');
    }
    return origin;
  }
  IDBFactory.prototype.open = function (name, version) {
    requireOrigin();
    name = String(name);
    if (version !== undefined) {
      version = Number(version);
      if (!Number.isFinite(version) || Math.floor(version) !== version || version <= 0) {
        throw new TypeError('version must be a positive integer');
      }
    }
    var req = makeRequest(null, null, true);
    var attempt = function () {
      // Peek without the lock to decide whether an upgrade is
      // needed (and thus whether other connections block).
      var state = parseState(host.load());
      var existing = findDb(state, name);
      var wantVersion = version === undefined
        ? (existing ? existing.version : 1)
        : version;
      var needsUpgrade = !existing || wantVersion > existing.version;
      if (existing && wantVersion < existing.version) {
        failRequest(req, domErr('VersionError', 'requested version is lower than the existing version'));
        return;
      }
      if (needsUpgrade) {
        var others = otherConnections(name, null);
        if (others.length > 0) {
          others.forEach(function (db) {
            db._fire('versionchange', {
              oldVersion: existing ? existing.version : 0,
              newVersion: wantVersion,
            });
          });
          if (otherConnections(name, null).length > 0) {
            req._fire('blocked', {
              oldVersion: existing ? existing.version : 0,
              newVersion: wantVersion,
            });
            waiters.push(attempt);
            return;
          }
        }
      }
      beginWhenFree(function (begun) {
      var lockedState = parseState(begun.state);
      var locked = findDb(lockedState, name);
      // Re-decide under the lock: another realm may have
      // created/upgraded/deleted since the peek.
      if (locked && version !== undefined && version < locked.version) {
        host.abort(begun.token);
        failRequest(req, domErr('VersionError', 'requested version is lower than the existing version'));
        return;
      }
      var targetVersion = version === undefined
        ? (locked ? locked.version : 1)
        : version;
      if (locked && targetVersion === locked.version) {
        host.abort(begun.token);
        var db = makeDatabase(name, locked.version, sortedNames(locked.stores));
        refreshSchema(db, locked);
        connections.add(db);
        succeedRequest(req, db);
        return;
      }
      var oldVersion = locked ? locked.version : 0;
      if (!locked) {
        locked = { name: name, version: targetVersion, stores: [] };
        lockedState.databases.push(locked);
      } else {
        locked.version = targetVersion;
      }
      var conn = makeDatabase(name, targetVersion, sortedNames(locked.stores));
      refreshSchema(conn, locked);
      var tx = makeTransaction(conn, sortedNames(locked.stores), 'versionchange', 'default');
      tx._token = begun.token;
      tx._state = lockedState;
      tx._stateJson = begun.state;
      tx._approxSize = begun.state ? begun.state.length : 0;
      tx._started = true;
      conn._upgradeTx = tx;
      conn._activeTx = tx;
      req.result = conn;
      req.transaction = tx;
      tx._onFinish = function (error) {
        conn._upgradeTx = null;
        if (error) {
          req.transaction = null;
          failRequest(req, error);
        } else {
          connections.add(conn);
          req.transaction = null;
          succeedRequest(req, conn);
        }
      };
      tx._dispatching = true;
      try {
        req._fire('upgradeneeded', {
          oldVersion: oldVersion,
          newVersion: targetVersion,
        });
      } finally {
        tx._dispatching = false;
      }
      runQueuedRequests(tx);
      tx._maybeCommit();
      });
    };
    queueMicrotask(attempt);
    return req;
  };
  IDBFactory.prototype.deleteDatabase = function (name) {
    requireOrigin();
    name = String(name);
    var req = makeRequest(null, null, true);
    var attempt = function () {
      var others = otherConnections(name, null);
      if (others.length > 0) {
        others.forEach(function (db) {
          db._fire('versionchange', { oldVersion: db.version, newVersion: null });
        });
        if (otherConnections(name, null).length > 0) {
          var state = parseState(host.load());
          var existing = findDb(state, name);
          req._fire('blocked', {
            oldVersion: existing ? existing.version : 0,
            newVersion: null,
          });
          waiters.push(attempt);
          return;
        }
      }
      beginWhenFree(function (begun) {
      var state = parseState(begun.state);
      var existing = findDb(state, name);
      var oldVersion = existing ? existing.version : 0;
      state.databases = state.databases.filter(function (d) {
        return d.name !== name;
      });
      var errorName = host.commit(
        begun.token,
        state.databases.length ? JSON.stringify(state) : null
      );
      if (errorName) {
        failRequest(req, domErr(errorName, 'deleteDatabase failed: ' + errorName));
        return;
      }
      req._fire('upgradeneeded', { oldVersion: oldVersion, newVersion: null });
      succeedRequest(req, undefined);
      });
    };
    queueMicrotask(attempt);
    return req;
  };
  IDBFactory.prototype.databases = function () {
    var origin = host.origin();
    if (!origin) {
      return Promise.reject(
        domErr('SecurityError', 'IndexedDB is unavailable for an opaque origin')
      );
    }
    var state = parseState(host.load());
    return Promise.resolve(
      state.databases.map(function (d) {
        return { name: d.name, version: d.version };
      })
    );
  };
  IDBFactory.prototype.cmp = function (first, second) {
    var a = encodeKey(first);
    var b = encodeKey(second);
    if (a === null || b === null) {
      throwErr('DataError', 'cmp arguments must be valid keys');
    }
    return compareEncKeys(a, b);
  };

  var factory = Object.create(IDBFactory.prototype);
  globalThis.indexedDB = factory;
  globalThis.IDBFactory = IDBFactory;
  globalThis.IDBDatabase = IDBDatabase;
  globalThis.IDBTransaction = IDBTransaction;
  globalThis.IDBObjectStore = IDBObjectStore;
  globalThis.IDBIndex = IDBIndex;
  globalThis.IDBRequest = IDBRequest;
  globalThis.IDBOpenDBRequest = IDBOpenDBRequest;
  globalThis.IDBCursor = IDBCursor;
  globalThis.IDBCursorWithValue = IDBCursorWithValue;
  globalThis.IDBKeyRange = IDBKeyRange;
})();

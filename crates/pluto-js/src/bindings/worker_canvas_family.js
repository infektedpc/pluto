// Worker / canvas / console interface shape (round R5,
// Erin 2026-12-18 top-50 interfaces): console, Worker,
// MessageEvent (+ ErrorEvent), HTMLCanvasElement,
// CanvasRenderingContext2D (+ ImageData, CanvasGradient,
// CanvasPattern, TextMetrics, Path2D), MessagePort /
// MessageChannel / BroadcastChannel, and the worker-realm
// shape R3/R4 skipped (DedicatedWorkerGlobalScope /
// WorkerGlobalScope, WorkerNavigator / WorkerLocation,
// worker MessageEvent / Performance / console).
//
// ONE implementation, run verbatim in both engines (the
// xml_family.js / dom_core_family.js / css_obs_family.js
// precedent): QuickJS installs it after css_obs_family.js
// in every realm (bindings/api178.rs); tok-js evals it as
// prelude part 16 (build.rs), and the tok worker overlay
// (tok/worker_prelude.js) re-invokes the worker section
// via __plutoWorkerCanvasApply after it has turned the
// page realm into a worker realm. The native layers keep
// owning the real state (console capture sink, worker
// threads/processes, the host canvas raster); this file
// finishes the observable interface shape identically in
// both engines: constructor presence/name/length,
// prototype chains, instanceof, Symbol.toStringTag,
// prototype-vs-instance members, descriptors, illegal
// constructors, subclassing, and the behaviour edges the
// native layers diverged on (console formatting and the
// full method set, MessagePort/BroadcastChannel delivery,
// canvas state surface the host has no call for).
//
// Stage 5a2: globalAlpha / globalCompositeOperation /
// shadows / setLineDash / filter / imageSmoothing /
// createConicGradient / CanvasPattern paints forward to
// the native context (the host raster implements them),
// so they change pixels; the family state below mirrors
// the validated values for readback/save/restore (e.g.
// shadowColor keeps the assigned spelling). filter
// values the raster rejects (url(…) / drop-shadow(…) /
// unknown functions) are ignored here too, so the getter
// never claims a filter the raster is not applying.
// Known partials: TextMetrics fields beyond width are
// font-size-derived approximations; isPointInStroke is a
// segment-distance approximation; console.trace carries
// no stack (stacks differ per engine); BroadcastChannel
// is same-realm only; no OffscreenCanvas / captureStream
// / transferControlToOffscreen; nested Worker stays
// absent in worker realms (house shape).
(function () {
  "use strict";
  var G = globalThis;

  // ---------- helpers ----------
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
    } catch (e) { /* frozen proto: leave it */ }
  }
  function illegalCtor(name, proto) {
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: 0 });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    setTag(proto, name);
    return ctor;
  }
  function fixHasInstance(ctor) {
    try {
      Object.defineProperty(ctor, Symbol.hasInstance, {
        value: function (instance) {
          if (!instance ||
              (typeof instance !== "object" &&
               typeof instance !== "function")) {
            return false;
          }
          var proto = this.prototype;
          var p = Object.getPrototypeOf(instance);
          var guard = 0;
          while (p && guard++ < 100) {
            if (p === proto) return true;
            p = Object.getPrototypeOf(p);
          }
          return false;
        },
        writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
  }
  function normalizeCtor(name, length) {
    var ctor = G[name];
    if (typeof ctor !== "function") return null;
    var proto = ctor.prototype;
    if (!proto || typeof proto !== "object") return ctor;
    try {
      Object.defineProperty(ctor, "name", { value: name });
    } catch (e) { /* ignore */ }
    if (length !== undefined) {
      try {
        Object.defineProperty(ctor, "length",
          { value: length });
      } catch (e) { /* ignore */ }
    }
    setTag(proto, name);
    try {
      Object.defineProperty(proto, "constructor", {
        value: ctor, writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: false, enumerable: false,
        configurable: false
      });
    } catch (e) { /* already locked */ }
    var desc = Object.getOwnPropertyDescriptor(G, name);
    if (desc && desc.enumerable) {
      try {
        Object.defineProperty(G, name, {
          value: ctor, writable: true, configurable: true,
          enumerable: false
        });
      } catch (e) { /* ignore */ }
    }
    return ctor;
  }
  function normalizeMembers(proto) {
    if (!proto || typeof proto !== "object") return;
    Object.getOwnPropertyNames(proto).forEach(function (name) {
      if (name === "constructor" ||
          name.indexOf("__pluto") === 0) return;
      var desc = Object.getOwnPropertyDescriptor(proto, name);
      if (!desc || !desc.configurable) return;
      try {
        if ("value" in desc) {
          if (typeof desc.value === "function") {
            Object.defineProperty(proto, name, {
              value: desc.value, writable: true,
              enumerable: true, configurable: true
            });
          }
        } else {
          Object.defineProperty(proto, name, {
            get: desc.get, set: desc.set,
            enumerable: true, configurable: true
          });
        }
      } catch (e) { /* ignore */ }
    });
  }
  function defMethod(proto, name, fn, length) {
    if (length !== undefined) {
      try {
        Object.defineProperty(fn, "length",
          { value: length });
      } catch (e) { /* ignore */ }
    }
    try {
      Object.defineProperty(fn, "name", { value: name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      value: fn, writable: true, configurable: true,
      enumerable: true
    });
  }
  function defGetter(proto, name, get) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      get: get, configurable: true, enumerable: true
    });
  }
  function defAccessor(proto, name, get, set) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + name });
    } catch (e) { /* ignore */ }
    try {
      Object.defineProperty(set, "name",
        { value: "set " + name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      get: get, set: set, configurable: true,
      enumerable: true
    });
  }
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
  }
  function domError(name, message) {
    var e;
    if (typeof G.DOMException === "function") {
      e = new G.DOMException(message, name);
    } else {
      e = new Error(message);
      e.name = name;
    }
    return e;
  }
  function requireNew(self, ctor, name) {
    if (!(self instanceof ctor)) {
      throw new TypeError(name + " constructor requires new");
    }
  }
  function hasDocument() {
    try {
      return typeof G.document !== "undefined" && !!G.document;
    } catch (e) { return false; }
  }
  var EventTargetProto = (typeof G.EventTarget === "function" &&
    G.EventTarget.prototype) || Object.prototype;
  var EventProto = (typeof G.Event === "function" &&
    G.Event.prototype) || Object.prototype;

  // Listener table for family-owned EventTargets
  // (MessagePort / BroadcastChannel): registration-order
  // dispatch, on* handler at its set-time position, once.
  function makeListeners() {
    return { seq: 0, byType: {} };
  }
  function listenerAdd(table, type, fn, options) {
    if (typeof fn !== "function") return;
    var list = table.byType[type] ||
      (table.byType[type] = []);
    for (var i = 0; i < list.length; i++) {
      if (list[i].fn === fn && !list[i].handler) return;
    }
    list.push({
      fn: fn, handler: false,
      once: !!(options && options.once),
      seq: table.seq++
    });
  }
  function listenerRemove(table, type, fn) {
    var list = table.byType[type];
    if (!list) return;
    table.byType[type] = list.filter(function (e) {
      return e.handler || e.fn !== fn;
    });
  }
  function listenerSetHandler(table, type, fn) {
    var list = table.byType[type] ||
      (table.byType[type] = []);
    table.byType[type] = list.filter(function (e) {
      return !e.handler;
    });
    if (typeof fn === "function") {
      table.byType[type].push({
        fn: fn, handler: true, once: false,
        seq: table.seq++
      });
    }
  }
  function listenerGetHandler(table, type) {
    var list = table.byType[type] || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].handler) return list[i].fn;
    }
    return null;
  }
  function listenerFire(self, table, event) {
    var type = event.type;
    try { event.target = self; } catch (e) { /* ignore */ }
    try { event.currentTarget = self; }
    catch (e) { /* ignore */ }
    try { event.eventPhase = 2; } catch (e) { /* ignore */ }
    var list = (table.byType[type] || []).slice();
    list.sort(function (a, b) { return a.seq - b.seq; });
    for (var i = 0; i < list.length; i++) {
      if (list[i].once) {
        listenerRemove(table, type, list[i].fn);
      }
      list[i].fn.call(self, event);
    }
    try { event.currentTarget = null; }
    catch (e) { /* ignore */ }
    try { event.eventPhase = 0; } catch (e) { /* ignore */ }
    return !event.defaultPrevented;
  }
  function defineListenerSurface(proto, iface, slotOf,
                                 handlerTypes) {
    defMethod(proto, "addEventListener",
      function (type, fn, options) {
        var slot = slotOf(this);
        if (!slot) throw brandError(iface, "addEventListener");
        listenerAdd(slot.listeners, String(type), fn, options);
      }, 2);
    defMethod(proto, "removeEventListener",
      function (type, fn) {
        var slot = slotOf(this);
        if (!slot) {
          throw brandError(iface, "removeEventListener");
        }
        listenerRemove(slot.listeners, String(type), fn);
      }, 2);
    defMethod(proto, "dispatchEvent", function (event) {
      var slot = slotOf(this);
      if (!slot) throw brandError(iface, "dispatchEvent");
      if (!event || typeof event.type !== "string") {
        throw new TypeError(
          "dispatchEvent: argument is not an Event");
      }
      return listenerFire(this, slot.listeners, event);
    }, 1);
    handlerTypes.forEach(function (type) {
      defAccessor(proto, "on" + type, function () {
        var slot = slotOf(this);
        if (!slot) throw brandError(iface, "on" + type);
        return listenerGetHandler(slot.listeners, type);
      }, function (fn) {
        var slot = slotOf(this);
        if (!slot) throw brandError(iface, "on" + type);
        listenerSetHandler(slot.listeners, type,
          typeof fn === "function" ? fn : null);
        if (slot.onHandlerSet) slot.onHandlerSet(type, fn);
      });
    });
  }

  // ---------- console ----------
  // The native console is the capture sink (page: host
  // console_lines; tok: engine pluto_console; worker:
  // tracing / child stdout). Capture its five level
  // functions, then replace the method set with one
  // shared formatter so a line reads identically in both
  // engines. A single preformatted string crosses the
  // sink verbatim in every native layer.
  var consoleState = {
    counts: {}, timers: {}, groupDepth: 0
  };
  function resetConsoleState() {
    consoleState.counts = {};
    consoleState.timers = {};
    consoleState.groupDepth = 0;
  }
  (function installConsole() {
    var native = G.console;
    if (!native || typeof native !== "object") return;
    if (native.__plutoConsoleFamily) return;
    var sinks = {};
    ["log", "info", "warn", "error", "debug"].forEach(
      function (level) {
        sinks[level] = typeof native[level] === "function"
          ? native[level] : null;
      });
    if (!sinks.log) return;
    function emit(level, text) {
      var indent = "";
      for (var i = 0; i < consoleState.groupDepth; i++) {
        indent += "  ";
      }
      var sink = sinks[level] || sinks.log;
      sink.call(native, indent + text);
    }
    function quoteString(s) {
      return "'" + s.replace(/\\/g, "\\\\")
        .replace(/'/g, "\\'")
        .replace(/\n/g, "\\n")
        .replace(/\r/g, "\\r")
        .replace(/\t/g, "\\t") + "'";
    }
    function formatValue(v, nested, depth, seen) {
      var t = typeof v;
      if (t === "string") {
        return nested ? quoteString(v) : v;
      }
      if (t === "number") {
        if (v === 0 && 1 / v < 0) return "-0";
        return String(v);
      }
      if (t === "bigint") return String(v) + "n";
      if (t === "boolean" || v === null ||
          v === undefined) {
        return String(v);
      }
      if (t === "symbol") return String(v);
      if (t === "function") {
        return v.name ? "[Function: " + v.name + "]"
          : "[Function (anonymous)]";
      }
      if (Object.prototype.toString.call(v) ===
          "[object Date]") {
        var time = v.getTime();
        return isNaN(time) ? "Invalid Date"
          : v.toISOString();
      }
      if (Object.prototype.toString.call(v) ===
          "[object RegExp]") {
        return String(v);
      }
      if (seen.indexOf(v) >= 0) return "[Circular]";
      if (depth > 3) {
        return Array.isArray(v) ? "[Array]" : "[Object]";
      }
      seen.push(v);
      var out;
      if (Array.isArray(v)) {
        if (!v.length) { seen.pop(); return "[]"; }
        var parts = [];
        for (var i = 0; i < v.length; i++) {
          parts.push(i in v
            ? formatValue(v[i], true, depth + 1, seen)
            : "<empty>");
        }
        out = "[ " + parts.join(", ") + " ]";
        seen.pop();
        return out;
      }
      if (Object.prototype.toString.call(v) ===
          "[object Map]") {
        var mp = [];
        v.forEach(function (val, key) {
          mp.push(formatValue(key, true, depth + 1, seen) +
            " => " +
            formatValue(val, true, depth + 1, seen));
        });
        out = "Map(" + v.size + ")" +
          (mp.length ? " { " + mp.join(", ") + " }" : " {}");
        seen.pop();
        return out;
      }
      if (Object.prototype.toString.call(v) ===
          "[object Set]") {
        var sp = [];
        v.forEach(function (val) {
          sp.push(formatValue(val, true, depth + 1, seen));
        });
        out = "Set(" + v.size + ")" +
          (sp.length ? " { " + sp.join(", ") + " }" : " {}");
        seen.pop();
        return out;
      }
      if ((typeof G.ArrayBuffer === "function" &&
           G.ArrayBuffer.isView && G.ArrayBuffer.isView(v)) ||
          (v.constructor &&
           /^(Uint|Int|Float|Big)[A-Za-z0-9]*Array$/
             .test(v.constructor.name || "") &&
           typeof v.length === "number" &&
           typeof v.byteLength === "number")) {
        var viewName = (v.constructor && v.constructor.name) ||
          "TypedArray";
        var elems = [];
        var limit = Math.min(v.length, 16);
        for (var j = 0; j < limit; j++) {
          elems.push(String(v[j]));
        }
        if (v.length > limit) elems.push("...");
        seen.pop();
        return viewName + "(" + v.length + ")" +
          (elems.length
            ? " [ " + elems.join(", ") + " ]" : " []");
      }
      if (typeof G.ArrayBuffer === "function" &&
          v instanceof G.ArrayBuffer) {
        seen.pop();
        return "ArrayBuffer { byteLength: " +
          v.byteLength + " }";
      }
      if (Object.prototype.toString.call(v) ===
            "[object Error]" ||
          (typeof v.name === "string" &&
           typeof v.message === "string" &&
           typeof v.stack === "string")) {
        seen.pop();
        var errText = v.name + ": " + v.message;
        // Top-level Error keeps its stack (browsers show it
        // for console.error(err)): React/Next log the caught
        // error object, and name:message alone hid which
        // API was missing on DDG/X (2026-12-22). Nested
        // errors stay one-line so objects don't explode.
        // QuickJS stacks are frames-only; tok-js stacks may
        // repeat the message line — drop that duplicate.
        if (!nested && typeof v.stack === "string" &&
            v.stack.indexOf("\n") >= 0) {
          var stack = v.stack;
          if (stack.indexOf(errText) === 0) {
            stack = stack.slice(errText.length)
              .replace(/^\n/, "");
          }
          if (stack) errText += "\n" + stack;
        }
        return errText;
      }
      var keys = Object.keys(v);
      var tag = v[Symbol.toStringTag];
      if (!keys.length) {
        seen.pop();
        return tag && tag !== "Object"
          ? "[object " + tag + "]" : "{}";
      }
      var pairs = keys.map(function (key) {
        var val;
        try {
          val = formatValue(v[key], true, depth + 1, seen);
        } catch (e) {
          val = "[Thrown]";
        }
        var shownKey = /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(key)
          ? key : quoteString(key);
        return shownKey + ": " + val;
      });
      out = "{ " + pairs.join(", ") + " }";
      if (tag && tag !== "Object") out = tag + " " + out;
      seen.pop();
      return out;
    }
    function formatArgs(args) {
      var list = Array.prototype.slice.call(args);
      if (!list.length) return "";
      var first = list[0];
      if (typeof first === "string" && list.length > 1 &&
          first.indexOf("%") >= 0) {
        var idx = 1;
        var text = first.replace(
          /%([sdifoOc%])/g,
          function (match, code) {
            if (code === "%") return "%";
            if (idx >= list.length) return match;
            var arg = list[idx++];
            if (code === "s") return String(arg);
            if (code === "d" || code === "i") {
              return String(Math.trunc(Number(arg)));
            }
            if (code === "f") return String(Number(arg));
            if (code === "c") return "";
            return formatValue(arg, false, 0, []);
          });
        var rest = list.slice(idx).map(function (arg) {
          return formatValue(arg, false, 0, []);
        });
        return rest.length
          ? text + " " + rest.join(" ") : text;
      }
      return list.map(function (arg) {
        return formatValue(arg, false, 0, []);
      }).join(" ");
    }
    function labelOf(value) {
      return value === undefined ? "default" : String(value);
    }
    function nowMs() {
      if (G.performance &&
          typeof G.performance.now === "function") {
        return G.performance.now();
      }
      return Date.now();
    }
    function renderTable(data, columnsArg) {
      var columns = [];
      var rows = [];
      function cellText(v) {
        return v === undefined ? ""
          : formatValue(v, false, 0, []);
      }
      if (Array.isArray(data)) {
        var hasValues = false;
        data.forEach(function (entry) {
          if (entry && typeof entry === "object" &&
              !Array.isArray(entry)) {
            Object.keys(entry).forEach(function (key) {
              if (columns.indexOf(key) < 0) {
                columns.push(key);
              }
            });
          } else {
            hasValues = true;
          }
        });
        if (Array.isArray(columnsArg) && columnsArg.length) {
          columns = columnsArg.map(String);
          hasValues = false;
        } else if (hasValues &&
                   columns.indexOf("Values") < 0) {
          columns.push("Values");
        }
        data.forEach(function (entry, i) {
          var cells = columns.map(function (col) {
            if (entry && typeof entry === "object" &&
                !Array.isArray(entry)) {
              return cellText(entry[col]);
            }
            return col === "Values" ? cellText(entry) : "";
          });
          rows.push([String(i), cells]);
        });
      } else if (data && typeof data === "object") {
        columns = ["Value"];
        Object.keys(data).forEach(function (key) {
          rows.push([key, [cellText(data[key])]]);
        });
      } else {
        return formatValue(data, false, 0, []);
      }
      var header = ["(index)"].concat(columns);
      var widths = header.map(function (h) { return h.length; });
      rows.forEach(function (row) {
        widths[0] = Math.max(widths[0], row[0].length);
        row[1].forEach(function (cell, j) {
          widths[j + 1] = Math.max(widths[j + 1],
            cell.length);
        });
      });
      function pad(s, w) {
        while (s.length < w) s += " ";
        return s;
      }
      var lines = [header.map(function (h, j) {
        return pad(h, widths[j]);
      }).join(" | ")];
      rows.forEach(function (row) {
        var cells = [pad(row[0], widths[0])];
        row[1].forEach(function (cell, j) {
          cells.push(pad(cell, widths[j + 1]));
        });
        lines.push(cells.join(" | "));
      });
      return lines.join("\n");
    }
    var methods = {};
    ["log", "info", "warn", "error", "debug"].forEach(
      function (level) {
        methods[level] = function () {
          emit(level, formatArgs(arguments));
        };
      });
    methods.trace = function () {
      var text = formatArgs(arguments);
      emit("log", text ? "Trace: " + text : "Trace");
    };
    methods.assert = function (condition) {
      if (condition) return;
      var rest = Array.prototype.slice.call(arguments, 1);
      var detail = formatArgs(rest);
      emit("error", detail
        ? "Assertion failed: " + detail
        : "Assertion failed");
    };
    methods.count = function (label) {
      var key = labelOf(label);
      var n = (consoleState.counts[key] || 0) + 1;
      consoleState.counts[key] = n;
      emit("log", key + ": " + n);
    };
    methods.countReset = function (label) {
      var key = labelOf(label);
      delete consoleState.counts[key];
      emit("log", key + ": 0");
    };
    methods.time = function (label) {
      var key = labelOf(label);
      if (key in consoleState.timers) {
        emit("warn", "Timer '" + key + "' already exists");
        return;
      }
      consoleState.timers[key] = nowMs();
    };
    function timeLine(label, rest, end) {
      var key = labelOf(label);
      if (!(key in consoleState.timers)) {
        emit("warn", "Timer '" + key + "' does not exist");
        return;
      }
      var ms = nowMs() - consoleState.timers[key];
      if (end) delete consoleState.timers[key];
      var extra = formatArgs(rest);
      var msText = String(Math.round(ms * 1000) / 1000);
      emit("log", key + ": " + msText + " ms" +
        (extra ? " " + extra : ""));
    }
    methods.timeLog = function (label) {
      timeLine(label,
        Array.prototype.slice.call(arguments, 1), false);
    };
    methods.timeEnd = function (label) {
      timeLine(label, [], true);
    };
    methods.dir = function (value) {
      var rendered = null;
      try {
        var json = JSON.stringify(value, null, 2);
        if (typeof json === "string") rendered = json;
      } catch (e) { rendered = null; }
      emit("log", rendered !== null ? rendered
        : formatValue(value, false, 0, []));
    };
    methods.dirxml = function () {
      emit("log", formatArgs(arguments));
    };
    methods.table = function (data, columns) {
      emit("log", renderTable(data, columns));
    };
    function groupImpl(collapsed) {
      return function () {
        var label = formatArgs(arguments);
        var shown = collapsed && label
          ? label + " (collapsed)" : label;
        if (shown) emit("log", shown);
        consoleState.groupDepth++;
      };
    }
    methods.group = groupImpl(false);
    methods.groupCollapsed = groupImpl(true);
    methods.groupEnd = function () {
      if (consoleState.groupDepth > 0) {
        consoleState.groupDepth--;
      }
    };
    methods.clear = function () {};
    methods.profile = function () {};
    methods.profileEnd = function () {};
    methods.timeStamp = function () {};
    var LENGTHS = {
      log: 0, info: 0, warn: 0, error: 0, debug: 0,
      trace: 0, assert: 0, count: 0, countReset: 0,
      time: 0, timeLog: 0, timeEnd: 0, dir: 1,
      dirxml: 0, table: 0, group: 0, groupCollapsed: 0,
      groupEnd: 0, clear: 0, profile: 0, profileEnd: 0,
      timeStamp: 0
    };
    Object.keys(methods).forEach(function (name) {
      var fn = methods[name];
      try {
        Object.defineProperty(fn, "name", { value: name });
      } catch (e) { /* ignore */ }
      try {
        Object.defineProperty(fn, "length",
          { value: LENGTHS[name] });
      } catch (e) { /* ignore */ }
      Object.defineProperty(native, name, {
        value: fn, writable: true, configurable: true,
        enumerable: true
      });
    });
    var consoleProto = Object.create(Object.prototype);
    setTag(consoleProto, "console");
    try {
      Object.setPrototypeOf(native, consoleProto);
    } catch (e) { /* ignore */ }
    Object.defineProperty(native, "__plutoConsoleFamily", {
      value: true, configurable: true
    });
  })();

  // ---------- MessageEvent / ErrorEvent ----------
  // Fields as prototype accessors over a hidden slot (the
  // dom_core_family.js event shape, re-applied here so
  // worker realms — which skip dom_core — get it too).
  var eventSlots = new WeakMap();
  function defineEventFields(iface, fields) {
    var ctor = G[iface];
    if (typeof ctor !== "function" || !ctor.prototype) return;
    try {
      Object.setPrototypeOf(ctor.prototype, EventProto);
    } catch (e) { /* ignore */ }
    if (typeof G.Event === "function") {
      try { Object.setPrototypeOf(ctor, G.Event); }
      catch (e) { /* ignore */ }
    }
    fields.forEach(function (spec) {
      var name = spec[0], fallback = spec[1];
      var existing = Object.getOwnPropertyDescriptor(
        ctor.prototype, name);
      if (existing && existing.get &&
          existing.get.__plutoEventField) return;
      var get = function () {
        if (!this || typeof this !== "object" ||
            !(this instanceof ctor)) {
          throw brandError(iface, name);
        }
        var slot = eventSlots.get(this);
        if (slot && name in slot) return slot[name];
        // Own-property fallback: native dispatch in some
        // realms assigns before the accessor existed.
        var own = Object.getOwnPropertyDescriptor(this, name);
        if (own && "value" in own) return own.value;
        return fallback;
      };
      get.__plutoEventField = true;
      try {
        Object.defineProperty(get, "name",
          { value: "get " + name });
      } catch (e) { /* ignore */ }
      Object.defineProperty(ctor.prototype, name, {
        get: get,
        set: function (value) {
          if (!this || typeof this !== "object") return;
          var slot = eventSlots.get(this);
          if (!slot) {
            slot = {};
            eventSlots.set(this, slot);
          }
          if (name === "ports" && Array.isArray(value)) {
            value = Object.freeze(value.slice());
          }
          slot[name] = value;
        },
        configurable: true, enumerable: true
      });
    });
    normalizeCtor(iface, 1);
    normalizeMembers(ctor.prototype);
  }
  function wrapEventCtorIfLeaky(iface, fields) {
    var ctor = G[iface];
    if (typeof ctor !== "function" ||
        ctor.__plutoFamilyWrapped) return;
    var probe;
    try { probe = new ctor("probe"); } catch (e) { return; }
    if (!probe || Object.keys(probe).length === 0) return;
    var Native = ctor;
    var wrapper = function (type, init) {
      if (!this || !(this instanceof wrapper)) {
        throw new TypeError(iface +
          " constructor requires new");
      }
      var ev = new Native(type, init);
      var slot = {};
      fields.forEach(function (spec) {
        var name = spec[0];
        var desc = Object.getOwnPropertyDescriptor(ev, name);
        if (desc && "value" in desc) slot[name] = desc.value;
        // Native worker ctor ignores the init dict; apply
        // it here so both realms read the same fields.
        if (init && typeof init === "object" &&
            name in init) {
          slot[name] = name === "ports"
            ? Object.freeze((init.ports || []).slice())
            : init[name];
        }
      });
      var fieldNames = {};
      fields.forEach(function (spec) {
        fieldNames[spec[0]] = true;
      });
      Object.keys(ev).forEach(function (key) {
        var desc = Object.getOwnPropertyDescriptor(ev, key);
        try { delete ev[key]; } catch (e) { /* ignore */ }
        // Event core fields (type/bubbles/...) stay as
        // non-enumerable own data: native dispatch reads
        // them, Object.keys stays clean like tok-js.
        if (!fieldNames[key] && desc && "value" in desc) {
          try {
            Object.defineProperty(ev, key, {
              value: desc.value, writable: true,
              configurable: true, enumerable: false
            });
          } catch (e) { /* ignore */ }
        }
      });
      eventSlots.set(ev, slot);
      var targetProto = (new.target &&
        new.target.prototype) || Native.prototype;
      if (Object.getPrototypeOf(ev) !== targetProto) {
        try { Object.setPrototypeOf(ev, targetProto); }
        catch (e) { /* ignore */ }
      }
      return ev;
    };
    wrapper.prototype = Native.prototype;
    try {
      Object.defineProperty(Native.prototype, "constructor",
        { value: wrapper, writable: true,
          configurable: true });
    } catch (e) { /* ignore */ }
    if (typeof G.Event === "function") {
      try { Object.setPrototypeOf(wrapper, G.Event); }
      catch (e) { /* ignore */ }
    }
    wrapper.__plutoFamilyWrapped = true;
    defGlobal(iface, wrapper);
  }
  defineEventFields("MessageEvent", [
    ["data", null], ["origin", ""], ["lastEventId", ""],
    ["source", null], ["ports", Object.freeze([])]
  ]);
  defineEventFields("ErrorEvent", [
    ["message", ""], ["filename", ""], ["lineno", 0],
    ["colno", 0], ["error", null]
  ]);
  wrapEventCtorIfLeaky("MessageEvent", [
    ["data", null], ["origin", ""], ["lastEventId", ""],
    ["source", null], ["ports", null]
  ]);
  wrapEventCtorIfLeaky("ErrorEvent", [
    ["message", ""], ["filename", ""], ["lineno", 0],
    ["colno", 0], ["error", null]
  ]);
  if (typeof G.MessageEvent === "function") {
    defMethod(G.MessageEvent.prototype, "initMessageEvent",
      function (type, bubbles, cancelable, data, origin,
                lastEventId, source, ports) {
        if (!this || !(this instanceof G.MessageEvent)) {
          throw brandError("MessageEvent", "initMessageEvent");
        }
        this.type = String(type);
        this.bubbles = !!bubbles;
        this.cancelable = !!cancelable;
        this.data = data === undefined ? null : data;
        this.origin = origin === undefined
          ? "" : String(origin);
        this.lastEventId = lastEventId === undefined
          ? "" : String(lastEventId);
        this.source = source === undefined ? null : source;
        this.ports = ports || [];
      }, 1);
  }
  if (typeof G.ErrorEvent === "function") {
    defMethod(G.ErrorEvent.prototype, "initErrorEvent",
      function (type, bubbles, cancelable, message,
                filename, lineno, colno, error) {
        if (!this || !(this instanceof G.ErrorEvent)) {
          throw brandError("ErrorEvent", "initErrorEvent");
        }
        this.type = String(type);
        this.bubbles = !!bubbles;
        this.cancelable = !!cancelable;
        this.message = message === undefined
          ? "" : String(message);
        this.filename = filename === undefined
          ? "" : String(filename);
        this.lineno = Number(lineno) || 0;
        this.colno = Number(colno) || 0;
        this.error = error === undefined ? null : error;
      }, 1);
  }

  // ---------- MessagePort / MessageChannel /
  // BroadcastChannel ----------
  // Family-owned in both engines (native delivery timing
  // and own-key leaks diverged): microtask delivery,
  // structured-clone payloads, transfer list honoured for
  // ArrayBuffers where the clone codec supports it.
  function cloneForPost(iface, data, transfer) {
    var cloned;
    try {
      if (transfer && transfer.length) {
        cloned = G.structuredClone(data,
          { transfer: transfer });
      } else {
        cloned = G.structuredClone(data);
      }
    } catch (e) {
      if (e && e.name === "DataCloneError" &&
          transfer && transfer.length) {
        // House clone codec cannot transfer (both engines
        // throw "Transfer is not supported"): clone plain
        // and detach ArrayBuffers by hand where possible.
        try {
          cloned = G.structuredClone(data);
        } catch (e2) {
          throw domError("DataCloneError",
            "Failed to execute 'postMessage' on '" + iface +
            "': The object could not be cloned.");
        }
        if (typeof G.__plutoDetachTransfers ===
            "function") {
          try {
            G.__plutoDetachTransfers(transfer);
          } catch (err) { /* keep */ }
        } else {
          transfer.forEach(function (item) {
            if (typeof G.ArrayBuffer === "function" &&
                item instanceof G.ArrayBuffer &&
                typeof item.transfer === "function") {
              try { item.transfer(); }
              catch (err) { /* keep */ }
            }
          });
        }
        return cloned;
      }
      throw domError("DataCloneError",
        "Failed to execute 'postMessage' on '" + iface +
        "': The object could not be cloned.");
    }
    return cloned;
  }
  function transferListOf(options) {
    if (Array.isArray(options)) return options;
    if (options && typeof options === "object" &&
        Array.isArray(options.transfer)) {
      return options.transfer;
    }
    return [];
  }

  var portSlots = new WeakMap();
  var MessagePortProto = Object.create(EventTargetProto);
  var MessagePortCtor = illegalCtor("MessagePort",
    MessagePortProto);
  function makePort() {
    var port = Object.create(MessagePortProto);
    var slot = {
      peer: null, started: false, queue: [], closed: false,
      listeners: makeListeners(), onHandlerSet: null
    };
    slot.onHandlerSet = function (type, fn) {
      if (type === "message" && typeof fn === "function") {
        startPort(port);
      }
    };
    portSlots.set(port, slot);
    return port;
  }
  function deliverPort(port, data) {
    var slot = portSlots.get(port);
    if (!slot || slot.closed) return;
    if (!slot.started) {
      slot.queue.push(data);
      return;
    }
    var event = new G.MessageEvent("message", { data: data });
    listenerFire(port, slot.listeners, event);
  }
  function startPort(port) {
    var slot = portSlots.get(port);
    if (!slot || slot.started || slot.closed) return;
    slot.started = true;
    var queued = slot.queue.splice(0);
    queued.forEach(function (data) {
      G.queueMicrotask(function () {
        deliverPort(port, data);
      });
    });
  }
  defineListenerSurface(MessagePortProto, "MessagePort",
    function (self) { return portSlots.get(self); },
    ["message", "messageerror"]);
  defMethod(MessagePortProto, "postMessage",
    function (data, options) {
      var slot = portSlots.get(this);
      if (!slot) throw brandError("MessagePort", "postMessage");
      if (slot.closed || !slot.peer) return;
      var cloned = cloneForPost("MessagePort", data,
        transferListOf(options));
      var peer = slot.peer;
      G.queueMicrotask(function () {
        deliverPort(peer, cloned);
      });
    }, 1);
  defMethod(MessagePortProto, "start", function () {
    if (!portSlots.get(this)) {
      throw brandError("MessagePort", "start");
    }
    startPort(this);
  }, 0);
  defMethod(MessagePortProto, "close", function () {
    var slot = portSlots.get(this);
    if (!slot) throw brandError("MessagePort", "close");
    slot.closed = true;
    slot.queue.length = 0;
  }, 0);
  defGlobal("MessagePort", MessagePortCtor);

  var channelSlots = new WeakMap();
  var MessageChannelProto = Object.create(Object.prototype);
  setTag(MessageChannelProto, "MessageChannel");
  var MessageChannelCtor = function MessageChannel() {
    requireNew(this, MessageChannelCtor, "MessageChannel");
    var channel = this;
    var port1 = makePort();
    var port2 = makePort();
    portSlots.get(port1).peer = port2;
    portSlots.get(port2).peer = port1;
    channelSlots.set(channel, { port1: port1, port2: port2 });
    return channel;
  };
  MessageChannelCtor.prototype = MessageChannelProto;
  Object.defineProperty(MessageChannelProto, "constructor", {
    value: MessageChannelCtor, writable: true,
    configurable: true
  });
  ["port1", "port2"].forEach(function (name) {
    defGetter(MessageChannelProto, name, function () {
      var slot = channelSlots.get(this);
      if (!slot) throw brandError("MessageChannel", name);
      return slot[name];
    });
  });
  defGlobal("MessageChannel", MessageChannelCtor);

  var broadcastSlots = new WeakMap();
  var broadcastRegistry = {}; // name -> [channel]
  var broadcastNextObjectId = 1;
  // Host-bus bridge (record 182, merged): when a host hook
  // exists, postMessage publishes on the process bus and
  // delivery arrives as a task through the deliver hooks
  // below (cross-tab/worker/SW, sender skipped) instead of
  // same-realm microtask delivery. QuickJS installs
  // __pluto_bc_post (bindings/broadcast.rs); the tok-js
  // prelude installs __pluto_bc_post_tok (op 1100). Bare
  // realms keep the local path.
  function broadcastDeliver(name, data, origin, own,
                            sourceObject, isError) {
    var peers = (broadcastRegistry[name] || []).slice();
    peers.forEach(function (peer) {
      var peerSlot = broadcastSlots.get(peer);
      if (!peerSlot || peerSlot.closed) return;
      if (own && peerSlot.objectId === sourceObject) return;
      var event = new G.MessageEvent(
        isError ? "messageerror" : "message",
        { data: isError ? null : data, origin: origin });
      listenerFire(peer, peerSlot.listeners, event);
    });
  }
  G.__pluto_bc_deliver = broadcastDeliver;
  if (typeof G.__pluto_bc_post_tok === "function") {
    G.__plutoBcDeliver = function (payload) {
      var messages = (payload && payload.messages) || [];
      messages.forEach(function (message) {
        var data = null;
        var isError = false;
        try {
          data = G.__pluto_bc_revive_tok(message.data);
        } catch (e) { isError = true; }
        broadcastDeliver(message.name, data,
          message.origin, !!message.own,
          message.objectId, isError);
      });
    };
  }
  var BroadcastProto = Object.create(EventTargetProto);
  var BroadcastCtor = function BroadcastChannel(name) {
    requireNew(this, BroadcastCtor, "BroadcastChannel");
    if (arguments.length < 1) {
      throw new TypeError(
        "BroadcastChannel constructor: 1 argument required");
    }
    var channel = this;
    var key = String(name);
    broadcastSlots.set(channel, {
      name: key, closed: false, listeners: makeListeners(),
      objectId: broadcastNextObjectId++
    });
    var list = broadcastRegistry[key] ||
      (broadcastRegistry[key] = []);
    list.push(channel);
    if (typeof G.__pluto_bc_subscribe_tok === "function") {
      G.__pluto_bc_subscribe_tok();
    }
    return channel;
  };
  BroadcastCtor.prototype = BroadcastProto;
  Object.defineProperty(BroadcastProto, "constructor", {
    value: BroadcastCtor, writable: true, configurable: true
  });
  setTag(BroadcastProto, "BroadcastChannel");
  defineListenerSurface(BroadcastProto, "BroadcastChannel",
    function (self) { return broadcastSlots.get(self); },
    ["message", "messageerror"]);
  defGetter(BroadcastProto, "name", function () {
    var slot = broadcastSlots.get(this);
    if (!slot) throw brandError("BroadcastChannel", "name");
    return slot.name;
  });
  defMethod(BroadcastProto, "postMessage", function (data) {
    var slot = broadcastSlots.get(this);
    if (!slot) {
      throw brandError("BroadcastChannel", "postMessage");
    }
    if (slot.closed) {
      throw domError("InvalidStateError",
        "BroadcastChannel is closed");
    }
    var origin = "";
    try {
      origin = G.location ? String(G.location.origin || "")
        : "";
    } catch (e) { origin = ""; }
    // Clone once up front so an uncloneable payload
    // throws even with no peers listening.
    var firstClone = cloneForPost("BroadcastChannel", data,
      []);
    if (typeof G.__pluto_bc_post === "function") {
      G.__pluto_bc_post(slot.name, firstClone,
        slot.objectId);
      return;
    }
    if (typeof G.__pluto_bc_post_tok === "function") {
      G.__pluto_bc_post_tok(slot.name, firstClone,
        slot.objectId);
      return;
    }
    var peers = (broadcastRegistry[slot.name] || []).slice();
    var self = this;
    peers.forEach(function (peer) {
      if (peer === self) return;
      var peerSlot = broadcastSlots.get(peer);
      if (!peerSlot || peerSlot.closed) return;
      var cloned = cloneForPost("BroadcastChannel",
        firstClone, []);
      G.queueMicrotask(function () {
        if (peerSlot.closed) return;
        var event = new G.MessageEvent("message",
          { data: cloned, origin: origin });
        listenerFire(peer, peerSlot.listeners, event);
      });
    });
  }, 1);
  defMethod(BroadcastProto, "close", function () {
    var slot = broadcastSlots.get(this);
    if (!slot) throw brandError("BroadcastChannel", "close");
    slot.closed = true;
    var list = broadcastRegistry[slot.name] || [];
    var i = list.indexOf(this);
    if (i >= 0) list.splice(i, 1);
  }, 0);
  defGlobal("BroadcastChannel", BroadcastCtor);

  // ---------- Worker (page realm) ----------
  // Native ctor/proto stay (they own the thread/process);
  // finish shape and normalize postMessage options +
  // clone-error text. Instances keep their own on*
  // handler accessors from the native layer (both
  // engines); the prototype accessors below are the
  // WebIDL shape and brand-check fake receivers.
  if (typeof G.Worker === "function" && G.Worker.prototype) {
    var workerProto = G.Worker.prototype;
    try {
      Object.setPrototypeOf(workerProto, EventTargetProto);
    } catch (e) { /* ignore */ }
    setTag(workerProto, "Worker");
    var nativePost = workerProto.postMessage;
    if (typeof nativePost === "function" &&
        !nativePost.__plutoFamily) {
      var wrappedPost = function (data, options) {
        var transfer = transferListOf(options);
        try {
          if (transfer.length) {
            return nativePost.call(this, data, transfer);
          }
          if (options !== undefined &&
              !Array.isArray(options) &&
              !(options && typeof options === "object")) {
            return nativePost.call(this, data, options);
          }
          return nativePost.call(this, data);
        } catch (e) {
          if (e && e.name === "DataCloneError") {
            throw domError("DataCloneError",
              "Failed to execute 'postMessage' on 'Worker': " +
              "The object could not be cloned.");
          }
          throw e;
        }
      };
      wrappedPost.__plutoFamily = true;
      defMethod(workerProto, "postMessage", wrappedPost, 1);
    }
    if (typeof workerProto.terminate === "function") {
      try {
        Object.defineProperty(workerProto.terminate,
          "length", { value: 0 });
      } catch (e) { /* ignore */ }
    }
    var workerHandlers = new WeakMap();
    ["message", "messageerror", "error"].forEach(
      function (type) {
        if (Object.getOwnPropertyDescriptor(workerProto,
            "on" + type)) return;
        defAccessor(workerProto, "on" + type, function () {
          if (!this || !(this instanceof G.Worker)) {
            throw brandError("Worker", "on" + type);
          }
          var slot = workerHandlers.get(this);
          return slot && slot[type] ? slot[type] : null;
        }, function (fn) {
          if (!this || !(this instanceof G.Worker)) {
            throw brandError("Worker", "on" + type);
          }
          var slot = workerHandlers.get(this);
          if (!slot) {
            slot = {};
            workerHandlers.set(this, slot);
          }
          slot[type] = typeof fn === "function" ? fn : null;
        });
      });
    normalizeMembers(workerProto);
    // Subclassable wrapper: the native ctor returns its
    // own object, which tok-js subclassing discards in
    // favour of `this`; delegate on `this` in that case
    // so subclass instances keep working methods.
    var NativeWorker = G.Worker;
    var familyWorkerProto = Object.create(workerProto);
    setTag(familyWorkerProto, "Worker");
    var WorkerWrapper = function Worker(url, options) {
      if (!this || !(this instanceof WorkerWrapper)) {
        throw new TypeError("Worker constructor requires new");
      }
      var worker = new NativeWorker(url, options);
      var targetProto = (new.target &&
        new.target.prototype) || familyWorkerProto;
      if (Object.getPrototypeOf(this) === targetProto &&
          targetProto !== familyWorkerProto) {
        var self = this;
        ["postMessage", "terminate", "addEventListener",
         "removeEventListener", "dispatchEvent"].forEach(
          function (name) {
            Object.defineProperty(self, name, {
              value: function () {
                return worker[name].apply(worker, arguments);
              },
              writable: true, configurable: true
            });
          });
        ["message", "messageerror", "error"].forEach(
          function (type) {
            Object.defineProperty(self, "on" + type, {
              get: function () { return worker["on" + type]; },
              set: function (fn) {
                worker["on" + type] = fn;
              },
              configurable: true, enumerable: true
            });
          });
        return self;
      }
      try {
        Object.setPrototypeOf(worker, familyWorkerProto);
      } catch (e) { /* ignore */ }
      return worker;
    };
    WorkerWrapper.prototype = familyWorkerProto;
    Object.defineProperty(familyWorkerProto, "constructor", {
      value: WorkerWrapper, writable: true,
      configurable: true
    });
    if (typeof workerProto.postMessage === "function") {
      defMethod(familyWorkerProto, "postMessage",
        workerProto.postMessage, 1);
    }
    if (typeof workerProto.terminate === "function") {
      defMethod(familyWorkerProto, "terminate",
        workerProto.terminate, 0);
    }
    ["message", "messageerror", "error"].forEach(
      function (type) {
        var desc = Object.getOwnPropertyDescriptor(
          workerProto, "on" + type);
        if (desc && desc.get) {
          Object.defineProperty(familyWorkerProto,
            "on" + type, {
              get: desc.get, set: desc.set,
              configurable: true, enumerable: true
            });
        }
      });
    defGlobal("Worker", WorkerWrapper);
    normalizeCtor("Worker", 1);
    normalizeMembers(familyWorkerProto);
  }

  // ---------- ImageData / CanvasGradient /
  // CanvasPattern / TextMetrics / Path2D ----------
  // Shared by page and worker realms (all are
  // [Exposed=(Window,Worker)] except TextMetrics, which
  // the worker section deletes again).
  var imageDataSlots = new WeakMap();
  var ImageDataProto = Object.create(Object.prototype);
  function makeImageData(width, height, data, colorSpace,
                         proto) {
    var obj = Object.create(proto || ImageDataProto);
    imageDataSlots.set(obj, {
      width: width, height: height, data: data,
      colorSpace: colorSpace || "srgb"
    });
    return obj;
  }
  function imageDataSlot(self, member) {
    var slot = imageDataSlots.get(self);
    if (!slot) throw brandError("ImageData", member);
    return slot;
  }
  var ImageDataCtor = function ImageData(a, b, c, d) {
    requireNew(this, ImageDataCtor, "ImageData");
    var proto = (new.target && new.target.prototype) ||
      ImageDataProto;
    var settings = null;
    var width, height, data;
    if (a && typeof a === "object" &&
        (typeof G.Uint8ClampedArray === "function" &&
         a instanceof G.Uint8ClampedArray ||
         Array.isArray(a))) {
      data = a instanceof G.Uint8ClampedArray
        ? a : new G.Uint8ClampedArray(a);
      if (data.length % 4 !== 0) {
        throw domError("IndexSizeError",
          "ImageData: data length is not a multiple of 4");
      }
      width = Math.trunc(Number(b));
      if (!width || width < 0) {
        throw domError("IndexSizeError",
          "ImageData: width is zero");
      }
      if (typeof c === "object" && c !== null) {
        settings = c;
        height = data.length / 4 / width;
      } else if (c === undefined) {
        height = data.length / 4 / width;
      } else {
        height = Math.trunc(Number(c));
        settings = d;
      }
      if (!height || height < 0 ||
          Math.trunc(height) !== height ||
          width * height * 4 !== data.length) {
        throw domError("IndexSizeError",
          "ImageData: data length does not match dimensions");
      }
    } else {
      width = Math.abs(Math.trunc(Number(a)) || 0);
      height = Math.abs(Math.trunc(Number(b)) || 0);
      settings = c;
      if (!width || !height) {
        throw domError("IndexSizeError",
          "ImageData: width and height must be non-zero");
      }
      data = new G.Uint8ClampedArray(width * height * 4);
    }
    var colorSpace = "srgb";
    if (settings && typeof settings === "object" &&
        settings.colorSpace !== undefined) {
      colorSpace = String(settings.colorSpace);
      if (colorSpace !== "srgb" &&
          colorSpace !== "display-p3") {
        throw new TypeError(
          "ImageData: unsupported colorSpace '" +
          colorSpace + "'");
      }
    }
    imageDataSlots.set(this, {
      width: width, height: height, data: data,
      colorSpace: colorSpace
    });
    return this;
  };
  ImageDataCtor.prototype = ImageDataProto;
  Object.defineProperty(ImageDataProto, "constructor", {
    value: ImageDataCtor, writable: true, configurable: true
  });
  setTag(ImageDataProto, "ImageData");
  ["width", "height", "data", "colorSpace"].forEach(
    function (name) {
      defGetter(ImageDataProto, name, function () {
        return imageDataSlot(this, name)[name];
      });
    });
  defGlobal("ImageData", ImageDataCtor);
  normalizeCtor("ImageData", 2);

  var gradientSlots = new WeakMap();
  var GradientProto = Object.create(Object.prototype);
  var GradientCtor = illegalCtor("CanvasGradient",
    GradientProto);
  function adoptGradient(obj, nativeAdd) {
    if (!obj || typeof obj !== "object") return obj;
    if (gradientSlots.get(obj)) return obj;
    var add = nativeAdd || obj.addColorStop;
    gradientSlots.set(obj, { nativeAdd: add, stops: null });
    try { delete obj.addColorStop; } catch (e) { /* keep */ }
    try {
      Object.setPrototypeOf(obj, GradientProto);
    } catch (e) { /* ignore */ }
    return obj;
  }
  defMethod(GradientProto, "addColorStop",
    function (offset, color) {
      var slot = gradientSlots.get(this);
      if (!slot) {
        throw brandError("CanvasGradient", "addColorStop");
      }
      var off = Number(offset);
      if (!isFinite(off) || off < 0 || off > 1) {
        throw domError("IndexSizeError",
          "addColorStop: offset is outside [0, 1]");
      }
      if (slot.nativeAdd) {
        slot.nativeAdd.call(this, off, String(color));
      } else {
        if (!isValidColor(String(color))) {
          throw domError("SyntaxError",
            "addColorStop: the colour could not be parsed");
        }
        slot.stops.push([off, String(color)]);
      }
    }, 2);
  defGlobal("CanvasGradient", GradientCtor);

  var patternSlots = new WeakMap();
  var PatternProto = Object.create(Object.prototype);
  var PatternCtor = illegalCtor("CanvasPattern",
    PatternProto);
  // Adopt a native pattern object (Stage 5a2): capture its
  // own setTransform (the host raster call), then finish
  // the interface shape like adoptGradient.
  function adoptPattern(obj, info) {
    if (!obj || typeof obj !== "object") return obj;
    var existing = patternSlots.get(obj);
    if (existing) {
      if (info) {
        existing.image = info.image;
        existing.repetition = info.repetition;
      }
      return obj;
    }
    var nativeSet = typeof obj.setTransform === "function"
      ? obj.setTransform : null;
    patternSlots.set(obj, {
      image: info ? info.image : null,
      repetition: info ? info.repetition : "repeat",
      transform: null, nativeSetTransform: nativeSet
    });
    try { delete obj.setTransform; } catch (e) { /* keep */ }
    try {
      Object.setPrototypeOf(obj, PatternProto);
    } catch (e) { /* ignore */ }
    return obj;
  }
  defMethod(PatternProto, "setTransform", function (matrix) {
    var slot = patternSlots.get(this);
    if (!slot) throw brandError("CanvasPattern", "setTransform");
    slot.transform = matrix || null;
    if (slot.nativeSetTransform) {
      slot.nativeSetTransform.call(this, matrix || undefined);
    }
  }, 0);
  defGlobal("CanvasPattern", PatternCtor);

  var metricsSlots = new WeakMap();
  var TextMetricsProto = Object.create(Object.prototype);
  var TextMetricsCtor = illegalCtor("TextMetrics",
    TextMetricsProto);
  ["width", "actualBoundingBoxLeft",
   "actualBoundingBoxRight", "actualBoundingBoxAscent",
   "actualBoundingBoxDescent", "fontBoundingBoxAscent",
   "fontBoundingBoxDescent", "alphabeticBaseline",
   "hangingBaseline", "ideographicBaseline"].forEach(
    function (name) {
      defGetter(TextMetricsProto, name, function () {
        var slot = metricsSlots.get(this);
        if (!slot) throw brandError("TextMetrics", name);
        return slot[name];
      });
    });
  defGlobal("TextMetrics", TextMetricsCtor);

  // Path2D: recorded command list, replayed into the
  // host raster by fill/stroke/clip/isPointInPath.
  var pathSlots = new WeakMap();
  var Path2DProto = Object.create(Object.prototype);
  setTag(Path2DProto, "Path2D");
  function pathCommands(self, member) {
    var slot = pathSlots.get(self);
    if (!slot) throw brandError("Path2D", member);
    return slot.commands;
  }
  function parseSvgPath(text) {
    var commands = [];
    var tokens = String(text).match(
      /[MLHVCSQTAZmlhvcsqtaz]|-?\d*\.?\d+(?:e[-+]?\d+)?/g) || [];
    var i = 0, cmd = null, x = 0, y = 0, sx = 0, sy = 0;
    function num() {
      return i < tokens.length ? Number(tokens[i++]) : 0;
    }
    while (i < tokens.length) {
      if (/[A-Za-z]/.test(tokens[i])) cmd = tokens[i++];
      if (!cmd) break;
      var rel = cmd === cmd.toLowerCase();
      var up = cmd.toUpperCase();
      if (up === "Z") {
        commands.push(["closePath"]);
        x = sx; y = sy; cmd = null;
      } else if (up === "M" || up === "L") {
        var nx = num(), ny = num();
        if (rel) { nx += x; ny += y; }
        commands.push([up === "M" ? "moveTo" : "lineTo",
          nx, ny]);
        x = nx; y = ny;
        if (up === "M") { sx = x; sy = y; cmd = rel ? "l" : "L"; }
      } else if (up === "H") {
        var hx = num();
        if (rel) hx += x;
        commands.push(["lineTo", hx, y]);
        x = hx;
      } else if (up === "V") {
        var vy = num();
        if (rel) vy += y;
        commands.push(["lineTo", x, vy]);
        y = vy;
      } else if (up === "C") {
        var c1x = num(), c1y = num(), c2x = num(),
          c2y = num(), ex = num(), ey = num();
        if (rel) {
          c1x += x; c1y += y; c2x += x; c2y += y;
          ex += x; ey += y;
        }
        commands.push(["bezierCurveTo", c1x, c1y, c2x, c2y,
          ex, ey]);
        x = ex; y = ey;
      } else if (up === "Q") {
        var qx = num(), qy = num(), qex = num(), qey = num();
        if (rel) { qx += x; qy += y; qex += x; qey += y; }
        commands.push(["quadraticCurveTo", qx, qy, qex, qey]);
        x = qex; y = qey;
      } else if (up === "A") {
        var rx = num(), ry = num(), rot = num(),
          large = num(), sweep = num(), ax = num(), ay = num();
        if (rel) { ax += x; ay += y; }
        // Arc approximated as a line to the endpoint
        // (SVG arc geometry is out of scope here).
        commands.push(["lineTo", ax, ay]);
        x = ax; y = ay;
      } else if (up === "S" || up === "T") {
        var tx = num(), ty = num();
        if (up === "S") { num(); num(); }
        var tex = num(), tey = num();
        if (rel) { tx += x; ty += y; tex += x; tey += y; }
        commands.push(["lineTo", tex, tey]);
        x = tex; y = tey;
      } else {
        break;
      }
    }
    return commands;
  }
  var Path2DCtor = function Path2D(path) {
    requireNew(this, Path2DCtor, "Path2D");
    var obj = this;
    var commands = [];
    if (path !== undefined && path !== null) {
      if (typeof path === "string") {
        commands = parseSvgPath(path);
      } else if (pathSlots.get(path)) {
        commands = pathSlots.get(path).commands.slice();
      } else {
        throw new TypeError(
          "Path2D: argument is not a Path2D or string");
      }
    }
    pathSlots.set(obj, { commands: commands });
    return obj;
  };
  Path2DCtor.prototype = Path2DProto;
  Object.defineProperty(Path2DProto, "constructor", {
    value: Path2DCtor, writable: true, configurable: true
  });
  var PATH_METHODS = {
    moveTo: 2, lineTo: 2, quadraticCurveTo: 4,
    bezierCurveTo: 6, arc: 5, arcTo: 5, ellipse: 7,
    rect: 4, roundRect: 4
  };
  Object.keys(PATH_METHODS).forEach(function (name) {
    defMethod(Path2DProto, name, function () {
      var commands = pathCommands(this, name);
      var args = numericArgs(name, arguments,
        PATH_METHODS[name]);
      if (!args) return;
      if ((name === "arc" || name === "ellipse") &&
          (args[2] < 0 ||
           (name === "ellipse" && args[3] < 0))) {
        throw domError("IndexSizeError",
          name + ": radius is negative");
      }
      commands.push([name].concat(args));
    }, PATH_METHODS[name]);
  });
  defMethod(Path2DProto, "closePath", function () {
    pathCommands(this, "closePath").push(["closePath"]);
  }, 0);
  defMethod(Path2DProto, "addPath", function (path) {
    var commands = pathCommands(this, "addPath");
    var other = path && pathSlots.get(path);
    if (!other) {
      throw new TypeError("addPath: argument is not a Path2D");
    }
    other.commands.forEach(function (cmd) {
      commands.push(cmd.slice());
    });
  }, 1);
  defGlobal("Path2D", Path2DCtor);
  normalizeCtor("Path2D", 0);

  // Numeric argument validation shared by canvas + Path2D:
  // required count (TypeError), Number() conversion
  // (Symbol/BigInt throw), non-finite -> null (spec
  // no-op for canvas path/drawing methods).
  function numericArgs(name, args, required) {
    if (args.length < required) {
      throw new TypeError(name + ": " + required +
        " arguments required, but only " + args.length +
        " present");
    }
    var out = [];
    for (var i = 0; i < args.length; i++) {
      var n = Number(args[i]);
      if (!isFinite(n)) return null;
      out.push(n);
    }
    return out;
  }
  // Colour validation through a scratch canvas paint
  // round-trip is unavailable in worker realms; fall back
  // to a grammar check there. Page realms set the real
  // validator in the canvas section below.
  var isValidColor = function (text) {
    return /^#[0-9a-fA-F]{3,8}$/.test(text) ||
      /^(rgb|rgba|hsl|hsla)\(/.test(text) ||
      /^[a-zA-Z]+$/.test(text);
  };

  // ---------- HTMLCanvasElement /
  // CanvasRenderingContext2D (page realm) ----------
  var ctxSlots = new WeakMap();
  var canvasCtx = new WeakMap(); // canvas -> ctx
  function defaultCtxState() {
    return {
      globalAlpha: 1,
      globalCompositeOperation: "source-over",
      shadowColor: "rgba(0, 0, 0, 0)",
      shadowBlur: 0, shadowOffsetX: 0, shadowOffsetY: 0,
      miterLimit: 10,
      lineDash: [], lineDashOffset: 0,
      imageSmoothingEnabled: true,
      imageSmoothingQuality: "low",
      filter: "none", direction: "inherit",
      fillOverride: null, strokeOverride: null
    };
  }
  function ctxSlot(self, member) {
    var slot = ctxSlots.get(self);
    if (!slot) {
      throw brandError("CanvasRenderingContext2D", member);
    }
    return slot;
  }
  var CtxProto = Object.create(Object.prototype);
  var CtxCtor = illegalCtor("CanvasRenderingContext2D",
    CtxProto);

  function replayCommands(slot, commands) {
    commands.forEach(function (cmd) {
      var name = cmd[0];
      var args = cmd.slice(1);
      if (name === "arcTo") {
        arcToImpl(slot, args);
      } else if (name === "ellipse") {
        ellipseImpl(slot, args);
      } else if (name === "roundRect") {
        roundRectImpl(slot, args);
      } else if (slot.native[name]) {
        slot.native[name].apply(slot.ctx, args);
      }
    });
  }
  function recordPath(slot, name, args) {
    slot.path.push([name].concat(args));
    var end = null;
    if (name === "moveTo" || name === "lineTo") {
      end = [args[0], args[1]];
    } else if (name === "quadraticCurveTo") {
      end = [args[2], args[3]];
    } else if (name === "bezierCurveTo") {
      end = [args[4], args[5]];
    } else if (name === "arc") {
      end = [args[0] + args[2] * Math.cos(args[4]),
             args[1] + args[2] * Math.sin(args[4])];
    } else if (name === "rect" || name === "roundRect") {
      end = [args[0], args[1]];
    } else if (name === "closePath") {
      end = slot.subpathStart;
    }
    if (name === "moveTo" || name === "rect" ||
        name === "roundRect") {
      slot.subpathStart = end;
    }
    if (end) slot.currentPoint = end;
  }
  function arcToImpl(slot, a) {
    var p0 = slot.currentPoint;
    var x1 = a[0], y1 = a[1], x2 = a[2], y2 = a[3],
      r = a[4];
    if (!p0 || r === 0) {
      slot.native.lineTo.call(slot.ctx, x1, y1);
      slot.currentPoint = [x1, y1];
      return;
    }
    var v1x = p0[0] - x1, v1y = p0[1] - y1;
    var v2x = x2 - x1, v2y = y2 - y1;
    var l1 = Math.sqrt(v1x * v1x + v1y * v1y), l2 = Math.sqrt(v2x * v2x + v2y * v2y);
    if (!l1 || !l2) {
      slot.native.lineTo.call(slot.ctx, x1, y1);
      slot.currentPoint = [x1, y1];
      return;
    }
    var cos = (v1x * v2x + v1y * v2y) / (l1 * l2);
    cos = Math.max(-1, Math.min(1, cos));
    var angle = Math.acos(cos);
    if (angle === 0 || angle === Math.PI) {
      slot.native.lineTo.call(slot.ctx, x1, y1);
      slot.currentPoint = [x1, y1];
      return;
    }
    var dist = r / Math.tan(angle / 2);
    var t1x = x1 + v1x / l1 * dist,
      t1y = y1 + v1y / l1 * dist;
    var t2x = x1 + v2x / l2 * dist,
      t2y = y1 + v2y / l2 * dist;
    var cross = v1x * v2y - v1y * v2x;
    var ccw = cross > 0;
    // Centre: perpendicular from t1 at distance r.
    var nx = -v1y / l1, ny = v1x / l1;
    if (ccw) { nx = -nx; ny = -ny; }
    var cx = t1x + nx * r, cy = t1y + ny * r;
    slot.native.lineTo.call(slot.ctx, t1x, t1y);
    slot.native.arc.call(slot.ctx, cx, cy, r,
      Math.atan2(t1y - cy, t1x - cx),
      Math.atan2(t2y - cy, t2x - cx), ccw);
    slot.currentPoint = [t2x, t2y];
  }
  function ellipseImpl(slot, a) {
    var x = a[0], y = a[1], rx = a[2], ry = a[3],
      rotation = a[4], start = a[5], end = a[6],
      ccw = !!a[7];
    var sweep = end - start;
    if (!ccw && sweep < 0) {
      sweep += Math.PI * 2 *
        Math.ceil(-sweep / (Math.PI * 2));
    }
    if (ccw && sweep > 0) {
      sweep -= Math.PI * 2 *
        Math.ceil(sweep / (Math.PI * 2));
    }
    if (Math.abs(sweep) > Math.PI * 2) {
      sweep = (sweep < 0 ? -1 : 1) * Math.PI * 2;
    }
    var steps = 32;
    var cosR = Math.cos(rotation), sinR = Math.sin(rotation);
    for (var i = 0; i <= steps; i++) {
      var t = start + sweep * i / steps;
      var px = rx * Math.cos(t), py = ry * Math.sin(t);
      var wx = x + px * cosR - py * sinR;
      var wy = y + px * sinR + py * cosR;
      if (i === 0 && !slot.currentPoint) {
        slot.native.moveTo.call(slot.ctx, wx, wy);
      } else {
        slot.native.lineTo.call(slot.ctx, wx, wy);
      }
      slot.currentPoint = [wx, wy];
    }
  }
  function roundRectImpl(slot, a) {
    var x = a[0], y = a[1], w = a[2], h = a[3];
    var radii = a[4];
    var r = 0;
    if (Array.isArray(radii)) {
      r = Number(radii[0]) || 0;
    } else if (radii !== undefined) {
      r = Number(radii) || 0;
    }
    r = Math.max(0, Math.min(r, Math.abs(w) / 2,
      Math.abs(h) / 2));
    var x2 = x + w, y2 = y + h;
    slot.native.moveTo.call(slot.ctx, x + r, y);
    slot.native.lineTo.call(slot.ctx, x2 - r, y);
    slot.native.arc.call(slot.ctx, x2 - r, y + r, r,
      -Math.PI / 2, 0, false);
    slot.native.lineTo.call(slot.ctx, x2, y2 - r);
    slot.native.arc.call(slot.ctx, x2 - r, y2 - r, r,
      0, Math.PI / 2, false);
    slot.native.lineTo.call(slot.ctx, x + r, y2);
    slot.native.arc.call(slot.ctx, x + r, y2 - r, r,
      Math.PI / 2, Math.PI, false);
    slot.native.lineTo.call(slot.ctx, x, y + r);
    slot.native.arc.call(slot.ctx, x + r, y + r, r,
      Math.PI, Math.PI * 1.5, false);
    slot.native.closePath.call(slot.ctx);
    slot.currentPoint = [x + r, y];
    slot.subpathStart = [x + r, y];
  }
  // Flatten recorded commands to polygons (user space)
  // for isPointInPath / isPointInStroke.
  function flattenPath(commands) {
    var polys = [];
    var poly = null;
    var cur = null, start = null;
    function ensure() {
      if (!poly) { poly = []; polys.push(poly); }
    }
    commands.forEach(function (cmd) {
      var name = cmd[0], a = cmd.slice(1);
      if (name === "moveTo") {
        poly = [[a[0], a[1]]];
        polys.push(poly);
        cur = [a[0], a[1]]; start = cur;
      } else if (name === "lineTo") {
        ensure();
        poly.push([a[0], a[1]]);
        cur = [a[0], a[1]];
      } else if (name === "closePath") {
        if (poly && start) poly.push(start.slice());
        cur = start;
      } else if (name === "rect" || name === "roundRect") {
        poly = [[a[0], a[1]], [a[0] + a[2], a[1]],
          [a[0] + a[2], a[1] + a[3]], [a[0], a[1] + a[3]],
          [a[0], a[1]]];
        polys.push(poly);
        cur = [a[0], a[1]]; start = cur;
      } else if (name === "arc" || name === "ellipse") {
        ensure();
        var cx = a[0], cy = a[1];
        var rx = a[2], ry = name === "arc" ? a[2] : a[3];
        var rot = name === "arc" ? 0 : a[4];
        var s = name === "arc" ? a[3] : a[5];
        var e = name === "arc" ? a[4] : a[6];
        var ccw = name === "arc" ? !!a[5] : !!a[7];
        var sweep = e - s;
        if (!ccw && sweep < 0) sweep += Math.PI * 2;
        if (ccw && sweep > 0) sweep -= Math.PI * 2;
        var cosR = Math.cos(rot), sinR = Math.sin(rot);
        for (var i = 0; i <= 24; i++) {
          var t = s + sweep * i / 24;
          var px = rx * Math.cos(t), py = ry * Math.sin(t);
          var wx = cx + px * cosR - py * sinR;
          var wy = cy + px * sinR + py * cosR;
          poly.push([wx, wy]);
          cur = [wx, wy];
        }
      } else if (name === "quadraticCurveTo" ||
                 name === "bezierCurveTo") {
        ensure();
        var p0 = cur || [0, 0];
        var pts = name === "quadraticCurveTo"
          ? [p0, [a[0], a[1]], [a[2], a[3]]]
          : [p0, [a[0], a[1]], [a[2], a[3]], [a[4], a[5]]];
        for (var j = 1; j <= 16; j++) {
          var u = j / 16, v = 1 - u, px2, py2;
          if (pts.length === 3) {
            px2 = v * v * pts[0][0] + 2 * v * u * pts[1][0] +
              u * u * pts[2][0];
            py2 = v * v * pts[0][1] + 2 * v * u * pts[1][1] +
              u * u * pts[2][1];
          } else {
            px2 = v * v * v * pts[0][0] +
              3 * v * v * u * pts[1][0] +
              3 * v * u * u * pts[2][0] +
              u * u * u * pts[3][0];
            py2 = v * v * v * pts[0][1] +
              3 * v * v * u * pts[1][1] +
              3 * v * u * u * pts[2][1] +
              u * u * u * pts[3][1];
          }
          poly.push([px2, py2]);
          cur = [px2, py2];
        }
      } else if (name === "arcTo") {
        ensure();
        poly.push([a[0], a[1]]);
        cur = [a[0], a[1]];
      }
    });
    return polys;
  }
  function pointInPolys(polys, x, y, evenodd) {
    var winding = 0, crossings = 0;
    polys.forEach(function (poly) {
      for (var i = 0; i + 1 < poly.length; i++) {
        var x1 = poly[i][0], y1 = poly[i][1];
        var x2 = poly[i + 1][0], y2 = poly[i + 1][1];
        if (y1 <= y) {
          if (y2 > y &&
              (x2 - x1) * (y - y1) - (x - x1) * (y2 - y1) > 0) {
            winding++;
          }
        } else if (y2 <= y &&
            (x2 - x1) * (y - y1) - (x - x1) * (y2 - y1) < 0) {
          winding--;
        }
        if ((y1 > y) !== (y2 > y)) {
          var xi = x1 + (y - y1) / (y2 - y1) * (x2 - x1);
          if (x < xi) crossings++;
        }
      }
    });
    return evenodd ? crossings % 2 === 1 : winding !== 0;
  }
  function distToSegment(px, py, x1, y1, x2, y2) {
    var dx = x2 - x1, dy = y2 - y1;
    var len2 = dx * dx + dy * dy;
    var t = len2 ? ((px - x1) * dx + (py - y1) * dy) / len2
      : 0;
    t = Math.max(0, Math.min(1, t));
    var cx = x1 + t * dx, cy = y1 + t * dy;
    var ddx = px - cx, ddy = py - cy;
    return Math.sqrt(ddx * ddx + ddy * ddy);
  }

  // Ctx prototype surface. Every method delegates to the
  // captured native own method/accessor of the adopted
  // context object; family state rides the slot.
  (function defineCtxSurface() {
    function simple(name, length) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        slot.native[name].apply(this, arguments);
      }, length);
    }
    function rectMethod(name) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        var args = numericArgs(name, arguments, 4);
        if (!args) return;
        slot.native[name].apply(this, args);
      }, 4);
    }
    rectMethod("fillRect");
    rectMethod("clearRect");
    rectMethod("strokeRect");
    ["beginPath", "closePath"].forEach(function (name) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        if (name === "beginPath") {
          slot.path = [];
          slot.currentPoint = null;
          slot.subpathStart = null;
        } else {
          recordPath(slot, name, []);
        }
        slot.native[name].call(this);
      }, 0);
    });
    var PATH_CTX = {
      moveTo: 2, lineTo: 2, quadraticCurveTo: 4,
      bezierCurveTo: 6, rect: 4
    };
    Object.keys(PATH_CTX).forEach(function (name) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        var args = numericArgs(name, arguments,
          PATH_CTX[name]);
        if (!args) return;
        recordPath(slot, name, args);
        slot.native[name].apply(this, args);
      }, PATH_CTX[name]);
    });
    defMethod(CtxProto, "arc", function () {
      var slot = ctxSlot(this, "arc");
      var args = numericArgs("arc", arguments, 5);
      if (!args) return;
      if (args[2] < 0) {
        throw domError("IndexSizeError",
          "arc: radius is negative");
      }
      args[5] = !!arguments[5];
      recordPath(slot, "arc", args);
      slot.native.arc.apply(this, args);
    }, 5);
    defMethod(CtxProto, "arcTo", function () {
      var slot = ctxSlot(this, "arcTo");
      var args = numericArgs("arcTo", arguments, 5);
      if (!args) return;
      if (args[4] < 0) {
        throw domError("IndexSizeError",
          "arcTo: radius is negative");
      }
      recordPath(slot, "arcTo", args);
      arcToImpl(slot, args);
    }, 5);
    defMethod(CtxProto, "ellipse", function () {
      var slot = ctxSlot(this, "ellipse");
      var args = numericArgs("ellipse", arguments, 7);
      if (!args) return;
      if (args[2] < 0 || args[3] < 0) {
        throw domError("IndexSizeError",
          "ellipse: radius is negative");
      }
      args[7] = !!arguments[7];
      recordPath(slot, "ellipse", args);
      ellipseImpl(slot, args);
    }, 7);
    defMethod(CtxProto, "roundRect", function () {
      var slot = ctxSlot(this, "roundRect");
      var args = numericArgs("roundRect",
        Array.prototype.slice.call(arguments, 0, 4), 4);
      if (!args) return;
      args.push(arguments[4]);
      recordPath(slot, "roundRect", args);
      roundRectImpl(slot, args);
    }, 4);
    function paintMethod(name) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        var path = null, rule = "nonzero";
        for (var i = 0; i < arguments.length; i++) {
          var arg = arguments[i];
          if (arg && pathSlots.get(arg)) path = arg;
          else if (typeof arg === "string") rule = arg;
        }
        if (rule !== "nonzero" && rule !== "evenodd") {
          throw new TypeError(name +
            ": fill rule is not 'nonzero' or 'evenodd'");
        }
        if (!path) {
          if (name === "fill") {
            slot.native.fill.call(this, rule);
          } else {
            slot.native[name].call(this);
          }
          return;
        }
        var savedPath = slot.path;
        var savedPoint = slot.currentPoint;
        slot.native.beginPath.call(this);
        replayCommands(slot, pathSlots.get(path).commands);
        if (name === "fill") {
          slot.native.fill.call(this, rule);
        } else {
          slot.native[name].call(this);
        }
        slot.native.beginPath.call(this);
        replayCommands(slot, savedPath);
        slot.path = savedPath;
        slot.currentPoint = savedPoint;
      }, 0);
    }
    paintMethod("fill");
    paintMethod("stroke");
    paintMethod("clip");
    defMethod(CtxProto, "save", function () {
      var slot = ctxSlot(this, "save");
      slot.stateStack.push(JSON.parse(
        JSON.stringify(slot.state, function (k, v) {
          return k === "fillOverride" ||
            k === "strokeOverride" ? undefined : v;
        })));
      slot.stateStack[slot.stateStack.length - 1]
        .fillOverride = slot.state.fillOverride;
      slot.stateStack[slot.stateStack.length - 1]
        .strokeOverride = slot.state.strokeOverride;
      slot.native.save.call(this);
    }, 0);
    defMethod(CtxProto, "restore", function () {
      var slot = ctxSlot(this, "restore");
      if (slot.stateStack.length) {
        slot.state = slot.stateStack.pop();
      }
      slot.native.restore.call(this);
    }, 0);
    ["translate", "scale"].forEach(function (name) {
      defMethod(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        var args = numericArgs(name, arguments, 2);
        if (!args) return;
        slot.native[name].apply(this, args);
      }, 2);
    });
    defMethod(CtxProto, "rotate", function () {
      var slot = ctxSlot(this, "rotate");
      var args = numericArgs("rotate", arguments, 1);
      if (!args) return;
      slot.native.rotate.call(this, args[0]);
    }, 1);
    function matrixOf(value) {
      if (!value || typeof value !== "object") return null;
      var keys = ["a", "b", "c", "d", "e", "f"];
      var out = [];
      for (var i = 0; i < keys.length; i++) {
        var n = Number(value[keys[i]]);
        if (!isFinite(n)) return null;
        out.push(n);
      }
      return out;
    }
    defMethod(CtxProto, "setTransform", function () {
      var slot = ctxSlot(this, "setTransform");
      if (!arguments.length) {
        slot.native.resetTransform.call(this);
        return;
      }
      if (arguments.length === 1) {
        var m = matrixOf(arguments[0]);
        if (!m) {
          throw new TypeError(
            "setTransform: argument is not a DOMMatrix");
        }
        slot.native.setTransform.apply(this, m);
        return;
      }
      var args = numericArgs("setTransform", arguments, 6);
      if (!args) return;
      slot.native.setTransform.apply(this, args);
    }, 0);
    defMethod(CtxProto, "transform", function () {
      var slot = ctxSlot(this, "transform");
      var args = numericArgs("transform", arguments, 6);
      if (!args) return;
      var cur = slot.native.getTransform.call(this);
      var m = [cur.a, cur.b, cur.c, cur.d, cur.e, cur.f];
      slot.native.setTransform.call(this,
        m[0] * args[0] + m[2] * args[1],
        m[1] * args[0] + m[3] * args[1],
        m[0] * args[2] + m[2] * args[3],
        m[1] * args[2] + m[3] * args[3],
        m[0] * args[4] + m[2] * args[5] + m[4],
        m[1] * args[4] + m[3] * args[5] + m[5]);
    }, 6);
    simple("resetTransform", 0);
    defMethod(CtxProto, "getTransform", function () {
      var slot = ctxSlot(this, "getTransform");
      var m = slot.native.getTransform.call(this);
      var values = [m.a, m.b, m.c, m.d, m.e, m.f];
      if (typeof G.DOMMatrix === "function") {
        var matrix = null;
        try {
          matrix = new G.DOMMatrix(values);
        } catch (e) { matrix = null; }
        if (matrix) return matrix;
      }
      return { a: values[0], b: values[1], c: values[2],
        d: values[3], e: values[4], f: values[5] };
    }, 0);
    ["fillText", "strokeText"].forEach(function (name) {
      defMethod(CtxProto, name, function (text, x, y,
                                            maxWidth) {
        var slot = ctxSlot(this, name);
        if (arguments.length < 3) {
          throw new TypeError(name +
            ": 3 arguments required, but only " +
            arguments.length + " present");
        }
        var nx = Number(x), ny = Number(y);
        if (!isFinite(nx) || !isFinite(ny)) return;
        if (maxWidth !== undefined) {
          var mw = Number(maxWidth);
          if (!isFinite(mw) || mw <= 0) return;
          slot.native[name].call(this, String(text), nx, ny,
            mw);
        } else {
          slot.native[name].call(this, String(text), nx, ny);
        }
      }, 3);
    });
    defMethod(CtxProto, "measureText", function (text) {
      var slot = ctxSlot(this, "measureText");
      if (!arguments.length) {
        throw new TypeError(
          "measureText: 1 argument required, but only 0 present");
      }
      var native = slot.native.measureText.call(this,
        String(text));
      var width = native && typeof native.width === "number"
        ? native.width : 0;
      var font = "";
      try {
        font = slot.accessors.font.get.call(this);
      } catch (e) { font = ""; }
      var sizeMatch = /(\d+(?:\.\d+)?)px/.exec(
        String(font));
      var size = sizeMatch ? Number(sizeMatch[1]) : 10;
      var metrics = Object.create(TextMetricsProto);
      metricsSlots.set(metrics, {
        width: width,
        actualBoundingBoxLeft: 0,
        actualBoundingBoxRight: width,
        actualBoundingBoxAscent: size * 0.8,
        actualBoundingBoxDescent: size * 0.2,
        fontBoundingBoxAscent: size * 0.8,
        fontBoundingBoxDescent: size * 0.2,
        alphabeticBaseline: 0,
        hangingBaseline: size * 0.8,
        ideographicBaseline: -size * 0.2
      });
      return metrics;
    }, 1);
    defMethod(CtxProto, "createLinearGradient",
      function () {
        var slot = ctxSlot(this, "createLinearGradient");
        var args = numericArgs("createLinearGradient",
          arguments, 4);
        if (!args) {
          throw new TypeError(
            "createLinearGradient: arguments must be finite");
        }
        var grad = slot.native.createLinearGradient
          .apply(this, args);
        return adoptGradient(grad);
      }, 4);
    defMethod(CtxProto, "createRadialGradient",
      function () {
        var slot = ctxSlot(this, "createRadialGradient");
        var args = numericArgs("createRadialGradient",
          arguments, 6);
        if (!args) {
          throw new TypeError(
            "createRadialGradient: arguments must be finite");
        }
        if (args[2] < 0 || args[5] < 0) {
          throw domError("IndexSizeError",
            "createRadialGradient: radius is negative");
        }
        var grad = slot.native.createRadialGradient
          .apply(this, args);
        return adoptGradient(grad);
      }, 6);
    defMethod(CtxProto, "createConicGradient",
      function () {
        var slot = ctxSlot(this, "createConicGradient");
        var args = numericArgs("createConicGradient",
          arguments, 3);
        if (!args) {
          throw new TypeError(
            "createConicGradient: arguments must be finite");
        }
        var grad = slot.native.createConicGradient
          .apply(this, args);
        return adoptGradient(grad);
      }, 3);
    defMethod(CtxProto, "createPattern",
      function (image, repetition) {
        var slot = ctxSlot(this, "createPattern");
        if (!image || typeof image !== "object" ||
            !(image instanceof G.HTMLCanvasElement) &&
            !(typeof G.HTMLImageElement === "function" &&
              image instanceof G.HTMLImageElement)) {
          throw new TypeError(
            "createPattern: source is not an image or canvas");
        }
        var rep = repetition === null ||
          repetition === undefined
          ? "repeat" : String(repetition);
        if (["repeat", "repeat-x", "repeat-y", "no-repeat"]
            .indexOf(rep) < 0) {
          throw domError("SyntaxError",
            "createPattern: repetition '" + rep +
            "' is not valid");
        }
        if (slot.native.createPattern) {
          var native = slot.native.createPattern
            .call(this, image, rep);
          if (!native) return null;
          return adoptPattern(native,
            { image: image, repetition: rep });
        }
        var pattern = Object.create(PatternProto);
        patternSlots.set(pattern, {
          image: image, repetition: rep, transform: null,
          nativeSetTransform: null
        });
        return pattern;
      }, 2);
    defMethod(CtxProto, "drawImage", function () {
      var slot = ctxSlot(this, "drawImage");
      if (arguments.length !== 3 &&
          arguments.length !== 5 &&
          arguments.length !== 9) {
        throw new TypeError("drawImage: " +
          arguments.length +
          " arguments present; 3, 5, or 9 required");
      }
      var args = [arguments[0]];
      for (var i = 1; i < arguments.length; i++) {
        var n = Number(arguments[i]);
        if (!isFinite(n)) return;
        args.push(n);
      }
      slot.native.drawImage.apply(this, args);
    }, 1);
    defMethod(CtxProto, "createImageData", function (a, b) {
      ctxSlot(this, "createImageData");
      if (a && typeof a === "object") {
        var slot = imageDataSlots.get(a);
        var w = slot ? slot.width : Math.trunc(Number(a.width));
        var h = slot ? slot.height
          : Math.trunc(Number(a.height));
        return new ImageDataCtor(w, h);
      }
      var args = numericArgs("createImageData", arguments, 2);
      if (!args) {
        throw domError("IndexSizeError",
          "createImageData: dimensions must be finite");
      }
      return new ImageDataCtor(args[0], args[1]);
    }, 1);
    defMethod(CtxProto, "getImageData", function () {
      var slot = ctxSlot(this, "getImageData");
      var args = numericArgs("getImageData", arguments, 4);
      if (!args) {
        throw domError("IndexSizeError",
          "getImageData: arguments must be finite");
      }
      var x = Math.trunc(args[0]), y = Math.trunc(args[1]);
      var w = Math.trunc(args[2]), h = Math.trunc(args[3]);
      if (!w || !h) {
        throw domError("IndexSizeError",
          "getImageData: width and height must be non-zero");
      }
      if (w < 0) { x += w; w = -w; }
      if (h < 0) { y += h; h = -h; }
      var native = slot.native.getImageData.call(this,
        x, y, w, h);
      var data = native.data instanceof G.Uint8ClampedArray
        ? native.data
        : new G.Uint8ClampedArray(native.data);
      return makeImageData(native.width, native.height,
        data, "srgb");
    }, 4);
    defMethod(CtxProto, "putImageData", function () {
      var slot = ctxSlot(this, "putImageData");
      var imageData = arguments[0];
      if (!imageData || typeof imageData !== "object") {
        throw new TypeError(
          "putImageData: expected ImageData");
      }
      if (arguments.length < 3) {
        throw new TypeError("putImageData: 3 arguments " +
          "required, but only " + arguments.length +
          " present");
      }
      var dx = Number(arguments[1]), dy = Number(arguments[2]);
      if (!isFinite(dx) || !isFinite(dy)) return;
      var dataSlot = imageDataSlots.get(imageData);
      var width = dataSlot ? dataSlot.width
        : Math.trunc(Number(imageData.width)) || 0;
      var height = dataSlot ? dataSlot.height
        : Math.trunc(Number(imageData.height)) || 0;
      var data = dataSlot ? dataSlot.data : imageData.data;
      if (arguments.length >= 7) {
        // Dirty rect: crop in JS, then put at dx+dirtyX.
        var dirtyX = Math.trunc(Number(arguments[3])) || 0;
        var dirtyY = Math.trunc(Number(arguments[4])) || 0;
        var dirtyW = Math.trunc(Number(arguments[5])) || 0;
        var dirtyH = Math.trunc(Number(arguments[6])) || 0;
        if (dirtyW < 0) { dirtyX += dirtyW; dirtyW = -dirtyW; }
        if (dirtyH < 0) { dirtyY += dirtyH; dirtyH = -dirtyH; }
        var x0 = Math.max(0, dirtyX), y0 = Math.max(0, dirtyY);
        var x1 = Math.min(width, dirtyX + dirtyW);
        var y1 = Math.min(height, dirtyY + dirtyH);
        if (x1 <= x0 || y1 <= y0) return;
        var cropped = new G.Uint8ClampedArray(
          (x1 - x0) * (y1 - y0) * 4);
        for (var row = y0; row < y1; row++) {
          for (var col = x0; col < x1; col++) {
            var src = (row * width + col) * 4;
            var dst = ((row - y0) * (x1 - x0) +
              (col - x0)) * 4;
            for (var k = 0; k < 4; k++) {
              cropped[dst + k] = data[src + k];
            }
          }
        }
        slot.native.putImageData.call(this, {
          width: x1 - x0, height: y1 - y0, data: cropped
        }, dx + x0, dy + y0);
        return;
      }
      slot.native.putImageData.call(this, {
        width: width, height: height, data: data
      }, dx, dy);
    }, 3);
    defMethod(CtxProto, "isPointInPath", function () {
      var slot = ctxSlot(this, "isPointInPath");
      var path = null, rule = "nonzero", nums = [];
      for (var i = 0; i < arguments.length; i++) {
        var arg = arguments[i];
        if (arg && pathSlots.get(arg)) path = arg;
        else if (typeof arg === "string") rule = arg;
        else nums.push(Number(arg));
      }
      if (nums.length < 2) {
        throw new TypeError("isPointInPath: 2 arguments " +
          "required, but only " + nums.length + " present");
      }
      if (!isFinite(nums[0]) || !isFinite(nums[1])) {
        return false;
      }
      var commands = path
        ? pathSlots.get(path).commands : slot.path;
      return pointInPolys(flattenPath(commands),
        nums[0], nums[1], rule === "evenodd");
    }, 2);
    defMethod(CtxProto, "isPointInStroke", function () {
      var slot = ctxSlot(this, "isPointInStroke");
      var path = null, nums = [];
      for (var i = 0; i < arguments.length; i++) {
        var arg = arguments[i];
        if (arg && pathSlots.get(arg)) path = arg;
        else nums.push(Number(arg));
      }
      if (nums.length < 2) {
        throw new TypeError("isPointInStroke: 2 arguments " +
          "required, but only " + nums.length + " present");
      }
      if (!isFinite(nums[0]) || !isFinite(nums[1])) {
        return false;
      }
      var commands = path
        ? pathSlots.get(path).commands : slot.path;
      var half = 0.5;
      try {
        half = slot.accessors.lineWidth.get.call(this) / 2;
      } catch (e) { half = 0.5; }
      var polys = flattenPath(commands);
      for (var p = 0; p < polys.length; p++) {
        var poly = polys[p];
        for (var j = 0; j + 1 < poly.length; j++) {
          if (distToSegment(nums[0], nums[1],
              poly[j][0], poly[j][1],
              poly[j + 1][0], poly[j + 1][1]) <= half) {
            return true;
          }
        }
      }
      return false;
    }, 2);
    defMethod(CtxProto, "getLineDash", function () {
      var slot = ctxSlot(this, "getLineDash");
      if (slot.native.getLineDash) {
        return slot.native.getLineDash.call(this);
      }
      return slot.state.lineDash.slice();
    }, 0);
    defMethod(CtxProto, "setLineDash", function (segments) {
      var slot = ctxSlot(this, "setLineDash");
      if (!segments || typeof segments.length !== "number") {
        throw new TypeError(
          "setLineDash: argument is not a sequence");
      }
      var out = [];
      for (var i = 0; i < segments.length; i++) {
        var n = Number(segments[i]);
        if (!isFinite(n) || n < 0) {
          throw new TypeError(
            "setLineDash: segment lengths must be " +
            "non-negative and finite");
        }
        out.push(n);
      }
      if (out.length % 2 === 1) out = out.concat(out);
      slot.state.lineDash = out;
      if (slot.native.setLineDash) {
        slot.native.setLineDash.call(this, out.slice());
      }
    }, 1);
    defMethod(CtxProto, "getContextAttributes", function () {
      var slot = ctxSlot(this, "getContextAttributes");
      return {
        alpha: slot.attrs.alpha !== false,
        desynchronized: !!slot.attrs.desynchronized,
        colorSpace: "srgb",
        willReadFrequently: !!slot.attrs.willReadFrequently
      };
    }, 0);
    defMethod(CtxProto, "isContextLost", function () {
      ctxSlot(this, "isContextLost");
      return false;
    }, 0);
    defMethod(CtxProto, "reset", function () {
      var slot = ctxSlot(this, "reset");
      var canvas = slot.canvas;
      canvas.width = canvas.width;
      slot.state = defaultCtxState();
      slot.stateStack = [];
      slot.path = [];
      slot.currentPoint = null;
      slot.subpathStart = null;
    }, 0);

    // Accessors.
    defGetter(CtxProto, "canvas", function () {
      return ctxSlot(this, "canvas").canvas;
    });
    ["fillStyle", "strokeStyle"].forEach(function (name) {
      var overrideKey = name === "fillStyle"
        ? "fillOverride" : "strokeOverride";
      defAccessor(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        if (slot.state[overrideKey]) {
          return slot.state[overrideKey];
        }
        var value = slot.accessors[name].get.call(this);
        if (value && typeof value === "object") {
          if (patternSlots.get(value)) return value;
          if (gradientSlots.get(value)) return value;
          if (typeof value.addColorStop === "function") {
            return adoptGradient(value);
          }
          return adoptPattern(value);
        }
        return value;
      }, function (value) {
        var slot = ctxSlot(this, name);
        if (value && typeof value === "object") {
          if (gradientSlots.get(value) ||
              patternSlots.get(value)) {
            var gradSlot = gradientSlots.get(value);
            var patSlot = patternSlots.get(value);
            if ((gradSlot && gradSlot.nativeAdd) ||
                (patSlot && patSlot.nativeSetTransform)) {
              slot.state[overrideKey] = null;
              slot.accessors[name].set.call(this, value);
            } else {
              // No native paint behind it (fallback realm):
              // state-only override.
              slot.state[overrideKey] = value;
            }
            return;
          }
          return; // invalid paint object: ignored
        }
        var text = String(value);
        if (!isValidColor(text)) return;
        slot.state[overrideKey] = null;
        slot.accessors[name].set.call(this, text);
      });
    });
    defAccessor(CtxProto, "lineWidth", function () {
      var slot = ctxSlot(this, "lineWidth");
      return slot.accessors.lineWidth.get.call(this);
    }, function (value) {
      var slot = ctxSlot(this, "lineWidth");
      var n = Number(value);
      if (!isFinite(n) || n <= 0) return;
      slot.accessors.lineWidth.set.call(this, n);
    });
    var ENUM_ACCESSORS = {
      lineCap: ["butt", "round", "square"],
      lineJoin: ["miter", "round", "bevel"],
      textAlign: ["start", "end", "left", "right", "center"],
      textBaseline: ["alphabetic", "top", "hanging",
        "middle", "ideographic", "bottom"]
    };
    Object.keys(ENUM_ACCESSORS).forEach(function (name) {
      defAccessor(CtxProto, name, function () {
        var slot = ctxSlot(this, name);
        return slot.accessors[name].get.call(this);
      }, function (value) {
        var slot = ctxSlot(this, name);
        var text = String(value);
        if (ENUM_ACCESSORS[name].indexOf(text) < 0) return;
        slot.accessors[name].set.call(this, text);
      });
    });
    defAccessor(CtxProto, "font", function () {
      var slot = ctxSlot(this, "font");
      return slot.accessors.font.get.call(this);
    }, function (value) {
      var slot = ctxSlot(this, "font");
      var text = String(value);
      // Require a size token and a family (spec font
      // shorthand); invalid assignments are ignored.
      if (!/\d+(?:\.\d+)?(px|pt|em|rem|%)/.test(text) ||
          text.trim().split(/\s+/).length < 2) return;
      slot.accessors.font.set.call(this, text);
    });
    function stateAccessor(name, validate) {
      defAccessor(CtxProto, name, function () {
        return ctxSlot(this, name).state[name];
      }, function (value) {
        var slot = ctxSlot(this, name);
        var checked = validate(value, slot);
        if (checked === undefined) return;
        slot.state[name] = checked;
        // Stage 5a2: forward the validated value to the
        // native context so the raster applies it (the
        // family state above stays the readback mirror).
        var native = slot.accessors[name];
        if (native && native.set) {
          native.set.call(this, checked);
        }
      });
    }
    stateAccessor("globalAlpha", function (value) {
      var n = Number(value);
      return isFinite(n) && n >= 0 && n <= 1 ? n : undefined;
    });
    var COMPOSITE = ["source-over", "source-in",
      "source-out", "source-atop", "destination-over",
      "destination-in", "destination-out",
      "destination-atop", "lighter", "copy", "xor",
      "multiply", "screen", "overlay", "darken",
      "lighten", "color-dodge", "color-burn", "hard-light",
      "soft-light", "difference", "exclusion", "hue",
      "saturation", "color", "luminosity"];
    stateAccessor("globalCompositeOperation",
      function (value) {
        var text = String(value);
        return COMPOSITE.indexOf(text) >= 0
          ? text : undefined;
      });
    stateAccessor("shadowColor", function (value) {
      var text = String(value);
      return isValidColor(text) ? text : undefined;
    });
    ["shadowBlur", "shadowOffsetX", "shadowOffsetY",
     "lineDashOffset"].forEach(function (name) {
      stateAccessor(name, function (value) {
        var n = Number(value);
        if (!isFinite(n)) return undefined;
        if (name === "shadowBlur" && n < 0) return undefined;
        return n;
      });
    });
    stateAccessor("miterLimit", function (value) {
      var n = Number(value);
      return isFinite(n) && n > 0 ? n : undefined;
    });
    stateAccessor("imageSmoothingEnabled", function (value) {
      return !!value;
    });
    stateAccessor("imageSmoothingQuality", function (value) {
      var text = String(value);
      return ["low", "medium", "high"].indexOf(text) >= 0
        ? text : undefined;
    });
    // filter (Stage 5a2): only values the raster parser
    // accepts are stored/forwarded; url(…) /
    // drop-shadow(…) / unknown functions are ignored and
    // the previous filter stays, per spec invalid-value
    // behaviour.
    function isValidFilter(text) {
      var trimmed = text.trim();
      if (trimmed === "none") return true;
      if (!trimmed) return false;
      var rest = trimmed;
      var fns = ["blur", "brightness", "contrast",
        "grayscale", "sepia", "invert", "opacity",
        "saturate", "hue-rotate"];
      while (rest) {
        var open = rest.indexOf("(");
        if (open < 0) return false;
        var name = rest.slice(0, open).trim();
        if (fns.indexOf(name) < 0) return false;
        var close = rest.indexOf(")", open);
        if (close < 0) return false;
        var arg = rest.slice(open + 1, close).trim();
        if (name === "blur") {
          var len = arg.replace(/px$/, "").trim();
          if (len !== "" &&
              (!isFinite(Number(len)) || Number(len) < 0)) {
            return false;
          }
        } else if (name === "hue-rotate") {
          var deg = arg.replace(/(deg|rad|turn)$/, "")
            .trim();
          if (deg !== "" && !isFinite(Number(deg))) {
            return false;
          }
        } else if (arg !== "") {
          var amount = arg.replace(/%$/, "").trim();
          if (!isFinite(Number(amount))) return false;
        }
        rest = rest.slice(close + 1).trim();
      }
      return true;
    }
    stateAccessor("filter", function (value) {
      var text = String(value);
      return isValidFilter(text) ? text.trim() : undefined;
    });
    stateAccessor("direction", function (value) {
      var text = String(value);
      return ["ltr", "rtl", "inherit"].indexOf(text) >= 0
        ? text : undefined;
    });
  })();

  function adoptContext(ctx, canvas, attrs) {
    if (!ctx || typeof ctx !== "object") return ctx;
    if (ctxSlots.get(ctx)) return ctx;
    var native = {};
    var accessors = {};
    Object.getOwnPropertyNames(ctx).forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(ctx, name);
      if (!desc) return;
      if ("value" in desc && typeof desc.value === "function") {
        native[name] = desc.value;
      } else if (desc.get || desc.set) {
        accessors[name] = { get: desc.get, set: desc.set };
      }
      try { delete ctx[name]; } catch (e) { /* keep */ }
    });
    // tok-js ctx also carries globalAlpha/canvas own
    // accessors; family state supersedes both.
    var slot = {
      ctx: ctx, canvas: canvas, native: native,
      accessors: accessors, attrs: attrs || {},
      state: defaultCtxState(), stateStack: [],
      path: [], currentPoint: null, subpathStart: null
    };
    ctxSlots.set(ctx, slot);
    canvasCtx.set(canvas, ctx);
    try {
      Object.setPrototypeOf(ctx, CtxProto);
    } catch (e) { /* ignore */ }
    return ctx;
  }
  function resetCanvasFamilyState(canvas) {
    var ctx = canvasCtx.get(canvas);
    if (!ctx) return;
    var slot = ctxSlots.get(ctx);
    if (!slot) return;
    slot.state = defaultCtxState();
    slot.stateStack = [];
    slot.path = [];
    slot.currentPoint = null;
    slot.subpathStart = null;
  }

  if (typeof G.HTMLCanvasElement === "function") {
    (function installCanvas() {
      var canvasProto = G.HTMLCanvasElement.prototype;
      // Colour validator: native fillStyle round-trip on a
      // scratch context (the host owns the colour parser).
      // Lazy: at install time no DOM host is attached yet
      // in QuickJS, and the tok host can swap between
      // scripts, so (re)create the scratch on failure.
      var grammarColor = isValidColor;
      isValidColor = function (text) {
        try {
          var scratchFill = null;
          if (!scratchFill) {
            var scratch = G.document.createElement("canvas");
            var scratchCtx = scratch.getContext("2d");
            var adopted = scratchCtx &&
              ctxSlots.get(scratchCtx);
            var fillDesc = adopted
              ? adopted.accessors.fillStyle
              : scratchCtx &&
                Object.getOwnPropertyDescriptor(scratchCtx,
                  "fillStyle");
            if (!fillDesc || !fillDesc.get || !fillDesc.set) {
              return grammarColor(text);
            }
            scratchFill = { ctx: scratchCtx, desc: fillDesc };
          }
          scratchFill.desc.set.call(scratchFill.ctx, "#010203");
          var sentinel = scratchFill.desc.get
            .call(scratchFill.ctx);
          scratchFill.desc.set.call(scratchFill.ctx, text);
          var after = scratchFill.desc.get
            .call(scratchFill.ctx);
          if (after !== sentinel) return true;
          return /^#010203$/i.test(text.trim()) ||
            /^rgb\(\s*1\s*,\s*2\s*,\s*3\s*\)$/
              .test(text.trim());
        } catch (e) {
          return grammarColor(text);
        }
      };

      var nativeGetContext = canvasProto.getContext;
      if (typeof nativeGetContext === "function" &&
          !nativeGetContext.__plutoFamily) {
        var wrappedGetContext = function (kind, attrs) {
          var name;
          try { name = String(kind); } catch (e) { name = ""; }
          var result = nativeGetContext.call(this, kind,
            attrs);
          if (name === "2d" && result) {
            return adoptContext(result, this,
              attrs && typeof attrs === "object" ? attrs : {});
          }
          return result;
        };
        wrappedGetContext.__plutoFamily = true;
        defMethod(canvasProto, "getContext",
          wrappedGetContext, 1);
      }
      var nativeToDataURL = canvasProto.toDataURL;
      if (typeof nativeToDataURL === "function" &&
          !nativeToDataURL.__plutoFamily) {
        var wrappedToDataURL = function () {
          // Host encodes PNG only; type/quality accepted
          // and ignored (stated partial).
          return nativeToDataURL.call(this);
        };
        wrappedToDataURL.__plutoFamily = true;
        defMethod(canvasProto, "toDataURL",
          wrappedToDataURL, 0);
      }
      defMethod(canvasProto, "toBlob",
        function (callback, type, quality) {
          if (typeof callback !== "function") {
            throw new TypeError(
              "toBlob: callback is not a function");
          }
          var self = this;
          var url = null;
          var failed = null;
          try {
            url = nativeToDataURL.call(self);
          } catch (e) { failed = e; }
          G.queueMicrotask(function () {
            if (failed || !url) {
              callback(null);
              return;
            }
            var comma = url.indexOf(",");
            var binary = G.atob(url.slice(comma + 1));
            var bytes = new G.Uint8Array(binary.length);
            for (var i = 0; i < binary.length; i++) {
              bytes[i] = binary.charCodeAt(i);
            }
            callback(new G.Blob([bytes],
              { type: "image/png" }));
          });
        }, 1);
      ["width", "height"].forEach(function (name) {
        var desc = Object.getOwnPropertyDescriptor(
          canvasProto, name);
        if (!desc || !desc.get || !desc.set ||
            desc.get.__plutoFamily) return;
        var nativeGet = desc.get, nativeSet = desc.set;
        var get = function () {
          var value = Number(nativeGet.call(this));
          if (!isFinite(value) || value < 0) return 0;
          return Math.trunc(value);
        };
        get.__plutoFamily = true;
        defAccessor(canvasProto, name, get, function (value) {
          nativeSet.call(this, value);
          resetCanvasFamilyState(this);
        });
      });
      defGlobal("CanvasRenderingContext2D", CtxCtor);
      normalizeCtor("HTMLCanvasElement", 0);
      normalizeMembers(canvasProto);
    })();
  }

  // ---------- worker realm shape ----------
  // Runs immediately in QuickJS worker/SW realms (api178
  // realm flag / no document) and via
  // __plutoWorkerCanvasApply from the tok worker overlay
  // after it deletes the page globals.
  var workerApplied = false;
  function applyWorkerShape() {
    if (workerApplied) return;
    workerApplied = true;
    var isSw = typeof G.ServiceWorkerGlobalScope ===
      "function" &&
      typeof G.DedicatedWorkerGlobalScope !== "function";
    // Page-only canvas globals leave the worker realm;
    // ImageData / Path2D / CanvasGradient / CanvasPattern
    // are [Exposed=(Window,Worker)] and stay.
    ["HTMLCanvasElement", "CanvasRenderingContext2D",
     "TextMetrics", "Worker"].forEach(function (name) {
      try { delete G[name]; } catch (e) { /* ignore */ }
    });
    if (!isSw) {
      // QuickJS dedicated-worker realm has no native fetch
      // bindings, so Headers/Request/Response are absent
      // in both engines there (fetch itself is present);
      // noted partial. Service workers keep them: the tok
      // SW overlay builds Response objects internally.
      ["Headers", "Request", "Response"].forEach(
        function (name) {
          try { delete G[name]; } catch (e) { /* ignore */ }
        });
    }
    // WorkerGlobalScope -> EventTarget;
    // Dedicated/ServiceWorkerGlobalScope -> that.
    var wgsProto = Object.create(EventTargetProto);
    var WgsCtor = illegalCtor("WorkerGlobalScope", wgsProto);
    defGlobal("WorkerGlobalScope", WgsCtor);
    var scopeName = isSw ? "ServiceWorkerGlobalScope"
      : "DedicatedWorkerGlobalScope";
    var scopeProto = Object.create(wgsProto);
    setTag(scopeProto, scopeName);
    setTag(wgsProto, "WorkerGlobalScope");
    try {
      Object.defineProperty(G, Symbol.toStringTag, {
        value: scopeName, configurable: true
      });
    } catch (e) { /* ignore */ }
    var ScopeCtor = illegalCtor(scopeName, scopeProto);
    defGlobal(scopeName, ScopeCtor);
    [WgsCtor, ScopeCtor].forEach(function (ctor) {
      var base = fixHasInstance;
      void base;
      try {
        Object.defineProperty(ctor, Symbol.hasInstance, {
          value: function (instance) {
            if (instance === G) return true;
            if (!instance ||
                typeof instance !== "object") return false;
            var proto = this.prototype;
            var p = Object.getPrototypeOf(instance);
            var guard = 0;
            while (p && guard++ < 100) {
              if (p === proto) return true;
              p = Object.getPrototypeOf(p);
            }
            return false;
          },
          writable: true, configurable: true
        });
      } catch (e) { /* ignore */ }
    });
    try {
      Object.setPrototypeOf(G, scopeProto);
    } catch (e) { /* hasInstance above still answers */ }
    setTag(scopeProto, scopeName);
    // Scope members as prototype accessors delegating to
    // the globals the native layer installed.
    ["self", "name", "location", "navigator", "console",
     "performance", "origin"].forEach(function (name) {
      if (name === "origin" &&
          typeof G.origin === "undefined") return;
      var captured = G[name];
      try {
        Object.defineProperty(scopeProto, name, {
          get: function () {
            return name === "self" ? G : G[name] !== undefined
              ? G[name] : captured;
          },
          configurable: true, enumerable: true
        });
      } catch (e) { /* ignore */ }
    });
    ["postMessage", "close", "importScripts",
     "addEventListener", "removeEventListener",
     "dispatchEvent"].forEach(function (name) {
      if (typeof G[name] !== "function") return;
      var captured = G[name];
      defMethod(scopeProto, name, function () {
        return captured.apply(G, arguments);
      }, captured.length);
    });
    ["message", "messageerror", "error"].forEach(
      function (type) {
        var desc = Object.getOwnPropertyDescriptor(G,
          "on" + type);
        if (!desc || !desc.get) return;
        try {
          Object.defineProperty(scopeProto, "on" + type, {
            get: function () { return desc.get.call(G); },
            set: function (fn) { desc.set.call(G, fn); },
            configurable: true, enumerable: true
          });
        } catch (e) { /* ignore */ }
      });

    // WorkerNavigator / WorkerLocation adoption.
    if (G.navigator && typeof G.navigator === "object" &&
        !(typeof G.WorkerNavigator === "function" &&
          G.navigator instanceof G.WorkerNavigator)) {
      var navProto = Object.create(Object.prototype);
      var NavCtor = illegalCtor("WorkerNavigator", navProto);
      defGlobal("WorkerNavigator", NavCtor);
      try {
        Object.setPrototypeOf(G.navigator, navProto);
      } catch (e) { /* ignore */ }
    }
    if (G.location && typeof G.location === "object" &&
        !(typeof G.WorkerLocation === "function" &&
          G.location instanceof G.WorkerLocation)) {
      var locProto = Object.create(Object.prototype);
      var LocCtor = illegalCtor("WorkerLocation", locProto);
      defGlobal("WorkerLocation", LocCtor);
      var loc = G.location;
      var locValues = {};
      ["href", "origin", "protocol", "host", "hostname",
       "port", "pathname", "search", "hash"].forEach(
        function (name) {
          locValues[name] = loc[name];
          try { delete loc[name]; } catch (e) { /* keep */ }
          defGetter(locProto, name, function () {
            if (this !== loc) {
              throw brandError("WorkerLocation", name);
            }
            return locValues[name];
          });
        });
      try { delete loc.toString; } catch (e) { /* keep */ }
      defMethod(locProto, "toString", function () {
        if (this !== loc) {
          throw brandError("WorkerLocation", "toString");
        }
        return locValues.href;
      }, 0);
      try {
        Object.setPrototypeOf(loc, locProto);
      } catch (e) { /* ignore */ }
    }

    applyWorkerPerformance();
  }

  // Worker Performance shape for realms css_obs skipped
  // (QuickJS worker/SW): adopt the native timeline
  // (performance.js) behind R4-shaped interfaces.
  function applyWorkerPerformance() {
    var perf = G.performance;
    if (!perf || typeof perf.now !== "function") return;
    if (typeof G.Performance === "function" &&
        perf instanceof G.Performance) {
      return; // css_obs already shaped it (tok worker)
    }
    var native = {};
    Object.getOwnPropertyNames(perf).forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(perf, name);
      if (desc && "value" in desc) native[name] = desc.value;
      if (name.indexOf("__pluto") !== 0) {
        try { delete perf[name]; } catch (e) { /* keep */ }
      }
    });
    var PerformanceProto = Object.create(EventTargetProto);
    var PerformanceCtor = illegalCtor("Performance",
      PerformanceProto);
    defGlobal("Performance", PerformanceCtor);
    function perfBrand(self, member) {
      if (self !== perf) throw brandError("Performance",
        member);
    }
    var timeOrigin = typeof native.timeOrigin === "number"
      ? native.timeOrigin : Date.now() - native.now.call(perf);
    defGetter(PerformanceProto, "timeOrigin", function () {
      perfBrand(this, "timeOrigin");
      return timeOrigin;
    });
    defMethod(PerformanceProto, "now", function () {
      perfBrand(this, "now");
      return native.now.call(perf);
    }, 0);
    defMethod(PerformanceProto, "toJSON", function () {
      perfBrand(this, "toJSON");
      return { timeOrigin: timeOrigin };
    }, 0);

    var ENTRY_FIELDS = ["name", "entryType", "startTime",
      "duration"];
    var RESOURCE_FIELDS = ["initiatorType",
      "nextHopProtocol", "renderBlockingStatus",
      "workerStart", "redirectStart", "redirectEnd",
      "fetchStart", "domainLookupStart", "domainLookupEnd",
      "connectStart", "connectEnd", "secureConnectionStart",
      "requestStart", "responseStart", "responseEnd",
      "transferSize", "encodedBodySize", "decodedBodySize",
      "responseStatus"];
    var entryIfaces = {};
    function entryInterface(name, parent, fields,
                            constructable) {
      var proto = Object.create(parent
        ? entryIfaces[parent].proto : Object.prototype);
      var slots = new WeakMap();
      fields.forEach(function (field) {
        defGetter(proto, field, function () {
          var slot = slots.get(this);
          if (!slot) throw brandError(name, field);
          return slot[field];
        });
      });
      var ctor;
      if (constructable) {
        ctor = constructable(proto, slots);
        ctor.prototype = proto;
        Object.defineProperty(proto, "constructor", {
          value: ctor, writable: true, configurable: true
        });
        setTag(proto, name);
      } else {
        ctor = illegalCtor(name, proto);
      }
      if (parent) {
        try {
          Object.setPrototypeOf(ctor,
            entryIfaces[parent].ctor);
        } catch (e) { /* ignore */ }
      }
      defGlobal(name, ctor);
      var iface = {
        proto: proto, ctor: ctor, slots: slots,
        make: function (values) {
          var obj = Object.create(proto);
          slots.set(obj, values);
          return obj;
        }
      };
      entryIfaces[name] = iface;
      return iface;
    }
    entryInterface("PerformanceEntry", null, ENTRY_FIELDS,
      null);
    entryInterface("PerformanceMark", "PerformanceEntry",
      ["detail"], function (proto, slots) {
        return function PerformanceMark(name, options) {
          requireNew(this, G.PerformanceMark,
            "PerformanceMark");
          if (!arguments.length) {
            throw new TypeError(
              "PerformanceMark: 1 argument required");
          }
          var opts = options || {};
          var obj = this;
          slots.set(obj, {
            detail: opts.detail !== undefined
              ? opts.detail : null
          });
          entryIfaces.PerformanceEntry.slots.set(obj, {
            name: String(name), entryType: "mark",
            startTime: opts.startTime !== undefined
              ? Number(opts.startTime) : native.now.call(perf),
            duration: 0
          });
          return obj;
        };
      });
    entryInterface("PerformanceMeasure", "PerformanceEntry",
      ["detail"], null);
    entryInterface("PerformanceResourceTiming",
      "PerformanceEntry", RESOURCE_FIELDS, null);
    entryInterface("PerformanceNavigationTiming",
      "PerformanceResourceTiming",
      ["type", "redirectCount", "unloadEventStart",
       "unloadEventEnd", "domInteractive",
       "domContentLoadedEventStart",
       "domContentLoadedEventEnd", "domComplete",
       "loadEventStart", "loadEventEnd"], null);
    Object.keys(entryIfaces).forEach(function (name) {
      defMethod(entryIfaces[name].proto, "toJSON",
        function () {
          var out = {};
          var base = entryIfaces.PerformanceEntry.slots
            .get(this);
          if (!base) throw brandError(name, "toJSON");
          ENTRY_FIELDS.forEach(function (field) {
            out[field] = base[field];
          });
          var slot = entryIfaces[name].slots.get(this);
          if (slot) {
            Object.keys(slot).forEach(function (field) {
              out[field] = slot[field];
            });
          }
          return out;
        }, 0);
    });
    function convertEntry(entry) {
      if (!entry || typeof entry !== "object") return entry;
      if (entryIfaces.PerformanceEntry.slots.get(entry)) {
        return entry;
      }
      var type = entry.entryType;
      var ifaceName = type === "mark" ? "PerformanceMark"
        : type === "measure" ? "PerformanceMeasure"
        : type === "navigation"
          ? "PerformanceNavigationTiming"
          : type === "resource"
            ? "PerformanceResourceTiming"
            : "PerformanceEntry";
      var obj = Object.create(entryIfaces[ifaceName].proto);
      entryIfaces.PerformanceEntry.slots.set(obj, {
        name: entry.name, entryType: type,
        startTime: entry.startTime, duration: entry.duration
      });
      var extra = {};
      if (type === "mark" || type === "measure") {
        extra.detail = entry.detail !== undefined
          ? entry.detail : null;
      }
      if (type === "resource" || type === "navigation") {
        RESOURCE_FIELDS.forEach(function (field) {
          extra[field] = entry[field] !== undefined
            ? entry[field] : 0;
        });
        extra.initiatorType = entry.initiatorType || "";
        extra.nextHopProtocol = entry.nextHopProtocol || "";
        extra.renderBlockingStatus =
          entry.renderBlockingStatus || "non-blocking";
      }
      entryIfaces[ifaceName].slots.set(obj, extra);
      return obj;
    }
    function convertEntries(list) {
      return (list || []).map(convertEntry);
    }
    ["mark", "measure"].forEach(function (name) {
      if (typeof native[name] !== "function") return;
      defMethod(PerformanceProto, name, function () {
        perfBrand(this, name);
        return convertEntry(
          native[name].apply(perf, arguments));
      }, name === "mark" ? 1 : 1);
    });
    ["clearMarks", "clearMeasures", "clearResourceTimings",
     "setResourceTimingBufferSize"].forEach(function (name) {
      if (typeof native[name] !== "function") return;
      defMethod(PerformanceProto, name, function () {
        perfBrand(this, name);
        return native[name].apply(perf, arguments);
      }, name === "setResourceTimingBufferSize" ? 1 : 0);
    });
    ["getEntries", "getEntriesByType",
     "getEntriesByName"].forEach(function (name) {
      if (typeof native[name] !== "function") return;
      defMethod(PerformanceProto, name, function () {
        perfBrand(this, name);
        return convertEntries(
          native[name].apply(perf, arguments));
      }, name === "getEntries" ? 0 : 1);
    });
    try {
      Object.setPrototypeOf(perf, PerformanceProto);
    } catch (e) { /* ignore */ }

    // PerformanceObserver over the native observer.
    var NativeObserver = G.PerformanceObserver;
    if (typeof NativeObserver !== "function") return;
    var listSlots = new WeakMap();
    var ListProto = Object.create(Object.prototype);
    var ListCtor = illegalCtor(
      "PerformanceObserverEntryList", ListProto);
    defGlobal("PerformanceObserverEntryList", ListCtor);
    ["getEntries", "getEntriesByType",
     "getEntriesByName"].forEach(function (name) {
      defMethod(ListProto, name, function () {
        var entries = listSlots.get(this);
        if (!entries) {
          throw brandError("PerformanceObserverEntryList",
            name);
        }
        if (name === "getEntries") return entries.slice();
        if (name === "getEntriesByType") {
          var type = String(arguments[0]);
          return entries.filter(function (e) {
            return e.entryType === type;
          });
        }
        var entryName = String(arguments[0]);
        var entryType = arguments[1] === undefined
          ? null : String(arguments[1]);
        return entries.filter(function (e) {
          return e.name === entryName &&
            (entryType === null ||
             e.entryType === entryType);
        });
      }, name === "getEntries" ? 0 : 1);
    });
    var observerSlots = new WeakMap();
    var ObserverProto = Object.create(Object.prototype);
    setTag(ObserverProto, "PerformanceObserver");
    var ObserverCtor = function PerformanceObserver(cb) {
      requireNew(this, ObserverCtor, "PerformanceObserver");
      if (typeof cb !== "function") {
        throw new TypeError(
          "PerformanceObserver: callback is not a function");
      }
      var obj = this;
      var nativeObserver = new NativeObserver(
        function (list, observer) {
          var entries = convertEntries(
            list.getEntries ? list.getEntries() : []);
          var wrapped = Object.create(ListProto);
          listSlots.set(wrapped, entries);
          cb.call(obj, wrapped, obj);
        });
      observerSlots.set(obj, nativeObserver);
      return obj;
    };
    ObserverCtor.prototype = ObserverProto;
    Object.defineProperty(ObserverProto, "constructor", {
      value: ObserverCtor, writable: true, configurable: true
    });
    Object.defineProperty(ObserverCtor,
      "supportedEntryTypes", {
        get: function () {
          return Object.freeze(
            ["mark", "measure", "navigation", "resource"]);
        },
        configurable: true, enumerable: true
      });
    ["observe", "disconnect", "takeRecords"].forEach(
      function (name) {
        defMethod(ObserverProto, name, function () {
          var nativeObserver = observerSlots.get(this);
          if (!nativeObserver) {
            throw brandError("PerformanceObserver", name);
          }
          var result = nativeObserver[name]
            .apply(nativeObserver, arguments);
          return name === "takeRecords"
            ? convertEntries(result) : result;
        }, name === "observe" ? 1 : 0);
      });
    defGlobal("PerformanceObserver", ObserverCtor);
    normalizeCtor("PerformanceObserver", 1);
    normalizeCtor("PerformanceMark", 1);
  }

  Object.defineProperty(G, "__plutoWorkerCanvasApply", {
    value: applyWorkerShape, writable: true,
    configurable: true
  });
  var realmFlag = G.__pluto_realm;
  if (realmFlag === "worker" || realmFlag === "sw" ||
      (!hasDocument() &&
       typeof G.importScripts === "function")) {
    applyWorkerShape();
  }

  // ---------- reset (differential harness / navigation) --
  function resetWorkerCanvas() {
    resetConsoleState();
    broadcastRegistry = {};
  }
  Object.defineProperty(G, "__plutoResetWorkerCanvas", {
    value: resetWorkerCanvas, writable: true,
    configurable: true
  });
  if (typeof G.__plutoResetStageL === "function") {
    var originalReset = G.__plutoResetStageL;
    G.__plutoResetStageL = function () {
      resetWorkerCanvas();
      return originalReset.apply(this, arguments);
    };
  }

  // ---------- final shape normalisation ----------
  var CTOR_LENGTHS = {
    Worker: 1, MessageEvent: 1, ErrorEvent: 1,
    HTMLCanvasElement: 0, CanvasRenderingContext2D: 0,
    ImageData: 2, CanvasGradient: 0, CanvasPattern: 0,
    TextMetrics: 0, Path2D: 0, MessagePort: 0,
    MessageChannel: 0, BroadcastChannel: 1
  };
  Object.keys(CTOR_LENGTHS).forEach(function (name) {
    var ctor = normalizeCtor(name, CTOR_LENGTHS[name]);
    if (ctor && ctor.prototype) {
      normalizeMembers(ctor.prototype);
    }
  });
})();

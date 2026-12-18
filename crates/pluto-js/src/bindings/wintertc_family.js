// WinterTC tail interface shape (round RT2, Erin
// 2026-12-18 Node/Deno/Bun/React/WinterTC programme):
// URLPattern, CompressionStream / DecompressionStream,
// the BYOB trio (ReadableByteStreamController /
// ReadableStreamBYOBReader / ReadableStreamBYOBRequest),
// onunhandledrejection / onrejectionhandled handler props
// + PromiseRejectionEvent firing, DOMException instanceof
// Error, reportError / onerror semantics. This closes the
// Pluto-path ECMA-429 tail from tok-js
// docs/RUNTIME-COMPAT.md (37/43 interfaces; the remaining
// hole after RT2 is WebAssembly, RT3).
//
// ONE implementation, run verbatim in both engines (the
// xml_family.js / dom_core_family.js / css_obs_family.js /
// worker_canvas_family.js precedent): QuickJS installs it
// after worker_canvas_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude part 17
// (build.rs), and the tok worker overlay
// (tok/worker_prelude.js) re-invokes __plutoWintertcApply
// after it has turned the page realm into a worker realm
// (the overlay deletes onerror / the listener registry and
// installs its own, so the handler props re-apply there).
// RT1's CLI prelude (tok-js/runtime/prelude.js) is the port
// source for URLPattern / compression / BYOB honesty;
// Node 24 / Bun 1.4.4 are the shape oracle where QuickJS
// had no API at all.
//
// Known partials: URLPattern is the common-subset grammar
// (literals, :name, :name(regex), *, :name* / + / ?,
// {group} with modifier, backslash escapes; no nested-group
// prefix/suffix grammar beyond one level, no IDNA, pattern
// canonicalisation is the light touch documented inline);
// compression is buffered whole-stream (output bytes are a
// valid gzip/zlib/raw stream, chunk boundaries and ratio
// are not zlib's; inflate is full RFC 1951 incl. dynamic
// Huffman, deflate is fixed-Huffman LZ77); BYOB is real
// for JS-constructed { type: "bytes" } streams, host
// streams (fetch/Response/Blob bodies) still throw
// TypeError on getReader({ mode: "byob" }) — no host byte
// source exists to fill a caller view from; rejection
// event ordering inside a task is normalised to the
// observable outcome (QuickJS's tracker fires
// synchronously, tok-js at the microtask checkpoint; the
// QuickJS entry below defers + cancels on late attach so
// both match the spec outcome, intra-task log order can
// still differ); a manually dispatched ErrorEvent does not
// invoke onerror (reportError and host script-error
// reporting do); tok-js top-level script throws still do
// not call onerror (loop-callback throws do, RT2).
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
    setProto(ctor, proto);
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    setTag(proto, name);
    return ctor;
  }
  function defGetter(proto, prop, get) {
    Object.defineProperty(proto, prop, {
      get: get, enumerable: true, configurable: true
    });
  }
  function defMethod(proto, prop, fn) {
    Object.defineProperty(proto, prop, {
      value: fn, writable: true, enumerable: true,
      configurable: true
    });
  }
  function brand(map, obj, what) {
    var b = (obj && (typeof obj === "object" ||
      typeof obj === "function")) ? map.get(obj) : undefined;
    if (!b) throw new TypeError(what + ": illegal invocation");
    return b;
  }
  function setProto(ctor, proto) {
    // WebIDL constructor.prototype descriptor; tok-js
    // assignment alone leaves it enumerable/configurable.
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: true, enumerable: false,
        configurable: false
      });
    } catch (e) {
      try { ctor.prototype = proto; } catch (e2) {}
    }
  }
  function requireNew(self, ctor, name) {
    if (!(self instanceof ctor)) {
      throw new TypeError(
        "Failed to construct '" + name +
        "': Please use the 'new' operator");
    }
  }

  // ---------- DOMException instanceof Error ----------
  // Both engines shipped a DOMException whose prototype did
  // not chain to Error.prototype (instanceof Error was
  // false; Node/Bun/spec: true) and whose instances carried
  // enumerable own message/name/code. Wrap the existing
  // constructor (host throws construct through the global,
  // so they get the wrapped shape too): same prototype
  // object, re-chained onto Error.prototype, own props
  // redefined non-enumerable, legacy constants completed
  // (QuotaExceededError 22 was missing in both engines).
  var DOM_EXC_CODES = {
    IndexSizeError: 1, HierarchyRequestError: 3,
    WrongDocumentError: 4, InvalidCharacterError: 5,
    NoModificationAllowedError: 7, NotFoundError: 8,
    NotSupportedError: 9, InUseAttributeError: 10,
    InvalidStateError: 11, SyntaxError: 12,
    InvalidModificationError: 13, NamespaceError: 14,
    InvalidAccessError: 15, TypeMismatchError: 17,
    SecurityError: 18, NetworkError: 19, AbortError: 20,
    URLMismatchError: 21, QuotaExceededError: 22,
    TimeoutError: 23, InvalidNodeTypeError: 24,
    DataCloneError: 25
  };
  (function () {
    var Orig = G.DOMException;
    if (typeof Orig !== "function") return;
    var proto = Orig.prototype;
    try {
      Object.setPrototypeOf(proto, Error.prototype);
    } catch (e) { /* leave chain */ }
    setTag(proto, "DOMException");
    if (!("name" in proto)) proto.name = "Error";
    if (!("message" in proto)) proto.message = "";
    if (!("code" in proto)) proto.code = 0;
    var Wrapped = function DOMException(message, name) {
      if (!(this instanceof Wrapped)) {
        throw new TypeError(
          "Failed to construct 'DOMException': " +
          "Please use the 'new' operator");
      }
      var msg = message === undefined ? "" : String(message);
      var nm = name === undefined ? "Error" : String(name);
      // Initialise `this` directly (not a returned Orig
      // instance): tok-js derived-class super() ignores a
      // constructor return override, so subclass instances
      // would lose name/message/code.
      var inst = this;
      Object.defineProperty(inst, "message", {
        value: msg, writable: true, configurable: true,
        enumerable: false
      });
      Object.defineProperty(inst, "name", {
        value: nm, writable: true, configurable: true,
        enumerable: false
      });
      Object.defineProperty(inst, "code", {
        value: DOM_EXC_CODES[nm] || 0, writable: true,
        configurable: true, enumerable: false
      });
      return inst;
    };
    setProto(Wrapped, proto);
    Object.defineProperty(Wrapped, "length", { value: 0 });
    Object.defineProperty(proto, "constructor", {
      value: Wrapped, writable: true, configurable: true
    });
    Object.keys(DOM_EXC_CODES).forEach(function (nm) {
      var constName = nm.replace(/Error$/, "")
        .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
        .toUpperCase() + "_ERR";
      try {
        Object.defineProperty(Wrapped, constName, {
          value: DOM_EXC_CODES[nm], writable: true,
          configurable: true, enumerable: true
        });
      } catch (e) { /* read-only host constant */ }
      try {
        Object.defineProperty(proto, constName, {
          value: DOM_EXC_CODES[nm], writable: true,
          configurable: true, enumerable: true
        });
      } catch (e) { /* read-only host constant */ }
    });
    // Legacy constants with no modern name.
    [["DOMSTRING_SIZE_ERR", 2], ["NO_DATA_ALLOWED_ERR", 6],
     ["VALIDATION_ERR", 16]].forEach(function (pair) {
      try {
        Object.defineProperty(Wrapped, pair[0], {
          value: pair[1], writable: true,
          configurable: true, enumerable: true
        });
        Object.defineProperty(proto, pair[0], {
          value: pair[1], writable: true,
          configurable: true, enumerable: true
        });
      } catch (e) { /* read-only host constant */ }
    });
    // tok-js Error.prototype.toString is missing (String(e)
    // is "[object Error]"), so DOMException carries the
    // Error toString shape itself; behaviour matches
    // Node/Bun, own-vs-inherited is the stated partial.
    Object.defineProperty(proto, "toString", {
      value: function () {
        var name = this && this.name !== undefined
          ? String(this.name) : "Error";
        var message = this && this.message !== undefined
          ? String(this.message) : "";
        return message ? name + ": " + message : name;
      },
      writable: true, configurable: true, enumerable: false
    });
    defGlobal("DOMException", Wrapped);
  })();

  // ---------- PromiseRejectionEvent ----------
  // Fields as prototype accessors over a hidden slot (the
  // worker_canvas_family.js MessageEvent/ErrorEvent shape),
  // wrapping the existing constructor only if it leaks own
  // keys. The firing code below constructs these.
  var preSlots = new WeakMap();
  (function () {
    var ctor = G.PromiseRejectionEvent;
    if (typeof ctor !== "function" || !ctor.prototype) return;
    var fields = [["promise", null], ["reason", undefined]];
    if (typeof G.Event === "function") {
      try {
        Object.setPrototypeOf(ctor.prototype, G.Event.prototype);
      } catch (e) { /* ignore */ }
      try { Object.setPrototypeOf(ctor, G.Event); }
      catch (e) { /* ignore */ }
    }
    setTag(ctor.prototype, "PromiseRejectionEvent");
    try {
      Object.defineProperty(ctor, "length", { value: 1 });
    } catch (e) { /* ignore */ }
    fields.forEach(function (spec) {
      var name = spec[0], fallback = spec[1];
      Object.defineProperty(ctor.prototype, name, {
        get: function () {
          if (!this || typeof this !== "object" ||
              !(this instanceof ctor)) {
            throw new TypeError(
              "PromiseRejectionEvent.prototype." + name +
              ": illegal invocation");
          }
          var slot = preSlots.get(this);
          if (slot && name in slot) return slot[name];
          var own = Object.getOwnPropertyDescriptor(this, name);
          if (own && "value" in own) return own.value;
          return fallback;
        },
        set: function (value) {
          if (!this || typeof this !== "object") return;
          var slot = preSlots.get(this);
          if (!slot) {
            slot = {};
            preSlots.set(this, slot);
          }
          slot[name] = value;
        },
        enumerable: true, configurable: true
      });
    });
    var probe = null;
    try { probe = new ctor("probe"); } catch (e) { /* keep */ }
    if (!probe || Object.keys(probe).length === 0) return;
    var Native = ctor;
    var wrapper = function PromiseRejectionEvent(type, init) {
      if (!this || !(this instanceof wrapper)) {
        throw new TypeError(
          "PromiseRejectionEvent constructor requires new");
      }
      var ev = new Native(type, init);
      var slot = {};
      fields.forEach(function (spec) {
        var name = spec[0];
        var desc = Object.getOwnPropertyDescriptor(ev, name);
        if (desc && "value" in desc) slot[name] = desc.value;
        if (init && typeof init === "object" && name in init) {
          slot[name] = init[name];
        }
      });
      Object.keys(ev).forEach(function (key) {
        var desc = Object.getOwnPropertyDescriptor(ev, key);
        try { delete ev[key]; } catch (e) { /* ignore */ }
        if (key !== "promise" && key !== "reason" &&
            desc && "value" in desc) {
          try {
            Object.defineProperty(ev, key, {
              value: desc.value, writable: true,
              configurable: true, enumerable: false
            });
          } catch (e) { /* ignore */ }
        }
      });
      preSlots.set(ev, slot);
      var targetProto = (new.target && new.target.prototype) ||
        Native.prototype;
      if (Object.getPrototypeOf(ev) !== targetProto) {
        try { Object.setPrototypeOf(ev, targetProto); }
        catch (e) { /* ignore */ }
      }
      return ev;
    };
    setProto(wrapper, Native.prototype);
    Object.defineProperty(wrapper, "length", { value: 1 });
    try {
      Object.defineProperty(Native.prototype, "constructor", {
        value: wrapper, writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
    if (typeof G.Event === "function") {
      try { Object.setPrototypeOf(wrapper, G.Event); }
      catch (e) { /* ignore */ }
    }
    defGlobal("PromiseRejectionEvent", wrapper);
  })();

  // ---------- handler props + reportError ----------
  // onunhandledrejection / onrejectionhandled were missing
  // entirely (not even `in globalThis`); onerror existed as
  // a plain writable null that dispatchEvent/reportError
  // never invoked. One registry here: accessor props on the
  // global, firing = dispatchEvent for addEventListener
  // listeners + the handler prop (page onerror with the
  // five-argument signature, return true cancels; worker
  // onerror keeps the realm's own listener-backed accessor
  // and receives the ErrorEvent, per WorkerGlobalScope).
  var handlers = {
    error: null, unhandledrejection: null,
    rejectionhandled: null
  };
  function isWorkerRealm() {
    // QuickJS page realm: reading G.document before a DOM
    // host attaches throws (DomKey conversion) — that is a
    // page realm, not a worker.
    try {
      return typeof G.document === "undefined";
    } catch (e) {
      return false;
    }
  }
  function defineHandlerProp(type) {
    var prop = "on" + type;
    var existing = G[prop];
    if (typeof existing === "function" &&
        handlers[type] === null) {
      handlers[type] = existing;
    }
    try {
      Object.defineProperty(G, prop, {
        enumerable: true, configurable: true,
        get: function () { return handlers[type]; },
        set: function (fn) {
          handlers[type] =
            typeof fn === "function" ? fn : null;
        }
      });
    } catch (e) {
      // Non-configurable host prop (older QuickJS onerror):
      // firing reads handlers[type], so mirror assignment
      // is lost — keep the family alive regardless.
    }
  }
  function dispatchGlobal(event) {
    if (typeof G.dispatchEvent !== "function") return true;
    try { return G.dispatchEvent(event); }
    catch (e) { return true; }
  }
  // Fire a PromiseRejectionEvent at the global. Returns
  // true when preventDefault()ed (listener or handler).
  function fireRejection(type, reason, promise) {
    var Ctor = G.PromiseRejectionEvent;
    if (typeof Ctor !== "function") return false;
    var event = new Ctor(type, {
      promise: promise, reason: reason,
      cancelable: type === "unhandledrejection"
    });
    dispatchGlobal(event);
    var handler = handlers[type];
    if (typeof handler === "function") {
      try { handler.call(G, event); }
      catch (e) { /* reported by host loop, never fatal */ }
    }
    return !!event.defaultPrevented;
  }
  function reportErrorFn(error) {
    var message = error && error.message !== undefined
      ? String(error.message) : String(error);
    var event = null;
    if (typeof G.ErrorEvent === "function") {
      try {
        event = new G.ErrorEvent("error", {
          message: message, error: error, cancelable: true
        });
      } catch (e) { event = null; }
    }
    var canceled = false;
    if (event) {
      dispatchGlobal(event);
      canceled = !!event.defaultPrevented;
    }
    if (!canceled && !isWorkerRealm() &&
        typeof handlers.error === "function") {
      try {
        if (handlers.error.call(
              G, message, undefined, undefined, undefined,
              error) === true) {
          canceled = true;
        }
      } catch (e) { /* never fatal */ }
    }
    if (!canceled && G.console &&
        typeof G.console.error === "function") {
      G.console.error(error);
    }
  }
  Object.defineProperty(reportErrorFn, "name",
    { value: "reportError" });
  Object.defineProperty(reportErrorFn, "length",
    { value: 1 });
  // Host script-error reporting (tok loop callbacks; the
  // QuickJS host reads G.onerror directly): call the page
  // handler with the message, true = suppress the report.
  function callOnerror(message) {
    if (typeof handlers.error !== "function") return false;
    try {
      return handlers.error.call(
        G, String(message), undefined, undefined, undefined,
        undefined) === true;
    } catch (e) {
      return false;
    }
  }
  function applyHandlerProps() {
    defineHandlerProp("unhandledrejection");
    defineHandlerProp("rejectionhandled");
    if (!isWorkerRealm()) {
      defineHandlerProp("error");
    } else if (!("onerror" in G)) {
      defineHandlerProp("error");
    }
    defGlobal("reportError", reportErrorFn);
  }
  applyHandlerProps();
  // Tok worker overlay re-apply (page realm turned worker:
  // onerror/listeners were deleted + reinstalled there).
  defGlobal("__plutoWintertcApply", function () {
    applyHandlerProps();
  });
  defGlobal("__plutoCallOnerror", callOnerror);

  // ---------- rejection firing hooks ----------
  // tok-js engine hook (js.tok reportUnhandled/promiseThen,
  // RT1): called at the microtask checkpoint / late-handler
  // attach; truthy return = preventDefault()ed, so the
  // engine flags no unhandled error.
  defGlobal("__tokFireUnhandledRejection",
    function (reason, promise) {
      return fireRejection("unhandledrejection", reason,
        promise);
    });
  defGlobal("__tokFireRejectionHandled",
    function (reason, promise) {
      fireRejection("rejectionhandled", undefined, promise);
      return true;
    });
  // QuickJS host tracker entry (realm.rs): the tracker
  // fires synchronously at rejection, before a same-task
  // handler can attach. Defer the dispatch one macrotask
  // (the spec queues a task to notify); a handled
  // notification before then cancels it (the spec outcome
  // tok-js gets from its checkpoint), and
  // only a dispatched, unprevented event reports through
  // the host callback. A handled notification after
  // dispatch fires rejectionhandled.
  var pendingRejections = new WeakMap();
  defGlobal("__plutoFireRejection",
    function (reason, promise, handled, report) {
      if (!promise || typeof promise !== "object") return;
      if (handled) {
        var pending = pendingRejections.get(promise);
        if (pending && !pending.dispatched) {
          pending.cancelled = true;
          pendingRejections.delete(promise);
          return;
        }
        if (pending && pending.dispatched) {
          pendingRejections.delete(promise);
          fireRejection("rejectionhandled", undefined,
            promise);
        }
        return;
      }
      var entry = { cancelled: false, dispatched: false };
      pendingRejections.set(promise, entry);
      var defer = typeof G.setTimeout === "function"
        ? function (fn) { G.setTimeout(fn, 0); }
        : queueMicrotask;
      defer(function () {
        if (entry.cancelled) return;
        entry.dispatched = true;
        var prevented = fireRejection(
          "unhandledrejection", reason, promise);
        if (!prevented && typeof report === "function") {
          try { report(); } catch (e) { /* host sink */ }
        }
      });
    });

  // ---------- URLPattern ----------
  // Ported from RT1's CLI prelude implementation, adapted
  // to Pluto's URL global (no urlBrand: parts read off the
  // URL instance) and pinned to Node 24 readings: empty
  // pathname stays "", relative pathname resolves against
  // baseURL in the constructor only, protocol/search/hash
  // joints stripped, hostname lowercased, duplicate/empty
  // group names and unbalanced regex/groups are TypeError,
  // :name? / :name* fold a preceding "/" or "." separator
  // into the optional group.
  var urlPatternBrand = new WeakMap();
  var PATTERN_COMPONENTS = ["protocol", "username",
    "password", "hostname", "port", "pathname", "search",
    "hash"];
  function patternToRegex(pattern, component) {
    var groups = [];
    var seen = {};
    var regex = "^";
    var i = 0;
    var segmentChars = component === "pathname" ? "[^/]"
      : component === "hostname" ? "[^.]" : "[^/]";
    function fail() {
      throw new TypeError(
        "Failed to construct 'URLPattern': invalid pattern");
    }
    function readName() {
      var name = "";
      while (i < pattern.length &&
             /[A-Za-z0-9_$]/.test(pattern[i])) {
        name += pattern[i++];
      }
      return name;
    }
    function readRegex() {
      var depth = 0, start = i;
      while (i < pattern.length) {
        if (pattern[i] === "\\") { i += 2; continue; }
        if (pattern[i] === "(") depth++;
        else if (pattern[i] === ")") {
          depth--;
          if (depth === 0) { i++; break; }
        }
        i++;
      }
      if (depth !== 0) fail();
      return pattern.slice(start + 1, i - 1);
    }
    function modifier() {
      var ch = pattern[i];
      if (ch === "*" || ch === "+" || ch === "?") {
        i++;
        return ch;
      }
      return "";
    }
    function addGroup(name, inner, mod) {
      var groupName = name || String(groups.length);
      if (seen[groupName]) fail();
      seen[groupName] = true;
      groups.push(groupName);
      var capture = "(" + inner + ")";
      // Fold a preceding separator into an optional group:
      // /books/:id? matches /books as well as /books/3.
      var sep = "";
      if ((mod === "?" || mod === "*") &&
          (regex.endsWith("/") || regex.endsWith("\\."))) {
        if (regex.endsWith("\\.")) {
          sep = "\\.";
          regex = regex.slice(0, -2);
        } else {
          sep = "/";
          regex = regex.slice(0, -1);
        }
      }
      if (mod === "?") {
        regex += "(?:" + sep + capture + ")?";
      } else if (mod === "*") {
        regex += "(?:" + sep + capture + "(?:/.*)?)?";
      } else if (mod === "+") {
        regex += capture + "(?:/.*)?";
      } else {
        regex += capture;
      }
    }
    while (i < pattern.length) {
      var ch = pattern[i];
      if (ch === ":") {
        i++;
        var name = readName();
        if (!name && pattern[i] !== "(") fail();
        var inner = segmentChars + "+?";
        if (pattern[i] === "(") inner = readRegex();
        addGroup(name, inner, modifier());
      } else if (ch === "*") {
        i++;
        addGroup(null, ".*", "");
      } else if (ch === "{") {
        i++;
        var groupText = "";
        var depth = 1;
        while (i < pattern.length && depth > 0) {
          if (pattern[i] === "{") depth++;
          else if (pattern[i] === "}") {
            depth--;
            if (depth === 0) { i++; break; }
          }
          groupText += pattern[i++];
        }
        if (depth !== 0) fail();
        var sub = patternToRegex(groupText, component);
        var mod = modifier();
        var subRegex = sub.regex.slice(1, -1);
        sub.groups.forEach(function (g) {
          if (seen[g]) fail();
          seen[g] = true;
          groups.push(g);
        });
        if (mod === "?" || mod === "*") {
          regex += "(?:" + subRegex + ")" + mod;
        } else if (mod === "+") {
          regex += "(?:" + subRegex + ")+";
        } else {
          regex += subRegex;
        }
      } else if (ch === "(") {
        var innerRe = readRegex();
        addGroup(null, innerRe, modifier());
      } else if (ch === "\\") {
        i++;
        if (i < pattern.length) {
          regex += pattern[i++]
            .replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        }
      } else {
        regex += ch.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        i++;
      }
    }
    regex += "$";
    return { regex: regex, groups: groups };
  }
  function urlParts(url) {
    return {
      protocol: String(url.protocol).replace(/:$/, ""),
      username: url.username || "",
      password: url.password || "",
      hostname: url.hostname || "",
      port: url.port || "",
      pathname: url.pathname || "",
      search: String(url.search || "").replace(/^\?/, ""),
      hash: String(url.hash || "").replace(/^#/, "")
    };
  }
  function normalizePath(path) {
    var out = [];
    path.split("/").forEach(function (seg) {
      if (seg === ".") return;
      if (seg === "..") { out.pop(); return; }
      out.push(seg);
    });
    var joined = out.join("/");
    if (path.startsWith("/") && !joined.startsWith("/")) {
      joined = "/" + joined;
    }
    return joined;
  }
  function URLPattern(input, baseURL) {
    requireNew(this, URLPattern, "URLPattern");
    var init = {};
    if (input === undefined) {
      input = {};
    }
    if (typeof input === "string") {
      var rest = input;
      var hashIdx = rest.indexOf("#");
      if (hashIdx >= 0) {
        init.hash = rest.slice(hashIdx + 1);
        rest = rest.slice(0, hashIdx);
      }
      var queryIdx = rest.indexOf("?");
      if (queryIdx >= 0 && rest[queryIdx - 1] !== "}" &&
          !/[A-Za-z0-9_$]$/.test(rest.slice(0, queryIdx))) {
        init.search = rest.slice(queryIdx + 1);
        rest = rest.slice(0, queryIdx);
      }
      var schemeEnd = rest.indexOf("://");
      if (schemeEnd >= 0) {
        init.protocol = rest.slice(0, schemeEnd);
        rest = rest.slice(schemeEnd + 3);
        var slash = rest.indexOf("/");
        var authority = slash < 0 ? rest : rest.slice(0, slash);
        init.pathname = slash < 0 ? "" : rest.slice(slash);
        var at = authority.lastIndexOf("@");
        if (at >= 0) {
          var userinfo = authority.slice(0, at);
          authority = authority.slice(at + 1);
          var colon = userinfo.indexOf(":");
          init.username = colon < 0 ? userinfo
            : userinfo.slice(0, colon);
          init.password = colon < 0 ? ""
            : userinfo.slice(colon + 1);
        }
        var portColon = authority.lastIndexOf(":");
        if (portColon >= 0 && !authority.endsWith("]")) {
          init.hostname = authority.slice(0, portColon);
          init.port = authority.slice(portColon + 1);
        } else {
          init.hostname = authority;
        }
      } else if (/^[A-Za-z][A-Za-z0-9+.-]*:/.test(rest) &&
                 !rest.startsWith(":")) {
        var c = rest.indexOf(":");
        init.protocol = rest.slice(0, c);
        init.pathname = rest.slice(c + 1);
      } else {
        init.pathname = rest;
      }
      if (baseURL !== undefined) init.baseURL = String(baseURL);
    } else if (input !== null && typeof input === "object") {
      PATTERN_COMPONENTS.forEach(function (comp) {
        if (input[comp] !== undefined) {
          init[comp] = String(input[comp]);
        }
      });
      if (input.baseURL !== undefined) {
        init.baseURL = String(input.baseURL);
      }
      if (baseURL !== undefined) {
        throw new TypeError(
          "Failed to construct 'URLPattern': baseURL " +
          "argument not allowed with object input");
      }
    } else {
      throw new TypeError(
        "Failed to construct 'URLPattern': input must be " +
        "an object or a string");
    }
    if (init.baseURL !== undefined) {
      var base = null;
      try { base = new G.URL(init.baseURL); } catch (e) {}
      if (!base) {
        throw new TypeError(
          "Failed to construct 'URLPattern': invalid baseURL");
      }
      var defaults = urlParts(base);
      PATTERN_COMPONENTS.forEach(function (comp) {
        if (init[comp] === undefined) init[comp] = defaults[comp];
      });
      if (init.pathname && !init.pathname.startsWith("/") &&
          !init.pathname.startsWith("*") &&
          !init.pathname.startsWith("{") &&
          !init.pathname.startsWith(":") &&
          !init.pathname.startsWith("(")) {
        var dir = base.pathname.slice(
          0, base.pathname.lastIndexOf("/") + 1);
        init.pathname = normalizePath(dir + init.pathname);
      }
    }
    // Light canonicalisation (Node readings): strip joints,
    // lowercase protocol/hostname literals, encode spaces
    // in pathname literals.
    if (init.protocol !== undefined) {
      init.protocol = init.protocol.replace(/:$/, "");
      if (/^[A-Za-z0-9+.-]+$/.test(init.protocol)) {
        init.protocol = init.protocol.toLowerCase();
      }
    }
    if (init.search !== undefined) {
      init.search = init.search.replace(/^\?/, "");
    }
    if (init.hash !== undefined) {
      init.hash = init.hash.replace(/^#/, "");
    }
    if (init.hostname !== undefined &&
        /^[A-Za-z0-9.-]+$/.test(init.hostname)) {
      init.hostname = init.hostname.toLowerCase();
    }
    if (init.pathname !== undefined) {
      init.pathname = init.pathname.replace(/ /g, "%20");
    }
    var compiled = {};
    PATTERN_COMPONENTS.forEach(function (comp) {
      var pattern = init[comp] === undefined ? "*" : init[comp];
      var built = patternToRegex(pattern, comp);
      var re;
      try { re = new RegExp(built.regex); }
      catch (e) {
        throw new TypeError(
          "Failed to construct 'URLPattern': invalid pattern");
      }
      compiled[comp] = {
        pattern: pattern, groups: built.groups, regex: re
      };
    });
    urlPatternBrand.set(this, compiled);
  }
  var urlPatternProto = {};
  setProto(URLPattern, urlPatternProto);
  Object.defineProperty(URLPattern, "length", { value: 0 });
  Object.defineProperty(urlPatternProto, "constructor", {
    value: URLPattern, writable: true, configurable: true
  });
  setTag(urlPatternProto, "URLPattern");
  PATTERN_COMPONENTS.forEach(function (comp) {
    defGetter(urlPatternProto, comp, function () {
      return brand(urlPatternBrand, this,
        "URLPattern.prototype." + comp)[comp].pattern;
    });
  });
  function patternInputParts(input, baseURL) {
    if (input !== null && typeof input === "object" &&
        !(input instanceof G.URL)) {
      var parts = {
        protocol: "", username: "", password: "",
        hostname: "", port: "", pathname: "", search: "",
        hash: ""
      };
      PATTERN_COMPONENTS.forEach(function (comp) {
        if (input[comp] !== undefined) {
          parts[comp] = String(input[comp]);
        }
      });
      var baseArg = baseURL !== undefined ? baseURL
        : input.baseURL;
      if (baseArg !== undefined) {
        var base = new G.URL(String(baseArg));
        var defaults = urlParts(base);
        PATTERN_COMPONENTS.forEach(function (comp) {
          if (input[comp] === undefined) {
            parts[comp] = defaults[comp];
          }
        });
      }
      if (parts.protocol) {
        parts.protocol = parts.protocol.replace(/:$/, "");
      }
      if (parts.search) {
        parts.search = parts.search.replace(/^\?/, "");
      }
      if (parts.hash) {
        parts.hash = parts.hash.replace(/^#/, "");
      }
      return parts;
    }
    var url = input instanceof G.URL ? input
      : new G.URL(input, baseURL);
    return urlParts(url);
  }
  defMethod(urlPatternProto, "test", function (input, baseURL) {
    var compiled = brand(urlPatternBrand, this,
      "URLPattern.prototype.test");
    if (input === undefined) return false;
    var parts;
    try { parts = patternInputParts(input, baseURL); }
    catch (e) { return false; }
    return PATTERN_COMPONENTS.every(function (comp) {
      return compiled[comp].regex.test(parts[comp]);
    });
  });
  Object.defineProperty(urlPatternProto.test, "length",
    { value: 0 });
  defMethod(urlPatternProto, "exec", function (input, baseURL) {
    var compiled = brand(urlPatternBrand, this,
      "URLPattern.prototype.exec");
    if (input === undefined) return null;
    var parts;
    try { parts = patternInputParts(input, baseURL); }
    catch (e) { return null; }
    var result = {};
    for (var i = 0; i < PATTERN_COMPONENTS.length; i++) {
      var comp = PATTERN_COMPONENTS[i];
      var m = compiled[comp].regex.exec(parts[comp]);
      if (!m) return null;
      var groups = {};
      compiled[comp].groups.forEach(function (name, gi) {
        groups[name] = m[gi + 1];
      });
      result[comp] = { input: parts[comp], groups: groups };
    }
    result.inputs = baseURL !== undefined
      ? [input, baseURL] : [input];
    return result;
  });
  Object.defineProperty(urlPatternProto.exec, "length",
    { value: 0 });
  defGlobal("URLPattern", URLPattern);

  // ---------- CompressionStream / DecompressionStream ----------
  // Pure-JS codec (no host op exists in either Pluto realm
  // shape; flate2 lives in pluto-net, not pluto-js): full
  // RFC 1951 inflate (stored / fixed / dynamic Huffman),
  // fixed-Huffman LZ77 deflate, gzip (RFC 1952) and zlib
  // (RFC 1950) wrappers with CRC32/Adler32 verification on
  // decode. Buffered whole-stream like RT1: transform
  // collects, flush emits one chunk. Not a TransformStream
  // subclass (Node/Bun/spec shape): readable/writable are
  // prototype getters over a brand slot.
  var CRC_TABLE = null;
  function crc32(bytes) {
    if (!CRC_TABLE) {
      CRC_TABLE = [];
      for (var n = 0; n < 256; n++) {
        var c = n;
        for (var k = 0; k < 8; k++) {
          c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
        }
        CRC_TABLE[n] = c >>> 0;
      }
    }
    var crc = 0xffffffff;
    for (var i = 0; i < bytes.length; i++) {
      crc = CRC_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
    }
    return (crc ^ 0xffffffff) >>> 0;
  }
  function adler32(bytes) {
    var a = 1, b = 0;
    for (var i = 0; i < bytes.length; i++) {
      a = (a + bytes[i]) % 65521;
      b = (b + a) % 65521;
    }
    return ((b << 16) | a) >>> 0;
  }
  var LENGTH_BASE = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15,
    17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258];
  var LENGTH_EXTRA = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1,
    2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
  var DIST_BASE = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33,
    49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
  var DIST_EXTRA = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4,
    5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13];
  function inflateError() {
    throw new TypeError(
      "DecompressionStream: invalid compressed data");
  }
  function buildHuffman(lengths) {
    var counts = [];
    var i;
    for (i = 0; i < 16; i++) counts[i] = 0;
    for (i = 0; i < lengths.length; i++) {
      if (lengths[i]) counts[lengths[i]]++;
    }
    if (counts.every(function (c) { return c === 0; })) {
      return null;
    }
    var offsets = [0, 0];
    for (i = 1; i < 15; i++) {
      offsets[i + 1] = offsets[i] + counts[i];
    }
    var symbols = [];
    for (i = 0; i < lengths.length; i++) {
      if (lengths[i]) symbols[offsets[lengths[i]]++] = i;
    }
    return { counts: counts, symbols: symbols };
  }
  function inflateRaw(bytes, start) {
    var pos = start || 0;
    var bitBuf = 0, bitLen = 0;
    var out = [];
    function bits(need) {
      while (bitLen < need) {
        if (pos >= bytes.length) inflateError();
        bitBuf |= bytes[pos++] << bitLen;
        bitLen += 8;
      }
      var value = bitBuf & ((1 << need) - 1);
      bitBuf >>>= need;
      bitLen -= need;
      return value;
    }
    function decode(huff) {
      if (!huff) inflateError();
      var code = 0, first = 0, index = 0;
      for (var len = 1; len <= 15; len++) {
        code |= bits(1);
        var count = huff.counts[len];
        if (code - first < count) {
          return huff.symbols[index + (code - first)];
        }
        index += count;
        first = (first + count) << 1;
        code <<= 1;
      }
      inflateError();
    }
    var finalBlock = false;
    while (!finalBlock) {
      finalBlock = bits(1) === 1;
      var type = bits(2);
      if (type === 0) {
        // Stored: align to byte, LEN/NLEN, raw bytes.
        bitBuf = 0;
        bitLen = 0;
        if (pos + 4 > bytes.length) inflateError();
        var len = bytes[pos] | (bytes[pos + 1] << 8);
        var nlen = bytes[pos + 2] | (bytes[pos + 3] << 8);
        pos += 4;
        if ((len ^ 0xffff) !== nlen) inflateError();
        if (pos + len > bytes.length) inflateError();
        for (var i = 0; i < len; i++) out.push(bytes[pos++]);
      } else if (type === 1 || type === 2) {
        var litHuff, distHuff;
        if (type === 1) {
          var litLengths = [];
          var j;
          for (j = 0; j < 288; j++) {
            litLengths[j] = j < 144 ? 8 : j < 256 ? 9
              : j < 280 ? 7 : 8;
          }
          var distLengths = [];
          for (j = 0; j < 32; j++) distLengths[j] = 5;
          litHuff = buildHuffman(litLengths);
          distHuff = buildHuffman(distLengths);
        } else {
          var hlit = bits(5) + 257;
          var hdist = bits(5) + 1;
          var hclen = bits(4) + 4;
          var order = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5,
            11, 4, 12, 3, 13, 2, 14, 1, 15];
          var codeLengths = [];
          for (var q = 0; q < 19; q++) codeLengths[q] = 0;
          for (q = 0; q < hclen; q++) {
            codeLengths[order[q]] = bits(3);
          }
          var codeHuff = buildHuffman(codeLengths);
          var lengths = [];
          while (lengths.length < hlit + hdist) {
            var sym = decode(codeHuff);
            if (sym < 16) {
              lengths.push(sym);
            } else if (sym === 16) {
              if (!lengths.length) inflateError();
              var prev = lengths[lengths.length - 1];
              var repeat = 3 + bits(2);
              for (var r = 0; r < repeat; r++) {
                lengths.push(prev);
              }
            } else if (sym === 17) {
              var zeros = 3 + bits(3);
              for (var z = 0; z < zeros; z++) lengths.push(0);
            } else {
              var zeros18 = 11 + bits(7);
              for (var z2 = 0; z2 < zeros18; z2++) {
                lengths.push(0);
              }
            }
          }
          if (lengths.length > hlit + hdist) inflateError();
          litHuff = buildHuffman(lengths.slice(0, hlit));
          distHuff = buildHuffman(lengths.slice(hlit));
          if (!litHuff) inflateError();
        }
        for (;;) {
          var symbol = decode(litHuff);
          if (symbol < 256) {
            out.push(symbol);
          } else if (symbol === 256) {
            break;
          } else {
            var li = symbol - 257;
            if (li >= LENGTH_BASE.length) inflateError();
            var length = LENGTH_BASE[li] +
              (LENGTH_EXTRA[li] ? bits(LENGTH_EXTRA[li]) : 0);
            var distSym = decode(distHuff);
            if (distSym >= DIST_BASE.length) inflateError();
            var dist = DIST_BASE[distSym] +
              (DIST_EXTRA[distSym] ? bits(DIST_EXTRA[distSym])
                : 0);
            if (dist > out.length) inflateError();
            var from = out.length - dist;
            for (var m = 0; m < length; m++) {
              out.push(out[from + m]);
            }
          }
        }
      } else {
        inflateError();
      }
    }
    // Bytes consumed incl. the partially-read final byte.
    var consumed = (pos - (start || 0)) -
      Math.floor(bitLen / 8);
    return { bytes: out, consumed: consumed };
  }
  function deflateRaw(bytes) {
    var out = [];
    var bitBuf = 0, bitLen = 0;
    function putBits(value, need) {
      bitBuf |= value << bitLen;
      bitLen += need;
      while (bitLen >= 8) {
        out.push(bitBuf & 0xff);
        bitBuf >>>= 8;
        bitLen -= 8;
      }
    }
    function putCode(code, need) {
      // Huffman codes are written most-significant first.
      var reversed = 0;
      for (var i = 0; i < need; i++) {
        reversed = (reversed << 1) | ((code >>> i) & 1);
      }
      putBits(reversed, need);
    }
    function putLiteral(sym) {
      if (sym < 144) putCode(0x30 + sym, 8);
      else if (sym < 256) putCode(0x190 + (sym - 144), 9);
      else if (sym < 280) putCode(sym - 256, 7);
      else putCode(0xc0 + (sym - 280), 8);
    }
    putBits(1, 1); // BFINAL
    putBits(1, 2); // BTYPE fixed Huffman
    // LZ77: hash chains over 3-byte sequences.
    var HASH_SIZE = 16384;
    var head = [];
    var prev = [];
    var i;
    for (i = 0; i < HASH_SIZE; i++) head[i] = -1;
    function hashAt(at) {
      return ((bytes[at] << 10) ^ (bytes[at + 1] << 5) ^
        bytes[at + 2]) & (HASH_SIZE - 1);
    }
    i = 0;
    while (i < bytes.length) {
      var bestLen = 0, bestDist = 0;
      if (i + 2 < bytes.length) {
        var candidate = head[hashAt(i)];
        var tries = 0;
        while (candidate >= 0 && i - candidate <= 32768 &&
               tries < 32) {
          var len = 0;
          var maxLen = Math.min(258, bytes.length - i);
          while (len < maxLen &&
                 bytes[candidate + len] === bytes[i + len]) {
            len++;
          }
          if (len >= 3 && len > bestLen) {
            bestLen = len;
            bestDist = i - candidate;
            if (len >= 258) break;
          }
          candidate = prev[candidate];
          tries++;
        }
      }
      if (bestLen >= 3) {
        var li = LENGTH_BASE.length - 1;
        while (LENGTH_BASE[li] > bestLen) li--;
        putLiteral(257 + li);
        if (LENGTH_EXTRA[li]) {
          putBits(bestLen - LENGTH_BASE[li], LENGTH_EXTRA[li]);
        }
        var di = DIST_BASE.length - 1;
        while (DIST_BASE[di] > bestDist) di--;
        putCode(di, 5);
        if (DIST_EXTRA[di]) {
          putBits(bestDist - DIST_BASE[di], DIST_EXTRA[di]);
        }
        for (var k = 0; k < bestLen; k++) {
          if (i + k + 2 < bytes.length) {
            var h = hashAt(i + k);
            prev[i + k] = head[h];
            head[h] = i + k;
          }
        }
        i += bestLen;
      } else {
        putLiteral(bytes[i]);
        if (i + 2 < bytes.length) {
          var h2 = hashAt(i);
          prev[i] = head[h2];
          head[h2] = i;
        }
        i++;
      }
    }
    putLiteral(256);
    if (bitLen > 0) out.push(bitBuf & 0xff);
    return out;
  }
  function compressBytes(format, bytes) {
    var raw = deflateRaw(bytes);
    if (format === "deflate-raw") return raw;
    if (format === "deflate") {
      var adler = adler32(bytes);
      return [0x78, 0x9c].concat(raw, [
        (adler >>> 24) & 0xff, (adler >>> 16) & 0xff,
        (adler >>> 8) & 0xff, adler & 0xff
      ]);
    }
    // gzip
    var crc = crc32(bytes);
    var size = bytes.length >>> 0;
    return [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3].concat(raw, [
      crc & 0xff, (crc >>> 8) & 0xff, (crc >>> 16) & 0xff,
      (crc >>> 24) & 0xff,
      size & 0xff, (size >>> 8) & 0xff,
      (size >>> 16) & 0xff, (size >>> 24) & 0xff
    ]);
  }
  function decompressBytes(format, bytes) {
    if (format === "deflate-raw") {
      return inflateRaw(bytes, 0).bytes;
    }
    if (format === "deflate") {
      if (bytes.length < 6) inflateError();
      var cmf = bytes[0], flg = bytes[1];
      if ((cmf & 0x0f) !== 8 ||
          ((cmf << 8) | flg) % 31 !== 0 || (flg & 0x20)) {
        inflateError();
      }
      var result = inflateRaw(bytes, 2);
      var trailer = 2 + result.consumed;
      // Trailer may start mid-byte-consumed accounting:
      // inflate consumed counts from the deflate start.
      var adlerAt = bytes.length - 4;
      if (adlerAt < trailer - 1) inflateError();
      var expected = ((bytes[adlerAt] << 24) |
        (bytes[adlerAt + 1] << 16) |
        (bytes[adlerAt + 2] << 8) | bytes[adlerAt + 3]) >>> 0;
      if (expected !== adler32(result.bytes)) inflateError();
      return result.bytes;
    }
    // gzip: one member (multi-member is a stated partial;
    // concatenated members decode the first only).
    if (bytes.length < 18 || bytes[0] !== 0x1f ||
        bytes[1] !== 0x8b || bytes[2] !== 8) {
      inflateError();
    }
    var flags = bytes[3];
    var pos = 10;
    if (flags & 0x04) { // FEXTRA
      if (pos + 2 > bytes.length) inflateError();
      pos += 2 + (bytes[pos] | (bytes[pos + 1] << 8));
    }
    if (flags & 0x08) { // FNAME
      while (pos < bytes.length && bytes[pos++] !== 0) {}
    }
    if (flags & 0x10) { // FCOMMENT
      while (pos < bytes.length && bytes[pos++] !== 0) {}
    }
    if (flags & 0x02) pos += 2; // FHCRC
    if (pos > bytes.length - 8) inflateError();
    var gz = inflateRaw(bytes, pos);
    var crcAt = bytes.length - 8;
    var expectedCrc = (bytes[crcAt] |
      (bytes[crcAt + 1] << 8) | (bytes[crcAt + 2] << 16) |
      (bytes[crcAt + 3] << 24)) >>> 0;
    var expectedSize = (bytes[crcAt + 4] |
      (bytes[crcAt + 5] << 8) | (bytes[crcAt + 6] << 16) |
      (bytes[crcAt + 7] << 24)) >>> 0;
    if (expectedCrc !== crc32(gz.bytes) ||
        expectedSize !== (gz.bytes.length >>> 0)) {
      inflateError();
    }
    return gz.bytes;
  }
  function chunkToBytes(chunk, name) {
    if (chunk instanceof ArrayBuffer) {
      return Array.prototype.slice.call(new Uint8Array(chunk));
    }
    if (ArrayBuffer.isView(chunk)) {
      return Array.prototype.slice.call(new Uint8Array(
        chunk.buffer, chunk.byteOffset, chunk.byteLength));
    }
    throw new TypeError(
      name + ": chunk must be a BufferSource");
  }
  var compressionBrand = new WeakMap();
  function makeCompressionCtor(decompress) {
    var name = decompress ? "DecompressionStream"
      : "CompressionStream";
    var proto = {};
    var ctor = function (format) {
      requireNew(this, ctor, name);
      format = String(format);
      if (format !== "gzip" && format !== "deflate" &&
          format !== "deflate-raw") {
        throw new TypeError(
          "Failed to construct '" + name + "': '" + format +
          "' is not a valid CompressionFormat");
      }
      var chunks = [];
      var readableController = null;
      // The writable side can close before the readable
      // start microtask runs (both engines defer start);
      // buffer the outcome and apply it in start.
      var pending = null;
      var readable = new G.ReadableStream({
        start: function (controller) {
          readableController = controller;
          if (pending) {
            if (pending.error) {
              controller.error(pending.error);
            } else {
              if (pending.bytes && pending.bytes.length) {
                controller.enqueue(
                  new Uint8Array(pending.bytes));
              }
              controller.close();
            }
            pending = null;
          }
        }
      });
      var writable = new G.WritableStream({
        write: function (chunk) {
          chunks.push(chunkToBytes(chunk, name));
        },
        close: function () {
          var all = [];
          chunks.forEach(function (c) {
            all = all.concat(c);
          });
          var result;
          try {
            result = decompress
              ? decompressBytes(format, all)
              : compressBytes(format, all);
          } catch (e) {
            if (readableController) {
              readableController.error(e);
            } else {
              pending = { error: e };
            }
            throw e;
          }
          if (readableController) {
            if (result.length) {
              readableController.enqueue(
                new Uint8Array(result));
            }
            readableController.close();
          } else {
            pending = { bytes: result };
          }
        },
        abort: function (reason) {
          if (readableController) {
            readableController.error(reason);
          } else {
            pending = { error: reason };
          }
        }
      });
      compressionBrand.set(this, {
        readable: readable, writable: writable
      });
    };
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: 1 });
    setProto(ctor, proto);
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    setTag(proto, name);
    defGetter(proto, "readable", function () {
      return brand(compressionBrand, this,
        name + ".prototype.readable").readable;
    });
    defGetter(proto, "writable", function () {
      return brand(compressionBrand, this,
        name + ".prototype.writable").writable;
    });
    defGlobal(name, ctor);
    return ctor;
  }
  makeCompressionCtor(false);
  makeCompressionCtor(true);

  // ---------- BYOB trio + byte streams ----------
  // Real BYOB for JS-constructed { type: "bytes" } streams:
  // the family wraps the ReadableStream constructor,
  // intercepts byte sources, and patches
  // getReader/cancel/locked on the shared prototype to
  // consult its byte-state WeakMap first. Host streams
  // (fetch/Response/Blob bodies) have no byte source to
  // fill a caller view from, so getReader({ mode: "byob" })
  // there keeps the honest TypeError both engines had.
  var byteState = new WeakMap();
  var byobReaderBrand = new WeakMap();
  var byteControllerBrand = new WeakMap();
  var byobRequestBrand = new WeakMap();

  var ByteControllerProto = {};
  var ByteControllerCtor = illegalCtor(
    "ReadableByteStreamController", ByteControllerProto);
  var BYOBRequestProto = {};
  var BYOBRequestCtor = illegalCtor(
    "ReadableStreamBYOBRequest", BYOBRequestProto);
  var BYOBReaderProto = {};
  var BYOBReaderCtor = function ReadableStreamBYOBReader(
      stream) {
    requireNew(this, BYOBReaderCtor,
      "ReadableStreamBYOBReader");
    var st = (stream && typeof stream === "object")
      ? byteState.get(stream) : undefined;
    if (!st) {
      throw new TypeError(
        "ReadableStreamBYOBReader: argument must be a " +
        "byte stream");
    }
    initBYOBReader(this, stream, st);
  };
  setProto(BYOBReaderCtor, BYOBReaderProto);
  Object.defineProperty(BYOBReaderCtor, "length",
    { value: 1 });
  Object.defineProperty(BYOBReaderProto, "constructor", {
    value: BYOBReaderCtor, writable: true, configurable: true
  });
  setTag(BYOBReaderProto, "ReadableStreamBYOBReader");
  defGlobal("ReadableByteStreamController", ByteControllerCtor);
  defGlobal("ReadableStreamBYOBReader", BYOBReaderCtor);
  defGlobal("ReadableStreamBYOBRequest", BYOBRequestCtor);

  function byteDesiredSize(st) {
    if (st.hasError) return null;
    if (st.closed) return 0;
    return st.hwm - st.queueBytes;
  }
  function makeClosedPromise(st) {
    var resolveFn, rejectFn;
    var promise = new Promise(function (resolve, reject) {
      resolveFn = resolve;
      rejectFn = reject;
    });
    promise.catch(function () {});
    return {
      promise: promise, resolve: resolveFn, reject: rejectFn
    };
  }
  function initBYOBReader(reader, stream, st) {
    if (st.locked) {
      throw new TypeError("ReadableStream is locked");
    }
    st.locked = true;
    st.readerKind = "byob";
    var closed = makeClosedPromise(st);
    byobReaderBrand.set(reader, {
      stream: stream, st: st, closed: closed
    });
    if (st.closed && st.queueBytes === 0) {
      closed.resolve(undefined);
    }
    if (st.hasError) closed.reject(st.errored);
  }
  function settleWaitersDone(st) {
    var waiters = st.waiters;
    st.waiters = [];
    waiters.forEach(function (w) {
      if (w.kind === "byob") {
        w.resolve({
          value: new Uint8Array(w.view.buffer,
            w.view.byteOffset, 0),
          done: true
        });
      } else {
        w.resolve({ value: undefined, done: true });
      }
    });
  }
  function byteClose(st) {
    if (st.closed || st.hasError) return;
    st.closed = true;
    if (st.queueBytes === 0) settleWaitersDone(st);
    if (st.readerClosed) st.readerClosed.resolve(undefined);
  }
  function byteError(st, error) {
    if (st.closed || st.hasError) return;
    st.hasError = true;
    st.errored = error;
    st.queue = [];
    st.queueBytes = 0;
    var waiters = st.waiters;
    st.waiters = [];
    waiters.forEach(function (w) { w.reject(error); });
    if (st.readerClosed) st.readerClosed.reject(error);
  }
  function consumeQueue(st, target, max) {
    var written = 0;
    while (written < max && st.queue.length) {
      var chunk = st.queue[0];
      var take = Math.min(chunk.length, max - written);
      target.set(chunk.subarray(0, take), written);
      written += take;
      st.queueBytes -= take;
      if (take === chunk.length) st.queue.shift();
      else st.queue[0] = chunk.subarray(take);
    }
    return written;
  }
  function viewResult(view, written) {
    if (view instanceof Uint8Array) {
      return new Uint8Array(view.buffer, view.byteOffset,
        written);
    }
    var per = view.BYTES_PER_ELEMENT || 1;
    return new view.constructor(view.buffer, view.byteOffset,
      Math.floor(written / per));
  }
  function maybePull(st) {
    if (!st.started || st.closed || st.hasError ||
        !st.source || typeof st.source.pull !== "function") {
      return;
    }
    var want = st.waiters.length > 0 ||
      st.queueBytes < st.hwm;
    if (!want) return;
    if (st.pulling) {
      st.pullAgain = true;
      return;
    }
    st.pulling = true;
    // A pending BYOB read exposes a byobRequest for this
    // pull; enqueue() instead of respond() also satisfies
    // it (and detaches the request).
    var waiter = st.waiters[0];
    if (waiter && waiter.kind === "byob" &&
        st.queueBytes === 0 && !st.byobRequest) {
      st.byobRequest = makeBYOBRequest(st, waiter);
    } else if (!waiter && st.autoAllocate &&
               st.queueBytes === 0 && !st.byobRequest &&
               st.readerKind === "default") {
      st.byobRequest = makeBYOBRequest(st, null);
    }
    var result;
    try {
      result = st.source.pull(st.controller);
    } catch (e) {
      st.pulling = false;
      byteError(st, e);
      return;
    }
    Promise.resolve(result).then(function () {
      st.pulling = false;
      if (st.pullAgain) {
        st.pullAgain = false;
        maybePull(st);
      }
    }, function (e) {
      st.pulling = false;
      byteError(st, e);
    });
  }
  function makeBYOBRequest(st, waiter) {
    var request = Object.create(BYOBRequestProto);
    var view = waiter ? waiter.view
      : new Uint8Array(st.autoAllocate);
    byobRequestBrand.set(request, {
      st: st, waiter: waiter, view: view, active: true
    });
    return request;
  }
  function detachRequest(st) {
    if (st.byobRequest) {
      var b = byobRequestBrand.get(st.byobRequest);
      if (b) b.active = false;
      st.byobRequest = null;
    }
  }
  function fulfillBYOBWaiter(st, waiter, written) {
    var idx = st.waiters.indexOf(waiter);
    if (idx >= 0) st.waiters.splice(idx, 1);
    detachRequest(st);
    waiter.resolve({
      value: viewResult(waiter.view, written),
      done: false
    });
  }
  defGetter(ByteControllerProto, "byobRequest", function () {
    var st = brand(byteControllerBrand, this,
      "ReadableByteStreamController.prototype.byobRequest");
    return st.byobRequest || null;
  });
  defGetter(ByteControllerProto, "desiredSize", function () {
    var st = brand(byteControllerBrand, this,
      "ReadableByteStreamController.prototype.desiredSize");
    return byteDesiredSize(st);
  });
  defMethod(ByteControllerProto, "enqueue", function (chunk) {
    var st = brand(byteControllerBrand, this,
      "ReadableByteStreamController.prototype.enqueue");
    if (st.closed || st.hasError) {
      throw new TypeError("ReadableStream is closed");
    }
    if (!ArrayBuffer.isView(chunk)) {
      throw new TypeError(
        "ReadableByteStreamController.enqueue: chunk must " +
        "be an ArrayBufferView");
    }
    var bytes = new Uint8Array(chunk.buffer, chunk.byteOffset,
      chunk.byteLength).slice();
    if (!bytes.length) return;
    var waiter = st.waiters[0];
    if (waiter && waiter.kind === "byob") {
      var target = new Uint8Array(waiter.view.buffer,
        waiter.view.byteOffset, waiter.view.byteLength);
      var take = Math.min(bytes.length, target.length);
      target.set(bytes.subarray(0, take));
      if (take < bytes.length) {
        st.queue.push(bytes.subarray(take));
        st.queueBytes += bytes.length - take;
      }
      fulfillBYOBWaiter(st, waiter, take);
    } else if (waiter && waiter.kind === "default") {
      st.waiters.shift();
      detachRequest(st);
      waiter.resolve({ value: bytes, done: false });
    } else {
      st.queue.push(bytes);
      st.queueBytes += bytes.length;
    }
    maybePull(st);
  });
  defMethod(ByteControllerProto, "close", function () {
    var st = brand(byteControllerBrand, this,
      "ReadableByteStreamController.prototype.close");
    if (st.closed || st.hasError) {
      throw new TypeError("ReadableStream is closed");
    }
    detachRequest(st);
    byteClose(st);
  });
  defMethod(ByteControllerProto, "error", function (error) {
    var st = brand(byteControllerBrand, this,
      "ReadableByteStreamController.prototype.error");
    detachRequest(st);
    byteError(st, error);
  });
  defGetter(BYOBRequestProto, "view", function () {
    var b = brand(byobRequestBrand, this,
      "ReadableStreamBYOBRequest.prototype.view");
    return b.active ? b.view : null;
  });
  defMethod(BYOBRequestProto, "respond", function (written) {
    var b = brand(byobRequestBrand, this,
      "ReadableStreamBYOBRequest.prototype.respond");
    if (!b.active) {
      throw new TypeError(
        "ReadableStreamBYOBRequest: request is detached");
    }
    written = Number(written);
    if (!(written >= 0) || written > b.view.byteLength) {
      throw new RangeError(
        "ReadableStreamBYOBRequest.respond: bytesWritten " +
        "out of range");
    }
    var st = b.st;
    if (written === 0 && !st.closed) {
      throw new TypeError(
        "ReadableStreamBYOBRequest.respond: bytesWritten " +
        "is 0 and stream is not closed");
    }
    if (b.waiter) {
      if (written === 0 && st.closed) {
        var waiter = b.waiter;
        var idx = st.waiters.indexOf(waiter);
        if (idx >= 0) st.waiters.splice(idx, 1);
        detachRequest(st);
        waiter.resolve({
          value: viewResult(waiter.view, 0), done: true
        });
      } else {
        fulfillBYOBWaiter(st, b.waiter, written);
      }
    } else {
      // autoAllocateChunkSize default-reader request.
      detachRequest(st);
      var waiter2 = st.waiters[0];
      if (waiter2 && waiter2.kind === "default") {
        st.waiters.shift();
        waiter2.resolve({
          value: new Uint8Array(b.view.buffer, 0, written),
          done: false
        });
      } else if (written > 0) {
        var bytes = new Uint8Array(b.view.buffer, 0, written)
          .slice();
        st.queue.push(bytes);
        st.queueBytes += bytes.length;
      }
    }
    maybePull(st);
  });
  defMethod(BYOBRequestProto, "respondWithNewView",
    function (view) {
      var b = brand(byobRequestBrand, this,
        "ReadableStreamBYOBRequest.prototype." +
        "respondWithNewView");
      if (!b.active) {
        throw new TypeError(
          "ReadableStreamBYOBRequest: request is detached");
      }
      if (!ArrayBuffer.isView(view)) {
        throw new TypeError(
          "respondWithNewView: view must be an " +
          "ArrayBufferView");
      }
      var st = b.st;
      if (b.waiter) {
        var waiter = b.waiter;
        var idx = st.waiters.indexOf(waiter);
        if (idx >= 0) st.waiters.splice(idx, 1);
        detachRequest(st);
        waiter.resolve({
          value: view, done: st.closed &&
            view.byteLength === 0
        });
      } else {
        detachRequest(st);
        var waiter2 = st.waiters[0];
        if (waiter2 && waiter2.kind === "default") {
          st.waiters.shift();
          waiter2.resolve({ value: view, done: false });
        }
      }
      maybePull(st);
    });
  defGetter(BYOBReaderProto, "closed", function () {
    return brand(byobReaderBrand, this,
      "ReadableStreamBYOBReader.prototype.closed")
      .closed.promise;
  });
  defMethod(BYOBReaderProto, "read", function (view, options) {
    var b = brand(byobReaderBrand, this,
      "ReadableStreamBYOBReader.prototype.read");
    var st = b.st;
    if (st.readerKind !== "byob" || !st.locked) {
      return Promise.reject(
        new TypeError("Reader is not attached"));
    }
    if (!ArrayBuffer.isView(view) || view.byteLength === 0) {
      return Promise.reject(new TypeError(
        "ReadableStreamBYOBReader.read: view must be a " +
        "non-empty ArrayBufferView"));
    }
    var min = options && options.min !== undefined
      ? Number(options.min) : 1;
    if (!(min >= 1) || min > view.byteLength) {
      return Promise.reject(new RangeError(
        "ReadableStreamBYOBReader.read: min out of range"));
    }
    if (st.hasError) return Promise.reject(st.errored);
    if (st.queueBytes >= min ||
        (st.closed && st.queueBytes > 0)) {
      var target = new Uint8Array(view.buffer,
        view.byteOffset, view.byteLength);
      var written = consumeQueue(st, target, target.length);
      maybePull(st);
      return Promise.resolve({
        value: viewResult(view, written), done: false
      });
    }
    if (st.closed) {
      return Promise.resolve({
        value: viewResult(view, 0), done: true
      });
    }
    return new Promise(function (resolve, reject) {
      st.waiters.push({
        kind: "byob", view: view, min: min,
        resolve: resolve, reject: reject
      });
      maybePull(st);
    });
  });
  defMethod(BYOBReaderProto, "cancel", function (reason) {
    var b = brand(byobReaderBrand, this,
      "ReadableStreamBYOBReader.prototype.cancel");
    return byteCancel(b.stream, b.st, reason);
  });
  defMethod(BYOBReaderProto, "releaseLock", function () {
    var b = brand(byobReaderBrand, this,
      "ReadableStreamBYOBReader.prototype.releaseLock");
    var st = b.st;
    if (!st.locked || st.readerKind !== "byob") return;
    if (st.waiters.length) {
      throw new TypeError("Reader has pending read requests");
    }
    st.locked = false;
    st.readerKind = null;
    st.readerClosed = null;
    b.closed.reject(new TypeError("Reader was released"));
  });
  function byteCancel(stream, st, reason) {
    if (st.closed) return Promise.resolve(undefined);
    if (st.hasError) return Promise.reject(st.errored);
    st.queue = [];
    st.queueBytes = 0;
    detachRequest(st);
    byteClose(st);
    if (st.source && typeof st.source.cancel === "function") {
      return Promise.resolve()
        .then(function () { return st.source.cancel(reason); })
        .then(function () { return undefined; });
    }
    return Promise.resolve(undefined);
  }
  function makeDefaultReader(stream, st) {
    // Default reader over a byte stream: house reader shape
    // (plain object, ReadableStreamDefaultReader prototype
    // where present).
    if (st.locked) {
      throw new TypeError("ReadableStream is locked");
    }
    st.locked = true;
    st.readerKind = "default";
    var closed = makeClosedPromise(st);
    st.readerClosed = closed;
    if (st.closed && st.queueBytes === 0) {
      closed.resolve(undefined);
    }
    if (st.hasError) closed.reject(st.errored);
    var reader = {
      get closed() { return closed.promise; },
      read: function () {
        if (!st.locked || st.readerKind !== "default") {
          return Promise.reject(
            new TypeError("Reader is not attached"));
        }
        if (st.queue.length) {
          var chunk = st.queue.shift();
          st.queueBytes -= chunk.length;
          maybePull(st);
          return Promise.resolve(
            { value: chunk, done: false });
        }
        if (st.hasError) return Promise.reject(st.errored);
        if (st.closed) {
          return Promise.resolve(
            { value: undefined, done: true });
        }
        return new Promise(function (resolve, reject) {
          st.waiters.push({
            kind: "default", resolve: resolve,
            reject: reject
          });
          maybePull(st);
        });
      },
      cancel: function (reason) {
        return byteCancel(stream, st, reason);
      },
      releaseLock: function () {
        if (!st.locked || st.readerKind !== "default") {
          return;
        }
        if (st.waiters.length) {
          throw new TypeError(
            "Reader has pending read requests");
        }
        st.locked = false;
        st.readerKind = null;
        st.readerClosed = null;
        closed.reject(new TypeError("Reader was released"));
      }
    };
    if (typeof G.ReadableStreamDefaultReader === "function") {
      try {
        Object.setPrototypeOf(reader,
          G.ReadableStreamDefaultReader.prototype);
      } catch (e) { /* plain reader */ }
    }
    return reader;
  }
  function makeByteStream(source, strategy, targetProto) {
    var autoAllocate = source.autoAllocateChunkSize;
    if (autoAllocate !== undefined &&
        !(Number(autoAllocate) > 0)) {
      throw new TypeError(
        "ReadableStream: autoAllocateChunkSize must be " +
        "positive");
    }
    var obj = Object.create(targetProto);
    var st = {
      source: source, queue: [], queueBytes: 0,
      closed: false, hasError: false, errored: null,
      locked: false, readerKind: null, waiters: [],
      pulling: false, pullAgain: false, started: false,
      byobRequest: null, readerClosed: null,
      autoAllocate: autoAllocate
        ? Number(autoAllocate) : 0,
      hwm: strategy &&
        typeof strategy.highWaterMark === "number"
        ? strategy.highWaterMark : 0,
      controller: null
    };
    var controller = Object.create(ByteControllerProto);
    byteControllerBrand.set(controller, st);
    st.controller = controller;
    byteState.set(obj, st);
    var startResult;
    try {
      startResult = typeof source.start === "function"
        ? source.start(controller) : undefined;
    } catch (e) {
      st.started = true;
      byteError(st, e);
      return obj;
    }
    Promise.resolve(startResult).then(function () {
      st.started = true;
      maybePull(st);
    }, function (e) {
      st.started = true;
      byteError(st, e);
    });
    return obj;
  }
  (function () {
    var Orig = G.ReadableStream;
    if (typeof Orig !== "function" || !Orig.prototype) return;
    var proto = Orig.prototype;
    var origGetReader = proto.getReader;
    var origCancel = proto.cancel;
    var lockedDesc = Object.getOwnPropertyDescriptor(
      proto, "locked");
    Object.defineProperty(proto, "getReader", {
      value: function (options) {
        var st = (this && typeof this === "object")
          ? byteState.get(this) : undefined;
        if (st) {
          if (options && options.mode === "byob") {
            var reader = Object.create(BYOBReaderProto);
            initBYOBReader(reader, this, st);
            st.readerClosed =
              byobReaderBrand.get(reader).closed;
            return reader;
          }
          if (options && options.mode !== undefined) {
            throw new TypeError("Invalid reader mode");
          }
          return makeDefaultReader(this, st);
        }
        if (options && options.mode === "byob") {
          throw new TypeError(
            "BYOB readers are not supported");
        }
        if (typeof origGetReader === "function") {
          return origGetReader.call(this, options);
        }
        throw new TypeError("getReader: not a ReadableStream");
      },
      writable: true, configurable: true, enumerable: true
    });
    Object.defineProperty(proto, "cancel", {
      value: function (reason) {
        var st = (this && typeof this === "object")
          ? byteState.get(this) : undefined;
        if (st) {
          if (st.locked) {
            return Promise.reject(
              new TypeError("ReadableStream is locked"));
          }
          return byteCancel(this, st, reason);
        }
        if (typeof origCancel === "function") {
          return origCancel.call(this, reason);
        }
        return Promise.resolve(undefined);
      },
      writable: true, configurable: true, enumerable: true
    });
    Object.defineProperty(proto, "locked", {
      get: function () {
        var st = (this && typeof this === "object")
          ? byteState.get(this) : undefined;
        if (st) return st.locked;
        if (lockedDesc && lockedDesc.get) {
          return lockedDesc.get.call(this);
        }
        return false;
      },
      enumerable: true, configurable: true
    });
    var Wrapped = function ReadableStream(source, strategy) {
      if (!(this instanceof Wrapped)) {
        throw new TypeError(
          "ReadableStream constructor requires new");
      }
      if (source && typeof source === "object" &&
          source.type !== undefined) {
        if (source.type !== "bytes") {
          throw new TypeError(
            "ReadableStream: invalid type '" +
            String(source.type) + "'");
        }
        var targetProto = (new.target && new.target.prototype)
          || proto;
        return makeByteStream(source, strategy, targetProto);
      }
      var inst = new Orig(source, strategy);
      var nt = new.target;
      if (nt && nt !== Wrapped && nt.prototype &&
          Object.getPrototypeOf(inst) !== nt.prototype) {
        try { Object.setPrototypeOf(inst, nt.prototype); }
        catch (e) { /* keep host proto */ }
      }
      return inst;
    };
    setProto(Wrapped, proto);
    Object.keys(Orig).forEach(function (key) {
      try { Wrapped[key] = Orig[key]; } catch (e) {}
    });
    if (typeof Orig.from === "function" && !Wrapped.from) {
      Wrapped.from = Orig.from;
    }
    Object.defineProperty(Wrapped, "length",
      { value: Orig.length });
    try {
      Object.defineProperty(proto, "constructor", {
        value: Wrapped, writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
    defGlobal("ReadableStream", Wrapped);
  })();
})();

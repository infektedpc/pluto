// DOM family 1 prelude for tok-js in Pluto (C11, 2026-12-15).
//
// Installed once by Pluto's Tok wrapper (tok/tokjs.tok.in) before
// any page script. Defines the smallest real binding family --
// window / document / location / navigator basics -- over the
// engine's __tokHost bridge builtin, which crosses to the
// pluto_host_* externs in src/tok_host.rs where the host state
// lives (title, document URL, language, online, readyState,
// window name, recorded navigations). Semantics mirror Pluto's
// QuickJS bindings (bindings/dom.rs install_location + document
// title accessor, bindings/permissions.rs install_permissions):
// getters read host state fresh on every access, location
// assign/replace/href-set record a navigation request with the
// host instead of navigating in-realm, an unparseable navigation
// URL is silently ignored, and document.title set with no head
// throws TypeError("the document has no head").
//
// Identity: window === self === globalThis (the global object
// itself, as in a browser), window.document === document,
// document.defaultView === window, and
// window.location === document.location === location,
// window.navigator === navigator. The objects are created once
// here and never replaced; the global properties are
// non-writable (location's setter navigates, per spec).
//
// Not in family 1 (later families, QuickJS deopt meanwhile):
// documentElement/body and the node tree, constructors
// (Document/Location/Navigator/Event), innerWidth/matchMedia,
// timers, history, storage, fetch. Event support is
// addEventListener/removeEventListener/dispatchEvent on window
// and document plus host-fired events (the host calls
// __plutoFireEvent, defined non-enumerable below; page code
// dispatching through it is possible but not a web API -- the
// same trust level as any other non-enumerable engine hook).
(function () {
  var host = globalThis.__tokHost;
  delete globalThis.__tokHost;
  if (typeof host !== "function") return;

  // __tokHost op codes (must match js.tok tokHostBuiltin).
  var OP_TITLE = 1, OP_SET_TITLE = 2, OP_URL = 3, OP_NAVIGATE = 4,
      OP_RELOAD = 5, OP_USER_AGENT = 6, OP_LANGUAGE = 7,
      OP_ONLINE = 8, OP_READY_STATE = 9, OP_WINDOW_NAME = 10,
      OP_SET_WINDOW_NAME = 11;

  // WebIDL DOMString conversion: Symbol throws, everything else
  // goes through String() (so a throwing toString propagates).
  function domString(v) {
    if (typeof v === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(v);
  }

  // --- location URL parts (parsed from the live href) ---
  var DEFAULT_PORTS = { "http:": "80", "https:": "443", "ws:": "80",
                        "wss:": "443", "ftp:": "21" };
  function parseUrl(href) {
    var m = /^([A-Za-z][A-Za-z0-9+.-]*:)?(\/\/([^/?#]*))?([^?#]*)(\?[^#]*)?(#.*)?$/
      .exec(href);
    var protocol = m[1] || "";
    var authority = m[3] || "";
    var hostname = authority, port = "";
    var colon = authority.lastIndexOf(":");
    if (colon >= 0 && /^[0-9]*$/.test(authority.slice(colon + 1))) {
      hostname = authority.slice(0, colon);
      port = authority.slice(colon + 1);
    }
    if (port !== "" && DEFAULT_PORTS[protocol] === port) port = "";
    var hostPart = port === "" ? hostname : hostname + ":" + port;
    var origin = "null";
    if (DEFAULT_PORTS[protocol] !== undefined && hostname !== "") {
      origin = protocol + "//" + hostPart;
    }
    return {
      protocol: protocol, host: hostPart, hostname: hostname,
      port: port, pathname: m[4] || "", search: m[5] || "",
      hash: m[6] || "", origin: origin,
      hasAuthority: m[2] !== undefined
    };
  }
  function buildUrl(p) {
    return p.protocol + (p.hasAuthority ? "//" + p.host : "") +
      p.pathname + p.search + p.hash;
  }
  function navigate(input, replace) {
    // Host resolves against the document URL and records the
    // request; unparseable input is ignored there (returns 0),
    // mirroring navigate_to in the QuickJS bindings.
    host(OP_NAVIGATE, domString(input), replace ? 1 : 0);
  }

  // --- event targets (window + document) ---
  function makeEventTarget(target) {
    var listeners = new Map(); // type -> [{fn, once, handler}]
    function listFor(type) {
      var l = listeners.get(type);
      if (!l) { l = []; listeners.set(type, l); }
      return l;
    }
    function checkCallback(cb) {
      if (cb === null || cb === undefined) return null;
      if (typeof cb === "function") return cb;
      if (typeof cb === "object" && typeof cb.handleEvent === "function") {
        return cb;
      }
      throw new TypeError(
        "The callback provided as parameter 2 is not an object");
    }
    function defMethod(name, fn) {
      Object.defineProperty(target, name,
        { value: fn, writable: true, configurable: true });
    }
    defMethod("addEventListener", function (type, cb, options) {
      var fn = checkCallback(cb);
      if (fn === null) return;
      var once = !!(options && typeof options === "object" && options.once);
      var l = listFor(domString(type));
      for (var i = 0; i < l.length; i++) {
        if (l[i].fn === fn && !l[i].handler) return; // duplicate: no-op
      }
      l.push({ fn: fn, once: once, handler: false });
    });
    defMethod("removeEventListener", function (type, cb) {
      var l = listeners.get(domString(type));
      if (!l) return;
      for (var i = 0; i < l.length; i++) {
        if (l[i].fn === cb && !l[i].handler) { l.splice(i, 1); return; }
      }
    });
    function fire(type, init) {
      var event = init && init.__plutoEvent ? init : {
        type: type, target: target, currentTarget: target,
        bubbles: !!(init && init.bubbles),
        cancelable: !!(init && init.cancelable),
        defaultPrevented: false, timeStamp: Date.now(),
        detail: init ? init.detail : undefined, __plutoEvent: true,
        preventDefault: function () {
          if (event.cancelable) event.defaultPrevented = true;
        },
        stopPropagation: function () {},
        stopImmediatePropagation: function () { stopped = true; }
      };
      if (event.target === undefined) {
        event.target = target;
        event.currentTarget = target;
        event.defaultPrevented = false;
        event.timeStamp = Date.now();
        event.preventDefault = function () {
          if (event.cancelable) event.defaultPrevented = true;
        };
        event.stopPropagation = function () {};
        event.stopImmediatePropagation = function () { stopped = true; };
      }
      var stopped = false;
      var l = (listeners.get(type) || []).slice();
      var invoked = 0, firstError = null;
      for (var i = 0; i < l.length; i++) {
        if (stopped) break;
        var entry = l[i];
        if (entry.once) {
          var live = listeners.get(type);
          var at = live ? live.indexOf(entry) : -1;
          if (at >= 0) live.splice(at, 1);
        }
        invoked++;
        try {
          if (typeof entry.fn === "function") entry.fn.call(target, event);
          else entry.fn.handleEvent(event);
        } catch (e) {
          // A throwing listener does not stop the others (browser
          // behaviour); the first error is rethrown to the host
          // after dispatch so it is shaped, not swallowed.
          if (firstError === null) firstError = e;
        }
      }
      event.currentTarget = null;
      if (firstError !== null) throw firstError;
      return invoked;
    }
    defMethod("dispatchEvent", function (event) {
      if (!event || typeof event !== "object" ||
          typeof event.type !== "string") {
        throw new TypeError(
          "Failed to execute 'dispatchEvent': parameter 1 is not of type 'Event'");
      }
      var ev = {
        type: event.type, bubbles: !!event.bubbles,
        cancelable: !!event.cancelable, detail: event.detail,
        __plutoEvent: true
      };
      fire(event.type, ev);
      event.defaultPrevented = !!ev.defaultPrevented;
      return !event.defaultPrevented;
    });
    // on<event> handler properties for the common window events:
    // stored as a replaceable listener entry so ordering with
    // addEventListener is registration order.
    function defineHandler(type) {
      Object.defineProperty(target, "on" + type, {
        enumerable: true, configurable: true,
        get: function () {
          var l = listeners.get(type) || [];
          for (var i = 0; i < l.length; i++) {
            if (l[i].handler) return l[i].fn;
          }
          return null;
        },
        set: function (cb) {
          var l = listFor(type);
          for (var i = 0; i < l.length; i++) {
            if (l[i].handler) { l.splice(i, 1); break; }
          }
          if (typeof cb === "function") {
            l.push({ fn: cb, once: false, handler: true });
          }
        }
      });
    }
    return { fire: fire, defineHandler: defineHandler };
  }

  // --- location ---
  var location = {};
  Object.defineProperty(location, Symbol.toStringTag,
    { value: "Location", configurable: true });
  Object.defineProperty(location, "href", {
    enumerable: true, configurable: true,
    get: function () { return host(OP_URL); },
    set: function (v) { navigate(v, false); }
  });
  ["protocol", "host", "hostname", "port", "origin"].forEach(function (prop) {
    Object.defineProperty(location, prop, {
      enumerable: true, configurable: true,
      get: function () { return parseUrl(host(OP_URL))[prop]; }
    });
  });
  // pathname/search/hash setters navigate when the result differs
  // (hash-only changes included; the host/shell takes the
  // same-document path), mirroring the QuickJS bindings.
  [["pathname", function (p, v) { p.pathname = v; }],
   ["search", function (p, v) {
      p.search = v === "" ? "" : (v[0] === "?" ? v : "?" + v);
    }],
   ["hash", function (p, v) {
      p.hash = v === "" ? "" : (v[0] === "#" ? v : "#" + v);
    }]].forEach(function (pair) {
    var prop = pair[0], apply = pair[1];
    Object.defineProperty(location, prop, {
      enumerable: true, configurable: true,
      get: function () { return parseUrl(host(OP_URL))[prop]; },
      set: function (v) {
        var href = host(OP_URL);
        var p = parseUrl(href);
        apply(p, domString(v));
        var next = buildUrl(p);
        if (next !== href) navigate(next, false);
      }
    });
  });
  location.assign = function (url) { navigate(url, false); };
  location.replace = function (url) { navigate(url, true); };
  location.reload = function () { host(OP_RELOAD); };
  location.toString = function () { return host(OP_URL); };

  // --- navigator ---
  var navigator = {};
  Object.defineProperty(navigator, Symbol.toStringTag,
    { value: "Navigator", configurable: true });
  Object.defineProperties(navigator, {
    userAgent: { enumerable: true, configurable: true,
      get: function () { return host(OP_USER_AGENT); } },
    language: { enumerable: true, configurable: true,
      get: function () { return host(OP_LANGUAGE); } },
    languages: { enumerable: true, configurable: true,
      get: function () {
        var lang = host(OP_LANGUAGE);
        var base = lang.split("-")[0];
        return base && base !== lang ? [lang, base] : [lang];
      } },
    onLine: { enumerable: true, configurable: true,
      get: function () { return host(OP_ONLINE); } },
    vendor: { enumerable: true, configurable: true, value: "" },
    platform: { enumerable: true, configurable: true,
      value: "Linux x86_64" }
  });

  // --- document ---
  var document = {};
  Object.defineProperty(document, Symbol.toStringTag,
    { value: "HTMLDocument", configurable: true });
  var docEvents = makeEventTarget(document);
  Object.defineProperties(document, {
    title: { enumerable: true, configurable: true,
      get: function () { return host(OP_TITLE); },
      set: function (v) {
        if (!host(OP_SET_TITLE, domString(v))) {
          throw new TypeError("the document has no head");
        }
      } },
    URL: { enumerable: true, configurable: true,
      get: function () { return host(OP_URL); } },
    documentURI: { enumerable: true, configurable: true,
      get: function () { return host(OP_URL); } },
    readyState: { enumerable: true, configurable: true,
      get: function () { return host(OP_READY_STATE); } },
    location: { enumerable: true, configurable: true, value: location },
    defaultView: { enumerable: true, configurable: true,
      value: globalThis }
  });

  // --- window (the global object itself) ---
  var winEvents = makeEventTarget(globalThis);
  ["load", "resize", "hashchange", "popstate", "error",
   "DOMContentLoaded"].forEach(winEvents.defineHandler);
  Object.defineProperties(globalThis, {
    window: { enumerable: true, configurable: true, value: globalThis },
    self: { enumerable: true, configurable: true, value: globalThis },
    document: { enumerable: true, configurable: true, value: document },
    navigator: { enumerable: true, configurable: true, value: navigator },
    location: { enumerable: true, configurable: true,
      get: function () { return location; },
      set: function (v) { navigate(v, false); } },
    name: { enumerable: true, configurable: true,
      get: function () { return host(OP_WINDOW_NAME); },
      set: function (v) { host(OP_SET_WINDOW_NAME, domString(v)); } }
  });

  // Host entry point: fire an event at window or document.
  // Returns how many listeners ran; a listener's first thrown
  // error propagates to the host eval after dispatch completes.
  Object.defineProperty(globalThis, "__plutoFireEvent", {
    writable: true, configurable: true,
    value: function (targetName, type) {
      if (targetName === "document") return docEvents.fire(String(type));
      return winEvents.fire(String(type));
    }
  });
})();

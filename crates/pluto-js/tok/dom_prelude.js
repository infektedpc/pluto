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
// DOM stage A (2026-12-16) adds the Node/Element core +
// Document queries over the generic host ABI: __tokHost(op, a,
// b, c, wantStr) with op >= 1000 crosses to pluto_host_call in
// src/tok_host.rs, dispatching to the installed DomHost (op
// table there and in TOK-JS-EMBEDDING.md). Prototypes and the
// handle->wrapper identity cache live here in JS; semantics
// mirror the QuickJS bindings (bindings/dom.rs), including
// their documented departures: an invalid selector reads as
// null/[]/false instead of throwing, and outerHTML does not
// exist (no DomHost support yet). Round R3 (2026-12-18, DOM
// core shape): HTMLElement/CharacterData/HTMLDocument are
// real intermediate prototypes, Text/Comment are distinct,
// and dom_core_family.js (prelude part 14, shared verbatim
// with QuickJS) finishes the interface shape: Window/
// Navigator/Location/History constructors, NodeList/
// HTMLCollection/NamedNodeMap/Attr identity, event fields as
// prototype accessors. With no
// DomHost installed the getters read null/empty/false and the
// mutators throw TypeError, like the QuickJS no-host answers;
// family 1 keeps working from TokDomState.
//
// DOM stage B (2026-12-16) adds full event dispatch over the
// same bridge (ops 1037-1044 for click/focus host state):
// EventTarget/Event + every subclass the QuickJS bindings
// provide, capture/target/bubble propagation through
// window->document->...->target, once/passive/default-passive,
// on* handler properties, click() activation, focus()/blur(),
// and host-fired events at window/document/element handles
// (the host calls __plutoFireEvent, defined non-enumerable
// below; page code dispatching through it is possible but not
// a web API -- the same trust level as any other
// non-enumerable engine hook). Semantics mirror
// bindings/events.rs including its spec departures (noted at
// the dispatch walk).
//
// DOM stage C (2026-12-16) adds CSSOM style + geometry +
// window metrics (ops 1045-1056) and stage D adds
// performance + timers/rAF/idle/queueMicrotask (ops
// 1057-1061, host-owned scheduling in TokLoopState, realm
// pumps turns); Event.timeStamp now reads the performance
// clock, closing the stage B gap. Details at the stage C
// block below.
//
// DOM stage E (2026-12-16) adds fetch/Headers/Request/
// Response/AbortController + XMLHttpRequest over the same
// FetchBackend QuickJS uses (ops 1062-1063, events one per
// realm turn), and stage F adds local/session storage,
// document.cookie, history and location completion (ops
// 1064-1070). Details at the stage E block below.
//
// DOM stage G (2026-12-16) adds forms/inputs (op 1071) and
// stage H canvas 2d (op 1072) as prelude part 3 below the
// second split marker; FormData/URLSearchParams bodies in
// fetch/XHR are encoded in part 2 (the __entries shape both
// carry, the same shape QuickJS XHR reads).
//
// DOM stages I/J (2026-12-16) add observers (op 1073) and
// custom elements/shadow DOM (ops 1074-1077) as prelude
// part 4, and stage K range/selection (no new op) as part 5.
// Part 1 carries the pieces they need at the mutation sites:
// composed propagation + retargeting in the dispatch walk,
// shadow-root wrappers, and optional __plutoCe*/mutation
// hooks the later parts install (absent hooks = no cost
// beyond a typeof check, the QuickJS ce_active shape).
//
// DOM stage L (2026-12-16) adds blob/text-encoding/streams/
// websocket/eventsource + URL/misc globals (ops 1079-1083)
// as prelude part 6; Response.body becomes a real
// ReadableStream there (part 2 delegates through hooks part
// 6 installs, since the body object is built at fetch time,
// after every part has run).
//
// Not yet (later families, QuickJS deopt meanwhile):
// performance observer/resource/navigation entries,
// crypto.subtle / WebGL (stage M).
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
  // UA Switcher: platform/vendor/userAgentData derive from the
  // active UA string so script identity always agrees with the
  // wire header (one decision in pluto-net, read via OP_USER_AGENT).
  function uaIdentity(ua) {
    ua = String(ua || "");
    var chrome = /Chrome\/(\d+)/.exec(ua) || /CriOS\/(\d+)/.exec(ua);
    var edge = /Edg\/(\d+)/.exec(ua);
    var platform = "Linux x86_64", uadPlatform = "Linux", vendor = "";
    if (/Windows NT/.test(ua)) { platform = "Win32"; uadPlatform = "Windows"; }
    else if (/iPhone/.test(ua)) { platform = "iPhone"; uadPlatform = "iOS"; }
    else if (/iPad/.test(ua)) { platform = "iPad"; uadPlatform = "iOS"; }
    else if (/Android/.test(ua)) { platform = "Linux armv8l"; uadPlatform = "Android"; }
    else if (/Macintosh|Mac OS X/.test(ua)) { platform = "MacIntel"; uadPlatform = "macOS"; }
    else if (/FreeBSD/.test(ua)) { platform = "FreeBSD amd64"; uadPlatform = "FreeBSD"; }
    if (chrome || edge) vendor = "Google Inc.";
    else if (/Safari\//.test(ua) && !/Chrome|CriOS|FxiOS/.test(ua)) vendor = "Apple Computer, Inc.";
    // Stage 1D mirror (api178.js + family part 24): UA-CH
    // exists exactly for Chromium (desktop/Android Chrome,
    // Edge) and Pluto claims. Firefox, Safari/WebKit, CriOS
    // and FxiOS (WebKit underneath on iOS) implement no
    // userAgentData — matching the wire, where those
    // profiles send no Sec-CH-UA*. Full versions are the
    // real ones parsed from the claimed UA itself, never
    // fabricated "0.0.0.0" / brand "0". ([0-9.] not [\d.]:
    // the tok-js regex engine stops at the dot inside a
    // \d class — differential-proven in family part 24.)
    var pluto = /Pluto\/([0-9.]+)/.exec(ua);
    var full = /Edg\/([0-9.]+)/.exec(ua) ||
      /Chrome\/([0-9.]+)/.exec(ua) || pluto;
    var brands = edge
      ? [{ brand: "Chromium", version: edge[1] },
         { brand: "Microsoft Edge", version: edge[1] },
         { brand: "Not-A.Brand", version: "99" }]
      : chrome
      ? [{ brand: "Chromium", version: chrome[1] },
         { brand: "Google Chrome", version: chrome[1] },
         { brand: "Not-A.Brand", version: "99" }]
      : [{ brand: "Pluto",
           version: pluto ? pluto[1].split(".")[0] : "0" },
         { brand: "Not-A.Brand", version: "99" }];
    return { platform: platform, uadPlatform: uadPlatform, vendor: vendor,
      mobile: /Mobile|iPhone|Android.*Mobile/.test(ua), brands: brands,
      hasUad: /Chrome\/\d|Edg\/\d|Pluto\//.test(ua),
      fullVersion: full ? full[1] : "0",
      chromeVersion: chrome ? chrome[1] : (edge ? edge[1] : null) };
  }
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
    vendor: { enumerable: true, configurable: true,
      get: function () { return uaIdentity(host(OP_USER_AGENT)).vendor; } },
    platform: { enumerable: true, configurable: true,
      get: function () { return uaIdentity(host(OP_USER_AGENT)).platform; } }
  });
  // window.chrome: present only under a Chrome/Edge UA claim
  // (google.com gets Windows Chrome) so environment checks
  // agree with the wire; absent under Pluto/Firefox/Safari.
  // The QuickJS api178 path had this; the tok-js prelude did
  // not, so google.com saw Chrome UA + no window.chrome
  // (2026-12-23).
  var chromeObj = null;
  Object.defineProperty(globalThis, "chrome", {
    enumerable: true, configurable: true,
    get: function () {
      var ua = String(host(OP_USER_AGENT) || "");
      if (!/Chrome\/[0-9]|CriOS\/[0-9]|Edg\/[0-9]/.test(ua)) {
        return undefined;
      }
      if (!chromeObj) {
        chromeObj = {
          runtime: {},
          loadTimes: function () { return {}; },
          csi: function () { return {}; },
          app: { isInstalled: false }
        };
      }
      return chromeObj;
    }
  });

  // --- DOM stage A: generic host ABI + Node/Element core ---
  // Op codes >= 1000 (must match src/tok_host.rs dispatch).
  var OP_VALIDATE = 1000, OP_GENERATION = 1001, OP_DOCUMENT_NODE = 1002,
      OP_DOCUMENT_ELEMENT = 1003, OP_BODY = 1004, OP_HEAD = 1005,
      OP_PARENT = 1006, OP_CHILDREN = 1007, OP_NODE_TYPE = 1008,
      OP_NODE_NAME = 1009, OP_TAG_NAME = 1010, OP_NAMESPACE = 1011,
      OP_TEXT_CONTENT = 1012, OP_SET_TEXT_CONTENT = 1013,
      OP_CHARACTER_DATA = 1014, OP_SET_CHARACTER_DATA = 1015,
      OP_GET_ATTRIBUTE = 1016, OP_SET_ATTRIBUTE = 1017,
      OP_REMOVE_ATTRIBUTE = 1018, OP_HAS_ATTRIBUTE = 1019,
      OP_ATTRIBUTE_NAMES = 1020, OP_CREATE_ELEMENT = 1021,
      OP_CREATE_TEXT = 1022, OP_CREATE_COMMENT = 1023,
      OP_CREATE_FRAGMENT = 1024, OP_APPEND_CHILD = 1025,
      OP_INSERT_BEFORE = 1026, OP_REMOVE_CHILD = 1027,
      OP_REPLACE_CHILD = 1028, OP_GET_BY_ID = 1029,
      OP_QUERY_SELECTOR = 1030, OP_QUERY_SELECTOR_ALL = 1031,
      OP_COLLECTION = 1032, OP_INNER_HTML = 1033,
      OP_SET_INNER_HTML = 1034, OP_CLONE_NODE = 1035,
      OP_MATCHES = 1036;
  // Stage J shadow reads the dispatch walk needs per node.
  var OP_SHADOW_HOST = 1074, OP_ASSIGNED_SLOT = 1075,
      OP_IS_SHADOW_ROOT = 1076;

  function hNum(op, a, b, c) {
    return host(op, a || 0, b || "", c || "");
  }
  function hStr(op, a, b, c) {
    return host(op, a || 0, b || "", c || "", true); // string | null
  }
  function parseHandles(s) {
    if (!s) return [];
    return s.split(" ").map(function (x) { return Number(x); });
  }

  // DOMException, same shape as the QuickJS shim
  // (bindings/events.rs): own message/name/legacy code,
  // constructor === DOMException.
  if (typeof globalThis.DOMException !== "function") {
    var DOMExceptionCtor = function DOMException(message, name) {
      if (!(this instanceof DOMExceptionCtor)) {
        throw new TypeError("DOMException constructor requires new");
      }
      this.message = message === undefined ? "" : String(message);
      this.name = name === undefined ? "Error" : String(name);
      var codes = { IndexSizeError: 1, HierarchyRequestError: 3,
        WrongDocumentError: 4, InvalidCharacterError: 5,
        NoModificationAllowedError: 7, NotFoundError: 8,
        NotSupportedError: 9, InUseAttributeError: 10,
        InvalidStateError: 11, SyntaxError: 12,
        InvalidModificationError: 13, NamespaceError: 14,
        InvalidAccessError: 15, TypeMismatchError: 17,
        SecurityError: 18, NetworkError: 19, AbortError: 20,
        URLMismatchError: 21, TimeoutError: 23,
        InvalidNodeTypeError: 24, DataCloneError: 25 };
      this.code = this.name in codes ? codes[this.name] : 0;
    };
    DOMExceptionCtor.INDEX_SIZE_ERR = 1;
    DOMExceptionCtor.HIERARCHY_REQUEST_ERR = 3;
    DOMExceptionCtor.WRONG_DOCUMENT_ERR = 4;
    DOMExceptionCtor.INVALID_CHARACTER_ERR = 5;
    DOMExceptionCtor.NO_MODIFICATION_ALLOWED_ERR = 7;
    DOMExceptionCtor.NOT_FOUND_ERR = 8;
    DOMExceptionCtor.NOT_SUPPORTED_ERR = 9;
    DOMExceptionCtor.INUSE_ATTRIBUTE_ERR = 10;
    DOMExceptionCtor.INVALID_STATE_ERR = 11;
    DOMExceptionCtor.SYNTAX_ERR = 12;
    DOMExceptionCtor.INVALID_MODIFICATION_ERR = 13;
    DOMExceptionCtor.NAMESPACE_ERR = 14;
    DOMExceptionCtor.INVALID_ACCESS_ERR = 15;
    DOMExceptionCtor.TYPE_MISMATCH_ERR = 17;
    DOMExceptionCtor.SECURITY_ERR = 18;
    DOMExceptionCtor.NETWORK_ERR = 19;
    DOMExceptionCtor.ABORT_ERR = 20;
    DOMExceptionCtor.URL_MISMATCH_ERR = 21;
    DOMExceptionCtor.TIMEOUT_ERR = 23;
    DOMExceptionCtor.INVALID_NODE_TYPE_ERR = 24;
    DOMExceptionCtor.DATA_CLONE_ERR = 25;
    DOMExceptionCtor.prototype.name = "Error";
    DOMExceptionCtor.prototype.message = "";
    DOMExceptionCtor.prototype.code = 0;
    globalThis.DOMException = DOMExceptionCtor;
  }
  function domError(name, message) {
    return new globalThis.DOMException(message, name);
  }
  // Tree-surgery status -> throw, mirroring throw_host_error.
  function checkStatus(status) {
    if (status === 0) return;
    if (status === 1) {
      throw domError("HierarchyRequestError",
        "the node cannot be inserted at the specified point in the hierarchy");
    }
    if (status === 2) throw domError("NotFoundError", "the node was not found");
    if (status === 4) {
      throw domError("InvalidStateError", "the document is in an invalid state");
    }
    if (status === 5) {
      throw domError("NotSupportedError", "the operation is not supported");
    }
    // 3 (stale key) and -1 (no host): TypeError, QuickJS shape.
    throw new TypeError("the node is no longer in the document");
  }
  // Stage I/J hooks (installed by prelude part 4, non-
  // enumerable globals): custom-element reactions at the
  // mutation sites QuickJS hooks (ce_created/ce_subtree/
  // ce_removed/ce_attribute in bindings/dom.rs), and mutation
  // delivery scheduling so records deliver as a microtask in
  // mutation order (the host queue is the record source; see
  // part 4). Absent hook = the family never installed.
  function ceHook(name) {
    var f = globalThis[name];
    return typeof f === "function" ? f : null;
  }
  function mutationMaybe() {
    var f = ceHook("__plutoMutationMaybe");
    if (f) f();
  }
  function ceCreatedHook(el) {
    var f = ceHook("__plutoCeCreated");
    return (f && el) ? f(el) : null;
  }
  function ceSubtreeHook(el, wasConnected) {
    var f = ceHook("__plutoCeSubtree");
    if (f && el) f(el, !!wasConnected);
  }
  function ceRemovedHook(el) {
    var f = ceHook("__plutoCeRemoved");
    if (f && el) f(el);
  }
  function ceAttributeHook(handle, name, oldValue, newValue) {
    var f = ceHook("__plutoCeAttribute");
    if (f) f(handle, name, oldValue, newValue);
  }

  // --- prototypes + constructors ---
  function illegalCtor(name, proto) {
    var ctor = function () { throw new TypeError("Illegal constructor"); };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    return ctor;
  }
  function defMethod(proto, name, fn) {
    Object.defineProperty(proto, name,
      { value: fn, writable: true, configurable: true });
  }
  function defGetter(proto, name, get) {
    Object.defineProperty(proto, name,
      { get: get, enumerable: true, configurable: true });
  }
  function defAccessor(proto, name, get, set) {
    Object.defineProperty(proto, name,
      { get: get, set: set, enumerable: true, configurable: true });
  }

  // --- DOM stage B: events, full dispatch ---
  // Mirrors bindings/events.rs (the QuickJS dispatch walk)
  // including its departures from spec, each noted inline:
  // listener errors are recorded (drained by the host via
  // __plutoTakeEventErrors), never thrown out of dispatch;
  // invoke snapshots the listener list per node, so a listener
  // removed mid-dispatch still runs and one added to the same
  // node does not; `once` removal drops every once record for
  // the function (capture and bubble alike); a detached node's
  // propagation path still starts at the window; host-fired
  // events are isTrusted=false (QuickJS constructs them through
  // the same constructors page code uses). Shadow-DOM
  // retargeting/composed truncation landed in stage J (the
  // flattened-tree walk below).
  var OP_IS_DISABLED = 1037, OP_INPUT_TYPE = 1038,
      OP_FORM_CHECKED = 1039, OP_SET_FORM_CHECKED = 1040,
      OP_FORM_OWNER = 1041, OP_ACTIVE_ELEMENT = 1042,
      OP_FOCUS_ELEMENT = 1043, OP_BLUR_ELEMENT = 1044;

  var listenerStore = new WeakMap(); // target -> Map type->[entries]
  var handlerStore = new WeakMap(); // target -> Map type->fn (on*)
  var standaloneTargets = new WeakSet(); // new EventTarget()
  var eventErrors = []; // "event listener threw: ..." (host drains)
  var EventTargetProto = {};
  Object.defineProperty(EventTargetProto, Symbol.toStringTag,
    { value: "EventTarget", configurable: true });

  function listenersOf(obj, create) {
    var m = listenerStore.get(obj);
    if (!m && create) { m = new Map(); listenerStore.set(obj, m); }
    return m;
  }
  function handlersOf(obj, create) {
    var m = handlerStore.get(obj);
    if (!m && create) { m = new Map(); handlerStore.set(obj, m); }
    return m;
  }
  // Host swap = new document: window/document listeners from
  // the previous host must not fire into the new one (element
  // wrappers are dropped with the identity cache; these two
  // singletons survive, so their stores clear explicitly).
  // Called from refreshGeneration on a generation change.
  function clearSingletonListeners() {
    listenerStore.delete(globalThis);
    handlerStore.delete(globalThis);
    if (documentObj) {
      listenerStore.delete(documentObj);
      handlerStore.delete(documentObj);
    }
  }
  // Resolve a listener-method `this` (QuickJS
  // target_id_of_this): undefined/null/global is the window, a
  // node wrapper / document / standalone EventTarget is
  // itself, anything else throws.
  // Object.prototype.isPrototypeOf is absent in tok-js.
  function chainIncludes(obj, proto) {
    var cur = Object.getPrototypeOf(obj);
    while (cur) {
      if (cur === proto) return true;
      cur = Object.getPrototypeOf(cur);
    }
    return false;
  }
  function resolveTarget(self) {
    if (self === undefined || self === null || self === globalThis) {
      return globalThis;
    }
    if (self === documentObj || standaloneTargets.has(self)) return self;
    if (self && typeof self === "object" &&
        chainIncludes(self, NodeProto) &&
        wrapperHandles.get(self) !== undefined) {
      return self;
    }
    throw new TypeError(
      "called on an object that is not an EventTarget");
  }
  function isNodeTarget(obj) {
    return obj === documentObj ||
      (obj && typeof obj === "object" &&
       chainIncludes(obj, NodeProto) &&
       wrapperHandles.get(obj) !== undefined);
  }
  // Options parsing (QuickJS parse_options): a boolean/number/
  // string is the capture flag (ToBoolean); an object reads
  // capture/once/passive, each getter throw swallowed to
  // undefined; passive undefined/null means "default passive".
  function readOption(obj, name) {
    try { var v = obj[name]; return v; } catch (e) { return undefined; }
  }
  function parseOptions(options) {
    if (options === undefined || options === null) {
      return { capture: false, once: false, passive: null };
    }
    var t = typeof options;
    if (t === "boolean" || t === "number" || t === "string") {
      return { capture: !!options, once: false, passive: null };
    }
    if (t === "object" || t === "function") {
      var passive = readOption(options, "passive");
      return {
        capture: !!readOption(options, "capture"),
        once: !!readOption(options, "once"),
        passive: (passive === undefined || passive === null)
          ? null : !!passive,
        // Pluto-internal page listeners (popover light
        // dismiss, summary/details toggle) run but do not
        // count as page listeners in host-event counts.
        internal: !!readOption(options, "__pluto_internal")
      };
    }
    return { capture: false, once: false, passive: null };
  }
  // Default-passive rule (DOM spec, QuickJS default_passive):
  // touchstart/touchmove/wheel/mousewheel on window, document,
  // documentElement and body only.
  function defaultPassive(target, type) {
    if (type !== "touchstart" && type !== "touchmove" &&
        type !== "wheel" && type !== "mousewheel") {
      return false;
    }
    if (target === globalThis || target === documentObj) return true;
    if (!isNodeTarget(target)) return false;
    var h = handleOf(target);
    refreshGeneration();
    if (!cachedDocHandle) return false;
    return h === hNum(OP_DOCUMENT_ELEMENT, cachedDocHandle) ||
           h === hNum(OP_BODY, cachedDocHandle);
  }
  function listenerList(target, type, create) {
    var m = listenersOf(target, create);
    if (!m) return null;
    var l = m.get(type);
    if (!l && create) { l = []; m.set(type, l); }
    return l || null;
  }
  function addListener(target, type, fn, capture, once, passive) {
    listenerList(target, type, true).push(
      { fn: fn, capture: capture, once: once, passive: passive });
  }
  // Drop every record for fn (any capture): the on* setter path
  // (QuickJS remove_listener_record).
  function removeListenerRecords(target, type, fn) {
    var l = listenerList(target, type, false);
    if (!l) return;
    for (var i = l.length - 1; i >= 0; i--) {
      if (l[i].fn === fn) l.splice(i, 1);
    }
  }
  defMethod(EventTargetProto, "addEventListener",
    function (type, cb, options) {
      var t = domString(type);
      // Options are read first, even for a null listener
      // (getter side effects are observable; QuickJS parity).
      var opts = parseOptions(options);
      if (cb === null || cb === undefined) return;
      if (typeof cb !== "function" && typeof cb !== "object") return;
      var target = resolveTarget(this);
      var passive = opts.passive === null
        ? defaultPassive(target, t) : opts.passive;
      var l = listenerList(target, t, true);
      for (var i = 0; i < l.length; i++) {
        if (l[i].fn === cb && l[i].capture === opts.capture) return;
      }
      l.push({ fn: cb, capture: opts.capture, once: opts.once,
               passive: passive, internal: !!opts.internal });
    });
  defMethod(EventTargetProto, "removeEventListener",
    function (type, cb, options) {
      var t = domString(type);
      var opts = parseOptions(options);
      if (cb === null || cb === undefined) return;
      if (typeof cb !== "function" && typeof cb !== "object") return;
      var target = resolveTarget(this);
      var l = listenerList(target, t, false);
      if (!l) return;
      for (var i = l.length - 1; i >= 0; i--) {
        if (l[i].fn === cb && l[i].capture === opts.capture) {
          l.splice(i, 1);
        }
      }
    });
  defMethod(EventTargetProto, "dispatchEvent", function (event) {
    return dispatchEventValidated(this, event, null);
  });
  // Shared validation (QuickJS dispatch_event order: event
  // shape, already-dispatching, initialized, then `this`).
  function dispatchEventValidated(self, event, counter) {
    if (!event || typeof event !== "object") {
      throw new TypeError("dispatchEvent: argument is not an Event");
    }
    if (event.type === undefined || event.type === null) {
      throw new TypeError("dispatchEvent: event has no type");
    }
    var type = domString(event.type);
    if (event.__pluto_dispatching) {
      throw domError("InvalidStateError",
        "dispatchEvent: the event is already being dispatched");
    }
    if (!event.__pluto_initialized) {
      throw domError("InvalidStateError",
        "dispatchEvent: the event is not initialized");
    }
    var target = resolveTarget(self);
    return dispatchCore(target, event, type, counter);
  }
  // Shadow-tree reads (stage J, ops 1074-1076) + tree walks.
  // parentHandle is declared below (hoisted).
  function shadowHostHandle(h) {
    var x = hNum(OP_SHADOW_HOST, h);
    return x > 0 ? x : 0;
  }
  function assignedSlotHandle(h) {
    var x = hNum(OP_ASSIGNED_SLOT, h);
    return x > 0 ? x : 0;
  }
  function isShadowRootHandle(h) {
    return hNum(OP_IS_SHADOW_ROOT, h) === 1;
  }
  // Parent in the flattened tree (QuickJS composed_parent):
  // a shadow root's host, an assigned node's slot, otherwise
  // the light parent.
  function composedParentHandle(h) {
    return shadowHostHandle(h) || assignedSlotHandle(h) ||
      parentHandle(h);
  }
  function treeRootHandle(h) {
    var cur = h, p = parentHandle(cur), guard = 0;
    while (p && guard++ < 10000) { cur = p; p = parentHandle(cur); }
    return cur;
  }
  function composedRootHandle(h) {
    var cur = h, p = composedParentHandle(cur), guard = 0;
    while (p && guard++ < 10000) {
      cur = p; p = composedParentHandle(cur);
    }
    return cur;
  }
  function isConnectedHandle(h) {
    return hNum(OP_NODE_TYPE, composedRootHandle(h)) === 9;
  }
  // The propagation path, window first, target last (QuickJS
  // propagation_path): window and standalone targets are
  // alone; a node walks the flattened tree (assigned node ->
  // slot -> shadow ancestors -> shadow root -> host -> ...),
  // a non-composed event stops at the first shadow root it
  // would cross, and the window is prepended when the walk
  // reaches the document or never saw a shadow tree (plain
  // detached trees included) — a detached/non-composed
  // shadow tree has no window above it.
  function propagationPath(target, composed) {
    if (target === globalThis || standaloneTargets.has(target)) {
      return [target];
    }
    if (target === documentObj) return [globalThis, documentObj];
    var chainHandles = [];
    var reachesDocument = false, sawShadow = false;
    var cur = handleOf(target), guard = 0;
    while (cur && guard++ < 10000) {
      var shadow = isShadowRootHandle(cur);
      if (shadow) sawShadow = true;
      chainHandles.push(cur);
      if (hNum(OP_NODE_TYPE, cur) === 9) {
        reachesDocument = true;
        break;
      }
      if (!composed && shadow) break;
      cur = composedParentHandle(cur);
    }
    var chain = chainHandles.reverse().map(function (h) {
      return wrap(h);
    });
    if (reachesDocument || !sawShadow) {
      return [globalThis].concat(chain);
    }
    return chain;
  }
  // The target a listener on `current` sees (QuickJS
  // retargeted_target): climb out of shadow trees until the
  // target's tree is the listener's tree; a window listener
  // sees the outermost host.
  function retargetedTarget(target, current) {
    if (target === documentObj) return documentObj;
    if (!isNodeTarget(target)) return target;
    var currentRoot = (current !== globalThis &&
                       isNodeTarget(current))
      ? treeRootHandle(handleOf(current)) : 0;
    var seen = handleOf(target), guard = 0;
    while (guard++ < 10000) {
      var root = treeRootHandle(seen);
      if (root === currentRoot) break;
      var hostH = shadowHostHandle(root);
      if (!hostH) break;
      seen = hostH;
    }
    return wrap(seen) || target;
  }
  // composedPath visibility (Shadow DOM completion, QuickJS
  // composed_path_visible): nodes inside a closed shadow tree
  // are hidden from listeners outside that tree.
  function shadowModeHandle(h) {
    var text = hStr(1077, h, "shadowMode", "");
    if (!text) return null;
    try { return JSON.parse(text); } catch (e) { return null; }
  }
  function composedPathVisible(node, current) {
    if (node === globalThis || !isNodeTarget(node)) return true;
    var currentRoots = [];
    if (current !== globalThis && isNodeTarget(current)) {
      var key = handleOf(current), guard = 0;
      while (key && guard++ < 10000) {
        var root = treeRootHandle(key);
        currentRoots.push(root);
        key = shadowHostHandle(root);
      }
    }
    var nodeKey = handleOf(node), guard2 = 0;
    while (nodeKey && guard2++ < 10000) {
      var treeRoot = treeRootHandle(nodeKey);
      var hostH = shadowHostHandle(treeRoot);
      if (!hostH) return true;
      if (shadowModeHandle(treeRoot) === "closed" &&
          currentRoots.indexOf(treeRoot) < 0) {
        return false;
      }
      nodeKey = hostH;
    }
    return true;
  }
  function setComposedPath(event, path, current) {
    event.__pluto_path = path.slice().reverse().filter(
      function (node) {
        return composedPathVisible(node, current);
      });
  }
  function invokeListeners(node, event, type, captureOnly,
                           atTarget, counter) {
    var l = listenerList(node, type, false);
    if (!l || l.length === 0) return;
    // Snapshot: records added to this node during dispatch do
    // not run; records removed during dispatch still do.
    var records = l.filter(function (entry) {
      return atTarget || entry.capture === captureOnly;
    });
    var ranOnce = [];
    for (var i = 0; i < records.length; i++) {
      if (event.__pluto_stop_immediate) break;
      var entry = records[i];
      var prevPassive = !!event.__pluto_in_passive;
      event.__pluto_in_passive = entry.passive;
      // Internal forwarders (visualViewport resize/scroll)
      // run but do not count as page listeners.
      if (counter && !entry.internal) counter.n++;
      try {
        if (typeof entry.fn === "function") {
          entry.fn.call(node, event);
        } else {
          var handler;
          try { handler = entry.fn.handleEvent; }
          catch (e) { handler = undefined; }
          if (typeof handler === "function") {
            handler.call(entry.fn, event);
          }
        }
      } catch (e) {
        // Reported, dispatch continues (QuickJS invoke_listeners
        // pushes "event listener threw: {message}").
        var msg = (e && typeof e === "object" &&
                   typeof e.message === "string")
          ? e.message : "listener threw";
        eventErrors.push("event listener threw: " + msg);
        console.error("event listener threw: " + msg);
      }
      if (entry.once) ranOnce.push(entry.fn);
      event.__pluto_in_passive = prevPassive;
    }
    if (ranOnce.length > 0) {
      // Drops every once record for a ran function, capture
      // and bubble alike (QuickJS parity, noted above).
      var live = listenerList(node, type, false);
      if (live) {
        for (var j = live.length - 1; j >= 0; j--) {
          if (live[j].once && ranOnce.indexOf(live[j].fn) >= 0) {
            live.splice(j, 1);
          }
        }
      }
    }
  }
  // Pre-click activation (QuickJS pre_click_activation): a
  // MouseEvent click toggles the nearest activatable
  // checkbox/radio on the path before the walk; snapshot the
  // radio group so a canceled click restores it. Group members
  // are only those already wrapped (QuickJS only knows wrapped
  // nodes) — an unwrapped radio keeps its checked state.
  function preClickActivation(path, bubbles) {
    var candidates = bubbles ? path.slice().reverse()
                             : [path[path.length - 1]];
    for (var i = 0; i < candidates.length; i++) {
      var node = candidates[i];
      if (!isNodeTarget(node) || node === documentObj) continue;
      var h = handleOf(node);
      var tag = hStr(OP_TAG_NAME, h);
      if (!tag || tag.toLowerCase() !== "input") continue;
      var inputType = hStr(OP_INPUT_TYPE, h) || "text";
      if (inputType !== "checkbox" && inputType !== "radio") continue;
      var group = [{ handle: h,
                     checked: hNum(OP_FORM_CHECKED, h) === 1 }];
      if (inputType === "radio") {
        group = radioGroup(h);
      }
      if (inputType === "radio") {
        group.forEach(function (member) {
          hNum(OP_SET_FORM_CHECKED, member.handle, "0");
        });
        hNum(OP_SET_FORM_CHECKED, h, "1");
      } else {
        hNum(OP_SET_FORM_CHECKED, h, group[0].checked ? "0" : "1");
      }
      return { target: node, group: group };
    }
    return null;
  }
  function radioGroup(key) {
    refreshGeneration();
    var name = hStr(OP_GET_ATTRIBUTE, key, "name") || "";
    var owner = hNum(OP_FORM_OWNER, key);
    var members = [];
    var inTree = false;
    if (cachedDocHandle) {
      var stack = [cachedDocHandle];
      while (stack.length > 0) {
        var cur = stack.pop();
        if (cur === key) inTree = true;
        var kids = childrenHandles(cur);
        for (var i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        if (cur === cachedDocHandle) continue;
        var tag = hStr(OP_TAG_NAME, cur);
        if (!tag || tag.toLowerCase() !== "input") continue;
        if ((hStr(OP_INPUT_TYPE, cur) || "") !== "radio") continue;
        if ((hStr(OP_GET_ATTRIBUTE, cur, "name") || "") !== name) {
          continue;
        }
        if (hNum(OP_FORM_OWNER, cur) !== owner) continue;
        if (identityCache.has(cur)) {
          members.push({ handle: cur,
                         checked: hNum(OP_FORM_CHECKED, cur) === 1 });
        }
      }
    }
    if (!inTree || !members.some(function (m) {
          return m.handle === key;
        })) {
      return [{ handle: key,
                checked: hNum(OP_FORM_CHECKED, key) === 1 }];
    }
    return members;
  }
  function isEventObject(v) {
    return !!(v && typeof v === "object" &&
              typeof v.type === "string" &&
              typeof v.isTrusted === "boolean" &&
              typeof v.timeStamp === "number");
  }
  // The dispatch walk (QuickJS dispatch_to_target): capture
  // window->parent, target (both listener kinds, registration
  // order), bubble parent->window when bubbles. Flags set
  // before dispatch mean no listener runs; cleanup always
  // runs and clears the propagation flags, so re-dispatch
  // after completion starts clean (defaultPrevented persists).
  function dispatchCore(target, event, type, counter) {
    var bubbles = !!event.bubbles;
    var cancelable = !!event.cancelable;
    event.target = target;
    event.srcElement = target;
    event.__pluto_dispatching = true;
    // window.event for the duration, unless script replaced it
    // with a non-event value ([Replaceable], QuickJS parity);
    // nested dispatches restore the outer event.
    var prevWindowEvent = globalThis.event;
    var takeOver = prevWindowEvent === undefined ||
                   isEventObject(prevWindowEvent);
    if (takeOver) globalThis.event = event;
    var path = propagationPath(target, !!event.composed);
    setComposedPath(event, path, globalThis);
    var preClick = (type === "click" && event.__pluto_mouse_event)
      ? preClickActivation(path, bubbles) : null;
    var stoppedBefore = !!event.cancelBubble ||
                        !!event.__pluto_stop_immediate;
    var stopAfterTarget = false;
    if (!stoppedBefore) {
      for (var i = 0; i < path.length; i++) {
        var node = path[i];
        var atTarget = i + 1 === path.length;
        event.eventPhase = atTarget ? 2 : 1;
        event.currentTarget = node;
        event.target = retargetedTarget(target, node);
        event.srcElement = event.target;
        setComposedPath(event, path, node);
        invokeListeners(node, event, type, true, atTarget, counter);
        if (event.__pluto_stop_immediate || event.cancelBubble) {
          stopAfterTarget = true;
          break;
        }
        if (atTarget) break;
      }
      if (!stopAfterTarget && bubbles) {
        for (var j = path.length - 2; j >= 0; j--) {
          event.eventPhase = 3;
          event.currentTarget = path[j];
          event.target = retargetedTarget(target, path[j]);
          event.srcElement = event.target;
          setComposedPath(event, path, path[j]);
          invokeListeners(path[j], event, type, false, false,
                          counter);
          if (event.__pluto_stop_immediate ||
              event.cancelBubble) {
            break;
          }
        }
      }
    }
    event.currentTarget = null;
    event.target = retargetedTarget(target, globalThis);
    event.srcElement = event.target;
    event.eventPhase = 0;
    event.__pluto_dispatching = false;
    event.__pluto_in_passive = false;
    event.__pluto_cancel_bubble = false;
    event.__pluto_stop_immediate = false;
    event.__pluto_path = [];
    if (takeOver) globalThis.event = prevWindowEvent;
    var defaultPrevented = !!event.defaultPrevented;
    if (preClick) {
      if (cancelable && defaultPrevented) {
        preClick.group.forEach(function (member) {
          hNum(OP_SET_FORM_CHECKED, member.handle,
               member.checked ? "1" : "0");
        });
      } else {
        ["input", "change"].forEach(function (evType) {
          var ev = new EventCtor(evType, { bubbles: true,
            cancelable: false, composed: true });
          dispatchCore(preClick.target, ev, evType, counter);
        });
      }
    }
    return !(cancelable && defaultPrevented);
  }
  // on<type> handler property (QuickJS
  // install_element_event_handler_property /
  // install_event_handler_property): the handler is a plain
  // listener record (capture/once/passive false) appended in
  // registration order; replacing removes every record for
  // the old function first, then appends, so a reassigned
  // handler moves to the end. fixedTarget is the window;
  // otherwise `this` must be a node (the prototype itself
  // reads null and ignores writes).
  function defineHandlerProperty(proto, type, fixedTarget) {
    Object.defineProperty(proto, "on" + type, {
      enumerable: true, configurable: true,
      get: function () {
        var target = fixedTarget ||
          (isNodeTarget(this) ? this : null);
        if (!target) return null;
        var m = handlersOf(target, false);
        var fn = m ? m.get(type) : undefined;
        return fn === undefined ? null : fn;
      },
      set: function (value) {
        var target = fixedTarget ||
          (isNodeTarget(this) ? this : null);
        if (!target) return;
        var m = handlersOf(target, true);
        var old = m.get(type);
        if (typeof old === "function") {
          removeListenerRecords(target, type, old);
        }
        if (typeof value === "function") {
          addListener(target, type, value, false, false, false);
          m.set(type, value);
        } else {
          m.delete(type);
        }
      }
    });
  }
  // GlobalEventHandlers names (QuickJS
  // GLOBAL_EVENT_HANDLER_NAMES), installed on Element and
  // Document prototypes below. The window gets only
  // popstate/hashchange/message/load/storage (plus a plain
  // onerror property) — QuickJS parity, so window.onresize
  // and friends are ordinary expando properties that never
  // fire as handlers.
  var GLOBAL_EVENT_HANDLER_NAMES = [
    "abort", "auxclick", "beforeinput", "blur", "cancel",
    "canplay", "canplaythrough", "change", "click", "close",
    "contextmenu", "cuechange", "dblclick", "drag", "dragend",
    "dragenter", "dragleave", "dragover", "dragstart", "drop",
    "durationchange", "emptied", "ended", "error", "focus",
    "focusin", "focusout", "formdata", "input", "invalid",
    "keydown", "keypress", "keyup", "load", "loadeddata",
    "loadedmetadata", "loadstart", "message", "mousedown",
    "mouseenter", "mouseleave", "mousemove", "mouseout",
    "mouseover", "mouseup", "mousewheel", "pause", "play",
    "playing", "progress", "ratechange", "reset", "resize",
    "scroll", "seeked", "seeking", "select", "slotchange",
    "stalled", "submit", "suspend", "timeupdate", "toggle",
    "volumechange", "waiting", "wheel"
  ];
  // Host-fired events (QuickJS dispatch_external /
  // dispatch_typed_external): cancelable by default, composed
  // except for the load/error/media/slotchange family,
  // isTrusted=false. init may name a constructor (ctor) and
  // carry its fields; extra fields copy onto the event (the
  // storage-event shape). Returns listeners invoked.
  function externalComposed(type) {
    return ["load", "error", "abort", "slotchange", "canplay",
      "canplaythrough", "durationchange", "emptied", "ended",
      "loadeddata", "loadedmetadata", "loadstart", "pause",
      "play", "playing", "progress", "ratechange", "seeked",
      "seeking", "stalled", "suspend", "timeupdate",
      "volumechange", "waiting"].indexOf(type) < 0;
  }
  function fireHostEvent(target, type, init) {
    var obj;
    if (target === "document") obj = documentObj;
    else if (typeof target === "number") obj = wrap(target);
    else obj = globalThis;
    if (!obj) return 0;
    var effective = {};
    if (init && typeof init === "object") {
      Object.keys(init).forEach(function (k) {
        effective[k] = init[k];
      });
    }
    if (effective.bubbles === undefined) effective.bubbles = false;
    if (effective.cancelable === undefined) {
      effective.cancelable = true;
    }
    if (effective.composed === undefined) {
      effective.composed = externalComposed(type);
    }
    var ctorName = effective.ctor || "Event";
    var Ctor = globalThis[ctorName];
    if (typeof Ctor !== "function") Ctor = EventCtor;
    var event = new Ctor(type, effective);
    Object.keys(effective).forEach(function (k) {
      if (["ctor", "bubbles", "cancelable", "composed", "type",
           "target", "currentTarget", "eventPhase",
           "defaultPrevented", "isTrusted", "timeStamp",
           "srcElement"].indexOf(k) < 0) {
        // Readonly event fields (R17 event ctors)
        // already took the value from the init dict.
        try { event[k] = effective[k]; } catch (e) {}
      }
    });
    var counter = { n: 0 };
    dispatchCore(obj, event, String(type), counter);
    return counter.n;
  }

  // --- Event constructors (QuickJS install_events shapes) ---
  // timeStamp reads the performance clock (stage D), as
  // QuickJS does (event_loop::LoopState::now_ms).
  var EventCtor = function Event(type, eventInit) {
    if (!(this instanceof EventCtor)) {
      throw new TypeError("Event constructor requires new");
    }
    this.type = String(type);
    this.bubbles = !!(eventInit && eventInit.bubbles);
    this.cancelable = !!(eventInit && eventInit.cancelable);
    this.composed = !!(eventInit && eventInit.composed);
    this.isTrusted = false;
    this.target = null;
    this.currentTarget = null;
    this.eventPhase = 0;
    this.srcElement = null;
    this.defaultPrevented = false;
    this.__pluto_cancel_bubble = false;
    this.__pluto_initialized = true;
    this.timeStamp = performanceNow();
  };
  EventCtor.NONE = 0;
  EventCtor.CAPTURING_PHASE = 1;
  EventCtor.AT_TARGET = 2;
  EventCtor.BUBBLING_PHASE = 3;
  EventCtor.prototype.preventDefault = function () {
    if (this.cancelable && !this.__pluto_in_passive) {
      this.defaultPrevented = true;
    }
  };
  EventCtor.prototype.stopPropagation = function () {
    this.cancelBubble = true;
  };
  EventCtor.prototype.stopImmediatePropagation = function () {
    this.cancelBubble = true;
    this.__pluto_stop_immediate = true;
  };
  Object.defineProperty(EventCtor.prototype, "cancelBubble", {
    get: function () { return !!this.__pluto_cancel_bubble; },
    set: function (v) { if (v) this.__pluto_cancel_bubble = true; },
    configurable: true, enumerable: true
  });
  EventCtor.prototype.initEvent = function (type, bubbles,
                                            cancelable) {
    if (this.__pluto_dispatching) return;
    if (arguments.length < 1) {
      throw new TypeError("Not enough arguments to Event.initEvent");
    }
    this.type = String(type);
    this.bubbles = !!bubbles;
    this.cancelable = !!cancelable;
    this.target = null;
    this.currentTarget = null;
    this.eventPhase = 0;
    this.defaultPrevented = false;
    this.__pluto_cancel_bubble = false;
    this.__pluto_stop_immediate = false;
    this.__pluto_initialized = true;
  };
  Object.defineProperty(EventCtor.prototype, "returnValue", {
    get: function () { return !this.defaultPrevented; },
    set: function (v) { if (!v) this.preventDefault(); },
    configurable: true, enumerable: true
  });
  EventCtor.prototype.composedPath = function () {
    var p = this.__pluto_path;
    return Array.isArray(p) ? p.slice() : [];
  };
  EventCtor.prototype.initUIEvent = function (type, bubbles,
      cancelable, view, detail) {
    if (this.__pluto_dispatching) return;
    this.initEvent(type, bubbles, cancelable);
    this.view = (view === undefined) ? null : view;
    this.detail = (detail === undefined) ? 0 : Number(detail);
  };
  function eventSubclass(name, base, initFields, requireNew) {
    var ctor = function (type, eventInit) {
      if (requireNew && !(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      base.call(this, type, eventInit);
      initFields(this, eventInit);
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = Object.create(base.prototype);
    ctor.prototype.constructor = ctor;
    globalThis[name] = ctor;
    return ctor;
  }
  var CustomEventCtor = eventSubclass("CustomEvent", EventCtor,
    function (self, init) {
      self.detail = (init && "detail" in init) ? init.detail : null;
    }, false);
  CustomEventCtor.prototype.initCustomEvent = function (type,
      bubbles, cancelable, detail) {
    if (this.__pluto_dispatching) return;
    this.initEvent(type, bubbles, cancelable);
    this.detail = (detail === undefined) ? null : detail;
  };
  var UIEventCtor = eventSubclass("UIEvent", EventCtor,
    function (self, init) {
      var view = (init && "view" in init) ? init.view : null;
      if (view !== null && view !== undefined &&
          view !== globalThis) {
        throw new TypeError("UIEvent view must be a Window or null");
      }
      self.view = (view === undefined || view === null) ? null : view;
      self.detail = (init && "detail" in init)
        ? Number(init.detail) : 0;
    }, true);
  eventSubclass("FocusEvent", UIEventCtor, function (self, init) {
    self.relatedTarget = (init && "relatedTarget" in init)
      ? init.relatedTarget : null;
  }, true);
  var MouseEventCtor = eventSubclass("MouseEvent", UIEventCtor,
    function (self, init) {
      self.__pluto_mouse_event = true;
      self.screenX = (init && "screenX" in init)
        ? Number(init.screenX) : 0;
      self.screenY = (init && "screenY" in init)
        ? Number(init.screenY) : 0;
      self.clientX = (init && "clientX" in init)
        ? Number(init.clientX) : 0;
      self.clientY = (init && "clientY" in init)
        ? Number(init.clientY) : 0;
      self.ctrlKey = !!(init && init.ctrlKey);
      self.shiftKey = !!(init && init.shiftKey);
      self.altKey = !!(init && init.altKey);
      self.metaKey = !!(init && init.metaKey);
      self.button = (init && "button" in init)
        ? Number(init.button) : 0;
      self.buttons = (init && "buttons" in init)
        ? Number(init.buttons) : 0;
      self.relatedTarget = (init && "relatedTarget" in init)
        ? init.relatedTarget : null;
    }, true);
  MouseEventCtor.prototype.getModifierState = function (key) {
    switch (key) {
      case "Control": return !!this.ctrlKey;
      case "Shift": return !!this.shiftKey;
      case "Alt": return !!this.altKey;
      case "Meta": return !!this.metaKey;
      default: return false;
    }
  };
  MouseEventCtor.prototype.initMouseEvent = function (type, bubbles,
      cancelable, view, detail, screenX, screenY, clientX,
      clientY, ctrlKey, altKey, shiftKey, metaKey, button,
      relatedTarget) {
    if (this.__pluto_dispatching) return;
    this.initUIEvent(type, bubbles, cancelable, view, detail);
    this.screenX = Number(screenX) || 0;
    this.screenY = Number(screenY) || 0;
    this.clientX = Number(clientX) || 0;
    this.clientY = Number(clientY) || 0;
    this.ctrlKey = !!ctrlKey;
    this.altKey = !!altKey;
    this.shiftKey = !!shiftKey;
    this.metaKey = !!metaKey;
    this.button = Number(button) || 0;
    this.relatedTarget = (relatedTarget === undefined)
      ? null : relatedTarget;
  };
  eventSubclass("WheelEvent", MouseEventCtor, function (self, init) {
    self.deltaX = (init && "deltaX" in init) ? Number(init.deltaX) : 0;
    self.deltaY = (init && "deltaY" in init) ? Number(init.deltaY) : 0;
    self.deltaZ = (init && "deltaZ" in init) ? Number(init.deltaZ) : 0;
    self.deltaMode = (init && "deltaMode" in init)
      ? Number(init.deltaMode) : 0;
  }, true);
  var KeyboardEventCtor = eventSubclass("KeyboardEvent",
    UIEventCtor, function (self, init) {
      self.key = (init && "key" in init) ? String(init.key) : "";
      self.code = (init && "code" in init) ? String(init.code) : "";
      self.location = (init && "location" in init)
        ? Number(init.location) : 0;
      self.repeat = !!(init && init.repeat);
      self.isComposing = !!(init && init.isComposing);
      self.ctrlKey = !!(init && init.ctrlKey);
      self.shiftKey = !!(init && init.shiftKey);
      self.altKey = !!(init && init.altKey);
      self.metaKey = !!(init && init.metaKey);
      self.charCode = (init && "charCode" in init)
        ? Number(init.charCode) : 0;
      self.keyCode = (init && "keyCode" in init)
        ? Number(init.keyCode) : 0;
      self.which = (init && "which" in init)
        ? Number(init.which) : 0;
    }, true);
  KeyboardEventCtor.prototype.getModifierState =
    MouseEventCtor.prototype.getModifierState;
  KeyboardEventCtor.prototype.initKeyboardEvent = function (type,
      bubbles, cancelable, view, key, location, modifiersList,
      repeat, locale) {
    if (this.__pluto_dispatching) return;
    this.initUIEvent(type, bubbles, cancelable, view, 0);
    this.key = (key === undefined) ? "" : String(key);
    this.location = Number(location) || 0;
    var mods = (modifiersList === undefined ||
                modifiersList === null)
      ? [] : String(modifiersList).split(" ");
    this.ctrlKey = mods.indexOf("Control") !== -1;
    this.shiftKey = mods.indexOf("Shift") !== -1;
    this.altKey = mods.indexOf("Alt") !== -1;
    this.metaKey = mods.indexOf("Meta") !== -1;
    this.repeat = !!repeat;
    this.locale = (locale === undefined) ? "" : String(locale);
  };
  eventSubclass("CompositionEvent", UIEventCtor,
    function (self, init) {
      self.data = (init && "data" in init) ? String(init.data) : "";
    }, true);
  eventSubclass("TouchEvent", UIEventCtor, function (self, init) {
    self.touches = (init && "touches" in init && init.touches)
      ? init.touches : [];
    self.targetTouches = (init && "targetTouches" in init &&
      init.targetTouches) ? init.targetTouches : [];
    self.changedTouches = (init && "changedTouches" in init &&
      init.changedTouches) ? init.changedTouches : [];
    self.ctrlKey = !!(init && init.ctrlKey);
    self.shiftKey = !!(init && init.shiftKey);
    self.altKey = !!(init && init.altKey);
    self.metaKey = !!(init && init.metaKey);
  }, true);
  eventSubclass("GamepadEvent", EventCtor, function (self, init) {
    self.gamepad = (init && "gamepad" in init) ? init.gamepad : null;
  }, true);
  eventSubclass("InputEvent", EventCtor, function (self, init) {
    self.data = (init && "data" in init) ? init.data : null;
    self.inputType = (init && "inputType" in init)
      ? String(init.inputType) : "";
  }, false);
  eventSubclass("PopStateEvent", EventCtor, function (self, init) {
    self.state = (init && "state" in init) ? init.state : null;
  }, false);
  eventSubclass("HashChangeEvent", EventCtor,
    function (self, init) {
      self.oldURL = (init && "oldURL" in init)
        ? String(init.oldURL) : "";
      self.newURL = (init && "newURL" in init)
        ? String(init.newURL) : "";
    }, false);
  eventSubclass("PageTransitionEvent", EventCtor,
    function (self, init) {
      self.persisted = !!(init && init.persisted);
    }, true);
  eventSubclass("SecurityPolicyViolationEvent", EventCtor,
    function (self, init) {
      self.blockedURI = (init && "blockedURI" in init)
        ? String(init.blockedURI) : "";
      self.violatedDirective = (init && "violatedDirective" in init)
        ? String(init.violatedDirective) : "";
      self.effectiveDirective = (init && "effectiveDirective" in init)
        ? String(init.effectiveDirective) : "";
      self.originalPolicy = (init && "originalPolicy" in init)
        ? String(init.originalPolicy) : "";
      self.documentURI = (init && "documentURI" in init)
        ? String(init.documentURI) : "";
      self.disposition = (init && "disposition" in init)
        ? String(init.disposition) : "enforce";
      self.sourceFile = (init && "sourceFile" in init)
        ? String(init.sourceFile) : "";
      self.lineNumber = (init && "lineNumber" in init)
        ? Number(init.lineNumber) : 0;
      self.columnNumber = (init && "columnNumber" in init)
        ? Number(init.columnNumber) : 0;
      self.statusCode = (init && "statusCode" in init)
        ? Number(init.statusCode) : 0;
      self.referrer = (init && "referrer" in init)
        ? String(init.referrer) : "";
    }, false);
  // MessageEvent / ErrorEvent (QuickJS worker.rs
  // install_message_event_globals, installed in the page realm).
  eventSubclass("MessageEvent", EventCtor, function (self, init) {
    self.data = (init && "data" in init) ? init.data : null;
    self.origin = (init && "origin" in init)
      ? String(init.origin) : "";
    self.lastEventId = (init && "lastEventId" in init)
      ? String(init.lastEventId) : "";
    self.source = (init && "source" in init) ? init.source : null;
    self.ports = (init && init.ports) ? init.ports : [];
  }, true);
  eventSubclass("ErrorEvent", EventCtor, function (self, init) {
    self.message = (init && "message" in init)
      ? String(init.message) : "";
    self.filename = (init && "filename" in init)
      ? String(init.filename) : "";
    self.lineno = (init && "lineno" in init)
      ? Number(init.lineno) : 0;
    self.colno = (init && "colno" in init) ? Number(init.colno) : 0;
    self.error = (init && "error" in init) ? init.error : null;
  }, true);
  // api178.js eventClass family: plain init fields with
  // defaults, no coercion (init value wins unless undefined).
  function apiEventClass(name, base, props) {
    eventSubclass(name, base, function (self, init) {
      var o = init || {};
      Object.keys(props).forEach(function (prop) {
        self[prop] = o[prop] !== undefined ? o[prop] : props[prop];
      });
    }, true);
  }
  apiEventClass("PointerEvent", MouseEventCtor, {
    pointerId: 0, width: 1, height: 1, pressure: 0,
    tangentialPressure: 0, tiltX: 0, tiltY: 0, twist: 0,
    pointerType: "", isPrimary: false
  });
  apiEventClass("DragEvent", MouseEventCtor, { dataTransfer: null });
  apiEventClass("ClipboardEvent", EventCtor,
    { clipboardData: null });
  apiEventClass("StorageEvent", EventCtor, {
    key: null, oldValue: null, newValue: null, url: "",
    storageArea: null
  });
  apiEventClass("PromiseRejectionEvent", EventCtor,
    { promise: null, reason: undefined });
  apiEventClass("BeforeUnloadEvent", EventCtor,
    { returnValue: "" });
  apiEventClass("AnimationEvent", EventCtor, {
    animationName: "", elapsedTime: 0, pseudoElement: ""
  });
  apiEventClass("TransitionEvent", EventCtor, {
    propertyName: "", elapsedTime: 0, pseudoElement: ""
  });
  apiEventClass("DeviceMotionEvent", EventCtor, {
    acceleration: null, accelerationIncludingGravity: null,
    rotationRate: null, interval: 0
  });
  apiEventClass("DeviceOrientationEvent", EventCtor, {
    alpha: null, beta: null, gamma: null, absolute: false
  });
  globalThis.Event = EventCtor;
  // EventTarget is a real constructor (QuickJS record 129):
  // a standalone target whose events never propagate.
  var EventTargetCtor = function EventTarget() {
    if (!this || this === globalThis ||
        typeof this !== "object") {
      throw new TypeError("EventTarget constructor requires new");
    }
    standaloneTargets.add(this);
    return this;
  };
  EventTargetCtor.prototype = EventTargetProto;
  Object.defineProperty(EventTargetProto, "constructor",
    { value: EventTargetCtor, writable: true,
      configurable: true });
  // Record 180: window instanceof EventTarget/Window
  // without reparenting the global object (tok-js breaks
  // dispatch/timers when the global's proto is replaced).
  Object.defineProperty(EventTargetCtor, Symbol.hasInstance, {
    value: function (obj) {
      return obj === globalThis ||
        (obj && typeof obj === "object" &&
         chainIncludes(obj, EventTargetProto));
    } });

  var NodeProto = Object.create(EventTargetProto);
  var ElementProto = Object.create(NodeProto);
  // R3: HTMLElement is a distinct prototype inheriting
  // Element (tag prototypes + unknown HTML elements chain
  // here; non-HTML-namespace elements stay on ElementProto).
  var HTMLElementProto = Object.create(ElementProto);
  var CharacterDataProto = Object.create(NodeProto);
  var TextProto = Object.create(CharacterDataProto);
  var CommentProto = Object.create(CharacterDataProto);
  var DocumentProto = Object.create(NodeProto);
  var HTMLDocumentProto = Object.create(DocumentProto);
  var FragmentProto = Object.create(NodeProto);
  // ShadowRoot.prototype (proto: DocumentFragment, QuickJS
  // record 160); host/mode/innerHTML/getElementById methods
  // land in prelude part 4 (stage J).
  var ShadowRootProto = Object.create(FragmentProto);
  var TokenListProto = {};
  [["Node", NodeProto], ["Element", ElementProto],
   ["HTMLElement", HTMLElementProto],
   ["CharacterData", CharacterDataProto],
   ["Text", TextProto], ["Comment", CommentProto],
   ["Document", DocumentProto],
   ["HTMLDocument", HTMLDocumentProto],
   ["DocumentFragment", FragmentProto],
   ["ShadowRoot", ShadowRootProto],
   ["DOMTokenList", TokenListProto]].forEach(function (pair) {
    Object.defineProperty(pair[1], Symbol.toStringTag,
      { value: pair[0], configurable: true });
  });
  // Per-tag element prototypes (QuickJS record 177): plain
  // Element children so instanceof HTMLDivElement etc. works.
  var TAG_INTERFACES = {
    a: "HTMLAnchorElement", area: "HTMLAreaElement",
    base: "HTMLBaseElement", blockquote: "HTMLQuoteElement",
    body: "HTMLBodyElement", br: "HTMLBRElement",
    button: "HTMLButtonElement", canvas: "HTMLCanvasElement",
    data: "HTMLDataElement", datalist: "HTMLDataListElement",
    details: "HTMLDetailsElement", dialog: "HTMLDialogElement",
    div: "HTMLDivElement", dl: "HTMLDListElement",
    embed: "HTMLEmbedElement", fieldset: "HTMLFieldSetElement",
    form: "HTMLFormElement", h1: "HTMLHeadingElement",
    h2: "HTMLHeadingElement", h3: "HTMLHeadingElement",
    h4: "HTMLHeadingElement", h5: "HTMLHeadingElement",
    h6: "HTMLHeadingElement", head: "HTMLHeadElement",
    hr: "HTMLHRElement", html: "HTMLHtmlElement",
    iframe: "HTMLIFrameElement", img: "HTMLImageElement",
    input: "HTMLInputElement", label: "HTMLLabelElement",
    legend: "HTMLLegendElement", li: "HTMLLIElement",
    link: "HTMLLinkElement", map: "HTMLMapElement",
    menu: "HTMLMenuElement", meta: "HTMLMetaElement",
    meter: "HTMLMeterElement", object: "HTMLObjectElement",
    ol: "HTMLOListElement", optgroup: "HTMLOptGroupElement",
    option: "HTMLOptionElement", output: "HTMLOutputElement",
    p: "HTMLParagraphElement", picture: "HTMLPictureElement",
    pre: "HTMLPreElement", progress: "HTMLProgressElement",
    q: "HTMLQuoteElement", script: "HTMLScriptElement",
    select: "HTMLSelectElement", slot: "HTMLSlotElement",
    source: "HTMLSourceElement", span: "HTMLSpanElement",
    style: "HTMLStyleElement", table: "HTMLTableElement",
    tbody: "HTMLTableSectionElement", td: "HTMLTableCellElement",
    template: "HTMLTemplateElement", textarea: "HTMLTextAreaElement",
    tfoot: "HTMLTableSectionElement", th: "HTMLTableCellElement",
    thead: "HTMLTableSectionElement", time: "HTMLTimeElement",
    title: "HTMLTitleElement", tr: "HTMLTableRowElement",
    track: "HTMLTrackElement", ul: "HTMLUListElement",
    audio: "HTMLAudioElement", video: "HTMLVideoElement"
  };
  var tagProtos = {}; // interface name -> prototype
  Object.keys(TAG_INTERFACES).forEach(function (tag) {
    var name = TAG_INTERFACES[tag];
    if (!tagProtos[name]) {
      tagProtos[name] = Object.create(HTMLElementProto);
      Object.defineProperty(tagProtos[name], Symbol.toStringTag,
        { value: name, configurable: true });
    }
  });

  // --- wrapper identity ---
  var wrapperHandles = new WeakMap(); // wrapper -> handle
  var identityCache = new Map(); // handle -> wrapper
  var cacheGeneration = -1;
  var cachedDocHandle = 0;
  var documentObj = null; // assigned below (family-1 singleton)
  function refreshGeneration() {
    var gen = hNum(OP_GENERATION, 0);
    if (gen !== cacheGeneration) {
      // A host swap is a new document: drop window/document
      // listeners registered against the previous host. The
      // first sync (cacheGeneration -1) is not a swap: a page
      // script may register window listeners before anything
      // calls refreshGeneration, and clearing here would drop
      // the current document's own listeners (record126 load).
      // Do not clear window/document listeners here: production
      // host generation can bump after parse-time scripts register
      // message/load listeners for the same document; realm reset
      // already drops the listener store for a new document.
      cacheGeneration = gen;
      identityCache.clear();
      cachedDocHandle = gen === 0 ? 0 : hNum(OP_DOCUMENT_NODE, 0);
    }
    return gen;
  }
  function wrap(handle) {
    if (!handle || handle < 0) return null;
    refreshGeneration();
    if (handle === cachedDocHandle && documentObj) return documentObj;
    var existing = identityCache.get(handle);
    if (existing) return existing;
    var type = hNum(OP_NODE_TYPE, handle);
    var proto = NodeProto;
    if (type === 1) {
      var tag = hStr(OP_TAG_NAME, handle);
      var iface = tag ? TAG_INTERFACES[tag.toLowerCase()] : null;
      if (iface) proto = tagProtos[iface];
      else {
        var ns = hStr(OP_NAMESPACE, handle);
        proto = (ns === null || ns === "" ||
                 ns === "http://www.w3.org/1999/xhtml")
          ? HTMLElementProto : ElementProto;
      }
    } else if (type === 3) proto = TextProto;
    else if (type === 8) proto = CommentProto;
    else if (type === 9) proto = HTMLDocumentProto;
    else if (type === 11) {
      if (isShadowRootHandle(handle)) {
        proto = ShadowRootProto;
        if (!globalThis.__plutoShadowSeen) {
          globalThis.__plutoShadowSeen = true;
          hNum(1078, 0); // stage I/J active (checkpoint path)
        }
      } else proto = FragmentProto;
    }
    var obj = Object.create(proto);
    wrapperHandles.set(obj, handle);
    identityCache.set(handle, obj);
    return obj;
  }
  function wrapList(handles) {
    return handles.map(function (h) { return wrap(h); });
  }
  // Stage J custom-element construction: tok-js class
  // super() ignores the base constructor's return value (and
  // has no new.target), so the HTMLElement shim cannot hand
  // the existing element back the way the QuickJS shim does.
  // Instead the constructor's fresh `this` becomes the
  // wrapper: same handle, identity cache repointed, listener/
  // handler stores and expandos carried over. A reference
  // taken before upgrade keeps working as a node wrapper but
  // is no longer === the upgraded element (documented
  // divergence; QuickJS keeps one object).
  function transplantWrapper(el, obj) {
    if (!el || el === obj) return obj;
    var h = wrapperHandles.get(el);
    if (h === undefined) return obj;
    wrapperHandles.set(obj, h);
    identityCache.set(h, obj);
    var listeners = listenerStore.get(el);
    if (listeners) listenerStore.set(obj, listeners);
    var handlers = handlerStore.get(el);
    if (handlers) handlerStore.set(obj, handlers);
    if (typeof classListCache !== "undefined") {
      var cl = classListCache.get(el);
      if (cl) classListCache.set(obj, cl);
      var ds = datasetCache.get(el);
      if (ds) datasetCache.set(obj, ds);
    }
    Object.getOwnPropertyNames(el).forEach(function (k) {
      if (!(k in obj)) {
        try { obj[k] = el[k]; } catch (e) { /* read-only */ }
      }
    });
    return obj;
  }
  // The handle behind `this`/an argument. Non-wrappers throw
  // the QuickJS TypeError; the document singleton resolves its
  // handle fresh (the host may have been swapped since the
  // prelude installed).
  function handleOf(obj) {
    if (obj === documentObj && documentObj) {
      refreshGeneration();
      return cachedDocHandle;
    }
    var h = (obj && typeof obj === "object") ? wrapperHandles.get(obj)
                                            : undefined;
    if (h === undefined) {
      throw new TypeError("called on a non-Node object");
    }
    return h;
  }
  function nodeArg(value) {
    if (!value || typeof value !== "object" ||
        (value !== documentObj && wrapperHandles.get(value) === undefined)) {
      throw new TypeError("argument is not a Node");
    }
    return handleOf(value);
  }
  function childrenHandles(handle) {
    return parseHandles(hStr(OP_CHILDREN, handle));
  }
  function parentHandle(handle) {
    var p = hNum(OP_PARENT, handle);
    return p > 0 ? p : 0;
  }
  function rootHandle(handle) {
    var cur = handle;
    var p = parentHandle(cur);
    while (p) { cur = p; p = parentHandle(cur); }
    return cur;
  }
  // --- Node.prototype ---
  defAccessor(NodeProto, "textContent",
    function () { return hStr(OP_TEXT_CONTENT, handleOf(this)); },
    function (v) {
      var h = handleOf(this);
      var oldChildren = childrenHandles(h);
      if (hNum(OP_SET_TEXT_CONTENT, h, domString(v)) !== 1) {
        throw new TypeError("the node is no longer in the document");
      }
      oldChildren.forEach(function (kid) {
        ceRemovedHook(wrap(kid));
      });
      mutationMaybe();
    });
  // innerText (op 1092): rendered text, same host walk as
  // the QuickJS getter; no host/stale reads "".
  defGetter(ElementProto, "innerText", function () {
    return hStr(1092, handleOf(this)) || "";
  });
  defGetter(NodeProto, "parentNode", function () {
    return wrap(parentHandle(handleOf(this)));
  });
  defGetter(NodeProto, "parentElement", function () {
    var p = parentHandle(handleOf(this));
    return p && hNum(OP_NODE_TYPE, p) === 1 ? wrap(p) : null;
  });
  // childNodes: a plain Array snapshot per access (QuickJS M4).
  defGetter(NodeProto, "childNodes", function () {
    return wrapList(childrenHandles(handleOf(this)));
  });
  function sibling(which) {
    return function () {
      var h = handleOf(this);
      if (which === "first" || which === "last") {
        var kids = childrenHandles(h);
        return wrap(which === "first" ? kids[0] : kids[kids.length - 1]);
      }
      var p = parentHandle(h);
      if (!p) return null;
      var sibs = childrenHandles(p);
      var i = sibs.indexOf(h);
      if (i < 0) return null;
      var step = (which === "next" || which === "nextEl") ? 1 : -1;
      for (var j = i + step; j >= 0 && j < sibs.length; j += step) {
        if (which === "next" || which === "prev" ||
            hNum(OP_NODE_TYPE, sibs[j]) === 1) {
          return wrap(sibs[j]);
        }
      }
      return null;
    };
  }
  defGetter(NodeProto, "firstChild", sibling("first"));
  defGetter(NodeProto, "lastChild", sibling("last"));
  defGetter(NodeProto, "nextSibling", sibling("next"));
  defGetter(NodeProto, "previousSibling", sibling("prev"));
  defGetter(NodeProto, "nextElementSibling", sibling("nextEl"));
  defGetter(NodeProto, "previousElementSibling", sibling("prevEl"));
  defGetter(NodeProto, "nodeType", function () {
    var t = hNum(OP_NODE_TYPE, handleOf(this));
    return t < 0 ? null : t;
  });
  defGetter(NodeProto, "nodeName", function () {
    return hStr(OP_NODE_NAME, handleOf(this));
  });
  // nodeValue (RT6 React proof): character-data nodes
  // (Text/CDATA/PI/Comment) read/write their data; every
  // other node reads null and ignores writes. It was
  // missing entirely, so React's commitTextUpdate
  // (`textInstance.nodeValue = next`) set a plain expando
  // and re-rendered text never reached the DOM.
  defAccessor(NodeProto, "nodeValue",
    function () {
      var h = handleOf(this);
      var t = hNum(OP_NODE_TYPE, h);
      if (t === 3 || t === 4 || t === 7 || t === 8)
        return hStr(OP_CHARACTER_DATA, h);
      return null;
    },
    function (v) {
      var h = handleOf(this);
      var t = hNum(OP_NODE_TYPE, h);
      if (t === 3 || t === 4 || t === 7 || t === 8) {
        hNum(OP_SET_CHARACTER_DATA, h,
          v === null ? "" : domString(v));
        mutationMaybe();
      }
    });
  defGetter(NodeProto, "namespaceURI", function () {
    var ns = hStr(OP_NAMESPACE, handleOf(this));
    if (ns === null) return null;
    return ns === "" ? "http://www.w3.org/1999/xhtml" : ns;
  });
  defGetter(NodeProto, "ownerDocument", function () {
    var h = handleOf(this);
    if (hNum(OP_NODE_TYPE, h) === 9) return null;
    var root = rootHandle(h);
    if (hNum(OP_NODE_TYPE, root) === 9) return wrap(root);
    refreshGeneration();
    return wrap(cachedDocHandle);
  });
  defGetter(NodeProto, "isConnected", function () {
    // Through shadow boundaries (QuickJS record 160): a
    // shadow-internal node is connected iff its host is.
    return isConnectedHandle(handleOf(this));
  });
  defGetter(NodeProto, "assignedSlot", function () {
    var h;
    try { h = handleOf(this); } catch (e) { return null; }
    return wrap(assignedSlotHandle(h));
  });
  defMethod(NodeProto, "appendChild", function (child) {
    var parent = handleOf(this);
    var childHandle = nodeArg(child);
    var wasConnected = isConnectedHandle(childHandle);
    checkStatus(hNum(OP_APPEND_CHILD, parent, String(childHandle)));
    ceSubtreeHook(child, wasConnected);
    mutationMaybe();
    return child;
  });
  defMethod(NodeProto, "insertBefore", function (child, siblingNode) {
    var parent = handleOf(this);
    var childHandle = nodeArg(child);
    var sib = (siblingNode === null || siblingNode === undefined)
      ? 0 : nodeArg(siblingNode);
    var wasConnected = isConnectedHandle(childHandle);
    checkStatus(hNum(OP_INSERT_BEFORE, parent,
                     String(childHandle), String(sib)));
    ceSubtreeHook(child, wasConnected);
    mutationMaybe();
    return child;
  });
  defMethod(NodeProto, "removeChild", function (child) {
    var parent = handleOf(this);
    var childHandle = nodeArg(child);
    checkStatus(hNum(OP_REMOVE_CHILD, parent, String(childHandle)));
    ceRemovedHook(child);
    mutationMaybe();
    return child;
  });
  defMethod(NodeProto, "replaceChild", function (newNode, oldNode) {
    var parent = handleOf(this);
    var newHandle = nodeArg(newNode);
    var oldHandle = nodeArg(oldNode);
    var wasConnected = isConnectedHandle(newHandle);
    checkStatus(hNum(OP_REPLACE_CHILD, parent,
                     String(newHandle), String(oldHandle)));
    ceRemovedHook(oldNode);
    ceSubtreeHook(newNode, wasConnected);
    mutationMaybe();
    return oldNode;
  });
  defMethod(NodeProto, "cloneNode", function (deep) {
    var handle = hNum(OP_CLONE_NODE, handleOf(this),
                      deep ? "1" : "0");
    var cloned = wrap(handle);
    // A clone of a custom element upgrades, detached
    // (QuickJS record 156); return the post-upgrade wrapper.
    ceSubtreeHook(cloned, false);
    return wrap(handle) || cloned;
  });
  defMethod(NodeProto, "remove", function () {
    var h = handleOf(this);
    var p = parentHandle(h);
    if (p) {
      checkStatus(hNum(OP_REMOVE_CHILD, p, String(h)));
      ceRemovedHook(this);
      mutationMaybe();
    }
  });
  defMethod(NodeProto, "contains", function (other) {
    var h = handleOf(this);
    if (other === null || other === undefined) return false;
    var cur = nodeArg(other);
    while (cur) {
      if (cur === h) return true;
      cur = parentHandle(cur);
    }
    return false;
  });
  defMethod(NodeProto, "hasChildNodes", function () {
    return childrenHandles(handleOf(this)).length > 0;
  });
  defMethod(NodeProto, "getRootNode", function (options) {
    var h = handleOf(this);
    // {composed: true} climbs through hosts (QuickJS record
    // 160; a non-boolean composed reads false there).
    var composed = !!(options && typeof options === "object" &&
                      options.composed === true);
    return wrap(composed ? composedRootHandle(h)
                         : treeRootHandle(h));
  });
  defMethod(NodeProto, "compareDocumentPosition", function (other) {
    var h = handleOf(this);
    var o = nodeArg(other);
    if (h === o) return 0;
    function chain(x) {
      var out = [];
      var cur = x;
      while (cur) { out.push(cur); cur = parentHandle(cur); }
      return out;
    }
    var selfChain = chain(h), otherChain = chain(o);
    if (selfChain[selfChain.length - 1] !==
        otherChain[otherChain.length - 1]) {
      return 1 | 32 | 2; // DISCONNECTED|IMPLEMENTATION_SPECIFIC|PRECEDING
    }
    if (otherChain.indexOf(h) >= 0) return 16 | 4; // CONTAINED_BY|FOLLOWING
    if (selfChain.indexOf(o) >= 0) return 8 | 2; // CONTAINS|PRECEDING
    var common = selfChain[selfChain.length - 1];
    for (var i = 0; i < selfChain.length; i++) {
      if (otherChain.indexOf(selfChain[i]) >= 0) {
        common = selfChain[i];
        break;
      }
    }
    function childOnPath(ch) {
      var pos = ch.indexOf(common);
      return ch[Math.max(0, pos - 1)];
    }
    var kids = childrenHandles(common);
    return kids.indexOf(childOnPath(selfChain)) <
           kids.indexOf(childOnPath(otherChain)) ? 4 : 2;
  });
  defMethod(NodeProto, "normalize", function () {
    function norm(handle) {
      for (;;) {
        var kids = childrenHandles(handle);
        var fixed = false;
        for (var i = 0; i < kids.length; i++) {
          if (hNum(OP_NODE_TYPE, kids[i]) !== 3) continue;
          var data = hStr(OP_CHARACTER_DATA, kids[i]) || "";
          if (data === "") {
            fixed = hNum(OP_REMOVE_CHILD, handle, String(kids[i])) === 0;
            break;
          }
          if (i + 1 < kids.length &&
              hNum(OP_NODE_TYPE, kids[i + 1]) === 3) {
            var next = hStr(OP_CHARACTER_DATA, kids[i + 1]) || "";
            fixed = hNum(OP_SET_CHARACTER_DATA, kids[i], data + next) === 1 &&
              hNum(OP_REMOVE_CHILD, handle, String(kids[i + 1])) === 0;
            break;
          }
        }
        if (!fixed) break;
      }
      childrenHandles(handle).forEach(norm);
    }
    norm(handleOf(this));
    mutationMaybe();
  });

  // CharacterData.data (Text/Comment inherit).
  defAccessor(CharacterDataProto, "data",
    function () { return hStr(OP_CHARACTER_DATA, handleOf(this)); },
    function (v) {
      if (hNum(OP_SET_CHARACTER_DATA, handleOf(this), domString(v)) !== 1) {
        throw new TypeError(
          "CharacterData.data: the node is not a text or comment node");
      }
      mutationMaybe();
    });
  // --- live HTMLCollection (children / getElementsBy*) ---
  // Same Proxy shape as the QuickJS factory: live on every
  // access through OP_COLLECTION, length/item/namedItem,
  // indexed + named (id/name) access, iterator, ownKeys.
  function collectionHandles(kind, scope, arg, arg2) {
    return parseHandles(hStr(OP_COLLECTION, scope, kind,
                             (arg || "") + "\n" + (arg2 || "")));
  }
  function namedItemHandle(items, name) {
    if (!name) return 0;
    for (var i = 0; i < items.length; i++) {
      if (hStr(OP_NAMESPACE, items[i]) !== "") continue;
      if (hStr(OP_GET_ATTRIBUTE, items[i], "id") === name ||
          hStr(OP_GET_ATTRIBUTE, items[i], "name") === name) {
        return items[i];
      }
    }
    return 0;
  }
  function collectionNames(items) {
    var out = [];
    items.forEach(function (h) {
      if (hStr(OP_NAMESPACE, h) !== "") return;
      ["id", "name"].forEach(function (attr) {
        var v = hStr(OP_GET_ATTRIBUTE, h, attr);
        if (v && out.indexOf(v) < 0) out.push(v);
      });
    });
    return out;
  }
  function makeCollection(kind, scope, arg, arg2) {
    var target = {};
    function items() { return collectionHandles(kind, scope, arg, arg2); }
    function isIndex(prop) {
      if (typeof prop !== "string" || prop === "") return false;
      var n = Number(prop);
      return String(n) === prop && Number.isInteger(n) &&
        n >= 0 && n < 4294967295;
    }
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (prop === "length" || prop === "item" || prop === "namedItem") {
          if (receiver !== proxy) {
            throw new TypeError(
              "HTMLCollection method called on incompatible receiver");
          }
          if (prop === "length") return items().length;
          if (prop === "item") {
            return function (index) {
              var i = Number(index) >>> 0;
              var list = items();
              return i < list.length ? wrap(list[i]) : null;
            };
          }
          return function (name) {
            return wrap(namedItemHandle(items(), String(name)));
          };
        }
        if (prop === Symbol.iterator) {
          return function () {
            var list = items();
            var i = 0;
            return {
              next: function () {
                return i < list.length
                  ? { value: wrap(list[i++]), done: false }
                  : { value: undefined, done: true };
              }
            };
          };
        }
        if (typeof prop === "string") {
          if (isIndex(prop)) {
            var list2 = items();
            var idx = Number(prop);
            return idx < list2.length ? wrap(list2[idx]) : undefined;
          }
          if (prop !== "") {
            var named = namedItemHandle(items(), prop);
            if (named) return wrap(named);
          }
          return Reflect.get(t, prop, receiver);
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value, receiver) {
        if (receiver !== proxy) return Reflect.set(t, prop, value, receiver);
        if (typeof prop === "string") {
          if (prop === "length" || prop === "item" ||
              prop === "namedItem") return false;
          if (isIndex(prop)) return false;
          if (prop !== "" && namedItemHandle(items(), prop)) return false;
        }
        return Reflect.set(t, prop, value);
      },
      deleteProperty: function (t, prop) {
        if (typeof prop === "string") {
          if (isIndex(prop) && Number(prop) < items().length) return false;
          if (prop !== "" && namedItemHandle(items(), prop)) return false;
        }
        return Reflect.deleteProperty(t, prop);
      },
      defineProperty: function (t, prop, desc) {
        if (typeof prop === "string") {
          if (isIndex(prop)) return false;
          if (prop !== "" && namedItemHandle(items(), prop)) return false;
        }
        return Reflect.defineProperty(t, prop, desc);
      },
      has: function (t, prop) {
        if (prop === "length" || prop === "item" ||
            prop === "namedItem") return true;
        if (prop === Symbol.iterator) return true;
        if (typeof prop === "string") {
          if (isIndex(prop)) return Number(prop) < items().length;
          if (prop !== "") return !!namedItemHandle(items(), prop);
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = [];
        var list = items();
        for (var i = 0; i < list.length; i++) keys.push(String(i));
        collectionNames(list).forEach(function (name) { keys.push(name); });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string") {
          if (isIndex(prop)) {
            var list = items();
            var i = Number(prop);
            if (i < list.length) {
              return { value: wrap(list[i]), writable: false,
                       enumerable: true, configurable: true };
            }
            return undefined;
          }
          if (prop === "length") {
            return { value: items().length, writable: false,
                     enumerable: true, configurable: true };
          }
          if (prop !== "") {
            var named = namedItemHandle(items(), prop);
            if (named) {
              return { value: wrap(named), writable: false,
                       enumerable: false, configurable: true };
            }
          }
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    return proxy;
  }

  // Shared ParentNode queries (Element / DocumentFragment /
  // Document). Invalid selector: null / [] (QuickJS departure).
  function installQueries(proto, full) {
    defMethod(proto, "querySelector", function (selector) {
      return wrap(hNum(OP_QUERY_SELECTOR, handleOf(this),
                       domString(selector)));
    });
    defMethod(proto, "querySelectorAll", function (selector) {
      return wrapList(parseHandles(
        hStr(OP_QUERY_SELECTOR_ALL, handleOf(this), domString(selector))));
    });
    if (!full) return;
    defMethod(proto, "getElementsByTagName", function (tag) {
      return makeCollection("tag", handleOf(this), domString(tag), "");
    });
    defMethod(proto, "getElementsByClassName", function (classes) {
      var text = domString(classes);
      if (!/\S/.test(text)) return []; // QuickJS: plain Array
      return makeCollection("class", handleOf(this), text, "");
    });
    // Document in spec; QuickJS host also installs it on
    // elements, mirror that. Google xjs threw
    // "getElementsByName is not a function" on-box
    // 2026-12-23 — tok prelude never installed it.
    // Snapshot via attribute selector.
    if (full) {
      defMethod(proto, "getElementsByName", function (name) {
        var text = domString(name)
          .replace(/\\/g, "\\\\").replace(/"/g, '\\"');
        return wrapList(parseHandles(hStr(
          OP_QUERY_SELECTOR_ALL, handleOf(this),
          '[name="' + text + '"]')));
      });
    }
  }
  function childrenGetter() {
    return makeCollection("children", handleOf(this), "", "");
  }

  // --- Element.prototype ---
  defGetter(ElementProto, "tagName", function () {
    var h = handleOf(this);
    var tag = hStr(OP_TAG_NAME, h);
    if (tag === null) return null;
    var ns = hStr(OP_NAMESPACE, h);
    return (ns === null || ns === "") ? tag.toUpperCase() : tag;
  });
  [["id", "id"], ["className", "class"], ["lang", "lang"],
   ["hreflang", "hreflang"], ["title", "title"]
  ].forEach(function (pair) {
    defAccessor(ElementProto, pair[0],
      function () {
        return hStr(OP_GET_ATTRIBUTE, handleOf(this), pair[1]) || "";
      },
      function (v) {
        var h = handleOf(this);
        var text = domString(v);
        var old = hStr(OP_GET_ATTRIBUTE, h, pair[1]);
        if (hNum(OP_SET_ATTRIBUTE, h, pair[1], text) !== 1) {
          throw new TypeError("the element is no longer in the document");
        }
        ceAttributeHook(h, pair[1], old, text);
        mutationMaybe();
      });
  });
  defGetter(ElementProto, "children", childrenGetter);
  function elementChildren(handle) {
    return childrenHandles(handle).filter(function (h) {
      return hNum(OP_NODE_TYPE, h) === 1;
    });
  }
  defGetter(ElementProto, "childElementCount", function () {
    return elementChildren(handleOf(this)).length;
  });
  defGetter(ElementProto, "firstElementChild", function () {
    return wrap(elementChildren(handleOf(this))[0]);
  });
  defGetter(ElementProto, "lastElementChild", function () {
    var list = elementChildren(handleOf(this));
    return wrap(list[list.length - 1]);
  });

  function validateAttrName(name) {
    if (!/^[A-Za-z_:][A-Za-z0-9_.:-]*$/.test(name)) {
      throw domError("InvalidCharacterError",
        "the attribute name contains an invalid character");
    }
  }
  // Record 180: Element.animate (tok parity with QuickJS
  // WAAPI). Keyframes: array form, property-indexed form,
  // null/undefined/[] = legal no-effect animation. The host
  // queues the animation in the real animation engine
  // (op 1105); controls go through op 1106. playState /
  // currentTime are tracked JS-side (host has no finish
  // event plumbed to JS yet — same limit as api178).
  var liveAnimations180 = globalThis.__plutoLiveAnimations180 ||
    (globalThis.__plutoLiveAnimations180 = new Set());
  defMethod(ElementProto, "animate", function (keyframes, options) {
    var handle = handleOf(this);
    var steps = [];
    function kebab(name) {
      if (name === "cssFloat") return "float";
      if (name === "cssOffset") return "offset";
      return name.replace(/[A-Z]/g, function (ch) {
        return "-" + ch.toLowerCase();
      });
    }
    function distribute(list) {
      var n = list.length, i, j;
      for (i = 0; i < n; i++) {
        if (list[i] === null || list[i] === undefined) {
          var prev = i === 0 ? 0 : list[i - 1];
          j = i;
          while (j < n &&
                 (list[j] === null || list[j] === undefined)) j++;
          var next = j === n ? 1 : list[j];
          var span = j - i + 1;
          for (var k = i; k < j; k++) {
            list[k] = prev + (next - prev) * (k - i + 1) / span;
          }
          i = j - 1;
        }
      }
      return list;
    }
    if (Array.isArray(keyframes)) {
      var offsets = distribute(keyframes.map(function (kf) {
        return kf && kf.offset !== undefined && kf.offset !== null
          ? Number(kf.offset) : null;
      }));
      keyframes.forEach(function (kf, i) {
        var decls = [];
        if (kf && typeof kf === "object") {
          Object.keys(kf).forEach(function (name) {
            if (name === "offset" || name === "easing" ||
                name === "composite") return;
            decls.push([kebab(name), String(kf[name])]);
          });
        }
        steps.push([offsets[i], decls]);
      });
    } else if (keyframes && typeof keyframes === "object") {
      var props = Object.keys(keyframes).filter(function (n) {
        return n !== "offset" && n !== "easing" &&
               n !== "composite";
      });
      var rawOffsets = keyframes.offset;
      var count = 0;
      props.forEach(function (name) {
        var v = keyframes[name];
        count = Math.max(count, Array.isArray(v) ? v.length : 1);
      });
      var offs = [];
      for (var i2 = 0; i2 < count; i2++) {
        offs.push(Array.isArray(rawOffsets)
          ? (rawOffsets[i2] === undefined ? null
             : Number(rawOffsets[i2]))
          : (rawOffsets === undefined || rawOffsets === null
             ? null : Number(rawOffsets)));
      }
      distribute(offs);
      for (var i3 = 0; i3 < count; i3++) {
        var decls2 = [];
        props.forEach(function (name) {
          var v = keyframes[name];
          var val = Array.isArray(v)
            ? v[Math.min(i3, v.length - 1)] : v;
          decls2.push([kebab(name), String(val)]);
        });
        steps.push([offs[i3], decls2]);
      }
    }
    var opts = typeof options === "number"
      ? { duration: options } : (options || {});
    var duration = Number(opts.duration) || 0;
    var iterations = opts.iterations === undefined
      ? 1 : Number(opts.iterations);
    var spec = {
      steps: steps,
      duration: duration,
      delay: Number(opts.delay) || 0,
      easing: opts.easing ? String(opts.easing) : "linear",
      iterations: isFinite(iterations) ? iterations : null,
      direction: opts.direction ? String(opts.direction)
                                 : "normal",
      fill: opts.fill ? String(opts.fill) : "none"
    };
    var id = steps.length
      ? hNum(1105, handle, JSON.stringify(spec)) : -1;
    var start = performanceNow();
    var anim = {
      id: opts.id ? String(opts.id) : "",
      playState: id >= 0 ? "running" : "idle",
      startTime: start,
      timeline: null,
      effect: null
    };
    Object.defineProperty(anim, "currentTime", {
      enumerable: true, configurable: true,
      get: function () {
        if (anim.playState === "idle") return null;
        if (anim._frozen !== undefined) return anim._frozen;
        var total = duration * (isFinite(iterations)
                                ? iterations : 1);
        return Math.min(performanceNow() - start, total);
      },
      set: function (t) {
        anim._frozen = Number(t) || 0;
        if (id >= 0) {
          hNum(1106, handle, String(id), "seek:" + anim._frozen);
        }
      } });
    var finishResolve, finishReject;
    anim.finished = new Promise(function (res, rej) {
      finishResolve = res; finishReject = rej;
    });
    anim.finished.catch(function () {});
    anim.ready = Promise.resolve(anim);
    anim.cancel = function () {
      if (id >= 0) hNum(1106, handle, String(id), "cancel");
      anim.playState = "idle";
      anim._frozen = undefined;
      liveAnimations180.delete(anim);
      finishReject(new globalThis.DOMException(
        "Animation cancelled", "AbortError"));
    };
    anim.finish = function () {
      if (id >= 0) hNum(1106, handle, String(id), "finish");
      anim.playState = "finished";
      anim._frozen = duration *
        (isFinite(iterations) ? iterations : 1);
      liveAnimations180.delete(anim);
      finishResolve(anim);
    };
    anim.pause = function () {
      if (id >= 0) hNum(1106, handle, String(id), "pause");
      anim._frozen = anim.currentTime;
      anim.playState = "paused";
    };
    anim.play = function () {
      if (id >= 0) hNum(1106, handle, String(id), "play");
      start = performanceNow() - (anim._frozen || 0);
      anim._frozen = undefined;
      anim.playState = "running";
      liveAnimations180.add(anim);
    };
    anim.reverse = function () { anim.play(); };
    anim.commitStyles = function () {};
    anim.persist = function () {};
    anim.updatePlaybackRate = function () {};
    anim.playbackRate = 1;
    if (id >= 0) liveAnimations180.add(anim);
    return anim;
  });
  defMethod(ElementProto, "getAnimations", function () {
    return Array.from(liveAnimations180).filter(function (a) {
      return a.playState === "running" ||
             a.playState === "paused";
    });
  });

  defMethod(ElementProto, "getAttribute", function (name) {
    return hStr(OP_GET_ATTRIBUTE, handleOf(this),
                domString(name).toLowerCase());
  });
  defMethod(ElementProto, "setAttribute", function (name, value) {
    var h = handleOf(this);
    var n = domString(name);
    validateAttrName(n);
    n = n.toLowerCase();
    var text = domString(value);
    var old = hStr(OP_GET_ATTRIBUTE, h, n);
    if (hNum(OP_SET_ATTRIBUTE, h, n, text) !== 1) {
      throw new TypeError("the element is no longer in the document");
    }
    ceAttributeHook(h, n, old, text);
    mutationMaybe();
  });
  defMethod(ElementProto, "removeAttribute", function (name) {
    var h = handleOf(this);
    var n = domString(name);
    validateAttrName(n);
    n = n.toLowerCase();
    var old = hStr(OP_GET_ATTRIBUTE, h, n);
    if (hNum(OP_REMOVE_ATTRIBUTE, h, n) !== 1) {
      throw new TypeError("the element is no longer in the document");
    }
    ceAttributeHook(h, n, old, null);
    mutationMaybe();
  });
  defMethod(ElementProto, "hasAttribute", function (name) {
    return hNum(OP_HAS_ATTRIBUTE, handleOf(this),
                domString(name).toLowerCase()) === 1;
  });
  defMethod(ElementProto, "getAttributeNames", function () {
    var s = hStr(OP_ATTRIBUTE_NAMES, handleOf(this));
    return s ? s.split("\n") : [];
  });
  defMethod(ElementProto, "toggleAttribute", function (name, force) {
    var h = handleOf(this);
    var n = domString(name);
    validateAttrName(n);
    n = n.toLowerCase();
    var present = hNum(OP_HAS_ATTRIBUTE, h, n) === 1;
    var old = hStr(OP_GET_ATTRIBUTE, h, n);
    var want = force === undefined ? !present : !!force;
    if (want && !present) {
      if (hNum(OP_SET_ATTRIBUTE, h, n, "") !== 1) {
        throw new TypeError("the element is no longer in the document");
      }
      ceAttributeHook(h, n, old, "");
      mutationMaybe();
    } else if (!want && present) {
      if (hNum(OP_REMOVE_ATTRIBUTE, h, n) !== 1) {
        throw new TypeError("the element is no longer in the document");
      }
      ceAttributeHook(h, n, old, null);
      mutationMaybe();
    }
    return want;
  });
  // attributes: fresh NamedNodeMap-shaped object per access
  // (QuickJS record 91 shape).
  defGetter(ElementProto, "attributes", function () {
    var h = handleOf(this);
    var self = this;
    var namesText = hStr(OP_ATTRIBUTE_NAMES, h);
    var names = namesText ? namesText.split("\n") : [];
    var map = {};
    var attrs = names.map(function (name, i) {
      var attr = {
        name: name,
        value: hStr(OP_GET_ATTRIBUTE, h, name) || "",
        specified: true,
        ownerElement: self
      };
      map[String(i)] = attr;
      map[name] = attr;
      return attr;
    });
    map.length = names.length;
    map.item = function (index) {
      var i = Number(index) | 0;
      return i >= 0 && i < attrs.length ? attrs[i] : null;
    };
    map.getNamedItem = function (name) {
      var text = domString(name);
      var lower = text.toLowerCase();
      for (var i = 0; i < attrs.length; i++) {
        if (attrs[i].name === text || attrs[i].name === lower) {
          return attrs[i];
        }
      }
      return null;
    };
    return map;
  });
  defAccessor(ElementProto, "innerHTML",
    function () { return hStr(OP_INNER_HTML, handleOf(this)) || ""; },
    function (v) {
      var h = handleOf(this);
      var oldChildren = childrenHandles(h);
      if (hNum(OP_SET_INNER_HTML, h, domString(v)) !== 1) {
        throw new TypeError("the element is no longer in the document");
      }
      oldChildren.forEach(function (kid) {
        ceRemovedHook(wrap(kid));
      });
      ceSubtreeHook(this, false);
      mutationMaybe();
    });
  // insertAdjacentHTML (op 1096): QuickJS bindings/dom.rs
  // parity — invalid position SyntaxError, stale element
  // TypeError, CE sync from parent scope.
  defMethod(ElementProto, "insertAdjacentHTML",
    function (position, html) {
      var pos = domString(position).toLowerCase();
      if (pos !== "beforebegin" && pos !== "afterbegin" &&
          pos !== "beforeend" && pos !== "afterend") {
        throw new DOMException(
          "invalid insertAdjacentHTML position", "SyntaxError");
      }
      var h = handleOf(this);
      if (hNum(1096, h, pos, domString(html)) !== 1) {
        throw new TypeError("the element is no longer in the document");
      }
      var parent = parentHandle(h);
      ceSubtreeHook(parent ? wrap(parent) : this, false);
      mutationMaybe();
    });
  installQueries(ElementProto, true);
  defMethod(ElementProto, "matches", function (selector) {
    return hNum(OP_MATCHES, handleOf(this), domString(selector)) === 1;
  });
  defMethod(ElementProto, "closest", function (selector) {
    var text = domString(selector);
    var cur = handleOf(this);
    while (cur) {
      if (hNum(OP_NODE_TYPE, cur) === 1 &&
          hNum(OP_MATCHES, cur, text) === 1) {
        return wrap(cur);
      }
      cur = parentHandle(cur);
    }
    return null;
  });

  // ParentNode append/prepend + ChildNode before/after/
  // replaceWith (Element only, mirroring where the QuickJS
  // bindings install them): Node args move, anything else
  // stringifies into a new text node.
  function nodesFromArgs(args) {
    return args.map(function (arg) {
      if (arg && typeof arg === "object" &&
          (arg === documentObj ||
           wrapperHandles.get(arg) !== undefined)) {
        return handleOf(arg);
      }
      var created = hNum(OP_CREATE_TEXT, 0, domString(arg));
      if (created <= 0) {
        throw new TypeError("could not create a text node");
      }
      return created;
    });
  }
  // Observer record: append/prepend/replaceChildren land as
  // one coalesced host insertion (ops 1097/1098), so observers
  // queue a single childList record for the whole run.
  defMethod(ElementProto, "append", function () {
    var parent = handleOf(this);
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    var moved = nodes.map(function (n) {
      return [n, isConnectedHandle(n)];
    });
    checkStatus(hNum(1097, parent, "", nodes.join(" ")));
    moved.forEach(function (pair) {
      ceSubtreeHook(wrap(pair[0]), pair[1]);
    });
    mutationMaybe();
  });
  defMethod(ElementProto, "prepend", function () {
    var parent = handleOf(this);
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    var first = childrenHandles(parent)[0] || 0;
    var moved = nodes.map(function (n) {
      return [n, isConnectedHandle(n)];
    });
    checkStatus(hNum(1097, parent,
                     first ? String(first) : "", nodes.join(" ")));
    moved.forEach(function (pair) {
      ceSubtreeHook(wrap(pair[0]), pair[1]);
    });
    mutationMaybe();
  });
  defMethod(ElementProto, "replaceChildren", function () {
    var parent = handleOf(this);
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    var moved = nodes.map(function (n) {
      return [n, isConnectedHandle(n)];
    });
    checkStatus(hNum(1098, parent, "", nodes.join(" ")));
    moved.forEach(function (pair) {
      ceSubtreeHook(wrap(pair[0]), pair[1]);
    });
    mutationMaybe();
  });
  defMethod(ElementProto, "before", function () {
    var h = handleOf(this);
    var parent = parentHandle(h);
    if (!parent) return;
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    nodes.forEach(function (n) {
      if (n === h) return;
      var was = isConnectedHandle(n);
      checkStatus(hNum(OP_INSERT_BEFORE, parent, String(n), String(h)));
      ceSubtreeHook(wrap(n), was);
    });
    mutationMaybe();
  });
  defMethod(ElementProto, "after", function () {
    var h = handleOf(this);
    var parent = parentHandle(h);
    if (!parent) return;
    var sibs = childrenHandles(parent);
    var anchor = sibs[sibs.indexOf(h) + 1] || 0;
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    nodes.forEach(function (n) {
      if (n === h) return;
      var was = isConnectedHandle(n);
      checkStatus(hNum(OP_INSERT_BEFORE, parent, String(n), String(anchor)));
      ceSubtreeHook(wrap(n), was);
    });
    mutationMaybe();
  });
  defMethod(ElementProto, "replaceWith", function () {
    var h = handleOf(this);
    var parent = parentHandle(h);
    if (!parent) return;
    var nodes = nodesFromArgs(Array.prototype.slice.call(arguments));
    nodes.forEach(function (n) {
      if (n === h) return;
      var was = isConnectedHandle(n);
      checkStatus(hNum(OP_INSERT_BEFORE, parent, String(n), String(h)));
      ceSubtreeHook(wrap(n), was);
    });
    checkStatus(hNum(OP_REMOVE_CHILD, parent, String(h)));
    ceRemovedHook(this);
    mutationMaybe();
  });
  // --- classList (DOMTokenList, cached per element) ---
  var classListCache = new WeakMap();
  var datasetCache = new WeakMap();
  function classTokens(handle) {
    var text = hStr(OP_GET_ATTRIBUTE, handle, "class") || "";
    return text.split(/\s+/).filter(function (t) { return t !== ""; });
  }
  function writeClass(handle, tokens) {
    var old = hStr(OP_GET_ATTRIBUTE, handle, "class");
    var text = tokens.join(" ");
    if (hNum(OP_SET_ATTRIBUTE, handle, "class", text) !== 1) {
      throw new TypeError("the element is no longer in the document");
    }
    ceAttributeHook(handle, "class", old, text);
    mutationMaybe();
  }
  function validateToken(token) {
    if (token === "") throw domError("SyntaxError", "the token is empty");
    if (/\s/.test(token)) {
      throw domError("InvalidCharacterError",
        "the token contains whitespace");
    }
  }
  function tokenListHandle(list) {
    var h = wrapperHandles.get(list);
    if (h === undefined) {
      throw new TypeError("called on a non-Node object");
    }
    return h;
  }
  defMethod(TokenListProto, "contains", function (token) {
    var h = tokenListHandle(this);
    var text = domString(token);
    validateToken(text);
    return classTokens(h).indexOf(text) >= 0;
  });
  defMethod(TokenListProto, "add", function () {
    var h = tokenListHandle(this);
    var tokens = Array.prototype.slice.call(arguments).map(domString);
    tokens.forEach(validateToken);
    var list = classTokens(h);
    tokens.forEach(function (t) {
      if (list.indexOf(t) < 0) list.push(t);
    });
    writeClass(h, list);
  });
  defMethod(TokenListProto, "remove", function () {
    var h = tokenListHandle(this);
    var tokens = Array.prototype.slice.call(arguments).map(domString);
    tokens.forEach(validateToken);
    writeClass(h, classTokens(h).filter(function (t) {
      return tokens.indexOf(t) < 0;
    }));
  });
  defMethod(TokenListProto, "toggle", function (token, force) {
    var h = tokenListHandle(this);
    var text = domString(token);
    validateToken(text);
    var list = classTokens(h);
    var present = list.indexOf(text) >= 0;
    var want = force === undefined ? !present : !!force;
    if (want && !present) list.push(text);
    if (!want && present) {
      list = list.filter(function (t) { return t !== text; });
    }
    writeClass(h, list);
    return want;
  });
  // replace/length/item/iterator/toString: spec surface the
  // QuickJS token list does not have yet (documented
  // divergence; stage A task list requires replace).
  defMethod(TokenListProto, "replace", function (oldToken, newToken) {
    var h = tokenListHandle(this);
    var oldText = domString(oldToken);
    var newText = domString(newToken);
    validateToken(oldText);
    validateToken(newText);
    var list = classTokens(h);
    var i = list.indexOf(oldText);
    if (i < 0) return false;
    if (list.indexOf(newText) >= 0 && newText !== oldText) {
      list.splice(i, 1);
    } else {
      list[i] = newText;
    }
    writeClass(h, list);
    return true;
  });
  defGetter(TokenListProto, "length", function () {
    return classTokens(tokenListHandle(this)).length;
  });
  defMethod(TokenListProto, "item", function (index) {
    var list = classTokens(tokenListHandle(this));
    var i = Number(index) >>> 0;
    return i < list.length ? list[i] : null;
  });
  defGetter(TokenListProto, "value", function () {
    return hStr(OP_GET_ATTRIBUTE, tokenListHandle(this), "class") || "";
  });
  defMethod(TokenListProto, "toString", function () {
    return hStr(OP_GET_ATTRIBUTE, tokenListHandle(this), "class") || "";
  });
  Object.defineProperty(TokenListProto, Symbol.iterator, {
    writable: true, configurable: true,
    value: function () {
      var list = classTokens(tokenListHandle(this));
      var i = 0;
      return {
        next: function () {
          return i < list.length
            ? { value: list[i++], done: false }
            : { value: undefined, done: true };
        }
      };
    }
  });
  defGetter(ElementProto, "classList", function () {
    var h = handleOf(this);
    var existing = classListCache.get(this);
    if (existing) return existing;
    var list = Object.create(TokenListProto);
    wrapperHandles.set(list, h);
    classListCache.set(this, list);
    return list;
  });

  // --- dataset (Proxy over data-* attributes, cached) ---
  function datasetAttr(prop) {
    var out = "data-";
    for (var i = 0; i < prop.length; i++) {
      var ch = prop[i];
      if (ch >= "A" && ch <= "Z") out += "-" + ch.toLowerCase();
      else out += ch;
    }
    return out;
  }
  function datasetKey(attr) {
    if (attr.indexOf("data-") !== 0) return null;
    var rest = attr.slice(5);
    if (!rest) return null;
    var out = "";
    var cap = false;
    for (var i = 0; i < rest.length; i++) {
      var ch = rest[i];
      if (ch === "-") cap = true;
      else if (cap) { out += ch.toUpperCase(); cap = false; }
      else out += ch;
    }
    return out;
  }
  defGetter(ElementProto, "dataset", function () {
    var h = handleOf(this);
    var existing = datasetCache.get(this);
    if (existing) return existing;
    var dataset = new Proxy({}, {
      get: function (t, p) {
        if (typeof p !== "string") return undefined;
        var v = hStr(OP_GET_ATTRIBUTE, h, datasetAttr(p));
        return v === null ? undefined : v;
      },
      set: function (t, p, v) {
        if (typeof p !== "string") return false;
        var attr = datasetAttr(p);
        var old = hStr(OP_GET_ATTRIBUTE, h, attr);
        var text = String(v);
        if (hNum(OP_SET_ATTRIBUTE, h, attr, text) === 1) {
          ceAttributeHook(h, attr, old, text);
          mutationMaybe();
        }
        return true;
      },
      deleteProperty: function (t, p) {
        if (typeof p === "string") {
          var attr = datasetAttr(p);
          var old = hStr(OP_GET_ATTRIBUTE, h, attr);
          if (hNum(OP_REMOVE_ATTRIBUTE, h, attr) === 1) {
            ceAttributeHook(h, attr, old, null);
            mutationMaybe();
          }
        }
        return true;
      },
      has: function (t, p) {
        return typeof p === "string" &&
          hStr(OP_GET_ATTRIBUTE, h, datasetAttr(p)) !== null;
      },
      ownKeys: function () {
        var s = hStr(OP_ATTRIBUTE_NAMES, h);
        var names = s ? s.split("\n") : [];
        var keys = [];
        names.forEach(function (name) {
          var key = datasetKey(name);
          if (key !== null) keys.push(key);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, p) {
        var v = hStr(OP_GET_ATTRIBUTE, h, datasetAttr(String(p)));
        if (v === null) return undefined;
        return { value: v, writable: true, enumerable: true,
                 configurable: true };
      }
    });
    datasetCache.set(this, dataset);
    return dataset;
  });


  // --- DOM stage C: CSSOM style + geometry + window metrics ---
  // Mirrors bindings/dom.rs (install_style_helpers /
  // install_style_methods / geometry + scroll accessors /
  // window metrics + getComputedStyle) and the api178.js
  // DOMRect / visualViewport / outer* / scrollX surface,
  // including QuickJS departures: style declarations are the
  // host style text split on ';' (no shorthand expansion, no
  // !important parsing in values, first duplicate wins),
  // unknown properties set via the Proxy become expandos while
  // setProperty stores them, grammar-checked invalid values
  // are silently ignored, getComputedStyle is a snapshot
  // object (not a CSSStyleDeclaration) whose getPropertyValue
  // reads the host live, getBoundingClientRect returns a
  // plain object (not a DOMRect), matchMedia listeners never
  // fire, and clientTop/clientLeft + element.scroll +
  // style.length/item/getPropertyPriority/index access +
  // the CSSStyleDeclaration constructor are spec surface
  // QuickJS does not have yet (documented divergence).
  var OP_STYLE_TEXT = 1045, OP_SET_STYLE_TEXT = 1046,
      OP_KNOWN_PROPERTY = 1047, OP_STYLE_VALUE_VALID = 1048,
      OP_COMPUTED_STYLES = 1049, OP_COMPUTED_STYLE = 1050,
      OP_GEOMETRY = 1051, OP_BOX_METRICS = 1052,
      OP_SET_SCROLL_OFFSET = 1053, OP_VIEWPORT_SCROLL = 1054,
      OP_VIEWPORT_METRICS = 1055, OP_MEDIA_MATCHES = 1056;
  // Stage D ops (timers/rAF/performance clock).
  var OP_PERFORMANCE_NOW = 1057, OP_TIMER_SCHEDULE = 1058,
      OP_TIMER_CANCEL = 1059, OP_RAF_REGISTER = 1060,
      OP_RAF_CANCEL = 1061;

  function parseStyleText(css) {
    var out = [];
    String(css || "").split(";").forEach(function (decl) {
      var i = decl.indexOf(":");
      if (i < 0) return;
      var name = decl.slice(0, i).trim().toLowerCase();
      if (!name) return;
      out.push([name, decl.slice(i + 1).trim()]);
    });
    return out;
  }
  function serialiseStyleText(decls) {
    return decls.map(function (d) { return d[0] + ": " + d[1] + ";"; })
      .join(" ");
  }
  function styleDecls(handle) {
    return parseStyleText(hStr(OP_STYLE_TEXT, handle) || "");
  }
  // Replace-or-append / remove one declaration in the host
  // style text (write_style_declaration in dom.rs).
  function writeStyleDeclaration(handle, name, value) {
    var decls = styleDecls(handle);
    var found = false;
    if (value === null) {
      decls = decls.filter(function (d) { return d[0] !== name; });
    } else {
      for (var i = 0; i < decls.length; i++) {
        if (decls[i][0] === name) { decls[i][1] = value; found = true; break; }
      }
      if (!found) decls.push([name, value]);
    }
    var ok = hNum(OP_SET_STYLE_TEXT, handle,
                  serialiseStyleText(decls)) === 1;
    if (ok) mutationMaybe();
    return ok;
  }
  var knownPropertyCache = new Map();
  function styleKebab(name) {
    if (name === "cssFloat") return "float";
    var kebab = "";
    for (var i = 0; i < name.length; i++) {
      var ch = name[i];
      if (ch >= "A" && ch <= "Z") kebab += "-" + ch.toLowerCase();
      else kebab += ch;
    }
    var known = knownPropertyCache.get(kebab);
    if (known === undefined) {
      known = hNum(OP_KNOWN_PROPERTY, 0, kebab) === 1;
      knownPropertyCache.set(kebab, known);
    }
    return known ? kebab : "";
  }
  function styleValueValid(name, value) {
    return hNum(OP_STYLE_VALUE_VALID, 0, name, value) === 1;
  }
  var StyleProto = {};
  Object.defineProperty(StyleProto, Symbol.toStringTag,
    { value: "CSSStyleDeclaration", configurable: true });
  var styleHandles = new WeakMap(); // style proxy/target -> handle
  var stylePriorities = new Map(); // handle + "\n" + name -> "important"
  function styleHandleOf(self) {
    var h = (self && typeof self === "object")
      ? styleHandles.get(self) : undefined;
    if (h === undefined) {
      throw new TypeError("called on a non-Node object");
    }
    return h;
  }
  defAccessor(StyleProto, "cssText",
    function () { return hStr(OP_STYLE_TEXT, styleHandleOf(this)) || ""; },
    function (v) {
      var h = styleHandleOf(this);
      if (hNum(OP_SET_STYLE_TEXT, h, domString(v)) !== 1) {
        throw new TypeError("the element is no longer in the document");
      }
      stylePriorities.forEach(function (_v, key) {
        if (key.indexOf(h + "\n") === 0) stylePriorities.delete(key);
      });
    });
  defMethod(StyleProto, "setProperty",
    function (name, value, priority) {
      var h = styleHandleOf(this);
      var prop = domString(name).toLowerCase();
      var val = domString(value);
      var stored;
      if (val === "") {
        stored = writeStyleDeclaration(h, prop, null);
        stylePriorities.delete(h + "\n" + prop);
      } else if (!styleValueValid(prop, val)) {
        return; // grammar-invalid: silently ignored (QuickJS)
      } else {
        stored = writeStyleDeclaration(h, prop, val);
        if (priority !== undefined &&
            domString(priority).toLowerCase() === "important") {
          stylePriorities.set(h + "\n" + prop, "important");
        } else {
          stylePriorities.delete(h + "\n" + prop);
        }
      }
      if (!stored) {
        throw new TypeError("the element is no longer in the document");
      }
    });
  defMethod(StyleProto, "getPropertyValue", function (name) {
    var h = styleHandleOf(this);
    var prop = domString(name).toLowerCase();
    var decls = styleDecls(h);
    for (var i = 0; i < decls.length; i++) {
      if (decls[i][0] === prop) return decls[i][1];
    }
    return "";
  });
  defMethod(StyleProto, "removeProperty", function (name) {
    var h = styleHandleOf(this);
    var prop = domString(name).toLowerCase();
    var old = "";
    var decls = styleDecls(h);
    for (var i = 0; i < decls.length; i++) {
      if (decls[i][0] === prop) { old = decls[i][1]; break; }
    }
    if (!writeStyleDeclaration(h, prop, null)) {
      throw new TypeError("the element is no longer in the document");
    }
    stylePriorities.delete(h + "\n" + prop);
    return old;
  });
  // length / item / getPropertyPriority: spec surface the
  // QuickJS declaration does not have yet (divergence).
  defGetter(StyleProto, "length", function () {
    return styleDecls(styleHandleOf(this)).length;
  });
  defMethod(StyleProto, "item", function (index) {
    var decls = styleDecls(styleHandleOf(this));
    var i = Number(index) >>> 0;
    return i < decls.length ? decls[i][0] : "";
  });
  defMethod(StyleProto, "getPropertyPriority", function (name) {
    var h = styleHandleOf(this);
    var prop = domString(name).toLowerCase();
    if (stylePriorities.get(h + "\n" + prop) === "important") {
      return "important";
    }
    var decls = styleDecls(h);
    for (var i = 0; i < decls.length; i++) {
      if (decls[i][0] === prop) {
        return /!important\s*$/i.test(decls[i][1]) ? "important" : "";
      }
    }
    return "";
  });
  var styleCache = new WeakMap(); // element wrapper -> style proxy
  defGetter(ElementProto, "style", function () {
    var h = handleOf(this);
    var existing = styleCache.get(this);
    if (existing) return existing;
    var target = Object.create(StyleProto);
    var proxy = new Proxy(target, {
      get: function (t, p, receiver) {
        if (typeof p === "symbol") return Reflect.get(t, p, receiver);
        if (typeof p === "string") {
          if (p in t) return Reflect.get(t, p, receiver);
          if (/^(0|[1-9][0-9]*)$/.test(p)) {
            var decls = styleDecls(h);
            var i = Number(p);
            return i < decls.length ? decls[i][0] : undefined;
          }
          var kebab = styleKebab(p);
          if (kebab) {
            var list = styleDecls(h);
            for (var j = 0; j < list.length; j++) {
              if (list[j][0] === kebab) return list[j][1];
            }
            return "";
          }
        }
        return Reflect.get(t, p, receiver);
      },
      set: function (t, p, v, receiver) {
        if (typeof p === "symbol") return Reflect.set(t, p, v, receiver);
        if (typeof p === "string") {
          if (p in t) return Reflect.set(t, p, v, receiver);
          var kebab = styleKebab(p);
          if (kebab) {
            var val = String(v);
            if (val === "") writeStyleDeclaration(h, kebab, null);
            else if (styleValueValid(kebab, val)) {
              writeStyleDeclaration(h, kebab, val);
            }
            stylePriorities.delete(h + "\n" + kebab);
            return true;
          }
        }
        return Reflect.set(t, p, v, receiver);
      },
      deleteProperty: function (t, p) {
        if (typeof p === "string") {
          var kebab = styleKebab(p);
          if (kebab) {
            writeStyleDeclaration(h, kebab, null);
            stylePriorities.delete(h + "\n" + kebab);
            return true;
          }
        }
        return Reflect.deleteProperty(t, p);
      },
      has: function (t, p) {
        if (typeof p === "string") {
          if (/^(0|[1-9][0-9]*)$/.test(p)) {
            return Number(p) < styleDecls(h).length;
          }
          if (styleKebab(p)) return true;
        }
        return Reflect.has(t, p);
      },
      ownKeys: function (t) {
        var keys = styleDecls(h).map(function (_d, i) { return String(i); });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, p) {
        if (typeof p === "string" && /^(0|[1-9][0-9]*)$/.test(p)) {
          var decls = styleDecls(h);
          var i = Number(p);
          if (i < decls.length) {
            return { value: decls[i][0], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, p);
      }
    });
    styleHandles.set(proxy, h);
    styleHandles.set(target, h);
    styleCache.set(this, proxy);
    return proxy;
  });

  // getComputedStyle: snapshot own properties (kebab + camel
  // alias) plus a live getPropertyValue; pseudo ignored.
  function kebabToCamel(name) {
    var out = "";
    var upper = false;
    for (var i = 0; i < name.length; i++) {
      var ch = name[i];
      if (ch === "-") upper = true;
      else if (upper) { out += ch.toUpperCase(); upper = false; }
      else out += ch;
    }
    return out;
  }
  function getComputedStyle(el, _pseudo) {
    var h = nodeArg(el);
    requireHost();
    var pairs = JSON.parse(hStr(OP_COMPUTED_STYLES, h) || "[]");
    var obj = {};
    pairs.forEach(function (pair) {
      obj[pair[0]] = pair[1];
      var camel = kebabToCamel(pair[0]);
      if (camel !== pair[0]) obj[camel] = pair[1];
    });
    obj.getPropertyValue = function (name) {
      return hStr(OP_COMPUTED_STYLE, h,
                  domString(name).toLowerCase()) || "";
    };
    return obj;
  }

  // WAAPI host hook (round R8): animation_family.js
  // (prelude part 21) forwards Element.animate sampling
  // to the DomHost animation engine through op 1103 —
  // the same request_animate/waapi_control/
  // css_animation_control/get_animations the QuickJS
  // bindings call (bindings/dom.rs). Kind rides in b,
  // JSON payload in c. -1/null = no host animation.
  Object.defineProperty(globalThis, "__plutoWaapi", {
    value: {
      animate: function (el, specJson) {
        try {
          return hNum(1103, handleOf(el), "animate",
            specJson);
        } catch (e) { return -1; }
      },
      control: function (el, id, op, arg) {
        try {
          hNum(1103, handleOf(el), "control",
            JSON.stringify([id, op, arg]));
        } catch (e) { /* host gone */ }
      },
      cssControl: function (el, name, op, arg) {
        try {
          hNum(1103, handleOf(el), "cssControl",
            JSON.stringify([name, op, arg]));
        } catch (e) { /* host gone */ }
      },
      getAnimations: function (el) {
        try {
          return hStr(1103, handleOf(el), "list", "") ||
            "[]";
        } catch (e) { return "[]"; }
      }
    },
    writable: true, configurable: true
  });

  // --- geometry + scroll ---
  function boxMetrics(handle) {
    var s = hStr(OP_BOX_METRICS, handle);
    return s ? JSON.parse(s) : null;
  }
  function geometryOf(handle) {
    var s = hStr(OP_GEOMETRY, handle);
    return s ? JSON.parse(s) : null;
  }
  function rectObject(x, y, width, height) {
    // Plain object, QuickJS shape (not a DOMRect instance).
    return { x: x, y: y, width: width, height: height,
             top: y, left: x, right: x + width, bottom: y + height };
  }
  defMethod(ElementProto, "getBoundingClientRect", function () {
    var h = handleOf(this);
    requireHost();
    var g = geometryOf(h) || [0, 0, 0, 0];
    return rectObject(g[0], g[1], g[2], g[3]);
  });
  // SVG geometry (record 182; QuickJS Element shape).
  defMethod(ElementProto, "getBBox", function () {
    var h = handleOf(this);
    requireHost();
    var s = hStr(1101, h);
    var g = s ? JSON.parse(s) : [0, 0, 0, 0];
    return { x: g[0], y: g[1], width: g[2], height: g[3] };
  });
  defMethod(ElementProto, "getComputedTextLength", function () {
    var h = handleOf(this);
    requireHost();
    var s = hStr(1101, h);
    var g = s ? JSON.parse(s) : null;
    return g && g[4] !== null && g[4] !== undefined ? g[4] : 0;
  });
  defMethod(ElementProto, "getClientRects", function () {
    var r = this.getBoundingClientRect();
    var list = (r.width || r.height) ? [r] : [];
    list.item = function (i) {
      var v = list[i];
      return v === undefined ? null : v;
    };
    return list;
  });
  [["offsetWidth", 2], ["offsetHeight", 3]].forEach(function (pair) {
    defGetter(ElementProto, pair[0], function () {
      var g = geometryOf(handleOf(this));
      return g ? Math.round(g[pair[1]]) : 0;
    });
  });
  [["clientWidth", "clientWidth"], ["clientHeight", "clientHeight"],
   ["scrollWidth", "scrollWidth"], ["scrollHeight", "scrollHeight"],
   ["offsetTop", "offsetTop"], ["offsetLeft", "offsetLeft"],
   // clientTop/clientLeft: spec surface QuickJS lacks yet.
   ["clientTop", "borderTop"], ["clientLeft", "borderLeft"]
  ].forEach(function (pair) {
    defGetter(ElementProto, pair[0], function () {
      var m = boxMetrics(handleOf(this));
      return m ? Math.round(m[pair[1]]) : 0;
    });
  });
  defGetter(ElementProto, "offsetParent", function () {
    var m = boxMetrics(handleOf(this));
    return m ? wrap(m.offsetParent) : null;
  });
  function documentElementHandle() {
    refreshGeneration();
    return cachedDocHandle ? hNum(OP_DOCUMENT_ELEMENT, cachedDocHandle) : 0;
  }
  function isRootHandle(h) {
    refreshGeneration();
    return h === documentElementHandle() ||
      (cachedDocHandle && h === hNum(OP_BODY, cachedDocHandle));
  }
  // set_scroll_axis in dom.rs: clamp, non-finite ignored,
  // <html>/<body> route to the viewport (other axis read from
  // the document element).
  function setScrollAxis(self, value, isTop) {
    if (!isFinite(value)) return;
    var h = handleOf(self);
    requireHost();
    var m = boxMetrics(h);
    if (!m) return;
    var scrollSize = isTop ? m.scrollHeight : m.scrollWidth;
    var clientSize = isTop ? m.clientHeight : m.clientWidth;
    var v = Math.min(Math.max(value, 0),
                     Math.max(scrollSize - clientSize, 0));
    if (isRootHandle(h)) {
      var dm = boxMetrics(documentElementHandle());
      var other = dm ? (isTop ? dm.scrollLeft : dm.scrollTop)
                     : (isTop ? m.scrollLeft : m.scrollTop);
      hNum(OP_VIEWPORT_SCROLL, 0, String(isTop ? other : v),
           String(isTop ? v : other));
    } else {
      hNum(OP_SET_SCROLL_OFFSET, h,
           String(isTop ? m.scrollLeft : v),
           String(isTop ? v : m.scrollTop));
    }
  }
  [["scrollTop", true], ["scrollLeft", false]].forEach(function (pair) {
    defAccessor(ElementProto, pair[0],
      function () {
        var m = boxMetrics(handleOf(this));
        return m ? (pair[1] ? m.scrollTop : m.scrollLeft) : 0;
      },
      function (v) {
        // QuickJS f64::from_js: only numbers coerce, strings
        // and booleans are ignored (NaN path).
        setScrollAxis(this, typeof v === "number" ? v : NaN, pair[1]);
      });
  });
  function scrollNumber(v) {
    if (v === null || v === undefined) return null;
    var n;
    try { n = Number(v); } catch (e) { return null; }
    return isFinite(n) ? n : null;
  }
  function parseScrollArgs(arg0, arg1) {
    if (arg0 !== null &&
        (typeof arg0 === "object" || typeof arg0 === "function")) {
      return [scrollNumber(arg0.left), scrollNumber(arg0.top)];
    }
    return [scrollNumber(arg0), scrollNumber(arg1)];
  }
  function clampScroll(v, scrollSize, clientSize) {
    return Math.min(Math.max(v, 0),
                    Math.max(scrollSize - clientSize, 0));
  }
  function elementScroll(self, arg0, arg1, isBy) {
    var parsed = parseScrollArgs(arg0, arg1);
    var h = handleOf(self);
    requireHost();
    var m = boxMetrics(h);
    if (!m) return;
    var newX = parsed[0] === null ? m.scrollLeft
      : (isBy ? m.scrollLeft + parsed[0] : parsed[0]);
    var newY = parsed[1] === null ? m.scrollTop
      : (isBy ? m.scrollTop + parsed[1] : parsed[1]);
    var x = clampScroll(newX, m.scrollWidth, m.clientWidth);
    var y = clampScroll(newY, m.scrollHeight, m.clientHeight);
    if (isRootHandle(h)) {
      hNum(OP_VIEWPORT_SCROLL, 0, String(x), String(y));
    } else {
      hNum(OP_SET_SCROLL_OFFSET, h, String(x), String(y));
    }
  }
  // Element.scroll is spec surface QuickJS lacks (window has
  // it there); scrollTo/scrollBy mirror dom.rs.
  function requireScrollArg(args) {
    // QuickJS binding arg0 is required: scrollTo() throws.
    if (args.length === 0) {
      throw new TypeError("Error calling function with 0 " +
        "argument(s) while 1 where expected");
    }
  }
  defMethod(ElementProto, "scrollTo", function (a, b) {
    requireScrollArg(arguments);
    elementScroll(this, a, b, false);
  });
  defMethod(ElementProto, "scrollBy", function (a, b) {
    requireScrollArg(arguments);
    elementScroll(this, a, b, true);
  });
  defMethod(ElementProto, "scroll", function (a, b) {
    requireScrollArg(arguments);
    elementScroll(this, a, b, false);
  });
  function windowScroll(arg0, arg1, isBy) {
    var parsed = parseScrollArgs(arg0, arg1);
    requireHost();
    var docEl = documentElementHandle();
    if (!docEl) return;
    var m = boxMetrics(docEl);
    if (!m) return;
    var newX = parsed[0] === null ? m.scrollLeft
      : (isBy ? m.scrollLeft + parsed[0] : parsed[0]);
    var newY = parsed[1] === null ? m.scrollTop
      : (isBy ? m.scrollTop + parsed[1] : parsed[1]);
    hNum(OP_VIEWPORT_SCROLL, 0,
         String(clampScroll(newX, m.scrollWidth, m.clientWidth)),
         String(clampScroll(newY, m.scrollHeight, m.clientHeight)));
  }
  function scrollIntoViewAxis(rel, size, cur, client, max, mode) {
    var target;
    if (mode === "end") target = rel + size - client;
    else if (mode === "center") target = rel + size / 2 - client / 2;
    else if (mode === "nearest") {
      if (rel < cur) target = rel;
      else if (rel + size > cur + client) target = rel + size - client;
      else target = cur;
    } else target = rel; // "start" and anything unrecognised
    return Math.min(Math.max(target, 0), Math.max(max, 0));
  }
  defMethod(ElementProto, "scrollIntoView", function (options) {
    var h = handleOf(this);
    requireHost();
    var block = "start", inline = "nearest";
    if (options !== null &&
        (typeof options === "object" || typeof options === "function")) {
      if (options.block !== null && options.block !== undefined) {
        block = String(options.block);
      }
      if (options.inline !== null && options.inline !== undefined) {
        inline = String(options.inline);
      }
    }
    var m0 = boxMetrics(h);
    if (!m0) return;
    var docEl = documentElementHandle();
    var pending = [];
    var sumTop = 0, sumLeft = 0;
    var cur = parentHandle(h);
    while (cur) {
      if (cur === docEl) break;
      var ma = boxMetrics(cur);
      if (!ma) break;
      var relTop = (m0.y - ma.y - ma.borderTop) + ma.scrollTop + sumTop;
      var relLeft = (m0.x - ma.x - ma.borderLeft) + ma.scrollLeft + sumLeft;
      var newTop = scrollIntoViewAxis(
        relTop, m0.height, ma.scrollTop, ma.clientHeight,
        Math.max(ma.scrollHeight - ma.clientHeight, 0), block);
      var newLeft = scrollIntoViewAxis(
        relLeft, m0.width, ma.scrollLeft, ma.clientWidth,
        Math.max(ma.scrollWidth - ma.clientWidth, 0), inline);
      if (Math.abs(newTop - ma.scrollTop) > 2.220446049250313e-16 ||
          Math.abs(newLeft - ma.scrollLeft) > 2.220446049250313e-16) {
        pending.push([cur, newLeft, newTop]);
      }
      sumTop += ma.scrollTop;
      sumLeft += ma.scrollLeft;
      cur = parentHandle(cur);
    }
    var viewport = viewportMetrics();
    var mh = docEl ? boxMetrics(docEl) : null;
    if (mh) {
      var docY = m0.y + sumTop + mh.scrollTop;
      var docX = m0.x + sumLeft + mh.scrollLeft;
      var newY = scrollIntoViewAxis(
        docY, m0.height, mh.scrollTop, viewport[1],
        Math.max(mh.scrollHeight - mh.clientHeight, 0), block);
      var newX = scrollIntoViewAxis(
        docX, m0.width, mh.scrollLeft, viewport[0],
        Math.max(mh.scrollWidth - mh.clientWidth, 0), inline);
      if (Math.abs(newY - mh.scrollTop) > 2.220446049250313e-16 ||
          Math.abs(newX - mh.scrollLeft) > 2.220446049250313e-16) {
        hNum(OP_VIEWPORT_SCROLL, 0, String(newX), String(newY));
      }
    }
    pending.forEach(function (entry) {
      hNum(OP_SET_SCROLL_OFFSET, entry[0],
           String(entry[1]), String(entry[2]));
    });
  });

  // --- window metrics ---
  function viewportMetrics() {
    return JSON.parse(hStr(OP_VIEWPORT_METRICS, 0) || "[1024,768,1]");
  }
  function defineGlobalGetter(name, get) {
    Object.defineProperty(globalThis, name,
      { get: get, enumerable: true, configurable: true });
  }
  // innerWidth/innerHeight/devicePixelRatio: enumerable,
  // non-configurable accessors (QuickJS dom.rs).
  [["innerWidth", 0], ["innerHeight", 1],
   ["devicePixelRatio", 2]].forEach(function (pair) {
    Object.defineProperty(globalThis, pair[0], {
      enumerable: true,
      get: function () { return viewportMetrics()[pair[1]]; }
    });
  });
  defineGlobalGetter("outerWidth", function () {
    return viewportMetrics()[0];
  });
  defineGlobalGetter("outerHeight", function () {
    return viewportMetrics()[1];
  });
  ["screenX", "screenY", "screenLeft", "screenTop"].forEach(
    function (name) {
      defineGlobalGetter(name, function () { return 0; });
    });
  defineGlobalGetter("scrollX", function () {
    var docEl = documentObj && documentObj.documentElement;
    return docEl ? docEl.scrollLeft || 0 : 0;
  });
  defineGlobalGetter("scrollY", function () {
    var docEl = documentObj && documentObj.documentElement;
    return docEl ? docEl.scrollTop || 0 : 0;
  });
  defineGlobalGetter("pageXOffset", function () {
    return globalThis.scrollX;
  });
  defineGlobalGetter("pageYOffset", function () {
    return globalThis.scrollY;
  });
  // screen: viewport-sized (no display channel), depth 24,
  // orientation from api178.js.
  var screenObj = {};
  [["width", 0], ["height", 1], ["availWidth", 0],
   ["availHeight", 1]].forEach(function (pair) {
    Object.defineProperty(screenObj, pair[0], {
      enumerable: true,
      get: function () { return viewportMetrics()[pair[1]]; }
    });
  });
  screenObj.colorDepth = 24;
  screenObj.pixelDepth = 24;
  function wireSimpleListeners(obj, types) {
    var table = new Map();
    obj.addEventListener = function (type, fn, opts) {
      if (typeof fn !== "function") return;
      var key = String(type);
      var list = table.get(key);
      if (!list) { list = []; table.set(key, list); }
      if (!list.some(function (e) { return e.fn === fn; })) {
        list.push({ fn: fn, once: !!(opts && opts.once) });
      }
    };
    obj.removeEventListener = function (type, fn) {
      var list = table.get(String(type)) || [];
      var i = list.findIndex(function (e) { return e.fn === fn; });
      if (i >= 0) list.splice(i, 1);
    };
    obj.dispatchEvent = function (event) {
      var self = obj;
      try {
        Object.defineProperty(event, "target", { value: self });
      } catch (e) {}
      try {
        Object.defineProperty(event, "currentTarget", { value: self });
      } catch (e) {}
      var handler = self["on" + event.type];
      if (typeof handler === "function") handler.call(self, event);
      var list = (table.get(String(event.type)) || []).slice();
      list.forEach(function (entry) {
        entry.fn.call(self, event);
        if (entry.once) obj.removeEventListener(event.type, entry.fn);
      });
      return !event.defaultPrevented;
    };
    types.forEach(function (type) {
      if (!("on" + type in obj)) obj["on" + type] = null;
    });
    return {
      fire: function (type) {
        obj.dispatchEvent(new EventCtor(type));
      }
    };
  }
  var orientationObj = {
    get type() {
      var v = viewportMetrics();
      return v[0] >= v[1] ? "landscape-primary" : "portrait-primary";
    },
    get angle() { return 0; },
    onchange: null,
    lock: function () {
      return Promise.reject(new globalThis.DOMException(
        "Screen orientation lock is not supported",
        "NotSupportedError"));
    },
    unlock: function () {}
  };
  wireSimpleListeners(orientationObj, ["change"]);
  Object.defineProperty(screenObj, "orientation", {
    value: orientationObj, configurable: true, enumerable: true
  });
  // visualViewport (api178.js): tracks window size/scroll,
  // scale honestly 1, resize/scroll forwarded from window.
  var visualViewportObj = {
    onresize: null, onscroll: null,
    get width() { return globalThis.innerWidth; },
    get height() { return globalThis.innerHeight; },
    get scale() { return 1; },
    get offsetLeft() { return 0; },
    get offsetTop() { return 0; },
    get pageLeft() { return globalThis.scrollX || 0; },
    get pageTop() { return globalThis.scrollY || 0; }
  };
  var visualViewportListeners =
    wireSimpleListeners(visualViewportObj, ["resize", "scroll"]);
  // (Window addEventListener is installed below; register
  // through the internal listener store directly.)
  listenerList(globalThis, "resize", true).push({
    fn: function () { visualViewportListeners.fire("resize"); },
    capture: false, once: false, passive: false, internal: true
  });
  listenerList(globalThis, "scroll", true).push({
    fn: function () { visualViewportListeners.fire("scroll"); },
    capture: false, once: false, passive: false, internal: true
  });
  function illegalGlobalCtor(name) {
    var ctor = function () {
      throw new TypeError(name + " constructor: Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    return ctor;
  }
  // matchMedia: evaluated fresh per call; listener methods
  // accepted, never fired (QuickJS v1, dom.rs).
  function matchMedia(query) {
    var q = domString(query);
    var mql = {};
    mql.media = q;
    mql.matches = hNum(OP_MEDIA_MATCHES, 0, q) === 1;
    var noop = function () {};
    mql.addListener = noop;
    mql.removeListener = noop;
    mql.addEventListener = noop;
    mql.removeEventListener = noop;
    Object.defineProperty(mql, "onchange",
      { value: null, writable: true });
    return mql;
  }
  // DOMRect / DOMRectReadOnly (api178.js classes verbatim in
  // behaviour: Number(x) || 0 coercion, min/max edges).
  class DOMRectReadOnly {
    constructor(x, y, width, height) {
      if (!(this instanceof DOMRectReadOnly)) {
        throw new TypeError(
          "Class constructor DOMRectReadOnly cannot be invoked without 'new'");
      }
      this.x = Number(x) || 0; this.y = Number(y) || 0;
      this.width = Number(width) || 0;
      this.height = Number(height) || 0;
    }
    get left() { return Math.min(this.x, this.x + this.width); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get top() { return Math.min(this.y, this.y + this.height); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() {
      return { x: this.x, y: this.y, width: this.width,
        height: this.height, top: this.top, right: this.right,
        bottom: this.bottom, left: this.left };
    }
    static fromRect(other) {
      return new DOMRectReadOnly(other.x, other.y,
                                 other.width, other.height);
    }
  }
  class DOMRect extends DOMRectReadOnly {
    static fromRect(other) {
      return new DOMRect(other.x, other.y, other.width, other.height);
    }
  }

  // --- DOM stage D: performance + timers/rAF/idle ---
  // Scheduling state (ids, nesting clamp, interval re-arm,
  // frame cadence, clock) is host-owned in TokLoopState
  // (src/tok_host.rs, mirroring event_loop.rs); callbacks live
  // in these Maps (the QuickJS registry shape) and the realm
  // pumps turns through __plutoRunTimer/__plutoRunIdle/
  // __plutoRunRaf. Semantics mirror tab.rs install_globals_in:
  // function-only handlers (string handlers throw TypeError),
  // extra setTimeout arguments ignored, callbacks run with
  // this === window and no arguments (rAF: timestamp, idle:
  // deadline), delay coercion via Number (null/undefined/
  // negative/NaN/infinite -> 0), clears accept null/unknown.
  function performanceNow() {
    return Number(hStr(OP_PERFORMANCE_NOW, 0));
  }
  var perfEntries = [];
  var perfResourceBufferSize = 150;
  class PerformanceEntry {
    // No new.target in tok-js yet: subclasses pass the
    // internal flag, direct construction throws (the
    // performance.js Illegal constructor shape).
    constructor(name, entryType, startTime, duration, internal) {
      if (!internal) {
        throw new TypeError("Illegal constructor");
      }
      this.name = String(name);
      this.entryType = String(entryType);
      this.startTime = Number(startTime) || 0;
      this.duration = Number(duration) || 0;
    }
    toJSON() {
      return { name: this.name, entryType: this.entryType,
        startTime: this.startTime, duration: this.duration };
    }
  }
  class PerformanceMark extends PerformanceEntry {
    constructor(name, options) {
      var opts = options || {};
      super(name, "mark",
        opts.startTime !== undefined ? opts.startTime
                                     : performanceNow(), 0, true);
      this.detail = opts.detail !== undefined ? opts.detail : null;
    }
    toJSON() {
      var out = super.toJSON();
      out.detail = this.detail;
      return out;
    }
  }
  class PerformanceMeasure extends PerformanceEntry {
    constructor(name, startTime, duration, detail) {
      super(name, "measure", startTime, duration, true);
      this.detail = detail !== undefined ? detail : null;
    }
    toJSON() {
      var out = super.toJSON();
      out.detail = this.detail;
      return out;
    }
  }
  function resolvePerfTimestamp(value, fallback) {
    if (value === undefined || value === null) return fallback;
    if (typeof value === "number") return value;
    var name = String(value);
    if (name === "navigationStart") return 0;
    var found = null;
    perfEntries.forEach(function (e) {
      if (e.entryType === "mark" && e.name === name) found = e;
    });
    if (found) return found.startTime;
    throw new globalThis.DOMException(
      "The mark '" + name + "' does not exist.", "SyntaxError");
  }
  var performanceObj = {};
  performanceObj.now = function now() { return performanceNow(); };
  performanceObj.timeOrigin = Date.now() - performanceNow();
  performanceObj.mark = function mark(name, options) {
    var entry = new PerformanceMark(name, options);
    perfEntries.push(entry);
    return entry;
  };
  performanceObj.measure = function measure(name, startOrOptions,
                                            endMark) {
    var startTime, endTime, detail = null;
    if (startOrOptions && typeof startOrOptions === "object") {
      var opts = startOrOptions;
      detail = opts.detail !== undefined ? opts.detail : null;
      if (opts.duration !== undefined) {
        if (opts.start !== undefined && opts.end !== undefined) {
          throw new TypeError("performance.measure: start, end, " +
            "and duration cannot all be specified");
        }
        if (opts.start !== undefined) {
          startTime = resolvePerfTimestamp(opts.start, 0);
          endTime = startTime + Number(opts.duration);
        } else if (opts.end !== undefined) {
          endTime = resolvePerfTimestamp(opts.end, performanceNow());
          startTime = endTime - Number(opts.duration);
        } else {
          endTime = performanceNow();
          startTime = endTime - Number(opts.duration);
        }
      } else {
        startTime = resolvePerfTimestamp(opts.start, 0);
        endTime = resolvePerfTimestamp(opts.end, performanceNow());
      }
    } else {
      startTime = resolvePerfTimestamp(startOrOptions, 0);
      endTime = resolvePerfTimestamp(endMark, performanceNow());
    }
    var entry = new PerformanceMeasure(name, startTime,
                                       endTime - startTime, detail);
    perfEntries.push(entry);
    return entry;
  };
  performanceObj.clearMarks = function clearMarks(name) {
    for (var i = perfEntries.length - 1; i >= 0; i--) {
      if (perfEntries[i].entryType === "mark" &&
          (name === undefined || perfEntries[i].name === name)) {
        perfEntries.splice(i, 1);
      }
    }
  };
  performanceObj.clearMeasures = function clearMeasures(name) {
    for (var i = perfEntries.length - 1; i >= 0; i--) {
      if (perfEntries[i].entryType === "measure" &&
          (name === undefined || perfEntries[i].name === name)) {
        perfEntries.splice(i, 1);
      }
    }
  };
  performanceObj.getEntries = function getEntries() {
    return perfEntries.slice().sort(function (a, b) {
      return a.startTime - b.startTime;
    });
  };
  performanceObj.getEntriesByType = function getEntriesByType(type) {
    return performanceObj.getEntries().filter(function (e) {
      return e.entryType === type;
    });
  };
  performanceObj.getEntriesByName = function getEntriesByName(name,
                                                              type) {
    return performanceObj.getEntries().filter(function (e) {
      return e.name === name &&
        (type === undefined || e.entryType === type);
    });
  };
  performanceObj.clearResourceTimings =
    function clearResourceTimings() {};
  performanceObj.setResourceTimingBufferSize =
    function setResourceTimingBufferSize(size) {
      perfResourceBufferSize = Math.max(0, Number(size) >>> 0);
    };
  performanceObj.toJSON = function toJSON() {
    return { timeOrigin: performanceObj.timeOrigin };
  };
  // Record 180: legacy performance.timing/navigation
  // (YouTube reads timing.responseStart in an early inline
  // script). Tok has no navigation entry yet: epoch fields
  // that are known (navigationStart/fetchStart =
  // timeOrigin) report it; response milestones stay 0
  // rather than invented.
  var perfTiming = {};
  ["navigationStart", "fetchStart", "domainLookupStart",
   "domainLookupEnd", "connectStart", "connectEnd",
   "secureConnectionStart", "requestStart"].forEach(
    function (name) {
      Object.defineProperty(perfTiming, name, {
        enumerable: true, configurable: true,
        get: function () {
          return Math.round(performanceObj.timeOrigin);
        } });
    });
  ["responseStart", "responseEnd", "domLoading",
   "domInteractive", "domContentLoadedEventStart",
   "domContentLoadedEventEnd", "domComplete",
   "loadEventStart", "loadEventEnd", "unloadEventStart",
   "unloadEventEnd", "redirectStart", "redirectEnd"].forEach(
    function (name) {
      Object.defineProperty(perfTiming, name, {
        enumerable: true, configurable: true,
        get: function () { return 0; } });
    });
  perfTiming.toJSON = function toJSON() {
    var out = {};
    Object.keys(perfTiming).forEach(function (k) {
      if (k !== "toJSON") out[k] = perfTiming[k];
    });
    return out;
  };
  performanceObj.timing = perfTiming;
  performanceObj.navigation = {
    type: 0, redirectCount: 0,
    toJSON: function toJSON() {
      return { type: 0, redirectCount: 0 };
    } };

  var timerCallbacks = new Map();
  var idleCallbacks = new Map();
  var rafCallbacks = new Map();
  function requireCallback(name, cb) {
    if (typeof cb !== "function") {
      throw new TypeError(name + ": argument is not a function");
    }
    return cb;
  }
  function scheduleTimer(kind, cb, delay) {
    var id = hNum(OP_TIMER_SCHEDULE, 0, String(Number(delay)), kind);
    (kind === "idle" ? idleCallbacks : timerCallbacks).set(id, cb);
    return id;
  }
  function cancelTimer(id) {
    var n = Number(id);
    var key = (isFinite(n) && n > 0) ? Math.floor(n) : 0;
    hNum(OP_TIMER_CANCEL, 0, String(key));
    timerCallbacks.delete(key);
    idleCallbacks.delete(key);
  }
  function setTimeoutFn(cb, delay) {
    return scheduleTimer("timeout",
      requireCallback("setTimeout", cb), delay);
  }
  function setIntervalFn(cb, delay) {
    return scheduleTimer("interval",
      requireCallback("setInterval", cb), delay);
  }
  function clearTimeoutFn(id) { cancelTimer(id); }
  function clearIntervalFn(id) { cancelTimer(id); }
  function requestAnimationFrameFn(cb) {
    requireCallback("requestAnimationFrame", cb);
    var id = hNum(OP_RAF_REGISTER, 0);
    rafCallbacks.set(id, cb);
    return id;
  }
  function cancelAnimationFrameFn(id) {
    var n = Number(id);
    var key = (isFinite(n) && n > 0) ? Math.floor(n) : 0;
    hNum(OP_RAF_CANCEL, 0, String(key));
    rafCallbacks.delete(key);
  }
  function requestIdleCallbackFn(cb, _options) {
    return scheduleTimer("idle",
      requireCallback("requestIdleCallback", cb), 0);
  }
  function cancelIdleCallbackFn(id) { cancelTimer(id); }
  function queueMicrotaskFn(cb) {
    if (typeof cb !== "function") {
      throw new TypeError(
        "queueMicrotask: argument is not a function");
    }
    Promise.resolve().then(cb);
  }
  function runCallback(map, id, arg, keep) {
    var cb = map.get(id);
    if (typeof cb !== "function") return "";
    var error = "";
    try {
      if (arg === undefined) cb.call(globalThis);
      else cb.call(globalThis, arg);
    } catch (e) {
      error = (e && e.message) ? String(e.message) : String(e);
    }
    if (!keep) map.delete(id);
    return error;
  }

  // --- DocumentFragment.prototype (ParentNode subset) ---
  defGetter(FragmentProto, "children", childrenGetter);
  installQueries(FragmentProto, false);

  // --- stage B installations on Element/Document ---
  // on* handler properties (GlobalEventHandlers) on both
  // prototypes; text/comment/fragment nodes get none, matching
  // where the QuickJS bindings install them.
  GLOBAL_EVENT_HANDLER_NAMES.forEach(function (type) {
    defineHandlerProperty(ElementProto, type, null);
    defineHandlerProperty(DocumentProto, type, null);
  });
  // click(): synthetic MouseEvent activation (QuickJS dom.rs);
  // a disabled control does nothing, no host still dispatches.
  defMethod(ElementProto, "click", function () {
    var h = handleOf(this);
    if (hNum(OP_IS_DISABLED, h) === 1) return;
    var event = new MouseEventCtor("click",
      { bubbles: true, cancelable: true });
    dispatchCore(this, event, "click", null);
  });
  // focus()/blur() (QuickJS forms.rs): host focus state moves
  // first, then plain non-bubbling blur/focus events fire.
  defMethod(ElementProto, "focus", function () {
    var h = handleOf(this);
    requireHost();
    var old = hNum(OP_ACTIVE_ELEMENT, 0);
    if (hNum(OP_FOCUS_ELEMENT, h) === 1) {
      if (old > 0 && old !== h) {
        var oldObj = wrap(old);
        if (oldObj) {
          dispatchCore(oldObj, new EventCtor("blur",
            { bubbles: false, cancelable: false }), "blur", null);
        }
      }
      dispatchCore(this, new EventCtor("focus",
        { bubbles: false, cancelable: false }), "focus", null);
    }
  });
  defMethod(ElementProto, "blur", function () {
    var h = handleOf(this);
    requireHost();
    if (hNum(OP_ACTIVE_ELEMENT, 0) === h) {
      hNum(OP_BLUR_ELEMENT, 0);
      dispatchCore(this, new EventCtor("blur",
        { bubbles: false, cancelable: false }), "blur", null);
    }
  });
  // checked (forms family surface click activation needs;
  // QuickJS forms.rs: null when the host has no checked state
  // for the node, e.g. a div).
  defAccessor(ElementProto, "checked",
    function () {
      var v = hNum(OP_FORM_CHECKED, handleOf(this));
      return v < 0 ? null : v === 1;
    },
    function (v) {
      hNum(OP_SET_FORM_CHECKED, handleOf(this), v ? "1" : "0");
    });
  // document.activeElement: focused element retargeted out
  // of shadow trees to the host, else body, else null
  // (QuickJS dom.rs record 160).
  defGetter(DocumentProto, "activeElement", function () {
    handleOf(this);
    var active = hNum(OP_ACTIVE_ELEMENT, 0);
    if (active > 0) {
      var guard = 0;
      while (guard++ < 10000) {
        var root = treeRootHandle(active);
        var hostH = shadowHostHandle(root);
        if (!hostH) break;
        active = hostH;
      }
      return wrap(active);
    }
    return wrap(hNum(OP_BODY, handleOf(this)));
  });
  // document.createEvent (QuickJS dom.rs legacy mapping):
  // several interfaces fall back to plain Event, PointerEvent
  // to MouseEvent; the result is uninitialized until an
  // init* method runs; unknown names throw NotSupportedError.
  defMethod(DocumentProto, "createEvent", function (interfaceName) {
    handleOf(this);
    var name = domString(interfaceName);
    var ctorName;
    if (["Event", "Events", "UIEvent", "UIEvents", "FocusEvent",
         "WheelEvent", "ProgressEvent", "StorageEvent",
         "PopStateEvent", "HashChangeEvent", "ErrorEvent",
         "AnimationEvent", "TransitionEvent", "MessageEvent",
         "CloseEvent", "BeforeUnloadEvent", "PageTransitionEvent",
         "DragEvent", "ClipboardEvent", "CompositionEvent",
         "TextEvent", "TouchEvent", "HTMLEvents", "SVGEvents",
         "DeviceMotionEvent", "DeviceOrientationEvent"]
        .indexOf(name) >= 0) {
      ctorName = "Event";
    } else if (name === "CustomEvent") ctorName = "CustomEvent";
    else if (["MouseEvent", "MouseEvents", "PointerEvent"]
             .indexOf(name) >= 0) ctorName = "MouseEvent";
    else if (["KeyboardEvent", "KeyboardEvents"].indexOf(name) >= 0) {
      ctorName = "KeyboardEvent";
    } else if (name === "InputEvent") ctorName = "InputEvent";
    else {
      throw domError("NotSupportedError",
        "createEvent: unknown event interface");
    }
    var event = new globalThis[ctorName]("");
    event.__pluto_initialized = false;
    return event;
  });

  // --- Document.prototype ---
  [["documentElement", OP_DOCUMENT_ELEMENT], ["body", OP_BODY],
   ["head", OP_HEAD]].forEach(function (pair) {
    defGetter(DocumentProto, pair[0], function () {
      return wrap(hNum(pair[1], handleOf(this)));
    });
  });
  defGetter(DocumentProto, "doctype", function () {
    var kids = childrenHandles(handleOf(this));
    for (var i = 0; i < kids.length; i++) {
      if (hNum(OP_NODE_TYPE, kids[i]) === 10) return wrap(kids[i]);
    }
    return null;
  });
  defMethod(DocumentProto, "getElementById", function (id) {
    return wrap(hNum(OP_GET_BY_ID, handleOf(this), domString(id)));
  });
  installQueries(DocumentProto, true);
  function requireHost() {
    if (refreshGeneration() === 0) {
      throw new TypeError("no document attached to this tab");
    }
  }
  defMethod(DocumentProto, "createElement", function (tag) {
    handleOf(this);
    var text = domString(tag).toLowerCase();
    if (!/^[a-z0-9-]+$/.test(text)) {
      throw domError("InvalidCharacterError",
        "the tag name contains an invalid character");
    }
    requireHost();
    var created = hNum(OP_CREATE_ELEMENT, 0, text);
    if (created <= 0) throw new TypeError("could not create element");
    var el = wrap(created);
    // A defined custom-element name upgrades at creation
    // (constructor runs, detached; QuickJS record 156). The
    // hook returns the post-upgrade wrapper (tok-js cannot
    // keep the pre-upgrade reference identical; see part 4).
    return ceCreatedHook(el) || el;
  });
  // createElementNS (op 1102; renumbered from 1097 at merge): mirror QuickJS bindings —
  // null/undefined namespace = HTML, qualified name may carry
  // one ':', lowercased only for no-namespace, CE upgrade only
  // in HTML namespace. Missing this killed testharness.js
  // output setup (WPT A/B find).
  defMethod(DocumentProto, "createElementNS", function (ns, tag) {
    handleOf(this);
    var namespace = (ns === null || ns === undefined)
      ? "" : domString(ns);
    var text = domString(tag);
    if (!text || !/^[a-zA-Z0-9-:]+$/.test(text) ||
        text.charAt(0) === ":" ||
        text.charAt(text.length - 1) === ":") {
      throw domError("InvalidCharacterError",
        "the qualified name contains an invalid character");
    }
    if (!namespace) text = text.toLowerCase();
    requireHost();
    var created = hNum(1102, 0, namespace, text);
    if (created <= 0) throw new TypeError("could not create element");
    var el = wrap(created);
    if (!namespace ||
        namespace === "http://www.w3.org/1999/xhtml") {
      return ceCreatedHook(el) || el;
    }
    return el;
  });
  defMethod(DocumentProto, "createTextNode", function (data) {
    handleOf(this);
    requireHost();
    var created = hNum(OP_CREATE_TEXT, 0, domString(data));
    if (created <= 0) throw new TypeError("could not create text node");
    return wrap(created);
  });
  defMethod(DocumentProto, "createComment", function (data) {
    handleOf(this);
    requireHost();
    var created = hNum(OP_CREATE_COMMENT, 0, domString(data));
    if (created <= 0) throw new TypeError("could not create comment node");
    return wrap(created);
  });
  defMethod(DocumentProto, "createDocumentFragment", function () {
    handleOf(this);
    requireHost();
    var created = hNum(OP_CREATE_FRAGMENT, 0);
    if (created <= 0) {
      throw new TypeError("could not create document fragment");
    }
    return wrap(created);
  });

  // --- constructors + globals ---
  // Text/Comment are real constructors creating detached
  // nodes through the host; the rest are illegal ctors
  // (HTMLElement is replaced by the construction-aware shim
  // in part 4, keeping HTMLElementProto).
  function characterDataCtor(name, op, proto) {
    var ctor = function (data) {
      if (!this || this === globalThis ||
          typeof this !== "object") {
        throw new TypeError(name + " constructor requires new");
      }
      requireHost();
      var created = hNum(op, 0,
        data === undefined ? "" : domString(data));
      if (created <= 0) {
        throw new TypeError("could not create " + name + " node");
      }
      return wrap(created);
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    return ctor;
  }
  var NodeListCtor = function NodeList() {};
  var globalsToInstall = {
    EventTarget: EventTargetCtor,
    Node: illegalCtor("Node", NodeProto),
    Element: illegalCtor("Element", ElementProto),
    HTMLElement: illegalCtor("HTMLElement", HTMLElementProto),
    CharacterData: illegalCtor("CharacterData",
                               CharacterDataProto),
    Text: characterDataCtor("Text", OP_CREATE_TEXT, TextProto),
    Comment: characterDataCtor("Comment", OP_CREATE_COMMENT,
                               CommentProto),
    Document: illegalCtor("Document", DocumentProto),
    HTMLDocument: illegalCtor("HTMLDocument", HTMLDocumentProto),
    DocumentFragment: illegalCtor("DocumentFragment", FragmentProto),
    ShadowRoot: illegalCtor("ShadowRoot", ShadowRootProto),
    DOMTokenList: illegalCtor("DOMTokenList", TokenListProto),
    HTMLCollection: illegalCtor("HTMLCollection", {}),
    NodeList: NodeListCtor,
    // Stage C/D constructors. CSSStyleDeclaration is spec
    // surface QuickJS lacks (its style prototype has no
    // constructor global); DOMRect/DOMRectReadOnly and the
    // Performance* entries mirror api178.js/performance.js;
    // VisualViewport/ScreenOrientation are api178 illegal
    // constructors.
    CSSStyleDeclaration: illegalCtor("CSSStyleDeclaration", StyleProto),
    DOMRect: DOMRect,
    DOMRectReadOnly: DOMRectReadOnly,
    PerformanceEntry: PerformanceEntry,
    PerformanceMark: PerformanceMark,
    PerformanceMeasure: PerformanceMeasure,
    VisualViewport: illegalGlobalCtor("VisualViewport"),
    ScreenOrientation: illegalGlobalCtor("ScreenOrientation")
  };
  Object.keys(tagProtos).forEach(function (name) {
    globalsToInstall[name] = illegalCtor(name, tagProtos[name]);
  });
  Object.keys(globalsToInstall).forEach(function (name) {
    Object.defineProperty(globalThis, name, {
      value: globalsToInstall[name], writable: true, configurable: true
    });
  });
  // --- document ---
  var document = Object.create(HTMLDocumentProto);
  documentObj = document;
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
  // The global object does not inherit EventTarget.prototype
  // (QuickJS parity: window instanceof EventTarget is false),
  // so the three methods are own properties; on* handler
  // properties are only the five QuickJS wires on the window,
  // plus a plain writable onerror (assignment registers
  // nothing; the loop reads it when reporting script errors).
  ["addEventListener", "removeEventListener",
   "dispatchEvent"].forEach(function (name) {
    Object.defineProperty(globalThis, name, {
      value: EventTargetProto[name], writable: true,
      configurable: true
    });
  });
  ["popstate", "hashchange", "message", "load",
   "storage"].forEach(function (type) {
    defineHandlerProperty(globalThis, type, globalThis);
  });
  Object.defineProperty(globalThis, "onerror", {
    value: null, writable: true, enumerable: true,
    configurable: true
  });
  // window.event starts undefined; dispatch sets/restores it.
  Object.defineProperty(globalThis, "event", {
    value: undefined, writable: true, enumerable: true,
    configurable: true
  });
  // Record 180: Window interface global (YouTube's
  // webcomponents bundle references it). Illegal ctor;
  // window instanceof Window via Symbol.hasInstance (tok-js
  // breaks dispatch when the global's proto is replaced).
  if (!globalThis.Window) {
    var WindowProto = Object.create(EventTargetProto);
    Object.defineProperty(WindowProto, Symbol.toStringTag,
      { value: "Window", configurable: true });
    var WindowCtor = illegalCtor("Window", WindowProto);
    Object.defineProperty(WindowCtor, Symbol.hasInstance, {
      value: function (obj) { return obj === globalThis; } });
    Object.defineProperty(globalThis, "Window", {
      value: WindowCtor, writable: true, configurable: true });
  }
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

  // --- stage C/D window surface ---
  Object.defineProperties(globalThis, {
    getComputedStyle: { writable: true, configurable: true,
      value: getComputedStyle },
    matchMedia: { writable: true, configurable: true,
      value: matchMedia },
    screen: { writable: true, configurable: true, value: screenObj },
    // api178 assigns visualViewport (enumerable); the rest are
    // Rust-installed globals on the QuickJS side (non-enumerable).
    visualViewport: { writable: true, enumerable: true,
      configurable: true, value: visualViewportObj },
    performance: { writable: true, configurable: true,
      value: performanceObj },
    setTimeout: { writable: true, configurable: true,
      value: setTimeoutFn },
    setInterval: { writable: true, configurable: true,
      value: setIntervalFn },
    clearTimeout: { writable: true, configurable: true,
      value: clearTimeoutFn },
    clearInterval: { writable: true, configurable: true,
      value: clearIntervalFn },
    requestAnimationFrame: { writable: true, configurable: true,
      value: requestAnimationFrameFn },
    cancelAnimationFrame: { writable: true, configurable: true,
      value: cancelAnimationFrameFn },
    requestIdleCallback: { writable: true, configurable: true,
      value: requestIdleCallbackFn },
    cancelIdleCallback: { writable: true, configurable: true,
      value: cancelIdleCallbackFn },
    queueMicrotask: { writable: true, configurable: true,
      value: queueMicrotaskFn },
    garbageCollect: { writable: true, configurable: true,
      value: function garbageCollect() {} },
    scrollTo: { writable: true, configurable: true,
      value: function scrollTo(a, b) {
        requireScrollArg(arguments); windowScroll(a, b, false);
      } },
    scrollBy: { writable: true, configurable: true,
      value: function scrollBy(a, b) {
        requireScrollArg(arguments); windowScroll(a, b, true);
      } },
    scroll: { writable: true, configurable: true,
      value: function scroll(a, b) {
        requireScrollArg(arguments); windowScroll(a, b, false);
      } }
  });

  // Host entry points: fire an event at window, document, or
  // an element handle (stage B; init mirrors the QuickJS
  // external-event defaults — see fireHostEvent). Returns how
  // many listeners ran; listener errors are recorded, not
  // thrown, and drained via __plutoTakeEventErrors.
  // Host syncs the generation right after realm reset /
  // host install, before page scripts: snapshot restore can
  // carry a cacheGeneration from another process, and the
  // first lazy refresh would otherwise clear window/document
  // listeners the page already registered (load never fired).
  Object.defineProperty(globalThis, "__plutoRefreshGeneration", {
    writable: true, configurable: true,
    value: function () { return refreshGeneration(); }
  });
  Object.defineProperty(globalThis, "__plutoFireEvent", {
    writable: true, configurable: true,
    value: function (target, type, init) {
      return fireHostEvent(target, String(type), init);
    }
  });
  // Production sync dispatch: same fire, returns
  // ran * 2 + (default not prevented ? 1 : 0) so the shell
  // input path can honour preventDefault inline (QuickJS
  // dispatch_*_sync shape).
  Object.defineProperty(globalThis, "__plutoFireEventResult", {
    writable: true, configurable: true,
    value: function (target, type, init) {
      var obj;
      if (target === "document") obj = documentObj;
      else if (typeof target === "number") obj = wrap(target);
      else obj = globalThis;
      if (!obj) return 1;
      var effective = {};
      if (init && typeof init === "object") {
        Object.keys(init).forEach(function (k) { effective[k] = init[k]; });
      }
      if (effective.bubbles === undefined) effective.bubbles = false;
      if (effective.cancelable === undefined) effective.cancelable = true;
      if (effective.composed === undefined) {
        effective.composed = externalComposed(type);
      }
      var ctorName = effective.ctor || "Event";
      var Ctor = globalThis[ctorName];
      if (typeof Ctor !== "function") Ctor = EventCtor;
      var event = new Ctor(type, effective);
      Object.keys(effective).forEach(function (k) {
        if (["ctor", "bubbles", "cancelable", "composed", "type",
             "target", "currentTarget", "eventPhase",
             "defaultPrevented", "isTrusted", "timeStamp",
             "srcElement"].indexOf(k) < 0) {
          // Readonly event fields (R17 event ctors)
        // already took the value from the init dict.
        try { event[k] = effective[k]; } catch (e) {}
        }
      });
      var counter = { n: 0 };
      dispatchCore(obj, event, String(type), counter);
      return counter.n * 2 + (event.defaultPrevented ? 0 : 1);
    }
  });
  Object.defineProperty(globalThis, "__plutoTakeEventErrors", {
    writable: true, configurable: true,
    value: function () {
      var out = eventErrors;
      eventErrors = [];
      return out;
    }
  });
  // Stage D host entry points: the realm's turn pump runs one
  // timer/idle/rAF callback by id (scheduling is host-owned;
  // see TokLoopState). Each returns "" on success or the
  // callback's error message — a throwing callback is recorded
  // by the realm and never stops the loop (TabJs parity).
  Object.defineProperties(globalThis, {
    __plutoRunTimer: { writable: true, configurable: true,
      value: function (id, repeats) {
        return runCallback(timerCallbacks, id, undefined, !!repeats);
      } },
    __plutoRunIdle: { writable: true, configurable: true,
      value: function (id, didTimeout, remaining) {
        return runCallback(idleCallbacks, id, {
          didTimeout: !!didTimeout,
          timeRemaining: function () { return remaining; }
        }, false);
      } },
    __plutoRunRaf: { writable: true, configurable: true,
      value: function (id, timestamp) {
        return runCallback(rafCallbacks, id, timestamp, false);
      } },
    __plutoResetTimers: { writable: true, configurable: true,
      value: function () {
        timerCallbacks.clear();
        idleCallbacks.clear();
        rafCallbacks.clear();
      } }
  });

  // Prelude part 2 (stage E/F, below the split marker) runs
  // as a second eval -- one program over tok-js's token cap
  // (CAP_TOK) dies in the lexer, and A-D + E/F crossed it.
  // build.rs splits this file at the marker; the wrapper
  // evals part 1, rewinds the AST pool, evals part 2. The
  // shared closure helpers cross via this stash, which part 2
  // deletes before any page script runs. Later stages add
  // further parts the same way.
  Object.defineProperty(globalThis, "__plutoPrelude", {
    configurable: true,
    value: {
      hNum: hNum, hStr: hStr, domString: domString,
      domError: domError, defMethod: defMethod,
      defGetter: defGetter, defAccessor: defAccessor,
      EventTargetProto: EventTargetProto,
      standaloneTargets: standaloneTargets,
      dispatchCore: dispatchCore,
      defineHandlerProperty: defineHandlerProperty,
      EventCtor: EventCtor, DocumentProto: DocumentProto,
      location: location, setTimeoutFn: setTimeoutFn,
      cancelTimer: cancelTimer, handleOf: handleOf,
      // Stage G/H (part 3): element/tag prototypes, wrapper
      // identity, live collections, tree walks.
      ElementProto: ElementProto,
      HTMLElementProto: HTMLElementProto, tagProtos: tagProtos,
      wrap: wrap, makeCollection: makeCollection,
      parentHandle: parentHandle,
      childrenHandles: childrenHandles,
      requireHost: requireHost,
      // Stage I/J/K (parts 4/5): node/fragment/shadow
      // prototypes, tree walks, status throws, node args.
      NodeProto: NodeProto, FragmentProto: FragmentProto,
      ShadowRootProto: ShadowRootProto,
      checkStatus: checkStatus, nodeArg: nodeArg,
      isConnectedHandle: isConnectedHandle,
      composedParentHandle: composedParentHandle,
      treeRootHandle: treeRootHandle,
      shadowHostHandle: shadowHostHandle,
      isShadowRootHandle: isShadowRootHandle,
      mutationMaybe: mutationMaybe,
      ceSubtreeHook: ceSubtreeHook,
      ceRemovedHook: ceRemovedHook,
      transplantWrapper: transplantWrapper
    }
  });
})();

// === PRELUDE PART 2 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  // Part 3 (stage G/H) deletes the stash; it needs the same
  // helpers plus the element prototypes part 1 added.
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter, defAccessor = S.defAccessor;
  var EventTargetProto = S.EventTargetProto;
  var standaloneTargets = S.standaloneTargets;
  var dispatchCore = S.dispatchCore;
  var defineHandlerProperty = S.defineHandlerProperty;
  var EventCtor = S.EventCtor, DocumentProto = S.DocumentProto;
  var location = S.location, setTimeoutFn = S.setTimeoutFn;
  var cancelTimer = S.cancelTimer, handleOf = S.handleOf;

// --- DOM stage E: fetch/XHR + stage F: storage/history ---
// Fetch rides the SAME FetchBackend QuickJS uses (op 1062
// crosses to src/tok_host.rs, which builds the identical
// FetchRequest and calls start_stream_fetch; CSP
// connect-src / CORS / blocker / credentials are enforced
// by that backend in pluto-net, never re-decided here --
// the realm gate is the QuickJS pass-through). Stream
// events return one per realm turn through
// __plutoFetchEvent (Networking priority), so fetch()
// resolves at headers, chunks feed the body, done/error
// finish it -- the bindings/fetch.rs + xhr.rs shapes,
// REST round R1 (2026-12-18) brought both engines to spec
// here: formData()/bytes()/bodyUsed/disturbed/clone, real
// Blob from blob(), all XHR responseTypes (document/
// responseXML null until the R2 XML parser), XHR upload
// object+events, multipart/form-data bodies. Storage/history
// mirror bindings/storage.rs + history.rs over ops
// 1064-1070; Storage prototype + named access and
// AbortSignal addEventListener/reason statics are spec
// surface QuickJS lacks or api178.js adds (noted inline).
var OP_FETCH_START = 1062, OP_FETCH_CANCEL = 1063,
    OP_STORAGE = 1064, OP_COOKIE_GET = 1065,
    OP_COOKIE_SET = 1066, OP_HISTORY_INFO = 1067,
    OP_HISTORY_PUSH = 1068, OP_HISTORY_TRAVERSAL = 1069,
    OP_RESOLVE_URL = 1070;

// UTF-8 encode/decode (lossy, U+FFFD) + base64: bodies are
// bytes, the host ABI is UTF-8 strings (see tok_host.rs).
function utf8Encode(str) {
  var bytes = [];
  for (var i = 0; i < str.length; i++) {
    var code = str.charCodeAt(i);
    if (code < 0x80) bytes.push(code);
    else if (code < 0x800) {
      bytes.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
    } else if (code >= 0xd800 && code <= 0xdbff) {
      var lo = i + 1 < str.length ? str.charCodeAt(i + 1) : 0;
      if (lo >= 0xdc00 && lo <= 0xdfff) {
        var cp = 0x10000 + ((code - 0xd800) << 10) + (lo - 0xdc00);
        bytes.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f),
                   0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
        i++;
      } else {
        bytes.push(0xef, 0xbf, 0xbd);
      }
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      bytes.push(0xef, 0xbf, 0xbd);
    } else {
      bytes.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f),
                 0x80 | (code & 0x3f));
    }
  }
  return bytes;
}
function utf8Decode(bytes) {
  var out = "";
  var i = 0;
  while (i < bytes.length) {
    var b = bytes[i];
    var cp = -1, len = 0;
    if (b < 0x80) { cp = b; len = 1; }
    else if (b >= 0xc2 && b <= 0xdf) { cp = b & 0x1f; len = 2; }
    else if (b >= 0xe0 && b <= 0xef) { cp = b & 0x0f; len = 3; }
    else if (b >= 0xf0 && b <= 0xf4) { cp = b & 0x07; len = 4; }
    if (len > 1) {
      if (i + len > bytes.length) { cp = -1; }
      else {
        for (var j = 1; j < len; j++) {
          var c = bytes[i + j];
          if ((c & 0xc0) !== 0x80) { cp = -1; break; }
          cp = (cp << 6) | (c & 0x3f);
        }
        // Overlong / surrogate / out-of-range: replacement.
        if (cp >= 0 &&
            ((len === 2 && cp < 0x80) ||
             (len === 3 && cp < 0x800) ||
             (len === 4 && (cp < 0x10000 || cp > 0x10ffff)) ||
             (cp >= 0xd800 && cp <= 0xdfff))) {
          cp = -1;
        }
      }
    }
    if (cp < 0) { out += "\ufffd"; i += 1; continue; }
    i += len;
    if (cp > 0xffff) {
      cp -= 0x10000;
      out += String.fromCharCode(0xd800 + (cp >> 10),
                                 0xdc00 + (cp & 0x3ff));
    } else {
      out += String.fromCharCode(cp);
    }
  }
  return out;
}
var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz" +
          "0123456789+/";
function b64Encode(bytes) {
  var out = "";
  for (var i = 0; i < bytes.length; i += 3) {
    var a = bytes[i];
    var b = i + 1 < bytes.length ? bytes[i + 1] : 0;
    var c = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += B64[a >> 2] + B64[((a & 3) << 4) | (b >> 4)] +
      (i + 1 < bytes.length ? B64[((b & 15) << 2) | (c >> 6)] : "=") +
      (i + 2 < bytes.length ? B64[c & 63] : "=");
  }
  return out;
}
function b64Decode(text) {
  var bytes = [];
  var acc = 0, bits = 0;
  for (var i = 0; i < text.length; i++) {
    var ch = text[i];
    if (ch === "=") break;
    var v = B64.indexOf(ch);
    if (v < 0) continue;
    acc = (acc << 6) | v;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      bytes.push((acc >> bits) & 0xff);
    }
  }
  return bytes;
}

// FormData / URLSearchParams bodies: R1 encodes FormData
// as multipart/form-data (fixed boundary) and
// URLSearchParams as application/x-www-form-urlencoded,
// in fetch/Request/XHR on both engines.
function formUrlEncodeComponent(text) {
  var bytes = utf8Encode(text);
  var out = "";
  var hex = "0123456789ABCDEF";
  for (var i = 0; i < bytes.length; i++) {
    var b = bytes[i];
    var keep = (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5a) ||
      (b >= 0x61 && b <= 0x7a) || b === 0x2a || b === 0x2d ||
      b === 0x2e || b === 0x5f;
    if (keep) out += String.fromCharCode(b);
    else if (b === 0x20) out += "+";
    else out += "%" + hex[b >> 4] + hex[b & 15];
  }
  return out;
}
function encodeFormEntries(entries) {
  return entries.map(function (pair) {
    return formUrlEncodeComponent(String(pair[0])) + "=" +
      formUrlEncodeComponent(String(pair[1]));
  }).join("&");
}
// Stage L: Blob / ArrayBuffer / view bodies (part 6 hook
// __plutoBodyBytes -> {bytes, type} | null). QuickJS fetch
// stringifies a Blob body ("[object Object]", the stage-G
// FormData divergence shape); tok-js sends the bytes --
// spec surface, pinned tok-only.
function blobBodyOf(body) {
  var hook = globalThis.__plutoBodyBytes;
  if (typeof hook !== "function" || !body ||
      typeof body !== "object") {
    return null;
  }
  return hook(body);
}
function addBlobContentType(headersList, type) {
  if (!type) return;
  var has = headersList.some(function (p) {
    return p[0].toLowerCase() === "content-type";
  });
  if (!has) headersList.push(["Content-Type", type]);
}
function formEntriesOf(body) {
  if (body && typeof body === "object" &&
      Array.isArray(body.__entries)) {
    return body.__entries;
  }
  return null;
}
// A URLSearchParams built from a string keeps its raw text
// until mutated (QuickJS stores the serialised query and
// XHR sends it verbatim); FormData always re-encodes.
function encodeFormBody(body) {
  if (typeof body.__rawText === "string") return body.__rawText;
  return encodeFormEntries(body.__entries);
}
function addFormContentType(headersList) {
  var has = headersList.some(function (p) {
    return p[0].toLowerCase() === "content-type";
  });
  if (!has) {
    headersList.push(["Content-Type",
      "application/x-www-form-urlencoded;charset=UTF-8"]);
  }
}
function setContentTypeIfAbsent(headersList, contentType) {
  if (!contentType) return;
  var has = headersList.some(function (p) {
    return p[0].toLowerCase() === "content-type";
  });
  if (!has) headersList.push(["Content-Type", contentType]);
}
// REST round R1: multipart/form-data encoding (Fetch spec
// extract-body for FormData). Boundary is fixed unless an
// entry would collide with it, then it grows a suffix --
// deterministic for tests, still a valid boundary.
function multipartEscape(text) {
  return String(text).replace(/"/g, "%22")
    .replace(/\r/g, "%0D").replace(/\n/g, "%0A");
}
function encodeMultipart(entries) {
  var boundary = "----plutoFormBoundary7MA4YWxkTrZu0gW";
  var probe = entries.map(function (pair) {
    return String(pair[0]) + String(pair[1] && pair[1].name || "");
  }).join("");
  while (probe.indexOf(boundary) >= 0) boundary += "x";
  var bytes = [];
  function pushText(text) {
    bytes = bytes.concat(utf8Encode(text));
  }
  entries.forEach(function (pair) {
    var value = pair[1];
    pushText("--" + boundary + "\r\n" +
      "Content-Disposition: form-data; name=\"" +
      multipartEscape(pair[0]) + "\"");
    var blob = (value && typeof value === "object")
      ? blobBodyOf(value) : null;
    if (blob) {
      pushText("; filename=\"" +
        multipartEscape(value.name || "blob") + "\"\r\n" +
        "Content-Type: " +
        (blob.type || "application/octet-stream") + "\r\n\r\n");
      bytes = bytes.concat(blob.bytes);
    } else {
      pushText("\r\n\r\n");
      pushText(domString(value));
    }
    pushText("\r\n");
  });
  pushText("--" + boundary + "--\r\n");
  return {
    bytes: bytes,
    contentType: "multipart/form-data; boundary=" + boundary
  };
}
function isFormDataBody(body) {
  return !!(body && typeof body === "object" &&
    typeof globalThis.FormData === "function" &&
    body instanceof globalThis.FormData);
}
// Fetch-spec body extraction shared by fetch/Request/
// Response/XHR: {bytes, contentType} (contentType null =
// none to add). String bodies carry text/plain;charset=UTF-8.
function extractBody(body) {
  if (typeof body === "string") {
    return { bytes: utf8Encode(body),
      contentType: "text/plain;charset=UTF-8" };
  }
  if (isFormDataBody(body) && Array.isArray(body.__entries)) {
    return encodeMultipart(body.__entries || []);
  }
  var blob = blobBodyOf(body);
  if (blob && !(body instanceof globalThis.Blob)) {
    return { bytes: blob.bytes, contentType: null };
  }
  if (formEntriesOf(body)) {
    return { bytes: utf8Encode(encodeFormBody(body)),
      contentType:
        "application/x-www-form-urlencoded;charset=UTF-8" };
  }
  if (blob) {
    return { bytes: blob.bytes,
      contentType: blob.type || null };
  }
  return { bytes: utf8Encode(domString(body)),
    contentType: "text/plain;charset=UTF-8" };
}
// Response/Request formData(): parse urlencoded or
// multipart per the content type (Fetch spec); anything
// else rejects.
function parseFormDataBody(bytes, contentType) {
  var fd = new globalThis.FormData();
  var mime = String(contentType || "").split(";")[0]
    .trim().toLowerCase();
  if (mime === "application/x-www-form-urlencoded") {
    var params = new globalThis.URLSearchParams(
      utf8Decode(bytes));
    params.forEach(function (value, name) {
      fd.append(name, value);
    });
    return fd;
  }
  if (mime === "multipart/form-data") {
    var boundary = null;
    String(contentType).split(";").forEach(function (part) {
      var trimmed = part.trim();
      if (trimmed.indexOf("boundary=") === 0) {
        boundary = trimmed.slice(9).replace(/^"|"$/g, "");
      }
    });
    if (!boundary) {
      throw new TypeError(
        "formData: multipart boundary is missing");
    }
    var text = utf8Decode(bytes);
    var segments = text.split("--" + boundary);
    segments.forEach(function (segment) {
      if (segment.indexOf("\r\n") !== 0) return;
      var rest = segment.slice(2);
      var headerEnd = rest.indexOf("\r\n\r\n");
      if (headerEnd < 0) return;
      var headerText = rest.slice(0, headerEnd);
      var value = rest.slice(headerEnd + 4);
      if (value.slice(-2) === "\r\n") {
        value = value.slice(0, -2);
      }
      var name = null, filename = null, type = "";
      headerText.split("\r\n").forEach(function (line) {
        var lower = line.toLowerCase();
        if (lower.indexOf("content-disposition:") === 0) {
          var nameMatch = /name="([^"]*)"/.exec(line);
          var fileMatch = /filename="([^"]*)"/.exec(line);
          if (nameMatch) name = nameMatch[1];
          if (fileMatch) filename = fileMatch[1];
        } else if (lower.indexOf("content-type:") === 0) {
          type = line.slice(13).trim();
        }
      });
      if (name === null) return;
      if (filename !== null) {
        var makeFile = globalThis.__plutoMakeFile;
        var fileBytes = utf8Encode(value);
        fd.append(name, typeof makeFile === "function"
          ? makeFile(fileBytes, filename, type)
          : new globalThis.File(
              [new Uint8Array(fileBytes)], filename,
              { type: type }));
      } else {
        fd.append(name, value);
      }
    });
    return fd;
  }
  throw new TypeError(
    "formData: content type is not form data");
}

// --- Headers (bindings/fetch.rs install_headers_prototype) ---
var headersState = new WeakMap(); // Headers obj -> [[name, value]]
var HeadersProto = {};
Object.defineProperty(HeadersProto, Symbol.toStringTag,
  { value: "Headers", configurable: true });
function headersListOf(self, throwIfBad) {
  var list = (self && typeof self === "object")
    ? headersState.get(self) : undefined;
  if (list === undefined && throwIfBad) {
    throw new TypeError("called on a non-Headers object");
  }
  return list;
}
function normalizedHeaders(list) {
  var out = [];
  list.forEach(function (pair) {
    var lower = pair[0].toLowerCase();
    var found = null;
    out.forEach(function (entry) {
      if (entry[0] === lower) found = entry;
    });
    if (found) found[1] += ", " + pair[1];
    else out.push([lower, pair[1]]);
  });
  // Fetch spec: iteration is sorted by name (byte order;
  // names are lowercased ASCII tokens here).
  out.sort(function (a, b) {
    return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0;
  });
  return out;
}
function validHeaderName(name) {
  return /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(name);
}
function normalizeHeaderValue(value) {
  // Fetch spec: strip leading/trailing HTTP whitespace;
  // NUL/CR/LF anywhere is a TypeError.
  var v = value.replace(/^[ \t]+|[ \t]+$/g, "");
  if (/[\0\r\n]/.test(v)) {
    throw new TypeError("Headers: invalid header value");
  }
  return v;
}
function checkedHeaderPair(name, value) {
  var n = domString(name);
  if (!validHeaderName(n)) {
    throw new TypeError(
      "Headers: invalid header name \"" + n + "\"");
  }
  return [n, normalizeHeaderValue(domString(value))];
}
defMethod(HeadersProto, "get", function (name) {
  var list = headersListOf(this, true);
  var rawName = domString(name);
  if (!validHeaderName(rawName)) {
    throw new TypeError(
      "Headers: invalid header name \"" + rawName + "\"");
  }
  var want = rawName.toLowerCase();
  var values = [];
  list.forEach(function (pair) {
    if (pair[0].toLowerCase() === want) values.push(pair[1]);
  });
  return values.length ? values.join(", ") : null;
});
defMethod(HeadersProto, "has", function (name) {
  var list = headersListOf(this, true);
  var rawName = domString(name);
  if (!validHeaderName(rawName)) {
    throw new TypeError(
      "Headers: invalid header name \"" + rawName + "\"");
  }
  var want = rawName.toLowerCase();
  return list.some(function (pair) {
    return pair[0].toLowerCase() === want;
  });
});
defMethod(HeadersProto, "set", function (name, value) {
  var list = headersListOf(this, true);
  var pair = checkedHeaderPair(name, value);
  var n = pair[0], v = pair[1];
  var want = n.toLowerCase();
  for (var i = list.length - 1; i >= 0; i--) {
    if (list[i][0].toLowerCase() === want) list.splice(i, 1);
  }
  list.push([n, v]);
});
defMethod(HeadersProto, "append", function (name, value) {
  var list = headersListOf(this, true);
  list.push(checkedHeaderPair(name, value));
});
defMethod(HeadersProto, "delete", function (name) {
  var list = headersListOf(this, true);
  var rawName = domString(name);
  if (!validHeaderName(rawName)) {
    throw new TypeError(
      "Headers: invalid header name \"" + rawName + "\"");
  }
  var want = rawName.toLowerCase();
  for (var i = list.length - 1; i >= 0; i--) {
    if (list[i][0].toLowerCase() === want) list.splice(i, 1);
  }
});
["keys", "values", "entries"].forEach(function (name, which) {
  defMethod(HeadersProto, name, function () {
    var list = headersListOf(this, true);
    if (!list) return [];
    return normalizedHeaders(list).map(function (pair) {
      return which === 0 ? pair[0] : which === 1 ? pair[1] : pair;
    });
  });
});
defMethod(HeadersProto, "forEach", function (callback, thisArg) {
  var list = headersListOf(this, true);
  if (!list) return;
  var self = this;
  var thisValue = thisArg === undefined ? self : thisArg;
  normalizedHeaders(list).forEach(function (pair) {
    callback.call(thisValue, pair[1], pair[0], self);
  });
});
// api178.js Headers.getSetCookie.
defMethod(HeadersProto, "getSetCookie", function () {
  var list = headersListOf(this, true);
  if (!list) return [];
  var out = [];
  list.forEach(function (pair) {
    if (pair[0].toLowerCase() === "set-cookie") {
      out.push(pair[1]);
    }
  });
  return out;
});
// for..of: entries iterator (QuickJS install_entries_iterator
// shape: a real {next()} over the snapshot array).
Object.defineProperty(HeadersProto, Symbol.iterator, {
  writable: true, configurable: true,
  value: function () {
    var entries = HeadersProto.entries.call(this);
    var index = 0;
    return {
      next: function () {
        return index < entries.length
          ? { value: entries[index++], done: false }
          : { value: undefined, done: true };
      }
    };
  }
});
function parseHeadersInit(init) {
  var out = [];
  if (init === undefined || init === null) return out;
  if (typeof init === "object" && headersState.has(init)) {
    return headersState.get(init).map(function (pair) {
      return [pair[0], pair[1]];
    });
  }
  if (Array.isArray(init)) {
    init.forEach(function (pair) {
      if (!Array.isArray(pair) || pair.length !== 2) {
        throw new TypeError(
          "Headers: init sequence entries must be pairs");
      }
      out.push(checkedHeaderPair(pair[0], pair[1]));
    });
    return out;
  }
  if (typeof init === "object") {
    Object.keys(init).forEach(function (key) {
      out.push(checkedHeaderPair(key, init[key]));
    });
  }
  return out;
}
function makeHeaders(list) {
  var obj = Object.create(HeadersProto);
  headersState.set(obj, list);
  return obj;
}
var HeadersCtor = function Headers(init) {
  if (!(this instanceof HeadersCtor)) {
    throw new TypeError("Headers constructor requires new");
  }
  headersState.set(this, parseHeadersInit(init));
  return this;
};
HeadersCtor.prototype = HeadersProto;
Object.defineProperty(HeadersProto, "constructor",
  { value: HeadersCtor, writable: true, configurable: true });

// --- AbortController / AbortSignal ---
// QuickJS: signal proto has aborted/throwIfAborted, onabort
// own property, abort() rejects registered fetches with a
// plain Error named AbortError (make_dom_error shape);
// api178.js adds reason + AbortSignal.abort/timeout/any.
// addEventListener on the signal is spec surface QuickJS
// lacks (its signal is not an EventTarget); provided here
// via the standalone-target machinery, noted divergence.
var AbortSignalProto = Object.create(EventTargetProto);
Object.defineProperty(AbortSignalProto, Symbol.toStringTag,
  { value: "AbortSignal", configurable: true });
var signalState = new WeakMap(); // signal -> {aborted, reason, fetchIds}
function abortErrorPlain() {
  var e = new Error("The user aborted a request.");
  e.name = "AbortError";
  return e;
}
function signalReasonDefault() {
  return domError("AbortError", "signal is aborted without reason");
}
defGetter(AbortSignalProto, "aborted", function () {
  var st = (this && typeof this === "object")
    ? signalState.get(this) : undefined;
  if (!st) {
    throw new TypeError("called on a non-AbortSignal object");
  }
  return !!st.aborted;
});
defGetter(AbortSignalProto, "reason", function () {
  var st = (this && typeof this === "object")
    ? signalState.get(this) : undefined;
  if (!st) {
    throw new TypeError("called on a non-AbortSignal object");
  }
  if (!st.aborted) return undefined;
  return st.hasReason ? st.reason : signalReasonDefault();
});
defMethod(AbortSignalProto, "throwIfAborted", function () {
  var st = (this && typeof this === "object")
    ? signalState.get(this) : undefined;
  if (!st) {
    throw new TypeError("called on a non-AbortSignal object");
  }
  if (st.aborted) {
    throw st.hasReason ? st.reason : signalReasonDefault();
  }
});
function makeSignal() {
  var signal = Object.create(AbortSignalProto);
  standaloneTargets.add(signal);
  signalState.set(signal,
    { aborted: false, hasReason: false, reason: undefined,
      fetchIds: [] });
  defineHandlerProperty(signal, "abort", signal);
  return signal;
}
function abortSignal(signal, reason) {
  var st = signalState.get(signal);
  if (!st || st.aborted) return;
  st.aborted = true;
  st.hasReason = true;
  st.reason = reason !== undefined ? reason : signalReasonDefault();
  var fetchIds = st.fetchIds;
  st.fetchIds = [];
  fetchIds.forEach(function (id) {
    abortFetchEntry(id);
  });
  dispatchCore(signal, new EventCtor("abort"), "abort", null);
}
var AbortControllerProto = {};
Object.defineProperty(AbortControllerProto, Symbol.toStringTag,
  { value: "AbortController", configurable: true });
var controllerSignal = new WeakMap();
defGetter(AbortControllerProto, "signal", function () {
  var signal = (this && typeof this === "object")
    ? controllerSignal.get(this) : undefined;
  if (!signal) {
    throw new TypeError(
      "called on a non-AbortController object");
  }
  return signal;
});
defMethod(AbortControllerProto, "abort", function (reason) {
  var signal = (this && typeof this === "object")
    ? controllerSignal.get(this) : undefined;
  if (!signal) {
    throw new TypeError(
      "called on a non-AbortController object");
  }
  abortSignal(signal, reason);
});
var AbortControllerCtor = function AbortController() {
  if (!(this instanceof AbortControllerCtor)) {
    throw new TypeError(
      "AbortController constructor requires new");
  }
  var signal = makeSignal();
  controllerSignal.set(this, signal);
  return this;
};
AbortControllerCtor.prototype = AbortControllerProto;
Object.defineProperty(AbortControllerProto, "constructor",
  { value: AbortControllerCtor, writable: true,
    configurable: true });
var AbortSignalCtor = function AbortSignal() {
  throw new TypeError("Illegal constructor");
};
AbortSignalCtor.prototype = AbortSignalProto;
Object.defineProperty(AbortSignalProto, "constructor",
  { value: AbortSignalCtor, writable: true, configurable: true });
// api178.js statics.
AbortSignalCtor.abort = function () {
  var c = new AbortControllerCtor();
  c.abort(arguments[0]);
  return c.signal;
};
AbortSignalCtor.timeout = function (ms) {
  var c = new AbortControllerCtor();
  setTimeoutFn(function () {
    c.abort(domError("TimeoutError", "signal timed out"));
  }, Math.max(0, Number(ms) || 0));
  return c.signal;
};
AbortSignalCtor.any = function (signals) {
  var c = new AbortControllerCtor();
  var list = [];
  for (var s of signals) {
    if (!s || typeof s !== "object" || !signalState.has(s)) {
      throw new TypeError(
        "AbortSignal.any: argument is not an AbortSignal");
    }
    list.push(s);
  }
  for (var i = 0; i < list.length; i++) {
    if (list[i].aborted) {
      c.abort(list[i].reason);
      return c.signal;
    }
  }
  list.forEach(function (sig) {
    sig.addEventListener("abort", function () {
      c.abort(sig.reason);
    }, { once: true });
  });
  return c.signal;
};

// --- Response body stream (stage L: real ReadableStream) ---
// QuickJS Response.body is a ReadableStream (getReader /
// cancel / locked / tee / pipeTo via api178; reader
// read/releaseLock/cancel/closed; chunks are Uint8Array).
// Part 6 installs __plutoMakeBodyStream, which builds that
// stream over this body record (chunks cross as byte arrays
// through body.streamController, cancel sets
// streamCancelled); the minimal reader below is only the
// fallback if part 6 never ran.
var BODY_BUFFER_CAP = 10 * 1024 * 1024;
function makeBodyStream(body) {
  body.streamQueue = [];
  body.streamWaiters = [];
  body.streamLocked = false;
  body.streamCancelled = false;
  body.streamController = null;
  var make = globalThis.__plutoMakeBodyStream;
  if (typeof make === "function") {
    body.stream = make(body);
    return body.stream;
  }
  var stream = {};
  body.stream = stream;
  Object.defineProperty(stream, "locked", {
    enumerable: true, configurable: true,
    get: function () { return body.streamLocked; }
  });
  stream.getReader = function (options) {
    if (options && options.mode === "byob") {
      throw new TypeError("BYOB readers are not supported");
    }
    if (body.streamLocked) {
      throw new TypeError("ReadableStream is locked");
    }
    body.streamLocked = true;
    var reader = {};
    reader.read = function () {
      if (body.streamQueue.length) {
        var chunk = body.streamQueue.shift();
        return Promise.resolve(
          { value: { byteLength: chunk.length }, done: false });
      }
      if (body.streamError !== null) {
        return Promise.reject(body.streamError);
      }
      if (body.complete || body.streamCancelled) {
        return Promise.resolve({ value: undefined, done: true });
      }
      return new Promise(function (resolve, reject) {
        body.streamWaiters.push({ resolve: resolve, reject: reject });
      });
    };
    reader.releaseLock = function () { body.streamLocked = false; };
    reader.cancel = function () {
      body.streamCancelled = true;
      flushStreamWaiters(body);
      return Promise.resolve();
    };
    return reader;
  };
  stream.cancel = function () {
    body.streamCancelled = true;
    flushStreamWaiters(body);
    return Promise.resolve();
  };
  return stream;
}
function flushStreamWaiters(body) {
  if (body.streamController) {
    // Stage L real stream: error/close through its
    // controller (idempotent there).
    if (body.streamError !== null) {
      body.streamController.error(body.streamError);
    } else if (body.complete || body.streamCancelled) {
      body.streamController.close();
    }
    return;
  }
  var waiters = body.streamWaiters;
  body.streamWaiters = [];
  waiters.forEach(function (w) {
    if (body.streamError !== null) w.reject(body.streamError);
    else w.resolve({ value: undefined, done: true });
  });
}
function pushStreamChunk(body, chunk) {
  if (body.streamCancelled || body.streamError !== null) return;
  if (body.streamController) {
    body.streamController.enqueue(chunk);
    return;
  }
  if (body.streamWaiters.length) {
    var w = body.streamWaiters.shift();
    w.resolve({ value: { byteLength: chunk.length }, done: false });
  } else {
    body.streamQueue.push(chunk);
  }
}

// --- Response (bindings/fetch.rs install_response_prototype) ---
var responseState = new WeakMap(); // Response -> body record
var ResponseProto = {};
Object.defineProperty(ResponseProto, Symbol.toStringTag,
  { value: "Response", configurable: true });
function defaultStatusText(status) {
  var table = { 200: "OK", 201: "Created", 204: "No Content",
    301: "Moved Permanently", 302: "Found", 304: "Not Modified",
    400: "Bad Request", 401: "Unauthorized", 403: "Forbidden",
    404: "Not Found", 500: "Internal Server Error" };
  return table[status] || "";
}
// One body record: bytes buffered so far, headers list,
// completion, waiters (text/json/blob/arrayBuffer called
// before done), clone tees, stream. Mirrors BindingState's
// response_bodies/headers/complete/tees/waiters maps.
function makeBodyRecord(headersList, url, redirected) {
  return {
    bytes: [], headers: headersList, url: url,
    redirected: redirected, complete: false,
    waiters: [], tees: [], stream: null, streamQueue: [],
    streamWaiters: [], streamLocked: false,
    streamCancelled: false, streamError: null,
    errored: false, disturbed: false, hasBody: true
  };
}
function makeResponseObject(body, status, statusText, type,
    target) {
  var obj = target || Object.create(ResponseProto);
  responseState.set(obj, body);
  // Plain own data properties, QuickJS shape (the
  // prototype accessors below read them back). Defined, not
  // assigned: assignment would hit the getter-only prototype
  // accessors and silently no-op.
  var own = function (name, value) {
    Object.defineProperty(obj, name, {
      value: value, writable: true, enumerable: true,
      configurable: true
    });
  };
  own("status", status);
  own("statusText", statusText);
  own("type", type);
  own("url", body.url);
  own("redirected", body.redirected);
  if (body.hasBody) makeBodyStream(body);
  if (body.bytes.length) {
    pushStreamChunk(body, body.bytes.slice());
  }
  return obj;
}
function bodyValue(body, kind) {
  if (kind === "json") {
    return JSON.parse(utf8Decode(body.bytes));
  }
  if (kind === "blob") {
    var ty = "";
    body.headers.forEach(function (pair) {
      if (!ty && pair[0].toLowerCase() === "content-type") {
        ty = pair[1];
      }
    });
    var makeBlob = globalThis.__plutoMakeBlob;
    return typeof makeBlob === "function"
      ? makeBlob(body.bytes.slice(), ty)
      : { size: body.bytes.length, type: ty };
  }
  if (kind === "formData") {
    var ct = "";
    body.headers.forEach(function (pair) {
      if (!ct && pair[0].toLowerCase() === "content-type") {
        ct = pair[1];
      }
    });
    return parseFormDataBody(body.bytes, ct);
  }
  if (kind === "bytes") {
    return new Uint8Array(body.bytes);
  }
  if (kind === "arrayBuffer") {
    // Stage L: a real ArrayBuffer (part 6 hook), the
    // QuickJS shape. {byteLength} only if part 6 never ran.
    var makeBuffer = globalThis.__plutoMakeArrayBuffer;
    if (typeof makeBuffer === "function") {
      return makeBuffer(body.bytes);
    }
    return { byteLength: body.bytes.length };
  }
  return utf8Decode(body.bytes);
}
function readBody(self, kind) {
  var body = (self && typeof self === "object")
    ? responseState.get(self) : undefined;
  if (!body) {
    return Promise.reject(new TypeError(
      "called on a non-Response object"));
  }
  if (body.disturbed ||
      (body.stream && body.stream.locked)) {
    return Promise.reject(new TypeError(
      "Body is disturbed or locked"));
  }
  body.disturbed = true;
  if (body.complete) {
    try {
      return Promise.resolve(bodyValue(body, kind));
    } catch (e) {
      return Promise.reject(e);
    }
  }
  if (body.errored) {
    return Promise.reject(new TypeError(body.errorMessage));
  }
  return new Promise(function (resolve, reject) {
    body.waiters.push({ resolve: resolve, reject: reject,
                        kind: kind });
  });
}
defGetter(ResponseProto, "ok", function () {
  var status = this && this.status;
  return status >= 200 && status < 300;
});
["status", "statusText", "type", "url", "redirected"]
  .forEach(function (prop) {
    // Own data property shadows this; the accessor only
    // shows on a bare prototype-chain object (QuickJS
    // shape: reads the own property, undefined if absent).
    defGetter(ResponseProto, prop, function () {
      return Object.prototype.hasOwnProperty.call(this, prop)
        ? this[prop] : undefined;
    });
  });
defMethod(ResponseProto, "text", function () {
  return readBody(this, "text");
});
defMethod(ResponseProto, "json", function () {
  return readBody(this, "json");
});
defMethod(ResponseProto, "blob", function () {
  return readBody(this, "blob");
});
defMethod(ResponseProto, "arrayBuffer", function () {
  return readBody(this, "arrayBuffer");
});
defMethod(ResponseProto, "formData", function () {
  return readBody(this, "formData");
});
defMethod(ResponseProto, "bytes", function () {
  return readBody(this, "bytes");
});
defGetter(ResponseProto, "bodyUsed", function () {
  var body = (this && typeof this === "object")
    ? responseState.get(this) : undefined;
  return !!(body && body.disturbed);
});
defGetter(ResponseProto, "headers", function () {
  var body = (this && typeof this === "object")
    ? responseState.get(this) : undefined;
  if (!body) {
    throw new TypeError("called on a non-Response object");
  }
  if (!body.headersObj) {
    body.headersObj = makeHeaders(body.headers);
  }
  return body.headersObj;
});
defGetter(ResponseProto, "body", function () {
  var body = (this && typeof this === "object")
    ? responseState.get(this) : undefined;
  if (!body) {
    throw new TypeError("called on a non-Response object");
  }
  return body.hasBody ? body.stream : null;
});
defMethod(ResponseProto, "clone", function () {
  var body = (this && typeof this === "object")
    ? responseState.get(this) : undefined;
  if (!body) {
    throw new TypeError("called on a non-Response object");
  }
  if (body.disturbed ||
      (body.stream && body.stream.locked)) {
    throw new TypeError("Body is disturbed or locked");
  }
  var cloneBody = makeBodyRecord(
    body.headers.map(function (p) { return [p[0], p[1]]; }),
    body.url, body.redirected);
  cloneBody.bytes = body.bytes.slice();
  cloneBody.complete = body.complete;
  cloneBody.hasBody = body.hasBody;
  cloneBody.errored = body.errored;
  cloneBody.errorMessage = body.errorMessage;
  var clone = makeResponseObject(cloneBody, this.status,
    this.statusText, this.type);
  if (!body.complete && !body.errored) {
    // Live tee: later chunks fan out (transitively).
    body.tees.push(cloneBody);
  }
  return clone;
});
var ResponseCtor = function Response(body, init) {
  if (!(this instanceof ResponseCtor)) {
    throw new TypeError("Response constructor requires new");
  }
  var extracted = (body === undefined || body === null)
    ? null : extractBody(body);
  var bytes = extracted ? extracted.bytes : [];
  var status = 200, statusText = "", headersList = [];
  if (init && typeof init === "object") {
    if (init.status !== undefined) {
      status = Math.floor(Number(init.status));
    }
    if (init.statusText !== undefined) {
      statusText = domString(init.statusText);
    }
    if (init.headers !== undefined) {
      headersList = parseHeadersInit(init.headers);
    }
  }
  if (!(status >= 200 && status <= 599)) {
    throw new RangeError(
      "Response: status must be in the range 200-599");
  }
  if (/[^\t\x20-\x7e\x80-\xff]/.test(statusText)) {
    throw new TypeError("Response: invalid statusText");
  }
  if (extracted && [204, 205, 304].indexOf(status) >= 0) {
    throw new TypeError(
      "Response: status " + status + " cannot have a body");
  }
  if (extracted) {
    setContentTypeIfAbsent(headersList, extracted.contentType);
  }
  var record = makeBodyRecord(headersList, "", false);
  record.bytes = bytes;
  record.complete = true;
  record.hasBody = !!extracted;
  return makeResponseObject(record, status,
    statusText === "" ? defaultStatusText(status) : statusText,
    "default", this);
};
ResponseCtor.prototype = ResponseProto;
Object.defineProperty(ResponseProto, "constructor",
  { value: ResponseCtor, writable: true, configurable: true });
// api178.js statics.
ResponseCtor.json = function (data, init) {
  var headers = new HeadersCtor((init && init.headers) || {});
  if (!headers.has("content-type")) {
    headers.set("content-type", "application/json");
  }
  var merged = {};
  if (init) {
    Object.keys(init).forEach(function (k) { merged[k] = init[k]; });
  }
  merged.headers = headers;
  return new ResponseCtor(JSON.stringify(data), merged);
};
ResponseCtor.redirect = function (url, status) {
  var code = status === undefined ? 302 : status;
  if ([301, 302, 303, 307, 308].indexOf(code) < 0) {
    throw new RangeError("Invalid redirect status: " + code);
  }
  return new ResponseCtor(null,
    { status: code, headers: { Location: String(url) } });
};
ResponseCtor.error = function () {
  var record = makeBodyRecord([], "", false);
  record.complete = true;
  record.hasBody = false;
  return makeResponseObject(record, 0, "", "error");
};

// --- Request (bindings/fetch.rs install_request_prototype) ---
// REST round R1: full init fields, body reads over the
// stored bytes (bodyUsed/disturbed like Response), clone
// carries the body, method/URL validation per Fetch spec.
var requestState = new WeakMap(); // Request -> stored record
var RequestProto = {};
Object.defineProperty(RequestProto, Symbol.toStringTag,
  { value: "Request", configurable: true });
function requestRecord(self) {
  var st = (self && typeof self === "object")
    ? requestState.get(self) : undefined;
  if (!st) {
    throw new TypeError("called on a non-Request object");
  }
  return st;
}
["url", "method", "mode", "credentials", "cache", "redirect",
 "referrer", "referrerPolicy", "integrity", "keepalive",
 "destination"].forEach(function (prop) {
  defGetter(RequestProto, prop, function () {
    return requestRecord(this)[prop];
  });
});
defGetter(RequestProto, "headers", function () {
  var st = requestRecord(this);
  if (!st.headersObj) st.headersObj = makeHeaders(st.headers);
  return st.headersObj;
});
defGetter(RequestProto, "signal", function () {
  var st = requestRecord(this);
  if (!st.signal) {
    var controller = new AbortControllerCtor();
    st.signal = controller.signal;
  }
  return st.signal;
});
defGetter(RequestProto, "bodyUsed", function () {
  return requestRecord(this).disturbed;
});
defGetter(RequestProto, "body", function () {
  var st = requestRecord(this);
  if (st.body === null) return null;
  if (!st.bodyStream) {
    var record = makeBodyRecord(st.headers, st.url, false);
    record.bytes = st.body.slice();
    record.complete = true;
    st.bodyRecord = record;
    makeBodyStream(record);
    st.bodyStream = record.stream;
  }
  return st.bodyStream;
});
function readRequestBody(self, kind) {
  var st;
  try {
    st = requestRecord(self);
  } catch (e) {
    return Promise.reject(e);
  }
  if (st.disturbed ||
      (st.bodyStream && st.bodyStream.locked)) {
    return Promise.reject(new TypeError(
      "Body is disturbed or locked"));
  }
  st.disturbed = true;
  var record = makeBodyRecord(st.headers, st.url, false);
  record.bytes = st.body === null ? [] : st.body.slice();
  record.complete = true;
  try {
    return Promise.resolve(bodyValue(record, kind));
  } catch (e) {
    return Promise.reject(e);
  }
}
["text", "json", "blob", "arrayBuffer", "formData", "bytes"]
  .forEach(function (kind) {
    defMethod(RequestProto, kind, function () {
      return readRequestBody(this, kind);
    });
  });
defMethod(RequestProto, "clone", function () {
  var st = requestRecord(this);
  if (st.disturbed ||
      (st.bodyStream && st.bodyStream.locked)) {
    throw new TypeError("Body is disturbed or locked");
  }
  var clone = new RequestCtor(st.url, {
    method: st.method, headers: st.headers,
    signal: st.signal || undefined, mode: st.mode,
    credentials: st.credentials, cache: st.cache,
    redirect: st.redirect, referrer: st.referrer || undefined,
    referrerPolicy: st.referrerPolicy,
    integrity: st.integrity, keepalive: st.keepalive
  });
  var cloneState = requestState.get(clone);
  cloneState.body = st.body === null ? null : st.body.slice();
  return clone;
});
function validFetchUrl(url) {
  var m = /^https?:\/\/([^\/?#]+)/.exec(url);
  if (!m) return false;
  var host = m[1].split("@").pop();
  if (host.indexOf("[") >= 0 || host.indexOf("]") >= 0) {
    return /^\[[0-9A-Fa-f:]+\](:\d+)?$/.test(host);
  }
  return host.length > 0 && !/[\s<>^`{|}]/.test(host);
}
function resolveFetchUrl(url) {
  var resolved = hStr(OP_RESOLVE_URL, 0, url);
  return resolved || url;
}
function normalizeMethod(method, what) {
  var m = domString(method);
  if (!validHeaderName(m)) {
    throw new TypeError(what + ": invalid method \"" + m + "\"");
  }
  var upper = m.toUpperCase();
  if (upper === "CONNECT" || upper === "TRACE" ||
      upper === "TRACK") {
    throw new TypeError(
      what + ": forbidden method \"" + upper + "\"");
  }
  if (["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"]
      .indexOf(upper) >= 0) {
    return upper;
  }
  return m;
}
function requestDefaults(url) {
  return {
    url: url, method: "GET", headers: [], body: null,
    signal: null, headersObj: null, mode: "cors",
    credentials: "same-origin", cache: "default",
    redirect: "follow", referrer: "about:client",
    referrerPolicy: "", integrity: "", keepalive: false,
    destination: "", disturbed: false, bodyStream: null,
    bodyRecord: null
  };
}
function applyRequestInit(stored, init, what) {
  if (!init || typeof init !== "object") return;
  if (init.method !== undefined) {
    stored.method = normalizeMethod(init.method, what);
  }
  if (init.headers !== undefined) {
    stored.headers = parseHeadersInit(init.headers);
    stored.headersObj = null;
  }
  if (init.body !== undefined && init.body !== null) {
    var extracted = extractBody(init.body);
    stored.body = extracted.bytes;
    setContentTypeIfAbsent(stored.headers,
      extracted.contentType);
    stored.headersObj = null;
  }
  var enums = [
    ["mode", ["navigate", "same-origin", "no-cors", "cors"]],
    ["credentials", ["omit", "same-origin", "include"]],
    ["cache", ["default", "no-store", "reload", "no-cache",
      "force-cache", "only-if-cached"]],
    ["redirect", ["follow", "error", "manual"]],
    ["referrerPolicy", ["", "no-referrer",
      "no-referrer-when-downgrade", "same-origin", "origin",
      "strict-origin", "origin-when-cross-origin",
      "strict-origin-when-cross-origin", "unsafe-url"]]
  ];
  enums.forEach(function (pair) {
    if (init[pair[0]] !== undefined) {
      var value = domString(init[pair[0]]);
      if (pair[1].indexOf(value) < 0) {
        throw new TypeError(what + ": invalid " + pair[0] +
          " \"" + value + "\"");
      }
      stored[pair[0]] = value;
    }
  });
  if (init.referrer !== undefined) {
    stored.referrer = domString(init.referrer);
  }
  if (init.integrity !== undefined) {
    stored.integrity = domString(init.integrity);
  }
  if (init.keepalive !== undefined) {
    stored.keepalive = !!init.keepalive;
  }
  if (init.signal !== undefined && init.signal !== null) {
    if (typeof init.signal === "object" &&
        signalState.has(init.signal)) {
      stored.signal = init.signal;
    } else {
      throw new TypeError(
        what + ": signal is not an AbortSignal");
    }
  }
}
var RequestCtor = function Request(input, init) {
  if (!(this instanceof RequestCtor)) {
    throw new TypeError("Request constructor requires new");
  }
  var stored;
  if (typeof input === "string" ||
      (input && typeof input === "object" &&
       typeof input.href === "string" &&
       !requestState.has(input))) {
    var urlText = typeof input === "string"
      ? input : input.href;
    stored = requestDefaults(resolveFetchUrl(urlText));
  } else if (input && typeof input === "object" &&
             requestState.has(input)) {
    var src = requestState.get(input);
    if (src.disturbed) {
      throw new TypeError("Body is disturbed or locked");
    }
    stored = requestDefaults(src.url);
    ["method", "mode", "credentials", "cache", "redirect",
     "referrer", "referrerPolicy", "integrity", "keepalive",
     "destination", "signal"].forEach(function (prop) {
      stored[prop] = src[prop];
    });
    stored.headers = src.headers.map(function (p) {
      return [p[0], p[1]];
    });
    stored.body = src.body === null ? null : src.body.slice();
    if (!init || init.body === undefined) {
      // Constructing from a Request disturbs its body when
      // the body is carried over (Fetch spec).
      if (src.body !== null) src.disturbed = true;
    }
  } else {
    throw new TypeError(
      "Request: input is not a URL string or Request");
  }
  applyRequestInit(stored, init, "Request");
  if (!validFetchUrl(stored.url)) {
    throw new TypeError("Request: invalid URL");
  }
  if (stored.body !== null &&
      (stored.method === "GET" || stored.method === "HEAD")) {
    throw new TypeError(
      "Request: GET/HEAD requests cannot have a body");
  }
  requestState.set(this, stored);
  return this;
};
RequestCtor.prototype = RequestProto;
Object.defineProperty(RequestProto, "constructor",
  { value: RequestCtor, writable: true, configurable: true });

// --- fetch() + stream-event routing ---
// Pending entries by host id: fetch entries carry
// resolve/reject + the live body record once headers land;
// XHR entries carry the XHR record (below). Abort removes
// the entry, so a late backend event is ignored (QuickJS).
var fetchEntries = new Map();
function startHostFetch(request) {
  return hNum(OP_FETCH_START, 0, JSON.stringify(request));
}
function cancelHostFetch(id) {
  hNum(OP_FETCH_CANCEL, 0, String(id));
}
function finishBody(body, errorMessage) {
  var bodies = [body];
  for (var i = 0; i < bodies.length; i++) {
    bodies[i].tees.forEach(function (tee) { bodies.push(tee); });
  }
  bodies.forEach(function (b) {
    var waiters = b.waiters;
    b.waiters = [];
    if (errorMessage !== null) {
      b.errored = true;
      b.errorMessage = errorMessage;
      b.streamError = new TypeError(errorMessage);
      flushStreamWaiters(b);
      waiters.forEach(function (w) {
        w.reject(new TypeError(errorMessage));
      });
    } else {
      b.complete = true;
      flushStreamWaiters(b);
      waiters.forEach(function (w) {
        try {
          w.resolve(bodyValue(b, w.kind));
        } catch (e) {
          w.reject(e);
        }
      });
    }
    b.tees = [];
  });
}
function abortFetchEntry(id) {
  var entry = fetchEntries.get(id);
  if (!entry) return;
  fetchEntries.delete(id);
  cancelHostFetch(id);
  if (entry.kind === "fetch") {
    if (entry.body) {
      finishBody(entry.body, "The user aborted a request.");
    }
    if (entry.reject) entry.reject(abortErrorPlain());
  }
  // XHR entries are aborted through the XHR object itself,
  // never through a signal (no signal surface on XHR).
}
// Performance resource entries (round R4): fetch/XHR
// completions report through the css_obs_family hook, the
// QuickJS bindings/fetch.rs report_resource_entry shape.
function reportResourceEntry(url, initiator, startedAt,
                             status, transferSize) {
  try {
    var perf = globalThis.performance;
    if (perf && typeof perf.__plutoAddResourceEntry ===
        "function" && url) {
      var now = perf.now();
      perf.__plutoAddResourceEntry(url, initiator,
        startedAt, Math.max(0, now - startedAt),
        transferSize || 0, status || 0);
    }
  } catch (e) { /* timeline is best-effort */ }
}
function perfNowSafe() {
  var perf = globalThis.performance;
  return perf && typeof perf.now === "function"
    ? perf.now() : 0;
}
function fetchFn(input, init) {
  return new Promise(function (resolve, reject) {
    var stored;
    try {
      // Build through the Request constructor so fetch and
      // Request share validation/body extraction exactly.
      stored = requestState.get(new RequestCtor(input, init));
    } catch (e) {
      reject(e);
      return;
    }
    var signal = stored.signal;
    if (signal && signalState.get(signal).aborted) {
      reject(abortErrorPlain());
      return;
    }
    var id = startHostFetch({
      url: stored.url, method: stored.method,
      headers: stored.headers,
      bodyB64: stored.body === null ? null
        : b64Encode(stored.body),
      mode: stored.mode, credentials: stored.credentials
    });
    if (!(id > 0)) {
      reject(new TypeError("fetch: no fetch backend installed"));
      return;
    }
    fetchEntries.set(id, {
      kind: "fetch", resolve: resolve, reject: reject,
      body: null, url: stored.url, signal: signal,
      startedAt: perfNowSafe(), status: 0, bytes: 0
    });
    if (signal) signalState.get(signal).fetchIds.push(id);
  });
}
function detachSignal(entry, id) {
  if (entry.signal) {
    var ids = signalState.get(entry.signal).fetchIds;
    var at = ids.indexOf(id);
    if (at >= 0) ids.splice(at, 1);
  }
}
// One stream event from the realm pump (host JSON shape in
// src/tok_host.rs). Returns "" or an error message for the
// pump's script-error recording.
function handleFetchEvent(event) {
  try {
    var entry = fetchEntries.get(event.id);
    if (!entry) return "";
    if (entry.kind === "xhr") return handleXhrEvent(entry, event);
    if (entry.kind === "eventsource") {
      // Stage L: EventSource rides this backend (the
      // QuickJS eventsource.rs routing); part 6 owns it.
      var esHandler = globalThis.__plutoEsFetchEvent;
      return typeof esHandler === "function"
        ? esHandler(entry, event) : "";
    }
    if (event.kind === "headers") {
      var body = makeBodyRecord(event.headers, entry.url, false);
      entry.body = body;
      var statusText = event.statusText === ""
        ? defaultStatusText(event.status) : event.statusText;
      entry.status = event.status;
      var response = makeResponseObject(body, event.status,
        statusText, event.responseType);
      var resolve = entry.resolve;
      entry.resolve = null;
      entry.reject = null;
      if (resolve) resolve(response);
    } else if (event.kind === "chunk") {
      if (!entry.body) return "";
      var chunk = b64Decode(event.bytesB64);
      var bodies = [entry.body];
      for (var i = 0; i < bodies.length; i++) {
        bodies[i].tees.forEach(function (tee) {
          bodies.push(tee);
        });
      }
      bodies.forEach(function (b) {
        if (b.streamError !== null) return;
        b.bytes = b.bytes.concat(chunk);
        if (b.bytes.length > BODY_BUFFER_CAP) {
          finishBody(b,
            "fetch: response body exceeds the 10 MiB buffer cap");
        } else {
          pushStreamChunk(b, chunk);
        }
      });
    } else if (event.kind === "done") {
      fetchEntries.delete(event.id);
      detachSignal(entry, event.id);
      reportResourceEntry(entry.url, "fetch",
        entry.startedAt || 0, entry.status || 0,
        entry.body ? entry.body.bytes.length : 0);
      if (entry.body) finishBody(entry.body, null);
    } else if (event.kind === "error") {
      fetchEntries.delete(event.id);
      detachSignal(entry, event.id);
      if (entry.body) {
        finishBody(entry.body, event.error);
      } else if (entry.reject) {
        entry.reject(new TypeError(event.error));
      }
    }
    return "";
  } catch (e) {
    return e && e.message ? String(e.message) : String(e);
  }
}

// --- XMLHttpRequest (bindings/xhr.rs) ---
var xhrState = new WeakMap(); // XHR obj -> record
var XhrProto = Object.create(EventTargetProto);
Object.defineProperty(XhrProto, Symbol.toStringTag,
  { value: "XMLHttpRequest", configurable: true });
function xhrRecord(self) {
  var st = (self && typeof self === "object")
    ? xhrState.get(self) : undefined;
  if (!st) {
    throw new TypeError("called on a non-XMLHttpRequest object");
  }
  return st;
}
function fireXhrEvent(st, type, loaded, total) {
  var event = new EventCtor(type);
  if (loaded !== undefined) {
    event.loaded = loaded;
    event.total = total;
    event.lengthComputable = total > 0;
  }
  dispatchCore(st.obj, event, type, null);
}
function xhrContentLength(headersList) {
  var total = 0;
  headersList.forEach(function (pair) {
    if (pair[0].toLowerCase() === "content-length") {
      var n = parseInt(pair[1].trim(), 10);
      total = isNaN(n) ? 0 : n;
    }
  });
  return total;
}
function cancelXhrTimer(st) {
  if (st.timeoutTimer !== null) {
    cancelTimer(st.timeoutTimer);
    st.timeoutTimer = null;
  }
}
function terminateXhrFetch(st) {
  st.sendFlag = false;
  if (st.fetchId !== null) {
    fetchEntries.delete(st.fetchId);
    cancelHostFetch(st.fetchId);
    st.fetchId = null;
  }
  cancelXhrTimer(st);
}
function failXhr(st) {
  st.sendFlag = false;
  st.readyState = 4;
  fireXhrEvent(st, "readystatechange");
  fireXhrEvent(st, "error");
  fireXhrEvent(st, "loadend");
}
function handleXhrEvent(entry, event) {
  var st = entry.xhr;
  try {
    if (!st.sendFlag) {
      if (event.kind === "done" || event.kind === "error") {
        fetchEntries.delete(event.id);
      }
      return "";
    }
    if (event.kind === "headers") {
      st.status = event.status;
      st.statusText = event.statusText;
      st.responseHeaders = event.headers;
      st.readyState = 2;
      fireXhrEvent(st, "readystatechange");
    } else if (event.kind === "chunk") {
      var chunk = b64Decode(event.bytesB64);
      st.responseBody = st.responseBody.concat(chunk);
      if (st.responseBody.length > BODY_BUFFER_CAP) {
        terminateXhrFetch(st);
        st.readyState = 4;
        fireXhrEvent(st, "readystatechange");
        fireXhrEvent(st, "error");
        fireXhrEvent(st, "loadend");
        return "";
      }
      st.readyState = 3;
      fireXhrEvent(st, "readystatechange");
      fireXhrEvent(st, "progress", st.responseBody.length,
                   xhrContentLength(st.responseHeaders));
    } else if (event.kind === "done") {
      cancelXhrTimer(st);
      fetchEntries.delete(event.id);
      reportResourceEntry(st.responseUrl || st.url,
        "xmlhttprequest", entry.startedAt || 0, st.status,
        st.responseBody.length);
      st.sendFlag = false;
      st.fetchId = null;
      st.readyState = 4;
      var loaded = st.responseBody.length;
      var total = xhrContentLength(st.responseHeaders);
      fireXhrEvent(st, "readystatechange");
      fireXhrEvent(st, "load", loaded, total);
      fireXhrEvent(st, "loadend", loaded, total);
    } else if (event.kind === "error") {
      cancelXhrTimer(st);
      fetchEntries.delete(event.id);
      st.sendFlag = false;
      st.fetchId = null;
      st.readyState = 4;
      fireXhrEvent(st, "readystatechange");
      fireXhrEvent(st, "error");
      fireXhrEvent(st, "loadend");
    }
    return "";
  } catch (e) {
    return e && e.message ? String(e.message) : String(e);
  }
}
defGetter(XhrProto, "readyState", function () {
  var st = xhrState.get(this);
  return st ? st.readyState : 0;
});
defGetter(XhrProto, "status", function () {
  var st = xhrState.get(this);
  return st ? st.status : 0;
});
defGetter(XhrProto, "statusText", function () {
  var st = xhrState.get(this);
  return st ? st.statusText : "";
});
defGetter(XhrProto, "responseURL", function () {
  var st = xhrState.get(this);
  return st ? st.responseUrl : "";
});
defGetter(XhrProto, "responseText", function () {
  var st = xhrState.get(this);
  if (!st) return "";
  if (st.responseType !== "" && st.responseType !== "text") {
    throw domError("InvalidStateError",
      "responseText is only available for text responses");
  }
  if (st.readyState !== 3 && st.readyState !== 4) {
    return "";
  }
  return utf8Decode(st.responseBody);
});
defGetter(XhrProto, "response", function () {
  var st = xhrState.get(this);
  if (!st) return null;
  if (st.responseType === "" || st.responseType === "text") {
    return utf8Decode(st.responseBody);
  }
  if (st.responseType === "json") {
    if (st.readyState !== 4 || !st.responseBody.length) {
      return null;
    }
    try {
      return JSON.parse(utf8Decode(st.responseBody));
    } catch (e) {
      return null;
    }
  }
  if (st.readyState !== 4) return null;
  if (st.responseType === "arraybuffer") {
    var makeBuffer = globalThis.__plutoMakeArrayBuffer;
    return typeof makeBuffer === "function"
      ? makeBuffer(st.responseBody.slice())
      : { byteLength: st.responseBody.length };
  }
  if (st.responseType === "blob") {
    var makeBlob = globalThis.__plutoMakeBlob;
    var blobType = st.mimeOverride || "";
    if (!blobType) {
      st.responseHeaders.forEach(function (pair) {
        if (!blobType &&
            pair[0].toLowerCase() === "content-type") {
          blobType = pair[1];
        }
      });
    }
    return typeof makeBlob === "function"
      ? makeBlob(st.responseBody.slice(), blobType)
      : { size: st.responseBody.length, type: blobType };
  }
  // "document": parsed by the SOAP round's xml_family.js
  // hook; null for a non-XML/HTML response (spec).
  if (st.responseType === "document") {
    return xhrXmlDocument(st);
  }
  return null;
});
// XHR document response (R2): final MIME type decides —
// XML MIME parses as XML, text/html only when responseType
// is "document", anything else null. Parsed once, cached
// (identity stable across accesses, reset on open).
function xhrXmlDocument(st) {
  if (!st || st.readyState !== 4) return null;
  if (st.responseType !== "" && st.responseType !== "document") {
    return null;
  }
  if (st.xmlDocSet) return st.xmlDoc;
  var mime = st.mimeOverride || "";
  if (!mime) {
    st.responseHeaders.forEach(function (pair) {
      if (!mime && pair[0].toLowerCase() === "content-type") {
        mime = pair[1];
      }
    });
  }
  var essence = mime.split(";")[0].trim().toLowerCase();
  var doc = null;
  var parse = globalThis.__plutoXmlParseForXhr;
  if (typeof parse === "function" &&
      !(essence === "text/html" &&
        st.responseType !== "document")) {
    doc = parse(utf8Decode(st.responseBody), mime);
  }
  st.xmlDoc = doc;
  st.xmlDocSet = true;
  return doc;
}
defGetter(XhrProto, "responseXML", function () {
  return xhrXmlDocument(xhrState.get(this));
});
defGetter(XhrProto, "upload", function () {
  var st = xhrState.get(this);
  if (!st) {
    throw new TypeError(
      "called on a non-XMLHttpRequest object");
  }
  if (!st.uploadObj) {
    var upload = Object.create(
      globalThis.XMLHttpRequestUpload
        ? globalThis.XMLHttpRequestUpload.prototype
        : EventTargetProto);
    standaloneTargets.add(upload);
    ["loadstart", "progress", "abort", "error", "load",
     "timeout", "loadend"].forEach(function (type) {
      defineHandlerProperty(upload, type, upload);
    });
    st.uploadObj = upload;
  }
  return st.uploadObj;
});
defAccessor(XhrProto, "responseType",
  function () {
    var st = xhrState.get(this);
    return st ? st.responseType : "";
  },
  function (value) {
    var st = xhrRecord(this);
    var v = domString(value);
    if (["", "text", "json", "arraybuffer", "blob", "document"]
        .indexOf(v) < 0) {
      throw new TypeError(
        "responseType: invalid value \"" + v + "\"");
    }
    if (st.sendFlag) {
      throw domError("InvalidStateError",
        "responseType cannot be set while a request is in flight");
    }
    st.responseType = v;
  });
defAccessor(XhrProto, "timeout",
  function () {
    var st = xhrState.get(this);
    return st ? st.timeoutMs : 0;
  },
  function (value) {
    var st = xhrRecord(this);
    if (st.sendFlag) {
      throw domError("InvalidStateError",
        "timeout cannot be set while a request is in flight");
    }
    var n = Number(value);
    // WebIDL unsigned long: truncate, wrap modulo 2^32
    // (Rust `as u32` saturates instead; values in range
    // agree, which is what scripts use).
    st.timeoutMs = isNaN(n) ? 0
      : Math.min(Math.max(Math.floor(n), 0), 4294967295);
  });
defAccessor(XhrProto, "withCredentials",
  function () {
    var st = xhrState.get(this);
    return st ? st.withCredentials : false;
  },
  function (value) {
    var st = xhrRecord(this);
    if (st.sendFlag) {
      throw domError("InvalidStateError",
        "withCredentials cannot be set while a request is in flight");
    }
    st.withCredentials = !!value;
  });
function isValidToken(s) {
  return s.length > 0 &&
    /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(s);
}
function isValidHeaderValue(s) {
  for (var i = 0; i < s.length; i++) {
    var c = s.charCodeAt(i);
    if (!(c === 9 || (c >= 0x20 && c <= 0x7e) || c >= 0x80)) {
      return false;
    }
  }
  return true;
}
var FORBIDDEN_HEADERS = ["accept-charset", "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method", "connection",
  "content-length", "cookie", "cookie2", "date", "dnt",
  "expect", "host", "keep-alive", "origin", "referer", "te",
  "trailer", "transfer-encoding", "upgrade", "via"];
function isForbiddenHeader(name) {
  var lower = name.toLowerCase();
  return FORBIDDEN_HEADERS.indexOf(lower) >= 0 ||
    lower.indexOf("proxy-") === 0 || lower.indexOf("sec-") === 0;
}
defMethod(XhrProto, "open",
  function (method, url, asyncFlag, user, password) {
    var st = xhrRecord(this);
    if (asyncFlag !== undefined && !asyncFlag) {
      throw domError("InvalidAccessError",
        "synchronous XMLHttpRequest is not supported");
    }
    var m = domString(method).toUpperCase();
    if (!isValidToken(m)) {
      throw domError("SyntaxError",
        "XMLHttpRequest.open: invalid method \"" + m + "\"");
    }
    if (m === "CONNECT" || m === "TRACE" || m === "TRACK") {
      throw domError("SecurityError",
        "XMLHttpRequest.open: forbidden method \"" + m + "\"");
    }
    var urlText = domString(url);
    var resolved = hStr(OP_RESOLVE_URL, 0, urlText) || urlText;
    if (resolved.indexOf("http://") !== 0 &&
        resolved.indexOf("https://") !== 0) {
      throw domError("SyntaxError",
        "XMLHttpRequest.open: invalid URL \"" + urlText + "\"");
    }
    terminateXhrFetch(st);
    st.method = m;
    st.url = resolved;
    st.requestHeaders = [];
    st.status = 0;
    st.statusText = "";
    st.responseHeaders = [];
    st.responseBody = [];
    st.xmlDoc = null;
    st.xmlDocSet = false;
    st.sendFlag = false;
    if (user !== undefined && user !== null) {
      var creds = domString(user) + ":" +
        (password === undefined || password === null
          ? "" : domString(password));
      st.requestHeaders.push(["Authorization",
        "Basic " + b64Encode(utf8Encode(creds))]);
    }
    st.readyState = 1;
    fireXhrEvent(st, "readystatechange");
  });
defMethod(XhrProto, "setRequestHeader", function (name, value) {
  var st = xhrRecord(this);
  var n = domString(name), v = domString(value);
  if (!isValidToken(n) || !isValidHeaderValue(v)) {
    throw domError("SyntaxError",
      "setRequestHeader: invalid header name or value");
  }
  if (isForbiddenHeader(n)) return;
  if (st.readyState !== 1) {
    throw domError("InvalidStateError",
      "setRequestHeader: request is not open");
  }
  var found = null;
  st.requestHeaders.forEach(function (pair) {
    if (pair[0].toLowerCase() === n.toLowerCase()) found = pair;
  });
  if (found) found[1] += ", " + v;
  else st.requestHeaders.push([n, v]);
});
defMethod(XhrProto, "send", function (body) {
  var st = xhrRecord(this);
  if (st.readyState !== 1) {
    throw domError("InvalidStateError",
      "send: request is not open");
  }
  if (st.sendFlag) {
    throw domError("InvalidStateError",
      "send: request already sent");
  }
  var bodyBytes = null, contentType = null;
  if (body !== undefined && body !== null &&
      st.method !== "GET" && st.method !== "HEAD") {
    if (typeof body === "object" &&
        !isFormDataBody(body) && !formEntriesOf(body) &&
        !blobBodyOf(body)) {
      throw new TypeError(
        "send: body must be a string, FormData, " +
        "URLSearchParams, Blob, or BufferSource");
    }
    var extracted = extractBody(body);
    bodyBytes = extracted.bytes;
    contentType = extracted.contentType;
  }
  var headersList = st.requestHeaders.map(function (p) {
    return [p[0], p[1]];
  });
  if (bodyBytes !== null && contentType &&
      !headersList.some(function (p) {
        return p[0].toLowerCase() === "content-type";
      })) {
    headersList.push(["Content-Type", contentType]);
  }
  var id = startHostFetch({
    url: st.url, method: st.method, headers: headersList,
    bodyB64: bodyBytes === null ? null : b64Encode(bodyBytes),
    mode: "cors",
    credentials: st.withCredentials ? "include" : "same-origin"
  });
  if (!(id > 0)) {
    failXhr(st);
    return;
  }
  st.sendFlag = true;
  st.fetchId = id;
  st.responseUrl = st.url;
  fetchEntries.set(id, { kind: "xhr", xhr: st,
    startedAt: perfNowSafe() });
  if (st.timeoutMs > 0) {
    st.timeoutTimer = setTimeoutFn(function () {
      st.timeoutTimer = null;
      if (!st.sendFlag) return;
      terminateXhrFetch(st);
      st.readyState = 4;
      fireXhrEvent(st, "readystatechange");
      fireXhrEvent(st, "timeout");
      fireXhrEvent(st, "loadend");
    }, st.timeoutMs);
  }
  fireXhrEvent(st, "loadstart", 0, 0);
  if (bodyBytes !== null && bodyBytes.length > 0 &&
      st.uploadObj) {
    var uploadLen = bodyBytes.length;
    ["loadstart", "progress", "load", "loadend"]
      .forEach(function (type) {
        var loaded = type === "loadstart" ? 0 : uploadLen;
        var event = new EventCtor(type);
        event.loaded = loaded;
        event.total = uploadLen;
        event.lengthComputable = true;
        dispatchCore(st.uploadObj, event, type, null);
      });
  }
});
defMethod(XhrProto, "abort", function () {
  var st = xhrRecord(this);
  if (!st.sendFlag) return;
  terminateXhrFetch(st);
  st.readyState = 0;
  fireXhrEvent(st, "readystatechange");
  fireXhrEvent(st, "abort");
  fireXhrEvent(st, "loadend");
});
defMethod(XhrProto, "overrideMimeType", function (mime) {
  var st = xhrRecord(this);
  if (st.readyState === 3 || st.readyState === 4) {
    throw domError("InvalidStateError",
      "overrideMimeType: response already received");
  }
  st.mimeOverride = domString(mime);
});
defMethod(XhrProto, "getResponseHeader", function (name) {
  var st = xhrRecord(this);
  if (st.readyState < 2) return null;
  var n = domString(name);
  if (n.toLowerCase() === "set-cookie" ||
      n.toLowerCase() === "set-cookie2") {
    return null;
  }
  var found = null;
  st.responseHeaders.forEach(function (pair) {
    if (found === null &&
        pair[0].toLowerCase() === n.toLowerCase()) {
      found = pair[1];
    }
  });
  return found;
});
defMethod(XhrProto, "getAllResponseHeaders", function () {
  var st = xhrRecord(this);
  if (st.readyState < 2) return "";
  var out = "";
  var seen = [];
  st.responseHeaders.forEach(function (pair) {
    var lower = pair[0].toLowerCase();
    if (lower === "set-cookie" || lower === "set-cookie2") {
      return;
    }
    if (seen.indexOf(lower) >= 0) return;
    seen.push(lower);
    var values = [];
    st.responseHeaders.forEach(function (p2) {
      if (p2[0].toLowerCase() === lower) values.push(p2[1]);
    });
    out += lower + ": " + values.join(", ") + "\r\n";
  });
  return out;
});
var XhrCtor = function XMLHttpRequest() {
  if (!(this instanceof XhrCtor)) {
    throw new TypeError("XMLHttpRequest constructor requires new");
  }
  var obj = this;
  standaloneTargets.add(obj);
  var st = {
    obj: obj, readyState: 0, method: "", url: "",
    requestHeaders: [], status: 0, statusText: "",
    responseHeaders: [], responseBody: [], responseType: "",
    timeoutMs: 0, withCredentials: false, sendFlag: false,
    responseUrl: "", timeoutTimer: null, fetchId: null,
    mimeOverride: null, uploadObj: null,
    xmlDoc: null, xmlDocSet: false
  };
  xhrState.set(obj, st);
  ["readystatechange", "loadstart", "progress", "load",
   "loadend", "error", "abort", "timeout"].forEach(function (type) {
    defineHandlerProperty(obj, type, obj);
  });
  return obj;
};
XhrCtor.prototype = XhrProto;
Object.defineProperty(XhrProto, "constructor",
  { value: XhrCtor, writable: true, configurable: true });
XhrCtor.UNSENT = 0;
XhrCtor.OPENED = 1;
XhrCtor.HEADERS_RECEIVED = 2;
XhrCtor.LOADING = 3;
XhrCtor.DONE = 4;
[["UNSENT", 0], ["OPENED", 1], ["HEADERS_RECEIVED", 2],
 ["LOADING", 3], ["DONE", 4]].forEach(function (pair) {
  Object.defineProperty(XhrProto, pair[0],
    { value: pair[1], enumerable: true });
});
var XhrUploadProto = Object.create(EventTargetProto);
Object.defineProperty(XhrUploadProto, Symbol.toStringTag,
  { value: "XMLHttpRequestUpload", configurable: true });
var XhrUploadCtor = function XMLHttpRequestUpload() {
  throw new TypeError("Illegal constructor");
};
XhrUploadCtor.prototype = XhrUploadProto;
Object.defineProperty(XhrUploadProto, "constructor",
  { value: XhrUploadCtor, writable: true,
    configurable: true });
globalThis.XMLHttpRequestUpload = XhrUploadCtor;

// --- Storage (bindings/storage.rs + spec surface) ---
// QuickJS installs plain objects with own methods and no
// Storage constructor / named access. The prototype +
// named-property Proxy here are spec surface (task stage
// F); method semantics, quota/SecurityError shapes and
// length-reads-0-when-unavailable mirror QuickJS exactly.
// Same-realm writes fire no storage event (QuickJS parity);
// cross-tab events arrive via __plutoFireStorageEvent.
var StorageProto = {};
Object.defineProperty(StorageProto, Symbol.toStringTag,
  { value: "Storage", configurable: true });
var storageKind = new WeakMap(); // proxy/target -> "local"|"session"
function storageCall(kind, request) {
  var text = hStr(OP_STORAGE, 0, kind, JSON.stringify(request));
  var answer = text ? JSON.parse(text) : { value: null };
  if (answer.error) {
    throw domError(answer.error, answer.message);
  }
  return answer.value;
}
// Value mirror for the Proxy descriptor trap: Object.keys
// on the storage Proxy mis-enumerates ("action", the first
// key of the trap's request object) when the descriptor trap
// re-enters the host mid-enumeration -- a tok-js engine bug
// (Reflect.ownKeys is correct). Writes through this prelude
// update the mirror, so the descriptor trap answers without
// a host call for prelude-written keys; host-truth reads
// (getItem/length/key/ownKeys) still cross every time.
var storageMirror = { local: Object.create(null),
                      session: Object.create(null) };
function storageSet(kind, name, value) {
  storageCall(kind, { action: "set", name: name, value: value });
  // Cap the mirror: huge values store a presence marker
  // (descriptor falls back to a host read for those).
  storageMirror[kind][name] = value.length <= 4096 ? value : true;
}
function storageRemove(kind, name) {
  storageCall(kind, { action: "remove", name: name });
  delete storageMirror[kind][name];
}
function storageKindOf(self) {
  var kind = (self && typeof self === "object")
    ? storageKind.get(self) : undefined;
  if (!kind) {
    throw new TypeError("called on a non-Storage object");
  }
  return kind;
}
defGetter(StorageProto, "length", function () {
  var kind = storageKind.get(this);
  if (!kind) return 0;
  var length = 0;
  try {
    length = storageCall(kind, { action: "length" });
  } catch (e) {
    // Opaque origin: length reads 0, other ops throw
    // SecurityError (QuickJS house shape).
    if (!e || e.name !== "SecurityError") throw e;
  }
  return length;
});
defMethod(StorageProto, "getItem", function (name) {
  return storageCall(storageKindOf(this),
    { action: "get", name: domString(name) });
});
defMethod(StorageProto, "setItem", function (name, value) {
  storageSet(storageKindOf(this), domString(name),
             domString(value));
});
defMethod(StorageProto, "removeItem", function (name) {
  storageRemove(storageKindOf(this), domString(name));
});
defMethod(StorageProto, "clear", function () {
  var kind = storageKindOf(this);
  storageCall(kind, { action: "clear" });
  storageMirror[kind] = Object.create(null);
});
defMethod(StorageProto, "key", function (index) {
  var n = Number(index);
  var i = (isNaN(n) || n < 0) ? 0 : Math.floor(n);
  return storageCall(storageKindOf(this),
    { action: "key", index: i });
});
var StorageCtor = function Storage() {
  throw new TypeError("Illegal constructor");
};
StorageCtor.prototype = StorageProto;
Object.defineProperty(StorageProto, "constructor",
  { value: StorageCtor, writable: true, configurable: true });
function makeStorage(kind) {
  var target = Object.create(StorageProto);
  storageKind.set(target, kind);
  // Named access: unknown string props read/write/remove
  // storage entries; prototype members and length win
  // (spec: named properties shadow only expandos).
  var proxy = new Proxy(target, {
    get: function (t, prop) {
      if (typeof prop === "string" && !(prop in t)) {
        var value = storageCall(kind,
          { action: "get", name: prop });
        return value === null ? undefined : value;
      }
      return t[prop];
    },
    set: function (t, prop, value) {
      if (typeof prop === "string" && !(prop in t)) {
        storageSet(kind, prop, domString(value));
        return true;
      }
      t[prop] = value;
      return true;
    },
    deleteProperty: function (t, prop) {
      if (typeof prop === "string" && !(prop in t)) {
        storageRemove(kind, prop);
        return true;
      }
      return delete t[prop];
    },
    has: function (t, prop) {
      if (prop in t) return true;
      if (typeof prop !== "string") return false;
      return storageCall(kind, { action: "get", name: prop }) !==
        null;
    },
    ownKeys: function (t) {
      var keys = storageCall(kind, { action: "keys" });
      return keys.filter(function (k) { return k !== null; });
    },
    getOwnPropertyDescriptor: function (t, prop) {
      var desc = Object.getOwnPropertyDescriptor(t, prop);
      if (desc) return desc;
      if (typeof prop !== "string") return undefined;
      // Prototype members are not named properties; asking
      // the backend for "length" etc. would throw on an
      // opaque origin during Proxy invariant checks.
      if (prop in StorageProto) return undefined;
      // Mirror first (see storageMirror note): no host call
      // during Object.keys enumeration for prelude writes.
      var mirror = storageMirror[kind];
      var value = (prop in mirror && mirror[prop] !== true)
        ? mirror[prop]
        : storageCall(kind, { action: "get", name: prop });
      if (value === null || value === undefined) {
        return undefined;
      }
      return { value: value, writable: true, enumerable: true,
               configurable: true };
    }
  });
  storageKind.set(proxy, kind);
  return proxy;
}
var localStorageObj = makeStorage("local");
var sessionStorageObj = makeStorage("session");
function fireStorageEvent(local, key, oldValue, newValue, url) {
  var Ctor = globalThis.StorageEvent || EventCtor;
  var event = new Ctor("storage", {
    key: key, oldValue: oldValue, newValue: newValue,
    url: url,
    storageArea: local ? globalThis.localStorage
      : globalThis.sessionStorage
  });
  var counter = { n: 0 };
  dispatchCore(globalThis, event, "storage", counter);
  return counter.n;
}

// --- document.cookie (bindings/dom.rs accessor) ---
defAccessor(DocumentProto, "cookie",
  function () {
    handleOf(this);
    return hStr(OP_COOKIE_GET, 0) || "";
  },
  function (value) {
    handleOf(this);
    if (hNum(OP_COOKIE_SET, 0, domString(value)) !== 1) {
      throw new TypeError("no document attached to this tab");
    }
  });

// --- window.cookieStore (Cookie Store API) ---
// microsoft.com threw "cookieStore is not defined"
// (2026-12-24). Backed by the same host ops as
// document.cookie; only name/value are observable there,
// so get/getAll report those (domain/path null, secure
// from the page scheme, sameSite "lax" default).
var CookieStoreProto = {};
Object.defineProperty(CookieStoreProto, Symbol.toStringTag,
  { value: "CookieStore", configurable: true });
var CookieStoreCtor = function CookieStore() {
  throw new TypeError("Illegal constructor");
};
CookieStoreCtor.prototype = CookieStoreProto;
Object.defineProperty(CookieStoreProto, "constructor",
  { value: CookieStoreCtor, writable: true,
    configurable: true });
var cookieStoreObj = Object.create(CookieStoreProto);
function cookieStoreEntries() {
  var text = hStr(OP_COOKIE_GET, 0) || "";
  var out = [];
  text.split(";").forEach(function (part) {
    var trimmed = part.trim();
    if (!trimmed) return;
    var eq = trimmed.indexOf("=");
    var name = eq < 0 ? trimmed : trimmed.slice(0, eq);
    var value = eq < 0 ? "" : trimmed.slice(eq + 1);
    try { value = decodeURIComponent(value); } catch (e) {}
    out.push({
      name: name, value: value, domain: null, path: "/",
      expires: null,
      secure: !!(globalThis.location &&
        globalThis.location.protocol === "https:"),
      sameSite: "lax", partitioned: false
    });
  });
  return out;
}
function cookieStoreName(options) {
  if (typeof options === "string") return options;
  if (options && typeof options === "object") {
    return domString(options.name);
  }
  throw new TypeError("cookieStore: name required");
}
cookieStoreObj.get = function (options) {
  var name = cookieStoreName(options);
  var found = null;
  cookieStoreEntries().forEach(function (entry) {
    if (!found && entry.name === name) found = entry;
  });
  return Promise.resolve(found);
};
cookieStoreObj.getAll = function (options) {
  var entries = cookieStoreEntries();
  if (options !== undefined) {
    var name = cookieStoreName(options);
    entries = entries.filter(function (entry) {
      return entry.name === name;
    });
  }
  return Promise.resolve(entries);
};
cookieStoreObj.set = function (options, value) {
  var name, val, path = "/", expires = null, domain = null;
  var sameSite = null, secure = false;
  if (typeof options === "string") {
    name = options; val = domString(value);
  } else if (options && typeof options === "object") {
    name = domString(options.name);
    val = domString(options.value);
    if (options.path) path = domString(options.path);
    if (options.domain) domain = domString(options.domain);
    if (options.expires) expires = Number(options.expires);
    if (options.sameSite) sameSite = domString(options.sameSite);
    secure = !!options.secure;
  } else {
    return Promise.reject(
      new TypeError("cookieStore.set: options required"));
  }
  var text = name + "=" + encodeURIComponent(val) +
    "; path=" + path;
  if (domain) text += "; domain=" + domain;
  if (expires) {
    text += "; expires=" + new Date(expires).toUTCString();
  }
  if (sameSite) text += "; samesite=" + sameSite;
  if (secure) text += "; secure";
  if (hNum(OP_COOKIE_SET, 0, text) !== 1) {
    return Promise.reject(new TypeError(
      "no document attached to this tab"));
  }
  return Promise.resolve(undefined);
};
cookieStoreObj.delete = function (options) {
  var name = cookieStoreName(options);
  var path = "/";
  var domain = null;
  if (options && typeof options === "object") {
    if (options.path) path = domString(options.path);
    if (options.domain) domain = domString(options.domain);
  }
  var text = name + "=; path=" + path +
    "; expires=Thu, 01 Jan 1970 00:00:00 GMT";
  if (domain) text += "; domain=" + domain;
  hNum(OP_COOKIE_SET, 0, text);
  return Promise.resolve(undefined);
};
cookieStoreObj.onchange = null;

// --- history (bindings/history.rs + api178 scrollRestoration) ---
var HistoryProto = {};
Object.defineProperty(HistoryProto, Symbol.toStringTag,
  { value: "History", configurable: true });
var historyObj = Object.create(HistoryProto);
function historyInfo() {
  var text = hStr(OP_HISTORY_INFO, 0);
  return text ? JSON.parse(text)
    : { length: 1, stateJson: null };
}
Object.defineProperties(historyObj, {
  length: { enumerable: true, configurable: true,
    get: function () { return historyInfo().length; } },
  state: { enumerable: true, configurable: true,
    get: function () {
      var json = historyInfo().stateJson;
      if (json === null || json === undefined) return null;
      try {
        return JSON.parse(json);
      } catch (e) {
        return null;
      }
    } }
});
function historyPushReplace(replace, state, url) {
  // State is JSON, not structured clone (QuickJS subset):
  // undefined/function/Symbol store as null; a throwing
  // toJSON / circular structure propagates the TypeError.
  var stateJson = JSON.stringify(state);
  var answerText = hStr(OP_HISTORY_PUSH, 0, JSON.stringify({
    replace: replace,
    url: url === undefined ? null : domString(url),
    stateJson: stateJson === undefined ? null : stateJson
  }));
  var answer = answerText ? JSON.parse(answerText) : {};
  if (answer.error) {
    if (answer.error === "TypeError") {
      throw new TypeError(answer.message);
    }
    throw domError(answer.error, answer.message);
  }
}
historyObj.pushState = function (state, unused, url) {
  historyPushReplace(false, state, url);
};
historyObj.replaceState = function (state, unused, url) {
  historyPushReplace(true, state, url);
};
historyObj.back = function () {
  hNum(OP_HISTORY_TRAVERSAL, 0, "-1");
};
historyObj.forward = function () {
  hNum(OP_HISTORY_TRAVERSAL, 0, "1");
};
historyObj.go = function (delta) {
  var n = delta === undefined ? 0 : Math.floor(Number(delta));
  if (isNaN(n)) n = 0;
  hNum(OP_HISTORY_TRAVERSAL, 0, String(n));
};
// api178.js history.scrollRestoration.
var scrollRestorationValue = "auto";
Object.defineProperty(historyObj, "scrollRestoration", {
  enumerable: true, configurable: true,
  get: function () { return scrollRestorationValue; },
  set: function (v) {
    if (v !== "auto" && v !== "manual") {
      throw new TypeError("Invalid scrollRestoration: " + v);
    }
    scrollRestorationValue = v;
  }
});
var HistoryCtor = function History() {
  throw new TypeError("Illegal constructor");
};
HistoryCtor.prototype = HistoryProto;
Object.defineProperty(HistoryProto, "constructor",
  { value: HistoryCtor, writable: true, configurable: true });

// --- location completion (api178.js ancestorOrigins) ---
var ancestorOriginsList = [];
ancestorOriginsList.item = function (i) {
  return i in ancestorOriginsList ? ancestorOriginsList[i] : null;
};
ancestorOriginsList.contains = function (s) {
  return ancestorOriginsList.indexOf(s) >= 0;
};
Object.defineProperty(location, "ancestorOrigins", {
  value: ancestorOriginsList, enumerable: true,
  configurable: true
});


// --- stage E/F globals + window surface ---
// Storage/History are spec surface QuickJS lacks (plain
// objects there, no constructor globals); the rest mirror
// fetch.rs/xhr.rs. Singletons: same object every access.
Object.defineProperties(globalThis, {
  Headers: { writable: true, configurable: true,
    value: HeadersCtor },
  Request: { writable: true, configurable: true,
    value: RequestCtor },
  Response: { writable: true, configurable: true,
    value: ResponseCtor },
  AbortController: { writable: true, configurable: true,
    value: AbortControllerCtor },
  AbortSignal: { writable: true, configurable: true,
    value: AbortSignalCtor },
  XMLHttpRequest: { writable: true, configurable: true,
    value: XhrCtor },
  Storage: { writable: true, configurable: true,
    value: StorageCtor },
  History: { writable: true, configurable: true,
    value: HistoryCtor },
  fetch: { writable: true, configurable: true, value: fetchFn },
  localStorage: { enumerable: true, configurable: true,
    value: localStorageObj },
  sessionStorage: { enumerable: true, configurable: true,
    value: sessionStorageObj },
  history: { enumerable: true, configurable: true,
    value: historyObj },
  cookieStore: { enumerable: true, configurable: true,
    value: cookieStoreObj },
  CookieStore: { writable: true, configurable: true,
    value: CookieStoreCtor },
  // Stage E host entry point: one fetch/XHR stream event per
  // realm turn (Networking task). Returns "" or the handler's
  // error message for script-error recording.
  __plutoFetchEvent: { writable: true, configurable: true,
    value: function (event) {
      return handleFetchEvent(event);
    } },
  // Stage F host entry point: cross-tab storage event (shell
  // pump; same-realm writes never fire it).
  __plutoFireStorageEvent: { writable: true,
    configurable: true,
    value: function (local, key, oldValue, newValue, url) {
      return fireStorageEvent(local, key, oldValue, newValue,
                              url);
    } }
});
// Stage L (part 6) helpers: EventSource starts/cancels
// fetches through the same entries map (kind "eventsource"),
// and Blob/TextEncoder share the byte codecs.
S.startHostFetch = startHostFetch;
S.cancelHostFetch = cancelHostFetch;
S.fetchEntries = fetchEntries;
S.utf8Encode = utf8Encode;
S.utf8Decode = utf8Decode;
S.b64Encode = b64Encode;
S.b64Decode = b64Decode;
})();

// === PRELUDE PART 3 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  // Part 5 (stage K) deletes the stash; parts 3/4 keep it.
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter, defAccessor = S.defAccessor;
  var dispatchCore = S.dispatchCore, EventCtor = S.EventCtor;
  var DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto, tagProtos = S.tagProtos;
  var wrap = S.wrap, makeCollection = S.makeCollection;
  var parentHandle = S.parentHandle, handleOf = S.handleOf;
  var requireHost = S.requireHost;
  var mutationMaybe = S.mutationMaybe;
  function attrChanged(h, attr, oldValue, newValue) {
    var hook = globalThis.__plutoCeAttribute;
    if (hook) hook(h, attr, oldValue, newValue);
    mutationMaybe();
  }

  // --- DOM stage G: forms/inputs (op 1071) + stage H:
  // canvas 2d (op 1072) ---
  // Semantics mirror bindings/forms.rs + the api178.js input
  // extras + the canvas binding in bindings/dom.rs,
  // including departures: form APIs live on Element.prototype
  // (a div has .value === null, .validity === null), value
  // setters fire no input/change events, submit() fires no
  // event and does no validation, there is no formdata event,
  // select.type is always "select-one", canvas globalAlpha /
  // createImageData / labels / label.control / form.length
  // and friends are tok-only spec surface QuickJS lacks yet
  // (pinned tok-only, not differential). Live state is the
  // DomHost's form_*/canvas_call, the same state QuickJS
  // drives; validity flags are computed host-side by
  // bindings::forms::validity_of itself.
  var OP_TAG_NAME = 1010, OP_GET_ATTRIBUTE = 1016,
      OP_SET_ATTRIBUTE = 1017, OP_REMOVE_ATTRIBUTE = 1018,
      OP_COLLECTION = 1032, OP_IS_DISABLED = 1037,
      OP_INPUT_TYPE = 1038, OP_FORM_OWNER = 1041,
      OP_RESOLVE_URL = 1070, OP_FORM = 1071, OP_CANVAS = 1072;

  function softHandle(obj) {
    try { return handleOf(obj); } catch (e) { return 0; }
  }
  function tagOf(h) {
    var t = h ? hStr(OP_TAG_NAME, h) : null;
    return t ? t.toLowerCase() : "";
  }
  function attrOf(h, name) { return hStr(OP_GET_ATTRIBUTE, h, name); }
  function formOp(h, kind, arg) {
    var text = hStr(OP_FORM, h, kind, arg || "");
    return text ? JSON.parse(text) : null;
  }
  function parseHandles(s) {
    if (!s) return [];
    return s.split(" ").map(function (x) { return Number(x); });
  }
  function optionHandles(h) {
    return parseHandles(hStr(OP_COLLECTION, h, "form-options", "\n"));
  }
  function optionValueOf(h) {
    var v = attrOf(h, "value");
    if (v !== null) return v;
    var text = hStr(1012, h) || "";
    return text.split(/\s+/).filter(function (p) {
      return p !== "";
    }).join(" ");
  }
  function isControlTag(tag) {
    return tag === "input" || tag === "textarea" || tag === "select";
  }
  // QuickJS f64::from_js shape: only numbers coerce.
  function numArg(v, fallback) {
    return typeof v === "number" ? v : fallback;
  }
  function dispatchPlain(target, type, bubbles, cancelable) {
    var event = new EventCtor(type,
      { bubbles: bubbles, cancelable: cancelable });
    return dispatchCore(target, event, type, null);
  }

  // .value / .defaultValue (forms.rs).
  defAccessor(ElementProto, "value",
    function () {
      var h = softHandle(this);
      if (!h) return null;
      if (tagOf(h) === "option") return optionValueOf(h);
      return formOp(h, "value");
    },
    function (v) {
      var h = handleOf(this);
      var text = domString(v);
      if (tagOf(h) === "option") {
        hNum(OP_SET_ATTRIBUTE, h, "value", text);
        return;
      }
      if (!formOp(h, "isControl")) return;
      if (tagOf(h) === "select") {
        var options = optionHandles(h);
        var found = -1;
        for (var i = 0; i < options.length; i++) {
          if (optionValueOf(options[i]) === text) { found = i; break; }
        }
        formOp(h, "setSelectedIndex", String(found));
        return;
      }
      formOp(h, "setValue", text);
    });
  defAccessor(ElementProto, "defaultValue",
    function () {
      var h = softHandle(this);
      return h ? formOp(h, "defaultValue") : null;
    },
    function (v) {
      var h = handleOf(this);
      var text = domString(v);
      if (formOp(h, "isControl")) {
        hNum(OP_SET_ATTRIBUTE, h, "value", text);
      }
    });
  // .defaultChecked (.checked landed in stage B).
  defAccessor(ElementProto, "defaultChecked",
    function () {
      var h = softHandle(this);
      return h ? attrOf(h, "checked") !== null : false;
    },
    function (v) {
      var h = handleOf(this);
      if (v) hNum(OP_SET_ATTRIBUTE, h, "checked", "");
      else hNum(OP_REMOVE_ATTRIBUTE, h, "checked");
    });
  // .selectedIndex / .selected / .options / .selectedOptions.
  defAccessor(ElementProto, "selectedIndex",
    function () {
      var h = softHandle(this);
      return h ? formOp(h, "selectedIndex") : null;
    },
    function (v) {
      var h = handleOf(this);
      var n = numArg(v, -1);
      formOp(h, "setSelectedIndex",
             String(isNaN(n) ? 0 : Math.trunc(n)));
    });
  function selectAncestor(h) {
    var cur = parentHandle(h);
    while (cur) {
      if (tagOf(cur) === "select") return cur;
      cur = parentHandle(cur);
    }
    return 0;
  }
  defAccessor(ElementProto, "selected",
    function () {
      var h = softHandle(this);
      if (!h || tagOf(h) !== "option") return null;
      var sel = selectAncestor(h);
      if (!sel) return false;
      var options = optionHandles(sel);
      return options.indexOf(h) === formOp(sel, "selectedIndex");
    },
    function (v) {
      var h = handleOf(this);
      if (tagOf(h) !== "option") return;
      var sel = selectAncestor(h);
      if (!sel) return;
      var pos = optionHandles(sel).indexOf(h);
      if (v) {
        if (pos >= 0) formOp(sel, "setSelectedIndex", String(pos));
      } else if (formOp(sel, "selectedIndex") === pos) {
        formOp(sel, "setSelectedIndex", "-1");
      }
    });
  defGetter(ElementProto, "options", function () {
    var h = softHandle(this);
    if (!h) return [];
    return makeCollection("form-options", h, "", "");
  });
  defGetter(ElementProto, "selectedOptions", function () {
    var h = softHandle(this);
    if (!h) return [];
    var idx = formOp(h, "selectedIndex");
    if (idx === null || idx < 0) return [];
    var options = optionHandles(h);
    return idx < options.length ? [wrap(options[idx])] : [];
  });
  // .form / .elements / .action.
  defGetter(ElementProto, "form", function () {
    var h = softHandle(this);
    return h ? wrap(hNum(OP_FORM_OWNER, h)) : null;
  });
  defGetter(ElementProto, "elements", function () {
    var h = softHandle(this);
    if (!h || tagOf(h) !== "form") return [];
    return makeCollection("form-controls", h, "", "");
  });
  function formActionGet() {
    var h = softHandle(this);
    if (!h || tagOf(h) !== "form") return "";
    return hStr(OP_RESOLVE_URL, 0, attrOf(h, "action") || "") || "";
  }
  // Getter-only everywhere: api178.js urlReflect tries to
  // add a form-prototype setter but its defGet guard
  // (!(name in obj)) sees the inherited Element accessor
  // and installs nothing — form.action = x is a no-op in
  // QuickJS, mirrored here.
  defGetter(ElementProto, "action", formActionGet);
  // .name / .type / .disabled / .placeholder / .maxLength.
  defAccessor(ElementProto, "name",
    function () {
      var h = softHandle(this);
      return h ? (attrOf(h, "name") || "") : "";
    },
    function (v) {
      var h = softHandle(this);
      if (!h) return;
      hNum(OP_SET_ATTRIBUTE, h, "name", domString(v));
    });
  defAccessor(ElementProto, "type",
    function () {
      var h = softHandle(this);
      if (!h) return null;
      var tag = tagOf(h);
      if (tag === "input") return hStr(OP_INPUT_TYPE, h) || "text";
      if (tag === "button") {
        var t = (attrOf(h, "type") || "").toLowerCase();
        return (t === "submit" || t === "reset" || t === "button")
          ? t : "submit";
      }
      if (tag === "select") return "select-one";
      if (tag === "textarea") return "textarea";
      // script/link/style type reflects the content
      // attribute. Without this, `s.type = "module"` was a
      // no-op, dynamic module scripts prepared as classic,
      // and X died on `import.meta` (painting-pages corpus,
      // 2026-12-19).
      if (tag === "script" || tag === "link" || tag === "style")
        return attrOf(h, "type") || "";
      return null;
    },
    function (v) {
      var h = handleOf(this);
      var tag = tagOf(h);
      if (tag === "input" || tag === "button" ||
          tag === "script" || tag === "link" || tag === "style") {
        hNum(OP_SET_ATTRIBUTE, h, "type", domString(v));
      }
    });
  defAccessor(ElementProto, "disabled",
    function () {
      var h = softHandle(this);
      return h ? hNum(OP_IS_DISABLED, h) === 1 : false;
    },
    function (v) {
      var h = handleOf(this);
      if (v) hNum(OP_SET_ATTRIBUTE, h, "disabled", "");
      else hNum(OP_REMOVE_ATTRIBUTE, h, "disabled");
    });
  defGetter(ElementProto, "placeholder", function () {
    var h = softHandle(this);
    return h ? (attrOf(h, "placeholder") || "") : "";
  });
  defGetter(ElementProto, "maxLength", function () {
    var h = softHandle(this);
    if (!h || !isControlTag(tagOf(h))) return -1;
    var raw = attrOf(h, "maxlength");
    var n = raw === null ? NaN : Number(raw);
    return isNaN(n) ? 524288 : n;
  });
  // selectionStart / selectionEnd / setSelectionRange / select().
  ["selectionStart", "selectionEnd"].forEach(function (prop, which) {
    defAccessor(ElementProto, prop,
      function () {
        var h = softHandle(this);
        if (!h) return null;
        var sel = formOp(h, "selection");
        return sel ? sel[which] : null;
      },
      function (v) {
        var h = handleOf(this);
        var n = Math.max(0, Math.trunc(numArg(v, 0)) || 0);
        var sel = formOp(h, "selection") || [0, 0];
        if (which === 0) {
          formOp(h, "setSelection", n + "," + Math.max(sel[1], n));
        } else {
          formOp(h, "setSelection", Math.min(sel[0], n) + "," + n);
        }
      });
  });
  defMethod(ElementProto, "setSelectionRange", function (start, end) {
    var h = handleOf(this);
    var s = Math.max(0, Math.trunc(numArg(start, 0)) || 0);
    var e = end === undefined
      ? s : Math.max(0, Math.trunc(numArg(end, 0)) || 0);
    formOp(h, "setSelection", s + "," + e);
  });
  defMethod(ElementProto, "select", function () {
    var h = handleOf(this);
    var value = formOp(h, "value") || "";
    formOp(h, "setSelection", "0," + value.length);
  });
  // setRangeText: tok-only spec surface (QuickJS lacks it).
  defMethod(ElementProto, "setRangeText",
    function (replacement, start, end, mode) {
      var h = handleOf(this);
      var value = formOp(h, "value");
      if (value === null) return;
      var sel = formOp(h, "selection") || [value.length, value.length];
      var s = start === undefined ? sel[0]
        : Math.min(value.length,
                   Math.max(0, Math.trunc(numArg(start, 0)) || 0));
      var e = end === undefined ? sel[1]
        : Math.min(value.length,
                   Math.max(s, Math.trunc(numArg(end, 0)) || 0));
      var text = domString(replacement);
      formOp(h, "setValue",
             value.slice(0, s) + text + value.slice(e));
      var caret = s + text.length;
      if (mode === "select") {
        formOp(h, "setSelection", s + "," + caret);
      } else if (mode === "start") {
        formOp(h, "setSelection", s + "," + s);
      } else if (mode === "preserve") {
        formOp(h, "setSelection", sel[0] + "," + sel[1]);
      } else {
        formOp(h, "setSelection", caret + "," + caret);
      }
    });
  // Constraint validation (forms.rs Rec 8).
  defGetter(ElementProto, "validity", function () {
    var h = softHandle(this);
    if (!h) return null;
    var v = formOp(h, "validity");
    if (!v) return null;
    if (!v.willValidate && tagOf(h) !== "form" &&
        !isControlTag(tagOf(h))) {
      return null;
    }
    return {
      valueMissing: v.valueMissing,
      typeMismatch: v.typeMismatch,
      patternMismatch: v.patternMismatch,
      tooLong: v.tooLong, tooShort: v.tooShort,
      rangeUnderflow: v.rangeUnderflow,
      rangeOverflow: v.rangeOverflow,
      stepMismatch: v.stepMismatch, badInput: v.badInput,
      customError: v.customError, valid: v.valid
    };
  });
  defGetter(ElementProto, "validationMessage", function () {
    var h = softHandle(this);
    if (!h) return "";
    var v = formOp(h, "validity");
    return v ? v.message : "";
  });
  defGetter(ElementProto, "willValidate", function () {
    var h = softHandle(this);
    if (!h) return false;
    var v = formOp(h, "validity");
    return v ? !!v.willValidate : false;
  });
  defMethod(ElementProto, "setCustomValidity", function (message) {
    formOp(handleOf(this), "setCustomValidity", domString(message));
  });
  defMethod(ElementProto, "checkValidity", function () {
    var h = handleOf(this);
    if (tagOf(h) === "form") return formOp(h, "firstInvalid") === 0;
    var v = formOp(h, "validity");
    return v ? !!v.valid : true;
  });
  defMethod(ElementProto, "reportValidity", function () {
    var h = handleOf(this);
    if (tagOf(h) === "form") {
      var bad = formOp(h, "firstInvalid");
      if (bad) {
        dispatchPlain(wrap(bad), "invalid", false, true);
        return false;
      }
      return true;
    }
    var v = formOp(h, "validity");
    var valid = v ? !!v.valid : true;
    if (!valid) dispatchPlain(this, "invalid", false, true);
    return valid;
  });
  // Form methods (forms.rs Rec 7). No formdata event exists
  // in QuickJS; none here.
  defMethod(ElementProto, "submit", function () {
    var h = handleOf(this);
    if (tagOf(h) !== "form") {
      throw new TypeError("submit() called on a non-form element");
    }
    formOp(h, "requestSubmit", "");
  });
  defMethod(ElementProto, "reset", function () {
    var h = handleOf(this);
    if (tagOf(h) !== "form") {
      throw new TypeError("reset() called on a non-form element");
    }
    if (dispatchPlain(this, "reset", true, true)) {
      formOp(h, "reset");
    }
  });
  defMethod(ElementProto, "requestSubmit", function (submitter) {
    var h = handleOf(this);
    if (tagOf(h) !== "form") {
      throw new TypeError(
        "requestSubmit() called on a non-form element");
    }
    var submitterHandle = 0;
    if (submitter !== undefined && submitter !== null) {
      if (typeof submitter !== "object") {
        throw new TypeError(
          "requestSubmit: submitter must be an element");
      }
      var sh = softHandle(submitter);
      if (sh && hNum(OP_FORM_OWNER, sh) === h) submitterHandle = sh;
    }
    var bad = formOp(h, "firstInvalid");
    if (bad) {
      dispatchPlain(wrap(bad), "invalid", false, true);
      return;
    }
    if (dispatchPlain(this, "submit", true, true)) {
      formOp(h, "requestSubmit",
             submitterHandle ? String(submitterHandle) : "");
    }
  });
  // document.forms: snapshot Array (QuickJS shape).
  defGetter(DocumentProto, "forms", function () {
    handleOf(this);
    var handles = formOp(0, "documentForms") || [];
    return handles.map(function (h) { return wrap(h); });
  });

  // api178.js HTMLInputElement extras, mirrored exactly
  // (including the reflection setter writing String(v) for
  // boolean props, so input.readOnly = false still leaves
  // the attribute present and reads back true).
  var InputProto = tagProtos.HTMLInputElement;
  defAccessor(InputProto, "valueAsNumber",
    function () {
      var v = parseFloat(this.value);
      return isNaN(v) ? NaN : v;
    },
    function (v) { this.value = isNaN(v) ? "" : String(v); });
  defAccessor(InputProto, "valueAsDate",
    function () {
      if (!this.value) return null;
      var d = new Date(this.value);
      return isNaN(d) ? null : d;
    },
    function (v) {
      this.value = v ? v.toISOString().slice(0, 10) : "";
    });
  function stepBy(el, n) {
    var stepAttr = parseFloat(el.getAttribute("step")) || 1;
    var min = parseFloat(el.getAttribute("min"));
    var max = parseFloat(el.getAttribute("max"));
    var v = parseFloat(el.value);
    if (isNaN(v)) v = isNaN(min) ? 0 : min;
    v += stepAttr * n;
    if (!isNaN(min)) v = Math.max(min, v);
    if (!isNaN(max)) v = Math.min(max, v);
    el.value = String(v);
    el.dispatchEvent(new EventCtor("input", { bubbles: true }));
    el.dispatchEvent(new EventCtor("change", { bubbles: true }));
  }
  defMethod(InputProto, "stepUp", function (n) {
    stepBy(this, n === undefined ? 1 : n);
  });
  defMethod(InputProto, "stepDown", function (n) {
    stepBy(this, -(n === undefined ? 1 : n));
  });
  defGetter(InputProto, "files", function () {
    var list = this.__plutoFiles || [];
    list.item = function (i) {
      return list[i] === undefined ? null : list[i];
    };
    return list;
  });
  // type/maxLength/placeholder are NOT in this list: the
  // api178 defGet guard (!(name in obj)) sees them inherited
  // from Element.prototype (forms.rs) and installs nothing,
  // so input.type reads "text" (not ""), input.maxLength
  // 524288 when absent, and input.placeholder has no setter.
  ["accept", "alt", "autocomplete", "capture", "dirname",
   "formAction", "formEnctype", "formMethod", "formNoValidate",
   "formTarget", "height", "list", "max", "min",
   "minLength", "multiple", "pattern",
   "readOnly", "required", "size", "src", "step",
   "width"].forEach(function (prop) {
    var attr = prop.toLowerCase();
    defAccessor(InputProto, prop,
      function () {
        var h = softHandle(this);
        var v = h ? attrOf(h, attr) : null;
        if (["multiple", "readOnly", "required",
             "formNoValidate"].indexOf(prop) >= 0) {
          return v !== null;
        }
        if (["maxLength", "minLength", "size", "height",
             "width"].indexOf(prop) >= 0) {
          return v === null ? -1 : parseInt(v, 10) || 0;
        }
        return v === null ? "" : v;
      },
      function (v) {
        var h = softHandle(this);
        if (!h) return;
        var old = attrOf(h, attr);
        hNum(OP_SET_ATTRIBUTE, h, attr, String(v));
        attrChanged(h, attr, old, String(v));
      });
  });

  // Tok-only spec surface QuickJS lacks yet: labels /
  // htmlFor / control, form length/method/enctype/
  // noValidate/target, select length/multiple/add/remove,
  // option text/label/index/defaultSelected, textarea
  // readOnly/required/rows/cols/textLength, button
  // formAction/formMethod/formNoValidate/formTarget.
  function reflectString(proto, prop, attr) {
    defAccessor(proto, prop,
      function () {
        var h = softHandle(this);
        return h ? (attrOf(h, attr) || "") : "";
      },
      function (v) {
        var h = softHandle(this);
        if (!h) return;
        var old = attrOf(h, attr);
        var text = domString(v);
        hNum(OP_SET_ATTRIBUTE, h, attr, text);
        attrChanged(h, attr, old, text);
      });
  }
  function reflectBool(proto, prop, attr) {
    defAccessor(proto, prop,
      function () {
        var h = softHandle(this);
        return h ? attrOf(h, attr) !== null : false;
      },
      function (v) {
        var h = softHandle(this);
        if (!h) return;
        var old = attrOf(h, attr);
        if (v) hNum(OP_SET_ATTRIBUTE, h, attr, "");
        else hNum(OP_REMOVE_ATTRIBUTE, h, attr);
        attrChanged(h, attr, old, v ? "" : null);
      });
  }
  function reflectInt(proto, prop, attr, fallback) {
    defAccessor(proto, prop,
      function () {
        var h = softHandle(this);
        var v = h ? attrOf(h, attr) : null;
        var n = v === null ? NaN : parseInt(v, 10);
        return isNaN(n) ? fallback : n;
      },
      function (v) {
        var h = softHandle(this);
        if (h) hNum(OP_SET_ATTRIBUTE, h, attr, String(v));
      });
  }
  [InputProto, tagProtos.HTMLSelectElement,
   tagProtos.HTMLTextAreaElement,
   tagProtos.HTMLButtonElement].forEach(function (proto) {
    defGetter(proto, "labels", function () {
      var h = softHandle(this);
      if (!h) return [];
      return (formOp(h, "labels") || []).map(function (x) {
        return wrap(x);
      });
    });
  });
  reflectString(tagProtos.HTMLLabelElement, "htmlFor", "for");
  defGetter(tagProtos.HTMLLabelElement, "control", function () {
    var h = softHandle(this);
    return h ? wrap(formOp(h, "labelControl") || 0) : null;
  });
  defGetter(tagProtos.HTMLFormElement, "length", function () {
    var h = softHandle(this);
    return h ? makeCollection("form-controls", h, "", "").length : 0;
  });
  reflectString(tagProtos.HTMLFormElement, "method", "method");
  reflectString(tagProtos.HTMLFormElement, "enctype", "enctype");
  reflectString(tagProtos.HTMLFormElement, "target", "target");
  reflectBool(tagProtos.HTMLFormElement, "noValidate", "novalidate");
  defGetter(tagProtos.HTMLSelectElement, "length", function () {
    var h = softHandle(this);
    return h ? optionHandles(h).length : 0;
  });
  reflectBool(tagProtos.HTMLSelectElement, "multiple", "multiple");
  reflectBool(tagProtos.HTMLSelectElement, "required", "required");
  defMethod(tagProtos.HTMLSelectElement, "item", function (i) {
    var h = softHandle(this);
    if (!h) return null;
    var options = optionHandles(h);
    var idx = Math.trunc(numArg(i, 0)) || 0;
    return idx >= 0 && idx < options.length
      ? wrap(options[idx]) : null;
  });
  defMethod(tagProtos.HTMLSelectElement, "namedItem",
    function (name) {
      var h = softHandle(this);
      if (!h) return null;
      var options = optionHandles(h);
      for (var i = 0; i < options.length; i++) {
        if (attrOf(options[i], "id") === String(name) ||
            attrOf(options[i], "name") === String(name)) {
          return wrap(options[i]);
        }
      }
      return null;
    });
  defMethod(tagProtos.HTMLSelectElement, "add",
    function (element, before) {
      var h = handleOf(this);
      var eh = handleOf(element);
      var bh = (before === undefined || before === null)
        ? 0 : softHandle(before);
      hNum(1026, h, String(eh), String(bh));
    });
  defMethod(tagProtos.HTMLSelectElement, "remove", function (i) {
    var h = handleOf(this);
    var options = optionHandles(h);
    var idx = Math.trunc(numArg(i, 0)) || 0;
    if (idx >= 0 && idx < options.length) {
      hNum(1027, h, String(options[idx]));
    }
  });
  defAccessor(tagProtos.HTMLOptionElement, "text",
    function () {
      var h = softHandle(this);
      if (!h) return "";
      var text = hStr(1012, h) || "";
      return text.split(/\s+/).filter(function (p) {
        return p !== "";
      }).join(" ");
    },
    function (v) {
      var h = handleOf(this);
      hNum(1013, h, domString(v));
    });
  reflectString(tagProtos.HTMLOptionElement, "label", "label");
  defGetter(tagProtos.HTMLOptionElement, "index", function () {
    var h = softHandle(this);
    if (!h) return -1;
    var sel = selectAncestor(h);
    return sel ? optionHandles(sel).indexOf(h) : -1;
  });
  reflectBool(tagProtos.HTMLOptionElement, "defaultSelected",
              "selected");
  reflectBool(tagProtos.HTMLTextAreaElement, "readOnly", "readonly");
  reflectBool(tagProtos.HTMLTextAreaElement, "required", "required");
  reflectInt(tagProtos.HTMLTextAreaElement, "rows", "rows", 2);
  reflectInt(tagProtos.HTMLTextAreaElement, "cols", "cols", 20);
  reflectInt(tagProtos.HTMLTextAreaElement, "minLength",
             "minlength", -1);
  defGetter(tagProtos.HTMLTextAreaElement, "textLength",
    function () {
      var h = softHandle(this);
      var value = h ? formOp(h, "value") : null;
      return value ? value.length : 0;
    });
  ["formAction", "formEnctype", "formMethod",
   "formTarget"].forEach(function (prop) {
    reflectString(tagProtos.HTMLButtonElement, prop,
                  prop.toLowerCase());
  });
  reflectBool(tagProtos.HTMLButtonElement, "formNoValidate",
              "formnovalidate");

  // --- FormData (bindings/forms.rs install_form_data) ---
  // __entries is the entry list, exactly the QuickJS shape
  // (XHR send reads it there; part 2 reads it here).
  var FormDataProto = {};
  Object.defineProperty(FormDataProto, Symbol.toStringTag,
    { value: "FormData", configurable: true });
  var FormDataCtor = function FormData(form) {
    if (!(this instanceof FormDataCtor)) {
      throw new TypeError("FormData constructor requires new");
    }
    var entries = [];
    if (form !== undefined && form !== null) {
      var h = (form && typeof form === "object")
        ? softHandle(form) : 0;
      if (!h || tagOf(h) !== "form") {
        throw new TypeError(
          "FormData: argument must be a form element");
      }
      entries = formOp(h, "entries", "") || [];
    }
    this.__entries = entries;
    return this;
  };
  FormDataCtor.prototype = FormDataProto;
  Object.defineProperty(FormDataProto, "constructor",
    { value: FormDataCtor, writable: true, configurable: true });
  function entriesOf(self, ctorName) {
    if (!self || typeof self !== "object" ||
        !Array.isArray(self.__entries)) {
      throw new TypeError(
        "called on a non-" + ctorName + " object");
    }
    return self.__entries;
  }
  function formDataValue(value, filename) {
    // Blob/File values stay File entries (XHR spec): a Blob
    // becomes a File named "blob" (or the filename arg); a
    // File keeps its name unless filename overrides it.
    if (value && typeof value === "object" &&
        typeof globalThis.Blob === "function" &&
        value instanceof globalThis.Blob) {
      var isFile = typeof globalThis.File === "function" &&
        value instanceof globalThis.File;
      if (isFile && filename === undefined) return value;
      var makeFile = globalThis.__plutoMakeFile;
      var hook = globalThis.__plutoBodyBytes;
      var rec = typeof hook === "function" ? hook(value) : null;
      if (rec && typeof makeFile === "function") {
        return makeFile(rec.bytes,
          filename !== undefined ? domString(filename)
            : (isFile ? value.name : "blob"),
          rec.type, isFile ? value.lastModified : undefined);
      }
      return value;
    }
    return domString(value);
  }
  defMethod(FormDataProto, "append",
    function (name, value, filename) {
      entriesOf(this, "FormData").push(
        [domString(name), formDataValue(value, filename)]);
    });
  defMethod(FormDataProto, "delete", function (name) {
    var entries = entriesOf(this, "FormData");
    var want = domString(name);
    this.__entries = entries.filter(function (p) {
      return p[0] !== want;
    });
  });
  defMethod(FormDataProto, "get", function (name) {
    var entries = entriesOf(this, "FormData");
    var want = domString(name);
    for (var i = 0; i < entries.length; i++) {
      if (entries[i][0] === want) return entries[i][1];
    }
    return null;
  });
  defMethod(FormDataProto, "getAll", function (name) {
    var entries = entriesOf(this, "FormData");
    var want = domString(name);
    var out = [];
    entries.forEach(function (p) {
      if (p[0] === want) out.push(p[1]);
    });
    return out;
  });
  defMethod(FormDataProto, "has", function (name) {
    return this.get(name) !== null;
  });
  defMethod(FormDataProto, "set",
    function (name, value, filename) {
      var entries = entriesOf(this, "FormData");
      var want = domString(name);
      var text = formDataValue(value, filename);
    var seen = false;
    this.__entries = entries.filter(function (p) {
      if (p[0] !== want) return true;
      if (!seen) { p[1] = text; seen = true; return true; }
      return false;
    });
    if (!seen) this.__entries.push([want, text]);
  });
  defMethod(FormDataProto, "entries", function () {
    return entriesOf(this, "FormData").slice();
  });
  defMethod(FormDataProto, "keys", function () {
    return entriesOf(this, "FormData").map(function (p) {
      return p[0];
    });
  });
  defMethod(FormDataProto, "values", function () {
    return entriesOf(this, "FormData").map(function (p) {
      return p[1];
    });
  });
  // forEach: tok-only spec surface (QuickJS FormData lacks it).
  defMethod(FormDataProto, "forEach", function (callback, thisArg) {
    var entries = entriesOf(this, "FormData");
    if (typeof callback !== "function") {
      throw new TypeError("forEach: argument is not a function");
    }
    var self = this;
    entries.slice().forEach(function (p) {
      callback.call(thisArg === undefined ? self : thisArg,
                    p[1], p[0], self);
    });
  });
  Object.defineProperty(FormDataProto, Symbol.iterator, {
    writable: true, configurable: true,
    value: function () {
      var entries = this.entries();
      var i = 0;
      return { next: function () {
        return i < entries.length
          ? { value: entries[i++], done: false }
          : { value: undefined, done: true };
      } };
    }
  });

  // --- URLSearchParams (bindings/dom.rs install_url) ---
  // Same __entries shape as FormData (part 2 body encoding
  // reads it); set() removes every pair then appends at the
  // end, the QuickJS departure from spec position-keeping.
  // size/sort are tok-only (QuickJS lacks them). URL itself
  // is a later family; a URLSearchParams init copies pairs.
  function formUrlEncodeComponent(text) {
    var out = "";
    var hex = "0123456789ABCDEF";
    for (var i = 0; i < text.length; i++) {
      var code = text.charCodeAt(i);
      var bytes = [];
      if (code < 0x80) bytes = [code];
      else if (code < 0x800) {
        bytes = [0xc0 | (code >> 6), 0x80 | (code & 0x3f)];
      } else if (code >= 0xd800 && code <= 0xdbff &&
                 i + 1 < text.length) {
        var lo = text.charCodeAt(i + 1);
        if (lo >= 0xdc00 && lo <= 0xdfff) {
          var cp = 0x10000 + ((code - 0xd800) << 10) +
            (lo - 0xdc00);
          bytes = [0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f),
                   0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f)];
          i++;
        } else bytes = [0xef, 0xbf, 0xbd];
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        bytes = [0xef, 0xbf, 0xbd];
      } else {
        bytes = [0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f),
                 0x80 | (code & 0x3f)];
      }
      bytes.forEach(function (b) {
        var keep = (b >= 0x30 && b <= 0x39) ||
          (b >= 0x41 && b <= 0x5a) || (b >= 0x61 && b <= 0x7a) ||
          b === 0x2a || b === 0x2d || b === 0x2e || b === 0x5f;
        if (keep) out += String.fromCharCode(b);
        else if (b === 0x20) out += "+";
        else out += "%" + hex[b >> 4] + hex[b & 15];
      });
    }
    return out;
  }
  function encodeEntries(entries) {
    return entries.map(function (pair) {
      return formUrlEncodeComponent(String(pair[0])) + "=" +
        formUrlEncodeComponent(String(pair[1]));
    }).join("&");
  }
  function decodeComponent(text) {
    var spaced = text.replace(/\+/g, " ");
    try {
      return decodeURIComponent(spaced);
    } catch (e) {
      // Lossy percent-decode (the url crate shape): valid
      // %XX sequences decode as UTF-8 bytes, the rest stays.
      var bytes = [];
      for (var i = 0; i < spaced.length; i++) {
        if (spaced[i] === "%" && i + 2 < spaced.length &&
            /^[0-9A-Fa-f]{2}$/.test(spaced.slice(i + 1, i + 3))) {
          bytes.push(parseInt(spaced.slice(i + 1, i + 3), 16));
          i += 2;
        } else {
          var code = spaced.charCodeAt(i);
          if (code < 0x80) bytes.push(code);
          else if (code < 0x800) {
            bytes.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
          } else {
            bytes.push(0xe0 | (code >> 12),
                       0x80 | ((code >> 6) & 0x3f),
                       0x80 | (code & 0x3f));
          }
        }
      }
      var out = "";
      for (var j = 0; j < bytes.length; j++) {
        out += String.fromCharCode(bytes[j]);
      }
      try { return decodeURIComponent(escape(out)); }
      catch (e2) { return out; }
    }
  }
  function parseQuery(text) {
    if (text === "") return [];
    return text.split("&").filter(function (p) {
      return p !== "";
    }).map(function (pair) {
      var at = pair.indexOf("=");
      if (at < 0) return [decodeComponent(pair), ""];
      return [decodeComponent(pair.slice(0, at)),
              decodeComponent(pair.slice(at + 1))];
    });
  }
  var SearchParamsProto = {};
  Object.defineProperty(SearchParamsProto, Symbol.toStringTag,
    { value: "URLSearchParams", configurable: true });
  var SearchParamsCtor = function URLSearchParams(init) {
    if (!(this instanceof SearchParamsCtor)) {
      throw new TypeError("URLSearchParams constructor requires new");
    }
    var entries = [];
    var rawText = null;
    if (init !== undefined && init !== null) {
      if (typeof init === "object" && Array.isArray(init.__entries)) {
        entries = init.__entries.map(function (p) {
          return [String(p[0]), String(p[1])];
        });
      } else if (Array.isArray(init)) {
        init.forEach(function (pair) {
          if (Array.isArray(pair) && pair.length >= 2) {
            entries.push([domString(pair[0]),
                          domString(pair[1])]);
          }
        });
      } else if (typeof init === "object") {
        Object.keys(init).forEach(function (key) {
          var value = init[key];
          if (Array.isArray(value)) {
            value.forEach(function (item) {
              entries.push([key, domString(item)]);
            });
          } else {
            entries.push([key, domString(value)]);
          }
        });
      } else {
        var text = domString(init);
        if (text[0] === "?") text = text.slice(1);
        // QuickJS stores the serialised query verbatim:
        // toString()/XHR body read it back unnormalised
        // until a mutation re-serialises.
        rawText = text;
        entries = parseQuery(text);
      }
    }
    this.__entries = entries;
    if (rawText !== null) this.__rawText = rawText;
    return this;
  };
  SearchParamsCtor.prototype = SearchParamsProto;
  Object.defineProperty(SearchParamsProto, "constructor",
    { value: SearchParamsCtor, writable: true,
      configurable: true });
  defMethod(SearchParamsProto, "get", function (name) {
    var entries = entriesOf(this, "URLSearchParams");
    var want = domString(name);
    for (var i = 0; i < entries.length; i++) {
      if (entries[i][0] === want) return entries[i][1];
    }
    return null;
  });
  defMethod(SearchParamsProto, "getAll", function (name) {
    var entries = entriesOf(this, "URLSearchParams");
    var want = domString(name);
    var out = [];
    entries.forEach(function (p) {
      if (p[0] === want) out.push(p[1]);
    });
    return out;
  });
  defMethod(SearchParamsProto, "has", function (name, value) {
    var entries = entriesOf(this, "URLSearchParams");
    var want = domString(name);
    var wantValue = value === undefined ? undefined
      : domString(value);
    return entries.some(function (p) {
      return p[0] === want &&
        (wantValue === undefined || p[1] === wantValue);
    });
  });
  defMethod(SearchParamsProto, "set", function (name, value) {
    var entries = entriesOf(this, "URLSearchParams");
    delete this.__rawText;
    var want = domString(name);
    var seen = false;
    this.__entries = entries.filter(function (p) {
      if (p[0] !== want) return true;
      if (!seen) {
        seen = true;
        p[1] = domString(value);
        return true;
      }
      return false;
    });
    if (!seen) this.__entries.push([want, domString(value)]);
  });
  defMethod(SearchParamsProto, "append", function (name, value) {
    delete this.__rawText;
    entriesOf(this, "URLSearchParams")
      .push([domString(name), domString(value)]);
  });
  defMethod(SearchParamsProto, "delete", function (name, value) {
    var entries = entriesOf(this, "URLSearchParams");
    delete this.__rawText;
    var want = domString(name);
    var wantValue = value === undefined ? undefined
      : domString(value);
    this.__entries = entries.filter(function (p) {
      return !(p[0] === want &&
        (wantValue === undefined || p[1] === wantValue));
    });
  });
  defMethod(SearchParamsProto, "toString", function () {
    var entries = entriesOf(this, "URLSearchParams");
    return typeof this.__rawText === "string"
      ? this.__rawText : encodeEntries(entries);
  });
  defMethod(SearchParamsProto, "entries", function () {
    return entriesOf(this, "URLSearchParams").map(function (p) {
      return [p[0], p[1]];
    });
  });
  defMethod(SearchParamsProto, "keys", function () {
    return entriesOf(this, "URLSearchParams").map(function (p) {
      return p[0];
    });
  });
  defMethod(SearchParamsProto, "values", function () {
    return entriesOf(this, "URLSearchParams").map(function (p) {
      return p[1];
    });
  });
  defMethod(SearchParamsProto, "forEach",
    function (callback, thisArg) {
      var entries = entriesOf(this, "URLSearchParams");
      var self = this;
      entries.slice().forEach(function (p) {
        callback.call(thisArg === undefined ? self : thisArg,
                      p[1], p[0], self);
      });
    });
  Object.defineProperty(SearchParamsProto, Symbol.iterator, {
    writable: true, configurable: true,
    value: function () {
      var entries = this.entries();
      var i = 0;
      return { next: function () {
        return i < entries.length
          ? { value: entries[i++], done: false }
          : { value: undefined, done: true };
      } };
    }
  });
  // size / sort: tok-only spec surface (QuickJS lacks them).
  defGetter(SearchParamsProto, "size", function () {
    return entriesOf(this, "URLSearchParams").length;
  });
  defMethod(SearchParamsProto, "sort", function () {
    delete this.__rawText;
    entriesOf(this, "URLSearchParams").sort(function (a, b) {
      return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0;
    });
  });

  // --- Canvas 2d (stage H; bindings/dom.rs canvas) ---
  // The bitmap lives in the host (pluto-paint Canvas2d via
  // DomHost::canvas_call); every method forwards one op-1072
  // JSON call. Departures mirrored: getTransform plain
  // object, measureText {width} only, drawImage returns a
  // bool, putImageData ignores dirty rect, no arcTo/
  // ellipse natively (family JS adds them). Stage 5a2:
  // globalAlpha/globalCompositeOperation/shadows/
  // setLineDash/filter/image smoothing/createConicGradient/
  // createPattern forward through op 1072 like QuickJS.
  // tok-js has no TypedArrays yet, so
  // ImageData.data is a plain Array of clamped byte values
  // (QuickJS: real Uint8ClampedArray) — reads/writes/index/
  // length work, instanceof/buffer do not; createImageData,
  // ImageData, CanvasRenderingContext2D/CanvasGradient
  // constructors and ctx.canvas are
  // tok-only spec surface. getContext('webgl') returns null
  // here (stage M), toBlob needs Blob (stage L).
  function canvasOp(h, request) {
    var text = hStr(OP_CANVAS, h, JSON.stringify(request));
    return text ? JSON.parse(text) : { kind: "unsupported" };
  }
  function carg(args, i) {
    return typeof args[i] === "number" ? args[i] : 0;
  }
  var B64CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ" +
    "abcdefghijklmnopqrstuvwxyz0123456789+/";
  function b64EncodeBytes(bytes) {
    var out = "";
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i];
      var b = i + 1 < bytes.length ? bytes[i + 1] : 0;
      var c = i + 2 < bytes.length ? bytes[i + 2] : 0;
      out += B64CHARS[a >> 2] + B64CHARS[((a & 3) << 4) | (b >> 4)] +
        (i + 1 < bytes.length
          ? B64CHARS[((b & 15) << 2) | (c >> 6)] : "=") +
        (i + 2 < bytes.length ? B64CHARS[c & 63] : "=");
    }
    return out;
  }
  function b64DecodeBytes(text) {
    var bytes = [];
    var acc = 0, bits = 0;
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (ch === "=") break;
      var v = B64CHARS.indexOf(ch);
      if (v < 0) continue;
      acc = (acc << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        bytes.push((acc >> bits) & 0xff);
      }
    }
    return bytes;
  }
  var ContextProto = {};
  Object.defineProperty(ContextProto, Symbol.toStringTag,
    { value: "CanvasRenderingContext2D", configurable: true });
  var GradientProto = {};
  Object.defineProperty(GradientProto, Symbol.toStringTag,
    { value: "CanvasGradient", configurable: true });
  function illegalGlobal(name, proto) {
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    return ctor;
  }
  var ContextCtor = illegalGlobal("CanvasRenderingContext2D",
                                  ContextProto);
  var GradientCtor = illegalGlobal("CanvasGradient", GradientProto);
  // Context/gradient identity caches, dropped on host swap
  // (handles can repeat against a new host).
  var contextCache = new Map();
  var gradientCache = new Map();
  var gradientIds = new WeakMap();
  var patternCache = new Map();
  var patternIds = new WeakMap();
  var cacheGeneration = -1;
  function refreshCanvasCaches() {
    var gen = hNum(1001, 0);
    if (gen !== cacheGeneration) {
      cacheGeneration = gen;
      contextCache.clear();
      gradientCache.clear();
      patternCache.clear();
    }
  }
  function makeGradient(h, id) {
    refreshCanvasCaches();
    var existing = gradientCache.get(id);
    if (existing) return existing;
    var obj = Object.create(GradientProto);
    gradientIds.set(obj, id);
    obj.addColorStop = function (offset, color) {
      var answer = canvasOp(h, {
        call: "addColorStop", gradient: id,
        n: [typeof offset === "number" ? offset : 0],
        s: domString(color)
      });
      if (answer.kind === "bool" && !answer.value) {
        throw domError("SyntaxError",
          "addColorStop: the colour could not be parsed");
      }
    };
    gradientCache.set(id, obj);
    return obj;
  }
  function makePattern(h, id) {
    refreshCanvasCaches();
    var existing = patternCache.get(id);
    if (existing) return existing;
    var obj = {};
    patternIds.set(obj, id);
    obj.setTransform = function (matrix) {
      var m = [1, 0, 0, 1, 0, 0];
      if (matrix && typeof matrix === "object") {
        var keys = ["a", "b", "c", "d", "e", "f"];
        for (var i = 0; i < 6; i++) {
          var v = Number(matrix[keys[i]]);
          if (isFinite(v)) m[i] = v;
        }
      }
      canvasOp(h, {
        call: "setPatternTransform", pattern: id, n: m
      });
    };
    patternCache.set(id, obj);
    return obj;
  }
  function paintValue(h, answer) {
    if (answer.kind !== "paint") return "#000000";
    if (answer.value.gradient !== undefined) {
      refreshCanvasCaches();
      return gradientCache.get(answer.value.gradient) || null;
    }
    if (answer.value.pattern !== undefined) {
      refreshCanvasCaches();
      return patternCache.get(answer.value.pattern) || null;
    }
    return answer.value.text;
  }
  function makeContext(h, canvasObj) {
    var ctx = Object.create(ContextProto);
    function call(request) { return canvasOp(h, request); }
    function simple(name, callName) {
      ctx[name] = function () { call({ call: callName }); };
    }
    function rectMethod(name, callName) {
      ctx[name] = function () {
        call({ call: callName, n: [carg(arguments, 0),
          carg(arguments, 1), carg(arguments, 2),
          carg(arguments, 3)] });
      };
    }
    rectMethod("fillRect", "fillRect");
    rectMethod("clearRect", "clearRect");
    rectMethod("strokeRect", "strokeRect");
    rectMethod("rect", "rect");
    simple("beginPath", "beginPath");
    simple("closePath", "closePath");
    simple("stroke", "stroke");
    simple("clip", "clip");
    simple("save", "save");
    simple("restore", "restore");
    simple("resetTransform", "resetTransform");
    ctx.moveTo = function () {
      call({ call: "moveTo",
             n: [carg(arguments, 0), carg(arguments, 1)] });
    };
    ctx.lineTo = function () {
      call({ call: "lineTo",
             n: [carg(arguments, 0), carg(arguments, 1)] });
    };
    ctx.arc = function () {
      call({ call: "arc", n: [carg(arguments, 0),
        carg(arguments, 1), carg(arguments, 2),
        carg(arguments, 3), carg(arguments, 4)],
        flag: !!arguments[5] });
    };
    ctx.quadraticCurveTo = function () {
      call({ call: "quadraticCurveTo", n: [carg(arguments, 0),
        carg(arguments, 1), carg(arguments, 2),
        carg(arguments, 3)] });
    };
    ctx.bezierCurveTo = function () {
      call({ call: "bezierCurveTo", n: [carg(arguments, 0),
        carg(arguments, 1), carg(arguments, 2),
        carg(arguments, 3), carg(arguments, 4),
        carg(arguments, 5)] });
    };
    ctx.fill = function (rule) {
      call({ call: "fill",
             flag: typeof rule === "string" && rule === "evenodd" });
    };
    ctx.translate = function () {
      call({ call: "translate",
             n: [carg(arguments, 0), carg(arguments, 1)] });
    };
    ctx.scale = function () {
      call({ call: "scale",
             n: [carg(arguments, 0), carg(arguments, 1)] });
    };
    ctx.rotate = function () {
      call({ call: "rotate", n: [carg(arguments, 0)] });
    };
    ctx.setTransform = function () {
      if (arguments.length === 0) {
        call({ call: "resetTransform" });
        return;
      }
      call({ call: "setTransform", n: [carg(arguments, 0),
        carg(arguments, 1), carg(arguments, 2),
        carg(arguments, 3), carg(arguments, 4),
        carg(arguments, 5)] });
    };
    ctx.getTransform = function () {
      var answer = call({ call: "getTransform" });
      var m = answer.kind === "transform"
        ? answer.value : [1, 0, 0, 1, 0, 0];
      return { a: m[0], b: m[1], c: m[2], d: m[3],
               e: m[4], f: m[5] };
    };
    ["fillText", "strokeText"].forEach(function (name) {
      ctx[name] = function (text, x, y, maxWidth) {
        var hasMax = maxWidth !== undefined && maxWidth !== null;
        call({ call: name, s: domString(text),
               n: [carg(arguments, 1), carg(arguments, 2),
                   hasMax ? carg(arguments, 3) : 0],
               flag: hasMax });
      };
    });
    ctx.measureText = function (text) {
      var answer = call({ call: "measureText",
                          s: domString(text) });
      return { width: answer.kind === "number" ? answer.value : 0 };
    };
    ctx.createLinearGradient = function () {
      var answer = call({ call: "createLinearGradient",
        n: [carg(arguments, 0), carg(arguments, 1),
            carg(arguments, 2), carg(arguments, 3)] });
      if (answer.kind !== "gradient") {
        throw new TypeError("the canvas has no gradient support");
      }
      return makeGradient(h, answer.value);
    };
    ctx.createRadialGradient = function () {
      var answer = call({ call: "createRadialGradient",
        n: [carg(arguments, 0), carg(arguments, 1),
            carg(arguments, 2), carg(arguments, 3),
            carg(arguments, 4), carg(arguments, 5)] });
      if (answer.kind !== "gradient") {
        throw new TypeError("the canvas has no gradient support");
      }
      return makeGradient(h, answer.value);
    };
    ctx.createConicGradient = function () {
      var answer = call({ call: "createConicGradient",
        n: [carg(arguments, 0), carg(arguments, 1),
            carg(arguments, 2)] });
      if (answer.kind !== "gradient") {
        throw new TypeError("the canvas has no gradient support");
      }
      return makeGradient(h, answer.value);
    };
    ctx.createPattern = function (source, repetition) {
      var srcHandle = (source && typeof source === "object")
        ? softHandle(source) : 0;
      var tag = srcHandle ? tagOf(srcHandle) : "";
      if (tag !== "canvas" && tag !== "img") {
        throw new TypeError(
          "createPattern: the source is not an image or canvas");
      }
      var rep = repetition === null ||
        repetition === undefined
        ? "repeat" : domString(repetition);
      if (["repeat", "repeat-x", "repeat-y", "no-repeat"]
          .indexOf(rep) < 0) {
        throw domError("SyntaxError",
          "createPattern: repetition '" + rep +
          "' is not valid");
      }
      var answer = call({ call: "createPattern",
        src: srcHandle, s: rep });
      if (answer.kind !== "pattern") return null;
      return makePattern(h, answer.value);
    };
    ctx.setLineDash = function (segments) {
      if (!segments ||
          typeof segments.length !== "number") {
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
      call({ call: "setLineDash", n: out });
    };
    ctx.getLineDash = function () {
      var answer = call({ call: "lineDash" });
      return answer.kind === "numbers" ? answer.value : [];
    };
    ctx.drawImage = function (source) {
      var srcHandle = (source && typeof source === "object")
        ? softHandle(source) : 0;
      var tag = srcHandle ? tagOf(srcHandle) : "";
      if (tag !== "canvas" && tag !== "img") {
        throw new TypeError(
          "drawImage: the source is not an image or canvas");
      }
      var sw = 0, sh = 0;
      if (tag === "canvas") {
        var size = canvasOp(srcHandle, { call: "ensure" });
        if (size.kind === "size") {
          sw = size.value[0]; sh = size.value[1];
        }
      } else {
        // No image-load state in tok-js yet (stage M): the
        // width/height attributes are the only size known,
        // and the host draws only if it has decoded pixels.
        sw = Number(attrOf(srcHandle, "width")) || 0;
        sh = Number(attrOf(srcHandle, "height")) || 0;
      }
      if (sw === 0 || sh === 0) return false;
      var a = arguments;
      var rect;
      if (a.length === 3) {
        rect = [0, 0, sw, sh, carg(a, 1), carg(a, 2), sw, sh];
      } else if (a.length === 5) {
        rect = [0, 0, sw, sh, carg(a, 1), carg(a, 2),
                carg(a, 3), carg(a, 4)];
      } else {
        rect = [carg(a, 1), carg(a, 2), carg(a, 3), carg(a, 4),
                carg(a, 5), carg(a, 6), carg(a, 7), carg(a, 8)];
      }
      var answer = call({
        call: tag === "canvas" ? "drawImageCanvas"
                               : "drawImageElement",
        src: srcHandle, n: rect
      });
      return answer.kind === "bool" ? answer.value : false;
    };
    ctx.getImageData = function () {
      var answer = call({ call: "getImageData",
        n: [carg(arguments, 0), carg(arguments, 1),
            carg(arguments, 2), carg(arguments, 3)] });
      if (answer.kind === "tainted") {
        throw domError("SecurityError",
          "getImageData: the canvas is tainted by " +
          "cross-origin data");
      }
      if (answer.kind !== "image") {
        throw new TypeError(
          "getImageData: the canvas has no pixel support");
      }
      return {
        width: answer.value.width,
        height: answer.value.height,
        data: b64DecodeBytes(answer.value.dataB64)
      };
    };
    ctx.putImageData = function (imageData, dx, dy) {
      if (!imageData || typeof imageData !== "object") {
        throw new TypeError("putImageData: expected ImageData");
      }
      var width = Math.max(0,
        Math.trunc(Number(imageData.width)) || 0);
      var height = Math.max(0,
        Math.trunc(Number(imageData.height)) || 0);
      var source = imageData.data;
      var bytes = [];
      if (source && typeof source === "object") {
        var len = Math.max(0,
          Math.trunc(Number(source.length)) || 0);
        for (var i = 0; i < len; i++) {
          var v = Number(source[i]);
          bytes.push(isNaN(v) ? 0
            : Math.min(255, Math.max(0, Math.trunc(v))));
        }
      }
      call({ call: "putImageData", w: width, h: height,
             dataB64: b64EncodeBytes(bytes),
             n: [carg(arguments, 1), carg(arguments, 2)] });
    };
    // createImageData: tok-only (QuickJS lacks it); plain
    // Array data, the TypedArray degradation above.
    ctx.createImageData = function (a, b) {
      var width, height;
      if (a && typeof a === "object") {
        width = Math.max(0, Math.trunc(Number(a.width)) || 0);
        height = Math.max(0, Math.trunc(Number(a.height)) || 0);
      } else {
        width = Math.abs(Math.trunc(numArg(a, 0)) || 0);
        height = Math.abs(Math.trunc(numArg(b, 0)) || 0);
      }
      var data = [];
      for (var i = 0; i < width * height * 4; i++) data.push(0);
      return { width: width, height: height, data: data };
    };
    // fillStyle / strokeStyle.
    [["fillStyle", "fillStyle", "setFillText", "setFill"],
     ["strokeStyle", "strokeStyle", "setStrokeText",
      "setStroke"]].forEach(function (spec) {
      Object.defineProperty(ctx, spec[0], {
        enumerable: true, configurable: true,
        get: function () {
          return paintValue(h, call({ call: spec[1] }));
        },
        set: function (value) {
          var gid = (value && typeof value === "object")
            ? gradientIds.get(value) : undefined;
          if (gid !== undefined) {
            call({ call: spec[3], gradient: gid });
            return;
          }
          var pid = (value && typeof value === "object")
            ? patternIds.get(value) : undefined;
          if (pid !== undefined) {
            call({ call: spec[3], pattern: pid });
            return;
          }
          call({ call: spec[2], s: domString(value) });
        }
      });
    });
    Object.defineProperty(ctx, "lineWidth", {
      enumerable: true, configurable: true,
      get: function () {
        var answer = call({ call: "lineWidth" });
        return answer.kind === "number" ? answer.value : 1;
      },
      set: function (value) {
        call({ call: "setLineWidth",
               n: [typeof value === "number" ? value : 1] });
      }
    });
    [["lineCap", "lineCap", "setLineCap"],
     ["lineJoin", "lineJoin", "setLineJoin"],
     ["font", "font", "setFont"],
     ["textAlign", "textAlign", "setTextAlign"],
     ["textBaseline", "textBaseline",
      "setTextBaseline"]].forEach(function (spec) {
      Object.defineProperty(ctx, spec[0], {
        enumerable: true, configurable: true,
        get: function () {
          var answer = call({ call: spec[1] });
          return answer.kind === "text" ? answer.value : "";
        },
        set: function (value) {
          call({ call: spec[2], s: domString(value) });
        }
      });
    });
    // Stage 5a2 drawing state: host-backed accessors
    // (mirrors bindings/dom.rs; invalid values are ignored
    // by the raster, per spec).
    [["globalAlpha", "globalAlpha", "setGlobalAlpha", 1],
     ["shadowBlur", "shadowBlur", "setShadowBlur", 0],
     ["shadowOffsetX", "shadowOffsetX",
      "setShadowOffsetX", 0],
     ["shadowOffsetY", "shadowOffsetY",
      "setShadowOffsetY", 0],
     ["lineDashOffset", "lineDashOffset",
      "setLineDashOffset", 0],
     ["miterLimit", "miterLimit", "setMiterLimit", 10]
    ].forEach(function (spec) {
      Object.defineProperty(ctx, spec[0], {
        enumerable: true, configurable: true,
        get: function () {
          var answer = call({ call: spec[1] });
          return answer.kind === "number"
            ? answer.value : spec[3];
        },
        set: function (value) {
          // Non-number ignored (NaN would serialise as
          // JSON null and read back as 0 host-side).
          if (typeof value === "number") {
            call({ call: spec[2], n: [value] });
          }
        }
      });
    });
    [["globalCompositeOperation",
      "globalCompositeOperation",
      "setGlobalCompositeOperation"],
     ["shadowColor", "shadowColor", "setShadowColor"],
     ["filter", "filter", "setFilter"],
     ["imageSmoothingQuality", "imageSmoothingQuality",
      "setImageSmoothingQuality"]
    ].forEach(function (spec) {
      Object.defineProperty(ctx, spec[0], {
        enumerable: true, configurable: true,
        get: function () {
          var answer = call({ call: spec[1] });
          return answer.kind === "text" ? answer.value : "";
        },
        set: function (value) {
          call({ call: spec[2], s: domString(value) });
        }
      });
    });
    Object.defineProperty(ctx, "imageSmoothingEnabled", {
      enumerable: true, configurable: true,
      get: function () {
        var answer = call(
          { call: "imageSmoothingEnabled" });
        return answer.kind === "bool" ? answer.value : true;
      },
      set: function (value) {
        call({ call: "setImageSmoothingEnabled",
               flag: !!value });
      }
    });
    // canvas: tok-only spec surface (QuickJS ctx has none).
    Object.defineProperty(ctx, "canvas", {
      enumerable: true, configurable: true,
      value: canvasObj
    });
    return ctx;
  }

  var CanvasProto = tagProtos.HTMLCanvasElement;
  [["width", true, 300], ["height", false, 150]]
    .forEach(function (spec) {
      var prop = spec[0], isWidth = spec[1], fallback = spec[2];
      defAccessor(CanvasProto, prop,
        function () {
          var h = softHandle(this);
          if (!h) return fallback;
          var raw = attrOf(h, prop);
          if (raw === null || raw.trim() === "") return fallback;
          var n = Number(raw);
          return isNaN(n) ? fallback : n;
        },
        function (v) {
          var h = handleOf(this);
          requireHost();
          var parsed = Number(domString(v));
          var n = isNaN(parsed) ? 0
            : Math.trunc(Math.max(0, parsed));
          var size = canvasOp(h, { call: "ensure" });
          var dims = size.kind === "size"
            ? size.value : [300, 150];
          var nw = isWidth ? n : dims[0];
          var nh = isWidth ? dims[1] : n;
          if (hNum(OP_SET_ATTRIBUTE, h, prop, String(n)) !== 1) {
            throw new TypeError(
              "the element is no longer in the document");
          }
          canvasOp(h, { call: "resize", n: [nw, nh] });
        });
    });
  defMethod(CanvasProto, "getContext", function (kind) {
    var h = softHandle(this);
    if (!h) return null;
    var name;
    try { name = domString(kind); } catch (e) { name = ""; }
    if (name !== "2d") return null;
    var answer = canvasOp(h, { call: "ensure2d" });
    if (answer.kind === "unsupported") return null;
    refreshCanvasCaches();
    var existing = contextCache.get(h);
    if (existing) return existing;
    var ctx = makeContext(h, this);
    contextCache.set(h, ctx);
    return ctx;
  });
  defMethod(CanvasProto, "toDataURL", function () {
    var h = handleOf(this);
    var answer = canvasOp(h, { call: "toDataURL" });
    if (answer.kind === "text") return answer.value;
    if (answer.kind === "tainted") {
      throw domError("SecurityError",
        "toDataURL: the canvas is tainted by cross-origin data");
    }
    return "data:,";
  });

  // ImageData: tok-only ctor (api178.js shape, plain-Array
  // data degradation — no TypedArrays in tok-js yet).
  var ImageDataProto = {};
  Object.defineProperty(ImageDataProto, Symbol.toStringTag,
    { value: "ImageData", configurable: true });
  var ImageDataCtor = function ImageData(a, b, c) {
    if (!(this instanceof ImageDataCtor)) {
      throw new TypeError("ImageData constructor requires new");
    }
    var obj = Object.create(ImageDataProto);
    if (Array.isArray(a)) {
      obj.data = a;
      obj.width = b;
      obj.height = c !== undefined ? c : a.length / 4 / b;
    } else {
      obj.width = a;
      obj.height = b;
      obj.data = [];
      for (var i = 0; i < a * b * 4; i++) obj.data.push(0);
    }
    obj.colorSpace = "srgb";
    return obj;
  };
  ImageDataCtor.prototype = ImageDataProto;
  Object.defineProperty(ImageDataProto, "constructor",
    { value: ImageDataCtor, writable: true, configurable: true });

  Object.defineProperties(globalThis, {
    FormData: { writable: true, configurable: true,
      value: FormDataCtor },
    URLSearchParams: { writable: true, configurable: true,
      value: SearchParamsCtor },
    CanvasRenderingContext2D: { writable: true,
      configurable: true, value: ContextCtor },
    CanvasGradient: { writable: true, configurable: true,
      value: GradientCtor },
    ImageData: { writable: true, configurable: true,
      value: ImageDataCtor }
  });
})();

// === PRELUDE PART 4 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  // Part 5 (stage K) deletes the stash.
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter, defAccessor = S.defAccessor;
  var dispatchCore = S.dispatchCore, EventCtor = S.EventCtor;
  var DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto, tagProtos = S.tagProtos;
  var NodeProto = S.NodeProto, FragmentProto = S.FragmentProto;
  var ShadowRootProto = S.ShadowRootProto;
  var wrap = S.wrap, handleOf = S.handleOf;
  var parentHandle = S.parentHandle;
  var childrenHandles = S.childrenHandles;
  var isConnectedHandle = S.isConnectedHandle;
  var shadowHostHandle = S.shadowHostHandle;
  var treeRootHandle = S.treeRootHandle;
  var isShadowRootHandle = S.isShadowRootHandle;
  var mutationMaybe = S.mutationMaybe;
  var ceSubtreeHook = S.ceSubtreeHook;
  var ceRemovedHook = S.ceRemovedHook;
  var transplantWrapper = S.transplantWrapper;
  var requireHost = S.requireHost;

  // --- DOM stage I: observers (op 1073) + stage J: custom
  // elements / shadow DOM (ops 1074-1077) ---
  // Semantics mirror bindings/observers.rs,
  // bindings/custom_elements.rs and the shadow surface in
  // bindings/dom.rs, including departures: observer entries
  // and mutation records are plain objects (no
  // MutationRecord/ResizeObserverEntry/
  // IntersectionObserverEntry constructors), callbacks run
  // with this === the observer (spec), ResizeObserver sizes
  // come from the host's layout measurement (observer record:
  // real content/border split + content offset; device-pixel
  // size equals content size, no DPR plumbing),
  // IntersectionObserver rootBounds is always
  // a rect, customized built-in elements throw
  // NotSupportedError, and there is no ElementInternals.
  // Mutation records come from the host queue (op 1073), the
  // same queue QuickJS drains at its microtask checkpoint;
  // here delivery is scheduled as a JS microtask by the
  // part-1 mutation hooks (mutation order preserved against
  // promise jobs queued after the mutation) with the realm
  // checkpoint as backstop for host-side/unhooked mutations.
  // One ordering divergence remains: a mutation made inside
  // a promise job delivers after jobs already queued behind
  // it, where QuickJS's checkpoint interleaves delivery
  // before the next job (tok-js drains its whole job queue;
  // no one-job drain exists without a js.tok change).
  var OP_NODE_TYPE = 1008, OP_TAG_NAME = 1010,
      OP_NAMESPACE = 1011, OP_GET_ATTRIBUTE = 1016,
      OP_INNER_HTML = 1033, OP_SET_INNER_HTML = 1034,
      OP_GEOMETRY = 1051, OP_VIEWPORT = 1055,
      OP_OBSERVER = 1073, OP_SHADOW = 1077,
      OP_ACTIVE_ELEMENT = 1042;
  var stageIjMarked = false;
  function markStageIjActive() {
    if (stageIjMarked) return;
    stageIjMarked = true;
    hNum(1078, 0);
  }

  function observerOp(handle, kind, arg) {
    var text = hStr(OP_OBSERVER, handle || 0, kind,
                    arg === undefined || arg === null
                      ? "" : JSON.stringify(arg));
    return text ? JSON.parse(text) : null;
  }
  function shadowOp(handle, kind, arg) {
    var text = hStr(OP_SHADOW, handle, kind, arg || "");
    return text ? JSON.parse(text) : null;
  }
  function softHandle(obj) {
    try { var h = handleOf(obj); return h; } catch (e) { return 0; }
  }
  // QuickJS dom_key_of_value: a non-object is "expected a
  // Node", a non-wrapper object is the dom_key_of_this error.
  function nodeHandleArg(value) {
    if (!value || typeof value !== "object") {
      throw new TypeError("expected a Node");
    }
    var h = softHandle(value);
    if (!h) throw new TypeError("called on a non-Node object");
    return h;
  }
  function optBool(obj, name) {
    return !!(obj && obj[name] === true);
  }
  function optString(obj, name) {
    var v = obj ? obj[name] : undefined;
    return typeof v === "string" ? v : null;
  }
  function observerIdOf(self, name) {
    var id = self && typeof self === "object"
      ? self.__pluto_id : undefined;
    if (typeof id !== "number") {
      throw new TypeError(
        "called on an object that is not a " + name);
    }
    return id;
  }
  function errorMessage(e) {
    return (e && typeof e === "object" &&
            typeof e.message === "string")
      ? e.message : String(e);
  }

  // --- MutationObserver ---
  var mutationObservers = new Map(); // id -> {cb, instance}
  var nextMutationId = 1;
  var mutationScheduled = false;

  function mutationRecordToJs(rec) {
    return {
      type: rec.type,
      target: wrap(rec.target),
      addedNodes: rec.added.map(function (h) { return wrap(h); }),
      removedNodes: rec.removed.map(function (h) {
        return wrap(h);
      }),
      previousSibling: wrap(rec.previousSibling),
      nextSibling: wrap(rec.nextSibling),
      attributeName: rec.attributeName,
      attributeNamespace: null,
      oldValue: rec.oldValue
    };
  }
  // Slotchange first, then one compound callback per pending
  // observer (the QuickJS microtask-checkpoint order). A
  // throwing callback is collected and delivery continues.
  // report=true (scheduled microtask): errors go to
  // console.error, the script-error shape the checkpoint
  // records on the QuickJS side; report=false (realm
  // checkpoint): errors return to the realm instead.
  function deliverMutations(report) {
    var errors = [];
    var active = false;
    // Guards keep the per-checkpoint cost (and arena churn:
    // tok-js pools are bump-allocated) at zero on pages with
    // no shadow tree / no mutation observers.
    if (globalThis.__plutoShadowSeen) {
      var slots = observerOp(0, "slotchanges") || [];
      if (slots.length > 0) active = true;
      slots.forEach(function (h) {
        var el = wrap(h);
        if (!el) return;
        dispatchCore(el, new EventCtor("slotchange",
          { bubbles: true, cancelable: false, composed: false }),
          "slotchange", null);
      });
    }
    if (mutationObservers.size > 0) {
      var pending = observerOp(0, "mutationTakePending") || [];
      if (pending.length > 0) active = true;
      pending.forEach(function (id) {
        var records = observerOp(0, "mutationTake", { id: id }) || [];
        if (records.length === 0) return;
        var entry = mutationObservers.get(id);
        if (!entry) return;
        try {
          entry.cb.call(entry.instance,
            records.map(mutationRecordToJs), entry.instance);
        } catch (e) {
          errors.push(errorMessage(e));
        }
      });
    }
    if (report) {
      errors.forEach(function (message) {
        console.error(message);
      });
    }
    return { errors: errors, active: active };
  }
  function scheduleMutationDelivery() {
    if (mutationScheduled) return;
    mutationScheduled = true;
    Promise.resolve().then(function () {
      mutationScheduled = false;
      deliverMutations(true);
    });
  }

  var MutationObserverCtor = function MutationObserver(cb) {
    markStageIjActive();
    if (!(this instanceof MutationObserverCtor)) {
      throw new TypeError(
        "MutationObserver constructor requires new");
    }
    if (typeof cb !== "function") {
      throw new TypeError(
        "MutationObserver: callback is not a function");
    }
    var id = nextMutationId++;
    mutationObservers.set(id, { cb: cb, instance: this });
    Object.defineProperty(this, "__pluto_id", { value: id });
  };
  MutationObserverCtor.prototype.observe =
    function (target, options) {
      var id = observerIdOf(this, "MutationObserver");
      var handle = nodeHandleArg(target);
      var opts = (options && typeof options === "object")
        ? options : {};
      var filter = null;
      var rawFilter = opts.attributeFilter;
      if (rawFilter && typeof rawFilter === "object" &&
          typeof rawFilter.length === "number") {
        filter = [];
        for (var i = 0; i < rawFilter.length; i++) {
          if (typeof rawFilter[i] === "string") {
            filter.push(rawFilter[i]);
          }
        }
      }
      // Observer record (DOM observe() steps): a present
      // attributeOldValue / attributeFilter implies attributes,
      // a present characterDataOldValue implies characterData —
      // unless the implied flag is explicitly false (TypeError).
      if ((opts.attributeOldValue !== undefined ||
           opts.attributeFilter !== undefined) &&
          opts.attributes !== undefined && !opts.attributes) {
        throw new TypeError(
          "MutationObserver.observe: attributes must not be " +
          "false when attributeOldValue or attributeFilter " +
          "is present");
      }
      if (opts.characterDataOldValue !== undefined &&
          opts.characterData !== undefined &&
          !opts.characterData) {
        throw new TypeError(
          "MutationObserver.observe: characterData must not " +
          "be false when characterDataOldValue is present");
      }
      var parsed = {
        id: id,
        childList: optBool(opts, "childList"),
        attributes: optBool(opts, "attributes"),
        characterData: optBool(opts, "characterData"),
        subtree: optBool(opts, "subtree"),
        attributeOldValue: optBool(opts, "attributeOldValue"),
        characterDataOldValue:
          optBool(opts, "characterDataOldValue"),
        attributeFilter: filter
      };
      if (!parsed.childList && !parsed.attributes &&
          !parsed.characterData && !parsed.attributeOldValue &&
          !parsed.characterDataOldValue && !filter) {
        throw new TypeError(
          "MutationObserver.observe: at least one of " +
          "childList, attributes, or characterData must be true");
      }
      if (!observerOp(handle, "mutationObserve", parsed)) {
        throw new TypeError(
          "MutationObserver.observe: target is not in the " +
          "document");
      }
    };
  MutationObserverCtor.prototype.takeRecords = function () {
    var id = observerIdOf(this, "MutationObserver");
    var records = observerOp(0, "mutationTake", { id: id }) || [];
    return records.map(mutationRecordToJs);
  };
  MutationObserverCtor.prototype.disconnect = function () {
    var id = observerIdOf(this, "MutationObserver");
    observerOp(0, "mutationDisconnect", { id: id });
  };

  // --- ResizeObserver ---
  // Registry shape mirrors src/observers.rs
  // ResizeObserverRegistry (observations + creation order +
  // lastReportedSizes); sizes come from the host (op 1073
  // "sizes", the QuickJS host_observed_sizes read).
  var resizeObservers = new Map(); // id -> {cb, instance}
  var nextResizeId = 1;
  var resizeObservations = []; // {id, target, kind, last}
  var resizeOrder = []; // observer ids, first-observe order

  function resizeEntryToJs(entry) {
    var s = entry.sizes;
    function box(size) {
      return [{ inlineSize: size[0], blockSize: size[1] }];
    }
    return {
      target: wrap(entry.target),
      contentRect: {
        x: s.offset[0], y: s.offset[1],
        width: s.content[0], height: s.content[1],
        top: s.offset[1], left: s.offset[0],
        right: s.offset[0] + s.content[0],
        bottom: s.offset[1] + s.content[1]
      },
      borderBoxSize: box(s.border),
      contentBoxSize: box(s.content),
      devicePixelContentBoxSize: box(s.device)
    };
  }
  function observedSize(sizes, kind) {
    if (kind === "border-box") return sizes.border;
    if (kind === "device-pixel-content-box") return sizes.device;
    return sizes.content;
  }
  function resizeSizes(handle) {
    return observerOp(handle, "sizes");
  }
  function resizeIsActive(obs, sizes) {
    var observed = observedSize(sizes, obs.kind);
    if (obs.last) {
      var last = observedSize(obs.last, obs.kind);
      return last[0] !== observed[0] || last[1] !== observed[1];
    }
    // Observer record: the initial entry fires even for a
    // rendered 0x0 box (unrendered targets never reach here —
    // resizeSizes answers null for them).
    return true;
  }
  function resizeGatherRound() {
    var active = [];
    resizeObservations.forEach(function (obs) {
      var sizes = resizeSizes(obs.target);
      if (!sizes) return;
      if (resizeIsActive(obs, sizes)) {
        active.push({
          depth: sizes.depth || 0,
          order: resizeOrder.indexOf(obs.id),
          id: obs.id, target: obs.target, sizes: sizes
        });
      }
    });
    active.sort(function (a, b) {
      return (a.depth - b.depth) || (a.order - b.order);
    });
    var batches = [];
    active.forEach(function (entry) {
      resizeObservations.forEach(function (obs) {
        if (obs.id === entry.id && obs.target === entry.target) {
          obs.last = entry.sizes;
        }
      });
      var batch = null;
      batches.forEach(function (b) {
        if (b.id === entry.id) batch = b;
      });
      if (!batch) {
        batch = { id: entry.id, entries: [] };
        batches.push(batch);
      }
      batch.entries.push(entry);
    });
    batches.sort(function (a, b) {
      return resizeOrder.indexOf(a.id) -
        resizeOrder.indexOf(b.id);
    });
    return batches;
  }
  function resizeHasActive() {
    return resizeObservations.some(function (obs) {
      var sizes = resizeSizes(obs.target);
      return !!sizes && resizeIsActive(obs, sizes);
    });
  }
  // One gather/broadcast step (TabJs::run_resize_observers):
  // rounds until quiet, MAX_ROUNDS = 5, then the loop error.
  function runResizeObservers() {
    var outcome = { delivered: false, rounds: 0,
                    loopError: false, errors: [] };
    for (var round = 1; round <= 5; round++) {
      var batches = resizeGatherRound();
      if (batches.length === 0) break;
      outcome.delivered = true;
      outcome.rounds = round;
      batches.forEach(function (batch) {
        var entry = resizeObservers.get(batch.id);
        if (!entry) return;
        try {
          entry.cb.call(entry.instance,
            batch.entries.map(resizeEntryToJs), entry.instance);
        } catch (e) {
          outcome.errors.push(errorMessage(e));
        }
      });
      if (!resizeHasActive()) break;
      if (round === 5) {
        outcome.loopError = true;
        outcome.errors.push(
          "ResizeObserver loop completed with undelivered " +
          "notifications.");
        // Observer record: the loop error is also reported as a
        // window error event (the spec's "report an exception"
        // shape browsers use for this), not only logged.
        try {
          globalThis.dispatchEvent(new ErrorEvent("error", {
            message: "ResizeObserver loop completed with " +
              "undelivered notifications."
          }));
        } catch (e) { /* error reporting must not throw */ }
      }
    }
    return outcome;
  }

  var ResizeObserverCtor = function ResizeObserver(cb) {
    markStageIjActive();
    if (!(this instanceof ResizeObserverCtor)) {
      throw new TypeError(
        "ResizeObserver constructor requires new");
    }
    if (typeof cb !== "function") {
      throw new TypeError(
        "ResizeObserver: callback is not a function");
    }
    var id = nextResizeId++;
    resizeObservers.set(id, { cb: cb, instance: this });
    Object.defineProperty(this, "__pluto_id", { value: id });
  };
  ResizeObserverCtor.prototype.observe =
    function (target, options) {
      var id = observerIdOf(this, "ResizeObserver");
      var handle = nodeHandleArg(target);
      if (hNum(OP_NODE_TYPE, handle) !== 1) {
        throw new TypeError(
          "ResizeObserver.observe: target is not an Element");
      }
      var opts = (options && typeof options === "object")
        ? options : {};
      var box = optString(opts, "box");
      var kind = "content-box";
      if (box !== null) {
        if (box !== "content-box" && box !== "border-box" &&
            box !== "device-pixel-content-box") {
          throw new TypeError(
            "ResizeObserver.observe: invalid box option");
        }
        kind = box;
      }
      resizeObservations = resizeObservations.filter(
        function (obs) {
          return !(obs.id === id && obs.target === handle);
        });
      resizeObservations.push(
        { id: id, target: handle, kind: kind, last: null });
      if (resizeOrder.indexOf(id) < 0) resizeOrder.push(id);
    };
  ResizeObserverCtor.prototype.unobserve = function (target) {
    var id = observerIdOf(this, "ResizeObserver");
    var handle = nodeHandleArg(target);
    resizeObservations = resizeObservations.filter(
      function (obs) {
        return !(obs.id === id && obs.target === handle);
      });
  };
  ResizeObserverCtor.prototype.disconnect = function () {
    var id = observerIdOf(this, "ResizeObserver");
    resizeObservations = resizeObservations.filter(
      function (obs) { return obs.id !== id; });
  };

  // --- IntersectionObserver ---
  // Registry shape mirrors src/observers.rs
  // IntersectionObserverRegistry: constructor options per
  // observer (survive disconnect), observations with
  // lastReported (ratio, isIntersecting), pending entries
  // gathered by the host step and delivered as a later task
  // (realm run_turn / deliverPendingIntersection).
  var intersectionObservers = new Map(); // id -> {cb, instance}
  var nextIntersectionId = 1;
  var intersectionOptions = new Map(); // id -> options
  var intersectionObservations = [];
  var intersectionOrder = [];
  var intersectionPending = []; // {id, entries}

  function parseMarginValue(token) {
    var num;
    if (token.slice(-2) === "px") {
      num = Number(token.slice(0, -2));
      return isNaN(num) ? null : { px: num };
    }
    if (token.slice(-1) === "%") {
      num = Number(token.slice(0, -1));
      return isNaN(num) ? null : { pct: num / 100 };
    }
    num = Number(token);
    return num === 0 && token !== "" ? { px: 0 } : null;
  }
  function parseRootMargin(text) {
    var parts = text.split(/\s+/).filter(function (p) {
      return p !== "";
    });
    if (parts.length === 0 || parts.length > 4) return null;
    var values = [];
    for (var i = 0; i < parts.length; i++) {
      var v = parseMarginValue(parts[i]);
      if (!v) return null;
      values.push(v);
    }
    if (values.length === 1) {
      return { top: values[0], right: values[0],
               bottom: values[0], left: values[0] };
    }
    if (values.length === 2) {
      return { top: values[0], right: values[1],
               bottom: values[0], left: values[1] };
    }
    if (values.length === 3) {
      return { top: values[0], right: values[1],
               bottom: values[2], left: values[1] };
    }
    return { top: values[0], right: values[1],
             bottom: values[2], left: values[3] };
  }
  function expandRootMargin(margin, rect) {
    function resolve(v, whole) {
      return v.px !== undefined ? v.px : v.pct * whole;
    }
    var top = resolve(margin.top, rect[3]);
    var right = resolve(margin.right, rect[2]);
    var bottom = resolve(margin.bottom, rect[3]);
    var left = resolve(margin.left, rect[2]);
    return [rect[0] - left, rect[1] - top,
            rect[2] + left + right, rect[3] + top + bottom];
  }
  function geometryOf(handle) {
    var text = hStr(OP_GEOMETRY, handle);
    return text ? JSON.parse(text) : null;
  }
  function domRect(rect) {
    return {
      x: rect[0], y: rect[1], width: rect[2], height: rect[3],
      top: rect[1], left: rect[0],
      right: rect[0] + rect[2], bottom: rect[1] + rect[3]
    };
  }
  function intersectionEntryToJs(entry) {
    return {
      target: wrap(entry.target),
      time: entry.time,
      rootBounds: domRect(entry.rootBounds),
      boundingClientRect: domRect(entry.boundingClientRect),
      intersectionRect: domRect(entry.intersectionRect),
      intersectionRatio: entry.ratio,
      isIntersecting: entry.isIntersecting
    };
  }
  // Compute one observation's intersection from host
  // geometry: target border box vs the margin-expanded root
  // (viewport rect for a null root). Rects are
  // viewport-relative as the host reports them (TestHost /
  // production geometry seam); an empty intersection is
  // [0,0,0,0] and a zero-area target never intersects.
  function computeIntersection(obs) {
    var targetRect = geometryOf(obs.target);
    if (!targetRect) return null;
    var rootRect;
    if (obs.root) {
      rootRect = geometryOf(obs.root);
      if (!rootRect) return null;
    } else {
      var metrics = JSON.parse(hStr(OP_VIEWPORT, 0) || "[0,0,1]");
      rootRect = [0, 0, metrics[0], metrics[1]];
    }
    var rootBounds = expandRootMargin(obs.rootMargin, rootRect);
    var x1 = Math.max(targetRect[0], rootBounds[0]);
    var y1 = Math.max(targetRect[1], rootBounds[1]);
    var x2 = Math.min(targetRect[0] + targetRect[2],
                      rootBounds[0] + rootBounds[2]);
    var y2 = Math.min(targetRect[1] + targetRect[3],
                      rootBounds[1] + rootBounds[3]);
    var area = targetRect[2] * targetRect[3];
    var ratio = 0, intersectionRect = [0, 0, 0, 0];
    if (x2 > x1 && y2 > y1 && area > 0) {
      intersectionRect = [x1, y1, x2 - x1, y2 - y1];
      ratio = ((x2 - x1) * (y2 - y1)) / area;
    }
    return {
      targetRect: targetRect, rootBounds: rootBounds,
      intersectionRect: intersectionRect, ratio: ratio,
      isIntersecting: ratio > 0
    };
  }
  function dropIntersectionPending(id, target) {
    intersectionPending.forEach(function (batch) {
      if (batch.id !== id) return;
      batch.entries = target
        ? batch.entries.filter(function (e) {
            return e.target !== target;
          })
        : [];
    });
    intersectionPending = intersectionPending.filter(
      function (batch) { return batch.entries.length > 0; });
  }
  // Gather entries (the rendering-step half): queue crossings
  // + initial entries; returns true when a delivery task is
  // owed. timeMs is the computation timestamp entries carry.
  function gatherIntersection(timeMs) {
    if (timeMs === undefined) timeMs = performance.now();
    var queued = false;
    intersectionObservations.forEach(function (obs) {
      var geo = computeIntersection(obs);
      if (!geo) return;
      var active;
      if (!obs.last) {
        active = true;
      } else {
        active = obs.last.isIntersecting !== geo.isIntersecting ||
          obs.thresholds.some(function (t) {
            return (obs.last.ratio < t) !== (geo.ratio < t);
          });
      }
      if (!active) return;
      obs.last = { ratio: geo.ratio,
                   isIntersecting: geo.isIntersecting };
      var entry = {
        target: obs.target, time: timeMs,
        rootBounds: geo.rootBounds,
        boundingClientRect: geo.targetRect,
        intersectionRect: geo.intersectionRect,
        ratio: geo.ratio, isIntersecting: geo.isIntersecting
      };
      var batch = null;
      intersectionPending.forEach(function (b) {
        if (b.id === obs.id) batch = b;
      });
      if (!batch) {
        batch = { id: obs.id, entries: [] };
        intersectionPending.push(batch);
      }
      batch.entries.push(entry);
      queued = true;
    });
    intersectionPending.sort(function (a, b) {
      return intersectionOrder.indexOf(a.id) -
        intersectionOrder.indexOf(b.id);
    });
    return queued;
  }
  function deliverIntersection() {
    var batches = intersectionPending;
    intersectionPending = [];
    var errors = [];
    batches.forEach(function (batch) {
      var entry = intersectionObservers.get(batch.id);
      if (!entry) return;
      try {
        entry.cb.call(entry.instance,
          batch.entries.map(intersectionEntryToJs),
          entry.instance);
      } catch (e) {
        errors.push(errorMessage(e));
      }
    });
    return errors;
  }

  var IntersectionObserverCtor =
    function IntersectionObserver(cb, options) {
      markStageIjActive();
      // QuickJS's shim checks `this instanceof
      // IntersectionObserver`, which its sloppy global
      // `this` passes, so a plain call constructs (spec:
      // TypeError). Mirrored observably: construct and
      // return the observer either way.
      var self = (this instanceof IntersectionObserverCtor)
        ? this
        : Object.create(IntersectionObserverCtor.prototype);
      if (typeof cb !== "function") {
        throw new TypeError(
          "IntersectionObserver: callback is not a function");
      }
      var id = nextIntersectionId++;
      var opts = (options && typeof options === "object")
        ? options : {};
      var root = 0;
      if (opts.root !== null && opts.root !== undefined) {
        root = nodeHandleArg(opts.root);
        if (hNum(OP_NODE_TYPE, root) !== 1) {
          throw new TypeError(
            "IntersectionObserver: root is not an Element");
        }
      }
      var marginText = optString(opts, "rootMargin");
      var rootMargin = marginText === null
        ? { top: { px: 0 }, right: { px: 0 },
            bottom: { px: 0 }, left: { px: 0 } }
        : parseRootMargin(marginText);
      if (!rootMargin) {
        throw new TypeError(
          "IntersectionObserver: invalid rootMargin");
      }
      var thresholds = null;
      var rawThreshold = opts.threshold;
      if (typeof rawThreshold === "number") {
        thresholds = [rawThreshold];
      } else if (rawThreshold &&
                 typeof rawThreshold === "object" &&
                 typeof rawThreshold.length === "number") {
        thresholds = [];
        for (var i = 0; i < rawThreshold.length; i++) {
          if (typeof rawThreshold[i] !== "number") {
            thresholds = null;
            break;
          }
          thresholds.push(rawThreshold[i]);
        }
      }
      if (!thresholds) thresholds = [0];
      thresholds.forEach(function (t) {
        if (!(t >= 0 && t <= 1)) {
          throw new RangeError(
            "IntersectionObserver: threshold must be " +
            "between 0 and 1");
        }
      });
      thresholds.sort(function (a, b) { return a - b; });
      thresholds = thresholds.filter(function (t, i) {
        return i === 0 || t !== thresholds[i - 1];
      });
      intersectionOptions.set(id, {
        root: root, rootMargin: rootMargin,
        thresholds: thresholds
      });
      intersectionObservers.set(id, { cb: cb, instance: self });
      Object.defineProperty(self, "__pluto_id", { value: id });
      return self;
    };
  IntersectionObserverCtor.prototype.observe = function (target) {
    var id = observerIdOf(this, "IntersectionObserver");
    var handle = nodeHandleArg(target);
    if (hNum(OP_NODE_TYPE, handle) !== 1) {
      throw new TypeError(
        "IntersectionObserver.observe: target is not an " +
        "Element");
    }
    var opts = intersectionOptions.get(id) || {
      root: 0,
      rootMargin: { top: { px: 0 }, right: { px: 0 },
                    bottom: { px: 0 }, left: { px: 0 } },
      thresholds: [0]
    };
    intersectionObservations = intersectionObservations.filter(
      function (obs) {
        return !(obs.id === id && obs.target === handle);
      });
    intersectionObservations.push({
      id: id, target: handle, root: opts.root,
      rootMargin: opts.rootMargin,
      thresholds: opts.thresholds, last: null
    });
    if (intersectionOrder.indexOf(id) < 0) {
      intersectionOrder.push(id);
    }
  };
  IntersectionObserverCtor.prototype.unobserve =
    function (target) {
      var id = observerIdOf(this, "IntersectionObserver");
      var handle = nodeHandleArg(target);
      intersectionObservations = intersectionObservations.filter(
        function (obs) {
          return !(obs.id === id && obs.target === handle);
        });
      dropIntersectionPending(id, handle);
    };
  IntersectionObserverCtor.prototype.disconnect = function () {
    var id = observerIdOf(this, "IntersectionObserver");
    intersectionObservations = intersectionObservations.filter(
      function (obs) { return obs.id !== id; });
    dropIntersectionPending(id, 0);
  };
  IntersectionObserverCtor.prototype.takeRecords = function () {
    var id = observerIdOf(this, "IntersectionObserver");
    var out = [];
    intersectionPending = intersectionPending.filter(
      function (batch) {
        if (batch.id === id) {
          batch.entries.forEach(function (e) { out.push(e); });
          return false;
        }
        return true;
      });
    return out.map(intersectionEntryToJs);
  };

  // --- shadow DOM surface ---
  // Element.attachShadow / shadowRoot (QuickJS dom.rs record
  // 160, completed): mode/slotAssignment validation is WebIDL
  // (TypeError), a second attach or invalid host is the host's
  // NotSupportedError; delegatesFocus / clonable /
  // serializable / manual assignment are honoured.
  defMethod(ElementProto, "attachShadow", function (options) {
    markStageIjActive();
    var handle = handleOf(this);
    if (!options || typeof options !== "object") {
      throw new TypeError(
        "attachShadow requires an options object with a mode");
    }
    var mode = typeof options.mode === "string"
      ? options.mode : null;
    if (mode !== "open" && mode !== "closed") {
      throw new TypeError(
        "attachShadow mode must be \"open\" or \"closed\"");
    }
    var slotAssignment = options.slotAssignment === undefined
      ? "named" : options.slotAssignment;
    if (slotAssignment !== "named" &&
        slotAssignment !== "manual") {
      throw new TypeError(
        "attachShadow slotAssignment must be \"named\" or \"manual\"");
    }
    var encoded = mode +
      "|" + (options.delegatesFocus ? "1" : "0") +
      "|" + (options.clonable ? "1" : "0") +
      "|" + (options.serializable ? "1" : "0") +
      "|" + (slotAssignment === "manual" ? "1" : "0");
    var answer = shadowOp(handle, "attach", encoded);
    if (!answer || answer.error) {
      var name = answer ? answer.error : "TypeError";
      var message = answer ? answer.message
        : "the node is no longer in the document";
      if (name === "TypeError") throw new TypeError(message);
      throw domError(name, message);
    }
    mutationMaybe();
    return wrap(answer.handle);
  });
  defGetter(ElementProto, "shadowRoot", function () {
    var handle = softHandle(this);
    if (!handle) return null;
    var root = shadowOp(handle, "shadowRoot");
    if (!root) return null;
    return shadowOp(root, "shadowMode") === "open"
      ? wrap(root) : null;
  });
  // template content (Element.prototype in QuickJS: only
  // <template> has one, everything else reads null).
  defGetter(ElementProto, "content", function () {
    var handle = softHandle(this);
    if (!handle) return null;
    var tag = hStr(OP_TAG_NAME, handle);
    if (!tag || tag.toLowerCase() !== "template") return null;
    return wrap(shadowOp(handle, "templateContent") || 0);
  });
  // Fragment children/query surface is part 1; shadow roots
  // inherit it and add host/mode/innerHTML/getElementById/
  // activeElement (QuickJS install_shadow_root_methods):
  // focus inside this tree, retargeted to this tree's level.
  // elementFromPoint needs a hit-test host op the ABI does
  // not carry yet (document.elementFromPoint is likewise
  // absent in tok): absent, not faked (documented gap;
  // QuickJS has both).
  defGetter(ShadowRootProto, "host", function () {
    var handle = softHandle(this);
    return handle ? wrap(shadowHostHandle(handle)) : null;
  });
  defGetter(ShadowRootProto, "mode", function () {
    var handle = softHandle(this);
    return handle ? shadowOp(handle, "shadowMode") : null;
  });
  ["delegatesFocus", "clonable", "serializable",
   "slotAssignment"].forEach(function (name) {
    defGetter(ShadowRootProto, name, function () {
      var handle = softHandle(this);
      if (!handle) return null;
      var init = shadowOp(handle, "shadowOptions");
      return init ? init[name] : null;
    });
  });
  defGetter(ShadowRootProto, "activeElement", function () {
    var root = softHandle(this);
    if (!root) return null;
    var active = hNum(OP_ACTIVE_ELEMENT, 0);
    if (!(active > 0)) return null;
    var guard = 0;
    while (guard++ < 10000) {
      var treeRoot = treeRootHandle(active);
      if (treeRoot === root) return wrap(active);
      var hostH = shadowHostHandle(treeRoot);
      if (!hostH) return null;
      active = hostH;
    }
    return null;
  });
  defAccessor(ShadowRootProto, "innerHTML",
    function () {
      var handle = softHandle(this);
      return handle ? (hStr(OP_INNER_HTML, handle) || "") : "";
    },
    function (v) {
      var handle = handleOf(this);
      var oldChildren = childrenHandles(handle);
      if (hNum(OP_SET_INNER_HTML, handle, domString(v)) !== 1) {
        throw new TypeError(
          "the shadow root is no longer in the document");
      }
      oldChildren.forEach(function (kid) {
        ceRemovedHook(wrap(kid));
      });
      ceSubtreeHook(this, false);
      mutationMaybe();
    });
  defMethod(ShadowRootProto, "getElementById", function (id) {
    var root = handleOf(this);
    var wanted = domString(id);
    var stack = [root];
    while (stack.length > 0) {
      var cur = stack.pop();
      if (hStr(OP_GET_ATTRIBUTE, cur, "id") === wanted) {
        return wrap(cur);
      }
      var kids = childrenHandles(cur);
      for (var i = kids.length - 1; i >= 0; i--) {
        stack.push(kids[i]);
      }
    }
    return null;
  });
  // HTMLSlotElement: name reflection is a plain attribute
  // accessor in QuickJS; assignedNodes/assignedElements read
  // the host assignment; assign() is manual assignment.
  var SlotProto = tagProtos.HTMLSlotElement;
  if (SlotProto) {
    defAccessor(SlotProto, "name",
      function () {
        var handle = softHandle(this);
        return handle
          ? (hStr(OP_GET_ATTRIBUTE, handle, "name") || "") : "";
      },
      function (v) {
        var handle = handleOf(this);
        var text = domString(v);
        var old = hStr(OP_GET_ATTRIBUTE, handle, "name");
        if (hNum(1017, handle, "name", text) !== 1) {
          throw new TypeError(
            "the element is no longer in the document");
        }
        var hook = globalThis.__plutoCeAttribute;
        if (typeof hook === "function") {
          hook(handle, "name", old, text);
        }
        mutationMaybe();
      });
    [["assignedNodes", false],
     ["assignedElements", true]].forEach(function (pair) {
      defMethod(SlotProto, pair[0], function (options) {
        var handle = handleOf(this);
        var flatten = !!(options &&
                         typeof options === "object" &&
                         options.flatten === true);
        var handles = shadowOp(handle, "assignedNodes",
                               flatten ? "1" : "0") || [];
        if (pair[1]) {
          handles = handles.filter(function (h) {
            return hNum(OP_NODE_TYPE, h) === 1;
          });
        }
        return handles.map(function (h) { return wrap(h); });
      });
    });
    defMethod(SlotProto, "assign", function () {
      var handle = handleOf(this);
      var handles = [];
      for (var i = 0; i < arguments.length; i++) {
        handles.push(handleOf(arguments[i]));
      }
      var answer = shadowOp(handle, "assign", handles.join(","));
      if (!answer || answer.error) {
        throw domError(answer ? answer.error : "NotSupportedError",
          answer ? answer.message
            : "the operation is not supported");
      }
      mutationMaybe();
    });
  }

  // --- custom elements ---
  // The registry shim mirrors bindings/custom_elements.rs
  // (definitions/waiters/states/reaction queue in a closure;
  // reactions queued, never re-entrant mid-mutation; a
  // throwing constructor/callback is reported via
  // console.error and never breaks the triggering operation;
  // a failed upgrade is not retried). Two tok-js adaptations:
  // no new.target, and class super() ignores the base
  // constructor's return, so HTMLElement construction finds
  // the definition from `this`'s prototype chain and
  // transplants the element wrapper onto `this` (see
  // transplantWrapper in part 1). Parser-inserted elements
  // are caught by the sweep the realm runs around tasks
  // (__plutoCeSweep), expanding into shadow trees the light
  // walk cannot see.
  var ceDefinitions = new Map(); // name -> {name, ctor, observed}
  var ceWaiters = new Map(); // name -> [resolve]
  var ceStates = new Map(); // element -> upgrade state
  var ceQueue = []; // pending reactions
  var cePendingConstruction = []; // {el, name}
  var ceFlushing = false;
  var ceSuppressCreateUpgrade = 0;
  var CE_RESERVED = ["annotation-xml", "color-profile",
    "font-face", "font-face-src", "font-face-uri",
    "font-face-format", "font-face-name", "missing-glyph"];
  var CE_NAME_RE = /^[a-z][0-9a-z._\u00b7\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u037d\u037f-\u1fff\u200c-\u200d\u203f-\u2040\u2070-\u218f\u2c00-\u2fef\u3001-\ud7ff\uf900-\ufdcf\ufdf0-\ufffd-]*-[0-9a-z._\u00b7\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u037d\u037f-\u1fff\u200c-\u200d\u203f-\u2040\u2070-\u218f\u2c00-\u2fef\u3001-\ud7ff\uf900-\ufdcf\ufdf0-\ufffd-]*$/;
  function ceIsValidName(name) {
    return CE_NAME_RE.test(name) &&
      CE_RESERVED.indexOf(name) < 0;
  }
  function ceSyntaxError(name) {
    return domError("SyntaxError",
      "'" + name + "' is not a valid custom element name");
  }
  function ceReport(e) {
    try {
      console.error(e && e.name
        ? e.name + ": " + e.message : String(e));
    } catch (ignored) { /* keep going */ }
  }
  function ceDefinitionFor(el) {
    if (!el || el.nodeType !== 1) return undefined;
    var ns = el.namespaceURI;
    if (ns !== null && ns !== "http://www.w3.org/1999/xhtml") {
      return undefined;
    }
    return ceDefinitions.get(el.tagName.toLowerCase());
  }
  function ceStateFor(el, def) {
    var st = ceStates.get(el);
    if (!st) {
      st = { el: el, name: def.name, upgraded: false,
             failed: false, constructing: false,
             connected: false, attrs: new Map() };
      ceStates.set(el, st);
    }
    return st;
  }
  function ceFlush() {
    if (ceFlushing) return;
    ceFlushing = true;
    try {
      while (ceQueue.length > 0) {
        var r = ceQueue.shift();
        try {
          if (r.kind === "attribute") {
            var acb = r.el.attributeChangedCallback;
            if (typeof acb === "function") {
              acb.call(r.el, r.name, r.oldValue, r.newValue);
            }
          } else {
            var cb = r.el[r.kind + "Callback"];
            if (typeof cb === "function") cb.call(r.el);
          }
        } catch (e) { ceReport(e); }
      }
    } finally { ceFlushing = false; }
  }
  function ceUpgrade(el) {
    var def = ceDefinitionFor(el);
    if (!def) return false;
    var st = ceStateFor(el, def);
    if (st.upgraded) return true;
    if (st.failed || st.constructing) return false;
    st.constructing = true;
    cePendingConstruction.push({ el: el, name: def.name });
    var result = null;
    try {
      result = Reflect.construct(def.ctor, [], def.ctor);
      if (!result || softHandle(result) !== softHandle(el)) {
        throw new TypeError(
          "custom element constructor for " + def.name +
          " did not return the element (did it call super()?)");
      }
      st.upgraded = true;
      if (result !== el) {
        // The constructor's `this` is the wrapper now; move
        // the upgrade state onto it.
        ceStates.delete(el);
        st.el = result;
        ceStates.set(result, st);
        el = result;
      }
    } catch (e) {
      st.failed = true;
      // super() may already have transplanted the wrapper
      // before the constructor threw: key the failed state
      // by the current wrapper so sweeps do not retry.
      var current = wrap(softHandle(el));
      if (current && current !== el) {
        ceStates.delete(el);
        st.el = current;
        ceStates.set(current, st);
      }
      ceReport(e);
    } finally {
      for (var i = cePendingConstruction.length - 1; i >= 0; i--) {
        if (cePendingConstruction[i].name === def.name) {
          cePendingConstruction.splice(i, 1);
          break;
        }
      }
      st.constructing = false;
    }
    if (st.upgraded) {
      def.observed.forEach(function (attr) {
        var v = el.getAttribute(attr);
        st.attrs.set(attr, v);
        if (v !== null) {
          ceQueue.push({ kind: "attribute", el: el, name: attr,
                         oldValue: null, newValue: v });
        }
      });
      if (el.isConnected && !st.connected) {
        st.connected = true;
        ceQueue.push({ kind: "connected", el: el });
      }
    }
    return st.upgraded;
  }
  function ceSyncElement(el, wasConnected) {
    var def = ceDefinitionFor(el);
    if (!def) return;
    var st = ceStates.get(el);
    if (!st || (!st.upgraded && !st.failed && !st.constructing)) {
      ceUpgrade(el);
      return;
    }
    if (!st.upgraded) return;
    var now = el.isConnected;
    if (wasConnected && st.connected && now) {
      ceQueue.push({ kind: "disconnected", el: el });
      ceQueue.push({ kind: "connected", el: el });
    } else if (now && !st.connected) {
      st.connected = true;
      ceQueue.push({ kind: "connected", el: el });
    } else if (!now && st.connected) {
      st.connected = false;
      ceQueue.push({ kind: "disconnected", el: el });
    }
  }
  function ceWalk(root, fn) {
    var stack = [root];
    while (stack.length > 0) {
      var node = stack.pop();
      if (!node) continue;
      fn(node);
      var kids = node.childNodes;
      if (kids) {
        for (var i = kids.length - 1; i >= 0; i--) {
          stack.push(kids[i]);
        }
      }
    }
  }
  function ceSyncSubtree(root, wasConnected) {
    ceWalk(root, function (node) {
      if (node.nodeType === 1) ceSyncElement(node, wasConnected);
    });
  }
  // Shadow roots in a subtree (light walk + shadow children),
  // for the sweep/hooks: custom elements inside a shadow
  // tree upgrade and connect/disconnect with their host.
  function ceShadowRootsIn(rootHandle) {
    var roots = [];
    var stack = [rootHandle];
    while (stack.length > 0) {
      var cur = stack.pop();
      var shadow = shadowOp(cur, "shadowRoot");
      if (shadow) {
        roots.push(shadow);
        childrenHandles(shadow).forEach(function (kid) {
          stack.push(kid);
        });
      }
      childrenHandles(cur).forEach(function (kid) {
        stack.push(kid);
      });
    }
    return roots;
  }
  function ceDefine(name, ctor, options) {
    markStageIjActive();
    name = String(name);
    if (!ceIsValidName(name)) throw ceSyntaxError(name);
    if (typeof ctor !== "function" ||
        typeof ctor.prototype !== "object" ||
        ctor.prototype === null) {
      throw new TypeError(
        "custom element constructor is not a constructor");
    }
    if (options !== undefined && options !== null &&
        options.extends !== undefined) {
      throw domError("NotSupportedError",
        "customized built-in elements (extends) are not " +
        "supported yet");
    }
    if (ceDefinitions.has(name)) {
      throw domError("NotSupportedError",
        "the name '" + name + "' has already been used with " +
        "this registry");
    }
    var duplicate = false;
    ceDefinitions.forEach(function (def) {
      if (def.ctor === ctor) duplicate = true;
    });
    if (duplicate) {
      throw domError("NotSupportedError",
        "this constructor has already been used with this " +
        "registry");
    }
    var observed = [];
    var declared = ctor.observedAttributes;
    if (declared !== undefined && declared !== null) {
      observed = Array.from(declared, function (a) {
        return String(a).toLowerCase();
      });
    }
    ceDefinitions.set(name,
      { name: name, ctor: ctor, observed: observed });
    var waiting = ceWaiters.get(name);
    if (waiting) {
      ceWaiters.delete(name);
      waiting.forEach(function (resolve) { resolve(ctor); });
    }
    if (globalThis.document) {
      ceSyncSubtree(globalThis.document, false);
    }
    ceFlush();
  }
  var CustomElementRegistryCtor =
    function CustomElementRegistry() {
      throw new TypeError("Illegal constructor");
    };
  function ceRegistryThis(self) {
    if (self !== ceRegistryInstance) {
      throw new TypeError("Illegal invocation");
    }
  }
  CustomElementRegistryCtor.prototype.define =
    function (name, ctor, options) {
      ceRegistryThis(this);
      ceDefine(name, ctor, options);
    };
  CustomElementRegistryCtor.prototype.get = function (name) {
    ceRegistryThis(this);
    var def = ceDefinitions.get(String(name));
    return def ? def.ctor : undefined;
  };
  CustomElementRegistryCtor.prototype.getName = function (ctor) {
    ceRegistryThis(this);
    var found = null;
    ceDefinitions.forEach(function (def) {
      if (def.ctor === ctor) found = def.name;
    });
    return found;
  };
  CustomElementRegistryCtor.prototype.whenDefined =
    function (name) {
      ceRegistryThis(this);
      name = String(name);
      if (!ceIsValidName(name)) {
        return Promise.reject(ceSyntaxError(name));
      }
      var def = ceDefinitions.get(name);
      if (def) return Promise.resolve(def.ctor);
      return new Promise(function (resolve) {
        var list = ceWaiters.get(name) || [];
        list.push(resolve);
        ceWaiters.set(name, list);
      });
    };
  CustomElementRegistryCtor.prototype.upgrade = function (root) {
    ceRegistryThis(this);
    if (!root || typeof root !== "object" ||
        typeof root.nodeType !== "number") {
      throw new TypeError("upgrade root is not a Node");
    }
    ceSyncSubtree(root, false);
    ceFlush();
  };
  var ceRegistryInstance =
    Object.create(CustomElementRegistryCtor.prototype);

  // The construction-aware HTMLElement (see the adaptation
  // note above): pending upgrade transplants the existing
  // element onto `this`; direct construction finds the
  // definition whose prototype is in `this`'s chain and
  // creates the element; everything else is the old
  // Illegal constructor.
  function HTMLElementShim() {
    if (!this || this === globalThis ||
        typeof this !== "object") {
      throw new TypeError("Illegal constructor");
    }
    var pending = cePendingConstruction[
      cePendingConstruction.length - 1];
    if (pending) {
      transplantWrapper(pending.el, this);
      return this;
    }
    var proto = Object.getPrototypeOf(this);
    var found = null;
    while (proto && !found) {
      ceDefinitions.forEach(function (def) {
        if (def.ctor.prototype === proto) found = def;
      });
      proto = Object.getPrototypeOf(proto);
    }
    if (found) {
      ceSuppressCreateUpgrade++;
      var el;
      try {
        el = globalThis.document.createElement(found.name);
      } finally {
        ceSuppressCreateUpgrade--;
      }
      transplantWrapper(el, this);
      var st = ceStateFor(this, found);
      st.upgraded = true;
      found.observed.forEach(function (attr) {
        st.attrs.set(attr, null);
      });
      return this;
    }
    throw new TypeError("Illegal constructor");
  }
  HTMLElementShim.prototype = S.HTMLElementProto;
  Object.defineProperty(HTMLElementShim, "name",
    { value: "HTMLElement" });

  // Hooks for the part-1 mutation sites + realm entry points.
  function ceCreated(el) {
    if (ceDefinitions.size === 0 ||
        ceSuppressCreateUpgrade > 0) return null;
    if (ceDefinitionFor(el)) {
      ceUpgrade(el);
      ceFlush();
      return wrap(softHandle(el));
    }
    return null;
  }
  function ceSubtree(root, wasConnected) {
    if (ceDefinitions.size === 0 || !root) return;
    ceSyncSubtree(root, !!wasConnected);
    var handle = softHandle(root);
    if (handle) {
      ceShadowRootsIn(handle).forEach(function (shadow) {
        var el = wrap(shadow);
        if (el) ceSyncSubtree(el, !!wasConnected);
      });
    }
    ceFlush();
  }
  function ceRemoved(root) {
    if (ceDefinitions.size === 0 || !root) return;
    function visit(treeRoot) {
      ceWalk(treeRoot, function (node) {
        if (node.nodeType !== 1) return;
        var st = ceStates.get(node);
        if (st && st.upgraded && st.connected &&
            !node.isConnected) {
          st.connected = false;
          ceQueue.push({ kind: "disconnected", el: node });
        }
      });
    }
    visit(root);
    var handle = softHandle(root);
    if (handle) {
      ceShadowRootsIn(handle).forEach(function (shadow) {
        var el = wrap(shadow);
        if (el) visit(el);
      });
    }
    ceFlush();
  }
  function ceAttribute(handle, name, oldValue, newValue) {
    if (ceDefinitions.size === 0 || oldValue === newValue) return;
    var el = wrap(handle);
    if (!el) return;
    var st = ceStates.get(el);
    if (!st || !st.upgraded) return;
    var def = ceDefinitions.get(st.name);
    if (!def || def.observed.indexOf(name) < 0) return;
    st.attrs.set(name, newValue);
    ceQueue.push({ kind: "attribute", el: el, name: name,
                   oldValue: oldValue, newValue: newValue });
    ceFlush();
  }
  function ceSweep() {
    if (ceDefinitions.size === 0) return;
    if (globalThis.document) {
      ceSyncSubtree(globalThis.document, false);
      var docHandle = softHandle(globalThis.document);
      if (docHandle) {
        ceShadowRootsIn(docHandle).forEach(function (shadow) {
          var el = wrap(shadow);
          if (el) ceSyncSubtree(el, false);
        });
      }
    }
    ceStates.forEach(function (st) {
      if (!st.upgraded) return;
      var el = st.el;
      try {
        if (st.connected && !el.isConnected) {
          st.connected = false;
          ceQueue.push({ kind: "disconnected", el: el });
        }
        var def = ceDefinitions.get(st.name);
        if (def) {
          def.observed.forEach(function (attr) {
            var v = el.getAttribute(attr);
            if (v !== st.attrs.get(attr)) {
              var oldValue = st.attrs.get(attr);
              st.attrs.set(attr, v);
              ceQueue.push({ kind: "attribute", el: el,
                             name: attr, oldValue: oldValue,
                             newValue: v });
            }
          });
        }
      } catch (e) { /* stale wrapper: nothing to notify */ }
    });
    ceFlush();
  }

  Object.defineProperties(globalThis, {
    MutationObserver: { writable: true, configurable: true,
      value: MutationObserverCtor },
    ResizeObserver: { writable: true, configurable: true,
      value: ResizeObserverCtor },
    IntersectionObserver: { writable: true, configurable: true,
      value: IntersectionObserverCtor },
    CustomElementRegistry: { writable: true, configurable: true,
      value: CustomElementRegistryCtor },
    customElements: { writable: true, configurable: true,
      value: ceRegistryInstance },
    HTMLElement: { writable: true, configurable: true,
      value: HTMLElementShim }
  });
  // Host/realm entry points + part-1 hooks (non-enumerable).
  Object.defineProperties(globalThis, {
    __plutoMutationMaybe: { writable: true, configurable: true,
      value: scheduleMutationDelivery },
    __plutoDeliverMutations: { writable: true, configurable: true,
      value: function () {
        return JSON.stringify(deliverMutations(false));
      } },
    // Realm microtask checkpoint in one host eval (each eval
    // bump-allocates tok-js pool space): CE sweep, then
    // slotchange + mutation delivery.
    __plutoCheckpoint: { writable: true, configurable: true,
      value: function () {
        ceSweep();
        return JSON.stringify(deliverMutations(false));
      } },
    __plutoRunResizeObservers: {
      writable: true, configurable: true,
      value: function () {
        return JSON.stringify(runResizeObservers());
      } },
    __plutoGatherIntersection: {
      writable: true, configurable: true,
      value: function (timeMs) {
        return gatherIntersection(
          timeMs === undefined ? performance.now()
                               : Number(timeMs) || 0);
      } },
    __plutoDeliverIntersection: {
      writable: true, configurable: true,
      value: function () {
        return JSON.stringify(deliverIntersection());
      } },
    __plutoCeCreated: { writable: true, configurable: true,
      value: ceCreated },
    __plutoCeSubtree: { writable: true, configurable: true,
      value: ceSubtree },
    __plutoCeRemoved: { writable: true, configurable: true,
      value: ceRemoved },
    __plutoCeAttribute: { writable: true, configurable: true,
      value: ceAttribute },
    __plutoCeSweep: { writable: true, configurable: true,
      value: ceSweep },
    // Test/realm reset (one realm per process; a navigated
    // document would get a fresh registry): clears observer
    // registries, CE definitions/states and pending queues.
    // Host-side mutation registrations are disconnected too.
    __plutoResetObserversCe: {
      writable: true, configurable: true,
      value: function () {
        mutationObservers.forEach(function (_entry, id) {
          observerOp(0, "mutationDisconnect", { id: id });
        });
        mutationObservers.clear();
        resizeObservers.clear();
        resizeObservations = [];
        resizeOrder = [];
        intersectionObservers.clear();
        intersectionOptions.clear();
        intersectionObservations = [];
        intersectionOrder = [];
        intersectionPending = [];
        ceDefinitions.clear();
        ceWaiters.clear();
        ceStates.clear();
        ceQueue = [];
        cePendingConstruction = [];
        globalThis.event = undefined;
        globalThis.onerror = null;
        return globalThis.__plutoTakeEventErrors
          ? JSON.stringify(globalThis.__plutoTakeEventErrors())
          : "[]";
      } }
  });
})();

// === PRELUDE PART 5 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  // Part 6 (stage L) deletes the stash; part 5 keeps it.
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter;
  var dispatchCore = S.dispatchCore, EventCtor = S.EventCtor;
  var DocumentProto = S.DocumentProto;
  var wrap = S.wrap, handleOf = S.handleOf;
  var parentHandle = S.parentHandle;
  var childrenHandles = S.childrenHandles;
  var checkStatus = S.checkStatus;
  var mutationMaybe = S.mutationMaybe;
  var requireHost = S.requireHost;

  // --- DOM stage K: Range / Selection (no new op) ---
  // Semantics mirror bindings/range.rs over the stage-A tree
  // ops: boundaries are (handle, UTF-16 offset) pairs kept in
  // JS (QuickJS keeps them in BindingState), ranges are not
  // live (a boundary whose node leaves the tree goes stale
  // and touching it throws TypeError), getClientRects /
  // getBoundingClientRect report the union of border boxes
  // of nodes in the range (geometry op 1051), and the
  // Selection is a singleton with anchor/focus + primary/
  // extra ranges. Contents surgery uses raw host tree ops,
  // not the JS Node methods, exactly like the QuickJS
  // binding drives DomHost directly (no custom-element
  // reactions from range surgery on either engine; mutation
  // records still queue host-side and delivery is scheduled).
  // Tok-only spec surface QuickJS lacks (pinned tok-only):
  // Range.intersectsNode / comparePoint / isPointInRange /
  // createContextualFragment, selectionchange (fired async,
  // coalesced, on document), Selection.empty/setPosition/
  // modify (modify: move/extend by character/word/line/
  // document granularity over text), TreeWalker/NodeIterator/
  // NodeFilter (document.createTreeWalker/createNodeIterator).
  var OP_DOCUMENT_NODE = 1002, OP_NODE_TYPE = 1008,
      OP_TEXT_CONTENT = 1012, OP_CHARACTER_DATA = 1014,
      OP_SET_CHARACTER_DATA = 1015, OP_CREATE_ELEMENT = 1021,
      OP_CREATE_TEXT = 1022, OP_CREATE_FRAGMENT = 1024,
      OP_APPEND_CHILD = 1025, OP_INSERT_BEFORE = 1026,
      OP_REMOVE_CHILD = 1027, OP_SET_INNER_HTML = 1034,
      OP_CLONE_NODE = 1035, OP_GEOMETRY = 1051;

  function softHandle(obj) {
    try { var h = handleOf(obj); return h; } catch (e) { return 0; }
  }
  function nodeTypeOf(handle) {
    var t = hNum(OP_NODE_TYPE, handle);
    return t < 0 ? null : t;
  }
  function charDataOf(handle) {
    return hStr(OP_CHARACTER_DATA, handle) || "";
  }
  function isCharData(t) { return t === 3 || t === 8; }
  function isBoundaryNode(t) {
    return t === 1 || t === 3 || t === 8 || t === 9 || t === 11;
  }
  // JS strings are UTF-16 in tok-js as in browsers, so
  // string length/slice are already UTF-16 code-unit ops.
  function nodeLength(handle) {
    var t = nodeTypeOf(handle);
    if (t === null) return null;
    if (isCharData(t)) return charDataOf(handle).length;
    if (t === 1 || t === 9 || t === 11) {
      return childrenHandles(handle).length;
    }
    return null;
  }
  function childIndex(parent, child) {
    return childrenHandles(parent).indexOf(child);
  }
  function ancestorChain(handle) {
    var chain = [handle];
    var cur = parentHandle(handle), guard = 0;
    while (cur && guard++ < 10000) {
      chain.push(cur);
      cur = parentHandle(cur);
    }
    return chain;
  }
  // Err strings mirror range.rs validate_boundary mapping.
  function validateBoundary(handle, offset) {
    var t = nodeTypeOf(handle);
    if (t === null) return "stale";
    if (!isBoundaryNode(t)) return "type";
    var len = nodeLength(handle) || 0;
    if (offset > len) return "size";
    return null;
  }
  function boundaryError(err) {
    if (err === "type") {
      return domError("InvalidNodeTypeError",
        "the node cannot be a range boundary");
    }
    if (err === "size") {
      return domError("IndexSizeError",
        "the offset is outside the node");
    }
    return new TypeError("the node is no longer in the document");
  }
  function compareBoundaries(a, b) {
    if (a.handle === b.handle) {
      return a.offset < b.offset ? -1
        : a.offset > b.offset ? 1 : 0;
    }
    var ca = ancestorChain(a.handle);
    var cb = ancestorChain(b.handle);
    if (ca[ca.length - 1] !== cb[cb.length - 1]) return null;
    var idx = cb.indexOf(a.handle);
    if (idx >= 0) {
      var ci = childIndex(a.handle, cb[idx - 1]);
      return a.offset <= ci ? -1 : 1;
    }
    idx = ca.indexOf(b.handle);
    if (idx >= 0) {
      var cj = childIndex(b.handle, ca[idx - 1]);
      return b.offset <= cj ? 1 : -1;
    }
    var common = null;
    for (var i = 0; i < ca.length; i++) {
      if (cb.indexOf(ca[i]) >= 0) { common = ca[i]; break; }
    }
    if (!common) return null;
    var childA = ca[ca.indexOf(common) - 1];
    var childB = cb[cb.indexOf(common) - 1];
    var ia = childIndex(common, childA);
    var ib = childIndex(common, childB);
    return ia < ib ? -1 : ia > ib ? 1 : 0;
  }
  function commonAncestor(a, b) {
    var ca = ancestorChain(a);
    var cb = ancestorChain(b);
    for (var i = 0; i < ca.length; i++) {
      if (cb.indexOf(ca[i]) >= 0) return ca[i];
    }
    return 0;
  }
  function textNodesInDocOrder(root) {
    var out = [];
    var stack = [root];
    while (stack.length > 0) {
      var cur = stack.pop();
      if (nodeTypeOf(cur) === 3) out.push(cur);
      var kids = childrenHandles(cur);
      for (var i = kids.length - 1; i >= 0; i--) {
        stack.push(kids[i]);
      }
    }
    return out;
  }
  function textNodesInRange(start, end) {
    var doc = hNum(OP_DOCUMENT_NODE, 0);
    if (!doc) return [];
    var out = [];
    var texts = textNodesInDocOrder(doc);
    for (var i = 0; i < texts.length; i++) {
      var t = texts[i];
      var len = nodeLength(t) || 0;
      if (compareBoundaries({ handle: t, offset: len }, start) !== 1) {
        continue;
      }
      if (compareBoundaries({ handle: t, offset: 0 }, end) !== -1) {
        break;
      }
      var s = t === start.handle ? start.offset : 0;
      var e = t === end.handle ? end.offset : len;
      if (s < e) out.push({ handle: t, start: s, end: e });
    }
    return out;
  }
  function rangeText(start, end) {
    var out = "";
    textNodesInRange(start, end).forEach(function (part) {
      out += charDataOf(part.handle).slice(part.start, part.end);
    });
    return out;
  }
  function hostAppend(parent, child) {
    checkStatus(hNum(OP_APPEND_CHILD, parent, String(child)));
  }
  function hostInsert(parent, child, sibling) {
    checkStatus(hNum(OP_INSERT_BEFORE, parent, String(child),
                     String(sibling || 0)));
  }
  function hostRemove(parent, child) {
    checkStatus(hNum(OP_REMOVE_CHILD, parent, String(child)));
  }
  function cloneInto(node, start, end, out) {
    var kids = childrenHandles(node);
    for (var i = 0; i < kids.length; i++) {
      var child = kids[i];
      var len = nodeLength(child) || 0;
      if (compareBoundaries({ handle: child, offset: len },
                            start) !== 1) continue;
      if (compareBoundaries({ handle: child, offset: 0 },
                            end) !== -1) break;
      var t = nodeTypeOf(child) || 0;
      if (t === 10) continue;
      if (isCharData(t)) {
        var s = child === start.handle ? start.offset : 0;
        var e = child === end.handle ? end.offset : len;
        if (s < e) {
          var slice = charDataOf(child).slice(s, e);
          var tn = hNum(OP_CREATE_TEXT, 0, slice);
          if (!tn) throw new TypeError("could not create a text node");
          hostAppend(out, tn);
        }
      } else if (compareBoundaries({ handle: child, offset: 0 },
                                   start) !== -1 &&
                 compareBoundaries({ handle: child, offset: len },
                                   end) !== 1) {
        var cloned = hNum(OP_CLONE_NODE, child, "1");
        if (!cloned) throw new TypeError("could not clone node");
        hostAppend(out, cloned);
      } else {
        var shallow = hNum(OP_CLONE_NODE, child, "0");
        if (!shallow) throw new TypeError("could not clone node");
        cloneInto(child, start, end, shallow);
        hostAppend(out, shallow);
      }
    }
  }
  function cloneContents(start, end) {
    var frag = hNum(OP_CREATE_FRAGMENT, 0);
    if (!frag) throw new TypeError("could not create a fragment");
    if (start.handle === end.handle &&
        start.offset === end.offset) return frag;
    if (start.handle === end.handle &&
        isCharData(nodeTypeOf(start.handle) || 0)) {
      var slice = charDataOf(start.handle)
        .slice(start.offset, end.offset);
      var tn = hNum(OP_CREATE_TEXT, 0, slice);
      if (!tn) throw new TypeError("could not create a text node");
      hostAppend(frag, tn);
      return frag;
    }
    var ca = commonAncestor(start.handle, end.handle);
    if (ca) cloneInto(ca, start, end, frag);
    return frag;
  }
  function deleteInto(node, start, end) {
    var kids = childrenHandles(node);
    for (var i = 0; i < kids.length; i++) {
      var child = kids[i];
      var len = nodeLength(child) || 0;
      if (compareBoundaries({ handle: child, offset: len },
                            start) !== 1) continue;
      if (compareBoundaries({ handle: child, offset: 0 },
                            end) !== -1) break;
      var t = nodeTypeOf(child) || 0;
      if (isCharData(t)) {
        if (child === start.handle) {
          hNum(OP_SET_CHARACTER_DATA, child,
               charDataOf(child).slice(0, start.offset));
        } else if (child === end.handle) {
          hNum(OP_SET_CHARACTER_DATA, child,
               charDataOf(child).slice(end.offset));
        } else {
          hostRemove(node, child);
        }
      } else if (compareBoundaries({ handle: child, offset: 0 },
                                   start) !== -1 &&
                 compareBoundaries({ handle: child, offset: len },
                                   end) !== 1) {
        hostRemove(node, child);
      } else {
        deleteInto(child, start, end);
      }
    }
  }
  function deleteContents(start, end) {
    if (start.handle === end.handle &&
        start.offset === end.offset) return;
    if (start.handle === end.handle &&
        isCharData(nodeTypeOf(start.handle) || 0)) {
      var data = charDataOf(start.handle);
      hNum(OP_SET_CHARACTER_DATA, start.handle,
           data.slice(0, start.offset) + data.slice(end.offset));
      return;
    }
    var ca = commonAncestor(start.handle, end.handle);
    if (ca) deleteInto(ca, start, end);
  }
  function splitText(handle, offset) {
    var data = charDataOf(handle);
    var tail = hNum(OP_CREATE_TEXT, 0, data.slice(offset));
    if (!tail) throw new TypeError("could not create a text node");
    hNum(OP_SET_CHARACTER_DATA, handle, data.slice(0, offset));
    var parent = parentHandle(handle);
    if (!parent) throw new TypeError("text node has no parent");
    var kids = childrenHandles(parent);
    var pos = kids.indexOf(handle);
    hostInsert(parent, tail, kids[pos + 1] || 0);
    return tail;
  }
  function insertNodeAt(boundary, node) {
    var parent, reference;
    if (isCharData(nodeTypeOf(boundary.handle) || 0)) {
      var len = nodeLength(boundary.handle) || 0;
      if (boundary.offset > 0 && boundary.offset < len) {
        reference = splitText(boundary.handle, boundary.offset);
        parent = parentHandle(boundary.handle);
      } else if (boundary.offset === 0) {
        parent = parentHandle(boundary.handle);
        if (!parent) throw new TypeError("text node has no parent");
        reference = boundary.handle;
      } else {
        parent = parentHandle(boundary.handle);
        if (!parent) throw new TypeError("text node has no parent");
        var kids = childrenHandles(parent);
        reference = kids[kids.indexOf(boundary.handle) + 1] || 0;
      }
    } else {
      parent = boundary.handle;
      reference = childrenHandles(parent)[boundary.offset] || 0;
    }
    if (nodeTypeOf(node) === 11) {
      childrenHandles(node).forEach(function (kid) {
        hostInsert(parent, kid, reference);
      });
    } else {
      hostInsert(parent, node, reference);
    }
  }
  function partiallySelectedNonText(start, end) {
    var caStart = ancestorChain(start.handle);
    var caEnd = ancestorChain(end.handle);
    var i, a;
    for (i = 1; i < caStart.length; i++) {
      a = caStart[i];
      if (caEnd.indexOf(a) < 0 && nodeTypeOf(a) !== 3) return a;
    }
    for (i = 1; i < caEnd.length; i++) {
      a = caEnd[i];
      if (caStart.indexOf(a) < 0 && nodeTypeOf(a) !== 3) return a;
    }
    return 0;
  }
  // WebIDL unsigned long offset (range.rs to_offset): only
  // numbers coerce, NaN -> 0, negatives wrap mod 2^32.
  function toOffset(value) {
    if (typeof value !== "number" || isNaN(value)) return 0;
    if (value < 0) {
      var wrapped = Math.trunc(value) % 4294967296;
      return wrapped < 0 ? wrapped + 4294967296 : wrapped;
    }
    return Math.trunc(value) % 4294967296;
  }
  function rangeNodeArg(value) {
    if (!value || typeof value !== "object" ||
        !softHandle(value)) {
      throw new TypeError("argument is not a Node");
    }
    return softHandle(value);
  }

  // --- Range ---
  var RangeProto = {};
  Object.defineProperty(RangeProto, Symbol.toStringTag,
    { value: "Range", configurable: true });
  var rangeData = new WeakMap(); // range obj -> {start, end}
  function rangeOf(self) {
    var data = (self && typeof self === "object")
      ? rangeData.get(self) : undefined;
    if (!data) {
      throw new TypeError("called on a non-Range object");
    }
    return data;
  }
  function makeRange(start, end) {
    var obj = Object.create(RangeProto);
    rangeData.set(obj, { start: start, end: end });
    return obj;
  }
  function newRange() {
    requireHost();
    var doc = hNum(OP_DOCUMENT_NODE, 0);
    if (!doc) throw new TypeError("host has no document node");
    return makeRange({ handle: doc, offset: 0 },
                     { handle: doc, offset: 0 });
  }
  function setBoundary(data, isStart, handle, offset) {
    var err = validateBoundary(handle, offset);
    if (err) throw boundaryError(err);
    if (isStart) {
      data.start = { handle: handle, offset: offset };
      if (compareBoundaries(data.start, data.end) === 1) {
        data.end = data.start;
      }
    } else {
      data.end = { handle: handle, offset: offset };
      if (compareBoundaries(data.end, data.start) === -1) {
        data.start = data.end;
      }
    }
  }
  [["startContainer", true, true], ["startOffset", true, false],
   ["endContainer", false, true], ["endOffset", false, false]
  ].forEach(function (spec) {
    defGetter(RangeProto, spec[0], function () {
      var data = rangeOf(this);
      var boundary = spec[1] ? data.start : data.end;
      if (!spec[2]) return boundary.offset;
      if (nodeTypeOf(boundary.handle) === null) {
        throw new TypeError(
          "the boundary node is no longer in the document");
      }
      return wrap(boundary.handle);
    });
  });
  defGetter(RangeProto, "collapsed", function () {
    var data = rangeOf(this);
    return data.start.handle === data.end.handle &&
      data.start.offset === data.end.offset;
  });
  defGetter(RangeProto, "commonAncestorContainer", function () {
    var data = rangeOf(this);
    var ca = commonAncestor(data.start.handle, data.end.handle);
    return ca ? wrap(ca) : null;
  });
  [["setStart", true], ["setEnd", false]].forEach(function (spec) {
    defMethod(RangeProto, spec[0], function (node, offset) {
      var data = rangeOf(this);
      var handle = rangeNodeArg(node);
      setBoundary(data, spec[1], handle, toOffset(offset));
    });
  });
  [["setStartBefore", true, false], ["setStartAfter", true, true],
   ["setEndBefore", false, false], ["setEndAfter", false, true]
  ].forEach(function (spec) {
    defMethod(RangeProto, spec[0], function (node) {
      var data = rangeOf(this);
      var handle = rangeNodeArg(node);
      if (nodeTypeOf(handle) === 10) {
        throw domError("InvalidNodeTypeError",
          "a doctype cannot be a range boundary");
      }
      var parent = parentHandle(handle);
      if (!parent) {
        throw domError("InvalidNodeTypeError",
          "the node has no parent");
      }
      var idx = childIndex(parent, handle);
      if (idx < 0) {
        throw new TypeError(
          "the node is not among its parent's children");
      }
      setBoundary(data, spec[1], parent,
                  spec[2] ? idx + 1 : idx);
    });
  });
  [["selectNode", false], ["selectNodeContents", true]
  ].forEach(function (spec) {
    defMethod(RangeProto, spec[0], function (node) {
      var data = rangeOf(this);
      var handle = rangeNodeArg(node);
      if (nodeTypeOf(handle) === 10) {
        throw domError("InvalidNodeTypeError",
          "a doctype cannot be selected");
      }
      if (spec[1]) {
        data.start = { handle: handle, offset: 0 };
        data.end = { handle: handle,
                     offset: nodeLength(handle) || 0 };
      } else {
        var parent = parentHandle(handle);
        if (!parent) {
          throw domError("InvalidNodeTypeError",
            "the node has no parent");
        }
        var idx = childIndex(parent, handle);
        if (idx < 0) {
          throw new TypeError(
            "the node is not among its parent's children");
        }
        data.start = { handle: parent, offset: idx };
        data.end = { handle: parent, offset: idx + 1 };
      }
    });
  });
  defMethod(RangeProto, "collapse", function (toStart) {
    var data = rangeOf(this);
    if (toStart === true) data.end = data.start;
    else data.start = data.end;
  });
  defMethod(RangeProto, "cloneRange", function () {
    var data = rangeOf(this);
    return makeRange(
      { handle: data.start.handle, offset: data.start.offset },
      { handle: data.end.handle, offset: data.end.offset });
  });
  defMethod(RangeProto, "toString", function () {
    var data = rangeOf(this);
    return rangeText(data.start, data.end);
  });
  [["cloneContents", 0], ["extractContents", 1],
   ["deleteContents", 2]].forEach(function (spec) {
    defMethod(RangeProto, spec[0], function () {
      var data = rangeOf(this);
      if (spec[1] === 2) {
        deleteContents(data.start, data.end);
        data.end = data.start;
        mutationMaybe();
        // QuickJS returns null here (spec: undefined);
        // mirrored for differential parity.
        return null;
      }
      var frag = cloneContents(data.start, data.end);
      if (spec[1] === 1) {
        deleteContents(data.start, data.end);
        data.end = data.start;
        mutationMaybe();
      }
      return wrap(frag);
    });
  });
  defMethod(RangeProto, "insertNode", function (node) {
    var data = rangeOf(this);
    var handle = rangeNodeArg(node);
    if (nodeTypeOf(handle) === 9 ||
        ancestorChain(data.start.handle).indexOf(handle) >= 0) {
      throw domError("HierarchyRequestError",
        "the node cannot be inserted at the range start");
    }
    insertNodeAt(data.start, handle);
    mutationMaybe();
  });
  defMethod(RangeProto, "surroundContents", function (node) {
    var data = rangeOf(this);
    var handle = rangeNodeArg(node);
    if (nodeTypeOf(handle) !== 1) {
      throw domError("InvalidNodeTypeError",
        "surroundContents needs an element");
    }
    if (partiallySelectedNonText(data.start, data.end)) {
      throw domError("BadBoundaryPointsError",
        "the range partially selects a non-text node");
    }
    var frag = cloneContents(data.start, data.end);
    deleteContents(data.start, data.end);
    var start = data.start;
    data.end = start;
    insertNodeAt(start, handle);
    childrenHandles(frag).forEach(function (kid) {
      hostAppend(handle, kid);
    });
    var parent = parentHandle(handle);
    if (!parent) {
      throw domError("InvalidNodeTypeError",
        "the node has no parent");
    }
    var idx = childIndex(parent, handle);
    if (idx < 0) {
      throw new TypeError(
        "the node is not among its parent's children");
    }
    data.start = { handle: parent, offset: idx };
    data.end = { handle: parent, offset: idx + 1 };
    mutationMaybe();
  });
  defMethod(RangeProto, "compareBoundaryPoints",
    function (how, other) {
      var data = rangeOf(this);
      var otherData = (other && typeof other === "object")
        ? rangeData.get(other) : undefined;
      if (!otherData) {
        throw new TypeError("argument is not a Range");
      }
      var howValue = toOffset(how);
      if (howValue > 3) {
        throw domError("NotSupportedError",
          "compareBoundaryPoints: invalid comparison type");
      }
      var a = howValue === 0 || howValue === 1
        ? data.start : data.end;
      var b = howValue === 0 || howValue === 3
        ? otherData.start : otherData.end;
      var cmp = compareBoundaries(a, b);
      if (cmp === null) {
        throw domError("InvalidStateError",
          "the ranges are in different trees");
      }
      return cmp;
    });
  function rangeRects(data) {
    var rects = [];
    function pushRect(handle) {
      var text = hStr(OP_GEOMETRY, handle);
      if (!text) return;
      var r = JSON.parse(text);
      var seen = rects.some(function (existing) {
        return existing[0] === r[0] && existing[1] === r[1] &&
          existing[2] === r[2] && existing[3] === r[3];
      });
      if (!seen) rects.push(r);
    }
    textNodesInRange(data.start, data.end).forEach(function (p) {
      pushRect(p.handle);
    });
    var ca = commonAncestor(data.start.handle, data.end.handle);
    if (ca) {
      var stack = [ca];
      while (stack.length > 0) {
        var cur = stack.pop();
        var len = nodeLength(cur) || 0;
        var inside =
          compareBoundaries({ handle: cur, offset: 0 },
                            data.start) !== -1 &&
          compareBoundaries({ handle: cur, offset: len },
                            data.end) !== 1;
        if (inside && nodeTypeOf(cur) === 1) pushRect(cur);
        childrenHandles(cur).forEach(function (kid) {
          stack.push(kid);
        });
      }
    }
    return rects;
  }
  function makeRect(r) {
    return { x: r[0], y: r[1], width: r[2], height: r[3],
             top: r[1], left: r[0],
             right: r[0] + r[2], bottom: r[1] + r[3] };
  }
  defMethod(RangeProto, "getClientRects", function () {
    return rangeRects(rangeOf(this)).map(makeRect);
  });
  defMethod(RangeProto, "getBoundingClientRect", function () {
    var rects = rangeRects(rangeOf(this));
    if (rects.length === 0) return makeRect([0, 0, 0, 0]);
    var x = Infinity, y = Infinity, right = -Infinity,
        bottom = -Infinity;
    rects.forEach(function (r) {
      x = Math.min(x, r[0]);
      y = Math.min(y, r[1]);
      right = Math.max(right, r[0] + r[2]);
      bottom = Math.max(bottom, r[1] + r[3]);
    });
    return makeRect([x, y, right - x, bottom - y]);
  });
  // Tok-only spec surface (QuickJS has none of these).
  defMethod(RangeProto, "intersectsNode", function (node) {
    var data = rangeOf(this);
    var handle = rangeNodeArg(node);
    var len = nodeLength(handle) || 0;
    var before = compareBoundaries(
      { handle: handle, offset: 0 }, data.end);
    var after = compareBoundaries(
      { handle: handle, offset: len }, data.start);
    return before === -1 && after === 1;
  });
  defMethod(RangeProto, "comparePoint", function (node, offset) {
    var data = rangeOf(this);
    var handle = rangeNodeArg(node);
    var point = { handle: handle, offset: toOffset(offset) };
    var err = validateBoundary(point.handle, point.offset);
    if (err) throw boundaryError(err);
    if (compareBoundaries(point, data.start) === -1) return -1;
    if (compareBoundaries(point, data.end) === 1) return 1;
    return 0;
  });
  defMethod(RangeProto, "isPointInRange",
    function (node, offset) {
      var data = rangeOf(this);
      var handle = rangeNodeArg(node);
      var point = { handle: handle, offset: toOffset(offset) };
      var err = validateBoundary(point.handle, point.offset);
      if (err) throw boundaryError(err);
      return compareBoundaries(point, data.start) !== -1 &&
        compareBoundaries(point, data.end) !== 1;
    });
  defMethod(RangeProto, "createContextualFragment",
    function (html) {
      var data = rangeOf(this);
      var text = domString(html);
      // Context element: the start container (or its parent
      // for text), per spec; parse via a scratch element of
      // the same tag so table/select contexts keep their
      // fragment-parsing rules host-side.
      var context = data.start.handle;
      // Record 180: host parse (op 1104) resets
      // already-started on fragment scripts so they execute
      // on insertion, CSP-gated; scratch fallback below
      // keeps scripts inert on hosts without the op.
      var hostFrag = hNum(1104, context, text);
      if (hostFrag) return wrap(hostFrag);
      if (nodeTypeOf(context) !== 1) {
        context = parentHandle(context) || context;
      }
      var tag = hStr(1010, context);
      var scratch = hNum(OP_CREATE_ELEMENT, 0,
                         tag ? tag.toLowerCase() : "div");
      if (!scratch) {
        throw new TypeError("could not create element");
      }
      hNum(OP_SET_INNER_HTML, scratch, text);
      var frag = hNum(OP_CREATE_FRAGMENT, 0);
      childrenHandles(scratch).forEach(function (kid) {
        hostAppend(frag, kid);
      });
      return wrap(frag);
    });
  var RangeCtor = function Range() {
    // QuickJS Range is an illegal constructor (createRange
    // is the entry point); spec allows new Range() — tok
    // mirrors QuickJS here for differential parity.
    throw new TypeError("Illegal constructor");
  };
  RangeCtor.prototype = RangeProto;
  Object.defineProperty(RangeProto, "constructor",
    { value: RangeCtor, writable: true, configurable: true });
  RangeCtor.START_TO_START = 0;
  RangeCtor.START_TO_END = 1;
  RangeCtor.END_TO_END = 2;
  RangeCtor.END_TO_START = 3;
  // Constants on the constructor only, as QuickJS sets them
  // (spec also puts them on the prototype).

  // --- Selection ---
  var SelectionProto = {};
  Object.defineProperty(SelectionProto, Symbol.toStringTag,
    { value: "Selection", configurable: true });
  var selectionObj = Object.create(SelectionProto);
  var selection = { anchor: null, focus: null,
                    primary: null, extra: [] };
  var selectionChangeScheduled = false;
  function fireSelectionChange() {
    // Tok-only (QuickJS fires no selectionchange): async,
    // coalesced, on document (spec queues it there).
    if (selectionChangeScheduled) return;
    selectionChangeScheduled = true;
    Promise.resolve().then(function () {
      selectionChangeScheduled = false;
      if (globalThis.document) {
        dispatchCore(globalThis.document,
          new EventCtor("selectionchange",
            { bubbles: true, cancelable: false }),
          "selectionchange", null);
      }
    });
  }
  function selectionRanges() {
    var ranges = [];
    if (selection.primary) ranges.push(selection.primary);
    selection.extra.forEach(function (r) { ranges.push(r); });
    return ranges;
  }
  function syncPrimary(anchor, focus) {
    var cmp = compareBoundaries(anchor, focus);
    var start = cmp === 1 ? focus : anchor;
    var end = cmp === 1 ? anchor : focus;
    if (selection.primary) {
      var data = rangeData.get(selection.primary);
      data.start = { handle: start.handle, offset: start.offset };
      data.end = { handle: end.handle, offset: end.offset };
    } else {
      selection.primary = makeRange(
        { handle: start.handle, offset: start.offset },
        { handle: end.handle, offset: end.offset });
    }
  }
  function syncAnchorFocusFromPrimary() {
    if (selection.primary) {
      var data = rangeData.get(selection.primary);
      selection.anchor = data.start;
      selection.focus = data.end;
    } else {
      selection.anchor = null;
      selection.focus = null;
    }
  }
  function setSelection(anchor, focus) {
    selection.anchor = anchor;
    selection.focus = focus;
    selection.extra = [];
    syncPrimary(anchor, focus);
    fireSelectionChange();
  }
  [["anchorNode", true, true], ["anchorOffset", true, false],
   ["focusNode", false, true], ["focusOffset", false, false]
  ].forEach(function (spec) {
    defGetter(SelectionProto, spec[0], function () {
      var boundary = spec[1] ? selection.anchor : selection.focus;
      if (!boundary) return null;
      if (!spec[2]) return boundary.offset;
      if (nodeTypeOf(boundary.handle) === null) {
        throw new TypeError(
          "the boundary node is no longer in the document");
      }
      return wrap(boundary.handle);
    });
  });
  defGetter(SelectionProto, "isCollapsed", function () {
    if (!selection.anchor || !selection.focus) return true;
    return selection.anchor.handle === selection.focus.handle &&
      selection.anchor.offset === selection.focus.offset;
  });
  defGetter(SelectionProto, "rangeCount", function () {
    return selectionRanges().length;
  });
  defGetter(SelectionProto, "type", function () {
    if (!selection.anchor || !selection.focus) return "None";
    return selection.anchor.handle === selection.focus.handle &&
      selection.anchor.offset === selection.focus.offset
      ? "Caret" : "Range";
  });
  defGetter(SelectionProto, "direction", function () {
    if (!selection.anchor || !selection.focus) {
      return "directionless";
    }
    if (selection.anchor.handle === selection.focus.handle &&
        selection.anchor.offset === selection.focus.offset) {
      return "directionless";
    }
    return compareBoundaries(selection.anchor,
                             selection.focus) === 1
      ? "backward" : "forward";
  });
  defMethod(SelectionProto, "getRangeAt", function (index) {
    var ranges = selectionRanges();
    var i = typeof index === "number" ? Math.trunc(index) : 0;
    if (i < 0 || i >= ranges.length) {
      throw domError("IndexSizeError",
        "getRangeAt: index out of range");
    }
    return ranges[i];
  });
  defMethod(SelectionProto, "addRange", function (range) {
    var data = (range && typeof range === "object")
      ? rangeData.get(range) : undefined;
    if (!data) throw new TypeError("argument is not a Range");
    if (!selection.primary) {
      selection.anchor = data.start;
      selection.focus = data.end;
      selection.primary = range;
    } else if (selection.primary !== range &&
               selection.extra.indexOf(range) < 0) {
      selection.extra.push(range);
    }
    fireSelectionChange();
  });
  defMethod(SelectionProto, "removeRange", function (range) {
    var data = (range && typeof range === "object")
      ? rangeData.get(range) : undefined;
    if (!data) throw new TypeError("argument is not a Range");
    if (selection.primary === range) {
      selection.primary = selection.extra.length > 0
        ? selection.extra.shift() : null;
    } else {
      selection.extra = selection.extra.filter(function (r) {
        return r !== range;
      });
    }
    syncAnchorFocusFromPrimary();
    fireSelectionChange();
  });
  function removeAllRanges() {
    selection.primary = null;
    selection.extra = [];
    selection.anchor = null;
    selection.focus = null;
    fireSelectionChange();
  }
  defMethod(SelectionProto, "removeAllRanges", removeAllRanges);
  // Tok-only aliases (spec): empty() = removeAllRanges,
  // setPosition(node, offset) = collapse.
  defMethod(SelectionProto, "empty", removeAllRanges);
  defMethod(SelectionProto, "collapse", function (node, offset) {
    var handle = rangeNodeArg(node);
    var off = offset === undefined ? 0 : toOffset(offset);
    var err = validateBoundary(handle, off);
    if (err) throw boundaryError(err);
    var boundary = { handle: handle, offset: off };
    setSelection(boundary, boundary);
  });
  defMethod(SelectionProto, "setPosition", function (node, offset) {
    if (node === null || node === undefined) {
      removeAllRanges();
      return;
    }
    var handle = rangeNodeArg(node);
    var off = offset === undefined ? 0 : toOffset(offset);
    var err = validateBoundary(handle, off);
    if (err) throw boundaryError(err);
    var boundary = { handle: handle, offset: off };
    setSelection(boundary, boundary);
  });
  [["collapseToStart", true], ["collapseToEnd", false]
  ].forEach(function (spec) {
    defMethod(SelectionProto, spec[0], function () {
      var ranges = selectionRanges();
      if (ranges.length === 0) {
        throw domError("InvalidStateError",
          "the selection has no ranges");
      }
      var data = rangeData.get(ranges[0]);
      var boundary = spec[1] ? data.start : data.end;
      setSelection(boundary, boundary);
    });
  });
  defMethod(SelectionProto, "extend", function (node, offset) {
    if (selectionRanges().length === 0) return;
    var handle = rangeNodeArg(node);
    var off = offset === undefined ? 0 : toOffset(offset);
    var err = validateBoundary(handle, off);
    if (err) throw boundaryError(err);
    selection.focus = { handle: handle, offset: off };
    if (selection.anchor) {
      syncPrimary(selection.anchor, selection.focus);
    }
    fireSelectionChange();
  });
  defMethod(SelectionProto, "selectAllChildren", function (node) {
    var handle = rangeNodeArg(node);
    if (nodeTypeOf(handle) === 10) {
      throw domError("InvalidNodeTypeError",
        "a doctype cannot be selected");
    }
    setSelection({ handle: handle, offset: 0 },
                 { handle: handle,
                   offset: nodeLength(handle) || 0 });
  });
  defMethod(SelectionProto, "setBaseAndExtent",
    function (anchorNode, anchorOffset, focusNode, focusOffset) {
      var anchor = { handle: rangeNodeArg(anchorNode),
                     offset: toOffset(anchorOffset) };
      var focus = { handle: rangeNodeArg(focusNode),
                    offset: toOffset(focusOffset) };
      var err = validateBoundary(anchor.handle, anchor.offset);
      if (err) throw boundaryError(err);
      err = validateBoundary(focus.handle, focus.offset);
      if (err) throw boundaryError(err);
      setSelection(anchor, focus);
    });
  defMethod(SelectionProto, "deleteFromDocument", function () {
    var ranges = selectionRanges();
    if (ranges.length === 0) return;
    var first = rangeData.get(ranges[0]);
    ranges.forEach(function (range) {
      var data = rangeData.get(range);
      deleteContents(data.start, data.end);
    });
    mutationMaybe();
    setSelection(first.start, first.start);
  });
  defMethod(SelectionProto, "toString", function () {
    var out = "";
    selectionRanges().forEach(function (range) {
      var data = rangeData.get(range);
      out += rangeText(data.start, data.end);
    });
    return out;
  });
  defMethod(SelectionProto, "containsNode",
    function (node, allowPartial) {
      var handle = rangeNodeArg(node);
      var partial = allowPartial === true;
      var len = nodeLength(handle) || 0;
      var ranges = selectionRanges();
      for (var i = 0; i < ranges.length; i++) {
        var data = rangeData.get(ranges[i]);
        var overlaps =
          compareBoundaries({ handle: handle, offset: 0 },
                            data.end) === -1 &&
          compareBoundaries({ handle: handle, offset: len },
                            data.start) === 1;
        if (!overlaps) continue;
        if (partial) return true;
        var fully =
          compareBoundaries({ handle: handle, offset: 0 },
                            data.start) !== -1 &&
          compareBoundaries({ handle: handle, offset: len },
                            data.end) !== 1;
        if (fully) return true;
      }
      return false;
    });
  // Tok-only modify(alter, direction, granularity): move or
  // extend the focus by character/word/line/document over
  // the document's text nodes in order. Word boundaries are
  // whitespace runs; line = text-node boundary (no layout
  // line boxes at this layer, the range-rects gap).
  defMethod(SelectionProto, "modify",
    function (alter, direction, granularity) {
      if (!selection.focus) return;
      var extendSelection = alter === "extend";
      var forward = direction !== "backward" &&
        direction !== "left";
      var doc = hNum(OP_DOCUMENT_NODE, 0);
      if (!doc) return;
      var texts = textNodesInDocOrder(doc);
      if (texts.length === 0) return;
      var focus = selection.focus;
      function boundaryAt(index, offset) {
        return { handle: texts[index], offset: offset };
      }
      var next = null;
      if (granularity === "documentboundary" ||
          granularity === "document") {
        next = forward
          ? boundaryAt(texts.length - 1,
                       charDataOf(texts[texts.length - 1]).length)
          : boundaryAt(0, 0);
      } else {
        var index = texts.indexOf(focus.handle);
        if (index < 0) {
          // Focus on an element: start from the first text
          // node at/after (forward) or before it.
          index = forward ? 0 : texts.length - 1;
          focus = boundaryAt(index, forward ? 0
            : charDataOf(texts[index]).length);
        }
        var data = charDataOf(texts[index]);
        var offset = focus.offset;
        if (granularity === "word") {
          if (forward) {
            var rest = data.slice(offset);
            var match = /^\s*\S+/.exec(rest);
            offset = match ? offset + match[0].length
                           : data.length;
            if (offset >= data.length &&
                index + 1 < texts.length && !match) {
              index++; offset = 0;
            }
          } else {
            var before = data.slice(0, offset);
            var matchBack = /\S+\s*$/.exec(before);
            offset = matchBack
              ? offset - matchBack[0].length : 0;
            if (offset <= 0 && index > 0 && !matchBack) {
              index--;
              offset = charDataOf(texts[index]).length;
            }
          }
        } else if (granularity === "line" ||
                   granularity === "lineboundary" ||
                   granularity === "paragraph" ||
                   granularity === "sentence") {
          if (forward) {
            if (index + 1 < texts.length) {
              index++; offset = charDataOf(texts[index]).length;
            } else offset = data.length;
          } else {
            if (index > 0) { index--; offset = 0; }
            else offset = 0;
          }
        } else { // character (default)
          offset += forward ? 1 : -1;
          if (offset > data.length) {
            if (index + 1 < texts.length) { index++; offset = 0; }
            else offset = data.length;
          } else if (offset < 0) {
            if (index > 0) {
              index--;
              offset = charDataOf(texts[index]).length;
            } else offset = 0;
          }
        }
        next = boundaryAt(index, offset);
      }
      if (extendSelection) {
        selection.focus = next;
        if (selection.anchor) {
          syncPrimary(selection.anchor, next);
        }
        fireSelectionChange();
      } else {
        setSelection(next, next);
      }
    });
  var SelectionCtor = function Selection() {
    throw new TypeError("Illegal constructor");
  };
  SelectionCtor.prototype = SelectionProto;
  Object.defineProperty(SelectionProto, "constructor",
    { value: SelectionCtor, writable: true, configurable: true });

  defMethod(DocumentProto, "createRange", function () {
    handleOf(this);
    return newRange();
  });
  defMethod(DocumentProto, "getSelection", function () {
    handleOf(this);
    return selectionObj;
  });

  // --- TreeWalker / NodeIterator / NodeFilter (tok-only;
  // QuickJS has none) ---
  var NodeFilter = {
    FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3,
    SHOW_ALL: 0xFFFFFFFF, SHOW_ELEMENT: 0x1,
    SHOW_ATTRIBUTE: 0x2, SHOW_TEXT: 0x4,
    SHOW_CDATA_SECTION: 0x8, SHOW_ENTITY_REFERENCE: 0x10,
    SHOW_ENTITY: 0x20, SHOW_PROCESSING_INSTRUCTION: 0x40,
    SHOW_COMMENT: 0x80, SHOW_DOCUMENT: 0x100,
    SHOW_DOCUMENT_TYPE: 0x200, SHOW_DOCUMENT_FRAGMENT: 0x400,
    SHOW_NOTATION: 0x800
  };
  function whatToShowBit(nodeType) {
    switch (nodeType) {
      case 1: return 0x1;
      case 2: return 0x2;
      case 3: return 0x4;
      case 4: return 0x8;
      case 5: return 0x10;
      case 6: return 0x20;
      case 7: return 0x40;
      case 8: return 0x80;
      case 9: return 0x100;
      case 10: return 0x200;
      case 11: return 0x400;
      case 12: return 0x800;
      default: return 0;
    }
  }
  function filterResult(walker, handle) {
    var bit = whatToShowBit(nodeTypeOf(handle) || 0);
    if ((walker.whatToShow & bit) === 0) return 3; // SKIP
    if (!walker.filter) return 1; // ACCEPT
    var result;
    if (typeof walker.filter === "function") {
      result = walker.filter(wrap(handle));
    } else if (walker.filter &&
               typeof walker.filter.acceptNode === "function") {
      result = walker.filter.acceptNode(wrap(handle));
    } else {
      return 1;
    }
    return result === 2 ? 2 : result === 3 ? 3 : 1;
  }
  function makeWalker(rootHandle, whatToShow, filter, isIterator) {
    var walker = {
      root: wrap(rootHandle),
      whatToShow: whatToShow === undefined
        ? 0xFFFFFFFF : (Number(whatToShow) >>> 0),
      filter: filter || null,
      currentNode: wrap(rootHandle)
    };
    var rootH = rootHandle;
    var currentH = rootHandle;
    function setCurrent(handle) {
      currentH = handle;
      walker.currentNode = wrap(handle);
      return walker.currentNode;
    }
    // Next node in document order after `handle` within the
    // root subtree (descend first unless rejected), or 0.
    function nextInOrder(handle, descend) {
      if (descend) {
        var kids = childrenHandles(handle);
        if (kids.length > 0) return kids[0];
      }
      var cur = handle;
      while (cur !== rootH) {
        var parent = parentHandle(cur);
        if (!parent) return 0;
        var siblings = childrenHandles(parent);
        var idx = siblings.indexOf(cur);
        if (idx >= 0 && idx + 1 < siblings.length) {
          return siblings[idx + 1];
        }
        cur = parent;
      }
      return 0;
    }
    function previousInOrder(handle) {
      if (handle === rootH) return 0;
      var parent = parentHandle(handle);
      if (!parent) return 0;
      var siblings = childrenHandles(parent);
      var idx = siblings.indexOf(handle);
      if (idx <= 0) return parent;
      var cur = siblings[idx - 1];
      for (;;) {
        var kids = childrenHandles(cur);
        if (kids.length === 0) return cur;
        cur = kids[kids.length - 1];
      }
    }
    walker.nextNode = function () {
      var cur = currentH;
      var descend = true;
      for (;;) {
        var next = nextInOrder(cur, descend);
        if (!next) return null;
        var result = filterResult(walker, next);
        if (result === 1) return setCurrent(next);
        cur = next;
        descend = result !== 2;
      }
    };
    walker.previousNode = function () {
      var cur = currentH;
      for (;;) {
        var prev = previousInOrder(cur);
        if (!prev) return null;
        // NodeIterator never returns the root's ancestors;
        // previousInOrder stops at the root. TreeWalker
        // previousNode also stays in the subtree.
        var result = filterResult(walker, prev);
        if (result === 1) return setCurrent(prev);
        cur = prev;
        if (cur === rootH && result !== 1) return null;
      }
    };
    if (!isIterator) {
      walker.parentNode = function () {
        var cur = currentH;
        while (cur !== rootH) {
          var parent = parentHandle(cur);
          if (!parent) return null;
          if (filterResult(walker, parent) === 1) {
            return setCurrent(parent);
          }
          cur = parent;
        }
        return null;
      };
      walker.firstChild = function () {
        return childWalk(true);
      };
      walker.lastChild = function () {
        return childWalk(false);
      };
      function childWalk(first) {
        var kids = childrenHandles(currentH);
        var stack = first ? kids.slice() : kids.slice().reverse();
        while (stack.length > 0) {
          var kid = stack.shift();
          var result = filterResult(walker, kid);
          if (result === 1) return setCurrent(kid);
          if (result !== 2) {
            var grandkids = childrenHandles(kid);
            if (!first) grandkids.reverse();
            stack = grandkids.concat(stack);
          }
        }
        return null;
      }
      walker.nextSibling = function () {
        return siblingWalk(true);
      };
      walker.previousSibling = function () {
        return siblingWalk(false);
      };
      function siblingWalk(next) {
        var cur = currentH;
        if (cur === rootH) return null;
        for (;;) {
          var parent = parentHandle(cur);
          if (!parent) return null;
          var siblings = childrenHandles(parent);
          var idx = siblings.indexOf(cur);
          var candidate = next ? siblings[idx + 1]
                               : siblings[idx - 1];
          if (!candidate) {
            // Climb: an ancestor's sibling may follow (spec
            // TreeWalker sibling walk), unless the ancestor
            // is the root or an accepted node.
            if (parent === rootH) return null;
            if (filterResult(walker, parent) === 1) return null;
            cur = parent;
            continue;
          }
          var result = filterResult(walker, candidate);
          if (result === 1) return setCurrent(candidate);
          if (result !== 2) {
            // Descend into the skipped node's children in
            // walk order.
            var stack = [candidate];
            while (stack.length > 0) {
              var node = stack.shift();
              var kids = childrenHandles(node);
              if (!next) kids.reverse();
              for (var i = 0; i < kids.length; i++) {
                var r = filterResult(walker, kids[i]);
                if (r === 1) return setCurrent(kids[i]);
                if (r !== 2) stack.push(kids[i]);
              }
            }
          }
          cur = candidate;
        }
      }
    } else {
      walker.detach = function () { /* spec no-op */ };
    }
    return walker;
  }
  defMethod(DocumentProto, "createTreeWalker",
    function (root, whatToShow, filter) {
      handleOf(this);
      return makeWalker(rangeNodeArg(root), whatToShow, filter,
                        false);
    });
  defMethod(DocumentProto, "createNodeIterator",
    function (root, whatToShow, filter) {
      handleOf(this);
      return makeWalker(rangeNodeArg(root), whatToShow, filter,
                        true);
    });

  Object.defineProperties(globalThis, {
    Range: { writable: true, configurable: true,
      value: RangeCtor },
    Selection: { writable: true, configurable: true,
      value: SelectionCtor },
    NodeFilter: { writable: true, configurable: true,
      value: NodeFilter },
    getSelection: { writable: true, configurable: true,
      value: function getSelection() { return selectionObj; } }
  });
  // Realm entry points: drag-selection install/clear (the
  // QuickJS set_selection_from_boundaries shape) + reset.
  Object.defineProperties(globalThis, {
    __plutoSetSelection: { writable: true, configurable: true,
      value: function (anchorHandle, anchorOffset,
                       focusHandle, focusOffset) {
        var anchor = { handle: anchorHandle,
                       offset: anchorOffset };
        var focus = { handle: focusHandle, offset: focusOffset };
        if (validateBoundary(anchor.handle, anchor.offset) ||
            validateBoundary(focus.handle, focus.offset)) {
          return false;
        }
        setSelection(anchor, focus);
        return true;
      } },
    __plutoClearSelection: { writable: true, configurable: true,
      value: function () { removeAllRanges(); } },
    __plutoResetSelection: { writable: true, configurable: true,
      value: function () {
        selection.primary = null;
        selection.extra = [];
        selection.anchor = null;
        selection.focus = null;
      } }
  });
})();

// === PRELUDE PART 6 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  // Stage M (part 7) still needs the stash; it deletes it.
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter, defAccessor = S.defAccessor;
  var EventTargetProto = S.EventTargetProto;
  var standaloneTargets = S.standaloneTargets;
  var dispatchCore = S.dispatchCore;
  var defineHandlerProperty = S.defineHandlerProperty;
  var EventCtor = S.EventCtor, DocumentProto = S.DocumentProto;
  var location = S.location, setTimeoutFn = S.setTimeoutFn;
  var cancelTimer = S.cancelTimer;
  var startHostFetch = S.startHostFetch;
  var cancelHostFetch = S.cancelHostFetch;
  var fetchEntries = S.fetchEntries;
  var utf8Encode = S.utf8Encode, utf8Decode = S.utf8Decode;
  var b64Encode = S.b64Encode, b64Decode = S.b64Decode;

  // --- DOM stage L: blob/text-encoding/streams/websocket/
  // eventsource + URL/misc globals (ops 1079-1083) ---
  // Semantics mirror the QuickJS bindings (blob.rs,
  // text_encoding.rs, streams.rs + the api178.js stream/File
  // shim, websocket.rs, eventsource.rs, dom.rs URL/crypto/
  // structuredClone/postMessage, permissions.rs stubs,
  // tab.rs atob/btoa), including departures noted inline.
  // tok-js has no ArrayBuffer/TypedArrays in the engine, so
  // the byte containers below are prelude objects over plain
  // byte arrays: index/length/byteLength/buffer/iteration/
  // instanceof work; engine-internal fast paths (and
  // Object.prototype.toString tags beyond Symbol.toStringTag)
  // do not. Blob bytes live in a WeakMap (the QuickJS
  // registry-id shape); streams are the api178 queue/pull
  // shape with real backpressure bookkeeping added where
  // the shim ignores strategy (desiredSize/ready) -- the
  // observable api178 behaviours are preserved and the
  // strategy-honouring parts are pinned tok-only where they
  // differ. WebSocket rides the same WebSocketBackend trait
  // QuickJS drives (op 1082, events one per realm turn);
  // EventSource rides the stage-E fetch backend, parsing
  // SSE here (the eventsource.rs parser shape).

  var OP_URL = 1079, OP_TEXT_DECODE = 1080, OP_RANDOM = 1081,
      OP_WS = 1082, OP_MISC = 1083, OP_RESOLVE_URL = 1070;
  function hostJson(op, kind, request) {
    var text = hStr(op, 0, kind, JSON.stringify(request || {}));
    return text ? JSON.parse(text) : null;
  }
  function illegalGlobal(name, proto) {
    var ctor = function () {
      throw new TypeError(name + " constructor: Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    return ctor;
  }
  function defineGlobal(name, value) {
    Object.defineProperty(globalThis, name, {
      value: value, writable: true, configurable: true
    });
  }
  // on<type> handler property for standalone targets
  // (WebSocket/EventSource/FileReader): the XHR shape --
  // defineHandlerProperty with the object as fixed target.
  function wireHandlers(obj, types) {
    standaloneTargets.add(obj);
    types.forEach(function (type) {
      defineHandlerProperty(obj, type, obj);
    });
  }
  function firePlain(obj, type, fields) {
    var event = new EventCtor(type);
    if (fields) {
      Object.keys(fields).forEach(function (k) {
        event[k] = fields[k];
      });
    }
    dispatchCore(obj, event, type, null);
    return event;
  }

  // --- ArrayBuffer + TypedArrays + DataView (engine gap) ---
  // Storage: small buffers (< 64 KiB) are a JS byte array
  // (packed doubles); large buffers are native mmap via
  // the __tokBytes bridge (wasm_jit.tok nbOp). The byte
  // array alone trapped the engine at ~1 MiB (dv pool
  // doubling growth past CAP_DBL), capping wasm linear
  // memory there. Record: {bytes:[]|null, nb:handle, len}.
  var bufferState = new WeakMap(); // ArrayBuffer -> record
  var detachedBuffers = new WeakSet();
  var ArrayBufferProto = {};
  Object.defineProperty(ArrayBufferProto, Symbol.toStringTag,
    { value: "ArrayBuffer", configurable: true });
  var tokBytes = typeof globalThis.__tokBytes === "function"
    ? globalThis.__tokBytes : null;
  if (tokBytes) delete globalThis.__tokBytes;
  var NB_THRESHOLD = 65536;
  function bufMake(len) {
    if (len >= NB_THRESHOLD && tokBytes) {
      var h = tokBytes(0, len);
      if (h < 0)
        throw domError("RangeError",
          "Invalid array buffer length");
      return { bytes: null, nb: h, len: len };
    }
    if (len >= 1048576)
      throw domError("RangeError",
        "Invalid array buffer length");
    var bytes = [];
    for (var i = 0; i < len; i++) bytes.push(0);
    return { bytes: bytes, nb: 0, len: len };
  }
  // A native handle can go stale across a startup snapshot
  // restore (registry freed + generation bumped;
  // prelude-created buffers ride the snapshot). Reallocate
  // zeroed at the recorded length instead of dangling.
  function bufEnsure(b) {
    if (b.nb && tokBytes && tokBytes(9, b.nb) < 0) {
      var h = tokBytes(0, b.len);
      if (h < 0)
        throw domError("RangeError",
          "Invalid array buffer length");
      b.nb = h;
    }
  }
  function bufGet(b, i) {
    if (b.bytes) return b.bytes[i];
    bufEnsure(b);
    var v = tokBytes(2, b.nb, i);
    return v < 0 ? 0 : v;
  }
  function bufSet(b, i, v) {
    if (b.bytes) { b.bytes[i] = v & 255; return; }
    bufEnsure(b);
    tokBytes(3, b.nb, i, v & 255);
  }
  function bufSliceArray(b, from, to) {
    if (b.bytes) return b.bytes.slice(from, to);
    bufEnsure(b);
    var out = [];
    if (tokBytes(7, b.nb, from, to - from, 0, 0, out) < 0)
      throw domError("RangeError",
        "buffer too large to copy into a JS array " +
        "(tok-js partial)");
    return out;
  }
  function bufWriteArray(b, off, arr, srcOff, n) {
    if (b.bytes) {
      for (var i = 0; i < n; i++)
        b.bytes[off + i] = arr[srcOff + i] & 255;
      return;
    }
    bufEnsure(b);
    tokBytes(8, b.nb, off, srcOff, n, 0, arr);
  }
  function bufCopy(dstB, dstOff, srcB, srcOff, n) {
    if (n <= 0) return;
    if (!dstB.bytes && !srcB.bytes) {
      bufEnsure(dstB); bufEnsure(srcB);
      tokBytes(5, dstB.nb, dstOff, srcB.nb, srcOff, n);
      return;
    }
    var tmp = bufSliceArray(srcB, srcOff, srcOff + n);
    bufWriteArray(dstB, dstOff, tmp, 0, n);
  }
  function makeArrayBufferLen(len) {
    var obj = Object.create(ArrayBufferProto);
    bufferState.set(obj, bufMake(len));
    return obj;
  }
  function makeArrayBuffer(bytes) {
    var obj = makeArrayBufferLen(bytes.length);
    bufWriteArray(bufferState.get(obj), 0, bytes, 0,
                  bytes.length);
    return obj;
  }
  function bufferBytesOf(value) {
    // instanceof guard: tok-js WeakMap lookups through a
    // Proxy (typed-array views) can false-hit. R21:
    // SharedArrayBuffer instances are ArrayBuffer-backed
    // objects with the SAB prototype adopted, so also
    // accept a direct bufferState brand (views carry
    // __plutoViewRec and stay excluded). Returns the
    // storage record {bytes, nb, len}, not a byte array.
    if (value && typeof value === "object" &&
        value.__plutoViewRec === undefined &&
        (value instanceof ArrayBufferCtor ||
         bufferState.has(value))) {
      var rec = bufferState.get(value);
      if (rec) return rec;
    }
    return null;
  }
  // tok-wasm memory sync hook: the wasm family (prelude
  // part 18) captures + deletes this before page code runs.
  // Returns the JS byte array (small memory) or the native
  // handle number (large memory); Tok bulk-copies either.
  globalThis.__tokWasmBytes = function (buffer) {
    var rec = bufferBytesOf(buffer);
    if (!rec || detachedBuffers.has(buffer)) return null;
    bufEnsure(rec);
    return rec.nb ? rec.nb : rec.bytes;
  };
  var ArrayBufferCtor = function ArrayBuffer(length) {
    if (!(this instanceof ArrayBufferCtor)) {
      throw new TypeError("ArrayBuffer constructor requires new");
    }
    var n = Number(length);
    if (isNaN(n) || n < 0) n = 0;
    n = Math.floor(n);
    return makeArrayBufferLen(n);
  };
  ArrayBufferCtor.prototype = ArrayBufferProto;
  Object.defineProperty(ArrayBufferProto, "constructor",
    { value: ArrayBufferCtor, writable: true,
      configurable: true });
  defGetter(ArrayBufferProto, "byteLength", function () {
    var rec = bufferBytesOf(this);
    return rec ? rec.len : 0;
  });
  defGetter(ArrayBufferProto, "detached", function () {
    return !!(this && typeof this === "object" &&
      detachedBuffers.has(this));
  });
  // Detach (worker/SW postMessage transfer): free native
  // storage / empty the byte array in place so views over
  // it read detached too.
  function detachArrayBuffer(value) {
    var rec = bufferBytesOf(value);
    if (!rec) return false;
    if (rec.nb && tokBytes) tokBytes(1, rec.nb);
    rec.nb = 0;
    rec.bytes = [];
    rec.len = 0;
    detachedBuffers.add(value);
    return true;
  }
  defMethod(ArrayBufferProto, "slice", function (begin, end) {
    var rec = bufferBytesOf(this);
    if (!rec) {
      throw new TypeError("slice called on a non-ArrayBuffer");
    }
    var len = rec.len;
    var from = begin === undefined ? 0 : Math.floor(Number(begin)) || 0;
    var to = end === undefined ? len : Math.floor(Number(end)) || 0;
    if (from < 0) from = Math.max(len + from, 0);
    if (to < 0) to = Math.max(len + to, 0);
    from = Math.min(from, len);
    to = Math.min(Math.max(to, from), len);
    var out = makeArrayBufferLen(to - from);
    bufCopy(bufferState.get(out), 0, rec, from, to - from);
    return out;
  });
  // transfer / transferToFixedLength (RT3: WebAssembly
  // Memory.grow detaches the old buffer through this;
  // QuickJS has it natively).
  function transferArrayBuffer(self, newLength) {
    var rec = bufferBytesOf(self);
    if (!rec) {
      throw new TypeError(
        "transfer called on a non-ArrayBuffer");
    }
    if (detachedBuffers.has(self)) {
      throw new TypeError(
        "transfer called on a detached ArrayBuffer");
    }
    var len = newLength === undefined ? rec.len
      : Math.floor(Number(newLength));
    if (isNaN(len)) len = 0;
    if (len < 0) {
      throw new RangeError("transfer length must be >= 0");
    }
    var out = makeArrayBufferLen(len);
    bufCopy(bufferState.get(out), 0, rec, 0,
            Math.min(len, rec.len));
    detachArrayBuffer(self);
    return out;
  }
  defMethod(ArrayBufferProto, "transfer", function (newLength) {
    return transferArrayBuffer(this, newLength);
  });
  defMethod(ArrayBufferProto, "transferToFixedLength",
    function (newLength) {
      return transferArrayBuffer(this, newLength);
    });
  ArrayBufferCtor.isView = function (value) {
    return !!(value && typeof value === "object" &&
      viewState.has(value));
  };

  // Typed-array kinds: [name, bytesPerElement, signed, float,
  // clamped]. Values decode/encode little-endian over the
  // buffer's byte array on every index access, so views
  // alias the buffer exactly like the real thing.
  // view -> record. Not a WeakMap and not identity pairs:
  // tok-js Proxy identity is not stable across references,
  // so the record rides a hidden brand property the view's
  // get trap answers from its closure.
  var VIEW_REC = "__plutoViewRec";
  var viewState = {
    get: function (key) {
      return key && typeof key === "object"
        ? key[VIEW_REC] : undefined;
    },
    has: function (key) { return this.get(key) !== undefined; },
    set: function (key, value) {
      try {
        Object.defineProperty(key, VIEW_REC, {
          value: value, configurable: true
        });
      } catch (e) { /* proxy target carries it via trap */ }
    }
  };
  function floatToBytes(value, size) {
    // IEEE-754 encode (round-to-nearest via the standard
    // decomposition; NaN/Infinity/zero handled).
    var bytes = [];
    var i;
    if (size === 4) {
      var sign = value < 0 || (value === 0 && 1 / value < 0)
        ? 0x80 : 0;
      var bits;
      if (isNaN(value)) bits = 0x7fc00000;
      else if (!isFinite(value)) bits = 0x7f800000;
      else if (value === 0) bits = 0;
      else {
        var av = Math.abs(value);
        var exp = Math.floor(Math.log(av) / Math.LN2);
        // log can round up at exact powers of two:
        // renormalise so av / 2^exp is in [1, 2).
        while (av >= Math.pow(2, exp + 1)) exp++;
        while (av < Math.pow(2, exp)) exp--;
        var mant = av / Math.pow(2, exp) - 1;
        if (exp < -126) { // subnormal
          bits = Math.round(av / Math.pow(2, -149));
        } else {
          bits = ((exp + 127) << 23) +
            Math.round(mant * 8388608);
        }
      }
      for (i = 0; i < 4; i++) {
        bytes.push((bits >> (8 * i)) & 0xff);
      }
      bytes[3] |= sign;
      return bytes;
    }
    var sign8 = value < 0 || (value === 0 && 1 / value < 0)
      ? 0x80 : 0;
    var hi, lo;
    if (isNaN(value)) { hi = 0x7ff80000; lo = 0; }
    else if (!isFinite(value)) { hi = 0x7ff00000; lo = 0; }
    else if (value === 0) { hi = 0; lo = 0; }
    else {
      var av8 = Math.abs(value);
      var exp8 = Math.floor(Math.log(av8) / Math.LN2);
      while (av8 >= Math.pow(2, exp8 + 1)) exp8++;
      while (av8 < Math.pow(2, exp8)) exp8--;
      var mant8 = av8 / Math.pow(2, exp8) - 1;
      var frac = mant8 * 4503599627370496; // 2^52
      hi = ((exp8 + 1023) << 20) + Math.floor(frac / 4294967296);
      lo = Math.floor(frac % 4294967296);
    }
    for (i = 0; i < 4; i++) bytes.push((lo >> (8 * i)) & 0xff);
    for (i = 0; i < 4; i++) bytes.push((hi >> (8 * i)) & 0xff);
    bytes[7] |= sign8;
    return bytes;
  }
  function bytesToFloat(bytes, offset, size) {
    var i, bits = 0;
    if (size === 4) {
      for (i = 3; i >= 0; i--) {
        bits = bits * 256 + bytes[offset + i];
      }
      var sign = bits >= 2147483648 ? -1 : 1;
      var exp = Math.floor(bits / 8388608) % 256;
      var frac = bits % 8388608;
      if (exp === 255) {
        return frac ? NaN : sign * Infinity;
      }
      if (exp === 0) {
        return sign * frac * Math.pow(2, -149);
      }
      return sign * (1 + frac / 8388608) *
        Math.pow(2, exp - 127);
    }
    var lo = 0, hi = 0;
    for (i = 3; i >= 0; i--) lo = lo * 256 + bytes[offset + i];
    for (i = 7; i >= 4; i--) hi = hi * 256 + bytes[offset + i];
    var sign8 = hi >= 2147483648 ? -1 : 1;
    var exp8 = Math.floor(hi / 1048576) % 2048;
    var frac8 = (hi % 1048576) * 4294967296 + lo;
    if (exp8 === 2047) {
      return frac8 ? NaN : sign8 * Infinity;
    }
    if (exp8 === 0) {
      return sign8 * frac8 * Math.pow(2, -1074);
    }
    return sign8 * (1 + frac8 / 4503599627370496) *
      Math.pow(2, exp8 - 1023);
  }
  function viewRead(rec, index) {
    var b = bufferState.get(rec.buffer);
    var at = rec.byteOffset + index * rec.size;
    if (rec.float)
      return bytesToFloat(bufSliceArray(b, at, at + rec.size),
                          0, rec.size);
    var value = 0;
    for (var i = rec.size - 1; i >= 0; i--) {
      value = value * 256 + bufGet(b, at + i);
    }
    if (rec.signed) {
      var limit = Math.pow(2, rec.size * 8 - 1);
      if (value >= limit) value -= limit * 2;
    }
    return value;
  }
  function viewWrite(rec, index, value) {
    var b = bufferState.get(rec.buffer);
    var at = rec.byteOffset + index * rec.size;
    var i;
    if (rec.float) {
      var encoded = floatToBytes(Number(value), rec.size);
      bufWriteArray(b, at, encoded, 0, rec.size);
      return;
    }
    var n = Number(value);
    if (rec.clamped) {
      n = isNaN(n) ? 0 : Math.min(255, Math.max(0, Math.round(n)));
    } else {
      if (isNaN(n) || !isFinite(n)) n = 0;
      n = Math.floor(Math.abs(n)) * (n < 0 ? -1 : 1);
      if (rec.size < 8) {
        var mod = Math.pow(2, rec.size * 8);
        n = ((n % mod) + mod) % mod;
      }
    }
    if (rec.size === 8 && !rec.clamped) {
      // R21: ((n % 2^64) + 2^64) % 2^64 rounds small
      // n to 2^64 in double precision, so every
      // BigInt64Array write landed as 0. Write the
      // magnitude bytes, then two's-complement if
      // negative (exact below 2^53, like viewRead).
      var neg = n < 0;
      var mag = Math.abs(n);
      for (i = 0; i < 8; i++) {
        bufSet(b, at + i, mag % 256);
        mag = Math.floor(mag / 256);
      }
      if (neg) {
        var carry = 1;
        for (i = 0; i < 8; i++) {
          var inv = 255 - bufGet(b, at + i) + carry;
          bufSet(b, at + i, inv % 256);
          carry = Math.floor(inv / 256);
        }
      }
      return;
    }
    for (i = 0; i < rec.size; i++) {
      bufSet(b, at + i, n % 256);
      n = Math.floor(n / 256);
    }
  }
  function makeView(kind, buffer, byteOffset, length) {
    // Proxy index access, not per-index accessors: a 64 KiB
    // view (crypto quota, fetch chunk) must not mint 64k
    // closures against the tok-js pools.
    var proto = kind.proto;
    var target = Object.create(proto);
    var rec = {
      kind: kind, buffer: buffer, byteOffset: byteOffset,
      length: length, size: kind.size, signed: kind.signed,
      float: kind.float, clamped: kind.clamped
    };
    function indexOf(prop) {
      if (typeof prop !== "string" || prop === "") return -1;
      var n = Number(prop);
      if (!isFinite(n) || Math.floor(n) !== n || n < 0 ||
          n >= rec.length || String(n) !== prop) return -1;
      return n;
    }
    var obj = new Proxy(target, {
      get: function (t, prop) {
        if (prop === VIEW_REC) return rec;
        var index = indexOf(prop);
        if (index >= 0) return viewRead(rec, index);
        if (prop === "length") return rec.length;
        if (prop === "byteLength") return rec.length * rec.size;
        if (prop === "byteOffset") return rec.byteOffset;
        if (prop === "buffer") return rec.buffer;
        if (prop in t) return t[prop];
        return proto[prop];
      },
      set: function (t, prop, value) {
        var index = indexOf(prop);
        if (index >= 0) {
          viewWrite(rec, index, value);
          return true;
        }
        t[prop] = value;
        return true;
      },
      has: function (t, prop) {
        return indexOf(prop) >= 0 || prop in t || prop in proto;
      },
      ownKeys: function (t) {
        var keys = [];
        for (var i = 0; i < rec.length; i++) keys.push(String(i));
        return keys.concat(Object.keys(t));
      },
      getOwnPropertyDescriptor: function (t, prop) {
        var index = indexOf(prop);
        if (index >= 0) {
          return {
            value: viewRead(rec, index), writable: true,
            enumerable: true, configurable: true
          };
        }
        return Object.getOwnPropertyDescriptor(t, prop);
      }
    });
    viewState.set(obj, rec);
    // tok-js WeakMap lookups through a Proxy miss the proxy
    // key; keying the target too makes viewState.get(view)
    // hit whichever identity the engine presents.
    viewState.set(target, rec);
    return obj;
  }
  function viewBytes(rec) {
    return bufSliceArray(bufferState.get(rec.buffer),
      rec.byteOffset,
      rec.byteOffset + rec.length * rec.size);
  }
  var TYPED_KINDS = [
    ["Int8Array", 1, true, false, false],
    ["Uint8Array", 1, false, false, false],
    ["Uint8ClampedArray", 1, false, false, true],
    ["Int16Array", 2, true, false, false],
    ["Uint16Array", 2, false, false, false],
    ["Int32Array", 4, true, false, false],
    ["Uint32Array", 4, false, false, false],
    ["Float32Array", 4, false, true, false],
    ["Float64Array", 8, false, true, false],
    ["BigInt64Array", 8, true, false, false],
    ["BigUint64Array", 8, false, false, false]
  ];
  // Shared typed-array prototype: one copy of every method
  // for all nine kinds (per-kind copies cost ~200 closures
  // against the cumulative tok-js pools). Kind specifics
  // read from the view record.
  var TypedProto = {};
  defGetter(TypedProto, "length", function () {
    var rec = viewState.get(this);
    return rec ? rec.length : 0;
  });
  defGetter(TypedProto, "byteLength", function () {
    var rec = viewState.get(this);
    return rec ? rec.length * rec.size : 0;
  });
  defGetter(TypedProto, "byteOffset", function () {
    var rec = viewState.get(this);
    return rec ? rec.byteOffset : 0;
  });
  defGetter(TypedProto, "buffer", function () {
    var rec = viewState.get(this);
    return rec ? rec.buffer : undefined;
  });
  defMethod(TypedProto, "set", function (source, offset) {
    var rec = viewState.get(this);
    if (!rec) throw new TypeError("set: not a typed array");
    var at = offset === undefined ? 0
      : Math.floor(Number(offset)) || 0;
    // Bulk path: Uint8Array.set(Uint8Array) is a byte copy
    // (wasm Memory.grow copies the whole memory this way).
    if (rec.kind && rec.kind.name === "Uint8Array" &&
        source && typeof source === "object" &&
        viewState.has(source)) {
      var srcRec = viewState.get(source);
      if (srcRec.kind && srcRec.kind.name === "Uint8Array") {
        if (at < 0 || at + srcRec.length > rec.length) {
          throw domError("RangeError",
            "offset is out of bounds");
        }
        bufCopy(bufferState.get(rec.buffer),
                rec.byteOffset + at,
                bufferState.get(srcRec.buffer),
                srcRec.byteOffset, srcRec.length);
        return;
      }
    }
    if (rec.kind && rec.kind.name === "Uint8Array" &&
        Array.isArray(source)) {
      if (at < 0 || at + source.length > rec.length) {
        throw domError("RangeError",
          "offset is out of bounds");
      }
      bufWriteArray(bufferState.get(rec.buffer),
                    rec.byteOffset + at, source, 0,
                    source.length);
      return;
    }
    var values = [];
    if (source && typeof source === "object" &&
        viewState.has(source)) {
      var src = viewState.get(source);
      for (var i = 0; i < src.length; i++) {
        values.push(viewRead(src, i));
      }
    } else if (source && typeof source.length === "number") {
      for (var j = 0; j < source.length; j++) {
        values.push(source[j]);
      }
    } else {
      throw new TypeError("set: source is not array-like");
    }
    if (at < 0 || at + values.length > rec.length) {
      throw domError("RangeError",
        "offset is out of bounds");
    }
    for (var k = 0; k < values.length; k++) {
      viewWrite(rec, at + k, values[k]);
    }
  });
  defMethod(TypedProto, "subarray", function (begin, end) {
    var rec = viewState.get(this);
    if (!rec) {
      throw new TypeError("subarray: not a typed array");
    }
    var len = rec.length;
    var from = begin === undefined ? 0
      : Math.floor(Number(begin)) || 0;
    var to = end === undefined ? len
      : Math.floor(Number(end)) || 0;
    if (from < 0) from = Math.max(len + from, 0);
    if (to < 0) to = Math.max(len + to, 0);
    from = Math.min(from, len);
    to = Math.min(Math.max(to, from), len);
    return makeView(rec.kind, rec.buffer,
      rec.byteOffset + from * rec.size, to - from);
  });
  defMethod(TypedProto, "slice", function (begin, end) {
    var sub = TypedProto.subarray.call(this, begin, end);
    var rec = viewState.get(sub);
    return makeView(rec.kind, makeArrayBuffer(viewBytes(rec)),
      0, rec.length);
  });
  defMethod(TypedProto, "fill", function (value, begin, end) {
    var rec = viewState.get(this);
    if (!rec) throw new TypeError("fill: not a typed array");
    var len = rec.length;
    var from = begin === undefined ? 0
      : Math.floor(Number(begin)) || 0;
    var to = end === undefined ? len
      : Math.floor(Number(end)) || 0;
    if (from < 0) from = Math.max(len + from, 0);
    if (to < 0) to = Math.max(len + to, 0);
    var lo = Math.min(from, len), hi = Math.min(to, len);
    if (rec.kind && rec.kind.name === "Uint8Array" &&
        hi > lo) {
      var b = bufferState.get(rec.buffer);
      if (b.bytes) {
        for (var k = lo; k < hi; k++)
          b.bytes[rec.byteOffset + k] = Number(value) & 255;
      } else {
        bufEnsure(b);
        tokBytes(6, b.nb, rec.byteOffset + lo, hi - lo,
                 Number(value) & 255);
      }
      return this;
    }
    for (var i = lo; i < hi; i++) {
      viewWrite(rec, i, value);
    }
    return this;
  });
  ["indexOf", "includes", "join", "forEach", "map",
   "filter", "reduce", "find", "findIndex", "some",
   "every", "at", "reverse", "sort", "copyWithin",
   "entries", "keys", "values"].forEach(function (name) {
    defMethod(TypedProto, name, function () {
      var rec = viewState.get(this);
      if (!rec) {
        throw new TypeError(name + ": not a typed array");
      }
      var plain = [];
      for (var i = 0; i < rec.length; i++) {
        plain.push(viewRead(rec, i));
      }
      var result = Array.prototype[name].apply(plain,
        arguments);
      if (name === "map" || name === "filter") {
        var buffer = makeArrayBufferLen(
          result.length * rec.size);
        var out = makeView(rec.kind, buffer, 0, result.length);
        var outRec = viewState.get(out);
        result.forEach(function (v, at) {
          viewWrite(outRec, at, v);
        });
        return out;
      }
      if (name === "reverse" || name === "sort" ||
          name === "copyWithin") {
        var self = this;
        plain.forEach(function (v, at) {
          viewWrite(rec, at, v);
        });
        return self;
      }
      return result;
    });
  });
  Object.defineProperty(TypedProto, Symbol.iterator, {
    writable: true, configurable: true,
    value: function () {
      var rec = viewState.get(this);
      var index = 0;
      return {
        next: function () {
          if (!rec || index >= rec.length) {
            return { value: undefined, done: true };
          }
          return { value: viewRead(rec, index++),
                   done: false };
        }
      };
    }
  });
  var typedCtors = {};
  TYPED_KINDS.forEach(function (spec) {
    var kind = {
      name: spec[0], size: spec[1], signed: spec[2],
      float: spec[3], clamped: spec[4],
      proto: Object.create(TypedProto)
    };
    Object.defineProperty(kind.proto, Symbol.toStringTag,
      { value: kind.name, configurable: true });
    Object.defineProperty(kind.proto, "BYTES_PER_ELEMENT",
      { value: kind.size, configurable: true });
    var ctor = function (arg, byteOffset, length) {
      if (!(this instanceof ctor)) {
        throw new TypeError(
          kind.name + " constructor requires new");
      }
      var buffer, offset = 0, count;
      if (arg && typeof arg === "object" &&
          bufferBytesOf(arg)) {
        buffer = arg;
        offset = byteOffset === undefined ? 0
          : Math.floor(Number(byteOffset)) || 0;
        var available = bufferBytesOf(buffer).len - offset;
        count = length === undefined
          ? Math.floor(available / kind.size)
          : Math.floor(Number(length)) || 0;
        if (offset < 0 || count < 0 ||
            offset + count * kind.size >
              bufferBytesOf(buffer).len) {
          throw domError("RangeError",
            kind.name + ": length out of range of buffer");
        }
      } else if (arg && typeof arg === "object" &&
                 viewState.has(arg)) {
        var src = viewState.get(arg);
        count = src.length;
        buffer = makeArrayBufferLen(count * kind.size);
        var out = makeView(kind, buffer, 0, count);
        var outRec = viewState.get(out);
        for (var i = 0; i < count; i++) {
          viewWrite(outRec, i, viewRead(src, i));
        }
        return out;
      } else if (arg && typeof arg === "object" &&
                 typeof arg.length === "number") {
        count = arg.length;
        buffer = makeArrayBufferLen(count * kind.size);
        var made = makeView(kind, buffer, 0, count);
        var madeRec = viewState.get(made);
        for (var j = 0; j < count; j++) {
          viewWrite(madeRec, j, arg[j]);
        }
        return made;
      } else {
        count = arg === undefined ? 0
          : Math.max(0, Math.floor(Number(arg)) || 0);
        buffer = makeArrayBufferLen(count * kind.size);
      }
      return makeView(kind, buffer, offset, count);
    };
    Object.defineProperty(ctor, "name", { value: kind.name });
    ctor.prototype = kind.proto;
    ctor.BYTES_PER_ELEMENT = kind.size;
    Object.defineProperty(kind.proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    ctor.from = function (source, mapFn) {
      var values = [];
      if (source && typeof source.length === "number") {
        for (var i = 0; i < source.length; i++) {
          values.push(mapFn ? mapFn(source[i], i) : source[i]);
        }
      } else if (source &&
                 typeof source[Symbol.iterator] === "function") {
        var it = source[Symbol.iterator]();
        var step, at = 0;
        while (!(step = it.next()).done) {
          values.push(mapFn ? mapFn(step.value, at++)
                             : step.value);
        }
      }
      return new ctor(values);
    };
    ctor.of = function () {
      return new ctor(Array.prototype.slice.call(arguments));
    };
    kind.ctor = ctor;
    typedCtors[kind.name] = ctor;
    defineGlobal(kind.name, ctor);
  });
  function bytesToUint8(bytes) {
    return makeView(typedCtors.Uint8Array.prototype &&
      viewKindOf("Uint8Array"), makeArrayBuffer(bytes),
      0, bytes.length);
  }
  function viewKindOf(name) {
    // Recover the kind record from a fresh empty view's
    // prototype chain is overkill; kinds are stashed below.
    return typedKinds[name];
  }
  var typedKinds = {};
  TYPED_KINDS.forEach(function (spec) {
    // Rebuild lookup from the constructor's prototype tag.
    var proto = typedCtors[spec[0]].prototype;
    typedKinds[spec[0]] = {
      name: spec[0], size: spec[1], signed: spec[2],
      float: spec[3], clamped: spec[4], proto: proto,
      ctor: typedCtors[spec[0]]
    };
  });
  // DataView over the same byte arrays.
  var DataViewProto = {};
  Object.defineProperty(DataViewProto, Symbol.toStringTag,
    { value: "DataView", configurable: true });
  var dataViewState = new WeakMap();
  var DataViewCtor = function DataView(buffer, byteOffset,
                                       byteLength) {
    if (!(this instanceof DataViewCtor)) {
      throw new TypeError("DataView constructor requires new");
    }
    if (!bufferBytesOf(buffer)) {
      throw new TypeError("DataView: buffer is not an ArrayBuffer");
    }
    var offset = byteOffset === undefined ? 0
      : Math.floor(Number(byteOffset)) || 0;
    var total = bufferBytesOf(buffer).len;
    var len = byteLength === undefined ? total - offset
      : Math.floor(Number(byteLength)) || 0;
    if (offset < 0 || len < 0 || offset + len > total) {
      throw domError("RangeError", "DataView: out of bounds");
    }
    var obj = Object.create(DataViewProto);
    dataViewState.set(obj, {
      buffer: buffer, byteOffset: offset, byteLength: len
    });
    viewState.set(obj, {
      kind: null, buffer: buffer, byteOffset: offset,
      length: len, size: 1, signed: false, float: false,
      clamped: false, dataView: true
    });
    return obj;
  };
  DataViewCtor.prototype = DataViewProto;
  Object.defineProperty(DataViewProto, "constructor",
    { value: DataViewCtor, writable: true, configurable: true });
  ["buffer", "byteOffset", "byteLength"].forEach(function (name) {
    defGetter(DataViewProto, name, function () {
      var rec = dataViewState.get(this);
      return rec ? rec[name] : undefined;
    });
  });
  [["getUint8", 1, false, false], ["getInt8", 1, true, false],
   ["getUint16", 2, false, false], ["getInt16", 2, true, false],
   ["getUint32", 4, false, false], ["getInt32", 4, true, false],
   ["getFloat32", 4, false, true], ["getFloat64", 8, false, true]
  ].forEach(function (spec) {
    defMethod(DataViewProto, spec[0],
      function (offset, littleEndian) {
        var rec = dataViewState.get(this);
        if (!rec) throw new TypeError(spec[0] + ": not a DataView");
        var at = rec.byteOffset +
          (Math.floor(Number(offset)) || 0);
        var slice = bufSliceArray(
          bufferState.get(rec.buffer), at, at + spec[1]);
        if (!littleEndian && spec[1] > 1) slice.reverse();
        var fake = {
          buffer: makeArrayBuffer(slice), byteOffset: 0,
          length: 1, size: spec[1], signed: spec[2],
          float: spec[3], clamped: false
        };
        return viewRead(fake, 0);
      });
    var setter = "set" + spec[0].slice(3);
    defMethod(DataViewProto, setter,
      function (offset, value, littleEndian) {
        var rec = dataViewState.get(this);
        if (!rec) throw new TypeError(setter + ": not a DataView");
        var at = rec.byteOffset +
          (Math.floor(Number(offset)) || 0);
        var fakeBuffer = makeArrayBufferLen(spec[1]);
        var fake = {
          buffer: fakeBuffer, byteOffset: 0, length: 1,
          size: spec[1], signed: spec[2], float: spec[3],
          clamped: false
        };
        viewWrite(fake, 0, value);
        var encoded = bufSliceArray(
          bufferState.get(fakeBuffer), 0, spec[1]);
        if (!littleEndian && spec[1] > 1) encoded.reverse();
        bufWriteArray(bufferState.get(rec.buffer), at,
                      encoded, 0, spec[1]);
      });
  });
  defineGlobal("ArrayBuffer", ArrayBufferCtor);
  defineGlobal("DataView", DataViewCtor);
  // Byte extraction shared by Blob parts / WS send /
  // TextDecoder input / fetch bodies: ArrayBuffer, any view
  // (incl. DataView), or null.
  function bytesOfBufferSource(value) {
    if (!value || typeof value !== "object") return null;
    var direct = bufferBytesOf(value);
    if (direct) return bufSliceArray(direct, 0, direct.len);
    var rec = viewState.get(value);
    if (rec) {
      var len = rec.dataView ? rec.length
        : rec.length * rec.size;
      return bufSliceArray(bufferState.get(rec.buffer),
        rec.byteOffset, rec.byteOffset + len);
    }
    return null;
  }

  // --- atob / btoa (tab.rs forgiving-base64 shapes) ---
  function atobFn(data) {
    var text = domString(data).replace(/[ \t\n\f\r]/g, "");
    if (text.length % 4 === 1) {
      throw domError("InvalidCharacterError",
        "atob: invalid base64 input");
    }
    if (text.length % 4 === 2) text += "==";
    else if (text.length % 4 === 3) text += "=";
    var pad = 0;
    while (pad < text.length &&
           text[text.length - 1 - pad] === "=") pad++;
    if (pad > 2) {
      throw domError("InvalidCharacterError",
        "atob: invalid base64 input");
    }
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (ch === "=") {
        if (i < text.length - pad) {
          throw domError("InvalidCharacterError",
            "atob: invalid base64 input");
        }
      } else if (!/[A-Za-z0-9+\/]/.test(ch)) {
        throw domError("InvalidCharacterError",
          "atob: invalid base64 input");
      }
    }
    var bytes = b64Decode(text);
    var out = "";
    for (var j = 0; j < bytes.length; j++) {
      out += String.fromCharCode(bytes[j]);
    }
    return out;
  }
  function btoaFn(data) {
    var text = domString(data);
    var bytes = [];
    for (var i = 0; i < text.length; i++) {
      var code = text.charCodeAt(i);
      if (code > 0xff) {
        throw domError("InvalidCharacterError",
          "btoa: string contains a character that cannot " +
          "be represented in Latin-1");
      }
      bytes.push(code);
    }
    return b64Encode(bytes);
  }
  defineGlobal("atob", atobFn);
  defineGlobal("btoa", btoaFn);

  // --- Blob / File / FileReader (blob.rs + api178.js) ---
  var blobState = new WeakMap(); // Blob -> {bytes, type}
  var BlobProto = {};
  Object.defineProperty(BlobProto, Symbol.toStringTag,
    { value: "Blob", configurable: true });
  function normalizeMime(raw) {
    var text = String(raw).trim().toLowerCase();
    // Spec: lowercased; empty unless every char is in the
    // HTTP token / separator set and a "/" is present in
    // the essence. Parameters are kept.
    if (!text || /[^\x20-\x7e]/.test(text)) return "";
    var essence = text.split(";")[0].trim();
    var slash = false, valid = essence.length > 0;
    for (var i = 0; i < essence.length && valid; i++) {
      var ch = essence[i];
      if (ch === "/") {
        if (slash) valid = false;
        slash = true;
      } else if (!/[a-z0-9!#$&^_.+-]/.test(ch)) {
        valid = false;
      }
    }
    return valid && slash ? text : "";
  }
  function blobPartBytes(part) {
    if (part && typeof part === "object") {
      var known = blobState.get(part);
      if (known) return known.bytes.slice();
      var source = bytesOfBufferSource(part);
      if (source) return source;
    }
    return utf8Encode(domString(part));
  }
  function makeBlob(bytes, type, proto) {
    var obj = Object.create(proto || BlobProto);
    blobState.set(obj, { bytes: bytes.slice(), type: type });
    return obj;
  }
  function blobRecord(self, what) {
    var rec = (self && typeof self === "object")
      ? blobState.get(self) : undefined;
    if (!rec) {
      throw new TypeError(what);
    }
    return rec;
  }
  var BlobCtor = function Blob(parts, options) {
    if (!(this instanceof BlobCtor)) {
      throw new TypeError("Blob constructor requires new");
    }
    var bytes = [];
    if (parts !== undefined && parts !== null) {
      // Array.from shape (blob.rs): any iterable, and a
      // string iterates its characters.
      var list;
      if (typeof parts === "string") list = parts.split("");
      else if (Array.isArray(parts)) list = parts;
      else if (typeof parts[Symbol.iterator] === "function") {
        list = [];
        var it = parts[Symbol.iterator]();
        var step;
        while (!(step = it.next()).done) list.push(step.value);
      } else if (typeof parts.length === "number") {
        list = Array.prototype.slice.call(parts);
      } else {
        list = [];
      }
      list.forEach(function (part) {
        bytes = bytes.concat(blobPartBytes(part));
      });
    }
    var mime = "", nativeEndings = false;
    if (options && typeof options === "object") {
      if (options.type !== undefined) {
        mime = normalizeMime(domString(options.type));
      }
      if (options.endings !== undefined) {
        nativeEndings = domString(options.endings) === "native";
      }
    }
    if (nativeEndings) {
      var converted = [], prevCr = false;
      bytes.forEach(function (b) {
        if (b === 10 && !prevCr) converted.push(13);
        converted.push(b);
        prevCr = b === 13;
      });
      bytes = converted;
    }
    blobState.set(this, { bytes: bytes.slice(), type: mime });
    return this;
  };
  BlobCtor.prototype = BlobProto;
  Object.defineProperty(BlobProto, "constructor",
    { value: BlobCtor, writable: true, configurable: true });
  defGetter(BlobProto, "size", function () {
    var rec = blobState.get(this);
    if (!rec) throw new TypeError("called on a non-Blob object");
    return rec.bytes.length;
  });
  defGetter(BlobProto, "type", function () {
    var rec = blobState.get(this);
    if (!rec) throw new TypeError("called on a non-Blob object");
    return rec.type;
  });
  defMethod(BlobProto, "slice",
    function (start, end, contentType) {
      var rec = blobRecord(this,
        "slice called on a non-Blob object");
      var size = rec.bytes.length;
      function endpoint(value, fallback) {
        if (value === undefined || value === null) {
          return fallback;
        }
        var n = Math.floor(Number(value));
        if (isNaN(n)) n = 0;
        return n < 0 ? Math.max(size + n, 0)
                     : Math.min(n, size);
      }
      var from = endpoint(start, 0);
      var to = endpoint(end, size);
      var range = to > from ? rec.bytes.slice(from, to) : [];
      var mime = contentType === undefined ? ""
        : normalizeMime(domString(contentType));
      return makeBlob(range, mime, BlobProto);
    });
  defMethod(BlobProto, "text", function () {
    var rec = blobRecord(this, "called on a non-Blob object");
    return Promise.resolve(utf8Decode(rec.bytes));
  });
  defMethod(BlobProto, "arrayBuffer", function () {
    var rec = blobRecord(this, "called on a non-Blob object");
    return Promise.resolve(makeArrayBuffer(rec.bytes));
  });
  defMethod(BlobProto, "bytes", function () {
    var rec = blobRecord(this, "called on a non-Blob object");
    return Promise.resolve(bytesToUint8(rec.bytes));
  });
  // stream(): api178.js shape (one chunk, then close),
  // installed after ReadableStream below via this hook.
  var blobStreamImpl = null;
  defMethod(BlobProto, "stream", function () {
    var rec = blobRecord(this, "called on a non-Blob object");
    return blobStreamImpl(rec.bytes.slice());
  });
  defineGlobal("Blob", BlobCtor);

  // File (api178.js class extends Blob): name/lastModified/
  // webkitRelativePath own properties.
  var FileProto = Object.create(BlobProto);
  Object.defineProperty(FileProto, Symbol.toStringTag,
    { value: "File", configurable: true });
  var fileMeta = new WeakMap();
  var FileCtor = function File(bits, name, options) {
    if (!(this instanceof FileCtor)) {
      throw new TypeError("File constructor requires new");
    }
    if (name === undefined) {
      throw new TypeError("File constructor: name is required");
    }
    var blob = new BlobCtor(bits, options);
    var rec = blobState.get(blob);
    blobState.set(this,
      { bytes: rec.bytes.slice(), type: rec.type });
    fileMeta.set(this, {
      name: domString(name),
      lastModified: options &&
          options.lastModified !== undefined
        ? Number(options.lastModified) : Date.now()
    });
    return this;
  };
  defGetter(FileProto, "name", function () {
    var m = fileMeta.get(this);
    if (!m) throw new TypeError("called on a non-File object");
    return m.name;
  });
  defGetter(FileProto, "lastModified", function () {
    var m = fileMeta.get(this);
    if (!m) throw new TypeError("called on a non-File object");
    return m.lastModified;
  });
  defGetter(FileProto, "webkitRelativePath", function () {
    if (!fileMeta.has(this)) {
      throw new TypeError("called on a non-File object");
    }
    return "";
  });
  FileCtor.prototype = FileProto;
  Object.defineProperty(FileProto, "constructor",
    { value: FileCtor, writable: true, configurable: true });
  defineGlobal("File", FileCtor);

  // FileReader (api178.js): loadstart synchronously, then
  // load/loadend from the blob's arrayBuffer promise;
  // abort() during LOADING fires abort/loadend and drops
  // the result. readAsText ignores the encoding argument
  // (api178 does; UTF-8 always).
  var FileReaderProto = Object.create(EventTargetProto);
  Object.defineProperty(FileReaderProto, Symbol.toStringTag,
    { value: "FileReader", configurable: true });
  var readerState = new WeakMap();
  function fileReaderRead(self, blob, mode, encoding) {
    var st = readerState.get(self);
    if (!st) {
      throw new TypeError(
        "called on a non-FileReader object");
    }
    if (st.readyState === 1) {
      throw domError("InvalidStateError",
        "FileReader is busy");
    }
    st.readyState = 1;
    st.aborted = false;
    firePlain(self, "loadstart");
    function done(result) {
      if (st.aborted) return;
      st.readyState = 2;
      st.result = result;
      firePlain(self, "load");
      firePlain(self, "loadend");
    }
    function fail(error) {
      if (st.aborted) return;
      st.readyState = 2;
      st.error = error;
      firePlain(self, "error");
      firePlain(self, "loadend");
    }
    var rec = (blob && typeof blob === "object")
      ? blobState.get(blob) : undefined;
    if (!rec) {
      // api178 calls blob.arrayBuffer() and the throw
      // propagates synchronously out of _read.
      throw new TypeError(
        "readAs*: argument is not a Blob");
    }
    Promise.resolve(makeArrayBuffer(rec.bytes)).then(
      function (buf) {
        var bufRec = bufferBytesOf(buf);
        var bytes = bufSliceArray(bufRec, 0, bufRec.len);
        firePlain(self, "progress",
          { loaded: bytes.length, total: bytes.length,
            lengthComputable: true });
        if (mode === "arrayBuffer") {
          done(buf);
        } else if (mode === "text") {
          if (encoding) {
            try {
              done(new TextDecoderCtor(encoding).decode(
                bytesToUint8(bytes)));
            } catch (e) {
              done(utf8Decode(bytes));
            }
          } else {
            done(utf8Decode(bytes));
          }
        } else {
          var binary = "";
          bytes.forEach(function (b) {
            binary += String.fromCharCode(b);
          });
          if (mode === "binary") {
            done(binary);
          } else {
            done("data:" +
              (rec.type || "application/octet-stream") +
              ";base64," + btoaFn(binary));
          }
        }
      }, fail);
  }
  var FileReaderCtor = function FileReader() {
    if (!(this instanceof FileReaderCtor)) {
      throw new TypeError(
        "FileReader constructor requires new");
    }
    var obj = this;
    readerState.set(obj, {
      readyState: 0, result: null, error: null,
      aborted: false
    });
    wireHandlers(obj,
      ["load", "error", "loadstart", "loadend", "progress",
       "abort"]);
    return obj;
  };
  FileReaderCtor.prototype = FileReaderProto;
  Object.defineProperty(FileReaderProto, "constructor",
    { value: FileReaderCtor, writable: true,
      configurable: true });
  FileReaderCtor.EMPTY = 0;
  FileReaderCtor.LOADING = 1;
  FileReaderCtor.DONE = 2;
  [["EMPTY", 0], ["LOADING", 1], ["DONE", 2]]
    .forEach(function (pair) {
      Object.defineProperty(FileReaderProto, pair[0],
        { value: pair[1], enumerable: true });
    });
  ["readyState", "result", "error"].forEach(function (name) {
    defGetter(FileReaderProto, name, function () {
      var st = readerState.get(this);
      return st ? st[name] : null;
    });
  });
  defMethod(FileReaderProto, "readAsArrayBuffer",
    function (blob) { fileReaderRead(this, blob, "arrayBuffer"); });
  defMethod(FileReaderProto, "readAsText",
    function (blob, encoding) {
      fileReaderRead(this, blob, "text",
        encoding === undefined ? null : domString(encoding));
    });
  defMethod(FileReaderProto, "readAsDataURL",
    function (blob) { fileReaderRead(this, blob, "dataURL"); });
  defMethod(FileReaderProto, "readAsBinaryString",
    function (blob) { fileReaderRead(this, blob, "binary"); });
  defMethod(FileReaderProto, "abort", function () {
    var st = readerState.get(this);
    if (!st || st.readyState !== 1) return;
    st.aborted = true;
    st.readyState = 2;
    st.result = null;
    firePlain(this, "abort");
    firePlain(this, "loadend");
  });
  defineGlobal("FileReader", FileReaderCtor);

  // --- URL (dom.rs install_url + api178.js extras) ---
  // The parsed parts live host-side (op 1079, url crate);
  // the object keeps the current parts + href text, setters
  // round-trip one op. searchParams is the stage-G
  // URLSearchParams object, live-synced both ways (the
  // QuickJS shared-UrlEntry shape).
  var urlState = new WeakMap(); // URL -> {parts, params}
  var UrlProto = {};
  Object.defineProperty(UrlProto, Symbol.toStringTag,
    { value: "URL", configurable: true });
  function urlParse(input, base) {
    return hostJson(OP_URL, "parse",
      { input: input, base: base === undefined ? null : base });
  }
  function refreshParams(st) {
    if (!st.params) return;
    st.params.__entries = st.parts.queryPairs.map(
      function (pair) { return [pair[0], pair[1]]; });
    if (st.parts.query) {
      st.params.__rawText = st.parts.query;
    } else {
      delete st.params.__rawText;
    }
  }
  function applyUrlParts(st, parts) {
    if (parts && parts.ok) {
      st.parts = parts;
      refreshParams(st);
    }
  }
  function urlSet(st, prop, value) {
    var parts = hostJson(OP_URL, "set", {
      href: st.parts.href, prop: prop, value: value
    });
    applyUrlParts(st, parts);
  }
  var UrlCtor = function URL(input, base) {
    if (!(this instanceof UrlCtor)) {
      throw new TypeError("URL constructor requires new");
    }
    var inputText = domString(input);
    var baseText;
    if (base !== undefined && base !== null) {
      var baseState = (base && typeof base === "object")
        ? urlState.get(base) : undefined;
      baseText = baseState ? baseState.parts.href
                           : domString(base);
    }
    var parts = urlParse(inputText, baseText);
    if (!parts || !parts.ok) {
      throw new TypeError("Invalid URL");
    }
    urlState.set(this, { parts: parts, params: null });
    return this;
  };
  UrlCtor.prototype = UrlProto;
  Object.defineProperty(UrlProto, "constructor",
    { value: UrlCtor, writable: true, configurable: true });
  function urlRecord(self) {
    return (self && typeof self === "object")
      ? urlState.get(self) : undefined;
  }
  ["href", "protocol", "host", "hostname", "port",
   "pathname", "search", "hash"].forEach(function (prop) {
    defAccessor(UrlProto, prop,
      function () {
        var st = urlRecord(this);
        return st ? st.parts[prop] : "";
      },
      function (value) {
        var st = urlRecord(this);
        if (st) urlSet(st, prop, domString(value));
      });
  });
  defGetter(UrlProto, "origin", function () {
    var st = urlRecord(this);
    return st ? st.parts.origin : "";
  });
  // username/password: api178.js parses/rebuilds href with
  // this regex (the url crate getters agree on read; the
  // setter shape is the shim's).
  var authRe = /^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^/?#@]*)@/;
  defAccessor(UrlProto, "username",
    function () {
      var st = urlRecord(this);
      if (!st) return "";
      var m = authRe.exec(st.parts.href);
      if (!m) return "";
      return decodeURIComponent(m[2].split(":")[0] || "");
    },
    function (v) {
      var st = urlRecord(this);
      if (!st) return;
      var href = st.parts.href;
      var m = authRe.exec(href);
      var pass = m && m[2].indexOf(":") >= 0
        ? ":" + m[2].split(":").slice(1).join(":") : "";
      var auth = v ? encodeURIComponent(v) + pass + "@"
        : (pass ? pass.slice(1) + "@" : "");
      urlSet(st, "href", m
        ? href.replace(authRe, "$1" + auth)
        : href.replace(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)/,
            "$1" + auth));
    });
  defAccessor(UrlProto, "password",
    function () {
      var st = urlRecord(this);
      if (!st) return "";
      var m = authRe.exec(st.parts.href);
      if (!m || m[2].indexOf(":") < 0) return "";
      return decodeURIComponent(
        m[2].split(":").slice(1).join(":"));
    },
    function (v) {
      var st = urlRecord(this);
      if (!st) return;
      var href = st.parts.href;
      var m = authRe.exec(href);
      var user = m ? m[2].split(":")[0] : "";
      var auth = user +
        (v ? ":" + encodeURIComponent(v) : "") + "@";
      urlSet(st, "href", m
        ? href.replace(authRe, "$1" + auth)
        : href.replace(/^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)/,
            "$1" + auth));
    });
  defGetter(UrlProto, "searchParams", function () {
    var st = urlRecord(this);
    if (!st) {
      throw new TypeError("called on a non-URL object");
    }
    if (st.params) return st.params;
    var params = new globalThis.URLSearchParams(
      st.parts.queryPairs.map(function (pair) {
        return [pair[0], pair[1]];
      }));
    if (st.parts.query) params.__rawText = st.parts.query;
    st.params = params;
    // Live sync params -> URL: wrap the mutators (the
    // stage-G prototype methods do the entry work).
    ["set", "append", "delete", "sort"].forEach(
      function (name) {
        var original = params[name];
        if (typeof original !== "function") return;
        params[name] = function () {
          var result = original.apply(params, arguments);
          urlSet(st, "search", params.toString());
          return result;
        };
      });
    return params;
  });
  defMethod(UrlProto, "toString", function () {
    var st = urlRecord(this);
    return st ? st.parts.href : "";
  });
  defMethod(UrlProto, "toJSON", function () {
    var st = urlRecord(this);
    return st ? st.parts.href : "";
  });
  UrlCtor.canParse = function (url, base) {
    try {
      new UrlCtor(url, base);
      return true;
    } catch (e) {
      return false;
    }
  };
  UrlCtor.parse = function (url, base) {
    try {
      return new UrlCtor(url, base);
    } catch (e) {
      return null;
    }
  };
  // createObjectURL/revokeObjectURL (dom.rs): blob:<origin>/
  // <serial>, mapping kept here (fetch(blob:) does not read
  // it on either engine yet -- the record-102 gap).
  var blobUrls = new Map();
  var nextBlobUrlId = 1;
  UrlCtor.createObjectURL = function (blob) {
    // MediaSource (MSE record): register the blob URL
    // host-side so video.src resolves back to it.
    var mseId = globalThis.__plutoMseIdOf
      ? globalThis.__plutoMseIdOf(blob) : null;
    if (mseId !== null && mseId !== undefined) {
      var mseDocUrl = hStr(OP_MISC, 0, "documentUrl") || "";
      var mseOrigin = "null";
      if (mseDocUrl) {
        var mseParts = urlParse(mseDocUrl);
        if (mseParts && mseParts.ok &&
            (mseParts.protocol === "http:" ||
             mseParts.protocol === "https:")) {
          mseOrigin = mseParts.origin;
        }
      }
      var mseUrl = "blob:" + mseOrigin + "/" + (nextBlobUrlId++);
      blobUrls.set(mseUrl, blob);
      if (globalThis.__plutoMseRegisterBlobUrl) {
        globalThis.__plutoMseRegisterBlobUrl(mseId, mseUrl);
      }
      return mseUrl;
    }
    var rec = (blob && typeof blob === "object")
      ? blobState.get(blob) : undefined;
    if (!rec) {
      throw new TypeError("createObjectURL requires a Blob");
    }
    var docUrl = hStr(OP_MISC, 0, "documentUrl") || "";
    var origin = "null";
    if (docUrl) {
      var parts = urlParse(docUrl);
      if (parts && parts.ok &&
          (parts.protocol === "http:" ||
           parts.protocol === "https:")) {
        origin = parts.origin;
      }
    }
    var url = "blob:" + origin + "/" + (nextBlobUrlId++);
    blobUrls.set(url, blob);
    return url;
  };
  UrlCtor.revokeObjectURL = function (url) {
    blobUrls.delete(domString(url));
    if (globalThis.__plutoMseRevokeBlobUrl) {
      globalThis.__plutoMseRevokeBlobUrl(domString(url));
    }
  };
  defineGlobal("URL", UrlCtor);

  // --- TextEncoder / TextDecoder (text_encoding.rs) ---
  var TextEncoderProto = {};
  Object.defineProperty(TextEncoderProto, Symbol.toStringTag,
    { value: "TextEncoder", configurable: true });
  var encoderState = new WeakSet();
  var TextEncoderCtor = function TextEncoder() {
    if (!(this instanceof TextEncoderCtor)) {
      throw new TypeError(
        "TextEncoder constructor requires new");
    }
    encoderState.add(this);
    return this;
  };
  TextEncoderCtor.prototype = TextEncoderProto;
  Object.defineProperty(TextEncoderProto, "constructor",
    { value: TextEncoderCtor, writable: true,
      configurable: true });
  defGetter(TextEncoderProto, "encoding", function () {
    if (!encoderState.has(this)) {
      throw new TypeError("called on a non-TextEncoder object");
    }
    return "utf-8";
  });
  defMethod(TextEncoderProto, "encode", function (input) {
    if (!encoderState.has(this)) {
      throw new TypeError("called on a non-TextEncoder object");
    }
    var str = input === undefined ? "" : domString(input);
    return bytesToUint8(utf8Encode(str));
  });
  defMethod(TextEncoderProto, "encodeInto",
    function (source, destination) {
      if (!encoderState.has(this)) {
        throw new TypeError(
          "called on a non-TextEncoder object");
      }
      var dest = (destination &&
          typeof destination === "object")
        ? viewState.get(destination) : undefined;
      if (!dest || dest.kind.name !== "Uint8Array") {
        throw new TypeError(
          "encodeInto: destination must be a Uint8Array");
      }
      var str = domString(source);
      var read = 0, written = 0;
      while (read < str.length) {
        var code = str.charCodeAt(read);
        var units = 1, text;
        if (code >= 0xd800 && code <= 0xdbff &&
            read + 1 < str.length) {
          var lo = str.charCodeAt(read + 1);
          if (lo >= 0xdc00 && lo <= 0xdfff) {
            units = 2;
            text = str.slice(read, read + 2);
          } else {
            text = "\ufffd";
          }
        } else if (code >= 0xd800 && code <= 0xdfff) {
          text = "\ufffd";
        } else {
          text = str[read];
        }
        var bytes = utf8Encode(text);
        if (written + bytes.length > dest.length) break;
        for (var i = 0; i < bytes.length; i++) {
          viewWrite(dest, written + i, bytes[i]);
        }
        written += bytes.length;
        read += units;
      }
      return { read: read, written: written };
    });
  defineGlobal("TextEncoder", TextEncoderCtor);

  var TextDecoderProto = {};
  Object.defineProperty(TextDecoderProto, Symbol.toStringTag,
    { value: "TextDecoder", configurable: true });
  var decoderIds = new WeakMap();
  var decoderMeta = new WeakMap();
  function textDecodeCall(kind, request) {
    var answer = hostJson(OP_TEXT_DECODE, kind, request);
    if (!answer || !answer.ok) {
      var name = answer ? answer.name : "TypeError";
      var message = answer ? answer.message : "decode failed";
      if (name === "RangeError") throw new RangeError(message);
      throw new TypeError(message);
    }
    return answer;
  }
  var TextDecoderCtor = function TextDecoder(label, options) {
    if (!(this instanceof TextDecoderCtor)) {
      throw new TypeError(
        "TextDecoder constructor requires new");
    }
    var name = label === undefined ? "utf-8" : domString(label);
    var fatal = !!(options && options.fatal);
    var ignoreBOM = !!(options && options.ignoreBOM);
    var answer = textDecodeCall("new", {
      label: name, fatal: fatal, ignoreBOM: ignoreBOM
    });
    decoderIds.set(this, answer.id);
    decoderMeta.set(this, {
      encoding: answer.name, fatal: fatal,
      ignoreBOM: ignoreBOM
    });
    return this;
  };
  TextDecoderCtor.prototype = TextDecoderProto;
  Object.defineProperty(TextDecoderProto, "constructor",
    { value: TextDecoderCtor, writable: true,
      configurable: true });
  ["encoding", "fatal", "ignoreBOM"].forEach(function (prop) {
    defGetter(TextDecoderProto, prop, function () {
      var meta = decoderMeta.get(this);
      if (!meta) {
        throw new TypeError(
          "called on a non-TextDecoder object");
      }
      return meta[prop];
    });
  });
  defMethod(TextDecoderProto, "decode",
    function (input, options) {
      var id = decoderIds.get(this);
      if (id === undefined) {
        throw new TypeError("argument is not a TextDecoder");
      }
      var bytes;
      if (input === undefined) bytes = [];
      else {
        bytes = bytesOfBufferSource(input);
        if (!bytes) {
          throw new TypeError(
            "decode: input must be a BufferSource");
        }
      }
      var answer = textDecodeCall("decode", {
        id: id, bytesB64: b64Encode(bytes),
        stream: !!(options && options.stream)
      });
      return answer.text;
    });
  defineGlobal("TextDecoder", TextDecoderCtor);

  // --- Streams (streams.rs + api178.js shim) ---
  // ReadableStream: the api178 wrapped-constructor shape
  // (queue/waiters/pull/cancel, reader as a plain object
  // with closed/read/cancel/releaseLock, BYOB TypeError),
  // on a real prototype so Response.body (below) and
  // JS-constructed streams share instanceof. Queuing
  // strategy highWaterMark/size are honoured for
  // desiredSize (api178 ignores strategy: desiredSize is
  // 1 - queue.length, which the default strategy
  // reproduces exactly).
  var readableState = new WeakMap();
  var ReadableProto = {};
  Object.defineProperty(ReadableProto, Symbol.toStringTag,
    { value: "ReadableStream", configurable: true });
  function strategyOf(strategy, defaultHwm) {
    var hwm = defaultHwm;
    var sizeFn = null;
    if (strategy && typeof strategy === "object") {
      if (typeof strategy.highWaterMark === "number") {
        hwm = strategy.highWaterMark;
      }
      if (typeof strategy.size === "function") {
        sizeFn = strategy.size;
      }
    }
    return { hwm: hwm, sizeFn: sizeFn };
  }
  function chunkSize(strategy, chunk) {
    if (!strategy.sizeFn) return 1;
    var n = Number(strategy.sizeFn(chunk));
    return isNaN(n) || n < 0 ? 0 : n;
  }
  function makeReadable(source, strategy, target) {
    var obj = target || Object.create(ReadableProto);
    var strat = strategyOf(strategy, 1);
    var st = {
      queue: [], queueSize: 0, waiters: [], closed: false,
      errored: null, hasError: false, locked: false,
      pulling: false, pullAgain: false, source: source || null,
      strategy: strat, controller: null
    };
    readableState.set(obj, st);
    var controller = {
      enqueue: function (chunk) {
        if (st.closed || st.hasError) {
          throw new TypeError("ReadableStream is closed");
        }
        if (st.waiters.length) {
          st.waiters.shift().resolve(
            { value: chunk, done: false });
          st.pull();
        } else {
          st.queue.push(chunk);
          st.queueSize += chunkSize(strat, chunk);
          if (strat.hwm - st.queueSize > 0) st.pull();
        }
      },
      close: function () {
        if (st.closed) return;
        st.closed = true;
        while (st.waiters.length) {
          st.waiters.shift().resolve(
            { value: undefined, done: true });
        }
      },
      error: function (e) {
        if (st.closed || st.hasError) return;
        st.hasError = true;
        st.errored = e;
        while (st.waiters.length) {
          st.waiters.shift().reject(e);
        }
      }
    };
    Object.defineProperty(controller, "desiredSize", {
      enumerable: true, configurable: true,
      get: function () {
        return st.closed || st.hasError ? null
          : strat.hwm - st.queueSize;
      }
    });
    st.controller = controller;
    st.pull = function () {
      if (!st.source || !st.source.pull ||
          st.closed || st.hasError) {
        return;
      }
      if (st.pulling) { st.pullAgain = true; return; }
      st.pulling = true;
      Promise.resolve()
        .then(function () { return st.source.pull(controller); })
        .then(function () {
          st.pulling = false;
          if (st.pullAgain) {
            st.pullAgain = false;
            st.pull();
          }
        }, function (e) {
          st.pulling = false;
          controller.error(e);
        });
    };
    if (st.source && st.source.start) {
      Promise.resolve()
        .then(function () { return st.source.start(controller); })
        .then(function () { st.pull(); },
              function (e) { controller.error(e); });
    } else {
      st.pull();
    }
    return obj;
  }
  function readableRecord(self, what) {
    var st = (self && typeof self === "object")
      ? readableState.get(self) : undefined;
    if (!st) throw new TypeError(what);
    return st;
  }
  var ReadableCtor = function ReadableStream(source, strategy) {
    if (!(this instanceof ReadableCtor)) {
      throw new TypeError(
        "ReadableStream constructor requires new");
    }
    return makeReadable(source, strategy, this);
  };
  ReadableCtor.prototype = ReadableProto;
  Object.defineProperty(ReadableProto, "constructor",
    { value: ReadableCtor, writable: true, configurable: true });
  defGetter(ReadableProto, "locked", function () {
    var st = readableState.get(this);
    return st ? st.locked : false;
  });
  defMethod(ReadableProto, "getReader", function (options) {
    var st = readableRecord(this,
      "getReader: not a ReadableStream");
    if (options && options.mode === "byob") {
      throw new TypeError("BYOB readers are not supported");
    }
    if (st.locked) {
      throw new TypeError("ReadableStream is locked");
    }
    st.locked = true;
    return makeReader(this, st);
  });
  var ReaderProto = {};
  Object.defineProperty(ReaderProto, Symbol.toStringTag,
    { value: "ReadableStreamDefaultReader",
      configurable: true });
  var readerState = new WeakMap();
  function makeReader(stream, st) {
    var closedResolve, closedReject;
    var closedPromise = new Promise(function (res, rej) {
      closedResolve = res;
      closedReject = rej;
    });
    closedPromise.catch(function () {});
    var reader = Object.create(ReaderProto);
    readerState.set(reader, { stream: stream, st: st });
    Object.defineProperty(reader, "closed", {
      enumerable: true, configurable: true,
      get: function () { return closedPromise; }
    });
    reader.read = function () {
      if (st.queue.length) {
        var value = st.queue.shift();
        st.queueSize -= chunkSize(st.strategy, value);
        st.pull();
        return Promise.resolve({ value: value, done: false });
      }
      if (st.hasError) return Promise.reject(st.errored);
      if (st.closed) {
        return Promise.resolve(
          { value: undefined, done: true });
      }
      st.pull();
      return new Promise(function (resolve, reject) {
        st.waiters.push({
          resolve: function (r) {
            if (r.done) closedResolve();
            resolve(r);
          },
          reject: function (e) {
            closedReject(e);
            reject(e);
          }
        });
      });
    };
    reader.cancel = function (reason) {
      st.controller.close();
      closedResolve();
      return st.source && st.source.cancel
        ? Promise.resolve(st.source.cancel(reason))
        : Promise.resolve();
    };
    reader.releaseLock = function () { st.locked = false; };
    return reader;
  }
  var ReaderCtor =
    function ReadableStreamDefaultReader(stream) {
      if (!(this instanceof ReaderCtor)) {
        throw new TypeError(
          "ReadableStreamDefaultReader constructor " +
          "requires new");
      }
      var st = (stream && typeof stream === "object")
        ? readableState.get(stream) : undefined;
      if (!st) {
        throw new TypeError(
          "ReadableStreamDefaultReader: not a ReadableStream");
      }
      if (st.locked) {
        throw new TypeError("ReadableStream is locked");
      }
      st.locked = true;
      var reader = makeReader(stream, st);
      Object.setPrototypeOf(reader,
        Object.getPrototypeOf(this));
      return reader;
    };
  ReaderCtor.prototype = ReaderProto;
  Object.defineProperty(ReaderProto, "constructor",
    { value: ReaderCtor, writable: true, configurable: true });
  defineGlobal("ReadableStreamDefaultReader", ReaderCtor);
  var ReadableControllerProto = {};
  defineGlobal("ReadableStreamDefaultController",
    illegalGlobal("ReadableStreamDefaultController",
      ReadableControllerProto));
  defMethod(ReadableProto, "cancel", function (reason) {
    var st = readableRecord(this,
      "cancel: not a ReadableStream");
    st.controller.close();
    return st.source && st.source.cancel
      ? Promise.resolve(st.source.cancel(reason))
      : Promise.resolve();
  });
  ReadableCtor.from = function (iterable) {
    var it = iterable[Symbol.asyncIterator]
      ? iterable[Symbol.asyncIterator]()
      : iterable[Symbol.iterator]();
    return makeReadable({
      pull: function (controller) {
        return Promise.resolve(it.next()).then(
          function (step) {
            if (step.done) controller.close();
            else controller.enqueue(step.value);
          });
      },
      cancel: function () { if (it.return) it.return(); }
    });
  };
  defMethod(ReadableProto, "tee", function () {
    var reader = ReadableProto.getReader.call(this);
    var branches = [[], []];
    var waiters = [[], []];
    var done = false, error = null, hasError = false;
    var reading = false;
    function pump() {
      if (reading) return;
      reading = true;
      reader.read().then(function (step) {
        if (step.done) done = true;
        else {
          branches[0].push(step.value);
          branches[1].push(step.value);
        }
      }, function (e) {
        error = e;
        hasError = true;
        done = true;
      }).then(function () {
        reading = false;
        var pending = waiters[0].concat(waiters[1]);
        waiters[0].length = 0;
        waiters[1].length = 0;
        pending.forEach(function (w) { w(); });
      });
    }
    function make(i) {
      return makeReadable({
        pull: function (controller) {
          function attempt() {
            if (branches[i].length) {
              controller.enqueue(branches[i].shift());
              return undefined;
            }
            if (done) {
              if (hasError) controller.error(error);
              else controller.close();
              return undefined;
            }
            pump();
            return new Promise(function (resolve) {
              waiters[i].push(resolve);
            }).then(attempt);
          }
          return attempt();
        }
      });
    }
    return [make(0), make(1)];
  });
  defMethod(ReadableProto, "pipeTo",
    function (dest, options) {
      var reader = ReadableProto.getReader.call(this);
      var writer = dest.getWriter();
      var signal = options && options.signal;
      function step() {
        if (signal && signal.aborted) {
          return Promise.reject(signal.reason);
        }
        return reader.read().then(function (r) {
          if (r.done) {
            if (!options || !options.preventClose) {
              return writer.close();
            }
            return undefined;
          }
          return writer.write(r.value).then(step);
        });
      }
      return step().then(function () {
        reader.releaseLock();
        writer.releaseLock();
      }, function (e) {
        var chain = Promise.resolve();
        if (!options || !options.preventAbort) {
          chain = chain.then(function () {
            return writer.abort(e);
          }).then(function () {}, function () {});
        }
        if (!options || !options.preventCancel) {
          chain = chain.then(function () {
            return reader.cancel(e);
          }).then(function () {}, function () {});
        }
        return chain.then(function () {
          reader.releaseLock();
          writer.releaseLock();
          throw e;
        });
      });
    });
  defMethod(ReadableProto, "pipeThrough",
    function (transform, options) {
      ReadableProto.pipeTo.call(this, transform.writable,
        options).catch(function () {});
      return transform.readable;
    });
  defMethod(ReadableProto, "values", function () {
    var reader = ReadableProto.getReader.call(this);
    var iterator = {
      next: function () {
        return reader.read().then(function (r) {
          if (r.done) reader.releaseLock();
          return { value: r.value, done: r.done };
        });
      },
      return: function () {
        return reader.cancel().then(function () {
          reader.releaseLock();
          return { done: true };
        });
      }
    };
    iterator[Symbol.asyncIterator] = function () {
      return iterator;
    };
    return iterator;
  });
  Object.defineProperty(ReadableProto, Symbol.asyncIterator, {
    writable: true, configurable: true,
    value: ReadableProto.values
  });
  defineGlobal("ReadableStream", ReadableCtor);
  blobStreamImpl = function (bytes) {
    return makeReadable({
      start: function (controller) {
        controller.enqueue(bytesToUint8(bytes));
        controller.close();
      }
    });
  };
  // Response.body (stage E body record): a real
  // ReadableStream; chunks arrive as byte arrays through
  // body.streamController, cancel marks the record.
  Object.defineProperty(globalThis, "__plutoMakeBodyStream", {
    writable: true, configurable: true,
    value: function (body) {
      var stream = makeReadable({
        cancel: function () { body.streamCancelled = true; }
      });
      var st = readableState.get(stream);
      var originalGetReader = stream.getReader;
      stream.getReader = function (options) {
        var reader = originalGetReader.call(stream, options);
        var originalRead = reader.read;
        reader.read = function () {
          body.disturbed = true;
          return originalRead.call(reader);
        };
        var originalCancel = reader.cancel;
        reader.cancel = function (reason) {
          body.disturbed = true;
          return originalCancel.call(reader, reason);
        };
        return reader;
      };
      var originalCancelStream = stream.cancel;
      stream.cancel = function (reason) {
        body.disturbed = true;
        return originalCancelStream.call(stream, reason);
      };
      body.streamController = {
        enqueue: function (bytes) {
          st.controller.enqueue(bytesToUint8(bytes));
        },
        close: function () { st.controller.close(); },
        error: function (e) { st.controller.error(e); }
      };
      if (body.complete || body.errored) {
        // A completed clone's stream closes/errors after
        // the buffered chunk makeResponseObject pushes
        // synchronously right after this returns.
        var errored = body.errored;
        var message = body.errorMessage;
        queueMicrotask(function () {
          if (errored) {
            st.controller.error(new TypeError(message));
          } else {
            st.controller.close();
          }
        });
      }
      return stream;
    }
  });
  Object.defineProperty(globalThis, "__plutoMakeArrayBuffer", {
    writable: true, configurable: true,
    value: function (bytes) { return makeArrayBuffer(bytes); }
  });
  Object.defineProperty(globalThis, "__plutoMakeBlob", {
    writable: true, configurable: true,
    value: function (bytes, type) {
      return makeBlob(bytes, normalizeMime(type || ""),
        BlobProto);
    }
  });
  Object.defineProperty(globalThis, "__plutoMakeFile", {
    writable: true, configurable: true,
    value: function (bytes, name, type, lastModified) {
      var file = makeBlob(bytes, normalizeMime(type || ""),
        FileProto);
      fileMeta.set(file, {
        name: String(name),
        lastModified: lastModified !== undefined
          ? Number(lastModified) : Date.now()
      });
      return file;
    }
  });
  Object.defineProperty(globalThis, "__plutoBodyBytes", {
    writable: true, configurable: true,
    value: function (body) {
      var rec = blobState.get(body);
      if (rec) return { bytes: rec.bytes.slice(), type: rec.type };
      var source = bytesOfBufferSource(body);
      if (source) return { bytes: source, type: "" };
      return null;
    }
  });

  // WritableStream (api178.js): writer write/close/abort/
  // releaseLock, ready/closed/desiredSize. Strategy
  // highWaterMark honoured in desiredSize/ready (api178:
  // desiredSize 1 unless errored, ready always resolved --
  // the default strategy with no pending write agrees).
  var writableState = new WeakMap();
  var WritableProto = {};
  Object.defineProperty(WritableProto, Symbol.toStringTag,
    { value: "WritableStream", configurable: true });
  var WriterProto = {};
  Object.defineProperty(WriterProto, Symbol.toStringTag,
    { value: "WritableStreamDefaultWriter",
      configurable: true });
  var writerState = new WeakMap();
  function makeWriter(stream, st) {
    if (st.writer) {
      throw new TypeError("WritableStream is locked");
    }
    var writer = Object.create(WriterProto);
    var wst = { stream: stream, st: st };
    wst.closed = new Promise(function (res, rej) {
      wst.closeRes = res;
      wst.closeRej = rej;
    });
    wst.closed.catch(function () {});
    writerState.set(writer, wst);
    st.writer = writer;
    st.writerState = wst;
    return writer;
  }
  function writerRecord(self) {
    var wst = (self && typeof self === "object")
      ? writerState.get(self) : undefined;
    if (!wst) {
      throw new TypeError(
        "called on a non-WritableStreamDefaultWriter object");
    }
    return wst;
  }
  defGetter(WriterProto, "closed", function () {
    return writerRecord(this).closed;
  });
  defGetter(WriterProto, "ready", function () {
    var wst = writerRecord(this);
    var st = wst.st;
    if (st.hasError) return Promise.reject(st.error);
    if (st.pendingSize < st.strategy.hwm) {
      return Promise.resolve();
    }
    if (!st.readyWaiters) st.readyWaiters = [];
    return new Promise(function (resolve, reject) {
      st.readyWaiters.push({ resolve: resolve, reject: reject });
    });
  });
  defGetter(WriterProto, "desiredSize", function () {
    var st = writerRecord(this).st;
    return st.hasError || st.closed ? null
      : st.strategy.hwm - st.pendingSize;
  });
  function settleReadyWaiters(st) {
    if (!st.readyWaiters || !st.readyWaiters.length) return;
    if (st.hasError) {
      var waiters = st.readyWaiters;
      st.readyWaiters = [];
      waiters.forEach(function (w) { w.reject(st.error); });
    } else if (st.pendingSize < st.strategy.hwm) {
      var ready = st.readyWaiters;
      st.readyWaiters = [];
      ready.forEach(function (w) { w.resolve(); });
    }
  }
  defMethod(WriterProto, "write", function (chunk) {
    var wst = writerRecord(this);
    var st = wst.st;
    if (st.hasError) return Promise.reject(st.error);
    if (st.closed) {
      return Promise.reject(
        new TypeError("WritableStream is closed"));
    }
    var size = chunkSize(st.strategy, chunk);
    st.pendingSize += size;
    if (!st.tail) st.tail = Promise.resolve();
    var job = st.tail.then(function () {
      return st.sink.write
        ? st.sink.write(chunk, st.controller)
        : undefined;
    }).then(function () {
      st.pendingSize -= size;
      settleReadyWaiters(st);
    }, function (e) {
      st.pendingSize -= size;
      settleReadyWaiters(st);
      throw e;
    });
    st.tail = job.then(function () {}, function () {});
    return job;
  });
  defMethod(WriterProto, "close", function () {
    var wst = writerRecord(this);
    var st = wst.st;
    if (st.closed) return Promise.resolve();
    st.closed = true;
    // RT2: close waits queued writes (spec); the sink
    // close used to overtake write jobs chained on the
    // tail, losing chunks (CompressionStream flush).
    var result = (st.tail || Promise.resolve()).then(
      function () {
        return st.sink.close
          ? st.sink.close(st.controller) : undefined;
      });
    return Promise.resolve(result).then(function () {
      wst.closeRes();
    }, function (e) {
      st.hasError = true;
      st.error = e;
      wst.closeRej(e);
      settleReadyWaiters(st);
      throw e;
    });
  });
  defMethod(WriterProto, "abort", function (reason) {
    var wst = writerRecord(this);
    var st = wst.st;
    st.hasError = true;
    st.error = reason !== undefined ? reason
      : domError("AbortError", "Aborted");
    var result;
    try {
      result = st.sink.abort ? st.sink.abort(st.error)
                             : undefined;
    } catch (e) {
      wst.closeRej(st.error);
      settleReadyWaiters(st);
      return Promise.reject(e);
    }
    return Promise.resolve(result).then(function () {
      wst.closeRej(st.error);
      settleReadyWaiters(st);
    });
  });
  defMethod(WriterProto, "releaseLock", function () {
    var wst = writerRecord(this);
    if (wst.st.writer === this) wst.st.writer = null;
  });
  var WriterCtor = function WritableStreamDefaultWriter(stream) {
    if (!(this instanceof WriterCtor)) {
      throw new TypeError(
        "WritableStreamDefaultWriter constructor requires new");
    }
    var st = (stream && typeof stream === "object")
      ? writableState.get(stream) : undefined;
    if (!st) {
      throw new TypeError(
        "WritableStreamDefaultWriter: not a WritableStream");
    }
    return makeWriter(stream, st);
  };
  WriterCtor.prototype = WriterProto;
  Object.defineProperty(WriterProto, "constructor",
    { value: WriterCtor, writable: true, configurable: true });
  var WritableCtor = function WritableStream(sink, strategy) {
    if (!(this instanceof WritableCtor)) {
      throw new TypeError(
        "WritableStream constructor requires new");
    }
    var obj = this;
    var st = {
      sink: sink || {}, writer: null, writerState: null,
      closed: false, hasError: false, error: null,
      pendingSize: 0, strategy: strategyOf(strategy, 1),
      readyWaiters: []
    };
    writableState.set(obj, st);
    st.controller = {
      error: function (e) {
        st.hasError = true;
        st.error = e;
        settleReadyWaiters(st);
      },
      signal: new globalThis.AbortController().signal
    };
    if (st.sink.start) {
      try {
        var started = st.sink.start(st.controller);
        if (started && started.catch) {
          started.catch(function (e) {
            st.hasError = true;
            st.error = e;
          });
        }
      } catch (e) {
        st.hasError = true;
        st.error = e;
      }
    }
    return obj;
  };
  WritableCtor.prototype = WritableProto;
  Object.defineProperty(WritableProto, "constructor",
    { value: WritableCtor, writable: true,
      configurable: true });
  defGetter(WritableProto, "locked", function () {
    var st = writableState.get(this);
    return st ? !!st.writer : false;
  });
  defMethod(WritableProto, "getWriter", function () {
    var st = writableState.get(this);
    if (!st) {
      throw new TypeError("getWriter: not a WritableStream");
    }
    return makeWriter(this, st);
  });
  defMethod(WritableProto, "close", function () {
    var writer = WritableProto.getWriter.call(this);
    return writer.close().then(function () {
      writer.releaseLock();
    }, function (e) {
      writer.releaseLock();
      throw e;
    });
  });
  defMethod(WritableProto, "abort", function (reason) {
    var writer = WritableProto.getWriter.call(this);
    return writer.abort(reason).then(function () {
      writer.releaseLock();
    }, function (e) {
      writer.releaseLock();
      throw e;
    });
  });
  defineGlobal("WritableStream", WritableCtor);
  defineGlobal("WritableStreamDefaultWriter", WriterCtor);
  var WritableControllerProto = {};
  defineGlobal("WritableStreamDefaultController",
    illegalGlobal("WritableStreamDefaultController",
      WritableControllerProto));

  // TransformStream (api178.js): readable/writable pair,
  // transformer start/transform/flush.
  var TransformProto = {};
  Object.defineProperty(TransformProto, Symbol.toStringTag,
    { value: "TransformStream", configurable: true });
  var TransformCtor = function TransformStream(transformer,
      writableStrategy, readableStrategy) {
    if (!(this instanceof TransformCtor)) {
      throw new TypeError(
        "TransformStream constructor requires new");
    }
    var t = transformer || {};
    var controller = null;
    var readable = makeReadable({
      start: function (c) { controller = c; }
    }, readableStrategy);
    var ctrl = {
      enqueue: function (chunk) { controller.enqueue(chunk); },
      error: function (e) { controller.error(e); },
      terminate: function () { controller.close(); }
    };
    Object.defineProperty(ctrl, "desiredSize", {
      enumerable: true, configurable: true,
      get: function () {
        return controller ? controller.desiredSize : 1;
      }
    });
    var writable = new WritableCtor({
      write: function (chunk) {
        if (t.transform) return t.transform(chunk, ctrl);
        controller.enqueue(chunk);
        return undefined;
      },
      close: function () {
        var flushed = t.flush ? t.flush(ctrl) : undefined;
        return Promise.resolve(flushed).then(function () {
          controller.close();
        });
      },
      abort: function (reason) { controller.error(reason); }
    }, writableStrategy);
    var obj = this;
    Object.defineProperty(obj, "readable",
      { value: readable, enumerable: true });
    Object.defineProperty(obj, "writable",
      { value: writable, enumerable: true });
    if (t.start) {
      try {
        var started = t.start(ctrl);
        if (started && started.catch) {
          started.catch(function (e) {
            controller.error(e);
          });
        }
      } catch (e) {
        // controller is set by the readable start microtask;
        // queue the error behind it.
        queueMicrotask(function () { controller.error(e); });
      }
    }
    return obj;
  };
  TransformCtor.prototype = TransformProto;
  Object.defineProperty(TransformProto, "constructor",
    { value: TransformCtor, writable: true,
      configurable: true });
  defineGlobal("TransformStream", TransformCtor);
  var TransformControllerProto = {};
  defineGlobal("TransformStreamDefaultController",
    illegalGlobal("TransformStreamDefaultController",
      TransformControllerProto));

  // Queuing strategies (api178.js classes).
  function queuingStrategyCtor(name, sizeFn) {
    var proto = {};
    Object.defineProperty(proto, Symbol.toStringTag,
      { value: name, configurable: true });
    var ctor = function (init) {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      this.highWaterMark = init && init.highWaterMark;
      return this;
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    defMethod(proto, "size", sizeFn);
    defineGlobal(name, ctor);
    return ctor;
  }
  queuingStrategyCtor("ByteLengthQueuingStrategy",
    function (chunk) { return chunk.byteLength || 0; });
  queuingStrategyCtor("CountQueuingStrategy",
    function () { return 1; });

  // TextEncoderStream / TextDecoderStream (api178.js).
  var TextEncoderStreamProto = Object.create(TransformProto);
  Object.defineProperty(TextEncoderStreamProto,
    Symbol.toStringTag,
    { value: "TextEncoderStream", configurable: true });
  var TextEncoderStreamCtor =
    function TextEncoderStream() {
      if (!(this instanceof TextEncoderStreamCtor)) {
        throw new TypeError(
          "TextEncoderStream constructor requires new");
      }
      var enc = new TextEncoderCtor();
      var obj = new TransformCtor({
        transform: function (chunk, c) {
          c.enqueue(enc.encode(domString(chunk)));
        }
      });
      Object.defineProperty(this, "readable",
        { value: obj.readable, enumerable: true });
      Object.defineProperty(this, "writable",
        { value: obj.writable, enumerable: true });
      this.encoding = "utf-8";
      return this;
    };
  TextEncoderStreamCtor.prototype = TextEncoderStreamProto;
  defineGlobal("TextEncoderStream", TextEncoderStreamCtor);
  var TextDecoderStreamProto = Object.create(TransformProto);
  Object.defineProperty(TextDecoderStreamProto,
    Symbol.toStringTag,
    { value: "TextDecoderStream", configurable: true });
  var TextDecoderStreamCtor =
    function TextDecoderStream(label, options) {
      if (!(this instanceof TextDecoderStreamCtor)) {
        throw new TypeError(
          "TextDecoderStream constructor requires new");
      }
      var dec = new TextDecoderCtor(label, options);
      var obj = new TransformCtor({
        transform: function (chunk, c) {
          var text = dec.decode(chunk, { stream: true });
          if (text) c.enqueue(text);
        },
        flush: function (c) {
          var text = dec.decode();
          if (text) c.enqueue(text);
        }
      });
      Object.defineProperty(this, "readable",
        { value: obj.readable, enumerable: true });
      Object.defineProperty(this, "writable",
        { value: obj.writable, enumerable: true });
      this.encoding = dec.encoding;
      this.fatal = dec.fatal;
      this.ignoreBOM = dec.ignoreBOM;
      return this;
    };
  TextDecoderStreamCtor.prototype = TextDecoderStreamProto;
  defineGlobal("TextDecoderStream", TextDecoderStreamCtor);
  Object.defineProperty(TextEncoderStreamProto, "constructor",
    { value: TextEncoderStreamCtor, writable: true,
      configurable: true });
  Object.defineProperty(TextDecoderStreamProto, "constructor",
    { value: TextDecoderStreamCtor, writable: true,
      configurable: true });
  // REST round R1 shape: constructor prototype descriptors
  // match the WebIDL shape (writable, non-enumerable,
  // non-configurable), TransformStream length, fetch name.
  ["Headers", "Request", "Response", "URL",
   "URLSearchParams", "FormData", "Blob", "File",
   "FileReader", "AbortController", "AbortSignal",
   "XMLHttpRequest", "WebSocket", "EventSource",
   "ReadableStream", "WritableStream", "TransformStream",
   "TextEncoder", "TextDecoder", "Crypto", "SubtleCrypto",
   "CryptoKey", "ReadableStreamDefaultReader",
   "WritableStreamDefaultWriter", "CountQueuingStrategy",
   "ByteLengthQueuingStrategy", "TextEncoderStream",
   "TextDecoderStream"].forEach(function (name) {
    var ctor = globalThis[name];
    if (typeof ctor !== "function") return;
    try {
      Object.defineProperty(ctor, "prototype", {
        value: ctor.prototype, writable: false,
        enumerable: false, configurable: false
      });
    } catch (e) {}
  });
  try {
    Object.defineProperty(globalThis.TransformStream,
      "length", { value: 1, configurable: true });
    Object.defineProperty(globalThis.fetch, "name",
      { value: "fetch", configurable: true });
    Object.defineProperty(globalThis.fetch, "length",
      { value: 1, configurable: true });
  } catch (e) {}

  // --- WebSocket (websocket.rs) ---
  // Backend seam: op 1082 to the same WebSocketBackend
  // trait QuickJS drives; events return one per realm turn
  // through __plutoWsEvent. Validation, readyState moves,
  // event fields and error messages mirror websocket_new /
  // send / close / resolve_ws_event. R1: binaryType
  // "arraybuffer" delivers a real ArrayBuffer, "blob" a
  // real Blob, send(Blob) sends bytes, bufferedAmount
  // tracked, subprotocols token-validated -- both engines.
  var wsState = new WeakMap();
  var wsById = new Map();
  var WsProto = Object.create(EventTargetProto);
  Object.defineProperty(WsProto, Symbol.toStringTag,
    { value: "WebSocket", configurable: true });
  function wsRecord(self) {
    return (self && typeof self === "object")
      ? wsState.get(self) : undefined;
  }
  var WsCtor = function WebSocket(url, protocols) {
    if (!(this instanceof WsCtor)) {
      throw new TypeError("WebSocket constructor requires new");
    }
    var urlText = domString(url);
    var base = hStr(OP_MISC, 0, "effectiveBaseUrl") ||
      "about:blank";
    var parts = urlParse(urlText, base);
    if (!parts || !parts.ok) {
      throw domError("SyntaxError",
        "WebSocket: the URL could not be parsed");
    }
    if (parts.protocol !== "ws:" && parts.protocol !== "wss:") {
      throw domError("SyntaxError",
        "WebSocket: the URL scheme must be ws: or wss:");
    }
    var subprotocols = [];
    if (protocols !== undefined && protocols !== null) {
      if (typeof protocols === "string") {
        subprotocols.push(protocols);
      } else if (Array.isArray(protocols)) {
        protocols.forEach(function (item) {
          var s = domString(item);
          if (subprotocols.indexOf(s) >= 0) {
            throw domError("SyntaxError",
              "WebSocket: duplicate subprotocol");
          }
          subprotocols.push(s);
        });
      } else {
        throw new TypeError(
          "WebSocket: protocols must be a string or an " +
          "array of strings");
      }
    }
    subprotocols.forEach(function (protoName) {
      if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(protoName)) {
        throw domError("SyntaxError",
          "WebSocket: invalid subprotocol");
      }
    });
    var answer = hostJson(OP_WS, "connect", {
      url: parts.href, protocols: subprotocols
    });
    if (!answer || !answer.ok) {
      throw new TypeError(
        "WebSocket: no WebSocket backend attached");
    }
    var obj = this;
    var st = {
      id: answer.id, readyState: 0,
      binaryType: "arraybuffer", url: parts.href,
      protocol: ""
    };
    wsState.set(obj, st);
    wsById.set(st.id, obj);
    wireHandlers(obj, ["open", "message", "error", "close"]);
    Object.defineProperty(obj, "url", {
      value: parts.href, enumerable: true, configurable: true
    });
    return obj;
  };
  WsCtor.prototype = WsProto;
  Object.defineProperty(WsProto, "constructor",
    { value: WsCtor, writable: true, configurable: true });
  WsCtor.CONNECTING = 0;
  WsCtor.OPEN = 1;
  WsCtor.CLOSING = 2;
  WsCtor.CLOSED = 3;
  [["CONNECTING", 0], ["OPEN", 1], ["CLOSING", 2],
   ["CLOSED", 3]].forEach(function (pair) {
    Object.defineProperty(WsProto, pair[0],
      { value: pair[1], enumerable: true });
  });
  defGetter(WsProto, "readyState", function () {
    var st = wsRecord(this);
    return st ? st.readyState : 3;
  });
  defAccessor(WsProto, "binaryType",
    function () {
      var st = wsRecord(this);
      return st ? st.binaryType : "arraybuffer";
    },
    function (value) {
      var st = wsRecord(this);
      if (!st) return;
      var v = domString(value);
      if (v === "arraybuffer" || v === "blob") {
        st.binaryType = v;
      }
    });
  defGetter(WsProto, "bufferedAmount", function () {
    var st = wsRecord(this);
    return st ? (st.bufferedAmount || 0) : 0;
  });
  defGetter(WsProto, "protocol", function () {
    var st = wsRecord(this);
    return st ? st.protocol : "";
  });
  defGetter(WsProto, "extensions", function () {
    return "";
  });
  defMethod(WsProto, "send", function (data) {
    var st = wsRecord(this);
    if (!st) throw new TypeError("send: not a WebSocket");
    if (st.readyState === 0) {
      throw domError("InvalidStateError",
        "WebSocket is not open yet");
    }
    if (st.readyState !== 1) return;
    var bytes, isBinary;
    if (typeof data === "string") {
      bytes = utf8Encode(data);
      isBinary = false;
    } else {
      var blob = (data && typeof data === "object")
        ? blobState.get(data) : undefined;
      var source = blob ? blob.bytes
        : bytesOfBufferSource(data);
      if (!source) {
        throw new TypeError(
          "WebSocket.send: data must be a string, " +
          "ArrayBuffer, or typed array");
      }
      bytes = source;
      isBinary = true;
    }
    st.bufferedAmount = (st.bufferedAmount || 0) +
      bytes.length;
    hostJson(OP_WS, "send", {
      id: st.id, dataB64: b64Encode(bytes),
      isBinary: isBinary
    });
    var sent = bytes.length;
    queueMicrotask(function () {
      st.bufferedAmount = Math.max(0,
        (st.bufferedAmount || 0) - sent);
    });
  });
  defMethod(WsProto, "close", function (code, reason) {
    var st = wsRecord(this);
    if (!st) throw new TypeError("close: not a WebSocket");
    var codeValue = code === undefined || code === null
      ? null : Math.floor(Number(code));
    if (codeValue !== null &&
        !(codeValue === 1000 ||
          (codeValue >= 3000 && codeValue <= 4999))) {
      throw domError("InvalidAccessError",
        "WebSocket close code must be 1000 or 3000-4999");
    }
    var reasonText = reason === undefined || reason === null
      ? "" : domString(reason);
    if (utf8Encode(reasonText).length > 123) {
      throw domError("SyntaxError",
        "WebSocket close reason must be 123 bytes or fewer");
    }
    if (st.readyState === 2 || st.readyState === 3) return;
    st.readyState = 2;
    hostJson(OP_WS, "close", {
      id: st.id, code: codeValue, reason: reasonText
    });
  });
  defineGlobal("WebSocket", WsCtor);
  Object.defineProperty(globalThis, "__plutoWsEvent", {
    writable: true, configurable: true,
    value: function (event) {
      try {
        var obj = wsById.get(event.id);
        if (!obj) return "";
        var st = wsState.get(obj);
        if (event.kind === "opened") {
          st.readyState = 1;
          st.protocol = event.protocol || "";
          firePlain(obj, "open");
        } else if (event.kind === "message") {
          var bytes = b64Decode(event.dataB64);
          var data;
          if (event.isBinary) {
            data = st.binaryType === "blob"
              ? makeBlob(bytes, "", BlobProto)
              : makeArrayBuffer(bytes);
          } else {
            data = utf8Decode(bytes);
          }
          firePlain(obj, "message", { data: data });
        } else if (event.kind === "closed") {
          st.readyState = 3;
          firePlain(obj, "close", {
            code: event.code === null ||
                    event.code === undefined
              ? 1005 : event.code,
            reason: event.reason || "",
            wasClean: !!event.clean
          });
        } else if (event.kind === "error") {
          st.readyState = 3;
          firePlain(obj, "error",
            { message: event.message || "" });
          firePlain(obj, "close", {
            code: 1006, reason: "", wasClean: false
          });
        }
        return "";
      } catch (e) {
        return e && e.message ? String(e.message) : String(e);
      }
    }
  });

  // --- EventSource (eventsource.rs) ---
  // A long-lived text/event-stream fetch over the stage-E
  // backend: same request shape (Accept, Last-Event-ID,
  // CORS mode, credentials), same establishment rule (200 +
  // text/event-stream), same SSE parser, error + reconnect
  // after retry (default 3000 ms) through the realm timer,
  // close() cancels and never reconnects.
  var esState = new WeakMap();
  var EsProto = Object.create(EventTargetProto);
  Object.defineProperty(EsProto, Symbol.toStringTag,
    { value: "EventSource", configurable: true });
  function esStart(obj, st) {
    if (st.readyState === 2) return true;
    if (st.fetchId !== null) return true;
    var headers = [["Accept", "text/event-stream"]];
    if (st.lastEventId) {
      headers.push(["Last-Event-ID", st.lastEventId]);
    }
    var id = startHostFetch({
      url: st.url, method: "GET", headers: headers,
      bodyB64: null, mode: "cors",
      credentials: st.withCredentials ? "include"
                                       : "same-origin"
    });
    if (!(id > 0)) return false;
    st.fetchId = id;
    st.readyState = 0;
    fetchEntries.set(id, {
      kind: "eventsource", obj: obj, state: st
    });
    return true;
  }
  function esFail(obj, st, message) {
    firePlain(obj, "error", { message: message });
    if (st.readyState === 2) return;
    setTimeoutFn(function () { esStart(obj, st); },
      st.retryMs);
  }
  function esApplyEvent(obj, st, event) {
    if (!event.data && !event.eventType) return;
    if (event.lastEventId !== null) {
      st.lastEventId = event.lastEventId;
    }
    if (st.parser.retry !== null) {
      st.retryMs = st.parser.retry;
      st.parser.retry = null;
    }
    var parts = urlParse(st.url);
    firePlain(obj, event.eventType, {
      data: event.data,
      origin: parts && parts.ok ? parts.origin : "null",
      lastEventId: event.lastEventId || ""
    });
  }
  // SSE parser: the eventsource.rs SseParser shape over
  // decoded text (bytes decode lossy UTF-8 per chunk; a
  // split multi-byte sequence at a chunk edge is the one
  // place this differs from the byte parser).
  function sseFeed(obj, st, text) {
    var parser = st.parser;
    parser.buf += text;
    for (;;) {
      var line = null, consumed = 0;
      for (var i = 0; i < parser.buf.length; i++) {
        var ch = parser.buf[i];
        if (ch === "\n") {
          line = parser.buf.slice(0, i);
          consumed = i + 1;
          break;
        }
        if (ch === "\r") {
          if (i + 1 < parser.buf.length) {
            line = parser.buf.slice(0, i);
            consumed = parser.buf[i + 1] === "\n"
              ? i + 2 : i + 1;
          }
          break;
        }
      }
      if (line === null) break;
      parser.buf = parser.buf.slice(consumed);
      var event = sseLine(parser, line);
      if (event) esApplyEvent(obj, st, event);
    }
    if (parser.retry !== null) {
      st.retryMs = parser.retry;
      parser.retry = null;
    }
  }
  function sseLine(parser, line) {
    if (line === "") {
      var data = parser.data;
      var eventType = parser.eventType;
      var lastEventId = parser.lastEventId;
      parser.data = "";
      parser.eventType = null;
      parser.lastEventId = null;
      if (!data) return null;
      if (data[data.length - 1] === "\n") {
        data = data.slice(0, -1);
      }
      return {
        eventType: eventType || "message", data: data,
        lastEventId: lastEventId
      };
    }
    if (line[0] === ":") return null;
    var at = line.indexOf(":");
    var field = at < 0 ? line : line.slice(0, at);
    var value = at < 0 ? "" : line.slice(at + 1);
    if (value[0] === " ") value = value.slice(1);
    if (field === "data") {
      parser.data += value + "\n";
    } else if (field === "event") {
      parser.eventType = value;
    } else if (field === "id") {
      if (value.indexOf("\0") < 0) {
        parser.lastEventId = value;
      }
    } else if (field === "retry" && value &&
               /^[0-9]+$/.test(value)) {
      parser.retry = Number(value);
    }
    return null;
  }
  var EsCtor = function EventSource(url, init) {
    if (!(this instanceof EsCtor)) {
      throw new TypeError(
        "EventSource constructor requires new");
    }
    var urlText = domString(url);
    var base = hStr(OP_MISC, 0, "effectiveBaseUrl") ||
      "about:blank";
    var parts = urlParse(urlText, base);
    if (!parts || !parts.ok) {
      throw domError("SyntaxError",
        "EventSource: the URL could not be parsed");
    }
    if (parts.protocol !== "http:" &&
        parts.protocol !== "https:") {
      throw domError("SyntaxError",
        "EventSource: the URL scheme must be http: or https:");
    }
    var withCredentials = false;
    if (init !== undefined && init !== null) {
      if (typeof init !== "object") {
        throw new TypeError(
          "EventSource: init must be an object");
      }
      withCredentials = init.withCredentials === true;
    }
    var obj = this;
    var st = {
      url: parts.href, lastEventId: "", retryMs: 3000,
      pendingBytes: [],
      readyState: 0, fetchId: null,
      withCredentials: withCredentials,
      parser: {
        buf: "", data: "", eventType: null,
        lastEventId: null, retry: null
      }
    };
    esState.set(obj, st);
    wireHandlers(obj, ["open", "message", "error"]);
    Object.defineProperty(obj, "url", {
      value: parts.href, enumerable: true, configurable: true
    });
    obj.__pluto_reconnect = function () { esStart(obj, st); };
    if (!esStart(obj, st)) {
      throw new TypeError(
        "EventSource: no fetch backend attached");
    }
    return obj;
  };
  EsCtor.prototype = EsProto;
  Object.defineProperty(EsProto, "constructor",
    { value: EsCtor, writable: true, configurable: true });
  EsCtor.CONNECTING = 0;
  EsCtor.OPEN = 1;
  EsCtor.CLOSED = 2;
  [["CONNECTING", 0], ["OPEN", 1], ["CLOSED", 2]]
    .forEach(function (pair) {
      Object.defineProperty(EsProto, pair[0],
        { value: pair[1], enumerable: true });
    });
  defGetter(EsProto, "readyState", function () {
    var st = esState.get(this);
    return st ? st.readyState : 2;
  });
  defGetter(EsProto, "withCredentials", function () {
    var st = esState.get(this);
    return st ? st.withCredentials : false;
  });
  defMethod(EsProto, "close", function () {
    var st = esState.get(this);
    if (!st) return;
    st.readyState = 2;
    if (st.fetchId !== null) {
      fetchEntries.delete(st.fetchId);
      cancelHostFetch(st.fetchId);
      st.fetchId = null;
    }
  });
  defineGlobal("EventSource", EsCtor);
  Object.defineProperty(globalThis, "__plutoEsFetchEvent", {
    writable: true, configurable: true,
    value: function (entry, event) {
      try {
        var obj = entry.obj, st = entry.state;
        if (event.kind === "headers") {
          var contentType = "";
          event.headers.forEach(function (pair) {
            if (pair[0].toLowerCase() === "content-type") {
              contentType = pair[1];
            }
          });
          var ok = event.status === 200 &&
            contentType.split(";")[0].trim().toLowerCase() ===
              "text/event-stream";
          if (!ok) {
            // The fetch itself is still in flight host-side;
            // QuickJS leaves it and reconnects on the timer
            // (start is a no-op while fetch_id is set, so a
            // bad-status stream reconnects only after it
            // ends -- mirrored by keeping fetchId).
            esFail(obj, st,
              "EventSource: bad status or content type");
            return "";
          }
          st.readyState = 1;
          firePlain(obj, "open");
        } else if (event.kind === "chunk") {
          // Buffer a trailing partial UTF-8 sequence so a
          // codepoint split across chunks decodes whole
          // (the byte-parser shape eventsource.rs has).
          var all = (st.pendingBytes || [])
            .concat(b64Decode(event.bytesB64));
          var cut = all.length;
          for (var i = 1; i <= 3 && i <= all.length; i++) {
            var b = all[all.length - i];
            if (b >= 0xc2 && b <= 0xf4) {
              var need = b >= 0xf0 ? 4 : b >= 0xe0 ? 3 : 2;
              if (i < need) cut = all.length - i;
              break;
            }
            if (b < 0x80) break;
          }
          st.pendingBytes = all.slice(cut);
          sseFeed(obj, st, utf8Decode(all.slice(0, cut)));
        } else if (event.kind === "done") {
          fetchEntries.delete(event.id);
          st.fetchId = null;
          esFail(obj, st,
            "EventSource: stream closed by server");
        } else if (event.kind === "error") {
          fetchEntries.delete(event.id);
          st.fetchId = null;
          if (event.error !== "fetch cancelled") {
            esFail(obj, st, event.error);
          }
        }
        return "";
      } catch (e) {
        return e && e.message ? String(e.message) : String(e);
      }
    }
  });

  // --- structuredClone (dom.rs install_clone_helpers) ---
  function dataCloneError(message) {
    var e = new Error(message);
    e.name = "DataCloneError";
    return e;
  }
  function structuredCloneFn(value, options) {
    // QuickJS parity (dom.rs install_clone_helpers):
    // structuredClone/window transfer is rejected; only
    // worker/SW postMessage detaches (detachTransfers).
    if (options && options.transfer &&
        options.transfer.length) {
      throw dataCloneError("Transfer is not supported");
    }
    var seen = new Map();
    function clone(v) {
      if (v === null || typeof v !== "object") {
        if (typeof v === "function" ||
            typeof v === "symbol") {
          throw dataCloneError("Value cannot be cloned");
        }
        return v;
      }
      var out;
      // Views first, before the seen Map: tok-js Map/WeakMap
      // lookups through a Proxy can false-hit an earlier key.
      if (viewState.has(v)) {
        var rec = viewState.get(v);
        if (rec.dataView) {
          out = new DataViewCtor(
            makeArrayBuffer(bytesOfBufferSource(v)), 0,
            rec.length);
        } else {
          var values = [];
          for (var vi = 0; vi < rec.length; vi++) {
            values.push(viewRead(rec, vi));
          }
          out = new rec.kind.ctor(values);
        }
        return out;
      }
      if (seen.has(v)) return seen.get(v);
      if (Object.prototype.toString.call(v) === "[object Date]") {
        out = new Date(v.getTime());
        seen.set(v, out);
        return out;
      }
      if (v instanceof RegExp) {
        out = new RegExp(v.source, v.flags);
        seen.set(v, out);
        return out;
      }
      if (Array.isArray(v)) {
        out = [];
        seen.set(v, out);
        for (var i = 0; i < v.length; i++) {
          out[i] = clone(v[i]);
        }
        return out;
      }
      if (v instanceof Map) {
        out = new Map();
        seen.set(v, out);
        v.forEach(function (val, key) {
          out.set(clone(key), clone(val));
        });
        return out;
      }
      if (v instanceof Set) {
        out = new Set();
        seen.set(v, out);
        v.forEach(function (val) { out.add(clone(val)); });
        return out;
      }
      if (bufferBytesOf(v)) {
        var srcRec = bufferBytesOf(v);
        out = makeArrayBufferLen(srcRec.len);
        bufCopy(bufferState.get(out), 0, srcRec, 0,
                srcRec.len);
        seen.set(v, out);
        return out;
      }
      if (v instanceof Error) {
        out = new Error(v.message);
        out.name = v.name;
        if (v.stack) out.stack = v.stack;
        seen.set(v, out);
        return out;
      }
      var isNode = false;
      try {
        isNode = S.handleOf(v) > 0;
      } catch (e) {
        isNode = false;
      }
      if (isNode) {
        throw dataCloneError("DOM nodes cannot be cloned");
      }
      if (blobState.has(v) || urlState.has(v)) {
        throw dataCloneError(
          "Host objects cannot be cloned yet");
      }
      out = {};
      seen.set(v, out);
      Object.keys(v).forEach(function (k) {
        out[k] = clone(v[k]);
      });
      return out;
    }
    return clone(value);
  }
  defineGlobal("structuredClone", structuredCloneFn);

  // --- crypto.getRandomValues / randomUUID (dom.rs
  // install_crypto; subtle is stage M) ---
  function randomBytes(count) {
    var text = hStr(OP_RANDOM, 0, String(count));
    if (!text && count > 0) {
      throw new TypeError(
        "crypto: OS RNG unavailable: /dev/urandom");
    }
    return b64Decode(text || "");
  }
  var INTEGER_KINDS = ["Int8Array", "Uint8Array",
    "Uint8ClampedArray", "Int16Array", "Uint16Array",
    "Int32Array", "Uint32Array", "BigInt64Array",
    "BigUint64Array"];
  var cryptoObj = {};
  var cryptoMethods = {
    getRandomValues: function (array) {
      if (this !== cryptoObj) {
        throw new TypeError("called on a non-Crypto object");
      }
      var rec = (array && typeof array === "object")
        ? viewState.get(array) : undefined;
      if (!rec || rec.dataView ||
          INTEGER_KINDS.indexOf(rec.kind.name) < 0) {
        throw domError("TypeMismatchError",
          "getRandomValues: argument must be an integer " +
          "typed array");
      }
      var byteLength = rec.length * rec.size;
      if (byteLength > 65536) {
        throw domError("QuotaExceededError",
          "getRandomValues: byte length exceeds 65536");
      }
      var bytes = randomBytes(byteLength);
      bufWriteArray(bufferState.get(rec.buffer),
                    rec.byteOffset, bytes, 0, byteLength);
      return array;
    },
    randomUUID: function () {
      if (this !== cryptoObj) {
        throw new TypeError("called on a non-Crypto object");
      }
      var b = randomBytes(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      var h = b.map(function (x) {
        return (x < 16 ? "0" : "") + x.toString(16);
      }).join("");
      return h.slice(0, 8) + "-" + h.slice(8, 12) + "-" +
        h.slice(12, 16) + "-" + h.slice(16, 20) + "-" +
        h.slice(20);
    }
  };
  var CryptoProto = {};
  Object.defineProperty(CryptoProto, Symbol.toStringTag,
    { value: "Crypto", configurable: true });
  defMethod(CryptoProto, "getRandomValues",
    cryptoMethods.getRandomValues);
  defMethod(CryptoProto, "randomUUID",
    cryptoMethods.randomUUID);
  defGetter(CryptoProto, "subtle", function () {
    if (this !== cryptoObj) {
      throw new TypeError("called on a non-Crypto object");
    }
    return cryptoObj.__subtle;
  });
  Object.setPrototypeOf(cryptoObj, CryptoProto);
  var CryptoCtor = function Crypto() {
    throw new TypeError("Illegal constructor");
  };
  CryptoCtor.prototype = CryptoProto;
  Object.defineProperty(CryptoProto, "constructor",
    { value: CryptoCtor, writable: true, configurable: true });
  defineGlobal("Crypto", CryptoCtor);
  defineGlobal("crypto", cryptoObj);

  // --- navigator extras (permissions.rs + api178.js) ---
  // permissions.query over op 1093 (real PermissionsBackend,
  // fetch-backend origin -- the QuickJS model), storage
  // persist/persisted/
  // estimate, the deferred-device stubs, userActivation,
  // and the api178 identity getters. Locks/userAgentData/
  // sendBeacon/share-targets stay stage M.
  var nav = globalThis.navigator;
  function navGetter(name, get) {
    Object.defineProperty(nav, name, {
      enumerable: true, configurable: true, get: get
    });
  }
  function navValue(name, value) {
    Object.defineProperty(nav, name, {
      enumerable: true, configurable: true, value: value,
      writable: true
    });
  }
  navGetter("hardwareConcurrency", function () {
    return Number(hStr(OP_MISC, 0, "cores")) || 4;
  });
  // Constant getters table-driven: one function literal
  // for all of them (CAP_FN is cumulative per process).
  [["maxTouchPoints", 0], ["cookieEnabled", true],
   ["doNotTrack", null], ["appName", "Netscape"],
   ["appCodeName", "Mozilla"], ["product", "Gecko"],
   ["productSub", "20030107"], ["vendorSub", ""],
   ["pdfViewerEnabled", false], ["webdriver", false]
  ].forEach(function (pair) {
    navGetter(pair[0], function () { return pair[1]; });
  });
  navGetter("appVersion", function () {
    return String(nav.userAgent || "").replace(/^Mozilla\//, "");
  });
  var falseFn = function () { return false; };
  navValue("vibrate", falseFn);
  navValue("canShare", falseFn);
  navValue("share", function () {
    return Promise.reject(domError("NotAllowedError",
      "No share target available"));
  });
  navGetter("scheduling", function () {
    return { isInputPending: function () { return false; } };
  });
  var permissionStatuses = [];
  // Op 1093: real PermissionsBackend (profile store in
  // production, memory default), origin from the fetch
  // backend -- the QuickJS permissions.rs model.
  function permissionState(name, sysex) {
    return hStr(1093, 0, sysex ? "querySysex" : "query", name) ||
      "prompt";
  }
  function documentOriginText() {
    var hostOrigin = windowHost("documentOrigin", {});
    if (hostOrigin && hostOrigin.origin) return hostOrigin.origin;
    var docUrl = hStr(OP_MISC, 0, "documentUrl") || "";
    if (!docUrl) return "null";
    var parts = urlParse(docUrl);
    return parts && parts.ok ? parts.origin : "null";
  }
  // Stage 4: location.origin is document origin (srcdoc/blank inherit creator; sandbox/data opaque), not URL-derived.
  try { Object.defineProperty(globalThis.location, "origin", { enumerable: true, configurable: true, get: function () { return documentOriginText(); } }); } catch (e) {}
  var PERMISSION_NAMES = ["geolocation", "notifications",
    "camera", "microphone", "persistent-storage",
    "clipboard-read", "clipboard-write", "midi"];
  navValue("permissions", {
    query: function (descriptor) {
      if (!descriptor || typeof descriptor !== "object") {
        throw new TypeError(
          "permissions.query: descriptor must be an object");
      }
      var name = domString(descriptor.name);
      if (PERMISSION_NAMES.indexOf(name) < 0) {
        throw new TypeError(
          "permissions.query: unknown permission name '" +
          name + "'");
      }
      var sysex = descriptor.sysex === true;
      var status = { onchange: null };
      Object.defineProperty(status, "state", {
        enumerable: true, configurable: true,
        get: function () { return permissionState(name, sysex); }
      });
      permissionStatuses.push({
        status: status, name: name, sysex: sysex
      });
      return Promise.resolve(status);
    }
  });
  navValue("storage", {
    persist: function () {
      if (hStr(1093, 0, "persist", "") !== "1") {
        return Promise.resolve(false);
      }
      permissionStatuses.forEach(function (entry) {
        if (entry.name === "persistent-storage" &&
            !entry.sysex &&
            typeof entry.status.onchange === "function") {
          entry.status.onchange.call(entry.status,
            new EventCtor("change"));
        }
      });
      return Promise.resolve(true);
    },
    persisted: function () {
      return Promise.resolve(
        hStr(1093, 0, "persisted", "") === "1");
    },
    estimate: function () {
      return Promise.resolve({ usage: 0, quota: 0 });
    }
  });
  function notAllowed(message) {
    var e = new Error(message);
    e.name = "NotAllowedError";
    return e;
  }
  navValue("geolocation", {
    getCurrentPosition: function (success, error) {
      if (typeof error === "function") {
        error({
          code: 1, name: "NotAllowedError",
          message: "geolocation is not available in this " +
            "build (no location provider)"
        });
      }
    },
    watchPosition: function (success, error) {
      if (typeof error === "function") {
        error({
          code: 1, name: "NotAllowedError",
          message: "geolocation is not available in this " +
            "build (no location provider)"
        });
      }
      return 0;
    },
    clearWatch: function () {}
  });
  navValue("mediaDevices", {
    getUserMedia: function () {
      return Promise.reject(notAllowed(
        "camera/microphone capture is not available in " +
        "this build (no capture pipeline until M8)"));
    },
    enumerateDevices: function () {
      return Promise.resolve([]);
    },
    getSupportedConstraints: function () { return {}; }
  });
  navValue("clipboard", {
    readText: function () {
      return Promise.reject(notAllowed(
        "clipboard read is not available in this build " +
        "(no clipboard backend)"));
    },
    writeText: function () {
      return Promise.reject(notAllowed(
        "clipboard write is not available in this build " +
        "(no clipboard backend)"));
    }
  });
  navValue("userActivation", {
    isActive: false, hasBeenActive: false
  });

  // --- document extras (api178.js installPage178) ---
  // hidden/visibilityState are the api178 constants
  // (visible); wiring them to the realm visibility state
  // is production work, noted in the embedding doc.
  function docGetter(name, get, set) {
    var desc = {
      enumerable: true, configurable: true, get: get
    };
    if (set) desc.set = set;
    Object.defineProperty(DocumentProto, name, desc);
  }
  [["hidden", false], ["visibilityState", "visible"],
   ["referrer", ""], ["characterSet", "UTF-8"],
   ["charset", "UTF-8"], ["inputEncoding", "UTF-8"],
   ["compatMode", "CSS1Compat"],
   ["fullscreenElement", null], ["fullscreenEnabled", false],
   ["pictureInPictureElement", null],
   ["pictureInPictureEnabled", false]
  ].forEach(function (pair) {
    docGetter(pair[0], function () { return pair[1]; });
  });
  docGetter("lastModified", function () {
    var d = new Date();
    function pad(n) { return (n < 10 ? "0" : "") + n; }
    return pad(d.getMonth() + 1) + "/" + pad(d.getDate()) +
      "/" + d.getFullYear() + " " + pad(d.getHours()) +
      ":" + pad(d.getMinutes()) + ":" + pad(d.getSeconds());
  });
  docGetter("domain", function () {
    return location.hostname;
  }, function () {});
  docGetter("scrollingElement", function () {
    return this.documentElement;
  });
  docGetter("designMode", function () { return "off"; },
    function () {});
  defMethod(DocumentProto, "hasFocus", function () {
    return true;
  });
  defMethod(DocumentProto, "exitFullscreen", function () {
    return Promise.resolve();
  });
  defMethod(DocumentProto, "exitPictureInPicture",
    function () { return Promise.resolve(); });

  // --- window extras (dom.rs install_window + api178.js) ---
  // alert/confirm/prompt do not exist in QuickJS at all;
  // the stubs here are spec surface pinned tok-only.
  //
  // Stage 1A: window.open/close/name/opener/closed and
  // cross-tab postMessage at QuickJS record-107 parity,
  // over host op 1110 (tok_host.rs window_op -> the same
  // DomHost methods + renderer drains QuickJS uses).
  // Before this, open returned null, opener/closed were
  // constants, close was a noop and
  // __pluto_dispatch_cross_tab did not exist in tok-js, so
  // the default engine silently dropped cross-tab
  // messages the shell forwarded.
  var OP_WINDOW = 1110;
  function windowHost(kind, request) {
    return hostJson(OP_WINDOW, kind, request || {});
  }
  // postMessage target argument: string, options object
  // {targetOrigin, transfer}, or omitted ("/" = sender
  // origin). Mirrors dom.rs parse_post_message_args.
  function parsePostMessageArgs(arg, transfer) {
    if (arg === undefined) {
      return { target: "/", transfer: transfer };
    }
    if (arg !== null && typeof arg === "object") {
      return {
        target: arg.targetOrigin === undefined ? "/"
          : domString(arg.targetOrigin),
        transfer: transfer === undefined ? arg.transfer
          : transfer
      };
    }
    return { target: domString(arg), transfer: transfer };
  }
  function checkTransfer(transfer) {
    if (transfer && transfer.length) {
      throw dataCloneError("Transfer is not supported");
    }
  }
  // Self-addressed postMessage (record 102): transfer
  // check first, origin mismatch drops silently, async
  // dispatch of a real MessageEvent with ports: [].
  function postMessageToSelf(data, target, transfer) {
    checkTransfer(transfer);
    var docOrigin = documentOriginText();
    if (target !== "*" && target !== "/" &&
        target !== docOrigin) return;
    var cloned = structuredCloneFn(data);
    setTimeoutFn(function () {
      var event = new globalThis.MessageEvent("message", {
        data: cloned, origin: docOrigin,
        source: globalThis, ports: []
      });
      dispatchCore(globalThis, event, "message", null);
    }, 0);
  }
  // WindowProxy (record 107 shape): closed/close/
  // postMessage only — an opener handle, not a live
  // window; anything else read off it is undefined.
  // target: {kind: "tab"|"open"|"own", id: number}.
  // Stage 4 adds {kind: "frame", handle: string} (an
  // iframe's contentWindow — a child-process browsing
  // context: postMessage + location writes cross, sync
  // document access does not) and {kind: "parent"|"top"}
  // inside a frame. Cross-realm identity is the proxy
  // object itself, cached per element/handle below;
  // there is no live foreign object graph, so
  // instanceof against frame constructors cannot work
  // (documented Stage 4 gap).
  var frameProxiesByHandle = {}; var parentProxyCache = null; var topProxyCache = null; function parentProxy() { if (!parentProxyCache) parentProxyCache = makeWindowProxy({kind:"parent"}); return parentProxyCache; } function topProxy() { if (!topProxyCache) topProxyCache = makeWindowProxy({kind:"top"}); return topProxyCache; }
  function frameInfoOf(handle) {
    return windowHost("frameInfo", { handle: String(handle) });
  }
  // --- iframe realm (Erin 2026-12-23): same-origin
  // contentWindow exposes a clean realm: distinct
  // intrinsics (cw.Array !== Array, instances are not
  // instanceof parent Array but Array.isArray holds),
  // realm document, navigator. Cross-origin access to
  // these throws SecurityError like a real WindowProxy.
  // Intrinsics are cloned wrappers over the native
  // constructors (Reflect.construct with the realm
  // constructor as newTarget), prototypes are fresh
  // objects carrying copies of the native prototype
  // descriptors, so hooks installed on the parent
  // realm's prototypes do not leak in.
  function realmCopyProps(dst, src, skip) {
    Object.getOwnPropertyNames(src).forEach(function (k) {
      if (skip && skip.indexOf(k) >= 0) return;
      try {
        Object.defineProperty(dst, k,
          Object.getOwnPropertyDescriptor(src, k));
      } catch (e) {}
    });
    if (Object.getOwnPropertySymbols) {
      Object.getOwnPropertySymbols(src).forEach(function (k) {
        try {
          Object.defineProperty(dst, k,
            Object.getOwnPropertyDescriptor(src, k));
        } catch (e) {}
      });
    }
  }
  function makeRealm(proxy, target) {
    var realm = {};
    var objProto = Object.create(null);
    realmCopyProps(objProto, Object.prototype, null);
    function makeCtor(name, C) {
      if (typeof C !== "function") return null;
      var RealmC = function () {
        var args = Array.prototype.slice.call(arguments);
        if (this instanceof RealmC) {
          return Reflect.construct(C, args, RealmC);
        }
        return C.apply(this, args);
      };
      Object.defineProperty(RealmC, "name",
        { value: name, configurable: true });
      try {
        Object.defineProperty(RealmC, "length",
          { value: C.length, configurable: true });
      } catch (e) {}
      var proto = name === "Object" ? objProto
        : Object.create(objProto);
      if (C.prototype) {
        realmCopyProps(proto, C.prototype, ["constructor"]);
      }
      Object.defineProperty(proto, "constructor",
        { value: RealmC, writable: true,
          configurable: true });
      RealmC.prototype = proto;
      realmCopyProps(RealmC, C,
        ["prototype", "length", "name", "arguments",
         "caller"]);
      realm[name] = RealmC;
      return RealmC;
    }
    ["Object", "Array", "Number", "String", "Boolean",
     "Symbol", "BigInt", "Promise", "Error", "TypeError",
     "RangeError", "ReferenceError", "SyntaxError",
     "EvalError", "URIError", "AggregateError", "Map",
     "Set", "WeakMap", "WeakSet", "WeakRef",
     "FinalizationRegistry", "Date", "RegExp",
     "ArrayBuffer", "SharedArrayBuffer", "DataView",
     "Int8Array", "Uint8Array", "Uint8ClampedArray",
     "Int16Array", "Uint16Array", "Int32Array",
     "Uint32Array", "Float32Array", "Float64Array",
     "BigInt64Array", "BigUint64Array", "Proxy"]
      .forEach(function (name) {
        if (name in globalThis) makeCtor(name, globalThis[name]);
      });
    // Error subclass prototypes chain to realm Error.
    ["TypeError", "RangeError", "ReferenceError",
     "SyntaxError", "EvalError", "URIError",
     "AggregateError"].forEach(function (name) {
      if (realm[name] && realm.Error) {
        Object.setPrototypeOf(realm[name].prototype,
          realm.Error.prototype);
      }
    });
    // Realm Function: created functions resolve globals
    // through the realm window (with-scope), so
    // cw.Function("return Array")() is the realm Array
    // and cw.Function("return this")() is the realm
    // window, not the parent's.
    function realmVarPrelude() {
      var names = Object.keys(realm).filter(function (k) {
        return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(k) &&
          k !== "eval";
      });
      // document/navigator/eval added below; include now.
      ["document", "navigator"].forEach(function (k) {
        if (names.indexOf(k) < 0) names.push(k);
      });
      return "var " + names.map(function (k) {
        return k + "=__realm." + k;
      }).join(",") + ";";
    }
    var RealmFunction = function () {
      var args = Array.prototype.slice.call(arguments);
      var body = args.length ? String(args.pop()) : "";
      var params = args.map(String).join(",");
      var factory = new Function("__realm", "__parent",
        realmVarPrelude() +
        "return function (" + params + ") {" +
        "return (function (" + params + ") {\n" + body +
        "\n}).apply(this === __parent ? __realm : this," +
        " arguments); };");
      var fn = factory(proxy, globalThis);
      Object.setPrototypeOf(fn, RealmFunction.prototype);
      return fn;
    };
    realm.Function = RealmFunction;
    ["JSON", "Math", "Reflect", "Atomics"]
      .forEach(function (name) {
        if (!(name in globalThis)) return;
        var o = Object.create(objProto);
        realmCopyProps(o, globalThis[name], null);
        Object.defineProperty(o, Symbol.toStringTag,
          { value: name, configurable: true });
        realm[name] = o;
      });
    ["parseInt", "parseFloat", "isNaN", "isFinite",
     "encodeURI", "encodeURIComponent", "decodeURI",
     "decodeURIComponent", "escape", "unescape",
     "setTimeout", "setInterval", "clearTimeout",
     "clearInterval", "queueMicrotask", "atob", "btoa",
     "structuredClone", "fetch", "crypto", "console",
     "performance", "Event", "CustomEvent",
     "MessageEvent", "EventTarget", "Node", "Element",
     "HTMLElement", "Document", "HTMLDocument",
     "Navigator", "Location", "History", "Window",
     "Blob", "File", "URL", "URLSearchParams",
     "TextEncoder", "TextDecoder", "MutationObserver",
     "IntersectionObserver", "ResizeObserver",
     "requestAnimationFrame", "cancelAnimationFrame",
     "getComputedStyle", "matchMedia", "Image",
     "XMLHttpRequest", "WebSocket", "Worker",
     "DOMParser", "XMLSerializer", "FormData",
     "Headers", "Request", "Response", "AbortController",
     "AbortSignal", "CustomElementRegistry",
     "customElements", "localStorage", "sessionStorage",
     "indexedDB", "caches", "screen", "history",
     "navigator", "devicePixelRatio", "innerWidth",
     "innerHeight", "outerWidth", "outerHeight",
     "scrollX", "scrollY", "pageXOffset", "pageYOffset"]
      .forEach(function (name) {
        if (name in globalThis && !(name in realm)) {
          try { realm[name] = globalThis[name]; } catch (e) {}
        }
      });
    realm.eval = function (code) {
      var factory = new Function("__realm", "__code",
        realmVarPrelude() + "return eval(__code);");
      return factory(proxy, code);
    };
    realm.globalThis = proxy;
    realm.window = proxy;
    realm.self = proxy;
    realm.frames = proxy;
    realm.Infinity = Infinity;
    realm.NaN = NaN;
    realm.undefined = undefined;
    // Realm document: a real detached Document whose
    // defaultView is the realm window. Same-origin
    // contentDocument returns this; scripts that only
    // need createElement/body/documentElement (the
    // BotGuard shape) get working DOM.
    var doc = null;
    try {
      doc = globalThis.document.implementation
        .createHTMLDocument("");
    } catch (e) { doc = null; }
    if (doc) {
      try {
        Object.defineProperty(doc, "defaultView",
          { value: proxy, configurable: true });
      } catch (e) {}
      realm.document = doc;
    }
    return realm;
  }
  function makeWindowProxy(target) {
    var proxy = {};
    if (target.kind === "frame" ||
        target.kind === "parent" || target.kind === "top") {
      Object.defineProperties(proxy, {
        closed: { enumerable: true, configurable: true,
          get: function () { return false; } },
        length: { enumerable: true, configurable: true,
          get: function () { return 0; } },
        name: { enumerable: true, configurable: true,
          get: function () {
            if (target.kind !== "frame") return "";
            var info = frameInfoOf(target.handle);
            return info ? info.name || "" : "";
          } },
        parent: { enumerable: true, configurable: true,
          get: function () {
            return target.kind === "frame" ? globalThis
              : parentProxy();
          } },
        top: { enumerable: true, configurable: true,
          get: function () {
            if (target.kind === "frame") {
              return windowHost("frameTree", {})
                ? topProxy()
                : globalThis;
            }
            return topProxy();
          } },
        frames: { enumerable: true, configurable: true,
          get: function () { return proxy; } },
        window: { enumerable: true, configurable: true,
          get: function () { return proxy; } },
        self: { enumerable: true, configurable: true,
          get: function () { return proxy; } },
        location: { enumerable: true, configurable: true,
          get: function () {
            var loc = {};
            Object.defineProperties(loc, {
              href: { enumerable: true, configurable: true,
                get: function () {
                  if (target.kind !== "frame") {
                    throw domError("SecurityError",
                      "Blocked a frame from accessing a cross-origin frame.");
                  }
                  var info = frameInfoOf(target.handle);
                  if (!info && target.synthetic) {
                    return "about:blank";
                  }
                  if (!info || !info.sameOrigin) {
                    throw domError("SecurityError",
                      "Blocked a frame with origin \"" +
                      documentOriginText() +
                      "\" from accessing a cross-origin frame.");
                  }
                  return info.url;
                },
                set: function (value) {
                  var resolved =
                    hStr(OP_RESOLVE_URL, 0, domString(value)) ||
                    domString(value);
                  if (target.kind === "frame") {
                    windowHost("frameNavigate", {
                      handle: String(target.handle),
                      url: resolved
                    });
                  } else {
                    windowHost("navigateTop", { url: resolved });
                  }
                } }
            });
            loc.assign = function (value) { loc.href = value; };
            loc.replace = function (value) { loc.href = value; };
            return loc;
          },
          set: function (value) {
            var resolved =
              hStr(OP_RESOLVE_URL, 0, domString(value)) ||
              domString(value);
            if (target.kind === "frame") {
              windowHost("frameNavigate", {
                handle: String(target.handle), url: resolved
              });
            } else {
              windowHost("navigateTop", { url: resolved });
            }
          } }
      });
      proxy.close = function () {};
      proxy.focus = function () {};
      proxy.blur = function () {};
      proxy.postMessage = function (data, arg, transfer) {
        var parsed = parsePostMessageArgs(arg, transfer);
        checkTransfer(parsed.transfer);
        var cloned = structuredCloneFn(data);
        var dataJson;
        try {
          dataJson = JSON.stringify(cloned);
        } catch (e) {
          throw dataCloneError(
            "postMessage payload is not JSON-serialisable");
        }
        if (dataJson === undefined) dataJson = "null";
        var sourceOrigin = documentOriginText();
        var targetOrigin = parsed.target === "/"
          ? sourceOrigin : parsed.target;
        if (target.kind === "frame") {
          windowHost("frameMessage", {
            handle: String(target.handle),
            dataJson: dataJson,
            targetOrigin: targetOrigin,
            sourceOrigin: sourceOrigin
          });
        } else {
          windowHost("parentMessage", {
            dataJson: dataJson,
            targetOrigin: targetOrigin,
            sourceOrigin: sourceOrigin,
            toTop: target.kind === "top"
          });
        }
      };
      // Realm intrinsics/document: same-origin only.
      var realmCache = null;
      function realmOf() {
        if (!realmCache) realmCache = makeRealm(proxy, target);
        return realmCache;
      }
      function realmAccess(name) {
        if (target.kind === "frame") {
          var info = frameInfoOf(target.handle);
          if (!info) {
            // No frame record yet: the nested browsing
            // context still holds its initial about:blank
            // document, which is same-origin with the
            // embedder until the src document commits
            // (frameInfo appears at spawn with the src
            // origin, and from then on the check below
            // governs). Browsers expose that realm
            // synchronously on append.
            return realmOf()[name];
          }
          if (!info || !info.sameOrigin) {
            throw domError("SecurityError",
              "Blocked a frame with origin \"" +
              documentOriginText() +
              "\" from accessing a cross-origin frame.");
          }
          return realmOf()[name];
        }
        var tree = windowHost("frameTree", {});
        var origin = tree ? (target.kind === "top"
          ? tree.topOrigin : tree.parentOrigin) : null;
        if (!origin || origin !== documentOriginText()) {
          throw domError("SecurityError",
            "Blocked a frame from accessing a " +
            "cross-origin frame.");
        }
        return globalThis[name];
      }
      Object.defineProperty(proxy, "__plutoRealm",
        { value: realmOf });
      ["Object", "Function", "Array", "Number", "String",
       "Boolean", "Symbol", "BigInt", "Promise", "Error",
       "TypeError", "RangeError", "ReferenceError",
       "SyntaxError", "EvalError", "URIError",
       "AggregateError", "Map", "Set", "WeakMap",
       "WeakSet", "WeakRef", "FinalizationRegistry",
       "Date", "RegExp", "ArrayBuffer",
       "SharedArrayBuffer", "DataView", "Int8Array",
       "Uint8Array", "Uint8ClampedArray", "Int16Array",
       "Uint16Array", "Int32Array", "Uint32Array",
       "Float32Array", "Float64Array", "BigInt64Array",
       "BigUint64Array", "Proxy", "JSON", "Math",
       "Reflect", "Atomics", "document", "navigator",
       "eval", "parseInt", "parseFloat", "isNaN",
       "isFinite", "encodeURI", "encodeURIComponent",
       "decodeURI", "decodeURIComponent", "setTimeout",
       "setInterval", "clearTimeout", "clearInterval",
       "queueMicrotask", "atob", "btoa",
       "structuredClone", "fetch", "crypto", "console",
       "performance", "Event", "CustomEvent",
       "MessageEvent", "EventTarget", "Node", "Element",
       "HTMLElement", "Document", "HTMLDocument",
       "Navigator", "Location", "History", "Window",
       "Blob", "File", "URL", "URLSearchParams",
       "TextEncoder", "TextDecoder", "MutationObserver",
       "requestAnimationFrame", "cancelAnimationFrame",
       "getComputedStyle", "matchMedia", "Image",
       "XMLHttpRequest", "WebSocket", "DOMParser",
       "FormData", "Headers", "Request", "Response",
       "AbortController", "customElements", "screen",
       "history", "devicePixelRatio", "innerWidth",
       "innerHeight", "outerWidth", "outerHeight",
       "scrollX", "scrollY", "Infinity", "NaN",
       "globalThis"]
        .forEach(function (name) {
          if (name in proxy) return;
          Object.defineProperty(proxy, name, {
            enumerable: true, configurable: true,
            get: function () { return realmAccess(name); }
          });
        });
      return proxy;
    }
    Object.defineProperty(proxy, "closed", {
      enumerable: true, configurable: true,
      get: function () {
        if (target.kind === "own") return false;
        var answer = windowHost(
          target.kind === "tab" ? "isTabClosed"
            : "isOpenClosed",
          target.kind === "tab" ? { tabId: target.id }
            : { openId: target.id });
        return !!(answer && answer.closed);
      }
    });
    proxy.close = function () {
      if (target.kind === "tab") {
        windowHost("closeTab", { tabId: target.id });
      } else if (target.kind === "open") {
        windowHost("closeOpen", { openId: target.id });
      } else {
        windowHost("closeSelf", {});
      }
    };
    proxy.postMessage = function (data, arg, transfer) {
      var parsed = parsePostMessageArgs(arg, transfer);
      checkTransfer(parsed.transfer);
      if (target.kind === "own") {
        postMessageToSelf(data, parsed.target, null);
        return;
      }
      // Cross-tab wire form is JSON of the structured
      // clone (record 107); undefined serialises as null.
      var cloned = structuredCloneFn(data);
      var dataJson;
      try {
        dataJson = JSON.stringify(cloned);
      } catch (e) {
        throw dataCloneError(
          "postMessage payload is not JSON-serialisable");
      }
      if (dataJson === undefined) dataJson = "null";
      var sourceOrigin = documentOriginText();
      // "/" resolves to the sender origin here; the
      // receiving worker checks against its own origin.
      var targetOrigin = parsed.target === "/"
        ? sourceOrigin : parsed.target;
      if (target.kind === "tab") {
        windowHost("crossTab", {
          tabId: target.id, dataJson: dataJson,
          targetOrigin: targetOrigin,
          sourceOrigin: sourceOrigin
        });
      } else {
        windowHost("openMessage", {
          openId: target.id, dataJson: dataJson,
          targetOrigin: targetOrigin,
          sourceOrigin: sourceOrigin
        });
      }
    };
    return proxy;
  }
  var statusText = "";
  Object.defineProperties(globalThis, {
    closed: { enumerable: true, configurable: true,
      get: function () {
        var answer = windowHost("isWindowClosed", {});
        return !!(answer && answer.closed);
      } },
    opener: { enumerable: true, configurable: true,
      get: function () {
        var answer = windowHost("opener", {});
        if (!answer || answer.tabId === null ||
            answer.tabId === undefined) return null;
        return makeWindowProxy(
          { kind: "tab", id: answer.tabId });
      } },
    // window.name itself is part 1's family-1 accessor;
    // its host externs sync the DomHost (Stage 1A,
    // tok_host.rs pluto_host_window_name) so a set reaches
    // the shell drain like QuickJS.
    open: { writable: true, configurable: true,
      value: function (url, target, features) {
        var resolved = url === undefined ? "about:blank"
          : (hStr(OP_RESOLVE_URL, 0, domString(url)) ||
             domString(url));
        var targetText = target === undefined ? ""
          : domString(target);
        var lower = targetText.toLowerCase();
        if (lower === "_self" || lower === "_parent" ||
            lower === "_top") {
          if (lower !== "_self" &&
              windowHost("frameTree", {})) {
            // Stage 4: a frame asking for _parent/_top
            // is a top-navigation ask — the renderer
            // gates it on the sandbox flags and relays
            // it up; it never navigates the frame itself.
            windowHost("navigateTop", { url: resolved });
            return topProxy();
          }
          windowHost("navigate", { url: resolved });
          var own = windowHost("ownTabId", {});
          if (own && own.tabId !== null &&
              own.tabId !== undefined) {
            return makeWindowProxy(
              { kind: "tab", id: own.tabId });
          }
          return makeWindowProxy({ kind: "own", id: 0 });
        }
        var noopener = false, noreferrer = false;
        if (features !== undefined) {
          domString(features).split(",")
            .forEach(function (part) {
              var feature = part.split("=")[0]
                .replace(/^\s+|\s+$/g, "").toLowerCase();
              if (feature === "noopener") noopener = true;
              if (feature === "noreferrer") {
                noreferrer = true;
              }
            });
        }
        var answer = windowHost("open", {
          url: resolved, target: targetText,
          noopener: noopener, noreferrer: noreferrer
        });
        return makeWindowProxy({
          kind: "open",
          id: answer && answer.openId ? answer.openId : 0
        });
      } },
    close: { writable: true, configurable: true,
      value: function () {
        windowHost("closeSelf", {});
      } },
    parent: { enumerable: true, configurable: true,
      get: function () {
        // Stage 4: inside a frame, parent is the
        // embedder's proxy; at top level, self.
        return windowHost("frameTree", {})
          ? parentProxy()
          : globalThis;
      } },
    top: { enumerable: true, configurable: true,
      get: function () {
        return windowHost("frameTree", {})
          ? topProxy()
          : globalThis;
      } },
    frames: { enumerable: true, configurable: true,
      get: function () { return globalThis; } },
    length: { enumerable: true, configurable: true,
      get: function () {
        try {
          return globalThis.document
            .querySelectorAll("iframe,frame").length;
        } catch (e) {
          return 0;
        }
      } },
    status: { enumerable: true, configurable: true,
      get: function () { return statusText; },
      set: function (v) { statusText = domString(v); } },
    defaultStatus: { enumerable: true, configurable: true,
      get: function () { return statusText; },
      set: function (v) { statusText = domString(v); } },
    outerWidth: { enumerable: true, configurable: true,
      get: function () { return globalThis.innerWidth; } },
    outerHeight: { enumerable: true, configurable: true,
      get: function () { return globalThis.innerHeight; } },
    scrollX: { enumerable: true, configurable: true,
      get: function () {
        var el = globalThis.document.documentElement;
        return el ? el.scrollLeft || 0 : 0;
      } },
    scrollY: { enumerable: true, configurable: true,
      get: function () {
        var el = globalThis.document.documentElement;
        return el ? el.scrollTop || 0 : 0;
      } },
    pageXOffset: { enumerable: true, configurable: true,
      get: function () { return globalThis.scrollX; } },
    pageYOffset: { enumerable: true, configurable: true,
      get: function () { return globalThis.scrollY; } },
    print: { writable: true, configurable: true,
      value: function () {
        dispatchCore(globalThis,
          new EventCtor("beforeprint"), "beforeprint", null);
        dispatchCore(globalThis,
          new EventCtor("afterprint"), "afterprint", null);
      } },
    confirm: { writable: true, configurable: true,
      value: function () { return false; } },
    prompt: { writable: true, configurable: true,
      value: function () { return null; } },
    isSecureContext: { writable: true, configurable: true,
      value: (function () {
        var proto = location.protocol;
        var host = location.hostname;
        return proto === "https:" || proto === "file:" ||
          host === "localhost" || host === "127.0.0.1" ||
          host === "[::1]";
      })() },
    crossOriginIsolated: { writable: true,
      configurable: true, value: false },
    origin: { enumerable: true, configurable: true,
      get: function () { return documentOriginText(); } },
    postMessage: { writable: true, configurable: true,
      value: function (data, arg, transfer) {
        var parsed = parsePostMessageArgs(arg, transfer);
        postMessageToSelf(data, parsed.target,
          parsed.transfer);
      } }
  });
  // Cross-tab delivery (record 107): the renderer evals
  // this with the sender's JSON payload + origin + tab id
  // after its targetOrigin check. Source is a WindowProxy
  // for the sender tab, so e.source.postMessage replies
  // route back through op 1110. Defined in both engines
  // now (Stage 1A; QuickJS: dom.rs install_clone_helpers).
  Object.defineProperty(globalThis,
    "__pluto_dispatch_cross_tab", {
      writable: true, configurable: true,
      value: function (dataJson, origin, sourceTabId) {
        var event = new globalThis.MessageEvent(
          "message", {
            data: JSON.parse(dataJson),
            origin: domString(origin),
            source: makeWindowProxy(
              { kind: "tab", id: Number(sourceTabId) }),
            ports: []
          });
        dispatchCore(globalThis, event, "message", null);
      }
    });
  // Stage 4 frame delivery: a message from a child
  // frame (source = that iframe's contentWindow proxy,
  // identity-stable with el.contentWindow) or from the
  // parent (source = window.parent proxy). The
  // renderer already enforced targetOrigin.
  Object.defineProperty(globalThis,
    "__pluto_dispatch_frame_message", {
      writable: true, configurable: true,
      value: function (dataJson, origin, handle) {
        var key = String(handle);
        var source = frameProxiesByHandle[key];
        if (!source) {
          source = makeWindowProxy(
            { kind: "frame", handle: key });
          frameProxiesByHandle[key] = source;
        }
        var event = new globalThis.MessageEvent(
          "message", {
            data: JSON.parse(dataJson),
            origin: domString(origin),
            source: source,
            ports: []
          });
        dispatchCore(globalThis, event, "message", null);
      }
    });
  Object.defineProperty(globalThis,
    "__pluto_dispatch_parent_message", {
      writable: true, configurable: true,
      value: function (dataJson, origin) {
        var event = new globalThis.MessageEvent(
          "message", {
            data: JSON.parse(dataJson),
            origin: domString(origin),
            source: parentProxy(),
            ports: []
          });
        dispatchCore(globalThis, event, "message", null);
      }
    });
  // Stage 4: the embedder-side contentWindow factory
  // (the iframe accessor below lives in a later
  // section; this bridges the proxy cache so identity
  // matches message-event sources).
  Object.defineProperty(globalThis,
    "__pluto_frame_window", {
      writable: true, configurable: true,
      value: function (handle, syntheticBlank) {
        var key = String(handle);
        // A connected iframe's browsing context exists
        // synchronously in a browser — contentWindow is
        // non-null the moment the element is appended,
        // holding an initial about:blank document, even
        // when src is already set and the child frame
        // has not spawned yet (our spawn is async, on
        // the next sync_frames tick). Returning null
        // here broke Google's One Google Bar: it creates
        // the ogs iframe, appends it, and immediately
        // reaches for contentWindow.postMessage — a null
        // aborts the popover before it ever reveals.
        // The proxy is identity-stable; messages posted
        // before spawn queue in the renderer and flush
        // when the frame spawns.
        void syntheticBlank;
        var proxy = frameProxiesByHandle[key];
        if (!proxy) {
          proxy = makeWindowProxy(
            { kind: "frame", handle: key,
              synthetic: !!syntheticBlank });
          frameProxiesByHandle[key] = proxy;
        }
        return proxy;
      }
    });
  Object.defineProperty(globalThis, "__pluto_window_proxy", {
    writable: true, configurable: true,
    value: function (tabId) {
      return makeWindowProxy(
        { kind: "tab", id: Number(tabId) });
    }
  });
  ["screenX", "screenY", "screenLeft", "screenTop"]
    .forEach(function (name) {
      Object.defineProperty(globalThis, name, {
        enumerable: true, configurable: true,
        get: function () { return 0; }
      });
    });
  var noopFn = function () {};
  ["moveTo", "moveBy", "resizeTo", "resizeBy", "alert"]
    .forEach(function (name) {
      Object.defineProperty(globalThis, name, {
        writable: true, configurable: true, value: noopFn
      });
    });
  ["locationbar", "toolbar", "menubar", "personalbar",
   "scrollbars", "statusbar"].forEach(function (bar) {
    Object.defineProperty(globalThis, bar, {
      writable: true, configurable: true,
      value: { visible: true }
    });
  });
  defineHandlerProperty(globalThis, "message", globalThis);

  // Canvas toBlob (api178.js; stage H left it for Blob).
  var canvasProto = S.tagProtos &&
    S.tagProtos.HTMLCanvasElement;
  if (canvasProto) {
    defMethod(canvasProto, "toBlob",
      function (callback, type, quality) {
        var url = this.toDataURL(type, quality);
        var comma = url.indexOf(",");
        var binary = atobFn(url.slice(comma + 1));
        var bytes = [];
        for (var i = 0; i < binary.length; i++) {
          bytes.push(binary.charCodeAt(i));
        }
        var mime = type ? domString(type) : "image/png";
        queueMicrotask(function () {
          callback(makeBlob(bytes, mime, BlobProto));
        });
      });
  }

  // Test/navigation reset: drop realm-global stage-L
  // registries so a later script cannot hear a previous
  // script's socket or read its blob URLs/permissions.
  Object.defineProperty(globalThis, "__plutoResetStageL", {
    writable: true, configurable: true,
    value: function () {
      wsById.clear();
      blobUrls.clear();
      permissionStatuses.length = 0;
    }
  });
  // Stage M hand-off: part 7 reuses part 6's buffer/blob/
  // clone/crypto/navigator internals.
  S.stageM = {
    makeArrayBuffer: makeArrayBuffer,
    bufferBytesOf: bufferBytesOf,
    detachArrayBuffer: detachArrayBuffer,
    bytesOfBufferSource: bytesOfBufferSource,
    bytesToUint8: bytesToUint8,
    blobState: blobState,
    blobUrls: blobUrls,
    structuredCloneFn: structuredCloneFn,
    cryptoObj: cryptoObj,
    nav: nav
  };
})();

// === PRELUDE PART 7 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoPrelude;
  delete globalThis.__plutoPrelude;
  var M = S.stageM;
  // tok-js builtins are immutable and Object.is is
  // missing; build.rs rewrites the indexed_db.js shim's
  // Object.is( calls to this global (the only transform).
  Object.defineProperty(globalThis, "__plutoObjectIs", {
    writable: true, configurable: true,
    value: function (a, b) {
      if (a === b) return a !== 0 || 1 / a === 1 / b;
      return a !== a && b !== b;
    }
  });
  var hNum = S.hNum, hStr = S.hStr, domString = S.domString;
  var domError = S.domError, defMethod = S.defMethod;
  var defGetter = S.defGetter, defAccessor = S.defAccessor;
  var EventTargetProto = S.EventTargetProto;
  var standaloneTargets = S.standaloneTargets;
  var dispatchCore = S.dispatchCore;
  var defineHandlerProperty = S.defineHandlerProperty;
  var EventCtor = S.EventCtor, DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto, tagProtos = S.tagProtos;
  var wrap = S.wrap, handleOf = S.handleOf;
  var location = S.location, setTimeoutFn = S.setTimeoutFn;
  var utf8Encode = S.utf8Encode, utf8Decode = S.utf8Decode;
  var b64Encode = S.b64Encode, b64Decode = S.b64Decode;

  // --- DOM stage M: worker/service-worker/indexeddb/
  // subtle/webgl/media/fonts/permissions/api178 remainder
  // (ops 1084-1090; parts 8/9 are the indexed_db.js /
  // webgl.js shims verbatim, the same text QuickJS evals) --
  // Semantics mirror the QuickJS bindings, including
  // departures noted inline. Worker/SW realm execution is
  // child-process based (op 1094/1095, tok_worker.rs):
  // tok-js is one realm per process, so a dedicated
  // worker / service worker runs in a re-exec'd
  // `--tok-worker` child with the worker overlay
  // (tok/worker_prelude.js). Spawn failure / parse gap
  // falls back logged to the closure deopt below
  // (dedicated) or the SwManager QuickJS thread (SW).
  var OP_IDB = 1084, OP_SUBTLE = 1085, OP_MEDIA = 1086,
      OP_WEBGL = 1087, OP_SW = 1088, OP_IMAGE = 1089,
      OP_FONTS = 1090, OP_WORKER_EVAL = 1091,
      OP_WORKER = 1094, OP_WORKER_RPC = 1095,
      OP_GET_ATTRIBUTE = 1016,
      OP_SET_ATTRIBUTE = 1017, OP_REMOVE_ATTRIBUTE = 1018,
      OP_TAG_NAME = 1010, OP_COLLECTION = 1032,
      OP_RESOLVE_URL = 1070, OP_MISC = 1083;
  function hostJson(op, handle, kind, request) {
    var text = hStr(op, handle || 0, kind,
      JSON.stringify(request || {}));
    return text ? JSON.parse(text) : null;
  }
  function illegalGlobal(name, proto) {
    var ctor = function () {
      throw new TypeError(name + " constructor: Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    if (proto) {
      ctor.prototype = proto;
      Object.defineProperty(proto, "constructor",
        { value: ctor, writable: true, configurable: true });
    }
    return ctor;
  }
  function defineGlobal(name, value) {
    if (!(name in globalThis)) {
      Object.defineProperty(globalThis, name, {
        value: value, writable: true, configurable: true
      });
    }
  }
  function softHandle(obj) {
    try { return handleOf(obj); } catch (e) { return 0; }
  }
  function attrOf(h, name) { return hStr(OP_GET_ATTRIBUTE, h, name); }
  function setAttr(h, name, value) {
    return hNum(OP_SET_ATTRIBUTE, h, name, value) === 1;
  }
  function resolveUrlText(text) {
    return hStr(OP_RESOLVE_URL, 0, text) || text;
  }
  function firePlain(obj, type, fields) {
    var event = new EventCtor(type);
    if (fields) {
      Object.keys(fields).forEach(function (k) {
        event[k] = fields[k];
      });
    }
    dispatchCore(obj, event, type, null);
    return event;
  }
  function wireHandlers(obj, types) {
    standaloneTargets.add(obj);
    types.forEach(function (type) {
      defineHandlerProperty(obj, type, obj);
    });
  }

  // Registry for parts 8/9 (the QuickJS
  // Symbol.for('pluto.registry') shape): idbHost over op
  // 1084; webgl.js installs createWebGlContext itself.
  var registry = {};
  registry.idbHost = {
    origin: function () {
      var answer = hostJson(OP_IDB, 0, "origin");
      return answer ? answer.value : null;
    },
    load: function () {
      var answer = hostJson(OP_IDB, 0, "load");
      return answer ? answer.value : null;
    },
    begin: function () {
      var answer = hostJson(OP_IDB, 0, "begin");
      return answer ? answer.value : null;
    },
    commit: function (token, state) {
      var answer = hostJson(OP_IDB, 0, "commit",
        { token: String(token), state: state });
      return answer ? answer.value : "UnknownError";
    },
    abort: function (token) {
      hostJson(OP_IDB, 0, "abort", { token: String(token) });
    }
  };
  // Round R16: OPFS host over op 1104 (the QuickJS
  // registry.opfsHost shape; bindings/opfs.rs).
  registry.opfsHost = {
    origin: function () {
      var answer = hostJson(1104, 0, "origin");
      return answer ? answer.value : null;
    },
    load: function () {
      var answer = hostJson(1104, 0, "load");
      return answer ? answer.value : null;
    },
    begin: function () {
      var answer = hostJson(1104, 0, "begin");
      return answer ? answer.value : null;
    },
    commit: function (token, state) {
      var answer = hostJson(1104, 0, "commit",
        { token: String(token), state: state });
      return answer ? answer.value : "UnknownError";
    },
    abort: function (token) {
      hostJson(1104, 0, "abort", { token: String(token) });
    }
  };
  // Round R19: WebCodecs host over op 1105 (the
  // QuickJS registry.webCodecsHost shape;
  // bindings/webcodecs.rs). call(kind, requestJson)
  // answers a JSON string in both engines.
  registry.webCodecsHost = {
    call: function (kind, requestJson) {
      var answer = hostJson(1105, 0, kind,
        JSON.parse(requestJson || "{}"));
      return JSON.stringify(answer ||
        { ok: false, error: "webcodecs host absent" });
    }
  };
  // Stage 5b: host completion over op 1111 (the QuickJS
  // registry.hostCompletion shape; bindings/
  // host_completion.rs). _seq makes each logical call
  // unique so the host answer cache can tell a buffer
  // retry from a new audioWrite.
  var hostCompletionSeq = 0;
  registry.hostCompletion = {
    call: function (kind, requestJson) {
      var request = JSON.parse(requestJson || "{}");
      request._seq = ++hostCompletionSeq;
      var answer = hostJson(1111, 0, kind, request);
      return JSON.stringify(answer ||
        { ok: false, error: "host completion absent" });
    }
  };
  Object.defineProperty(globalThis,
    Symbol.for("pluto.registry"),
    { value: registry, configurable: true });

  // --- MessageEvent / ErrorEvent (worker.rs
  // install_message_event_globals, verbatim shapes) ---
  function eventCtor(name, fields) {
    var proto = Object.create(EventCtor.prototype);
    var ctor = function (type, init) {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      var event = new EventCtor(type, init);
      Object.setPrototypeOf(event, proto);
      fields.forEach(function (field) {
        event[field[0]] = init && field[0] in init
          ? field[1](init[field[0]]) : field[2];
      });
      return event;
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    defineGlobal(name, ctor);
    return ctor;
  }
  var MessageEventCtor = eventCtor("MessageEvent", [
    ["data", function (v) { return v; }, null],
    ["origin", domString, ""],
    ["lastEventId", domString, ""],
    ["source", function (v) { return v; }, null],
    ["ports", function (v) { return v || []; }, []]
  ]);
  var ErrorEventCtor = eventCtor("ErrorEvent", [
    ["message", domString, ""],
    ["filename", domString, ""],
    ["lineno", Number, 0],
    ["colno", Number, 0],
    ["error", function (v) { return v; }, null]
  ]);

  // --- element URL reflection completion (api178.js
  // urlReflect: href/src/action absolutize; other IDL
  // props stay absent, mirroring QuickJS) ---
  function urlReflect(proto, prop, attr) {
    if (!proto) return;
    defAccessor(proto, prop,
      function () {
        var h = softHandle(this);
        if (!h) return "";
        var raw = attrOf(h, attr);
        if (raw === null) return "";
        return resolveUrlText(raw);
      },
      function (value) {
        setAttr(handleOf(this), attr, domString(value));
      });
  }
  urlReflect(tagProtos.HTMLAnchorElement, "href", "href");
  urlReflect(tagProtos.HTMLAreaElement, "href", "href");
  urlReflect(tagProtos.HTMLLinkElement, "href", "href");
  urlReflect(tagProtos.HTMLScriptElement, "src", "src");
  // Script async/defer/noModule boolean reflection
  // (api178.js mirrors in QuickJS).
  if (tagProtos.HTMLScriptElement) {
    ["async", "defer", "noModule"].forEach(function (prop) {
      var attr = prop.toLowerCase();
      defAccessor(tagProtos.HTMLScriptElement, prop,
        function () {
          var h = softHandle(this);
          return h ? attrOf(h, attr) !== null : false;
        },
        function (v) {
          var h = handleOf(this);
          if (v) hNum(OP_SET_ATTRIBUTE, h, attr, "");
          else hNum(OP_REMOVE_ATTRIBUTE, h, attr);
        });
    });
  }
  urlReflect(tagProtos.HTMLIFrameElement, "src", "src");
  // form.action stays stage G's getter-only accessor
  // (api178 setter is a no-op in QuickJS, mirrored there).
  urlReflect(tagProtos.HTMLSourceElement, "src", "src");
  urlReflect(tagProtos.HTMLEmbedElement, "src", "src");
  urlReflect(tagProtos.HTMLTrackElement, "src", "src");
  ["HTMLScriptElement", "HTMLLinkElement",
   "HTMLIFrameElement"].forEach(function (name) {
    var proto = tagProtos[name];
    if (!proto) return;
    defAccessor(proto, "fetchPriority",
      function () {
        var h = softHandle(this);
        return h ? attrOf(h, "fetchpriority") || "auto"
          : "auto";
      },
      function (value) {
        setAttr(handleOf(this), "fetchpriority",
          domString(value));
      });
  });

  // --- iframe surface reflection (Stage 1A; api178.js
  // mirrors this in QuickJS) ---
  // sandbox/srcdoc/allow/referrerPolicy reflect the
  // content attributes and never throw on read/write.
  // Stage 4: contentWindow is the child-process
  // browsing context's proxy (postMessage + location
  // writes; null when the element has no live frame —
  // disconnected, depth-capped, or spawn failed).
  // contentDocument stays null even same-origin:
  // synchronous document access across processes is
  // deferred by decision (see frames.rs module docs),
  // and a fake Document would be worse than null.
  var iframeProto = tagProtos.HTMLIFrameElement;
  if (iframeProto) {
    [["srcdoc", "srcdoc"], ["allow", "allow"]]
      .forEach(function (pair) {
        defAccessor(iframeProto, pair[0],
          function () {
            var h = softHandle(this);
            return h ? attrOf(h, pair[1]) || "" : "";
          },
          function (value) {
            setAttr(handleOf(this), pair[1],
              domString(value));
          });
      });
    var REFERRER_POLICIES = ["", "no-referrer",
      "no-referrer-when-downgrade", "same-origin", "origin",
      "strict-origin", "origin-when-cross-origin",
      "strict-origin-when-cross-origin", "unsafe-url"];
    defAccessor(iframeProto, "referrerPolicy",
      function () {
        var h = softHandle(this);
        var raw = h ? attrOf(h, "referrerpolicy") || ""
          : "";
        var lower = raw.toLowerCase();
        return REFERRER_POLICIES.indexOf(lower) >= 0
          ? lower : "";
      },
      function (value) {
        setAttr(handleOf(this), "referrerpolicy",
          domString(value));
      });
    // sandbox is a DOMTokenList over the attribute:
    // identity-stable per element, live both ways.
    var sandboxLists = new WeakMap();
    defGetter(iframeProto, "sandbox", function () {
      var el = this;
      var list = sandboxLists.get(el);
      if (list) return list;
      function tokens() {
        var h = softHandle(el);
        var raw = h ? attrOf(h, "sandbox") : null;
        return raw ? raw.split(/\s+/)
          .filter(function (t) { return t !== ""; }) : [];
      }
      function write(next) {
        setAttr(handleOf(el), "sandbox", next.join(" "));
      }
      function check(token) {
        token = domString(token);
        if (token === "" || /\s/.test(token)) {
          throw domError("SyntaxError",
            "The token provided must not be empty or " +
            "contain whitespace");
        }
        return token;
      }
      list = {
        contains: function (token) {
          return tokens().indexOf(domString(token)) >= 0;
        },
        add: function () {
          var next = tokens();
          for (var i = 0; i < arguments.length; i++) {
            var token = check(arguments[i]);
            if (next.indexOf(token) < 0) next.push(token);
          }
          write(next);
        },
        remove: function () {
          var drop = [];
          for (var i = 0; i < arguments.length; i++) {
            drop.push(check(arguments[i]));
          }
          write(tokens().filter(function (t) {
            return drop.indexOf(t) < 0;
          }));
        },
        toggle: function (token, force) {
          token = check(token);
          var has = tokens().indexOf(token) >= 0;
          var want = force === undefined ? !has : !!force;
          if (want && !has) list.add(token);
          if (!want && has) list.remove(token);
          return want;
        },
        item: function (index) {
          var all = tokens();
          return index >= 0 && index < all.length
            ? all[index] : null;
        },
        toString: function () {
          return tokens().join(" ");
        }
      };
      Object.defineProperties(list, {
        length: { enumerable: true, configurable: true,
          get: function () { return tokens().length; } },
        value: { enumerable: true, configurable: true,
          get: function () { return tokens().join(" "); },
          set: function (v) {
            setAttr(handleOf(el), "sandbox",
              domString(v));
          } }
      });
      sandboxLists.set(el, list);
      return list;
    });
    defGetter(iframeProto, "contentWindow",
      function () {
        var h = softHandle(this);
        if (!h || !this.isConnected) return null;
        var src = attrOf(h, "src") || "";
        var synthetic = src === "" ||
          src === "about:blank" ||
          attrOf(h, "srcdoc") !== null;
        return globalThis.__pluto_frame_window
          ? globalThis.__pluto_frame_window(h, synthetic)
          : null;
      });
    defGetter(iframeProto, "contentDocument",
      function () {
        var cw = this.contentWindow;
        if (!cw) return null;
        try { return cw.document || null; }
        catch (e) { return null; }
      });
  }

  // --- document collections (dom.rs images + api178.js
  // collection(): snapshot Arrays with item/namedItem and
  // id/name keys; forms landed in stage G) ---
  function docCollection(selector) {
    var list = Array.from(
      globalThis.document.querySelectorAll(selector));
    list.item = function (i) {
      return i in list ? list[i] : null;
    };
    list.namedItem = function (name) {
      var found = null;
      list.forEach(function (el) {
        if (!found && (el.id === name ||
            (el.getAttribute &&
             el.getAttribute("name") === name))) found = el;
      });
      return found;
    };
    list.forEach(function (el) {
      var key = el.id || (el.getAttribute &&
        el.getAttribute("name"));
      if (key && !(key in list)) list[key] = el;
    });
    return list;
  }
  [["images", "img"], ["links", "a[href],area[href]"],
   ["scripts", "script"], ["embeds", "embed"],
   ["plugins", "embed"], ["anchors", "a[name]"],
   ["applets", "applet"], ["all", "*"]]
    .forEach(function (pair) {
      defGetter(DocumentProto, pair[0], function () {
        return docCollection(pair[1]);
      });
    });

  // Test/navigation reset for stage-M registries (core
  // part; the lazy part registers its own reset).
  Object.defineProperty(globalThis, "__plutoResetStageM", {
    writable: true, configurable: true,
    value: function () {
      if (globalThis.__plutoResetStageMLazy) {
        globalThis.__plutoResetStageMLazy();
      }
      if (globalThis.__plutoResetStageMWebGl) {
        globalThis.__plutoResetStageMWebGl();
      }
    }
  });
  // Hand-off to the lazy stage-M parts (10 api178
  // remainder, 11 subtle/fonts/worker/SW/navigator;
  // lazy-installed by the realm on first keyword use --
  // pool caps, see TOK-JS-EMBEDDING.md stage M). The stash
  // is a non-enumerable global either lazy part may read
  // in any install order.
  Object.defineProperty(globalThis, "__plutoStageM", {
    writable: true, configurable: true,
    value: {
      defineGlobal: defineGlobal,
      illegalGlobal: illegalGlobal,
      firePlain: firePlain,
      wireHandlers: wireHandlers,
      hostJson: hostJson,
      softHandle: softHandle,
      attrOf: attrOf,
      setAttr: setAttr,
      resolveUrlText: resolveUrlText,
      hStr: hStr, hNum: hNum,
      domString: domString, domError: domError,
      utf8Encode: utf8Encode, utf8Decode: utf8Decode,
      b64Encode: b64Encode, b64Decode: b64Decode,
      EventCtor: EventCtor,
      EventTargetProto: EventTargetProto,
      DocumentProto: DocumentProto,
      ElementProto: ElementProto,
      tagProtos: tagProtos,
      defMethod: defMethod,
      defGetter: defGetter,
      defAccessor: defAccessor,
      dispatchCore: dispatchCore,
      standaloneTargets: standaloneTargets,
      defineHandlerProperty: defineHandlerProperty,
      setTimeoutFn: setTimeoutFn,
      location: location,
      handleOf: handleOf,
      wrap: wrap,
      registry: registry,
      MessageEventCtor: MessageEventCtor,
      ErrorEventCtor: ErrorEventCtor,
      M: M,
      ops: {
        OP_IDB: OP_IDB, OP_SUBTLE: OP_SUBTLE,
        OP_MEDIA: OP_MEDIA, OP_WEBGL: OP_WEBGL,
        OP_SW: OP_SW, OP_IMAGE: OP_IMAGE,
        OP_FONTS: OP_FONTS, OP_WORKER_EVAL: OP_WORKER_EVAL,
        OP_WORKER: OP_WORKER, OP_WORKER_RPC: OP_WORKER_RPC,
        OP_RESOLVE_URL: OP_RESOLVE_URL, OP_MISC: OP_MISC
      }
    }
  });
})();


// === PRELUDE PART 10 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoStageM;
  var defineGlobal = S.defineGlobal;
  var illegalGlobal = S.illegalGlobal;
  var firePlain = S.firePlain;
  var EventCtor = S.EventCtor;
  var DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto;
  var tagProtos = S.tagProtos;
  var defMethod = S.defMethod, defGetter = S.defGetter;
  var defAccessor = S.defAccessor, domError = S.domError;
  var dispatchCore = S.dispatchCore;
  var hNum = S.hNum, domString = S.domString;
  var standaloneTargets = S.standaloneTargets;
  var defineHandlerProperty = S.defineHandlerProperty;
  var setTimeoutFn = S.setTimeoutFn, location = S.location;
  var M = S.M;

  // --- api178 remainder audit fill (api178.js globals the
  // earlier stages did not install; shapes mirror it) ---
  // Illegal-constructor feature-detect surface.
  ["Animation", "AnimationTimeline", "CSSAnimation",
   "CSSTransition", "CSSRule", "CSSStyleRule", "StyleSheet",
   "StyleSheetList", "MediaList", "ElementInternals",
   "CustomStateSet", "SVGElement", "MathMLElement",
   "NamedNodeMap", "DocumentType", "CDATASection",
   "ProcessingInstruction", "VisualViewport",
   "ScreenOrientation", "PerformanceEntry",
   "PerformanceMark", "PerformanceMeasure",
   "PerformanceNavigationTiming", "PerformanceResourceTiming",
   "PerformanceObserver", "Attr", "RadioNodeList"]
    .forEach(function (name) {
      defineGlobal(name, illegalGlobal(name));
    });
  // Event constructors api178/events.rs install that the
  // earlier stages may not have: plain Event subclasses
  // carrying init fields.
  ["WheelEvent", "TouchEvent", "FocusEvent", "InputEvent",
   "CompositionEvent", "ClipboardEvent", "DragEvent",
   "BeforeUnloadEvent", "PromiseRejectionEvent",
   "AnimationEvent", "TransitionEvent", "DeviceMotionEvent",
   "DeviceOrientationEvent", "GamepadEvent",
   "SecurityPolicyViolationEvent", "PageTransitionEvent"]
    .forEach(function (name) {
      if (name in globalThis) return;
      var proto = Object.create(EventCtor.prototype);
      var ctor = function (type, init) {
        if (!(this instanceof ctor)) {
          throw new TypeError(
            name + " constructor requires new");
        }
        var event = new EventCtor(type, init);
        Object.setPrototypeOf(event, proto);
        if (init && typeof init === "object") {
          Object.keys(init).forEach(function (key) {
            event[key] = init[key];
          });
        }
        return event;
      };
      Object.defineProperty(ctor, "name", { value: name });
      ctor.prototype = proto;
      Object.defineProperty(proto, "constructor",
        { value: ctor, writable: true, configurable: true });
      defineGlobal(name, ctor);
    });
  defineGlobal("Option", function Option(text, value,
      defaultSelected, selected) {
    var el = globalThis.document.createElement("option");
    if (text !== undefined) el.textContent = String(text);
    if (value !== undefined) el.value = String(value);
    if (defaultSelected) el.setAttribute("selected", "");
    if (selected) el.selected = true;
    return el;
  });
  // DataTransfer (api178.js minimal real shape).
  var DataTransferProto = {};
  var DataTransferCtor = function DataTransfer() {
    if (!(this instanceof DataTransferCtor)) {
      throw new TypeError(
        "DataTransfer constructor requires new");
    }
    var dt = Object.create(DataTransferProto);
    var data = new Map();
    dt.dropEffect = "none";
    dt.effectAllowed = "uninitialized";
    dt.files = [];
    dt.items = [];
    Object.defineProperty(dt, "types", {
      enumerable: true,
      get: function () { return Array.from(data.keys()); }
    });
    dt.setData = function (format, value) {
      data.set(String(format).toLowerCase(), String(value));
    };
    dt.getData = function (format) {
      return data.get(String(format).toLowerCase()) || "";
    };
    dt.clearData = function (format) {
      if (format === undefined) data.clear();
      else data.delete(String(format).toLowerCase());
    };
    dt.setDragImage = function () {};
    return dt;
  };
  DataTransferCtor.prototype = DataTransferProto;
  defineGlobal("DataTransfer", DataTransferCtor);
  // CSSStyleValue (api178.js).
  var CSSStyleValueCtor = function CSSStyleValue(value) {
    this._value = String(value);
  };
  CSSStyleValueCtor.prototype.toString = function () {
    return this._value;
  };
  CSSStyleValueCtor.parse = function (property, cssText) {
    return new CSSStyleValueCtor(cssText);
  };
  CSSStyleValueCtor.parseAll = function (property, cssText) {
    return [new CSSStyleValueCtor(cssText)];
  };
  defineGlobal("CSSStyleValue", CSSStyleValueCtor);
  // DocumentTimeline / KeyframeEffect (api178.js).
  var DocumentTimelineCtor = function DocumentTimeline() {
    if (!(this instanceof DocumentTimelineCtor)) {
      throw new TypeError(
        "DocumentTimeline constructor requires new");
    }
    return Object.create(DocumentTimelineCtor.prototype);
  };
  defGetter(DocumentTimelineCtor.prototype, "currentTime",
    function () {
      return globalThis.performance
        ? globalThis.performance.now() : 0;
    });
  defineGlobal("DocumentTimeline", DocumentTimelineCtor);
  var KeyframeEffectCtor = function KeyframeEffect(target,
      keyframes, options) {
    if (!(this instanceof KeyframeEffectCtor)) {
      throw new TypeError(
        "KeyframeEffect constructor requires new");
    }
    var effect = Object.create(KeyframeEffectCtor.prototype);
    effect.target = target;
    effect._keyframes = keyframes;
    effect._options = options;
    return effect;
  };
  defMethod(KeyframeEffectCtor.prototype, "getKeyframes",
    function () {
      return Array.isArray(this._keyframes)
        ? this._keyframes : [];
    });
  defMethod(KeyframeEffectCtor.prototype, "setKeyframes",
    function (keyframes) { this._keyframes = keyframes; });
  defMethod(KeyframeEffectCtor.prototype, "getTiming",
    function () { return this._options || {}; });
  defMethod(KeyframeEffectCtor.prototype, "getComputedTiming",
    function () {
      return { progress: null, currentIteration: null };
    });
  defineGlobal("KeyframeEffect", KeyframeEffectCtor);

  // DOMRect / DOMPoint / DOMMatrix (+ReadOnly).
  function rectLike(name, readonly) {
    var proto = {};
    Object.defineProperty(proto, Symbol.toStringTag,
      { value: name, configurable: true });
    var ctor = function (x, y, width, height) {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      var rect = Object.create(proto);
      rect.x = Number(x) || 0;
      rect.y = Number(y) || 0;
      rect.width = Number(width) || 0;
      rect.height = Number(height) || 0;
      return rect;
    };
    ctor.prototype = proto;
    [["top", function () { return this.y; }],
     ["bottom", function () { return this.y + this.height; }],
     ["left", function () { return this.x; }],
     ["right", function () { return this.x + this.width; }]]
      .forEach(function (pair) {
        defGetter(proto, pair[0], pair[1]);
      });
    defMethod(proto, "toJSON", function () {
      return { x: this.x, y: this.y, width: this.width,
        height: this.height, top: this.top,
        right: this.right, bottom: this.bottom,
        left: this.left };
    });
    ctor.fromRect = function (other) {
      other = other || {};
      return new ctor(other.x, other.y, other.width,
        other.height);
    };
    void readonly;
    defineGlobal(name, ctor);
    return ctor;
  }
  rectLike("DOMRectReadOnly", true);
  rectLike("DOMRect", false);
  function pointLike(name) {
    var proto = {};
    var ctor = function (x, y, z, w) {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      var point = Object.create(proto);
      point.x = Number(x) || 0;
      point.y = Number(y) || 0;
      point.z = Number(z) || 0;
      point.w = w === undefined ? 1 : Number(w);
      return point;
    };
    ctor.prototype = proto;
    defMethod(proto, "toJSON", function () {
      return { x: this.x, y: this.y, z: this.z, w: this.w };
    });
    ctor.fromPoint = function (other) {
      other = other || {};
      return new ctor(other.x, other.y, other.z, other.w);
    };
    defineGlobal(name, ctor);
  }
  pointLike("DOMPointReadOnly");
  pointLike("DOMPoint");
  function matrixLike(name) {
    var proto = {};
    var ctor = function (init) {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      var matrix = Object.create(proto);
      var values = [1, 0, 0, 1, 0, 0];
      if (Array.isArray(init) && init.length >= 6) {
        values = init.slice(0, 6).map(Number);
      } else if (typeof init === "string") {
        var match = /matrix\(([^)]+)\)/.exec(init);
        if (match) {
          values = match[1].split(",").map(function (part) {
            return Number(part.trim());
          });
        }
      }
      matrix.a = values[0]; matrix.b = values[1];
      matrix.c = values[2]; matrix.d = values[3];
      matrix.e = values[4]; matrix.f = values[5];
      matrix.m11 = matrix.a; matrix.m12 = matrix.b;
      matrix.m21 = matrix.c; matrix.m22 = matrix.d;
      matrix.m41 = matrix.e; matrix.m42 = matrix.f;
      matrix.is2D = true;
      matrix.isIdentity = values.join(",") === "1,0,0,1,0,0";
      return matrix;
    };
    ctor.prototype = proto;
    defMethod(proto, "multiply", function (other) {
      other = other || {};
      return new ctor([
        this.a * (other.a || 0) + this.c * (other.b || 0),
        this.b * (other.a || 0) + this.d * (other.b || 0),
        this.a * (other.c || 0) + this.c * (other.d || 0),
        this.b * (other.c || 0) + this.d * (other.d || 0),
        this.a * (other.e || 0) + this.c * (other.f || 0) +
          this.e,
        this.b * (other.e || 0) + this.d * (other.f || 0) +
          this.f
      ]);
    });
    defMethod(proto, "translate", function (x, y) {
      return this.multiply(new ctor(
        [1, 0, 0, 1, Number(x) || 0, Number(y) || 0]));
    });
    defMethod(proto, "scale", function (x, y) {
      return this.multiply(new ctor([Number(x) || 0, 0, 0,
        y === undefined ? Number(x) || 0 : Number(y), 0, 0]));
    });
    defMethod(proto, "toString", function () {
      return "matrix(" + [this.a, this.b, this.c, this.d,
        this.e, this.f].join(", ") + ")";
    });
    defMethod(proto, "toJSON", function () {
      return { a: this.a, b: this.b, c: this.c, d: this.d,
        e: this.e, f: this.f, is2D: true,
        isIdentity: this.isIdentity };
    });
    ctor.fromMatrix = function (other) {
      other = other || {};
      return new ctor([other.a, other.b, other.c, other.d,
        other.e, other.f]);
    };
    defineGlobal(name, ctor);
  }
  matrixLike("DOMMatrixReadOnly");
  matrixLike("DOMMatrix");

  // DOMParser / XMLSerializer / XMLDocument / XPath live
  // in the shared xml_family.js (prelude part 13, verbatim
  // in QuickJS too). detachedDocument/implementationOf stay
  // for document.implementation.createHTMLDocument.
  function detachedDocument(title) {
    var doc = globalThis.document;
    var html = doc.createElement("html");
    var head = doc.createElement("head");
    var body = doc.createElement("body");
    if (title) {
      var titleEl = doc.createElement("title");
      titleEl.textContent = String(title);
      head.appendChild(titleEl);
    }
    html.appendChild(head);
    html.appendChild(body);
    var parsed = {
      nodeType: 9,
      documentElement: html,
      head: head,
      body: body,
      title: title ? String(title) : "",
      implementation: null,
      createElement: function (tag) {
        return doc.createElement(tag);
      },
      createTextNode: function (text) {
        return doc.createTextNode(text);
      },
      querySelector: function (selector) {
        return html.querySelector(selector);
      },
      querySelectorAll: function (selector) {
        return html.querySelectorAll(selector);
      },
      getElementById: function (id) {
        return html.querySelector("#" + id);
      }
    };
    parsed.implementation = implementationOf(parsed);
    return parsed;
  }
  function implementationOf(owner) {
    return {
      createHTMLDocument: function (title) {
        return detachedDocument(title);
      },
      createDocumentType: function (name, publicId,
          systemId) {
        return { nodeType: 10, name: String(name),
          publicId: publicId || "", systemId: systemId || "" };
      },
      hasFeature: function () { return true; }
    };
    void owner;
  }
  if (!("implementation" in DocumentProto)) {
    defGetter(DocumentProto, "implementation", function () {
      if (!this.__plutoImplementation) {
        this.__plutoImplementation = implementationOf(this);
      }
      return this.__plutoImplementation;
    });
  }
  // scheduler / TaskController (api178.js).
  if (!("scheduler" in globalThis)) {
    defineGlobal("scheduler", {
      postTask: function (callback, options) {
        var delay = options && options.delay
          ? Number(options.delay) : 0;
        return new Promise(function (resolve, reject) {
          setTimeoutFn(function () {
            try {
              resolve(callback());
            } catch (e) {
              reject(e);
            }
          }, delay);
        });
      },
      yield: function () {
        return new Promise(function (resolve) {
          setTimeoutFn(resolve, 0);
        });
      }
    });
  }
  if (!("TaskController" in globalThis) &&
      typeof globalThis.AbortController === "function") {
    var TaskControllerCtor = function TaskController(options) {
      var controller = new globalThis.AbortController();
      var priority = options && options.priority
        ? String(options.priority) : "user-visible";
      try {
        Object.defineProperty(controller.signal, "priority",
          { get: function () { return priority; },
            configurable: true });
      } catch (e) { /* signal may be frozen */ }
      controller.setPriority = function (next) {
        priority = String(next);
      };
      return controller;
    };
    defineGlobal("TaskController", TaskControllerCtor);
    var TaskPriorityChangeEventCtor =
      function TaskPriorityChangeEvent(type, init) {
        var event = new EventCtor(type, init);
        event.previousPriority = init &&
          init.previousPriority;
        return event;
      };
    defineGlobal("TaskPriorityChangeEvent",
      TaskPriorityChangeEventCtor);
  }

  // Intl (api178.js en-US surface: DateTimeFormat /
  // NumberFormat real formatting, the rest shape-complete).
  if (!("Intl" in globalThis)) {
    var DateTimeFormatCtor = function DateTimeFormat(locales,
        options) {
      if (!(this instanceof DateTimeFormatCtor)) {
        return new DateTimeFormatCtor(locales, options);
      }
      this._locales = locales;
      this._options = options || {};
    };
    defMethod(DateTimeFormatCtor.prototype, "format",
      function (value) {
        var date = value instanceof Date ? value
          : new Date(value === undefined ? Date.now() : value);
        var options = this._options;
        var datePart = (date.getMonth() + 1) + "/" +
          date.getDate() + "/" +
          String(date.getFullYear()).slice(2);
        if (options.dateStyle === "full" ||
            options.dateStyle === "long") {
          datePart = date.toDateString();
        }
        var timePart = "";
        if (options.hour !== undefined ||
            options.timeStyle !== undefined) {
          var hours = date.getHours();
          var suffix = hours >= 12 ? "PM" : "AM";
          var hour12 = hours % 12 || 12;
          timePart = hour12 + ":" +
            String(date.getMinutes()).padStart(2, "0");
          if (options.second !== undefined ||
              options.timeStyle === "medium" ||
              options.timeStyle === "full") {
            timePart += ":" +
              String(date.getSeconds()).padStart(2, "0");
          }
          timePart += " " + suffix;
        }
        if (options.dateStyle !== undefined &&
            options.timeStyle !== undefined) {
          return datePart + ", " + timePart;
        }
        if (timePart && options.year === undefined &&
            options.month === undefined &&
            options.day === undefined &&
            options.dateStyle === undefined) {
          return timePart;
        }
        return datePart;
      });
    defMethod(DateTimeFormatCtor.prototype, "resolvedOptions",
      function () {
        return { locale: "en-US", calendar: "gregory",
          numberingSystem: "latn", timeZone: "UTC" };
      });
    var NumberFormatCtor = function NumberFormat(locales,
        options) {
      if (!(this instanceof NumberFormatCtor)) {
        return new NumberFormatCtor(locales, options);
      }
      this._options = options || {};
    };
    defMethod(NumberFormatCtor.prototype, "format",
      function (value) {
        var number = Number(value);
        var options = this._options;
        var fixedOf = function (value, digits) {
          var scale = Math.pow(10, digits);
          var rounded = Math.round(value * scale) / scale;
          var text = String(rounded);
          if (digits > 0) {
            var dot = text.indexOf(".");
            if (dot < 0) {
              text += "." + "0".repeat(digits);
            } else {
              while (text.length - dot - 1 < digits) {
                text += "0";
              }
            }
          }
          return text;
        };
        if (options.style === "percent") {
          return fixedOf(number * 100,
            options.maximumFractionDigits || 0) + "%";
        }
        if (options.style === "currency") {
          return "$" + fixedOf(number, 2);
        }
        var fixed = fixedOf(number,
          options.maximumFractionDigits === undefined
            ? (Number.isInteger(number) ? 0 : 3)
            : options.maximumFractionDigits);
        var parts = fixed.split(".");
        parts[0] = parts[0].replace(
          /\B(?=(\d{3})+(?!\d))/g, ",");
        if (parts[1]) {
          parts[1] = parts[1].replace(/0+$/, "");
          if (!parts[1]) parts.pop();
        }
        return parts.join(".");
      });
    defMethod(NumberFormatCtor.prototype, "resolvedOptions",
      function () {
        return { locale: "en-US", numberingSystem: "latn",
          style: this._options.style || "decimal" };
      });
    var intlStub = function (name, methods) {
      var ctor = function () {
        if (!(this instanceof ctor)) return new ctor();
      };
      Object.defineProperty(ctor, "name", { value: name });
      Object.keys(methods).forEach(function (method) {
        ctor.prototype[method] = methods[method];
      });
      ctor.prototype.resolvedOptions = function () {
        return { locale: "en-US" };
      };
      return ctor;
    };
    defineGlobal("Intl", {
      DateTimeFormat: DateTimeFormatCtor,
      NumberFormat: NumberFormatCtor,
      PluralRules: intlStub("PluralRules", {
        select: function (n) { return n === 1 ? "one" : "other"; }
      }),
      RelativeTimeFormat: intlStub("RelativeTimeFormat", {
        format: function (value, unit) {
          return value + " " + unit +
            (Math.abs(value) === 1 ? "" : "s") +
            (value < 0 ? " ago" : " from now");
        }
      }),
      ListFormat: intlStub("ListFormat", {
        format: function (list) {
          return Array.from(list).join(", ");
        }
      }),
      Collator: intlStub("Collator", {
        compare: function (a, b) {
          return String(a) < String(b) ? -1
            : String(a) > String(b) ? 1 : 0;
        }
      }),
      Segmenter: intlStub("Segmenter", {
        segment: function (text) {
          return Array.from(String(text)).map(
            function (segment, index) {
              return { segment: segment, index: index,
                isWordLike: /\w/.test(segment) };
            });
        }
      }),
      DisplayNames: intlStub("DisplayNames", {
        of: function (code) { return String(code); }
      }),
      getCanonicalLocales: function (locales) {
        return Array.isArray(locales) ? locales.slice()
          : [String(locales || "en-US")];
      },
      supportedValuesOf: function (key) {
        switch (key) {
          case "calendar": return ["gregory"];
          case "collation": return ["default"];
          case "currency": return ["USD", "EUR", "GBP"];
          case "numberingSystem": return ["latn"];
          case "timeZone": return ["UTC"];
          case "unit": return ["second", "minute", "hour",
            "day", "week", "month", "year", "percent",
            "byte", "kilobyte", "megabyte", "gigabyte",
            "celsius", "fahrenheit", "meter", "kilometer",
            "mile", "liter", "gram", "kilogram"];
          default:
            throw new RangeError("Invalid key: " + key);
        }
      }
    });
  }

  // CSSStyleSheet + document.styleSheets/adoptedStyleSheets
  // (api178.js shapes; adopted sheets apply through managed
  // <style> elements).
  function parseCssRules(text) {
    var src = String(text || "").replace(/\/\*[\s\S]*?\*\//g,
      "");
    var rules = [];
    var i = 0;
    while (i < src.length) {
      while (i < src.length && /\s/.test(src[i])) i++;
      if (i >= src.length) break;
      var brace = src.indexOf("{", i);
      var semi = src.indexOf(";", i);
      if (semi >= 0 && (brace < 0 || semi < brace) &&
          src[i] === "@") {
        rules.push(src.slice(i, semi + 1).trim());
        i = semi + 1;
        continue;
      }
      if (brace < 0) break;
      var depth = 0, j = brace;
      for (; j < src.length; j++) {
        if (src[j] === "{") depth++;
        else if (src[j] === "}") {
          depth--;
          if (depth === 0) { j++; break; }
        }
      }
      rules.push(src.slice(i, j).trim());
      i = j;
    }
    return rules.filter(Boolean).map(function (cssText) {
      var open = cssText.indexOf("{");
      var match = open > 0 && cssText.endsWith("}")
        ? [cssText, cssText.slice(0, open),
           cssText.slice(open + 1, -1)] : null;
      var rule = { cssText: cssText, type: 1,
        parentStyleSheet: null };
      if (match && match[1].trim().charAt(0) !== "@") {
        rule.selectorText = match[1].trim();
        var decls = {};
        match[2].split(";").forEach(function (decl) {
          var colon = decl.indexOf(":");
          if (colon > 0) {
            decls[decl.slice(0, colon).trim()] =
              decl.slice(colon + 1).trim()
                .replace(/!important$/, "").trim();
          }
        });
        rule.style = Object.assign(decls, {
          cssText: match[2].trim(),
          getPropertyValue: function (p) {
            return decls[p] || "";
          },
          setProperty: function (p, v) { decls[p] = v; },
          removeProperty: function (p) {
            var old = decls[p] || "";
            delete decls[p];
            return old;
          }
        });
      } else if (match &&
          match[1].trim().indexOf("@media") === 0) {
        rule.type = 4;
        rule.conditionText =
          match[1].trim().slice(6).trim();
        rule.cssRules = parseCssRules(match[2]);
      } else if (cssText.indexOf("@import") === 0) {
        rule.type = 3;
        var href = /url\(["']?([^"')]+)|["']([^"']+)["']/
          .exec(cssText);
        rule.href = href ? href[1] || href[2] : "";
      }
      return rule;
    });
  }
  var adoptedSheets = [];
  var managedStyles = new Map();
  function syncAdopted() {
    var doc = globalThis.document;
    Array.from(managedStyles).forEach(function (pair) {
      var sheet = pair[0], el = pair[1];
      if (adoptedSheets.indexOf(sheet) < 0 || sheet.disabled) {
        el.remove();
        managedStyles.delete(sheet);
      } else if (el.textContent !== sheet._text) {
        el.textContent = sheet._text;
      }
    });
    adoptedSheets.forEach(function (sheet) {
      if (sheet.disabled || managedStyles.has(sheet)) return;
      var el = doc.createElement("style");
      el.setAttribute("data-pluto-adopted", "");
      el.textContent = sheet._text || "";
      (doc.head || doc.documentElement).appendChild(el);
      managedStyles.set(sheet, el);
    });
  }
  var CSSStyleSheetProto = {};
  var CSSStyleSheetCtor = function CSSStyleSheet(options) {
    if (!(this instanceof CSSStyleSheetCtor)) {
      throw new TypeError(
        "CSSStyleSheet constructor requires new");
    }
    var sheet = Object.create(CSSStyleSheetProto);
    sheet._constructed = true;
    sheet._text = "";
    sheet._ownerNode = null;
    sheet.ownerNode = null;
    sheet.href = null;
    sheet.title = "";
    sheet.disabled = false;
    sheet.media = { mediaText: options && options.media
      ? String(options.media) : "" };
    sheet.type = "text/css";
    sheet.parentStyleSheet = null;
    return sheet;
  };
  CSSStyleSheetCtor.prototype = CSSStyleSheetProto;
  defGetter(CSSStyleSheetProto, "cssRules", function () {
    var sheet = this;
    var rules = parseCssRules(sheet._text);
    rules.forEach(function (rule) {
      rule.parentStyleSheet = sheet;
    });
    return rules;
  });
  defGetter(CSSStyleSheetProto, "rules", function () {
    return this.cssRules;
  });
  defMethod(CSSStyleSheetProto, "replaceSync",
    function (text) {
      this._text = String(text);
      syncAdopted();
    });
  defMethod(CSSStyleSheetProto, "replace", function (text) {
    this.replaceSync(text);
    return Promise.resolve(this);
  });
  defMethod(CSSStyleSheetProto, "insertRule",
    function (rule, index) {
      var rules = parseCssRules(this._text).map(
        function (r) { return r.cssText; });
      var at = index === undefined ? rules.length : index;
      if (at < 0 || at > rules.length) {
        throw domError("IndexSizeError",
          "Index out of bounds");
      }
      rules.splice(at, 0, String(rule));
      this._text = rules.join("\n");
      syncAdopted();
      return at;
    });
  defMethod(CSSStyleSheetProto, "deleteRule", function (index) {
    var rules = parseCssRules(this._text).map(
      function (r) { return r.cssText; });
    if (index < 0 || index >= rules.length) {
      throw domError("IndexSizeError", "Index out of bounds");
    }
    rules.splice(index, 1);
    this._text = rules.join("\n");
    syncAdopted();
  });
  defMethod(CSSStyleSheetProto, "addRule",
    function (selector, style, index) {
      return this.insertRule(
        selector + " { " + style + " }", index);
    });
  defMethod(CSSStyleSheetProto, "removeRule", function (index) {
    this.deleteRule(index || 0);
  });
  defineGlobal("CSSStyleSheet", CSSStyleSheetCtor);
  function sheetForElement(el) {
    var isLink = el.tagName === "LINK";
    var sheet = new CSSStyleSheetCtor();
    sheet._constructed = false;
    sheet._ownerNode = el;
    sheet.ownerNode = el;
    sheet.href = isLink ? el.getAttribute("href") || null
      : null;
    sheet.title = el.getAttribute("title") || "";
    sheet.media = { mediaText: el.getAttribute("media") || "" };
    Object.defineProperty(sheet, "_text", {
      configurable: true,
      get: function () {
        return isLink ? el.__plutoSheetText || ""
          : el.textContent;
      },
      set: function (v) { if (!isLink) el.textContent = v; }
    });
    Object.defineProperty(sheet, "disabled", {
      configurable: true, enumerable: true,
      get: function () {
        return el.hasAttribute("data-pluto-sheet-disabled");
      },
      set: function (v) {
        if (v) el.setAttribute("data-pluto-sheet-disabled",
          "");
        else el.removeAttribute("data-pluto-sheet-disabled");
        if (!isLink) {
          if (v && el.textContent) {
            el.__plutoParkedCss = el.textContent;
            el.textContent = "";
          } else if (!v &&
              el.__plutoParkedCss !== undefined) {
            el.textContent = el.__plutoParkedCss;
            delete el.__plutoParkedCss;
          }
        }
      }
    });
    return sheet;
  }
  defGetter(DocumentProto, "styleSheets", function () {
    var els = Array.from(this.querySelectorAll(
      "style,link[rel~=\"stylesheet\"]"));
    var list = els.map(sheetForElement).concat(adoptedSheets);
    list.item = function (i) {
      return i in list ? list[i] : null;
    };
    return list;
  });
  Object.defineProperty(DocumentProto, "adoptedStyleSheets", {
    configurable: true, enumerable: true,
    get: function () { return adoptedSheets.slice(); },
    set: function (sheets) {
      adoptedSheets = Array.from(sheets || []);
      syncAdopted();
    }
  });
  // Shadow-root adopted sheets (api178.js parity): managed
  // <style> elements inside the shadow tree, so the shadow
  // stylesheet pass picks them up scoped.
  if (globalThis.ShadowRoot && globalThis.ShadowRoot.prototype) {
    var perRootAdopted = new WeakMap();
    Object.defineProperty(globalThis.ShadowRoot.prototype,
      "adoptedStyleSheets", {
        configurable: true, enumerable: true,
        get: function () {
          return (perRootAdopted.get(this) || []).slice();
        },
        set: function (sheets) {
          Array.from(this.querySelectorAll(
            "style[data-pluto-adopted]")).forEach(
            function (el) { el.remove(); });
          var next = Array.from(sheets || []);
          perRootAdopted.set(this, next);
          var root = this;
          next.forEach(function (sheet) {
            if (sheet.disabled) return;
            var el = globalThis.document.createElement("style");
            el.setAttribute("data-pluto-adopted", "");
            el.textContent = sheet._text || "";
            root.appendChild(el);
          });
        }
      });
  }
  ["HTMLStyleElement", "HTMLLinkElement"].forEach(
    function (name) {
      if (tagProtos[name]) {
        defGetter(tagProtos[name], "sheet", function () {
          return sheetForElement(this);
        });
      }
    });

  // Document/window api178 remainder.
  defGetter(DocumentProto, "URL", function () {
    return location.href;
  });
  defGetter(DocumentProto, "documentURI", function () {
    return location.href;
  });
  defGetter(DocumentProto, "defaultView", function () {
    return globalThis;
  });
  defGetter(DocumentProto, "doctype", function () {
    var found = null;
    Array.from(this.childNodes).forEach(function (node) {
      if (!found && node.nodeType === 10) found = node;
    });
    return found;
  });
  defGetter(DocumentProto, "timeline", function () {
    return { currentTime: globalThis.performance
      ? globalThis.performance.now() : 0 };
  });
  defMethod(DocumentProto, "getAnimations", function () {
    var set = globalThis.__plutoLiveAnimations180;
    return set ? Array.from(set).filter(function (a) {
      return a.playState === "running" ||
             a.playState === "paused";
    }) : [];
  });
  // Record 180: document.write/writeln/open/close (tok
  // had none). Host ops 1107/1108/1109; written scripts are
  // parser-inserted host-side.
  defMethod(DocumentProto, "write", function () {
    var text = "";
    for (var i = 0; i < arguments.length; i++) {
      text += domString(arguments[i]);
    }
    if (!hNum(1107, 0, text)) {
      throw domError("InvalidStateError",
        "document.write is not allowed now");
    }
  });
  defMethod(DocumentProto, "writeln", function () {
    var text = "";
    for (var i = 0; i < arguments.length; i++) {
      text += domString(arguments[i]);
    }
    if (!hNum(1107, 0, text + "\n")) {
      throw domError("InvalidStateError",
        "document.write is not allowed now");
    }
  });
  defMethod(DocumentProto, "open", function () {
    hNum(1108, 0);
    return this;
  });
  defMethod(DocumentProto, "close", function () {
    hNum(1109, 0);
  });
  defMethod(DocumentProto, "importNode", function (node, deep) {
    return node.cloneNode(!!deep);
  });
  defMethod(DocumentProto, "adoptNode", function (node) {
    return node;
  });
  defMethod(DocumentProto, "execCommand", function (command) {
    var cmd = String(command).toLowerCase();
    if (cmd === "selectall") {
      var sel = globalThis.getSelection &&
        globalThis.getSelection();
      if (sel && this.body) {
        sel.removeAllRanges();
        var range = this.createRange();
        range.selectNodeContents(this.body);
        sel.addRange(range);
        return true;
      }
      return false;
    }
    if (cmd === "copy" || cmd === "cut") {
      var selection = globalThis.getSelection &&
        globalThis.getSelection();
      var text = selection ? String(selection) : "";
      if (text && M.nav.clipboard &&
          M.nav.clipboard.writeText) {
        M.nav.clipboard.writeText(text).catch(function () {});
        return true;
      }
      return false;
    }
    return false;
  });
  defMethod(DocumentProto, "queryCommandSupported",
    function (command) {
      return ["selectall", "copy", "cut"].indexOf(
        String(command).toLowerCase()) >= 0;
    });
  defMethod(DocumentProto, "queryCommandEnabled",
    function (command) {
      return this.queryCommandSupported(command);
    });
  defMethod(DocumentProto, "queryCommandState", function () {
    return false;
  });
  defMethod(DocumentProto, "queryCommandValue", function () {
    return "";
  });
  // Google's Wiz/One Google Bar swallows startup and
  // click errors into window._DumpException instead of
  // letting them surface as uncaught exceptions — from
  // the outside the popover just silently never opens.
  // Intercept the assignment and wrap their handler so
  // every dumped error also lands in the console drain
  // (stderr on the box), then call through unchanged.
  // The getter returns undefined until the page assigns,
  // so existence checks see the same shape as a browser
  // that has never heard of the name; reading it back
  // after assignment returns the wrapper, which behaves
  // identically apart from the log line.
  (function () {
    var dumpHandler = undefined;
    // Capture the host console.error now: page code that
    // replaces console/console.error later must not be able
    // to swallow the dump line.
    var hostConsoleError = console.error;
    try {
      Object.defineProperty(globalThis, "_DumpException", {
        enumerable: true, configurable: true,
        get: function () { return dumpHandler; },
        set: function (fn) {
          if (typeof fn !== "function") {
            dumpHandler = fn;
            return;
          }
          var original = fn;
          dumpHandler = function (error) {
            try {
              var msg = error && error.message
                ? String(error.message) : String(error);
              var stack = error && error.stack
                ? " " + String(error.stack) : "";
              hostConsoleError.call(console,
                "[pluto] _DumpException: " + msg + stack);
            } catch (e) {}
            return original.apply(this, arguments);
          };
        }
      });
    } catch (e) {}
  })();
  if (!("reportError" in globalThis)) {
    defineGlobal("reportError", function (error) {
      var event = new (globalThis.ErrorEvent || ErrorEventCtor)("error");
      event.message = error && error.message
        ? String(error.message) : String(error);
      event.error = error;
      dispatchCore(globalThis, event, "error", null);
    });
  }
  if (!("find" in globalThis)) {
    defineGlobal("find", function (text) {
      if (!text) return false;
      var body = globalThis.document.body;
      return !!(body && body.innerText &&
        body.innerText.indexOf(String(text)) >= 0);
    });
  }
  if (!("open" in globalThis)) {
    defineGlobal("open", function () { return null; });
  }
  if (!("close" in globalThis)) {
    defineGlobal("close", function () {});
  }
  if (!("name" in globalThis)) {
    defineGlobal("name", "");
  }
  // screen.orientation (api178.js).
  if (globalThis.screen && !("orientation" in globalThis.screen)) {
    var orientation = {
      onchange: null,
      lock: function () {
        return Promise.reject(domError("NotSupportedError",
          "Screen orientation lock is not supported"));
      },
      unlock: function () {}
    };
    Object.defineProperties(orientation, {
      type: { enumerable: true, configurable: true,
        get: function () {
          return globalThis.innerWidth >=
              globalThis.innerHeight
            ? "landscape-primary" : "portrait-primary";
        } },
      angle: { enumerable: true, configurable: true,
        get: function () { return 0; } }
    });
    standaloneTargets.add(orientation);
    defineHandlerProperty(orientation, "change", orientation);
    try {
      Object.defineProperty(globalThis.screen, "orientation", {
        value: orientation, configurable: true,
        enumerable: true
      });
    } catch (e) { /* frozen screen */ }
  }

  // Element api178 remainder not already installed:
  // reflection, visibility, pointer capture, fullscreen/
  // pointer-lock rejections, popover, attachInternals,
  // dialog/details. Guarded: earlier stages win.
  function reflectIfAbsent(proto, prop, attr, kind) {
    if (!proto || prop in proto) return;
    defAccessor(proto, prop,
      function () {
        var value = this.getAttribute(attr);
        if (kind === "bool") return value !== null;
        if (kind === "long") {
          return value === null ? -1
            : parseInt(value, 10) || 0;
        }
        return value === null ? "" : value;
      },
      function (value) {
        if (kind === "bool") {
          if (value) this.setAttribute(attr, "");
          else this.removeAttribute(attr);
        } else {
          this.setAttribute(attr, String(value));
        }
      });
  }
  [["title", "title"], ["dir", "dir"],
   ["hidden", "hidden", "bool"], ["inert", "inert", "bool"],
   ["popover", "popover"], ["role", "role"],
   ["tabIndex", "tabindex", "long"],
   ["accessKey", "accesskey"],
   ["draggable", "draggable", "bool"],
   ["spellcheck", "spellcheck", "bool"],
   ["autofocus", "autofocus", "bool"],
   ["translate", "translate", "bool"]]
    .forEach(function (spec) {
      reflectIfAbsent(ElementProto, spec[0], spec[1], spec[2]);
    });
  if (!("checkVisibility" in ElementProto)) {
    defMethod(ElementProto, "checkVisibility",
      function (options) {
        var opts = options || {};
        var el = this;
        while (el && el !== globalThis.document) {
          var cs = globalThis.getComputedStyle(el);
          if (cs.display === "none") return false;
          if (opts.checkVisibilityCSS !== false &&
              (cs.visibility === "hidden" ||
               cs.visibility === "collapse")) return false;
          if (opts.checkOpacity &&
              Number(cs.opacity) === 0) return false;
          el = el.parentElement;
        }
        return true;
      });
  }
  if (!("getClientRects" in ElementProto)) {
    defMethod(ElementProto, "getClientRects", function () {
      var rect = this.getBoundingClientRect();
      var list = rect.width || rect.height ? [rect] : [];
      list.item = function (i) {
        return i in list ? list[i] : null;
      };
      return list;
    });
  }
  if (!("requestFullscreen" in ElementProto)) {
    defMethod(ElementProto, "requestFullscreen", function () {
      return Promise.reject(domError("NotSupportedError",
        "Fullscreen is not supported"));
    });
  }
  if (!("requestPointerLock" in ElementProto)) {
    defMethod(ElementProto, "requestPointerLock", function () {
      return Promise.reject(domError("NotSupportedError",
        "Pointer lock is not supported"));
    });
  }
  var pointerCaptures = new WeakMap();
  if (!("setPointerCapture" in ElementProto)) {
    defMethod(ElementProto, "setPointerCapture",
      function (pointerId) {
        if (!pointerCaptures.has(this)) {
          pointerCaptures.set(this, new Set());
        }
        pointerCaptures.get(this).add(pointerId);
        firePlain(this, "gotpointercapture",
          { pointerId: pointerId });
      });
    defMethod(ElementProto, "releasePointerCapture",
      function (pointerId) {
        var set = pointerCaptures.get(this);
        if (!set || !set.has(pointerId)) {
          throw domError("NotFoundError",
            "Invalid pointerId");
        }
        set.delete(pointerId);
        firePlain(this, "lostpointercapture",
          { pointerId: pointerId });
      });
    defMethod(ElementProto, "hasPointerCapture",
      function (pointerId) {
        var set = pointerCaptures.get(this);
        return !!set && set.has(pointerId);
      });
  }
  var popoverState = new WeakMap();
  function setPopover(el, show) {
    var isOpen = !!popoverState.get(el);
    if (show === isOpen) {
      throw domError("InvalidStateError", show
        ? "Popover is already showing"
        : "Popover is not showing");
    }
    var before = new EventCtor("beforetoggle",
      { cancelable: true });
    before.oldState = isOpen ? "open" : "closed";
    before.newState = show ? "open" : "closed";
    if (!dispatchCore(el, before, "beforetoggle", null)) {
      return;
    }
    popoverState.set(el, show);
    if (show) {
      el.__plutoPopoverDisplay = el.style.display;
      if (!el.style.display || el.style.display === "none") {
        el.style.display = "block";
      }
    } else {
      el.style.display = el.__plutoPopoverDisplay || "";
    }
    var toggle = new EventCtor("toggle");
    toggle.oldState = before.oldState;
    toggle.newState = before.newState;
    queueMicrotask(function () {
      dispatchCore(el, toggle, "toggle", null);
    });
  }
  if (!("showPopover" in ElementProto)) {
    defMethod(ElementProto, "showPopover", function () {
      setPopover(this, true);
    });
    defMethod(ElementProto, "hidePopover", function () {
      setPopover(this, false);
    });
    defMethod(ElementProto, "togglePopover", function (force) {
      var show = force === undefined
        ? !popoverState.get(this) : !!force;
      if (show !== !!popoverState.get(this)) {
        setPopover(this, show);
      }
      return show;
    });
  }
  if (!("attachInternals" in ElementProto)) {
    defMethod(ElementProto, "attachInternals", function () {
      if (this.__plutoInternals) {
        throw domError("NotSupportedError",
          "attachInternals already called");
      }
      var el = this;
      var states = new Set();
      var internals = {
        labels: [],
        states: {
          add: function (s) { states.add(String(s)); },
          delete: function (s) {
            return states.delete(String(s));
          },
          has: function (s) { return states.has(String(s)); },
          clear: function () { states.clear(); }
        },
        _value: null, _validity: {}, _message: "",
        setFormValue: function (value, state) {
          this._value = value;
          this._state = state;
        },
        setValidity: function (flags, message, anchor) {
          this._validity = flags || {};
          this._message = message || "";
          this._anchor = anchor || null;
        },
        checkValidity: function () {
          return this.validity.valid;
        },
        reportValidity: function () {
          return this.validity.valid;
        }
      };
      Object.defineProperties(internals, {
        shadowRoot: { enumerable: true, configurable: true,
          get: function () { return el.shadowRoot; } },
        form: { enumerable: true, configurable: true,
          get: function () {
            var node = el.parentElement;
            while (node) {
              if (node.tagName === "FORM") return node;
              node = node.parentElement;
            }
            return null;
          } },
        validity: { enumerable: true, configurable: true,
          get: function () {
            var flags = this._validity;
            var valid = !Object.keys(flags).some(
              function (key) { return !!flags[key]; });
            var out = { valueMissing: false,
              typeMismatch: false, patternMismatch: false,
              tooLong: false, tooShort: false,
              rangeUnderflow: false, rangeOverflow: false,
              stepMismatch: false, badInput: false,
              customError: false, valid: valid };
            Object.keys(flags).forEach(function (key) {
              out[key] = flags[key];
            });
            out.valid = valid;
            return out;
          } },
        validationMessage: { enumerable: true,
          configurable: true,
          get: function () { return this._message; } },
        willValidate: { enumerable: true, configurable: true,
          get: function () { return true; } }
      });
      Object.defineProperty(internals.states, "size", {
        enumerable: true, configurable: true,
        get: function () { return states.size; }
      });
      this.__plutoInternals = internals;
      return internals;
    });
  }
  var DialogProto = tagProtos.HTMLDialogElement;
  if (DialogProto && !("showModal" in DialogProto)) {
    reflectIfAbsent(DialogProto, "open", "open", "bool");
    defAccessor(DialogProto, "returnValue",
      function () { return this.__plutoReturnValue || ""; },
      function (value) {
        this.__plutoReturnValue = String(value);
      });
    defMethod(DialogProto, "show", function () {
      if (this.hasAttribute("open")) {
        throw domError("InvalidStateError",
          "Dialog is already open");
      }
      this.setAttribute("open", "");
    });
    defMethod(DialogProto, "showModal", function () {
      if (this.hasAttribute("open")) {
        throw domError("InvalidStateError",
          "Dialog is already open");
      }
      this.setAttribute("open", "");
      this.__plutoModal = true;
      if (globalThis.getComputedStyle(this).display ===
          "none") {
        this.style.display = "block";
      }
    });
    defMethod(DialogProto, "close", function (returnValue) {
      if (!this.hasAttribute("open")) return;
      if (returnValue !== undefined) {
        this.returnValue = returnValue;
      }
      this.removeAttribute("open");
      this.__plutoModal = false;
      firePlain(this, "close");
    });
    defMethod(DialogProto, "requestClose",
      function (returnValue) {
        var cancel = new EventCtor("cancel",
          { cancelable: true });
        if (dispatchCore(this, cancel, "cancel", null)) {
          this.close(returnValue);
        }
      });
  }
  var DetailsProto = tagProtos.HTMLDetailsElement;
  if (DetailsProto && !("open" in DetailsProto)) {
    defAccessor(DetailsProto, "open",
      function () { return this.hasAttribute("open"); },
      function (value) {
        var was = this.hasAttribute("open");
        if (value) this.setAttribute("open", "");
        else this.removeAttribute("open");
        if (was !== !!value) {
          var el = this;
          queueMicrotask(function () {
            firePlain(el, "toggle");
          });
        }
      });
    reflectIfAbsent(DetailsProto, "name", "name");
  }

})();

// === PRELUDE PART 11 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoStageM;
  var defineGlobal = S.defineGlobal;
  var illegalGlobal = S.illegalGlobal;
  var firePlain = S.firePlain, wireHandlers = S.wireHandlers;
  var hostJson = S.hostJson, softHandle = S.softHandle;
  var attrOf = S.attrOf, setAttr = S.setAttr;
  var resolveUrlText = S.resolveUrlText;
  var hStr = S.hStr, hNum = S.hNum;
  var domString = S.domString, domError = S.domError;
  var utf8Encode = S.utf8Encode, utf8Decode = S.utf8Decode;
  var b64Encode = S.b64Encode, b64Decode = S.b64Decode;
  var EventCtor = S.EventCtor;
  var EventTargetProto = S.EventTargetProto;
  var DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto;
  var tagProtos = S.tagProtos;
  var defMethod = S.defMethod, defGetter = S.defGetter;
  var defAccessor = S.defAccessor;
  var dispatchCore = S.dispatchCore;
  var standaloneTargets = S.standaloneTargets;
  var defineHandlerProperty = S.defineHandlerProperty;
  var setTimeoutFn = S.setTimeoutFn, location = S.location;
  var handleOf = S.handleOf, M = S.M;
  var MessageEventCtor = S.MessageEventCtor;
  var ErrorEventCtor = S.ErrorEventCtor;
  var OP_IDB = S.ops.OP_IDB, OP_SUBTLE = S.ops.OP_SUBTLE;
  var OP_MEDIA = S.ops.OP_MEDIA, OP_WEBGL = S.ops.OP_WEBGL;
  var OP_SW = S.ops.OP_SW, OP_IMAGE = S.ops.OP_IMAGE;
  var OP_FONTS = S.ops.OP_FONTS;
  var OP_WORKER_EVAL = S.ops.OP_WORKER_EVAL;
  var OP_WORKER = S.ops.OP_WORKER;
  var OP_WORKER_RPC = S.ops.OP_WORKER_RPC;
  var OP_RESOLVE_URL = S.ops.OP_RESOLVE_URL;
  var OP_MISC = S.ops.OP_MISC;


  // Structured-clone tagged encoding for the SW
  // workerPostMessage / message-event crossing (the
  // CloneValue shapes in bindings/worker.rs). Plain data,
  // Date/RegExp/Map/Set/Error, buffers/views; functions
  // and symbols are DataCloneError, like structuredClone.
  function encodeClone(value, seen) {
    if (value === undefined) return { t: "undefined" };
    if (value === null) return { t: "null" };
    var kind = typeof value;
    if (kind === "boolean") return { t: "bool", v: value };
    if (kind === "number") {
      // JSON.stringify would null NaN/Infinity and lose -0;
      // tag them as strings (tok_host clone codec mirrors).
      if (value !== value) return { t: "number", v: "NaN" };
      if (value === Infinity) {
        return { t: "number", v: "Infinity" };
      }
      if (value === -Infinity) {
        return { t: "number", v: "-Infinity" };
      }
      if (value === 0 && 1 / value < 0) {
        return { t: "number", v: "-0" };
      }
      return { t: "number", v: value };
    }
    if (kind === "string") return { t: "string", v: value };
    if (kind === "bigint") return { t: "bigint", v: String(value) };
    if (kind !== "object") {
      throw domError("DataCloneError",
        "could not clone " + kind);
    }
    var bytes = M.bytesOfBufferSource(value);
    if (bytes) {
      // bufferBytesOf, not instanceof: a typed-array view
      // also satisfies instanceof ArrayBuffer here.
      if (M.bufferBytesOf(value)) {
        return { t: "buffer", v: b64Encode(bytes) };
      }
      var name = value.constructor && value.constructor.name;
      if (name === "DataView") {
        return { t: "dataview", v: b64Encode(bytes) };
      }
      return { t: "view", v: [name || "Uint8Array",
        b64Encode(bytes)] };
    }
    if (value instanceof Date) {
      var ms = value.getTime();
      return { t: "date", v: ms !== ms ? "NaN" : ms };
    }
    if (value instanceof RegExp) {
      return { t: "regexp", v: [value.source, value.flags] };
    }
    if (value instanceof Error) {
      return { t: "error", v: [value.name, value.message] };
    }
    seen = seen || [];
    if (seen.indexOf(value) >= 0) {
      throw domError("DataCloneError",
        "cyclic values cannot cross to a worker");
    }
    seen.push(value);
    var out;
    if (Array.isArray(value)) {
      out = { t: "array", v: value.map(function (item) {
        return encodeClone(item, seen);
      }) };
    } else if (value instanceof Map) {
      var entries = [];
      value.forEach(function (v, k) {
        entries.push([encodeClone(k, seen),
          encodeClone(v, seen)]);
      });
      out = { t: "map", v: entries };
    } else if (value instanceof Set) {
      var items = [];
      value.forEach(function (v) {
        items.push(encodeClone(v, seen));
      });
      out = { t: "set", v: items };
    } else {
      out = { t: "object", v: Object.keys(value).map(
        function (k) {
          return [k, encodeClone(value[k], seen)];
        }) };
    }
    seen.pop();
    return out;
  }
  function reviveClone(tagged) {
    if (!tagged) return null;
    var v = tagged.v;
    switch (tagged.t) {
      case "undefined": return undefined;
      case "null": return null;
      case "bool": case "string": return v;
      case "number":
        if (v === "NaN") return NaN;
        if (v === "Infinity") return Infinity;
        if (v === "-Infinity") return -Infinity;
        if (v === "-0") return -0;
        return v;
      case "bigint": return BigInt(v);
      case "date": return new Date(v === "NaN" ? NaN : v);
      case "regexp": return new RegExp(v[0], v[1]);
      case "array": return v.map(reviveClone);
      case "object": {
        var obj = {};
        v.forEach(function (pair) {
          obj[pair[0]] = reviveClone(pair[1]);
        });
        return obj;
      }
      case "map": {
        var map = new Map();
        v.forEach(function (pair) {
          map.set(reviveClone(pair[0]), reviveClone(pair[1]));
        });
        return map;
      }
      case "set": {
        var set = new Set();
        v.forEach(function (item) { set.add(reviveClone(item)); });
        return set;
      }
      case "buffer":
        return M.makeArrayBuffer(b64Decode(v));
      case "view": {
        var Ctor = globalThis[v[0]] || Uint8Array;
        return new Ctor(M.makeArrayBuffer(b64Decode(v[1])));
      }
      case "dataview":
        return new DataView(M.makeArrayBuffer(b64Decode(v)));
      case "error": {
        var err = new Error(v[1]);
        err.name = v[0];
        return err;
      }
      default: return null;
    }
  }

  // --- crypto.subtle (subtle.rs SUBTLE_SHIM shapes over
  // op 1085; AES-CTR/KW + asymmetric reject in Rust,
  // wrap/unwrap reject here, exactly like QuickJS) ---
  var keyIds = new WeakMap();
  var CryptoKeyProto = {};
  Object.defineProperty(CryptoKeyProto, Symbol.toStringTag,
    { value: "CryptoKey", configurable: true });
  var CryptoKeyCtor = illegalGlobal("CryptoKey", CryptoKeyProto);
  defineGlobal("CryptoKey", CryptoKeyCtor);
  function makeCryptoKey(meta) {
    var key = Object.create(CryptoKeyProto);
    Object.defineProperties(key, {
      type: { value: meta.type, enumerable: true },
      extractable: { value: meta.extractable, enumerable: true },
      algorithm: { value: Object.freeze(meta.algorithm),
        enumerable: true },
      usages: { value: Object.freeze(meta.usages.slice()),
        enumerable: true }
    });
    keyIds.set(key, meta.id);
    return key;
  }
  function subtleCall(req, data, data2) {
    var text = hStr(OP_SUBTLE, 0, JSON.stringify(req),
      JSON.stringify({
        dataB64: b64Encode(data || []),
        data2B64: b64Encode(data2 || [])
      }));
    var out = text ? JSON.parse(text) : null;
    if (!out) {
      throw domError("OperationError", "subtle host unavailable");
    }
    if (!out.ok) throw domError(out.name, out.message);
    return out;
  }
  function subtleBytes(out) {
    return M.makeArrayBuffer(b64Decode(out.bytesB64 || ""));
  }
  function toBytes(value, what) {
    var bytes = M.bytesOfBufferSource(value);
    if (!bytes) {
      throw new TypeError(what + " must be a BufferSource");
    }
    return bytes;
  }
  var KNOWN_ALGS = ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
    "HMAC", "HKDF", "PBKDF2", "RSA-OAEP", "RSA-PSS",
    "RSASSA-PKCS1-V1_5", "ECDSA", "ECDH", "ED25519",
    "X25519", "SHA-1", "SHA-256", "SHA-384", "SHA-512"];
  function algName(alg) {
    var raw = typeof alg === "string" ? alg : alg && alg.name;
    if (typeof raw !== "string") {
      throw new TypeError(
        "algorithm must be a string or object with a name");
    }
    var upper = raw.toUpperCase();
    if (KNOWN_ALGS.indexOf(upper) < 0) {
      throw domError("NotSupportedError",
        "Unrecognized algorithm name: " + raw);
    }
    return upper === "ED25519" ? "Ed25519"
      : upper === "X25519" ? "X25519" : upper;
  }
  function hashName(hash) {
    if (hash === undefined || hash === null) {
      throw domError("NotSupportedError", "hash is required");
    }
    return algName(hash);
  }
  function keyIdOf(key) {
    var id = key && typeof key === "object"
      ? keyIds.get(key) : undefined;
    if (id === undefined) {
      throw new TypeError("argument is not a CryptoKey");
    }
    return id;
  }
  function checkUsages(usages) {
    if (!Array.isArray(usages)) {
      throw new TypeError("usages must be an array");
    }
    return usages.map(function (u) { return String(u); });
  }
  function cryptOp(op, algorithm, key, data) {
    var name = algName(algorithm);
    if (!algorithm || typeof algorithm !== "object" ||
        algorithm.iv === undefined) {
      throw domError("OperationError", name + " requires an iv");
    }
    var req = { op: op, alg: name, keyId: keyIdOf(key) };
    if (name === "AES-GCM") {
      if (algorithm.additionalData !== undefined) {
        req.aad = toBytes(algorithm.additionalData,
          "additionalData");
      }
      if (algorithm.tagLength !== undefined) {
        req.tagLength = algorithm.tagLength;
      }
    }
    return subtleBytes(subtleCall(req, toBytes(data, "data"),
      toBytes(algorithm.iv, "iv")));
  }
  function deriveReq(algorithm, baseKey, requiredUsage) {
    var name = algName(algorithm);
    if (!algorithm || typeof algorithm !== "object") {
      throw domError("OperationError",
        name + " requires parameters");
    }
    var req = { alg: name, keyId: keyIdOf(baseKey),
      requiredUsage: requiredUsage,
      hash: hashName(algorithm.hash) };
    if (algorithm.salt === undefined) {
      throw domError("OperationError", name + " requires a salt");
    }
    req.salt = toBytes(algorithm.salt, "salt");
    if (name === "HKDF") {
      if (algorithm.info === undefined) {
        throw domError("OperationError", "HKDF requires info");
      }
      req.info = toBytes(algorithm.info, "info");
    }
    if (name === "PBKDF2") req.iterations = algorithm.iterations;
    return req;
  }
  // async shapes: validation throws reject, never throw
  // synchronously (the shim's async methods).
  function asyncFn(fn) {
    return function () {
      var args = arguments, self = this;
      return Promise.resolve().then(function () {
        return fn.apply(self, args);
      });
    };
  }
  var subtle = {
    digest: asyncFn(function (algorithm, data) {
      var hash = algName(algorithm);
      if (hash.indexOf("SHA-") !== 0) {
        throw domError("NotSupportedError",
          "digest algorithm must be a SHA variant");
      }
      return subtleBytes(subtleCall(
        { op: "digest", hash: hash }, toBytes(data, "data")));
    }),
    generateKey: asyncFn(function (algorithm, extractable,
        usages) {
      var name = algName(algorithm);
      var req = { op: "generateKey", alg: name,
        extractable: !!extractable,
        usages: checkUsages(usages) };
      if (algorithm && typeof algorithm === "object") {
        if (algorithm.length !== undefined) {
          req.length = algorithm.length;
        }
        if (name === "HMAC") req.hash = hashName(algorithm.hash);
      }
      return makeCryptoKey(
        JSON.parse(subtleCall(req).json));
    }),
    importKey: asyncFn(function (format, keyData, algorithm,
        extractable, usages) {
      var name = algName(algorithm);
      var req = { op: "importKey", format: String(format),
        alg: name, extractable: !!extractable,
        usages: checkUsages(usages) };
      if (algorithm && typeof algorithm === "object") {
        if (algorithm.length !== undefined) {
          req.length = algorithm.length;
        }
        if (name === "HMAC") req.hash = hashName(algorithm.hash);
      }
      var data = null;
      if (req.format === "jwk") {
        if (!keyData || typeof keyData !== "object") {
          throw new TypeError("jwk keyData must be an object");
        }
        req.jwk = keyData;
      } else {
        data = toBytes(keyData, "keyData");
      }
      return makeCryptoKey(
        JSON.parse(subtleCall(req, data).json));
    }),
    exportKey: asyncFn(function (format, key) {
      var out = subtleCall({ op: "exportKey",
        format: String(format), keyId: keyIdOf(key) });
      return out.json !== undefined ? JSON.parse(out.json)
        : subtleBytes(out);
    }),
    encrypt: asyncFn(function (algorithm, key, data) {
      return cryptOp("encrypt", algorithm, key, data);
    }),
    decrypt: asyncFn(function (algorithm, key, data) {
      return cryptOp("decrypt", algorithm, key, data);
    }),
    sign: asyncFn(function (algorithm, key, data) {
      return subtleBytes(subtleCall(
        { op: "sign", alg: algName(algorithm),
          keyId: keyIdOf(key) }, toBytes(data, "data")));
    }),
    verify: asyncFn(function (algorithm, key, signature,
        data) {
      var out = subtleCall(
        { op: "verify", alg: algName(algorithm),
          keyId: keyIdOf(key) },
        toBytes(data, "data"), toBytes(signature, "signature"));
      return out.bool;
    }),
    deriveBits: asyncFn(function (algorithm, baseKey,
        length) {
      var req = deriveReq(algorithm, baseKey, "deriveBits");
      if (length === null || length === undefined) {
        throw domError("OperationError",
          "deriveBits requires a length");
      }
      req.op = "deriveBits";
      req.length = length;
      return subtleBytes(subtleCall(req));
    }),
    deriveKey: asyncFn(function (algorithm, baseKey,
        derivedKeyAlgorithm, extractable, usages) {
      var req = deriveReq(algorithm, baseKey, "deriveKey");
      var target = algName(derivedKeyAlgorithm);
      req.op = "deriveKey";
      req.targetAlg = target;
      req.extractable = !!extractable;
      req.usages = checkUsages(usages);
      if (derivedKeyAlgorithm &&
          typeof derivedKeyAlgorithm === "object") {
        if (derivedKeyAlgorithm.length !== undefined) {
          req.targetLength = derivedKeyAlgorithm.length;
        }
        if (target === "HMAC") {
          req.targetHash = hashName(derivedKeyAlgorithm.hash);
        }
      }
      return makeCryptoKey(
        JSON.parse(subtleCall(req).json));
    }),
    wrapKey: asyncFn(function () {
      throw domError("NotSupportedError",
        "wrapKey is not built in Pluto");
    }),
    unwrapKey: asyncFn(function () {
      throw domError("NotSupportedError",
        "unwrapKey is not built in Pluto");
    })
  };
  var SubtleProto = {};
  Object.defineProperty(SubtleProto, Symbol.toStringTag,
    { value: "SubtleCrypto", configurable: true });
  Object.keys(subtle).forEach(function (name) {
    defMethod(SubtleProto, name, subtle[name]);
    delete subtle[name];
  });
  Object.setPrototypeOf(subtle, SubtleProto);
  defineGlobal("SubtleCrypto",
    illegalGlobal("SubtleCrypto", SubtleProto));
  if (M.cryptoObj && !M.cryptoObj.__subtle) {
    Object.defineProperty(M.cryptoObj, "__subtle",
      { value: subtle, enumerable: true, configurable: true });
  }
  // Round R14: host bridge for crypto_family.js (prelude
  // part 26), which captures and deletes this global.
  // call() is the subtle dispatch (op 1085) with errors
  // returned, not thrown; random() is op 1081 (the
  // getRandomValues entropy source).
  Object.defineProperty(globalThis, "__plutoCryptoHost", {
    value: {
      call: function (req, data, data2) {
        try {
          var out = subtleCall(req, data, data2);
          return {
            ok: true,
            bytes: out.bytesB64 !== undefined
              ? b64Decode(out.bytesB64 || "") : null,
            json: out.json, bool: out.bool
          };
        } catch (e) {
          return { ok: false, name: e && e.name,
            message: e && e.message };
        }
      },
      random: function (count) {
        var text = hStr(1081, 0, String(count));
        if (!text && count > 0) {
          throw new TypeError(
            "crypto: OS RNG unavailable: /dev/urandom");
        }
        return b64Decode(text || "");
      }
    },
    writable: true, configurable: true
  });

  // --- document.fonts (fonts.rs FONTS_SHIM shapes over
  // op 1090 DomHost::fonts_state) ---
  function fontsHostState() {
    var text = hStr(OP_FONTS, 0, "state");
    try {
      return text ? JSON.parse(text)
        : { settled: true, faces: [] };
    } catch (e) {
      return { settled: true, faces: [] };
    }
  }
  function familiesOf(font) {
    var text = String(font);
    var out = [];
    var quoted = /"([^"]+)"|'([^']+)'/g;
    var m;
    while ((m = quoted.exec(text)) !== null) {
      out.push(m[1] || m[2]);
    }
    if (out.length) return out;
    var sizeAt = text.search(
      /\d+(?:\.\d+)?(?:px|pt|em|rem|%|vh|vw|cm|mm|in|pc|ex|ch)\b/);
    var tail = sizeAt >= 0
      ? text.slice(sizeAt).replace(/^\S+\s*/, "") : text;
    tail.split(",").forEach(function (part) {
      var name = part.trim().replace(/^["']|["']$/g, "");
      if (name) out.push(name);
    });
    return out;
  }
  function normFamily(s) {
    return String(s).trim().replace(/^["']|["']$/g, "")
      .toLowerCase();
  }
  var FontFaceProto = {};
  Object.defineProperty(FontFaceProto, Symbol.toStringTag,
    { value: "FontFace", configurable: true });
  var FontFaceCtor = function FontFace(family, source,
      descriptors) {
    if (!(this instanceof FontFaceCtor)) {
      throw new TypeError("FontFace constructor requires new");
    }
    var face = Object.create(FontFaceProto);
    var d = descriptors || {};
    face.family = String(family);
    face.source = source;
    face.style = d.style || "normal";
    face.weight = d.weight || "normal";
    face.stretch = d.stretch || "normal";
    face.unicodeRange = d.unicodeRange || "U+0-10FFFF";
    face.variant = d.variant || "normal";
    face.featureSettings = d.featureSettings || "normal";
    face.display = d.display || "auto";
    face.status = "unloaded";
    face._loaded = null;
    face._loading = null;
    return face;
  };
  FontFaceCtor.prototype = FontFaceProto;
  Object.defineProperty(FontFaceProto, "constructor",
    { value: FontFaceCtor, writable: true, configurable: true });
  defGetter(FontFaceProto, "loaded", function () {
    if (!this._loaded) {
      if (this.status === "loaded") {
        this._loaded = Promise.resolve(this);
      } else if (this.status === "error") {
        this._loaded = Promise.reject(
          new Error("font load failed"));
      } else {
        this._loaded = this.load();
      }
    }
    return this._loaded;
  });
  defMethod(FontFaceProto, "load", function () {
    var face = this;
    if (face.status === "loaded") return Promise.resolve(face);
    if (face._loading) return face._loading;
    face.status = "loading";
    var work = Promise.resolve();
    if (typeof face.source === "string") {
      var m = /url\(\s*"?([^")]+)"?\s*\)/.exec(face.source);
      if (m && typeof globalThis.fetch === "function") {
        work = globalThis.fetch(m[1]).then(function (r) {
          if (!r.ok) throw new Error("font fetch " + r.status);
          return r.arrayBuffer();
        });
      }
    }
    face._loading = work.then(function () {
      face.status = "loaded";
      return face;
    }, function (e) {
      face.status = "error";
      face._loaded = Promise.reject(e);
      throw e;
    });
    return face._loading;
  });
  defineGlobal("FontFace", FontFaceCtor);

  var FontFaceSetProto = Object.create(EventTargetProto);
  Object.defineProperty(FontFaceSetProto, Symbol.toStringTag,
    { value: "FontFaceSet", configurable: true });
  var fontSetState = {
    added: new Set(), removed: new Set(),
    hostFaces: new Map(), ready: null, readyResolve: null,
    polling: false, wasSettled: true
  };
  function syncHostFaces() {
    var faces = fontsHostState().faces || [];
    var seen = new Set();
    faces.forEach(function (pair) {
      var key = normFamily(pair[0]);
      seen.add(key);
      var face = fontSetState.hostFaces.get(key);
      if (!face) {
        face = new FontFaceCtor(pair[0], "");
        fontSetState.hostFaces.set(key, face);
      }
      face.status = pair[1];
    });
    Array.from(fontSetState.hostFaces.keys())
      .forEach(function (key) {
        if (!seen.has(key)) fontSetState.hostFaces.delete(key);
      });
  }
  function fontFaces() {
    syncHostFaces();
    var out = [];
    fontSetState.hostFaces.forEach(function (face, key) {
      if (!fontSetState.removed.has(key)) out.push(face);
    });
    fontSetState.added.forEach(function (face) {
      out.push(face);
    });
    return out;
  }
  var fontFaceSet = Object.create(FontFaceSetProto);
  standaloneTargets.add(fontFaceSet);
  fontFaceSet.onloading = null;
  fontFaceSet.onloadingdone = null;
  fontFaceSet.onloadingerror = null;
  function fontsPoll() {
    if (fontSetState.polling) return;
    fontSetState.polling = true;
    var step = function () {
      if (!fontsHostState().settled) {
        fontSetState.wasSettled = false;
        setTimeoutFn(step, 5);
        return;
      }
      fontSetState.polling = false;
      if (!fontSetState.wasSettled) {
        fontSetState.wasSettled = true;
        syncHostFaces();
        var event = new EventCtor("loadingdone");
        dispatchCore(fontFaceSet, event, "loadingdone", null);
        if (typeof fontFaceSet.onloadingdone === "function") {
          fontFaceSet.onloadingdone(event);
        }
      }
      if (fontSetState.readyResolve) {
        var resolve = fontSetState.readyResolve;
        fontSetState.readyResolve = null;
        resolve(fontFaceSet);
      }
    };
    setTimeoutFn(step, 5);
  }
  defGetter(FontFaceSetProto, "status", function () {
    var state = fontsHostState();
    var loading = !state.settled || (state.faces || [])
      .some(function (pair) { return pair[1] === "loading"; });
    if (loading) return "loading";
    var addedLoading = false;
    fontSetState.added.forEach(function (face) {
      if (face.status === "loading") addedLoading = true;
    });
    return addedLoading ? "loading" : "loaded";
  });
  defGetter(FontFaceSetProto, "ready", function () {
    if (fontsHostState().settled) {
      return Promise.resolve(fontFaceSet);
    }
    if (!fontSetState.ready) {
      fontSetState.ready = new Promise(function (resolve) {
        fontSetState.readyResolve = resolve;
      });
      fontSetState.ready.then(function () {
        fontSetState.ready = null;
      });
    }
    fontsPoll();
    return fontSetState.ready;
  });
  defMethod(FontFaceSetProto, "check", function (font) {
    var byFamily = new Map();
    (fontsHostState().faces || []).forEach(function (pair) {
      byFamily.set(normFamily(pair[0]), pair[1]);
    });
    var ok = true;
    familiesOf(font).forEach(function (family) {
      if (byFamily.get(normFamily(family)) === "loading") {
        ok = false;
      }
      fontSetState.added.forEach(function (face) {
        if (normFamily(face.family) === normFamily(family) &&
            face.status !== "loaded") ok = false;
      });
    });
    return ok;
  });
  defMethod(FontFaceSetProto, "load", function (font) {
    var families = familiesOf(font).map(normFamily);
    return fontFaceSet.ready.then(function () {
      return fontFaces().filter(function (face) {
        return families.indexOf(normFamily(face.family)) >= 0;
      });
    });
  });
  defMethod(FontFaceSetProto, "add", function (face) {
    fontSetState.added.add(face);
    return fontFaceSet;
  });
  defMethod(FontFaceSetProto, "delete", function (face) {
    if (fontSetState.added.delete(face)) return true;
    var found = false;
    fontSetState.hostFaces.forEach(function (hostFace, key) {
      if (hostFace === face) {
        fontSetState.removed.add(key);
        found = true;
      }
    });
    return found;
  });
  defMethod(FontFaceSetProto, "clear", function () {
    fontSetState.added.clear();
    syncHostFaces();
    fontSetState.hostFaces.forEach(function (face, key) {
      fontSetState.removed.add(key);
    });
  });
  defMethod(FontFaceSetProto, "has", function (face) {
    return fontFaces().indexOf(face) >= 0;
  });
  defGetter(FontFaceSetProto, "size", function () {
    return fontFaces().length;
  });
  defMethod(FontFaceSetProto, "forEach",
    function (callback, thisArg) {
      fontFaces().forEach(function (face) {
        callback.call(thisArg, face, face, fontFaceSet);
      });
    });
  defMethod(FontFaceSetProto, "entries", function () {
    return fontFaces().map(function (f) { return [f, f]; });
  });
  defMethod(FontFaceSetProto, "keys", function () {
    return fontFaces();
  });
  defMethod(FontFaceSetProto, "values", function () {
    return fontFaces();
  });
  Object.defineProperty(FontFaceSetProto, Symbol.iterator, {
    writable: true, configurable: true,
    value: function () {
      var faces = fontFaces(), i = 0;
      return { next: function () {
        return i < faces.length
          ? { value: faces[i++], done: false }
          : { value: undefined, done: true };
      } };
    }
  });
  var FontFaceSetCtor = illegalGlobal("FontFaceSet",
    FontFaceSetProto);
  defineGlobal("FontFaceSet", FontFaceSetCtor);
  defGetter(DocumentProto, "fonts", function () {
    return fontFaceSet;
  });

  // --- Worker (worker.rs page shapes). The script runs
  // in a child process realm (op 1094 worker control in
  // tok_host / tok_worker.rs): tok-js is one realm per
  // process, so a dedicated worker is a re-exec'd
  // `--tok-worker` child (direct spawn headless, shell
  // helper in production where the renderer is
  // seccomp-sandboxed). Spawn failure / parse gap falls
  // back to the shadowed-globals closure deopt below --
  // logged host-side, never a dead page. Validation,
  // same-origin, blob/data, error events and message
  // origin mirror worker_new/worker_main. --
  var WorkerProto = Object.create(EventTargetProto);
  Object.defineProperty(WorkerProto, Symbol.toStringTag,
    { value: "Worker", configurable: true });
  var workerStates = new WeakMap();
  var workersById = new Map(); // host id -> Worker object
  var workerSeq = 0;
  // Transfer validation + detach, shared with the SW
  // worker postMessage and the child overlay (exposed
  // below): only ArrayBuffers transfer (worker.rs
  // detach_transfers); the clone is taken first, so a
  // failed validation leaves every buffer intact.
  function detachTransfers(transfer) {
    if (transfer === undefined || transfer === null) return;
    if (!Array.isArray(transfer)) {
      throw domError("DataCloneError",
        "transfer must be an array of transferable objects");
    }
    transfer.forEach(function (item) {
      if (!M.bufferBytesOf(item)) {
        throw domError("DataCloneError",
          "only ArrayBuffer transferables are supported");
      }
    });
    transfer.forEach(function (item) {
      M.detachArrayBuffer(item);
    });
  }
  // Host entry points for the worker child overlay
  // (tok/worker_prelude.js runs in the child realm after
  // this prelude): the tagged-clone codec + transfer
  // detach. Non-enumerable, writable/configurable like
  // the other __pluto* entries.
  Object.defineProperties(globalThis, {
    __plutoEncodeClone: { writable: true,
      configurable: true, value: encodeClone },
    __plutoReviveClone: { writable: true,
      configurable: true, value: reviveClone },
    __plutoDetachTransfers: { writable: true,
      configurable: true, value: detachTransfers },
    // Op 1095 bridge for the child overlay: kind +
    // payload JSON -> answer JSON string (sync RPC to
    // the parent process; see tok_worker.rs).
    __plutoWorkerRpc: { writable: true,
      configurable: true,
      value: function (kind, payloadJson) {
        return hStr(OP_WORKER_RPC, 0, kind, payloadJson);
      } }
  });
  function workerError(worker, message, filename) {
    var state = workerStates.get(worker);
    if (!state || state.terminated) return;
    var event = new (globalThis.ErrorEvent || ErrorEventCtor)("error");
    event.message = message;
    event.filename = filename || state.url;
    dispatchCore(worker, event, "error", null);
  }
  function workerDeliver(worker, data) {
    var state = workerStates.get(worker);
    if (!state || state.terminated) return;
    var event = new (globalThis.MessageEvent || MessageEventCtor)("message");
    event.data = data;
    event.origin = state.origin;
    event.source = worker;
    dispatchCore(worker, event, "message", null);
  }
  defMethod(WorkerProto, "postMessage",
    function (data, transfer) {
      var state = workerStates.get(this);
      if (!state) {
        throw new TypeError(
          "postMessage called on a non-Worker");
      }
      // Clone first (DataCloneError on functions/cycles),
      // then detach transfers, then hand the tagged clone
      // to the host (op 1094): the host queues it until
      // the child is ready, the child queues it until a
      // handler exists. In the closure fallback the same
      // queue flushes through postMessage itself.
      var encoded = encodeClone(data);
      detachTransfers(transfer);
      if (state.terminated) return;
      if (state.fallback) {
        if (!state.ready) {
          state.queue.push(reviveClone(encoded));
          return;
        }
        var worker = this;
        var cloned = reviveClone(encoded);
        setTimeoutFn(function () {
          if (state.terminated) return;
          var handler = fallbackHandler(state);
          if (!handler && state.listeners.length === 0) {
            // Queue until a handler exists (it may be
            // installed later, e.g. in a timer).
            state.queue.push(cloned);
            pollFallbackQueue(worker, state);
            return;
          }
          if (handler) {
            var event = new (globalThis.MessageEvent || MessageEventCtor)("message");
            event.data = cloned;
            event.origin = state.origin;
            try {
              handler.call(state.self, event);
            } catch (e) {
              workerError(worker,
                "Error: " + (e && e.message || e));
            }
          }
          state.listeners.forEach(function (fn) {
            var event = new (globalThis.MessageEvent || MessageEventCtor)("message");
            event.data = cloned;
            event.origin = state.origin;
            try {
              fn.call(state.self, event);
            } catch (e) {
              workerError(worker,
                "Error: " + (e && e.message || e));
            }
          });
        }, 0);
        return;
      }
      hostJson(OP_WORKER, 0, "post",
        { id: state.id, data: encoded });
    });
  defMethod(WorkerProto, "terminate", function () {
    var state = workerStates.get(this);
    if (!state) {
      throw new TypeError("terminate called on a non-Worker");
    }
    if (state.terminated) return;
    state.terminated = true;
    state.queue.length = 0;
    workersById.delete(state.id);
    // Kill + reap the child (helper terminate in
    // production): a busy-loop worker dies here, the tab
    // never joins it (worker.rs terminate shape).
    hostJson(OP_WORKER, 0, "terminate", { id: state.id });
  });
  function parseDataUrl(url) {
    var rest = url.slice(5);
    var comma = rest.indexOf(",");
    if (comma < 0) return null;
    var meta = rest.slice(0, comma);
    var data = rest.slice(comma + 1);
    if (/;base64$/i.test(meta)) {
      try {
        return utf8Decode(b64Decode(data.trim()));
      } catch (e) {
        return null;
      }
    }
    try {
      return decodeURIComponent(data);
    } catch (e) {
      return data;
    }
  }
  // Closure deopt fallback (spawn failure / parse gap):
  // shadowed-globals scope in the page realm, the stage-M
  // behaviour. self/postMessage/onmessage/
  // addEventListener/importScripts/location/navigator/
  // close are the worker's; everything else is the page
  // realm's -- no isolation, importScripts unavailable,
  // module workers run as classic (imports fail). The
  // host logs the fallback reason.
  function runWorkerScript(worker, state, source) {
    state.fallback = true;
    var self = {
      postMessage: function (data, transfer) {
        var encoded = encodeClone(data);
        detachTransfers(transfer);
        setTimeoutFn(function () {
          workerDeliver(worker, reviveClone(encoded));
        }, 0);
      },
      addEventListener: function (type, fn) {
        if (type === "message" &&
            typeof fn === "function") {
          state.listeners.push(fn);
        }
      },
      removeEventListener: function (type, fn) {
        var i = state.listeners.indexOf(fn);
        if (i >= 0) state.listeners.splice(i, 1);
      },
      importScripts: function () {
        throw new Error(
          "importScripts is not available in the tok-js " +
          "worker deopt");
      },
      close: function () { state.terminated = true; },
      location: { href: state.url, origin: state.origin },
      navigator: globalThis.navigator,
      name: state.name
    };
    Object.defineProperty(self, "onmessage", {
      configurable: true, enumerable: true,
      get: function () { return state.onmessage; },
      set: function (fn) { state.onmessage = fn; }
    });
    state.self = self;
    // tok-js has no eval/Function: the host queues the
    // script (op 1091) and TokJsRealm evals it next turn
    // wrapped in this scope; __plutoWorkerCapture then
    // marks ready and flushes queued messages. Messages
    // posted before the fallback engaged were queued
    // host-side; the host replays them as worker events
    // and __plutoWorkerEvent queues them here until
    // capture.
    var id = ++workerEvalSeq;
    workerScopes.set(id, { worker: worker, state: state,
      self: self });
    var answer = hostJson(OP_WORKER_EVAL, 0, "queue",
      { id: id, source: source });
    if (!answer || !answer.queued) {
      workerScopes.delete(id);
      workerError(worker,
        "Error: worker script could not be queued");
    }
  }
  var workerScopes = new Map();
  var workerEvalSeq = 0;
  function fallbackHandler(state) {
    if (typeof state.onmessage === "function") {
      return state.onmessage;
    }
    if (typeof state.onmessageGetter === "function") {
      var handler = state.onmessageGetter();
      if (typeof handler === "function") return handler;
    }
    return null;
  }
  function pollFallbackQueue(worker, state) {
    if (state.polling || state.terminated) return;
    state.polling = true;
    var tries = 0;
    var tick = function () {
      if (state.terminated || state.queue.length === 0) {
        state.polling = false;
        return;
      }
      if (fallbackHandler(state) ||
          state.listeners.length > 0) {
        state.polling = false;
        var queued = state.queue.splice(0);
        queued.forEach(function (data) {
          worker.postMessage(data);
        });
        return;
      }
      if (++tries > 1000) {
        // ~10s with no handler: keep the queue parked
        // (a later post re-polls); do not spin the loop.
        state.polling = false;
        return;
      }
      setTimeoutFn(tick, 10);
    };
    setTimeoutFn(tick, 10);
  }
  Object.defineProperty(globalThis, "__plutoWorkerScope", {
    writable: true, configurable: true,
    value: function (id) {
      var scope = workerScopes.get(id);
      return scope && !scope.state.terminated ? scope : null;
    }
  });
  Object.defineProperty(globalThis, "__plutoWorkerCapture", {
    writable: true, configurable: true,
    value: function (id, onmessage, onerror) {
      var scope = workerScopes.get(id);
      if (!scope) return;
      // The eval wrapper passes zero-arg getters so a
      // handler installed later (timer) is visible.
      if (typeof onmessage === "function") {
        if (onmessage.length === 0) {
          scope.state.onmessageGetter = onmessage;
        } else {
          scope.state.onmessage = onmessage;
        }
      }
      if (typeof onerror === "function" &&
          onerror.length > 0) {
        scope.state.onerror = onerror;
      }
      scope.state.ready = true;
      if (scope.state.queue.length > 0) {
        if (fallbackHandler(scope.state) ||
            scope.state.listeners.length > 0) {
          var queued = scope.state.queue.splice(0);
          queued.forEach(function (data) {
            scope.worker.postMessage(data);
          });
        } else {
          pollFallbackQueue(scope.worker, scope.state);
        }
      }
    }
  });
  Object.defineProperty(globalThis, "__plutoWorkerError", {
    writable: true, configurable: true,
    value: function (id, message) {
      var scope = workerScopes.get(id);
      if (scope) workerError(scope.worker, message);
    }
  });
  // One child-worker event from the realm pump
  // (Networking priority, one per turn): message (tagged
  // clone), error, fallback (run the closure deopt with
  // this source; queued host messages replay after), or
  // closed (child exited on its own: drop the registry
  // entry, no event -- QuickJS close() shape).
  Object.defineProperty(globalThis, "__plutoWorkerEvent", {
    writable: true, configurable: true,
    value: function (event) {
      try {
        var worker = workersById.get(event.id);
        if (!worker) return "";
        var state = workerStates.get(worker);
        if (!state || state.terminated) return "";
        if (event.kind === "message") {
          workerDeliver(worker, reviveClone(event.data));
        } else if (event.kind === "error") {
          workerError(worker, event.message,
            event.filename);
        } else if (event.kind === "fallback") {
          runWorkerScript(worker, state, event.source);
        } else if (event.kind === "fallbackPost") {
          // Page->worker post that raced the fallback:
          // queue into the closure scope until capture.
          if (state.ready) worker.postMessage(
            reviveClone(event.data));
          else state.queue.push(reviveClone(event.data));
        } else if (event.kind === "closed") {
          state.terminated = true;
          workersById.delete(state.id);
        }
        return "";
      } catch (e) {
        return e && e.message ? String(e.message)
          : String(e);
      }
    }
  });
  var WorkerCtor = function Worker(url, options) {
    if (!(this instanceof WorkerCtor)) {
      throw new TypeError("Worker constructor requires new");
    }
    var urlText = domString(url);
    var module = false, name = "";
    if (options && typeof options === "object") {
      if (options.type !== undefined) {
        var type = domString(options.type);
        if (type === "module") module = true;
        else if (type !== "classic" && type !== "") {
          throw new TypeError(
            "Worker: unsupported type \"" + type + "\"");
        }
      }
      if (options.name !== undefined) {
        name = domString(options.name);
      }
    }
    var base = hStr(OP_MISC, 0, "effectiveBaseUrl") ||
      "about:blank";
    var parsed;
    try {
      parsed = new URL(urlText, base);
    } catch (e) {
      throw domError("SyntaxError",
        "Worker: the URL could not be parsed");
    }
    var docOrigin = location.origin;
    var source = null;
    if (parsed.protocol === "http:" ||
        parsed.protocol === "https:") {
      if (parsed.origin !== docOrigin) {
        throw domError("SecurityError",
          "Worker: script is not same-origin with the " +
          "document");
      }
    } else if (parsed.protocol === "blob:") {
      var blob = M.blobUrls.get(parsed.href);
      var rec = blob && M.blobState.get(blob);
      if (!rec) {
        throw domError("SecurityError",
          "Worker: blob URL is not known to this document");
      }
      source = utf8Decode(rec.bytes);
    } else if (parsed.protocol === "data:") {
      source = parseDataUrl(parsed.href);
      if (source === null) {
        throw domError("SyntaxError",
          "Worker: malformed data: URL");
      }
    } else {
      throw domError("SecurityError",
        "Worker: unsupported URL scheme " +
        parsed.protocol);
    }
    var worker = Object.create(WorkerProto);
    var state = {
      id: ++workerSeq,
      url: parsed.href, origin: docOrigin, name: name,
      module: module, terminated: false, ready: false,
      fallback: false,
      queue: [], listeners: [], onmessage: null, self: null
    };
    workerStates.set(worker, state);
    workersById.set(state.id, worker);
    wireHandlers(worker, ["message", "messageerror", "error"]);
    // Host side (op 1094): fetch the script same-origin
    // through the tab fetch backend (http/https; blob/
    // data source rides along), prefetch the module
    // graph for module workers, spawn the child, queue
    // posts until ready. Every failure lands as an
    // error event or the logged closure fallback.
    hostJson(OP_WORKER, 0, "spawn", {
      id: state.id, url: parsed.href, name: name,
      module: module, source: source, origin: docOrigin
    });
    return worker;
  };
  WorkerCtor.prototype = WorkerProto;
  Object.defineProperty(WorkerProto, "constructor",
    { value: WorkerCtor, writable: true, configurable: true });
  defineGlobal("Worker", WorkerCtor);

  // --- MessageChannel / MessagePort / BroadcastChannel
  // (api178.js shapes) ---
  var MessagePortProto = Object.create(EventTargetProto);
  Object.defineProperty(MessagePortProto, Symbol.toStringTag,
    { value: "MessagePort", configurable: true });
  var portStates = new WeakMap();
  function makePort() {
    var port = Object.create(MessagePortProto);
    portStates.set(port, { peer: null, started: false,
      queue: [], closed: false });
    wireHandlers(port, ["message", "messageerror"]);
    var desc = Object.getOwnPropertyDescriptor(port,
      "onmessage");
    if (desc && desc.set) {
      Object.defineProperty(port, "onmessage", {
        configurable: true, enumerable: true,
        get: desc.get,
        set: function (fn) {
          desc.set.call(port, fn);
          if (typeof fn === "function") port.start();
        }
      });
    }
    return port;
  }
  function portDeliver(port, data) {
    var state = portStates.get(port);
    if (!state || state.closed) return;
    if (!state.started) {
      state.queue.push(data);
      return;
    }
    var event = new (globalThis.MessageEvent || MessageEventCtor)("message");
    event.data = data;
    dispatchCore(port, event, "message", null);
  }
  defMethod(MessagePortProto, "postMessage", function (data) {
    var state = portStates.get(this);
    if (!state || !state.peer) return;
    var cloned = M.structuredCloneFn(data);
    var peer = state.peer;
    setTimeoutFn(function () { portDeliver(peer, cloned); },
      0);
  });
  defMethod(MessagePortProto, "start", function () {
    var state = portStates.get(this);
    if (!state || state.started) return;
    state.started = true;
    var queued = state.queue.splice(0);
    var port = this;
    queued.forEach(function (data) {
      portDeliver(port, data);
    });
  });
  defMethod(MessagePortProto, "close", function () {
    var state = portStates.get(this);
    if (state) state.closed = true;
  });
  defineGlobal("MessagePort",
    illegalGlobal("MessagePort", MessagePortProto));
  var MessageChannelCtor = function MessageChannel() {
    if (!(this instanceof MessageChannelCtor)) {
      throw new TypeError(
        "MessageChannel constructor requires new");
    }
    var channel = Object.create(MessageChannelCtor.prototype);
    channel.port1 = makePort();
    channel.port2 = makePort();
    portStates.get(channel.port1).peer = channel.port2;
    portStates.get(channel.port2).peer = channel.port1;
    return channel;
  };
  defineGlobal("MessageChannel", MessageChannelCtor);

  var BroadcastProto = Object.create(EventTargetProto);
  Object.defineProperty(BroadcastProto, Symbol.toStringTag,
    { value: "BroadcastChannel", configurable: true });
  var broadcastChannels = new Map(); // name -> [channel]
  var broadcastStates = new WeakMap();
  var broadcastNextObjectId = 1;
  // Record 182: cross-context delivery over op 1100 (the
  // process bus + shell fan-out; worker/SW children forward
  // through their parent). Delivery arrives via
  // __plutoBcDeliver on the realm task loop — a task, never
  // a microtask — and the sender object is skipped.
  var OP_BROADCAST = 1100;
  function broadcastOrigin() {
    try { return location.origin || "null"; }
    catch (e) { return "null"; }
  }
  hostJson(OP_BROADCAST, 0, "reset",
    { origin: broadcastOrigin() });
  globalThis.__plutoBcDeliver = function (payload) {
    var messages = (payload && payload.messages) || [];
    messages.forEach(function (message) {
      var list = (broadcastChannels.get(message.name) || [])
        .slice();
      list.forEach(function (channel) {
        var state = broadcastStates.get(channel);
        if (!state || state.closed) return;
        if (message.own &&
            state.objectId === message.objectId) return;
        var event = new MessageEventCtor("message");
        try {
          event.data = reviveClone(message.data);
        } catch (e) {
          event = new MessageEventCtor("messageerror");
          event.data = null;
        }
        event.origin = message.origin;
        dispatchCore(channel, event, event.type, null);
      });
    });
  };
  var BroadcastCtor = function BroadcastChannel(name) {
    if (!(this instanceof BroadcastCtor)) {
      throw new TypeError(
        "BroadcastChannel constructor requires new");
    }
    var channel = Object.create(BroadcastProto);
    var key = domString(name);
    channel.name = key;
    broadcastStates.set(channel,
      { closed: false, objectId: broadcastNextObjectId++ });
    if (!broadcastChannels.has(key)) {
      broadcastChannels.set(key, []);
    }
    broadcastChannels.get(key).push(channel);
    wireHandlers(channel, ["message", "messageerror"]);
    hostJson(OP_BROADCAST, 0, "subscribe",
      { origin: broadcastOrigin() });
    return channel;
  };
  BroadcastCtor.prototype = BroadcastProto;
  defMethod(BroadcastProto, "postMessage", function (data) {
    var state = broadcastStates.get(this);
    if (!state || state.closed) {
      throw domError("InvalidStateError",
        "BroadcastChannel is closed");
    }
    // Clone first (DataCloneError), then tagged-encode for
    // the bus so Date/Map/Set/BigInt/typed arrays survive.
    var cloned = M.structuredCloneFn(data);
    hostJson(OP_BROADCAST, 0, "post", {
      name: this.name,
      data: encodeClone(cloned),
      objectId: state.objectId,
      origin: broadcastOrigin(),
    });
  });
  defMethod(BroadcastProto, "close", function () {
    var state = broadcastStates.get(this);
    if (state) state.closed = true;
    var list = broadcastChannels.get(this.name) || [];
    var i = list.indexOf(this);
    if (i >= 0) list.splice(i, 1);
  });
  defineGlobal("BroadcastChannel", BroadcastCtor);
  // Merge bridge (record 182 + worker/canvas family): the
  // family shape (prelude part 16) replaces BroadcastChannel
  // in both engines; these hooks keep its postMessage on
  // the op-1100 host bus instead of same-realm delivery.
  globalThis.__pluto_bc_post_tok = function (name, cloned,
                                             objectId) {
    hostJson(OP_BROADCAST, 0, "post", {
      name: name,
      data: encodeClone(cloned),
      objectId: objectId,
      origin: broadcastOrigin(),
    });
  };
  globalThis.__pluto_bc_subscribe_tok = function () {
    hostJson(OP_BROADCAST, 0, "subscribe",
      { origin: broadcastOrigin() });
  };
  globalThis.__pluto_bc_revive_tok = reviveClone;

  // --- navigator.serviceWorker + caches (service_worker.rs
  // PAGE_SHIM / CACHE_SHIM shapes over op 1088, the same
  // SwManager + SwBackend store QuickJS drives; register/
  // update/bypass results arrive via __plutoSwEvent, one
  // per realm turn) ---
  var swPending = new Map(); // id -> {resolve, reject, kind}
  var swRegistrations = new Map(); // scope -> registration
  var swWorkers = new Map(); // scope\nid -> worker
  var swReadyWaiters = [];
  function swCall(kind, request) {
    return hostJson(OP_SW, 0, kind, request);
  }
  function swAsync(kind, request, resultKind) {
    var answer = swCall(kind, request);
    if (!answer || !answer.ok) {
      var err = new Error(answer ? answer.message
        : "service worker operation failed");
      err.name = answer ? answer.name : "TypeError";
      return Promise.reject(err);
    }
    return new Promise(function (resolve, reject) {
      swPending.set(answer.id,
        { resolve: resolve, reject: reject,
          kind: resultKind });
    });
  }
  function makeSwWorker(scope, info) {
    if (!info) return null;
    var key = scope + "\n" + (info.id || info.scriptURL);
    var worker = swWorkers.get(key);
    if (!worker) {
      worker = {
        constructor: Object,
        scriptURL: info.scriptURL, state: info.state,
        _scope: scope,
        postMessage: function (data, transfer) {
          var encoded = encodeClone(data);
          detachTransfers(transfer);
          swCall("workerPostMessage", {
            scope: scope, state: worker.state,
            data: encoded
          });
        }
      };
      standaloneTargets.add(worker);
      defineHandlerProperty(worker, "statechange", worker);
      worker.addEventListener =
        EventTargetProto.addEventListener;
      worker.removeEventListener =
        EventTargetProto.removeEventListener;
      swWorkers.set(key, worker);
    }
    // defineProperty: family getter-only state absorbs
    // this own value (round R10).
    Object.defineProperty(worker, "state", {
      value: info.state, writable: true,
      configurable: true, enumerable: true
    });
    return worker;
  }
  function refreshRegistration(registration, info) {
    function set(prop, value) {
      Object.defineProperty(registration, prop, {
        value: value, writable: true,
        configurable: true, enumerable: true
      });
    }
    set("scope", info.scope);
    set("installing",
      makeSwWorker(info.scope, info.installing));
    set("waiting",
      makeSwWorker(info.scope, info.waiting));
    set("active",
      makeSwWorker(info.scope, info.active));
    return registration;
  }
  function makeRegistration(info) {
    if (!info) return undefined;
    var registration = swRegistrations.get(info.scope);
    if (!registration) {
      registration = {
        constructor: Object,
        scope: info.scope, installing: null, waiting: null,
        active: null,
        update: function () {
          return swAsync("update", { scope: info.scope },
            "register");
        },
        unregister: function () {
          return swAsync("unregister", { scope: info.scope },
            "unregister");
        }
      };
      standaloneTargets.add(registration);
      defineHandlerProperty(registration, "updatefound",
        registration);
      registration.addEventListener =
        EventTargetProto.addEventListener;
      registration.removeEventListener =
        EventTargetProto.removeEventListener;
      swRegistrations.set(info.scope, registration);
    }
    return refreshRegistration(registration, info);
  }
  function refreshScope(scope) {
    var answer = swCall("registrationInfo", { scope: scope });
    if (!answer || !answer.value) return null;
    return makeRegistration(answer.value);
  }
  var ServiceWorkerProto = Object.create(EventTargetProto);
  var ServiceWorkerRegistrationProto =
    Object.create(EventTargetProto);
  var ServiceWorkerContainerProto =
    Object.create(EventTargetProto);
  defineGlobal("ServiceWorker",
    illegalGlobal("ServiceWorker", ServiceWorkerProto));
  defineGlobal("ServiceWorkerRegistration", illegalGlobal(
    "ServiceWorkerRegistration",
    ServiceWorkerRegistrationProto));
  defineGlobal("ServiceWorkerContainer", illegalGlobal(
    "ServiceWorkerContainer",
    ServiceWorkerContainerProto));
  var swContainer = { constructor: Object };
  swContainer.addEventListener =
    EventTargetProto.addEventListener;
  swContainer.removeEventListener =
    EventTargetProto.removeEventListener;
  swContainer._controller = null;
  standaloneTargets.add(swContainer);
  defineHandlerProperty(swContainer, "controllerchange",
    swContainer);
  defineHandlerProperty(swContainer, "message",
    swContainer);
  swContainer.register = function (scriptURL, options) {
    var scope = options && options.scope !== undefined
      ? String(options.scope) : null;
    return swAsync("register",
      { scriptURL: String(scriptURL), scope: scope },
      "register");
  };
  swContainer.getRegistration = function (url) {
    var answer = swCall("getRegistration",
      { url: url === undefined ? null : String(url) });
    return Promise.resolve(answer && answer.value
      ? makeRegistration(answer.value) : undefined);
  };
  swContainer.getRegistrations = function () {
    var answer = swCall("getRegistrations");
    return Promise.resolve((answer ? answer.value : [])
      .map(makeRegistration));
  };
  Object.defineProperty(swContainer, "ready", {
    configurable: true, enumerable: true,
    get: function () {
      var answer = swCall("readyInfo");
      if (answer && answer.value) {
        return Promise.resolve(makeRegistration(answer.value));
      }
      return new Promise(function (resolve) {
        swReadyWaiters.push(resolve);
      });
    }
  });
  Object.defineProperty(swContainer, "controller", {
    configurable: true, enumerable: true,
    get: function () {
      var answer = swCall("controllerInfo");
      if (!answer || !answer.value) {
        swContainer._controller = null;
        return null;
      }
      swContainer._controller = makeSwWorker(
        answer.value.scope, answer.value.worker);
      return swContainer._controller;
    }
  });
  swContainer.startMessages = function () {};
  Object.defineProperty(M.nav, "serviceWorker", {
    value: swContainer, writable: true, configurable: true,
    enumerable: true
  });
  Object.defineProperty(globalThis, "__plutoSwEvent", {
    writable: true, configurable: true,
    value: function (event) {
      if (event.kind === "op" || event.kind === "bypass") {
        var entry = swPending.get(event.id);
        if (!entry) return;
        swPending.delete(event.id);
        if (event.kind === "bypass") {
          if (event.ok) {
            entry.resolve(new globalThis.Response(
              M.bytesToUint8(b64Decode(event.bodyB64)), {
                status: event.status,
                statusText: event.statusText,
                headers: event.headers
              }));
          } else {
            entry.reject(new TypeError(event.message));
          }
          return;
        }
        if (event.ok) {
          if (entry.kind === "register") {
            entry.resolve(makeRegistration(
              JSON.parse(event.payload)));
          } else if (entry.kind === "unregister") {
            entry.resolve(event.payload === "true");
          } else {
            entry.resolve(null);
          }
        } else {
          var parsed = JSON.parse(event.payload);
          var err = new Error(parsed.message);
          err.name = parsed.name;
          entry.reject(err);
        }
      } else if (event.kind === "controllerchange") {
        void swContainer.controller;
        firePlain(swContainer, "controllerchange");
      } else if (event.kind === "statechange") {
        var worker = makeSwWorker(event.scope, {
          id: event.id, scriptURL: event.scriptURL,
          state: event.state
        });
        refreshScope(event.scope);
        firePlain(worker, "statechange");
      } else if (event.kind === "updatefound") {
        var registration = refreshScope(event.scope);
        if (registration) firePlain(registration,
          "updatefound");
      } else if (event.kind === "ready") {
        var answer = swCall("readyInfo");
        if (answer && answer.value && swReadyWaiters.length) {
          var ready = makeRegistration(answer.value);
          swReadyWaiters.splice(0).forEach(function (resolve) {
            resolve(ready);
          });
        }
      } else if (event.kind === "message") {
        var message = new (globalThis.MessageEvent || MessageEventCtor)("message");
        message.data = reviveClone(event.data);
        message.origin = event.origin || "";
        var reg = refreshScope(event.scope);
        message.source = reg ? reg.active : null;
        dispatchCore(swContainer, message, "message", null);
      }
    }
  });

  // Cache Storage (CACHE_SHIM shapes).
  var CacheProto = {};
  Object.defineProperty(CacheProto, Symbol.toStringTag,
    { value: "Cache", configurable: true });
  var CacheStorageProto = {};
  Object.defineProperty(CacheStorageProto, Symbol.toStringTag,
    { value: "CacheStorage", configurable: true });
  function cacheResolveUrl(input) {
    var raw = typeof input === "string" ? input
      : String(input && input.url);
    var base = swCall("cacheBaseUrl");
    return new URL(raw, base ? base.value : "").href;
  }
  function cacheHeaderPairs(headers) {
    var pairs = [];
    if (headers &&
        typeof headers.forEach === "function") {
      headers.forEach(function (v, k) {
        pairs.push([String(k), String(v)]);
      });
    }
    return pairs;
  }
  function cacheReqInfo(input) {
    return {
      url: cacheResolveUrl(input),
      method: input && typeof input === "object" &&
          input.method
        ? String(input.method).toUpperCase() : "GET",
      // Round R10: request headers cross to Rust for
      // Vary matching (authoritative backend).
      headers: input && typeof input === "object" &&
          input.headers
        ? cacheHeaderPairs(input.headers) : []
    };
  }
  function cacheResponse(entry) {
    if (!entry) return undefined;
    var response = new globalThis.Response(
      M.bytesToUint8(b64Decode(entry.bodyB64)), {
        status: entry.status, statusText: entry.statusText,
        headers: entry.headers
      });
    // Response.url is the stored request URL (the ctor
    // has no url init; the host sets it internally).
    try {
      Object.defineProperty(response, "url", {
        value: entry.url || "", writable: true,
        configurable: true, enumerable: true
      });
    } catch (e) { /* locked */ }
    return response;
  }
  function cachePut(cache, info, response) {
    return response.arrayBuffer().then(function (buffer) {
      var headers = [];
      if (response.headers &&
          typeof response.headers.forEach === "function") {
        response.headers.forEach(function (v, k) {
          headers.push([String(k), String(v)]);
        });
      }
      var answer = swCall("cachePut", {
        name: cache._name, url: info.url,
        status: response.status | 0,
        statusText: String(response.statusText || ""),
        headers: headers,
        requestHeaders: info.headers || [],
        bodyB64: b64Encode(
          M.bytesOfBufferSource(buffer) || [])
      });
      if (!answer || !answer.value) {
        throw domError("QuotaExceededError",
          "Cache Storage quota exceeded");
      }
    });
  }
  defMethod(CacheProto, "add", function (request) {
    return this.addAll([request]);
  });
  defMethod(CacheProto, "addAll", function (requests) {
    var cache = this;
    var infos = Array.from(requests, cacheReqInfo);
    var bad = infos.some(function (info) {
      return info.method !== "GET";
    });
    if (bad) {
      return Promise.reject(new TypeError(
        "Cache.addAll: request method must be GET"));
    }
    var responses = [];
    var chain = Promise.resolve();
    infos.forEach(function (info) {
      chain = chain.then(function () {
        return swAsync("cacheBypassFetch", { url: info.url },
          "bypass");
      }).then(function (response) {
        if (!response ||
            !(response.status >= 200 &&
              response.status < 300)) {
          throw new TypeError(
            "Cache.addAll: failed to fetch " + info.url +
            (response ? " (HTTP " + response.status + ")"
              : ""));
        }
        responses.push([info, response]);
      });
    });
    return chain.then(function () {
      var puts = Promise.resolve();
      responses.forEach(function (pair) {
        puts = puts.then(function () {
          return cachePut(cache, pair[0], pair[1]);
        });
      });
      return puts;
    });
  });
  defMethod(CacheProto, "put", function (request, response) {
    var info = cacheReqInfo(request);
    if (info.method !== "GET") {
      return Promise.reject(new TypeError(
        "Cache.put: request method must be GET"));
    }
    if (!response ||
        typeof response.arrayBuffer !== "function") {
      return Promise.reject(new TypeError(
        "Cache.put: response expected"));
    }
    if (response.status === 206) {
      return Promise.reject(new TypeError(
        "Cache.put: partial responses cannot be stored"));
    }
    var vary = response.headers && response.headers.get
      ? response.headers.get("vary") : null;
    if (vary && vary.split(",").map(function (s) {
        return s.trim();
      }).indexOf("*") >= 0) {
      return Promise.reject(new TypeError(
        "Cache.put: Vary: * responses cannot be stored"));
    }
    return cachePut(this, info, response);
  });
  defMethod(CacheProto, "match", function (request, options) {
    var info = cacheReqInfo(request);
    if (info.method !== "GET" &&
        !(options && options.ignoreMethod)) {
      return Promise.resolve(undefined);
    }
    var answer = swCall("cacheMatch", {
      name: this._name, url: info.url,
      ignoreSearch: !!(options && options.ignoreSearch),
      ignoreVary: !!(options && options.ignoreVary),
      requestHeaders: info.headers
    });
    return Promise.resolve(cacheResponse(
      answer ? answer.value : null));
  });
  defMethod(CacheProto, "matchAll",
    function (request, options) {
      if (request === undefined) {
        var all = swCall("cacheMatchAll", {
          name: this._name, url: null, ignoreSearch: false,
          ignoreVary: false, requestHeaders: []
        });
        return Promise.resolve((all ? all.value : [])
          .map(cacheResponse));
      }
      var info = cacheReqInfo(request);
      if (info.method !== "GET" &&
          !(options && options.ignoreMethod)) {
        return Promise.resolve([]);
      }
      var answer = swCall("cacheMatchAll", {
        name: this._name, url: info.url,
        ignoreSearch: !!(options && options.ignoreSearch),
        ignoreVary: !!(options && options.ignoreVary),
        requestHeaders: info.headers
      });
      return Promise.resolve((answer ? answer.value : [])
        .map(cacheResponse));
    });
  defMethod(CacheProto, "delete", function (request, options) {
    var info = cacheReqInfo(request);
    if (info.method !== "GET" &&
        !(options && options.ignoreMethod)) {
      return Promise.resolve(false);
    }
    var answer = swCall("cacheDeleteEntry", {
      name: this._name, url: info.url,
      ignoreSearch: !!(options && options.ignoreSearch),
      ignoreVary: !!(options && options.ignoreVary),
      requestHeaders: info.headers
    });
    return Promise.resolve(!!(answer && answer.value));
  });
  defMethod(CacheProto, "keys", function (request, options) {
    var urls;
    if (request === undefined) {
      var all = swCall("cacheKeys", { name: this._name });
      urls = all ? all.value : [];
    } else {
      var info = cacheReqInfo(request);
      if (info.method !== "GET" &&
          !(options && options.ignoreMethod)) {
        return Promise.resolve([]);
      }
      var answer = swCall("cacheKeys", {
        name: this._name, url: info.url,
        ignoreSearch: !!(options && options.ignoreSearch),
        ignoreVary: !!(options && options.ignoreVary),
        requestHeaders: info.headers
      });
      urls = answer ? answer.value : [];
    }
    return Promise.resolve(urls.map(function (entry) {
      // Stored requests carry their headers.
      if (entry && typeof entry === "object") {
        return new globalThis.Request(entry.url,
          { headers: entry.headers });
      }
      return new globalThis.Request(entry);
    }));
  });
  var CacheCtor = function Cache(name) {
    if (!(this instanceof CacheCtor)) {
      throw new TypeError("Cache constructor requires new");
    }
    var cache = Object.create(CacheProto);
    cache._name = name;
    return cache;
  };
  CacheCtor.prototype = CacheProto;
  Object.defineProperty(CacheProto, "constructor",
    { value: CacheCtor, writable: true, configurable: true });
  defineGlobal("Cache", CacheCtor);
  defMethod(CacheStorageProto, "open", function (name) {
    name = String(name);
    swCall("cacheOpen", { name: name });
    return Promise.resolve(new CacheCtor(name));
  });
  defMethod(CacheStorageProto, "has", function (name) {
    var answer = swCall("cacheHas", { name: String(name) });
    return Promise.resolve(!!(answer && answer.value));
  });
  defMethod(CacheStorageProto, "delete", function (name) {
    var answer = swCall("cacheDelete", { name: String(name) });
    return Promise.resolve(!!(answer && answer.value));
  });
  defMethod(CacheStorageProto, "keys", function () {
    var answer = swCall("cacheNames");
    return Promise.resolve(answer ? answer.value : []);
  });
  defMethod(CacheStorageProto, "match",
    function (request, options) {
      var info = cacheReqInfo(request);
      if (info.method !== "GET" &&
          !(options && options.ignoreMethod)) {
        return Promise.resolve(undefined);
      }
      var answer = swCall("cacheMatch", {
        name: options && options.cacheName !== undefined
          ? String(options.cacheName) : null,
        url: info.url,
        ignoreSearch: !!(options && options.ignoreSearch),
        ignoreVary: !!(options && options.ignoreVary),
        requestHeaders: info.headers
      });
      return Promise.resolve(cacheResponse(
        answer ? answer.value : null));
    });
  var CacheStorageCtor = function CacheStorage() {
    if (!(this instanceof CacheStorageCtor)) {
      throw new TypeError(
        "CacheStorage constructor requires new");
    }
    return Object.create(CacheStorageProto);
  };
  CacheStorageCtor.prototype = CacheStorageProto;
  Object.defineProperty(CacheStorageProto, "constructor",
    { value: CacheStorageCtor, writable: true,
      configurable: true });
  defineGlobal("CacheStorage", CacheStorageCtor);
  defineGlobal("caches", new CacheStorageCtor());

  // --- navigator remainder (api178.js): sendBeacon,
  // userAgentData, plugins/mimeTypes, locks. getBattery
  // does not exist in QuickJS; mirrored absent. ---
  if (!("sendBeacon" in M.nav)) {
    Object.defineProperty(M.nav, "sendBeacon", {
      writable: true, configurable: true, enumerable: true,
      value: function (url, data) {
        try {
          var body = data;
          var headers = {};
          if (data instanceof globalThis.Blob) {
            if (data.type) headers["Content-Type"] = data.type;
          } else if (typeof data === "string") {
            headers["Content-Type"] =
              "text/plain;charset=UTF-8";
          } else if (data instanceof
              globalThis.URLSearchParams) {
            headers["Content-Type"] =
              "application/x-www-form-urlencoded;charset=UTF-8";
            body = data.toString();
          } else if (data instanceof ArrayBuffer ||
              ArrayBuffer.isView(data)) {
            // fetch accepts views directly.
          } else if (data !== null && data !== undefined &&
              !(data instanceof globalThis.FormData)) {
            return false;
          }
          var p = globalThis.fetch(String(url), {
            method: "POST", body: body, headers: headers,
            keepalive: true, credentials: "include"
          });
          if (p && p.catch) p.catch(function () {});
          return true;
        } catch (e) {
          return false;
        }
      }
    });
  }
  if (!("userAgentData" in M.nav)) {
    // Getter, not a frozen value: the startup snapshot
    // restores prelude state across navigations/processes,
    // and per-site UA overrides must re-derive brands.
    // Stage 1D mirror: Firefox/Safari/CriOS/FxiOS claims
    // read `undefined` (no UA-CH there), never a
    // Pluto-branded object under a foreign UA. Family
    // part 24 (permissions_devices_family.js) re-derives
    // this live on Navigator.prototype and deletes this
    // own-property shadow; this is the pre-family shape,
    // kept coherent so the window before part 24 (and a
    // snapshot restore) never disagrees with it.
    var uadCacheUa = null;
    var uadCache = null;
    var buildUad = function () {
    var ua = String(M.nav.userAgent || "");
    if (ua === uadCacheUa) return uadCache;
    var ident = uaIdentity(ua);
    if (!ident.hasUad) {
      uadCacheUa = ua;
      uadCache = undefined;
      return undefined;
    }
    var brands = ident.brands;
    var uad = {
      brands: brands, mobile: ident.mobile, platform: ident.uadPlatform,
      getHighEntropyValues: function (hints) {
        var out = { brands: brands, mobile: ident.mobile,
          platform: ident.uadPlatform };
        (hints || []).forEach(function (hint) {
          if (hint === "architecture") out.architecture = "x86";
          else if (hint === "bitness") out.bitness = "64";
          else if (hint === "model") out.model = "";
          else if (hint === "platformVersion") {
            out.platformVersion = "";
          } else if (hint === "uaFullVersion") {
            // Real claimed version (Stage 1D), e.g.
            // "158.0.0.0" / Pluto's own — never "0.0.0.0".
            out.uaFullVersion = ident.fullVersion;
          } else if (hint === "fullVersionList") {
            out.fullVersionList = brands.map(function (b) {
              return { brand: b.brand,
                version: b.brand === "Not-A.Brand"
                  ? "99.0.0.0" : ident.fullVersion };
            });
          } else if (hint === "wow64") out.wow64 = false;
          else if (hint === "formFactors") {
            out.formFactors = [ident.mobile ? "Mobile" : "Desktop"];
          }
        });
        return Promise.resolve(out);
      },
      toJSON: function () {
        return { brands: brands, mobile: ident.mobile,
          platform: ident.uadPlatform };
      }
    };
    uadCacheUa = ua;
    uadCache = uad;
    return uad;
    };
    Object.defineProperty(M.nav, "userAgentData", {
      get: buildUad, configurable: true, enumerable: true
    });
  }
  // Stage 1D mirror: `plugins` / `mimeTypes` are
  // Window-Navigator surface. Pluto has no plugins and
  // no PDF viewer, so the honest shape is EMPTY
  // PluginArray/MimeTypeArray (length 0, item/namedItem
  // -> null, refresh() on PluginArray, iterable) with
  // pdfViewerEnabled false — present so
  // `navigator.plugins.length` feature-detection does
  // not throw, never populated with fake PDF plugins.
  // Only installed when absent: family part 24
  // re-homes these on Navigator.prototype (deleting
  // this own-property shadow), so this is strictly the
  // pre-family shape and cannot conflict with it.
  var emptyPluginLike = function (tag, withRefresh) {
    var proto = { length: 0,
      item: function () { return null; },
      namedItem: function () { return null; } };
    if (withRefresh) {
      proto.refresh = function () { return undefined; };
    }
    Object.defineProperty(proto, Symbol.toStringTag,
      { value: tag, configurable: true });
    try {
      Object.defineProperty(proto, Symbol.iterator, {
        value: function () {
          return { next: function () {
            return { value: undefined, done: true };
          } };
        },
        writable: true, configurable: true
      });
    } catch (e) { /* no Symbol.iterator host */ }
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: tag });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor",
      { value: ctor, writable: true, configurable: true });
    if (typeof globalThis[tag] !== "function") {
      try {
        Object.defineProperty(globalThis, tag, {
          value: ctor, writable: true, configurable: true
        });
      } catch (e) {}
    }
    return Object.create(proto);
  };
  if (!("plugins" in M.nav)) {
    try {
      Object.defineProperty(M.nav, "plugins", {
        value: emptyPluginLike("PluginArray", true),
        configurable: true, enumerable: true
      });
    } catch (e) {}
  }
  if (!("mimeTypes" in M.nav)) {
    try {
      Object.defineProperty(M.nav, "mimeTypes", {
        value: emptyPluginLike("MimeTypeArray", false),
        configurable: true, enumerable: true
      });
    } catch (e) {}
  }
  if (!("locks" in M.nav)) {
    var lockHeld = new Map();
    var lockQueues = new Map();
    var canGrant = function (name, mode) {
      var held = lockHeld.get(name);
      if (!held) return true;
      return mode === "shared" && held.mode === "shared";
    };
    var grant = function (name, mode) {
      var held = lockHeld.get(name);
      if (held) held.count++;
      else lockHeld.set(name, { mode: mode, count: 1 });
    };
    var release = function (name) {
      var held = lockHeld.get(name);
      if (held) {
        held.count--;
        if (held.count <= 0) lockHeld.delete(name);
      }
      var queue = lockQueues.get(name) || [];
      while (queue.length && canGrant(name, queue[0].mode)) {
        var waiter = queue.shift();
        grant(name, waiter.mode);
        waiter.resolve();
        if (waiter.mode === "exclusive") break;
      }
    };
    var locks = {
      request: function (name, optionsOrCallback,
          maybeCallback) {
        var options = typeof optionsOrCallback === "function"
          ? {} : optionsOrCallback || {};
        var callback = typeof optionsOrCallback === "function"
          ? optionsOrCallback : maybeCallback;
        var mode = options.mode || "exclusive";
        var key = String(name);
        if (options.signal && options.signal.aborted) {
          return Promise.reject(options.signal.reason);
        }
        var acquire;
        if (canGrant(key, mode) &&
            !(lockQueues.get(key) || []).length) {
          grant(key, mode);
          acquire = Promise.resolve(true);
        } else if (options.ifAvailable) {
          return Promise.resolve(callback(null));
        } else if (options.steal) {
          lockHeld.delete(key);
          grant(key, mode);
          acquire = Promise.resolve(true);
        } else {
          acquire = new Promise(function (resolve, reject) {
            var waiter = { mode: mode, resolve: resolve,
              reject: reject };
            if (!lockQueues.has(key)) lockQueues.set(key, []);
            lockQueues.get(key).push(waiter);
            if (options.signal) {
              options.signal.addEventListener("abort",
                function () {
                  var queue = lockQueues.get(key) || [];
                  var i = queue.indexOf(waiter);
                  if (i >= 0) {
                    queue.splice(i, 1);
                    reject(options.signal.reason);
                  }
                }, { once: true });
            }
          }).then(function () { return true; });
        }
        return acquire.then(function () {
          return Promise.resolve(
            callback({ name: key, mode: mode }))
            .then(function (result) {
              release(key);
              return result;
            }, function (e) {
              release(key);
              throw e;
            });
        });
      },
      query: function () {
        var heldList = [];
        lockHeld.forEach(function (held, name) {
          for (var i = 0; i < held.count; i++) {
            heldList.push({ name: name, mode: held.mode,
              clientId: "" });
          }
        });
        var pending = [];
        lockQueues.forEach(function (queue, name) {
          queue.forEach(function (waiter) {
            pending.push({ name: name, mode: waiter.mode,
              clientId: "" });
          });
        });
        return Promise.resolve(
          { held: heldList, pending: pending });
      }
    };
    Object.defineProperty(M.nav, "locks", {
      value: locks, configurable: true, enumerable: true
    });
    defineGlobal("LockManager", illegalGlobal("LockManager"));
    defineGlobal("Lock", illegalGlobal("Lock"));
  }


  Object.defineProperty(globalThis,
    "__plutoResetStageMLazy", {
      writable: true, configurable: true,
      value: function () {
        swPending.clear();
        swRegistrations.clear();
        swWorkers.clear();
        swReadyWaiters.length = 0;
        fontSetState.added.clear();
        fontSetState.removed.clear();
        broadcastChannels.clear();
        workerScopes.clear();
        workersById.clear();
      }
    });
})();

// === PRELUDE PART 12 (build.rs splits here) ===
(function () {
  "use strict";
  var S = globalThis.__plutoStageM;
  var defineGlobal = S.defineGlobal;
  var illegalGlobal = S.illegalGlobal;
  var firePlain = S.firePlain, wireHandlers = S.wireHandlers;
  var hostJson = S.hostJson, softHandle = S.softHandle;
  var attrOf = S.attrOf, setAttr = S.setAttr;
  var resolveUrlText = S.resolveUrlText;
  var hStr = S.hStr, hNum = S.hNum;
  var domString = S.domString, domError = S.domError;
  var utf8Encode = S.utf8Encode, utf8Decode = S.utf8Decode;
  var b64Encode = S.b64Encode, b64Decode = S.b64Decode;
  var EventCtor = S.EventCtor;
  var EventTargetProto = S.EventTargetProto;
  var DocumentProto = S.DocumentProto;
  var ElementProto = S.ElementProto;
  var tagProtos = S.tagProtos;
  var defMethod = S.defMethod, defGetter = S.defGetter;
  var defAccessor = S.defAccessor;
  var dispatchCore = S.dispatchCore;
  var standaloneTargets = S.standaloneTargets;
  var defineHandlerProperty = S.defineHandlerProperty;
  var setTimeoutFn = S.setTimeoutFn, location = S.location;
  var handleOf = S.handleOf, M = S.M;
  var wrap = S.wrap;
  var MessageEventCtor = S.MessageEventCtor;
  var ErrorEventCtor = S.ErrorEventCtor;
  var registry = S.registry;
  var OP_MEDIA = S.ops.OP_MEDIA, OP_WEBGL = S.ops.OP_WEBGL;
  var OP_IMAGE = S.ops.OP_IMAGE;

  // --- HTMLMediaElement (media.rs over op 1086; the
  // session + candidates live host-side in the same
  // MediaState QuickJS drives). playbackRate /
  // defaultPlaybackRate / seekable do not exist in
  // QuickJS; mirrored absent. Unregistered elements read
  // the media.rs defaults (volume 1, preload "auto",
  // buffered null) and setters are attribute-only. ---
  var MediaProto = Object.create(ElementProto);
  Object.defineProperty(MediaProto, Symbol.toStringTag,
    { value: "HTMLMediaElement", configurable: true });
  ["HTMLVideoElement", "HTMLAudioElement"].forEach(
    function (name) {
      if (tagProtos[name]) {
        Object.setPrototypeOf(tagProtos[name], MediaProto);
      }
    });
  defineGlobal("HTMLMediaElement",
    illegalGlobal("HTMLMediaElement", MediaProto));
  function mediaCall(el, kind, request) {
    var h = softHandle(el);
    var answer = hostJson(OP_MEDIA, h, kind, request);
    if (!answer) answer = { state: { exists: false },
      events: [] };
    (answer.events || []).forEach(function (type) {
      firePlain(el, type);
    });
    (answer.mseEvents || []).forEach(function (note) {
      if (globalThis.__plutoMseNotify) {
        globalThis.__plutoMseNotify(note.id, note.type);
      }
    });
    return answer;
  }
  function mediaState(el) {
    return mediaCall(el, "state").state;
  }
  defAccessor(MediaProto, "src",
    function () {
      var h = softHandle(this);
      if (!h) return "";
      var state = mediaState(this);
      if (state.exists && state.currentSrc) {
        return state.currentSrc;
      }
      var raw = attrOf(h, "src");
      return raw === null ? "" : resolveUrlText(raw);
    },
    function (value) {
      var h = handleOf(this);
      var answer = mediaCall(this, "setSrc",
        { src: domString(value) });
      if (!answer.written) {
        throw new TypeError(
          "the element is no longer in the document");
      }
      void h;
    });
  defGetter(MediaProto, "currentSrc", function () {
    var state = mediaState(this);
    return state.exists ? state.currentSrc : "";
  });
  [["readyState", "readyState"],
   ["networkState", "networkState"],
   ["currentTime", "currentTime"],
   ["paused", "paused"], ["ended", "ended"],
   ["seeking", "seeking"], ["volume", "volume"],
   ["muted", "muted"]].forEach(function (pair) {
    defGetter(MediaProto, pair[0], function () {
      return mediaState(this)[pair[1]];
    });
  });
  defGetter(MediaProto, "duration", function () {
    var duration = mediaState(this).duration;
    if (duration === null || duration === undefined) return NaN;
    return duration === "Infinity" ? Infinity : duration;
  });
  defAccessor(MediaProto, "currentTime",
    function () { return mediaState(this).currentTime; },
    function (value) {
      handleOf(this);
      mediaCall(this, "seek", {
        time: typeof value === "number" ? value : 0
      });
    });
  defAccessor(MediaProto, "volume",
    function () { return mediaState(this).volume; },
    function (value) {
      handleOf(this);
      mediaCall(this, "volume", {
        value: typeof value === "number" ? value : 1
      });
    });
  defAccessor(MediaProto, "muted",
    function () { return mediaState(this).muted; },
    function (value) {
      handleOf(this);
      mediaCall(this, "muted", { value: value === true });
    });
  // Stage 5b: playbackRate scales the host clock
  // (media.rs native descriptor twin).
  defAccessor(MediaProto, "playbackRate",
    function () {
      var rate = mediaState(this).playbackRate;
      return typeof rate === "number" ? rate : 1;
    },
    function (value) {
      handleOf(this);
      mediaCall(this, "playbackRate", {
        value: typeof value === "number" ? value : 1
      });
    });
  defMethod(MediaProto, "__plutoTrackMode",
    function (index, mode) {
      mediaCall(this, "trackMode", {
        index: index, mode: String(mode)
      });
      return true;
    });
  ["loop", "autoplay", "controls", "defaultMuted"]
    .forEach(function (prop) {
      defAccessor(MediaProto, prop,
        function () { return !!mediaState(this)[prop]; },
        function (value) {
          handleOf(this);
          mediaCall(this, "bool",
            { prop: prop, value: value === true });
        });
    });
  defAccessor(MediaProto, "preload",
    function () { return mediaState(this).preload; },
    function (value) {
      handleOf(this);
      mediaCall(this, "preload", { value: domString(value) });
    });
  defGetter(MediaProto, "error", function () {
    var state = mediaState(this);
    return state.exists ? state.error : null;
  });
  defGetter(MediaProto, "buffered", function () {
    var state = mediaState(this);
    if (!state.exists) return null;
    var ranges = state.buffered || [];
    return {
      length: ranges.length,
      start: function (i) {
        return ranges[i] ? ranges[i][0] : 0;
      },
      end: function (i) {
        return ranges[i] ? ranges[i][1] : 0;
      }
    };
  });
  defGetter(MediaProto, "textTracks", function () {
    var state = mediaState(this);
    return state.exists ? state.tracks || [] : [];
  });
  defMethod(MediaProto, "canPlayType", function (type) {
    return mediaCall(this, "canPlayType",
      { mime: domString(type) }).canPlay || "";
  });
  defMethod(MediaProto, "play", function () {
    var el = this;
    // Round R11: play() rejects with a DOMException
    // (media.rs twin); it used to throw a synchronous
    // ReferenceError from a bogus constructor eval.
    if (!softHandle(el)) {
      return Promise.reject(domError("NotSupportedError",
        "the element is no longer in the document"));
    }
    var answer = mediaCall(el, "play");
    if (answer.blocked) {
      return Promise.reject(domError("NotAllowedError",
        "play() was blocked by the autoplay policy"));
    }
    if (!answer.started) {
      return Promise.reject(domError("NotSupportedError",
        "no media source is loaded"));
    }
    return Promise.resolve(undefined);
  });
  defMethod(MediaProto, "pause", function () {
    handleOf(this);
    mediaCall(this, "pause");
  });
  defMethod(MediaProto, "load", function () {
    handleOf(this);
    mediaCall(this, "load");
  });
  // HTMLVideoElement extras (media.rs install_video_methods).
  var VideoProto = tagProtos.HTMLVideoElement;
  if (VideoProto) {
    defGetter(VideoProto, "videoWidth", function () {
      var size = mediaState(this).videoSize;
      return size ? size[0] : 0;
    });
    defGetter(VideoProto, "videoHeight", function () {
      var size = mediaState(this).videoSize;
      return size ? size[1] : 0;
    });
    defAccessor(VideoProto, "poster",
      function () {
        var h = softHandle(this);
        if (!h) return "";
        var raw = attrOf(h, "poster");
        return raw === null ? "" : resolveUrlText(raw);
      },
      function (value) {
        var h = handleOf(this);
        if (!setAttr(h, "poster", domString(value))) {
          throw new TypeError(
            "the element is no longer in the document");
        }
      });
  }
  // Audio ctor (api178.js shape: createElement + src +
  // preload "auto"; differential-pinned).
  var AudioCtor = function Audio(src) {
    if (!(this instanceof AudioCtor)) {
      throw new TypeError("Audio constructor requires new");
    }
    var el = globalThis.document.createElement("audio");
    if (src) el.src = src;
    return el;
  };
  if (tagProtos.HTMLAudioElement) {
    AudioCtor.prototype = tagProtos.HTMLAudioElement;
  }
  defineGlobal("Audio", AudioCtor);

  // --- MediaSource Extensions (MSE record; bindings/mse.rs
  // + mse.js over op 1099 — identical surface). Host state
  // is pluto-media's MseState; this shim owns the objects,
  // the async updating queue, and event firing. Honest
  // scope: isTypeSupported only for H.264/AAC-LC fMP4 and
  // Vorbis WebM (the decoders in this tree). ---
  var OP_MSE = 1099;
  function mseHost(kind, request) {
    var answer = hostJson(OP_MSE, 0, kind, request || {});
    if (!answer) answer = {};
    if (answer.error) {
      throw domError(answer.error.name, answer.error.message);
    }
    // Element events from a mutation (loadedmetadata /
    // canplay / waiting recovery) fire on the element.
    if (answer.elementHandle && answer.elementEvents &&
        answer.elementEvents.length) {
      var el = wrap(answer.elementHandle);
      if (el) {
        answer.elementEvents.forEach(function (type) {
          firePlain(el, type);
        });
      }
    }
    (answer.mseEvents || []).forEach(function (note) {
      mseNotify(note.id, note.type);
    });
    return answer;
  }
  var mseIds = new WeakMap();
  var sbIds = new WeakMap();
  var sbOwner = new WeakMap();
  var mseObjects = new Map();
  var sbStateMap = new WeakMap();
  var msLists = new WeakMap();
  function mseFire(obj, type) { firePlain(obj, type); }
  function mseNotify(id, type) {
    var obj = mseObjects.get(id);
    if (!obj) return;
    setTimeoutFn(function () { mseFire(obj, type); }, 0);
  }
  globalThis.__plutoMseNotify = mseNotify;
  globalThis.__plutoMseIdOf = function (obj) {
    if (!obj || typeof obj !== "object") return null;
    var id = mseIds.get(obj);
    return id === undefined ? null : id;
  };
  globalThis.__plutoMseRegisterBlobUrl = function (id, url) {
    mseHost("registerBlobUrl", { id: id, url: url });
  };
  globalThis.__plutoMseRevokeBlobUrl = function (url) {
    mseHost("revokeBlobUrl", { url: url });
  };
  function mseTimeRanges(ranges) {
    ranges = ranges || [];
    return {
      length: ranges.length,
      start: function (i) {
        if (i < 0 || i >= ranges.length) {
          throw domError("IndexSizeError", "index out of range");
        }
        return ranges[i][0];
      },
      end: function (i) {
        if (i < 0 || i >= ranges.length) {
          throw domError("IndexSizeError", "index out of range");
        }
        return ranges[i][1];
      }
    };
  }
  function mseTrackList(tracks, kind) {
    var list = { length: 0 };
    (tracks || []).filter(function (t) {
      return t.kind === kind;
    }).forEach(function (t, i) {
      list[i] = {
        id: String(t.id), kind: "main",
        label: t.label || "", language: t.language || "",
        enabled: true, selected: true
      };
      list.length = i + 1;
    });
    return list;
  }
  var MseListProto = Object.create(EventTargetProto);
  Object.defineProperty(MseListProto, Symbol.toStringTag,
    { value: "SourceBufferList", configurable: true });
  function mseMakeList() {
    var list = Object.create(MseListProto);
    standaloneTargets.add(list);
    defineHandlerProperty(list, "addsourcebuffer", list);
    defineHandlerProperty(list, "removesourcebuffer", list);
    Object.defineProperty(list, "length",
      { value: 0, writable: true, configurable: true });
    return list;
  }
  function mseRefreshList(list, buffers) {
    for (var i = 0; i < list.length; i++) delete list[i];
    buffers.forEach(function (sb, i) { list[i] = sb; });
    list.length = buffers.length;
  }
  var SbProto = Object.create(EventTargetProto);
  Object.defineProperty(SbProto, Symbol.toStringTag,
    { value: "SourceBuffer", configurable: true });
  function sbIdOf(sb) {
    var id = sbIds.get(sb);
    if (id === undefined) {
      throw new TypeError("called on a non-SourceBuffer object");
    }
    return id;
  }
  function sbHostState(sb) {
    return mseHost("sbState", { sbId: sbIdOf(sb) });
  }
  function ownerReadyState(sb) {
    var owner = sbOwner.get(sb);
    return owner
      ? mseHost("state", { id: mseIds.get(owner) }).readyState
      : "closed";
  }
  function sbCheckWritable(sb) {
    if (sbStateMap.get(sb).updating) {
      throw domError("InvalidStateError",
        "SourceBuffer is updating");
    }
    if (ownerReadyState(sb) === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
  }
  function sbQueueUpdate(sb, work) {
    var st = sbStateMap.get(sb);
    st.updating = true;
    st.abortPending = false;
    setTimeoutFn(function () {
      mseFire(sb, "updatestart");
      if (st.abortPending) {
        st.abortPending = false;
        mseHost("sbAbort", { sbId: sbIdOf(sb) });
        st.updating = false;
        mseFire(sb, "abort");
        mseFire(sb, "updateend");
        return;
      }
      var failed = false;
      try {
        var result = work();
        if (result && result.reopened) {
          var owner = sbOwner.get(sb);
          if (owner) mseFire(owner, "sourceopen");
        }
      } catch (e) {
        failed = true;
      }
      st.updating = false;
      mseFire(sb, failed ? "error" : "update");
      mseFire(sb, "updateend");
    }, 0);
  }
  defAccessor(SbProto, "mode",
    function () { return sbHostState(this).mode; },
    function (value) {
      sbCheckWritable(this);
      if (value !== "segments" && value !== "sequence") {
        throw new TypeError("mode must be segments or sequence");
      }
      mseHost("sbSetMode", { sbId: sbIdOf(this), mode: value });
    });
  defGetter(SbProto, "updating", function () {
    return !!sbStateMap.get(this).updating;
  });
  defGetter(SbProto, "buffered", function () {
    return mseTimeRanges(sbHostState(this).buffered);
  });
  defAccessor(SbProto, "timestampOffset",
    function () { return sbHostState(this).timestampOffset; },
    function (value) {
      sbCheckWritable(this);
      var n = Number(value);
      if (isNaN(n)) throw new TypeError("timestampOffset is NaN");
      mseHost("sbSetTimestampOffset",
        { sbId: sbIdOf(this), value: n });
    });
  defAccessor(SbProto, "appendWindowStart",
    function () { return sbHostState(this).appendWindowStart; },
    function (value) {
      sbCheckWritable(this);
      var n = Number(value);
      var end = sbHostState(this).appendWindowEnd;
      if (end === null) end = Infinity;
      if (isNaN(n) || n < 0 || n >= end) {
        throw new TypeError("invalid appendWindowStart");
      }
      mseHost("sbSetAppendWindow", {
        sbId: sbIdOf(this), start: n,
        end: isFinite(end) ? end : null
      });
    });
  defAccessor(SbProto, "appendWindowEnd",
    function () {
      var end = sbHostState(this).appendWindowEnd;
      return end === null ? Infinity : end;
    },
    function (value) {
      sbCheckWritable(this);
      var n = Number(value);
      var start = sbHostState(this).appendWindowStart;
      if (isNaN(n) || n <= start) {
        throw new TypeError("invalid appendWindowEnd");
      }
      mseHost("sbSetAppendWindow", {
        sbId: sbIdOf(this), start: start,
        end: isFinite(n) ? n : null
      });
    });
  defGetter(SbProto, "audioTracks", function () {
    return mseTrackList(sbHostState(this).tracks, "audio");
  });
  defGetter(SbProto, "videoTracks", function () {
    return mseTrackList(sbHostState(this).tracks, "video");
  });
  defGetter(SbProto, "textTracks", function () {
    return mseTrackList([], "text");
  });
  defMethod(SbProto, "appendBuffer", function (data) {
    sbCheckWritable(this);
    var bytes = M.bytesOfBufferSource(data);
    if (!bytes) {
      throw new TypeError(
        "appendBuffer requires an ArrayBuffer or typed array");
    }
    if (mseHost("sbQuota",
        { sbId: sbIdOf(this), len: bytes.length }).exceeded) {
      throw domError("QuotaExceededError",
        "SourceBuffer quota exceeded; remove() played ranges first");
    }
    var sb = this;
    var dataB64 = b64Encode(bytes);
    sbQueueUpdate(sb, function () {
      return mseHost("sbAppend",
        { sbId: sbIdOf(sb), dataB64: dataB64 });
    });
  });
  defMethod(SbProto, "remove", function (start, end) {
    sbCheckWritable(this);
    var s = Number(start), e = Number(end);
    if (isNaN(s) || isNaN(e) || s < 0 || e <= s) {
      throw new TypeError("invalid remove range");
    }
    var sb = this;
    sbQueueUpdate(sb, function () {
      return mseHost("sbRemove",
        { sbId: sbIdOf(sb), start: s, end: e });
    });
  });
  defMethod(SbProto, "abort", function () {
    if (ownerReadyState(this) === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var st = sbStateMap.get(this);
    if (st.updating) {
      st.abortPending = true;
      return;
    }
    var result = mseHost("sbAbort", { sbId: sbIdOf(this) });
    if (result && result.reopened) {
      var owner = sbOwner.get(this);
      if (owner) mseFire(owner, "sourceopen");
    }
  });
  defMethod(SbProto, "changeType", function (type) {
    sbCheckWritable(this);
    mseHost("sbChangeType",
      { sbId: sbIdOf(this), mime: domString(type) });
  });
  var SourceBufferCtor = illegalGlobal("SourceBuffer", SbProto);
  defineGlobal("SourceBuffer", SourceBufferCtor);
  defineGlobal("SourceBufferList",
    illegalGlobal("SourceBufferList", MseListProto));
  function mseMakeSourceBuffer(owner, id) {
    var sb = Object.create(SbProto);
    standaloneTargets.add(sb);
    ["updatestart", "update", "updateend", "error", "abort"]
      .forEach(function (t) {
        defineHandlerProperty(sb, t, sb);
      });
    sbIds.set(sb, id);
    sbOwner.set(sb, owner);
    sbStateMap.set(sb, { updating: false, abortPending: false });
    return sb;
  }
  var MsProto = Object.create(EventTargetProto);
  Object.defineProperty(MsProto, Symbol.toStringTag,
    { value: "MediaSource", configurable: true });
  function msIdOf(ms) {
    var id = mseIds.get(ms);
    if (id === undefined) {
      throw new TypeError("called on a non-MediaSource object");
    }
    return id;
  }
  function mseRefreshLists(ms) {
    var entry = msLists.get(ms);
    mseRefreshList(entry.all, entry.buffers);
    var active = entry.buffers.filter(function (sb) {
      return sbHostState(sb).initSeen;
    });
    mseRefreshList(entry.active,
      active.length ? active : entry.buffers);
  }
  defGetter(MsProto, "readyState", function () {
    return mseHost("state", { id: msIdOf(this) }).readyState;
  });
  defAccessor(MsProto, "duration",
    function () {
      var d = mseHost("state", { id: msIdOf(this) }).duration;
      if (d === null || d === undefined) return NaN;
      return d === "Infinity" ? Infinity : d;
    },
    function (value) {
      var entry = msLists.get(this);
      var updating = entry.buffers.some(function (sb) {
        return sbStateMap.get(sb).updating;
      });
      if (updating) {
        throw domError("InvalidStateError",
          "a SourceBuffer is updating");
      }
      var n = Number(value);
      mseHost("setDuration", {
        id: msIdOf(this),
        value: isFinite(n) ? n : "Infinity"
      });
    });
  defGetter(MsProto, "sourceBuffers", function () {
    return msLists.get(this).all;
  });
  defGetter(MsProto, "activeSourceBuffers", function () {
    mseRefreshLists(this);
    return msLists.get(this).active;
  });
  defMethod(MsProto, "addSourceBuffer", function (type) {
    if (mseHost("state", { id: msIdOf(this) }).readyState ===
        "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var answer = mseHost("addSourceBuffer",
      { id: msIdOf(this), mime: domString(type) });
    var sb = mseMakeSourceBuffer(this, answer.sbId);
    var entry = msLists.get(this);
    entry.buffers.push(sb);
    mseRefreshLists(this);
    mseFire(entry.all, "addsourcebuffer");
    mseFire(entry.active, "addsourcebuffer");
    return sb;
  });
  defMethod(MsProto, "removeSourceBuffer", function (sb) {
    var entry = msLists.get(this);
    var index = entry.buffers.indexOf(sb);
    if (index < 0) {
      throw domError("NotFoundError",
        "SourceBuffer is not in this MediaSource");
    }
    if (sbStateMap.get(sb).updating) sb.abort();
    mseHost("removeSourceBuffer",
      { id: msIdOf(this), sbId: sbIds.get(sb) });
    entry.buffers.splice(index, 1);
    mseRefreshLists(this);
    mseFire(entry.all, "removesourcebuffer");
    mseFire(entry.active, "removesourcebuffer");
  });
  defMethod(MsProto, "endOfStream", function (error) {
    if (error !== undefined && error !== "network" &&
        error !== "decode") {
      throw new TypeError(
        "endOfStream error must be network or decode");
    }
    if (mseHost("state", { id: msIdOf(this) }).readyState ===
        "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var entry = msLists.get(this);
    var updating = entry.buffers.some(function (sb) {
      return sbStateMap.get(sb).updating;
    });
    if (updating) {
      throw domError("InvalidStateError",
        "a SourceBuffer is updating");
    }
    mseHost("endOfStream",
      { id: msIdOf(this), error: error || null });
    mseFire(this, "sourceended");
  });
  defMethod(MsProto, "setLiveSeekableRange",
    function (start, end) {
      var s = Number(start), e = Number(end);
      if (!isFinite(s) || !isFinite(e) || s < 0 || e <= s) {
        throw new TypeError("invalid live seekable range");
      }
      mseHost("setLiveSeekableRange",
        { id: msIdOf(this), start: s, end: e });
    });
  defMethod(MsProto, "clearLiveSeekableRange", function () {
    mseHost("setLiveSeekableRange",
      { id: msIdOf(this), start: null, end: null });
  });
  var MediaSourceCtor = function MediaSource() {
    if (!(this instanceof MediaSourceCtor)) {
      throw new TypeError("MediaSource constructor requires new");
    }
    var obj = Object.create(MsProto);
    standaloneTargets.add(obj);
    ["sourceopen", "sourceended", "sourceclose"]
      .forEach(function (t) {
        defineHandlerProperty(obj, t, obj);
      });
    var id = mseHost("create", {}).id;
    mseIds.set(obj, id);
    mseObjects.set(id, obj);
    msLists.set(obj, {
      all: mseMakeList(), active: mseMakeList(), buffers: []
    });
    return obj;
  };
  MediaSourceCtor.prototype = MsProto;
  Object.defineProperty(MsProto, "constructor",
    { value: MediaSourceCtor, writable: true,
      configurable: true });
  MediaSourceCtor.isTypeSupported = function (type) {
    return mseHost("isTypeSupported",
      { mime: domString(type) }).supported;
  };
  defineGlobal("MediaSource", MediaSourceCtor);
  // HTMLMediaElement srcObject + seekable (media.rs).
  defAccessor(MediaProto, "srcObject",
    function () {
      var state = mediaState(this);
      if (!state.exists || !state.srcObjectId) return null;
      return mseObjects.get(state.srcObjectId) || null;
    },
    function (value) {
      var h = handleOf(this);
      if (value === null || value === undefined) {
        mseHost("detachSrcObject", { handle: h });
        return;
      }
      var id = (value && typeof value === "object")
        ? mseIds.get(value) : undefined;
      if (id === undefined) {
        throw new TypeError(
          "srcObject requires a MediaSource or null " +
          "(MediaStream is not implemented)");
      }
      mseHost("attachSrcObject", { handle: h, id: id });
    });
  defGetter(MediaProto, "seekable", function () {
    var state = mediaState(this);
    if (!state.exists) return null;
    return mseTimeRanges(state.seekable || state.buffered || []);
  });


  // --- HTMLImageElement (dom.rs install_image_methods
  // over op 1089; decode is api178's) ---
  var ImageProto = tagProtos.HTMLImageElement;
  function imageState(el) {
    var answer = hostJson(OP_IMAGE, softHandle(el), "state");
    return answer || { currentSrc: "", complete: false,
      naturalWidth: 0, naturalHeight: 0 };
  }
  if (ImageProto) {
    defAccessor(ImageProto, "src",
      function () {
        var h = softHandle(this);
        if (!h) return "";
        var state = imageState(this);
        if (state.currentSrc) return state.currentSrc;
        var raw = attrOf(h, "src");
        return raw === null ? "" : resolveUrlText(raw);
      },
      function (value) {
        handleOf(this);
        var answer = hostJson(OP_IMAGE, softHandle(this),
          "setSrc", { src: domString(value) });
        if (!answer || !answer.written) {
          throw new TypeError(
            "the element is no longer in the document");
        }
      });
    defAccessor(ImageProto, "loading",
      function () {
        var h = softHandle(this);
        if (!h) return "eager";
        var raw = attrOf(h, "loading");
        return raw !== null &&
          raw.trim().toLowerCase() === "lazy"
          ? "lazy" : "eager";
      },
      function (value) {
        var h = handleOf(this);
        if (!setAttr(h, "loading", domString(value))) {
          throw new TypeError(
            "the element is no longer in the document");
        }
      });
    defGetter(ImageProto, "currentSrc", function () {
      return softHandle(this) ? imageState(this).currentSrc
        : "";
    });
    defGetter(ImageProto, "complete", function () {
      return !!imageState(this).complete;
    });
    defGetter(ImageProto, "naturalWidth", function () {
      return imageState(this).naturalWidth;
    });
    defGetter(ImageProto, "naturalHeight", function () {
      return imageState(this).naturalHeight;
    });
    ["width", "height"].forEach(function (prop) {
      defAccessor(ImageProto, prop,
        function () {
          var h = softHandle(this);
          if (!h) return 0;
          var raw = attrOf(h, prop);
          var n = raw === null ? NaN : Number(raw);
          return isNaN(n) ? 0 : n;
        },
        function (value) {
          var h = handleOf(this);
          var n = Number(domString(value));
          if (isNaN(n)) n = 0;
          if (!setAttr(h, prop,
              String(Math.floor(Math.abs(n))))) {
            throw new TypeError(
              "the element is no longer in the document");
          }
        });
    });
    defMethod(ImageProto, "decode", function () {
      var el = this;
      if (el.complete && el.naturalWidth > 0) {
        return Promise.resolve();
      }
      return new Promise(function (resolve, reject) {
        el.addEventListener("load", function () { resolve(); },
          { once: true });
        el.addEventListener("error", function () {
          reject(domError("EncodingError",
            "Image failed to load"));
        }, { once: true });
      });
    });
    ["srcset", "sizes", "alt", "crossOrigin",
     "referrerPolicy", "fetchPriority", "decoding"]
      .forEach(function (prop) {
        var attr = prop.toLowerCase();
        defAccessor(ImageProto, prop,
          function () {
            var h = softHandle(this);
            return h ? attrOf(h, attr) || "" : "";
          },
          function (value) {
            setAttr(handleOf(this), attr, domString(value));
          });
      });
  }
  var ImageCtor = function Image(width, height) {
    if (!(this instanceof ImageCtor)) {
      throw new TypeError("Image constructor requires new");
    }
    var el = globalThis.document.createElement("img");
    if (width !== undefined && width !== null) {
      el.setAttribute("width",
        String(Math.floor(Math.abs(Number(width)))));
    }
    if (height !== undefined && height !== null) {
      el.setAttribute("height",
        String(Math.floor(Math.abs(Number(height)))));
    }
    el.onload = null;
    el.onerror = null;
    return el;
  };
  if (ImageProto) ImageCtor.prototype = ImageProto;
  defineGlobal("Image", ImageCtor);

  // --- WebGL (webgl.rs get_or_create_webgl_context over
  // op 1087; the API surface is webgl.js in part 8) ---
  var webglContexts = new Map(); // handle -> context
  function webglArg(value) {
    if (value === null || value === undefined) return null;
    var kind = typeof value;
    if (kind === "boolean" || kind === "number" ||
        kind === "string") return value;
    if (Array.isArray(value)) {
      return value.map(function (item) {
        return typeof item === "number" ? item : 0;
      });
    }
    var bytes = M.bytesOfBufferSource(value);
    if (bytes) return { $bytes: b64Encode(bytes) };
    var h = softHandle(value);
    if (h) return { $handle: h };
    return null;
  }
  function webglRet(answer) {
    if (!answer) return null;
    switch (answer.kind) {
      case "null": return null;
      case "bool": case "num": case "str": case "nums":
      case "strs": return answer.value;
      case "bytes":
        return M.bytesToUint8(b64Decode(answer.value));
      case "obj": {
        var obj = {};
        Object.keys(answer.value).forEach(function (key) {
          obj[key] = webglRet(answer.value[key]);
        });
        return obj;
      }
      default: return null;
    }
  }
  function webglDispatch(handle, op, args) {
    var text = hStr(OP_WEBGL, handle, op,
      JSON.stringify((args || []).map(webglArg)));
    return webglRet(text ? JSON.parse(text) : null);
  }
  var CanvasProto = tagProtos.HTMLCanvasElement;
  if (CanvasProto) {
    var origGetContext = CanvasProto.getContext;
    defMethod(CanvasProto, "getContext",
      function (kind, attrs) {
        var name;
        try { name = domString(kind); } catch (e) { name = ""; }
        if (name !== "webgl" &&
            name !== "experimental-webgl" &&
            name !== "webgl2") {
          return origGetContext.call(this, kind, attrs);
        }
        var version = name === "webgl2" ? 2 : 1;
        var h = softHandle(this);
        if (!h) return null;
        var existing = webglContexts.get(h);
        if (existing) {
          // WebGL1 owns the canvas; webgl2 is another mode.
          return version === 1 ? existing : null;
        }
        // Attribute validation is the shared shim's
        // (webgl.js registry.webglParseAttrs, same code
        // QuickJS runs); it throws TypeError on a bad
        // dictionary/enum.
        var parsed = registry.webglParseAttrs(attrs);
        parsed.push(version);
        var created = webglDispatch(h, "createContext",
          parsed);
        if (created === "mode") return null;
        if (created !== true) {
          registry.webglCreationError(this,
            version === 2
              ? "WebGL2 is not supported"
              : "WebGL context creation failed");
          return null;
        }
        var canvas = this;
        var context = registry.createWebGlContext(canvas,
          function (op, args) {
            return webglDispatch(h, op, args);
          });
        webglContexts.set(h, context);
        return context;
      });
  }


  Object.defineProperty(globalThis,
    "__plutoResetStageMWebGl", {
      writable: true, configurable: true,
      value: function () { webglContexts.clear(); }
    });
  // REST round R1 final shape pass (ctors defined after the
  // streams part: WebSocket/EventSource/crypto/subtle).
  ["Headers", "Request", "Response", "URL",
   "URLSearchParams", "FormData", "Blob", "File",
   "FileReader", "AbortController", "AbortSignal",
   "XMLHttpRequest", "WebSocket", "EventSource",
   "ReadableStream", "WritableStream", "TransformStream",
   "TextEncoder", "TextDecoder", "Crypto", "SubtleCrypto",
   "CryptoKey", "ReadableStreamDefaultReader",
   "WritableStreamDefaultWriter", "CountQueuingStrategy",
   "ByteLengthQueuingStrategy", "TextEncoderStream",
   "TextDecoderStream"].forEach(function (name) {
    var ctor = globalThis[name];
    if (typeof ctor !== "function" || !ctor.prototype) return;
    try {
      Object.defineProperty(ctor, "prototype", {
        value: ctor.prototype, writable: false,
        enumerable: false, configurable: false
      });
    } catch (e) {}
  });
})();

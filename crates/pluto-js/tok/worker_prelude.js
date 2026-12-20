// Worker / service-worker scope overlay for tok-js child
// realms (tok_worker.rs). The child process installs the
// full DOM prelude first (timers, fetch, crypto, IDB,
// caches, events, clone codec), then evals this overlay,
// then the worker script. The overlay turns the page
// realm into a worker realm: self === globalThis,
// window/document/Worker/storage/history deleted,
// worker location/navigator, message/error listener
// registry, postMessage/close/importScripts over op 1095
// RPC to the parent process, and for service workers
// registration/clients/skipWaiting + ExtendableEvent/
// FetchEvent dispatch with slot polling (the
// SW_SCOPE_SHIM_JS semantics in bindings/
// service_worker.rs, over the prelude's Request/Response/
// Headers instead of the shim's own classes).
//
// Host entry points the child main loop calls (JSON in,
// error-string-or-"" / JSON out):
//   __plutoWorkerHasHandler() -> bool
//   __plutoWorkerDispatchMessage({data, origin})
//   __plutoWorkerDispatchLifecycle({type}) -> slot id
//   __plutoWorkerDispatchFetch({request, clientId}) -> slot
//   __plutoWorkerDispatchSwMessage({clientId, data})
//   __plutoWorkerPollSlot(id) -> JSON string
//   __plutoWorkerOpResult({id, ok, error})
(function () {
  "use strict";
  var config = globalThis.__plutoWorkerConfig || {};
  delete globalThis.__plutoWorkerConfig;
  var isSw = config.kind === "sw";
  var scriptUrl = String(config.url || "about:blank");
  var origin = String(config.origin || "null");
  var scope = String(config.scope || "");
  var encodeClone = globalThis.__plutoEncodeClone;
  var reviveClone = globalThis.__plutoReviveClone;
  var detachTransfers = globalThis.__plutoDetachTransfers;
  var rpcBridge = globalThis.__plutoWorkerRpc;
  var EventCtor = globalThis.Event;
  var MessageEventCtor = globalThis.MessageEvent;
  var ErrorEventCtor = globalThis.ErrorEvent;
  var OrigFetch = globalThis.fetch;
  var OrigRequest = globalThis.Request;
  var OrigResponse = globalThis.Response;

  function domError(name, message) {
    var e = new Error(message);
    e.name = name;
    return e;
  }
  // Sync RPC to the parent (op 1095): payload object ->
  // answer value; a parent {ok:false,name,message} answer
  // throws as that DOMException shape.
  function rpc(kind, payload) {
    var text = rpcBridge(kind, JSON.stringify(payload || {}));
    var answer = text ? JSON.parse(text) : null;
    if (!answer) {
      throw domError("InvalidStateError",
        "worker host unavailable");
    }
    if (answer.ok === false) {
      throw domError(answer.name || "Error",
        answer.message || "worker host operation failed");
    }
    return answer.value;
  }
  function rpcEvent(kind, payload) {
    rpcBridge(kind, JSON.stringify(payload || {}));
  }

  // --- scope identity + page-global removal ---
  function defineGlobal(name, value) {
    try {
      Object.defineProperty(globalThis, name, {
        writable: true, configurable: true,
        enumerable: true, value: value
      });
    } catch (e) {
      try { globalThis[name] = value; } catch (e2) {}
    }
  }
  function deleteGlobal(name) {
    try { delete globalThis[name]; } catch (e) {}
    if (name in globalThis) {
      // Non-configurable page global: shadow it undefined
      // is impossible, so leave it -- the isolation test
      // pins typeof document/window, which are
      // configurable in the prelude.
      try {
        Object.defineProperty(globalThis, name, {
          writable: true, configurable: true,
          value: undefined
        });
      } catch (e) {}
    }
  }
  config.__liveNavigator = globalThis.navigator;
  defineGlobal("self", globalThis);
  [
    "window", "document", "Worker", "SharedWorker",
    "localStorage", "sessionStorage", "history",
    "ServiceWorker", "ServiceWorkerRegistration",
    "ServiceWorkerContainer", "Window", "Document",
    "HTMLElement", "Element", "Node", "customElements",
    "getComputedStyle", "matchMedia", "alert", "confirm",
    "prompt", "open", "close", "postMessage",
    "addEventListener", "removeEventListener",
    "dispatchEvent", "onmessage", "onerror",
    "oninstall", "onactivate", "onfetch",
    "registration", "clients", "skipWaiting",
    "importScripts", "name", "location", "navigator",
    "DedicatedWorkerGlobalScope", "WorkerGlobalScope",
    "ServiceWorkerGlobalScope", "ExtendableEvent",
    "FetchEvent", "ExtendableMessageEvent"
  ].forEach(deleteGlobal);

  // Worker location (bindings/worker.rs install shape):
  // plain parsed parts, href/origin/toString.
  var parsed = null;
  try { parsed = new URL(scriptUrl); } catch (e) {}
  var workerLocation = {
    href: scriptUrl,
    origin: parsed && parsed.origin &&
      parsed.origin !== "null" ? parsed.origin : origin,
    protocol: parsed ? parsed.protocol : "",
    host: parsed ? parsed.host : "",
    hostname: parsed ? parsed.hostname : "",
    port: parsed ? parsed.port : "",
    pathname: parsed ? parsed.pathname : "",
    search: parsed ? parsed.search : "",
    hash: parsed ? parsed.hash : "",
    toString: function () { return scriptUrl; }
  };
  defineGlobal("location", workerLocation);
  if (!isSw) defineGlobal("name", String(config.name || ""));

  // Worker navigator: the prelude navigator minus the
  // page-only containers (serviceWorker above all).
  // userAgent/language/onLine/hardwareConcurrency read
  // the same host state the page reads.
  // Capture the prelude navigator before it was deleted
  // above: its getters read live host state (UA for the
  // script URL, language, online, cores).
  var pageNav = {};
  var liveNavObj = config.__liveNavigator;
  ["userAgent", "language", "languages",
   "hardwareConcurrency", "platform", "vendor", "onLine",
   "storage", "permissions", "locks", "userAgentData",
   "connection", "credentials",
   "scheduling"].forEach(function (key) {
    try {
      if (liveNavObj && liveNavObj[key] !== undefined) {
        pageNav[key] = liveNavObj[key];
      }
    } catch (e) {}
  });
  var workerNavigator = {};
  Object.defineProperty(workerNavigator, Symbol.toStringTag,
    { value: "WorkerNavigator", configurable: true });
  [
    ["userAgent", pageNav.userAgent || ""],
    ["language", pageNav.language || "en-US"],
    ["languages", pageNav.languages || ["en-US"]],
    ["hardwareConcurrency", pageNav.hardwareConcurrency || 4],
    ["platform", pageNav.platform || "Linux x86_64"],
    ["vendor", pageNav.vendor || ""],
    ["onLine", pageNav.onLine !== false],
    ["cookieEnabled", true],
    ["maxTouchPoints", 0],
    ["webdriver", false]
  ].forEach(function (pair) {
    Object.defineProperty(workerNavigator, pair[0], {
      enumerable: true, configurable: true,
      writable: true, value: pair[1]
    });
  });
  // storage/permissions/locks/userAgentData ride the
  // prelude navigator objects when present (same host
  // backends; origin is the script origin in the child).
  // "connection" is in the copy list only for a host
  // that still installs one: Stage 1C hides
  // navigator.connection + NetworkInformation (fake
  // values), so it is normally absent and skipped.
  ["storage", "permissions", "locks", "userAgentData",
   "connection", "credentials",
   "scheduling"].forEach(function (key) {
    if (pageNav[key] !== undefined) {
      Object.defineProperty(workerNavigator, key, {
        enumerable: true, configurable: true,
        writable: true, value: pageNav[key]
      });
    }
  });
  defineGlobal("navigator", workerNavigator);

  // SW slot/op state at IIFE top level (block-declared
  // vars are not reliably captured by the block's
  // function declarations in tok-js).
  var swSlots = new Map();
  var swSlotSeq = 0;
  var swOpSeq = 0;
  var swOpWaiters = {};

  // --- listener registry ---
  var listeners = {}; // type -> [fn]
  var handlers = {}; // type -> fn|null (on* properties)
  function addEventListener(type, fn) {
    if (typeof fn !== "function") return;
    var list = listeners[type] || (listeners[type] = []);
    if (list.indexOf(fn) < 0) list.push(fn);
  }
  function removeEventListener(type, fn) {
    var list = listeners[type];
    if (!list) return;
    var i = list.indexOf(fn);
    if (i >= 0) list.splice(i, 1);
  }
  function hasHandler(type) {
    return typeof handlers[type] === "function" ||
      !!(listeners[type] && listeners[type].length);
  }
  // Dispatch: on* handler first, then listeners in
  // registration order; a throw stops dispatch and
  // propagates to the host (page error event / lifecycle
  // failure), the QuickJS worker dispatch shape.
  function dispatch(type, event) {
    event.target = globalThis;
    event.currentTarget = globalThis;
    var handler = handlers[type];
    if (typeof handler === "function") {
      handler.call(globalThis, event);
    }
    var list = (listeners[type] || []).slice();
    for (var i = 0; i < list.length; i++) {
      list[i].call(globalThis, event);
    }
    return !event.defaultPrevented;
  }
  function handlerProperty(type) {
    Object.defineProperty(globalThis, "on" + type, {
      enumerable: true, configurable: true,
      get: function () { return handlers[type] || null; },
      set: function (fn) {
        handlers[type] =
          typeof fn === "function" ? fn : null;
      }
    });
  }
  defineGlobal("addEventListener", addEventListener);
  defineGlobal("removeEventListener", removeEventListener);
  defineGlobal("dispatchEvent", function (event) {
    if (!event || typeof event.type !== "string") {
      throw new TypeError(
        "dispatchEvent: argument is not an Event");
    }
    return dispatch(event.type, event);
  });
  handlerProperty("message");
  handlerProperty("error");
  handlerProperty("messageerror");
  if (isSw) {
    handlerProperty("install");
    handlerProperty("activate");
    handlerProperty("fetch");
  }

  function illegalCtor(name) {
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    return ctor;
  }
  var WorkerGlobalScopeCtor =
    illegalCtor("WorkerGlobalScope");
  defineGlobal("WorkerGlobalScope", WorkerGlobalScopeCtor);
  if (isSw) {
    defineGlobal("ServiceWorkerGlobalScope",
      illegalCtor("ServiceWorkerGlobalScope"));
  } else {
    defineGlobal("DedicatedWorkerGlobalScope",
      illegalCtor("DedicatedWorkerGlobalScope"));
  }

  // --- fetch: resolve against the worker script URL ---
  // The prelude fetch only accepts absolute / root-relative
  // URLs (page shape); workers resolve relative to the
  // script. The parent executes the real backend
  // (dedicated: tab backend; SW: bypass backend), so
  // CORS/CSP/interception decisions stay parent-side.
  function resolveWorkerUrl(url) {
    return new URL(String(url), scriptUrl).href;
  }
  defineGlobal("fetch", function (input, init) {
    try {
      if (typeof input === "string") {
        return OrigFetch(resolveWorkerUrl(input), init);
      }
      if (input && typeof input.url === "string") {
        var resolved = resolveWorkerUrl(input.url);
        if (resolved === input.url && !init) {
          return OrigFetch(input);
        }
        var merged = {
          method: input.method || "GET",
          headers: input.headers
        };
        if (init) {
          Object.keys(init).forEach(function (k) {
            merged[k] = init[k];
          });
        }
        return OrigFetch(resolved, merged);
      }
    } catch (e) {
      return Promise.reject(
        e instanceof TypeError ? e
          : new TypeError("fetch: invalid URL"));
    }
    return OrigFetch(input, init);
  });
  // Request: resolve relative URLs + carry the SW fetch
  // fields (mode/credentials/destination) as own props.
  var RequestWrapper = function Request(input, init) {
    var url = typeof input === "string"
      ? resolveWorkerUrl(input)
      : input && typeof input.url === "string"
        ? resolveWorkerUrl(input.url) : input;
    var req = new OrigRequest(url, init);
    var fields = {
      mode: (init && init.mode) ||
        (input && input.mode) || "cors",
      credentials: (init && init.credentials) ||
        (input && input.credentials) || "same-origin",
      destination: (input && input.destination) || "",
      referrer: (input && input.referrer) || "",
      cache: (init && init.cache) || "default",
      redirect: (init && init.redirect) || "follow",
      integrity: "",
      keepalive: !!(init && init.keepalive)
    };
    Object.keys(fields).forEach(function (k) {
      try {
        Object.defineProperty(req, k, {
          enumerable: true, configurable: true,
          writable: true, value: fields[k]
        });
      } catch (e) {}
    });
    return req;
  };
  RequestWrapper.prototype = OrigRequest.prototype;
  defineGlobal("Request", RequestWrapper);

  // --- importScripts: sync RPC fetch + indirect eval ---
  var moduleWorker = !!config.module;
  defineGlobal("importScripts", function () {
    if (moduleWorker) {
      throw new TypeError(
        "importScripts is not available in module workers");
    }
    var urls = [];
    for (var i = 0; i < arguments.length; i++) {
      var text = String(arguments[i]);
      try {
        urls.push(new URL(text, scriptUrl).href);
      } catch (e) {
        throw domError("SyntaxError",
          "importScripts: the URL could not be parsed");
      }
    }
    if (!urls.length) return;
    var sources = rpc("importScripts", { urls: urls });
    var indirectEval = eval;
    sources.forEach(function (entry) {
      indirectEval(entry.source);
    });
  });

  if (!isSw) {
    // --- dedicated worker scope ---
    defineGlobal("postMessage", function (data, transfer) {
      var encoded = encodeClone(data);
      detachTransfers(transfer);
      rpcEvent("post", { data: encoded });
    });
    defineGlobal("close", function () {
      rpcEvent("close", {});
    });
  } else {
    // --- service worker scope ---
    function asyncOp(kind) {
      return new Promise(function (resolve, reject) {
        var id = ++swOpSeq;
        swOpWaiters[id] = { resolve: resolve, reject: reject };
        rpcEvent(kind, { id: id });
      });
    }
    var registration = {
      scope: scope,
      installing: null,
      waiting: null,
      active: null,
      onupdatefound: null,
      addEventListener: function () {},
      removeEventListener: function () {},
      update: function () { return asyncOp("regUpdate"); },
      unregister: function () {
        return asyncOp("regUnregister");
      }
    };
    defineGlobal("registration", registration);
    defineGlobal("skipWaiting", function () {
      rpc("skipWaiting", {});
      return Promise.resolve();
    });
    function makeClient(info) {
      if (!info) return null;
      return {
        id: info.id,
        url: info.url,
        type: "window",
        frameType: "top-level",
        focused: false,
        visibilityState: "visible",
        postMessage: function (data, transfer) {
          var encoded = encodeClone(data);
          detachTransfers(transfer);
          rpcEvent("clientPostMessage",
            { clientId: info.id, data: encoded });
        }
      };
    }
    defineGlobal("clients", {
      matchAll: function (options) {
        var include = !!(options &&
          options.includeUncontrolled);
        var list = rpc("clientsMatchAll",
          { includeUncontrolled: include }) || [];
        return Promise.resolve(list.map(makeClient));
      },
      get: function (id) {
        var info = rpc("clientsGet", { clientId: String(id) });
        return Promise.resolve(makeClient(info));
      },
      claim: function () {
        var ok = rpc("clientsClaim", {});
        if (!ok) {
          return Promise.reject(domError("InvalidStateError",
            "clients.claim: no active worker for scope"));
        }
        return Promise.resolve();
      },
      openWindow: function () {
        return Promise.reject(domError("NotSupportedError",
          "clients.openWindow is not supported"));
      }
    });

    // ExtendableEvent / FetchEvent + slots (SW_SCOPE_SHIM
    // semantics): waitUntil/respondWith collect promises;
    // the host polls the slot until settled or timeout.
    function ExtendableEvent(type, init) {
      var event = new EventCtor(type, init);
      Object.setPrototypeOf(event,
        ExtendableEvent.prototype);
      return event;
    }
    ExtendableEvent.prototype = Object.create(
      EventCtor.prototype);
    ExtendableEvent.prototype.constructor = ExtendableEvent;
    function FetchEvent(type, init) {
      var event = new ExtendableEvent(type, init);
      Object.setPrototypeOf(event, FetchEvent.prototype);
      init = init || {};
      event.request = init.request || null;
      event.clientId = init.clientId || "";
      event.resultingClientId =
        init.resultingClientId || "";
      event.preloadResponse = Promise.resolve(undefined);
      event.handled = Promise.resolve(undefined);
      return event;
    }
    FetchEvent.prototype = Object.create(
      ExtendableEvent.prototype);
    FetchEvent.prototype.constructor = FetchEvent;
    defineGlobal("ExtendableEvent", ExtendableEvent);
    defineGlobal("FetchEvent", FetchEvent);
    defineGlobal("ExtendableMessageEvent",
      illegalCtor("ExtendableMessageEvent"));

    function b64ToBytes(text) {
      var binary = atob(text || "");
      var bytes = new Uint8Array(binary.length);
      for (var i = 0; i < binary.length; i++) {
        bytes[i] = binary.charCodeAt(i);
      }
      return bytes;
    }
    function bytesToB64(bytes) {
      var binary = "";
      var chunk = 8192;
      for (var i = 0; i < bytes.length; i += chunk) {
        binary += String.fromCharCode.apply(null,
          Array.prototype.slice.call(bytes, i, i + chunk));
      }
      return btoa(binary);
    }
    function makeSlot(kind) {
      var id = ++swSlotSeq;
      var slot = {
        kind: kind, state: "pending", waits: [],
        pendingWaits: 0, dispatched: false,
        responded: false, response: null, error: null
      };
      swSlots.set(id, slot);
      return { id: id, slot: slot };
    }
    function trackWait(slot, promise) {
      // waitUntil may land in a microtask after dispatch
      // (the host drains microtasks before polling), so
      // count pending waits live instead of snapshotting
      // at dispatch return. First rejection fails the
      // lifecycle slot; fetch waits are tracked only so
      // rejections are not unhandled (shim semantics).
      slot.pendingWaits++;
      Promise.resolve(promise).then(function () {
        slot.pendingWaits--;
      }, function (e) {
        slot.pendingWaits--;
        if (slot.kind === "lifecycle" &&
            slot.state === "pending") {
          slot.state = "error";
          slot.error = e && e.message ? String(e.message)
            : String(e);
        }
      });
    }
    function extendable(type) {
      var made = makeSlot("lifecycle");
      var event = new ExtendableEvent(type);
      event.waitUntil = function (promise) {
        trackWait(made.slot, promise);
      };
      return { id: made.id, slot: made.slot, event: event };
    }
    Object.defineProperties(globalThis, {
      __plutoWorkerDispatchLifecycle: {
        writable: true, configurable: true,
        value: function (payload) {
          var made = extendable(payload.type);
          try {
            dispatch(payload.type, made.event);
          } catch (e) {
            made.slot.state = "error";
            made.slot.error = e && e.message
              ? String(e.message) : String(e);
            made.slot.dispatched = true;
            return made.id;
          }
          made.slot.dispatched = true;
          return made.id;
        }
      },
      __plutoWorkerDispatchFetch: {
        writable: true, configurable: true,
        value: function (payload) {
          var info = payload.request;
          var init = {
            method: info.method,
            headers: info.headers,
            mode: info.mode,
            credentials: info.credentials
          };
          if (info.bodyB64) {
            init.body = b64ToBytes(info.bodyB64);
          }
          var request = new RequestWrapper(info.url, init);
          try {
            Object.defineProperty(request, "destination", {
              enumerable: true, configurable: true,
              writable: true, value: info.destination || ""
            });
          } catch (e) {}
          var made = makeSlot("fetch");
          var event = new FetchEvent("fetch", {
            request: request,
            clientId: payload.clientId || "",
            resultingClientId: payload.clientId || ""
          });
          event.waitUntil = function (promise) {
            trackWait(made.slot, promise);
          };
          event.respondWith = function (response) {
            if (!swSlots.has(made.id)) {
              throw domError("InvalidStateError",
                "respondWith: event is not active");
            }
            if (made.slot.responded) {
              throw domError("InvalidStateError",
                "respondWith called more than once");
            }
            made.slot.responded = true;
            if (made.slot.state === "fallthrough") {
              made.slot.state = "pending";
            }
            Promise.resolve(response).then(function (r) {
              made.slot.response = r;
              made.slot.state = "done";
            }, function (e) {
              made.slot.state = "error";
              made.slot.error = e && e.message
                ? String(e.message) : String(e);
            });
          };
          try {
            dispatch("fetch", event);
          } catch (e) {
            // Handler threw before respondWith: fall
            // through to network (QuickJS sw_main shape);
            // a throw after respondWith keeps the response.
            if (!made.slot.responded) {
              made.slot.state = "fallthrough";
            }
            made.slot.dispatched = true;
            return made.id;
          }
          made.slot.dispatched = true;
          if (!made.slot.responded) {
            made.slot.state = "fallthrough";
          }
          return made.id;
        }
      },
      __plutoWorkerPollSlot: {
        writable: true, configurable: true,
        value: function (id) {
          var slot = swSlots.get(id);
          if (!slot) {
            return JSON.stringify({ state: "error",
              error: "unknown slot" });
          }
          if (slot.state === "pending") {
            if (slot.kind === "lifecycle" &&
                slot.dispatched && slot.pendingWaits === 0) {
              slot.state = "done";
            } else {
              return JSON.stringify({ state: "pending" });
            }
          }
          swSlots.delete(id);
          if (slot.kind === "fetch" &&
              slot.state === "done") {
            var response = slot.response;
            if (!response ||
                typeof response.arrayBuffer !== "function") {
              return JSON.stringify({ state: "error",
                error: "respondWith did not resolve to a " +
                  "Response" });
            }
            // Body bytes cross async: park the slot until
            // arrayBuffer() settles (cache match / fetch
            // responses resolve immediately).
            if (!slot.bodyReady) {
              slot.bodyReady = true;
              swSlots.set(id, slot);
              slot.state = "pending";
              response.arrayBuffer().then(function (buf) {
                slot.bodyB64 = bytesToB64(
                  new Uint8Array(buf));
                slot.state = "done";
              }, function (e) {
                slot.state = "error";
                slot.error = e && e.message
                  ? String(e.message) : String(e);
              });
              return JSON.stringify({ state: "pending" });
            }
            var headers = [];
            if (response.headers &&
                response.headers.forEach) {
              response.headers.forEach(function (v, k) {
                headers.push([k, v]);
              });
            }
            return JSON.stringify({
              state: "done",
              status: response.status,
              statusText: response.statusText || "",
              headers: headers,
              bodyB64: slot.bodyB64 || ""
            });
          }
          return JSON.stringify({
            state: slot.state,
            error: slot.error || ""
          });
        }
      },
      __plutoWorkerOpResult: {
        writable: true, configurable: true,
        value: function (payload) {
          var waiter = swOpWaiters[payload.id];
          if (!waiter) return "";
          delete swOpWaiters[payload.id];
          if (payload.ok) waiter.resolve(payload.value);
          else {
            waiter.reject(domError(
              payload.name || "TypeError",
              payload.message || "operation failed"));
          }
          return "";
        }
      }
    });
  }

  // --- host dispatch entry points (both scopes) ---
  Object.defineProperties(globalThis, {
    __plutoWorkerHasHandler: {
      writable: true, configurable: true,
      value: function () { return hasHandler("message"); }
    },
    __plutoWorkerDispatchMessage: {
      writable: true, configurable: true,
      value: function (payload) {
        try {
          var event = new MessageEventCtor("message");
          event.data = reviveClone(payload.data);
          event.origin = payload.origin || origin;
          event.source = globalThis;
          dispatch("message", event);
          return "";
        } catch (e) {
          return e && e.message ? String(e.message)
            : String(e);
        }
      }
    },
    __plutoWorkerDispatchSwMessage: {
      writable: true, configurable: true,
      value: function (payload) {
        try {
          var event = new MessageEventCtor("message");
          event.data = reviveClone(payload.data);
          event.origin = origin;
          event.source = payload.clientId
            ? makeClientRef(payload.clientId) : null;
          dispatch("message", event);
          return "";
        } catch (e) {
          return e && e.message ? String(e.message)
            : String(e);
        }
      }
    }
  });
  function makeClientRef(id) {
    var info = null;
    try {
      info = rpc("clientsGet", { clientId: String(id) });
    } catch (e) { info = null; }
    return {
      id: id, url: info && info.url ? info.url : "",
      type: "window", frameType: "top-level",
      focused: false, visibilityState: "visible",
      postMessage: function (data, transfer) {
        var encoded = encodeClone(data);
        detachTransfers(transfer);
        rpcEvent("clientPostMessage",
          { clientId: id, data: encoded });
      }
    };
  }

  // Round R5 worker-realm shape (worker_canvas_family.js
  // prelude part 16): DedicatedWorkerGlobalScope /
  // WorkerGlobalScope chain, WorkerNavigator /
  // WorkerLocation adoption, page-only canvas globals
  // removed. Performance/console/MessageEvent were
  // already shaped in the page phase.
  if (typeof globalThis.__plutoWorkerCanvasApply ===
      "function") {
    globalThis.__plutoWorkerCanvasApply();
  }
  // Round RT2 WinterTC tail (wintertc_family.js prelude
  // part 17): re-apply handler props/reportError over the
  // worker registry installed above (onerror stays the
  // overlay's listener-backed accessor).
  if (typeof globalThis.__plutoWintertcApply ===
      "function") {
    globalThis.__plutoWintertcApply();
  }
  // Round R6 WebAudio (webaudio_family.js prelude
  // part 19): AudioContext is Window-only; the worker
  // realm keeps OfflineAudioContext + the node family.
  if (typeof globalThis.__plutoWebAudioApplyWorker ===
      "function") {
    globalThis.__plutoWebAudioApplyWorker();
  }
  // Round R7 Selection/Range/DataTransfer/clipboard
  // (selection_family.js prelude part 20): the whole
  // family is Window-only.
  if (typeof globalThis.__plutoSelectionApplyWorker ===
      "function") {
    globalThis.__plutoSelectionApplyWorker();
  }
  // Round R8 Animation/WAAPI (animation_family.js
  // prelude part 21): the whole family is Window-only.
  if (typeof globalThis.__plutoAnimationApplyWorker ===
      "function") {
    globalThis.__plutoAnimationApplyWorker();
  }
  // Round R10 ServiceWorker/Cache
  // (service_worker_family.js prelude part 22): adopt
  // registration/clients/caches + event shape in the
  // SW realm; dedicated workers keep caches + the
  // fetch classes and drop the SW-only surface.
  if (typeof globalThis.__plutoSwFamilyApplyWorker ===
      "function") {
    globalThis.__plutoSwFamilyApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R11 Media + components
  // (media_components_family.js prelude part 23): the
  // whole family is Window-only.
  if (typeof globalThis
        .__plutoMediaComponentsApplyWorker ===
      "function") {
    globalThis.__plutoMediaComponentsApplyWorker();
  }
  // Round R12 Permissions + devices
  // (permissions_devices_family.js prelude part 24):
  // worker subset stays (Permissions/PermissionStatus,
  // NavigatorUAData, credentials shape; Notification
  // in the SW realm only), the Window-only device
  // family leaves, and the worker navigator is shaped
  // on WorkerNavigator.prototype. Stage 1C:
  // NetworkInformation + navigator.connection/
  // deviceMemory are hidden in every realm (fake
  // values), not part of the worker subset.
  if (typeof globalThis
        .__plutoPermissionsDevicesApplyWorker ===
      "function") {
    globalThis.__plutoPermissionsDevicesApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R13 WebRTC (webrtc_family.js prelude part
  // 25): the whole family is Window-only.
  if (typeof globalThis.__plutoWebRtcApplyWorker ===
      "function") {
    globalThis.__plutoWebRtcApplyWorker();
  }
  // Round R15 WebGL (webgl.js prelude part 8):
  // Window-only until OffscreenCanvas (R16).
  if (typeof globalThis.__plutoWebGlApplyWorker ===
      "function") {
    globalThis.__plutoWebGlApplyWorker();
  }
  // Round R16 File/payment/identity/speech
  // (file_payment_family.js prelude part 27): OPFS,
  // OffscreenCanvas and ImageBitmap stay in workers
  // (sync access handles become available); pickers,
  // PaymentRequest and speech leave.
  if (typeof globalThis
        .__plutoFilePaymentApplyWorker ===
      "function") {
    globalThis.__plutoFilePaymentApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R17 long tail (tail_family.js prelude parts
  // 29/30/31): Window-only surface leaves, dedicated
  // workers gain FileReaderSync, navigator locks/
  // scheduling singletons rebind to the worker
  // navigator prototype. Stage 1C: navigator.gpu +
  // GPU* names are hidden in every realm (no adapter
  // host) — there is no gpu singleton to rebind.
  if (typeof globalThis.__plutoTailApplyWorker ===
      "function") {
    globalThis.__plutoTailApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R18 CSS Typed OM (typed_om_family.js
  // prelude parts 32/33/34): style maps, worklets and
  // the CSSOM rule tail leave; numeric/transform
  // values and the CSS namespace stay.
  if (typeof globalThis.__plutoTypedOmApplyWorker ===
      "function") {
    globalThis.__plutoTypedOmApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R19 WebCodecs (webcodecs_family.js prelude
  // parts 35/36/37): exposed in workers too, the
  // shaping is a no-op kept for symmetry.
  if (typeof globalThis
        .__plutoWebCodecsApplyWorker ===
      "function") {
    globalThis.__plutoWebCodecsApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R20 Devices (devices_family.js prelude
  // parts 38/39/40): Window-only device surface
  // leaves; WebNN stays in dedicated workers
  // (navigator.ml rebinds), leaves in SW.
  if (typeof globalThis
        .__plutoDevicesApplyWorker ===
      "function") {
    globalThis.__plutoDevicesApplyWorker(
      isSw ? "sw" : "worker");
  }
  // Round R21 Popover/dialog + FileSystemObserver +
  // SAB/Atomics (popover_fsobs_family.js prelude
  // parts 41/42/43/44/45): Window-only surface
  // leaves; FileSystemObserver and structuredClone
  // stay in dedicated workers, FileSystemObserver
  // leaves in SW. Stage 1C: SharedArrayBuffer/Atomics
  // stay hidden while !crossOriginIsolated (no
  // COOP/COEP enforcement), workers included.
  if (typeof globalThis
        .__plutoPopoverFsobsApplyWorker ===
      "function") {
    globalThis.__plutoPopoverFsobsApplyWorker(
      isSw ? "sw" : "worker");
  }
  // The R5 shape deletes Headers/Request/Response in
  // dedicated workers and the R10 family restores the
  // captured page-phase classes; Request must stay the
  // overlay wrapper so relative URLs resolve against
  // the worker script, not the (absent) document. Same
  // in the SW realm, where the family reshapes the
  // captured Request in place.
  Object.defineProperty(globalThis, "Request", {
    value: RequestWrapper, writable: true,
    configurable: true, enumerable: false
  });
})();

// Media + components family (round R11, Erin
// 2026-12-18 "continue to do rounds and rounds of js
// api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — HTMLMediaElement 59, ShadowRoot
// 60, CustomElementRegistry 61, Screen 62,
// MediaSession 87, MSE 96).
//
// ONE implementation, run verbatim in both engines
// (the xml/dom_core/css_obs/worker_canvas/wintertc/
// wasm/webaudio/selection/animation/service-worker
// precedent): QuickJS installs it after
// service_worker_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// part 23 (build.rs), and the tok worker overlay
// re-invokes __plutoMediaComponentsApplyWorker after
// turning the page realm into a worker realm (the
// whole family is Window-only).
//
// What already existed: the real media core —
// QuickJS bindings/media.rs + bindings/mse.rs/mse.js,
// tok-js dom_prelude media/MSE sections over host ops
// 1086/1099, both driving the same pluto-media
// MediaSession/MseState (real decode, resource
// selection, MSE append) — plus shadow DOM / custom
// elements (QuickJS dom.rs + custom_elements.rs,
// tok prelude twins), Screen/ScreenOrientation shape
// from css_obs_family.js (R4), and attachInternals
// from api178.js. Shape was divergent or missing:
// no TimeRanges/TextTrack/TextTrackList/
// TextTrackCue/VTTCue/MediaError/MediaSession/
// MediaMetadata/MediaStream/MediaStreamTrack/
// TrackEvent/AudioTrack/VideoTrack(+Lists)/
// RemotePlayback constructors at all (buffered/
// seekable/textTracks/error were plain objects or
// Arrays, source-buffer track lists plain objects),
// no media constants, no playbackRate/
// defaultPlaybackRate/played/crossOrigin/
// disableRemotePlayback/remote/addTextTrack/
// fastSeek, HTMLTrackElement had no members,
// ctor chains were wrong (HTMLVideoElement did not
// inherit HTMLMediaElement, ShadowRoot did not
// inherit DocumentFragment, MediaSource/
// SourceBuffer/ScreenOrientation did not inherit
// EventTarget, tok HTMLMediaElement.prototype did
// not inherit HTMLElement.prototype), method names
// were empty in QuickJS, brand checks returned
// defaults or leaked engine TypeErrors, the
// registry tagged [object Object], Screen getters
// answered on any receiver, and play() threw a
// synchronous ReferenceError instead of rejecting
// (fixed in the native layers this round, with
// loadstart/emptied + NETWORK_LOADING/IDLE honesty
// and on-demand state for detached elements).
//
// This family is the shape + missing-surface layer
// over that core, identical in both engines: it
// captures the native media/MSE/shadow/slot/screen
// descriptors and re-installs them validated, in
// spec order, with WebIDL conversions, brand
// errors, constants, and handler accessors; the
// host session stays authoritative for decode,
// clock, buffered ranges and MSE state. Text
// tracks merge three sources into one
// TextTrackList: host-parsed <track> cues (native
// plain track data converted to TextTrack/VTTCue
// instances, identity-cached), <track> children
// not yet parsed by the host, and addTextTrack()
// tracks; cuechange/enter/exit are evaluated on
// seeked/timeupdate against the element clock.
// played ranges are observed from play/pause/
// ended/seeking events. play() during loading (or
// preload="none") now waits for canplay instead of
// rejecting NotSupportedError, and pause()/load()
// interrupt a pending play with AbortError, per
// spec.
//
// Honest partials: no media-keys/OS integration
// behind MediaSession yet (Stage 5b: handlers are
// invoked through the __plutoMediaSessionDispatch seam
// with spec default actions on the last media element;
// the shell has no media-key source to call it from, so
// OS keys remain unwired — stated, not faked);
// MediaStream is a real track container but no
// capture source exists yet (getUserMedia is R12,
// WebRTC R13), so MediaStreamTrack instances are
// unreachable and srcObject=MediaStream renders
// nothing (readyState stays HAVE_NOTHING, play()
// rejects NotSupportedError); playbackRate is
// validated/stored and ratechange fires, but the
// host clock does not yet scale by it;
// requestPictureInPicture rejects
// NotSupportedError (no PiP window) and
// getVideoPlaybackQuality reports zeroed counters
// (host does not count dropped frames for JS);
// cue rendering is still not painted (cues are
// data + events only, as before); track mode
// changes on host-parsed tracks are JS-side only;
// slotchange is not fired by the host assignment
// engine; ShadowRoot elementFromPoint falls back
// to the document hit test in tok-js (no shadow
// hit-test op) and styleSheets reads empty;
// form-associated internals store value/validity
// but do not yet participate in form submission;
// customized built-in elements (extends) still
// throw NotSupportedError; MediaSource subclassing
// loses the host slot (native ctor return-override).
(function () {
  "use strict";
  var G = globalThis;

  var WINDOW_ONLY = ["TimeRanges", "MediaError",
    "TextTrack", "TextTrackList", "TextTrackCue",
    "TextTrackCueList", "VTTCue", "TrackEvent",
    "AudioTrack", "VideoTrack", "AudioTrackList",
    "VideoTrackList", "MediaSession", "MediaMetadata",
    "MediaStream", "MediaStreamTrack",
    "MediaStreamTrackEvent", "RemotePlayback"];
  function applyWorker() {
    WINDOW_ONLY.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
    try {
      if (G.navigator &&
          Object.prototype.hasOwnProperty.call(
            G.navigator, "mediaSession")) {
        delete G.navigator.mediaSession;
      }
    } catch (e) { /* locked */ }
  }
  Object.defineProperty(G,
    "__plutoMediaComponentsApplyWorker", {
      value: applyWorker, writable: true,
      configurable: true
    });
  // NB: do not touch G.document here — in QuickJS the
  // document global getter throws before a host is
  // attached at install time.
  if (typeof G.HTMLMediaElement !== "function" ||
      typeof G.Node !== "function" ||
      typeof G.Element !== "function") {
    applyWorker();
    return;
  }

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
  function isIndex(prop) {
    if (typeof prop !== "string" || prop === "") {
      return false;
    }
    var n = Number(prop);
    return String(n) === prop && n >= 0 &&
      Math.floor(n) === n && n < 4294967295;
  }
  function makeListProxy(proto, itemsFn, slots) {
    var target = Object.create(proto);
    var isNodeList = typeof G.NodeList === "function" &&
      proto === G.NodeList.prototype;
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        // Length must not fall through to a foreign
        // proto getter (dom_core NodeList length reads
        // collectionItems(this), which recurses on a
        // proxy it does not own).
        if (prop === "length") return itemsFn().length;
        if (isNodeList && prop === "item") {
          return function (index) {
            var list = itemsFn();
            var i = Number(index) >>> 0;
            return i < list.length ? list[i] : null;
          };
        }
        if (isNodeList && (prop === "forEach" ||
            prop === "entries" || prop === "keys" ||
            prop === "values" ||
            prop === Symbol.iterator)) {
          return function (callback, thisArg) {
            var list = itemsFn();
            if (prop === "forEach") {
              for (var i = 0; i < list.length; i++) {
                callback.call(thisArg, list[i], i, proxy);
              }
              return undefined;
            }
            var index = 0;
            var iterator = {
              next: function () {
                if (index >= list.length) {
                  return { value: undefined, done: true };
                }
                var i = index++;
                return {
                  value: prop === "keys" ? i
                    : prop === "entries" ? [i, list[i]]
                    : list[i],
                  done: false
                };
              }
            };
            iterator[Symbol.iterator] = function () {
              return this;
            };
            return iterator;
          };
        }
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var idx = Number(prop);
          return idx < list.length ? list[idx] : undefined;
        }
        return Reflect.get(t, prop, receiver);
      },
      has: function (t, prop) {
        if (prop === "length") return true;
        if (typeof prop === "string" && isIndex(prop)) {
          return Number(prop) < itemsFn().length;
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = itemsFn().map(function (_v, i) {
          return String(i);
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var idx = Number(prop);
          if (idx < list.length) {
            return { value: list[idx], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    slots.set(proxy, itemsFn);
    slots.set(target, itemsFn);
    return proxy;
  }
  // Own listener plumbing for family-owned EventTarget
  // interfaces (animation/webaudio precedent: plain
  // objects are not native EventTargets in QuickJS,
  // and subclass `this` is not minted either).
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
  function queueEvent(obj, slot, type) {
    var ev = new G.Event(type);
    fireEvent(obj, slot, ev);
    return ev;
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
  var EventTargetProto =
    typeof G.EventTarget === "function"
      ? G.EventTarget.prototype : Object.prototype;

  // ---------- TimeRanges / MediaError ----------
  var timeRangeSlots = new WeakMap();
  var TimeRangesProto = Object.create(Object.prototype);
  var TimeRangesCtor =
    illegalCtor("TimeRanges", TimeRangesProto);
  var timeRangeSlot = slotGetter(timeRangeSlots,
    "TimeRanges");
  defGetter(TimeRangesProto, "length", function () {
    return timeRangeSlot(this, "length").ranges.length;
  });
  ["start", "end"].forEach(function (name) {
    defMethod(TimeRangesProto, name, function (index) {
      var slot = timeRangeSlot(this, name);
      var i = toUint32(index);
      if (i >= slot.ranges.length) {
        throw domError("IndexSizeError",
          "index out of range");
      }
      return slot.ranges[i][name === "start" ? 0 : 1];
    }, 1);
  });
  finishCtor(TimeRangesCtor, "TimeRanges", 0,
    TimeRangesProto);
  defGlobal("TimeRanges", TimeRangesCtor);
  function makeTimeRanges(ranges) {
    var obj = Object.create(TimeRangesProto);
    var clean = [];
    (ranges || []).forEach(function (r) {
      if (r && isFinite(r[0]) && r[1] >= r[0]) {
        clean.push([r[0], r[1]]);
      } else if (r && r[1] === Infinity) {
        clean.push([r[0], Infinity]);
      }
    });
    clean.sort(function (a, b) { return a[0] - b[0]; });
    timeRangeSlots.set(obj, { ranges: clean });
    return obj;
  }
  // Native plain {length,start,end} -> ranges array.
  function rangesOfPlain(plain) {
    var out = [];
    if (!plain || typeof plain !== "object") return out;
    var len = plain.length || 0;
    for (var i = 0; i < len; i++) {
      try {
        out.push([plain.start(i), plain.end(i)]);
      } catch (e) { /* skip */ }
    }
    return out;
  }

  var mediaErrorSlots = new WeakMap();
  var MediaErrorProto = Object.create(Object.prototype);
  var MediaErrorCtor =
    illegalCtor("MediaError", MediaErrorProto);
  var mediaErrorSlot = slotGetter(mediaErrorSlots,
    "MediaError");
  defGetter(MediaErrorProto, "code", function () {
    return mediaErrorSlot(this, "code").code;
  });
  defGetter(MediaErrorProto, "message", function () {
    return mediaErrorSlot(this, "message").message;
  });
  finishCtor(MediaErrorCtor, "MediaError", 0,
    MediaErrorProto);
  [["MEDIA_ERR_ABORTED", 1], ["MEDIA_ERR_NETWORK", 2],
   ["MEDIA_ERR_DECODE", 3],
   ["MEDIA_ERR_SRC_NOT_SUPPORTED", 4]
  ].forEach(function (pair) {
    defConst(MediaErrorCtor, pair[0], pair[1]);
    defConst(MediaErrorProto, pair[0], pair[1]);
  });
  defGlobal("MediaError", MediaErrorCtor);
  function makeMediaError(code, message) {
    var obj = Object.create(MediaErrorProto);
    mediaErrorSlots.set(obj, {
      code: code, message: message || ""
    });
    return obj;
  }

  // ---------- TextTrackCue / VTTCue ----------
  var cueSlots = new WeakMap();
  var TextTrackCueProto = Object.create(EventTargetProto);
  var TextTrackCueCtor =
    illegalCtor("TextTrackCue", TextTrackCueProto);
  var cueSlot = slotGetter(cueSlots, "TextTrackCue");
  defGetter(TextTrackCueProto, "track", function () {
    return cueSlot(this, "track").track;
  });
  ["startTime", "endTime"].forEach(function (name) {
    defAccessor(TextTrackCueProto, name,
      function () { return cueSlot(this, name)[name]; },
      function (value) {
        cueSlot(this, name)[name] = toDouble(value);
      });
  });
  defAccessor(TextTrackCueProto, "pauseOnExit",
    function () {
      return cueSlot(this, "pauseOnExit").pauseOnExit;
    },
    function (value) {
      cueSlot(this, "pauseOnExit").pauseOnExit = !!value;
    });
  defAccessor(TextTrackCueProto, "id",
    function () { return cueSlot(this, "id").id; },
    function (value) {
      cueSlot(this, "id").id = domString(value);
    });
  defHandler(TextTrackCueProto, cueSlot, "onenter");
  defHandler(TextTrackCueProto, cueSlot, "onexit");
  defEventMethods(TextTrackCueProto, "TextTrackCue",
    cueSlot);
  finishCtor(TextTrackCueCtor, "TextTrackCue", 0,
    TextTrackCueProto);
  Object.setPrototypeOf(TextTrackCueCtor, G.EventTarget);
  defGlobal("TextTrackCue", TextTrackCueCtor);

  var VTTCueProto = Object.create(TextTrackCueProto);
  var VTTCueCtor = function VTTCue(startTime, endTime,
                                   text) {
    requireNew(this, VTTCueCtor, "VTTCue");
    if (arguments.length < 3) {
      throw new TypeError("Failed to construct " +
        "'VTTCue': 3 arguments required, but only " +
        arguments.length + " present.");
    }
    cueSlots.set(this, newSlot({
      track: null,
      startTime: toDouble(startTime),
      endTime: toDouble(endTime),
      pauseOnExit: false, id: "",
      text: domString(text),
      region: null, vertical: "", snapToLines: true,
      line: "auto", lineAlign: "start",
      position: "auto", positionAlign: "auto",
      size: 100, align: "center", active: false
    }));
    return this;
  };
  var vttSlot = slotGetter(cueSlots, "VTTCue");
  defAccessor(VTTCueProto, "region",
    function () { return vttSlot(this, "region").region; },
    function (value) {
      vttSlot(this, "region").region =
        value === null || value === undefined
          ? null : value;
    });
  defAccessor(VTTCueProto, "vertical",
    function () {
      return vttSlot(this, "vertical").vertical;
    },
    function (value) {
      var v = domString(value);
      if (v !== "" && v !== "rl" && v !== "lr") {
        throw new TypeError("VTTCue.vertical: '" + v +
          "' is not a valid enum value");
      }
      vttSlot(this, "vertical").vertical = v;
    });
  defAccessor(VTTCueProto, "snapToLines",
    function () {
      return vttSlot(this, "snapToLines").snapToLines;
    },
    function (value) {
      vttSlot(this, "snapToLines").snapToLines = !!value;
    });
  defAccessor(VTTCueProto, "line",
    function () { return vttSlot(this, "line").line; },
    function (value) {
      var slot = vttSlot(this, "line");
      if (typeof value === "string" &&
          value === "auto") {
        slot.line = "auto";
      } else {
        slot.line = toDouble(value);
      }
    });
  [["lineAlign", ["start", "center", "end"]],
   ["positionAlign",
    ["line-left", "center", "line-right", "auto"]],
   ["align", ["start", "center", "end", "left", "right"]]
  ].forEach(function (pair) {
    var name = pair[0], allowed = pair[1];
    defAccessor(VTTCueProto, name,
      function () { return vttSlot(this, name)[name]; },
      function (value) {
        var v = domString(value);
        if (allowed.indexOf(v) < 0) {
          throw new TypeError("VTTCue." + name + ": '" +
            v + "' is not a valid enum value");
        }
        vttSlot(this, name)[name] = v;
      });
  });
  defAccessor(VTTCueProto, "position",
    function () {
      return vttSlot(this, "position").position;
    },
    function (value) {
      var slot = vttSlot(this, "position");
      if (typeof value === "string" &&
          value === "auto") {
        slot.position = "auto";
      } else {
        slot.position = toDouble(value);
      }
    });
  defAccessor(VTTCueProto, "size",
    function () { return vttSlot(this, "size").size; },
    function (value) {
      vttSlot(this, "size").size = toDouble(value);
    });
  defAccessor(VTTCueProto, "text",
    function () { return vttSlot(this, "text").text; },
    function (value) {
      vttSlot(this, "text").text = domString(value);
    });
  defMethod(VTTCueProto, "getCueAsHTML", function () {
    var slot = vttSlot(this, "getCueAsHTML");
    var doc = null;
    try { doc = G.document; } catch (e) { doc = null; }
    if (doc && typeof doc.createDocumentFragment ===
        "function") {
      var frag = doc.createDocumentFragment();
      // Cue text is WebVTT markup; rendering it as
      // parsed HTML is the deferred cue-display work,
      // so the fragment carries the text node only.
      frag.appendChild(doc.createTextNode(slot.text));
      return frag;
    }
    return null;
  }, 0);
  finishCtor(VTTCueCtor, "VTTCue", 3, VTTCueProto);
  Object.setPrototypeOf(VTTCueCtor, TextTrackCueCtor);
  defGlobal("VTTCue", VTTCueCtor);
  function makeCue(start, end, text, id) {
    var cue = Object.create(VTTCueProto);
    cueSlots.set(cue, newSlot({
      track: null, startTime: start, endTime: end,
      pauseOnExit: false, id: id || "", text: text,
      region: null, vertical: "", snapToLines: true,
      line: "auto", lineAlign: "start",
      position: "auto", positionAlign: "auto",
      size: 100, align: "center", active: false
    }));
    return cue;
  }

  // ---------- TextTrackCueList ----------
  var cueListSlots = new WeakMap();
  var TextTrackCueListProto =
    Object.create(Object.prototype);
  var TextTrackCueListCtor = illegalCtor(
    "TextTrackCueList", TextTrackCueListProto);
  function cueListItems(obj, member) {
    var fn = cueListSlots.get(obj);
    if (!fn) throw brandError("TextTrackCueList", member);
    return fn();
  }
  defGetter(TextTrackCueListProto, "length",
    function () {
      return cueListItems(this, "length").length;
    });
  defMethod(TextTrackCueListProto, "getCueById",
    function (id) {
      var wanted = domString(id);
      var items = cueListItems(this, "getCueById");
      for (var i = 0; i < items.length; i++) {
        var slot = cueSlots.get(items[i]);
        if (slot && slot.id === wanted) return items[i];
      }
      return null;
    }, 1);
  finishCtor(TextTrackCueListCtor, "TextTrackCueList", 0,
    TextTrackCueListProto);
  fixHasInstance(TextTrackCueListCtor);
  defGlobal("TextTrackCueList", TextTrackCueListCtor);
  function makeCueList(itemsFn) {
    return makeListProxy(TextTrackCueListProto, itemsFn,
      cueListSlots);
  }

  // ---------- TextTrack ----------
  var TRACK_KINDS = ["subtitles", "captions",
    "descriptions", "chapters", "metadata"];
  var trackSlots = new WeakMap();
  var TextTrackProto = Object.create(EventTargetProto);
  var TextTrackCtor =
    illegalCtor("TextTrack", TextTrackProto);
  var trackSlot = slotGetter(trackSlots, "TextTrack");
  ["kind", "label", "language", "id",
   "inBandMetadataTrackDispatchType"].forEach(
    function (name) {
      defGetter(TextTrackProto, name, function () {
        return trackSlot(this, name)[name];
      });
    });
  defAccessor(TextTrackProto, "mode",
    function () { return trackSlot(this, "mode").mode; },
    function (value) {
      var slot = trackSlot(this, "mode");
      var v = domString(value);
      if (v !== "disabled" && v !== "hidden" &&
          v !== "showing") {
        throw new TypeError("TextTrack.mode: '" + v +
          "' is not a valid enum value");
      }
      var old = slot.mode;
      slot.mode = v;
      if (old !== v && slot.onModeChange) {
        slot.onModeChange(this);
      }
    });
  defGetter(TextTrackProto, "cues", function () {
    var slot = trackSlot(this, "cues");
    if (slot.mode === "disabled") return null;
    var self = this;
    return makeCueList(function () {
      return trackSlot(self, "cues").cues.slice();
    });
  });
  defGetter(TextTrackProto, "activeCues", function () {
    var slot = trackSlot(this, "activeCues");
    if (slot.mode === "disabled") return null;
    var self = this;
    return makeCueList(function () {
      var s = trackSlot(self, "activeCues");
      var now = s.element
        ? mediaCurrentTime(s.element) : 0;
      return s.cues.filter(function (cue) {
        var cs = cueSlots.get(cue);
        return cs && cs.startTime <= now &&
          now < cs.endTime;
      });
    });
  });
  defMethod(TextTrackProto, "addCue", function (cue) {
    var slot = trackSlot(this, "addCue");
    var cs = cue && cueSlots.get(cue);
    if (!cs) {
      throw new TypeError("TextTrack.addCue: " +
        "argument is not a TextTrackCue");
    }
    if (cs.track && cs.track !== this) {
      var other = trackSlots.get(cs.track);
      if (other) {
        other.cues = other.cues.filter(function (c) {
          return c !== cue;
        });
      }
    }
    cs.track = this;
    if (slot.element) {
      var elSlot = mediaSlots.get(slot.element);
      if (elSlot) {
        if (!elSlot.jsCueSet) elSlot.jsCueSet = new Set();
        elSlot.jsCueSet.add(cue);
      }
    }
    if (slot.cues.indexOf(cue) < 0) {
      slot.cues.push(cue);
      slot.cues.sort(function (a, b) {
        return cueSlots.get(a).startTime -
          cueSlots.get(b).startTime;
      });
    }
    return undefined;
  }, 1);
  defMethod(TextTrackProto, "removeCue", function (cue) {
    var slot = trackSlot(this, "removeCue");
    var cs = cue && cueSlots.get(cue);
    if (!cs || cs.track !== this) {
      throw domError("NotFoundError",
        "cue is not in this track");
    }
    slot.cues = slot.cues.filter(function (c) {
      return c !== cue;
    });
    cs.track = null;
    cs.active = false;
    return undefined;
  }, 1);
  defHandler(TextTrackProto, trackSlot, "oncuechange");
  defEventMethods(TextTrackProto, "TextTrack", trackSlot);
  finishCtor(TextTrackCtor, "TextTrack", 0,
    TextTrackProto);
  Object.setPrototypeOf(TextTrackCtor, G.EventTarget);
  defGlobal("TextTrack", TextTrackCtor);
  function makeTextTrack(kind, label, language, mode) {
    var track = Object.create(TextTrackProto);
    trackSlots.set(track, newSlot({
      kind: kind, label: label || "",
      language: language || "", id: "",
      inBandMetadataTrackDispatchType: "",
      mode: mode || "hidden", cues: [], element: null,
      onModeChange: null, activeIds: ""
    }));
    return track;
  }

  // ---------- track lists (text/audio/video) ----------
  function defineTrackList(name, withGetById) {
    var slots = new WeakMap();
    var proto = Object.create(EventTargetProto);
    var ctor = illegalCtor(name, proto);
    var slotFn = slotGetter(slots, name);
    defGetter(proto, "length", function () {
      return slotFn(this, "length").itemsFn().length;
    });
    if (withGetById) {
      defMethod(proto, "getTrackById", function (id) {
        var wanted = domString(id);
        var items = slotFn(this, "getTrackById")
          .itemsFn();
        for (var i = 0; i < items.length; i++) {
          var s = trackSlots.get(items[i]) ||
            avTrackSlots.get(items[i]);
          if (s && s.id === wanted) return items[i];
        }
        return null;
      }, 1);
    }
    defHandler(proto, slotFn, "onchange");
    defHandler(proto, slotFn, "onaddtrack");
    defHandler(proto, slotFn, "onremovetrack");
    defEventMethods(proto, name, slotFn);
    finishCtor(ctor, name, 0, proto);
    Object.setPrototypeOf(ctor, G.EventTarget);
    fixHasInstance(ctor);
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor, slots: slots,
      make: function (itemsFn) {
        var list = makeListProxy(proto, function () {
          return slots.get(list).itemsFn();
        }, new WeakMap());
        slots.set(list, newSlot({ itemsFn: itemsFn }));
        // makeListProxy's own slot map is unused here;
        // indexed access reads through the closure.
        return list;
      }
    };
  }
  var TextTrackListFamily =
    defineTrackList("TextTrackList", true);
  var AudioTrackListFamily =
    defineTrackList("AudioTrackList", true);
  var VideoTrackListFamily =
    defineTrackList("VideoTrackList", true);

  // ---------- AudioTrack / VideoTrack ----------
  var avTrackSlots = new WeakMap();
  function defineAvTrack(name, stateProp) {
    var proto = Object.create(Object.prototype);
    var ctor = illegalCtor(name, proto);
    var slotFn = slotGetter(avTrackSlots, name);
    ["id", "kind", "label", "language"].forEach(
      function (prop) {
        defGetter(proto, prop, function () {
          return slotFn(this, prop)[prop];
        });
      });
    defAccessor(proto, stateProp,
      function () {
        return slotFn(this, stateProp)[stateProp];
      },
      function (value) {
        var slot = slotFn(this, stateProp);
        var old = slot[stateProp];
        slot[stateProp] = !!value;
        if (old !== slot[stateProp] && slot.onChange) {
          slot.onChange();
        }
      });
    finishCtor(ctor, name, 0, proto);
    defGlobal(name, ctor);
    return proto;
  }
  var AudioTrackProto = defineAvTrack("AudioTrack",
    "enabled");
  var VideoTrackProto = defineAvTrack("VideoTrack",
    "selected");
  function makeAvTrack(proto, plain, stateProp) {
    var track = Object.create(proto);
    var slot = {
      id: plain.id !== undefined ? String(plain.id) : "",
      kind: plain.kind || "main",
      label: plain.label || "",
      language: plain.language || "",
      onChange: null
    };
    slot[stateProp] = plain[stateProp] !== false;
    avTrackSlots.set(track, slot);
    return track;
  }

  // ---------- TrackEvent ----------
  var trackEventSlots = new WeakMap();
  var TrackEventProto = Object.create(G.Event.prototype);
  var TrackEventCtor = function TrackEvent(type, init) {
    requireNew(this, TrackEventCtor, "TrackEvent");
    if (arguments.length < 1) {
      throw new TypeError("Failed to construct " +
        "'TrackEvent': 1 argument required, but " +
        "only 0 present.");
    }
    var ev = new G.Event(domString(type), init || {});
    Object.setPrototypeOf(ev, TrackEventProto);
    trackEventSlots.set(ev, {
      track: init && init.track ? init.track : null
    });
    // Subclass `this` (tok derived ctors ignore the
    // return override): mirror the slot onto it.
    if (this !== ev) {
      trackEventSlots.set(this, trackEventSlots.get(ev));
      try {
        Object.defineProperty(this, "type",
          { value: ev.type, configurable: true });
      } catch (e) {}
      return this;
    }
    return ev;
  };
  defGetter(TrackEventProto, "track", function () {
    var slot = trackEventSlots.get(this);
    if (!slot) throw brandError("TrackEvent", "track");
    return slot.track;
  });
  finishCtor(TrackEventCtor, "TrackEvent", 1,
    TrackEventProto);
  Object.setPrototypeOf(TrackEventCtor, G.Event);
  defGlobal("TrackEvent", TrackEventCtor);
  function makeTrackEvent(type, track) {
    var ev = new G.Event(type);
    Object.setPrototypeOf(ev, TrackEventProto);
    trackEventSlots.set(ev, { track: track });
    return ev;
  }

  // ---------- MediaMetadata / MediaSession ----------
  var metadataSlots = new WeakMap();
  var MediaMetadataProto = Object.create(Object.prototype);
  function artworkOf(value) {
    if (value === undefined || value === null) return [];
    if (typeof value !== "object" ||
        typeof value.length !== "number") {
      throw new TypeError("MediaMetadata artwork: " +
        "not a sequence");
    }
    var out = [];
    for (var i = 0; i < value.length; i++) {
      var img = value[i];
      if (!img || typeof img !== "object" ||
          img.src === undefined) {
        throw new TypeError("MediaMetadata artwork: " +
          "MediaImage.src is required");
      }
      out.push(Object.freeze({
        src: domString(img.src),
        sizes: img.sizes === undefined
          ? "" : domString(img.sizes),
        type: img.type === undefined
          ? "" : domString(img.type)
      }));
    }
    return Object.freeze(out);
  }
  var MediaMetadataCtor = function MediaMetadata(init) {
    requireNew(this, MediaMetadataCtor, "MediaMetadata");
    init = init || {};
    if (typeof init !== "object") {
      throw new TypeError("Failed to construct " +
        "'MediaMetadata': parameter 1 is not of " +
        "type 'MediaMetadataInit'.");
    }
    metadataSlots.set(this, {
      title: init.title === undefined
        ? "" : domString(init.title),
      artist: init.artist === undefined
        ? "" : domString(init.artist),
      album: init.album === undefined
        ? "" : domString(init.album),
      artwork: artworkOf(init.artwork)
    });
    return this;
  };
  var metadataSlot = slotGetter(metadataSlots,
    "MediaMetadata");
  ["title", "artist", "album"].forEach(function (name) {
    defAccessor(MediaMetadataProto, name,
      function () {
        return metadataSlot(this, name)[name];
      },
      function (value) {
        metadataSlot(this, name)[name] =
          domString(value);
      });
  });
  defAccessor(MediaMetadataProto, "artwork",
    function () {
      return metadataSlot(this, "artwork").artwork;
    },
    function (value) {
      metadataSlot(this, "artwork").artwork =
        artworkOf(value);
    });
  finishCtor(MediaMetadataCtor, "MediaMetadata", 0,
    MediaMetadataProto);
  defGlobal("MediaMetadata", MediaMetadataCtor);

  var SESSION_ACTIONS = ["play", "pause", "seekbackward",
    "seekforward", "previoustrack", "nexttrack",
    "skipad", "stop", "seekto", "togglemicrophone",
    "togglecamera", "hangup", "previousslide",
    "nextslide", "enterpictureinpicture",
    "voiceactivity"];
  var sessionSlots = new WeakMap();
  var MediaSessionProto = Object.create(Object.prototype);
  var MediaSessionCtor =
    illegalCtor("MediaSession", MediaSessionProto);
  var sessionSlot = slotGetter(sessionSlots,
    "MediaSession");
  defAccessor(MediaSessionProto, "metadata",
    function () {
      return sessionSlot(this, "metadata").metadata;
    },
    function (value) {
      var slot = sessionSlot(this, "metadata");
      if (value === null || value === undefined) {
        slot.metadata = null;
      } else if (metadataSlots.get(value)) {
        slot.metadata = value;
      } else {
        throw new TypeError("MediaSession.metadata: " +
          "not a MediaMetadata");
      }
    });
  defAccessor(MediaSessionProto, "playbackState",
    function () {
      return sessionSlot(this, "playbackState")
        .playbackState;
    },
    function (value) {
      var v = domString(value);
      if (v !== "none" && v !== "paused" &&
          v !== "playing") {
        throw new TypeError(
          "MediaSession.playbackState: '" + v +
          "' is not a valid enum value");
      }
      sessionSlot(this, "playbackState").playbackState = v;
    });
  defMethod(MediaSessionProto, "setActionHandler",
    function (action, handler) {
      var slot = sessionSlot(this, "setActionHandler");
      var a = domString(action);
      if (SESSION_ACTIONS.indexOf(a) < 0) {
        throw new TypeError(
          "MediaSession.setActionHandler: '" + a +
          "' is not a valid enum value");
      }
      if (handler !== null && handler !== undefined &&
          typeof handler !== "function") {
        throw new TypeError(
          "MediaSession.setActionHandler: handler " +
          "is not a function");
      }
      // Stored and validated; invoked via
      // __plutoMediaSessionDispatch (Stage 5b seam).
      slot.actions[a] =
        typeof handler === "function" ? handler : null;
      return undefined;
    }, 2);
  defMethod(MediaSessionProto, "setPositionState",
    function (state) {
      var slot = sessionSlot(this, "setPositionState");
      if (state === undefined || state === null) {
        slot.positionState = null;
        return undefined;
      }
      if (typeof state !== "object") {
        throw new TypeError(
          "MediaSession.setPositionState: parameter " +
          "is not of type 'MediaPositionState'.");
      }
      var duration = state.duration === undefined
        ? 0 : toDouble(state.duration);
      var position = state.position === undefined
        ? 0 : toDouble(state.position);
      var rate = state.playbackRate === undefined
        ? 1 : toDouble(state.playbackRate);
      if (!(duration >= 0) || !(position >= 0) ||
          position > duration || rate === 0 ||
          !isFinite(rate)) {
        throw new TypeError(
          "MediaSession.setPositionState: invalid " +
          "position state");
      }
      slot.positionState = { duration: duration,
        position: position, playbackRate: rate };
      return undefined;
    }, 0);
  finishCtor(MediaSessionCtor, "MediaSession", 0,
    MediaSessionProto);
  defGlobal("MediaSession", MediaSessionCtor);
  var mediaSessionInstance =
    Object.create(MediaSessionProto);
  sessionSlots.set(mediaSessionInstance, {
    metadata: null, playbackState: "none",
    actions: {}, positionState: null
  });
  if (typeof G.Navigator === "function" &&
      G.Navigator.prototype) {
    defGetter(G.Navigator.prototype, "mediaSession",
      function () {
        if (!protoIncludes(G.Navigator.prototype, this)) {
          throw brandError("Navigator", "mediaSession");
        }
        return mediaSessionInstance;
      });
  } else if (G.navigator) {
    Object.defineProperty(G.navigator, "mediaSession", {
      value: mediaSessionInstance, configurable: true,
      enumerable: true
    });
  }

  // Stage 5b dispatch seam: the shell (or a test) calls
  // __plutoMediaSessionDispatch(action, details) for a
  // media-key press. The page handler runs when set;
  // otherwise the spec default action applies to the
  // most recent media element. Returns true when handled.
  var mediaElementsSeen = [];
  function mediaSessionDispatch(action, details) {
    var a = domString(action);
    if (SESSION_ACTIONS.indexOf(a) < 0) return false;
    var slot = sessionSlots.get(mediaSessionInstance);
    var handler = slot && slot.actions[a];
    var detail = { action: a };
    if (details && typeof details === "object") {
      ["seekOffset", "seekTime", "fastSeek"].forEach(
        function (key) {
          if (details[key] !== undefined) {
            detail[key] = details[key];
          }
        });
    }
    if (typeof handler === "function") {
      handler(detail);
      return true;
    }
    var el = null;
    for (var i = mediaElementsSeen.length - 1; i >= 0; i--) {
      if (mediaElementsSeen[i]) {
        el = mediaElementsSeen[i];
        break;
      }
    }
    if (!el) return false;
    try {
      if (a === "play") {
        var played = el.play();
        if (played && played.catch) played.catch(function () {});
        slot.playbackState = "playing";
      } else if (a === "pause" || a === "stop") {
        el.pause();
        if (a === "stop") el.currentTime = 0;
        slot.playbackState = "paused";
      } else if (a === "seekbackward") {
        el.currentTime = Math.max(0,
          el.currentTime - (detail.seekOffset || 10));
      } else if (a === "seekforward") {
        el.currentTime = el.currentTime +
          (detail.seekOffset || 10);
      } else if (a === "seekto" &&
                 typeof detail.seekTime === "number") {
        el.currentTime = detail.seekTime;
      } else {
        return false;
      }
    } catch (e) {
      return false;
    }
    return true;
  }
  Object.defineProperty(G, "__plutoMediaSessionDispatch", {
    value: mediaSessionDispatch, writable: true,
    configurable: true
  });

  // ---------- MediaStreamTrack / MediaStream ----------
  var streamTrackSlots = new WeakMap();
  var MediaStreamTrackProto =
    Object.create(EventTargetProto);
  var MediaStreamTrackCtor = illegalCtor(
    "MediaStreamTrack", MediaStreamTrackProto);
  var streamTrackSlot = slotGetter(streamTrackSlots,
    "MediaStreamTrack");
  ["kind", "id", "label", "muted", "readyState"].forEach(
    function (name) {
      defGetter(MediaStreamTrackProto, name, function () {
        return streamTrackSlot(this, name)[name];
      });
    });
  defAccessor(MediaStreamTrackProto, "enabled",
    function () {
      return streamTrackSlot(this, "enabled").enabled;
    },
    function (value) {
      streamTrackSlot(this, "enabled").enabled = !!value;
    });
  defAccessor(MediaStreamTrackProto, "contentHint",
    function () {
      return streamTrackSlot(this, "contentHint")
        .contentHint;
    },
    function (value) {
      var v = domString(value);
      if (["", "speech", "speech-recognition", "music",
           "motion", "detail", "text"].indexOf(v) < 0) {
        throw new TypeError(
          "MediaStreamTrack.contentHint: '" + v +
          "' is not a valid enum value");
      }
      streamTrackSlot(this, "contentHint").contentHint = v;
    });
  defMethod(MediaStreamTrackProto, "stop", function () {
    var slot = streamTrackSlot(this, "stop");
    slot.readyState = "ended";
    return undefined;
  }, 0);
  defMethod(MediaStreamTrackProto, "clone", function () {
    var slot = streamTrackSlot(this, "clone");
    var copy = makeStreamTrack(slot.kind, slot.label);
    var copySlot = streamTrackSlots.get(copy);
    copySlot.enabled = slot.enabled;
    copySlot.contentHint = slot.contentHint;
    copySlot.constraints = slot.constraints;
    copySlot.muted = slot.muted;
    return copy;
  }, 0);
  defMethod(MediaStreamTrackProto, "getSettings",
    function () {
      var slot = streamTrackSlot(this, "getSettings");
      // No capture source exists (R12/R13): the only
      // honest settings are the empty device/group
      // ids of a source-less track. No width/height/
      // sampleRate is invented.
      return {
        deviceId: slot.deviceId || "",
        groupId: slot.groupId || ""
      };
    }, 0);
  defMethod(MediaStreamTrackProto, "getConstraints",
    function () {
      var stored = streamTrackSlot(this,
        "getConstraints").constraints || {};
      var copy = {};
      Object.keys(stored).forEach(function (k) {
        copy[k] = stored[k];
      });
      return copy;
    }, 0);
  defMethod(MediaStreamTrackProto, "getCapabilities",
    function () {
      streamTrackSlot(this, "getCapabilities");
      // Source-less track: no capabilities to report.
      return {};
    }, 0);
  defMethod(MediaStreamTrackProto, "applyConstraints",
    function (constraints) {
      var slot = streamTrackSlot(this,
        "applyConstraints");
      if (constraints !== undefined &&
          (constraints === null ||
           typeof constraints !== "object")) {
        return Promise.reject(new TypeError(
          "MediaStreamTrack.applyConstraints: " +
          "argument is not a MediaTrackConstraints"));
      }
      var wanted = constraints || {};
      // Exact constraints a source-less track cannot
      // satisfy reject OverconstrainedError naming
      // the constraint; ideal/bare values are stored
      // as the track's constraints (getConstraints).
      var exactKeys = ["width", "height", "aspectRatio",
        "frameRate", "facingMode", "sampleRate",
        "sampleSize", "channelCount", "deviceId",
        "groupId"];
      for (var i = 0; i < exactKeys.length; i++) {
        var value = wanted[exactKeys[i]];
        if (value && typeof value === "object" &&
            value.exact !== undefined) {
          var make = G.__plutoMakeOverconstrainedError;
          var err = typeof make === "function"
            ? make(exactKeys[i],
                "MediaStreamTrack.applyConstraints: " +
                "exact " + exactKeys[i] +
                " cannot be satisfied: this track " +
                "has no capture source")
            : domError("OverconstrainedError",
                "exact constraint cannot be satisfied");
          return Promise.reject(err);
        }
      }
      var copy = {};
      Object.keys(wanted).forEach(function (k) {
        copy[k] = wanted[k];
      });
      slot.constraints = copy;
      return Promise.resolve(undefined);
    }, 0);
  defHandler(MediaStreamTrackProto, streamTrackSlot,
    "onmute");
  defHandler(MediaStreamTrackProto, streamTrackSlot,
    "onunmute");
  defHandler(MediaStreamTrackProto, streamTrackSlot,
    "onended");
  defEventMethods(MediaStreamTrackProto,
    "MediaStreamTrack", streamTrackSlot);
  finishCtor(MediaStreamTrackCtor, "MediaStreamTrack", 0,
    MediaStreamTrackProto);
  Object.setPrototypeOf(MediaStreamTrackCtor,
    G.EventTarget);
  defGlobal("MediaStreamTrack", MediaStreamTrackCtor);
  var streamCounter = 0;
  function nextStreamId() {
    streamCounter++;
    return "pluto-stream-" + streamCounter + "-" +
      Math.floor(Math.random() * 4294967296)
        .toString(16);
  }
  function makeStreamTrack(kind, label, options) {
    var opts = options || {};
    var track = Object.create(MediaStreamTrackProto);
    streamTrackSlots.set(track, newSlot({
      kind: kind, id: nextStreamId(), label: label || "",
      enabled: true, muted: !!opts.muted,
      readyState: "live",
      contentHint: "", constraints: {},
      deviceId: opts.deviceId || "",
      groupId: opts.groupId || ""
    }));
    return track;
  }

  var streamSlots = new WeakMap();
  var MediaStreamProto = Object.create(EventTargetProto);
  var streamSlot = slotGetter(streamSlots, "MediaStream");
  var MediaStreamCtor = function MediaStream(arg) {
    requireNew(this, MediaStreamCtor, "MediaStream");
    var tracks = [];
    if (arg !== undefined && arg !== null) {
      if (streamSlots.get(arg)) {
        tracks = streamSlots.get(arg).tracks.slice();
      } else if (typeof arg === "object" &&
                 typeof arg.length === "number") {
        for (var i = 0; i < arg.length; i++) {
          if (!streamTrackSlots.get(arg[i])) {
            throw new TypeError(
              "MediaStream constructor: sequence " +
              "member is not a MediaStreamTrack");
          }
          if (tracks.indexOf(arg[i]) < 0) {
            tracks.push(arg[i]);
          }
        }
      } else {
        throw new TypeError("MediaStream constructor: " +
          "parameter is not a MediaStream or sequence");
      }
    }
    streamSlots.set(this, newSlot({
      id: nextStreamId(), tracks: tracks
    }));
    return this;
  };
  defGetter(MediaStreamProto, "id", function () {
    return streamSlot(this, "id").id;
  });
  defGetter(MediaStreamProto, "active", function () {
    var slot = streamSlot(this, "active");
    return slot.tracks.some(function (t) {
      return streamTrackSlots.get(t).readyState ===
        "live";
    });
  });
  [["getAudioTracks", "audio"],
   ["getVideoTracks", "video"],
   ["getTracks", null]].forEach(function (pair) {
    defMethod(MediaStreamProto, pair[0], function () {
      var slot = streamSlot(this, pair[0]);
      return slot.tracks.filter(function (t) {
        return !pair[1] ||
          streamTrackSlots.get(t).kind === pair[1];
      });
    }, 0);
  });
  defMethod(MediaStreamProto, "getTrackById",
    function (id) {
      var slot = streamSlot(this, "getTrackById");
      var wanted = domString(id);
      for (var i = 0; i < slot.tracks.length; i++) {
        if (streamTrackSlots.get(slot.tracks[i]).id ===
            wanted) {
          return slot.tracks[i];
        }
      }
      return null;
    }, 1);
  defMethod(MediaStreamProto, "addTrack", function (track) {
    var slot = streamSlot(this, "addTrack");
    if (!streamTrackSlots.get(track)) {
      throw new TypeError("MediaStream.addTrack: " +
        "argument is not a MediaStreamTrack");
    }
    if (slot.tracks.indexOf(track) >= 0) {
      return undefined;
    }
    var wasActive = slot.tracks.some(function (t) {
      return streamTrackSlots.get(t).readyState ===
        "live";
    });
    slot.tracks.push(track);
    fireEvent(this, slot,
      makeStreamTrackEvent("addtrack", track));
    if (!wasActive && this.active) {
      queueEvent(this, slot, "active");
    }
    return undefined;
  }, 1);
  defMethod(MediaStreamProto, "removeTrack",
    function (track) {
      var slot = streamSlot(this, "removeTrack");
      if (!streamTrackSlots.get(track)) {
        throw new TypeError("MediaStream.removeTrack: " +
          "argument is not a MediaStreamTrack");
      }
      var idx = slot.tracks.indexOf(track);
      if (idx < 0) return undefined;
      slot.tracks.splice(idx, 1);
      fireEvent(this, slot,
        makeStreamTrackEvent("removetrack", track));
      if (!this.active) {
        queueEvent(this, slot, "inactive");
      }
      return undefined;
    }, 1);
  defMethod(MediaStreamProto, "clone", function () {
    var slot = streamSlot(this, "clone");
    var copy = Object.create(MediaStreamProto);
    streamSlots.set(copy, newSlot({
      id: nextStreamId(),
      tracks: slot.tracks.map(function (t) {
        var s = streamTrackSlots.get(t);
        return makeStreamTrack(s.kind, s.label);
      })
    }));
    return copy;
  }, 0);
  defHandler(MediaStreamProto, streamSlot, "onaddtrack");
  defHandler(MediaStreamProto, streamSlot,
    "onremovetrack");
  defHandler(MediaStreamProto, streamSlot, "onactive");
  defHandler(MediaStreamProto, streamSlot, "oninactive");
  defEventMethods(MediaStreamProto, "MediaStream",
    streamSlot);
  finishCtor(MediaStreamCtor, "MediaStream", 0,
    MediaStreamProto);
  Object.setPrototypeOf(MediaStreamCtor, G.EventTarget);
  defGlobal("MediaStream", MediaStreamCtor);
  // Internal bridge for the WebRTC family (R13):
  // track minting/brand/state for loopback remote
  // tracks. Not page API; non-enumerable __pluto*
  // house pattern.
  Object.defineProperty(G, "__plutoMediaStreamInternals",
    {
      value: {
        makeTrack: makeStreamTrack,
        isTrack: function (obj) {
          return !!streamTrackSlots.get(obj);
        },
        isStream: function (obj) {
          return !!streamSlots.get(obj);
        },
        trackInfo: function (track) {
          var slot = streamTrackSlots.get(track);
          if (!slot) return null;
          return {
            kind: slot.kind, id: slot.id,
            label: slot.label, muted: slot.muted,
            readyState: slot.readyState,
            enabled: slot.enabled
          };
        },
        streamInfo: function (stream) {
          var slot = streamSlots.get(stream);
          return slot ? { id: slot.id } : null;
        },
        setTrackLabel: function (track, label) {
          var slot = streamTrackSlots.get(track);
          if (slot) slot.label = label || "";
        },
        setTrackMuted: function (track, muted) {
          var slot = streamTrackSlots.get(track);
          if (!slot || slot.readyState !== "live" ||
              slot.muted === !!muted) {
            return;
          }
          slot.muted = !!muted;
          fireEvent(track, slot,
            new G.Event(slot.muted ? "mute" : "unmute"));
        },
        endTrack: function (track) {
          var slot = streamTrackSlots.get(track);
          if (!slot || slot.readyState === "ended") {
            return;
          }
          slot.readyState = "ended";
          fireEvent(track, slot, new G.Event("ended"));
        }
      },
      writable: true, configurable: true
    });

  var streamTrackEventSlots = new WeakMap();
  var MediaStreamTrackEventProto =
    Object.create(G.Event.prototype);
  var MediaStreamTrackEventCtor =
    function MediaStreamTrackEvent(type, init) {
      requireNew(this, MediaStreamTrackEventCtor,
        "MediaStreamTrackEvent");
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct " +
          "'MediaStreamTrackEvent': 1 argument " +
          "required, but only 0 present.");
      }
      if (!init || typeof init !== "object" ||
          !streamTrackSlots.get(init.track)) {
        throw new TypeError("Failed to construct " +
          "'MediaStreamTrackEvent': track is " +
          "required and must be a MediaStreamTrack.");
      }
      var ev = new G.Event(domString(type), init);
      Object.setPrototypeOf(ev,
        MediaStreamTrackEventProto);
      streamTrackEventSlots.set(ev, { track: init.track });
      if (this !== ev) {
        streamTrackEventSlots.set(this,
          streamTrackEventSlots.get(ev));
        try {
          Object.defineProperty(this, "type",
            { value: ev.type, configurable: true });
        } catch (e) {}
        return this;
      }
      return ev;
    };
  defGetter(MediaStreamTrackEventProto, "track",
    function () {
      var slot = streamTrackEventSlots.get(this);
      if (!slot) {
        throw brandError("MediaStreamTrackEvent",
          "track");
      }
      return slot.track;
    });
  finishCtor(MediaStreamTrackEventCtor,
    "MediaStreamTrackEvent", 2,
    MediaStreamTrackEventProto);
  Object.setPrototypeOf(MediaStreamTrackEventCtor,
    G.Event);
  defGlobal("MediaStreamTrackEvent",
    MediaStreamTrackEventCtor);
  function makeStreamTrackEvent(type, track) {
    var ev = new G.Event(type);
    Object.setPrototypeOf(ev, MediaStreamTrackEventProto);
    streamTrackEventSlots.set(ev, { track: track });
    return ev;
  }

  // ---------- RemotePlayback ----------
  var remoteSlots = new WeakMap();
  var RemotePlaybackProto =
    Object.create(EventTargetProto);
  var RemotePlaybackCtor =
    illegalCtor("RemotePlayback", RemotePlaybackProto);
  var remoteSlot = slotGetter(remoteSlots,
    "RemotePlayback");
  defGetter(RemotePlaybackProto, "state", function () {
    return remoteSlot(this, "state").state;
  });
  defMethod(RemotePlaybackProto, "watchAvailability",
    function (callback) {
      remoteSlot(this, "watchAvailability");
      if (typeof callback !== "function") {
        return Promise.reject(new TypeError(
          "RemotePlayback.watchAvailability: " +
          "callback is not a function"));
      }
      return Promise.reject(domError("NotSupportedError",
        "remote playback is not supported"));
    }, 1);
  defMethod(RemotePlaybackProto,
    "cancelWatchAvailability", function () {
      remoteSlot(this, "cancelWatchAvailability");
      return Promise.reject(domError(
        "NotSupportedError",
        "remote playback is not supported"));
    }, 0);
  defMethod(RemotePlaybackProto, "prompt", function () {
    remoteSlot(this, "prompt");
    return Promise.reject(domError("NotSupportedError",
      "remote playback is not supported"));
  }, 0);
  defHandler(RemotePlaybackProto, remoteSlot,
    "onconnecting");
  defHandler(RemotePlaybackProto, remoteSlot, "onconnect");
  defHandler(RemotePlaybackProto, remoteSlot,
    "ondisconnect");
  defEventMethods(RemotePlaybackProto, "RemotePlayback",
    remoteSlot);
  finishCtor(RemotePlaybackCtor, "RemotePlayback", 0,
    RemotePlaybackProto);
  Object.setPrototypeOf(RemotePlaybackCtor, G.EventTarget);
  defGlobal("RemotePlayback", RemotePlaybackCtor);

  // ---------- HTMLMediaElement depth ----------
  var MediaProto = G.HTMLMediaElement.prototype;
  var VideoProto = G.HTMLVideoElement.prototype;
  var AudioProto = G.HTMLAudioElement.prototype;
  function captureDesc(proto, name) {
    var desc = Object.getOwnPropertyDescriptor(proto,
      name);
    if (!desc) return null;
    // Extract the functions themselves: snapshot-
    // restored closures lose descriptor-object values
    // (css_obs precedent).
    return { get: desc.get, set: desc.set,
             value: desc.value,
             configurable: desc.configurable,
             enumerable: desc.enumerable,
             writable: desc.writable };
  }
  function captureAll(proto) {
    var out = {};
    Object.getOwnPropertyNames(proto).forEach(
      function (name) {
        out[name] = captureDesc(proto, name);
      });
    return out;
  }
  function clearProto(proto, ctor) {
    Object.getOwnPropertyNames(proto).forEach(
      function (name) {
        if (name === "constructor") return;
        var desc = captureDesc(proto, name);
        if (desc && desc.configurable) {
          try { delete proto[name]; } catch (e) {}
        }
      });
    // Constructor first in both engines: tok native
    // protos carry a non-configurable constructor that
    // cannot move to the end, QuickJS ones can be
    // re-added here to match.
    if (ctor &&
        !Object.getOwnPropertyDescriptor(proto,
          "constructor")) {
      Object.defineProperty(proto, "constructor", {
        value: ctor, writable: true, configurable: true
      });
    }
  }
  // Replace a native illegal constructor with a family
  // one over the same prototype: tok native messages
  // ("X constructor: Illegal constructor") differ from
  // QuickJS ("Illegal constructor").
  function replaceIllegalCtor(name, proto, parentCtor) {
    var ctor = illegalCtor(name, proto);
    finishCtor(ctor, name, 0, proto);
    if (parentCtor) {
      try { Object.setPrototypeOf(ctor, parentCtor); }
      catch (e) {}
    }
    defGlobal(name, ctor);
    return ctor;
  }
  var nativeMedia = captureAll(MediaProto);
  var nativeVideo = captureAll(VideoProto);
  function nativeGet(desc, obj) {
    if (!desc) return undefined;
    if (desc.get) return desc.get.call(obj);
    return desc.value;
  }
  function nativeSet(desc, obj, value) {
    if (desc && desc.set) desc.set.call(obj, value);
  }
  function nativeCall(desc, obj, args) {
    if (!desc || typeof desc.value !== "function") {
      throw new TypeError("native media method missing");
    }
    return desc.value.apply(obj, args || []);
  }
  function isMediaElement(obj) {
    return !!obj && typeof obj === "object" &&
      protoIncludes(MediaProto, obj) &&
      (obj.tagName === "VIDEO" || obj.tagName === "AUDIO");
  }
  function mediaBrand(obj, member) {
    if (!isMediaElement(obj)) {
      throw brandError("HTMLMediaElement", member);
    }
    return obj;
  }
  var mediaSlots = new WeakMap();
  function mediaCurrentTime(el) {
    try {
      var v = nativeGet(nativeMedia.currentTime, el);
      return typeof v === "number" ? v : 0;
    } catch (e) { return 0; }
  }
  function closePlayed(slot, end) {
    if (slot.playStart === null) return;
    if (end > slot.playStart) {
      slot.played.push([slot.playStart, end]);
    }
    slot.playStart = null;
  }
  function evaluateCues(el, slot) {
    var tracks = computeTracks(el, slot);
    var now = mediaCurrentTime(el);
    tracks.forEach(function (track) {
      var ts = trackSlots.get(track);
      if (!ts || ts.mode === "disabled") return;
      var activeKey = "";
      ts.cues.forEach(function (cue) {
        var cs = cueSlots.get(cue);
        var active = cs.startTime <= now &&
          now < cs.endTime;
        if (active) activeKey += cs.id + "@" +
          cs.startTime + ";";
        if (active && !cs.active) {
          cs.active = true;
          queueEvent(cue, cs, "enter");
        } else if (!active && cs.active) {
          cs.active = false;
          queueEvent(cue, cs, "exit");
        }
      });
      if (activeKey !== ts.activeIds) {
        ts.activeIds = activeKey;
        queueEvent(track, ts, "cuechange");
      }
    });
  }
  function interruptPendingPlay(slot, reason) {
    if (!slot.pendingPlay) return;
    var pending = slot.pendingPlay;
    slot.pendingPlay = null;
    pending.reject(domError("AbortError", reason));
  }
  function ensureMediaSlot(el) {
    var slot = mediaSlots.get(el);
    if (slot) return slot;
    slot = {
      playbackRate: 1, defaultPlaybackRate: 1,
      played: [], playStart: null, lastTime: 0,
      pendingPlay: null, errorObj: null, errorKey: "",
      textTracksList: null, jsTracks: [],
      nativeTrackCache: {}, cueCache: {},
      audioTracksList: null, videoTracksList: null,
      avCache: {}, remote: null, srcObjectStream: null
    };
    mediaSlots.set(el, slot);
    if (mediaElementsSeen.indexOf(el) < 0) {
      mediaElementsSeen.push(el);
      if (mediaElementsSeen.length > 32) {
        mediaElementsSeen.shift();
      }
    }
    el.addEventListener("play", function () {
      if (slot.playStart === null) {
        slot.playStart = mediaCurrentTime(el);
      }
    });
    el.addEventListener("playing", function () {
      if (slot.playStart === null) {
        slot.playStart = mediaCurrentTime(el);
      }
      if (slot.pendingPlay) {
        var pending = slot.pendingPlay;
        slot.pendingPlay = null;
        pending.resolve(undefined);
      }
    });
    el.addEventListener("pause", function () {
      closePlayed(slot, mediaCurrentTime(el));
    });
    el.addEventListener("ended", function () {
      closePlayed(slot, mediaCurrentTime(el));
    });
    el.addEventListener("seeking", function () {
      if (slot.playStart !== null) {
        closePlayed(slot, slot.lastTime);
        slot.playStart = mediaCurrentTime(el);
      }
    });
    el.addEventListener("seeked", function () {
      slot.lastTime = mediaCurrentTime(el);
      evaluateCues(el, slot);
    });
    el.addEventListener("timeupdate", function () {
      slot.lastTime = mediaCurrentTime(el);
      evaluateCues(el, slot);
    });
    el.addEventListener("canplay", function () {
      evaluateCues(el, slot);
      if (slot.pendingPlay) {
        var pending = slot.pendingPlay;
        slot.pendingPlay = null;
        var result;
        try {
          result = nativeCall(nativeMedia.play, el, []);
        } catch (e) {
          pending.reject(e);
          return;
        }
        Promise.resolve(result).then(
          function () { pending.resolve(undefined); },
          function (e) { pending.reject(e); });
      }
    });
    el.addEventListener("error", function () {
      if (slot.pendingPlay) {
        var pending = slot.pendingPlay;
        slot.pendingPlay = null;
        pending.reject(domError("NotSupportedError",
          "no media source is loaded"));
      }
    });
    el.addEventListener("emptied", function () {
      slot.played = [];
      slot.playStart = null;
      slot.errorObj = null;
      slot.errorKey = "";
    });
    return slot;
  }
  function reflectBool(el, attr) {
    return el.hasAttribute(attr);
  }
  function setReflectBool(el, attr, value) {
    if (value) el.setAttribute(attr, "");
    else el.removeAttribute(attr);
  }
  function resolveReflectUrl(el, attr) {
    var raw = el.getAttribute(attr);
    if (raw === null) return "";
    try {
      var base = G.document && G.document.baseURI;
      if (!base || base === "about:blank") {
        base = G.location && G.location.href;
      }
      return new G.URL(raw, base).href;
    } catch (e) { return raw; }
  }

  // Text-track merging: host-parsed plain tracks +
  // <track> children + addTextTrack() tracks.
  var trackElementSlots = new WeakMap();
  function trackElementTrack(trackEl) {
    var entry = trackElementSlots.get(trackEl);
    if (!entry) {
      entry = { track: null };
      trackElementSlots.set(trackEl, entry);
    }
    var kindAttr = (trackEl.getAttribute("kind") || "")
      .toLowerCase();
    var kind = TRACK_KINDS.indexOf(kindAttr) >= 0
      ? kindAttr : "subtitles";
    if (!entry.track) {
      entry.track = makeTextTrack(kind,
        trackEl.getAttribute("label") || "",
        trackEl.getAttribute("srclang") || "",
        trackEl.hasAttribute("default")
          ? "showing" : "disabled");
    } else {
      var ts = trackSlots.get(entry.track);
      ts.kind = kind;
      ts.label = trackEl.getAttribute("label") || "";
      ts.language = trackEl.getAttribute("srclang") || "";
    }
    return entry.track;
  }
  function computeTracks(el, slot) {
    var plain = [];
    try {
      plain = nativeGet(nativeMedia.textTracks, el) || [];
    } catch (e) { plain = []; }
    var items = [];
    plain.forEach(function (p, index) {
      var key = index + "|" + p.kind + "|" + p.label +
        "|" + p.language;
      var track = slot.nativeTrackCache[key];
      if (!track) {
        track = makeTextTrack(
          TRACK_KINDS.indexOf(p.kind) >= 0
            ? p.kind : "subtitles",
          p.label, p.language, p.mode || "disabled");
        slot.nativeTrackCache[key] = track;
      }
      var ts = trackSlots.get(track);
      ts.element = el;
      ts.hostIndex = index;
      // Stage 5b: TextTrack.mode reaches the host session
      // so showing captions paint into presented frames.
      ts.onModeChange = function (trackObj) {
        var tslot = trackSlots.get(trackObj);
        if (nativeMedia.__plutoTrackMode &&
            typeof nativeMedia.__plutoTrackMode.value ===
              "function") {
          try {
            nativeMedia.__plutoTrackMode.value.call(el,
              tslot.hostIndex, tslot.mode);
          } catch (e) { /* host gone */ }
        }
      };
      var cues = (p.cues || []).map(function (c, ci) {
        var cueKey = key + "|" + ci + "|" + c.startTime +
          "|" + c.endTime + "|" + c.text + "|" +
          (c.id || "");
        var cue = slot.cueCache[cueKey];
        if (!cue) {
          cue = makeCue(c.startTime, c.endTime, c.text,
            c.id || "");
          slot.cueCache[cueKey] = cue;
        }
        cueSlots.get(cue).track = track;
        return cue;
      });
      // Preserve JS-added cues on a host track.
      var jsCues = ts.cues.filter(function (c) {
        return cues.indexOf(c) < 0 &&
          slot.jsCueSet && slot.jsCueSet.has(c);
      });
      ts.cues = cues.concat(jsCues);
      items.push(track);
    });
    var children = [];
    for (var i = 0; i < el.childNodes.length; i++) {
      var child = el.childNodes[i];
      if (child.tagName === "TRACK") children.push(child);
    }
    children.forEach(function (child, index) {
      if (index < plain.length) {
        // Host track at this index is this element's.
        var ts = trackSlots.get(items[index]);
        if (ts) ts.trackElement = child;
        trackElementSlots.set(child,
          { track: items[index] });
        return;
      }
      var track = trackElementTrack(child);
      trackSlots.get(track).element = el;
      trackSlots.get(track).trackElement = child;
      items.push(track);
    });
    slot.jsTracks.forEach(function (track) {
      if (items.indexOf(track) < 0) items.push(track);
    });
    return items;
  }
  function avTracksFor(el, slot, kind) {
    var items = [];
    var ms = null;
    try {
      ms = nativeGet(nativeMedia.srcObject, el);
    } catch (e) { ms = null; }
    if (ms && ms.sourceBuffers) {
      var buffers = ms.sourceBuffers;
      for (var i = 0; i < buffers.length; i++) {
        var list = kind === "audio"
          ? buffers[i].audioTracks
          : buffers[i].videoTracks;
        if (!list) continue;
        for (var j = 0; j < list.length; j++) {
          var plain = list[j];
          var key = kind + "|" + plain.id + "|" +
            plain.label + "|" + plain.language;
          if (!slot.avCache[key]) {
            slot.avCache[key] = plain;
          }
          if (items.indexOf(slot.avCache[key]) < 0) {
            items.push(slot.avCache[key]);
          }
        }
      }
    }
    return items;
  }

  clearProto(MediaProto, G.HTMLMediaElement);
  clearProto(VideoProto, G.HTMLVideoElement);
  clearProto(AudioProto, G.HTMLAudioElement);
  // Chain repair (probe: ctor chains were plain
  // Function/Object, tok media proto hung off Element).
  try {
    Object.setPrototypeOf(MediaProto,
      G.HTMLElement.prototype);
  } catch (e) {}
  try {
    Object.setPrototypeOf(VideoProto, MediaProto);
    Object.setPrototypeOf(AudioProto, MediaProto);
  } catch (e) {}

  defGetter(MediaProto, "error", function () {
    mediaBrand(this, "error");
    var slot = ensureMediaSlot(this);
    var plain = nativeGet(nativeMedia.error, this);
    if (!plain) {
      slot.errorObj = null;
      slot.errorKey = "";
      return null;
    }
    var key = plain.code + "|" + plain.message;
    if (!slot.errorObj || slot.errorKey !== key) {
      slot.errorObj = makeMediaError(plain.code,
        plain.message);
      slot.errorKey = key;
    }
    return slot.errorObj;
  });
  defAccessor(MediaProto, "src",
    function () {
      mediaBrand(this, "src");
      return nativeGet(nativeMedia.src, this);
    },
    function (value) {
      mediaBrand(this, "src");
      var slot = ensureMediaSlot(this);
      interruptPendingPlay(slot,
        "play() was interrupted by a new load request");
      slot.srcObjectStream = null;
      nativeSet(nativeMedia.src, this, domString(value));
    });
  defGetter(MediaProto, "currentSrc", function () {
    mediaBrand(this, "currentSrc");
    return nativeGet(nativeMedia.currentSrc, this);
  });
  defAccessor(MediaProto, "crossOrigin",
    function () {
      mediaBrand(this, "crossOrigin");
      var raw = this.getAttribute("crossorigin");
      if (raw === null) return null;
      return raw.toLowerCase() === "use-credentials"
        ? "use-credentials" : "anonymous";
    },
    function (value) {
      mediaBrand(this, "crossOrigin");
      if (value === null || value === undefined) {
        this.removeAttribute("crossorigin");
      } else {
        this.setAttribute("crossorigin",
          domString(value));
      }
    });
  defGetter(MediaProto, "networkState", function () {
    mediaBrand(this, "networkState");
    return nativeGet(nativeMedia.networkState, this);
  });
  defAccessor(MediaProto, "preload",
    function () {
      mediaBrand(this, "preload");
      var raw = this.getAttribute("preload");
      if (raw === null) {
        // new Audio() stamps the attribute (family
        // ctor below); a bare element reads "".
        return "";
      }
      var v = raw.toLowerCase();
      if (v === "") return "metadata";
      if (v === "none" || v === "metadata" ||
          v === "auto") {
        return v;
      }
      return "";
    },
    function (value) {
      mediaBrand(this, "preload");
      ensureMediaSlot(this);
      nativeSet(nativeMedia.preload, this,
        domString(value));
    });
  defGetter(MediaProto, "buffered", function () {
    mediaBrand(this, "buffered");
    return makeTimeRanges(rangesOfPlain(
      nativeGet(nativeMedia.buffered, this)));
  });
  defMethod(MediaProto, "load", function () {
    mediaBrand(this, "load");
    var slot = ensureMediaSlot(this);
    interruptPendingPlay(slot,
      "play() was interrupted by a new load request");
    slot.srcObjectStream = null;
    return nativeCall(nativeMedia.load, this, []);
  }, 0);
  defMethod(MediaProto, "canPlayType", function (type) {
    mediaBrand(this, "canPlayType");
    if (arguments.length < 1) {
      throw new TypeError("HTMLMediaElement." +
        "canPlayType: 1 argument required, but " +
        "only 0 present.");
    }
    return nativeCall(nativeMedia.canPlayType, this,
      [domString(type)]);
  }, 1);
  defGetter(MediaProto, "readyState", function () {
    mediaBrand(this, "readyState");
    return nativeGet(nativeMedia.readyState, this);
  });
  defGetter(MediaProto, "seeking", function () {
    mediaBrand(this, "seeking");
    return nativeGet(nativeMedia.seeking, this);
  });
  defAccessor(MediaProto, "currentTime",
    function () {
      mediaBrand(this, "currentTime");
      return nativeGet(nativeMedia.currentTime, this);
    },
    function (value) {
      mediaBrand(this, "currentTime");
      ensureMediaSlot(this);
      var t = toDouble(value);
      if (isNaN(t)) {
        throw new TypeError("HTMLMediaElement." +
          "currentTime: value is not a finite " +
          "number");
      }
      nativeSet(nativeMedia.currentTime, this, t);
    });
  defMethod(MediaProto, "fastSeek", function (time) {
    mediaBrand(this, "fastSeek");
    if (arguments.length < 1) {
      throw new TypeError("HTMLMediaElement.fastSeek: " +
        "1 argument required, but only 0 present.");
    }
    var t = toDouble(time);
    if (isNaN(t)) {
      throw new TypeError("HTMLMediaElement.fastSeek: " +
        "value is not a finite number");
    }
    ensureMediaSlot(this);
    nativeSet(nativeMedia.currentTime, this, t);
    return undefined;
  }, 1);
  defGetter(MediaProto, "duration", function () {
    mediaBrand(this, "duration");
    return nativeGet(nativeMedia.duration, this);
  });
  defGetter(MediaProto, "paused", function () {
    mediaBrand(this, "paused");
    return nativeGet(nativeMedia.paused, this);
  });
  function rateAccessor(name) {
    defAccessor(MediaProto, name,
      function () {
        mediaBrand(this, name);
        // Stage 5b: playbackRate reads the host session
        // (effective, clamped rate), not a JS shadow.
        if (name === "playbackRate" &&
            nativeMedia.playbackRate) {
          var native = nativeGet(
            nativeMedia.playbackRate, this);
          if (typeof native === "number") return native;
        }
        return ensureMediaSlot(this)[name];
      },
      function (value) {
        mediaBrand(this, name);
        var slot = ensureMediaSlot(this);
        var rate = toDouble(value);
        if (isNaN(rate)) {
          throw new TypeError("HTMLMediaElement." +
            name + ": value is not a finite number");
        }
        var old = slot[name];
        slot[name] = rate;
        if (name === "playbackRate") {
          // Scale the host clock (both engines expose the
          // native descriptor; see media.rs / dom_prelude).
          if (nativeMedia.playbackRate) {
            nativeSet(nativeMedia.playbackRate, this, rate);
            var effective = nativeGet(
              nativeMedia.playbackRate, this);
            if (typeof effective === "number") {
              slot[name] = effective;
              rate = effective;
            }
          }
          if (old !== rate) {
            var el = this;
            queueMicrotask(function () {
              el.dispatchEvent(new G.Event("ratechange"));
            });
          }
        }
      });
  }
  rateAccessor("defaultPlaybackRate");
  rateAccessor("playbackRate");
  defGetter(MediaProto, "played", function () {
    mediaBrand(this, "played");
    var slot = ensureMediaSlot(this);
    var ranges = slot.played.slice();
    if (slot.playStart !== null) {
      var now = mediaCurrentTime(this);
      if (now > slot.playStart) {
        ranges.push([slot.playStart, now]);
      }
    }
    return makeTimeRanges(ranges);
  });
  defGetter(MediaProto, "seekable", function () {
    mediaBrand(this, "seekable");
    var plain = nativeGet(nativeMedia.seekable, this);
    if (!plain) {
      plain = nativeGet(nativeMedia.buffered, this);
    }
    return makeTimeRanges(rangesOfPlain(plain));
  });
  defGetter(MediaProto, "ended", function () {
    mediaBrand(this, "ended");
    return nativeGet(nativeMedia.ended, this);
  });
  [["autoplay", "autoplay"], ["loop", "loop"],
   ["controls", "controls"],
   ["defaultMuted", "muted"]].forEach(function (pair) {
    var name = pair[0], attr = pair[1];
    defAccessor(MediaProto, name,
      function () {
        mediaBrand(this, name);
        return reflectBool(this, attr);
      },
      function (value) {
        mediaBrand(this, name);
        ensureMediaSlot(this);
        // Native setter syncs attribute + session.
        nativeSet(nativeMedia[name], this, !!value);
        setReflectBool(this, attr, !!value);
      });
  });
  defAccessor(MediaProto, "volume",
    function () {
      mediaBrand(this, "volume");
      return nativeGet(nativeMedia.volume, this);
    },
    function (value) {
      mediaBrand(this, "volume");
      var v = toDouble(value);
      if (!(v >= 0 && v <= 1)) {
        throw domError("IndexSizeError",
          "volume value is outside the range [0, 1]");
      }
      var old = nativeGet(nativeMedia.volume, this);
      nativeSet(nativeMedia.volume, this, v);
      if (old !== v) {
        var el = this;
        queueMicrotask(function () {
          el.dispatchEvent(new G.Event("volumechange"));
        });
      }
    });
  defAccessor(MediaProto, "muted",
    function () {
      mediaBrand(this, "muted");
      return nativeGet(nativeMedia.muted, this);
    },
    function (value) {
      mediaBrand(this, "muted");
      var old = nativeGet(nativeMedia.muted, this);
      nativeSet(nativeMedia.muted, this, !!value);
      if (old !== !!value) {
        var el = this;
        queueMicrotask(function () {
          el.dispatchEvent(new G.Event("volumechange"));
        });
      }
    });
  defGetter(MediaProto, "audioTracks", function () {
    mediaBrand(this, "audioTracks");
    var slot = ensureMediaSlot(this);
    if (!slot.audioTracksList) {
      var el = this;
      slot.audioTracksList = AudioTrackListFamily.make(
        function () {
          return avTracksFor(el, slot, "audio");
        });
    }
    return slot.audioTracksList;
  });
  defGetter(MediaProto, "videoTracks", function () {
    mediaBrand(this, "videoTracks");
    var slot = ensureMediaSlot(this);
    if (!slot.videoTracksList) {
      var el = this;
      slot.videoTracksList = VideoTrackListFamily.make(
        function () {
          return avTracksFor(el, slot, "video");
        });
    }
    return slot.videoTracksList;
  });
  defGetter(MediaProto, "textTracks", function () {
    mediaBrand(this, "textTracks");
    var slot = ensureMediaSlot(this);
    if (!slot.textTracksList) {
      var el = this;
      slot.textTracksList = TextTrackListFamily.make(
        function () { return computeTracks(el, slot); });
    }
    return slot.textTracksList;
  });
  defMethod(MediaProto, "addTextTrack",
    function (kind, label, language) {
      mediaBrand(this, "addTextTrack");
      if (arguments.length < 1) {
        throw new TypeError("HTMLMediaElement." +
          "addTextTrack: 1 argument required, but " +
          "only 0 present.");
      }
      var k = domString(kind);
      if (TRACK_KINDS.indexOf(k) < 0) {
        throw new TypeError("HTMLMediaElement." +
          "addTextTrack: '" + k +
          "' is not a valid enum value");
      }
      var slot = ensureMediaSlot(this);
      var track = makeTextTrack(k,
        label === undefined ? "" : domString(label),
        language === undefined ? "" : domString(language),
        "hidden");
      trackSlots.get(track).element = this;
      if (!slot.jsCueSet) slot.jsCueSet = new Set();
      slot.jsTracks.push(track);
      var list = this.textTracks;
      queueMicrotask(function () {
        var listSlot = TextTrackListFamily.slots.get(list);
        if (listSlot) {
          fireEvent(list, listSlot,
            makeTrackEvent("addtrack", track));
        }
      });
      return track;
    }, 1);
  defAccessor(MediaProto, "srcObject",
    function () {
      mediaBrand(this, "srcObject");
      var slot = ensureMediaSlot(this);
      if (slot.srcObjectStream) {
        return slot.srcObjectStream;
      }
      return nativeGet(nativeMedia.srcObject, this);
    },
    function (value) {
      mediaBrand(this, "srcObject");
      var slot = ensureMediaSlot(this);
      if (value === null || value === undefined) {
        slot.srcObjectStream = null;
        nativeSet(nativeMedia.srcObject, this, null);
        return;
      }
      if (streamSlots.get(value)) {
        interruptPendingPlay(slot,
          "play() was interrupted by a new load " +
          "request");
        slot.srcObjectStream = value;
        // No stream rendering backend yet (partial):
        // detach any MediaSource so state stays honest.
        nativeSet(nativeMedia.srcObject, this, null);
        return;
      }
      if (typeof G.MediaSource === "function" &&
          value instanceof G.MediaSource) {
        slot.srcObjectStream = null;
        nativeSet(nativeMedia.srcObject, this, value);
        return;
      }
      throw new TypeError("HTMLMediaElement.srcObject: " +
        "value is not a MediaStream, MediaSource, " +
        "or null");
    });
  defAccessor(MediaProto, "disableRemotePlayback",
    function () {
      mediaBrand(this, "disableRemotePlayback");
      return reflectBool(this, "disableremoteplayback");
    },
    function (value) {
      mediaBrand(this, "disableRemotePlayback");
      setReflectBool(this, "disableremoteplayback",
        !!value);
    });
  defGetter(MediaProto, "remote", function () {
    mediaBrand(this, "remote");
    var slot = ensureMediaSlot(this);
    if (!slot.remote) {
      slot.remote = Object.create(RemotePlaybackProto);
      remoteSlots.set(slot.remote,
        newSlot({ state: "disconnected" }));
    }
    return slot.remote;
  });
  defMethod(MediaProto, "play", function () {
    mediaBrand(this, "play");
    var el = this;
    var slot = ensureMediaSlot(el);
    if (slot.srcObjectStream) {
      return Promise.reject(domError(
        "NotSupportedError",
        "MediaStream srcObject playback is not " +
        "supported yet"));
    }
    if (!nativeGet(nativeMedia.paused, el)) {
      return Promise.resolve(undefined);
    }
    // preload="none" parked at NETWORK_IDLE: play()
    // starts the fetch (explicit load), then waits.
    var network = nativeGet(nativeMedia.networkState, el);
    var currentSrc = nativeGet(nativeMedia.currentSrc, el);
    if (network === 1 && currentSrc &&
        nativeGet(nativeMedia.readyState, el) === 0 &&
        !nativeGet(nativeMedia.error, el)) {
      try {
        nativeCall(nativeMedia.load, el, []);
      } catch (e) { /* fall through to native play */ }
    }
    var result;
    try {
      result = nativeCall(nativeMedia.play, el, []);
    } catch (e) {
      return Promise.reject(e);
    }
    return Promise.resolve(result).then(
      function () { return undefined; },
      function (err) {
        var name = err && err.name;
        var net = nativeGet(nativeMedia.networkState, el);
        var src = nativeGet(nativeMedia.currentSrc, el);
        var hasError = !!nativeGet(nativeMedia.error, el);
        if (name === "NotSupportedError" && src &&
            !hasError && (net === 1 || net === 2)) {
          // Still loading: the promise settles when
          // playback can begin (canplay/playing), or
          // rejects on error/pause/load interruption.
          if (!slot.pendingPlay) {
            slot.pendingPlay = {};
            slot.pendingPlay.promise = new Promise(
              function (resolve, reject) {
                slot.pendingPlay.resolve = resolve;
                slot.pendingPlay.reject = reject;
              });
          }
          return slot.pendingPlay.promise;
        }
        throw err;
      });
  }, 0);
  defMethod(MediaProto, "pause", function () {
    mediaBrand(this, "pause");
    var slot = ensureMediaSlot(this);
    interruptPendingPlay(slot,
      "play() was interrupted by a call to pause()");
    return nativeCall(nativeMedia.pause, this, []);
  }, 0);
  var MediaCtor = replaceIllegalCtor(
    "HTMLMediaElement", MediaProto, G.HTMLElement);
  [["NETWORK_EMPTY", 0], ["NETWORK_IDLE", 1],
   ["NETWORK_LOADING", 2], ["NETWORK_NO_SOURCE", 3],
   ["HAVE_NOTHING", 0], ["HAVE_METADATA", 1],
   ["HAVE_CURRENT_DATA", 2], ["HAVE_FUTURE_DATA", 3],
   ["HAVE_ENOUGH_DATA", 4]].forEach(function (pair) {
    defConst(MediaCtor, pair[0], pair[1]);
    defConst(MediaProto, pair[0], pair[1]);
  });


  // HTMLVideoElement / HTMLAudioElement.
  function videoBrand(obj, member) {
    if (!obj || typeof obj !== "object" ||
        !protoIncludes(VideoProto, obj) ||
        obj.tagName !== "VIDEO") {
      throw brandError("HTMLVideoElement", member);
    }
    return obj;
  }
  ["width", "height"].forEach(function (name) {
    defAccessor(VideoProto, name,
      function () {
        videoBrand(this, name);
        var raw = this.getAttribute(name);
        var n = raw === null ? 0 : Number(raw);
        return isFinite(n) && n > 0
          ? Math.floor(n) : 0;
      },
      function (value) {
        videoBrand(this, name);
        this.setAttribute(name,
          String(toUint32(value)));
      });
  });
  ["videoWidth", "videoHeight"].forEach(function (name) {
    defGetter(VideoProto, name, function () {
      videoBrand(this, name);
      return nativeGet(nativeVideo[name], this) || 0;
    });
  });
  defAccessor(VideoProto, "poster",
    function () {
      videoBrand(this, "poster");
      return nativeGet(nativeVideo.poster, this) || "";
    },
    function (value) {
      videoBrand(this, "poster");
      nativeSet(nativeVideo.poster, this,
        domString(value));
    });
  [["playsInline", "playsinline"],
   ["disablePictureInPicture",
    "disablepictureinpicture"]].forEach(
    function (pair) {
      defAccessor(VideoProto, pair[0],
        function () {
          videoBrand(this, pair[0]);
          return reflectBool(this, pair[1]);
        },
        function (value) {
          videoBrand(this, pair[0]);
          setReflectBool(this, pair[1], !!value);
        });
    });
  defMethod(VideoProto, "requestPictureInPicture",
    function () {
      videoBrand(this, "requestPictureInPicture");
      return Promise.reject(domError(
        "NotSupportedError",
        "picture-in-picture is not supported"));
    }, 0);
  defMethod(VideoProto, "getVideoPlaybackQuality",
    function () {
      videoBrand(this, "getVideoPlaybackQuality");
      var now = 0;
      try {
        now = G.performance && G.performance.now
          ? G.performance.now() : 0;
      } catch (e) { now = 0; }
      return {
        creationTime: now,
        totalVideoFrames: 0,
        droppedVideoFrames: 0,
        corruptedVideoFrames: 0
      };
    }, 0);
  var VideoCtor = replaceIllegalCtor(
    "HTMLVideoElement", VideoProto, MediaCtor);
  var AudioElementCtor = replaceIllegalCtor(
    "HTMLAudioElement", AudioProto, MediaCtor);
  void VideoCtor;

  // Audio constructor: preload="auto" is stamped as
  // the content attribute so the family preload
  // reflection reads "auto" (spec constructor steps).
  var familyAudioCtor = null;
  function installAudioCtor(NativeAudio) {
    var AudioCtor = function Audio() {
      var src = arguments[0];
      if (!(this instanceof AudioCtor)) {
        throw new TypeError("Failed to construct " +
          "'Audio': Please use the 'new' operator, " +
          "this DOM object constructor cannot be " +
          "called as a function.");
      }
      var el = Reflect.construct(NativeAudio,
        src === undefined ? [] : [src]);
      try {
        if (!el.hasAttribute("preload")) {
          el.setAttribute("preload", "auto");
        }
      } catch (e) {}
      return el;
    };
    finishCtor(AudioCtor, "Audio", 0, AudioProto);
    Object.setPrototypeOf(AudioCtor, AudioElementCtor);
    // finishCtor tagged AudioProto "Audio"; the
    // element interface tag is HTMLAudioElement.
    setTag(AudioProto, "HTMLAudioElement");
    familyAudioCtor = AudioCtor;
    defGlobal("Audio", AudioCtor);
  }
  if (typeof G.Audio === "function") {
    installAudioCtor(G.Audio);
  }

  // ---------- HTMLTrackElement ----------
  if (typeof G.HTMLTrackElement === "function") {
    var TrackProto = G.HTMLTrackElement.prototype;
    clearProto(TrackProto, G.HTMLTrackElement);
    try {
      Object.setPrototypeOf(TrackProto,
        G.HTMLElement.prototype);
    } catch (e) {}
    function trackElBrand(obj, member) {
      if (!obj || typeof obj !== "object" ||
          !protoIncludes(TrackProto, obj) ||
          obj.tagName !== "TRACK") {
        throw brandError("HTMLTrackElement", member);
      }
      return obj;
    }
    defAccessor(TrackProto, "kind",
      function () {
        trackElBrand(this, "kind");
        var raw = (this.getAttribute("kind") || "")
          .toLowerCase();
        return TRACK_KINDS.indexOf(raw) >= 0
          ? raw : "subtitles";
      },
      function (value) {
        trackElBrand(this, "kind");
        this.setAttribute("kind", domString(value));
      });
    defAccessor(TrackProto, "src",
      function () {
        trackElBrand(this, "src");
        return resolveReflectUrl(this, "src");
      },
      function (value) {
        trackElBrand(this, "src");
        this.setAttribute("src", domString(value));
      });
    ["srclang", "label"].forEach(function (name) {
      defAccessor(TrackProto, name,
        function () {
          trackElBrand(this, name);
          return this.getAttribute(name) || "";
        },
        function (value) {
          trackElBrand(this, name);
          this.setAttribute(name, domString(value));
        });
    });
    defAccessor(TrackProto, "default",
      function () {
        trackElBrand(this, "default");
        return reflectBool(this, "default");
      },
      function (value) {
        trackElBrand(this, "default");
        setReflectBool(this, "default", !!value);
      });
    defGetter(TrackProto, "readyState", function () {
      trackElBrand(this, "readyState");
      var parent = this.parentNode;
      if (!parent || !isMediaElement(parent)) return 0;
      var slot = ensureMediaSlot(parent);
      var plain = [];
      try {
        plain = nativeGet(nativeMedia.textTracks,
          parent) || [];
      } catch (e) { plain = []; }
      var index = 0;
      for (var i = 0; i < parent.childNodes.length; i++) {
        var child = parent.childNodes[i];
        if (child === this) break;
        if (child.tagName === "TRACK") index++;
      }
      void slot;
      if (index < plain.length) return 2;
      return this.getAttribute("src") ? 1 : 0;
    });
    defGetter(TrackProto, "track", function () {
      trackElBrand(this, "track");
      var parent = this.parentNode;
      if (parent && isMediaElement(parent)) {
        var slot = ensureMediaSlot(parent);
        computeTracks(parent, slot);
      }
      return trackElementTrack(this);
    });
    var TrackCtor = replaceIllegalCtor(
      "HTMLTrackElement", TrackProto, G.HTMLElement);
    [["NONE", 0], ["LOADING", 1], ["LOADED", 2],
     ["ERROR", 3]].forEach(function (pair) {
      defConst(TrackCtor, pair[0], pair[1]);
      defConst(TrackProto, pair[0], pair[1]);
    });
  }

  // ---------- MSE shape (MediaSource/SourceBuffer) --
  var mseAdopted = new WeakSet();
  var mseHandlerSlots = new WeakMap();
  function adoptMse(obj, handlerNames) {
    if (!obj || typeof obj !== "object") return obj;
    mseAdopted.add(obj);
    (handlerNames || []).forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(obj, name);
      if (desc && desc.configurable) {
        try { delete obj[name]; } catch (e) {}
      }
    });
    return obj;
  }
  function mseBrand(obj, proto, iface, member) {
    if (!obj || typeof obj !== "object" ||
        !protoIncludes(proto, obj) ||
        !mseAdopted.has(obj)) {
      throw brandError(iface, member);
    }
    return obj;
  }
  function defNativeHandler(proto, iface, prop) {
    var type = prop.slice(2);
    defAccessor(proto, prop,
      function () {
        var slot = mseHandlerSlots.get(this);
        return slot && slot[prop] ? slot[prop] : null;
      },
      function (fn) {
        if (!mseAdopted.has(this)) {
          throw brandError(iface, prop);
        }
        var slot = mseHandlerSlots.get(this);
        if (!slot) {
          slot = {};
          mseHandlerSlots.set(this, slot);
        }
        var old = slot[prop];
        if (old) {
          try {
            EventTargetProto.removeEventListener.call(
              this, type, old);
          } catch (e) {}
        }
        slot[prop] = typeof fn === "function" ? fn : null;
        if (slot[prop]) {
          EventTargetProto.addEventListener.call(
            this, type, slot[prop]);
        }
      });
  }
  if (typeof G.MediaSource === "function" &&
      typeof G.SourceBuffer === "function") {
    var MsProto = G.MediaSource.prototype;
    var SbProto = G.SourceBuffer.prototype;
    var SbListProto = G.SourceBufferList.prototype;
    var nativeMs = captureAll(MsProto);
    var nativeSb = captureAll(SbProto);
    var NativeMediaSource = G.MediaSource;
    clearProto(MsProto, G.MediaSource);
    clearProto(SbProto, G.SourceBuffer);
    clearProto(SbListProto, G.SourceBufferList);
    try {
      Object.setPrototypeOf(MsProto, EventTargetProto);
      Object.setPrototypeOf(SbProto, EventTargetProto);
      Object.setPrototypeOf(SbListProto, EventTargetProto);
    } catch (e) {}

    defGetter(MsProto, "sourceBuffers", function () {
      mseBrand(this, MsProto, "MediaSource",
        "sourceBuffers");
      return adoptMse(nativeGet(nativeMs.sourceBuffers,
        this), ["onaddsourcebuffer",
        "onremovesourcebuffer"]);
    });
    defGetter(MsProto, "activeSourceBuffers", function () {
      mseBrand(this, MsProto, "MediaSource",
        "activeSourceBuffers");
      return adoptMse(nativeGet(
        nativeMs.activeSourceBuffers, this),
        ["onaddsourcebuffer", "onremovesourcebuffer"]);
    });
    defGetter(MsProto, "readyState", function () {
      mseBrand(this, MsProto, "MediaSource", "readyState");
      return nativeGet(nativeMs.readyState, this);
    });
    defAccessor(MsProto, "duration",
      function () {
        mseBrand(this, MsProto, "MediaSource", "duration");
        return nativeGet(nativeMs.duration, this);
      },
      function (value) {
        mseBrand(this, MsProto, "MediaSource", "duration");
        var n = toDouble(value);
        if (isNaN(n)) {
          throw new TypeError("MediaSource.duration: " +
            "value is not a finite number");
        }
        nativeSet(nativeMs.duration, this, n);
      });
    defMethod(MsProto, "addSourceBuffer", function (type) {
      mseBrand(this, MsProto, "MediaSource",
        "addSourceBuffer");
      if (arguments.length < 1) {
        throw new TypeError("MediaSource." +
          "addSourceBuffer: 1 argument required, " +
          "but only 0 present.");
      }
      var sb = nativeCall(nativeMs.addSourceBuffer, this,
        [domString(type)]);
      return adoptMse(sb, ["onupdatestart", "onupdate",
        "onupdateend", "onerror", "onabort"]);
    }, 1);
    defMethod(MsProto, "removeSourceBuffer",
      function (sb) {
        mseBrand(this, MsProto, "MediaSource",
          "removeSourceBuffer");
        if (!sb || typeof sb !== "object" ||
            !protoIncludes(SbProto, sb)) {
          throw new TypeError("MediaSource." +
            "removeSourceBuffer: argument is not a " +
            "SourceBuffer");
        }
        return nativeCall(nativeMs.removeSourceBuffer,
          this, [sb]);
      }, 1);
    defMethod(MsProto, "endOfStream", function (error) {
      mseBrand(this, MsProto, "MediaSource",
        "endOfStream");
      if (error !== undefined &&
          error !== "network" && error !== "decode") {
        throw new TypeError("endOfStream error must " +
          "be network or decode");
      }
      return nativeCall(nativeMs.endOfStream, this,
        [error]);
    }, 0);
    defMethod(MsProto, "setLiveSeekableRange",
      function (start, end) {
        mseBrand(this, MsProto, "MediaSource",
          "setLiveSeekableRange");
        return nativeCall(nativeMs.setLiveSeekableRange,
          this, [toDouble(start), toDouble(end)]);
      }, 2);
    defMethod(MsProto, "clearLiveSeekableRange",
      function () {
        mseBrand(this, MsProto, "MediaSource",
          "clearLiveSeekableRange");
        return nativeCall(
          nativeMs.clearLiveSeekableRange, this, []);
      }, 0);
    defNativeHandler(MsProto, "MediaSource",
      "onsourceopen");
    defNativeHandler(MsProto, "MediaSource",
      "onsourceended");
    defNativeHandler(MsProto, "MediaSource",
      "onsourceclose");
    var MediaSourceCtor = function MediaSource() {
      if (!(this instanceof MediaSourceCtor)) {
        throw new TypeError("Failed to construct " +
          "'MediaSource': Please use the 'new' " +
          "operator, this DOM object constructor " +
          "cannot be called as a function.");
      }
      var obj = Reflect.construct(NativeMediaSource, []);
      adoptMse(obj, ["onsourceopen", "onsourceended",
        "onsourceclose"]);
      var thisProto = Object.getPrototypeOf(this);
      if (thisProto && thisProto !== MsProto) {
        try {
          Object.setPrototypeOf(obj, thisProto);
        } catch (e) {}
      }
      return obj;
    };
    finishCtor(MediaSourceCtor, "MediaSource", 0, MsProto);
    Object.setPrototypeOf(MediaSourceCtor, G.EventTarget);
    defMethod(MediaSourceCtor, "isTypeSupported",
      function (type) {
        if (arguments.length < 1) {
          throw new TypeError("MediaSource." +
            "isTypeSupported: 1 argument required, " +
            "but only 0 present.");
        }
        return NativeMediaSource.isTypeSupported(
          domString(type));
      }, 1);
    defGlobal("MediaSource", MediaSourceCtor);

    var sbTrackCache = new WeakMap();
    function sbAvTracks(sb, kind) {
      var cache = sbTrackCache.get(sb);
      if (!cache) {
        cache = { audio: null, video: null,
                  text: null, byKey: {} };
        sbTrackCache.set(sb, cache);
      }
      if (kind === "text") {
        if (!cache.text) {
          cache.text = TextTrackListFamily.make(
            function () { return []; });
        }
        return cache.text;
      }
      var plain = nativeGet(
        kind === "audio" ? nativeSb.audioTracks
                         : nativeSb.videoTracks, sb);
      var items = [];
      var len = plain ? plain.length || 0 : 0;
      for (var i = 0; i < len; i++) {
        var p = plain[i];
        var key = kind + "|" + p.id + "|" + p.label +
          "|" + p.language;
        if (!cache.byKey[key]) {
          cache.byKey[key] = makeAvTrack(
            kind === "audio" ? AudioTrackProto
                             : VideoTrackProto,
            p, kind === "audio" ? "enabled" : "selected");
        }
        items.push(cache.byKey[key]);
      }
      cache[kind + "Items"] = items;
      if (!cache[kind]) {
        var family = kind === "audio"
          ? AudioTrackListFamily : VideoTrackListFamily;
        cache[kind] = family.make(function () {
          sbAvTracks(sb, kind);
          return cache[kind + "Items"] || [];
        });
      }
      return cache[kind];
    }
    defAccessor(SbProto, "mode",
      function () {
        mseBrand(this, SbProto, "SourceBuffer", "mode");
        return nativeGet(nativeSb.mode, this);
      },
      function (value) {
        mseBrand(this, SbProto, "SourceBuffer", "mode");
        nativeSet(nativeSb.mode, this, domString(value));
      });
    defGetter(SbProto, "updating", function () {
      mseBrand(this, SbProto, "SourceBuffer", "updating");
      return nativeGet(nativeSb.updating, this);
    });
    defGetter(SbProto, "buffered", function () {
      mseBrand(this, SbProto, "SourceBuffer", "buffered");
      return makeTimeRanges(rangesOfPlain(
        nativeGet(nativeSb.buffered, this)));
    });
    defAccessor(SbProto, "timestampOffset",
      function () {
        mseBrand(this, SbProto, "SourceBuffer",
          "timestampOffset");
        return nativeGet(nativeSb.timestampOffset, this);
      },
      function (value) {
        mseBrand(this, SbProto, "SourceBuffer",
          "timestampOffset");
        nativeSet(nativeSb.timestampOffset, this,
          toDouble(value));
      });
    ["appendWindowStart", "appendWindowEnd"].forEach(
      function (name) {
        defAccessor(SbProto, name,
          function () {
            mseBrand(this, SbProto, "SourceBuffer", name);
            return nativeGet(nativeSb[name], this);
          },
          function (value) {
            mseBrand(this, SbProto, "SourceBuffer", name);
            nativeSet(nativeSb[name], this,
              toDouble(value));
          });
      });
    defGetter(SbProto, "audioTracks", function () {
      mseBrand(this, SbProto, "SourceBuffer",
        "audioTracks");
      return sbAvTracks(this, "audio");
    });
    defGetter(SbProto, "videoTracks", function () {
      mseBrand(this, SbProto, "SourceBuffer",
        "videoTracks");
      return sbAvTracks(this, "video");
    });
    defGetter(SbProto, "textTracks", function () {
      mseBrand(this, SbProto, "SourceBuffer",
        "textTracks");
      return sbAvTracks(this, "text");
    });
    defMethod(SbProto, "appendBuffer", function (data) {
      mseBrand(this, SbProto, "SourceBuffer",
        "appendBuffer");
      if (arguments.length < 1) {
        throw new TypeError("SourceBuffer." +
          "appendBuffer: 1 argument required, but " +
          "only 0 present.");
      }
      return nativeCall(nativeSb.appendBuffer, this,
        [data]);
    }, 1);
    defMethod(SbProto, "remove", function (start, end) {
      mseBrand(this, SbProto, "SourceBuffer", "remove");
      return nativeCall(nativeSb.remove, this,
        [toDouble(start), toDouble(end)]);
    }, 2);
    defMethod(SbProto, "abort", function () {
      mseBrand(this, SbProto, "SourceBuffer", "abort");
      return nativeCall(nativeSb.abort, this, []);
    }, 0);
    defMethod(SbProto, "changeType", function (type) {
      mseBrand(this, SbProto, "SourceBuffer",
        "changeType");
      if (arguments.length < 1) {
        throw new TypeError("SourceBuffer.changeType: " +
          "1 argument required, but only 0 present.");
      }
      return nativeCall(nativeSb.changeType, this,
        [domString(type)]);
    }, 1);
    ["onupdatestart", "onupdate", "onupdateend",
     "onerror", "onabort"].forEach(function (name) {
      defNativeHandler(SbProto, "SourceBuffer", name);
    });
    var SourceBufferCtor =
      illegalCtor("SourceBuffer", SbProto);
    finishCtor(SourceBufferCtor, "SourceBuffer", 0,
      SbProto);
    Object.setPrototypeOf(SourceBufferCtor, G.EventTarget);
    defGlobal("SourceBuffer", SourceBufferCtor);

    defGetter(SbListProto, "length", function () {
      mseBrand(this, SbListProto, "SourceBufferList",
        "length");
      var desc = Object.getOwnPropertyDescriptor(this,
        "length");
      return desc ? desc.value : 0;
    });
    defNativeHandler(SbListProto, "SourceBufferList",
      "onaddsourcebuffer");
    defNativeHandler(SbListProto, "SourceBufferList",
      "onremovesourcebuffer");
    var SourceBufferListCtor =
      illegalCtor("SourceBufferList", SbListProto);
    finishCtor(SourceBufferListCtor, "SourceBufferList",
      0, SbListProto);
    Object.setPrototypeOf(SourceBufferListCtor,
      G.EventTarget);
    defGlobal("SourceBufferList", SourceBufferListCtor);
  }

  // ---------- ShadowRoot / HTMLSlotElement ----------
  if (typeof G.ShadowRoot === "function") {
    var ShadowProto = G.ShadowRoot.prototype;
    var nativeShadow = captureAll(ShadowProto);
    clearProto(ShadowProto, G.ShadowRoot);
    try {
      Object.setPrototypeOf(ShadowProto,
        G.DocumentFragment.prototype);
    } catch (e) {}
    function shadowBrand(obj, member) {
      if (!obj || typeof obj !== "object" ||
          !protoIncludes(ShadowProto, obj) ||
          obj.nodeType !== 11 ||
          !nativeGet(nativeShadow.host, obj)) {
        throw brandError("ShadowRoot", member);
      }
      return obj;
    }
    ["host", "mode", "delegatesFocus", "clonable",
     "serializable", "slotAssignment",
     "activeElement"].forEach(function (name) {
      defGetter(ShadowProto, name, function () {
        shadowBrand(this, name);
        var v = nativeGet(nativeShadow[name], this);
        return v === undefined ? null : v;
      });
    });
    defAccessor(ShadowProto, "innerHTML",
      function () {
        shadowBrand(this, "innerHTML");
        return nativeGet(nativeShadow.innerHTML, this);
      },
      function (value) {
        shadowBrand(this, "innerHTML");
        nativeSet(nativeShadow.innerHTML, this,
          domString(value));
      });
    defMethod(ShadowProto, "getElementById",
      function (id) {
        shadowBrand(this, "getElementById");
        if (arguments.length < 1) {
          throw new TypeError("ShadowRoot." +
            "getElementById: 1 argument required, " +
            "but only 0 present.");
        }
        return nativeCall(nativeShadow.getElementById,
          this, [domString(id)]);
      }, 1);
    defMethod(ShadowProto, "elementFromPoint",
      function (x, y) {
        shadowBrand(this, "elementFromPoint");
        var nx = toDouble(x), ny = toDouble(y);
        if (nativeShadow.elementFromPoint) {
          return nativeCall(
            nativeShadow.elementFromPoint, this,
            [nx, ny]);
        }
        var doc = null;
        try { doc = G.document; } catch (e) {}
        if (doc && typeof doc.elementFromPoint ===
            "function") {
          var hit = doc.elementFromPoint(nx, ny);
          if (!hit) return null;
          if (hit === this.host || this.contains(hit)) {
            return hit;
          }
          return null;
        }
        return null;
      }, 2);
    defMethod(ShadowProto, "elementsFromPoint",
      function (x, y) {
        shadowBrand(this, "elementsFromPoint");
        var hit = this.elementFromPoint(x, y);
        return hit ? [hit] : [];
      }, 2);
    defMethod(ShadowProto, "getSelection", function () {
      shadowBrand(this, "getSelection");
      var doc = null;
      try { doc = G.document; } catch (e) {}
      if (doc && typeof doc.getSelection === "function") {
        return doc.getSelection();
      }
      return null;
    }, 0);
    var sheetListSlots = new WeakMap();
    defGetter(ShadowProto, "styleSheets", function () {
      shadowBrand(this, "styleSheets");
      var proto = typeof G.StyleSheetList === "function"
        ? G.StyleSheetList.prototype : Object.prototype;
      return makeListProxy(proto, function () {
        return [];
      }, sheetListSlots);
    });
    // adoptedStyleSheets: wrap the native accessor
    // when present (tok prelude / css_obs), else own
    // the per-root storage (QuickJS defers its
    // api178 version to document attach, after this
    // family; defining it here keeps shape + order).
    var adoptedSheetsByRoot = new WeakMap();
    defAccessor(ShadowProto, "adoptedStyleSheets",
      function () {
        shadowBrand(this, "adoptedStyleSheets");
        if (nativeShadow.adoptedStyleSheets) {
          return nativeGet(
            nativeShadow.adoptedStyleSheets, this);
        }
        return (adoptedSheetsByRoot.get(this) || [])
          .slice();
      },
      function (value) {
        shadowBrand(this, "adoptedStyleSheets");
        if (nativeShadow.adoptedStyleSheets) {
          nativeSet(nativeShadow.adoptedStyleSheets,
            this, value);
          return;
        }
        var sheets = [];
        var length = value &&
            typeof value.length === "number"
          ? value.length : 0;
        for (var i = 0; i < length; i++) {
          sheets.push(value[i]);
        }
        adoptedSheetsByRoot.set(this, sheets);
        try {
          var old = this.querySelectorAll(
            "style[data-pluto-adopted]");
          Array.prototype.forEach.call(old,
            function (el) { el.remove(); });
          var doc = G.document;
          var root = this;
          sheets.forEach(function (sheet) {
            if (!sheet || sheet.disabled) return;
            var text = "";
            try {
              var rules = sheet.cssRules;
              for (var j = 0; j < rules.length; j++) {
                text += rules[j].cssText + "\n";
              }
            } catch (e) { text = sheet._text || ""; }
            var el = doc.createElement("style");
            el.setAttribute("data-pluto-adopted", "");
            el.textContent = text;
            root.appendChild(el);
          });
        } catch (e) { /* storage still recorded */ }
      });
    replaceIllegalCtor("ShadowRoot", ShadowProto,
      G.DocumentFragment);

    // Element.attachShadow / shadowRoot validation
    // normalisation (native messages already agree).
    var ElementProto = G.Element.prototype;
    var nativeAttach = captureDesc(ElementProto,
      "attachShadow");
    var nativeShadowRootDesc = captureDesc(ElementProto,
      "shadowRoot");
    if (nativeAttach) {
      defMethod(ElementProto, "attachShadow",
        function (options) {
          if (!protoIncludes(ElementProto, this)) {
            throw brandError("Element", "attachShadow");
          }
          if (!options || typeof options !== "object") {
            throw new TypeError("attachShadow requires " +
              "an options object with a mode");
          }
          if (options.mode !== "open" &&
              options.mode !== "closed") {
            throw new TypeError("attachShadow mode " +
              "must be \"open\" or \"closed\"");
          }
          if (options.slotAssignment !== undefined &&
              options.slotAssignment !== "named" &&
              options.slotAssignment !== "manual") {
            throw new TypeError("attachShadow " +
              "slotAssignment must be \"named\" or " +
              "\"manual\"");
          }
          return nativeCall(nativeAttach, this, [{
            mode: options.mode,
            delegatesFocus: !!options.delegatesFocus,
            clonable: !!options.clonable,
            serializable: !!options.serializable,
            slotAssignment: options.slotAssignment
          }]);
        }, 1);
    }
    if (nativeShadowRootDesc) {
      defGetter(ElementProto, "shadowRoot", function () {
        if (!protoIncludes(ElementProto, this)) {
          throw brandError("Element", "shadowRoot");
        }
        return nativeGet(nativeShadowRootDesc, this);
      });
    }
  }
  if (typeof G.HTMLSlotElement === "function") {
    var SlotProto = G.HTMLSlotElement.prototype;
    var nativeSlot = captureAll(SlotProto);
    clearProto(SlotProto, G.HTMLSlotElement);
    try {
      Object.setPrototypeOf(SlotProto,
        G.HTMLElement.prototype);
    } catch (e) {}
    function slotBrand(obj, member) {
      if (!obj || typeof obj !== "object" ||
          !protoIncludes(SlotProto, obj) ||
          obj.tagName !== "SLOT") {
        throw brandError("HTMLSlotElement", member);
      }
      return obj;
    }
    defAccessor(SlotProto, "name",
      function () {
        slotBrand(this, "name");
        return this.getAttribute("name") || "";
      },
      function (value) {
        slotBrand(this, "name");
        this.setAttribute("name", domString(value));
      });
    ["assignedNodes", "assignedElements"].forEach(
      function (name) {
        defMethod(SlotProto, name, function (options) {
          slotBrand(this, name);
          var flatten = !!(options &&
            typeof options === "object" &&
            options.flatten);
          return nativeCall(nativeSlot[name], this,
            [{ flatten: flatten }]);
        }, 0);
      });
    defMethod(SlotProto, "assign", function () {
      slotBrand(this, "assign");
      var args = [];
      for (var i = 0; i < arguments.length; i++) {
        var node = arguments[i];
        if (!node || typeof node !== "object" ||
            !protoIncludes(G.Node.prototype, node)) {
          throw new TypeError("HTMLSlotElement.assign: " +
            "argument is not a Node");
        }
        args.push(node);
      }
      return nativeCall(nativeSlot.assign, this, args);
    }, 0);
    replaceIllegalCtor("HTMLSlotElement", SlotProto,
      G.HTMLElement);
  }

  // ---------- CustomElementRegistry ----------
  var formAssociatedCtors = new WeakMap();
  if (typeof G.CustomElementRegistry === "function" &&
      G.customElements) {
    var RegistryProto = G.CustomElementRegistry.prototype;
    var nativeRegistry = captureAll(RegistryProto);
    var registryInstance = G.customElements;
    clearProto(RegistryProto, G.CustomElementRegistry);
    function registryBrand(obj, member) {
      if (obj !== registryInstance) {
        throw new TypeError("Illegal invocation");
      }
      void member;
      return obj;
    }
    defMethod(RegistryProto, "define",
      function (name, ctor, options) {
        registryBrand(this, "define");
        if (arguments.length < 2) {
          throw new TypeError("CustomElementRegistry." +
            "define: 2 arguments required, but only " +
            arguments.length + " present.");
        }
        if (ctor && (typeof ctor === "function" ||
                     typeof ctor === "object")) {
          var observed = ctor.observedAttributes;
          if (observed !== undefined &&
              observed !== null &&
              typeof observed[Symbol.iterator] !==
                "function") {
            throw new TypeError("CustomElementRegistry" +
              ".define: observedAttributes is not " +
              "iterable");
          }
          formAssociatedCtors.set(ctor,
            !!ctor.formAssociated);
        }
        var result = nativeCall(nativeRegistry.define,
          this, [domString(name), ctor, options]);
        // Tok upgrade runs the constructor but leaves
        // the element on HTMLElement.prototype;
        // transplant upgraded instances onto the
        // defined prototype (QuickJS already does).
        try {
          var els = G.document &&
            G.document.querySelectorAll(domString(name));
          if (els && ctor && ctor.prototype) {
            Array.prototype.forEach.call(els,
              function (el) {
                if (!(el instanceof ctor)) {
                  try {
                    Object.setPrototypeOf(el,
                      ctor.prototype);
                  } catch (e) {}
                }
              });
          }
        } catch (e) {}
        return result;
      }, 2);
    defMethod(RegistryProto, "get", function (name) {
      registryBrand(this, "get");
      if (arguments.length < 1) {
        throw new TypeError("CustomElementRegistry." +
          "get: 1 argument required, but only 0 " +
          "present.");
      }
      return nativeCall(nativeRegistry.get, this,
        [domString(name)]);
    }, 1);
    defMethod(RegistryProto, "getName", function (ctor) {
      registryBrand(this, "getName");
      if (typeof nativeRegistry.getName === "object" &&
          nativeRegistry.getName &&
          typeof nativeRegistry.getName.value ===
            "function") {
        return nativeCall(nativeRegistry.getName, this,
          [ctor]);
      }
      return null;
    }, 1);
    defMethod(RegistryProto, "whenDefined",
      function (name) {
        registryBrand(this, "whenDefined");
        if (arguments.length < 1) {
          return Promise.reject(new TypeError(
            "CustomElementRegistry.whenDefined: 1 " +
            "argument required, but only 0 present."));
        }
        return nativeCall(nativeRegistry.whenDefined,
          this, [domString(name)]);
      }, 1);
    defMethod(RegistryProto, "upgrade", function (root) {
      registryBrand(this, "upgrade");
      if (!root || typeof root !== "object" ||
          !protoIncludes(G.Node.prototype, root)) {
        throw new TypeError("upgrade root is not a Node");
      }
      return nativeCall(nativeRegistry.upgrade, this,
        [root]);
    }, 1);
    replaceIllegalCtor("CustomElementRegistry",
      RegistryProto, null);
    Object.defineProperty(G, "customElements", {
      value: registryInstance, writable: true,
      configurable: true, enumerable: true
    });
  }
  if (typeof G.HTMLElement === "function") {
    try {
      Object.defineProperty(G.HTMLElement, "name",
        { value: "HTMLElement" });
      Object.defineProperty(G.HTMLElement, "length",
        { value: 0 });
      Object.setPrototypeOf(G.HTMLElement, G.Element);
    } catch (e) {}
  }

  // ---------- Screen / ScreenOrientation ----------
  if (typeof G.Screen === "function" && G.screen) {
    var ScreenProto = G.Screen.prototype;
    var nativeScreen = captureAll(ScreenProto);
    var screenInstance = G.screen;
    clearProto(ScreenProto, G.Screen);
    function screenBrand(obj, member) {
      if (obj !== screenInstance) {
        throw brandError("Screen", member);
      }
      return obj;
    }
    ["width", "height", "availWidth", "availHeight",
     "colorDepth", "pixelDepth"].forEach(function (name) {
      defGetter(ScreenProto, name, function () {
        screenBrand(this, name);
        var v = nativeGet(nativeScreen[name], this);
        return typeof v === "number" ? v : 0;
      });
    });
    defGetter(ScreenProto, "availLeft", function () {
      screenBrand(this, "availLeft");
      return 0;
    });
    defGetter(ScreenProto, "availTop", function () {
      screenBrand(this, "availTop");
      return 0;
    });
    defGetter(ScreenProto, "isExtended", function () {
      screenBrand(this, "isExtended");
      return false;
    });
    defGetter(ScreenProto, "orientation", function () {
      screenBrand(this, "orientation");
      return nativeGet(nativeScreen.orientation, this);
    });
    replaceIllegalCtor("Screen", ScreenProto, null);
    Object.defineProperty(G, "screen", {
      value: screenInstance, writable: true,
      configurable: true, enumerable: true
    });
  }
  if (typeof G.ScreenOrientation === "function" &&
      G.screen && G.screen.orientation) {
    var OrientationProto = G.ScreenOrientation.prototype;
    var nativeOrientation = captureAll(OrientationProto);
    var orientationInstance = G.screen.orientation;
    clearProto(OrientationProto, G.ScreenOrientation);
    try {
      Object.setPrototypeOf(OrientationProto,
        EventTargetProto);
    } catch (e) {}
    var orientationSlot = newSlot({});
    function orientationBrand(obj, member) {
      if (obj !== orientationInstance) {
        throw brandError("ScreenOrientation", member);
      }
      return orientationSlot;
    }
    defGetter(OrientationProto, "type", function () {
      orientationBrand(this, "type");
      var v = nativeGet(nativeOrientation.type, this);
      return typeof v === "string"
        ? v : "landscape-primary";
    });
    defGetter(OrientationProto, "angle", function () {
      orientationBrand(this, "angle");
      var v = nativeGet(nativeOrientation.angle, this);
      return typeof v === "number" ? v : 0;
    });
    defHandler(OrientationProto, orientationBrand,
      "onchange");
    defMethod(OrientationProto, "lock",
      function (orientation) {
        orientationBrand(this, "lock");
        var allowed = ["any", "natural", "landscape",
          "portrait", "portrait-primary",
          "portrait-secondary", "landscape-primary",
          "landscape-secondary"];
        var v = domString(orientation);
        if (allowed.indexOf(v) < 0) {
          throw new TypeError(
            "ScreenOrientation.lock: '" + v +
            "' is not a valid enum value");
        }
        return Promise.reject(domError(
          "NotSupportedError",
          "Screen orientation lock is not supported"));
      }, 1);
    defMethod(OrientationProto, "unlock", function () {
      orientationBrand(this, "unlock");
      return undefined;
    }, 0);
    defEventMethods(OrientationProto, "ScreenOrientation",
      orientationBrand);
    replaceIllegalCtor("ScreenOrientation",
      OrientationProto, G.EventTarget);
  }

  // ---------- ElementInternals / CustomStateSet ----
  var validitySlots = new WeakMap();
  var ValidityStateProto = Object.create(Object.prototype);
  var ValidityStateCtor =
    illegalCtor("ValidityState", ValidityStateProto);
  ["valueMissing", "typeMismatch", "patternMismatch",
   "tooLong", "tooShort", "rangeUnderflow",
   "rangeOverflow", "stepMismatch", "badInput",
   "customError", "valid"].forEach(function (name) {
    defGetter(ValidityStateProto, name, function () {
      var slot = validitySlots.get(this);
      if (!slot) throw brandError("ValidityState", name);
      return !!slot[name];
    });
  });
  finishCtor(ValidityStateCtor, "ValidityState", 0,
    ValidityStateProto);
  defGlobal("ValidityState", ValidityStateCtor);

  var internalsSlots = new WeakMap();
  var ElementInternalsProto =
    Object.create(Object.prototype);
  var ElementInternalsCtor = illegalCtor(
    "ElementInternals", ElementInternalsProto);
  var internalsSlot = slotGetter(internalsSlots,
    "ElementInternals");
  function nativeInternalsValue(slot, name) {
    var desc = slot.nativeDesc[name];
    if (!desc) return undefined;
    if (desc.get) return desc.get.call(slot.native);
    return desc.value;
  }
  defGetter(ElementInternalsProto, "shadowRoot",
    function () {
      var slot = internalsSlot(this, "shadowRoot");
      var v = nativeInternalsValue(slot, "shadowRoot");
      return v === undefined ? null : v;
    });
  defGetter(ElementInternalsProto, "form", function () {
    var slot = internalsSlot(this, "form");
    var v = nativeInternalsValue(slot, "form");
    return v === undefined ? null : v;
  });
  defGetter(ElementInternalsProto, "labels", function () {
    var slot = internalsSlot(this, "labels");
    if (!slot.labelsList) {
      var proto = typeof G.NodeList === "function"
        ? G.NodeList.prototype : Object.prototype;
      var slots = new WeakMap();
      slot.labelsList = makeListProxy(proto, function () {
        var v = nativeInternalsValue(slot, "labels");
        return v && v.length ? Array.prototype.slice
          .call(v) : [];
      }, slots);
    }
    return slot.labelsList;
  });
  defGetter(ElementInternalsProto, "states", function () {
    return internalsSlot(this, "states").statesObj;
  });
  defMethod(ElementInternalsProto, "setFormValue",
    function (value, state) {
      var slot = internalsSlot(this, "setFormValue");
      if (!slot.formAssociated) {
        throw domError("NotSupportedError",
          "setFormValue requires a form-associated " +
          "custom element");
      }
      var fn = nativeInternalsValue(slot, "setFormValue");
      if (typeof fn === "function") {
        fn.call(slot.native, value, state);
      }
      return undefined;
    }, 1);
  defMethod(ElementInternalsProto, "setValidity",
    function (flags, message, anchor) {
      var slot = internalsSlot(this, "setValidity");
      if (!slot.formAssociated) {
        throw domError("NotSupportedError",
          "setValidity requires a form-associated " +
          "custom element");
      }
      // Family mirror is authoritative (tok native
      // setValidity writes through a captured own
      // function whose this-binding does not stick).
      slot.validityFlags = flags || {};
      slot.validityMessage = message || "";
      var fn = nativeInternalsValue(slot, "setValidity");
      if (typeof fn === "function") {
        try { fn.call(slot.native, flags, message, anchor); }
        catch (e) {}
      }
      return undefined;
    }, 0);
  defGetter(ElementInternalsProto, "validity",
    function () {
      var slot = internalsSlot(this, "validity");
      var flags = slot.validityFlags || {};
      var plain = {};
      ["valueMissing", "typeMismatch", "patternMismatch",
       "tooLong", "tooShort", "rangeUnderflow",
       "rangeOverflow", "stepMismatch", "badInput",
       "customError"].forEach(function (name) {
        plain[name] = !!flags[name];
      });
      plain.valid = !Object.keys(plain).some(
        function (name) { return plain[name]; });
      var obj = Object.create(ValidityStateProto);
      validitySlots.set(obj, plain);
      return obj;
    });
  defGetter(ElementInternalsProto, "validationMessage",
    function () {
      var slot = internalsSlot(this,
        "validationMessage");
      return slot.validityMessage || "";
    });
  defGetter(ElementInternalsProto, "willValidate",
    function () {
      var slot = internalsSlot(this, "willValidate");
      if (!slot.formAssociated) return false;
      return !!nativeInternalsValue(slot, "willValidate");
    });
  defMethod(ElementInternalsProto, "checkValidity",
    function () {
      var slot = internalsSlot(this, "checkValidity");
      return this.validity.valid;
    }, 0);
  defMethod(ElementInternalsProto, "reportValidity",
    function () {
      var slot = internalsSlot(this, "reportValidity");
      return this.validity.valid;
    }, 0);
  finishCtor(ElementInternalsCtor, "ElementInternals", 0,
    ElementInternalsProto);
  defGlobal("ElementInternals", ElementInternalsCtor);

  var stateSetSlots = new WeakMap();
  var CustomStateSetProto = Object.create(Object.prototype);
  var CustomStateSetCtor =
    illegalCtor("CustomStateSet", CustomStateSetProto);
  var stateSetSlot = slotGetter(stateSetSlots,
    "CustomStateSet");
  // Family mirror is authoritative for size/iteration:
  // tok native states has no iterator and QuickJS
  // native size reads a different backing set.
  function stateSetValues(slot) {
    return (slot.values || []).slice();
  }
  defMethod(CustomStateSetProto, "add", function (state) {
    var slot = stateSetSlot(this, "add");
    var v = domString(state);
    if (!/^--(-|[A-Za-z_\u0080-\uFFFF])/.test(v)) {
      throw domError("SyntaxError",
        "custom state must start with '--'");
    }
    if (!slot.values) slot.values = [];
    if (slot.values.indexOf(v) < 0) slot.values.push(v);
    if (slot.fns.add) slot.fns.add.call(slot.nativeObj, v);
    return this;
  }, 1);
  defMethod(CustomStateSetProto, "delete",
    function (state) {
      var slot = stateSetSlot(this, "delete");
      var v = domString(state);
      if (!slot.values) slot.values = [];
      var i = slot.values.indexOf(v);
      if (i >= 0) slot.values.splice(i, 1);
      if (slot.fns.delete) {
        slot.fns.delete.call(slot.nativeObj, v);
      }
      return i >= 0;
    }, 1);
  defMethod(CustomStateSetProto, "has", function (state) {
    var slot = stateSetSlot(this, "has");
    return (slot.values || []).indexOf(
      domString(state)) >= 0;
  }, 1);
  defMethod(CustomStateSetProto, "clear", function () {
    var slot = stateSetSlot(this, "clear");
    slot.values = [];
    if (slot.fns.clear) slot.fns.clear.call(slot.nativeObj);
    return undefined;
  }, 0);
  defMethod(CustomStateSetProto, "forEach",
    function (callback, thisArg) {
      var slot = stateSetSlot(this, "forEach");
      if (typeof callback !== "function") {
        throw new TypeError("CustomStateSet.forEach: " +
          "callback is not a function");
      }
      var self = this;
      stateSetValues(slot).forEach(function (v) {
        callback.call(thisArg, v, v, self);
      });
      return undefined;
    }, 1);
  ["entries", "keys", "values"].forEach(function (kind) {
    defMethod(CustomStateSetProto, kind, function () {
      var slot = stateSetSlot(this, kind);
      var values = stateSetValues(slot);
      var i = 0;
      var iterator = {
        next: function () {
          if (i >= values.length) {
            return { value: undefined, done: true };
          }
          var v = values[i++];
          return {
            value: kind === "entries" ? [v, v] : v,
            done: false
          };
        }
      };
      iterator[Symbol.iterator] = function () {
        return this;
      };
      return iterator;
    }, 0);
  });
  Object.defineProperty(CustomStateSetProto,
    Symbol.iterator, {
      value: CustomStateSetProto.values, writable: true,
      configurable: true
    });
  defGetter(CustomStateSetProto, "size", function () {
    var slot = stateSetSlot(this, "size");
    return (slot.values || []).length;
  });
  finishCtor(CustomStateSetCtor, "CustomStateSet", 0,
    CustomStateSetProto);
  defGlobal("CustomStateSet", CustomStateSetCtor);

  var internalsByElement = new WeakMap();
  var familyAttachInternals = null;
  function installAttachInternals(nativeAttachInternals) {
    if (!nativeAttachInternals) return;
    familyAttachInternals = defMethod(
      G.Element.prototype, "attachInternals",
      function () {
        if (!protoIncludes(G.Element.prototype, this)) {
          throw brandError("Element", "attachInternals");
        }
        var tag = (this.tagName || "").toLowerCase();
        var ctor = null;
        try {
          ctor = G.customElements &&
            G.customElements.get(tag);
        } catch (e) { ctor = null; }
        if (!ctor || !(this instanceof ctor)) {
          throw domError("NotSupportedError",
            "attachInternals is only supported for " +
            "custom elements");
        }
        if (internalsByElement.has(this)) {
          throw domError("InvalidStateError",
            "attachInternals already called");
        }
        var native = nativeCall(nativeAttachInternals,
          this, []);
        var nativeDesc = {};
        Object.getOwnPropertyNames(native).forEach(
          function (name) {
            nativeDesc[name] =
              Object.getOwnPropertyDescriptor(native,
                name);
          });
        var statesObj = native.states;
        var slot = {
          native: native, nativeDesc: nativeDesc,
          element: this,
          formAssociated:
            !!formAssociatedCtors.get(ctor),
          statesObj: statesObj, labelsList: null
        };
        if (statesObj && typeof statesObj === "object") {
          var sizeDesc = Object
            .getOwnPropertyDescriptor(statesObj, "size");
          stateSetSlots.set(statesObj, {
            nativeObj: statesObj,
            fns: {
              add: statesObj.add,
              delete: statesObj.delete,
              has: statesObj.has,
              clear: statesObj.clear
            },
            sizeGet: sizeDesc ? sizeDesc.get : null,
            iteratorFn: statesObj[Symbol.iterator]
          });
          try {
            Object.setPrototypeOf(statesObj,
              CustomStateSetProto);
          } catch (e) {}
          // Own add/delete/has/clear/size/iterator on
          // the native states object would shadow the
          // proto; capture is via slot.native itself.
          ["add", "delete", "has", "clear", "size"]
            .forEach(function (name) {
              var desc = Object
                .getOwnPropertyDescriptor(statesObj,
                  name);
              if (desc && desc.configurable) {
                try { delete statesObj[name]; }
                catch (e) {}
              }
            });
          try {
            delete statesObj[Symbol.iterator];
          } catch (e) {}
        }
        internalsSlots.set(native, slot);
        try {
          Object.setPrototypeOf(native,
            ElementInternalsProto);
        } catch (e) {}
        ["shadowRoot", "form", "labels", "states",
         "setFormValue", "setValidity", "validity",
         "validationMessage", "willValidate",
         "checkValidity", "reportValidity"
        ].forEach(function (name) {
          var desc = Object.getOwnPropertyDescriptor(
            native, name);
          if (desc && desc.configurable) {
            try { delete native[name]; } catch (e) {}
          }
        });
        internalsByElement.set(this, native);
        return native;
      }, 0);
  }
  installAttachInternals(captureDesc(
    G.Element.prototype, "attachInternals"));

  // Deferred api178 page install (QuickJS set_dom_host)
  // overwrites Audio / attachInternals /
  // ElementInternals / CustomStateSet and stamps own
  // src reflectors on the video/audio/track protos;
  // re-apply the family surface after it (css_obs
  // installLateCssSurface precedent).
  function installLateMediaSurface() {
    if (typeof G.Audio === "function" &&
        G.Audio !== familyAudioCtor) {
      installAudioCtor(G.Audio);
    }
    [VideoProto, AudioProto].forEach(function (proto) {
      var desc = Object.getOwnPropertyDescriptor(proto,
        "src");
      if (desc && desc.configurable) {
        try { delete proto.src; } catch (e) {}
      }
    });
    var attachDesc = captureDesc(G.Element.prototype,
      "attachInternals");
    if (attachDesc &&
        attachDesc.value !== familyAttachInternals) {
      installAttachInternals(attachDesc);
    }
    defGlobal("ElementInternals", ElementInternalsCtor);
    defGlobal("CustomStateSet", CustomStateSetCtor);
  }
  if (typeof G.__pluto_install_page178 === "function") {
    var originalInstallPage178 =
      G.__pluto_install_page178;
    G.__pluto_install_page178 = function () {
      var result = originalInstallPage178.apply(this,
        arguments);
      installLateMediaSurface();
      return result;
    };
  }

  // Worker overlay also drops ValidityState (defined
  // after the WINDOW_ONLY list above).
  var originalApplyWorker = applyWorker;
  Object.defineProperty(G,
    "__plutoMediaComponentsApplyWorker", {
      value: function () {
        originalApplyWorker();
        try { delete G.ValidityState; } catch (e) {}
      },
      writable: true, configurable: true
    });

  // Test/navigation reset: drop session state + media
  // slots. The realm reset reinstalls the family
  // anyway; this is for differential harnesses
  // swapping hosts in-place.
  Object.defineProperty(G,
    "__plutoResetMediaComponents", {
      value: function () {
        var slot = sessionSlots.get(mediaSessionInstance);
        if (slot) {
          slot.metadata = null;
          slot.playbackState = "none";
          slot.actions = {};
          slot.positionState = null;
        }
        mediaSlots = new WeakMap();
        trackElementSlots = new WeakMap();
        internalsByElement = new WeakMap();
      },
      writable: true, configurable: true
    });
})();

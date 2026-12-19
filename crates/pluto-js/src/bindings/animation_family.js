// Animation / Web Animations (WAAPI) family (round R8,
// Erin 2026-12-18 "continue to do rounds and rounds of
// js api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — Animation/KeyframeEffect 58).
//
// ONE implementation, run verbatim in both engines (the
// xml/dom_core/css_obs/worker_canvas/wintertc/wasm/
// webaudio/selection precedent): QuickJS installs it
// after selection_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// part 21 (build.rs), and the tok worker overlay
// re-invokes __plutoAnimationApplyWorker after turning
// the page realm into a worker realm (the whole family
// is Window-only: Animation, AnimationEffect,
// KeyframeEffect, AnimationTimeline, DocumentTimeline,
// AnimationPlaybackEvent, CSSAnimation, CSSTransition).
//
// What already existed: QuickJS Element.animate /
// getAnimations in Rust (bindings/dom.rs) forwarding to
// the DomHost animation engine — the production host
// (pluto-engine js_host) really samples WAAPI + CSS
// animations into computed style — plus an api178.js
// completion wrapper (finished/ready/id/timeline/effect
// as own properties, illegal Animation ctor, plain-
// object document.timeline, getKeyframes echoing the
// input). tok-js had NO Element.animate at all, an
// illegal Animation, a stub KeyframeEffect/
// DocumentTimeline, document.getAnimations() === []
// and a plain-object timeline. This family is the spec
// shape + timing model over that host engine, identical
// in both engines:
//
// * Animation (legal ctor, EventTarget chain),
//   AnimationEffect (illegal), KeyframeEffect (legal,
//   target/pseudoElement/composite/iterationComposite,
//   getKeyframes/setKeyframes, getTiming/
//   getComputedTiming/updateTiming), AnimationTimeline
//   (illegal), DocumentTimeline (legal, originTime,
//   document.timeline singleton), AnimationPlaybackEvent,
//   CSSAnimation/CSSTransition (illegal ctors, spec
//   chains). AnimationEvent/TransitionEvent already
//   existed identically in both engines and stay.
// * Keyframe processing: array form and property-indexed
//   form, offset distribution (single keyframe at 1),
//   offset/easing/composite validation, computedOffset.
// * Effect timing: delay/endDelay/fill/iterationStart/
//   iterations/duration (incl "auto")/direction/easing
//   with WebIDL conversion + enum validation; easing
//   keywords, cubic-bezier (x-range validated), steps
//   (jump terms validated), linear() stops.
// * Animation state machine over the document timeline
//   (performance.now): play/pause/cancel/finish/reverse/
//   updatePlaybackRate, currentTime/startTime/
//   playbackRate setters, pending + ready/finished
//   promises (AbortError on cancel, fresh finished
//   promise per cycle), finish/cancel
//   AnimationPlaybackEvents + onfinish/oncancel/onremove,
//   replaceState/persist, commitStyles (numeric/color
//   interpolation into inline style).
// * Element.animate/getAnimations({subtree}),
//   Document.getAnimations, relevance filtering
//   (finished fill-none excluded unless persisted).
//
// Host forwarding (visual application is real, not
// state-only): QuickJS captures the native
// Element.prototype.animate/getAnimations before
// replacing them; Element.animate adopts the native
// Animation object (identity with native getAnimations
// preserved, own properties stripped, prototype
// adopted) and play/pause/cancel/finish/seek forward
// through the captured native methods to the host
// engine. tok-js forwards through the __plutoWaapi
// prelude hook (host op 1103 in tok_host.rs) to the
// same DomHost request_animate/waapi_control/
// css_animation_control/get_animations the QuickJS
// bindings use. CSS animations the host reports in
// get_animations are adopted as CSSAnimation instances
// (animationName, controls forwarded by name).
//
// Honest partials: the host AnimateSpec carries steps/
// duration/delay/easing/iterations/direction/fill only,
// so endDelay, iterationStart, composite/
// iterationComposite, pseudoElement, per-keyframe
// easing/composite and playbackRate are correct in the
// JS timing model but not in host sampling (seek/pause/
// finish still land the host at the JS currentTime);
// commitStyles interpolates numbers-with-unit and
// rgb()/rgba() colors, other values switch discretely;
// unknown keyframe properties are kept in getKeyframes
// (no animatable-property registry at this layer);
// replaceState never auto-removes (no replacement
// removal; persist() works); CSSAnimation timing is
// host-opaque (AnimationInfo carries name + finished
// only, so its effect timing reads duration "auto" and
// currentTime runs from adoption); the host does not
// distinguish CSS transitions, so no CSSTransition
// instances are produced (ctor shape only); scroll/
// finish timer is armed only once finish is observed
// (finished read / onfinish / finish listener), else
// natural finish is detected lazily on state reads —
// a standing timer would hold the page non-idle;
// scroll/view timelines and rangeStart/rangeEnd are not
// implemented (options ignored); getAnimations order is
// creation order with host CSS animations appended.
(function () {
  "use strict";
  var G = globalThis;

  var WINDOW_ONLY = ["Animation", "AnimationEffect",
    "KeyframeEffect", "AnimationTimeline",
    "DocumentTimeline", "AnimationPlaybackEvent",
    "CSSAnimation", "CSSTransition"];
  function applyWorker() {
    WINDOW_ONLY.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
    try { delete G.__plutoWaapi; } catch (e) { /* locked */ }
  }
  Object.defineProperty(G, "__plutoAnimationApplyWorker", {
    value: applyWorker, writable: true, configurable: true
  });
  // NB: do not touch G.document here — in QuickJS the
  // document global getter throws before a host is
  // attached at install time (selection precedent).
  if (typeof G.Element !== "function" ||
      typeof G.Node !== "function" ||
      typeof G.Document !== "function") {
    // Worker / service-worker realm: Window-only family.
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
  // WebIDL double (restricted): NaN/Infinity throw.
  function toDouble(value, what) {
    var n = Number(value);
    if (!isFinite(n)) {
      throw new TypeError(what +
        ": The provided double value is non-finite.");
    }
    return n;
  }
  function requireNew(self, ctor, name) {
    if (!self || typeof self !== "object" ||
        !(self instanceof ctor)) {
      throw new TypeError("Failed to construct '" + name +
        "': Please use the 'new' operator, this DOM object " +
        "constructor cannot be called as a function.");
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
  function nowMs() {
    return G.performance && G.performance.now
      ? G.performance.now() : Date.now();
  }
  function queueTask(fn) {
    if (typeof G.queueMicrotask === "function") {
      G.queueMicrotask(fn);
    } else {
      Promise.resolve().then(fn);
    }
  }

  // ---------- easing ----------
  function cubicBezierFn(x1, y1, x2, y2) {
    function sampleX(u) {
      var v = 1 - u;
      return 3 * v * v * u * x1 + 3 * v * u * u * x2 +
        u * u * u;
    }
    function sampleY(u) {
      var v = 1 - u;
      return 3 * v * v * u * y1 + 3 * v * u * u * y2 +
        u * u * u;
    }
    return function (t) {
      if (t <= 0) return 0;
      if (t >= 1) return 1;
      var lo = 0, hi = 1, u = t, i;
      for (i = 0; i < 32; i++) {
        var x = sampleX(u);
        if (Math.abs(x - t) < 1e-7) break;
        if (x < t) lo = u; else hi = u;
        u = (lo + hi) / 2;
      }
      return sampleY(u);
    };
  }
  function stepsFn(n, pos) {
    return function (t) {
      if (t <= 0) {
        return (pos === "jump-start" || pos === "jump-both")
          ? 1 / (pos === "jump-both" ? n + 1 : n) : 0;
      }
      if (t >= 1) return 1;
      var step = Math.floor(t * n);
      if (pos === "jump-start") return (step + 1) / n;
      if (pos === "jump-none") return step / (n - 1);
      if (pos === "jump-both") return (step + 1) / (n + 1);
      return step / n; // jump-end
    };
  }
  var EASING_KEYWORDS = {
    "linear": null,
    "ease": [0.25, 0.1, 0.25, 1],
    "ease-in": [0.42, 0, 1, 1],
    "ease-out": [0, 0, 0.58, 1],
    "ease-in-out": [0.42, 0, 0.58, 1]
  };
  // Parse + validate an easing string; returns
  // {css, fn}. Throws TypeError on anything invalid.
  function parseEasing(value) {
    var css = domString(value).trim();
    var lower = css.toLowerCase();
    if (lower === "step-start") {
      return { css: css, fn: stepsFn(1, "jump-start") };
    }
    if (lower === "step-end") {
      return { css: css, fn: stepsFn(1, "jump-end") };
    }
    if (Object.prototype.hasOwnProperty.call(
        EASING_KEYWORDS, lower)) {
      var pts = EASING_KEYWORDS[lower];
      return { css: css, fn: pts
        ? cubicBezierFn(pts[0], pts[1], pts[2], pts[3])
        : function (t) { return t; } };
    }
    var m = /^cubic-bezier\(\s*([^)]*)\)$/i.exec(css);
    if (m) {
      var parts = m[1].split(",");
      if (parts.length !== 4) {
        throw new TypeError("Invalid easing: " + css);
      }
      var nums = parts.map(function (p) {
        return Number(p.trim());
      });
      for (var i = 0; i < 4; i++) {
        if (!isFinite(nums[i])) {
          throw new TypeError("Invalid easing: " + css);
        }
      }
      if (nums[0] < 0 || nums[0] > 1 ||
          nums[2] < 0 || nums[2] > 1) {
        throw new TypeError("cubic-bezier x values must " +
          "be in the range [0, 1]: " + css);
      }
      return { css: css, fn: cubicBezierFn(
        nums[0], nums[1], nums[2], nums[3]) };
    }
    m = /^steps\(\s*([^)]*)\)$/i.exec(css);
    if (m) {
      var sparts = m[1].split(",");
      if (sparts.length < 1 || sparts.length > 2) {
        throw new TypeError("Invalid easing: " + css);
      }
      var n = Number(sparts[0].trim());
      if (!isFinite(n) || Math.floor(n) !== n || n < 1) {
        throw new TypeError("steps count must be a " +
          "positive integer: " + css);
      }
      var pos = sparts.length === 2
        ? sparts[1].trim().toLowerCase() : "jump-end";
      if (pos === "start") pos = "jump-start";
      if (pos === "end") pos = "jump-end";
      if (["jump-start", "jump-end", "jump-none",
           "jump-both"].indexOf(pos) < 0) {
        throw new TypeError("Invalid steps position: " +
          css);
      }
      if (pos === "jump-none" && n < 2) {
        throw new TypeError("steps jump-none requires " +
          "at least 2 steps: " + css);
      }
      return { css: css, fn: stepsFn(n, pos) };
    }
    m = /^linear\(\s*([^)]*)\)$/i.exec(css);
    if (m) {
      var stops = [];
      var rawStops = m[1].split(",");
      for (var s = 0; s < rawStops.length; s++) {
        var tokens = rawStops[s].trim().split(/\s+/);
        var val = Number(tokens[0]);
        if (!isFinite(val) || tokens.length > 3) {
          throw new TypeError("Invalid easing: " + css);
        }
        var positions = [];
        for (var k = 1; k < tokens.length; k++) {
          var pm = /^(-?[\d.]+)%$/.exec(tokens[k]);
          if (!pm || !isFinite(Number(pm[1]))) {
            throw new TypeError("Invalid easing: " + css);
          }
          positions.push(Number(pm[1]) / 100);
        }
        if (positions.length === 2) {
          stops.push({ v: val, p: positions[0] });
          stops.push({ v: val, p: positions[1] });
        } else {
          stops.push({ v: val,
            p: positions.length ? positions[0] : null });
        }
      }
      if (!stops.length) {
        throw new TypeError("Invalid easing: " + css);
      }
      if (stops[0].p === null) stops[0].p = 0;
      if (stops[stops.length - 1].p === null) {
        stops[stops.length - 1].p = 1;
      }
      for (var a = 0; a < stops.length; a++) {
        if (stops[a].p !== null) continue;
        var b = a;
        while (stops[b].p === null) b++;
        var startP = stops[a - 1].p, endP = stops[b].p;
        for (var c = a; c < b; c++) {
          stops[c].p = startP + (endP - startP) *
            (c - a + 1) / (b - a + 1);
        }
        a = b;
      }
      return { css: css, fn: function (t) {
        if (t <= stops[0].p) return stops[0].v;
        for (var i2 = 1; i2 < stops.length; i2++) {
          if (t <= stops[i2].p) {
            var prev = stops[i2 - 1], cur = stops[i2];
            if (cur.p === prev.p) return cur.v;
            return prev.v + (cur.v - prev.v) *
              (t - prev.p) / (cur.p - prev.p);
          }
        }
        return stops[stops.length - 1].v;
      } };
    }
    throw new TypeError("Invalid easing: " + css);
  }

  // ---------- effect timing ----------
  var FILLS = ["none", "forwards", "backwards", "both",
    "auto"];
  var DIRECTIONS = ["normal", "reverse", "alternate",
    "alternate-reverse"];
  var COMPOSITES = ["replace", "add", "accumulate"];
  var ITERATION_COMPOSITES = ["replace", "accumulate"];
  function defaultTiming() {
    return {
      delay: 0, endDelay: 0, fill: "none",
      iterationStart: 0, iterations: 1, duration: "auto",
      direction: "normal", easing: "linear",
      easingFn: function (t) { return t; }
    };
  }
  function enumValue(value, allowed, what) {
    var v = domString(value);
    if (allowed.indexOf(v) < 0) {
      throw new TypeError("The provided value '" + v +
        "' is not a valid enum value of type " + what + ".");
    }
    return v;
  }
  // Apply dictionary members present in `input` onto
  // timing `t` (validated). Undefined members are absent
  // (WebIDL dictionary semantics).
  function applyTiming(t, input) {
    if (input === undefined || input === null) return t;
    if (typeof input === "number") {
      input = { duration: input };
    }
    if (typeof input !== "object" &&
        typeof input !== "function") {
      throw new TypeError("options must be a number or " +
        "an object");
    }
    if (input.delay !== undefined) {
      t.delay = toDouble(input.delay, "delay");
    }
    if (input.endDelay !== undefined) {
      t.endDelay = toDouble(input.endDelay, "endDelay");
    }
    if (input.fill !== undefined) {
      var fill = enumValue(input.fill, FILLS, "FillMode");
      t.fill = fill === "auto" ? "none" : fill;
    }
    if (input.iterationStart !== undefined) {
      var istart = toDouble(input.iterationStart,
        "iterationStart");
      if (istart < 0) {
        throw new TypeError("iterationStart must be " +
          "greater than or equal to zero");
      }
      t.iterationStart = istart;
    }
    if (input.iterations !== undefined) {
      var iters = Number(input.iterations);
      if (isNaN(iters) || iters < 0) {
        throw new TypeError("iterations must be greater " +
          "than or equal to zero");
      }
      t.iterations = iters;
    }
    if (input.duration !== undefined) {
      if (typeof input.duration === "string" &&
          input.duration.trim().toLowerCase() === "auto") {
        t.duration = "auto";
      } else {
        var dur = Number(input.duration);
        if (isNaN(dur) || dur < 0) {
          throw new TypeError("duration must be greater " +
            "than or equal to zero");
        }
        t.duration = dur;
      }
    }
    if (input.direction !== undefined) {
      t.direction = enumValue(input.direction,
        DIRECTIONS, "PlaybackDirection");
    }
    if (input.easing !== undefined) {
      var parsed = parseEasing(input.easing);
      t.easing = parsed.css;
      t.easingFn = parsed.fn;
    }
    return t;
  }
  function resolvedDuration(t) {
    return t.duration === "auto" ? 0 : t.duration;
  }
  function activeDurationOf(t) {
    var d = resolvedDuration(t);
    if (d === 0 || t.iterations === 0) return 0;
    return d * t.iterations;
  }
  function endTimeOfTiming(t) {
    return Math.max(t.delay + activeDurationOf(t) +
      t.endDelay, 0);
  }
  function timingDict(t) {
    return {
      delay: t.delay, endDelay: t.endDelay, fill: t.fill,
      iterationStart: t.iterationStart,
      iterations: t.iterations, duration: t.duration,
      direction: t.direction, easing: t.easing
    };
  }
  // Directed progress for an iteration index + simple
  // iteration progress (0..1).
  function directedProgress(t, iteration, progress) {
    var forwards = t.direction === "normal" ||
      (t.direction === "alternate" && iteration % 2 === 0) ||
      (t.direction === "alternate-reverse" &&
        iteration % 2 !== 0);
    return forwards ? progress : 1 - progress;
  }
  function computedTiming(t, localTime) {
    var active = activeDurationOf(t);
    var out = timingDict(t);
    out.duration = resolvedDuration(t);
    out.endTime = endTimeOfTiming(t);
    out.activeDuration = active;
    out.localTime = localTime;
    out.progress = null;
    out.currentIteration = null;
    if (localTime === null || localTime === undefined) {
      return out;
    }
    var duration = resolvedDuration(t);
    var fillBack = t.fill === "backwards" ||
      t.fill === "both";
    var fillFwd = t.fill === "forwards" || t.fill === "both";
    function atScaled(scaled) {
      // scaled = iterationStart + elapsed iterations
      var iteration = Math.floor(scaled);
      var progress = scaled - iteration;
      if (progress === 0 && scaled > 0 &&
          scaled >= t.iterationStart + t.iterations) {
        iteration -= 1;
        progress = 1;
      }
      out.currentIteration = iteration;
      out.progress = directedProgress(t, iteration,
        progress);
    }
    if (localTime < t.delay) {
      if (fillBack) atScaled(t.iterationStart);
      return out;
    }
    if (localTime >= t.delay + active) {
      // After phase (active 0 lands here at delay).
      if (t.iterations === 0) {
        if (fillFwd || fillBack) {
          out.currentIteration = null;
          out.progress = null;
        }
        return out;
      }
      if (fillFwd) {
        atScaled(t.iterationStart + t.iterations);
      }
      return out;
    }
    if (duration === 0) {
      atScaled(t.iterationStart + t.iterations);
      return out;
    }
    atScaled(t.iterationStart +
      (localTime - t.delay) / duration);
    return out;
  }

  // ---------- keyframes ----------
  function validatePseudo(value) {
    if (value === undefined || value === null) return null;
    var v = domString(value);
    if (!/^::[a-zA-Z-][a-zA-Z0-9-]*(\([^)]*\))?$/.test(v)) {
      throw new TypeError("The provided value '" + v +
        "' is not a valid pseudo-element selector.");
    }
    return v;
  }
  function keyframeEntry(raw) {
    // One raw keyframe dict -> {offset, easing, composite,
    // props} validated (offset may be null).
    var entry = { offset: null, easing: "linear",
      easingFn: null, composite: "replace", props: {} };
    if (raw === null || raw === undefined) return entry;
    if (typeof raw !== "object" &&
        typeof raw !== "function") {
      throw new TypeError("each keyframe must be an object");
    }
    Object.keys(raw).forEach(function (key) {
      var value = raw[key];
      if (value === undefined) return;
      if (key === "offset") {
        if (value === null) { entry.offset = null; return; }
        var off = Number(value);
        if (isNaN(off) || off < 0 || off > 1) {
          throw new TypeError("keyframe offset must be " +
            "between 0 and 1");
        }
        entry.offset = off;
      } else if (key === "easing") {
        var parsed = parseEasing(value);
        entry.easing = parsed.css;
        entry.easingFn = parsed.fn;
      } else if (key === "composite") {
        entry.composite = enumValue(value, COMPOSITES,
          "CompositeOperation");
      } else {
        if (value === null) return;
        var prop = key === "float" ? "cssFloat" : key;
        entry.props[prop] = domString(value);
      }
    });
    return entry;
  }
  function distributeOffsets(entries) {
    var n = entries.length;
    if (!n) return entries;
    var computed = entries.map(function (e) {
      return e.offset;
    });
    // Specified offsets must be non-decreasing.
    var prev = null;
    entries.forEach(function (e) {
      if (e.offset !== null) {
        if (prev !== null && e.offset < prev) {
          throw new TypeError("keyframe offsets must be " +
            "in non-decreasing order");
        }
        prev = e.offset;
      }
    });
    if (n === 1) {
      computed[0] = computed[0] === null ? 1 : computed[0];
    } else {
      if (computed[0] === null) computed[0] = 0;
      if (computed[n - 1] === null) computed[n - 1] = 1;
      var i = 0;
      while (i < n) {
        if (computed[i] !== null) { i++; continue; }
        var j = i;
        while (computed[j] === null) j++;
        var start = computed[i - 1], end = computed[j];
        for (var k = i; k < j; k++) {
          computed[k] = start + (end - start) *
            (k - i + 1) / (j - i + 1);
        }
        i = j;
      }
    }
    entries.forEach(function (e, idx) {
      e.computedOffset = computed[idx];
    });
    return entries;
  }
  // Process the keyframes argument (array form or
  // property-indexed form) into validated entries.
  function processKeyframes(input) {
    if (input === null || input === undefined) return [];
    if (Array.isArray(input)) {
      var entries = [];
      input.forEach(function (raw) {
        // Array-valued properties expand the entry.
        var expand = 1;
        if (raw && typeof raw === "object") {
          Object.keys(raw).forEach(function (key) {
            if (key !== "offset" && key !== "easing" &&
                key !== "composite" &&
                Array.isArray(raw[key])) {
              expand = Math.max(expand, raw[key].length);
            }
          });
        }
        for (var i = 0; i < expand; i++) {
          var copy = {};
          if (raw && typeof raw === "object") {
            Object.keys(raw).forEach(function (key) {
              var v = raw[key];
              copy[key] = Array.isArray(v) &&
                key !== "offset" && key !== "easing" &&
                key !== "composite"
                ? v[Math.min(i, v.length - 1)] : v;
            });
          }
          entries.push(keyframeEntry(
            raw === null || raw === undefined ? raw : copy));
        }
      });
      return distributeOffsets(entries);
    }
    if (typeof input === "object" ||
        typeof input === "function") {
      var keys = Object.keys(input);
      if (!keys.length) return [];
      var count = 1;
      keys.forEach(function (key) {
        if (Array.isArray(input[key])) {
          count = Math.max(count, input[key].length);
        }
      });
      var indexed = [];
      for (var i2 = 0; i2 < count; i2++) {
        var rawEntry = {};
        keys.forEach(function (key) {
          var v = input[key];
          if (Array.isArray(v)) {
            if (i2 < v.length && v[i2] !== undefined) {
              rawEntry[key] = v[i2];
            }
          } else if (v !== undefined) {
            rawEntry[key] = v;
          }
        });
        indexed.push(keyframeEntry(rawEntry));
      }
      return distributeOffsets(indexed);
    }
    throw new TypeError("keyframes must be an array of " +
      "objects or a property-indexed object");
  }
  function keyframesDict(entries) {
    return entries.map(function (e) {
      var out = {
        offset: e.offset, computedOffset: e.computedOffset,
        easing: e.easing, composite: e.composite
      };
      Object.keys(e.props).forEach(function (prop) {
        out[prop] = e.props[prop];
      });
      return out;
    });
  }

  // ---------- slots / registry ----------
  var timelineSlots = new WeakMap();
  var effectSlots = new WeakMap();
  var animSlots = new WeakMap();
  var nativeToAnim = new WeakMap();
  var registry = [];
  var cssCache = new WeakMap(); // el -> Map name -> anim
  var nextSeq = 1;

  function documentTimeline() {
    var doc = null;
    try { doc = G.document; } catch (e) { /* no host */ }
    if (doc) {
      try { return doc.timeline; } catch (e) { /* fall */ }
    }
    return null;
  }

  // ---------- AnimationTimeline / DocumentTimeline ----
  var EventTargetProto = typeof G.EventTarget === "function"
    ? G.EventTarget.prototype : Object.prototype;
  var AnimationTimelineProto = {};
  var AnimationTimelineCtor = illegalCtor(
    "AnimationTimeline", AnimationTimelineProto);
  function timelineSlot(self, member) {
    var slot = timelineSlots.get(self);
    if (!slot) {
      throw brandError("AnimationTimeline", member);
    }
    return slot;
  }
  defGetter(AnimationTimelineProto, "currentTime",
    function () {
      var slot = timelineSlot(this, "currentTime");
      return nowMs() - slot.originTime;
    });
  defGlobal("AnimationTimeline", AnimationTimelineCtor);

  var DocumentTimelineProto =
    Object.create(AnimationTimelineProto);
  var DocumentTimelineCtor = function (options) {
    requireNew(this, DocumentTimelineCtor,
      "DocumentTimeline");
    var originTime = 0;
    if (options !== undefined && options !== null) {
      if (typeof options !== "object" &&
          typeof options !== "function") {
        throw new TypeError("options must be an object");
      }
      if (options.originTime !== undefined) {
        originTime = toDouble(options.originTime,
          "originTime");
      }
    }
    timelineSlots.set(this, { originTime: originTime });
    return this;
  };
  finishCtor(DocumentTimelineCtor, "DocumentTimeline", 0,
    DocumentTimelineProto);
  try {
    Object.setPrototypeOf(DocumentTimelineCtor,
      AnimationTimelineCtor);
  } catch (e) { /* locked */ }
  defGlobal("DocumentTimeline", DocumentTimelineCtor);

  var docTimelineInstance = null;
  defGetter(G.Document.prototype, "timeline", function () {
    if (!docTimelineInstance) {
      docTimelineInstance = Object.create(
        DocumentTimelineProto);
      timelineSlots.set(docTimelineInstance,
        { originTime: 0 });
    }
    return docTimelineInstance;
  });

  // ---------- AnimationEffect / KeyframeEffect --------
  var AnimationEffectProto = {};
  var AnimationEffectCtor = illegalCtor(
    "AnimationEffect", AnimationEffectProto);
  defGlobal("AnimationEffect", AnimationEffectCtor);

  var KeyframeEffectProto =
    Object.create(AnimationEffectProto);
  function effectSlot(self, member) {
    var slot = effectSlots.get(self);
    if (!slot) {
      throw brandError("AnimationEffect", member);
    }
    return slot;
  }
  function validateTarget(value) {
    if (value === undefined || value === null) return null;
    if (!protoIncludes(G.Element.prototype, value)) {
      throw new TypeError("The provided value is not of " +
        "type 'Element'.");
    }
    return value;
  }
  function initEffect(obj, target, keyframes, options) {
    var slot = {
      target: validateTarget(target),
      pseudoElement: null,
      composite: "replace",
      iterationComposite: "replace",
      timing: defaultTiming(),
      keyframes: processKeyframes(keyframes),
      animation: null
    };
    if (options !== undefined && options !== null &&
        typeof options === "object") {
      if (options.composite !== undefined) {
        slot.composite = enumValue(options.composite,
          COMPOSITES, "CompositeOperation");
      }
      if (options.iterationComposite !== undefined) {
        slot.iterationComposite = enumValue(
          options.iterationComposite,
          ITERATION_COMPOSITES, "IterationCompositeOperation");
      }
      if (options.pseudoElement !== undefined) {
        slot.pseudoElement = validatePseudo(
          options.pseudoElement);
      }
    }
    applyTiming(slot.timing, options);
    effectSlots.set(obj, slot);
    return slot;
  }
  var KeyframeEffectCtor = function (target, keyframes,
      options) {
    requireNew(this, KeyframeEffectCtor, "KeyframeEffect");
    // Subclassing: initialise `this` (tok-js derived
    // constructors ignore return-override objects).
    initEffect(this, target, keyframes, options);
    return this;
  };
  finishCtor(KeyframeEffectCtor, "KeyframeEffect", 2,
    KeyframeEffectProto);
  try {
    Object.setPrototypeOf(KeyframeEffectCtor,
      AnimationEffectCtor);
  } catch (e) { /* locked */ }
  defGlobal("KeyframeEffect", KeyframeEffectCtor);

  defAccessor(KeyframeEffectProto, "target",
    function () {
      return effectSlot(this, "target").target;
    },
    function (value) {
      var slot = effectSlot(this, "target");
      slot.target = validateTarget(value);
      syncHostForEffect(slot);
    });
  defAccessor(KeyframeEffectProto, "pseudoElement",
    function () {
      return effectSlot(this, "pseudoElement")
        .pseudoElement;
    },
    function (value) {
      effectSlot(this, "pseudoElement").pseudoElement =
        validatePseudo(value);
    });
  defAccessor(KeyframeEffectProto, "composite",
    function () {
      return effectSlot(this, "composite").composite;
    },
    function (value) {
      effectSlot(this, "composite").composite =
        enumValue(value, COMPOSITES, "CompositeOperation");
    });
  defAccessor(KeyframeEffectProto, "iterationComposite",
    function () {
      return effectSlot(this, "iterationComposite")
        .iterationComposite;
    },
    function (value) {
      effectSlot(this, "iterationComposite")
        .iterationComposite = enumValue(value,
          ITERATION_COMPOSITES,
          "IterationCompositeOperation");
    });
  defMethod(KeyframeEffectProto, "getKeyframes",
    function () {
      return keyframesDict(
        effectSlot(this, "getKeyframes").keyframes);
    }, 0);
  defMethod(KeyframeEffectProto, "setKeyframes",
    function (keyframes) {
      var slot = effectSlot(this, "setKeyframes");
      slot.keyframes = processKeyframes(keyframes);
      syncHostForEffect(slot);
      return undefined;
    }, 1);
  defMethod(AnimationEffectProto, "getTiming",
    function () {
      return timingDict(
        effectSlot(this, "getTiming").timing);
    }, 0);
  defMethod(AnimationEffectProto, "getComputedTiming",
    function () {
      var slot = effectSlot(this, "getComputedTiming");
      var localTime = null;
      if (slot.animation) {
        var aslot = animSlots.get(slot.animation);
        if (aslot) localTime = currentTimeOf(aslot);
      }
      return computedTiming(slot.timing, localTime);
    }, 0);
  defMethod(AnimationEffectProto, "updateTiming",
    function (timing) {
      var slot = effectSlot(this, "updateTiming");
      if (timing === undefined) {
        throw new TypeError("AnimationEffect." +
          "updateTiming: 1 argument required");
      }
      applyTiming(slot.timing, timing);
      if (slot.animation) {
        var aslot = animSlots.get(slot.animation);
        if (aslot) {
          refreshFinishState(slot.animation, aslot);
          scheduleFinishTimer(slot.animation, aslot);
        }
      }
      syncHostForEffect(slot);
      return undefined;
    }, 1);

  // ---------- host forwarding ----------
  // QuickJS native Element.animate/getAnimations captured
  // before replacement; tok-js __plutoWaapi hook (op
  // 1103). Either may be absent (no host): animations
  // still run in the JS timing model.
  var nativeAnimate = null;
  var nativeGetAnimations = null;
  try {
    if (typeof G.Element.prototype.animate === "function") {
      nativeAnimate = G.Element.prototype.animate;
    }
    if (typeof G.Element.prototype.getAnimations ===
        "function") {
      nativeGetAnimations =
        G.Element.prototype.getAnimations;
    }
  } catch (e) { /* no native surface */ }
  function tokWaapi() {
    var hook = G.__plutoWaapi;
    return hook && typeof hook === "object" ? hook : null;
  }
  function camelToKebab(name) {
    if (name === "cssFloat") return "float";
    if (name === "cssOffset") return "offset";
    if (name.indexOf("--") === 0) return name;
    var out = "";
    for (var i = 0; i < name.length; i++) {
      var ch = name[i];
      if (ch >= "A" && ch <= "Z") {
        out += "-" + ch.toLowerCase();
      } else {
        out += ch;
      }
    }
    return out;
  }
  function hostSpec(slot) {
    var t = slot.effect
      ? effectSlots.get(slot.effect) : null;
    if (!t) return null;
    var steps = t.keyframes.map(function (entry) {
      var decls = {};
      Object.keys(entry.props).forEach(function (prop) {
        decls[camelToKebab(prop)] = entry.props[prop];
      });
      var step = { offset: entry.computedOffset };
      Object.keys(decls).forEach(function (prop) {
        step[prop] = decls[prop];
      });
      return step;
    });
    if (!steps.length) {
      steps = [{ offset: 0 }, { offset: 1 }];
    }
    return {
      steps: steps,
      options: {
        duration: resolvedDuration(t.timing),
        delay: t.timing.delay,
        easing: t.timing.easing,
        iterations: t.timing.iterations,
        direction: t.timing.direction,
        fill: t.timing.fill
      }
    };
  }
  function captureNativeControls(native) {
    var controls = {};
    ["play", "pause", "cancel", "finish"].forEach(
      function (method) {
        if (typeof native[method] === "function") {
          controls[method] = native[method].bind(native);
        }
      });
    var desc = Object.getOwnPropertyDescriptor(native,
      "currentTime");
    if (desc && typeof desc.set === "function") {
      controls.seek = desc.set.bind(native);
    }
    return controls;
  }
  // Start host sampling for an animation whose effect
  // targets an element. Returns true when a host handle
  // is live. `adoptNative` (Element.animate in QuickJS)
  // adopts the native object as the Animation itself.
  function hostStart(obj, slot, adoptNative) {
    if (slot.host) return true;
    var eslot = slot.effect
      ? effectSlots.get(slot.effect) : null;
    var el = eslot ? eslot.target : null;
    if (!el || slot.cssName !== undefined) return false;
    var spec = hostSpec(slot);
    if (!spec) return false;
    var hook = tokWaapi();
    if (hook && typeof hook.animate === "function") {
      var id = null;
      try {
        id = hook.animate(el, JSON.stringify({
          steps: spec.steps.map(function (step) {
            var decls = [];
            Object.keys(step).forEach(function (key) {
              if (key !== "offset") {
                decls.push([key, step[key]]);
              }
            });
            return [step.offset, decls];
          }),
          duration: spec.options.duration,
          delay: spec.options.delay,
          easing: spec.options.easing,
          iterations: isFinite(spec.options.iterations)
            ? spec.options.iterations : null,
          direction: spec.options.direction,
          fill: spec.options.fill
        }));
      } catch (e) { id = null; }
      if (id === null || id === undefined || id < 0) {
        return false;
      }
      slot.host = { kind: "tok", el: el, id: id };
      return true;
    }
    if (nativeAnimate) {
      var native = null;
      try {
        native = nativeAnimate.call(el, spec.steps,
          spec.options);
      } catch (e) {
        return false; // disconnected / no host
      }
      if (!native || typeof native !== "object") {
        return false;
      }
      var controls = captureNativeControls(native);
      if (adoptNative) {
        // The native object becomes the Animation:
        // strip its own surface, adopt our prototype.
        Object.getOwnPropertyNames(native).forEach(
          function (key) {
            try { delete native[key]; } catch (e) {}
          });
        try {
          Object.setPrototypeOf(native, AnimationProto);
        } catch (e) { /* locked */ }
        slot.host = { kind: "quick", el: el,
          native: native, controls: controls };
        nativeToAnim.set(native, native);
        return native;
      }
      slot.host = { kind: "quick", el: el,
        native: native, controls: controls };
      nativeToAnim.set(native, obj);
      return true;
    }
    return false;
  }
  function hostControl(slot, op, arg) {
    var host = slot.host;
    if (slot.cssName !== undefined) {
      var eslot = slot.effect
        ? effectSlots.get(slot.effect) : null;
      var el = eslot ? eslot.target : null;
      if (!el) return;
      var hook = tokWaapi();
      if (hook && typeof hook.cssControl === "function") {
        try {
          hook.cssControl(el, slot.cssName, op,
            arg === undefined ? null : arg);
        } catch (e) { /* host gone */ }
      } else if (host && host.controls) {
        try {
          if (op === "seek") {
            if (host.controls.seek) host.controls.seek(arg);
          } else if (host.controls[op]) {
            host.controls[op]();
          }
        } catch (e) { /* host gone */ }
      }
      return;
    }
    if (!host) return;
    if (host.kind === "tok") {
      var hook2 = tokWaapi();
      if (hook2 && typeof hook2.control === "function") {
        try {
          hook2.control(host.el, host.id, op,
            arg === undefined ? null : arg);
        } catch (e) { /* host gone */ }
      }
    } else if (host.controls) {
      try {
        if (op === "seek") {
          if (host.controls.seek) host.controls.seek(arg);
        } else if (host.controls[op]) {
          host.controls[op]();
        }
      } catch (e) { /* host gone */ }
    }
  }
  function hostList(el) {
    // [{id, name, finished, native}] from the host.
    var hook = tokWaapi();
    if (hook && typeof hook.getAnimations === "function") {
      try {
        var parsed = JSON.parse(
          hook.getAnimations(el) || "[]");
        return parsed.map(function (info) {
          return { id: info[0], name: info[1],
            finished: !!info[2], native: null };
        });
      } catch (e) {
        return [];
      }
    }
    if (nativeGetAnimations) {
      try {
        var list = nativeGetAnimations.call(el);
        var out = [];
        for (var i = 0; i < list.length; i++) {
          var native = list[i];
          out.push({
            id: null,
            name: typeof native.animationName === "string"
              ? native.animationName : null,
            finished: native.playState === "finished",
            native: native
          });
        }
        return out;
      } catch (e) {
        return [];
      }
    }
    return [];
  }
  // Effect changed under a live animation: restart host
  // sampling with the new spec at the current time.
  function syncHostForEffect(eslot) {
    var obj = eslot.animation;
    if (!obj) return;
    var slot = animSlots.get(obj);
    if (!slot || !slot.host) return;
    var ct = currentTimeOf(slot);
    var state = playStateOf(slot);
    hostControl(slot, "cancel");
    slot.host = null;
    if (ct === null) return;
    if (hostStart(obj, slot, false)) {
      hostControl(slot, "seek", ct);
      if (state === "paused") hostControl(slot, "pause");
      if (state === "finished") {
        hostControl(slot, "finish");
      }
    }
  }

  // ---------- Animation ----------
  var AnimationProto = Object.create(EventTargetProto);
  function animSlot(self, member) {
    var slot = animSlots.get(self);
    if (!slot) throw brandError("Animation", member);
    return slot;
  }
  function endTimeOf(slot) {
    if (slot.cssName !== undefined) return Infinity;
    if (!slot.effect) return 0;
    var eslot = effectSlots.get(slot.effect);
    return eslot ? endTimeOfTiming(eslot.timing) : 0;
  }
  function currentTimeOf(slot) {
    if (slot.holdTime !== null) return slot.holdTime;
    if (slot.startTime === null || !slot.timeline) {
      return null;
    }
    var tslot = timelineSlots.get(slot.timeline);
    if (!tslot) return null;
    return (nowMs() - tslot.originTime - slot.startTime) *
      slot.playbackRate;
  }
  function playStateOf(slot) {
    var ct = currentTimeOf(slot);
    if (ct === null) return "idle";
    if (slot.cssFinished) return "finished";
    var end = endTimeOf(slot);
    if (slot.playbackRate > 0 && isFinite(end) &&
        ct >= end) {
      return "finished";
    }
    if (slot.playbackRate < 0 && ct <= 0) {
      return "finished";
    }
    if (slot.holdTime !== null) return "paused";
    return "running";
  }
  function newFinishedPromise(slot) {
    slot.finishedSettled = false;
    slot.finishedPromise = new Promise(
      function (resolve, reject) {
        slot.finishedResolve = resolve;
        slot.finishedReject = reject;
      });
    // Avoid unhandled-rejection noise when nobody
    // observes a cancelled animation; observers still
    // see the rejection through the same promise.
    slot.finishedPromise.catch(function () {});
  }
  function initAnim(obj, effect, timeline) {
    var slot = {
      id: "",
      effect: null,
      timeline: null,
      startTime: null,
      holdTime: null,
      playbackRate: 1,
      pending: false,
      replaceState: "active",
      listeners: [],
      onfinish: null, oncancel: null, onremove: null,
      host: null,
      cssName: undefined,
      transitionProperty: undefined,
      seq: nextSeq++,
      timer: null,
      finishObserved: false,
      finishNotified: false,
      readyPromise: null, readyResolve: null,
      readyReject: null,
      finishedPromise: null, finishedResolve: null,
      finishedReject: null, finishedSettled: false
    };
    animSlots.set(obj, slot);
    slot.readyPromise = Promise.resolve(obj);
    newFinishedPromise(slot);
    if (timeline === undefined) {
      slot.timeline = documentTimeline();
    } else {
      slot.timeline = validateTimeline(timeline);
    }
    if (effect !== undefined && effect !== null) {
      setEffect(obj, slot, effect);
    }
    return slot;
  }
  function validateTimeline(value) {
    if (value === null || value === undefined) return null;
    if (!timelineSlots.get(value)) {
      throw new TypeError("The provided value is not of " +
        "type 'AnimationTimeline'.");
    }
    return value;
  }
  function setEffect(obj, slot, effect) {
    if (effect !== null && effect !== undefined &&
        !effectSlots.get(effect)) {
      throw new TypeError("The provided value is not of " +
        "type 'AnimationEffect'.");
    }
    if (slot.effect) {
      var old = effectSlots.get(slot.effect);
      if (old && old.animation === obj) old.animation = null;
    }
    slot.effect = effect || null;
    if (slot.effect) {
      var eslot = effectSlots.get(slot.effect);
      if (eslot.animation && eslot.animation !== obj) {
        var other = animSlots.get(eslot.animation);
        if (other) other.effect = null;
      }
      eslot.animation = obj;
    }
  }
  var AnimationCtor = function (effect, timeline) {
    requireNew(this, AnimationCtor, "Animation");
    initAnim(this, effect, timeline);
    return this;
  };
  finishCtor(AnimationCtor, "Animation", 0, AnimationProto);
  try {
    Object.setPrototypeOf(AnimationCtor, G.EventTarget);
  } catch (e) { /* locked */ }
  defGlobal("Animation", AnimationCtor);

  // Event listener plumbing (webaudio precedent: own
  // listener list, EventTarget chain for instanceof).
  function addListener(slot, type, fn, options) {
    if (typeof fn !== "function" &&
        !(fn && typeof fn === "object" &&
          typeof fn.handleEvent === "function")) return;
    var capture = !!(options && (options === true ||
      (typeof options === "object" && options.capture)));
    var t = domString(type);
    for (var i = 0; i < slot.listeners.length; i++) {
      var e = slot.listeners[i];
      if (e.type === t && e.fn === fn &&
          e.capture === capture) return;
    }
    slot.listeners.push({ type: t, fn: fn,
      capture: capture,
      once: !!(options && typeof options === "object" &&
        options.once) });
  }
  function removeListener(slot, type, fn, options) {
    var capture = !!(options && (options === true ||
      (typeof options === "object" && options.capture)));
    var t = domString(type);
    slot.listeners = slot.listeners.filter(function (e) {
      return !(e.type === t && e.fn === fn &&
        e.capture === capture);
    });
  }
  function fireAnimEvent(obj, slot, ev) {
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
    var handler = slot["on" + ev.type];
    if (typeof handler === "function") {
      try { handler.call(obj, ev); } catch (e) {}
    }
    var list = slot.listeners.slice();
    for (var i = 0; i < list.length; i++) {
      var entry = list[i];
      if (entry.type !== ev.type) continue;
      if (entry.once) {
        removeListener(slot, entry.type, entry.fn,
          entry.capture);
      }
      try {
        if (typeof entry.fn === "function") {
          entry.fn.call(obj, ev);
        } else {
          entry.fn.handleEvent(ev);
        }
      } catch (e) { /* listener errors do not propagate */ }
    }
    try {
      Object.defineProperty(ev, "currentTarget", {
        value: null, configurable: true, enumerable: true
      });
    } catch (e) {}
    return !ev.defaultPrevented;
  }
  defMethod(AnimationProto, "addEventListener",
    function (type, fn, options) {
      var slot = animSlot(this, "addEventListener");
      addListener(slot, type, fn, options);
      if (domString(type) === "finish") {
        slot.finishObserved = true;
        scheduleFinishTimer(this, slot);
      }
      return undefined;
    }, 2);
  defMethod(AnimationProto, "removeEventListener",
    function (type, fn, options) {
      removeListener(animSlot(this, "removeEventListener"),
        type, fn, options);
      return undefined;
    }, 2);
  defMethod(AnimationProto, "dispatchEvent",
    function (ev) {
      var slot = animSlot(this, "dispatchEvent");
      if (!ev || typeof ev.type !== "string") {
        throw new TypeError("Animation.dispatchEvent: " +
          "argument is not an Event");
      }
      return fireAnimEvent(this, slot, ev);
    }, 1);
  ["onfinish", "oncancel", "onremove"].forEach(
    function (prop) {
      defAccessor(AnimationProto, prop,
        function () {
          return animSlot(this, prop)[prop];
        },
        function (fn) {
          var slot = animSlot(this, prop);
          slot[prop] = typeof fn === "function" ? fn : null;
          if (prop === "onfinish" && slot[prop]) {
            slot.finishObserved = true;
            scheduleFinishTimer(this, slot);
          }
        });
    });

  // ----- state transitions -----
  function registerAnim(obj) {
    if (registry.indexOf(obj) < 0) registry.push(obj);
  }
  function clearFinishTimer(slot) {
    if (slot.timer !== null) {
      try { clearTimeout(slot.timer); } catch (e) {}
      slot.timer = null;
    }
  }
  function scheduleFinishTimer(obj, slot) {
    clearFinishTimer(slot);
    // Only arm a timer once finish is observed (finished
    // promise read, onfinish set, finish listener): a
    // standing timer per animation would hold the page
    // non-idle for its whole duration (the api178
    // precedent). Unobserved finishes are still detected
    // lazily on every state read.
    if (!slot.finishObserved) return;
    if (playStateOf(slot) !== "running") return;
    var ct = currentTimeOf(slot);
    var end = endTimeOf(slot);
    var remaining = null;
    if (slot.playbackRate > 0 && isFinite(end)) {
      remaining = (end - ct) / slot.playbackRate;
    } else if (slot.playbackRate < 0) {
      remaining = ct / -slot.playbackRate;
    }
    if (remaining === null || !isFinite(remaining)) return;
    slot.timer = setTimeout(function () {
      slot.timer = null;
      refreshFinishState(obj, slot);
    }, Math.max(0, remaining) + 1);
  }
  function makePlaybackEvent(type, currentTime,
      timelineTime) {
    var ev;
    try {
      ev = new AnimationPlaybackEventCtor(type, {
        currentTime: currentTime,
        timelineTime: timelineTime
      });
    } catch (e) {
      ev = new G.Event(type);
      ev.currentTime = currentTime;
      ev.timelineTime = timelineTime;
    }
    return ev;
  }
  function timelineNowOf(slot) {
    if (!slot.timeline) return null;
    var tslot = timelineSlots.get(slot.timeline);
    return tslot ? nowMs() - tslot.originTime : null;
  }
  // Detect entering/leaving the finished state: resolve
  // the finished promise + queue the finish event once
  // per cycle; leaving finished arms a fresh promise.
  function refreshFinishState(obj, slot) {
    var state = playStateOf(slot);
    if (state === "finished" && !slot.finishNotified) {
      slot.finishNotified = true;
      clearFinishTimer(slot);
      // Natural finish holds at the boundary: currentTime
      // stops at the end (or 0 in reverse) instead of
      // growing past it. Explicit seeks past the end set
      // a hold already and keep their seek time.
      if (slot.holdTime === null) {
        slot.holdTime = slot.playbackRate < 0
          ? 0 : endTimeOf(slot);
        if (slot.timeline && slot.playbackRate !== 0) {
          slot.startTime = timelineNowOf(slot) -
            slot.holdTime / slot.playbackRate;
        }
      }
      var ct = currentTimeOf(slot);
      var tt = timelineNowOf(slot);
      // Queue the finish event before resolving the
      // finished promise so onfinish runs first.
      queueTask(function () {
        // Only fire if still finished at delivery.
        if (playStateOf(slot) === "finished") {
          fireAnimEvent(obj, slot,
            makePlaybackEvent("finish", ct, tt));
        }
      });
      if (!slot.finishedSettled) {
        slot.finishedSettled = true;
        slot.finishedResolve(obj);
      }
    } else if (state !== "finished" &&
        slot.finishNotified) {
      slot.finishNotified = false;
      if (slot.finishedSettled) newFinishedPromise(slot);
    }
  }
  function beginPending(obj, slot) {
    slot.pending = true;
    var resolveReady, rejectReady;
    slot.readyPromise = new Promise(function (resolve,
        reject) {
      resolveReady = resolve;
      rejectReady = reject;
    });
    slot.readyPromise.catch(function () {});
    slot.readyResolve = resolveReady;
    slot.readyReject = rejectReady;
    queueTask(function () {
      if (!slot.pending) return;
      slot.pending = false;
      slot.readyResolve(obj);
    });
  }
  function cancelPending(slot) {
    if (!slot.pending) return;
    slot.pending = false;
    if (slot.readyReject) {
      slot.readyReject(domError("AbortError",
        "The animation was cancelled"));
    }
  }
  // Seek preserving play/pause mode; forwards to host.
  function seekTo(obj, slot, time) {
    var wasFinished = playStateOf(slot) === "finished";
    // Seeking an idle animation sets a hold time (it
    // becomes paused at the sought time).
    if (slot.holdTime !== null || !slot.timeline ||
        slot.playbackRate === 0 ||
        currentTimeOf(slot) === null) {
      slot.holdTime = time;
      if (slot.timeline && slot.playbackRate !== 0 &&
          slot.startTime !== null) {
        // Paused seek keeps a coherent startTime.
        slot.startTime = timelineNowOf(slot) -
          time / slot.playbackRate;
      }
    } else {
      slot.startTime = timelineNowOf(slot) -
        time / slot.playbackRate;
      slot.holdTime = null;
    }
    if (slot.host) {
      hostControl(slot, "seek", time);
    } else if (time !== null) {
      // Paused/finished seek should sample visually.
      if (hostStart(obj, slot, false)) {
        hostControl(slot, "seek", time);
        if (playStateOf(slot) === "paused") {
          hostControl(slot, "pause");
        }
      }
    }
    refreshFinishState(obj, slot);
    scheduleFinishTimer(obj, slot);
    return wasFinished;
  }
  function playAnim(obj, slot) {
    if (!slot.timeline) {
      throw domError("InvalidStateError",
        "Animation has no timeline");
    }
    var state = playStateOf(slot);
    if (state === "running" && !slot.pending) return;
    var ct = currentTimeOf(slot);
    var end = endTimeOf(slot);
    var restarting = false;
    if (slot.playbackRate > 0 &&
        (ct === null || ct >= end)) {
      ct = 0;
      restarting = state === "finished" || ct === null;
    } else if (slot.playbackRate < 0 &&
        (ct === null || ct <= 0)) {
      if (!isFinite(end)) {
        throw domError("InvalidStateError",
          "Cannot play an animation with an infinite " +
          "end time in reverse");
      }
      ct = end;
      restarting = true;
    } else if (ct === null) {
      ct = 0;
    }
    if (restarting && slot.finishedSettled) {
      newFinishedPromise(slot);
      slot.finishNotified = false;
    }
    if (slot.replaceState === "removed") {
      slot.replaceState = "active";
    }
    slot.cssFinished = false;
    slot.holdTime = null;
    slot.startTime = slot.playbackRate === 0
      ? timelineNowOf(slot)
      : timelineNowOf(slot) - ct / slot.playbackRate;
    if (slot.playbackRate === 0) slot.holdTime = ct;
    registerAnim(obj);
    if (slot.host && restarting &&
        slot.cssName === undefined) {
      hostControl(slot, "cancel");
      slot.host = null;
    }
    if (slot.cssName !== undefined) {
      hostControl(slot, "play");
    } else if (!slot.host) {
      if (hostStart(obj, slot, false) && ct !== 0) {
        hostControl(slot, "seek", ct);
      }
    } else {
      // Resume: the host clock paused at the same
      // currentTime, no seek needed.
      hostControl(slot, "play");
    }
    beginPending(obj, slot);
    refreshFinishState(obj, slot);
    scheduleFinishTimer(obj, slot);
  }
  function pauseAnim(obj, slot) {
    var state = playStateOf(slot);
    if (state === "paused" && !slot.pending) return;
    var ct = currentTimeOf(slot);
    if (ct === null) ct = 0;
    // Pausing a finished animation holds at the boundary
    // it finished at (spec seek-on-pause).
    if (state === "finished") {
      ct = slot.playbackRate < 0 ? 0 : endTimeOf(slot);
      if (!isFinite(ct)) ct = currentTimeOf(slot);
    }
    slot.holdTime = ct;
    if (slot.timeline && slot.playbackRate !== 0) {
      slot.startTime = timelineNowOf(slot) -
        ct / slot.playbackRate;
    }
    registerAnim(obj);
    if (slot.cssName !== undefined) {
      hostControl(slot, "pause");
    } else if (!slot.host) {
      if (hostStart(obj, slot, false)) {
        hostControl(slot, "seek", ct);
        hostControl(slot, "pause");
      }
    } else {
      hostControl(slot, "pause");
    }
    beginPending(obj, slot);
    clearFinishTimer(slot);
    refreshFinishState(obj, slot);
  }
  function cancelAnim(obj, slot) {
    var wasIdle = playStateOf(slot) === "idle";
    cancelPending(slot);
    clearFinishTimer(slot);
    slot.startTime = null;
    slot.holdTime = null;
    slot.finishNotified = false;
    slot.cssFinished = false;
    if (slot.host || slot.cssName !== undefined) {
      hostControl(slot, "cancel");
      if (slot.cssName === undefined) slot.host = null;
    }
    if (slot.cssName !== undefined) {
      var eslot = slot.effect
        ? effectSlots.get(slot.effect) : null;
      var byName = eslot && eslot.target
        ? cssCache.get(eslot.target) : null;
      if (byName) byName.delete(slot.cssName);
    }
    slot.readyPromise = Promise.resolve(obj);
    if (!wasIdle) {
      var tt = timelineNowOf(slot);
      // Queue the cancel event before rejecting the
      // finished promise so oncancel runs first.
      queueTask(function () {
        fireAnimEvent(obj, slot,
          makePlaybackEvent("cancel", null, tt));
      });
    }
    if (!slot.finishedSettled) {
      slot.finishedSettled = true;
      slot.finishedReject(domError("AbortError",
        "The animation was cancelled"));
    }
    newFinishedPromise(slot);
  }
  function finishAnim(obj, slot) {
    if (slot.cssName !== undefined) {
      // Host-opaque CSS timing: hold at the current
      // time, forward finish by name, report finished.
      cancelPending(slot);
      slot.holdTime = currentTimeOf(slot);
      slot.cssFinished = true;
      registerAnim(obj);
      hostControl(slot, "finish");
      slot.readyPromise = Promise.resolve(obj);
      refreshFinishState(obj, slot);
      return;
    }
    var end = endTimeOf(slot);
    var target;
    if (slot.playbackRate < 0) {
      target = 0;
    } else {
      if (!isFinite(end)) {
        throw domError("InvalidStateError",
          "Cannot finish an animation with an infinite " +
          "end time");
      }
      target = end;
    }
    cancelPending(slot);
    slot.holdTime = target;
    if (slot.timeline && slot.playbackRate !== 0) {
      slot.startTime = timelineNowOf(slot) -
        target / slot.playbackRate;
    }
    registerAnim(obj);
    if (!slot.host) {
      if (hostStart(obj, slot, false)) {
        hostControl(slot, "finish");
      }
    } else {
      hostControl(slot, "finish");
    }
    slot.readyPromise = Promise.resolve(obj);
    refreshFinishState(obj, slot);
  }

  defAccessor(AnimationProto, "id",
    function () { return animSlot(this, "id").id; },
    function (value) {
      animSlot(this, "id").id = domString(value);
    });
  defAccessor(AnimationProto, "effect",
    function () { return animSlot(this, "effect").effect; },
    function (value) {
      var slot = animSlot(this, "effect");
      var hadHost = !!slot.host;
      if (hadHost) {
        hostControl(slot, "cancel");
        slot.host = null;
      }
      setEffect(this, slot,
        value === undefined ? null : value);
      var ct = currentTimeOf(slot);
      if (hadHost && ct !== null &&
          hostStart(this, slot, false)) {
        hostControl(slot, "seek", ct);
        if (playStateOf(slot) === "paused") {
          hostControl(slot, "pause");
        }
      }
      refreshFinishState(this, slot);
      scheduleFinishTimer(this, slot);
    });
  defAccessor(AnimationProto, "timeline",
    function () {
      return animSlot(this, "timeline").timeline;
    },
    function (value) {
      var slot = animSlot(this, "timeline");
      var ct = currentTimeOf(slot);
      slot.timeline = validateTimeline(
        value === undefined ? null : value);
      if (!slot.timeline) {
        if (ct !== null) slot.holdTime = ct;
        slot.startTime = null;
      } else if (ct !== null &&
          slot.holdTime === null &&
          slot.playbackRate !== 0) {
        slot.startTime = timelineNowOf(slot) -
          ct / slot.playbackRate;
      }
      scheduleFinishTimer(this, slot);
    });
  defAccessor(AnimationProto, "startTime",
    function () {
      return animSlot(this, "startTime").startTime;
    },
    function (value) {
      var slot = animSlot(this, "startTime");
      if (value === null || value === undefined) {
        if (value === undefined) {
          throw new TypeError("startTime must be a " +
            "number or null");
        }
        var ct = currentTimeOf(slot);
        if (ct !== null) slot.holdTime = ct;
        slot.startTime = null;
        clearFinishTimer(slot);
        refreshFinishState(this, slot);
        return;
      }
      var t = toDouble(value, "startTime");
      slot.startTime = t;
      slot.holdTime = null;
      if (slot.playbackRate === 0) {
        slot.holdTime = currentTimeOf(slot) || 0;
      }
      registerAnim(this);
      refreshFinishState(this, slot);
      scheduleFinishTimer(this, slot);
    });
  defAccessor(AnimationProto, "currentTime",
    function () {
      var slot = animSlot(this, "currentTime");
      refreshFinishState(this, slot);
      return currentTimeOf(slot);
    },
    function (value) {
      var slot = animSlot(this, "currentTime");
      if (value === null) {
        slot.startTime = null;
        slot.holdTime = null;
        clearFinishTimer(slot);
        refreshFinishState(this, slot);
        return;
      }
      var t = toDouble(value, "currentTime");
      registerAnim(this);
      seekTo(this, slot, t);
    });
  defAccessor(AnimationProto, "playbackRate",
    function () {
      return animSlot(this, "playbackRate").playbackRate;
    },
    function (value) {
      var slot = animSlot(this, "playbackRate");
      var rate = toDouble(value, "playbackRate");
      var ct = currentTimeOf(slot);
      slot.playbackRate = rate;
      if (ct !== null) {
        if (rate === 0) {
          slot.holdTime = ct;
        } else if (slot.holdTime === null &&
            slot.timeline) {
          slot.startTime = timelineNowOf(slot) - ct / rate;
        } else if (slot.timeline) {
          slot.startTime = timelineNowOf(slot) - ct / rate;
        }
      }
      refreshFinishState(this, slot);
      scheduleFinishTimer(this, slot);
    });
  defGetter(AnimationProto, "playState", function () {
    var slot = animSlot(this, "playState");
    refreshFinishState(this, slot);
    return playStateOf(slot);
  });
  defGetter(AnimationProto, "pending", function () {
    return animSlot(this, "pending").pending;
  });
  defGetter(AnimationProto, "replaceState", function () {
    return animSlot(this, "replaceState").replaceState;
  });
  defGetter(AnimationProto, "ready", function () {
    return animSlot(this, "ready").readyPromise;
  });
  defGetter(AnimationProto, "finished", function () {
    var slot = animSlot(this, "finished");
    slot.finishObserved = true;
    refreshFinishState(this, slot);
    scheduleFinishTimer(this, slot);
    return slot.finishedPromise;
  });
  defMethod(AnimationProto, "play", function () {
    playAnim(this, animSlot(this, "play"));
    return undefined;
  }, 0);
  defMethod(AnimationProto, "pause", function () {
    pauseAnim(this, animSlot(this, "pause"));
    return undefined;
  }, 0);
  defMethod(AnimationProto, "cancel", function () {
    cancelAnim(this, animSlot(this, "cancel"));
    return undefined;
  }, 0);
  defMethod(AnimationProto, "finish", function () {
    finishAnim(this, animSlot(this, "finish"));
    return undefined;
  }, 0);
  defMethod(AnimationProto, "reverse", function () {
    var slot = animSlot(this, "reverse");
    if (!slot.timeline) {
      throw domError("InvalidStateError",
        "Animation has no timeline");
    }
    var ct = currentTimeOf(slot);
    slot.playbackRate = -slot.playbackRate;
    if (ct !== null && slot.holdTime === null &&
        slot.playbackRate !== 0) {
      slot.startTime = timelineNowOf(slot) -
        ct / slot.playbackRate;
    }
    // reverse() plays from the current position (or the
    // boundary when idle/finished).
    var state = playStateOf(slot);
    if (state === "idle" || state === "finished" ||
        state === "paused") {
      slot.holdTime = null;
      playAnim(this, slot);
    } else {
      beginPending(this, slot);
      refreshFinishState(this, slot);
      scheduleFinishTimer(this, slot);
    }
    return undefined;
  }, 0);
  defMethod(AnimationProto, "updatePlaybackRate",
    function (rate) {
      var slot = animSlot(this, "updatePlaybackRate");
      var value = toDouble(rate, "playbackRate");
      var ct = currentTimeOf(slot);
      slot.playbackRate = value;
      if (ct !== null) {
        if (value === 0) {
          slot.holdTime = ct;
        } else if (slot.timeline) {
          slot.startTime = timelineNowOf(slot) -
            ct / value;
          if (slot.holdTime !== null &&
              playStateOf(slot) !== "paused") {
            slot.holdTime = null;
          }
        }
      }
      beginPending(this, slot);
      refreshFinishState(this, slot);
      scheduleFinishTimer(this, slot);
      return undefined;
    }, 1);
  defMethod(AnimationProto, "persist", function () {
    var slot = animSlot(this, "persist");
    slot.replaceState = "persisted";
    registerAnim(this);
    return undefined;
  }, 0);
  defMethod(AnimationProto, "commitStyles", function () {
    var slot = animSlot(this, "commitStyles");
    var eslot = slot.effect
      ? effectSlots.get(slot.effect) : null;
    if (!eslot || !eslot.target) {
      throw domError("InvalidStateError",
        "Animation has no target to commit styles to");
    }
    var ct = currentTimeOf(slot);
    var computed = computedTiming(eslot.timing, ct);
    if (computed.progress === null) return undefined;
    var progress = eslot.timing.easingFn(
      computed.progress);
    var props = {};
    eslot.keyframes.forEach(function (entry) {
      Object.keys(entry.props).forEach(function (prop) {
        if (!props[prop]) props[prop] = [];
        props[prop].push({ offset: entry.computedOffset,
          value: entry.props[prop],
          easingFn: entry.easingFn });
      });
    });
    var el = eslot.target;
    Object.keys(props).forEach(function (prop) {
      var frames = props[prop];
      var value = interpolateFrames(frames, progress);
      try {
        el.style.setProperty(camelToKebab(prop), value);
      } catch (e) { /* read-only style */ }
    });
    return undefined;
  }, 0);
  function interpolateFrames(frames, progress) {
    if (progress <= frames[0].offset) {
      return frames[0].value;
    }
    for (var i = 1; i < frames.length; i++) {
      if (progress <= frames[i].offset) {
        var prev = frames[i - 1], cur = frames[i];
        var span = cur.offset - prev.offset;
        var f = span === 0 ? 1
          : (progress - prev.offset) / span;
        if (prev.easingFn) f = prev.easingFn(f);
        return interpolateValue(prev.value, cur.value, f);
      }
    }
    return frames[frames.length - 1].value;
  }
  function interpolateValue(a, b, f) {
    var numRe = /^(-?[\d.]+)([a-z%]*)$/i;
    var ma = numRe.exec(String(a).trim());
    var mb = numRe.exec(String(b).trim());
    if (ma && mb && ma[2] === mb[2]) {
      var v = Number(ma[1]) +
        (Number(mb[1]) - Number(ma[1])) * f;
      return String(Math.round(v * 10000) / 10000) + ma[2];
    }
    var rgbRe = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,\s/]+([\d.]+))?\s*\)$/i;
    var ca = rgbRe.exec(String(a).trim());
    var cb = rgbRe.exec(String(b).trim());
    if (ca && cb) {
      function mix(x, y) {
        return Math.round(Number(x) +
          (Number(y) - Number(x)) * f);
      }
      var alphaA = ca[4] === undefined ? 1 : Number(ca[4]);
      var alphaB = cb[4] === undefined ? 1 : Number(cb[4]);
      var alpha = alphaA + (alphaB - alphaA) * f;
      return "rgba(" + mix(ca[1], cb[1]) + ", " +
        mix(ca[2], cb[2]) + ", " + mix(ca[3], cb[3]) +
        ", " + (Math.round(alpha * 10000) / 10000) + ")";
    }
    return f < 0.5 ? a : b;
  }

  // ---------- CSSAnimation / CSSTransition ----------
  var CSSAnimationProto = Object.create(AnimationProto);
  var CSSAnimationCtor = illegalCtor("CSSAnimation",
    CSSAnimationProto);
  try {
    Object.setPrototypeOf(CSSAnimationCtor, AnimationCtor);
  } catch (e) { /* locked */ }
  defGlobal("CSSAnimation", CSSAnimationCtor);
  defGetter(CSSAnimationProto, "animationName",
    function () {
      var slot = animSlots.get(this);
      if (!slot || slot.cssName === undefined) {
        throw brandError("CSSAnimation", "animationName");
      }
      return slot.cssName;
    });
  var CSSTransitionProto = Object.create(AnimationProto);
  var CSSTransitionCtor = illegalCtor("CSSTransition",
    CSSTransitionProto);
  try {
    Object.setPrototypeOf(CSSTransitionCtor,
      AnimationCtor);
  } catch (e) { /* locked */ }
  defGlobal("CSSTransition", CSSTransitionCtor);
  defGetter(CSSTransitionProto, "transitionProperty",
    function () {
      var slot = animSlots.get(this);
      if (!slot || slot.transitionProperty === undefined) {
        throw brandError("CSSTransition",
          "transitionProperty");
      }
      return slot.transitionProperty;
    });

  function adoptCssAnimation(el, info) {
    var byName = cssCache.get(el);
    if (!byName) {
      byName = new Map();
      cssCache.set(el, byName);
    }
    var existing = byName.get(info.name);
    if (existing) {
      var eslot0 = animSlots.get(existing);
      if (info.finished && eslot0 && !eslot0.cssFinished) {
        eslot0.cssFinished = true;
        eslot0.holdTime = currentTimeOf(eslot0);
        refreshFinishState(existing, eslot0);
      }
      return existing;
    }
    var effect = Object.create(KeyframeEffectProto);
    initEffect(effect, el, [], null);
    var obj;
    var controls = null;
    if (info.native) {
      obj = info.native;
      controls = captureNativeControls(obj);
      Object.getOwnPropertyNames(obj).forEach(
        function (key) {
          try { delete obj[key]; } catch (e) {}
        });
      try {
        Object.setPrototypeOf(obj, CSSAnimationProto);
      } catch (e) { /* locked */ }
    } else {
      obj = Object.create(CSSAnimationProto);
    }
    var slot = initAnim(obj, effect, undefined);
    slot.cssName = info.name;
    slot.id = info.name;
    slot.cssFinished = !!info.finished;
    slot.startTime = timelineNowOf(slot);
    if (controls) {
      slot.host = { kind: "quick", el: el,
        native: obj, controls: controls };
      nativeToAnim.set(obj, obj);
    }
    if (slot.cssFinished) {
      slot.holdTime = 0;
    }
    byName.set(info.name, obj);
    registerAnim(obj);
    return obj;
  }

  // ---------- AnimationPlaybackEvent ----------
  var playbackSlots = new WeakMap();
  var AnimationPlaybackEventProto =
    Object.create(G.Event.prototype);
  var AnimationPlaybackEventCtor = function (type, init) {
    requireNew(this, AnimationPlaybackEventCtor,
      "AnimationPlaybackEvent");
    var dict = init && typeof init === "object" ? init : {};
    var currentTime = dict.currentTime === undefined ||
        dict.currentTime === null
      ? null : toDouble(dict.currentTime, "currentTime");
    var timelineTime = dict.timelineTime === undefined ||
        dict.timelineTime === null
      ? null : toDouble(dict.timelineTime, "timelineTime");
    var ev = new G.Event(type, dict);
    try {
      Object.setPrototypeOf(ev,
        Object.getPrototypeOf(this));
    } catch (e) { /* locked */ }
    var slot = { currentTime: currentTime,
      timelineTime: timelineTime };
    playbackSlots.set(ev, slot);
    if (this !== ev) {
      // tok-js derived constructors ignore the
      // return-override event; initialise `this` too.
      playbackSlots.set(this, slot);
      ["type", "bubbles", "cancelable", "composed",
       "isTrusted", "eventPhase", "defaultPrevented",
       "timeStamp"].forEach(function (field) {
        try {
          if (ev[field] !== undefined) this[field] = ev[field];
        } catch (e) { /* read-only */ }
      }.bind(this));
    }
    return ev;
  };
  finishCtor(AnimationPlaybackEventCtor,
    "AnimationPlaybackEvent", 1,
    AnimationPlaybackEventProto);
  try {
    Object.setPrototypeOf(AnimationPlaybackEventCtor,
      G.Event);
  } catch (e) { /* locked */ }
  defGlobal("AnimationPlaybackEvent",
    AnimationPlaybackEventCtor);
  defGetter(AnimationPlaybackEventProto, "currentTime",
    function () {
      var slot = playbackSlots.get(this);
      if (!slot) {
        throw brandError("AnimationPlaybackEvent",
          "currentTime");
      }
      return slot.currentTime;
    });
  defGetter(AnimationPlaybackEventProto, "timelineTime",
    function () {
      var slot = playbackSlots.get(this);
      if (!slot) {
        throw brandError("AnimationPlaybackEvent",
          "timelineTime");
      }
      return slot.timelineTime;
    });

  // ---------- getAnimations ----------
  function isRelevant(obj, slot) {
    refreshFinishState(obj, slot);
    var state = playStateOf(slot);
    if (state === "running" || state === "paused") {
      return true;
    }
    if (state === "finished") {
      if (slot.replaceState === "persisted") return true;
      if (slot.cssName !== undefined) return false;
      var eslot = slot.effect
        ? effectSlots.get(slot.effect) : null;
      var fill = eslot ? eslot.timing.fill : "none";
      return fill === "forwards" || fill === "both";
    }
    return false;
  }
  function pruneRegistry() {
    registry = registry.filter(function (obj) {
      var slot = animSlots.get(obj);
      if (!slot) return false;
      var state = playStateOf(slot);
      if (state === "idle") return false;
      if (state === "finished" &&
          slot.replaceState !== "persisted" &&
          !isRelevant(obj, slot)) {
        return false;
      }
      return true;
    });
  }
  function targetOf(slot) {
    if (!slot.effect) return null;
    var eslot = effectSlots.get(slot.effect);
    return eslot ? eslot.target : null;
  }
  function collectAnimations(rootEl, subtree,
      documentWide) {
    pruneRegistry();
    var out = [];
    registry.forEach(function (obj) {
      var slot = animSlots.get(obj);
      if (!slot || !isRelevant(obj, slot)) return;
      var target = targetOf(slot);
      if (documentWide) {
        if (!target) return;
        var connected = false;
        try { connected = !!target.isConnected; }
        catch (e) { connected = false; }
        if (!connected) return;
      } else if (subtree) {
        if (!target) return;
        var inside = target === rootEl;
        if (!inside) {
          try { inside = rootEl.contains(target); }
          catch (e) { inside = false; }
        }
        if (!inside) return;
      } else if (target !== rootEl) {
        return;
      }
      out.push(obj);
    });
    // Host CSS animations (adopted as CSSAnimation).
    var elements = [];
    if (documentWide) {
      try {
        var all = G.document.querySelectorAll("*");
        for (var i = 0; i < all.length; i++) {
          elements.push(all[i]);
        }
      } catch (e) { /* no document */ }
    } else {
      elements.push(rootEl);
      if (subtree) {
        try {
          var desc = rootEl.querySelectorAll("*");
          for (var j = 0; j < desc.length; j++) {
            elements.push(desc[j]);
          }
        } catch (e) { /* detached */ }
      }
    }
    elements.forEach(function (el) {
      hostList(el).forEach(function (info) {
        if (info.native && nativeToAnim.get(info.native)) {
          return; // already a registry animation
        }
        if (info.id !== null && info.id !== undefined) {
          return; // tok WAAPI: registry already has it
        }
        if (info.name === null || info.name === undefined) {
          return;
        }
        var css = adoptCssAnimation(el, info);
        var slot = animSlots.get(css);
        if (slot && isRelevant(css, slot) &&
            out.indexOf(css) < 0) {
          out.push(css);
        }
      });
    });
    out.sort(function (a, b) {
      return animSlots.get(a).seq - animSlots.get(b).seq;
    });
    return out;
  }

  // ---------- Element.animate / getAnimations ----------
  defMethod(G.Element.prototype, "animate",
    function (keyframes, options) {
      if (!protoIncludes(G.Element.prototype, this)) {
        throw brandError("Element", "animate");
      }
      var id = "";
      var timeline = undefined;
      if (options && typeof options === "object") {
        if (options.id !== undefined) {
          id = domString(options.id);
        }
        if (options.timeline !== undefined) {
          timeline = validateTimeline(options.timeline);
        }
      }
      var effect = Object.create(KeyframeEffectProto);
      initEffect(effect, this, keyframes, options);
      var obj = Object.create(AnimationProto);
      var slot = initAnim(obj, effect, timeline);
      slot.id = id;
      if (slot.timeline) {
        // Start now (play() semantics without forwarding
        // a redundant host play op).
        var adopted = hostStart(obj, slot, true);
        if (adopted && typeof adopted === "object" &&
            adopted !== obj) {
          animSlots.set(adopted, slot);
          effectSlots.get(effect).animation = adopted;
          obj = adopted;
        }
        slot.holdTime = null;
        slot.startTime = timelineNowOf(slot);
        registerAnim(obj);
        beginPending(obj, slot);
        refreshFinishState(obj, slot);
        scheduleFinishTimer(obj, slot);
      }
      return obj;
    }, 1);
  defMethod(G.Element.prototype, "getAnimations",
    function (options) {
      if (!protoIncludes(G.Element.prototype, this)) {
        throw brandError("Element", "getAnimations");
      }
      var subtree = !!(options &&
        typeof options === "object" && options.subtree);
      return collectAnimations(this, subtree, false);
    }, 0);
  defMethod(G.Document.prototype, "getAnimations",
    function () {
      if (!protoIncludes(G.Document.prototype, this)) {
        throw brandError("Document", "getAnimations");
      }
      return collectAnimations(null, false, true);
    }, 0);

  // Test/navigation reset: drop registry + timers. The
  // realm reset reinstalls the family anyway; this is
  // for differential harnesses swapping hosts in-place.
  Object.defineProperty(G, "__plutoResetAnimation", {
    value: function () {
      registry.forEach(function (obj) {
        var slot = animSlots.get(obj);
        if (slot) clearFinishTimer(slot);
      });
      registry = [];
      cssCache = new WeakMap();
    },
    writable: true, configurable: true
  });
})();

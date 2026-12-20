// WebAudio interface family (round R6, Erin 2026-12-18
// "continue to do rounds and rounds of js api's"; ranking +
// audit in tok-js/docs/WEB-API-NEXT.md — AudioContext is
// rank 51, created on ~5.4% of page loads, and the whole
// family was missing in BOTH engines).
//
// ONE implementation, run verbatim in both engines (the
// xml/dom_core/css_obs/worker_canvas/wintertc precedent):
// QuickJS installs it after wasm_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude part 19
// (build.rs), and the tok worker overlay re-invokes
// __plutoWebAudioApplyWorker after turning the page realm
// into a worker realm (AudioContext is Window-only;
// OfflineAudioContext + nodes stay, per spec).
//
// Behaviour: OfflineAudioContext renders the real graph
// deterministically in JS (128-frame quanta, pull-based):
// oscillator / buffer / constant sources, gain, biquad,
// IIR, delay (feedback cycles included), waveshaper,
// dynamics compressor, convolver, analyser (real FFT),
// stereo panner, panner (equal-power + distance), channel
// splitter/merger, script processor. AudioParam automation
// timeline (setValue/linear/exponential/setTarget/curve/
// cancel/cancelAndHold) is sample-accurate for gain /
// frequency / detune / playbackRate / offset / pan /
// delayTime; filter coefficients and panner geometry are
// recomputed per quantum (k-rate approximation, stated).
// decodeAudioData really decodes WAV (PCM 8/16/24/32 +
// float, resampled to the context rate); other codecs
// reject EncodingError — no fake decode. Realtime
// AudioContext is a silent sink: Pluto has no host audio
// device wired, so currentTime advances while running and
// scheduled-source ended events fire, but no samples reach
// a device and a realtime Analyser reads silence. (Stage
// 5b supersedes this: realtime contexts render the same
// graph in quanta on a timer pump and push interleaved
// samples to registry.hostCompletion's pluto-media sink —
// cpal device when one opens, counting null sink when
// none does, in which case state reports "interrupted"
// honestly while the graph/analyser still run.)
// MediaElement/MediaStream sources output silence (host
// media samples are not exposed to JS); createMediaStream-
// Destination and AudioWorkletNode throw NotSupportedError
// (no MediaStream / worklet host yet); audioWorklet.
// addModule rejects NotSupportedError.
(function () {
  "use strict";
  var G = globalThis;
  if (typeof G.AudioContext === "function" &&
      typeof G.OfflineAudioContext === "function") {
    return; // host already provides WebAudio: leave it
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
  function setProto(ctor, proto) {
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: true, enumerable: false,
        configurable: false
      });
    } catch (e) {
      try { ctor.prototype = proto; } catch (e2) {}
    }
  }
  function finishCtor(ctor, name, length, proto) {
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: length });
    setProto(ctor, proto);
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
    Object.defineProperty(proto, prop, {
      get: get, enumerable: true, configurable: true
    });
  }
  function defAccessor(proto, prop, get, set) {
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
      } catch (e) {}
    }
    try {
      Object.defineProperty(fn, "name", { value: prop });
    } catch (e) {}
    Object.defineProperty(proto, prop, {
      value: fn, writable: true, enumerable: true,
      configurable: true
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
  function brand(map, obj, what) {
    var b = (obj && (typeof obj === "object" ||
      typeof obj === "function")) ? map.get(obj) : undefined;
    if (!b) {
      throw new TypeError(what +
        " called on incompatible receiver");
    }
    return b;
  }
  function num(v) { return Number(v); }
  function clamp(v, lo, hi) {
    return v < lo ? lo : (v > hi ? hi : v);
  }
  function isFiniteNum(v) {
    return typeof v === "number" && isFinite(v);
  }

  // tok-js has no Number.prototype.toFixed (R5 engine
  // gap; pages use it constantly). Install a spec-shaped
  // polyfill only when missing; QuickJS keeps its native.
  if (typeof Number.prototype.toFixed !== "function") {
    Object.defineProperty(Number.prototype, "toFixed", {
      value: function (fractionDigits) {
        var x = Number(this);
        var f = fractionDigits === undefined ? 0 :
          Math.floor(Number(fractionDigits)) || 0;
        if (f < 0 || f > 100) {
          throw new RangeError(
            "toFixed() digits argument must be between " +
            "0 and 100");
        }
        if (!isFinite(x)) return String(x);
        var sign = "";
        if (x < 0) { sign = "-"; x = -x; }
        var pow = Math.pow(10, f);
        var n = Math.round(x * pow);
        var digits = String(n);
        if (f === 0) return sign + digits;
        while (digits.length <= f) digits = "0" + digits;
        return sign + digits.slice(0, digits.length - f) +
          "." + digits.slice(digits.length - f);
      },
      writable: true, configurable: true
    });
  }

  var ctxSlots = new WeakMap();
  var nodeSlots = new WeakMap();
  var paramSlots = new WeakMap();
  var bufferSlots = new WeakMap();
  var waveSlots = new WeakMap();
  var listenerSlots = new WeakMap();
  var workletSlots = new WeakMap();
  var nextNodeId = 1;

  // ---------- event listener plumbing ----------
  // Instances carry their own listener list in the slot;
  // prototype chain still runs through EventTarget so
  // instanceof EventTarget holds (css_obs precedent).
  function addListener(slot, type, fn, options) {
    if (typeof fn !== "function" &&
        !(fn && typeof fn === "object" &&
          typeof fn.handleEvent === "function")) return;
    var capture = !!(options && (options === true ||
      (typeof options === "object" && options.capture)));
    var t = String(type);
    for (var i = 0; i < slot.listeners.length; i++) {
      var e = slot.listeners[i];
      if (e.type === t && e.fn === fn &&
          e.capture === capture) return;
    }
    slot.listeners.push({
      type: t, fn: fn, capture: capture,
      once: !!(options && typeof options === "object" &&
        options.once)
    });
  }
  function removeListener(slot, type, fn, options) {
    var capture = !!(options && (options === true ||
      (typeof options === "object" && options.capture)));
    var t = String(type);
    slot.listeners = slot.listeners.filter(function (e) {
      return !(e.type === t && e.fn === fn &&
        e.capture === capture);
    });
  }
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
  function makeEvent(type) {
    var ev;
    try {
      ev = new G.Event(type);
    } catch (e) {
      ev = { type: type, defaultPrevented: false };
    }
    return ev;
  }
  function makeTypedEvent(proto, type) {
    var ev;
    try {
      ev = new G.Event(type);
      Object.setPrototypeOf(ev, proto);
    } catch (e) {
      ev = Object.create(proto);
      try {
        Object.defineProperty(ev, "type", {
          value: String(type), enumerable: true
        });
      } catch (e2) {}
    }
    return ev;
  }
  function defEventTargetMethods(proto, slots, iface) {
    defMethod(proto, "addEventListener",
      function (type, fn, options) {
        addListener(brand(slots, this,
          iface + ".addEventListener"), type, fn, options);
      }, 2);
    defMethod(proto, "removeEventListener",
      function (type, fn, options) {
        removeListener(brand(slots, this,
          iface + ".removeEventListener"), type, fn,
          options);
      }, 2);
    defMethod(proto, "dispatchEvent", function (ev) {
      var slot = brand(slots, this,
        iface + ".dispatchEvent");
      if (!ev || typeof ev.type !== "string") {
        throw new TypeError(iface +
          ".dispatchEvent: argument is not an Event");
      }
      return fireEvent(this, slot, ev);
    }, 1);
  }
  function defHandlerProp(proto, slots, iface, prop) {
    defAccessor(proto, prop, function () {
      var slot = brand(slots, this, iface + "." + prop);
      return slot[prop] || null;
    }, function (fn) {
      var slot = brand(slots, this, iface + "." + prop);
      slot[prop] = (typeof fn === "function") ? fn : null;
    });
  }

  // ---------- AudioParam ----------
  var AudioParamProto = {};
  var AudioParam = illegalCtor("AudioParam", AudioParamProto);

  function makeParam(ctxObj, defaultValue, minValue,
      maxValue, rate) {
    var obj = Object.create(AudioParamProto);
    paramSlots.set(obj, {
      ctx: ctxObj, value: defaultValue,
      defaultValue: defaultValue, minValue: minValue,
      maxValue: maxValue, rate: rate || "a-rate",
      events: [], inputs: []
    });
    return obj;
  }
  function paramValueAt(slot, t) {
    var events = slot.events;
    if (!events.length) return slot.value;
    var prevTime = 0;
    var prevValue = slot.value;
    var value = slot.value;
    for (var i = 0; i < events.length; i++) {
      var ev = events[i];
      if (t < ev.time) {
        if (ev.type === "linearRamp") {
          var span = ev.time - prevTime;
          if (span <= 0) return ev.value;
          var f = (t - prevTime) / span;
          return prevValue + (ev.value - prevValue) * f;
        }
        if (ev.type === "exponentialRamp") {
          var espan = ev.time - prevTime;
          if (espan <= 0) return ev.value;
          var ef = (t - prevTime) / espan;
          return prevValue *
            Math.pow(ev.value / prevValue, ef);
        }
        if (ev.type === "setValueCurve") {
          // curve starts at ev.time; before it, prev holds
          return value;
        }
        return value;
      }
      // t >= ev.time: apply this event, keep scanning
      if (ev.type === "setValue" ||
          ev.type === "linearRamp" ||
          ev.type === "exponentialRamp") {
        value = ev.value;
        prevTime = ev.time;
        prevValue = ev.value;
      } else if (ev.type === "setTarget") {
        var startVal = valueAtTargetStart(slot, i);
        value = ev.value + (startVal - ev.value) *
          Math.exp(-(t - ev.time) / ev.timeConstant);
        prevTime = ev.time;
        prevValue = startVal;
      } else if (ev.type === "setValueCurve") {
        var end = ev.time + ev.duration;
        if (t >= end) {
          value = ev.curve[ev.curve.length - 1];
          prevTime = end;
          prevValue = value;
        } else {
          var pos = (t - ev.time) / ev.duration *
            (ev.curve.length - 1);
          var idx = Math.floor(pos);
          var frac = pos - idx;
          var a = ev.curve[idx];
          var b = ev.curve[Math.min(idx + 1,
            ev.curve.length - 1)];
          value = a + (b - a) * frac;
          prevTime = t;
          prevValue = value;
          return value;
        }
      }
    }
    return value;
  }
  // Value just before events[i] (a setTarget) takes over.
  function valueAtTargetStart(slot, i) {
    var saved = slot.events;
    slot.events = saved.slice(0, i);
    var v = paramValueAt(slot, saved[i].time);
    slot.events = saved;
    return v;
  }
  function insertParamEvent(slot, ev) {
    // Keep sorted by time; later inserts at the same time
    // replace an earlier setValue at that time (spec-ish).
    var events = slot.events;
    var i = events.length;
    while (i > 0 && events[i - 1].time > ev.time) i--;
    events.splice(i, 0, ev);
  }
  function checkParamTime(ctxSlot, t, what) {
    var v = num(t);
    if (!isFinite(v) || v < 0) {
      throw new RangeError(what +
        ": time must be a finite non-negative number");
    }
    return v;
  }
  defAccessor(AudioParamProto, "value", function () {
    var slot = brand(paramSlots, this, "AudioParam.value");
    var ctxSlot = ctxSlots.get(slot.ctx);
    var t = ctxSlot ? ctxCurrentTime(ctxSlot) : 0;
    return paramValueAt(slot, t) + paramInputValue(slot, t);
  }, function (v) {
    var slot = brand(paramSlots, this, "AudioParam.value");
    var n = num(v);
    if (!isFinite(n)) {
      throw new TypeError(
        "AudioParam.value: value must be finite");
    }
    slot.value = n;
  });
  defGetter(AudioParamProto, "defaultValue", function () {
    return brand(paramSlots, this,
      "AudioParam.defaultValue").defaultValue;
  });
  defGetter(AudioParamProto, "minValue", function () {
    return brand(paramSlots, this,
      "AudioParam.minValue").minValue;
  });
  defGetter(AudioParamProto, "maxValue", function () {
    return brand(paramSlots, this,
      "AudioParam.maxValue").maxValue;
  });
  defGetter(AudioParamProto, "automationRate", function () {
    return brand(paramSlots, this,
      "AudioParam.automationRate").rate;
  });
  defMethod(AudioParamProto, "setValueAtTime",
    function (value, startTime) {
      var slot = brand(paramSlots, this,
        "AudioParam.setValueAtTime");
      var v = num(value);
      if (!isFinite(v)) throw new TypeError(
        "AudioParam.setValueAtTime: value must be finite");
      var t = checkParamTime(null, startTime,
        "AudioParam.setValueAtTime");
      insertParamEvent(slot,
        { type: "setValue", value: v, time: t });
      return this;
    }, 2);
  defMethod(AudioParamProto, "linearRampToValueAtTime",
    function (value, endTime) {
      var slot = brand(paramSlots, this,
        "AudioParam.linearRampToValueAtTime");
      var v = num(value);
      if (!isFinite(v)) throw new TypeError(
        "AudioParam.linearRampToValueAtTime: " +
        "value must be finite");
      var t = checkParamTime(null, endTime,
        "AudioParam.linearRampToValueAtTime");
      insertParamEvent(slot,
        { type: "linearRamp", value: v, time: t });
      return this;
    }, 2);
  defMethod(AudioParamProto, "exponentialRampToValueAtTime",
    function (value, endTime) {
      var slot = brand(paramSlots, this,
        "AudioParam.exponentialRampToValueAtTime");
      var v = num(value);
      if (!isFinite(v)) throw new TypeError(
        "AudioParam.exponentialRampToValueAtTime: " +
        "value must be finite");
      if (v === 0) {
        throw domError("NotSupportedError",
          "AudioParam.exponentialRampToValueAtTime: " +
          "value must not be 0");
      }
      var t = checkParamTime(null, endTime,
        "AudioParam.exponentialRampToValueAtTime");
      insertParamEvent(slot,
        { type: "exponentialRamp", value: v, time: t });
      return this;
    }, 2);
  defMethod(AudioParamProto, "setTargetAtTime",
    function (target, startTime, timeConstant) {
      var slot = brand(paramSlots, this,
        "AudioParam.setTargetAtTime");
      var v = num(target);
      var tc = num(timeConstant);
      if (!isFinite(v)) throw new TypeError(
        "AudioParam.setTargetAtTime: target must be finite");
      if (!isFinite(tc) || tc < 0) throw new RangeError(
        "AudioParam.setTargetAtTime: timeConstant must " +
        "be a finite non-negative number");
      var t = checkParamTime(null, startTime,
        "AudioParam.setTargetAtTime");
      insertParamEvent(slot, {
        type: "setTarget", value: v, time: t,
        timeConstant: tc
      });
      return this;
    }, 3);
  defMethod(AudioParamProto, "setValueCurveAtTime",
    function (values, startTime, duration) {
      var slot = brand(paramSlots, this,
        "AudioParam.setValueCurveAtTime");
      if (!values || typeof values.length !== "number" ||
          values.length < 2) {
        throw domError("InvalidStateError",
          "AudioParam.setValueCurveAtTime: curve must " +
          "have at least 2 values");
      }
      var curve = [];
      for (var i = 0; i < values.length; i++) {
        var v = num(values[i]);
        if (!isFinite(v)) throw new TypeError(
          "AudioParam.setValueCurveAtTime: values must " +
          "be finite");
        curve.push(v);
      }
      var d = num(duration);
      if (!isFinite(d) || d <= 0) throw new RangeError(
        "AudioParam.setValueCurveAtTime: duration must " +
        "be positive");
      var t = checkParamTime(null, startTime,
        "AudioParam.setValueCurveAtTime");
      insertParamEvent(slot, {
        type: "setValueCurve", curve: curve, time: t,
        duration: d
      });
      return this;
    }, 3);
  defMethod(AudioParamProto, "cancelScheduledValues",
    function (cancelTime) {
      var slot = brand(paramSlots, this,
        "AudioParam.cancelScheduledValues");
      var t = checkParamTime(null, cancelTime,
        "AudioParam.cancelScheduledValues");
      slot.events = slot.events.filter(function (ev) {
        return ev.time < t;
      });
      return this;
    }, 1);
  defMethod(AudioParamProto, "cancelAndHoldAtTime",
    function (cancelTime) {
      var slot = brand(paramSlots, this,
        "AudioParam.cancelAndHoldAtTime");
      var t = checkParamTime(null, cancelTime,
        "AudioParam.cancelAndHoldAtTime");
      var held = paramValueAt(slot, t);
      slot.events = slot.events.filter(function (ev) {
        return ev.time < t;
      });
      insertParamEvent(slot,
        { type: "setValue", value: held, time: t });
      return this;
    }, 1);
  // Sum of audio-rate inputs connected to this param,
  // evaluated during offline rendering only (memoised
  // per quantum by the renderer through slot.renderCache).
  function paramInputValue(slot, t) {
    return 0;
  }
  function paramQuantumValues(paramObj, startSample, frames,
      sampleRate, memo) {
    var slot = paramSlots.get(paramObj);
    var out = [];
    var i;
    if (!slot.events.length && !slot.inputs.length) {
      for (i = 0; i < frames; i++) out.push(slot.value);
      return out;
    }
    for (i = 0; i < frames; i++) {
      out.push(paramValueAt(slot,
        (startSample + i) / sampleRate));
    }
    if (slot.inputs.length && memo) {
      for (var k = 0; k < slot.inputs.length; k++) {
        var conn = slot.inputs[k];
        var pulled = pullNode(conn.from, frames,
          startSample, memo);
        var outCh = pulled[conn.output] || pulled[0];
        if (!outCh || !outCh.length) continue;
        // audio-rate input: first channel (spec mixes to
        // mono for params)
        var ch = outCh[0];
        for (i = 0; i < frames; i++) out[i] += ch[i];
      }
    }
    return out;
  }
  function paramValueQuantumStart(paramObj, startSample,
      sampleRate) {
    var slot = paramSlots.get(paramObj);
    return paramValueAt(slot, startSample / sampleRate);
  }

  function zerosArr(n) {
    var a = [];
    for (var i = 0; i < n; i++) a.push(0);
    return a;
  }

  // ---------- AudioBuffer ----------
  var AudioBufferProto = {};
  var allBufferSlots = [];
  function initBuffer(obj, channels, length, sampleRate) {
    var chans = [];
    var views = [];
    for (var i = 0; i < channels; i++) {
      chans.push(zerosArr(length));
      views.push(null);
    }
    var slot = {
      channels: chans, views: views, length: length,
      sampleRate: sampleRate
    };
    bufferSlots.set(obj, slot);
    allBufferSlots.push(slot);
    return obj;
  }
  // getChannelData views are Float32Array (API surface);
  // internal data is plain arrays (tok typed-array cost).
  // Sync view->data before internal reads, data->view
  // before handing a view back after internal writes.
  function syncBufferIn(slot) {
    for (var c = 0; c < slot.channels.length; c++) {
      var view = slot.views[c];
      if (!view) continue;
      var data = slot.channels[c];
      for (var i = 0; i < slot.length; i++) {
        data[i] = view[i];
      }
    }
  }
  function syncBufferOut(slot) {
    for (var c = 0; c < slot.channels.length; c++) {
      var view = slot.views[c];
      if (!view) continue;
      var data = slot.channels[c];
      for (var i = 0; i < slot.length; i++) {
        view[i] = data[i];
      }
    }
  }
  function syncAllBuffersIn() {
    for (var i = 0; i < allBufferSlots.length; i++) {
      syncBufferIn(allBufferSlots[i]);
    }
  }
  function makeBuffer(channels, length, sampleRate) {
    return initBuffer(Object.create(AudioBufferProto),
      channels, length, sampleRate);
  }
  function checkBufferArgs(channels, length, sampleRate,
      what) {
    channels = num(channels);
    length = num(length);
    sampleRate = num(sampleRate);
    if (!isFinite(channels) || channels < 1 ||
        channels > 32 || Math.floor(channels) !== channels) {
      throw domError("NotSupportedError", what +
        ": numberOfChannels must be between 1 and 32");
    }
    if (!isFinite(length) || length <= 0) {
      throw domError("NotSupportedError", what +
        ": length must be positive");
    }
    if (!isFinite(sampleRate) || sampleRate < 8000 ||
        sampleRate > 96000) {
      throw domError("NotSupportedError", what +
        ": sampleRate must be between 8000 and 96000");
    }
    return [channels, Math.floor(length), sampleRate];
  }
  var AudioBuffer = function AudioBuffer(options) {
    if (!(this instanceof AudioBuffer)) {
      throw new TypeError("Failed to construct " +
        "'AudioBuffer': Please use the 'new' operator");
    }
    if (!options || typeof options !== "object") {
      throw new TypeError("Failed to construct " +
        "'AudioBuffer': options required");
    }
    var args = checkBufferArgs(
      options.numberOfChannels === undefined ? 1 :
        options.numberOfChannels,
      options.length, options.sampleRate, "AudioBuffer");
    initBuffer(this, args[0], args[1], args[2]);
  };
  finishCtor(AudioBuffer, "AudioBuffer", 1, AudioBufferProto);
  defGetter(AudioBufferProto, "sampleRate", function () {
    return brand(bufferSlots, this,
      "AudioBuffer.sampleRate").sampleRate;
  });
  defGetter(AudioBufferProto, "length", function () {
    return brand(bufferSlots, this,
      "AudioBuffer.length").length;
  });
  defGetter(AudioBufferProto, "duration", function () {
    var s = brand(bufferSlots, this, "AudioBuffer.duration");
    return s.length / s.sampleRate;
  });
  defGetter(AudioBufferProto, "numberOfChannels",
    function () {
      return brand(bufferSlots, this,
        "AudioBuffer.numberOfChannels").channels.length;
    });
  defMethod(AudioBufferProto, "getChannelData",
    function (channel) {
      var s = brand(bufferSlots, this,
        "AudioBuffer.getChannelData");
      var c = num(channel);
      if (!isFinite(c) || c < 0 ||
          c >= s.channels.length ||
          Math.floor(c) !== c) {
        throw domError("IndexSizeError",
          "AudioBuffer.getChannelData: channel out of range");
      }
      if (!s.views[c]) {
        s.views[c] = new Float32Array(s.length);
      }
      syncBufferOut(s);
      return s.views[c];
    }, 1);
  defMethod(AudioBufferProto, "copyFromChannel",
    function (destination, channelNumber, startInChannel) {
      var s = brand(bufferSlots, this,
        "AudioBuffer.copyFromChannel");
      var c = num(channelNumber);
      if (!isFinite(c) || c < 0 || c >= s.channels.length) {
        throw domError("IndexSizeError",
          "AudioBuffer.copyFromChannel: channel out of " +
          "range");
      }
      if (!destination ||
          typeof destination.length !== "number") {
        throw new TypeError("AudioBuffer.copyFromChannel: " +
          "destination must be a Float32Array");
      }
      var start = startInChannel === undefined ? 0 :
        Math.max(0, Math.floor(num(startInChannel)) || 0);
      syncBufferIn(s);
      var src = s.channels[c];
      var n = Math.min(destination.length,
        src.length - start);
      for (var i = 0; i < n; i++) {
        destination[i] = src[start + i];
      }
    }, 2);
  defMethod(AudioBufferProto, "copyToChannel",
    function (source, channelNumber, startInChannel) {
      var s = brand(bufferSlots, this,
        "AudioBuffer.copyToChannel");
      var c = num(channelNumber);
      if (!isFinite(c) || c < 0 || c >= s.channels.length) {
        throw domError("IndexSizeError",
          "AudioBuffer.copyToChannel: channel out of range");
      }
      if (!source || typeof source.length !== "number") {
        throw new TypeError("AudioBuffer.copyToChannel: " +
          "source must be a Float32Array");
      }
      var start = startInChannel === undefined ? 0 :
        Math.max(0, Math.floor(num(startInChannel)) || 0);
      var dst = s.channels[c];
      var n = Math.min(source.length, dst.length - start);
      for (var i = 0; i < n; i++) dst[start + i] = source[i];
      syncBufferOut(s);
    }, 2);

  // ---------- PeriodicWave ----------
  var PeriodicWaveProto = {};
  function initWave(obj, real, imag, disableNormalization) {
    var n = Math.max(real ? real.length : 0,
      imag ? imag.length : 0);
    if (n < 2) {
      throw domError("IndexSizeError",
        "PeriodicWave: real/imag must have at least " +
        "2 elements");
    }
    var r = zerosArr(n);
    var im = zerosArr(n);
    var i;
    if (real) for (i = 0; i < real.length; i++) r[i] = real[i];
    if (imag) for (i = 0; i < imag.length; i++) im[i] = imag[i];
    // Precompute one period (2048 table) by summing
    // harmonics: x(t) = sum real[k]cos(2pikt) +
    // imag[k]sin(2pikt). Normalise peak to 1 unless
    // disableNormalization (spec default normalises).
    var TABLE = 2048;
    var table = zerosArr(TABLE + 1);
    var peak = 0;
    for (i = 0; i < TABLE; i++) {
      var phase = i / TABLE;
      var v = r[0];
      for (var k = 1; k < n; k++) {
        var ang = 2 * Math.PI * k * phase;
        v += r[k] * Math.cos(ang) + im[k] * Math.sin(ang);
      }
      table[i] = v;
      if (Math.abs(v) > peak) peak = Math.abs(v);
    }
    if (!disableNormalization && peak > 0) {
      for (i = 0; i < TABLE; i++) table[i] /= peak;
    }
    table[TABLE] = table[0];
    waveSlots.set(obj, { table: table });
    return obj;
  }
  var PeriodicWave = function PeriodicWave(context, options) {
    if (!(this instanceof PeriodicWave)) {
      throw new TypeError("Failed to construct " +
        "'PeriodicWave': Please use the 'new' operator");
    }
    if (!ctxSlots.get(context)) {
      throw new TypeError("Failed to construct " +
        "'PeriodicWave': context is not a " +
        "BaseAudioContext");
    }
    options = options || {};
    initWave(this, options.real, options.imag,
      !!options.disableNormalization);
  };
  finishCtor(PeriodicWave, "PeriodicWave", 1,
    PeriodicWaveProto);

  // ---------- AudioListener ----------
  var AudioListenerProto = {};
  var AudioListener = illegalCtor("AudioListener",
    AudioListenerProto);
  function makeListener(ctxObj) {
    var obj = Object.create(AudioListenerProto);
    var slot = { ctx: ctxObj };
    var names = ["positionX", "positionY", "positionZ",
      "forwardX", "forwardY", "forwardZ",
      "upX", "upY", "upZ"];
    var defaults = [0, 0, 0, 0, 0, -1, 0, 1, 0];
    for (var i = 0; i < names.length; i++) {
      slot[names[i]] = makeParam(ctxObj, defaults[i],
        -3.4028235e38, 3.4028235e38, "a-rate");
    }
    listenerSlots.set(obj, slot);
    return obj;
  }
  ["positionX", "positionY", "positionZ", "forwardX",
   "forwardY", "forwardZ", "upX", "upY", "upZ"
  ].forEach(function (name) {
    defGetter(AudioListenerProto, name, function () {
      return brand(listenerSlots, this,
        "AudioListener." + name)[name];
    });
  });
  defMethod(AudioListenerProto, "setPosition",
    function (x, y, z) {
      var s = brand(listenerSlots, this,
        "AudioListener.setPosition");
      paramSlots.get(s.positionX).value = num(x);
      paramSlots.get(s.positionY).value = num(y);
      paramSlots.get(s.positionZ).value = num(z);
    }, 3);
  defMethod(AudioListenerProto, "setOrientation",
    function (x, y, z, xUp, yUp, zUp) {
      var s = brand(listenerSlots, this,
        "AudioListener.setOrientation");
      paramSlots.get(s.forwardX).value = num(x);
      paramSlots.get(s.forwardY).value = num(y);
      paramSlots.get(s.forwardZ).value = num(z);
      paramSlots.get(s.upX).value = num(xUp);
      paramSlots.get(s.upY).value = num(yUp);
      paramSlots.get(s.upZ).value = num(zUp);
    }, 6);

  // ---------- AudioWorklet (honest stub) ----------
  var AudioWorkletProto = {};
  var AudioWorklet = illegalCtor("AudioWorklet",
    AudioWorkletProto);
  if (typeof G.EventTarget === "function") {
    try {
      Object.setPrototypeOf(AudioWorkletProto,
        G.EventTarget.prototype);
    } catch (e) {}
  }
  defMethod(AudioWorkletProto, "addModule", function () {
    brand(workletSlots, this, "AudioWorklet.addModule");
    return Promise.reject(domError("NotSupportedError",
      "AudioWorklet.addModule: Pluto has no audio " +
      "worklet host"));
  }, 1);
  function makeWorklet(ctxObj) {
    var obj = Object.create(AudioWorkletProto);
    workletSlots.set(obj, { ctx: ctxObj, listeners: [] });
    return obj;
  }

  // ---------- node infrastructure ----------
  var EventTargetProto = (typeof G.EventTarget ===
    "function") ? G.EventTarget.prototype : Object.prototype;
  var AudioNodeProto = {};
  try {
    Object.setPrototypeOf(AudioNodeProto, EventTargetProto);
  } catch (e) {}
  var AudioNode = illegalCtor("AudioNode", AudioNodeProto);
  var AudioScheduledSourceNodeProto = {};
  try {
    Object.setPrototypeOf(AudioScheduledSourceNodeProto,
      AudioNodeProto);
  } catch (e) {}
  var AudioScheduledSourceNode = illegalCtor(
    "AudioScheduledSourceNode",
    AudioScheduledSourceNodeProto);

  // kind -> {proto, ctor, scheduled, inputs, outputs,
  //          channelCount, channelCountMode}
  var NODE_KINDS = {};
  function defineNodeKind(kind, iface, scheduled, inputs,
      outputs, channelCount, channelCountMode) {
    var proto = {};
    try {
      Object.setPrototypeOf(proto, scheduled ?
        AudioScheduledSourceNodeProto : AudioNodeProto);
    } catch (e) {}
    NODE_KINDS[kind] = {
      kind: kind, iface: iface, proto: proto,
      scheduled: !!scheduled, inputs: inputs,
      outputs: outputs, channelCount: channelCount,
      channelCountMode: channelCountMode || "max"
    };
    return NODE_KINDS[kind];
  }
  defineNodeKind("destination", "AudioDestinationNode",
    false, 1, 0, 2, "explicit");
  defineNodeKind("oscillator", "OscillatorNode", true, 0, 1, 2);
  defineNodeKind("bufferSource", "AudioBufferSourceNode",
    true, 0, 1, 2);
  defineNodeKind("constant", "ConstantSourceNode", true,
    0, 1, 2);
  defineNodeKind("gain", "GainNode", false, 1, 1, 2);
  defineNodeKind("analyser", "AnalyserNode", false, 1, 1, 2);
  defineNodeKind("biquad", "BiquadFilterNode", false, 1, 1, 2);
  defineNodeKind("iir", "IIRFilterNode", false, 1, 1, 2);
  defineNodeKind("delay", "DelayNode", false, 1, 1, 2);
  defineNodeKind("waveshaper", "WaveShaperNode", false,
    1, 1, 2);
  defineNodeKind("compressor", "DynamicsCompressorNode",
    false, 1, 1, 2);
  defineNodeKind("convolver", "ConvolverNode", false, 1, 1, 2);
  defineNodeKind("stereoPanner", "StereoPannerNode", false,
    1, 1, 2, "clamped-max");
  defineNodeKind("panner", "PannerNode", false, 1, 1, 2,
    "clamped-max");
  defineNodeKind("splitter", "ChannelSplitterNode", false,
    1, 6, 6, "explicit");
  defineNodeKind("merger", "ChannelMergerNode", false,
    6, 1, 6, "explicit");
  defineNodeKind("scriptProcessor", "ScriptProcessorNode",
    false, 1, 1, 2, "explicit");
  defineNodeKind("mediaElementSource",
    "MediaElementAudioSourceNode", false, 0, 1, 2);
  defineNodeKind("mediaStreamSource",
    "MediaStreamAudioSourceNode", false, 0, 1, 2);

  function initNode(obj, ctxObj, kind, options) {
    var def = NODE_KINDS[kind];
    var slot = {
      id: nextNodeId++, ctx: ctxObj, kind: kind,
      iface: def.iface, inputs: [], // {from,output,input}
      numberOfInputs: def.inputs,
      numberOfOutputs: def.outputs,
      channelCount: def.channelCount,
      channelCountMode: def.channelCountMode,
      channelInterpretation: "speakers",
      listeners: [], params: {}, state: {}
    };
    nodeSlots.set(obj, slot);
    setupNodeKind(obj, slot, options || {});
    return obj;
  }
  function makeNode(ctxObj, kind, options) {
    var obj = Object.create(NODE_KINDS[kind].proto);
    return initNode(obj, ctxObj, kind, options);
  }
  function nodeParam(obj, slot, name, defaultValue, min,
      max, rate) {
    var p = makeParam(slot.ctx, defaultValue, min, max,
      rate);
    slot.params[name] = p;
    return p;
  }
  var F32MAX = 3.4028235e38;
  function setupNodeKind(obj, slot, options) {
    var st = slot.state;
    switch (slot.kind) {
      case "destination":
        st.maxChannelCount = options.maxChannelCount || 2;
        slot.channelCount = options.channelCount || 2;
        break;
      case "oscillator":
        nodeParam(obj, slot, "frequency", 440, -F32MAX,
          F32MAX);
        nodeParam(obj, slot, "detune", 0, -F32MAX, F32MAX);
        st.type = "sine";
        st.wave = null;
        st.phase = 0;
        initSourceState(st);
        if (options.type !== undefined) {
          setOscillatorType(obj, slot, options.type);
        }
        if (options.frequency !== undefined) {
          paramSlots.get(slot.params.frequency).value =
            num(options.frequency);
        }
        if (options.detune !== undefined) {
          paramSlots.get(slot.params.detune).value =
            num(options.detune);
        }
        if (options.periodicWave !== undefined) {
          setOscillatorWave(obj, slot, options.periodicWave);
        }
        break;
      case "bufferSource":
        nodeParam(obj, slot, "playbackRate", 1, -F32MAX,
          F32MAX);
        nodeParam(obj, slot, "detune", 0, -F32MAX, F32MAX);
        st.buffer = null;
        st.loop = false;
        st.loopStart = 0;
        st.loopEnd = 0;
        st.position = 0; // in buffer samples
        initSourceState(st);
        if (options.buffer !== undefined) {
          setBufferSourceBuffer(obj, slot, options.buffer);
        }
        if (options.loop !== undefined) {
          st.loop = !!options.loop;
        }
        if (options.loopStart !== undefined) {
          st.loopStart = num(options.loopStart);
        }
        if (options.loopEnd !== undefined) {
          st.loopEnd = num(options.loopEnd);
        }
        if (options.playbackRate !== undefined) {
          paramSlots.get(slot.params.playbackRate).value =
            num(options.playbackRate);
        }
        if (options.detune !== undefined) {
          paramSlots.get(slot.params.detune).value =
            num(options.detune);
        }
        break;
      case "constant":
        nodeParam(obj, slot, "offset", 1, -F32MAX, F32MAX);
        initSourceState(st);
        if (options.offset !== undefined) {
          paramSlots.get(slot.params.offset).value =
            num(options.offset);
        }
        break;
      case "gain":
        nodeParam(obj, slot, "gain", 1, -F32MAX, F32MAX);
        if (options.gain !== undefined) {
          paramSlots.get(slot.params.gain).value =
            num(options.gain);
        }
        break;
      case "analyser":
        st.fftSize = 2048;
        st.minDecibels = -100;
        st.maxDecibels = -30;
        st.smoothing = 0.8;
        st.history = []; // per channel ring arrays
        st.smoothed = null;
        if (options.fftSize !== undefined) {
          setAnalyserFftSize(obj, slot, options.fftSize);
        }
        if (options.minDecibels !== undefined) {
          st.minDecibels = num(options.minDecibels);
        }
        if (options.maxDecibels !== undefined) {
          st.maxDecibels = num(options.maxDecibels);
        }
        if (options.smoothingTimeConstant !== undefined) {
          st.smoothing = num(options.smoothingTimeConstant);
        }
        break;
      case "biquad":
        nodeParam(obj, slot, "frequency", 350, 0, F32MAX);
        nodeParam(obj, slot, "detune", 0, -F32MAX, F32MAX);
        nodeParam(obj, slot, "Q", 1, -F32MAX, F32MAX);
        nodeParam(obj, slot, "gain", 0, -F32MAX, F32MAX);
        st.type = "lowpass";
        st.x1 = []; st.x2 = []; st.y1 = []; st.y2 = [];
        if (options.type !== undefined) {
          setBiquadType(obj, slot, options.type);
        }
        ["frequency", "detune", "Q", "gain"].forEach(
          function (n) {
            if (options[n] !== undefined) {
              paramSlots.get(slot.params[n]).value =
                num(options[n]);
            }
          });
        break;
      case "iir": {
        var ff = options.feedforward;
        var fb = options.feedback;
        if (!ff || !fb || !ff.length || !fb.length ||
            ff.length > 20 || fb.length > 20) {
          throw domError("NotSupportedError",
            "IIRFilterNode: feedforward/feedback must " +
            "have 1..20 coefficients");
        }
        if (num(fb[0]) === 0) {
          throw domError("InvalidStateError",
            "IIRFilterNode: feedback[0] must not be 0");
        }
        st.feedforward = [];
        st.feedback = [];
        var i;
        for (i = 0; i < ff.length; i++) {
          st.feedforward.push(num(ff[i]));
        }
        for (i = 0; i < fb.length; i++) {
          st.feedback.push(num(fb[i]));
        }
        st.xHist = []; st.yHist = [];
        break;
      }
      case "delay":
        st.maxDelayTime = options.maxDelayTime === undefined
          ? 1 : num(options.maxDelayTime);
        if (!isFinite(st.maxDelayTime) ||
            st.maxDelayTime <= 0) {
          throw new RangeError("DelayNode: maxDelayTime " +
            "must be positive");
        }
        nodeParam(obj, slot, "delayTime", 0, 0,
          st.maxDelayTime);
        st.ring = []; // per channel Float32Array
        st.ringPos = 0;
        if (options.delayTime !== undefined) {
          paramSlots.get(slot.params.delayTime).value =
            num(options.delayTime);
        }
        break;
      case "waveshaper":
        st.curve = null;
        st.oversample = "none";
        if (options.curve !== undefined) {
          setShaperCurve(obj, slot, options.curve);
        }
        if (options.oversample !== undefined) {
          setShaperOversample(obj, slot, options.oversample);
        }
        break;
      case "compressor":
        nodeParam(obj, slot, "threshold", -24, -100, 0,
          "k-rate");
        nodeParam(obj, slot, "knee", 30, 0, 40, "k-rate");
        nodeParam(obj, slot, "ratio", 12, 1, 20, "k-rate");
        nodeParam(obj, slot, "attack", 0.003, 0, 1,
          "k-rate");
        nodeParam(obj, slot, "release", 0.25, 0, 1,
          "k-rate");
        st.reduction = 0;
        st.envelope = 0;
        ["threshold", "knee", "ratio", "attack", "release"]
          .forEach(function (n) {
            if (options[n] !== undefined) {
              paramSlots.get(slot.params[n]).value =
                num(options[n]);
            }
          });
        break;
      case "convolver":
        st.buffer = null;
        st.normalize = true;
        st.history = []; // per channel input history
        if (options.buffer !== undefined) {
          setConvolverBuffer(obj, slot, options.buffer);
        }
        if (options.normalize !== undefined) {
          st.normalize = !!options.normalize;
        }
        break;
      case "stereoPanner":
        nodeParam(obj, slot, "pan", 0, -1, 1);
        if (options.pan !== undefined) {
          paramSlots.get(slot.params.pan).value =
            num(options.pan);
        }
        break;
      case "panner":
        nodeParam(obj, slot, "positionX", 0, -F32MAX, F32MAX);
        nodeParam(obj, slot, "positionY", 0, -F32MAX, F32MAX);
        nodeParam(obj, slot, "positionZ", 0, -F32MAX, F32MAX);
        nodeParam(obj, slot, "orientationX", 1, -F32MAX,
          F32MAX);
        nodeParam(obj, slot, "orientationY", 0, -F32MAX,
          F32MAX);
        nodeParam(obj, slot, "orientationZ", 0, -F32MAX,
          F32MAX);
        st.panningModel = "equalpower";
        st.distanceModel = "inverse";
        st.refDistance = 1;
        st.maxDistance = 10000;
        st.rolloffFactor = 1;
        st.coneInnerAngle = 360;
        st.coneOuterAngle = 360;
        st.coneOuterGain = 0;
        if (options.panningModel !== undefined) {
          setPannerModel(obj, slot, options.panningModel);
        }
        if (options.distanceModel !== undefined) {
          setDistanceModel(obj, slot, options.distanceModel);
        }
        ["positionX", "positionY", "positionZ",
         "orientationX", "orientationY", "orientationZ"]
          .forEach(function (n) {
            if (options[n] !== undefined) {
              paramSlots.get(slot.params[n]).value =
                num(options[n]);
            }
          });
        ["refDistance", "maxDistance", "rolloffFactor",
         "coneInnerAngle", "coneOuterAngle", "coneOuterGain"]
          .forEach(function (n) {
            if (options[n] !== undefined) {
              st[n] = num(options[n]);
            }
          });
        break;
      case "splitter": {
        var nOut = options.numberOfOutputs === undefined
          ? 6 : Math.floor(num(options.numberOfOutputs));
        if (!isFinite(nOut) || nOut < 1 || nOut > 32) {
          throw domError("IndexSizeError",
            "ChannelSplitterNode: numberOfOutputs out " +
            "of range");
        }
        slot.numberOfOutputs = nOut;
        slot.channelCount = nOut;
        break;
      }
      case "merger": {
        var nIn = options.numberOfInputs === undefined
          ? 6 : Math.floor(num(options.numberOfInputs));
        if (!isFinite(nIn) || nIn < 1 || nIn > 32) {
          throw domError("IndexSizeError",
            "ChannelMergerNode: numberOfInputs out of range");
        }
        slot.numberOfInputs = nIn;
        slot.channelCount = nIn;
        break;
      }
      case "scriptProcessor":
        st.bufferSize = options.bufferSize || 0;
        st.inputChannels = options.inputChannels || 2;
        st.outputChannels = options.outputChannels || 2;
        slot.channelCount = st.inputChannels;
        st.accum = null;
        st.accumPos = 0;
        st.outQueue = null;
        st.outPos = 0;
        break;
      case "mediaElementSource":
        st.mediaElement = options.mediaElement || null;
        break;
      case "mediaStreamSource":
        st.mediaStream = options.mediaStream || null;
        break;
    }
    // common AudioNodeOptions
    if (options.channelCount !== undefined &&
        slot.kind !== "destination") {
      setNodeChannelCount(obj, slot, options.channelCount);
    }
    if (options.channelCountMode !== undefined) {
      setNodeChannelCountMode(obj, slot,
        options.channelCountMode);
    }
    if (options.channelInterpretation !== undefined) {
      setNodeChannelInterpretation(obj, slot,
        options.channelInterpretation);
    }
  }
  function initSourceState(st) {
    st.started = false;
    st.startTime = 0;
    st.stopTime = Infinity;
    st.ended = false;
    st.endedFired = false;
    st.offset = 0;
    st.duration = Infinity;
  }
  function setNodeChannelCount(obj, slot, v) {
    var n = num(v);
    if (!isFinite(n) || n < 1 || n > 32 ||
        Math.floor(n) !== n) {
      throw domError("NotSupportedError",
        slot.iface + ".channelCount: must be 1..32");
    }
    if (slot.kind === "destination" &&
        n > slot.state.maxChannelCount) {
      throw domError("IndexSizeError",
        "AudioDestinationNode.channelCount: exceeds " +
        "maxChannelCount");
    }
    slot.channelCount = n;
  }
  function setNodeChannelCountMode(obj, slot, v) {
    var s = String(v);
    if (s !== "max" && s !== "clamped-max" &&
        s !== "explicit") {
      throw new TypeError(slot.iface +
        ".channelCountMode: invalid value '" + s + "'");
    }
    slot.channelCountMode = s;
  }
  function setNodeChannelInterpretation(obj, slot, v) {
    var s = String(v);
    if (s !== "speakers" && s !== "discrete") {
      throw new TypeError(slot.iface +
        ".channelInterpretation: invalid value '" + s + "'");
    }
    slot.channelInterpretation = s;
  }

  // ---------- per-kind setters ----------
  var OSC_TYPES = ["sine", "square", "sawtooth",
    "triangle", "custom"];
  function setOscillatorType(obj, slot, v) {
    var s = String(v);
    if (OSC_TYPES.indexOf(s) < 0) {
      throw new TypeError("OscillatorNode.type: invalid " +
        "value '" + s + "'");
    }
    slot.state.type = s;
    if (s !== "custom") slot.state.wave = null;
  }
  function setOscillatorWave(obj, slot, wave) {
    if (!waveSlots.get(wave)) {
      throw new TypeError("OscillatorNode.setPeriodicWave: " +
        "argument is not a PeriodicWave");
    }
    slot.state.wave = wave;
    slot.state.type = "custom";
  }
  function setBufferSourceBuffer(obj, slot, buffer) {
    if (buffer !== null && buffer !== undefined &&
        !bufferSlots.get(buffer)) {
      throw new TypeError("AudioBufferSourceNode.buffer: " +
        "value is not an AudioBuffer");
    }
    slot.state.buffer = buffer || null;
  }
  function setAnalyserFftSize(obj, slot, v) {
    var n = num(v);
    if (!isFinite(n) || n < 32 || n > 32768 ||
        (n & (n - 1)) !== 0) {
      throw domError("IndexSizeError",
        "AnalyserNode.fftSize: must be a power of 2 " +
        "between 32 and 32768");
    }
    slot.state.fftSize = n;
    slot.state.smoothed = null;
  }
  var BIQUAD_TYPES = ["lowpass", "highpass", "bandpass",
    "lowshelf", "highshelf", "peaking", "notch", "allpass"];
  function setBiquadType(obj, slot, v) {
    var s = String(v);
    if (BIQUAD_TYPES.indexOf(s) < 0) {
      throw new TypeError("BiquadFilterNode.type: invalid " +
        "value '" + s + "'");
    }
    slot.state.type = s;
  }
  function setShaperCurve(obj, slot, curve) {
    if (curve === null || curve === undefined) {
      slot.state.curve = null;
      return;
    }
    if (typeof curve.length !== "number" ||
        curve.length < 2) {
      throw domError("InvalidStateError",
        "WaveShaperNode.curve: must have at least " +
        "2 values");
    }
    var copy = zerosArr(curve.length);
    for (var i = 0; i < curve.length; i++) {
      copy[i] = num(curve[i]);
    }
    slot.state.curve = copy;
  }
  function setShaperOversample(obj, slot, v) {
    var s = String(v);
    if (s !== "none" && s !== "2x" && s !== "4x") {
      throw new TypeError("WaveShaperNode.oversample: " +
        "invalid value '" + s + "'");
    }
    slot.state.oversample = s;
  }
  function setConvolverBuffer(obj, slot, buffer) {
    if (buffer !== null && buffer !== undefined &&
        !bufferSlots.get(buffer)) {
      throw new TypeError("ConvolverNode.buffer: value " +
        "is not an AudioBuffer");
    }
    slot.state.buffer = buffer || null;
    slot.state.history = [];
    slot.state.normScale = null;
  }
  function setPannerModel(obj, slot, v) {
    var s = String(v);
    if (s !== "equalpower" && s !== "HRTF") {
      throw new TypeError("PannerNode.panningModel: " +
        "invalid value '" + s + "'");
    }
    slot.state.panningModel = s;
  }
  function setDistanceModel(obj, slot, v) {
    var s = String(v);
    if (s !== "linear" && s !== "inverse" &&
        s !== "exponential") {
      throw new TypeError("PannerNode.distanceModel: " +
        "invalid value '" + s + "'");
    }
    slot.state.distanceModel = s;
  }

  // ---------- AudioNode prototype ----------
  defEventTargetMethods(AudioNodeProto, nodeSlots,
    "AudioNode");
  defGetter(AudioNodeProto, "context", function () {
    return brand(nodeSlots, this, "AudioNode.context").ctx;
  });
  defGetter(AudioNodeProto, "numberOfInputs", function () {
    return brand(nodeSlots, this,
      "AudioNode.numberOfInputs").numberOfInputs;
  });
  defGetter(AudioNodeProto, "numberOfOutputs", function () {
    return brand(nodeSlots, this,
      "AudioNode.numberOfOutputs").numberOfOutputs;
  });
  defAccessor(AudioNodeProto, "channelCount", function () {
    return brand(nodeSlots, this,
      "AudioNode.channelCount").channelCount;
  }, function (v) {
    var slot = brand(nodeSlots, this,
      "AudioNode.channelCount");
    setNodeChannelCount(this, slot, v);
  });
  defAccessor(AudioNodeProto, "channelCountMode",
    function () {
      return brand(nodeSlots, this,
        "AudioNode.channelCountMode").channelCountMode;
    }, function (v) {
      var slot = brand(nodeSlots, this,
        "AudioNode.channelCountMode");
      setNodeChannelCountMode(this, slot, v);
    });
  defAccessor(AudioNodeProto, "channelInterpretation",
    function () {
      return brand(nodeSlots, this,
        "AudioNode.channelInterpretation")
        .channelInterpretation;
    }, function (v) {
      var slot = brand(nodeSlots, this,
        "AudioNode.channelInterpretation");
      setNodeChannelInterpretation(this, slot, v);
    });
  defMethod(AudioNodeProto, "connect",
    function (destination, output, input) {
      var slot = brand(nodeSlots, this, "AudioNode.connect");
      var outIdx = output === undefined ? 0 :
        Math.floor(num(output));
      if (!isFinite(outIdx) || outIdx < 0 ||
          outIdx >= slot.numberOfOutputs) {
        throw domError("IndexSizeError",
          "AudioNode.connect: output index out of range");
      }
      var destParam = paramSlots.get(destination);
      if (destParam) {
        if (ctxSlots.get(destParam.ctx) !==
            ctxSlots.get(slot.ctx)) {
          throw domError("InvalidAccessError",
            "AudioNode.connect: cannot connect to a " +
            "parameter of a different context");
        }
        for (var i = 0; i < destParam.inputs.length; i++) {
          var c = destParam.inputs[i];
          if (c.from === this && c.output === outIdx) {
            return undefined;
          }
        }
        destParam.inputs.push({ from: this, output: outIdx });
        return undefined;
      }
      var destSlot = nodeSlots.get(destination);
      if (!destSlot) {
        throw new TypeError("AudioNode.connect: " +
          "destination is not an AudioNode or AudioParam");
      }
      if (destSlot.ctx !== slot.ctx) {
        throw domError("InvalidAccessError",
          "AudioNode.connect: cannot connect nodes from " +
          "different contexts");
      }
      var inIdx = input === undefined ? 0 :
        Math.floor(num(input));
      if (!isFinite(inIdx) || inIdx < 0 ||
          inIdx >= destSlot.numberOfInputs) {
        throw domError("IndexSizeError",
          "AudioNode.connect: input index out of range");
      }
      for (var j = 0; j < destSlot.inputs.length; j++) {
        var d = destSlot.inputs[j];
        if (d.from === this && d.output === outIdx &&
            d.input === inIdx) {
          return destination;
        }
      }
      destSlot.inputs.push({
        from: this, output: outIdx, input: inIdx
      });
      return destination;
    }, 1);
  defMethod(AudioNodeProto, "disconnect",
    function (destination, output, input) {
      var slot = brand(nodeSlots, this,
        "AudioNode.disconnect");
      var outIdx = output === undefined ? null :
        Math.floor(num(output));
      var inIdx = input === undefined ? null :
        Math.floor(num(input));
      var ctxSlot = ctxSlots.get(slot.ctx);
      // Walk every node in the context: inputs live on
      // destinations, so disconnect scans the registry.
      var nodes = ctxSlot ? ctxSlot.allNodes : [];
      var i, j;
      if (destination !== undefined &&
          paramSlots.get(destination)) {
        var ps = paramSlots.get(destination);
        ps.inputs = ps.inputs.filter(function (c) {
          return !(c.from === this &&
            (outIdx === null || c.output === outIdx));
        }.bind(this));
        return;
      }
      for (i = 0; i < nodes.length; i++) {
        var ns = nodeSlots.get(nodes[i]);
        if (!ns) continue;
        if (destination !== undefined &&
            nodes[i] !== destination) continue;
        ns.inputs = ns.inputs.filter(function (c) {
          return !(c.from === this &&
            (outIdx === null || c.output === outIdx) &&
            (inIdx === null || c.input === inIdx));
        }.bind(this));
      }
      // Params of every node too (disconnect() form).
      if (destination === undefined) {
        for (i = 0; i < nodes.length; i++) {
          var ns2 = nodeSlots.get(nodes[i]);
          if (!ns2) continue;
          var names = Object.keys(ns2.params);
          for (j = 0; j < names.length; j++) {
            var p = paramSlots.get(ns2.params[names[j]]);
            p.inputs = p.inputs.filter(function (c) {
              return c.from !== this;
            }.bind(this));
          }
        }
      }
    }, 0);

  // ---------- scheduled sources ----------
  defHandlerProp(AudioScheduledSourceNodeProto, nodeSlots,
    "AudioScheduledSourceNode", "onended");
  function sourceStart(obj, slot, when, offset, duration) {
    var st = slot.state;
    if (st.started) {
      throw domError("InvalidStateError", slot.iface +
        ".start: already started");
    }
    var ctxSlot = ctxSlots.get(slot.ctx);
    var t = when === undefined ? 0 : num(when);
    if (!isFinite(t) || t < 0) {
      throw new RangeError(slot.iface +
        ".start: when must be a finite non-negative number");
    }
    st.started = true;
    st.startTime = Math.max(t,
      ctxSlot ? ctxCurrentTime(ctxSlot) : 0);
    if (offset !== undefined) {
      var o = num(offset);
      if (!isFinite(o) || o < 0) {
        throw new RangeError(slot.iface +
          ".start: offset must be non-negative");
      }
      st.offset = o;
      if (slot.kind === "bufferSource" && st.buffer) {
        var bs = bufferSlots.get(st.buffer);
        st.position = o * bs.sampleRate;
      }
    }
    if (duration !== undefined) {
      var d = num(duration);
      if (!isFinite(d) || d < 0) {
        throw new RangeError(slot.iface +
          ".start: duration must be non-negative");
      }
      st.duration = d;
      st.stopTime = st.startTime + d;
    }
    scheduleRealtimeEnded(obj, slot);
  }
  function sourceStop(obj, slot, when) {
    var st = slot.state;
    if (!st.started) {
      throw domError("InvalidStateError", slot.iface +
        ".stop: not started");
    }
    var t = when === undefined ? 0 : num(when);
    if (!isFinite(t) || t < 0) {
      throw new RangeError(slot.iface +
        ".stop: when must be a finite non-negative number");
    }
    var ctxSlot = ctxSlots.get(slot.ctx);
    st.stopTime = Math.max(t,
      ctxSlot ? ctxCurrentTime(ctxSlot) : 0);
    scheduleRealtimeEnded(obj, slot);
  }
  function scheduleRealtimeEnded(obj, slot) {
    var ctxSlot = ctxSlots.get(slot.ctx);
    if (!ctxSlot || ctxSlot.kind !== "audio") return;
    if (slot.state.endedTimer) {
      clearTimeout(slot.state.endedTimer);
      slot.state.endedTimer = null;
    }
    var end = sourceEndTime(slot);
    if (!isFinite(end)) return;
    var delayMs = Math.max(0,
      (end - ctxCurrentTime(ctxSlot)) * 1000);
    slot.state.endedTimer = setTimeout(function () {
      slot.state.endedTimer = null;
      fireEnded(obj, slot);
    }, delayMs);
  }
  function sourceEndTime(slot) {
    var st = slot.state;
    if (!st.started) return Infinity;
    var end = st.stopTime;
    if (slot.kind === "bufferSource" && st.buffer &&
        !st.loop) {
      var bs = bufferSlots.get(st.buffer);
      var rate = paramSlots.get(
        slot.params.playbackRate).value || 1;
      var remaining = (bs.length -
        st.offset * bs.sampleRate) / bs.sampleRate /
        Math.abs(rate);
      end = Math.min(end, st.startTime + remaining);
    }
    return end;
  }
  function fireEnded(obj, slot) {
    if (slot.state.endedFired) return;
    slot.state.endedFired = true;
    slot.state.ended = true;
    fireEvent(obj, slot, makeEvent("ended"));
  }
  defMethod(AudioScheduledSourceNodeProto, "start",
    function (when) {
      var slot = brand(nodeSlots, this,
        "AudioScheduledSourceNode.start");
      sourceStart(this, slot, when);
    }, 0);
  defMethod(AudioScheduledSourceNodeProto, "stop",
    function (when) {
      var slot = brand(nodeSlots, this,
        "AudioScheduledSourceNode.stop");
      sourceStop(this, slot, when);
    }, 0);

  // ---------- per-kind prototype members ----------
  function paramGetter(kind, name) {
    defGetter(NODE_KINDS[kind].proto, name, function () {
      var slot = brand(nodeSlots, this,
        NODE_KINDS[kind].iface + "." + name);
      return slot.params[name];
    });
  }
  function stateAccessor(kind, name, get, set) {
    defAccessor(NODE_KINDS[kind].proto, name, function () {
      var slot = brand(nodeSlots, this,
        NODE_KINDS[kind].iface + "." + name);
      return get(slot);
    }, set ? function (v) {
      var slot = brand(nodeSlots, this,
        NODE_KINDS[kind].iface + "." + name);
      set(this, slot, v);
    } : undefined);
  }
  // destination
  defGetter(NODE_KINDS.destination.proto, "maxChannelCount",
    function () {
      return brand(nodeSlots, this,
        "AudioDestinationNode.maxChannelCount")
        .state.maxChannelCount;
    });
  // oscillator
  paramGetter("oscillator", "frequency");
  paramGetter("oscillator", "detune");
  stateAccessor("oscillator", "type",
    function (s) { return s.state.type; },
    function (o, s, v) { setOscillatorType(o, s, v); });
  defMethod(NODE_KINDS.oscillator.proto, "setPeriodicWave",
    function (wave) {
      var slot = brand(nodeSlots, this,
        "OscillatorNode.setPeriodicWave");
      setOscillatorWave(this, slot, wave);
    }, 1);
  // buffer source
  paramGetter("bufferSource", "playbackRate");
  paramGetter("bufferSource", "detune");
  stateAccessor("bufferSource", "buffer",
    function (s) { return s.state.buffer; },
    function (o, s, v) { setBufferSourceBuffer(o, s, v); });
  stateAccessor("bufferSource", "loop",
    function (s) { return s.state.loop; },
    function (o, s, v) { s.state.loop = !!v; });
  stateAccessor("bufferSource", "loopStart",
    function (s) { return s.state.loopStart; },
    function (o, s, v) { s.state.loopStart = num(v); });
  stateAccessor("bufferSource", "loopEnd",
    function (s) { return s.state.loopEnd; },
    function (o, s, v) { s.state.loopEnd = num(v); });
  defMethod(NODE_KINDS.bufferSource.proto, "start",
    function (when, offset, duration) {
      var slot = brand(nodeSlots, this,
        "AudioBufferSourceNode.start");
      sourceStart(this, slot, when, offset, duration);
    }, 0);
  // constant
  paramGetter("constant", "offset");
  // gain
  paramGetter("gain", "gain");
  // analyser
  stateAccessor("analyser", "fftSize",
    function (s) { return s.state.fftSize; },
    function (o, s, v) { setAnalyserFftSize(o, s, v); });
  defGetter(NODE_KINDS.analyser.proto, "frequencyBinCount",
    function () {
      return brand(nodeSlots, this,
        "AnalyserNode.frequencyBinCount").state.fftSize / 2;
    });
  stateAccessor("analyser", "minDecibels",
    function (s) { return s.state.minDecibels; },
    function (o, s, v) {
      var n = num(v);
      if (!isFinite(n) || n >= s.state.maxDecibels) {
        throw domError("IndexSizeError",
          "AnalyserNode.minDecibels: must be less than " +
          "maxDecibels");
      }
      s.state.minDecibels = n;
    });
  stateAccessor("analyser", "maxDecibels",
    function (s) { return s.state.maxDecibels; },
    function (o, s, v) {
      var n = num(v);
      if (!isFinite(n) || n <= s.state.minDecibels) {
        throw domError("IndexSizeError",
          "AnalyserNode.maxDecibels: must be greater " +
          "than minDecibels");
      }
      s.state.maxDecibels = n;
    });
  stateAccessor("analyser", "smoothingTimeConstant",
    function (s) { return s.state.smoothing; },
    function (o, s, v) {
      var n = num(v);
      if (!isFinite(n) || n < 0 || n > 1) {
        throw domError("IndexSizeError",
          "AnalyserNode.smoothingTimeConstant: must be " +
          "between 0 and 1");
      }
      s.state.smoothing = n;
    });
  function analyserTimeDomain(slot) {
    var n = slot.state.fftSize;
    var out = zerosArr(n);
    var hist = slot.state.history;
    if (!hist.length) return out;
    // down-mix history channels to mono
    var chans = hist.length;
    var len = hist[0].length;
    var start = Math.max(0, len - n);
    for (var i = start; i < len; i++) {
      var sum = 0;
      for (var c = 0; c < chans; c++) sum += hist[c][i];
      out[n - (len - i)] = sum / chans;
    }
    return out;
  }
  function analyserMagnitudes(slot) {
    var n = slot.state.fftSize;
    var td = analyserTimeDomain(slot);
    // Blackman window (spec analyser windowing)
    var re = zerosArr(n);
    var im = zerosArr(n);
    var alpha = 0.16;
    var a0 = (1 - alpha) / 2;
    var a1 = 0.5;
    var a2 = alpha / 2;
    for (var i = 0; i < n; i++) {
      var w = a0 - a1 * Math.cos(2 * Math.PI * i / n) +
        a2 * Math.cos(4 * Math.PI * i / n);
      re[i] = td[i] * w;
    }
    fft(re, im);
    var bins = n / 2;
    var mag = zerosArr(bins);
    for (var k = 0; k < bins; k++) {
      mag[k] = Math.sqrt(re[k] * re[k] + im[k] * im[k]) / n;
    }
    // smoothing across calls (spec)
    var prev = slot.state.smoothed;
    var tau = slot.state.smoothing;
    if (!prev || prev.length !== bins) {
      prev = zerosArr(bins);
    }
    for (var j = 0; j < bins; j++) {
      prev[j] = tau * prev[j] + (1 - tau) * mag[j];
    }
    slot.state.smoothed = prev;
    return prev;
  }
  function fft(re, im) {
    var n = re.length;
    var j = 0;
    var i, bit;
    for (i = 1; i < n; i++) {
      bit = n >> 1;
      for (; j & bit; bit >>= 1) j ^= bit;
      j ^= bit;
      if (i < j) {
        var tr = re[i]; re[i] = re[j]; re[j] = tr;
        var ti = im[i]; im[i] = im[j]; im[j] = ti;
      }
    }
    for (var len = 2; len <= n; len <<= 1) {
      var ang = -2 * Math.PI / len;
      var wr = Math.cos(ang);
      var wi = Math.sin(ang);
      for (i = 0; i < n; i += len) {
        var cwr = 1;
        var cwi = 0;
        for (j = 0; j < len / 2; j++) {
          var ur = re[i + j];
          var ui = im[i + j];
          var vr = re[i + j + len / 2] * cwr -
            im[i + j + len / 2] * cwi;
          var vi = re[i + j + len / 2] * cwi +
            im[i + j + len / 2] * cwr;
          re[i + j] = ur + vr;
          im[i + j] = ui + vi;
          re[i + j + len / 2] = ur - vr;
          im[i + j + len / 2] = ui - vi;
          var nwr = cwr * wr - cwi * wi;
          cwi = cwr * wi + cwi * wr;
          cwr = nwr;
        }
      }
    }
  }
  function checkAnalyserArray(arr, what) {
    if (!arr || typeof arr.length !== "number") {
      throw new TypeError(what +
        ": argument must be a typed array");
    }
  }
  defMethod(NODE_KINDS.analyser.proto,
    "getFloatTimeDomainData", function (array) {
      var slot = brand(nodeSlots, this,
        "AnalyserNode.getFloatTimeDomainData");
      checkAnalyserArray(array,
        "AnalyserNode.getFloatTimeDomainData");
      var td = analyserTimeDomain(slot);
      var n = Math.min(array.length, td.length);
      for (var i = 0; i < n; i++) array[i] = td[i];
    }, 1);
  defMethod(NODE_KINDS.analyser.proto,
    "getByteTimeDomainData", function (array) {
      var slot = brand(nodeSlots, this,
        "AnalyserNode.getByteTimeDomainData");
      checkAnalyserArray(array,
        "AnalyserNode.getByteTimeDomainData");
      var td = analyserTimeDomain(slot);
      var n = Math.min(array.length, td.length);
      for (var i = 0; i < n; i++) {
        array[i] = clamp(Math.round((td[i] + 1) * 128),
          0, 255);
      }
    }, 1);
  defMethod(NODE_KINDS.analyser.proto,
    "getFloatFrequencyData", function (array) {
      var slot = brand(nodeSlots, this,
        "AnalyserNode.getFloatFrequencyData");
      checkAnalyserArray(array,
        "AnalyserNode.getFloatFrequencyData");
      var mag = analyserMagnitudes(slot);
      var n = Math.min(array.length, mag.length);
      for (var i = 0; i < n; i++) {
        array[i] = mag[i] > 0 ?
          20 * Math.log(mag[i]) / Math.LN10 : -Infinity;
      }
    }, 1);
  defMethod(NODE_KINDS.analyser.proto,
    "getByteFrequencyData", function (array) {
      var slot = brand(nodeSlots, this,
        "AnalyserNode.getByteFrequencyData");
      checkAnalyserArray(array,
        "AnalyserNode.getByteFrequencyData");
      var mag = analyserMagnitudes(slot);
      var minDb = slot.state.minDecibels;
      var maxDb = slot.state.maxDecibels;
      var n = Math.min(array.length, mag.length);
      for (var i = 0; i < n; i++) {
        var db = mag[i] > 0 ?
          20 * Math.log(mag[i]) / Math.LN10 : minDb;
        array[i] = clamp(Math.round(
          (db - minDb) / (maxDb - minDb) * 255), 0, 255);
      }
    }, 1);
  // biquad
  paramGetter("biquad", "frequency");
  paramGetter("biquad", "detune");
  paramGetter("biquad", "Q");
  paramGetter("biquad", "gain");
  stateAccessor("biquad", "type",
    function (s) { return s.state.type; },
    function (o, s, v) { setBiquadType(o, s, v); });
  function biquadCoeffs(type, freq, q, gainDb, sampleRate) {
    var w0 = 2 * Math.PI * clamp(freq, 0, sampleRate / 2) /
      sampleRate;
    var cosW = Math.cos(w0);
    var sinW = Math.sin(w0);
    var alpha = sinW / (2 * Math.max(q, 0.0001));
    var A = Math.pow(10, gainDb / 40);
    var b0, b1, b2, a0, a1, a2;
    var sqrtA = Math.sqrt(A);
    switch (type) {
      case "lowpass":
        b0 = (1 - cosW) / 2; b1 = 1 - cosW;
        b2 = (1 - cosW) / 2;
        a0 = 1 + alpha; a1 = -2 * cosW; a2 = 1 - alpha;
        break;
      case "highpass":
        b0 = (1 + cosW) / 2; b1 = -(1 + cosW);
        b2 = (1 + cosW) / 2;
        a0 = 1 + alpha; a1 = -2 * cosW; a2 = 1 - alpha;
        break;
      case "bandpass":
        b0 = alpha; b1 = 0; b2 = -alpha;
        a0 = 1 + alpha; a1 = -2 * cosW; a2 = 1 - alpha;
        break;
      case "notch":
        b0 = 1; b1 = -2 * cosW; b2 = 1;
        a0 = 1 + alpha; a1 = -2 * cosW; a2 = 1 - alpha;
        break;
      case "allpass":
        b0 = 1 - alpha; b1 = -2 * cosW; b2 = 1 + alpha;
        a0 = 1 + alpha; a1 = -2 * cosW; a2 = 1 - alpha;
        break;
      case "peaking":
        b0 = 1 + alpha * A; b1 = -2 * cosW;
        b2 = 1 - alpha * A;
        a0 = 1 + alpha / A; a1 = -2 * cosW;
        a2 = 1 - alpha / A;
        break;
      case "lowshelf": {
        var t = 2 * sqrtA * alpha;
        b0 = A * ((A + 1) - (A - 1) * cosW + t);
        b1 = 2 * A * ((A - 1) - (A + 1) * cosW);
        b2 = A * ((A + 1) - (A - 1) * cosW - t);
        a0 = (A + 1) + (A - 1) * cosW + t;
        a1 = -2 * ((A - 1) + (A + 1) * cosW);
        a2 = (A + 1) + (A - 1) * cosW - t;
        break;
      }
      case "highshelf": {
        var t2 = 2 * sqrtA * alpha;
        b0 = A * ((A + 1) + (A - 1) * cosW + t2);
        b1 = -2 * A * ((A - 1) + (A + 1) * cosW);
        b2 = A * ((A + 1) + (A - 1) * cosW - t2);
        a0 = (A + 1) - (A - 1) * cosW + t2;
        a1 = 2 * ((A - 1) - (A + 1) * cosW);
        a2 = (A + 1) - (A - 1) * cosW - t2;
        break;
      }
      default:
        b0 = 1; b1 = 0; b2 = 0; a0 = 1; a1 = 0; a2 = 0;
    }
    return {
      b0: b0 / a0, b1: b1 / a0, b2: b2 / a0,
      a1: a1 / a0, a2: a2 / a0
    };
  }
  function freqResponse(coeffs, freqHz, sampleRate) {
    var w = 2 * Math.PI * freqHz / sampleRate;
    var cosW = Math.cos(w), sinW = Math.sin(w);
    var cos2 = Math.cos(2 * w), sin2 = Math.sin(2 * w);
    var nr = coeffs.b0 + coeffs.b1 * cosW +
      coeffs.b2 * cos2;
    var ni = -(coeffs.b1 * sinW + coeffs.b2 * sin2);
    var dr = 1 + coeffs.a1 * cosW + coeffs.a2 * cos2;
    var di = -(coeffs.a1 * sinW + coeffs.a2 * sin2);
    var denom = dr * dr + di * di;
    var hr = (nr * dr + ni * di) / denom;
    var hi = (ni * dr - nr * di) / denom;
    return {
      mag: Math.sqrt(hr * hr + hi * hi),
      phase: Math.atan2(hi, hr)
    };
  }
  defMethod(NODE_KINDS.biquad.proto, "getFrequencyResponse",
    function (frequencyHz, magResponse, phaseResponse) {
      var slot = brand(nodeSlots, this,
        "BiquadFilterNode.getFrequencyResponse");
      var ctxSlot = ctxSlots.get(slot.ctx);
      var coeffs = biquadCoeffs(slot.state.type,
        paramSlots.get(slot.params.frequency).value *
          Math.pow(2, paramSlots.get(slot.params.detune)
            .value / 1200),
        paramSlots.get(slot.params.Q).value,
        paramSlots.get(slot.params.gain).value,
        ctxSlot.sampleRate);
      var n = Math.min(frequencyHz.length,
        magResponse.length, phaseResponse.length);
      for (var i = 0; i < n; i++) {
        var r = freqResponse(coeffs, frequencyHz[i],
          ctxSlot.sampleRate);
        magResponse[i] = r.mag;
        phaseResponse[i] = r.phase;
      }
    }, 3);
  defMethod(NODE_KINDS.iir.proto, "getFrequencyResponse",
    function (frequencyHz, magResponse, phaseResponse) {
      var slot = brand(nodeSlots, this,
        "IIRFilterNode.getFrequencyResponse");
      var ctxSlot = ctxSlots.get(slot.ctx);
      var ff = slot.state.feedforward;
      var fb = slot.state.feedback;
      var n = Math.min(frequencyHz.length,
        magResponse.length, phaseResponse.length);
      for (var i = 0; i < n; i++) {
        var w = 2 * Math.PI * frequencyHz[i] /
          ctxSlot.sampleRate;
        var nr = 0, ni = 0, dr = 0, di = 0, k;
        for (k = 0; k < ff.length; k++) {
          nr += ff[k] * Math.cos(k * w);
          ni -= ff[k] * Math.sin(k * w);
        }
        for (k = 0; k < fb.length; k++) {
          dr += fb[k] * Math.cos(k * w);
          di -= fb[k] * Math.sin(k * w);
        }
        var denom = dr * dr + di * di;
        var hr = (nr * dr + ni * di) / denom;
        var hi = (ni * dr - nr * di) / denom;
        magResponse[i] = Math.sqrt(hr * hr + hi * hi);
        phaseResponse[i] = Math.atan2(hi, hr);
      }
    }, 3);
  // delay
  paramGetter("delay", "delayTime");
  // waveshaper
  stateAccessor("waveshaper", "curve",
    function (s) { return s.state.curve; },
    function (o, s, v) { setShaperCurve(o, s, v); });
  stateAccessor("waveshaper", "oversample",
    function (s) { return s.state.oversample; },
    function (o, s, v) { setShaperOversample(o, s, v); });
  // compressor
  paramGetter("compressor", "threshold");
  paramGetter("compressor", "knee");
  paramGetter("compressor", "ratio");
  paramGetter("compressor", "attack");
  paramGetter("compressor", "release");
  defGetter(NODE_KINDS.compressor.proto, "reduction",
    function () {
      return brand(nodeSlots, this,
        "DynamicsCompressorNode.reduction").state.reduction;
    });
  // convolver
  stateAccessor("convolver", "buffer",
    function (s) { return s.state.buffer; },
    function (o, s, v) { setConvolverBuffer(o, s, v); });
  stateAccessor("convolver", "normalize",
    function (s) { return s.state.normalize; },
    function (o, s, v) {
      s.state.normalize = !!v;
      s.state.normScale = null;
    });
  // stereo panner
  paramGetter("stereoPanner", "pan");
  // panner
  ["positionX", "positionY", "positionZ", "orientationX",
   "orientationY", "orientationZ"].forEach(function (n) {
    paramGetter("panner", n);
  });
  stateAccessor("panner", "panningModel",
    function (s) { return s.state.panningModel; },
    function (o, s, v) { setPannerModel(o, s, v); });
  stateAccessor("panner", "distanceModel",
    function (s) { return s.state.distanceModel; },
    function (o, s, v) { setDistanceModel(o, s, v); });
  ["refDistance", "maxDistance", "rolloffFactor",
   "coneInnerAngle", "coneOuterAngle", "coneOuterGain"]
    .forEach(function (n) {
      stateAccessor("panner", n,
        function (s) { return s.state[n]; },
        function (o, s, v) { s.state[n] = num(v); });
    });
  defMethod(NODE_KINDS.panner.proto, "setPosition",
    function (x, y, z) {
      var slot = brand(nodeSlots, this,
        "PannerNode.setPosition");
      paramSlots.get(slot.params.positionX).value = num(x);
      paramSlots.get(slot.params.positionY).value = num(y);
      paramSlots.get(slot.params.positionZ).value = num(z);
    }, 3);
  defMethod(NODE_KINDS.panner.proto, "setOrientation",
    function (x, y, z) {
      var slot = brand(nodeSlots, this,
        "PannerNode.setOrientation");
      paramSlots.get(slot.params.orientationX).value = num(x);
      paramSlots.get(slot.params.orientationY).value = num(y);
      paramSlots.get(slot.params.orientationZ).value = num(z);
    }, 3);
  // script processor
  defGetter(NODE_KINDS.scriptProcessor.proto, "bufferSize",
    function () {
      return brand(nodeSlots, this,
        "ScriptProcessorNode.bufferSize").state.bufferSize;
    });
  defHandlerProp(NODE_KINDS.scriptProcessor.proto,
    nodeSlots, "ScriptProcessorNode", "onaudioprocess");
  // media sources
  defGetter(NODE_KINDS.mediaElementSource.proto,
    "mediaElement", function () {
      return brand(nodeSlots, this,
        "MediaElementAudioSourceNode.mediaElement")
        .state.mediaElement;
    });
  defGetter(NODE_KINDS.mediaStreamSource.proto,
    "mediaStream", function () {
      return brand(nodeSlots, this,
        "MediaStreamAudioSourceNode.mediaStream")
        .state.mediaStream;
    });

  // ---------- node constructors ----------
  var NODE_CTORS = {};
  function defineNodeCtor(kind, constructable) {
    var def = NODE_KINDS[kind];
    var ctor;
    if (constructable) {
      ctor = function (context, options) {
        if (!(this instanceof ctor)) {
          throw new TypeError("Failed to construct '" +
            def.iface + "': Please use the 'new' operator");
        }
        if (!ctxSlots.get(context)) {
          throw new TypeError("Failed to construct '" +
            def.iface + "': context is not a " +
            "BaseAudioContext");
        }
        initNode(this, context, kind, options || {});
        registerNode(context, this);
      };
      finishCtor(ctor, def.iface, 1, def.proto);
    } else {
      ctor = illegalCtor(def.iface, def.proto);
    }
    NODE_CTORS[kind] = ctor;
    return ctor;
  }
  function registerNode(ctxObj, nodeObj) {
    var ctxSlot = ctxSlots.get(ctxObj);
    if (ctxSlot) ctxSlot.allNodes.push(nodeObj);
  }
  defineNodeCtor("destination", false);
  defineNodeCtor("oscillator", true);
  defineNodeCtor("bufferSource", true);
  defineNodeCtor("constant", true);
  defineNodeCtor("gain", true);
  defineNodeCtor("analyser", true);
  defineNodeCtor("biquad", true);
  defineNodeCtor("iir", true);
  defineNodeCtor("delay", true);
  defineNodeCtor("waveshaper", true);
  defineNodeCtor("compressor", true);
  defineNodeCtor("convolver", true);
  defineNodeCtor("stereoPanner", true);
  defineNodeCtor("panner", true);
  defineNodeCtor("splitter", true);
  defineNodeCtor("merger", true);
  defineNodeCtor("scriptProcessor", false);
  defineNodeCtor("mediaElementSource", true);
  defineNodeCtor("mediaStreamSource", true);

  // ---------- rendering ----------
  function zeros(frames) {
    // Plain arrays for all internal DSP: tok-js typed
    // arrays are Proxy + byte-decode per access (~500x
    // slower than plain arrays in the sandbox probe), so
    // Float32Array only appears at API boundaries.
    var a = [];
    for (var i = 0; i < frames; i++) a.push(0);
    return a;
  }
  function mixChannels(channels, targetCount, frames) {
    // channels: array of Float32Array -> targetCount chans
    var out = [];
    var i, c;
    for (c = 0; c < targetCount; c++) out.push(zeros(frames));
    if (!channels.length) return out;
    if (channels.length === 1) {
      for (c = 0; c < targetCount; c++) {
        for (i = 0; i < frames; i++) out[c][i] = channels[0][i];
      }
      return out;
    }
    if (targetCount === 1) {
      var scale = 1 / channels.length;
      for (c = 0; c < channels.length; c++) {
        for (i = 0; i < frames; i++) {
          out[0][i] += channels[c][i] * scale;
        }
      }
      return out;
    }
    for (c = 0; c < targetCount; c++) {
      var src = channels[Math.min(c, channels.length - 1)];
      for (i = 0; i < frames; i++) out[c][i] = src[i];
    }
    return out;
  }
  function sumInputs(slot, inputIndex, frames, startSample,
      memo) {
    // Returns summed channels (max channel count among
    // connected inputs), or null when nothing connected.
    var summed = null;
    for (var k = 0; k < slot.inputs.length; k++) {
      var conn = slot.inputs[k];
      if (conn.input !== inputIndex) continue;
      var pulled = pullNode(conn.from, frames, startSample,
        memo);
      var chans = pulled[conn.output] || pulled[0];
      if (!chans || !chans.length) continue;
      if (!summed) {
        summed = chans.map(function (ch) {
          var copy = zeros(frames);
          for (var i = 0; i < frames; i++) copy[i] = ch[i];
          return copy;
        });
      } else {
        var target = Math.max(summed.length, chans.length);
        var mixed = mixChannels(chans, target, frames);
        var base = mixChannels(summed, target, frames);
        summed = base.map(function (ch, ci) {
          for (var i = 0; i < frames; i++) {
            ch[i] += mixed[ci][i];
          }
          return ch;
        });
      }
    }
    return summed;
  }
  function pullNode(nodeObj, frames, startSample, memo) {
    var slot = nodeSlots.get(nodeObj);
    if (!slot) return [[zeros(frames)]];
    var cached = memo[slot.id];
    if (cached) {
      if (cached === "busy") {
        // Cycle without a delay break: silence (spec).
        return [[zeros(frames)]];
      }
      return cached;
    }
    memo[slot.id] = "busy";
    var out = processNode(nodeObj, slot, frames,
      startSample, memo);
    memo[slot.id] = out;
    return out;
  }
  function sourceActive(slot, sampleTime) {
    var st = slot.state;
    return st.started && sampleTime >= st.startTime &&
      sampleTime < st.stopTime;
  }
  function processNode(obj, slot, frames, startSample, memo) {
    var ctxSlot = ctxSlots.get(slot.ctx);
    var sr = ctxSlot.sampleRate;
    var st = slot.state;
    var i, c;
    switch (slot.kind) {
      case "destination": {
        var input = sumInputs(slot, 0, frames, startSample,
          memo);
        var chans = input ?
          mixChannels(input, slot.channelCount, frames) :
          mixChannels([], slot.channelCount, frames);
        return [chans];
      }
      case "oscillator": {
        var out = zeros(frames);
        var freq = paramQuantumValues(slot.params.frequency,
          startSample, frames, sr, memo);
        var detune = paramQuantumValues(slot.params.detune,
          startSample, frames, sr, memo);
        for (i = 0; i < frames; i++) {
          var t = (startSample + i) / sr;
          if (!sourceActive(slot, t)) continue;
          var f = freq[i] *
            Math.pow(2, detune[i] / 1200);
          var phase = st.phase;
          var v;
          if (st.type === "custom" && st.wave) {
            var table = waveSlots.get(st.wave).table;
            var pos = phase * (table.length - 1);
            var idx = Math.floor(pos);
            var frac = pos - idx;
            v = table[idx] * (1 - frac) +
              table[idx + 1] * frac;
          } else if (st.type === "square") {
            v = phase < 0.5 ? 1 : -1;
          } else if (st.type === "sawtooth") {
            v = 2 * phase - 1;
          } else if (st.type === "triangle") {
            v = phase < 0.5 ? 4 * phase - 1 :
              3 - 4 * phase;
          } else {
            v = Math.sin(2 * Math.PI * phase);
          }
          out[i] = v;
          st.phase += f / sr;
          st.phase -= Math.floor(st.phase);
        }
        return [[out]];
      }
      case "constant": {
        var cout = zeros(frames);
        var off = paramQuantumValues(slot.params.offset,
          startSample, frames, sr, memo);
        for (i = 0; i < frames; i++) {
          var ct = (startSample + i) / sr;
          if (sourceActive(slot, ct)) cout[i] = off[i];
        }
        return [[cout]];
      }
      case "bufferSource": {
        if (!st.buffer) return [[zeros(frames)]];
        var bs = bufferSlots.get(st.buffer);
        var nCh = bs.channels.length;
        var bout = [];
        for (c = 0; c < nCh; c++) bout.push(zeros(frames));
        var rate = paramQuantumValues(
          slot.params.playbackRate, startSample, frames, sr,
          memo);
        var det = paramQuantumValues(slot.params.detune,
          startSample, frames, sr, memo);
        var loopStartS = st.loopStart * bs.sampleRate;
        var loopEndS = st.loopEnd > 0 ?
          st.loopEnd * bs.sampleRate : bs.length;
        for (i = 0; i < frames; i++) {
          var bt = (startSample + i) / sr;
          if (!sourceActive(slot, bt)) continue;
          var pos = st.position;
          if (st.loop) {
            if (pos >= loopEndS) {
              pos = loopStartS +
                (pos - loopStartS) %
                Math.max(1, loopEndS - loopStartS);
              st.position = pos;
            }
          } else if (pos >= bs.length) {
            continue;
          }
          var idx2 = Math.floor(pos);
          var frac2 = pos - idx2;
          for (c = 0; c < nCh; c++) {
            var a = bs.channels[c][idx2] || 0;
            var b = idx2 + 1 < bs.length ?
              bs.channels[c][idx2 + 1] : a;
            bout[c][i] = a + (b - a) * frac2;
          }
          st.position += rate[i] *
            Math.pow(2, det[i] / 1200) *
            bs.sampleRate / sr;
        }
        return [bout];
      }
      case "mediaElementSource":
      case "mediaStreamSource":
        // Host media samples are not exposed to JS:
        // silence (stated partial).
        return [[zeros(frames), zeros(frames)]];
      case "gain": {
        var gin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!gin) return [[zeros(frames)]];
        var g = paramQuantumValues(slot.params.gain,
          startSample, frames, sr, memo);
        return [gin.map(function (ch) {
          var o = zeros(frames);
          for (var j = 0; j < frames; j++) o[j] = ch[j] * g[j];
          return o;
        })];
      }
      case "analyser": {
        var ain = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!ain) ain = [zeros(frames)];
        // append to history, cap at fftSize
        if (st.history.length !== ain.length) {
          st.history = ain.map(function () { return []; });
        }
        for (c = 0; c < ain.length; c++) {
          var hist = st.history[c];
          for (i = 0; i < frames; i++) hist.push(ain[c][i]);
          var excess = hist.length - st.fftSize;
          if (excess > 0) hist.splice(0, excess);
        }
        return [ain];
      }
      case "biquad": {
        var bin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!bin) return [[zeros(frames)]];
        var freqV = paramValueQuantumStart(
          slot.params.frequency, startSample, sr) *
          Math.pow(2, paramValueQuantumStart(
            slot.params.detune, startSample, sr) / 1200);
        var coeffs = biquadCoeffs(st.type, freqV,
          paramValueQuantumStart(slot.params.Q, startSample,
            sr),
          paramValueQuantumStart(slot.params.gain,
            startSample, sr), sr);
        return [bin.map(function (ch, ci) {
          if (st.x1[ci] === undefined) {
            st.x1[ci] = 0; st.x2[ci] = 0;
            st.y1[ci] = 0; st.y2[ci] = 0;
          }
          var o = zeros(frames);
          for (var j = 0; j < frames; j++) {
            var x = ch[j];
            var y = coeffs.b0 * x + coeffs.b1 * st.x1[ci] +
              coeffs.b2 * st.x2[ci] -
              coeffs.a1 * st.y1[ci] -
              coeffs.a2 * st.y2[ci];
            st.x2[ci] = st.x1[ci]; st.x1[ci] = x;
            st.y2[ci] = st.y1[ci]; st.y1[ci] = y;
            o[j] = y;
          }
          return o;
        })];
      }
      case "iir": {
        var iin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!iin) return [[zeros(frames)]];
        var ff = st.feedforward;
        var fb = st.feedback;
        return [iin.map(function (ch, ci) {
          if (!st.xHist[ci]) {
            st.xHist[ci] = [];
            st.yHist[ci] = [];
          }
          var xh = st.xHist[ci];
          var yh = st.yHist[ci];
          var o = zeros(frames);
          for (var j = 0; j < frames; j++) {
            var y = 0;
            var k;
            for (k = 0; k < ff.length; k++) {
              var xv = k === 0 ? ch[j] :
                (xh[xh.length - k] || 0);
              y += ff[k] * xv;
            }
            for (k = 1; k < fb.length; k++) {
              y -= fb[k] * (yh[yh.length - k] || 0);
            }
            y /= fb[0];
            xh.push(ch[j]);
            yh.push(y);
            if (xh.length > 64) xh.splice(0, xh.length - 64);
            if (yh.length > 64) yh.splice(0, yh.length - 64);
            o[j] = y;
          }
          return o;
        })];
      }
      case "delay": {
        var din = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!din) din = [zeros(frames)];
        var ringLen = Math.ceil(st.maxDelayTime * sr) +
          frames + 1;
        if (st.ring.length !== din.length) {
          st.ring = din.map(function () {
            return zerosArr(ringLen);
          });
          st.ringPos = 0;
        }
        var delayVals = paramQuantumValues(
          slot.params.delayTime, startSample, frames, sr,
          memo);
        var dout = din.map(function () {
          return zeros(frames);
        });
        for (i = 0; i < frames; i++) {
          var writePos = (st.ringPos + i) % ringLen;
          for (c = 0; c < din.length; c++) {
            st.ring[c][writePos] = din[c][i];
          }
          var delayS = clamp(delayVals[i], 0,
            st.maxDelayTime) * sr;
          var readPos = writePos - delayS;
          var rIdx = Math.floor(readPos);
          var rFrac = readPos - rIdx;
          for (c = 0; c < din.length; c++) {
            var ring = st.ring[c];
            var a2 = ring[((rIdx % ringLen) + ringLen) %
              ringLen];
            var b2 = ring[(((rIdx + 1) % ringLen) +
              ringLen) % ringLen];
            dout[c][i] = a2 + (b2 - a2) * rFrac;
          }
        }
        st.ringPos = (st.ringPos + frames) % ringLen;
        return [dout];
      }
      case "waveshaper": {
        var win = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!win) return [[zeros(frames)]];
        if (!st.curve) return [win];
        var curve = st.curve;
        var shape = function (x) {
          var pos = (clamp(x, -1, 1) + 1) / 2 *
            (curve.length - 1);
          var idx = Math.floor(pos);
          var frac = pos - idx;
          var a = curve[idx];
          var b = curve[Math.min(idx + 1, curve.length - 1)];
          return a + (b - a) * frac;
        };
        var factor = st.oversample === "4x" ? 4 :
          (st.oversample === "2x" ? 2 : 1);
        return [win.map(function (ch) {
          var o = zeros(frames);
          var prev = ch.length ? ch[0] : 0;
          for (var j = 0; j < frames; j++) {
            if (factor === 1) {
              o[j] = shape(ch[j]);
            } else {
              // linear-interpolate up, shape, average down
              var sum = 0;
              for (var s2 = 0; s2 < factor; s2++) {
                var x = prev + (ch[j] - prev) *
                  (s2 + 1) / factor;
                sum += shape(x);
              }
              o[j] = sum / factor;
            }
            prev = ch[j];
          }
          return o;
        })];
      }
      case "compressor": {
        var cin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!cin) return [[zeros(frames)]];
        var threshold = paramValueQuantumStart(
          slot.params.threshold, startSample, sr);
        var knee = paramValueQuantumStart(slot.params.knee,
          startSample, sr);
        var ratio = Math.max(1, paramValueQuantumStart(
          slot.params.ratio, startSample, sr));
        var attack = Math.max(0.0001,
          paramValueQuantumStart(slot.params.attack,
            startSample, sr));
        var release = Math.max(0.0001,
          paramValueQuantumStart(slot.params.release,
            startSample, sr));
        var attackCoeff = Math.exp(-1 / (attack * sr));
        var releaseCoeff = Math.exp(-1 / (release * sr));
        var cout2 = cin.map(function () {
          return zeros(frames);
        });
        for (i = 0; i < frames; i++) {
          var peak = 0;
          for (c = 0; c < cin.length; c++) {
            peak = Math.max(peak, Math.abs(cin[c][i]));
          }
          var coeff = peak > st.envelope ? attackCoeff :
            releaseCoeff;
          st.envelope = coeff * st.envelope +
            (1 - coeff) * peak;
          var envDb = st.envelope > 0 ?
            20 * Math.log(st.envelope) / Math.LN10 : -100;
          var over = envDb - threshold;
          var gainDb = 0;
          if (over > knee / 2) {
            gainDb = -(over - over / ratio);
          } else if (over > -knee / 2 && knee > 0) {
            var x2 = over + knee / 2;
            gainDb = -(1 - 1 / ratio) * x2 * x2 /
              (2 * knee);
          }
          st.reduction = gainDb;
          var g2 = Math.pow(10, gainDb / 20);
          for (c = 0; c < cin.length; c++) {
            cout2[c][i] = cin[c][i] * g2;
          }
        }
        return [cout2];
      }
      case "convolver": {
        var vin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!vin) return [[zeros(frames)]];
        if (!st.buffer) {
          return [vin.map(function () {
            return zeros(frames);
          })];
        }
        var impulse = bufferSlots.get(st.buffer);
        if (st.normScale === null ||
            st.normScale === undefined) {
          st.normScale = 1;
          if (st.normalize) {
            var power = 0;
            for (c = 0; c < impulse.channels.length; c++) {
              var ich = impulse.channels[c];
              for (i = 0; i < ich.length; i++) {
                power += ich[i] * ich[i];
              }
            }
            if (power > 0) {
              st.normScale = 1 / Math.sqrt(power /
                impulse.channels.length);
              // spec normalisation targets unit power;
              // keep scale bounded for tiny impulses
              if (st.normScale > 1) st.normScale = 1;
            }
          }
        }
        if (st.history.length !== vin.length) {
          st.history = vin.map(function () { return []; });
        }
        var vout = vin.map(function () {
          return zeros(frames);
        });
        for (c = 0; c < vin.length; c++) {
          var hist2 = st.history[c];
          for (i = 0; i < frames; i++) hist2.push(vin[c][i]);
          var impCh = impulse.channels[
            Math.min(c, impulse.channels.length - 1)];
          var base = hist2.length - frames;
          for (i = 0; i < frames; i++) {
            var sum = 0;
            var maxK = Math.min(impCh.length, base + i + 1);
            for (var k2 = 0; k2 < maxK; k2++) {
              sum += hist2[base + i - k2] * impCh[k2];
            }
            vout[c][i] = sum * st.normScale;
          }
          var keep = impCh.length + frames;
          if (hist2.length > keep) {
            hist2.splice(0, hist2.length - keep);
          }
        }
        return [vout];
      }
      case "stereoPanner": {
        var pin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!pin) pin = [zeros(frames)];
        var stereo = mixChannels(pin, 2, frames);
        var pan = paramQuantumValues(slot.params.pan,
          startSample, frames, sr, memo);
        var left = zeros(frames);
        var right = zeros(frames);
        for (i = 0; i < frames; i++) {
          var p = clamp(pan[i], -1, 1);
          var angle = (p + 1) * Math.PI / 4;
          left[i] = stereo[0][i] * Math.cos(angle);
          right[i] = stereo[1][i] * Math.sin(angle);
          // equal-power: hard pan unity, centre 1/sqrt(2)
        }
        return [[left, right]];
      }
      case "panner": {
        var qin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!qin) qin = [zeros(frames)];
        var mono = mixChannels(qin, 1, frames)[0];
        var listener = listenerSlots.get(ctxSlot.listener);
        var lx = paramSlots.get(listener.positionX).value;
        var ly = paramSlots.get(listener.positionY).value;
        var lz = paramSlots.get(listener.positionZ).value;
        var px = paramValueQuantumStart(
          slot.params.positionX, startSample, sr);
        var py = paramValueQuantumStart(
          slot.params.positionY, startSample, sr);
        var pz = paramValueQuantumStart(
          slot.params.positionZ, startSample, sr);
        var dx = px - lx, dy = py - ly, dz = pz - lz;
        var dist = Math.sqrt(dx * dx + dy * dy + dz * dz);
        var distGain;
        if (st.distanceModel === "linear") {
          distGain = 1 - st.rolloffFactor *
            (clamp(dist, st.refDistance, st.maxDistance) -
              st.refDistance) /
            Math.max(1, st.maxDistance - st.refDistance);
          distGain = clamp(distGain, 0, 1);
        } else if (st.distanceModel === "exponential") {
          distGain = Math.pow(
            Math.max(dist, st.refDistance) / st.refDistance,
            -st.rolloffFactor);
        } else {
          distGain = st.refDistance /
            (st.refDistance + st.rolloffFactor *
              (Math.max(dist, st.refDistance) -
                st.refDistance));
        }
        // azimuth vs listener forward (default -z)
        var fx = paramSlots.get(listener.forwardX).value;
        var fz = paramSlots.get(listener.forwardZ).value;
        var azimuth = 0;
        if (dist > 0) {
          var fLen = Math.sqrt(fx * fx + fz * fz) || 1;
          var rightX = -fz / fLen;
          var rightZ = fx / fLen;
          var sinAz = (dx * rightX + dz * rightZ) / dist;
          azimuth = clamp(sinAz, -1, 1);
        }
        var angle2 = (azimuth + 1) * Math.PI / 4;
        var gl = Math.cos(angle2) * distGain;
        var gr = Math.sin(angle2) * distGain;
        var pl = zeros(frames);
        var pr = zeros(frames);
        for (i = 0; i < frames; i++) {
          pl[i] = mono[i] * gl;
          pr[i] = mono[i] * gr;
        }
        return [[pl, pr]];
      }
      case "splitter": {
        var sin = sumInputs(slot, 0, frames, startSample,
          memo);
        var outputs = [];
        for (c = 0; c < slot.numberOfOutputs; c++) {
          var chOut = zeros(frames);
          if (sin && sin[c]) {
            for (i = 0; i < frames; i++) chOut[i] = sin[c][i];
          }
          outputs.push([chOut]);
        }
        return outputs;
      }
      case "merger": {
        var mout = [];
        for (c = 0; c < slot.numberOfInputs; c++) {
          var min2 = sumInputs(slot, c, frames, startSample,
            memo);
          var mch = zeros(frames);
          if (min2 && min2.length) {
            var mixedM = mixChannels(min2, 1, frames)[0];
            for (i = 0; i < frames; i++) mch[i] = mixedM[i];
          }
          mout.push(mch);
        }
        return [mout];
      }
      case "scriptProcessor": {
        var spin = sumInputs(slot, 0, frames, startSample,
          memo);
        if (!spin) spin = [zeros(frames)];
        var inChans = mixChannels(spin, st.inputChannels,
          frames);
        if (!st.accum) {
          st.accum = [];
          for (c = 0; c < st.inputChannels; c++) {
            st.accum.push(zeros(st.bufferSize));
          }
          st.accumPos = 0;
          st.outQueue = [];
          for (c = 0; c < st.outputChannels; c++) {
            st.outQueue.push(zeros(st.bufferSize));
          }
          st.outPos = st.bufferSize; // force first fill
        }
        var spout = [];
        for (c = 0; c < st.outputChannels; c++) {
          spout.push(zeros(frames));
        }
        for (i = 0; i < frames; i++) {
          if (st.outPos >= st.bufferSize) {
            // emit queued output block is exhausted;
            // silence until next process callback fills
          } else {
            for (c = 0; c < st.outputChannels; c++) {
              spout[c][i] = st.outQueue[c][st.outPos];
            }
            st.outPos++;
          }
          for (c = 0; c < st.inputChannels; c++) {
            st.accum[c][st.accumPos] = inChans[c][i];
          }
          st.accumPos++;
          if (st.accumPos >= st.bufferSize) {
            fireScriptProcess(obj, slot, startSample + i);
            st.accumPos = 0;
            st.outPos = 0;
          }
        }
        return [spout];
      }
      default:
        return [[zeros(frames)]];
    }
  }
  var AudioProcessingEventProto = {};
  try {
    Object.setPrototypeOf(AudioProcessingEventProto,
      G.Event.prototype);
  } catch (e) {}
  var processingSlots = new WeakMap();
  var AudioProcessingEvent = function
      AudioProcessingEvent(type, init) {
    if (!(this instanceof AudioProcessingEvent)) {
      throw new TypeError("Failed to construct " +
        "'AudioProcessingEvent': Please use the 'new' " +
        "operator");
    }
    init = init || {};
    processingSlots.set(this, {
      playbackTime: num(init.playbackTime) || 0,
      inputBuffer: init.inputBuffer || null,
      outputBuffer: init.outputBuffer || null
    });
    try {
      Object.defineProperty(this, "type", {
        value: String(type), enumerable: true
      });
    } catch (e) {}
  };
  finishCtor(AudioProcessingEvent, "AudioProcessingEvent",
    1, AudioProcessingEventProto);
  defGetter(AudioProcessingEventProto, "playbackTime",
    function () {
      return brand(processingSlots, this,
        "AudioProcessingEvent.playbackTime").playbackTime;
    });
  defGetter(AudioProcessingEventProto, "inputBuffer",
    function () {
      return brand(processingSlots, this,
        "AudioProcessingEvent.inputBuffer").inputBuffer;
    });
  defGetter(AudioProcessingEventProto, "outputBuffer",
    function () {
      return brand(processingSlots, this,
        "AudioProcessingEvent.outputBuffer").outputBuffer;
    });
  function fireScriptProcess(obj, slot, samplePos) {
    var ctxSlot = ctxSlots.get(slot.ctx);
    var st = slot.state;
    var inputBuffer = makeBuffer(st.inputChannels,
      st.bufferSize, ctxSlot.sampleRate);
    var ib = bufferSlots.get(inputBuffer);
    var c, i;
    for (c = 0; c < st.inputChannels; c++) {
      for (i = 0; i < st.bufferSize; i++) {
        ib.channels[c][i] = st.accum[c][i];
      }
    }
    var outputBuffer = makeBuffer(st.outputChannels,
      st.bufferSize, ctxSlot.sampleRate);
    var ev = makeTypedEvent(AudioProcessingEventProto,
      "audioprocess");
    processingSlots.set(ev, {
      playbackTime: samplePos / ctxSlot.sampleRate,
      inputBuffer: inputBuffer,
      outputBuffer: outputBuffer
    });
    try {
      Object.defineProperty(ev, "type", {
        value: "audioprocess", enumerable: true
      });
    } catch (e) {}
    fireEvent(obj, slot, ev);
    var ob = bufferSlots.get(outputBuffer);
    for (c = 0; c < st.outputChannels; c++) {
      for (i = 0; i < st.bufferSize; i++) {
        st.outQueue[c][i] = ob.channels[c][i];
      }
    }
  }

  // ---------- contexts ----------
  var BaseAudioContextProto = {};
  try {
    Object.setPrototypeOf(BaseAudioContextProto,
      EventTargetProto);
  } catch (e) {}
  var BaseAudioContext = illegalCtor("BaseAudioContext",
    BaseAudioContextProto);
  var AudioContextProto = {};
  try {
    Object.setPrototypeOf(AudioContextProto,
      BaseAudioContextProto);
  } catch (e) {}
  var OfflineAudioContextProto = {};
  try {
    Object.setPrototypeOf(OfflineAudioContextProto,
      BaseAudioContextProto);
  } catch (e) {}

  function ctxCurrentTime(ctxSlot) {
    if (ctxSlot.kind === "offline") {
      return ctxSlot.renderSample / ctxSlot.sampleRate;
    }
    if ((ctxSlot.state === "running" ||
         ctxSlot.state === "interrupted") &&
        ctxSlot.perfStart !== null) {
      return ctxSlot.timeBase +
        (perfNow() - ctxSlot.perfStart) / 1000;
    }
    return ctxSlot.timeBase;
  }
  function perfNow() {
    if (G.performance &&
        typeof G.performance.now === "function") {
      return G.performance.now();
    }
    return Date.now();
  }
  function initContext(obj, kind, sampleRate, channels,
      length) {
    var slot = {
      kind: kind, sampleRate: sampleRate,
      state: "suspended", listeners: [],
      allNodes: [], timeBase: 0, perfStart: null,
      renderSample: 0, length: length || 0,
      channels: channels || 2, rendering: false,
      renderStarted: false, renderedBuffer: null,
      suspendPoints: [], mediaElementSources: [],
      onstatechange: null, oncomplete: null
    };
    ctxSlots.set(obj, slot);
    slot.destination = makeNode(obj, "destination", {
      channelCount: slot.channels,
      maxChannelCount: kind === "offline" ?
        slot.channels : 2
    });
    registerNode(obj, slot.destination);
    slot.listener = makeListener(obj);
    slot.worklet = makeWorklet(obj);
    return slot;
  }
  function setCtxState(obj, slot, state) {
    if (slot.state === state) return;
    slot.state = state;
    fireEvent(obj, slot, makeEvent("statechange"));
  }
  defEventTargetMethods(BaseAudioContextProto, ctxSlots,
    "BaseAudioContext");
  defHandlerProp(BaseAudioContextProto, ctxSlots,
    "BaseAudioContext", "onstatechange");
  defGetter(BaseAudioContextProto, "destination",
    function () {
      return brand(ctxSlots, this,
        "BaseAudioContext.destination").destination;
    });
  defGetter(BaseAudioContextProto, "sampleRate",
    function () {
      return brand(ctxSlots, this,
        "BaseAudioContext.sampleRate").sampleRate;
    });
  defGetter(BaseAudioContextProto, "currentTime",
    function () {
      return ctxCurrentTime(brand(ctxSlots, this,
        "BaseAudioContext.currentTime"));
    });
  defGetter(BaseAudioContextProto, "listener", function () {
    return brand(ctxSlots, this,
      "BaseAudioContext.listener").listener;
  });
  defGetter(BaseAudioContextProto, "state", function () {
    return brand(ctxSlots, this,
      "BaseAudioContext.state").state;
  });
  defGetter(BaseAudioContextProto, "audioWorklet",
    function () {
      return brand(ctxSlots, this,
        "BaseAudioContext.audioWorklet").worklet;
    });

  function createNodeMethod(kind) {
    return function (options) {
      var slot = brand(ctxSlots, this,
        "BaseAudioContext.create" +
        NODE_KINDS[kind].iface.replace(/Node$/, ""));
      var node = makeNode(this, kind, options || {});
      registerNode(this, node);
      return node;
    };
  }
  defMethod(BaseAudioContextProto, "createOscillator",
    createNodeMethod("oscillator"), 0);
  defMethod(BaseAudioContextProto, "createBufferSource",
    createNodeMethod("bufferSource"), 0);
  defMethod(BaseAudioContextProto, "createConstantSource",
    createNodeMethod("constant"), 0);
  defMethod(BaseAudioContextProto, "createGain",
    createNodeMethod("gain"), 0);
  defMethod(BaseAudioContextProto, "createAnalyser",
    createNodeMethod("analyser"), 0);
  defMethod(BaseAudioContextProto, "createBiquadFilter",
    createNodeMethod("biquad"), 0);
  defMethod(BaseAudioContextProto, "createDelay",
    function (maxDelayTime) {
      brand(ctxSlots, this, "BaseAudioContext.createDelay");
      var node = makeNode(this, "delay", {
        maxDelayTime: maxDelayTime === undefined ? 1 :
          num(maxDelayTime)
      });
      registerNode(this, node);
      return node;
    }, 0);
  defMethod(BaseAudioContextProto, "createWaveShaper",
    createNodeMethod("waveshaper"), 0);
  defMethod(BaseAudioContextProto, "createDynamicsCompressor",
    createNodeMethod("compressor"), 0);
  defMethod(BaseAudioContextProto, "createConvolver",
    createNodeMethod("convolver"), 0);
  defMethod(BaseAudioContextProto, "createStereoPanner",
    createNodeMethod("stereoPanner"), 0);
  defMethod(BaseAudioContextProto, "createPanner",
    createNodeMethod("panner"), 0);
  defMethod(BaseAudioContextProto, "createChannelSplitter",
    function (numberOfOutputs) {
      brand(ctxSlots, this,
        "BaseAudioContext.createChannelSplitter");
      var node = makeNode(this, "splitter", {
        numberOfOutputs: numberOfOutputs === undefined ?
          6 : numberOfOutputs
      });
      registerNode(this, node);
      return node;
    }, 0);
  defMethod(BaseAudioContextProto, "createChannelMerger",
    function (numberOfInputs) {
      brand(ctxSlots, this,
        "BaseAudioContext.createChannelMerger");
      var node = makeNode(this, "merger", {
        numberOfInputs: numberOfInputs === undefined ?
          6 : numberOfInputs
      });
      registerNode(this, node);
      return node;
    }, 0);
  defMethod(BaseAudioContextProto, "createIIRFilter",
    function (feedforward, feedback) {
      brand(ctxSlots, this,
        "BaseAudioContext.createIIRFilter");
      var node = makeNode(this, "iir", {
        feedforward: feedforward, feedback: feedback
      });
      registerNode(this, node);
      return node;
    }, 2);
  defMethod(BaseAudioContextProto, "createScriptProcessor",
    function (bufferSize, inputChannels, outputChannels) {
      brand(ctxSlots, this,
        "BaseAudioContext.createScriptProcessor");
      var size = bufferSize === undefined ? 0 :
        Math.floor(num(bufferSize));
      if (size !== 0 && (size < 256 || size > 16384 ||
          (size & (size - 1)) !== 0)) {
        throw domError("IndexSizeError",
          "BaseAudioContext.createScriptProcessor: " +
          "bufferSize must be 0 or a power of 2 between " +
          "256 and 16384");
      }
      if (size === 0) size = 1024;
      var node = makeNode(this, "scriptProcessor", {
        bufferSize: size,
        inputChannels: inputChannels === undefined ? 2 :
          Math.floor(num(inputChannels)),
        outputChannels: outputChannels === undefined ? 2 :
          Math.floor(num(outputChannels))
      });
      registerNode(this, node);
      return node;
    }, 0);
  defMethod(BaseAudioContextProto, "createBuffer",
    function (numberOfChannels, length, sampleRate) {
      brand(ctxSlots, this, "BaseAudioContext.createBuffer");
      var args = checkBufferArgs(numberOfChannels, length,
        sampleRate, "BaseAudioContext.createBuffer");
      return makeBuffer(args[0], args[1], args[2]);
    }, 3);
  defMethod(BaseAudioContextProto, "createPeriodicWave",
    function (real, imag, constraints) {
      brand(ctxSlots, this,
        "BaseAudioContext.createPeriodicWave");
      var obj = Object.create(PeriodicWaveProto);
      initWave(obj, real, imag,
        !!(constraints && constraints.disableNormalization));
      return obj;
    }, 2);
  defMethod(BaseAudioContextProto, "createMediaElementSource",
    function (mediaElement) {
      var slot = brand(ctxSlots, this,
        "BaseAudioContext.createMediaElementSource");
      var tag = mediaElement && mediaElement.tagName;
      if (tag !== "AUDIO" && tag !== "VIDEO") {
        throw new TypeError("BaseAudioContext." +
          "createMediaElementSource: argument is not a " +
          "media element");
      }
      if (slot.mediaElementSources.indexOf(mediaElement) >=
          0) {
        throw domError("InvalidStateError",
          "BaseAudioContext.createMediaElementSource: " +
          "element already has a source node");
      }
      slot.mediaElementSources.push(mediaElement);
      var node = makeNode(this, "mediaElementSource", {
        mediaElement: mediaElement
      });
      registerNode(this, node);
      return node;
    }, 1);
  defMethod(BaseAudioContextProto, "createMediaStreamSource",
    function (mediaStream) {
      brand(ctxSlots, this,
        "BaseAudioContext.createMediaStreamSource");
      if (!mediaStream ||
          typeof mediaStream.getAudioTracks !== "function") {
        throw new TypeError("BaseAudioContext." +
          "createMediaStreamSource: argument is not a " +
          "MediaStream");
      }
      var node = makeNode(this, "mediaStreamSource", {
        mediaStream: mediaStream
      });
      registerNode(this, node);
      return node;
    }, 1);
  defMethod(BaseAudioContextProto,
    "createMediaStreamDestination", function () {
      brand(ctxSlots, this,
        "BaseAudioContext.createMediaStreamDestination");
      throw domError("NotSupportedError",
        "BaseAudioContext.createMediaStreamDestination: " +
        "Pluto has no MediaStream implementation yet");
    }, 0);

  // ---------- decodeAudioData (WAV) ----------
  function decodeWav(bytes, targetRate) {
    function u16(o) { return bytes[o] | (bytes[o + 1] << 8); }
    function u32(o) {
      return (bytes[o] | (bytes[o + 1] << 8) |
        (bytes[o + 2] << 16) | (bytes[o + 3] << 24)) >>> 0;
    }
    function tag(o) {
      return String.fromCharCode(bytes[o], bytes[o + 1],
        bytes[o + 2], bytes[o + 3]);
    }
    if (bytes.length < 44 || tag(0) !== "RIFF" ||
        tag(8) !== "WAVE") {
      throw domError("EncodingError",
        "decodeAudioData: unsupported or invalid audio " +
        "data (Pluto decodes WAV; other codecs are not " +
        "available)");
    }
    var fmt = null;
    var dataStart = -1;
    var dataLen = 0;
    var pos = 12;
    while (pos + 8 <= bytes.length) {
      var id = tag(pos);
      var size = u32(pos + 4);
      var body = pos + 8;
      if (id === "fmt ") {
        fmt = {
          format: u16(body), channels: u16(body + 2),
          sampleRate: u32(body + 4),
          bitsPerSample: u16(body + 14)
        };
        if (fmt.format === 0xfffe && size >= 40) {
          fmt.format = u16(body + 24); // extensible subformat
        }
      } else if (id === "data") {
        dataStart = body;
        dataLen = Math.min(size, bytes.length - body);
      }
      pos = body + size + (size % 2);
    }
    if (!fmt || dataStart < 0 || fmt.channels < 1 ||
        fmt.channels > 32 || fmt.sampleRate <= 0) {
      throw domError("EncodingError",
        "decodeAudioData: invalid WAV structure");
    }
    var bytesPerSample = Math.ceil(fmt.bitsPerSample / 8);
    if ((fmt.format !== 1 && fmt.format !== 3) ||
        bytesPerSample < 1 || bytesPerSample > 8) {
      throw domError("EncodingError",
        "decodeAudioData: unsupported WAV encoding " +
        fmt.format + "/" + fmt.bitsPerSample + "bit");
    }
    var frameSize = bytesPerSample * fmt.channels;
    var frames = Math.floor(dataLen / frameSize);
    var channels = [];
    var c, i;
    for (c = 0; c < fmt.channels; c++) {
      channels.push(zerosArr(frames));
    }
    var view = new DataView(bytes.buffer, bytes.byteOffset,
      bytes.byteLength);
    for (i = 0; i < frames; i++) {
      for (c = 0; c < fmt.channels; c++) {
        var o = dataStart + i * frameSize +
          c * bytesPerSample;
        var v;
        if (fmt.format === 3) {
          v = fmt.bitsPerSample === 64 ?
            view.getFloat64(o, true) :
            view.getFloat32(o, true);
        } else if (fmt.bitsPerSample === 8) {
          v = (bytes[o] - 128) / 128;
        } else if (fmt.bitsPerSample === 16) {
          v = view.getInt16(o, true) / 32768;
        } else if (fmt.bitsPerSample === 24) {
          var n = bytes[o] | (bytes[o + 1] << 8) |
            (bytes[o + 2] << 16);
          if (n & 0x800000) n -= 0x1000000;
          v = n / 8388608;
        } else if (fmt.bitsPerSample === 32) {
          v = view.getInt32(o, true) / 2147483648;
        } else {
          throw domError("EncodingError",
            "decodeAudioData: unsupported WAV bit depth " +
            fmt.bitsPerSample);
        }
        channels[c][i] = v;
      }
    }
    // Resample to the context rate (linear).
    var outFrames = Math.round(frames * targetRate /
      fmt.sampleRate);
    var buffer = makeBuffer(fmt.channels,
      Math.max(1, outFrames), targetRate);
    var bs = bufferSlots.get(buffer);
    for (c = 0; c < fmt.channels; c++) {
      for (i = 0; i < outFrames; i++) {
        var srcPos = i * fmt.sampleRate / targetRate;
        var idx = Math.floor(srcPos);
        var frac = srcPos - idx;
        var a = channels[c][Math.min(idx, frames - 1)] || 0;
        var b = channels[c][Math.min(idx + 1,
          frames - 1)] || 0;
        bs.channels[c][i] = a + (b - a) * frac;
      }
    }
    return buffer;
  }
  defMethod(BaseAudioContextProto, "decodeAudioData",
    function (audioData, successCallback, errorCallback) {
      var slot = brand(ctxSlots, this,
        "BaseAudioContext.decodeAudioData");
      var self = this;
      var promise = Promise.resolve().then(function () {
        var bytes;
        if (audioData instanceof ArrayBuffer) {
          bytes = new Uint8Array(audioData);
        } else if (audioData &&
            ArrayBuffer.isView(audioData)) {
          bytes = new Uint8Array(audioData.buffer,
            audioData.byteOffset, audioData.byteLength);
        } else {
          throw new TypeError("BaseAudioContext." +
            "decodeAudioData: argument is not an " +
            "ArrayBuffer");
        }
        return decodeWav(bytes, slot.sampleRate);
      });
      if (typeof successCallback === "function" ||
          typeof errorCallback === "function") {
        promise.then(function (buffer) {
          if (typeof successCallback === "function") {
            successCallback.call(self, buffer);
          }
        }, function (err) {
          if (typeof errorCallback === "function") {
            errorCallback.call(self, err);
          }
        });
      }
      return promise;
    }, 1);

  // ---------- realtime host sink (Stage 5b) ----------
  function audioHostCall(kind, request) {
    var reg = G[Symbol.for("pluto.registry")];
    if (!reg || !reg.hostCompletion ||
        typeof reg.hostCompletion.call !== "function") {
      return null;
    }
    try {
      return JSON.parse(reg.hostCompletion.call(kind,
        JSON.stringify(request || {})));
    } catch (e) {
      return null;
    }
  }
  var nextAudioContextId = 1;
  function realtimePump(obj, slot) {
    slot.pumpTimer = null;
    if (slot.state !== "running" &&
        slot.state !== "interrupted") {
      return;
    }
    // Render ahead of the clock by ~120ms in 128-frame
    // quanta (the offline renderer's pullNode), pushing
    // interleaved samples to the host sink. Analyser
    // history fills from the same pull, so a realtime
    // analyser reads the real graph.
    var target = Math.floor(
      (ctxCurrentTime(slot) + 0.12) * slot.sampleRate);
    var guard = 0;
    while (slot.renderSample < target && guard < 512) {
      guard++;
      var frames = Math.min(128,
        target - slot.renderSample);
      var memo = {};
      var pulled = pullNode(slot.destination, frames,
        slot.renderSample, memo);
      var chans = pulled[0];
      var interleaved = [];
      for (var i = 0; i < frames; i++) {
        for (var c = 0; c < slot.channels; c++) {
          var ch = chans[Math.min(c, chans.length - 1)];
          interleaved.push(ch ? ch[i] : 0);
        }
      }
      if (slot.hostId) {
        var answer = audioHostCall("audioWrite", {
          id: slot.hostId, samples: interleaved
        });
        if (answer && answer.ok) {
          slot.hostFramesWritten =
            answer.framesWritten || 0;
          slot.hostAvailable = !!answer.available;
        }
      }
      slot.renderSample += frames;
      fireEndedSources(slot);
    }
    slot.pumpTimer = setTimeout(function () {
      realtimePump(obj, slot);
    }, 25);
  }
  function stopRealtimePump(slot) {
    if (slot.pumpTimer) {
      clearTimeout(slot.pumpTimer);
      slot.pumpTimer = null;
    }
  }

  // ---------- AudioContext ----------
  var AudioContext = function AudioContext(options) {
    if (!(this instanceof AudioContext)) {
      throw new TypeError("Failed to construct " +
        "'AudioContext': Please use the 'new' operator");
    }
    options = options || {};
    var sampleRate = options.sampleRate === undefined ?
      44100 : num(options.sampleRate);
    if (!isFinite(sampleRate) || sampleRate < 8000 ||
        sampleRate > 96000) {
      throw domError("NotSupportedError",
        "AudioContext: sampleRate must be between 8000 " +
        "and 96000");
    }
    var slot = initContext(this, "audio", sampleRate, 2, 0);
    slot.latencyHint = options.latencyHint === undefined ?
      "interactive" : options.latencyHint;
    slot.sinkId = "";
    slot.hostId = "audiocontext-" + (nextAudioContextId++);
    slot.hostOpened = false;
    slot.hostAvailable = false;
    slot.hostFramesWritten = 0;
    slot.pumpTimer = null;
  };
  finishCtor(AudioContext, "AudioContext", 0,
    AudioContextProto);
  defGetter(AudioContextProto, "baseLatency", function () {
    var slot = brand(ctxSlots, this,
      "AudioContext.baseLatency");
    return 128 / slot.sampleRate;
  });
  defGetter(AudioContextProto, "outputLatency",
    function () {
      var slot = brand(ctxSlots, this,
        "AudioContext.outputLatency");
      return slot.hostAvailable ? 128 / slot.sampleRate : 0;
    });
  defGetter(AudioContextProto, "sinkId", function () {
    return brand(ctxSlots, this,
      "AudioContext.sinkId").sinkId || "";
  });
  defMethod(AudioContextProto, "getOutputTimestamp",
    function () {
      var slot = brand(ctxSlots, this,
        "AudioContext.getOutputTimestamp");
      return {
        contextTime: ctxCurrentTime(slot),
        outputTimestamp: perfNow()
      };
    }, 0);
  defMethod(AudioContextProto, "setSinkId",
    function (sinkId) {
      brand(ctxSlots, this, "AudioContext.setSinkId");
      if (sinkId === "" || sinkId === undefined ||
          (sinkId && sinkId.type === "none")) {
        return Promise.resolve();
      }
      return Promise.reject(domError("NotSupportedError",
        "AudioContext.setSinkId: Pluto has no audio " +
        "output device to select"));
    }, 1);
  defMethod(AudioContextProto, "resume", function () {
    var slot = brand(ctxSlots, this, "AudioContext.resume");
    var self = this;
    if (slot.state === "closed") {
      return Promise.reject(domError("InvalidStateError",
        "AudioContext.resume: context is closed"));
    }
    return Promise.resolve().then(function () {
      if (slot.state === "running") return;
      if (!slot.hostOpened) {
        var answer = audioHostCall("audioOpen", {
          id: slot.hostId, sampleRate: slot.sampleRate,
          channels: slot.channels
        });
        slot.hostOpened = !!(answer && answer.ok);
        slot.hostAvailable = !!(answer &&
          answer.available);
        if (!slot.hostAvailable &&
            typeof console !== "undefined" &&
            console.warn) {
          console.warn("AudioContext: no audio output " +
            "device; rendering to the null sink, state " +
            "is interrupted");
        }
      }
      if (slot.hostOpened) {
        audioHostCall("audioState", {
          id: slot.hostId, action: "play"
        });
      }
      slot.renderSample = Math.round(
        slot.timeBase * slot.sampleRate);
      slot.perfStart = perfNow();
      // Honest state: a real device is "running"; the
      // null sink is "interrupted" (graph + analyser +
      // clock still run, no samples reach hardware).
      setCtxState(self, slot,
        slot.hostAvailable ? "running" : "interrupted");
      stopRealtimePump(slot);
      realtimePump(self, slot);
    });
  }, 0);
  defMethod(AudioContextProto, "suspend", function () {
    var slot = brand(ctxSlots, this, "AudioContext.suspend");
    var self = this;
    if (slot.state === "closed") {
      return Promise.reject(domError("InvalidStateError",
        "AudioContext.suspend: context is closed"));
    }
    return Promise.resolve().then(function () {
      if (slot.state === "running" ||
          slot.state === "interrupted") {
        slot.timeBase = ctxCurrentTime(slot);
        slot.perfStart = null;
        stopRealtimePump(slot);
        if (slot.hostOpened) {
          audioHostCall("audioState", {
            id: slot.hostId, action: "pause"
          });
        }
        setCtxState(self, slot, "suspended");
      }
    });
  }, 0);
  defMethod(AudioContextProto, "close", function () {
    var slot = brand(ctxSlots, this, "AudioContext.close");
    var self = this;
    if (slot.state === "closed") {
      return Promise.reject(domError("InvalidStateError",
        "AudioContext.close: context is already closed"));
    }
    return Promise.resolve().then(function () {
      slot.timeBase = ctxCurrentTime(slot);
      slot.perfStart = null;
      stopRealtimePump(slot);
      if (slot.hostOpened) {
        audioHostCall("audioState", {
          id: slot.hostId, action: "close"
        });
        slot.hostOpened = false;
      }
      setCtxState(self, slot, "closed");
    });
  }, 0);

  // ---------- OfflineAudioContext ----------
  var OfflineAudioContext = function
      OfflineAudioContext(channelsOrOptions, length,
        sampleRate) {
    if (!(this instanceof OfflineAudioContext)) {
      throw new TypeError("Failed to construct " +
        "'OfflineAudioContext': Please use the 'new' " +
        "operator");
    }
    var channels, len, rate;
    if (channelsOrOptions &&
        typeof channelsOrOptions === "object") {
      channels = channelsOrOptions.numberOfChannels ===
        undefined ? 1 : num(channelsOrOptions
          .numberOfChannels);
      len = num(channelsOrOptions.length);
      rate = num(channelsOrOptions.sampleRate);
    } else {
      channels = num(channelsOrOptions);
      len = num(length);
      rate = num(sampleRate);
    }
    if (!isFinite(channels) || channels < 1 ||
        channels > 32 || Math.floor(channels) !== channels) {
      throw domError("NotSupportedError",
        "OfflineAudioContext: numberOfChannels must be " +
        "between 1 and 32");
    }
    if (!isFinite(len) || len <= 0) {
      throw domError("NotSupportedError",
        "OfflineAudioContext: length must be positive");
    }
    if (!isFinite(rate) || rate < 8000 || rate > 96000) {
      throw domError("NotSupportedError",
        "OfflineAudioContext: sampleRate must be between " +
        "8000 and 96000");
    }
    initContext(this, "offline", rate, channels,
      Math.floor(len));
  };
  finishCtor(OfflineAudioContext, "OfflineAudioContext", 1,
    OfflineAudioContextProto);
  defGetter(OfflineAudioContextProto, "length", function () {
    return brand(ctxSlots, this,
      "OfflineAudioContext.length").length;
  });
  defHandlerProp(OfflineAudioContextProto, ctxSlots,
    "OfflineAudioContext", "oncomplete");
  defMethod(OfflineAudioContextProto, "suspend",
    function (suspendTime) {
      var slot = brand(ctxSlots, this,
        "OfflineAudioContext.suspend");
      var t = num(suspendTime);
      if (!isFinite(t) || t < 0) {
        throw new RangeError("OfflineAudioContext." +
          "suspend: suspendTime must be non-negative");
      }
      if (slot.state === "closed") {
        return Promise.reject(domError("InvalidStateError",
          "OfflineAudioContext.suspend: rendering is " +
          "complete"));
      }
      if (t < ctxCurrentTime(slot)) {
        return Promise.reject(domError("InvalidStateError",
          "OfflineAudioContext.suspend: suspendTime is " +
          "in the past"));
      }
      var point = { time: t, resolve: null, fired: false };
      var promise = new Promise(function (resolve) {
        point.resolve = resolve;
      });
      slot.suspendPoints.push(point);
      slot.suspendPoints.sort(function (a, b) {
        return a.time - b.time;
      });
      return promise;
    }, 1);
  defMethod(OfflineAudioContextProto, "resume",
    function () {
      var slot = brand(ctxSlots, this,
        "OfflineAudioContext.resume");
      if (!slot.renderStarted || slot.state === "closed") {
        return Promise.reject(domError("InvalidStateError",
          "OfflineAudioContext.resume: rendering has " +
          "not started or is complete"));
      }
      var self = this;
      return Promise.resolve().then(function () {
        if (slot.suspendedAtPoint) {
          slot.suspendedAtPoint = false;
          setCtxState(self, slot, "running");
          renderChunk(self, slot);
        }
      });
    }, 0);
  defMethod(OfflineAudioContextProto, "startRendering",
    function () {
      var slot = brand(ctxSlots, this,
        "OfflineAudioContext.startRendering");
      if (slot.renderStarted) {
        return Promise.reject(domError("InvalidStateError",
          "OfflineAudioContext.startRendering: already " +
          "started"));
      }
      slot.renderStarted = true;
      syncAllBuffersIn();
      slot.renderedBuffer = makeBuffer(slot.channels,
        slot.length, slot.sampleRate);
      var self = this;
      slot.renderPromise = new Promise(function (resolve) {
        slot.renderResolve = resolve;
      });
      setTimeout(function () {
        setCtxState(self, slot, "running");
        renderChunk(self, slot);
      }, 0);
      return slot.renderPromise;
    }, 0);
  var QUANTUM = 128;
  function renderChunk(ctxObj, slot) {
    if (slot.state === "closed") return;
    var budget = 16384; // frames per task
    var rendered = bufferSlots.get(slot.renderedBuffer);
    while (budget > 0 && slot.renderSample < slot.length) {
      // suspend point reached?
      var now = slot.renderSample / slot.sampleRate;
      var point = null;
      for (var i = 0; i < slot.suspendPoints.length; i++) {
        if (!slot.suspendPoints[i].fired &&
            slot.suspendPoints[i].time <= now) {
          point = slot.suspendPoints[i];
          break;
        }
      }
      if (point) {
        point.fired = true;
        slot.suspendedAtPoint = true;
        setCtxState(ctxObj, slot, "suspended");
        point.resolve();
        return;
      }
      var frames = Math.min(QUANTUM,
        slot.length - slot.renderSample);
      var memo = {};
      var pulled = pullNode(slot.destination, frames,
        slot.renderSample, memo);
      var chans = pulled[0];
      for (var c = 0; c < slot.channels; c++) {
        var src = chans[Math.min(c, chans.length - 1)];
        for (var j = 0; j < frames; j++) {
          rendered.channels[c][slot.renderSample + j] =
            src[j];
        }
      }
      slot.renderSample += frames;
      budget -= frames;
      fireEndedSources(slot);
    }
    if (slot.renderSample >= slot.length) {
      // resolve any suspend points at/past the end
      slot.suspendPoints.forEach(function (p) {
        if (!p.fired) { p.fired = true; p.resolve(); }
      });
      setCtxState(ctxObj, slot, "closed");
      var ev = makeTypedEvent(
        OfflineAudioCompletionEventProto, "complete");
      completionSlots.set(ev, {
        renderedBuffer: slot.renderedBuffer
      });
      try {
        Object.defineProperty(ev, "type", {
          value: "complete", enumerable: true
        });
      } catch (e) {}
      fireEvent(ctxObj, slot, ev);
      syncBufferOut(rendered);
      if (slot.renderResolve) {
        slot.renderResolve(slot.renderedBuffer);
      }
      return;
    }
    setTimeout(function () { renderChunk(ctxObj, slot); },
      0);
  }
  function fireEndedSources(slot) {
    var now = slot.renderSample / slot.sampleRate;
    for (var i = 0; i < slot.allNodes.length; i++) {
      var node = slot.allNodes[i];
      var ns = nodeSlots.get(node);
      if (!ns || !NODE_KINDS[ns.kind].scheduled) continue;
      if (ns.state.endedFired || !ns.state.started) continue;
      if (sourceEndTime(ns) <= now) fireEnded(node, ns);
    }
  }
  var OfflineAudioCompletionEventProto = {};
  try {
    Object.setPrototypeOf(OfflineAudioCompletionEventProto,
      G.Event.prototype);
  } catch (e) {}
  var completionSlots = new WeakMap();
  var OfflineAudioCompletionEvent = function
      OfflineAudioCompletionEvent(type, init) {
    if (!(this instanceof OfflineAudioCompletionEvent)) {
      throw new TypeError("Failed to construct " +
        "'OfflineAudioCompletionEvent': Please use the " +
        "'new' operator");
    }
    init = init || {};
    if (!bufferSlots.get(init.renderedBuffer)) {
      throw new TypeError("Failed to construct " +
        "'OfflineAudioCompletionEvent': renderedBuffer " +
        "is required");
    }
    completionSlots.set(this, {
      renderedBuffer: init.renderedBuffer
    });
    try {
      Object.defineProperty(this, "type", {
        value: String(type), enumerable: true
      });
    } catch (e) {}
  };
  finishCtor(OfflineAudioCompletionEvent,
    "OfflineAudioCompletionEvent", 1,
    OfflineAudioCompletionEventProto);
  defGetter(OfflineAudioCompletionEventProto,
    "renderedBuffer", function () {
      return brand(completionSlots, this,
        "OfflineAudioCompletionEvent.renderedBuffer")
        .renderedBuffer;
    });

  // ---------- AudioWorkletNode (honest stub) ----------
  var AudioWorkletNodeProto = {};
  try {
    Object.setPrototypeOf(AudioWorkletNodeProto,
      AudioNodeProto);
  } catch (e) {}
  var AudioWorkletNode = function AudioWorkletNode() {
    throw domError("NotSupportedError",
      "AudioWorkletNode: Pluto has no audio worklet host");
  };
  finishCtor(AudioWorkletNode, "AudioWorkletNode", 2,
    AudioWorkletNodeProto);

  // ---------- globals ----------
  defGlobal("BaseAudioContext", BaseAudioContext);
  defGlobal("AudioContext", AudioContext);
  defGlobal("webkitAudioContext", AudioContext);
  defGlobal("OfflineAudioContext", OfflineAudioContext);
  defGlobal("AudioNode", AudioNode);
  defGlobal("AudioScheduledSourceNode",
    AudioScheduledSourceNode);
  defGlobal("AudioDestinationNode",
    NODE_CTORS.destination);
  defGlobal("AudioParam", AudioParam);
  defGlobal("AudioBuffer", AudioBuffer);
  defGlobal("AudioListener", AudioListener);
  defGlobal("PeriodicWave", PeriodicWave);
  defGlobal("OscillatorNode", NODE_CTORS.oscillator);
  defGlobal("AudioBufferSourceNode",
    NODE_CTORS.bufferSource);
  defGlobal("ConstantSourceNode", NODE_CTORS.constant);
  defGlobal("GainNode", NODE_CTORS.gain);
  defGlobal("AnalyserNode", NODE_CTORS.analyser);
  defGlobal("BiquadFilterNode", NODE_CTORS.biquad);
  defGlobal("IIRFilterNode", NODE_CTORS.iir);
  defGlobal("DelayNode", NODE_CTORS.delay);
  defGlobal("WaveShaperNode", NODE_CTORS.waveshaper);
  defGlobal("DynamicsCompressorNode",
    NODE_CTORS.compressor);
  defGlobal("ConvolverNode", NODE_CTORS.convolver);
  defGlobal("StereoPannerNode", NODE_CTORS.stereoPanner);
  defGlobal("PannerNode", NODE_CTORS.panner);
  defGlobal("ChannelSplitterNode", NODE_CTORS.splitter);
  defGlobal("ChannelMergerNode", NODE_CTORS.merger);
  defGlobal("ScriptProcessorNode",
    NODE_CTORS.scriptProcessor);
  defGlobal("MediaElementAudioSourceNode",
    NODE_CTORS.mediaElementSource);
  defGlobal("MediaStreamAudioSourceNode",
    NODE_CTORS.mediaStreamSource);
  defGlobal("AudioWorklet", AudioWorklet);
  defGlobal("AudioWorkletNode", AudioWorkletNode);
  defGlobal("OfflineAudioCompletionEvent",
    OfflineAudioCompletionEvent);
  defGlobal("AudioProcessingEvent", AudioProcessingEvent);

  // Worker realms: AudioContext is Window-only;
  // OfflineAudioContext and the node family stay.
  function applyWorkerShape() {
    try { delete G.AudioContext; } catch (e) {}
    try { delete G.webkitAudioContext; } catch (e) {}
    try { delete G.MediaElementAudioSourceNode; }
    catch (e) {}
  }
  Object.defineProperty(G, "__plutoWebAudioApplyWorker", {
    value: applyWorkerShape, writable: true,
    configurable: true
  });
  var realmFlag = G.__pluto_realm;
  if (realmFlag === "worker" || realmFlag === "sw") {
    applyWorkerShape();
  }
})();

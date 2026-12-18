// MediaSource Extensions shim (MSE record, v0.10.52).
//
// The state machines live host-side (pluto-media `mse` +
// the session); this shim owns the JS objects, the async
// `updating` task queue, and event firing — the same split
// the tok-js prelude implements over op 1099, so both
// engines expose an identical surface. Host transport here
// is `registry.mseHost` (bindings/mse.rs); every host call
// either returns plain data or throws a DOMException with
// the spec name.
//
// Honest scope (host-enforced): isTypeSupported is true
// only for H.264/AAC-LC fragmented MP4 and Vorbis
// fragmented WebM — the codecs with decoders in this tree.
(function () {
  "use strict";
  var registry = globalThis[Symbol.for("pluto.registry")];
  var host = registry.mseHost;
  if (!host || globalThis.MediaSource) return;

  var mseIds = new WeakMap(); // MediaSource -> id
  var sbIds = new WeakMap(); // SourceBuffer -> id
  var sbOwner = new WeakMap(); // SourceBuffer -> MediaSource
  var handlers = new WeakMap(); // obj -> {type: fn}
  var mseObjects = new Map(); // id -> MediaSource
  var sbObjects = new Map(); // id -> SourceBuffer

  function defineHandler(proto, type) {
    Object.defineProperty(proto, "on" + type, {
      configurable: true,
      enumerable: true,
      get: function () {
        var map = handlers.get(this);
        return map && map[type] ? map[type] : null;
      },
      set: function (fn) {
        var map = handlers.get(this);
        if (!map) { map = {}; handlers.set(this, map); }
        map[type] = typeof fn === "function" ? fn : null;
      }
    });
  }
  function fire(obj, type) {
    var event = new Event(type);
    obj.dispatchEvent(event);
    var map = handlers.get(obj);
    if (map && map[type]) map[type].call(obj, event);
  }
  function domError(name, message) {
    return new DOMException(message, name);
  }
  function timeRanges(ranges) {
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
  function trackList(tracks, kind) {
    var list = { length: 0 };
    tracks.filter(function (t) { return t.kind === kind; })
      .forEach(function (t, i) {
        list[i] = {
          id: String(t.id),
          kind: kind === "video" ? "main" : "main",
          label: t.label || "",
          language: t.language || "",
          enabled: true,
          selected: true
        };
        list.length = i + 1;
      });
    return list;
  }

  // --- SourceBufferList ---
  var ListProto = Object.create(EventTarget.prototype);
  Object.defineProperty(ListProto, Symbol.toStringTag,
    { value: "SourceBufferList", configurable: true });
  defineHandler(ListProto, "addsourcebuffer");
  defineHandler(ListProto, "removesourcebuffer");
  function makeList() {
    var list = Object.create(ListProto);
    host.mintTarget(list);
    Object.defineProperty(list, "length",
      { value: 0, writable: true, configurable: true });
    return list;
  }
  function refreshList(list, buffers) {
    for (var i = 0; i < list.length; i++) delete list[i];
    buffers.forEach(function (sb, i) { list[i] = sb; });
    list.length = buffers.length;
  }

  // --- SourceBuffer ---
  var SbProto = Object.create(EventTarget.prototype);
  Object.defineProperty(SbProto, Symbol.toStringTag,
    { value: "SourceBuffer", configurable: true });
  ["updatestart", "update", "updateend", "error", "abort"]
    .forEach(function (t) { defineHandler(SbProto, t); });
  var sbState = new WeakMap(); // sb -> {updating, abortPending}
  function sbIdOf(sb) {
    var id = sbIds.get(sb);
    if (id === undefined) {
      throw new TypeError("called on a non-SourceBuffer object");
    }
    return id;
  }
  function ownerReadyState(sb) {
    var owner = sbOwner.get(sb);
    return owner ? host.state(mseIds.get(owner)).readyState : "closed";
  }
  function queueUpdate(sb, work) {
    var st = sbState.get(sb);
    st.updating = true;
    st.abortPending = false;
    setTimeout(function () {
      fire(sb, "updatestart");
      if (st.abortPending) {
        st.abortPending = false;
        host.sbAbort(sbIdOf(sb));
        st.updating = false;
        fire(sb, "abort");
        fire(sb, "updateend");
        return;
      }
      var failed = false;
      try {
        var result = work();
        if (result && result.reopened) {
          var owner = sbOwner.get(sb);
          if (owner) fire(owner, "sourceopen");
        }
      } catch (e) {
        failed = true;
      }
      st.updating = false;
      fire(sb, failed ? "error" : "update");
      fire(sb, "updateend");
    }, 0);
  }
  function checkWritable(sb) {
    var st = sbState.get(sb);
    if (st.updating) {
      throw domError("InvalidStateError",
        "SourceBuffer is updating");
    }
    if (ownerReadyState(sb) === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
  }
  Object.defineProperties(SbProto, {
    mode: {
      configurable: true, enumerable: true,
      get: function () { return host.sbState(sbIdOf(this)).mode; },
      set: function (value) {
        checkWritable(this);
        if (value !== "segments" && value !== "sequence") {
          throw new TypeError("mode must be segments or sequence");
        }
        host.sbSetMode(sbIdOf(this), value);
      }
    },
    updating: {
      configurable: true, enumerable: true,
      get: function () { return !!sbState.get(this).updating; }
    },
    buffered: {
      configurable: true, enumerable: true,
      get: function () {
        return timeRanges(host.sbState(sbIdOf(this)).buffered);
      }
    },
    timestampOffset: {
      configurable: true, enumerable: true,
      get: function () {
        return host.sbState(sbIdOf(this)).timestampOffset;
      },
      set: function (value) {
        checkWritable(this);
        var n = Number(value);
        if (isNaN(n)) throw new TypeError("timestampOffset is NaN");
        host.sbSetTimestampOffset(sbIdOf(this), n);
      }
    },
    appendWindowStart: {
      configurable: true, enumerable: true,
      get: function () {
        return host.sbState(sbIdOf(this)).appendWindowStart;
      },
      set: function (value) {
        checkWritable(this);
        var n = Number(value);
        var end = host.sbState(sbIdOf(this)).appendWindowEnd;
        if (isNaN(n) || n < 0 || n >= end) {
          throw new TypeError("invalid appendWindowStart");
        }
        host.sbSetAppendWindow(sbIdOf(this), n, end);
      }
    },
    appendWindowEnd: {
      configurable: true, enumerable: true,
      get: function () {
        return host.sbState(sbIdOf(this)).appendWindowEnd;
      },
      set: function (value) {
        checkWritable(this);
        var n = Number(value);
        var start = host.sbState(sbIdOf(this)).appendWindowStart;
        if (isNaN(n) || n <= start) {
          throw new TypeError("invalid appendWindowEnd");
        }
        host.sbSetAppendWindow(sbIdOf(this), start, n);
      }
    },
    audioTracks: {
      configurable: true, enumerable: true,
      get: function () {
        return trackList(host.sbState(sbIdOf(this)).tracks, "audio");
      }
    },
    videoTracks: {
      configurable: true, enumerable: true,
      get: function () {
        return trackList(host.sbState(sbIdOf(this)).tracks, "video");
      }
    },
    textTracks: {
      configurable: true, enumerable: true,
      get: function () { return trackList([], "text"); }
    }
  });
  SbProto.appendBuffer = function (data) {
    checkWritable(this);
    if (!data || typeof data !== "object" ||
        !(data instanceof ArrayBuffer) && !ArrayBuffer.isView(data)) {
      throw new TypeError(
        "appendBuffer requires an ArrayBuffer or typed array");
    }
    var byteLength = data.byteLength;
    if (host.sbQuotaExceeded(sbIdOf(this), byteLength)) {
      throw domError("QuotaExceededError",
        "SourceBuffer quota exceeded; remove() played ranges first");
    }
    var sb = this;
    queueUpdate(sb, function () {
      return host.sbAppend(sbIdOf(sb), data);
    });
  };
  SbProto.remove = function (start, end) {
    checkWritable(this);
    var s = Number(start), e = Number(end);
    if (isNaN(s) || isNaN(e) || s < 0 || e <= s) {
      throw new TypeError("invalid remove range");
    }
    var sb = this;
    queueUpdate(sb, function () {
      return host.sbRemove(sbIdOf(sb), s, e);
    });
  };
  SbProto.abort = function () {
    if (ownerReadyState(this) === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var st = sbState.get(this);
    if (st.updating) {
      st.abortPending = true;
      return;
    }
    var result = host.sbAbort(sbIdOf(this));
    if (result && result.reopened) {
      var owner = sbOwner.get(this);
      if (owner) fire(owner, "sourceopen");
    }
  };
  SbProto.changeType = function (type) {
    checkWritable(this);
    host.sbChangeType(sbIdOf(this), String(type));
  };
  var SourceBufferCtor = function SourceBuffer() {
    throw new TypeError("SourceBuffer constructor: Illegal constructor");
  };
  SourceBufferCtor.prototype = SbProto;
  Object.defineProperty(SbProto, "constructor",
    { value: SourceBufferCtor, writable: true, configurable: true });
  globalThis.SourceBuffer = SourceBufferCtor;
  globalThis.SourceBufferList = function SourceBufferList() {
    throw new TypeError(
      "SourceBufferList constructor: Illegal constructor");
  };
  globalThis.SourceBufferList.prototype = ListProto;

  function makeSourceBuffer(owner, id) {
    var sb = Object.create(SbProto);
    host.mintTarget(sb);
    sbIds.set(sb, id);
    sbOwner.set(sb, owner);
    sbState.set(sb, { updating: false, abortPending: false });
    sbObjects.set(id, sb);
    return sb;
  }

  // --- MediaSource ---
  var MsProto = Object.create(EventTarget.prototype);
  Object.defineProperty(MsProto, Symbol.toStringTag,
    { value: "MediaSource", configurable: true });
  ["sourceopen", "sourceended", "sourceclose"]
    .forEach(function (t) { defineHandler(MsProto, t); });
  var msLists = new WeakMap(); // ms -> {all, active, buffers: []}
  function msIdOf(ms) {
    var id = mseIds.get(ms);
    if (id === undefined) {
      throw new TypeError("called on a non-MediaSource object");
    }
    return id;
  }
  function refreshLists(ms) {
    var entry = msLists.get(ms);
    refreshList(entry.all, entry.buffers);
    // Active = buffers with an init segment parsed (or all
    // buffers before any init, so players see them appear).
    var active = entry.buffers.filter(function (sb) {
      return host.sbState(sbIds.get(sb)).initSeen;
    });
    refreshList(entry.active,
      active.length ? active : entry.buffers);
  }
  Object.defineProperties(MsProto, {
    readyState: {
      configurable: true, enumerable: true,
      get: function () {
        return host.state(msIdOf(this)).readyState;
      }
    },
    duration: {
      configurable: true, enumerable: true,
      get: function () {
        var d = host.state(msIdOf(this)).duration;
        return d === null ? NaN : d;
      },
      set: function (value) {
        var entry = msLists.get(this);
        var updating = entry.buffers.some(function (sb) {
          return sbState.get(sb).updating;
        });
        if (updating) {
          throw domError("InvalidStateError",
            "a SourceBuffer is updating");
        }
        host.setDuration(msIdOf(this), Number(value));
      }
    },
    sourceBuffers: {
      configurable: true, enumerable: true,
      get: function () { return msLists.get(this).all; }
    },
    activeSourceBuffers: {
      configurable: true, enumerable: true,
      get: function () {
        refreshLists(this);
        return msLists.get(this).active;
      }
    }
  });
  MsProto.addSourceBuffer = function (type) {
    if (host.state(msIdOf(this)).readyState === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var id = host.addSourceBuffer(msIdOf(this), String(type));
    var sb = makeSourceBuffer(this, id);
    var entry = msLists.get(this);
    entry.buffers.push(sb);
    refreshLists(this);
    fire(entry.all, "addsourcebuffer");
    fire(entry.active, "addsourcebuffer");
    return sb;
  };
  MsProto.removeSourceBuffer = function (sb) {
    var entry = msLists.get(this);
    var index = entry.buffers.indexOf(sb);
    if (index < 0) {
      throw domError("NotFoundError",
        "SourceBuffer is not in this MediaSource");
    }
    if (sbState.get(sb).updating) sb.abort();
    host.removeSourceBuffer(msIdOf(this), sbIds.get(sb));
    entry.buffers.splice(index, 1);
    refreshLists(this);
    fire(entry.all, "removesourcebuffer");
    fire(entry.active, "removesourcebuffer");
  };
  MsProto.endOfStream = function (error) {
    if (error !== undefined && error !== "network" &&
        error !== "decode") {
      throw new TypeError(
        "endOfStream error must be network or decode");
    }
    if (host.state(msIdOf(this)).readyState === "closed") {
      throw domError("InvalidStateError",
        "MediaSource readyState is closed");
    }
    var entry = msLists.get(this);
    var updating = entry.buffers.some(function (sb) {
      return sbState.get(sb).updating;
    });
    if (updating) {
      throw domError("InvalidStateError",
        "a SourceBuffer is updating");
    }
    host.endOfStream(msIdOf(this), error || null);
    fire(this, "sourceended");
  };
  MsProto.setLiveSeekableRange = function (start, end) {
    var s = Number(start), e = Number(end);
    if (!isFinite(s) || !isFinite(e) || s < 0 || e <= s) {
      throw new TypeError("invalid live seekable range");
    }
    host.setLiveSeekableRange(msIdOf(this), s, e);
  };
  MsProto.clearLiveSeekableRange = function () {
    host.setLiveSeekableRange(msIdOf(this), null, null);
  };
  var MediaSourceCtor = function MediaSource() {
    if (!(this instanceof MediaSourceCtor)) {
      throw new TypeError("MediaSource constructor requires new");
    }
    var obj = Object.create(MsProto);
    host.mintTarget(obj);
    var id = host.create();
    mseIds.set(obj, id);
    mseObjects.set(id, obj);
    msLists.set(obj, {
      all: makeList(), active: makeList(), buffers: []
    });
    return obj;
  };
  MediaSourceCtor.prototype = MsProto;
  Object.defineProperty(MsProto, "constructor",
    { value: MediaSourceCtor, writable: true, configurable: true });
  MediaSourceCtor.isTypeSupported = function (type) {
    return host.isTypeSupported(String(type));
  };
  globalThis.MediaSource = MediaSourceCtor;

  // Host -> shim notifications (attach/detach): sourceopen /
  // sourceclose fire as tasks, after the src assignment
  // that caused them returns.
  registry.mseNotify = function (id, type) {
    var obj = mseObjects.get(id);
    if (!obj) return;
    setTimeout(function () { fire(obj, type); }, 0);
  };
  registry.mseObjectForId = function (id) {
    return mseObjects.get(id) || null;
  };
  registry.mseIdOfObject = function (obj) {
    var id = (obj && typeof obj === "object")
      ? mseIds.get(obj) : undefined;
    return id === undefined ? null : id;
  };
})();

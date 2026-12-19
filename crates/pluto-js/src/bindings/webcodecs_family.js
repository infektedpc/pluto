// WebCodecs family (round R19, Erin 2026-12-18
// "continue to do rounds and rounds of js api's";
// beyond-100 list in tok-js/docs/WEB-API-NEXT.md).
// One shared family file run verbatim in both engines
// (QuickJS via api178.rs after typed_om_family.js;
// tok-js prelude parts 35/36/37 split at the markers
// below for bytecode budget, helpers imported from
// R12 __plutoFamilyHelpers + R16 __plutoTailHelpers).
// WebCodecs is exposed in Window, dedicated workers
// and service workers, so the worker shaping is a
// no-op (the overlay still re-invokes it).
//
// Probe first (2026-12-18): every R19 name was
// undefined in both engines (VideoFrame/AudioData
// buffers landed in R16; EncodedVideoChunk was
// deliberately absent then). Host probe: pluto-media
// carries openh264 (H.264 decode for the media
// element/MSE since stage 16) — its encoder is the
// same vendored library, so R19 wires a real codec
// host (bindings/webcodecs.rs, registry.webCodecsHost;
// tok op 1105) instead of reporting no codec.
//
// What is real: avc1.* VideoEncoder/VideoDecoder
// (I420 encode to Annex B, Annex B decode to I420,
// avcC/length-prefixed conversion in JS for avc
// format, decoderConfig metadata with description),
// PCM AudioEncoder/AudioDecoder (pcm-u8/s16/s24/s32/
// f32 sample conversion in JS), EncodedVideoChunk/
// EncodedAudioChunk buffers, VideoColorSpace,
// ImageDecoder for PNG/BMP (R16 decoder) and GIF
// (LZW + compositing here, animated tracks real),
// VideoFrame/AudioData depth over the R16 buffers
// (codedRect/visibleRect DOMRectReadOnly, colorSpace
// instance, format-converting copyTo).
//
// HONESTY RULE: no VP8/VP9/AV1/HEVC codec and no
// raw-audio chunk codec exists in the tree (symphonia
// decodes containers for the media element, which is
// not an AudioDecoder host), so those configs answer
// supported:false and configure() fires the error
// callback with NotSupportedError and closes — never
// fake frames or samples. ImageDecoder types beyond
// PNG/BMP/GIF answer isTypeSupported false and the
// constructor throws NotSupportedError. APNG reports
// its animated track/frame count but only the default
// image decodes (frameIndex > 0 rejects
// NotSupportedError, stated partial).
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";
  var H = G.__plutoFamilyHelpers;
  var defGlobal = H.defGlobal, setTag = H.setTag;
  var finishCtor = H.finishCtor;
  var illegalCtor = H.illegalCtor;
  var defGetter = H.defGetter;
  var defAccessor = H.defAccessor;
  var defMethod = H.defMethod;
  var domError = H.domError, domString = H.domString;
  var requireNew = H.requireNew;
  var brandError = H.brandError;
  var protoIncludes = H.protoIncludes;
  var fixHasInstance = H.fixHasInstance;
  var chainCtor = H.chainCtor;
  var queueTask = H.queueTask;
  var fireEvent = H.fireEvent;
  var defEventMethods = H.defEventMethods;
  var defHandler = H.defHandler;
  var newSlot = H.newSlot;
  var slotGetter = H.slotGetter;
  var EventTargetProto = H.EventTargetProto;
  var T = G.__plutoTailHelpers;
  var bytesOf = T.bytesOf, isBlob = T.isBlob;
  var b64EncodeBytes = T.b64EncodeBytes;
  var b64DecodeBytes = T.b64DecodeBytes;
  var blobBytes = T.blobBytes;
  var decodeImageBytes = T.decodeImageBytes;
  var sharedSlots = T.sharedSlots;
  var audioDataSlots = T.audioDataSlots;
  var framePlaneSizes = T.framePlaneSizes;
  var frameRgba = T.frameRgba;
  void isBlob; void blobBytes;

  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function isObject(v) {
    return !!v && (typeof v === "object" ||
      typeof v === "function");
  }
  function reqDict(value, iface, member) {
    if (!isObject(value)) {
      throw new TypeError("Failed to execute '" +
        member + "' on '" + iface +
        "': parameter 1 is not of type 'object'.");
    }
    return value;
  }
  function reqField(dict, field, iface) {
    if (dict[field] === undefined) {
      throw new TypeError("Failed to execute on '" +
        iface + "': member " + field + " is required.");
    }
    return dict[field];
  }
  function enumField(dict, field, values, fallback,
                     iface) {
    if (dict[field] === undefined) return fallback;
    var v = domString(dict[field]);
    if (values.indexOf(v) < 0) {
      throw new TypeError("Failed to execute on '" +
        iface + "': The provided value '" + v +
        "' is not a valid enum value for " + field +
        ".");
    }
    return v;
  }
  function ulongField(dict, field, fallback, iface) {
    if (dict[field] === undefined) return fallback;
    var n = Number(dict[field]);
    if (!isFinite(n) || n < 0) {
      throw new TypeError("Failed to execute on '" +
        iface + "': member " + field +
        " is not a valid unsigned long.");
    }
    return Math.trunc(n);
  }
  function doubleField(dict, field, fallback, iface) {
    if (dict[field] === undefined) return fallback;
    var n = Number(dict[field]);
    if (!isFinite(n)) {
      throw new TypeError("Failed to execute on '" +
        iface + "': member " + field +
        " is not a valid double.");
    }
    return n;
  }
  function boolField(dict, field, fallback) {
    if (dict[field] === undefined) return fallback;
    return !!dict[field];
  }
  // Live codec/image-decoder slots, for reset.
  var liveSlots = [];
  function trackLive(slot) { liveSlots.push(slot); }

  // ---------- VideoColorSpace ----------
  var COLOR_PRIMARIES = ["bt709", "bt470bg",
    "smpte170m", "bt2020", "smpte432"];
  var COLOR_TRANSFER = ["bt709", "smpte170m",
    "iec61966-2-1", "linear", "pq", "hlg"];
  var COLOR_MATRIX = ["rgb", "bt709", "bt470bg",
    "smpte170m", "bt2020-ncl"];
  var colorSpaceSlots = new WeakMap();
  var colorSpaceSlot = slotGetter(colorSpaceSlots,
    "VideoColorSpace");
  var VideoColorSpaceProto =
    Object.create(Object.prototype);
  function colorSpaceInit(init, iface) {
    var dict = init === undefined || init === null
      ? {} : reqDict(init, iface || "VideoColorSpace",
        "constructor");
    return {
      primaries: enumField(dict, "primaries",
        COLOR_PRIMARIES, null, "VideoColorSpace"),
      transfer: enumField(dict, "transfer",
        COLOR_TRANSFER, null, "VideoColorSpace"),
      matrix: enumField(dict, "matrix", COLOR_MATRIX,
        null, "VideoColorSpace"),
      fullRange: dict.fullRange === undefined ||
        dict.fullRange === null ? null
        : !!dict.fullRange
    };
  }
  var VideoColorSpaceCtor = function (init) {
    requireNew(this, VideoColorSpaceCtor,
      "VideoColorSpace");
    colorSpaceSlots.set(this, colorSpaceInit(init));
    return this;
  };
  finishCtor(VideoColorSpaceCtor, "VideoColorSpace",
    0, VideoColorSpaceProto);
  fixHasInstance(VideoColorSpaceCtor);
  ["primaries", "transfer", "matrix", "fullRange"]
    .forEach(function (field) {
      defGetter(VideoColorSpaceProto, field,
        function () {
          return colorSpaceSlot(this, field)[field];
        });
    });
  defMethod(VideoColorSpaceProto, "toJSON",
    function () {
      var slot = colorSpaceSlot(this, "toJSON");
      return { primaries: slot.primaries,
        transfer: slot.transfer, matrix: slot.matrix,
        fullRange: slot.fullRange };
    }, 0);
  defGlobal("VideoColorSpace", VideoColorSpaceCtor);
  function makeColorSpace(values) {
    var obj = Object.create(VideoColorSpaceProto);
    colorSpaceSlots.set(obj, colorSpaceInit(values));
    return obj;
  }

  // ---------- Encoded chunks ----------
  function chunkInterface(name) {
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    var proto = Object.create(Object.prototype);
    var ctor = function (init) {
      requireNew(this, ctor, name);
      var dict = reqDict(init, name, "constructor");
      var type = enumField(dict, "type",
        ["key", "delta"], undefined, name);
      if (type === undefined) {
        throw new TypeError("Failed to construct '" +
          name + "': member type is required.");
      }
      var timestamp = reqField(dict, "timestamp",
        name);
      timestamp = Number(timestamp);
      if (!isFinite(timestamp)) {
        throw new TypeError("Failed to construct '" +
          name + "': member timestamp is not a " +
          "valid long long.");
      }
      var duration = null;
      if (dict.duration !== undefined &&
          dict.duration !== null) {
        duration = Number(dict.duration);
        if (!isFinite(duration) || duration < 0) {
          throw new TypeError("Failed to construct '" +
            name + "': member duration is not a " +
            "valid unsigned long long.");
        }
        duration = Math.trunc(duration);
      }
      var data = bytesOf(reqField(dict, "data", name));
      if (!data) {
        throw new TypeError("Failed to construct '" +
          name + "': member data is not a " +
          "BufferSource.");
      }
      slots.set(this, { type: type,
        timestamp: Math.trunc(timestamp),
        duration: duration,
        data: new Uint8Array(data) });
      return this;
    };
    finishCtor(ctor, name, 1, proto);
    fixHasInstance(ctor);
    ["type", "timestamp", "duration"].forEach(
      function (field) {
        defGetter(proto, field, function () {
          return slotFn(this, field)[field];
        });
      });
    defGetter(proto, "byteLength", function () {
      return slotFn(this, "byteLength").data.length;
    });
    defMethod(proto, "copyTo", function (dest) {
      var slot = slotFn(this, "copyTo");
      var target = bytesOf(dest);
      if (!target) {
        throw new TypeError(name + ".copyTo: " +
          "parameter 1 is not a BufferSource.");
      }
      if (target.length < slot.data.length) {
        throw new TypeError(name + ".copyTo: " +
          "destination is too small.");
      }
      target.set(slot.data);
      return undefined;
    }, 1);
    defGlobal(name, ctor);
    return { ctor: ctor, proto: proto, slots: slots,
      slot: slotFn };
  }
  var EncodedVideoChunkIface =
    chunkInterface("EncodedVideoChunk");
  var EncodedAudioChunkIface =
    chunkInterface("EncodedAudioChunk");

  // ---------- codec config validation ----------
  var AVC_CODEC = /^avc1\.[0-9a-fA-F]{6}$/;
  var PCM_CODECS = ["pcm-u8", "pcm-s16", "pcm-s24",
    "pcm-s32", "pcm-f32"];
  function avcSupported(codec, width, height) {
    if (!AVC_CODEC.test(codec)) return false;
    // openh264 profiles: baseline/main/extended/high.
    var profile = parseInt(codec.slice(5, 7), 16);
    if ([66, 77, 88, 100].indexOf(profile) < 0) {
      return false;
    }
    if (width !== undefined &&
        (width % 2 !== 0 || height % 2 !== 0 ||
         width < 16 || height < 16 ||
         width > 3840 || height > 2160)) {
      return false;
    }
    return true;
  }
  function codecHost() {
    try {
      var registry = G[Symbol.for("pluto.registry")];
      if (registry && registry.webCodecsHost &&
          typeof registry.webCodecsHost.call ===
            "function") {
        return registry.webCodecsHost;
      }
    } catch (e) { /* no registry */ }
    return null;
  }
  var codecIdCounter = 0;
  function nextCodecId() {
    codecIdCounter++;
    return "wc" + codecIdCounter;
  }
  var hostCallSeq = 0;
  function hostCall(kind, request) {
    // Per-call sequence nonce: the tok-js host ABI
    // retries a call whose string answer exceeds its
    // 8192-byte copy-out buffer, re-invoking the op;
    // the tok host caches the last answer by
    // (kind, request) so a retry of a stateful codec
    // operation (decode!) does not run it twice.
    // The nonce makes each logical call distinct.
    request._seq = ++hostCallSeq;
    var host = codecHost();
    if (!host) {
      return { ok: false,
        error: "no codec host in this realm" };
    }
    var answer = null;
    try {
      answer = JSON.parse(host.call(kind,
        JSON.stringify(request)));
    } catch (e) { answer = null; }
    return answer || { ok: false,
      error: "codec host call failed" };
  }

  function videoEncoderConfig(config) {
    var dict = reqDict(config, "VideoEncoder",
      "configure");
    var out = {};
    out.codec = domString(reqField(dict, "codec",
      "VideoEncoder"));
    out.width = ulongField(dict, "width", undefined,
      "VideoEncoder");
    out.height = ulongField(dict, "height",
      undefined, "VideoEncoder");
    if (out.width === undefined ||
        out.height === undefined) {
      throw new TypeError("Failed to execute " +
        "'configure' on 'VideoEncoder': width and " +
        "height are required.");
    }
    if (!out.width || !out.height) {
      throw new TypeError("Failed to execute " +
        "'configure' on 'VideoEncoder': width and " +
        "height must be greater than 0.");
    }
    out.displayWidth = ulongField(dict,
      "displayWidth", undefined, "VideoEncoder");
    out.displayHeight = ulongField(dict,
      "displayHeight", undefined, "VideoEncoder");
    out.bitrate = ulongField(dict, "bitrate",
      undefined, "VideoEncoder");
    out.framerate = doubleField(dict, "framerate",
      undefined, "VideoEncoder");
    out.hardwareAcceleration = enumField(dict,
      "hardwareAcceleration",
      ["no-preference", "prefer-hardware",
       "prefer-software"], "no-preference",
      "VideoEncoder");
    out.alpha = enumField(dict, "alpha",
      ["keep", "discard"], "discard", "VideoEncoder");
    out.scalabilityMode = dict.scalabilityMode ===
      undefined ? undefined
      : domString(dict.scalabilityMode);
    out.bitrateMode = enumField(dict, "bitrateMode",
      ["constant", "variable", "quantizer"],
      "variable", "VideoEncoder");
    out.latencyMode = enumField(dict, "latencyMode",
      ["quality", "realtime"], "quality",
      "VideoEncoder");
    out.contentHint = dict.contentHint === undefined
      ? undefined : domString(dict.contentHint);
    var avc = dict.avc === undefined ? {}
      : reqDict(dict.avc, "VideoEncoder", "configure");
    out.avcFormat = enumField(avc, "format",
      ["avc", "annexb"], "avc", "VideoEncoder");
    out.supported = avcSupported(out.codec,
      out.width, out.height) &&
      out.hardwareAcceleration !==
        "prefer-hardware" &&
      out.alpha !== "keep" &&
      out.scalabilityMode === undefined &&
      out.bitrateMode !== "quantizer" &&
      !!codecHost();
    return out;
  }
  function videoDecoderConfig(config) {
    var dict = reqDict(config, "VideoDecoder",
      "configure");
    var out = {};
    out.codec = domString(reqField(dict, "codec",
      "VideoDecoder"));
    out.codedWidth = ulongField(dict, "codedWidth",
      undefined, "VideoDecoder");
    out.codedHeight = ulongField(dict, "codedHeight",
      undefined, "VideoDecoder");
    out.displayAspectWidth = ulongField(dict,
      "displayAspectWidth", undefined,
      "VideoDecoder");
    out.displayAspectHeight = ulongField(dict,
      "displayAspectHeight", undefined,
      "VideoDecoder");
    out.hardwareAcceleration = enumField(dict,
      "hardwareAcceleration",
      ["no-preference", "prefer-hardware",
       "prefer-software"], "no-preference",
      "VideoDecoder");
    out.optimizeForLatency = boolField(dict,
      "optimizeForLatency", false);
    out.colorSpace = dict.colorSpace === undefined
      ? null : colorSpaceInit(dict.colorSpace,
        "VideoDecoder");
    out.description = null;
    if (dict.description !== undefined &&
        dict.description !== null) {
      var bytes = bytesOf(dict.description);
      if (!bytes) {
        throw new TypeError("Failed to execute " +
          "'configure' on 'VideoDecoder': member " +
          "description is not a BufferSource.");
      }
      out.description = new Uint8Array(bytes);
    }
    out.supported = avcSupported(out.codec) &&
      out.hardwareAcceleration !==
        "prefer-hardware" && !!codecHost();
    return out;
  }
  function audioConfig(config, iface, isEncoder) {
    var dict = reqDict(config, iface, "configure");
    var out = {};
    out.codec = domString(reqField(dict, "codec",
      iface));
    out.sampleRate = ulongField(dict, "sampleRate",
      undefined, iface);
    out.numberOfChannels = ulongField(dict,
      "numberOfChannels", undefined, iface);
    if (!out.sampleRate || !out.numberOfChannels) {
      throw new TypeError("Failed to execute " +
        "'configure' on '" + iface + "': sampleRate " +
        "and numberOfChannels must be greater " +
        "than 0.");
    }
    if (isEncoder) {
      out.bitrate = ulongField(dict, "bitrate",
        undefined, iface);
      out.bitrateMode = enumField(dict, "bitrateMode",
        ["constant", "variable"], "variable", iface);
    } else {
      out.description = null;
      if (dict.description !== undefined &&
          dict.description !== null) {
        var bytes = bytesOf(dict.description);
        if (!bytes) {
          throw new TypeError("Failed to execute " +
            "'configure' on '" + iface + "': member " +
            "description is not a BufferSource.");
        }
        out.description = new Uint8Array(bytes);
      }
    }
    // Nested codec dicts are validated for shape even
    // though only PCM is supported (honest false for
    // opus/aac/flac/mp3/vorbis — no chunk codec host).
    if (dict.aac !== undefined) {
      var aac = reqDict(dict.aac, iface, "configure");
      enumField(aac, "format", ["aac", "adts"], "aac",
        iface);
    }
    if (dict.opus !== undefined) {
      reqDict(dict.opus, iface, "configure");
    }
    if (dict.flac !== undefined) {
      reqDict(dict.flac, iface, "configure");
    }
    out.supported =
      PCM_CODECS.indexOf(out.codec) >= 0 &&
      out.numberOfChannels <= 32;
    return out;
  }
  function configEcho(kind, cfg) {
    var echo = { codec: cfg.codec };
    if (kind === "videoEncoder") {
      echo.width = cfg.width;
      echo.height = cfg.height;
      if (cfg.displayWidth !== undefined) {
        echo.displayWidth = cfg.displayWidth;
      }
      if (cfg.displayHeight !== undefined) {
        echo.displayHeight = cfg.displayHeight;
      }
      if (cfg.bitrate !== undefined) {
        echo.bitrate = cfg.bitrate;
      }
      if (cfg.framerate !== undefined) {
        echo.framerate = cfg.framerate;
      }
      echo.hardwareAcceleration =
        cfg.hardwareAcceleration;
      echo.alpha = cfg.alpha;
      echo.bitrateMode = cfg.bitrateMode;
      echo.latencyMode = cfg.latencyMode;
      echo.avc = { format: cfg.avcFormat };
    } else if (kind === "videoDecoder") {
      if (cfg.codedWidth !== undefined) {
        echo.codedWidth = cfg.codedWidth;
      }
      if (cfg.codedHeight !== undefined) {
        echo.codedHeight = cfg.codedHeight;
      }
      echo.hardwareAcceleration =
        cfg.hardwareAcceleration;
      echo.optimizeForLatency =
        cfg.optimizeForLatency;
      if (cfg.description) {
        echo.description =
          cfg.description.buffer.slice(
            cfg.description.byteOffset,
            cfg.description.byteOffset +
              cfg.description.byteLength);
      }
    } else {
      echo.sampleRate = cfg.sampleRate;
      echo.numberOfChannels = cfg.numberOfChannels;
      if (cfg.bitrate !== undefined) {
        echo.bitrate = cfg.bitrate;
      }
      if (cfg.bitrateMode !== undefined) {
        echo.bitrateMode = cfg.bitrateMode;
      }
    }
    return echo;
  }
  // === WEBCODECS SPLIT 1 (build.rs splits here) ===

  // ---------- Annex B <-> avc conversion ----------
  function splitNals(bytes) {
    var nals = [];
    var i = 0;
    var start = -1;
    while (i + 3 <= bytes.length) {
      var isStart = bytes[i] === 0 &&
        bytes[i + 1] === 0 &&
        (bytes[i + 2] === 1 ||
         (bytes[i + 2] === 0 && i + 4 <= bytes.length &&
          bytes[i + 3] === 1));
      if (isStart) {
        var headerLen = bytes[i + 2] === 1 ? 3 : 4;
        if (start >= 0) {
          nals.push(bytes.subarray(start, i));
        }
        start = i + headerLen;
        i = start;
      } else {
        i++;
      }
    }
    if (start >= 0 && start < bytes.length) {
      nals.push(bytes.subarray(start));
    }
    // Trim trailing zero bytes of each NAL (start-code
    // prefix padding belongs to the next code).
    return nals.map(function (nal) {
      var end = nal.length;
      while (end > 1 && nal[end - 1] === 0) end--;
      return nal.subarray(0, end);
    }).filter(function (nal) {
      return nal.length > 0;
    });
  }
  function annexbToAvc(bytes) {
    var nals = splitNals(bytes);
    var sps = null, pps = null;
    var parts = [];
    var total = 0;
    nals.forEach(function (nal) {
      var type = nal[0] & 31;
      if (type === 7) { sps = nal; return; }
      if (type === 8) { pps = nal; return; }
      if (type === 9) return; // access unit delimiter
      parts.push(nal);
      total += 4 + nal.length;
    });
    var out = new Uint8Array(total);
    var offset = 0;
    parts.forEach(function (nal) {
      out[offset] = (nal.length >>> 24) & 255;
      out[offset + 1] = (nal.length >>> 16) & 255;
      out[offset + 2] = (nal.length >>> 8) & 255;
      out[offset + 3] = nal.length & 255;
      out.set(nal, offset + 4);
      offset += 4 + nal.length;
    });
    var description = null;
    if (sps && pps && sps.length >= 4) {
      description = new Uint8Array(
        11 + sps.length + pps.length);
      description[0] = 1;
      description[1] = sps[1];
      description[2] = sps[2];
      description[3] = sps[3];
      description[4] = 0xff;
      description[5] = 0xe1;
      description[6] = (sps.length >>> 8) & 255;
      description[7] = sps.length & 255;
      description.set(sps, 8);
      var at = 8 + sps.length;
      description[at] = 1;
      description[at + 1] = (pps.length >>> 8) & 255;
      description[at + 2] = pps.length & 255;
      description.set(pps, at + 3);
    }
    return { data: out, description: description };
  }
  function parseAvcC(description) {
    // Returns {sps:[], pps:[], lengthSize} or null.
    if (!description || description.length < 7 ||
        description[0] !== 1) {
      return null;
    }
    var lengthSize = (description[4] & 3) + 1;
    var pos = 5;
    var spsCount = description[pos++] & 31;
    var sps = [], pps = [];
    var i, len;
    for (i = 0; i < spsCount; i++) {
      if (pos + 2 > description.length) return null;
      len = (description[pos] << 8) |
        description[pos + 1];
      pos += 2;
      if (pos + len > description.length) return null;
      sps.push(description.subarray(pos, pos + len));
      pos += len;
    }
    if (pos >= description.length) return null;
    var ppsCount = description[pos++];
    for (i = 0; i < ppsCount; i++) {
      if (pos + 2 > description.length) return null;
      len = (description[pos] << 8) |
        description[pos + 1];
      pos += 2;
      if (pos + len > description.length) return null;
      pps.push(description.subarray(pos, pos + len));
      pos += len;
    }
    if (!sps.length || !pps.length) return null;
    return { sps: sps, pps: pps,
      lengthSize: lengthSize };
  }
  function avcToAnnexb(bytes, avcC, keyframe) {
    var parts = [];
    var total = 0;
    function push(nal) {
      parts.push(nal);
      total += 4 + nal.length;
    }
    if (keyframe && avcC) {
      avcC.sps.forEach(push);
      avcC.pps.forEach(push);
    }
    var pos = 0;
    var lengthSize = avcC ? avcC.lengthSize : 4;
    while (pos + lengthSize <= bytes.length) {
      var len = 0;
      for (var i = 0; i < lengthSize; i++) {
        len = (len << 8) | bytes[pos + i];
      }
      pos += lengthSize;
      if (len <= 0 || pos + len > bytes.length) {
        return null;
      }
      push(bytes.subarray(pos, pos + len));
      pos += len;
    }
    if (!parts.length) return null;
    var out = new Uint8Array(total);
    var offset = 0;
    parts.forEach(function (nal) {
      out[offset + 3] = 1;
      out.set(nal, offset + 4);
      offset += 4 + nal.length;
    });
    return out;
  }

  // ---------- frame -> I420 ----------
  function rgbToI420(rgba, width, height, bgra) {
    var yLen = width * height;
    var cw = Math.ceil(width / 2);
    var ch = Math.ceil(height / 2);
    var out = new Uint8Array(yLen + 2 * cw * ch);
    var x, y;
    for (y = 0; y < height; y++) {
      for (x = 0; x < width; x++) {
        var si = (y * width + x) * 4;
        var r = bgra ? rgba[si + 2] : rgba[si];
        var g = rgba[si + 1];
        var b = bgra ? rgba[si] : rgba[si + 2];
        // BT.709 limited range.
        out[y * width + x] = Math.round(16 +
          (65.481 * r + 128.553 * g + 24.966 * b) /
            255);
      }
    }
    for (y = 0; y < ch; y++) {
      for (x = 0; x < cw; x++) {
        var rSum = 0, gSum = 0, bSum = 0, count = 0;
        for (var dy = 0; dy < 2; dy++) {
          for (var dx = 0; dx < 2; dx++) {
            var px = Math.min(width - 1, x * 2 + dx);
            var py = Math.min(height - 1, y * 2 + dy);
            var si2 = (py * width + px) * 4;
            rSum += bgra ? rgba[si2 + 2] : rgba[si2];
            gSum += rgba[si2 + 1];
            bSum += bgra ? rgba[si2] : rgba[si2 + 2];
            count++;
          }
        }
        var r2 = rSum / count, g2 = gSum / count,
          b2 = bSum / count;
        out[yLen + y * cw + x] = Math.round(128 +
          (-37.797 * r2 - 74.203 * g2 + 112 * b2) /
            255);
        out[yLen + cw * ch + y * cw + x] =
          Math.round(128 +
            (112 * r2 - 93.786 * g2 - 18.214 * b2) /
              255);
      }
    }
    return out;
  }
  function frameToI420(slot) {
    var width = slot.codedWidth;
    var height = slot.codedHeight;
    var sizes = framePlaneSizes(slot.format, width,
      height);
    var data = slot.data;
    if (slot.format === "I420") {
      return data.subarray(0,
        sizes[0] + sizes[1] + sizes[2]);
    }
    if (slot.format === "I420A") {
      return data.subarray(0,
        sizes[0] + sizes[1] + sizes[2]);
    }
    if (slot.format === "NV12") {
      var cw = Math.ceil(width / 2);
      var ch = Math.ceil(height / 2);
      var out = new Uint8Array(
        sizes[0] + 2 * cw * ch);
      out.set(data.subarray(0, sizes[0]));
      for (var i = 0; i < cw * ch; i++) {
        out[sizes[0] + i] = data[sizes[0] + i * 2];
        out[sizes[0] + cw * ch + i] =
          data[sizes[0] + i * 2 + 1];
      }
      return out;
    }
    if (slot.format === "RGBA" ||
        slot.format === "RGBX" ||
        slot.format === "BGRA" ||
        slot.format === "BGRX") {
      return rgbToI420(data, width, height,
        slot.format === "BGRA" ||
          slot.format === "BGRX");
    }
    // I422 / I444: subsample chroma to 4:2:0.
    var cw2 = Math.ceil(width / 2);
    var ch2 = Math.ceil(height / 2);
    var out2 = new Uint8Array(sizes[0] +
      2 * cw2 * ch2);
    out2.set(data.subarray(0, sizes[0]));
    var uOff = sizes[0];
    var vOff = sizes[0] + sizes[1];
    var srcCw = slot.format === "I444" ? width : cw2;
    var srcCh = slot.format === "I444" ? height
      : height;
    for (var cy = 0; cy < ch2; cy++) {
      for (var cx = 0; cx < cw2; cx++) {
        var sx = slot.format === "I444"
          ? Math.min(width - 1, cx * 2) : cx;
        var sy = Math.min(srcCh - 1, cy * 2);
        out2[sizes[0] + cy * cw2 + cx] =
          data[uOff + sy * srcCw + sx];
        out2[sizes[0] + cw2 * ch2 + cy * cw2 + cx] =
          data[vOff + sy * srcCw + sx];
      }
    }
    return out2;
  }
  function packI420(frame) {
    // Host sends tight-packed I420 (strides trimmed
    // Rust-side; also keeps the answer smaller).
    return b64DecodeBytes(frame.i420B64);
  }

  // ---------- generic codec state machine ----------
  // kind: videoEncoder/videoDecoder/audioEncoder/
  // audioDecoder. hooks: configure(slot,cfg)->errorStr
  // or null; process(slot,task)->errorStr or null
  // (outputs via slot.output); flushDrain(slot).
  function codecInterface(name, kind, validate,
                          hooks) {
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    var proto = Object.create(EventTargetProto);
    var isEncoder = kind.indexOf("Encoder") > 0;
    var queueProp = isEncoder ? "encodeQueueSize"
      : "decodeQueueSize";
    function fatal(slot, error) {
      if (slot.state === "closed") return;
      slot.state = "closed";
      slot.queue.forEach(function (task) {
        if (task.kind === "flush") {
          task.reject(domError("AbortError",
            name + " was closed"));
        }
      });
      slot.queue = [];
      slot.pending = 0;
      if (slot.hostId) {
        hostCall("close", { id: slot.hostId });
      }
      try { slot.error(error); } catch (e) {}
    }
    function schedule(slot) {
      if (slot.scheduled) return;
      slot.scheduled = true;
      queueTask(function () {
        slot.scheduled = false;
        drain(slot);
      });
    }
    function drain(slot) {
      // One queued operation per task (the spec
      // control-message model); reschedule while
      // work remains.
      if (slot.queue.length &&
          slot.state === "configured") {
        var task = slot.queue.shift();
        if (task.kind === "flush") {
          var flushError = null;
          try {
            if (hooks.flushDrain) {
              flushError = hooks.flushDrain(slot);
            }
          } catch (e) { flushError = e; }
          if (flushError) {
            task.reject(flushError.name
              ? flushError
              : domError("EncodingError",
                  String(flushError)));
            fatal(slot, flushError.name ? flushError
              : domError("EncodingError",
                  String(flushError)));
            return;
          }
          task.resolve(undefined);
          if (slot.queue.length &&
              slot.state === "configured") {
            schedule(slot);
          }
          return;
        }
        slot.pending--;
        var error = null;
        try {
          error = hooks.process(slot, task);
        } catch (e) { error = e; }
        // ondequeue fires as the queue shrinks.
        var ev = null;
        try { ev = new G.Event("dequeue"); }
        catch (e2) { ev = { type: "dequeue" }; }
        fireEvent(slot.self, slot, ev);
        if (error) {
          fatal(slot, error.name ? error
            : domError("EncodingError",
                String(error)));
          return;
        }
      }
      if (slot.queue.length &&
          slot.state === "configured") {
        schedule(slot);
      }
    }
    var ctor = function (init) {
      requireNew(this, ctor, name);
      var dict = reqDict(init, name, "constructor");
      var output = reqField(dict, "output", name);
      var error = reqField(dict, "error", name);
      if (typeof output !== "function" ||
          typeof error !== "function") {
        throw new TypeError("Failed to construct '" +
          name + "': output and error must be " +
          "functions.");
      }
      var slot = newSlot({
        self: this, state: "unconfigured",
        output: output, error: error, config: null,
        queue: [], pending: 0, scheduled: false,
        hostId: nextCodecId(), needKey: true,
        timestamps: [], sentMetadata: false,
        avcC: null, description: null
      });
      slots.set(this, slot);
      trackLive(slot);
      return this;
    };
    finishCtor(ctor, name, 1, proto);
    chainCtor(ctor, G.EventTarget);
    defEventMethods(proto, name, slotFn);
    defGetter(proto, "state", function () {
      return slotFn(this, "state").state;
    });
    defGetter(proto, queueProp, function () {
      return slotFn(this, queueProp).pending;
    });
    defHandler(proto, slotFn, "ondequeue");
    defMethod(proto, "configure", function (config) {
      var slot = slotFn(this, "configure");
      if (slot.state === "closed") {
        throw domError("InvalidStateError",
          name + ".configure: the codec is closed");
      }
      var cfg = validate(config);
      slot.config = cfg;
      slot.state = "configured";
      slot.needKey = true;
      slot.timestamps = [];
      slot.sentMetadata = false;
      slot.description = null;
      slot.avcC = null;
      if (!cfg.supported) {
        queueTask(function () {
          fatal(slot, domError("NotSupportedError",
            name + ".configure: codec '" + cfg.codec +
            "' is not supported by this host"));
        });
        return undefined;
      }
      var error = null;
      try { error = hooks.configure(slot, cfg); }
      catch (e) { error = e; }
      if (error) {
        queueTask(function () {
          fatal(slot, error.name ? error
            : domError("NotSupportedError",
                String(error)));
        });
      }
      return undefined;
    }, 1);
    var workName = isEncoder ? "encode" : "decode";
    defMethod(proto, workName, function (input,
                                          options) {
      var slot = slotFn(this, workName);
      if (slot.state !== "configured") {
        throw domError("InvalidStateError",
          name + "." + workName +
          ": the codec is not configured");
      }
      var task = hooks.checkInput(slot, input,
        options);
      task.kind = workName;
      slot.queue.push(task);
      slot.pending++;
      schedule(slot);
      return undefined;
    }, 1);
    defMethod(proto, "flush", function () {
      var slot = slotFn(this, "flush");
      if (slot.state !== "configured") {
        return Promise.reject(domError(
          "InvalidStateError",
          name + ".flush: the codec is not " +
          "configured"));
      }
      return new Promise(function (resolve, reject) {
        slot.queue.push({ kind: "flush",
          resolve: resolve, reject: reject });
        schedule(slot);
      });
    }, 0);
    defMethod(proto, "reset", function () {
      var slot = slotFn(this, "reset");
      if (slot.state === "closed") {
        throw domError("InvalidStateError",
          name + ".reset: the codec is closed");
      }
      slot.queue.forEach(function (task) {
        if (task.kind === "flush") {
          task.reject(domError("AbortError",
            name + " was reset"));
        }
      });
      slot.queue = [];
      slot.pending = 0;
      slot.state = "unconfigured";
      slot.config = null;
      slot.needKey = true;
      slot.timestamps = [];
      if (slot.hostId) {
        hostCall("close", { id: slot.hostId });
      }
      return undefined;
    }, 0);
    defMethod(proto, "close", function () {
      var slot = slotFn(this, "close");
      if (slot.state === "closed") {
        throw domError("InvalidStateError",
          name + ".close: the codec is already " +
          "closed");
      }
      slot.queue.forEach(function (task) {
        if (task.kind === "flush") {
          task.reject(domError("AbortError",
            name + " was closed"));
        }
      });
      slot.queue = [];
      slot.pending = 0;
      slot.state = "closed";
      if (slot.hostId) {
        hostCall("close", { id: slot.hostId });
      }
      return undefined;
    }, 0);
    var isConfigSupported = function (config) {
      var cfg;
      try {
        cfg = validate(config);
      } catch (e) {
        return Promise.reject(e);
      }
      return Promise.resolve({
        supported: !!cfg.supported,
        config: configEcho(kind, cfg)
      });
    };
    try {
      Object.defineProperty(isConfigSupported,
        "name", { value: "isConfigSupported" });
      Object.defineProperty(isConfigSupported,
        "length", { value: 1 });
    } catch (e) {}
    Object.defineProperty(ctor, "isConfigSupported", {
      value: isConfigSupported, writable: true,
      enumerable: true, configurable: true
    });
    defGlobal(name, ctor);
    return { ctor: ctor, proto: proto, slots: slots,
      slot: slotFn, fatal: fatal };
  }

  // ---------- VideoEncoder / VideoDecoder ----------
  var VideoEncoderIface = codecInterface(
    "VideoEncoder", "videoEncoder",
    videoEncoderConfig, {
      configure: function (slot, cfg) {
        var answer = hostCall("encConfigure", {
          id: slot.hostId, width: cfg.width,
          height: cfg.height,
          bitrate: cfg.bitrate || 0,
          framerate: cfg.framerate || 0
        });
        return answer.ok ? null
          : domError("NotSupportedError",
              "VideoEncoder.configure: " +
              answer.error);
      },
      checkInput: function (slot, frame, options) {
        var frameSlot = frame &&
          sharedSlots.videoFrameSlots &&
          sharedSlots.videoFrameSlots.get(frame);
        if (!frameSlot) {
          throw new TypeError("VideoEncoder.encode: " +
            "parameter 1 is not a VideoFrame.");
        }
        if (frameSlot.closed) {
          throw domError("InvalidStateError",
            "VideoEncoder.encode: the frame is " +
            "closed");
        }
        var keyFrame = !!(options &&
          options.keyFrame);
        return { frame: frame, frameSlot: frameSlot,
          keyFrame: keyFrame };
      },
      process: function (slot, task) {
        var cfg = slot.config;
        var frameSlot = task.frameSlot;
        if (frameSlot.codedWidth !== cfg.width ||
            frameSlot.codedHeight !== cfg.height) {
          return domError("EncodingError",
            "VideoEncoder.encode: frame size " +
            frameSlot.codedWidth + "x" +
            frameSlot.codedHeight +
            " does not match the configured " +
            cfg.width + "x" + cfg.height);
        }
        var i420 = frameToI420(frameSlot);
        var answer = hostCall("encEncode", {
          id: slot.hostId,
          i420B64: b64EncodeBytes(
            i420 instanceof Uint8Array &&
            i420.byteOffset === 0 &&
            i420.length === i420.buffer.byteLength
              ? i420 : new Uint8Array(i420)),
          keyFrame: task.keyFrame
        });
        if (!answer.ok) {
          return domError("EncodingError",
            "VideoEncoder.encode: " + answer.error);
        }
        var annexb = b64DecodeBytes(answer.dataB64);
        var data = annexb;
        var description = null;
        if (cfg.avcFormat === "avc") {
          var converted = annexbToAvc(annexb);
          data = converted.data;
          description = converted.description;
        }
        var chunk = new EncodedVideoChunkIface.ctor({
          type: answer.keyframe ? "key" : "delta",
          timestamp: frameSlot.timestamp,
          duration: frameSlot.duration === null
            ? undefined : frameSlot.duration,
          data: data
        });
        var metadata = {};
        if (!slot.sentMetadata || description) {
          var decoderConfig = { codec: cfg.codec,
            codedWidth: cfg.width,
            codedHeight: cfg.height };
          if (cfg.displayWidth !== undefined) {
            decoderConfig.displayAspectWidth =
              cfg.displayWidth;
          }
          if (cfg.displayHeight !== undefined) {
            decoderConfig.displayAspectHeight =
              cfg.displayHeight;
          }
          if (description) {
            decoderConfig.description =
              description.buffer.slice(
                description.byteOffset,
                description.byteOffset +
                  description.byteLength);
          }
          metadata.decoderConfig = decoderConfig;
          slot.sentMetadata = true;
        }
        slot.output(chunk, metadata);
        return null;
      }
    });
  var VideoDecoderIface = codecInterface(
    "VideoDecoder", "videoDecoder",
    videoDecoderConfig, {
      configure: function (slot, cfg) {
        if (cfg.description) {
          slot.avcC = parseAvcC(cfg.description);
          if (!slot.avcC) {
            return domError("NotSupportedError",
              "VideoDecoder.configure: description " +
              "is not a valid avcC record");
          }
        }
        var answer = hostCall("decConfigure",
          { id: slot.hostId });
        return answer.ok ? null
          : domError("NotSupportedError",
              "VideoDecoder.configure: " +
              answer.error);
      },
      checkInput: function (slot, chunk) {
        var chunkSlot = chunk &&
          EncodedVideoChunkIface.slots.get(chunk);
        if (!chunkSlot) {
          throw new TypeError("VideoDecoder.decode: " +
            "parameter 1 is not an " +
            "EncodedVideoChunk.");
        }
        return { chunk: chunk,
          chunkSlot: chunkSlot };
      },
      process: function (slot, task) {
        var chunkSlot = task.chunkSlot;
        if (slot.needKey &&
            chunkSlot.type !== "key") {
          return domError("EncodingError",
            "VideoDecoder.decode: a key chunk is " +
            "required first");
        }
        var annexb = chunkSlot.data;
        if (slot.avcC) {
          annexb = avcToAnnexb(chunkSlot.data,
            slot.avcC, chunkSlot.type === "key");
          if (!annexb) {
            return domError("EncodingError",
              "VideoDecoder.decode: malformed " +
              "length-prefixed chunk");
          }
        }
        slot.timestamps.push({
          timestamp: chunkSlot.timestamp,
          duration: chunkSlot.duration });
        var answer = hostCall("decDecode", {
          id: slot.hostId,
          dataB64: b64EncodeBytes(annexb)
        });
        if (!answer.ok) {
          return domError("EncodingError",
            "VideoDecoder.decode: " + answer.error +
            " (" + chunkSlot.type + " chunk, " +
            annexb.length + " bytes)");
        }
        slot.needKey = false;
        emitDecodedFrames(slot, answer.frames);
        return null;
      },
      flushDrain: function (slot) {
        var answer = hostCall("decFlush",
          { id: slot.hostId });
        if (!answer.ok) {
          return domError("EncodingError",
            "VideoDecoder.flush: " + answer.error);
        }
        emitDecodedFrames(slot, answer.frames);
        slot.needKey = true;
        slot.timestamps = [];
        return null;
      }
    });
  function emitDecodedFrames(slot, frames) {
    (frames || []).forEach(function (frame) {
      var stamp = slot.timestamps.length
        ? slot.timestamps.shift()
        : { timestamp: 0, duration: null };
      var cfg = slot.config || {};
      var colorSpace = cfg.colorSpace || {
        primaries: "bt709", transfer: "bt709",
        matrix: "bt709", fullRange: false };
      var videoFrame = new G.VideoFrame(
        packI420(frame), {
          format: "I420",
          codedWidth: frame.width,
          codedHeight: frame.height,
          displayWidth: cfg.displayAspectWidth ||
            frame.width,
          displayHeight: cfg.displayAspectHeight ||
            frame.height,
          timestamp: stamp.timestamp,
          duration: stamp.duration === null
            ? undefined : stamp.duration,
          colorSpace: colorSpace
        });
      slot.output(videoFrame);
    });
  }

  // ---------- PCM audio ----------
  var PCM_FORMAT = { "pcm-u8": "u8", "pcm-s16": "s16",
    "pcm-s24": "s24", "pcm-s32": "s32",
    "pcm-f32": "f32" };
  var SAMPLE_BYTES = { u8: 1, s16: 2, s24: 3,
    s32: 4, f32: 4 };
  function readSample(data, format, offset) {
    // Returns a float in [-1, 1].
    if (format === "u8") {
      return (data[offset] - 128) / 128;
    }
    if (format === "s16") {
      var v16 = data[offset] |
        (data[offset + 1] << 8);
      if (v16 >= 32768) v16 -= 65536;
      return v16 / 32768;
    }
    if (format === "s24") {
      var v24 = data[offset] |
        (data[offset + 1] << 8) |
        (data[offset + 2] << 16);
      if (v24 >= 8388608) v24 -= 16777216;
      return v24 / 8388608;
    }
    if (format === "s32") {
      var v32 = data[offset] |
        (data[offset + 1] << 8) |
        (data[offset + 2] << 16) |
        (data[offset + 3] << 24);
      return v32 / 2147483648;
    }
    var view = new DataView(data.buffer,
      data.byteOffset + offset, 4);
    return view.getFloat32(0, true);
  }
  function writeSample(out, format, offset, value) {
    var clamped = Math.max(-1, Math.min(1, value));
    if (format === "u8") {
      out[offset] = Math.round(clamped * 127) + 128;
      return;
    }
    if (format === "f32") {
      new DataView(out.buffer,
        out.byteOffset + offset, 4)
        .setFloat32(0, value, true);
      return;
    }
    var scale = format === "s16" ? 32767
      : format === "s24" ? 8388607 : 2147483647;
    var v = Math.round(clamped * scale);
    var bytes = SAMPLE_BYTES[format];
    for (var i = 0; i < bytes; i++) {
      out[offset + i] = (v >> (8 * i)) & 255;
    }
  }
  function audioSampleAt(slot, frame, channel) {
    var base = slot.format.replace("-planar", "");
    var planar = slot.format.indexOf("-planar") > 0;
    var bps = SAMPLE_BYTES[base];
    var index = planar
      ? channel * slot.numberOfFrames + frame
      : frame * slot.numberOfChannels + channel;
    return readSample(slot.data, base, index * bps);
  }
  var AudioEncoderIface = codecInterface(
    "AudioEncoder", "audioEncoder",
    function (config) {
      return audioConfig(config, "AudioEncoder",
        true);
    }, {
      configure: function () { return null; },
      checkInput: function (slot, data) {
        var dataSlot = data && audioDataSlots &&
          audioDataSlots.get(data);
        if (!dataSlot) {
          throw new TypeError("AudioEncoder.encode: " +
            "parameter 1 is not an AudioData.");
        }
        if (dataSlot.closed) {
          throw domError("InvalidStateError",
            "AudioEncoder.encode: the data is " +
            "closed");
        }
        return { data: data, dataSlot: dataSlot };
      },
      process: function (slot, task) {
        var cfg = slot.config;
        var dataSlot = task.dataSlot;
        if (dataSlot.sampleRate !== cfg.sampleRate ||
            dataSlot.numberOfChannels !==
              cfg.numberOfChannels) {
          return domError("EncodingError",
            "AudioEncoder.encode: sampleRate/" +
            "numberOfChannels do not match the " +
            "configured values");
        }
        var format = PCM_FORMAT[cfg.codec];
        var bps = SAMPLE_BYTES[format];
        var frames = dataSlot.numberOfFrames;
        var channels = dataSlot.numberOfChannels;
        var out = new Uint8Array(
          frames * channels * bps);
        for (var f = 0; f < frames; f++) {
          for (var c = 0; c < channels; c++) {
            writeSample(out, format,
              (f * channels + c) * bps,
              audioSampleAt(dataSlot, f, c));
          }
        }
        var chunk = new EncodedAudioChunkIface.ctor({
          type: "key",
          timestamp: dataSlot.timestamp,
          duration: Math.round(frames * 1000000 /
            cfg.sampleRate),
          data: out
        });
        var metadata = {};
        if (!slot.sentMetadata) {
          metadata.decoderConfig = {
            codec: cfg.codec,
            sampleRate: cfg.sampleRate,
            numberOfChannels: cfg.numberOfChannels };
          slot.sentMetadata = true;
        }
        slot.output(chunk, metadata);
        return null;
      }
    });
  var AudioDecoderIface = codecInterface(
    "AudioDecoder", "audioDecoder",
    function (config) {
      return audioConfig(config, "AudioDecoder",
        false);
    }, {
      configure: function () { return null; },
      checkInput: function (slot, chunk) {
        var chunkSlot = chunk &&
          EncodedAudioChunkIface.slots.get(chunk);
        if (!chunkSlot) {
          throw new TypeError("AudioDecoder.decode: " +
            "parameter 1 is not an " +
            "EncodedAudioChunk.");
        }
        return { chunk: chunk,
          chunkSlot: chunkSlot };
      },
      process: function (slot, task) {
        var cfg = slot.config;
        var format = PCM_FORMAT[cfg.codec];
        var bps = SAMPLE_BYTES[format];
        var channels = cfg.numberOfChannels;
        var data = task.chunkSlot.data;
        var frameBytes = channels * bps;
        if (data.length % frameBytes !== 0) {
          return domError("EncodingError",
            "AudioDecoder.decode: chunk byteLength " +
            "is not a whole number of frames");
        }
        var frames = data.length / frameBytes;
        // s24 has no AudioSampleFormat; widen to s32.
        var outFormat = format === "s24" ? "s32"
          : format;
        var outBps = SAMPLE_BYTES[outFormat];
        var out = new Uint8Array(
          frames * channels * outBps);
        for (var i = 0; i < frames * channels; i++) {
          writeSample(out, outFormat, i * outBps,
            readSample(data, format, i * bps));
        }
        var audio = new G.AudioData({
          format: outFormat,
          sampleRate: cfg.sampleRate,
          numberOfFrames: frames,
          numberOfChannels: channels,
          timestamp: task.chunkSlot.timestamp,
          data: out
        });
        slot.output(audio);
        return null;
      }
    });
  void VideoEncoderIface; void VideoDecoderIface;
  void AudioEncoderIface; void AudioDecoderIface;
  // === WEBCODECS SPLIT 2 (build.rs splits here) ===

  // ---------- GIF (animated image, real) ----------
  function gifLzw(data, minCodeSize, expected) {
    var out = new Uint8Array(expected);
    var outPos = 0;
    var clear = 1 << minCodeSize;
    var eoi = clear + 1;
    var codeSize, table, nextCode, prev;
    function resetTable() {
      table = [];
      for (var i = 0; i < clear; i++) table.push([i]);
      table.push(null); // clear
      table.push(null); // eoi
      nextCode = eoi + 1;
      codeSize = minCodeSize + 1;
      prev = null;
    }
    resetTable();
    var bitPos = 0;
    var totalBits = data.length * 8;
    while (bitPos + codeSize <= totalBits &&
           outPos < expected) {
      var code = 0;
      for (var b = 0; b < codeSize; b++) {
        var at = bitPos + b;
        code |= ((data[at >> 3] >> (at & 7)) & 1) << b;
      }
      bitPos += codeSize;
      if (code === clear) { resetTable(); continue; }
      if (code === eoi) break;
      var entry;
      if (code < table.length && table[code]) {
        entry = table[code];
      } else if (code === nextCode && prev) {
        entry = prev.concat([prev[0]]);
      } else {
        break; // corrupt stream: stop honestly
      }
      for (var j = 0; j < entry.length &&
           outPos < expected; j++) {
        out[outPos++] = entry[j];
      }
      if (prev) {
        table[nextCode++] = prev.concat([entry[0]]);
        if (nextCode > (1 << codeSize) &&
            codeSize < 12) {
          codeSize++;
        }
      }
      prev = entry;
    }
    return out;
  }
  function parseGif(bytes) {
    // Returns {width,height,frames:[{data:RGBA,
    // durationUs}], repetitionCount} or null.
    if (bytes.length < 13 ||
        bytes[0] !== 71 || bytes[1] !== 73 ||
        bytes[2] !== 70) {
      return null;
    }
    var width = bytes[6] | (bytes[7] << 8);
    var height = bytes[8] | (bytes[9] << 8);
    var packed = bytes[10];
    var pos = 13;
    var gctAt = -1;
    if (packed & 128) {
      var gctSize = 3 * (1 << ((packed & 7) + 1));
      gctAt = pos;
      pos += gctSize;
    }
    var canvas = new Uint8ClampedArray(
      width * height * 4);
    var frames = [];
    var repetitionCount = 1;
    var gce = { delay: 0, disposal: 0,
      transIndex: -1 };
    var savedCanvas = null;
    var prevRect = null, prevDisposal = 0;
    while (pos < bytes.length) {
      var marker = bytes[pos++];
      if (marker === 59) break; // trailer
      if (marker === 33) { // extension
        var label = bytes[pos++];
        if (label === 249) { // graphic control
          var blockSize = bytes[pos++];
          var gcePacked = bytes[pos];
          gce = {
            disposal: (gcePacked >> 2) & 7,
            delay: bytes[pos + 1] |
              (bytes[pos + 2] << 8),
            transIndex: (gcePacked & 1)
              ? bytes[pos + 3] : -1
          };
          pos += blockSize;
          pos++; // terminator
        } else if (label === 255) { // application
          var appSize = bytes[pos++];
          var app = "";
          for (var a = 0; a < appSize; a++) {
            app += String.fromCharCode(bytes[pos + a]);
          }
          pos += appSize;
          var sub = bytes[pos++];
          if (app.indexOf("NETSCAPE") === 0 &&
              sub >= 3 && bytes[pos] === 1) {
            var loops = bytes[pos + 1] |
              (bytes[pos + 2] << 8);
            repetitionCount = loops === 0
              ? Infinity : loops + 1;
          }
          pos += sub;
          while (bytes[pos] !== 0) {
            pos += bytes[pos] + 1;
          }
          pos++;
        } else {
          while (pos < bytes.length &&
                 bytes[pos] !== 0) {
            pos += bytes[pos] + 1;
          }
          pos++;
        }
        continue;
      }
      if (marker !== 44) return null; // image sep
      var left = bytes[pos] | (bytes[pos + 1] << 8);
      var top = bytes[pos + 2] |
        (bytes[pos + 3] << 8);
      var w = bytes[pos + 4] | (bytes[pos + 5] << 8);
      var h = bytes[pos + 6] | (bytes[pos + 7] << 8);
      var iPacked = bytes[pos + 8];
      pos += 9;
      var tableAt = gctAt;
      if (iPacked & 128) {
        var lctSize = 3 * (1 << ((iPacked & 7) + 1));
        tableAt = pos;
        pos += lctSize;
      }
      var interlaced = !!(iPacked & 64);
      var minCode = bytes[pos++];
      var compBytes = new Uint8Array(bytes.length);
      var compLen = 0;
      var chunkLen = 0;
      var cb = 0;
      while (pos < bytes.length && bytes[pos] !== 0) {
        chunkLen = bytes[pos];
        pos = pos + 1;
        cb = 0;
        while (cb < chunkLen) {
          compBytes[compLen] = bytes[pos + cb];
          compLen = compLen + 1;
          cb = cb + 1;
        }
        pos = pos + chunkLen;
      }
      pos++; // terminator
      compBytes = compBytes.subarray(0, compLen);
      var indices = gifLzw(compBytes, minCode, w * h);
      // Apply previous frame disposal.
      if (prevRect && prevDisposal === 2) {
        for (var dy = 0; dy < prevRect.h; dy++) {
          for (var dx = 0; dx < prevRect.w; dx++) {
            var ci = ((prevRect.top + dy) * width +
              prevRect.left + dx) * 4;
            canvas[ci + 3] = 0;
          }
        }
      } else if (prevRect && prevDisposal === 3 &&
                 savedCanvas) {
        for (var si = 0; si < canvas.length; si++) {
          canvas[si] = savedCanvas[si];
        }
      }
      if (gce.disposal === 3) {
        savedCanvas = new Uint8ClampedArray(canvas);
      }
      var rowOrder = [];
      var r;
      if (interlaced) {
        var starts = [0, 4, 2, 1];
        var steps = [8, 8, 4, 2];
        for (var pass = 0; pass < 4; pass++) {
          for (r = starts[pass]; r < h;
               r += steps[pass]) {
            rowOrder.push(r);
          }
        }
      } else {
        for (r = 0; r < h; r++) rowOrder.push(r);
      }
      for (var srcY = 0; srcY < h; srcY++) {
        var dstY = top + rowOrder[srcY];
        if (dstY >= height) continue;
        for (var x = 0; x < w; x++) {
          var index = indices[srcY * w + x];
          if (index === gce.transIndex) continue;
          var dstX = left + x;
          if (dstX >= width || tableAt < 0) continue;
          var di = (dstY * width + dstX) * 4;
          canvas[di] = bytes[tableAt + index * 3];
          canvas[di + 1] =
            bytes[tableAt + index * 3 + 1];
          canvas[di + 2] =
            bytes[tableAt + index * 3 + 2];
          canvas[di + 3] = 255;
        }
      }
      frames.push({
        data: new Uint8ClampedArray(canvas),
        durationUs: Math.max(gce.delay, 2) * 10000
      });
      prevRect = { left: left, top: top, w: w, h: h };
      prevDisposal = gce.disposal;
      gce = { delay: 0, disposal: 0, transIndex: -1 };
    }
    if (!frames.length) return null;
    return { width: width, height: height,
      frames: frames,
      repetitionCount: repetitionCount };
  }
  function apngInfo(bytes) {
    // acTL chunk: animated PNG frame count, or null.
    var pos = 8;
    while (pos + 8 <= bytes.length) {
      var length = ((bytes[pos] << 24) |
        (bytes[pos + 1] << 16) |
        (bytes[pos + 2] << 8) |
        bytes[pos + 3]) >>> 0;
      var type = String.fromCharCode(bytes[pos + 4],
        bytes[pos + 5], bytes[pos + 6],
        bytes[pos + 7]);
      if (type === "acTL" && length >= 8) {
        var numFrames = ((bytes[pos + 8] << 24) |
          (bytes[pos + 9] << 16) |
          (bytes[pos + 10] << 8) |
          bytes[pos + 11]) >>> 0;
        var numPlays = ((bytes[pos + 12] << 24) |
          (bytes[pos + 13] << 16) |
          (bytes[pos + 14] << 8) |
          bytes[pos + 15]) >>> 0;
        return { frameCount: numFrames,
          repetitionCount: numPlays === 0
            ? Infinity : numPlays };
      }
      if (type === "IDAT" || type === "IEND") break;
      pos += length + 12;
    }
    return null;
  }

  // ---------- ImageDecoder ----------
  var IMAGE_TYPES = ["image/png", "image/bmp",
    "image/x-ms-bmp", "image/gif"];
  var imageTrackSlots = new WeakMap();
  var imageTrackSlot = slotGetter(imageTrackSlots,
    "ImageTrack");
  var ImageTrackProto = Object.create(
    Object.prototype);
  var ImageTrackCtor = illegalCtor("ImageTrack",
    ImageTrackProto);
  fixHasInstance(ImageTrackCtor);
  ["animated", "frameCount", "repetitionCount",
   "selected"].forEach(function (field) {
    defGetter(ImageTrackProto, field, function () {
      return imageTrackSlot(this, field)[field];
    });
  });
  defGlobal("ImageTrack", ImageTrackCtor);
  var imageTrackListSlots = new WeakMap();
  var imageTrackListSlot = slotGetter(
    imageTrackListSlots, "ImageTrackList");
  var ImageTrackListProto = Object.create(
    EventTargetProto);
  var ImageTrackListCtor = illegalCtor(
    "ImageTrackList", ImageTrackListProto);
  chainCtor(ImageTrackListCtor, G.EventTarget);
  defEventMethods(ImageTrackListProto,
    "ImageTrackList", imageTrackListSlot);
  defGetter(ImageTrackListProto, "length",
    function () {
      return imageTrackListSlot(this, "length")
        .tracks.length;
    });
  defGetter(ImageTrackListProto, "selectedIndex",
    function () {
      return imageTrackListSlot(this,
        "selectedIndex").tracks.length ? 0 : -1;
    });
  defGetter(ImageTrackListProto, "selectedTrack",
    function () {
      var tracks = imageTrackListSlot(this,
        "selectedTrack").tracks;
      return tracks.length ? tracks[0] : null;
    });
  defGetter(ImageTrackListProto, "ready",
    function () {
      return imageTrackListSlot(this, "ready").ready;
    });
  defHandler(ImageTrackListProto,
    imageTrackListSlot, "onchange");
  defGlobal("ImageTrackList", ImageTrackListCtor);

  var imageDecoderSlots = new WeakMap();
  var imageDecoderSlot = slotGetter(
    imageDecoderSlots, "ImageDecoder");
  var ImageDecoderProto = Object.create(
    Object.prototype);
  function normalizeImageType(type) {
    return domString(type).toLowerCase()
      .split(";")[0].trim();
  }
  var ImageDecoderCtor = function (init) {
    requireNew(this, ImageDecoderCtor,
      "ImageDecoder");
    var dict = reqDict(init, "ImageDecoder",
      "constructor");
    var type = normalizeImageType(
      reqField(dict, "type", "ImageDecoder"));
    if (IMAGE_TYPES.indexOf(type) < 0) {
      throw domError("NotSupportedError",
        "ImageDecoder: type '" + type +
        "' is not supported by this host");
    }
    var data = reqField(dict, "data",
      "ImageDecoder");
    enumField(dict, "colorSpaceConversion",
      ["none", "default"], "default",
      "ImageDecoder");
    var slot = {
      self: this, type: type, closed: false,
      preferAnimation: boolField(dict,
        "preferAnimation", false),
      desiredWidth: ulongField(dict, "desiredWidth",
        undefined, "ImageDecoder"),
      desiredHeight: ulongField(dict,
        "desiredHeight", undefined, "ImageDecoder"),
      frames: null, width: 0, height: 0,
      animated: false, frameCount: 0,
      repetitionCount: 1, apng: null,
      parseError: null, tracks: null,
      trackListSlot: null
    };
    var trackList = Object.create(
      ImageTrackListProto);
    var readyResolve;
    var ready = new Promise(function (resolve) {
      readyResolve = resolve;
    });
    slot.trackListSlot = newSlot({ tracks: [],
      ready: ready, readyResolve: readyResolve });
    imageTrackListSlots.set(trackList,
      slot.trackListSlot);
    slot.tracks = trackList;
    slot.completeResolve = null;
    slot.completeReject = null;
    slot.complete = new Promise(function (resolve,
                                          reject) {
      slot.completeResolve = resolve;
      slot.completeReject = reject;
    });
    // Avoid unhandled-rejection noise when nobody
    // awaits complete; awaiting still sees it.
    slot.complete.catch(function () {});
    imageDecoderSlots.set(this, slot);
    trackLive(slot);
    var bytesPromise;
    var direct = bytesOf(data);
    if (direct) {
      bytesPromise = Promise.resolve(
        new Uint8Array(direct));
    } else if (data && typeof data.getReader ===
               "function") {
      bytesPromise = readAllStream(data);
    } else {
      throw new TypeError("Failed to construct " +
        "'ImageDecoder': member data is not a " +
        "BufferSource or ReadableStream.");
    }
    slot.parsed = bytesPromise.then(function (bytes) {
      return parseImage(slot, bytes);
    }).then(function () {
      slot.completeResolve(undefined);
    }, function (error) {
      slot.parseError = error;
      slot.completeReject(error);
      slot.trackListSlot.readyResolve(undefined);
      throw error;
    });
    slot.parsed.catch(function () {});
    return this;
  };
  function readAllStream(stream) {
    var reader = stream.getReader();
    var chunks = [];
    var total = 0;
    function step() {
      return reader.read().then(function (result) {
        if (result.done) {
          var out = new Uint8Array(total);
          var offset = 0;
          chunks.forEach(function (chunk) {
            out.set(chunk, offset);
            offset += chunk.length;
          });
          return out;
        }
        var bytes = bytesOf(result.value);
        if (bytes) {
          chunks.push(new Uint8Array(bytes));
          total += bytes.length;
        }
        return step();
      });
    }
    return step();
  }
  function parseImage(slot, bytes) {
    function finish(width, height, frames, animated,
                    frameCount, repetitionCount) {
      slot.width = width;
      slot.height = height;
      slot.frames = frames;
      slot.animated = animated;
      slot.frameCount = frameCount;
      slot.repetitionCount = repetitionCount;
      var track = Object.create(ImageTrackProto);
      imageTrackSlots.set(track, {
        animated: animated,
        frameCount: frameCount,
        repetitionCount: repetitionCount,
        selected: true });
      slot.trackListSlot.tracks = [track];
      try {
        Object.defineProperty(slot.tracks, "0", {
          value: track, enumerable: true,
          configurable: true });
      } catch (e) {}
      slot.trackListSlot.readyResolve(undefined);
      var ev;
      try { ev = new G.Event("change"); }
      catch (e) { ev = { type: "change" }; }
      fireEvent(slot.tracks, slot.trackListSlot, ev);
    }
    if (slot.type === "image/gif") {
      var gif = parseGif(bytes);
      if (!gif) {
        throw domError("EncodingError",
          "ImageDecoder: the data is not a " +
          "decodable GIF");
      }
      var timestamp = 0;
      var gifFrames = gif.frames.map(
        function (frame) {
          var at = timestamp;
          timestamp += frame.durationUs;
          return { data: frame.data,
            timestamp: at,
            duration: frame.durationUs };
        });
      finish(gif.width, gif.height, gifFrames,
        gif.frames.length > 1, gif.frames.length,
        gif.repetitionCount);
      return Promise.resolve(undefined);
    }
    var isPng = bytes.length > 8 && bytes[0] === 137;
    var isBmp = bytes.length > 2 && bytes[0] === 66 &&
      bytes[1] === 77;
    if ((slot.type === "image/png" && !isPng) ||
        (slot.type !== "image/png" && !isBmp)) {
      throw domError("EncodingError",
        "ImageDecoder: the data does not match " +
        "type '" + slot.type + "'");
    }
    if (isPng) slot.apng = apngInfo(bytes);
    return decodeImageBytes(bytes).then(
      function (pixels) {
        var animated = !!(slot.apng &&
          slot.apng.frameCount > 1);
        finish(pixels.width, pixels.height,
          [{ data: pixels.data, timestamp: 0,
             duration: null }],
          animated,
          animated ? slot.apng.frameCount : 1,
          animated ? slot.apng.repetitionCount : 1);
      }, function (error) {
        throw domError("EncodingError",
          "ImageDecoder: " + error.message);
      });
  }
  finishCtor(ImageDecoderCtor, "ImageDecoder", 1,
    ImageDecoderProto);
  fixHasInstance(ImageDecoderCtor);
  defGetter(ImageDecoderProto, "type", function () {
    return imageDecoderSlot(this, "type").type;
  });
  defGetter(ImageDecoderProto, "complete",
    function () {
      return imageDecoderSlot(this, "complete")
        .complete;
    });
  defGetter(ImageDecoderProto, "tracks",
    function () {
      return imageDecoderSlot(this, "tracks")
        .tracks;
    });
  defMethod(ImageDecoderProto, "decode",
    function (options) {
      var slot = imageDecoderSlot(this, "decode");
      if (slot.closed) {
        return Promise.reject(domError(
          "InvalidStateError",
          "ImageDecoder.decode: the decoder is " +
          "closed"));
      }
      var dict = options || {};
      var frameIndex = ulongField(dict, "frameIndex",
        0, "ImageDecoder");
      boolField(dict, "completeFramesOnly", true);
      return slot.parsed.then(function () {
        if (slot.closed) {
          throw domError("InvalidStateError",
            "ImageDecoder.decode: the decoder is " +
            "closed");
        }
        if (frameIndex >= slot.frameCount) {
          throw new RangeError(
            "ImageDecoder.decode: frameIndex " +
            frameIndex + " is out of range");
        }
        if (frameIndex >= slot.frames.length) {
          // APNG default image only (stated partial).
          throw domError("NotSupportedError",
            "ImageDecoder.decode: APNG frames " +
            "beyond the default image are not " +
            "supported by this host");
        }
        var frame = slot.frames[frameIndex];
        var width = slot.width;
        var height = slot.height;
        var data = frame.data;
        if (slot.desiredWidth || slot.desiredHeight) {
          var outW = slot.desiredWidth || width;
          var outH = slot.desiredHeight || height;
          var scaled = new Uint8ClampedArray(
            outW * outH * 4);
          for (var y = 0; y < outH; y++) {
            for (var x = 0; x < outW; x++) {
              var si = (Math.floor(y * height /
                  outH) * width +
                Math.floor(x * width / outW)) * 4;
              var di = (y * outW + x) * 4;
              scaled[di] = data[si];
              scaled[di + 1] = data[si + 1];
              scaled[di + 2] = data[si + 2];
              scaled[di + 3] = data[si + 3];
            }
          }
          data = scaled;
          width = outW;
          height = outH;
        }
        var videoFrame = new G.VideoFrame(
          new Uint8Array(data), {
            format: "RGBA",
            codedWidth: width, codedHeight: height,
            timestamp: frame.timestamp,
            duration: frame.duration === null
              ? undefined : frame.duration,
            colorSpace: { primaries: "bt709",
              transfer: "iec61966-2-1",
              matrix: "rgb", fullRange: true }
          });
        return { image: videoFrame, complete: true };
      });
    }, 0);
  defMethod(ImageDecoderProto, "reset",
    function () {
      var slot = imageDecoderSlot(this, "reset");
      if (slot.closed) {
        throw domError("InvalidStateError",
          "ImageDecoder.reset: the decoder is " +
          "closed");
      }
      return undefined;
    }, 0);
  defMethod(ImageDecoderProto, "close",
    function () {
      var slot = imageDecoderSlot(this, "close");
      slot.closed = true;
      return undefined;
    }, 0);
  var isTypeSupported = function (type) {
    if (typeof type !== "string") {
      return Promise.reject(new TypeError(
        "ImageDecoder.isTypeSupported: parameter " +
        "1 is not a string."));
    }
    return Promise.resolve(IMAGE_TYPES.indexOf(
      normalizeImageType(type)) >= 0);
  };
  try {
    Object.defineProperty(isTypeSupported, "name",
      { value: "isTypeSupported" });
    Object.defineProperty(isTypeSupported, "length",
      { value: 1 });
  } catch (e) {}
  Object.defineProperty(ImageDecoderCtor,
    "isTypeSupported", { value: isTypeSupported,
      writable: true, enumerable: true,
      configurable: true });
  defGlobal("ImageDecoder", ImageDecoderCtor);

  // ---------- VideoFrame / AudioData depth ----------
  // Over the R16 buffers: codedRect/visibleRect are
  // DOMRectReadOnly, colorSpace is a VideoColorSpace,
  // copyTo converts formats and honours rect.
  function frameSlotOf(obj, member) {
    var slot = obj && sharedSlots.videoFrameSlots &&
      sharedSlots.videoFrameSlots.get(obj);
    if (!slot) throw brandError("VideoFrame",
      member);
    return slot;
  }
  function rectOf(x, y, width, height) {
    return new G.DOMRectReadOnly(x, y, width,
      height);
  }
  if (typeof G.VideoFrame === "function") {
    var vfProto = G.VideoFrame.prototype;
    defGetter(vfProto, "codedRect", function () {
      var slot = frameSlotOf(this, "codedRect");
      if (slot.closed) return null;
      return rectOf(0, 0, slot.codedWidth,
        slot.codedHeight);
    });
    defGetter(vfProto, "visibleRect", function () {
      var slot = frameSlotOf(this, "visibleRect");
      if (slot.closed) return null;
      var rect = slot.visibleRect || {
        x: 0, y: 0, width: slot.codedWidth,
        height: slot.codedHeight };
      return rectOf(rect.x, rect.y, rect.width,
        rect.height);
    });
    defGetter(vfProto, "colorSpace", function () {
      var slot = frameSlotOf(this, "colorSpace");
      if (!slot.colorSpaceInstance) {
        slot.colorSpaceInstance = makeColorSpace(
          slot.colorSpace || {});
      }
      return slot.colorSpaceInstance;
    });
    var VIDEO_FORMATS = ["I420", "I420A", "I422",
      "I444", "NV12", "RGBA", "RGBX", "BGRA",
      "BGRX"];
    function copyRect(slot, options) {
      var rect = options && options.rect;
      if (!rect) {
        return { x: 0, y: 0,
          width: slot.codedWidth,
          height: slot.codedHeight };
      }
      var out = {
        x: Math.trunc(Number(rect.x) || 0),
        y: Math.trunc(Number(rect.y) || 0),
        width: Math.trunc(Number(rect.width)),
        height: Math.trunc(Number(rect.height))
      };
      if (!(out.width > 0) || !(out.height > 0) ||
          out.x < 0 || out.y < 0 ||
          out.x + out.width > slot.codedWidth ||
          out.y + out.height > slot.codedHeight) {
        throw new TypeError("VideoFrame: rect is " +
          "outside the frame.");
      }
      return out;
    }
    defMethod(vfProto, "allocationSize",
      function (options) {
        var slot = frameSlotOf(this,
          "allocationSize");
        if (slot.closed) {
          throw domError("InvalidStateError",
            "VideoFrame.allocationSize: the frame " +
            "is closed");
        }
        var format = options && options.format !==
            undefined
          ? enumField(options, "format",
              VIDEO_FORMATS, slot.format,
              "VideoFrame")
          : slot.format;
        var rect = copyRect(slot, options);
        return framePlaneSizes(format, rect.width,
          rect.height).reduce(function (a, b) {
            return a + b;
          }, 0);
      }, 0);
    defMethod(vfProto, "copyTo",
      function (destination, options) {
        var slot;
        try {
          slot = frameSlotOf(this, "copyTo");
        } catch (e) {
          return Promise.reject(e);
        }
        if (slot.closed) {
          return Promise.reject(domError(
            "InvalidStateError",
            "VideoFrame.copyTo: the frame is " +
            "closed"));
        }
        var dest = bytesOf(destination);
        if (!dest) {
          return Promise.reject(new TypeError(
            "VideoFrame.copyTo: parameter 1 is " +
            "not a BufferSource"));
        }
        var format;
        var rect;
        try {
          format = options && options.format !==
              undefined
            ? enumField(options, "format",
                VIDEO_FORMATS, slot.format,
                "VideoFrame")
            : slot.format;
          rect = copyRect(slot, options);
        } catch (e2) {
          return Promise.reject(e2);
        }
        var source = null;
        var fullRect = rect.x === 0 && rect.y === 0 &&
          rect.width === slot.codedWidth &&
          rect.height === slot.codedHeight;
        if (format === slot.format && fullRect) {
          var sizes0 = framePlaneSizes(format,
            rect.width, rect.height);
          var total0 = sizes0.reduce(
            function (a, b) { return a + b; }, 0);
          source = slot.data.subarray(0, total0);
        } else {
          // Convert through RGBA (frameRgba does the
          // YUV->RGB matrix), crop, then pack target.
          var rgba = frameRgba(slot);
          var cropped = new Uint8ClampedArray(
            rect.width * rect.height * 4);
          for (var y = 0; y < rect.height; y++) {
            var srcAt = ((rect.y + y) *
              slot.codedWidth + rect.x) * 4;
            cropped.set(rgba.subarray(srcAt,
              srcAt + rect.width * 4),
              y * rect.width * 4);
          }
          if (format === "RGBA" ||
              format === "RGBX") {
            source = new Uint8Array(cropped);
            if (format === "RGBX") {
              for (var i = 3; i < source.length;
                   i += 4) {
                source[i] = 255;
              }
            }
          } else if (format === "BGRA" ||
                     format === "BGRX") {
            source = new Uint8Array(cropped.length);
            for (var j = 0;
                 j < rect.width * rect.height; j++) {
              source[j * 4] = cropped[j * 4 + 2];
              source[j * 4 + 1] = cropped[j * 4 + 1];
              source[j * 4 + 2] = cropped[j * 4];
              source[j * 4 + 3] = format === "BGRX"
                ? 255 : cropped[j * 4 + 3];
            }
          } else {
            var fakeSlot = { format: "RGBA",
              codedWidth: rect.width,
              codedHeight: rect.height,
              data: new Uint8Array(cropped) };
            var i420 = frameToI420(fakeSlot);
            if (format === "I420") {
              source = i420;
            } else if (format === "NV12") {
              var cw = Math.ceil(rect.width / 2);
              var ch = Math.ceil(rect.height / 2);
              var yLen = rect.width * rect.height;
              source = new Uint8Array(
                yLen + 2 * cw * ch);
              source.set(i420.subarray(0, yLen));
              for (var k = 0; k < cw * ch; k++) {
                source[yLen + k * 2] =
                  i420[yLen + k];
                source[yLen + k * 2 + 1] =
                  i420[yLen + cw * ch + k];
              }
            } else {
              return Promise.reject(domError(
                "NotSupportedError",
                "VideoFrame.copyTo: format " +
                "conversion to " + format +
                " is not supported"));
            }
          }
        }
        if (dest.length < source.length) {
          return Promise.reject(new TypeError(
            "VideoFrame.copyTo: destination is " +
            "too small"));
        }
        dest.set(source);
        var sizes = framePlaneSizes(format,
          rect.width, rect.height);
        var layout = [];
        var offset = 0;
        sizes.forEach(function (size, index) {
          var packed = format === "RGBA" ||
            format === "BGRA" || format === "RGBX" ||
            format === "BGRX";
          var stride = index === 0
            ? (packed ? rect.width * 4 : rect.width)
            : (format === "NV12"
                ? Math.ceil(rect.width / 2) * 2
                : format === "I444" ? rect.width
                : Math.ceil(rect.width / 2));
          layout.push({ offset: offset,
            stride: stride });
          offset += size;
        });
        return Promise.resolve(layout);
      }, 1);
  }
  if (typeof G.AudioData === "function" &&
      audioDataSlots) {
    var adProto = G.AudioData.prototype;
    var AUDIO_FORMATS = ["u8", "s16", "s32", "f32",
      "u8-planar", "s16-planar", "s32-planar",
      "f32-planar"];
    defMethod(adProto, "copyTo",
      function (destination, options) {
        var slot = audioDataSlots.get(this);
        if (!slot) {
          throw brandError("AudioData", "copyTo");
        }
        if (slot.closed) {
          throw domError("InvalidStateError",
            "AudioData.copyTo: the data is closed");
        }
        var dest = bytesOf(destination);
        if (!dest) {
          throw new TypeError("AudioData.copyTo: " +
            "parameter 1 is not a BufferSource");
        }
        var opts = options || {};
        var planeIndex = opts.planeIndex !==
            undefined
          ? Math.trunc(Number(opts.planeIndex)) : 0;
        var frameOffset = opts.frameOffset !==
            undefined
          ? Math.trunc(Number(opts.frameOffset)) : 0;
        var frameCount = opts.frameCount !==
            undefined
          ? Math.trunc(Number(opts.frameCount))
          : slot.numberOfFrames - frameOffset;
        var outFormat = opts.format !== undefined
          ? enumField(opts, "format", AUDIO_FORMATS,
              slot.format, "AudioData")
          : slot.format;
        if (planeIndex < 0 ||
            planeIndex >= slot.numberOfChannels ||
            frameOffset < 0 || frameCount < 0 ||
            frameOffset + frameCount >
              slot.numberOfFrames) {
          throw new RangeError("AudioData.copyTo: " +
            "planeIndex/frameOffset/frameCount " +
            "out of range");
        }
        if (outFormat === slot.format) {
          // R16 fast path semantics, kept identical.
          var base = slot.format.replace("-planar",
            "");
          var bps = SAMPLE_BYTES[base];
          var planar = slot.format
            .indexOf("-planar") > 0;
          var wanted = frameCount * bps;
          if (dest.length < wanted) {
            throw new TypeError("AudioData.copyTo: " +
              "destination is too small");
          }
          if (planar) {
            var start = planeIndex *
              slot.numberOfFrames * bps +
              frameOffset * bps;
            dest.set(slot.data.subarray(start,
              start + wanted));
          } else {
            for (var f = 0; f < frameCount; f++) {
              var srcAt = ((frameOffset + f) *
                slot.numberOfChannels + planeIndex) *
                bps;
              dest.set(slot.data.subarray(srcAt,
                srcAt + bps), f * bps);
            }
          }
          return undefined;
        }
        // Format conversion: one plane out (planar
        // target) or interleaved single channel.
        var outBase = outFormat.replace("-planar",
          "");
        var outBps = SAMPLE_BYTES[outBase];
        var wanted2 = frameCount * outBps;
        if (dest.length < wanted2) {
          throw new TypeError("AudioData.copyTo: " +
            "destination is too small");
        }
        var out = new Uint8Array(wanted2);
        for (var i = 0; i < frameCount; i++) {
          writeSample(out, outBase, i * outBps,
            audioSampleAt(slot, frameOffset + i,
              planeIndex));
        }
        dest.set(out);
        return undefined;
      }, 2);
  }

  // ---------- worker / SW shaping + reset ----------
  function applyWorkerShape(mode) {
    // WebCodecs + ImageDecoder are exposed in
    // workers and service workers too: nothing
    // leaves. (Closure-deopt workers keep page
    // globals, the documented bound.)
    void mode;
  }
  Object.defineProperty(G,
    "__plutoWebCodecsApplyWorker", {
      value: applyWorkerShape, writable: true,
      configurable: true
    });
  if (!isPage) applyWorkerShape(realmKind);
  Object.defineProperty(G, "__plutoResetWebCodecs",
    {
      value: function () {
        liveSlots.forEach(function (slot) {
          if (slot.hostId) {
            hostCall("close", { id: slot.hostId });
          }
          if (slot.state) slot.state = "closed";
          if (slot.queue) slot.queue = [];
          slot.closed = true;
        });
        liveSlots.length = 0;
      },
      writable: true, configurable: true
    });
  void deleteGlobals; void protoIncludes;
  void setTag;
})();

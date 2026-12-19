// WebRTC family (round R13, Erin 2026-12-18
// "continue to do rounds and rounds of js api's";
// ranking + audit in tok-js/docs/WEB-API-NEXT.md —
// RTCPeerConnection 66, MediaStream/Track depth from
// R11/R12).
//
// ONE implementation, run verbatim in both engines
// (the family precedent): QuickJS installs it after
// permissions_devices_family.js (bindings/api178.rs);
// tok-js evals it as prelude part 25 (build.rs), and
// the tok worker overlay re-invokes
// __plutoWebRtcApplyWorker (the whole family is
// Window-only).
//
// Probe first (2026-12-18, both engines identical):
// every RTC* name undefined (RTCPeerConnection,
// RTCSessionDescription, RTCIceCandidate,
// RTCDataChannel(+Event), RTCRtpSender/Receiver/
// Transceiver, RTCStatsReport, RTCCertificate,
// RTCError(+Event), RTCDTMFSender(+ToneChangeEvent),
// RTCIceTransport, RTCDtlsTransport,
// RTCSctpTransport, RTCPeerConnectionIce(Error)Event,
// RTCTrackEvent, RTCRtpScriptTransform, webkit/moz
// aliases); MediaStream/MediaStreamTrack present
// from R11 as a container with unreachable tracks.
// Host probe: Pluto has no ICE/DTLS/SRTP/SCTP stack
// anywhere (no webrtc/stun/dtls code in pluto-js or
// pluto-engine), and no camera/mic capture source
// (R12 getUserMedia rejects NotAllowedError).
//
// HONESTY RULE for this round: no fake connectivity.
// What is real here is a same-realm loopback: two
// RTCPeerConnections in the same realm exchange real
// generated SDP (offer/answer with m-lines, mids,
// ice-ufrag/pwd, fingerprint, setup, msid, sctp-port)
// and real host ICE candidates through the page's own
// signalling (setLocal/RemoteDescription +
// addIceCandidate, trickle or candidates embedded in
// the gathered localDescription). When both sides
// have descriptions, matching ufrags and at least one
// candidate each way, the pair really connects:
// ice/connection states move checking -> connected,
// data channels open and messages are really
// delivered (string/Blob/ArrayBuffer/views, ordered,
// bufferedAmount accounting, bufferedamountlow),
// remote tracks arrive via ontrack as live
// MediaStreamTracks in real MediaStreams, stats count
// the bytes/messages that actually flowed. Nothing
// leaves the realm: a remote description whose ufrag
// is not a live local peer is a foreign peer Pluto
// cannot reach (no host transport), so ICE goes
// checking and then honestly failed once
// end-of-candidates is known — never connected.
// iceTransportPolicy "relay" gathers no candidates
// (no TURN host) and fails the same way. Media
// tracks loop back as track objects only: no RTP
// frames exist (no capture source, no codec), so
// inbound/outbound-rtp stats report zero packets and
// a remote track renders nothing — stated, not
// faked. The SDP fingerprint is a per-connection
// identity token (or the configured RTCCertificate's
// fingerprint); there is no DTLS handshake behind it
// because the loopback never leaves the realm, and
// generateCertificate mints shape + fingerprint only
// (no keypair host). Connecting a peer connection to
// itself rejects OperationError.
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";

  var WINDOW_ONLY = ["RTCPeerConnection",
    "RTCSessionDescription", "RTCIceCandidate",
    "RTCDataChannel", "RTCDataChannelEvent",
    "RTCRtpSender", "RTCRtpReceiver",
    "RTCRtpTransceiver", "RTCStatsReport",
    "RTCCertificate", "RTCError", "RTCErrorEvent",
    "RTCDTMFSender", "RTCDTMFToneChangeEvent",
    "RTCIceTransport", "RTCDtlsTransport",
    "RTCSctpTransport", "RTCPeerConnectionIceEvent",
    "RTCPeerConnectionIceErrorEvent", "RTCTrackEvent",
    "OverconstrainedError"];
  function applyWorker() {
    WINDOW_ONLY.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  Object.defineProperty(G, "__plutoWebRtcApplyWorker", {
    value: applyWorker, writable: true,
    configurable: true
  });
  if (!isPage) { applyWorker(); return; }

  // ---------- helpers (house pattern) ----------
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
  function chainCtor(ctor, parent) {
    if (parent) {
      try { Object.setPrototypeOf(ctor, parent); }
      catch (e) { /* locked */ }
    }
    fixHasInstance(ctor);
  }
  function queueTask(fn) {
    if (typeof G.setTimeout === "function") {
      G.setTimeout(fn, 0);
    } else {
      Promise.resolve().then(fn);
    }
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
  var EventProto = typeof G.Event === "function"
    ? G.Event.prototype : Object.prototype;

  // MediaStream internals from the R11 family (track
  // minting/brand/state). Absent only if that family
  // failed to install; tracks then cannot be minted
  // and addTrack rejects everything honestly.
  var streamInternals =
    G.__plutoMediaStreamInternals || null;
  function isTrack(obj) {
    return !!(streamInternals && obj &&
      streamInternals.isTrack(obj));
  }
  function trackKind(track) {
    return streamInternals.trackInfo(track).kind;
  }

  // Random identity material (ufrag/pwd/fingerprint/
  // session ids). crypto.getRandomValues when the
  // host provides it, Math.random otherwise.
  function randomBytes(n) {
    var bytes = [];
    try {
      if (G.crypto && G.crypto.getRandomValues) {
        var buf = new Uint8Array(n);
        G.crypto.getRandomValues(buf);
        for (var i = 0; i < n; i++) bytes.push(buf[i]);
        return bytes;
      }
    } catch (e) { /* fall through */ }
    for (var j = 0; j < n; j++) {
      bytes.push(Math.floor(Math.random() * 256));
    }
    return bytes;
  }
  var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ" +
    "abcdefghijklmnopqrstuvwxyz0123456789+/";
  function randomToken(chars) {
    var bytes = randomBytes(chars);
    var out = "";
    for (var i = 0; i < chars; i++) {
      out += B64[bytes[i] % 64];
    }
    return out;
  }
  function fingerprintValue() {
    var bytes = randomBytes(32);
    var parts = [];
    for (var i = 0; i < 32; i++) {
      var h = bytes[i].toString(16).toUpperCase();
      parts.push(h.length < 2 ? "0" + h : h);
    }
    return parts.join(":");
  }
  var idCounter = 0;
  function nextId(prefix) {
    idCounter++;
    return prefix + idCounter;
  }

  // ---------- RTCError / OverconstrainedError ----------
  var ERROR_DETAILS = ["data-channel-failure",
    "dtls-failure", "fingerprint-failure",
    "sctp-failure", "sdp-syntax-error",
    "hardware-encoder-not-available",
    "hardware-encoder-error"];
  var rtcErrorSlots = new WeakMap();
  var DOMExceptionProto = typeof G.DOMException ===
    "function" ? G.DOMException.prototype
    : Error.prototype;
  var RTCErrorProto = Object.create(DOMExceptionProto);
  var rtcErrorSlot = slotGetter(rtcErrorSlots,
    "RTCError");
  var RTCErrorCtor = function RTCError(init, message) {
    requireNew(this, RTCErrorCtor, "RTCError");
    if (!init || typeof init !== "object" ||
        init.errorDetail === undefined) {
      throw new TypeError("Failed to construct " +
        "'RTCError': errorDetail is required.");
    }
    var detail = domString(init.errorDetail);
    if (ERROR_DETAILS.indexOf(detail) < 0) {
      throw new TypeError("Failed to construct " +
        "'RTCError': '" + detail +
        "' is not a valid enum value.");
    }
    rtcErrorSlots.set(this, {
      errorDetail: detail,
      sdpLineNumber: init.sdpLineNumber === undefined
        ? null : Number(init.sdpLineNumber),
      httpRequestStatusCode:
        init.httpRequestStatusCode === undefined
          ? null : Number(init.httpRequestStatusCode),
      receivedAlert: init.receivedAlert === undefined
        ? null : Number(init.receivedAlert),
      sentAlert: init.sentAlert === undefined
        ? null : Number(init.sentAlert)
    });
    try {
      Object.defineProperty(this, "name", {
        value: "OperationError", configurable: true,
        enumerable: true
      });
      Object.defineProperty(this, "message", {
        value: message === undefined ? ""
          : domString(message),
        configurable: true, enumerable: true
      });
    } catch (e) { /* locked */ }
    return this;
  };
  ["errorDetail", "sdpLineNumber",
   "httpRequestStatusCode", "receivedAlert",
   "sentAlert"].forEach(function (name) {
    defGetter(RTCErrorProto, name, function () {
      return rtcErrorSlot(this, name)[name];
    });
  });
  finishCtor(RTCErrorCtor, "RTCError", 1, RTCErrorProto);
  chainCtor(RTCErrorCtor, G.DOMException);
  defGlobal("RTCError", RTCErrorCtor);

  var overSlots = new WeakMap();
  var OverProto = Object.create(DOMExceptionProto);
  var overSlot = slotGetter(overSlots,
    "OverconstrainedError");
  var OverCtor = illegalCtor("OverconstrainedError",
    OverProto);
  defGetter(OverProto, "constraint", function () {
    return overSlot(this, "constraint").constraint;
  });
  chainCtor(OverCtor, G.DOMException);
  defGlobal("OverconstrainedError", OverCtor);
  function makeOverconstrained(constraint, message) {
    var err = Object.create(OverProto);
    overSlots.set(err, { constraint: constraint });
    try {
      Object.defineProperty(err, "name", {
        value: "OverconstrainedError",
        configurable: true, enumerable: true
      });
      Object.defineProperty(err, "message", {
        value: message || "", configurable: true,
        enumerable: true
      });
    } catch (e) { /* locked */ }
    return err;
  }
  // The R11 track applyConstraints reaches this hook
  // for exact constraints no source can satisfy.
  Object.defineProperty(G,
    "__plutoMakeOverconstrainedError", {
      value: makeOverconstrained, writable: true,
      configurable: true
    });

  // ---------- RTCSessionDescription ----------
  var SDP_TYPES = ["offer", "answer", "pranswer",
    "rollback"];
  var descSlots = new WeakMap();
  var DescProto = Object.create(Object.prototype);
  var descSlot = slotGetter(descSlots,
    "RTCSessionDescription");
  var DescCtor = function RTCSessionDescription(init) {
    requireNew(this, DescCtor, "RTCSessionDescription");
    if (!init || typeof init !== "object" ||
        init.type === undefined) {
      throw new TypeError("Failed to construct " +
        "'RTCSessionDescription': type is required.");
    }
    var type = domString(init.type);
    if (SDP_TYPES.indexOf(type) < 0) {
      throw new TypeError("Failed to construct " +
        "'RTCSessionDescription': '" + type +
        "' is not a valid enum value.");
    }
    descSlots.set(this, {
      type: type,
      sdp: init.sdp === undefined ? ""
        : domString(init.sdp)
    });
    return this;
  };
  defGetter(DescProto, "type", function () {
    return descSlot(this, "type").type;
  });
  defGetter(DescProto, "sdp", function () {
    return descSlot(this, "sdp").sdp;
  });
  defMethod(DescProto, "toJSON", function () {
    var slot = descSlot(this, "toJSON");
    return { type: slot.type, sdp: slot.sdp };
  }, 0);
  finishCtor(DescCtor, "RTCSessionDescription", 1,
    DescProto);
  fixHasInstance(DescCtor);
  defGlobal("RTCSessionDescription", DescCtor);
  function makeDescription(type, sdp) {
    var obj = Object.create(DescProto);
    descSlots.set(obj, { type: type, sdp: sdp });
    return obj;
  }
  function descriptionInit(arg, iface, member) {
    if (!arg || typeof arg !== "object") {
      throw new TypeError(iface + "." + member +
        ": argument is not an RTCSessionDescriptionInit");
    }
    if (arg.type === undefined) {
      throw new TypeError(iface + "." + member +
        ": type is required");
    }
    var type = domString(arg.type);
    if (SDP_TYPES.indexOf(type) < 0) {
      throw new TypeError(iface + "." + member +
        ": '" + type + "' is not a valid enum value");
    }
    return {
      type: type,
      sdp: arg.sdp === undefined ? "" : domString(arg.sdp)
    };
  }

  // ---------- RTCIceCandidate ----------
  function parseCandidateString(text) {
    // candidate:<foundation> <component> <protocol>
    // <priority> <address> <port> typ <type>
    // [raddr <addr> rport <port>] [tcptype <type>]
    // [ufrag <ufrag>] ...
    var out = {
      foundation: null, component: null,
      priority: null, address: null, port: null,
      protocol: null, type: null, relatedAddress: null,
      relatedPort: null, tcpType: null,
      usernameFragment: null
    };
    if (typeof text !== "string") return out;
    var body = text.replace(/^candidate:/, "").trim();
    if (!body) return out;
    var parts = body.split(/\s+/);
    if (parts.length < 8 || parts[6] !== "typ") {
      return out;
    }
    out.foundation = parts[0];
    out.component = parts[1] === "1" ? "rtp"
      : parts[1] === "2" ? "rtcp" : null;
    out.protocol = parts[2].toLowerCase();
    out.priority = Number(parts[3]);
    out.address = parts[4];
    out.port = Number(parts[5]);
    out.type = parts[7];
    for (var i = 8; i + 1 < parts.length; i += 2) {
      if (parts[i] === "raddr") {
        out.relatedAddress = parts[i + 1];
      } else if (parts[i] === "rport") {
        out.relatedPort = Number(parts[i + 1]);
      } else if (parts[i] === "tcptype") {
        out.tcpType = parts[i + 1];
      } else if (parts[i] === "ufrag") {
        out.usernameFragment = parts[i + 1];
      }
    }
    return out;
  }
  var candSlots = new WeakMap();
  var CandProto = Object.create(Object.prototype);
  var candSlot = slotGetter(candSlots, "RTCIceCandidate");
  var CandCtor = function RTCIceCandidate(init) {
    requireNew(this, CandCtor, "RTCIceCandidate");
    if (!init || typeof init !== "object") {
      throw new TypeError("Failed to construct " +
        "'RTCIceCandidate': argument is not an " +
        "RTCIceCandidateInit.");
    }
    var candidate = init.candidate === undefined ? ""
      : domString(init.candidate);
    var parsed = parseCandidateString(candidate);
    candSlots.set(this, {
      candidate: candidate,
      sdpMid: init.sdpMid === undefined ||
        init.sdpMid === null ? null
        : domString(init.sdpMid),
      sdpMLineIndex: init.sdpMLineIndex === undefined ||
        init.sdpMLineIndex === null ? null
        : Number(init.sdpMLineIndex),
      usernameFragment: init.usernameFragment ===
        undefined || init.usernameFragment === null
        ? parsed.usernameFragment
        : domString(init.usernameFragment),
      parsed: parsed
    });
    return this;
  };
  ["candidate", "sdpMid", "sdpMLineIndex",
   "usernameFragment"].forEach(function (name) {
    defGetter(CandProto, name, function () {
      return candSlot(this, name)[name];
    });
  });
  ["foundation", "component", "priority", "address",
   "port", "protocol", "type", "relatedAddress",
   "relatedPort", "tcpType"].forEach(function (name) {
    defGetter(CandProto, name, function () {
      return candSlot(this, name).parsed[name];
    });
  });
  defMethod(CandProto, "toJSON", function () {
    var slot = candSlot(this, "toJSON");
    return {
      candidate: slot.candidate,
      sdpMid: slot.sdpMid,
      sdpMLineIndex: slot.sdpMLineIndex,
      usernameFragment: slot.usernameFragment
    };
  }, 0);
  finishCtor(CandCtor, "RTCIceCandidate", 1, CandProto);
  fixHasInstance(CandCtor);
  defGlobal("RTCIceCandidate", CandCtor);
  function makeCandidate(init) {
    var obj = Object.create(CandProto);
    var parsed = parseCandidateString(init.candidate);
    candSlots.set(obj, {
      candidate: init.candidate,
      sdpMid: init.sdpMid === undefined ? null
        : init.sdpMid,
      sdpMLineIndex: init.sdpMLineIndex === undefined
        ? null : init.sdpMLineIndex,
      usernameFragment: init.usernameFragment ||
        parsed.usernameFragment,
      parsed: parsed
    });
    return obj;
  }

  // ---------- RTCCertificate ----------
  var certSlots = new WeakMap();
  var CertProto = Object.create(Object.prototype);
  var certSlot = slotGetter(certSlots, "RTCCertificate");
  var CertCtor = illegalCtor("RTCCertificate",
    CertProto);
  defGetter(CertProto, "expires", function () {
    return certSlot(this, "expires").expires;
  });
  defMethod(CertProto, "getFingerprints", function () {
    var slot = certSlot(this, "getFingerprints");
    return [{ algorithm: "sha-256",
      value: slot.fingerprint }];
  }, 0);
  fixHasInstance(CertCtor);
  defGlobal("RTCCertificate", CertCtor);
  function makeCertificate() {
    var obj = Object.create(CertProto);
    certSlots.set(obj, {
      expires: Date.now() + 30 * 24 * 3600 * 1000,
      fingerprint: fingerprintValue()
    });
    return obj;
  }

  // ---------- RTCStatsReport (Map-like) ----------
  var statsSlots = new WeakMap();
  var StatsProto = Object.create(Object.prototype);
  var statsSlot = slotGetter(statsSlots,
    "RTCStatsReport");
  var StatsCtor = illegalCtor("RTCStatsReport",
    StatsProto);
  defGetter(StatsProto, "size", function () {
    return statsSlot(this, "size").entries.length;
  });
  defMethod(StatsProto, "get", function (id) {
    var entries = statsSlot(this, "get").entries;
    var wanted = domString(id);
    for (var i = 0; i < entries.length; i++) {
      if (entries[i][0] === wanted) return entries[i][1];
    }
    return undefined;
  }, 1);
  defMethod(StatsProto, "has", function (id) {
    var entries = statsSlot(this, "has").entries;
    var wanted = domString(id);
    for (var i = 0; i < entries.length; i++) {
      if (entries[i][0] === wanted) return true;
    }
    return false;
  }, 1);
  function statsIterator(entries, mode) {
    var index = 0;
    var iterator = {
      next: function () {
        if (index >= entries.length) {
          return { value: undefined, done: true };
        }
        var pair = entries[index++];
        var value = mode === "keys" ? pair[0]
          : mode === "values" ? pair[1]
          : [pair[0], pair[1]];
        return { value: value, done: false };
      }
    };
    try {
      iterator[Symbol.iterator] = function () {
        return iterator;
      };
    } catch (e) { /* no Symbol.iterator */ }
    return iterator;
  }
  defMethod(StatsProto, "keys", function () {
    return statsIterator(
      statsSlot(this, "keys").entries, "keys");
  }, 0);
  defMethod(StatsProto, "values", function () {
    return statsIterator(
      statsSlot(this, "values").entries, "values");
  }, 0);
  defMethod(StatsProto, "entries", function () {
    return statsIterator(
      statsSlot(this, "entries").entries, "entries");
  }, 0);
  defMethod(StatsProto, "forEach",
    function (callback, thisArg) {
      var entries = statsSlot(this, "forEach").entries;
      if (typeof callback !== "function") {
        throw new TypeError(
          "RTCStatsReport.forEach: callback is not " +
          "a function");
      }
      var self = this;
      entries.forEach(function (pair) {
        callback.call(thisArg, pair[1], pair[0], self);
      });
      return undefined;
    }, 1);
  try {
    Object.defineProperty(StatsProto, Symbol.iterator, {
      value: function () {
        return statsIterator(
          statsSlot(this, "entries").entries, "entries");
      },
      writable: true, configurable: true
    });
  } catch (e) { /* no Symbol.iterator */ }
  fixHasInstance(StatsCtor);
  defGlobal("RTCStatsReport", StatsCtor);
  function makeStatsReport(entries) {
    var obj = Object.create(StatsProto);
    statsSlots.set(obj, { entries: entries });
    return obj;
  }

  // ---------- event interfaces ----------
  function eventInterface(name, fields, validate) {
    var slots = new WeakMap();
    var proto = Object.create(EventProto);
    var slotFn = slotGetter(slots, name);
    var ctor = function (type, init) {
      requireNew(this, ctor, name);
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct '" +
          name + "': 1 argument required, but only " +
          "0 present.");
      }
      var values = {};
      fields.forEach(function (field) {
        values[field] = init && typeof init === "object"
          ? init[field] : undefined;
      });
      if (validate) validate(values, init);
      var ev = new G.Event(domString(type), init);
      Object.setPrototypeOf(ev, proto);
      slots.set(ev, values);
      if (this !== ev) {
        slots.set(this, values);
        try {
          Object.defineProperty(this, "type", {
            value: ev.type, configurable: true
          });
          Object.defineProperty(this, "bubbles", {
            value: ev.bubbles, configurable: true
          });
          Object.defineProperty(this, "cancelable", {
            value: ev.cancelable, configurable: true
          });
        } catch (e) { /* locked */ }
        return this;
      }
      return ev;
    };
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    finishCtor(ctor, name, 2, proto);
    chainCtor(ctor, G.Event);
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor, slots: slots,
      make: function (type, values) {
        var ev = new G.Event(type);
        Object.setPrototypeOf(ev, proto);
        slots.set(ev, values);
        return ev;
      }
    };
  }
  var DataChannelEventIface = eventInterface(
    "RTCDataChannelEvent", ["channel"],
    function (values) {
      if (!values.channel ||
          !channelSlots.get(values.channel)) {
        throw new TypeError("Failed to construct " +
          "'RTCDataChannelEvent': channel is required " +
          "and must be an RTCDataChannel.");
      }
    });
  var TrackEventIface = eventInterface("RTCTrackEvent",
    ["receiver", "track", "streams", "transceiver"],
    function (values) {
      if (!values.receiver ||
          !receiverSlots.get(values.receiver)) {
        throw new TypeError("Failed to construct " +
          "'RTCTrackEvent': receiver is required and " +
          "must be an RTCRtpReceiver.");
      }
      if (!isTrack(values.track)) {
        throw new TypeError("Failed to construct " +
          "'RTCTrackEvent': track is required and " +
          "must be a MediaStreamTrack.");
      }
      if (values.streams === undefined) {
        values.streams = [];
      }
      if (values.transceiver === undefined) {
        values.transceiver = null;
      }
    });
  var IceEventIface = eventInterface(
    "RTCPeerConnectionIceEvent", ["candidate", "url"],
    function (values) {
      if (values.candidate === undefined) {
        values.candidate = null;
      } else if (values.candidate !== null &&
          !candSlots.get(values.candidate)) {
        throw new TypeError("Failed to construct " +
          "'RTCPeerConnectionIceEvent': candidate " +
          "must be an RTCIceCandidate.");
      }
      values.url = values.url === undefined ||
        values.url === null ? null
        : domString(values.url);
    });
  var IceErrorEventIface = eventInterface(
    "RTCPeerConnectionIceErrorEvent",
    ["address", "port", "url", "errorCode",
     "errorText"],
    function (values) {
      values.address = values.address === undefined ||
        values.address === null ? null
        : domString(values.address);
      values.port = values.port === undefined ||
        values.port === null ? null
        : Number(values.port);
      values.url = values.url === undefined ||
        values.url === null ? null
        : domString(values.url);
      values.errorCode = values.errorCode === undefined
        ? 0 : Number(values.errorCode);
      values.errorText = values.errorText === undefined
        ? "" : domString(values.errorText);
    });
  var ErrorEventIface = eventInterface("RTCErrorEvent",
    ["error"], function (values) {
      if (!values.error ||
          !rtcErrorSlots.get(values.error)) {
        throw new TypeError("Failed to construct " +
          "'RTCErrorEvent': error is required and " +
          "must be an RTCError.");
      }
    });
  var ToneChangeEventIface = eventInterface(
    "RTCDTMFToneChangeEvent", ["tone"],
    function (values) {
      values.tone = values.tone === undefined ? ""
        : domString(values.tone);
    });

  // ---------- transports ----------
  function transportInterface(name, fields, handlers) {
    var slots = new WeakMap();
    var proto = Object.create(EventTargetProto);
    var slotFn = slotGetter(slots, name);
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor = illegalCtor(name, proto);
    chainCtor(ctor, G.EventTarget);
    handlers.forEach(function (handler) {
      defHandler(proto, slotFn, handler);
    });
    defEventMethods(proto, name, slotFn);
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor, slots: slots,
      slot: slotFn,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, newSlot(values));
        return obj;
      }
    };
  }
  var IceTransportIface = transportInterface(
    "RTCIceTransport",
    ["role", "component", "state", "gatheringState"],
    ["onstatechange", "ongatheringstatechange",
     "onselectedcandidatepairchange"]);
  defMethod(IceTransportIface.proto,
    "getLocalCandidates", function () {
      return IceTransportIface.slot(this,
        "getLocalCandidates").localCandidates.slice();
    }, 0);
  defMethod(IceTransportIface.proto,
    "getRemoteCandidates", function () {
      return IceTransportIface.slot(this,
        "getRemoteCandidates").remoteCandidates.slice();
    }, 0);
  defMethod(IceTransportIface.proto,
    "getSelectedCandidatePair", function () {
      var slot = IceTransportIface.slot(this,
        "getSelectedCandidatePair");
      if (!slot.selectedPair) return null;
      return { local: slot.selectedPair.local,
        remote: slot.selectedPair.remote };
    }, 0);
  defMethod(IceTransportIface.proto,
    "getLocalParameters", function () {
      var slot = IceTransportIface.slot(this,
        "getLocalParameters");
      return { usernameFragment: slot.pc.ufrag,
        password: slot.pc.pwd };
    }, 0);
  defMethod(IceTransportIface.proto,
    "getRemoteParameters", function () {
      var slot = IceTransportIface.slot(this,
        "getRemoteParameters");
      if (!slot.pc.remoteUfrag) return null;
      return { usernameFragment: slot.pc.remoteUfrag,
        password: slot.pc.remotePwd || "" };
    }, 0);
  var DtlsTransportIface = transportInterface(
    "RTCDtlsTransport", ["state", "iceTransport"],
    ["onstatechange", "onerror"]);
  defMethod(DtlsTransportIface.proto,
    "getRemoteCertificates", function () {
      DtlsTransportIface.slot(this,
        "getRemoteCertificates");
      // Loopback never exchanges certificates; a
      // foreign peer never connects. Honestly empty.
      return [];
    }, 0);
  var SctpTransportIface = transportInterface(
    "RTCSctpTransport",
    ["state", "maxMessageSize", "maxChannels",
     "transport"],
    ["onstatechange"]);

  function makeTransports(pcSlot) {
    var ice = IceTransportIface.make({
      role: "unknown", component: "rtp",
      state: "new", gatheringState: "new",
      localCandidates: [], remoteCandidates: [],
      selectedPair: null, pc: pcSlot
    });
    var dtls = DtlsTransportIface.make({
      state: "new", iceTransport: ice, pc: pcSlot
    });
    return { ice: ice, dtls: dtls };
  }
  function setTransportState(iface, obj, state) {
    var slot = iface.slots.get(obj);
    if (!slot || slot.state === state) return;
    slot.state = state;
    fireEvent(obj, slot, new G.Event("statechange"));
  }

  // ---------- RTCDTMFSender ----------
  var dtmfSlots = new WeakMap();
  var DtmfProto = Object.create(EventTargetProto);
  var dtmfSlot = slotGetter(dtmfSlots, "RTCDTMFSender");
  var DtmfCtor = illegalCtor("RTCDTMFSender", DtmfProto);
  chainCtor(DtmfCtor, G.EventTarget);
  defGetter(DtmfProto, "toneBuffer", function () {
    return dtmfSlot(this, "toneBuffer").toneBuffer;
  });
  defGetter(DtmfProto, "canInsertDTMF", function () {
    dtmfSlot(this, "canInsertDTMF");
    // No RTP media path exists to carry tones.
    return false;
  });
  defMethod(DtmfProto, "insertDTMF",
    function (tones, duration, interToneGap) {
      dtmfSlot(this, "insertDTMF");
      var text = domString(tones);
      if (!/^[0-9A-Da-d#*,]*$/.test(text)) {
        throw domError("InvalidCharacterError",
          "RTCDTMFSender.insertDTMF: invalid DTMF " +
          "characters");
      }
      var dur = duration === undefined ? 100
        : Number(duration);
      var gap = interToneGap === undefined ? 70
        : Number(interToneGap);
      if (!(dur >= 40 && dur <= 6000) ||
          !(gap >= 30)) {
        throw new TypeError(
          "RTCDTMFSender.insertDTMF: duration must " +
          "be 40..6000 and interToneGap at least 30");
      }
      throw domError("InvalidStateError",
        "RTCDTMFSender.insertDTMF: no media path " +
        "can carry DTMF in this host");
    }, 1);
  defHandler(DtmfProto, dtmfSlot, "ontonechange");
  defEventMethods(DtmfProto, "RTCDTMFSender", dtmfSlot);
  defGlobal("RTCDTMFSender", DtmfCtor);
  function makeDtmfSender() {
    var obj = Object.create(DtmfProto);
    dtmfSlots.set(obj, newSlot({ toneBuffer: "" }));
    return obj;
  }

  // ---------- sender / receiver / transceiver ----------
  var CODECS = {
    audio: [{ mimeType: "audio/opus", clockRate: 48000,
      channels: 2, sdpFmtpLine: "minptime=10;useinbandfec=1" },
      { mimeType: "audio/PCMU", clockRate: 8000,
        channels: 1 },
      { mimeType: "audio/PCMA", clockRate: 8000,
        channels: 1 }],
    video: [{ mimeType: "video/VP8", clockRate: 90000 },
      { mimeType: "video/rtx", clockRate: 90000 }]
  };
  function codecList(kind) {
    return (CODECS[kind] || []).map(function (c) {
      var copy = { mimeType: c.mimeType,
        clockRate: c.clockRate };
      if (c.channels !== undefined) {
        copy.channels = c.channels;
      }
      if (c.sdpFmtpLine) copy.sdpFmtpLine = c.sdpFmtpLine;
      return copy;
    });
  }
  var senderSlots = new WeakMap();
  var SenderProto = Object.create(Object.prototype);
  var senderSlot = slotGetter(senderSlots,
    "RTCRtpSender");
  var SenderCtor = illegalCtor("RTCRtpSender",
    SenderProto);
  fixHasInstance(SenderCtor);
  defGetter(SenderProto, "track", function () {
    return senderSlot(this, "track").track;
  });
  defGetter(SenderProto, "transport", function () {
    return senderSlot(this, "transport")
      .transceiver.dtls;
  });
  defGetter(SenderProto, "rtcpTransport", function () {
    senderSlot(this, "rtcpTransport");
    return null; // rtcp-mux always
  });
  defGetter(SenderProto, "dtmf", function () {
    var slot = senderSlot(this, "dtmf");
    return slot.transceiver.kind === "audio"
      ? slot.dtmf : null;
  });
  defMethod(SenderProto, "getParameters", function () {
    var slot = senderSlot(this, "getParameters");
    return {
      transactionId: slot.transactionId,
      encodings: slot.encodings.map(function (e) {
        var copy = {};
        Object.keys(e).forEach(function (k) {
          copy[k] = e[k];
        });
        return copy;
      }),
      headerExtensions: [],
      rtcp: { cname: slot.cname, reducedSize: true },
      codecs: codecList(slot.transceiver.kind)
    };
  }, 0);
  defMethod(SenderProto, "setParameters",
    function (params) {
      var slot = senderSlot(this, "setParameters");
      if (!params || typeof params !== "object") {
        return Promise.reject(new TypeError(
          "RTCRtpSender.setParameters: argument is " +
          "not an RTCRtpSendParameters"));
      }
      if (params.transactionId !== slot.transactionId) {
        return Promise.reject(domError(
          "InvalidModificationError",
          "RTCRtpSender.setParameters: transactionId " +
          "does not match the last getParameters"));
      }
      if (params.encodings !== undefined) {
        if (!Array.isArray(params.encodings) ||
            params.encodings.length !==
              slot.encodings.length) {
          return Promise.reject(domError(
            "InvalidModificationError",
            "RTCRtpSender.setParameters: encodings " +
            "length cannot change"));
        }
        slot.encodings = params.encodings.map(
          function (e) {
            var copy = { active: true };
            Object.keys(e || {}).forEach(function (k) {
              copy[k] = e[k];
            });
            return copy;
          });
      }
      slot.transactionId = nextId("tx");
      return Promise.resolve(undefined);
    }, 1);
  defMethod(SenderProto, "replaceTrack",
    function (track) {
      var slot = senderSlot(this, "replaceTrack");
      var tr = slot.transceiver;
      if (tr.pc.closed || tr.stopped) {
        return Promise.reject(domError(
          "InvalidStateError",
          "RTCRtpSender.replaceTrack: transceiver " +
          "is stopped or the peer connection is closed"));
      }
      if (track !== null && track !== undefined) {
        if (!isTrack(track)) {
          return Promise.reject(new TypeError(
            "RTCRtpSender.replaceTrack: argument is " +
            "not a MediaStreamTrack"));
        }
        if (trackKind(track) !== tr.kind) {
          return Promise.reject(domError(
            "InvalidModificationError",
            "RTCRtpSender.replaceTrack: track kind " +
            "does not match the transceiver"));
        }
      }
      slot.track = track || null;
      // Loopback: the paired receiver track mutes when
      // the sender track goes away, unmutes on return.
      updateRemoteTrackMute(tr);
      return Promise.resolve(undefined);
    }, 1);
  defMethod(SenderProto, "setStreams", function () {
    var slot = senderSlot(this, "setStreams");
    var streams = [];
    for (var i = 0; i < arguments.length; i++) {
      if (!isStream(arguments[i])) {
        throw new TypeError(
          "RTCRtpSender.setStreams: argument is not " +
          "a MediaStream");
      }
      streams.push(arguments[i]);
    }
    slot.streams = streams;
    return undefined;
  }, 0);
  defMethod(SenderProto, "getStats", function () {
    var slot = senderSlot(this, "getStats");
    return Promise.resolve(
      buildStats(slot.transceiver.pc, slot.transceiver));
  }, 0);
  defGlobal("RTCRtpSender", SenderCtor);

  var receiverSlots = new WeakMap();
  var ReceiverProto = Object.create(Object.prototype);
  var receiverSlot = slotGetter(receiverSlots,
    "RTCRtpReceiver");
  var ReceiverCtor = illegalCtor("RTCRtpReceiver",
    ReceiverProto);
  fixHasInstance(ReceiverCtor);
  defGetter(ReceiverProto, "track", function () {
    return receiverSlot(this, "track").track;
  });
  defGetter(ReceiverProto, "transport", function () {
    return receiverSlot(this, "transport")
      .transceiver.dtls;
  });
  defAccessor(ReceiverProto, "jitterBufferTarget",
    function () {
      return receiverSlot(this, "jitterBufferTarget")
        .jitterBufferTarget;
    },
    function (value) {
      var slot = receiverSlot(this,
        "jitterBufferTarget");
      if (value === null || value === undefined) {
        slot.jitterBufferTarget = null;
        return;
      }
      var n = Number(value);
      if (!(n >= 0 && n <= 4000)) {
        throw new RangeError(
          "RTCRtpReceiver.jitterBufferTarget: value " +
          "must be between 0 and 4000");
      }
      slot.jitterBufferTarget = n;
    });
  defMethod(ReceiverProto, "getParameters", function () {
    var slot = receiverSlot(this, "getParameters");
    return {
      headerExtensions: [],
      rtcp: { cname: slot.cname, reducedSize: true },
      codecs: codecList(slot.transceiver.kind)
    };
  }, 0);
  defMethod(ReceiverProto, "getContributingSources",
    function () {
      receiverSlot(this, "getContributingSources");
      return [];
    }, 0);
  defMethod(ReceiverProto, "getSynchronizationSources",
    function () {
      receiverSlot(this, "getSynchronizationSources");
      return [];
    }, 0);
  defMethod(ReceiverProto, "getStats", function () {
    var slot = receiverSlot(this, "getStats");
    return Promise.resolve(
      buildStats(slot.transceiver.pc, slot.transceiver));
  }, 0);
  defGlobal("RTCRtpReceiver", ReceiverCtor);

  var DIRECTIONS = ["sendrecv", "sendonly", "recvonly",
    "inactive", "stopped"];
  var transceiverSlots = new WeakMap();
  var TransceiverProto = Object.create(
    Object.prototype);
  var transceiverSlot = slotGetter(transceiverSlots,
    "RTCRtpTransceiver");
  var TransceiverCtor = illegalCtor(
    "RTCRtpTransceiver", TransceiverProto);
  fixHasInstance(TransceiverCtor);
  defGetter(TransceiverProto, "mid", function () {
    return transceiverSlot(this, "mid").mid;
  });
  defGetter(TransceiverProto, "sender", function () {
    return transceiverSlot(this, "sender").sender;
  });
  defGetter(TransceiverProto, "receiver", function () {
    return transceiverSlot(this, "receiver").receiver;
  });
  defAccessor(TransceiverProto, "direction",
    function () {
      return transceiverSlot(this, "direction")
        .direction;
    },
    function (value) {
      var slot = transceiverSlot(this, "direction");
      var dir = domString(value);
      if (DIRECTIONS.indexOf(dir) < 0) {
        throw new TypeError(
          "RTCRtpTransceiver.direction: '" + dir +
          "' is not a valid enum value");
      }
      if (slot.stopped) {
        throw domError("InvalidStateError",
          "RTCRtpTransceiver.direction: transceiver " +
          "is stopped");
      }
      if (dir === "stopped") {
        throw new TypeError(
          "RTCRtpTransceiver.direction: 'stopped' " +
          "cannot be set directly; use stop()");
      }
      if (slot.direction !== dir) {
        slot.direction = dir;
        markNegotiationNeeded(slot.pc);
      }
    });
  defGetter(TransceiverProto, "currentDirection",
    function () {
      return transceiverSlot(this, "currentDirection")
        .currentDirection;
    });
  defGetter(TransceiverProto, "stopped", function () {
    return transceiverSlot(this, "stopped").stopped;
  });
  defMethod(TransceiverProto, "stop", function () {
    var slot = transceiverSlot(this, "stop");
    if (!slot.stopped) {
      slot.stopped = true;
      slot.direction = "stopped";
      markNegotiationNeeded(slot.pc);
    }
    return undefined;
  }, 0);
  defMethod(TransceiverProto, "setCodecPreferences",
    function (codecs) {
      var slot = transceiverSlot(this,
        "setCodecPreferences");
      if (codecs === null || codecs === undefined) {
        slot.codecPreferences = null;
        return undefined;
      }
      if (!Array.isArray(codecs)) {
        throw new TypeError(
          "RTCRtpTransceiver.setCodecPreferences: " +
          "argument is not a sequence");
      }
      var known = codecList(slot.kind).map(
        function (c) { return c.mimeType.toLowerCase(); });
      codecs.forEach(function (codec) {
        if (!codec || typeof codec.mimeType !==
            "string" ||
            known.indexOf(
              codec.mimeType.toLowerCase()) < 0) {
          throw domError("InvalidModificationError",
            "RTCRtpTransceiver.setCodecPreferences: " +
            "codec is not supported for this " +
            "transceiver");
        }
      });
      slot.codecPreferences = codecs.slice();
      return undefined;
    }, 1);
  defGlobal("RTCRtpTransceiver", TransceiverCtor);

  function isStream(obj) {
    return !!(streamInternals && obj &&
      streamInternals.isStream(obj));
  }
  function makeTransceiver(pcSlot, kind, direction,
                           track, streams) {
    var transports = makeTransports(pcSlot);
    var tr = {
      pc: pcSlot, kind: kind, mid: null,
      direction: direction, currentDirection: null,
      stopped: false, codecPreferences: null,
      ice: transports.ice, dtls: transports.dtls,
      remoteTrack: null, remoteStreams: [],
      announced: false, sender: null, receiver: null,
      obj: null,
      ssrc: Math.floor(Math.random() * 4294967295)
    };
    var sender = Object.create(SenderProto);
    senderSlots.set(sender, {
      track: track || null,
      streams: streams || [],
      transceiver: tr,
      dtmf: makeDtmfSender(),
      transactionId: nextId("tx"),
      encodings: [{ active: true }],
      cname: randomToken(16)
    });
    var receiverTrack = streamInternals
      ? streamInternals.makeTrack(kind, "", {
          muted: true
        })
      : null;
    var receiver = Object.create(ReceiverProto);
    receiverSlots.set(receiver, {
      track: receiverTrack,
      transceiver: tr,
      jitterBufferTarget: null,
      cname: randomToken(16)
    });
    tr.sender = sender;
    tr.receiver = receiver;
    var obj = Object.create(TransceiverProto);
    transceiverSlots.set(obj, tr);
    tr.obj = obj;
    return tr;
  }
  function updateRemoteTrackMute(tr) {
    // Find the paired transceiver on the peer and
    // reflect sender-track presence as mute state.
    var pc = tr.pc;
    if (!pc.peer || !streamInternals) return;
    var peerTr = findPairedTransceiver(pc, tr);
    if (!peerTr) return;
    var receiverTrack =
      receiverSlots.get(peerTr.receiver).track;
    if (!receiverTrack) return;
    var senderTrack = senderSlots.get(tr.sender).track;
    var sending = !!senderTrack &&
      (tr.direction === "sendrecv" ||
       tr.direction === "sendonly") &&
      streamInternals.trackInfo(senderTrack)
        .readyState === "live";
    streamInternals.setTrackMuted(receiverTrack,
      !sending);
  }
  function findPairedTransceiver(pc, tr) {
    if (!pc.peer || tr.mid === null) return null;
    var peer = pc.peer;
    for (var i = 0; i < peer.transceivers.length; i++) {
      if (peer.transceivers[i].mid === tr.mid) {
        return peer.transceivers[i];
      }
    }
    return null;
  }

  // ---------- RTCDataChannel ----------
  var channelSlots = new WeakMap();
  var ChannelProto = Object.create(EventTargetProto);
  var channelSlot = slotGetter(channelSlots,
    "RTCDataChannel");
  var ChannelCtor = illegalCtor("RTCDataChannel",
    ChannelProto);
  chainCtor(ChannelCtor, G.EventTarget);
  ["label", "ordered", "maxPacketLifeTime",
   "maxRetransmits", "protocol", "negotiated", "id",
   "readyState", "bufferedAmount"].forEach(
    function (name) {
      defGetter(ChannelProto, name, function () {
        return channelSlot(this, name)[name];
      });
    });
  defAccessor(ChannelProto, "bufferedAmountLowThreshold",
    function () {
      return channelSlot(this,
        "bufferedAmountLowThreshold")
        .bufferedAmountLowThreshold;
    },
    function (value) {
      var slot = channelSlot(this,
        "bufferedAmountLowThreshold");
      var n = Number(value);
      slot.bufferedAmountLowThreshold =
        isFinite(n) && n > 0 ? Math.floor(n) : 0;
    });
  defAccessor(ChannelProto, "binaryType",
    function () {
      return channelSlot(this, "binaryType").binaryType;
    },
    function (value) {
      var slot = channelSlot(this, "binaryType");
      var v = domString(value);
      if (v !== "blob" && v !== "arraybuffer") {
        throw new TypeError(
          "RTCDataChannel.binaryType: '" + v +
          "' is not a valid enum value");
      }
      slot.binaryType = v;
    });
  defMethod(ChannelProto, "send", function (data) {
    var slot = channelSlot(this, "send");
    if (slot.readyState === "connecting") {
      throw domError("InvalidStateError",
        "RTCDataChannel.send: channel is not open yet");
    }
    if (slot.readyState !== "open") {
      throw domError("InvalidStateError",
        "RTCDataChannel.send: channel is closed");
    }
    var payload = channelPayload(data);
    slot.bufferedAmount += payload.bytes;
    slot.messagesSent++;
    slot.bytesSent += payload.bytes;
    var channel = this;
    queueTask(function () {
      var wasAbove = slot.bufferedAmount >
        slot.bufferedAmountLowThreshold;
      slot.bufferedAmount -= payload.bytes;
      if (slot.bufferedAmount < 0) {
        slot.bufferedAmount = 0;
      }
      if (wasAbove && slot.bufferedAmount <=
          slot.bufferedAmountLowThreshold &&
          slot.readyState === "open") {
        fireEvent(channel, slot,
          new G.Event("bufferedamountlow"));
      }
      deliverMessage(slot, payload);
    });
    return undefined;
  }, 1);
  defMethod(ChannelProto, "close", function () {
    var slot = channelSlot(this, "close");
    closeChannel(this, slot, true);
    return undefined;
  }, 0);
  ["onopen", "onmessage", "onclose", "onerror",
   "onbufferedamountlow"].forEach(function (handler) {
    defHandler(ChannelProto, channelSlot, handler);
  });
  defEventMethods(ChannelProto, "RTCDataChannel",
    channelSlot);
  defGlobal("RTCDataChannel", ChannelCtor);

  function channelPayload(data) {
    if (typeof data === "string") {
      return { kind: "string", data: data,
        bytes: utf8Length(data) };
    }
    if (data && typeof data === "object" &&
        typeof data.size === "number" &&
        typeof data.arrayBuffer === "function" &&
        typeof G.Blob === "function" &&
        data instanceof G.Blob) {
      return { kind: "blob", data: data,
        bytes: data.size };
    }
    if (data && typeof data === "object" &&
        typeof data.byteLength === "number" &&
        typeof ArrayBuffer !== "undefined" &&
        data instanceof ArrayBuffer) {
      return { kind: "arraybuffer", data: data,
        bytes: data.byteLength };
    }
    if (data && typeof data === "object" &&
        typeof data.byteLength === "number" &&
        data.buffer && typeof data.byteOffset ===
          "number") {
      // ArrayBufferView: copy the viewed bytes.
      var copy = new Uint8Array(data.byteLength);
      copy.set(new Uint8Array(data.buffer,
        data.byteOffset, data.byteLength));
      return { kind: "arraybuffer",
        data: copy.buffer, bytes: data.byteLength };
    }
    throw new TypeError("RTCDataChannel.send: " +
      "argument is not a string, Blob, ArrayBuffer " +
      "or ArrayBufferView");
  }
  function utf8Length(text) {
    var bytes = 0;
    for (var i = 0; i < text.length; i++) {
      var code = text.charCodeAt(i);
      if (code < 0x80) bytes += 1;
      else if (code < 0x800) bytes += 2;
      else if (code >= 0xd800 && code <= 0xdbff &&
               i + 1 < text.length) {
        bytes += 4;
        i++;
      } else bytes += 3;
    }
    return bytes;
  }
  function makeMessageEvent(data) {
    var ev;
    try {
      ev = new G.MessageEvent("message", { data: data });
    } catch (e) {
      ev = new G.Event("message");
      try {
        Object.defineProperty(ev, "data", {
          value: data, configurable: true,
          enumerable: true
        });
      } catch (e2) { ev.data = data; }
    }
    return ev;
  }
  function deliverMessage(fromSlot, payload) {
    var peerChannel = fromSlot.peerChannel;
    if (!peerChannel) return;
    var peerSlot = channelSlots.get(peerChannel);
    if (!peerSlot || peerSlot.readyState !== "open") {
      return;
    }
    function emit(data) {
      if (peerSlot.readyState !== "open") return;
      peerSlot.messagesReceived++;
      peerSlot.bytesReceived += payload.bytes;
      fireEvent(peerChannel, peerSlot,
        makeMessageEvent(data));
    }
    if (payload.kind === "string") {
      emit(payload.data);
    } else if (payload.kind === "blob") {
      if (peerSlot.binaryType === "blob") {
        emit(payload.data);
      } else {
        payload.data.arrayBuffer().then(function (buf) {
          emit(buf);
        }, function () { /* unreadable blob */ });
      }
    } else if (peerSlot.binaryType === "arraybuffer") {
      emit(payload.data);
    } else {
      emit(new G.Blob([payload.data]));
    }
  }
  function closeChannel(channel, slot, notifyPeer) {
    if (slot.readyState === "closed" ||
        slot.readyState === "closing") {
      return;
    }
    slot.readyState = "closing";
    var peerChannel = slot.peerChannel;
    queueTask(function () {
      slot.readyState = "closed";
      slot.pc.channelsClosed++;
      fireEvent(channel, slot, new G.Event("close"));
      if (notifyPeer && peerChannel) {
        var peerSlot = channelSlots.get(peerChannel);
        if (peerSlot) closeChannel(peerChannel,
          peerSlot, false);
      }
    });
  }
  function makeChannel(pcSlot, label, options) {
    var channel = Object.create(ChannelProto);
    var slot = newSlot({
      pc: pcSlot,
      label: label,
      ordered: options.ordered !== false,
      maxPacketLifeTime:
        options.maxPacketLifeTime === undefined
          ? null : Number(options.maxPacketLifeTime),
      maxRetransmits: options.maxRetransmits ===
        undefined ? null
        : Number(options.maxRetransmits),
      protocol: options.protocol === undefined ? ""
        : domString(options.protocol),
      negotiated: !!options.negotiated,
      id: options.negotiated &&
        options.id !== undefined
        ? Number(options.id) : null,
      readyState: "connecting",
      bufferedAmount: 0,
      bufferedAmountLowThreshold: 0,
      binaryType: "blob",
      peerChannel: null,
      announced: false,
      messagesSent: 0, messagesReceived: 0,
      bytesSent: 0, bytesReceived: 0
    });
    channelSlots.set(channel, slot);
    return channel;
  }

  // ---------- configuration ----------
  function validateIceServers(servers, iface) {
    if (servers === undefined) return [];
    if (!Array.isArray(servers)) {
      throw new TypeError(iface +
        ": iceServers is not a sequence");
    }
    return servers.map(function (server) {
      if (!server || typeof server !== "object" ||
          server.urls === undefined) {
        throw new TypeError(iface +
          ": iceServers entry is missing urls");
      }
      var urls = Array.isArray(server.urls)
        ? server.urls.map(domString)
        : [domString(server.urls)];
      urls.forEach(function (url) {
        if (!/^(stun|stuns|turn|turns):/.test(url)) {
          throw domError("SyntaxError", iface +
            ": '" + url + "' is not a valid ICE " +
            "server URL");
        }
        if (/^(turn|turns):/.test(url) &&
            (server.username === undefined ||
             server.credential === undefined)) {
          throw domError("InvalidAccessError", iface +
            ": TURN server requires username and " +
            "credential");
        }
      });
      var entry = { urls: urls };
      if (server.username !== undefined) {
        entry.username = domString(server.username);
      }
      if (server.credential !== undefined) {
        entry.credential = domString(server.credential);
      }
      if (server.credentialType !== undefined) {
        var ct = domString(server.credentialType);
        if (ct !== "password" && ct !== "oauth") {
          throw new TypeError(iface +
            ": '" + ct + "' is not a valid " +
            "credentialType");
        }
        entry.credentialType = ct;
      }
      return entry;
    });
  }
  function enumConfig(value, allowed, fallback, iface,
                      member) {
    if (value === undefined) return fallback;
    var v = domString(value);
    if (allowed.indexOf(v) < 0) {
      throw new TypeError(iface + ": " + member +
        " '" + v + "' is not a valid enum value");
    }
    return v;
  }
  function parseConfiguration(config, iface) {
    var out = {
      iceServers: [],
      iceTransportPolicy: "all",
      bundlePolicy: "balanced",
      rtcpMuxPolicy: "require",
      iceCandidatePoolSize: 0,
      certificates: []
    };
    if (config === undefined || config === null) {
      return out;
    }
    if (typeof config !== "object") {
      throw new TypeError(iface +
        ": configuration is not an object");
    }
    out.iceServers = validateIceServers(
      config.iceServers, iface);
    out.iceTransportPolicy = enumConfig(
      config.iceTransportPolicy, ["all", "relay"],
      "all", iface, "iceTransportPolicy");
    out.bundlePolicy = enumConfig(config.bundlePolicy,
      ["balanced", "max-compat", "max-bundle"],
      "balanced", iface, "bundlePolicy");
    out.rtcpMuxPolicy = enumConfig(
      config.rtcpMuxPolicy, ["negotiate", "require"],
      "require", iface, "rtcpMuxPolicy");
    if (config.iceCandidatePoolSize !== undefined) {
      var n = Number(config.iceCandidatePoolSize);
      out.iceCandidatePoolSize = isFinite(n)
        ? Math.max(0, Math.min(65535, Math.floor(n)))
        : 0;
    }
    if (config.certificates !== undefined) {
      if (!Array.isArray(config.certificates)) {
        throw new TypeError(iface +
          ": certificates is not a sequence");
      }
      config.certificates.forEach(function (cert) {
        if (!certSlots.get(cert)) {
          throw new TypeError(iface +
            ": certificates entry is not an " +
            "RTCCertificate");
        }
      });
      out.certificates = config.certificates.slice();
    }
    return out;
  }
  function copyConfiguration(config) {
    return {
      iceServers: config.iceServers.map(
        function (server) {
          var copy = { urls: server.urls.slice() };
          if (server.username !== undefined) {
            copy.username = server.username;
          }
          if (server.credential !== undefined) {
            copy.credential = server.credential;
          }
          if (server.credentialType !== undefined) {
            copy.credentialType = server.credentialType;
          }
          return copy;
        }),
      iceTransportPolicy: config.iceTransportPolicy,
      bundlePolicy: config.bundlePolicy,
      rtcpMuxPolicy: config.rtcpMuxPolicy,
      iceCandidatePoolSize: config.iceCandidatePoolSize,
      certificates: config.certificates.slice()
    };
  }

  // ---------- SDP ----------
  function directionFor(tr, isAnswer, remoteDirection) {
    if (tr.stopped) return "inactive";
    if (!isAnswer) return tr.direction;
    // Answer direction: intersect local wish with the
    // remote offer direction.
    var localSend = tr.direction === "sendrecv" ||
      tr.direction === "sendonly";
    var localRecv = tr.direction === "sendrecv" ||
      tr.direction === "recvonly";
    var remoteSend = remoteDirection === "sendrecv" ||
      remoteDirection === "sendonly";
    var remoteRecv = remoteDirection === "sendrecv" ||
      remoteDirection === "recvonly";
    var send = localSend && remoteRecv;
    var recv = localRecv && remoteSend;
    if (send && recv) return "sendrecv";
    if (send) return "sendonly";
    if (recv) return "recvonly";
    return "inactive";
  }
  function flipDirection(dir) {
    if (dir === "sendonly") return "recvonly";
    if (dir === "recvonly") return "sendonly";
    return dir;
  }
  function generateSdp(pc, type) {
    var isAnswer = type === "answer" ||
      type === "pranswer";
    pc.sdpVersion++;
    var lines = [];
    lines.push("v=0");
    lines.push("o=- " + pc.sessionId + " " +
      pc.sdpVersion + " IN IP4 127.0.0.1");
    lines.push("s=-");
    lines.push("t=0 0");
    var mids = [];
    pc.transceivers.forEach(function (tr) {
      if (tr.mid !== null) mids.push(tr.mid);
    });
    var hasData = pc.channels.length > 0 ||
      (isAnswer && pc.remoteHasData);
    if (hasData && pc.dataMid !== null) {
      mids.push(pc.dataMid);
    }
    if (mids.length) {
      lines.push("a=group:BUNDLE " + mids.join(" "));
    }
    lines.push("a=extmap-allow-mixed");
    lines.push("a=msid-semantic: WMS");
    pc.transceivers.forEach(function (tr) {
      if (tr.mid === null) return;
      var remoteDir = pc.remoteDirections[tr.mid] ||
        "sendrecv";
      var dir = directionFor(tr, isAnswer, remoteDir);
      tr.pendingDirection = dir;
      if (tr.kind === "audio") {
        lines.push("m=audio 9 UDP/TLS/RTP/SAVPF " +
          "111 103 104 9 0 8 126");
      } else {
        lines.push("m=video 9 UDP/TLS/RTP/SAVPF " +
          "96 97 102 103");
      }
      lines.push("c=IN IP4 0.0.0.0");
      lines.push("a=rtcp:9 IN IP4 0.0.0.0");
      appendCandidateLines(pc, lines);
      lines.push("a=ice-ufrag:" + pc.ufrag);
      lines.push("a=ice-pwd:" + pc.pwd);
      lines.push("a=ice-options:trickle");
      lines.push("a=fingerprint:sha-256 " +
        pc.fingerprint);
      lines.push("a=setup:" + (isAnswer ? "active"
        : "actpass"));
      lines.push("a=mid:" + tr.mid);
      lines.push("a=extmap:1 urn:ietf:params:rtp-" +
        "hdrext:ssrc-audio-level");
      lines.push("a=" + dir);
      lines.push("a=rtcp-mux");
      lines.push("a=rtcp-rsize");
      var senderSlotValue = senderSlots.get(tr.sender);
      var streamId = senderSlotValue.streams.length &&
        streamInternals
        ? streamInternals.streamInfo(
            senderSlotValue.streams[0]).id
        : "-";
      var trackId = senderSlotValue.track &&
        streamInternals
        ? streamInternals.trackInfo(
            senderSlotValue.track).id
        : "-";
      if (dir === "sendrecv" || dir === "sendonly") {
        lines.push("a=msid:" + streamId + " " + trackId);
      }
      if (tr.kind === "audio") {
        lines.push("a=rtpmap:111 opus/48000/2");
        lines.push("a=fmtp:111 minptime=10;" +
          "useinbandfec=1");
        lines.push("a=rtpmap:126 telephone-event/8000");
      } else {
        lines.push("a=rtpmap:96 VP8/90000");
        lines.push("a=rtcp-fb:96 goog-remb");
        lines.push("a=rtcp-fb:96 transport-cc");
        lines.push("a=rtcp-fb:96 ccm fir");
        lines.push("a=rtcp-fb:96 nack");
        lines.push("a=rtcp-fb:96 nack pli");
      }
      lines.push("a=ssrc:" + tr.ssrc + " cname:" +
        senderSlotValue.cname);
    });
    if (hasData) {
      lines.push("m=application 9 UDP/DTLS/SCTP " +
        "webrtc-datachannel");
      lines.push("c=IN IP4 0.0.0.0");
      appendCandidateLines(pc, lines);
      lines.push("a=ice-ufrag:" + pc.ufrag);
      lines.push("a=ice-pwd:" + pc.pwd);
      lines.push("a=ice-options:trickle");
      lines.push("a=fingerprint:sha-256 " +
        pc.fingerprint);
      lines.push("a=setup:" + (isAnswer ? "active"
        : "actpass"));
      lines.push("a=mid:" + pc.dataMid);
      lines.push("a=sctp-port:5000");
      lines.push("a=max-message-size:262144");
    }
    return lines.join("\r\n") + "\r\n";
  }
  function appendCandidateLines(pc, lines) {
    if (!pc.gatheredCandidates) return;
    pc.gatheredCandidates.forEach(function (cand) {
      lines.push("a=" + cand);
    });
    lines.push("a=end-of-candidates");
  }
  function parseSdp(sdp) {
    var out = {
      ufrag: null, pwd: null, fingerprint: null,
      setup: null, mlines: [], candidates: [],
      trickle: false
    };
    if (typeof sdp !== "string" ||
        sdp.indexOf("v=0") !== 0) {
      return null;
    }
    var current = null;
    sdp.split(/\r\n|\n/).forEach(function (line) {
      if (line.indexOf("m=") === 0) {
        var parts = line.slice(2).split(" ");
        current = {
          kind: parts[0], mid: null,
          direction: "sendrecv", msid: null,
          ufrag: null, fingerprint: null, setup: null,
          sctpPort: null, candidates: []
        };
        out.mlines.push(current);
        return;
      }
      if (line.indexOf("a=ice-ufrag:") === 0) {
        var ufrag = line.slice(12).trim();
        if (!out.ufrag) out.ufrag = ufrag;
        if (current) current.ufrag = ufrag;
      } else if (line.indexOf("a=ice-pwd:") === 0) {
        if (!out.pwd) out.pwd = line.slice(10).trim();
      } else if (line.indexOf("a=fingerprint:") === 0) {
        var fp = line.slice(14).trim();
        if (!out.fingerprint) out.fingerprint = fp;
        if (current) current.fingerprint = fp;
      } else if (line.indexOf("a=setup:") === 0) {
        var setup = line.slice(8).trim();
        if (!out.setup) out.setup = setup;
        if (current) current.setup = setup;
      } else if (line.indexOf("a=ice-options:") === 0) {
        if (line.indexOf("trickle") >= 0) {
          out.trickle = true;
        }
      } else if (current &&
          line.indexOf("a=mid:") === 0) {
        current.mid = line.slice(6).trim();
      } else if (current &&
          (line === "a=sendrecv" ||
           line === "a=sendonly" ||
           line === "a=recvonly" ||
           line === "a=inactive")) {
        current.direction = line.slice(2);
      } else if (current &&
          line.indexOf("a=msid:") === 0) {
        current.msid = line.slice(7).trim();
      } else if (current &&
          line.indexOf("a=sctp-port:") === 0) {
        current.sctpPort =
          Number(line.slice(12).trim());
      } else if (line.indexOf("a=candidate:") === 0) {
        var cand = line.slice(2).trim();
        out.candidates.push(cand);
        if (current) current.candidates.push(cand);
      }
    });
    return out;
  }

  // ---------- RTCPeerConnection ----------
  var pcSlots = new WeakMap();
  var PcProto = Object.create(EventTargetProto);
  var pcSlot = slotGetter(pcSlots, "RTCPeerConnection");
  // Same-realm loopback registry: ufrag -> pc slot.
  var loopbackRegistry = {};
  var livePeerConnections = [];
  var PcCtor = function RTCPeerConnection(config) {
    requireNew(this, PcCtor, "RTCPeerConnection");
    var parsed = parseConfiguration(config,
      "RTCPeerConnection constructor");
    var slot = newSlot({
      obj: this,
      config: parsed,
      closed: false,
      signalingState: "stable",
      iceGatheringState: "new",
      iceConnectionState: "new",
      connectionState: "new",
      currentLocal: null, pendingLocal: null,
      currentRemote: null, pendingRemote: null,
      transceivers: [],
      channels: [],
      dataMid: null,
      nextMid: 0,
      ufrag: randomToken(8),
      pwd: randomToken(24),
      fingerprint: parsed.certificates.length
        ? certSlots.get(parsed.certificates[0])
            .fingerprint
        : fingerprintValue(),
      sessionId: String(Math.floor(
        Math.random() * 9007199254740991)),
      sdpVersion: 0,
      peer: null,
      foreignRemote: false,
      remoteUfrag: null, remotePwd: null,
      remoteDirections: {},
      remoteHasData: false,
      canTrickle: null,
      gatheredCandidates: null,
      gatheringStarted: false,
      localCandidates: [],
      remoteCandidates: [],
      remoteCandidateReceived: false,
      endOfCandidatesReceived: false,
      connected: false,
      needNegotiation: false,
      negotiationQueued: false,
      sctp: null,
      channelsOpened: 0, channelsClosed: 0,
      identityPromise: null,
      iceRole: "unknown"
    });
    pcSlots.set(this, slot);
    loopbackRegistry[slot.ufrag] = slot;
    livePeerConnections.push(this);
    return this;
  };
  function descriptionGetter(member, field) {
    defGetter(PcProto, member, function () {
      var slot = pcSlot(this, member);
      var desc = slot[field];
      if (!desc) return null;
      // localDescription reflects gathered candidates.
      if (field === "pendingLocal" ||
          field === "currentLocal") {
        return makeDescription(desc.type,
          refreshLocalSdp(slot, desc));
      }
      return makeDescription(desc.type, desc.sdp);
    });
  }
  function refreshLocalSdp(slot, desc) {
    // Gathering completion rewrites the stored SDP
    // with candidate lines embedded (what a real
    // stack does as gathering progresses), so the
    // stored text is already current.
    void slot;
    return desc.sdp;
  }
  // localDescription = pending || current (spec).
  Object.defineProperty(PcProto, "localDescription", {
    get: function () {
      var slot = pcSlot(this, "localDescription");
      var desc = slot.pendingLocal || slot.currentLocal;
      if (!desc) return null;
      return makeDescription(desc.type,
        refreshLocalSdp(slot, desc));
    },
    enumerable: true, configurable: true
  });
  descriptionGetter("currentLocalDescription",
    "currentLocal");
  descriptionGetter("pendingLocalDescription",
    "pendingLocal");
  Object.defineProperty(PcProto, "remoteDescription", {
    get: function () {
      var slot = pcSlot(this, "remoteDescription");
      var desc = slot.pendingRemote ||
        slot.currentRemote;
      if (!desc) return null;
      return makeDescription(desc.type, desc.sdp);
    },
    enumerable: true, configurable: true
  });
  descriptionGetter("currentRemoteDescription",
    "currentRemote");
  descriptionGetter("pendingRemoteDescription",
    "pendingRemote");
  ["signalingState", "iceGatheringState",
   "iceConnectionState", "connectionState"].forEach(
    function (name) {
      defGetter(PcProto, name, function () {
        return pcSlot(this, name)[name];
      });
    });
  defGetter(PcProto, "canTrickleIceCandidates",
    function () {
      return pcSlot(this, "canTrickleIceCandidates")
        .canTrickle;
    });
  defGetter(PcProto, "peerIdentity", function () {
    var slot = pcSlot(this, "peerIdentity");
    if (!slot.identityPromise) {
      slot.identityPromise = Promise.reject(domError(
        "NotSupportedError",
        "RTCPeerConnection.peerIdentity: no identity " +
        "provider is available in this host"));
      // Avoid unhandled-rejection noise when unread.
      slot.identityPromise.catch(function () {});
    }
    return slot.identityPromise;
  });
  defGetter(PcProto, "idpLoginUrl", function () {
    pcSlot(this, "idpLoginUrl");
    return null;
  });
  defGetter(PcProto, "idpErrorInfo", function () {
    pcSlot(this, "idpErrorInfo");
    return null;
  });
  defGetter(PcProto, "sctp", function () {
    return pcSlot(this, "sctp").sctp;
  });
  defMethod(PcProto, "getConfiguration", function () {
    return copyConfiguration(
      pcSlot(this, "getConfiguration").config);
  }, 0);
  defMethod(PcProto, "setConfiguration",
    function (config) {
      var slot = pcSlot(this, "setConfiguration");
      if (slot.closed) {
        throw domError("InvalidStateError",
          "RTCPeerConnection.setConfiguration: peer " +
          "connection is closed");
      }
      var parsed = parseConfiguration(config,
        "RTCPeerConnection.setConfiguration");
      if (parsed.bundlePolicy !==
            slot.config.bundlePolicy ||
          parsed.rtcpMuxPolicy !==
            slot.config.rtcpMuxPolicy ||
          parsed.certificates.length !==
            slot.config.certificates.length) {
        throw domError("InvalidModificationError",
          "RTCPeerConnection.setConfiguration: " +
          "bundlePolicy, rtcpMuxPolicy and " +
          "certificates cannot change");
      }
      slot.config = parsed;
      return undefined;
    }, 1);
  ["onnegotiationneeded", "onicecandidate",
   "onicecandidateerror", "onsignalingstatechange",
   "oniceconnectionstatechange",
   "onicegatheringstatechange",
   "onconnectionstatechange", "ondatachannel",
   "ontrack"].forEach(function (handler) {
    defHandler(PcProto, pcSlot, handler);
  });
  defEventMethods(PcProto, "RTCPeerConnection", pcSlot);

  // ---------- negotiation / gathering / connect ----------
  function markNegotiationNeeded(pc) {
    if (pc.closed) return;
    pc.needNegotiation = true;
    flushNegotiationNeeded(pc);
  }
  function flushNegotiationNeeded(pc) {
    if (pc.closed || !pc.needNegotiation) return;
    if (pc.signalingState !== "stable" ||
        pc.negotiationQueued) {
      return;
    }
    pc.negotiationQueued = true;
    queueTask(function () {
      pc.negotiationQueued = false;
      if (pc.closed || !pc.needNegotiation ||
          pc.signalingState !== "stable") {
        return;
      }
      pc.needNegotiation = false;
      fireEvent(pc.obj, pc,
        new G.Event("negotiationneeded"));
    });
  }
  function setSignalingState(pc, state) {
    if (pc.signalingState === state) return;
    pc.signalingState = state;
    queueTask(function () {
      fireEvent(pc.obj, pc,
        new G.Event("signalingstatechange"));
    });
    if (state === "stable") flushNegotiationNeeded(pc);
  }
  function setIceConnectionState(pc, state) {
    if (pc.iceConnectionState === state) return;
    pc.iceConnectionState = state;
    pc.transceivers.forEach(function (tr) {
      var iceSlot = IceTransportIface.slots.get(tr.ice);
      if (iceSlot && iceSlot.state !== state) {
        iceSlot.state = state;
        fireEvent(tr.ice, iceSlot,
          new G.Event("statechange"));
      }
    });
    queueTask(function () {
      fireEvent(pc.obj, pc,
        new G.Event("iceconnectionstatechange"));
    });
  }
  function setConnectionState(pc, state) {
    if (pc.connectionState === state) return;
    pc.connectionState = state;
    var dtlsState = state === "connected" ? "connected"
      : state === "connecting" ? "connecting"
      : state === "closed" ? "closed" : "failed";
    pc.transceivers.forEach(function (tr) {
      setTransportState(DtlsTransportIface, tr.dtls,
        dtlsState);
    });
    if (pc.sctp) {
      setTransportState(SctpTransportIface, pc.sctp,
        state === "connected" ? "connected"
        : state === "connecting" ? "connecting"
        : "closed");
    }
    queueTask(function () {
      fireEvent(pc.obj, pc,
        new G.Event("connectionstatechange"));
    });
  }
  function hostCandidateString(pc) {
    var port = 50000 + (idCounter % 10000);
    return "candidate:1 1 udp 2122260223 127.0.0.1 " +
      port + " typ host generation 0 ufrag " + pc.ufrag +
      " network-id 1";
  }
  function startGathering(pc) {
    if (pc.gatheringStarted || pc.closed) return;
    pc.gatheringStarted = true;
    queueTask(function () {
      if (pc.closed) return;
      pc.iceGatheringState = "gathering";
      pc.transceivers.forEach(function (tr) {
        var iceSlot = IceTransportIface.slots.get(tr.ice);
        if (iceSlot) {
          iceSlot.gatheringState = "gathering";
          fireEvent(tr.ice, iceSlot,
            new G.Event("gatheringstatechange"));
        }
      });
      fireEvent(pc.obj, pc,
        new G.Event("icegatheringstatechange"));
      queueTask(function () {
        if (pc.closed) return;
        var relayOnly =
          pc.config.iceTransportPolicy === "relay";
        if (relayOnly) {
          // No TURN host: gathering honestly yields no
          // candidates.
          fireEvent(pc.obj, pc, IceErrorEventIface.make(
            "icecandidateerror", {
              address: null, port: null,
              url: pc.config.iceServers.length
                ? pc.config.iceServers[0].urls[0] : null,
              errorCode: 701,
              errorText: "no TURN host is available " +
                "in this browser; relay candidates " +
                "cannot be gathered"
            }));
          pc.gatheredCandidates = [];
        } else {
          var cand = hostCandidateString(pc);
          pc.gatheredCandidates = [cand];
          var mid = firstMid(pc);
          var candidateObj = makeCandidate({
            candidate: cand,
            sdpMid: mid,
            sdpMLineIndex: 0,
            usernameFragment: pc.ufrag
          });
          pc.localCandidates.push(candidateObj);
          pc.transceivers.forEach(function (tr) {
            var iceSlot =
              IceTransportIface.slots.get(tr.ice);
            if (iceSlot) {
              iceSlot.localCandidates =
                pc.localCandidates.slice();
            }
          });
          fireEvent(pc.obj, pc, IceEventIface.make(
            "icecandidate",
            { candidate: candidateObj, url: null }));
        }
        fireEvent(pc.obj, pc, IceEventIface.make(
          "icecandidate", { candidate: null, url: null }));
        pc.iceGatheringState = "complete";
        pc.transceivers.forEach(function (tr) {
          var iceSlot =
            IceTransportIface.slots.get(tr.ice);
          if (iceSlot) {
            iceSlot.gatheringState = "complete";
            fireEvent(tr.ice, iceSlot,
              new G.Event("gatheringstatechange"));
          }
        });
        fireEvent(pc.obj, pc,
          new G.Event("icegatheringstatechange"));
        // Embed gathered candidates in the stored local
        // description (non-trickle signalling path).
        [pc.pendingLocal, pc.currentLocal].forEach(
          function (desc) {
            if (desc) {
              desc.sdp = generateSdp(pc, desc.type);
            }
          });
        maybeConnect(pc);
        maybeFailForeign(pc);
      });
    });
  }
  function firstMid(pc) {
    if (pc.transceivers.length &&
        pc.transceivers[0].mid !== null) {
      return pc.transceivers[0].mid;
    }
    return pc.dataMid;
  }
  function ensureSctp(pc) {
    if (pc.sctp) return pc.sctp;
    var transports = makeTransports(pc);
    pc.sctp = SctpTransportIface.make({
      state: pc.connected ? "connected" : "connecting",
      maxMessageSize: 262144,
      maxChannels: null,
      transport: transports.dtls
    });
    return pc.sctp;
  }
  function maybeConnect(pc) {
    if (pc.closed || pc.connected || !pc.peer) return;
    var peer = pc.peer;
    if (peer.closed || peer.peer !== pc) return;
    if (pc.signalingState !== "stable" ||
        peer.signalingState !== "stable") {
      return;
    }
    if (!pc.currentLocal || !pc.currentRemote ||
        !peer.currentLocal || !peer.currentRemote) {
      return;
    }
    if (!pc.remoteCandidateReceived ||
        !peer.remoteCandidateReceived) {
      return;
    }
    // Both descriptions + candidates exchanged through
    // the page's signalling: the loopback connects.
    [pc, peer].forEach(function (side) {
      setIceConnectionState(side, "checking");
      setConnectionState(side, "connecting");
    });
    queueTask(function () {
      if (pc.closed || peer.closed) return;
      pc.connected = true;
      peer.connected = true;
      [pc, peer].forEach(function (side) {
        side.iceRole = side === pc ? "controlling"
          : "controlled";
        side.transceivers.forEach(function (tr) {
          var iceSlot =
            IceTransportIface.slots.get(tr.ice);
          if (iceSlot) {
            iceSlot.role = side.iceRole;
            iceSlot.selectedPair = {
              local: side.localCandidates[0] || null,
              remote: side.remoteCandidates[0] || null
            };
            fireEvent(tr.ice, iceSlot, new G.Event(
              "selectedcandidatepairchange"));
          }
        });
        setIceConnectionState(side, "connected");
        setConnectionState(side, "connected");
      });
      openDataChannels(pc, peer);
      pc.transceivers.forEach(updateRemoteTrackMute);
      peer.transceivers.forEach(updateRemoteTrackMute);
    });
  }
  function maybeFailForeign(pc) {
    if (pc.closed || pc.connected || pc.peer) return;
    if (!pc.foreignRemote) return;
    if (!pc.currentLocal && !pc.pendingLocal) return;
    if (!pc.remoteCandidateReceived &&
        !pc.endOfCandidatesReceived) {
      return;
    }
    if (pc.iceGatheringState !== "complete") return;
    // No host ICE/DTLS transport exists, so a foreign
    // peer can never connect. Fail visibly instead of
    // hanging in checking forever.
    setIceConnectionState(pc, "checking");
    setConnectionState(pc, "connecting");
    queueTask(function () {
      if (pc.closed || pc.connected || pc.peer) return;
      setIceConnectionState(pc, "disconnected");
      setConnectionState(pc, "disconnected");
      queueTask(function () {
        if (pc.closed || pc.connected || pc.peer) {
          return;
        }
        setIceConnectionState(pc, "failed");
        setConnectionState(pc, "failed");
        pc.channels.forEach(function (channel) {
          var slot = channelSlots.get(channel);
          if (slot && slot.readyState === "connecting") {
            fireEvent(channel, slot, ErrorEventIface.make(
              "error", { error: new RTCErrorCtor({
                errorDetail: "data-channel-failure"
              }, "ICE failed: no host transport can " +
                "reach the remote peer") }));
            closeChannel(channel, slot, false);
          }
        });
      });
    });
  }
  function openDataChannels(pc, peer) {
    // Pair non-negotiated channels: the offerer's
    // channels get even ids, the answerer's odd ids,
    // and each side receives a remote channel object
    // announced via ondatachannel.
    pairChannels(pc, peer);
    pairChannels(peer, pc);
    [pc, peer].forEach(function (side) {
      side.channels.forEach(function (channel) {
        var slot = channelSlots.get(channel);
        if (slot.readyState === "connecting" &&
            slot.peerChannel) {
          slot.readyState = "open";
          side.channelsOpened++;
          queueTask(function () {
            fireEvent(channel, slot, new G.Event("open"));
          });
        }
      });
    });
  }
  function pairChannels(from, to) {
    // Deterministic ids by creation order on the
    // creating side; parity by offerer/answerer role.
    var base = from.wasOfferer ? 0 : 1;
    var index = from.nextChannelIndex || 0;
    from.channels.slice().forEach(function (channel) {
      var slot = channelSlots.get(channel);
      if (slot.announced) return;
      if (slot.negotiated) {
        // Match a negotiated channel with the same id
        // on the peer, if it created one.
        for (var i = 0; i < to.channels.length; i++) {
          var other = channelSlots.get(to.channels[i]);
          if (other.negotiated &&
              other.id === slot.id &&
              !other.peerChannel) {
            slot.peerChannel = to.channels[i];
            other.peerChannel = channel;
            slot.announced = true;
            other.announced = true;
            break;
          }
        }
        return;
      }
      slot.id = base + index * 2;
      index++;
      from.nextChannelIndex = index;
      slot.announced = true;
      var remote = makeChannel(to, slot.label, {
        ordered: slot.ordered,
        maxPacketLifeTime:
          slot.maxPacketLifeTime === null
            ? undefined : slot.maxPacketLifeTime,
        maxRetransmits: slot.maxRetransmits === null
          ? undefined : slot.maxRetransmits,
        protocol: slot.protocol,
        negotiated: false
      });
      var remoteSlot = channelSlots.get(remote);
      remoteSlot.id = slot.id;
      remoteSlot.announced = true;
      slot.peerChannel = remote;
      remoteSlot.peerChannel = channel;
      to.channels.push(remote);
      queueTask(function () {
        fireEvent(to.obj, to, DataChannelEventIface.make(
          "datachannel", { channel: remote }));
      });
    });
  }

  // ---------- offer / answer / descriptions ----------
  function assignMids(pc) {
    pc.transceivers.forEach(function (tr) {
      if (tr.mid === null && !tr.stopped) {
        tr.mid = String(pc.nextMid++);
      }
    });
    if (pc.channels.length && pc.dataMid === null) {
      pc.dataMid = String(pc.nextMid++);
    }
  }
  function closedReject(pc, member) {
    return Promise.reject(domError("InvalidStateError",
      "RTCPeerConnection." + member +
      ": peer connection is closed"));
  }
  defMethod(PcProto, "createOffer", function (options) {
    var pc = pcSlot(this, "createOffer");
    if (pc.closed) return closedReject(pc, "createOffer");
    var opts = options || {};
    if (typeof opts !== "object") {
      return Promise.reject(new TypeError(
        "RTCPeerConnection.createOffer: options is " +
        "not an object"));
    }
    if (opts.iceRestart) restartIceInternal(pc);
    // Legacy offerToReceiveAudio/Video create recvonly
    // transceivers when none of that kind exists.
    [["offerToReceiveAudio", "audio"],
     ["offerToReceiveVideo", "video"]].forEach(
      function (pair) {
        if (opts[pair[0]] &&
            !pc.transceivers.some(function (tr) {
              return tr.kind === pair[1] && !tr.stopped;
            })) {
          pc.transceivers.push(makeTransceiver(pc,
            pair[1], "recvonly", null, []));
        }
      });
    assignMids(pc);
    return Promise.resolve(makeDescription("offer",
      generateSdp(pc, "offer")));
  }, 0);
  defMethod(PcProto, "createAnswer", function (options) {
    var pc = pcSlot(this, "createAnswer");
    if (pc.closed) {
      return closedReject(pc, "createAnswer");
    }
    if (pc.signalingState !== "have-remote-offer" &&
        pc.signalingState !== "have-local-pranswer") {
      return Promise.reject(domError(
        "InvalidStateError",
        "RTCPeerConnection.createAnswer: no remote " +
        "offer to answer (signalingState is " +
        pc.signalingState + ")"));
    }
    assignMids(pc);
    return Promise.resolve(makeDescription("answer",
      generateSdp(pc, "answer")));
  }, 0);
  defMethod(PcProto, "setLocalDescription",
    function (description) {
      var pc = pcSlot(this, "setLocalDescription");
      if (pc.closed) {
        return closedReject(pc, "setLocalDescription");
      }
      var desc;
      try {
        if (description === undefined ||
            description === null) {
          var type = pc.signalingState ===
              "have-remote-offer" ||
            pc.signalingState === "have-local-pranswer"
            ? "answer" : "offer";
          assignMids(pc);
          desc = { type: type,
            sdp: generateSdp(pc, type) };
        } else {
          desc = descriptionInit(description,
            "RTCPeerConnection", "setLocalDescription");
          if (desc.type !== "rollback" && !desc.sdp) {
            assignMids(pc);
            desc.sdp = generateSdp(pc, desc.type);
          }
        }
      } catch (e) {
        return Promise.reject(e);
      }
      var state = pc.signalingState;
      if (desc.type === "rollback") {
        if (state !== "have-local-offer" &&
            state !== "have-local-pranswer") {
          return Promise.reject(domError(
            "InvalidStateError",
            "RTCPeerConnection.setLocalDescription: " +
            "rollback is not valid in state " + state));
        }
        pc.pendingLocal = null;
        setSignalingState(pc, "stable");
        return Promise.resolve(undefined);
      }
      if (desc.type === "offer") {
        if (state !== "stable" &&
            state !== "have-local-offer") {
          return Promise.reject(domError(
            "InvalidStateError",
            "RTCPeerConnection.setLocalDescription: " +
            "offer is not valid in state " + state));
        }
        pc.pendingLocal = desc;
        pc.wasOfferer = true;
        pc.needNegotiation = false;
        setSignalingState(pc, "have-local-offer");
      } else if (desc.type === "pranswer") {
        if (state !== "have-remote-offer") {
          return Promise.reject(domError(
            "InvalidStateError",
            "RTCPeerConnection.setLocalDescription: " +
            "pranswer is not valid in state " + state));
        }
        pc.pendingLocal = desc;
        setSignalingState(pc, "have-local-pranswer");
      } else { // answer
        if (state !== "have-remote-offer" &&
            state !== "have-local-pranswer") {
          return Promise.reject(domError(
            "InvalidStateError",
            "RTCPeerConnection.setLocalDescription: " +
            "answer is not valid in state " + state));
        }
        pc.currentLocal = desc;
        pc.pendingLocal = null;
        pc.currentRemote = pc.pendingRemote;
        pc.pendingRemote = null;
        pc.wasOfferer = false;
        pc.needNegotiation = false;
        applyCurrentDirections(pc);
        setSignalingState(pc, "stable");
      }
      startGathering(pc);
      maybeConnect(pc);
      maybeFailForeign(pc);
      return Promise.resolve(undefined);
    }, 0);
  defMethod(PcProto, "setRemoteDescription",
    function (description) {
      var pc = pcSlot(this, "setRemoteDescription");
      if (pc.closed) {
        return closedReject(pc, "setRemoteDescription");
      }
      var desc;
      try {
        desc = descriptionInit(description,
          "RTCPeerConnection", "setRemoteDescription");
      } catch (e) {
        return Promise.reject(e);
      }
      var state = pc.signalingState;
      if (desc.type === "rollback") {
        if (state !== "have-remote-offer" &&
            state !== "have-remote-pranswer") {
          return Promise.reject(domError(
            "InvalidStateError",
            "RTCPeerConnection.setRemoteDescription: " +
            "rollback is not valid in state " + state));
        }
        pc.pendingRemote = null;
        setSignalingState(pc, "stable");
        return Promise.resolve(undefined);
      }
      var parsed = parseSdp(desc.sdp);
      if (!parsed || !parsed.ufrag) {
        return Promise.reject(domError(
          "OperationError",
          "RTCPeerConnection.setRemoteDescription: " +
          "failed to parse SDP"));
      }
      if (parsed.ufrag === pc.ufrag) {
        return Promise.reject(domError(
          "OperationError",
          "RTCPeerConnection.setRemoteDescription: " +
          "a peer connection cannot connect to itself"));
      }
      var valid = desc.type === "offer"
        ? state === "stable" ||
          state === "have-remote-offer"
        : desc.type === "pranswer"
          ? state === "have-local-offer"
          : state === "have-local-offer" ||
            state === "have-remote-pranswer";
      if (!valid) {
        return Promise.reject(domError(
          "InvalidStateError",
          "RTCPeerConnection.setRemoteDescription: " +
          desc.type + " is not valid in state " +
          state));
      }
      pc.remoteUfrag = parsed.ufrag;
      pc.remotePwd = parsed.pwd;
      pc.canTrickle = parsed.trickle;
      pc.remoteHasData = parsed.mlines.some(
        function (m) { return m.kind === "application"; });
      if (pc.remoteHasData) ensureSctp(pc);
      var peer = loopbackRegistry[parsed.ufrag] || null;
      if (peer && !peer.closed) {
        pc.peer = peer;
        pc.foreignRemote = false;
      } else {
        pc.peer = null;
        pc.foreignRemote = true;
      }
      applyRemoteMlines(pc, parsed);
      if (parsed.candidates.length) {
        pc.remoteCandidateReceived = true;
        parsed.candidates.forEach(function (cand) {
          pc.remoteCandidates.push(makeCandidate({
            candidate: cand,
            usernameFragment: parsed.ufrag
          }));
        });
        pc.endOfCandidatesReceived = true;
      }
      if (desc.type === "offer") {
        pc.pendingRemote = desc;
        pc.wasOfferer = false;
        setSignalingState(pc, "have-remote-offer");
      } else if (desc.type === "pranswer") {
        pc.pendingRemote = desc;
        setSignalingState(pc, "have-remote-pranswer");
      } else {
        pc.currentRemote = desc;
        pc.pendingRemote = null;
        pc.currentLocal = pc.pendingLocal;
        pc.pendingLocal = null;
        pc.wasOfferer = true;
        applyCurrentDirections(pc);
        setSignalingState(pc, "stable");
      }
      maybeConnect(pc);
      maybeFailForeign(pc);
      return Promise.resolve(undefined);
    }, 1);
  function applyCurrentDirections(pc) {
    pc.transceivers.forEach(function (tr) {
      if (tr.pendingDirection) {
        tr.currentDirection = tr.pendingDirection;
      } else if (tr.mid !== null &&
          pc.remoteDirections[tr.mid]) {
        tr.currentDirection = flipDirection(
          pc.remoteDirections[tr.mid]);
      }
    });
  }
  function applyRemoteMlines(pc, parsed) {
    parsed.mlines.forEach(function (mline) {
      if (mline.mid === null) return;
      pc.remoteDirections[mline.mid] = mline.direction;
      if (mline.kind === "application") {
        if (pc.dataMid === null) {
          pc.dataMid = mline.mid;
          var n = Number(mline.mid);
          if (isFinite(n) && n >= pc.nextMid) {
            pc.nextMid = n + 1;
          }
        }
        return;
      }
      if (mline.kind !== "audio" &&
          mline.kind !== "video") {
        return;
      }
      var tr = null;
      pc.transceivers.forEach(function (candidate) {
        if (candidate.mid === mline.mid) tr = candidate;
      });
      if (!tr) {
        // Reuse an unassociated transceiver of the
        // same kind, else create one.
        pc.transceivers.forEach(function (candidate) {
          if (!tr && candidate.mid === null &&
              candidate.kind === mline.kind &&
              !candidate.stopped) {
            tr = candidate;
          }
        });
      }
      if (!tr) {
        tr = makeTransceiver(pc, mline.kind,
          flipDirection(mline.direction), null, []);
        pc.transceivers.push(tr);
      }
      tr.mid = mline.mid;
      var midNumber = Number(mline.mid);
      if (isFinite(midNumber) &&
          midNumber >= pc.nextMid) {
        pc.nextMid = midNumber + 1;
      }
      var remoteSends = mline.direction === "sendrecv" ||
        mline.direction === "sendonly";
      if (remoteSends && !tr.announced) {
        tr.announced = true;
        announceRemoteTrack(pc, tr, mline);
      }
    });
  }
  function announceRemoteTrack(pc, tr, mline) {
    var receiver = receiverSlots.get(tr.receiver);
    var track = receiver.track;
    if (!track || !streamInternals) return;
    // Label the remote track from the paired sender
    // when this is a loopback peer.
    if (pc.peer) {
      var peerTr = findPairedTransceiver(pc, tr);
      if (peerTr) {
        var senderTrack =
          senderSlots.get(peerTr.sender).track;
        if (senderTrack) {
          var info = streamInternals.trackInfo(
            senderTrack);
          streamInternals.setTrackLabel(track,
            info.label);
          streamInternals.setTrackMuted(track,
            streamInternals.trackInfo(senderTrack)
              .readyState !== "live");
        }
      }
    }
    var streams = [];
    if (mline.msid && mline.msid !== "-") {
      var streamId = mline.msid.split(" ")[0];
      var stream = pc.remoteStreamsById &&
        pc.remoteStreamsById[streamId];
      if (!stream) {
        stream = new G.MediaStream([track]);
        if (!pc.remoteStreamsById) {
          pc.remoteStreamsById = {};
        }
        pc.remoteStreamsById[streamId] = stream;
      } else if (stream.getTrackById(
          streamInternals.trackInfo(track).id) ===
          null) {
        stream.addTrack(track);
      }
      streams = [stream];
    }
    tr.remoteStreams = streams;
    queueTask(function () {
      if (pc.closed) return;
      fireEvent(pc.obj, pc, TrackEventIface.make(
        "track", {
          receiver: tr.receiver,
          track: track,
          streams: streams,
          transceiver: tr.obj
        }));
    });
  }
  defMethod(PcProto, "addIceCandidate",
    function (candidate) {
      var pc = pcSlot(this, "addIceCandidate");
      if (pc.closed) {
        return closedReject(pc, "addIceCandidate");
      }
      if (!pc.pendingRemote && !pc.currentRemote) {
        return Promise.reject(domError(
          "InvalidStateError",
          "RTCPeerConnection.addIceCandidate: no " +
          "remote description has been set"));
      }
      if (candidate === undefined || candidate === null ||
          (typeof candidate === "object" &&
           (!candidate.candidate ||
            candidate.candidate === ""))) {
        pc.endOfCandidatesReceived = true;
        maybeFailForeign(pc);
        return Promise.resolve(undefined);
      }
      var init = candSlots.get(candidate)
        ? candSlots.get(candidate) : candidate;
      if (!init || typeof init !== "object" ||
          typeof init.candidate !== "string") {
        return Promise.reject(new TypeError(
          "RTCPeerConnection.addIceCandidate: " +
          "argument is not an RTCIceCandidateInit"));
      }
      var parsed = parseCandidateString(init.candidate);
      if (!parsed.foundation || !parsed.address) {
        return Promise.reject(domError(
          "OperationError",
          "RTCPeerConnection.addIceCandidate: failed " +
          "to parse candidate"));
      }
      var ufrag = init.usernameFragment ||
        parsed.usernameFragment;
      if (ufrag && pc.remoteUfrag &&
          ufrag !== pc.remoteUfrag) {
        return Promise.reject(domError(
          "OperationError",
          "RTCPeerConnection.addIceCandidate: " +
          "candidate usernameFragment does not match " +
          "the remote description"));
      }
      if (init.sdpMid !== undefined &&
          init.sdpMid !== null) {
        var knownMid = pc.transceivers.some(
          function (tr) {
            return tr.mid === String(init.sdpMid);
          }) || pc.dataMid === String(init.sdpMid);
        if (!knownMid) {
          return Promise.reject(domError(
            "OperationError",
            "RTCPeerConnection.addIceCandidate: " +
            "sdpMid '" + init.sdpMid +
            "' does not match any m-line"));
        }
      }
      pc.remoteCandidateReceived = true;
      pc.remoteCandidates.push(makeCandidate({
        candidate: init.candidate,
        sdpMid: init.sdpMid === undefined ? null
          : init.sdpMid,
        sdpMLineIndex: init.sdpMLineIndex ===
          undefined ? null : init.sdpMLineIndex,
        usernameFragment: ufrag
      }));
      pc.transceivers.forEach(function (tr) {
        var iceSlot = IceTransportIface.slots.get(tr.ice);
        if (iceSlot) {
          iceSlot.remoteCandidates =
            pc.remoteCandidates.slice();
        }
      });
      maybeConnect(pc);
      maybeFailForeign(pc);
      return Promise.resolve(undefined);
    }, 0);
  function restartIceInternal(pc) {
    delete loopbackRegistry[pc.ufrag];
    pc.ufrag = randomToken(8);
    pc.pwd = randomToken(24);
    loopbackRegistry[pc.ufrag] = pc;
    pc.gatheringStarted = false;
    pc.gatheredCandidates = null;
    pc.localCandidates = [];
    pc.iceGatheringState = "new";
    if (pc.connected) {
      pc.connected = false;
      if (pc.peer) pc.peer.connected = false;
    }
  }
  defMethod(PcProto, "restartIce", function () {
    var pc = pcSlot(this, "restartIce");
    if (pc.closed) return undefined;
    restartIceInternal(pc);
    markNegotiationNeeded(pc);
    return undefined;
  }, 0);
  defMethod(PcProto, "close", function () {
    var pc = pcSlot(this, "close");
    if (pc.closed) return undefined;
    pc.closed = true;
    delete loopbackRegistry[pc.ufrag];
    pc.signalingState = "closed";
    pc.iceConnectionState = "closed";
    pc.connectionState = "closed";
    pc.iceGatheringState = "complete";
    var peer = pc.peer;
    pc.channels.slice().forEach(function (channel) {
      var slot = channelSlots.get(channel);
      if (slot) closeChannel(channel, slot, false);
    });
    queueTask(function () {
      fireEvent(pc.obj, pc,
        new G.Event("signalingstatechange"));
    });
    if (peer && !peer.closed && peer.connected) {
      peer.connected = false;
      setIceConnectionState(peer, "disconnected");
      setConnectionState(peer, "disconnected");
      peer.channels.slice().forEach(function (channel) {
        var slot = channelSlots.get(channel);
        if (slot && slot.readyState === "open") {
          closeChannel(channel, slot, false);
        }
      });
      if (streamInternals) {
        peer.transceivers.forEach(function (tr) {
          var track =
            receiverSlots.get(tr.receiver).track;
          if (track) {
            streamInternals.setTrackMuted(track, true);
            streamInternals.endTrack(track);
          }
        });
      }
      queueTask(function () {
        if (!peer.closed && !peer.connected) {
          setIceConnectionState(peer, "failed");
          setConnectionState(peer, "failed");
        }
      });
    }
    return undefined;
  }, 0);

  // ---------- tracks / transceivers / channels ----------
  defMethod(PcProto, "addTrack", function (track) {
    var pc = pcSlot(this, "addTrack");
    if (pc.closed) {
      throw domError("InvalidStateError",
        "RTCPeerConnection.addTrack: peer connection " +
        "is closed");
    }
    if (!isTrack(track)) {
      throw new TypeError(
        "RTCPeerConnection.addTrack: argument is not " +
        "a MediaStreamTrack");
    }
    var streams = [];
    for (var i = 1; i < arguments.length; i++) {
      if (!isStream(arguments[i])) {
        throw new TypeError(
          "RTCPeerConnection.addTrack: stream argument " +
          "is not a MediaStream");
      }
      streams.push(arguments[i]);
    }
    var existing = null;
    pc.transceivers.forEach(function (tr) {
      if (senderSlots.get(tr.sender).track === track &&
          !tr.stopped) {
        existing = tr;
      }
    });
    if (existing) {
      throw domError("InvalidAccessError",
        "RTCPeerConnection.addTrack: a sender already " +
        "exists for this track");
    }
    // Reuse a recvonly transceiver of the same kind
    // with no sender track (spec addTrack behaviour).
    var reuse = null;
    pc.transceivers.forEach(function (tr) {
      if (!reuse && !tr.stopped &&
          tr.kind === trackKind(track) &&
          !senderSlots.get(tr.sender).track &&
          (tr.direction === "recvonly" ||
           tr.direction === "inactive")) {
        reuse = tr;
      }
    });
    if (reuse) {
      var slot = senderSlots.get(reuse.sender);
      slot.track = track;
      slot.streams = streams;
      reuse.direction = reuse.direction === "recvonly"
        ? "sendrecv" : "sendonly";
      markNegotiationNeeded(pc);
      return reuse.sender;
    }
    var tr = makeTransceiver(pc, trackKind(track),
      "sendrecv", track, streams);
    pc.transceivers.push(tr);
    markNegotiationNeeded(pc);
    return tr.sender;
  }, 1);
  defMethod(PcProto, "removeTrack", function (sender) {
    var pc = pcSlot(this, "removeTrack");
    if (pc.closed) {
      throw domError("InvalidStateError",
        "RTCPeerConnection.removeTrack: peer " +
        "connection is closed");
    }
    var slot = senderSlots.get(sender);
    if (!slot || slot.transceiver.pc !== pc) {
      throw domError("InvalidAccessError",
        "RTCPeerConnection.removeTrack: sender does " +
        "not belong to this peer connection");
    }
    var tr = slot.transceiver;
    slot.track = null;
    slot.streams = [];
    if (tr.direction === "sendrecv") {
      tr.direction = "recvonly";
    } else if (tr.direction === "sendonly") {
      tr.direction = "inactive";
    }
    updateRemoteTrackMute(tr);
    markNegotiationNeeded(pc);
    return undefined;
  }, 1);
  defMethod(PcProto, "addTransceiver",
    function (trackOrKind, init) {
      var pc = pcSlot(this, "addTransceiver");
      if (pc.closed) {
        throw domError("InvalidStateError",
          "RTCPeerConnection.addTransceiver: peer " +
          "connection is closed");
      }
      var kind;
      var track = null;
      if (typeof trackOrKind === "string") {
        kind = trackOrKind;
        if (kind !== "audio" && kind !== "video") {
          throw new TypeError(
            "RTCPeerConnection.addTransceiver: '" +
            kind + "' is not a valid track kind");
        }
      } else if (isTrack(trackOrKind)) {
        track = trackOrKind;
        kind = trackKind(track);
      } else {
        throw new TypeError(
          "RTCPeerConnection.addTransceiver: argument " +
          "is not a MediaStreamTrack or kind string");
      }
      var direction = track ? "sendrecv" : "recvonly";
      var streams = [];
      var encodings = null;
      if (init !== undefined && init !== null) {
        if (typeof init !== "object") {
          throw new TypeError(
            "RTCPeerConnection.addTransceiver: init " +
            "is not an object");
        }
        if (init.direction !== undefined) {
          direction = domString(init.direction);
          if (DIRECTIONS.indexOf(direction) < 0 ||
              direction === "stopped") {
            throw new TypeError(
              "RTCPeerConnection.addTransceiver: '" +
              direction + "' is not a valid direction");
          }
        }
        if (init.streams !== undefined) {
          if (!Array.isArray(init.streams)) {
            throw new TypeError(
              "RTCPeerConnection.addTransceiver: " +
              "streams is not a sequence");
          }
          init.streams.forEach(function (stream) {
            if (!isStream(stream)) {
              throw new TypeError(
                "RTCPeerConnection.addTransceiver: " +
                "streams entry is not a MediaStream");
            }
          });
          streams = init.streams.slice();
        }
        if (init.sendEncodings !== undefined) {
          if (!Array.isArray(init.sendEncodings)) {
            throw new TypeError(
              "RTCPeerConnection.addTransceiver: " +
              "sendEncodings is not a sequence");
          }
          encodings = init.sendEncodings.map(
            function (e) {
              var copy = { active: true };
              Object.keys(e || {}).forEach(
                function (k) { copy[k] = e[k]; });
              return copy;
            });
          if (!encodings.length) encodings = null;
        }
      }
      var tr = makeTransceiver(pc, kind, direction,
        track, streams);
      if (encodings) {
        senderSlots.get(tr.sender).encodings = encodings;
      }
      pc.transceivers.push(tr);
      markNegotiationNeeded(pc);
      return tr.obj;
    }, 1);
  defMethod(PcProto, "getSenders", function () {
    var pc = pcSlot(this, "getSenders");
    return pc.transceivers.map(function (tr) {
      return tr.sender;
    });
  }, 0);
  defMethod(PcProto, "getReceivers", function () {
    var pc = pcSlot(this, "getReceivers");
    return pc.transceivers.map(function (tr) {
      return tr.receiver;
    });
  }, 0);
  defMethod(PcProto, "getTransceivers", function () {
    var pc = pcSlot(this, "getTransceivers");
    return pc.transceivers.map(function (tr) {
      return tr.obj;
    });
  }, 0);
  defMethod(PcProto, "createDataChannel",
    function (label, options) {
      var pc = pcSlot(this, "createDataChannel");
      if (pc.closed) {
        throw domError("InvalidStateError",
          "RTCPeerConnection.createDataChannel: peer " +
          "connection is closed");
      }
      if (arguments.length < 1) {
        throw new TypeError(
          "RTCPeerConnection.createDataChannel: 1 " +
          "argument required, but only 0 present");
      }
      var opts = options || {};
      if (typeof opts !== "object") {
        throw new TypeError(
          "RTCPeerConnection.createDataChannel: " +
          "options is not an object");
      }
      if (opts.maxPacketLifeTime !== undefined &&
          opts.maxRetransmits !== undefined) {
        throw new TypeError(
          "RTCPeerConnection.createDataChannel: " +
          "maxPacketLifeTime and maxRetransmits " +
          "cannot both be set");
      }
      if (opts.negotiated && opts.id !== undefined) {
        var id = Number(opts.id);
        if (!(id >= 0 && id <= 65534)) {
          throw new TypeError(
            "RTCPeerConnection.createDataChannel: id " +
            "must be between 0 and 65534");
        }
        var duplicate = pc.channels.some(
          function (channel) {
            var slot = channelSlots.get(channel);
            return slot.negotiated && slot.id === id &&
              slot.readyState !== "closed";
          });
        if (duplicate) {
          throw domError("InvalidStateError",
            "RTCPeerConnection.createDataChannel: a " +
            "negotiated channel with id " + id +
            " already exists");
        }
      }
      var channel = makeChannel(pc, domString(label),
        opts);
      pc.channels.push(channel);
      ensureSctp(pc);
      if (pc.connected && pc.peer) {
        // Late channel on a connected loopback: pair
        // and open without renegotiation when the
        // data m-line already exists; otherwise the
        // negotiationneeded below drives it.
        if (pc.dataMid !== null) {
          openDataChannels(pc, pc.peer);
        } else {
          markNegotiationNeeded(pc);
        }
      } else {
        markNegotiationNeeded(pc);
      }
      return channel;
    }, 1);

  // ---------- stats ----------
  function buildStats(pc, onlyTransceiver) {
    var now = Date.now();
    var entries = [];
    function add(id, stats) {
      stats.id = id;
      stats.timestamp = now;
      entries.push([id, stats]);
    }
    add("peer-connection", {
      type: "peer-connection",
      dataChannelsOpened: pc.channelsOpened,
      dataChannelsClosed: pc.channelsClosed
    });
    if (pc.localCandidates.length) {
      var local = candSlots.get(pc.localCandidates[0]);
      add("local-candidate", {
        type: "local-candidate",
        address: local.parsed.address,
        port: local.parsed.port,
        protocol: local.parsed.protocol,
        candidateType: local.parsed.type,
        priority: local.parsed.priority,
        foundation: local.parsed.foundation,
        usernameFragment: pc.ufrag
      });
    }
    if (pc.remoteCandidates.length) {
      var remote = candSlots.get(pc.remoteCandidates[0]);
      add("remote-candidate", {
        type: "remote-candidate",
        address: remote.parsed.address,
        port: remote.parsed.port,
        protocol: remote.parsed.protocol,
        candidateType: remote.parsed.type,
        priority: remote.parsed.priority,
        foundation: remote.parsed.foundation,
        usernameFragment: pc.remoteUfrag
      });
    }
    if (pc.connected) {
      var bytesSent = 0;
      var bytesReceived = 0;
      pc.channels.forEach(function (channel) {
        var slot = channelSlots.get(channel);
        bytesSent += slot.bytesSent;
        bytesReceived += slot.bytesReceived;
      });
      add("candidate-pair", {
        type: "candidate-pair",
        transportId: "transport",
        localCandidateId: "local-candidate",
        remoteCandidateId: "remote-candidate",
        state: "succeeded",
        nominated: true,
        writable: true,
        bytesSent: bytesSent,
        bytesReceived: bytesReceived,
        packetsSent: 0,
        packetsReceived: 0,
        currentRoundTripTime: 0,
        totalRoundTripTime: 0,
        responsesReceived: 1
      });
      add("transport", {
        type: "transport",
        bytesSent: bytesSent,
        bytesReceived: bytesReceived,
        dtlsState: "connected",
        iceRole: pc.iceRole,
        selectedCandidatePairId: "candidate-pair"
      });
    }
    pc.channels.forEach(function (channel, index) {
      var slot = channelSlots.get(channel);
      add("data-channel-" + index, {
        type: "data-channel",
        label: slot.label,
        protocol: slot.protocol,
        dataChannelIdentifier: slot.id,
        state: slot.readyState,
        messagesSent: slot.messagesSent,
        messagesReceived: slot.messagesReceived,
        bytesSent: slot.bytesSent,
        bytesReceived: slot.bytesReceived
      });
    });
    pc.transceivers.forEach(function (tr, index) {
      if (onlyTransceiver && tr !== onlyTransceiver) {
        return;
      }
      var senderTrack = senderSlots.get(tr.sender).track;
      if (senderTrack) {
        add("outbound-rtp-" + index, {
          type: "outbound-rtp",
          kind: tr.kind,
          mid: tr.mid,
          // No RTP media path: packets honestly zero.
          packetsSent: 0,
          bytesSent: 0,
          active: pc.connected
        });
      }
      add("inbound-rtp-" + index, {
        type: "inbound-rtp",
        kind: tr.kind,
        mid: tr.mid,
        packetsReceived: 0,
        bytesReceived: 0,
        packetsLost: 0
      });
    });
    return makeStatsReport(entries);
  }
  defMethod(PcProto, "getStats", function (selector) {
    var pc = pcSlot(this, "getStats");
    var only = null;
    if (selector !== undefined && selector !== null) {
      var sender = senderSlots.get(selector);
      var receiver = receiverSlots.get(selector);
      if (sender) only = sender.transceiver;
      else if (receiver) only = receiver.transceiver;
      else if (isTrack(selector)) {
        pc.transceivers.forEach(function (tr) {
          if (senderSlots.get(tr.sender).track ===
                selector ||
              receiverSlots.get(tr.receiver).track ===
                selector) {
            only = tr;
          }
        });
        if (!only) {
          return Promise.reject(domError(
            "InvalidAccessError",
            "RTCPeerConnection.getStats: selector " +
            "track does not belong to this peer " +
            "connection"));
        }
      } else {
        return Promise.reject(new TypeError(
          "RTCPeerConnection.getStats: selector is " +
          "not a sender, receiver or track"));
      }
    }
    return Promise.resolve(buildStats(pc, only));
  }, 0);
  finishCtor(PcCtor, "RTCPeerConnection", 0, PcProto);
  chainCtor(PcCtor, G.EventTarget);
  defMethod(PcCtor, "generateCertificate",
    function (keygenAlgorithm) {
      if (!keygenAlgorithm ||
          typeof keygenAlgorithm !== "object" ||
          keygenAlgorithm.name === undefined) {
        return Promise.reject(new TypeError(
          "RTCPeerConnection.generateCertificate: " +
          "keygenAlgorithm with a name is required"));
      }
      var name = domString(keygenAlgorithm.name);
      if (name !== "ECDSA" &&
          name !== "RSASSA-PKCS1-v1_5") {
        return Promise.reject(domError(
          "NotSupportedError",
          "RTCPeerConnection.generateCertificate: '" +
          name + "' is not supported"));
      }
      // Shape + fingerprint only: no keypair/DTLS host
      // exists behind it (see header).
      return Promise.resolve(makeCertificate());
    }, 1);
  defGlobal("RTCPeerConnection", PcCtor);

  // Test/navigation reset: close every live peer
  // connection and clear the loopback registry.
  Object.defineProperty(G, "__plutoResetWebRtc", {
    value: function () {
      livePeerConnections.slice().forEach(
        function (obj) {
          var slot = pcSlots.get(obj);
          if (slot && !slot.closed) {
            try {
              PcProto.close.call(obj);
            } catch (e) { /* already closed */ }
          }
        });
      livePeerConnections = [];
      loopbackRegistry = {};
    },
    writable: true, configurable: true
  });
})();

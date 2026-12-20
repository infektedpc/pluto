// File / payment / identity / speech family (round
// R16, Erin 2026-12-18 "continue to do rounds and
// rounds of js api's"; ranking + audit in tok-js/docs/
// WEB-API-NEXT.md — FileSystemHandle/OPFS 73,
// PaymentRequest 77, PublicKeyCredential/WebAuthn 78,
// SpeechSynthesis 79, ImageBitmap 85, OffscreenCanvas
// 86, SpeechRecognition 93, Credential Management 98).
//
// ONE implementation, run verbatim in both engines
// (the house family precedent): QuickJS installs it
// after crypto_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// part 27 (build.rs), and the tok worker overlay
// re-invokes __plutoFilePaymentApplyWorker after
// turning the page realm into a worker/SW realm.
//
// Probe first (2026-12-18, both engines identical):
// every FileSystem*/picker/Payment*/Speech*/
// ImageBitmap/OffscreenCanvas/VideoFrame/AudioData
// name was undefined; navigator.storage.getDirectory
// existed but rejected NotSupportedError (R12);
// CredentialsContainer/Credential/PasswordCredential/
// FederatedCredential/PublicKeyCredential shape
// existed (R12) with every container operation
// rejecting NotSupportedError; canvas 2d pixels and
// File/Blob bytes are real in both engines;
// DecompressionStream exists (PNG inflate path).
//
// What is real here: OPFS. navigator.storage.
// getDirectory() returns a FileSystemDirectoryHandle
// over a per-origin tree persisted by the Rust host
// (registry.opfsHost; QuickJS bindings/opfs.rs, tok
// host op 1104) — origin derived Rust-side from the
// document/creator/script, never from JS; profile
// backend `<profile>/opfs/` (atomic rename + fsync
// per commit, flock per origin, 64 MiB serialized
// quota) with a session-memory fallback when no
// profile resolves. Every mutation runs under the
// exclusive per-origin lock against a fresh state
// copy (the IndexedDB discipline), so tabs/workers
// cannot clobber each other. FileSystemWritableFile-
// Stream (write/seek/truncate, swap-file commit on
// close, abort discards), worker-only
// FileSystemSyncAccessHandle (read/write/truncate/
// getSize/flush/close), entries/keys/values async
// iteration, removeEntry/resolve/isSameEntry/move,
// query/requestPermission granted for OPFS handles.
// storage.estimate() usage includes the OPFS state
// bytes and quota reports at least the OPFS bound.
// ImageBitmap: createImageBitmap really decodes PNG
// (inflate via DecompressionStream, unfilter, colour
// types 0/2/3/4/6 at 8/16-bit) and BMP in JS, and
// copies pixels from ImageData / canvas /
// OffscreenCanvas / ImageBitmap / VideoFrame sources
// with crop + resize options; other codecs reject
// InvalidStateError honestly. OffscreenCanvas: page
// realm delegates its 2d context to a hidden host
// canvas (full host rasterizer), worker realm runs a
// JS software surface (rects, ImageData, drawImage,
// transforms for rect/image ops); convertToBlob /
// transferToImageBitmap encode real PNG bytes (stored
// deflate) in both realms;
// HTMLCanvasElement.transferControlToOffscreen
// really transfers (placeholder canvas getContext
// then throws InvalidStateError, commit paints the
// bitmap into the placeholder via drawImage).
// VideoFrame/AudioData hold real buffers with
// copyTo/allocationSize/clone/close. SpeechSynthesis
// queue state machine is real but no voice exists:
// getVoices() is [], speak() queues then fires an
// honest error event (synthesis-unavailable) — never
// a fake spoken utterance. Credentials: password/
// federated get resolves null (none stored),
// create({password}) mints the credential,
// PublicKeyCredential.parseCreationOptionsFromJSON /
// parseRequestOptionsFromJSON really convert
// base64url, signal* statics resolve.
//
// HONESTY RULE: Pluto has no file picker, no payment
// handler, no authenticator, no TTS/ASR host. So
// (Stage 1C) showOpenFilePicker/showSaveFilePicker/
// showDirectoryPicker and the webkitSpeechRecognition
// alias are NOT exposed at all: presence alone sent
// sites down a dead-end path instead of their
// <input type=file> / unprefixed fallback. The picker
// implementation stays internal for host wiring.
// PaymentRequest validates like
// the spec, canMakePayment/hasEnrolledInstrument
// resolve false, show() rejects NotSupportedError;
// credentials.create/get with publicKey validate the
// options then reject NotAllowedError (no
// authenticator; isUserVerifyingPlatformAuthenticator-
// Available false); SpeechRecognition.start() fires
// start then an honest error event (service-not-
// allowed) and end — never fake results. If a host
// capability lands, the feature wires to it; until
// then shape and failure agree.
//
// Remaining partials: OPFS whole-state JSON document
// per origin (file bytes base64; a mutation rewrites
// the state — fine at this quota, stated); no
// FileSystemObserver; pickers above; PaymentResponse
// is shape only (unreachable without a handler);
// WebAuthn attestation/assertion objects are shape
// only (unreachable without an authenticator);
// speech voices/results never fabricated (above);
// createImageBitmap JPEG/GIF/WebP/SVG Blob decode
// (Stage 5b: real via registry.hostCompletion host
// decode; PNG/BMP JS decoders are the no-host fallback;
// HTMLImageElement source
// draws through the host canvas when loaded);
// OffscreenCanvas webgl/webgl2/bitmaprenderer
// contexts return null (no host), worker 2d is the
// software surface (paths/text are state-only there
// — fill/stroke/fillText record nothing, stated);
// VideoFrame format conversion is RGBA/BGRA-family
// only; EncodedVideoChunk + the codec family landed
// in R19 webcodecs_family.js over the openh264 host).
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";

  var WINDOW_ONLY = ["showOpenFilePicker",
    "showSaveFilePicker", "showDirectoryPicker",
    "PaymentRequest", "PaymentResponse",
    "PaymentMethodChangeEvent",
    "PaymentRequestUpdateEvent",
    "MerchantValidationEvent", "SpeechSynthesis",
    "SpeechSynthesisUtterance", "SpeechSynthesisVoice",
    "SpeechSynthesisEvent", "SpeechSynthesisErrorEvent",
    "SpeechRecognition", "webkitSpeechRecognition",
    "SpeechRecognitionEvent",
    "SpeechRecognitionErrorEvent",
    "SpeechRecognitionAlternative",
    "SpeechRecognitionResult",
    "SpeechRecognitionResultList", "SpeechGrammar",
    "SpeechGrammarList", "AuthenticatorResponse",
    "AuthenticatorAttestationResponse",
    "AuthenticatorAssertionResponse", "speechSynthesis"];
  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }

  // ---------- helpers (shared, R12 export) ----------
  // Imported from permissions_devices_family.js
  // (__plutoFamilyHelpers, installed earlier in both
  // engines: api178 order / tok prelude part 24)
  // instead of duplicating them — cumulative prelude
  // size in tok-js broke large page scripts
  // (react_proof) when this family carried its own
  // copy. The split into prelude parts 27/28 (see
  // build.rs) stays for the same reason.
  var H = G.__plutoFamilyHelpers;
  var defGlobal = H.defGlobal;
  var setTag = H.setTag;
  var finishCtor = H.finishCtor;
  var illegalCtor = H.illegalCtor;
  var defGetter = H.defGetter;
  var defAccessor = H.defAccessor;
  var defMethod = H.defMethod;
  var domError = H.domError;
  var domString = H.domString;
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
  function fieldInterface(name, fields, parentProto,
                          parentCtor, eventTarget) {
    var proto = Object.create(parentProto ||
      Object.prototype);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor = illegalCtor(name, proto);
    if (parentCtor) chainCtor(ctor, parentCtor);
    else fixHasInstance(ctor);
    if (eventTarget) defEventMethods(proto, name, slotFn);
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
  // Event constructor with validated init fields:
  // fields = [[name, convert, default], ...]
  function eventCtor(name, baseName, fields, validate) {
    var base = typeof G[baseName] === "function"
      ? G[baseName] : G.Event;
    var proto = Object.create(base.prototype);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    fields.forEach(function (field) {
      defGetter(proto, field[0], function () {
        return slotFn(this, field[0])[field[0]];
      });
    });
    var ctor = function (type, init) {
      requireNew(this, ctor, name);
      var ev = new G.Event(domString(type), init || {});
      try { Object.setPrototypeOf(ev, proto); }
      catch (e) { /* locked */ }
      try { Object.setPrototypeOf(this, proto); }
      catch (e) { /* locked */ }
      var slot = newSlot({});
      fields.forEach(function (field) {
        slot[field[0]] = init &&
          init[field[0]] !== undefined
          ? field[1](init[field[0]]) : field[2];
      });
      if (validate) validate(slot, init || {});
      slots.set(ev, slot);
      slots.set(this, slot);
      // Copy the core event surface onto `this` when the
      // engine ignores the returned object (tok-js
      // derived ctors); harmless in QuickJS.
      ["type", "bubbles", "cancelable", "composed",
       "defaultPrevented", "eventPhase", "isTrusted",
       "timeStamp", "target", "currentTarget",
       "cancelBubble", "returnValue", "srcElement"
      ].forEach(function (prop) {
        try {
          if (this[prop] === undefined &&
              ev[prop] !== undefined) {
            Object.defineProperty(this, prop, {
              value: ev[prop], configurable: true,
              enumerable: true
            });
          }
        } catch (e) { /* ignore */ }
      });
      return ev;
    };
    finishCtor(ctor, name, 1, proto);
    chainCtor(ctor, base);
    defGlobal(name, ctor);
    return { ctor: ctor, proto: proto, slots: slots,
             slot: slotFn };
  }
  function bytesOf(value) {
    // ArrayBuffer / view / Blob-part bytes -> Uint8Array
    // isView first: tok-js views also pass
    // `instanceof ArrayBuffer`, and copying a view
    // through the ArrayBuffer branch loses its bytes.
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer,
        value.byteOffset, value.byteLength);
    }
    if (value instanceof ArrayBuffer) {
      return new Uint8Array(value);
    }
    return null;
  }
  function b64EncodeBytes(bytes) {
    var text = "";
    var chunk = 8190; // multiple of 3: btoa padding
    for (var i = 0; i < bytes.length; i += chunk) {
      var part = bytes.subarray(i,
        Math.min(bytes.length, i + chunk));
      var s = "";
      for (var j = 0; j < part.length; j++) {
        s += String.fromCharCode(part[j]);
      }
      text += G.btoa(s);
    }
    return text;
  }
  function b64DecodeBytes(text) {
    if (!text) return new Uint8Array(0);
    var raw = G.atob(text);
    var out = new Uint8Array(raw.length);
    for (var i = 0; i < raw.length; i++) {
      out[i] = raw.charCodeAt(i);
    }
    return out;
  }
  function isBlob(value) {
    // tok-js views pass `instanceof Blob` too; exclude
    // views before the brand check.
    return !!value && !ArrayBuffer.isView(value) &&
      typeof G.Blob === "function" &&
      value instanceof G.Blob;
  }
  function blobBytes(blob) {
    var hook = G.__plutoBodyBytes;
    if (typeof hook === "function") {
      try {
        var got = hook(blob);
        // Hook shape is { bytes: number[], type }
        // (bindings/blob.rs, tok prelude mirror).
        var bytes = got && got.bytes ? got.bytes : got;
        if (bytes && typeof bytes.length === "number") {
          return Promise.resolve(
            bytes instanceof Uint8Array ? bytes
              : new Uint8Array(bytes));
        }
      } catch (e) { /* fall through */ }
    }
    return blob.arrayBuffer().then(function (buf) {
      return new Uint8Array(buf);
    });
  }

  // ---------- OPFS (File System Access) ----------
  var OPFS_QUOTA = 67108864;
  var opfsHost = null;
  try {
    var registry = G[Symbol.for("pluto.registry")];
    if (registry && registry.opfsHost) {
      opfsHost = registry.opfsHost;
    }
  } catch (e) { /* no registry */ }

  function emptyOpfsState() {
    return { v: 1, root: { kind: "directory",
      children: {} } };
  }
  function parseOpfsState(text) {
    if (!text) return emptyOpfsState();
    try {
      var state = JSON.parse(text);
      if (state && state.root &&
          state.root.kind === "directory" &&
          state.root.children) return state;
    } catch (e) { /* corrupt loads as empty */ }
    return emptyOpfsState();
  }
  function opfsOrigin() {
    if (!opfsHost) return null;
    try { return opfsHost.origin(); }
    catch (e) { return null; }
  }
  function opfsSecurityError() {
    return domError("SecurityError",
      "origin private file system is not available " +
      "for an opaque origin");
  }
  // Run mutator(state) under the per-origin lock;
  // mutator returns {result, dirty} or throws a
  // DOMException (abort + reject). Begin retries while
  // another realm/process holds the lock.
  function opfsTransact(mutator) {
    if (!opfsOrigin()) {
      return Promise.reject(opfsSecurityError());
    }
    return new Promise(function (resolve, reject) {
      var attempts = 0;
      function attempt() {
        var begun = null;
        try { begun = opfsHost.begin(); }
        catch (e) { begun = null; }
        if (!begun) {
          if (++attempts > 400) {
            reject(domError("InvalidStateError",
              "origin private file system is busy"));
            return;
          }
          G.setTimeout(attempt, 5);
          return;
        }
        var state = parseOpfsState(begun.state);
        var outcome;
        try {
          outcome = mutator(state) || {};
        } catch (e) {
          try { opfsHost.abort(begun.token); }
          catch (e2) {}
          reject(e);
          return;
        }
        if (!outcome.dirty) {
          try { opfsHost.abort(begun.token); }
          catch (e) {}
          resolve(outcome.result);
          return;
        }
        var text = JSON.stringify(state);
        if (text.length > OPFS_QUOTA) {
          try { opfsHost.abort(begun.token); }
          catch (e) {}
          reject(domError("QuotaExceededError",
            "origin private file system quota exceeded"));
          return;
        }
        var error = "";
        try {
          error = opfsHost.commit(begun.token, text);
        } catch (e) { error = "UnknownError"; }
        if (error) {
          reject(domError(error,
            "origin private file system commit failed"));
          return;
        }
        resolve(outcome.result);
      }
      attempt();
    });
  }
  function opfsRead(reader) {
    if (!opfsOrigin()) {
      return Promise.reject(opfsSecurityError());
    }
    var text = null;
    try { text = opfsHost.load(); } catch (e) {}
    try {
      return Promise.resolve(reader(parseOpfsState(text)));
    } catch (e) {
      return Promise.reject(e);
    }
  }
  function nodeAtPath(state, path) {
    var node = state.root;
    for (var i = 0; i < path.length; i++) {
      if (!node || node.kind !== "directory") return null;
      node = node.children[path[i]];
    }
    return node || null;
  }
  function parentAtPath(state, path) {
    return nodeAtPath(state, path.slice(0, -1));
  }
  function validateName(name, iface, member) {
    var text = domString(name);
    if (text === "" || text === "." || text === ".." ||
        text.indexOf("/") >= 0) {
      throw new TypeError("Failed to execute '" +
        member + "' on '" + iface + "': The name '" +
        text + "' is not allowed.");
    }
    return text;
  }
  function notFound(name) {
    return domError("NotFoundError",
      "A requested file or directory could not be " +
      "found at the time an operation was processed" +
      (name ? ": " + name : ""));
  }
  function typeMismatch(name) {
    return domError("TypeMismatchError",
      "The path supplied exists, but was not an entry " +
      "of requested type: " + name);
  }

  var handleSlots = new WeakMap();
  var handleSlot = slotGetter(handleSlots,
    "FileSystemHandle");
  var FileSystemHandleProto = Object.create(
    Object.prototype);
  var FileSystemHandleCtor = illegalCtor(
    "FileSystemHandle", FileSystemHandleProto);
  fixHasInstance(FileSystemHandleCtor);
  defGetter(FileSystemHandleProto, "kind", function () {
    return handleSlot(this, "kind").kind;
  });
  defGetter(FileSystemHandleProto, "name", function () {
    return handleSlot(this, "name").name;
  });
  defMethod(FileSystemHandleProto, "isSameEntry",
    function (other) {
      var slot = handleSlot(this, "isSameEntry");
      var otherSlot = other && handleSlots.get(other);
      if (!otherSlot) {
        return Promise.reject(new TypeError(
          "Failed to execute 'isSameEntry' on " +
          "'FileSystemHandle': parameter 1 is not of " +
          "type 'FileSystemHandle'."));
      }
      return Promise.resolve(
        slot.path.join("/") === otherSlot.path.join("/") &&
        slot.kind === otherSlot.kind);
    }, 1);
  ["queryPermission", "requestPermission"].forEach(
    function (name) {
      defMethod(FileSystemHandleProto, name,
        function (descriptor) {
          handleSlot(this, name);
          if (descriptor !== undefined &&
              (descriptor === null ||
               typeof descriptor !== "object")) {
            return Promise.reject(new TypeError(
              "Failed to execute '" + name + "' on " +
              "'FileSystemHandle': parameter 1 is not " +
              "of type 'object'."));
          }
          var mode = descriptor &&
            descriptor.mode !== undefined
            ? domString(descriptor.mode) : "read";
          if (mode !== "read" && mode !== "readwrite") {
            return Promise.reject(new TypeError(
              "Failed to execute '" + name + "' on " +
              "'FileSystemHandle': The provided value " +
              "'" + mode + "' is not a valid enum " +
              "value of type FileSystemPermissionMode."));
          }
          // OPFS handles are origin-private: granted.
          return Promise.resolve("granted");
        }, 0);
    });
  defMethod(FileSystemHandleProto, "move",
    function (a, b) {
      var slot = handleSlot(this, "move");
      var destDir = null;
      var newName = null;
      if (a && handleSlots.get(a)) {
        destDir = handleSlots.get(a);
        if (destDir.kind !== "directory") {
          return Promise.reject(typeMismatch(
            destDir.name));
        }
        newName = b === undefined ? slot.name
          : validateName(b, "FileSystemHandle", "move");
      } else if (a !== undefined) {
        newName = validateName(a, "FileSystemHandle",
          "move");
      } else {
        return Promise.reject(new TypeError(
          "Failed to execute 'move' on " +
          "'FileSystemHandle': 1 argument required, " +
          "but only 0 present."));
      }
      if (slot.path.length === 0) {
        return Promise.reject(domError(
          "InvalidModificationError",
          "the origin private file system root " +
          "cannot be moved"));
      }
      var fromPath = slot.path.slice();
      var toDirPath = destDir ? destDir.path.slice()
        : fromPath.slice(0, -1);
      var self = this;
      return opfsTransact(function (state) {
        var node = nodeAtPath(state, fromPath);
        if (!node) throw notFound(slot.name);
        var destDirNode = nodeAtPath(state, toDirPath);
        if (!destDirNode ||
            destDirNode.kind !== "directory") {
          throw notFound(newName);
        }
        if (destDirNode.children[newName]) {
          throw domError("InvalidModificationError",
            "an entry named '" + newName +
            "' already exists at the destination");
        }
        var parent = parentAtPath(state, fromPath);
        delete parent.children[fromPath[fromPath.length - 1]];
        destDirNode.children[newName] = node;
        return { dirty: true, result: undefined };
      }).then(function () {
        slot.path = toDirPath.concat([newName]);
        slot.name = newName;
        return undefined;
      });
    }, 1);
  defGlobal("FileSystemHandle", FileSystemHandleCtor);

  function makeHandle(kind, name, path) {
    var proto = kind === "directory"
      ? FileSystemDirectoryHandleProto
      : FileSystemFileHandleProto;
    var obj = Object.create(proto);
    handleSlots.set(obj, newSlot({
      kind: kind, name: name, path: path.slice()
    }));
    return obj;
  }

  // R21 structuredClone depth: FileSystemHandle
  // is cloneable; mint a fresh handle for the same
  // OPFS path.
  Object.defineProperty(G, "__plutoFsHandleClone", {
    value: function (value) {
      var slot = (value && typeof value === "object")
        ? handleSlots.get(value) : undefined;
      if (!slot) return null;
      return makeHandle(slot.kind, slot.name,
        slot.path);
    },
    writable: true, configurable: true
  });

  // --- FileSystemFileHandle ---
  var FileSystemFileHandleProto = Object.create(
    FileSystemHandleProto);
  var FileSystemFileHandleCtor = illegalCtor(
    "FileSystemFileHandle", FileSystemFileHandleProto);
  chainCtor(FileSystemFileHandleCtor,
    FileSystemHandleCtor);
  defGlobal("FileSystemFileHandle",
    FileSystemFileHandleCtor);
  function fileSlot(self, member) {
    var slot = handleSlots.get(self);
    if (!slot || slot.kind !== "file") {
      throw brandError("FileSystemFileHandle", member);
    }
    return slot;
  }
  defMethod(FileSystemFileHandleProto, "getFile",
    function () {
      var slot = fileSlot(this, "getFile");
      return opfsRead(function (state) {
        var node = nodeAtPath(state, slot.path);
        if (!node || node.kind !== "file") {
          throw notFound(slot.name);
        }
        return new G.File([b64DecodeBytes(node.data)],
          slot.name, {
            type: node.type || "",
            lastModified: node.lastModified || 0
          });
      });
    }, 0);

  // Writable stream lock registry (per realm, by path).
  var opfsLocks = {};
  function lockKey(path) { return path.join("/"); }
  function acquireLock(path) {
    var key = lockKey(path);
    if (opfsLocks[key]) return false;
    opfsLocks[key] = true;
    return true;
  }
  function releaseLock(path) {
    delete opfsLocks[lockKey(path)];
  }
  function noModification(name) {
    return domError("NoModificationAllowedError",
      "The file '" + name + "' is locked by another " +
      "writable stream or sync access handle");
  }

  var writableSlots = new WeakMap();
  var writableSlot = slotGetter(writableSlots,
    "FileSystemWritableFileStream");
  var WritableStreamProto =
    typeof G.WritableStream === "function"
      ? G.WritableStream.prototype : Object.prototype;
  var FileSystemWritableFileStreamProto = Object.create(
    WritableStreamProto);
  var FileSystemWritableFileStreamCtor = illegalCtor(
    "FileSystemWritableFileStream",
    FileSystemWritableFileStreamProto);
  chainCtor(FileSystemWritableFileStreamCtor,
    G.WritableStream);
  defGlobal("FileSystemWritableFileStream",
    FileSystemWritableFileStreamCtor);

  function writeChunkBytes(chunk) {
    if (chunk === null || chunk === undefined) {
      throw new TypeError(
        "FileSystemWritableFileStream.write: " +
        "parameter 1 is not of type 'object'.");
    }
    if (typeof chunk === "string") {
      return { type: "write", data: chunk };
    }
    if (isBlob(chunk)) {
      return { type: "write", data: chunk };
    }
    var bytes = bytesOf(chunk);
    if (bytes) return { type: "write", data: bytes };
    if (typeof chunk === "object") {
      var type = chunk.type === undefined ? "write"
        : domString(chunk.type);
      if (type === "write") {
        return { type: "write", position: chunk.position,
          data: chunk.data };
      }
      if (type === "seek") {
        return { type: "seek", position: chunk.position };
      }
      if (type === "truncate") {
        return { type: "truncate", size: chunk.size };
      }
      throw new TypeError(
        "FileSystemWritableFileStream.write: The " +
        "provided value '" + type + "' is not a " +
        "valid enum value of type WriteCommandType.");
    }
    throw new TypeError(
      "FileSystemWritableFileStream.write: " +
      "parameter 1 is not a valid write chunk.");
  }
  function applyWrite(slot, chunk) {
    var command = writeChunkBytes(chunk);
    if (command.type === "seek") {
      var pos = Number(command.position);
      if (!isFinite(pos) || pos < 0) {
        throw new TypeError(
          "FileSystemWritableFileStream.seek: " +
          "position must be a non-negative number");
      }
      slot.position = Math.trunc(pos);
      return Promise.resolve(undefined);
    }
    if (command.type === "truncate") {
      var size = Number(command.size);
      if (!isFinite(size) || size < 0) {
        throw new TypeError(
          "FileSystemWritableFileStream.truncate: " +
          "size must be a non-negative number");
      }
      size = Math.trunc(size);
      var next = new Uint8Array(size);
      next.set(slot.buffer.subarray(0,
        Math.min(size, slot.buffer.length)));
      slot.buffer = next;
      if (slot.position > size) slot.position = size;
      return Promise.resolve(undefined);
    }
    var position = command.position === undefined
      ? slot.position : Number(command.position);
    if (!isFinite(position) || position < 0) {
      throw new TypeError(
        "FileSystemWritableFileStream.write: " +
        "position must be a non-negative number");
    }
    position = Math.trunc(position);
    var dataPromise;
    if (typeof command.data === "string") {
      dataPromise = Promise.resolve(
        new G.TextEncoder().encode(command.data));
    } else if (isBlob(command.data)) {
      dataPromise = blobBytes(command.data);
    } else {
      var bytes = bytesOf(command.data);
      if (!bytes) {
        throw new TypeError(
          "FileSystemWritableFileStream.write: " +
          "data is not a BufferSource, Blob, or string");
      }
      dataPromise = Promise.resolve(bytes);
    }
    return dataPromise.then(function (bytes) {
      var end = position + bytes.length;
      if (end > slot.buffer.length) {
        var grown = new Uint8Array(end);
        grown.set(slot.buffer);
        slot.buffer = grown;
      }
      slot.buffer.set(bytes, position);
      slot.position = end;
      return undefined;
    });
  }
  function makeWritable(handleSlotValue, initial) {
    var slot = newSlot({
      path: handleSlotValue.path.slice(),
      name: handleSlotValue.name,
      buffer: initial, position: 0, closed: false
    });
    var stream = new G.WritableStream({
      write: function (chunk) {
        return applyWrite(slot, chunk);
      },
      close: function () {
        if (slot.closed) return Promise.resolve();
        slot.closed = true;
        return opfsTransact(function (state) {
          var parent = parentAtPath(state, slot.path);
          if (!parent ||
              parent.kind !== "directory") {
            throw notFound(slot.name);
          }
          parent.children[slot.name] = {
            kind: "file",
            data: b64EncodeBytes(slot.buffer),
            type: "",
            lastModified: Date.now()
          };
          return { dirty: true, result: undefined };
        }).then(function () {
          releaseLock(slot.path);
        }, function (e) {
          releaseLock(slot.path);
          throw e;
        });
      },
      abort: function () {
        slot.closed = true;
        releaseLock(slot.path);
        return Promise.resolve();
      }
    });
    try {
      Object.setPrototypeOf(stream,
        FileSystemWritableFileStreamProto);
    } catch (e) { /* locked */ }
    writableSlots.set(stream, slot);
    return stream;
  }
  defMethod(FileSystemWritableFileStreamProto, "write",
    function (chunk) {
      var slot = writableSlot(this, "write");
      if (slot.closed) {
        return Promise.reject(new TypeError(
          "FileSystemWritableFileStream is closed"));
      }
      var writer;
      try { writer = this.getWriter(); }
      catch (e) { return Promise.reject(e); }
      var result = writer.write(chunk);
      writer.releaseLock();
      return result;
    }, 1);
  defMethod(FileSystemWritableFileStreamProto, "seek",
    function (position) {
      writableSlot(this, "seek");
      return this.write({ type: "seek",
        position: position });
    }, 1);
  defMethod(FileSystemWritableFileStreamProto,
    "truncate", function (size) {
      writableSlot(this, "truncate");
      return this.write({ type: "truncate",
        size: size });
    }, 1);

  defMethod(FileSystemFileHandleProto, "createWritable",
    function (options) {
      var slot = fileSlot(this, "createWritable");
      var keep = !!(options &&
        typeof options === "object" &&
        options.keepExistingData);
      if (!acquireLock(slot.path)) {
        return Promise.reject(noModification(slot.name));
      }
      return opfsRead(function (state) {
        var node = nodeAtPath(state, slot.path);
        if (!node || node.kind !== "file") {
          throw notFound(slot.name);
        }
        return keep ? b64DecodeBytes(node.data)
          : new Uint8Array(0);
      }).then(function (initial) {
        return makeWritable(slot, initial);
      }, function (e) {
        releaseLock(slot.path);
        throw e;
      });
    }, 0);

  // --- FileSystemSyncAccessHandle (worker only) ---
  var syncSlots = new WeakMap();
  var syncSlot = slotGetter(syncSlots,
    "FileSystemSyncAccessHandle");
  var FileSystemSyncAccessHandleProto = Object.create(
    Object.prototype);
  var FileSystemSyncAccessHandleCtor = illegalCtor(
    "FileSystemSyncAccessHandle",
    FileSystemSyncAccessHandleProto);
  fixHasInstance(FileSystemSyncAccessHandleCtor);
  function syncCommit(slot) {
    // Synchronous commit: begin must succeed now; a
    // contended lock is an honest InvalidStateError
    // (the sync API cannot wait).
    var begun = null;
    try { begun = opfsHost.begin(); } catch (e) {}
    if (!begun) {
      throw domError("InvalidStateError",
        "origin private file system is busy");
    }
    var state = parseOpfsState(begun.state);
    var parent = parentAtPath(state, slot.path);
    if (!parent || parent.kind !== "directory") {
      try { opfsHost.abort(begun.token); } catch (e) {}
      throw notFound(slot.name);
    }
    parent.children[slot.name] = {
      kind: "file", data: b64EncodeBytes(slot.buffer),
      type: "", lastModified: Date.now()
    };
    var text = JSON.stringify(state);
    if (text.length > OPFS_QUOTA) {
      try { opfsHost.abort(begun.token); } catch (e) {}
      throw domError("QuotaExceededError",
        "origin private file system quota exceeded");
    }
    var error = opfsHost.commit(begun.token, text);
    if (error) {
      throw domError(error,
        "origin private file system commit failed");
    }
    slot.dirty = false;
  }
  function syncCheckOpen(slot, member) {
    if (slot.closed) {
      throw domError("InvalidStateError",
        "FileSystemSyncAccessHandle." + member +
        ": the handle is closed");
    }
  }
  defMethod(FileSystemSyncAccessHandleProto, "read",
    function (buffer, options) {
      var slot = syncSlot(this, "read");
      syncCheckOpen(slot, "read");
      var bytes = bytesOf(buffer);
      if (!bytes) {
        throw new TypeError(
          "FileSystemSyncAccessHandle.read: " +
          "parameter 1 is not a BufferSource");
      }
      var at = options && options.at !== undefined
        ? Math.trunc(Number(options.at)) : 0;
      if (!isFinite(at) || at < 0) {
        throw new TypeError(
          "FileSystemSyncAccessHandle.read: at must " +
          "be a non-negative number");
      }
      var count = Math.max(0, Math.min(bytes.length,
        slot.buffer.length - at));
      bytes.set(slot.buffer.subarray(at, at + count));
      return count;
    }, 1);
  defMethod(FileSystemSyncAccessHandleProto, "write",
    function (buffer, options) {
      var slot = syncSlot(this, "write");
      syncCheckOpen(slot, "write");
      var bytes = bytesOf(buffer);
      if (!bytes) {
        throw new TypeError(
          "FileSystemSyncAccessHandle.write: " +
          "parameter 1 is not a BufferSource");
      }
      var at = options && options.at !== undefined
        ? Math.trunc(Number(options.at)) : 0;
      if (!isFinite(at) || at < 0) {
        throw new TypeError(
          "FileSystemSyncAccessHandle.write: at must " +
          "be a non-negative number");
      }
      var end = at + bytes.length;
      if (end > slot.buffer.length) {
        var grown = new Uint8Array(end);
        grown.set(slot.buffer);
        slot.buffer = grown;
      }
      slot.buffer.set(bytes, at);
      slot.dirty = true;
      return bytes.length;
    }, 1);
  defMethod(FileSystemSyncAccessHandleProto, "truncate",
    function (size) {
      var slot = syncSlot(this, "truncate");
      syncCheckOpen(slot, "truncate");
      var n = Math.trunc(Number(size));
      if (!isFinite(n) || n < 0) {
        throw new TypeError(
          "FileSystemSyncAccessHandle.truncate: size " +
          "must be a non-negative number");
      }
      var next = new Uint8Array(n);
      next.set(slot.buffer.subarray(0,
        Math.min(n, slot.buffer.length)));
      slot.buffer = next;
      slot.dirty = true;
      return undefined;
    }, 1);
  defMethod(FileSystemSyncAccessHandleProto, "getSize",
    function () {
      var slot = syncSlot(this, "getSize");
      syncCheckOpen(slot, "getSize");
      return slot.buffer.length;
    }, 0);
  defMethod(FileSystemSyncAccessHandleProto, "flush",
    function () {
      var slot = syncSlot(this, "flush");
      syncCheckOpen(slot, "flush");
      if (slot.dirty) syncCommit(slot);
      return undefined;
    }, 0);
  defMethod(FileSystemSyncAccessHandleProto, "close",
    function () {
      var slot = syncSlot(this, "close");
      if (slot.closed) return undefined;
      try {
        if (slot.dirty) syncCommit(slot);
      } finally {
        slot.closed = true;
        releaseLock(slot.path);
      }
      return undefined;
    }, 0);
  var createSyncAccessHandleFn = function () {
    var slot = fileSlot(this, "createSyncAccessHandle");
    if (!opfsOrigin()) {
      return Promise.reject(opfsSecurityError());
    }
    if (!acquireLock(slot.path)) {
      return Promise.reject(noModification(slot.name));
    }
    return opfsRead(function (state) {
      var node = nodeAtPath(state, slot.path);
      if (!node || node.kind !== "file") {
        throw notFound(slot.name);
      }
      return b64DecodeBytes(node.data);
    }).then(function (initial) {
      var obj = Object.create(
        FileSystemSyncAccessHandleProto);
      syncSlots.set(obj, newSlot({
        path: slot.path.slice(), name: slot.name,
        buffer: initial, dirty: false, closed: false
      }));
      return obj;
    }, function (e) {
      releaseLock(slot.path);
      throw e;
    });
  };

  // --- FileSystemDirectoryHandle ---
  var FileSystemDirectoryHandleProto = Object.create(
    FileSystemHandleProto);
  var FileSystemDirectoryHandleCtor = illegalCtor(
    "FileSystemDirectoryHandle",
    FileSystemDirectoryHandleProto);
  chainCtor(FileSystemDirectoryHandleCtor,
    FileSystemHandleCtor);
  defGlobal("FileSystemDirectoryHandle",
    FileSystemDirectoryHandleCtor);
  function dirSlot(self, member) {
    var slot = handleSlots.get(self);
    if (!slot || slot.kind !== "directory") {
      throw brandError("FileSystemDirectoryHandle",
        member);
    }
    return slot;
  }
  function getChildHandle(slot, name, options, kind) {
    var member = kind === "file" ? "getFileHandle"
      : "getDirectoryHandle";
    var childName;
    try {
      childName = validateName(name,
        "FileSystemDirectoryHandle", member);
    } catch (e) {
      return Promise.reject(e);
    }
    var create = !!(options &&
      typeof options === "object" && options.create);
    var childPath = slot.path.concat([childName]);
    function lookup(state) {
      var dir = nodeAtPath(state, slot.path);
      if (!dir || dir.kind !== "directory") {
        throw notFound(slot.name);
      }
      var node = dir.children[childName];
      if (node) {
        if (node.kind !== kind) {
          throw typeMismatch(childName);
        }
        return { result: makeHandle(kind, childName,
          childPath), dirty: false };
      }
      if (!create) throw notFound(childName);
      dir.children[childName] = kind === "file"
        ? { kind: "file", data: "", type: "",
            lastModified: Date.now() }
        : { kind: "directory", children: {} };
      return { result: makeHandle(kind, childName,
        childPath), dirty: true };
    }
    return create ? opfsTransact(lookup)
      : opfsRead(function (state) {
          return lookup(state).result;
        });
  }
  defMethod(FileSystemDirectoryHandleProto,
    "getFileHandle", function (name, options) {
      return getChildHandle(dirSlot(this,
        "getFileHandle"), name, options, "file");
    }, 1);
  defMethod(FileSystemDirectoryHandleProto,
    "getDirectoryHandle", function (name, options) {
      return getChildHandle(dirSlot(this,
        "getDirectoryHandle"), name, options,
        "directory");
    }, 1);
  defMethod(FileSystemDirectoryHandleProto,
    "removeEntry", function (name, options) {
      var slot = dirSlot(this, "removeEntry");
      var childName;
      try {
        childName = validateName(name,
          "FileSystemDirectoryHandle", "removeEntry");
      } catch (e) {
        return Promise.reject(e);
      }
      var recursive = !!(options &&
        typeof options === "object" &&
        options.recursive);
      return opfsTransact(function (state) {
        var dir = nodeAtPath(state, slot.path);
        if (!dir || dir.kind !== "directory") {
          throw notFound(slot.name);
        }
        var node = dir.children[childName];
        if (!node) throw notFound(childName);
        if (node.kind === "directory" && !recursive &&
            Object.keys(node.children).length > 0) {
          throw domError("InvalidModificationError",
            "the directory '" + childName +
            "' is not empty");
        }
        delete dir.children[childName];
        return { dirty: true, result: undefined };
      });
    }, 1);
  defMethod(FileSystemDirectoryHandleProto, "resolve",
    function (descendant) {
      var slot = dirSlot(this, "resolve");
      var other = descendant &&
        handleSlots.get(descendant);
      if (!other) {
        return Promise.reject(new TypeError(
          "Failed to execute 'resolve' on " +
          "'FileSystemDirectoryHandle': parameter 1 " +
          "is not of type 'FileSystemHandle'."));
      }
      var base = slot.path;
      var path = other.path;
      if (path.length < base.length) {
        return Promise.resolve(null);
      }
      for (var i = 0; i < base.length; i++) {
        if (path[i] !== base[i]) {
          return Promise.resolve(null);
        }
      }
      return Promise.resolve(path.slice(base.length));
    }, 1);
  function dirEntries(slot) {
    return opfsRead(function (state) {
      var dir = nodeAtPath(state, slot.path);
      if (!dir || dir.kind !== "directory") {
        throw notFound(slot.name);
      }
      return Object.keys(dir.children).sort()
        .map(function (name) {
          return [name, makeHandle(
            dir.children[name].kind, name,
            slot.path.concat([name]))];
        });
    });
  }
  function asyncIteratorOf(promise, project) {
    var items = null;
    var index = 0;
    var iterator = {
      next: function () {
        var ready = items ? Promise.resolve(items)
          : promise.then(function (list) {
              items = list;
              return list;
            });
        return ready.then(function (list) {
          if (index >= list.length) {
            return { value: undefined, done: true };
          }
          return { value: project(list[index++]),
            done: false };
        });
      }
    };
    try {
      iterator[Symbol.asyncIterator] = function () {
        return this;
      };
    } catch (e) { /* locked */ }
    return iterator;
  }
  defMethod(FileSystemDirectoryHandleProto, "entries",
    function () {
      return asyncIteratorOf(
        dirEntries(dirSlot(this, "entries")),
        function (pair) { return pair; });
    }, 0);
  defMethod(FileSystemDirectoryHandleProto, "keys",
    function () {
      return asyncIteratorOf(
        dirEntries(dirSlot(this, "keys")),
        function (pair) { return pair[0]; });
    }, 0);
  defMethod(FileSystemDirectoryHandleProto, "values",
    function () {
      return asyncIteratorOf(
        dirEntries(dirSlot(this, "values")),
        function (pair) { return pair[1]; });
    }, 0);
  try {
    Object.defineProperty(
      FileSystemDirectoryHandleProto,
      Symbol.asyncIterator, {
        value: function () { return this.entries(); },
        writable: true, configurable: true
      });
  } catch (e) { /* locked */ }

  // StorageManager.getDirectory + estimate accounting.
  var rootHandle = null;
  if (typeof G.StorageManager === "function" &&
      G.StorageManager.prototype) {
    defMethod(G.StorageManager.prototype, "getDirectory",
      function () {
        if (!opfsOrigin()) {
          return Promise.reject(opfsSecurityError());
        }
        if (!rootHandle) {
          rootHandle = makeHandle("directory", "", []);
        }
        return Promise.resolve(rootHandle);
      }, 0);
    var nativeEstimate =
      G.StorageManager.prototype.estimate;
    if (typeof nativeEstimate === "function" &&
        !nativeEstimate.__plutoOpfs) {
      var wrappedEstimate = function () {
        var self = this;
        return Promise.resolve(
          nativeEstimate.call(self)).then(
          function (est) {
            var usage = est && est.usage || 0;
            var quota = est && est.quota || 0;
            var text = null;
            try {
              text = opfsHost ? opfsHost.load() : null;
            } catch (e) {}
            if (text) usage += text.length;
            return {
              usage: usage,
              quota: Math.max(quota, OPFS_QUOTA),
              usageDetails: est && est.usageDetails
            };
          });
      };
      wrappedEstimate.__plutoOpfs = true;
      defMethod(G.StorageManager.prototype, "estimate",
        wrappedEstimate, 0);
    }
  }

  // Pickers: no host picker exists. Stage 1C hides
  // the globals entirely (feature-detection trap:
  // presence promised a picker that always rejected);
  // the validate-then-reject implementation stays
  // internal, ready to expose when a host lands.
  function pickerValidate(options, name) {
    if (options === undefined) return;
    if (options === null ||
        typeof options !== "object") {
      throw new TypeError("Failed to execute '" +
        name + "' on 'Window': parameter 1 is not " +
        "of type 'object'.");
    }
    if (options.types !== undefined) {
      if (!options.types ||
          typeof options.types.length !== "number") {
        throw new TypeError("Failed to execute '" +
          name + "' on 'Window': types is not a " +
          "sequence.");
      }
      for (var i = 0; i < options.types.length; i++) {
        var entry = options.types[i];
        if (!entry || typeof entry !== "object") {
          throw new TypeError("Failed to execute '" +
            name + "' on 'Window': types entries " +
            "must be objects.");
        }
      }
    }
    if (options.startIn !== undefined &&
        typeof options.startIn === "string") {
      var known = ["desktop", "documents", "downloads",
        "music", "pictures", "videos"];
      if (known.indexOf(options.startIn) < 0) {
        throw new TypeError("Failed to execute '" +
          name + "' on 'Window': The provided value " +
          "'" + options.startIn + "' is not a valid " +
          "enum value of type WellKnownDirectory.");
      }
    }
  }
  function picker(name) {
    return function (options) {
      try { pickerValidate(options, name); }
      catch (e) { return Promise.reject(e); }
      return Promise.reject(domError("NotAllowedError",
        "no file picker is available in this build"));
    };
  }
  var showOpenFilePickerFn = picker("showOpenFilePicker");
  var showSaveFilePickerFn = picker("showSaveFilePicker");
  var showDirectoryPickerFn = picker(
    "showDirectoryPicker");
  try {
    Object.defineProperty(showOpenFilePickerFn, "name",
      { value: "showOpenFilePicker" });
    Object.defineProperty(showSaveFilePickerFn, "name",
      { value: "showSaveFilePicker" });
    Object.defineProperty(showDirectoryPickerFn, "name",
      { value: "showDirectoryPicker" });
  } catch (e) { /* ignore */ }
  // Stage 1C: not exposed (see above). Delete any
  // native/prelude names so both engines agree.
  deleteGlobals(["showOpenFilePicker",
    "showSaveFilePicker", "showDirectoryPicker"]);
  void showOpenFilePickerFn;
  void showSaveFilePickerFn;
  void showDirectoryPickerFn;

  // ---------- PaymentRequest ----------
  var paymentSlots = new WeakMap();
  var paymentSlot = slotGetter(paymentSlots,
    "PaymentRequest");
  var PaymentRequestProto = Object.create(
    EventTargetProto);
  function paymentAmount(value, member) {
    if (!value || typeof value !== "object") {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': " + member + " must be an " +
        "object with currency and value.");
    }
    var currency = domString(value.currency);
    if (!/^[A-Za-z]{3}$/.test(currency)) {
      throw new RangeError("Failed to construct " +
        "'PaymentRequest': '" + currency + "' is not " +
        "a valid currency code.");
    }
    var amount = domString(value.value);
    if (!/^-?[0-9]+(\.[0-9]+)?$/.test(amount)) {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': '" + amount + "' is not " +
        "a valid amount value.");
    }
    return { currency: currency.toUpperCase(),
      value: amount };
  }
  function paymentItem(value, member) {
    if (!value || typeof value !== "object") {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': " + member + " must be " +
        "an object.");
    }
    return {
      label: domString(value.label),
      amount: paymentAmount(value.amount, member),
      pending: !!value.pending
    };
  }
  var PaymentRequestCtor = function PaymentRequest(
      methodData, details, options) {
    requireNew(this, PaymentRequestCtor,
      "PaymentRequest");
    if (!methodData ||
        typeof methodData.length !== "number" ||
        typeof methodData === "string") {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': parameter 1 is not a " +
        "sequence.");
    }
    if (methodData.length === 0) {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': At least one payment " +
        "method is required.");
    }
    var methods = [];
    for (var i = 0; i < methodData.length; i++) {
      var entry = methodData[i];
      if (!entry || typeof entry !== "object" ||
          entry.supportedMethods === undefined) {
        throw new TypeError("Failed to construct " +
          "'PaymentRequest': supportedMethods is " +
          "required in each method data entry.");
      }
      methods.push({
        supportedMethods: domString(
          entry.supportedMethods),
        data: entry.data
      });
    }
    if (!details || typeof details !== "object") {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': parameter 2 is not of " +
        "type 'object'.");
    }
    if (details.total === undefined) {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': total is required.");
    }
    var total = paymentItem(details.total, "total");
    if (total.amount.value.charAt(0) === "-") {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': total amount must not " +
        "be negative.");
    }
    var displayItems = [];
    if (details.displayItems !== undefined) {
      for (var j = 0; j < details.displayItems.length;
           j++) {
        displayItems.push(paymentItem(
          details.displayItems[j], "displayItems"));
      }
    }
    var modifiers = [];
    if (details.modifiers !== undefined) {
      for (var k = 0; k < details.modifiers.length;
           k++) {
        var mod = details.modifiers[k];
        if (!mod || typeof mod !== "object" ||
            mod.supportedMethods === undefined) {
          throw new TypeError("Failed to construct " +
            "'PaymentRequest': supportedMethods is " +
            "required in each modifier.");
        }
        modifiers.push({
          supportedMethods: domString(
            mod.supportedMethods),
          total: mod.total === undefined ? null
            : paymentItem(mod.total, "modifiers.total"),
          additionalDisplayItems:
            mod.additionalDisplayItems || [],
          data: mod.data
        });
      }
    }
    var opts = options && typeof options === "object"
      ? options : {};
    var shippingType = opts.shippingType === undefined
      ? "shipping" : domString(opts.shippingType);
    if (["shipping", "delivery", "pickup"].indexOf(
          shippingType) < 0) {
      throw new TypeError("Failed to construct " +
        "'PaymentRequest': The provided value '" +
        shippingType + "' is not a valid enum value " +
        "of type PaymentShippingType.");
    }
    var id = details.id === undefined
      ? "pluto-payment-" +
        Math.random().toString(36).slice(2, 10)
      : domString(details.id);
    paymentSlots.set(this, newSlot({
      id: id, methods: methods, total: total,
      displayItems: displayItems, modifiers: modifiers,
      shippingAddress: null,
      shippingOption: details.shippingOptions &&
        details.shippingOptions.length
        ? domString(details.shippingOptions[0].id)
        : null,
      shippingType: shippingType,
      requestPayerName: !!opts.requestPayerName,
      requestPayerEmail: !!opts.requestPayerEmail,
      requestPayerPhone: !!opts.requestPayerPhone,
      requestShipping: !!opts.requestShipping,
      state: "created"
    }));
    return this;
  };
  finishCtor(PaymentRequestCtor, "PaymentRequest", 2,
    PaymentRequestProto);
  chainCtor(PaymentRequestCtor, G.EventTarget);
  defEventMethods(PaymentRequestProto, "PaymentRequest",
    paymentSlot);
  ["id", "shippingAddress", "shippingOption",
   "shippingType"].forEach(function (field) {
    defGetter(PaymentRequestProto, field, function () {
      return paymentSlot(this, field)[field];
    });
  });
  ["onmerchantvalidation", "onpaymentmethodchange",
   "onshippingaddresschange", "onshippingoptionchange"
  ].forEach(function (prop) {
    defHandler(PaymentRequestProto, paymentSlot, prop);
  });
  defMethod(PaymentRequestProto, "canMakePayment",
    function () {
      paymentSlot(this, "canMakePayment");
      return Promise.resolve(false);
    }, 0);
  defMethod(PaymentRequestProto, "hasEnrolledInstrument",
    function () {
      paymentSlot(this, "hasEnrolledInstrument");
      return Promise.resolve(false);
    }, 0);
  defMethod(PaymentRequestProto, "show", function () {
    var slot = paymentSlot(this, "show");
    if (slot.state !== "created") {
      return Promise.reject(domError(
        "InvalidStateError",
        "PaymentRequest.show: the request is not " +
        "in the created state"));
    }
    slot.state = "closed";
    return Promise.reject(domError("NotSupportedError",
      "no payment handler is available in this build"));
  }, 0);
  defMethod(PaymentRequestProto, "abort", function () {
    var slot = paymentSlot(this, "abort");
    if (slot.state !== "interactive") {
      return Promise.reject(domError(
        "InvalidStateError",
        "PaymentRequest.abort: no payment sheet is " +
        "showing"));
    }
    slot.state = "closed";
    return Promise.resolve(undefined);
  }, 0);
  defGlobal("PaymentRequest", PaymentRequestCtor);

  var responseSlots = new WeakMap();
  var responseSlot = slotGetter(responseSlots,
    "PaymentResponse");
  var PaymentResponseProto = Object.create(
    EventTargetProto);
  var PaymentResponseCtor = illegalCtor(
    "PaymentResponse", PaymentResponseProto);
  chainCtor(PaymentResponseCtor, G.EventTarget);
  defEventMethods(PaymentResponseProto,
    "PaymentResponse", responseSlot);
  ["requestId", "methodName", "details",
   "shippingAddress", "shippingOption", "payerName",
   "payerEmail", "payerPhone"].forEach(
    function (field) {
      defGetter(PaymentResponseProto, field,
        function () {
          return responseSlot(this, field)[field];
        });
    });
  defHandler(PaymentResponseProto, responseSlot,
    "onpayerdetailchange");
  defMethod(PaymentResponseProto, "complete",
    function (result) {
      responseSlot(this, "complete");
      if (result !== undefined &&
          ["", "success", "fail", "unknown"].indexOf(
            domString(result)) < 0) {
        return Promise.reject(new TypeError(
          "Failed to execute 'complete' on " +
          "'PaymentResponse': The provided value '" +
          domString(result) + "' is not a valid " +
          "enum value of type PaymentComplete."));
      }
      return Promise.resolve(undefined);
    }, 0);
  defMethod(PaymentResponseProto, "retry",
    function () {
      responseSlot(this, "retry");
      return Promise.reject(domError(
        "InvalidStateError",
        "PaymentResponse.retry: no payment sheet " +
        "is showing"));
    }, 0);
  defMethod(PaymentResponseProto, "toJSON", function () {
    var slot = responseSlot(this, "toJSON");
    return {
      requestId: slot.requestId,
      methodName: slot.methodName,
      details: slot.details,
      shippingAddress: slot.shippingAddress,
      shippingOption: slot.shippingOption,
      payerName: slot.payerName,
      payerEmail: slot.payerEmail,
      payerPhone: slot.payerPhone
    };
  }, 0);
  defGlobal("PaymentResponse", PaymentResponseCtor);

  var paymentUpdateEvent = eventCtor(
    "PaymentRequestUpdateEvent", "Event", [], null);
  defMethod(paymentUpdateEvent.proto, "updateWith",
    function (detailsPromise) {
      paymentUpdateEvent.slot(this, "updateWith");
      if (!detailsPromise ||
          typeof detailsPromise.then !== "function") {
        throw new TypeError(
          "PaymentRequestUpdateEvent.updateWith: " +
          "parameter 1 is not a Promise.");
      }
      return undefined;
    }, 1);
  var merchantValidationEvent = eventCtor(
    "MerchantValidationEvent", "Event",
    [["methodName", domString, ""],
     ["validationURL", domString, ""]], null);
  defMethod(merchantValidationEvent.proto, "complete",
    function (merchantSessionPromise) {
      merchantValidationEvent.slot(this, "complete");
      if (!merchantSessionPromise ||
          typeof merchantSessionPromise.then !==
            "function") {
        throw new TypeError(
          "MerchantValidationEvent.complete: " +
          "parameter 1 is not a Promise.");
      }
      return undefined;
    }, 1);
  // PaymentMethodChangeEvent extends
  // PaymentRequestUpdateEvent.
  (function () {
    var proto = Object.create(paymentUpdateEvent.proto);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots,
      "PaymentMethodChangeEvent");
    ["methodName", "methodDetails"].forEach(
      function (field) {
        defGetter(proto, field, function () {
          return slotFn(this, field)[field];
        });
      });
    var ctor = function (type, init) {
      requireNew(this, ctor,
        "PaymentMethodChangeEvent");
      var ev = new G.Event(domString(type), init || {});
      try { Object.setPrototypeOf(ev, proto); } catch (e) {}
      try { Object.setPrototypeOf(this, proto); }
      catch (e) {}
      var slot = newSlot({
        methodName: init &&
          init.methodName !== undefined
          ? domString(init.methodName) : "",
        methodDetails: init &&
          init.methodDetails !== undefined
          ? init.methodDetails : null
      });
      slots.set(ev, slot);
      slots.set(this, slot);
      paymentUpdateEvent.slots.set(ev, newSlot({}));
      paymentUpdateEvent.slots.set(this, newSlot({}));
      try {
        Object.defineProperty(this, "type", {
          value: ev.type, configurable: true,
          enumerable: true
        });
      } catch (e) {}
      return ev;
    };
    finishCtor(ctor, "PaymentMethodChangeEvent", 1,
      proto);
    chainCtor(ctor, paymentUpdateEvent.ctor);
    defGlobal("PaymentMethodChangeEvent", ctor);
  })();

  // ---------- WebAuthn / credentials depth ----------
  // Authenticator response shape (unreachable without
  // an authenticator, but the interfaces exist).
  var authenticatorResponse = fieldInterface(
    "AuthenticatorResponse", ["clientDataJSON"]);
  var attestationResponse = fieldInterface(
    "AuthenticatorAttestationResponse",
    ["attestationObject", "authenticatorData",
     "publicKey", "publicKeyAlgorithm", "transports"],
    authenticatorResponse.proto,
    authenticatorResponse.ctor, false);
  ["getAuthenticatorData", "getPublicKey",
   "getPublicKeyAlgorithm", "getTransports"].forEach(
    function (name) {
      defMethod(attestationResponse.proto, name,
        function () {
          var slot = attestationResponse.slot(this, name);
          if (name === "getAuthenticatorData") {
            return slot.authenticatorData;
          }
          if (name === "getPublicKey") {
            return slot.publicKey;
          }
          if (name === "getPublicKeyAlgorithm") {
            return slot.publicKeyAlgorithm;
          }
          return slot.transports;
        }, 0);
    });
  var assertionResponse = fieldInterface(
    "AuthenticatorAssertionResponse",
    ["authenticatorData", "signature", "userHandle"],
    authenticatorResponse.proto,
    authenticatorResponse.ctor, false);

  function b64UrlToBuffer(text) {
    var s = domString(text).replace(/-/g, "+")
      .replace(/_/g, "/");
    while (s.length % 4) s += "=";
    var bytes = b64DecodeBytes(s);
    return bytes.buffer.slice(bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength);
  }
  function bufferToB64Url(buffer) {
    var bytes = bytesOf(buffer);
    if (!bytes) return "";
    return b64EncodeBytes(bytes).replace(/\+/g, "-")
      .replace(/\//g, "_").replace(/=+$/, "");
  }
  if (typeof G.PublicKeyCredential === "function") {
    var pkc = G.PublicKeyCredential;
    defMethod(pkc, "parseCreationOptionsFromJSON",
      function (options) {
        if (!options || typeof options !== "object") {
          throw new TypeError(
            "parseCreationOptionsFromJSON: parameter " +
            "1 is not of type 'object'.");
        }
        var out = {};
        Object.keys(options).forEach(function (key) {
          out[key] = options[key];
        });
        if (options.challenge !== undefined) {
          out.challenge = b64UrlToBuffer(
            options.challenge);
        }
        if (options.user && options.user.id !==
            undefined) {
          out.user = {};
          Object.keys(options.user).forEach(
            function (key) {
              out.user[key] = options.user[key];
            });
          out.user.id = b64UrlToBuffer(options.user.id);
        }
        if (options.excludeCredentials) {
          out.excludeCredentials =
            options.excludeCredentials.map(
              function (cred) {
                var copy = {};
                Object.keys(cred).forEach(function (key) {
                  copy[key] = cred[key];
                });
                copy.id = b64UrlToBuffer(cred.id);
                return copy;
              });
        }
        return out;
      }, 1);
    defMethod(pkc, "parseRequestOptionsFromJSON",
      function (options) {
        if (!options || typeof options !== "object") {
          throw new TypeError(
            "parseRequestOptionsFromJSON: parameter " +
            "1 is not of type 'object'.");
        }
        var out = {};
        Object.keys(options).forEach(function (key) {
          out[key] = options[key];
        });
        if (options.challenge !== undefined) {
          out.challenge = b64UrlToBuffer(
            options.challenge);
        }
        if (options.allowCredentials) {
          out.allowCredentials =
            options.allowCredentials.map(
              function (cred) {
                var copy = {};
                Object.keys(cred).forEach(function (key) {
                  copy[key] = cred[key];
                });
                copy.id = b64UrlToBuffer(cred.id);
                return copy;
              });
        }
        return out;
      }, 1);
    ["signalUnknownCredential",
     "signalAllAcceptedCredentials",
     "signalCurrentUserDetails"].forEach(
      function (name) {
        defMethod(pkc, name, function (options) {
          if (!options || typeof options !== "object" ||
              options.rpId === undefined) {
            return Promise.reject(new TypeError(
              name + ": rpId is required"));
          }
          return Promise.resolve(undefined);
        }, 1);
      });
    defMethod(pkc.prototype, "toJSON", function () {
      // Brand: response getter throws on a foreign
      // receiver through the R12 slot.
      var response = this.response;
      return {
        id: this.id, rawId: bufferToB64Url(this.rawId),
        response: response, type: this.type,
        authenticatorAttachment:
          this.authenticatorAttachment,
        clientExtensionResults:
          this.getClientExtensionResults()
      };
    }, 0);
    // rawId getter (R12 shape omitted it).
    try {
      Object.defineProperty(pkc.prototype, "rawId", {
        get: function () {
          // Throws via the response slot on foreign
          // receivers; real credentials are
          // unreachable (no authenticator).
          void this.response;
          return new ArrayBuffer(0);
        },
        enumerable: true, configurable: true
      });
    } catch (e) { /* locked */ }
  }
  function validatePublicKeyOptions(options, creating) {
    var name = creating ? "create" : "get";
    if (!options || typeof options !== "object") {
      throw new TypeError("Failed to execute '" +
        name + "' on 'CredentialsContainer': " +
        "publicKey options must be an object.");
    }
    if (!bytesOf(options.challenge) &&
        !(options.challenge instanceof ArrayBuffer)) {
      throw new TypeError("Failed to execute '" +
        name + "' on 'CredentialsContainer': " +
        "challenge is required and must be a " +
        "BufferSource.");
    }
    if (creating) {
      if (!options.rp || typeof options.rp !== "object" ||
          options.rp.name === undefined) {
        throw new TypeError("Failed to execute " +
          "'create' on 'CredentialsContainer': " +
          "rp.name is required.");
      }
      if (!options.user ||
          typeof options.user !== "object" ||
          options.user.id === undefined ||
          options.user.name === undefined ||
          options.user.displayName === undefined) {
        throw new TypeError("Failed to execute " +
          "'create' on 'CredentialsContainer': " +
          "user.id, user.name and user.displayName " +
          "are required.");
      }
      if (!options.pubKeyCredParams ||
          typeof options.pubKeyCredParams.length !==
            "number" ||
          options.pubKeyCredParams.length === 0) {
        throw new TypeError("Failed to execute " +
          "'create' on 'CredentialsContainer': " +
          "pubKeyCredParams is required.");
      }
    }
  }
  if (typeof G.CredentialsContainer === "function") {
    var ccProto = G.CredentialsContainer.prototype;
    defMethod(ccProto, "get", function (options) {
      if (options === undefined) {
        return Promise.resolve(null);
      }
      if (!options || typeof options !== "object") {
        return Promise.reject(new TypeError(
          "Failed to execute 'get' on " +
          "'CredentialsContainer': parameter 1 is " +
          "not of type 'object'."));
      }
      if (options.publicKey !== undefined) {
        try {
          validatePublicKeyOptions(options.publicKey,
            false);
        } catch (e) {
          return Promise.reject(e);
        }
        return Promise.reject(domError(
          "NotAllowedError",
          "no authenticator is available in this " +
          "build"));
      }
      if (options.signal && options.signal.aborted) {
        return Promise.reject(domError("AbortError",
          "The operation was aborted."));
      }
      // password / federated / mediation: none stored.
      return Promise.resolve(null);
    }, 0);
    defMethod(ccProto, "create", function (options) {
      if (!options || typeof options !== "object") {
        return Promise.reject(new TypeError(
          "Failed to execute 'create' on " +
          "'CredentialsContainer': parameter 1 is " +
          "not of type 'object'."));
      }
      if (options.publicKey !== undefined) {
        try {
          validatePublicKeyOptions(options.publicKey,
            true);
        } catch (e) {
          return Promise.reject(e);
        }
        return Promise.reject(domError(
          "NotAllowedError",
          "no authenticator is available in this " +
          "build"));
      }
      if (options.password !== undefined) {
        try {
          return Promise.resolve(
            new G.PasswordCredential(options.password));
        } catch (e) {
          return Promise.reject(e);
        }
      }
      if (options.federated !== undefined) {
        try {
          return Promise.resolve(
            new G.FederatedCredential(options.federated));
        } catch (e) {
          return Promise.reject(e);
        }
      }
      return Promise.reject(new TypeError(
        "Failed to execute 'create' on " +
        "'CredentialsContainer': no credential type " +
        "was specified."));
    }, 0);
    defMethod(ccProto, "store", function (credential) {
      if (!credential || typeof credential !== "object" ||
          typeof credential.type !== "string") {
        return Promise.reject(new TypeError(
          "Failed to execute 'store' on " +
          "'CredentialsContainer': parameter 1 is " +
          "not of type 'Credential'."));
      }
      // No credential store exists; storing is a
      // no-op the page cannot observe (get resolves
      // null), stated rather than faked persistence.
      return Promise.resolve(undefined);
    }, 1);
  }

  // ---------- SpeechSynthesis ----------
  var utteranceSlots = new WeakMap();
  var utteranceSlot = slotGetter(utteranceSlots,
    "SpeechSynthesisUtterance");
  var SpeechSynthesisUtteranceProto = Object.create(
    EventTargetProto);
  var SpeechSynthesisUtteranceCtor = function (
      text) {
    requireNew(this, SpeechSynthesisUtteranceCtor,
      "SpeechSynthesisUtterance");
    utteranceSlots.set(this, newSlot({
      text: text === undefined ? "" : domString(text),
      lang: "", voice: null, volume: 1, rate: 1,
      pitch: 1
    }));
    return this;
  };
  finishCtor(SpeechSynthesisUtteranceCtor,
    "SpeechSynthesisUtterance", 0,
    SpeechSynthesisUtteranceProto);
  chainCtor(SpeechSynthesisUtteranceCtor, G.EventTarget);
  defEventMethods(SpeechSynthesisUtteranceProto,
    "SpeechSynthesisUtterance", utteranceSlot);
  ["text", "lang"].forEach(function (field) {
    defAccessor(SpeechSynthesisUtteranceProto, field,
      function () {
        return utteranceSlot(this, field)[field];
      },
      function (value) {
        utteranceSlot(this, field)[field] =
          domString(value);
      });
  });
  defAccessor(SpeechSynthesisUtteranceProto, "voice",
    function () {
      return utteranceSlot(this, "voice").voice;
    },
    function (value) {
      var slot = utteranceSlot(this, "voice");
      if (value !== null &&
          !(value && voiceSlots.get(value))) {
        throw new TypeError(
          "SpeechSynthesisUtterance.voice: value is " +
          "not a SpeechSynthesisVoice");
      }
      slot.voice = value;
    });
  [["volume", 0, 1], ["rate", 0.1, 10],
   ["pitch", 0, 2]].forEach(function (spec) {
    defAccessor(SpeechSynthesisUtteranceProto, spec[0],
      function () {
        return utteranceSlot(this, spec[0])[spec[0]];
      },
      function (value) {
        var slot = utteranceSlot(this, spec[0]);
        var n = Number(value);
        if (!isFinite(n)) return;
        slot[spec[0]] = Math.max(spec[1],
          Math.min(spec[2], n));
      });
  });
  ["onstart", "onend", "onerror", "onpause",
   "onresume", "onmark", "onboundary"].forEach(
    function (prop) {
      defHandler(SpeechSynthesisUtteranceProto,
        utteranceSlot, prop);
    });
  defGlobal("SpeechSynthesisUtterance",
    SpeechSynthesisUtteranceCtor);

  var voiceIface = fieldInterface(
    "SpeechSynthesisVoice",
    ["voiceURI", "name", "lang", "localService",
     "default"]);
  var voiceSlots = voiceIface.slots;

  var speechEvent = eventCtor("SpeechSynthesisEvent",
    "Event",
    [["utterance", function (v) { return v; }, null],
     ["charIndex", function (v) {
        return Math.trunc(Number(v)) || 0; }, 0],
     ["charLength", function (v) {
        return Math.trunc(Number(v)) || 0; }, 0],
     ["elapsedTime", function (v) {
        return Number(v) || 0; }, 0],
     ["name", domString, ""]], null);
  var speechErrorEvent = eventCtor(
    "SpeechSynthesisErrorEvent", "Event",
    [["utterance", function (v) { return v; }, null],
     ["error", domString, "synthesis-unavailable"],
     ["charIndex", function (v) {
        return Math.trunc(Number(v)) || 0; }, 0],
     ["elapsedTime", function (v) {
        return Number(v) || 0; }, 0],
     ["name", domString, ""]], null);

  var synthSlots = new WeakMap();
  var synthSlot = slotGetter(synthSlots,
    "SpeechSynthesis");
  var SpeechSynthesisProto = Object.create(
    EventTargetProto);
  var SpeechSynthesisCtor = illegalCtor(
    "SpeechSynthesis", SpeechSynthesisProto);
  chainCtor(SpeechSynthesisCtor, G.EventTarget);
  defEventMethods(SpeechSynthesisProto,
    "SpeechSynthesis", synthSlot);
  ["pending", "speaking", "paused"].forEach(
    function (field) {
      defGetter(SpeechSynthesisProto, field,
        function () {
          return synthSlot(this, field)[field];
        });
    });
  defHandler(SpeechSynthesisProto, synthSlot,
    "onvoiceschanged");
  defMethod(SpeechSynthesisProto, "getVoices",
    function () {
      synthSlot(this, "getVoices");
      return [];
    }, 0);
  defMethod(SpeechSynthesisProto, "speak",
    function (utterance) {
      var slot = synthSlot(this, "speak");
      if (!utterance || !utteranceSlots.get(utterance)) {
        throw new TypeError(
          "Failed to execute 'speak' on " +
          "'SpeechSynthesis': parameter 1 is not " +
          "of type 'SpeechSynthesisUtterance'.");
      }
      slot.queue.push(utterance);
      slot.pending = slot.queue.length > 1 ||
        slot.speaking;
      if (!slot.speaking && !slot.paused) {
        queueTask(function () { synthNext(slot); });
      }
      return undefined;
    }, 1);
  function synthNext(slot) {
    if (slot.speaking || slot.paused ||
        slot.queue.length === 0) {
      slot.pending = slot.queue.length > 0;
      return;
    }
    var utterance = slot.queue.shift();
    slot.speaking = true;
    slot.pending = slot.queue.length > 0;
    // No TTS host: honest error, never fake speech.
    var ev = new speechErrorEvent.ctor("error", {
      utterance: utterance,
      error: "synthesis-unavailable"
    });
    var uSlot = utteranceSlots.get(utterance);
    if (uSlot) fireEvent(utterance, uSlot, ev);
    slot.speaking = false;
    slot.pending = slot.queue.length > 0;
    if (slot.queue.length > 0 && !slot.paused) {
      queueTask(function () { synthNext(slot); });
    }
  }
  defMethod(SpeechSynthesisProto, "cancel",
    function () {
      var slot = synthSlot(this, "cancel");
      var queued = slot.queue;
      slot.queue = [];
      slot.pending = false;
      queued.forEach(function (utterance) {
        var uSlot = utteranceSlots.get(utterance);
        if (uSlot) {
          fireEvent(utterance, uSlot,
            new speechErrorEvent.ctor("error", {
              utterance: utterance, error: "canceled"
            }));
        }
      });
      return undefined;
    }, 0);
  defMethod(SpeechSynthesisProto, "pause", function () {
    var slot = synthSlot(this, "pause");
    slot.paused = true;
    return undefined;
  }, 0);
  defMethod(SpeechSynthesisProto, "resume",
    function () {
      var slot = synthSlot(this, "resume");
      slot.paused = false;
      if (slot.queue.length > 0 && !slot.speaking) {
        queueTask(function () { synthNext(slot); });
      }
      return undefined;
    }, 0);
  defGlobal("SpeechSynthesis", SpeechSynthesisCtor);
  var speechSynthesisInstance = Object.create(
    SpeechSynthesisProto);
  synthSlots.set(speechSynthesisInstance, newSlot({
    pending: false, speaking: false, paused: false,
    queue: []
  }));
  if (isPage) {
    defGlobal("speechSynthesis",
      speechSynthesisInstance);
  }

  // ---------- SpeechRecognition ----------
  var grammarSlots = new WeakMap();
  var grammarSlot = slotGetter(grammarSlots,
    "SpeechGrammar");
  var SpeechGrammarProto = Object.create(
    Object.prototype);
  var SpeechGrammarCtor = function () {
    requireNew(this, SpeechGrammarCtor,
      "SpeechGrammar");
    grammarSlots.set(this, { src: "", weight: 1 });
    return this;
  };
  finishCtor(SpeechGrammarCtor, "SpeechGrammar", 0,
    SpeechGrammarProto);
  fixHasInstance(SpeechGrammarCtor);
  defAccessor(SpeechGrammarProto, "src",
    function () { return grammarSlot(this, "src").src; },
    function (value) {
      grammarSlot(this, "src").src = domString(value);
    });
  defAccessor(SpeechGrammarProto, "weight",
    function () {
      return grammarSlot(this, "weight").weight;
    },
    function (value) {
      var n = Number(value);
      if (isFinite(n)) {
        grammarSlot(this, "weight").weight = n;
      }
    });
  defGlobal("SpeechGrammar", SpeechGrammarCtor);

  var grammarListSlots = new WeakMap();
  var grammarListSlot = slotGetter(grammarListSlots,
    "SpeechGrammarList");
  var SpeechGrammarListProto = Object.create(
    Object.prototype);
  var SpeechGrammarListCtor = function () {
    requireNew(this, SpeechGrammarListCtor,
      "SpeechGrammarList");
    grammarListSlots.set(this, { items: [] });
    return this;
  };
  finishCtor(SpeechGrammarListCtor, "SpeechGrammarList",
    0, SpeechGrammarListProto);
  fixHasInstance(SpeechGrammarListCtor);
  defGetter(SpeechGrammarListProto, "length",
    function () {
      return grammarListSlot(this, "length")
        .items.length;
    });
  defMethod(SpeechGrammarListProto, "item",
    function (index) {
      var items = grammarListSlot(this, "item").items;
      var i = Math.trunc(Number(index));
      return i >= 0 && i < items.length ? items[i]
        : null;
    }, 1);
  function grammarAdd(list, src, weight) {
    var slot = grammarListSlot(list, "addFromURI");
    var grammar = new SpeechGrammarCtor();
    grammar.src = src;
    if (weight !== undefined) grammar.weight = weight;
    slot.items.push(grammar);
    Object.defineProperty(list,
      String(slot.items.length - 1), {
        value: grammar, enumerable: true,
        configurable: true
      });
    return undefined;
  }
  defMethod(SpeechGrammarListProto, "addFromURI",
    function (src, weight) {
      return grammarAdd(this, domString(src), weight);
    }, 1);
  defMethod(SpeechGrammarListProto, "addFromString",
    function (string, weight) {
      return grammarAdd(this,
        "data:application/srgs+xml," +
        encodeURIComponent(domString(string)), weight);
    }, 1);
  defGlobal("SpeechGrammarList", SpeechGrammarListCtor);

  var alternativeIface = fieldInterface(
    "SpeechRecognitionAlternative",
    ["transcript", "confidence"]);
  var resultIface = fieldInterface(
    "SpeechRecognitionResult", ["isFinal", "length"]);
  var resultListIface = fieldInterface(
    "SpeechRecognitionResultList", ["length"]);
  var recognitionEvent = eventCtor(
    "SpeechRecognitionEvent", "Event",
    [["resultIndex", function (v) {
        return Math.trunc(Number(v)) || 0; }, 0],
     ["results", function (v) { return v; }, null],
     ["interpretation", function (v) { return v; },
      null],
     ["emma", function (v) { return v; }, null]], null);
  var recognitionErrorEvent = eventCtor(
    "SpeechRecognitionErrorEvent", "Event",
    [["error", domString, "service-not-allowed"],
     ["message", domString, ""]], null);

  var recognitionSlots = new WeakMap();
  var recognitionSlot = slotGetter(recognitionSlots,
    "SpeechRecognition");
  var SpeechRecognitionProto = Object.create(
    EventTargetProto);
  var SpeechRecognitionCtor = function () {
    requireNew(this, SpeechRecognitionCtor,
      "SpeechRecognition");
    recognitionSlots.set(this, newSlot({
      grammars: new SpeechGrammarListCtor(),
      lang: "", continuous: false,
      interimResults: false, maxAlternatives: 1,
      serviceURI: "", started: false
    }));
    return this;
  };
  finishCtor(SpeechRecognitionCtor, "SpeechRecognition",
    0, SpeechRecognitionProto);
  chainCtor(SpeechRecognitionCtor, G.EventTarget);
  defEventMethods(SpeechRecognitionProto,
    "SpeechRecognition", recognitionSlot);
  defAccessor(SpeechRecognitionProto, "grammars",
    function () {
      return recognitionSlot(this, "grammars").grammars;
    },
    function (value) {
      var slot = recognitionSlot(this, "grammars");
      if (!value || !grammarListSlots.get(value)) {
        throw new TypeError(
          "SpeechRecognition.grammars: value is " +
          "not a SpeechGrammarList");
      }
      slot.grammars = value;
    });
  ["lang", "serviceURI"].forEach(function (field) {
    defAccessor(SpeechRecognitionProto, field,
      function () {
        return recognitionSlot(this, field)[field];
      },
      function (value) {
        recognitionSlot(this, field)[field] =
          domString(value);
      });
  });
  ["continuous", "interimResults"].forEach(
    function (field) {
      defAccessor(SpeechRecognitionProto, field,
        function () {
          return recognitionSlot(this, field)[field];
        },
        function (value) {
          recognitionSlot(this, field)[field] =
            !!value;
        });
    });
  defAccessor(SpeechRecognitionProto, "maxAlternatives",
    function () {
      return recognitionSlot(this,
        "maxAlternatives").maxAlternatives;
    },
    function (value) {
      var n = Math.trunc(Number(value));
      if (isFinite(n) && n >= 0) {
        recognitionSlot(this,
          "maxAlternatives").maxAlternatives = n;
      }
    });
  ["onaudiostart", "onsoundstart", "onspeechstart",
   "onspeechend", "onsoundend", "onaudioend",
   "onresult", "onnomatch", "onerror", "onstart",
   "onend"].forEach(function (prop) {
    defHandler(SpeechRecognitionProto,
      recognitionSlot, prop);
  });
  defMethod(SpeechRecognitionProto, "start",
    function () {
      var slot = recognitionSlot(this, "start");
      if (slot.started) {
        throw domError("InvalidStateError",
          "SpeechRecognition.start: recognition " +
          "has already started");
      }
      slot.started = true;
      var self = this;
      queueTask(function () {
        if (!slot.started) return;
        fireEvent(self, slot, new G.Event("start"));
        // No ASR host / no microphone: honest error.
        fireEvent(self, slot,
          new recognitionErrorEvent.ctor("error", {
            error: "service-not-allowed",
            message: "speech recognition is not " +
              "available in this build (no " +
              "recognition service or microphone)"
          }));
        slot.started = false;
        fireEvent(self, slot, new G.Event("end"));
      });
      return undefined;
    }, 0);
  defMethod(SpeechRecognitionProto, "stop",
    function () {
      var slot = recognitionSlot(this, "stop");
      if (slot.started) {
        slot.started = false;
        var self = this;
        queueTask(function () {
          fireEvent(self, slot, new G.Event("end"));
        });
      }
      return undefined;
    }, 0);
  defMethod(SpeechRecognitionProto, "abort",
    function () {
      var slot = recognitionSlot(this, "abort");
      if (slot.started) {
        slot.started = false;
        var self = this;
        queueTask(function () {
          fireEvent(self, slot, new G.Event("end"));
        });
      }
      return undefined;
    }, 0);
  defGlobal("SpeechRecognition", SpeechRecognitionCtor);
  // Stage 1C: no webkit-prefixed alias (Chrome-shape
  // trap; the unprefixed name stays, with its honest
  // service-not-allowed error event).
  deleteGlobals(["webkitSpeechRecognition"]);

  // ---------- ImageBitmap / createImageBitmap ----------
  var bitmapSlots = new WeakMap();
  var bitmapSlot = slotGetter(bitmapSlots, "ImageBitmap");
  var ImageBitmapProto = Object.create(Object.prototype);
  var ImageBitmapCtor = illegalCtor("ImageBitmap",
    ImageBitmapProto);
  fixHasInstance(ImageBitmapCtor);
  defGetter(ImageBitmapProto, "width", function () {
    return bitmapSlot(this, "width").width;
  });
  defGetter(ImageBitmapProto, "height", function () {
    return bitmapSlot(this, "height").height;
  });
  defMethod(ImageBitmapProto, "close", function () {
    var slot = bitmapSlot(this, "close");
    slot.width = 0;
    slot.height = 0;
    slot.data = new Uint8ClampedArray(0);
    slot.closed = true;
    return undefined;
  }, 0);
  defGlobal("ImageBitmap", ImageBitmapCtor);
  function makeBitmap(width, height, data) {
    var obj = Object.create(ImageBitmapProto);
    bitmapSlots.set(obj, {
      width: width, height: height,
      data: data, closed: false
    });
    return obj;
  }
  function cropResizePixels(srcW, srcH, srcData,
      sx, sy, sw, sh, outW, outH) {
    var out = new Uint8ClampedArray(outW * outH * 4);
    for (var y = 0; y < outH; y++) {
      var srcY = sy + Math.floor(y * sh / outH);
      for (var x = 0; x < outW; x++) {
        var srcX = sx + Math.floor(x * sw / outW);
        var si = (srcY * srcW + srcX) * 4;
        var di = (y * outW + x) * 4;
        if (srcX >= 0 && srcX < srcW && srcY >= 0 &&
            srcY < srcH) {
          out[di] = srcData[si];
          out[di + 1] = srcData[si + 1];
          out[di + 2] = srcData[si + 2];
          out[di + 3] = srcData[si + 3];
        }
      }
    }
    return out;
  }
  function inflateBytes(bytes) {
    var stream = new G.DecompressionStream("deflate");
    var writer = stream.writable.getWriter();
    writer.write(bytes);
    writer.close();
    var reader = stream.readable.getReader();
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
        chunks.push(result.value);
        total += result.value.length;
        return step();
      });
    }
    return step();
  }
  function decodePng(bytes) {
    var pos = 8;
    var width = 0, height = 0, bitDepth = 8;
    var colorType = 6, interlace = 0;
    var palette = null, trns = null;
    var idat = [];
    var idatLength = 0;
    function u32(offset) {
      return ((bytes[offset] << 24) |
        (bytes[offset + 1] << 16) |
        (bytes[offset + 2] << 8) |
        bytes[offset + 3]) >>> 0;
    }
    while (pos + 8 <= bytes.length) {
      var length = u32(pos);
      var type = String.fromCharCode(bytes[pos + 4],
        bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]);
      var dataStart = pos + 8;
      if (type === "IHDR") {
        width = u32(dataStart);
        height = u32(dataStart + 4);
        bitDepth = bytes[dataStart + 8];
        colorType = bytes[dataStart + 9];
        interlace = bytes[dataStart + 12];
      } else if (type === "PLTE") {
        palette = bytes.subarray(dataStart,
          dataStart + length);
      } else if (type === "tRNS") {
        trns = bytes.subarray(dataStart,
          dataStart + length);
      } else if (type === "IDAT") {
        idat.push(bytes.subarray(dataStart,
          dataStart + length));
        idatLength += length;
      } else if (type === "IEND") {
        break;
      }
      pos = dataStart + length + 4;
    }
    if (!width || !height || interlace !== 0 ||
        (bitDepth !== 8 && bitDepth !== 16)) {
      return Promise.reject(domError(
        "InvalidStateError",
        "createImageBitmap: unsupported PNG encoding"));
    }
    var channels = colorType === 0 ? 1
      : colorType === 2 ? 3
      : colorType === 3 ? 1
      : colorType === 4 ? 2
      : colorType === 6 ? 4 : 0;
    if (!channels) {
      return Promise.reject(domError(
        "InvalidStateError",
        "createImageBitmap: unsupported PNG colour " +
        "type " + colorType));
    }
    var compressed = new Uint8Array(idatLength);
    var offset = 0;
    idat.forEach(function (chunk) {
      compressed.set(chunk, offset);
      offset += chunk.length;
    });
    return inflateBytes(compressed).then(
      function (raw) {
        var bytesPerPixel = channels *
          (bitDepth / 8);
        var stride = width * bytesPerPixel;
        var out = new Uint8ClampedArray(
          width * height * 4);
        var prevRow = new Uint8Array(stride);
        var p = 0;
        for (var y = 0; y < height; y++) {
          var filter = raw[p++];
          var row = raw.subarray(p, p + stride);
          p += stride;
          var recon = new Uint8Array(stride);
          for (var i = 0; i < stride; i++) {
            var left = i >= bytesPerPixel
              ? recon[i - bytesPerPixel] : 0;
            var up = prevRow[i];
            var upLeft = i >= bytesPerPixel
              ? prevRow[i - bytesPerPixel] : 0;
            var value = row[i];
            if (filter === 1) value += left;
            else if (filter === 2) value += up;
            else if (filter === 3) {
              value += Math.floor((left + up) / 2);
            } else if (filter === 4) {
              var paeth = left + up - upLeft;
              var pa = Math.abs(paeth - left);
              var pb = Math.abs(paeth - up);
              var pc = Math.abs(paeth - upLeft);
              value += pa <= pb && pa <= pc ? left
                : pb <= pc ? up : upLeft;
            }
            recon[i] = value & 255;
          }
          prevRow = recon;
          var step = bitDepth / 8;
          for (var x = 0; x < width; x++) {
            var si = x * bytesPerPixel;
            var di = (y * width + x) * 4;
            function sample(channel) {
              return recon[si + channel * step];
            }
            if (colorType === 0) {
              out[di] = out[di + 1] = out[di + 2] =
                sample(0);
              out[di + 3] = 255;
            } else if (colorType === 2) {
              out[di] = sample(0);
              out[di + 1] = sample(1);
              out[di + 2] = sample(2);
              out[di + 3] = 255;
            } else if (colorType === 3) {
              var index = sample(0);
              out[di] = palette ? palette[index * 3] : 0;
              out[di + 1] = palette
                ? palette[index * 3 + 1] : 0;
              out[di + 2] = palette
                ? palette[index * 3 + 2] : 0;
              out[di + 3] = trns && index < trns.length
                ? trns[index] : 255;
            } else if (colorType === 4) {
              out[di] = out[di + 1] = out[di + 2] =
                sample(0);
              out[di + 3] = sample(1);
            } else {
              out[di] = sample(0);
              out[di + 1] = sample(1);
              out[di + 2] = sample(2);
              out[di + 3] = sample(3);
            }
          }
        }
        return { width: width, height: height,
          data: out };
      });
  }
  function decodeBmp(bytes) {
    function u16(o) { return bytes[o] | (bytes[o + 1] << 8); }
    function u32(o) {
      return (bytes[o] | (bytes[o + 1] << 8) |
        (bytes[o + 2] << 16) |
        (bytes[o + 3] << 24)) >>> 0;
    }
    function i32(o) { return u32(o) | 0; }
    var dataOffset = u32(10);
    var width = i32(18);
    var rawHeight = i32(22);
    var bpp = u16(28);
    var compression = u32(30);
    if (!width || !rawHeight ||
        (bpp !== 24 && bpp !== 32) || compression !== 0) {
      return Promise.reject(domError(
        "InvalidStateError",
        "createImageBitmap: unsupported BMP encoding"));
    }
    var height = Math.abs(rawHeight);
    var topDown = rawHeight < 0;
    var rowSize = Math.floor((bpp * width + 31) / 32) * 4;
    var out = new Uint8ClampedArray(width * height * 4);
    for (var y = 0; y < height; y++) {
      var srcY = topDown ? y : height - 1 - y;
      for (var x = 0; x < width; x++) {
        var si = dataOffset + srcY * rowSize +
          x * (bpp / 8);
        var di = (y * width + x) * 4;
        out[di] = bytes[si + 2];
        out[di + 1] = bytes[si + 1];
        out[di + 2] = bytes[si];
        out[di + 3] = bpp === 32 ? bytes[si + 3] : 255;
      }
    }
    return Promise.resolve({ width: width,
      height: height, data: out });
  }
  function decodeImageBytes(bytes) {
    // Stage 5b: the host decoder first (registry.
    // hostCompletion: engine pluto-paint decode_image —
    // JPEG/GIF/WebP/PNG/BMP/ICO + SVG rasterisation +
    // EXIF orientation; image-crate fallback in realms
    // with no engine host). The JS PNG/BMP decoders stay
    // as the no-host fallback.
    var reg = G[Symbol.for("pluto.registry")];
    if (reg && reg.hostCompletion &&
        typeof reg.hostCompletion.call === "function") {
      try {
        var answer = JSON.parse(reg.hostCompletion.call(
          "imageDecode",
          JSON.stringify({
            dataB64: b64EncodeBytes(bytes)
          })));
        if (answer && answer.ok) {
          return Promise.resolve({
            width: answer.width, height: answer.height,
            data: new Uint8ClampedArray(
              b64DecodeBytes(answer.dataB64))
          });
        }
        if (answer && answer.error &&
            !(bytes.length > 8 && bytes[0] === 137) &&
            !(bytes.length > 2 && bytes[0] === 66 &&
              bytes[1] === 77)) {
          return Promise.reject(domError(
            "InvalidStateError", answer.error));
        }
      } catch (e) { /* fall through to JS decoders */ }
    }
    if (bytes.length > 8 && bytes[0] === 137 &&
        bytes[1] === 80 && bytes[2] === 78 &&
        bytes[3] === 71) {
      return decodePng(bytes);
    }
    if (bytes.length > 2 && bytes[0] === 66 &&
        bytes[1] === 77) {
      return decodeBmp(bytes);
    }
    return Promise.reject(domError("InvalidStateError",
      "createImageBitmap: the source image could " +
      "not be decoded"));
  }
  // Cross-part slot registry: build.rs splits this
  // file into tok prelude parts 27/28 at the
  // OffscreenCanvas marker (cumulative prelude size
  // otherwise breaks large page scripts in tok-js);
  // part 28 registers its slots here so
  // pixelsFromSource sees them. In QuickJS the file
  // runs whole and the same assignments happen.
  var sharedSlots = { offscreenSlots: null,
    videoFrameSlots: null };
  function pixelsFromSource(source) {
    // Returns {width,height,data} or a Promise of it,
    // or null when the source kind is unsupported.
    var bitmap = source && bitmapSlots.get(source);
    if (bitmap) {
      if (bitmap.closed) {
        throw domError("InvalidStateError",
          "createImageBitmap: the source ImageBitmap " +
          "is closed");
      }
      return { width: bitmap.width,
        height: bitmap.height, data: bitmap.data };
    }
    var offscreen = source && sharedSlots.offscreenSlots &&
      sharedSlots.offscreenSlots.get(source);
    if (offscreen) return offscreenPixels(offscreen);
    var frame = source && sharedSlots.videoFrameSlots &&
      sharedSlots.videoFrameSlots.get(source);
    if (frame) {
      if (frame.closed) {
        throw domError("InvalidStateError",
          "createImageBitmap: the source VideoFrame " +
          "is closed");
      }
      return { width: frame.displayWidth,
        height: frame.displayHeight,
        data: frameRgba(frame) };
    }
    if (source && typeof G.ImageData === "function" &&
        source instanceof G.ImageData) {
      return { width: source.width,
        height: source.height, data: source.data };
    }
    if (source && typeof G.HTMLCanvasElement ===
          "function" &&
        source instanceof G.HTMLCanvasElement) {
      var ctx = source.getContext("2d");
      if (!ctx) {
        throw domError("InvalidStateError",
          "createImageBitmap: the source canvas has " +
          "no 2d context");
      }
      var imageData = ctx.getImageData(0, 0,
        source.width, source.height);
      return { width: source.width,
        height: source.height, data: imageData.data };
    }
    if (source && typeof G.HTMLImageElement ===
          "function" &&
        source instanceof G.HTMLImageElement) {
      var w = source.naturalWidth || source.width;
      var h = source.naturalHeight || source.height;
      if (!w || !h || !source.complete) {
        throw domError("InvalidStateError",
          "createImageBitmap: the source image is " +
          "not loaded");
      }
      var canvas = G.document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      var cctx = canvas.getContext("2d");
      cctx.drawImage(source, 0, 0);
      var data = cctx.getImageData(0, 0, w, h);
      return { width: w, height: h, data: data.data };
    }
    return null;
  }
  var createImageBitmapFn = function (source) {
    var args = Array.prototype.slice.call(arguments, 1);
    var options = {};
    var sx = 0, sy = 0, sw = null, sh = null;
    if (args.length === 1) {
      options = args[0] || {};
    } else if (args.length >= 4) {
      sx = Math.trunc(Number(args[0]));
      sy = Math.trunc(Number(args[1]));
      sw = Math.trunc(Number(args[2]));
      sh = Math.trunc(Number(args[3]));
      options = args[4] || {};
      if (!sw || !sh) {
        return Promise.reject(domError(
          "IndexSizeError",
          "createImageBitmap: source width and " +
          "height must be non-zero"));
      }
      if (sw < 0) { sx += sw; sw = -sw; }
      if (sh < 0) { sy += sh; sh = -sh; }
    } else if (args.length > 0) {
      return Promise.reject(new TypeError(
        "createImageBitmap: " + (args.length + 1) +
        " arguments present; 1, 2, 5, or 6 required"));
    }
    if (options && typeof options === "object") {
      var enums = [
        ["imageOrientation",
          ["none", "flipY", "from-image"]],
        ["premultiplyAlpha", ["none", "premultiply",
          "default"]],
        ["colorSpaceConversion", ["none", "default"]],
        ["resizeQuality", ["pixelated", "low",
          "medium", "high"]]
      ];
      for (var i = 0; i < enums.length; i++) {
        var value = options[enums[i][0]];
        if (value !== undefined &&
            enums[i][1].indexOf(domString(value)) < 0) {
          return Promise.reject(new TypeError(
            "createImageBitmap: The provided value " +
            "'" + domString(value) + "' is not a " +
            "valid enum value for " + enums[i][0] +
            "."));
        }
      }
    }
    var pixelsPromise;
    try {
      if (isBlob(source)) {
        pixelsPromise = blobBytes(source).then(
          decodeImageBytes);
      } else {
        var pixels = pixelsFromSource(source);
        if (!pixels) {
          return Promise.reject(new TypeError(
            "createImageBitmap: parameter 1 is not " +
            "a supported image source"));
        }
        pixelsPromise = Promise.resolve(pixels);
      }
    } catch (e) {
      return Promise.reject(e);
    }
    return pixelsPromise.then(function (pixels) {
      var cropW = sw === null ? pixels.width : sw;
      var cropH = sh === null ? pixels.height : sh;
      var outW = options.resizeWidth !== undefined
        ? Math.trunc(Number(options.resizeWidth))
        : cropW;
      var outH = options.resizeHeight !== undefined
        ? Math.trunc(Number(options.resizeHeight))
        : cropH;
      if (options.resizeWidth !== undefined &&
          options.resizeHeight === undefined) {
        outH = Math.max(1, Math.round(
          cropH * outW / cropW));
      }
      if (options.resizeHeight !== undefined &&
          options.resizeWidth === undefined) {
        outW = Math.max(1, Math.round(
          cropW * outH / cropH));
      }
      if (!outW || !outH || outW < 0 || outH < 0) {
        throw domError("IndexSizeError",
          "createImageBitmap: resize dimensions " +
          "must be non-zero");
      }
      var data = cropResizePixels(pixels.width,
        pixels.height, pixels.data, sx, sy, cropW,
        cropH, outW, outH);
      if (options.imageOrientation === "flipY") {
        var flipped = new Uint8ClampedArray(data.length);
        var rowBytes = outW * 4;
        for (var y = 0; y < outH; y++) {
          flipped.set(data.subarray(
            (outH - 1 - y) * rowBytes,
            (outH - y) * rowBytes), y * rowBytes);
        }
        data = flipped;
      }
      return makeBitmap(outW, outH, data);
    });
  };
  try {
    Object.defineProperty(createImageBitmapFn, "name",
      { value: "createImageBitmap" });
    Object.defineProperty(createImageBitmapFn, "length",
      { value: 1 });
  } catch (e) { /* ignore */ }
  defGlobal("createImageBitmap", createImageBitmapFn);

  // PNG encoder (stored deflate blocks) for
  // convertToBlob in both realms.
  var crcTable = null;
  function crc32(bytes) {
    if (!crcTable) {
      crcTable = [];
      for (var n = 0; n < 256; n++) {
        var c = n;
        for (var k = 0; k < 8; k++) {
          c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
        }
        crcTable.push(c >>> 0);
      }
    }
    var crc = 0xffffffff;
    for (var i = 0; i < bytes.length; i++) {
      crc = crcTable[(crc ^ bytes[i]) & 255] ^
        (crc >>> 8);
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
  function encodePng(width, height, data) {
    var rawLength = height * (1 + width * 4);
    var raw = new Uint8Array(rawLength);
    for (var y = 0; y < height; y++) {
      raw[y * (1 + width * 4)] = 0;
      raw.set(data.subarray(y * width * 4,
        (y + 1) * width * 4), y * (1 + width * 4) + 1);
    }
    // zlib stream of stored blocks.
    var blocks = Math.max(1,
      Math.ceil(rawLength / 65535));
    var zlib = new Uint8Array(2 + rawLength +
      blocks * 5 + 4);
    zlib[0] = 0x78;
    zlib[1] = 0x01;
    var p = 2, offset = 0;
    while (offset < rawLength || p === 2) {
      var chunk = Math.min(65535, rawLength - offset);
      var last = offset + chunk >= rawLength;
      zlib[p++] = last ? 1 : 0;
      zlib[p++] = chunk & 255;
      zlib[p++] = (chunk >> 8) & 255;
      zlib[p++] = (~chunk) & 255;
      zlib[p++] = ((~chunk) >> 8) & 255;
      zlib.set(raw.subarray(offset, offset + chunk), p);
      p += chunk;
      offset += chunk;
      if (last) break;
    }
    var adler = adler32(raw);
    zlib[p++] = (adler >> 24) & 255;
    zlib[p++] = (adler >> 16) & 255;
    zlib[p++] = (adler >> 8) & 255;
    zlib[p++] = adler & 255;
    function chunkBytes(type, payload) {
      var out = new Uint8Array(12 + payload.length);
      var length = payload.length;
      out[0] = (length >> 24) & 255;
      out[1] = (length >> 16) & 255;
      out[2] = (length >> 8) & 255;
      out[3] = length & 255;
      for (var i = 0; i < 4; i++) {
        out[4 + i] = type.charCodeAt(i);
      }
      out.set(payload, 8);
      var crc = crc32(out.subarray(4, 8 + length));
      out[8 + length] = (crc >> 24) & 255;
      out[9 + length] = (crc >> 16) & 255;
      out[10 + length] = (crc >> 8) & 255;
      out[11 + length] = crc & 255;
      return out;
    }
    var ihdr = new Uint8Array(13);
    ihdr[0] = (width >> 24) & 255;
    ihdr[1] = (width >> 16) & 255;
    ihdr[2] = (width >> 8) & 255;
    ihdr[3] = width & 255;
    ihdr[4] = (height >> 24) & 255;
    ihdr[5] = (height >> 16) & 255;
    ihdr[6] = (height >> 8) & 255;
    ihdr[7] = height & 255;
    ihdr[8] = 8;
    ihdr[9] = 6;
    var signature = new Uint8Array(
      [137, 80, 78, 71, 13, 10, 26, 10]);
    var parts = [signature, chunkBytes("IHDR", ihdr),
      chunkBytes("IDAT", zlib.subarray(0, p)),
      chunkBytes("IEND", new Uint8Array(0))];
    var total = 0;
    parts.forEach(function (part) {
      total += part.length;
    });
    var png = new Uint8Array(total);
    var at = 0;
    parts.forEach(function (part) {
      png.set(part, at);
      at += part.length;
    });
    return png;
  }

  // === PRELUDE SPLIT (build.rs splits here) ===
  // ---------- OffscreenCanvas ----------
  var offscreenSlots = new WeakMap();
  sharedSlots.offscreenSlots = offscreenSlots;
  var offscreenSlot = slotGetter(offscreenSlots,
    "OffscreenCanvas");
  var OffscreenCanvasProto = Object.create(
    EventTargetProto);
  var OffscreenCanvasCtor = function (width, height) {
    requireNew(this, OffscreenCanvasCtor,
      "OffscreenCanvas");
    if (arguments.length < 2) {
      throw new TypeError("Failed to construct " +
        "'OffscreenCanvas': 2 arguments required, " +
        "but only " + arguments.length + " present.");
    }
    var w = Math.trunc(Number(width));
    var h = Math.trunc(Number(height));
    if (!isFinite(w) || !isFinite(h)) {
      w = 0;
      h = 0;
    }
    offscreenSlots.set(this, newSlot({
      width: Math.max(0, w), height: Math.max(0, h),
      mode: null, hostCanvas: null, hostCtx: null,
      ctx: null, pixels: null, placeholder: null
    }));
    return this;
  };
  finishCtor(OffscreenCanvasCtor, "OffscreenCanvas", 2,
    OffscreenCanvasProto);
  chainCtor(OffscreenCanvasCtor, G.EventTarget);
  defEventMethods(OffscreenCanvasProto,
    "OffscreenCanvas", offscreenSlot);
  defHandler(OffscreenCanvasProto, offscreenSlot,
    "oncontextlost");
  defHandler(OffscreenCanvasProto, offscreenSlot,
    "oncontextrestored");
  function offscreenResize(slot) {
    if (slot.hostCanvas) {
      slot.hostCanvas.width = slot.width;
      slot.hostCanvas.height = slot.height;
    }
    if (slot.pixels) {
      slot.pixels = new Uint8ClampedArray(
        slot.width * slot.height * 4);
    }
  }
  ["width", "height"].forEach(function (field) {
    defAccessor(OffscreenCanvasProto, field,
      function () {
        return offscreenSlot(this, field)[field];
      },
      function (value) {
        var slot = offscreenSlot(this, field);
        var n = Math.trunc(Number(value));
        slot[field] = isFinite(n) && n > 0 ? n : 0;
        offscreenResize(slot);
      });
  });
  function offscreenPixels(slot) {
    if (slot.hostCtx) {
      var data = slot.hostCtx.getImageData(0, 0,
        slot.width, slot.height);
      return { width: slot.width, height: slot.height,
        data: data.data };
    }
    if (!slot.pixels) {
      slot.pixels = new Uint8ClampedArray(
        slot.width * slot.height * 4);
    }
    return { width: slot.width, height: slot.height,
      data: slot.pixels };
  }

  var offCtxSlots = new WeakMap();
  var offCtxSlot = slotGetter(offCtxSlots,
    "OffscreenCanvasRenderingContext2D");
  var OffscreenCanvasRenderingContext2DProto =
    Object.create(Object.prototype);
  var OffscreenCanvasRenderingContext2DCtor =
    illegalCtor("OffscreenCanvasRenderingContext2D",
      OffscreenCanvasRenderingContext2DProto);
  fixHasInstance(OffscreenCanvasRenderingContext2DCtor);
  defGlobal("OffscreenCanvasRenderingContext2D",
    OffscreenCanvasRenderingContext2DCtor);
  defGetter(OffscreenCanvasRenderingContext2DProto,
    "canvas", function () {
      return offCtxSlot(this, "canvas").offscreen;
    });

  // Stage 1C: createConicGradient + filter are
  // state-only here (no host paint), so they are not
  // exposed; detection falls back instead of painting
  // wrong. Internal state fields stay for save/restore.
  var CTX_METHODS = ["arc", "arcTo", "beginPath",
    "bezierCurveTo", "clearRect", "clip", "closePath",
    "createImageData",
    "createLinearGradient", "createPattern",
    "createRadialGradient", "drawImage", "ellipse",
    "fill", "fillRect", "fillText",
    "getContextAttributes", "getImageData",
    "getLineDash", "getTransform", "isContextLost",
    "isPointInPath", "isPointInStroke", "lineTo",
    "measureText", "moveTo", "putImageData",
    "quadraticCurveTo", "rect", "reset",
    "resetTransform", "restore", "rotate", "roundRect",
    "save", "scale", "setLineDash", "setTransform",
    "stroke", "strokeRect", "strokeText", "transform",
    "translate"];
  var CTX_ATTRS = ["direction", "fillStyle",
    "font", "globalAlpha", "globalCompositeOperation",
    "imageSmoothingEnabled", "imageSmoothingQuality",
    "lineCap", "lineDashOffset", "lineJoin",
    "lineWidth", "miterLimit", "shadowBlur",
    "shadowColor", "shadowOffsetX", "shadowOffsetY",
    "strokeStyle", "textAlign", "textBaseline"];

  function parseColor(text) {
    if (typeof text !== "string") return null;
    var named = { black: [0, 0, 0, 255],
      white: [255, 255, 255, 255],
      red: [255, 0, 0, 255], green: [0, 128, 0, 255],
      blue: [0, 0, 255, 255], yellow: [255, 255, 0, 255],
      cyan: [0, 255, 255, 255],
      magenta: [255, 0, 255, 255],
      gray: [128, 128, 128, 255],
      grey: [128, 128, 128, 255],
      transparent: [0, 0, 0, 0] };
    var lower = text.toLowerCase().trim();
    if (named[lower]) return named[lower];
    var hex = /^#([0-9a-f]{3,8})$/.exec(lower);
    if (hex) {
      var digits = hex[1];
      if (digits.length === 3 || digits.length === 4) {
        return [
          parseInt(digits[0] + digits[0], 16),
          parseInt(digits[1] + digits[1], 16),
          parseInt(digits[2] + digits[2], 16),
          digits.length === 4
            ? parseInt(digits[3] + digits[3], 16) : 255];
      }
      if (digits.length === 6 || digits.length === 8) {
        return [
          parseInt(digits.slice(0, 2), 16),
          parseInt(digits.slice(2, 4), 16),
          parseInt(digits.slice(4, 6), 16),
          digits.length === 8
            ? parseInt(digits.slice(6, 8), 16) : 255];
      }
      return null;
    }
    var rgb = /^rgba?\(([^)]+)\)$/.exec(lower);
    if (rgb) {
      var parts = rgb[1].split(/[,\/]/).map(
        function (part) { return part.trim(); })
        .filter(function (part) { return part !== ""; });
      if (parts.length >= 3) {
        function channel(part) {
          if (part.slice(-1) === "%") {
            return Math.round(
              parseFloat(part) * 255 / 100);
          }
          return Math.round(parseFloat(part));
        }
        var alpha = parts.length > 3
          ? Math.round(parseFloat(parts[3]) *
              (parts[3].slice(-1) === "%" ? 2.55 : 255))
          : 255;
        return [channel(parts[0]), channel(parts[1]),
          channel(parts[2]), alpha];
      }
    }
    return null;
  }
  function softwareState() {
    return {
      fillStyle: "#000000", strokeStyle: "#000000",
      globalAlpha: 1, globalCompositeOperation:
        "source-over", lineWidth: 1, lineCap: "butt",
      lineJoin: "miter", miterLimit: 10,
      lineDashOffset: 0, shadowBlur: 0,
      shadowColor: "rgba(0, 0, 0, 0)", shadowOffsetX: 0,
      shadowOffsetY: 0, filter: "none",
      imageSmoothingEnabled: true,
      imageSmoothingQuality: "low", font: "10px sans-serif",
      textAlign: "start", textBaseline: "alphabetic",
      direction: "inherit",
      transform: [1, 0, 0, 1, 0, 0], pathRects: []
    };
  }
  function softwareFillRect(slot, state, x, y, w, h,
      color, clear) {
    var pixels = offscreenPixels(slot);
    var t = state.transform;
    var corners = [[x, y], [x + w, y], [x, y + h],
      [x + w, y + h]].map(function (point) {
      return [t[0] * point[0] + t[2] * point[1] + t[4],
        t[1] * point[0] + t[3] * point[1] + t[5]];
    });
    var minX = Math.floor(Math.min(corners[0][0],
      corners[1][0], corners[2][0], corners[3][0]));
    var maxX = Math.ceil(Math.max(corners[0][0],
      corners[1][0], corners[2][0], corners[3][0]));
    var minY = Math.floor(Math.min(corners[0][1],
      corners[1][1], corners[2][1], corners[3][1]));
    var maxY = Math.ceil(Math.max(corners[0][1],
      corners[1][1], corners[2][1], corners[3][1]));
    var alpha = clear ? 1
      : (color[3] / 255) * state.globalAlpha;
    for (var py = minY; py < maxY; py++) {
      if (py < 0 || py >= slot.height) continue;
      for (var px = minX; px < maxX; px++) {
        if (px < 0 || px >= slot.width) continue;
        var di = (py * slot.width + px) * 4;
        if (clear) {
          pixels.data[di] = pixels.data[di + 1] =
            pixels.data[di + 2] = pixels.data[di + 3] = 0;
        } else if (alpha >= 1) {
          pixels.data[di] = color[0];
          pixels.data[di + 1] = color[1];
          pixels.data[di + 2] = color[2];
          pixels.data[di + 3] = 255;
        } else {
          pixels.data[di] = Math.round(
            color[0] * alpha +
            pixels.data[di] * (1 - alpha));
          pixels.data[di + 1] = Math.round(
            color[1] * alpha +
            pixels.data[di + 1] * (1 - alpha));
          pixels.data[di + 2] = Math.round(
            color[2] * alpha +
            pixels.data[di + 2] * (1 - alpha));
          pixels.data[di + 3] = Math.round(255 * alpha +
            pixels.data[di + 3] * (1 - alpha));
        }
      }
    }
    slot.pixels = pixels.data;
  }
  function blitPixels(off, srcData, srcW, srcH,
      dx, dy, alphaScale) {
    var replace = alphaScale === 1;
    var dest = offscreenPixels(off);
    for (var y = 0; y < srcH; y++) {
      for (var x = 0; x < srcW; x++) {
        var tx = dx + x, ty = dy + y;
        if (tx < 0 || ty < 0 || tx >= off.width ||
            ty >= off.height) continue;
        var si = (y * srcW + x) * 4;
        var di = (ty * off.width + tx) * 4;
        var alpha = replace ? 1
          : (srcData[si + 3] / 255) * alphaScale;
        for (var c = 0; c < 3; c++) {
          dest.data[di + c] = Math.round(
            srcData[si + c] * alpha +
            dest.data[di + c] * (1 - alpha));
        }
        dest.data[di + 3] = replace ? srcData[si + 3]
          : Math.round(255 * alpha +
            dest.data[di + 3] * (1 - alpha));
      }
    }
    off.pixels = dest.data;
  }
  function softwareCtxMethod(name) {
    return function () {
      var slot = offCtxSlot(this, name);
      if (slot.hostCtx) {
        return slot.hostCtx[name].apply(slot.hostCtx,
          arguments);
      }
      var off = offscreenSlots.get(slot.offscreen);
      var state = slot.state;
      var args = arguments;
      function num(i) { return Number(args[i]); }
      function fill(x, y, w, h, style, clear) {
        softwareFillRect(off, state, x, y, w, h,
          clear ? null
            : parseColor(style) || [0, 0, 0, 255],
          clear);
      }
      switch (name) {
        case "save":
          slot.stack.push(JSON.parse(
            JSON.stringify(state)));
          return undefined;
        case "restore":
          if (slot.stack.length) {
            slot.state = slot.stack.pop();
          }
          return undefined;
        case "translate":
          state.transform[4] += num(0);
          state.transform[5] += num(1);
          return undefined;
        case "scale":
          state.transform[0] *= num(0);
          state.transform[3] *= num(1);
          return undefined;
        case "rotate": {
          var cos = Math.cos(num(0));
          var sin = Math.sin(num(0));
          var t = state.transform;
          state.transform = [
            t[0] * cos + t[2] * sin,
            t[1] * cos + t[3] * sin,
            t[2] * cos - t[0] * sin,
            t[3] * cos - t[1] * sin, t[4], t[5]];
          return undefined;
        }
        case "setTransform":
          state.transform = args.length === 1 &&
            args[0] && typeof args[0] === "object"
            ? [args[0].a, args[0].b, args[0].c,
               args[0].d, args[0].e, args[0].f]
            : [num(0), num(1), num(2), num(3),
               num(4), num(5)];
          return undefined;
        case "resetTransform":
          state.transform = [1, 0, 0, 1, 0, 0];
          return undefined;
        case "transform": {
          var m = [num(0), num(1), num(2), num(3),
            num(4), num(5)];
          var cur = state.transform;
          state.transform = [
            cur[0] * m[0] + cur[2] * m[1],
            cur[1] * m[0] + cur[3] * m[1],
            cur[0] * m[2] + cur[2] * m[3],
            cur[1] * m[2] + cur[3] * m[3],
            cur[0] * m[4] + cur[2] * m[5] + cur[4],
            cur[1] * m[4] + cur[3] * m[5] + cur[5]];
          return undefined;
        }
        case "getTransform": {
          var gt = state.transform;
          if (typeof G.DOMMatrix === "function") {
            try {
              return new G.DOMMatrix(gt.slice());
            } catch (e) { /* plain object */ }
          }
          return { a: gt[0], b: gt[1], c: gt[2],
            d: gt[3], e: gt[4], f: gt[5], is2D: true,
            isIdentity: gt.join(",") === "1,0,0,1,0,0" };
        }
        case "fillRect":
          fill(num(0), num(1), num(2), num(3),
            state.fillStyle, false);
          return undefined;
        case "clearRect":
          fill(num(0), num(1), num(2), num(3), null,
            true);
          return undefined;
        case "strokeRect": {
          var lw = state.lineWidth;
          fill(num(0), num(1), num(2), lw,
            state.strokeStyle, false);
          fill(num(0), num(1) + num(3) - lw, num(2),
            lw, state.strokeStyle, false);
          fill(num(0), num(1), lw, num(3),
            state.strokeStyle, false);
          fill(num(0) + num(2) - lw, num(1), lw,
            num(3), state.strokeStyle, false);
          return undefined;
        }
        case "beginPath":
          state.pathRects = [];
          return undefined;
        case "rect":
        case "roundRect":
          state.pathRects.push([num(0), num(1),
            num(2), num(3)]);
          return undefined;
        case "fill":
        case "stroke":
          state.pathRects.forEach(function (rect) {
            fill(rect[0], rect[1], rect[2],
              name === "fill" ? rect[3]
                : state.lineWidth,
              name === "fill" ? state.fillStyle
                : state.strokeStyle, false);
          });
          return undefined;
        case "createImageData": {
          var w = args[0] && typeof args[0] === "object"
            ? args[0].width : Math.trunc(num(0));
          var h = args[0] && typeof args[0] === "object"
            ? args[0].height : Math.trunc(num(1));
          return new G.ImageData(Math.abs(w),
            Math.abs(h));
        }
        case "getImageData": {
          var pixels = offscreenPixels(off);
          var gw = Math.trunc(num(2));
          var gh = Math.trunc(num(3));
          if (!gw || !gh) {
            throw domError("IndexSizeError",
              "getImageData: width and height must " +
              "be non-zero");
          }
          return new G.ImageData(cropResizePixels(
            off.width, off.height, pixels.data,
            Math.trunc(num(0)), Math.trunc(num(1)),
            gw, gh, Math.abs(gw), Math.abs(gh)),
            Math.abs(gw), Math.abs(gh));
        }
        case "putImageData":
          blitPixels(off, args[0].data, args[0].width,
            args[0].height, Math.trunc(num(1)),
            Math.trunc(num(2)), 1);
          return undefined;
        case "drawImage": {
          var source = pixelsFromSource(args[0]);
          if (!source) {
            throw new TypeError("drawImage: parameter " +
              "1 is not a supported image source");
          }
          var rect = args.length === 3
            ? [0, 0, source.width, source.height,
               num(1), num(2), source.width,
               source.height]
            : args.length === 5
            ? [0, 0, source.width, source.height,
               num(1), num(2), num(3), num(4)]
            : args.length === 9
            ? [num(1), num(2), num(3), num(4), num(5),
               num(6), num(7), num(8)]
            : null;
          if (!rect) {
            throw new TypeError("drawImage: " +
              args.length + " arguments present; " +
              "3, 5, or 9 required");
          }
          var dw = Math.max(1, Math.trunc(rect[6]));
          var dh = Math.max(1, Math.trunc(rect[7]));
          blitPixels(off, cropResizePixels(
            source.width, source.height, source.data,
            rect[0], rect[1], rect[2], rect[3], dw, dh),
            dw, dh, Math.trunc(rect[4]),
            Math.trunc(rect[5]),
            state.globalAlpha === 1 ? 0.999999
              : state.globalAlpha);
          return undefined;
        }
        case "measureText": {
          var textWidth = domString(args[0]).length * 8;
          return { width: textWidth,
            actualBoundingBoxLeft: 0,
            actualBoundingBoxRight: textWidth,
            actualBoundingBoxAscent: 8,
            actualBoundingBoxDescent: 2,
            fontBoundingBoxAscent: 8,
            fontBoundingBoxDescent: 2 };
        }
        case "getContextAttributes":
          return { alpha: true, desynchronized: false,
            colorSpace: "srgb",
            willReadFrequently: false };
        case "isContextLost":
          return false;
        case "getLineDash":
          return slot.lineDash.slice();
        case "setLineDash":
          slot.lineDash = Array.prototype.slice.call(
            args[0] || []);
          return undefined;
        case "isPointInPath":
        case "isPointInStroke":
          return false;
        case "createLinearGradient":
        case "createRadialGradient":
        case "createConicGradient":
          return { addColorStop: function () {} };
        case "createPattern":
          return { setTransform: function () {} };
        case "reset":
          slot.state = softwareState();
          slot.stack = [];
          off.pixels = new Uint8ClampedArray(
            off.width * off.height * 4);
          return undefined;
        default:
          // Paths/text/clip are state-only on the
          // software surface (stated partial).
          return undefined;
      }
    };
  }
  CTX_METHODS.forEach(function (name) {
    defMethod(OffscreenCanvasRenderingContext2DProto,
      name, softwareCtxMethod(name),
      name === "drawImage" ? 1 : 0);
  });
  CTX_ATTRS.forEach(function (name) {
    defAccessor(OffscreenCanvasRenderingContext2DProto,
      name,
      function () {
        var slot = offCtxSlot(this, name);
        if (slot.hostCtx) return slot.hostCtx[name];
        return slot.state[name];
      },
      function (value) {
        var slot = offCtxSlot(this, name);
        if (slot.hostCtx) {
          slot.hostCtx[name] = value;
          return;
        }
        if (name === "fillStyle" ||
            name === "strokeStyle") {
          if (typeof value === "string" &&
              parseColor(value)) {
            slot.state[name] = value;
          }
          return;
        }
        if (name === "globalAlpha") {
          var n = Number(value);
          if (isFinite(n) && n >= 0 && n <= 1) {
            slot.state[name] = n;
          }
          return;
        }
        slot.state[name] = value;
      });
  });

  defMethod(OffscreenCanvasProto, "getContext",
    function (kind, attributes) {
      var slot = offscreenSlot(this, "getContext");
      var name = domString(kind);
      if (name !== "2d") {
        // No WebGL/bitmaprenderer host for offscreen.
        return null;
      }
      if (slot.mode && slot.mode !== "2d") return null;
      if (slot.ctx) return slot.ctx;
      slot.mode = "2d";
      var hostCtx = null;
      if (isPage && G.document &&
          typeof G.document.createElement === "function") {
        try {
          var canvas = G.document.createElement(
            "canvas");
          canvas.width = slot.width;
          canvas.height = slot.height;
          hostCtx = canvas.getContext("2d", attributes);
          if (hostCtx) {
            slot.hostCanvas = canvas;
            slot.hostCtx = hostCtx;
          }
        } catch (e) { hostCtx = null; }
      }
      var ctx = Object.create(
        OffscreenCanvasRenderingContext2DProto);
      offCtxSlots.set(ctx, newSlot({
        offscreen: this, hostCtx: hostCtx,
        state: softwareState(), stack: [], lineDash: []
      }));
      slot.ctx = ctx;
      return ctx;
    }, 1);
  defMethod(OffscreenCanvasProto, "convertToBlob",
    function (options) {
      var slot = offscreenSlot(this, "convertToBlob");
      var type = options && options.type !== undefined
        ? domString(options.type) : "image/png";
      var pixels = offscreenPixels(slot);
      // PNG is the encoder both realms have; other
      // types fall back to PNG (spec fallback).
      void type;
      var png = encodePng(Math.max(1, slot.width),
        Math.max(1, slot.height), pixels.data);
      return Promise.resolve(new G.Blob([png],
        { type: "image/png" }));
    }, 0);
  defMethod(OffscreenCanvasProto,
    "transferToImageBitmap", function () {
      var slot = offscreenSlot(this,
        "transferToImageBitmap");
      var pixels = offscreenPixels(slot);
      var bitmap = makeBitmap(slot.width, slot.height,
        new Uint8ClampedArray(pixels.data));
      if (slot.hostCtx) {
        slot.hostCtx.clearRect(0, 0, slot.width,
          slot.height);
      }
      if (slot.pixels) {
        slot.pixels = new Uint8ClampedArray(
          slot.width * slot.height * 4);
      }
      return bitmap;
    }, 0);
  defMethod(OffscreenCanvasProto, "commit", function () {
    var slot = offscreenSlot(this, "commit");
    if (!slot.placeholder) return undefined;
    var pixels = offscreenPixels(slot);
    var placeholder = slot.placeholder;
    placeholder.width = slot.width;
    placeholder.height = slot.height;
    var ctx = placeholder.__plutoNativeGetContext
      ? placeholder.__plutoNativeGetContext("2d")
      : null;
    if (ctx) {
      var temp = G.document.createElement("canvas");
      temp.width = slot.width;
      temp.height = slot.height;
      var tempCtx = temp.getContext("2d");
      tempCtx.putImageData(new G.ImageData(
        new Uint8ClampedArray(pixels.data),
        slot.width, slot.height), 0, 0);
      ctx.drawImage(temp, 0, 0);
    }
    return undefined;
  }, 0);
  defGlobal("OffscreenCanvas", OffscreenCanvasCtor);

  // HTMLCanvasElement.transferControlToOffscreen +
  // drawImage(ImageBitmap/OffscreenCanvas/VideoFrame).
  var transferredCanvases = new WeakMap();
  var canvasesWithContext = new WeakSet();
  if (typeof G.HTMLCanvasElement === "function") {
    var canvasProto = G.HTMLCanvasElement.prototype;
    var previousGetContext = canvasProto.getContext;
    if (typeof previousGetContext === "function" &&
        !previousGetContext.__plutoFilePayment) {
      var wrappedCanvasGetContext = function (kind,
          attributes) {
        if (transferredCanvases.get(this)) {
          throw domError("InvalidStateError",
            "Failed to execute 'getContext' on " +
            "'HTMLCanvasElement': Cannot get context " +
            "from a canvas that has transferred its " +
            "control to offscreen.");
        }
        var result = previousGetContext.call(this, kind,
          attributes);
        if (result) canvasesWithContext.add(this);
        return result;
      };
      wrappedCanvasGetContext.__plutoFilePayment = true;
      defMethod(canvasProto, "getContext",
        wrappedCanvasGetContext, 1);
    }
    defMethod(canvasProto, "transferControlToOffscreen",
      function () {
        if (transferredCanvases.get(this)) {
          throw domError("InvalidStateError",
            "Failed to execute " +
            "'transferControlToOffscreen' on " +
            "'HTMLCanvasElement': Cannot transfer " +
            "control from a canvas that has already " +
            "transferred its control.");
        }
        if (canvasesWithContext.has(this)) {
          throw domError("InvalidStateError",
            "Failed to execute " +
            "'transferControlToOffscreen' on " +
            "'HTMLCanvasElement': Cannot transfer " +
            "control from a canvas that has a " +
            "rendering context.");
        }
        var offscreen = new OffscreenCanvasCtor(
          this.width, this.height);
        var slot = offscreenSlots.get(offscreen);
        slot.placeholder = this;
        var self = this;
        try {
          Object.defineProperty(this,
            "__plutoNativeGetContext", {
              value: function (kind) {
                return previousGetContext.call(self,
                  kind);
              },
              configurable: true
            });
        } catch (e) { /* locked */ }
        transferredCanvases.set(this, offscreen);
        return offscreen;
      }, 0);
  }
  if (typeof G.CanvasRenderingContext2D === "function") {
    var ctx2dProto = G.CanvasRenderingContext2D.prototype;
    var previousDrawImage = ctx2dProto.drawImage;
    if (typeof previousDrawImage === "function" &&
        !previousDrawImage.__plutoFilePayment) {
      var wrappedDrawImage = function () {
        var source = arguments[0];
        var pixels = null;
        try { pixels = pixelsFromSource(source); }
        catch (e) { pixels = null; }
        var isFamilySource = source &&
          (bitmapSlots.get(source) ||
           offscreenSlots.get(source) ||
           videoFrameSlots.get(source));
        if (!isFamilySource || !pixels) {
          return previousDrawImage.apply(this,
            arguments);
        }
        var temp = G.document.createElement("canvas");
        temp.width = pixels.width;
        temp.height = pixels.height;
        var tempCtx = temp.getContext("2d");
        tempCtx.putImageData(new G.ImageData(
          new Uint8ClampedArray(pixels.data),
          pixels.width, pixels.height), 0, 0);
        var args = Array.prototype.slice.call(
          arguments);
        args[0] = temp;
        return previousDrawImage.apply(this, args);
      };
      wrappedDrawImage.__plutoFilePayment = true;
      defMethod(ctx2dProto, "drawImage",
        wrappedDrawImage, 1);
    }
  }

  // ---------- VideoFrame / AudioData ----------
  var videoFrameSlots = new WeakMap();
  sharedSlots.videoFrameSlots = videoFrameSlots;
  var videoFrameSlot = slotGetter(videoFrameSlots,
    "VideoFrame");
  var VideoFrameProto = Object.create(Object.prototype);
  var VIDEO_FORMATS = ["I420", "I420A", "I422", "I444",
    "NV12", "RGBA", "RGBX", "BGRA", "BGRX"];
  function framePlaneSizes(format, width, height) {
    if (format === "RGBA" || format === "RGBX" ||
        format === "BGRA" || format === "BGRX") {
      return [width * height * 4];
    }
    if (format === "NV12") {
      return [width * height,
        Math.ceil(width / 2) * Math.ceil(height / 2) * 2];
    }
    if (format === "I420" || format === "I420A") {
      var chroma = Math.ceil(width / 2) *
        Math.ceil(height / 2);
      return format === "I420A"
        ? [width * height, chroma, chroma,
           width * height]
        : [width * height, chroma, chroma];
    }
    if (format === "I422") {
      var c422 = Math.ceil(width / 2) * height;
      return [width * height, c422, c422];
    }
    return [width * height, width * height,
      width * height];
  }
  function frameRgba(frame) {
    var width = frame.codedWidth;
    var height = frame.codedHeight;
    var out = new Uint8ClampedArray(width * height * 4);
    if (frame.format === "RGBA" ||
        frame.format === "RGBX") {
      out.set(frame.data.subarray(0, out.length));
      if (frame.format === "RGBX") {
        for (var i = 3; i < out.length; i += 4) {
          out[i] = 255;
        }
      }
      return out;
    }
    if (frame.format === "BGRA" ||
        frame.format === "BGRX") {
      for (var j = 0; j < width * height; j++) {
        out[j * 4] = frame.data[j * 4 + 2];
        out[j * 4 + 1] = frame.data[j * 4 + 1];
        out[j * 4 + 2] = frame.data[j * 4];
        out[j * 4 + 3] = frame.format === "BGRX"
          ? 255 : frame.data[j * 4 + 3];
      }
      return out;
    }
    // Planar YUV -> RGB, BT.709 limited range (R19
    // depth; was luma-grayscale in R16). Chroma
    // sample positions follow the format's
    // subsampling; I420A alpha rides plane 4.
    var sizes = framePlaneSizes(frame.format, width,
      height);
    var cw = Math.ceil(width / 2);
    for (var y = 0; y < height; y++) {
      for (var x = 0; x < width; x++) {
        var di = (y * width + x) * 4;
        var luma = frame.data[y * width + x];
        var u, v;
        if (frame.format === "NV12") {
          var uvAt = sizes[0] +
            Math.floor(y / 2) * cw * 2 +
            Math.floor(x / 2) * 2;
          u = frame.data[uvAt];
          v = frame.data[uvAt + 1];
        } else if (frame.format === "I444") {
          u = frame.data[sizes[0] + y * width + x];
          v = frame.data[sizes[0] + sizes[1] +
            y * width + x];
        } else if (frame.format === "I422") {
          var cAt = Math.floor(x / 2) + y * cw;
          u = frame.data[sizes[0] + cAt];
          v = frame.data[sizes[0] + sizes[1] + cAt];
        } else {
          var cAt2 = Math.floor(x / 2) +
            Math.floor(y / 2) * cw;
          u = frame.data[sizes[0] + cAt2];
          v = frame.data[sizes[0] + sizes[1] + cAt2];
        }
        var yy = 1.164 * (luma - 16);
        out[di] = yy + 1.793 * (v - 128);
        out[di + 1] = yy - 0.213 * (u - 128) -
          0.533 * (v - 128);
        out[di + 2] = yy + 2.115 * (u - 128);
        out[di + 3] = frame.format === "I420A"
          ? frame.data[sizes[0] + sizes[1] +
              sizes[2] + y * width + x]
          : 255;
      }
    }
    return out;
  }
  var VideoFrameCtor = function (source, init) {
    requireNew(this, VideoFrameCtor, "VideoFrame");
    var options = init && typeof init === "object"
      ? init : {};
    var slot = {
      format: null, codedWidth: 0, codedHeight: 0,
      displayWidth: 0, displayHeight: 0,
      timestamp: options.timestamp !== undefined
        ? Math.trunc(Number(options.timestamp)) : 0,
      duration: options.duration !== undefined
        ? Math.trunc(Number(options.duration)) : null,
      rotation: options.rotation || 0,
      flip: !!options.flip,
      colorSpace: options.colorSpace || {
        primaries: null, transfer: null,
        matrix: null, fullRange: null
      },
      data: null, closed: false
    };
    var bytes = bytesOf(source);
    if (bytes) {
      if (options.format === undefined ||
          options.codedWidth === undefined ||
          options.codedHeight === undefined) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': format, codedWidth and " +
          "codedHeight are required with buffer " +
          "sources.");
      }
      slot.format = domString(options.format);
      if (VIDEO_FORMATS.indexOf(slot.format) < 0) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': The provided value '" +
          slot.format + "' is not a valid enum " +
          "value of type VideoPixelFormat.");
      }
      slot.codedWidth = Math.trunc(
        Number(options.codedWidth));
      slot.codedHeight = Math.trunc(
        Number(options.codedHeight));
      if (!(slot.codedWidth > 0) ||
          !(slot.codedHeight > 0)) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': codedWidth and " +
          "codedHeight must be greater than 0.");
      }
      var needed = framePlaneSizes(slot.format,
        slot.codedWidth, slot.codedHeight)
        .reduce(function (a, b) { return a + b; },
          0);
      if (bytes.length < needed) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': data is too small for " +
          "the format and coded size.");
      }
      slot.data = new Uint8Array(bytes);
    } else {
      var pixels = null;
      try { pixels = pixelsFromSource(source); }
      catch (e) { pixels = null; }
      if (!pixels) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': parameter 1 is not a " +
          "supported image source or BufferSource.");
      }
      slot.format = options.format !== undefined
        ? domString(options.format) : "RGBA";
      if (VIDEO_FORMATS.indexOf(slot.format) < 0) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': The provided value '" +
          slot.format + "' is not a valid enum " +
          "value of type VideoPixelFormat.");
      }
      slot.codedWidth = pixels.width;
      slot.codedHeight = pixels.height;
      if (slot.format === "BGRA" ||
          slot.format === "BGRX") {
        var swapped = new Uint8Array(pixels.data.length);
        for (var i = 0; i < pixels.width *
             pixels.height; i++) {
          swapped[i * 4] = pixels.data[i * 4 + 2];
          swapped[i * 4 + 1] = pixels.data[i * 4 + 1];
          swapped[i * 4 + 2] = pixels.data[i * 4];
          swapped[i * 4 + 3] = pixels.data[i * 4 + 3];
        }
        slot.data = swapped;
      } else if (slot.format === "RGBA" ||
                 slot.format === "RGBX") {
        slot.data = new Uint8Array(pixels.data);
      } else {
        var sizes = framePlaneSizes(slot.format,
          slot.codedWidth, slot.codedHeight);
        var total = sizes.reduce(function (a, b) {
          return a + b;
        }, 0);
        slot.data = new Uint8Array(total);
        for (var j = 0; j < slot.codedWidth *
             slot.codedHeight; j++) {
          slot.data[j] = pixels.data[j * 4];
        }
        for (var k = slot.codedWidth * slot.codedHeight;
             k < total; k++) {
          slot.data[k] = 128;
        }
      }
    }
    if (options.visibleRect &&
        typeof options.visibleRect === "object") {
      slot.visibleRect = {
        x: Math.trunc(Number(options.visibleRect.x)
          || 0),
        y: Math.trunc(Number(options.visibleRect.y)
          || 0),
        width: Math.trunc(Number(
          options.visibleRect.width)),
        height: Math.trunc(Number(
          options.visibleRect.height)) };
      if (!(slot.visibleRect.width > 0) ||
          !(slot.visibleRect.height > 0) ||
          slot.visibleRect.x < 0 ||
          slot.visibleRect.y < 0 ||
          slot.visibleRect.x +
            slot.visibleRect.width >
            slot.codedWidth ||
          slot.visibleRect.y +
            slot.visibleRect.height >
            slot.codedHeight) {
        throw new TypeError("Failed to construct " +
          "'VideoFrame': visibleRect is outside " +
          "the coded size.");
      }
    }
    slot.displayWidth = options.displayWidth !==
        undefined
      ? Math.trunc(Number(options.displayWidth))
      : slot.codedWidth;
    slot.displayHeight = options.displayHeight !==
        undefined
      ? Math.trunc(Number(options.displayHeight))
      : slot.codedHeight;
    videoFrameSlots.set(this, slot);
    return this;
  };
  finishCtor(VideoFrameCtor, "VideoFrame", 1,
    VideoFrameProto);
  fixHasInstance(VideoFrameCtor);
  ["format", "codedWidth", "codedHeight",
   "displayWidth", "displayHeight", "timestamp",
   "duration", "rotation", "flip", "colorSpace"
  ].forEach(function (field) {
    defGetter(VideoFrameProto, field, function () {
      var slot = videoFrameSlot(this, field);
      if (slot.closed &&
          (field === "format" ||
           field === "codedWidth" ||
           field === "codedHeight")) {
        return field === "format" ? null : 0;
      }
      return slot[field];
    });
  });
  defGetter(VideoFrameProto, "visibleRect", function () {
    var slot = videoFrameSlot(this, "visibleRect");
    if (slot.closed) return null;
    return { x: 0, y: 0, width: slot.codedWidth,
      height: slot.codedHeight };
  });
  defMethod(VideoFrameProto, "allocationSize",
    function (options) {
      var slot = videoFrameSlot(this, "allocationSize");
      if (slot.closed) {
        throw domError("InvalidStateError",
          "VideoFrame.allocationSize: the frame " +
          "is closed");
      }
      var format = options && options.format !==
          undefined ? domString(options.format)
        : slot.format;
      return framePlaneSizes(format, slot.codedWidth,
        slot.codedHeight).reduce(function (a, b) {
          return a + b;
        }, 0);
    }, 0);
  defMethod(VideoFrameProto, "copyTo",
    function (destination, options) {
      var slot = videoFrameSlot(this, "copyTo");
      if (slot.closed) {
        return Promise.reject(domError(
          "InvalidStateError",
          "VideoFrame.copyTo: the frame is closed"));
      }
      var dest = bytesOf(destination);
      if (!dest) {
        return Promise.reject(new TypeError(
          "VideoFrame.copyTo: parameter 1 is not " +
          "a BufferSource"));
      }
      var format = options && options.format !==
          undefined ? domString(options.format)
        : slot.format;
      var source = slot.data;
      if (format !== slot.format) {
        if (format === "RGBA") {
          source = new Uint8Array(frameRgba(slot));
        } else {
          return Promise.reject(domError(
            "NotSupportedError",
            "VideoFrame.copyTo: format conversion " +
            "to " + format + " is not supported"));
        }
      }
      if (dest.length < source.length) {
        return Promise.reject(new TypeError(
          "VideoFrame.copyTo: destination is too " +
          "small"));
      }
      dest.set(source);
      var sizes = framePlaneSizes(format,
        slot.codedWidth, slot.codedHeight);
      var layout = [];
      var offset = 0;
      sizes.forEach(function (size, index) {
        var stride = index === 0
          ? (format === "RGBA" || format === "BGRA" ||
             format === "RGBX" || format === "BGRX"
            ? slot.codedWidth * 4 : slot.codedWidth)
          : Math.ceil(slot.codedWidth / 2);
        layout.push({ offset: offset, stride: stride });
        offset += size;
      });
      return Promise.resolve(layout);
    }, 1);
  function cloneClose(proto, slots, slotFn, name) {
    defMethod(proto, "clone", function () {
      var slot = slotFn(this, "clone");
      if (slot.closed) {
        throw domError("InvalidStateError",
          name + ".clone: the object is closed");
      }
      var copy = Object.create(proto);
      var cloned = {};
      Object.keys(slot).forEach(function (key) {
        cloned[key] = slot[key];
      });
      cloned.data = new Uint8Array(slot.data);
      slots.set(copy, cloned);
      return copy;
    }, 0);
    defMethod(proto, "close", function () {
      var slot = slotFn(this, "close");
      slot.closed = true;
      slot.data = new Uint8Array(0);
      return undefined;
    }, 0);
  }
  cloneClose(VideoFrameProto, videoFrameSlots,
    videoFrameSlot, "VideoFrame");
  defGlobal("VideoFrame", VideoFrameCtor);

  var audioDataSlots = new WeakMap();
  var audioDataSlot = slotGetter(audioDataSlots,
    "AudioData");
  var AudioDataProto = Object.create(Object.prototype);
  var AUDIO_FORMATS = ["u8", "s16", "s32", "f32",
    "u8-planar", "s16-planar", "s32-planar",
    "f32-planar"];
  var AUDIO_FORMAT_BYTES = { u8: 1, s16: 2, s32: 4,
    f32: 4, "u8-planar": 1, "s16-planar": 2,
    "s32-planar": 4, "f32-planar": 4 };
  var AudioDataCtor = function (init) {
    requireNew(this, AudioDataCtor, "AudioData");
    if (!init || typeof init !== "object") {
      throw new TypeError("Failed to construct " +
        "'AudioData': parameter 1 is not of type " +
        "'object'.");
    }
    ["format", "sampleRate", "numberOfFrames",
     "numberOfChannels", "timestamp", "data"].forEach(
      function (field) {
        if (init[field] === undefined) {
          throw new TypeError("Failed to construct " +
            "'AudioData': member " + field + " is " +
            "required.");
        }
      });
    var format = domString(init.format);
    if (AUDIO_FORMATS.indexOf(format) < 0) {
      throw new TypeError("Failed to construct " +
        "'AudioData': The provided value '" + format +
        "' is not a valid enum value of type " +
        "AudioSampleFormat.");
    }
    var bytes = bytesOf(init.data);
    if (!bytes) {
      throw new TypeError("Failed to construct " +
        "'AudioData': data is not a BufferSource.");
    }
    var sampleRate = Number(init.sampleRate);
    var numberOfFrames = Math.trunc(
      Number(init.numberOfFrames));
    var numberOfChannels = Math.trunc(
      Number(init.numberOfChannels));
    if (!(sampleRate > 0) || !(numberOfFrames > 0) ||
        !(numberOfChannels > 0)) {
      throw new TypeError("Failed to construct " +
        "'AudioData': sampleRate, numberOfFrames " +
        "and numberOfChannels must be greater " +
        "than 0.");
    }
    if (bytes.length < numberOfFrames *
        numberOfChannels *
        AUDIO_FORMAT_BYTES[format]) {
      throw new TypeError("Failed to construct " +
        "'AudioData': data is too small for the " +
        "format, frames and channels.");
    }
    audioDataSlots.set(this, {
      format: format,
      sampleRate: sampleRate,
      numberOfFrames: numberOfFrames,
      numberOfChannels: numberOfChannels,
      timestamp: Math.trunc(Number(init.timestamp)),
      data: new Uint8Array(bytes), closed: false
    });
    return this;
  };
  finishCtor(AudioDataCtor, "AudioData", 1,
    AudioDataProto);
  fixHasInstance(AudioDataCtor);
  ["format", "sampleRate", "numberOfFrames",
   "numberOfChannels", "timestamp", "duration"
  ].forEach(function (field) {
    defGetter(AudioDataProto, field, function () {
      var slot = audioDataSlot(this, field);
      if (field === "duration") {
        return slot.sampleRate
          ? Math.round(slot.numberOfFrames * 1000000 /
              slot.sampleRate) : 0;
      }
      if (slot.closed && field === "format") {
        return null;
      }
      return slot[field];
    });
  });
  function audioPlaneBytes(slot) {
    return slot.numberOfFrames *
      AUDIO_FORMAT_BYTES[slot.format];
  }
  defMethod(AudioDataProto, "allocationSize",
    function (options) {
      var slot = audioDataSlot(this, "allocationSize");
      if (slot.closed) {
        throw domError("InvalidStateError",
          "AudioData.allocationSize: the data is " +
          "closed");
      }
      var planeIndex = options &&
        options.planeIndex !== undefined
        ? Math.trunc(Number(options.planeIndex)) : 0;
      if (planeIndex < 0 ||
          planeIndex >= slot.numberOfChannels) {
        throw new RangeError(
          "AudioData.allocationSize: planeIndex " +
          "out of range");
      }
      return audioPlaneBytes(slot);
    }, 1);
  defMethod(AudioDataProto, "copyTo",
    function (destination, options) {
      var slot = audioDataSlot(this, "copyTo");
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
      var planeIndex = opts.planeIndex !== undefined
        ? Math.trunc(Number(opts.planeIndex)) : 0;
      var frameOffset = opts.frameOffset !== undefined
        ? Math.trunc(Number(opts.frameOffset)) : 0;
      var frameCount = opts.frameCount !== undefined
        ? Math.trunc(Number(opts.frameCount))
        : slot.numberOfFrames - frameOffset;
      var bytesPerSample = AUDIO_FORMAT_BYTES[slot.format];
      var planar = slot.format.indexOf("-planar") > 0;
      var wanted = frameCount * bytesPerSample;
      if (dest.length < wanted) {
        throw new TypeError("AudioData.copyTo: " +
          "destination is too small");
      }
      if (planar) {
        var start = planeIndex * audioPlaneBytes(slot) +
          frameOffset * bytesPerSample;
        dest.set(slot.data.subarray(start,
          start + wanted));
      } else {
        for (var frame = 0; frame < frameCount;
             frame++) {
          var srcAt = ((frameOffset + frame) *
            slot.numberOfChannels + planeIndex) *
            bytesPerSample;
          dest.set(slot.data.subarray(srcAt,
            srcAt + bytesPerSample),
            frame * bytesPerSample);
        }
      }
      return undefined;
    }, 2);
  cloneClose(AudioDataProto, audioDataSlots,
    audioDataSlot, "AudioData");
  defGlobal("AudioData", AudioDataCtor);

  // ---------- worker / SW shaping + reset ----------
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    // Sync access handles are worker-only.
    defGlobal("FileSystemSyncAccessHandle",
      FileSystemSyncAccessHandleCtor);
    defMethod(FileSystemFileHandleProto,
      "createSyncAccessHandle",
      createSyncAccessHandleFn, 0);
    void mode;
  }
  Object.defineProperty(G,
    "__plutoFilePaymentApplyWorker", {
      value: applyWorkerShape, writable: true,
      configurable: true
    });
  if (!isPage) applyWorkerShape(realmKind);

  Object.defineProperty(G,
    "__plutoResetFilePayment", {
      value: function () {
        Object.keys(opfsLocks).forEach(function (key) {
          delete opfsLocks[key];
        });
        var synth = synthSlots.get(
          speechSynthesisInstance);
        if (synth) {
          synth.queue = [];
          synth.pending = false;
          synth.speaking = false;
          synth.paused = false;
        }
        // Clear the OPFS tree (differential harness
        // isolation; synchronous host commit).
        if (opfsHost && opfsOrigin()) {
          try {
            var begun = opfsHost.begin();
            if (begun) {
              opfsHost.commit(begun.token,
                JSON.stringify(emptyOpfsState()));
            }
          } catch (e) { /* busy: leave state */ }
        }
      },
      writable: true, configurable: true
    });
  // Shared with R17 tail_family.js (bytecode budget:
  // do not duplicate these in later families). R19
  // webcodecs_family.js also imports the byte/image/
  // frame internals below instead of duplicating the
  // PNG/BMP decoder or the VideoFrame/AudioData slots.
  Object.defineProperty(G, "__plutoTailHelpers", {
    value: { fieldInterface: fieldInterface,
      eventCtor: eventCtor, bytesOf: bytesOf,
      isBlob: isBlob, b64EncodeBytes: b64EncodeBytes,
      b64DecodeBytes: b64DecodeBytes,
      blobBytes: blobBytes,
      decodeImageBytes: decodeImageBytes,
      sharedSlots: sharedSlots,
      audioDataSlots: audioDataSlots,
      framePlaneSizes: framePlaneSizes,
      frameRgba: frameRgba },
    writable: true, configurable: true
  });
})();

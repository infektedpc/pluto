// Crypto / SubtleCrypto family (round R14, Erin
// 2026-12-18 "continue to do rounds and rounds of js
// api's"; ranking + audit in tok-js/docs/WEB-API-NEXT.md
// — Crypto/SubtleCrypto depth 65).
//
// ONE implementation, run verbatim in both engines (the
// family precedent): QuickJS installs it after
// webrtc_family.js (bindings/api178.rs); tok-js evals it
// as prelude part 26 (build.rs). Crypto is available in
// page, dedicated-worker and service-worker realms alike,
// so there is no worker-overlay step. The cryptography
// itself is Rust host code shared by both engines
// (bindings/subtle.rs dispatch: QuickJS registry
// subtleCall, tok-js host op 1085); this file owns the
// WebIDL shape — Crypto / SubtleCrypto / CryptoKey
// prototypes, brand checks, algorithm normalisation,
// usage validation — and the CryptoKey objects, which map
// through a WeakMap to Rust-side key ids. Key material
// never enters JS except through exportKey/wrapKey on an
// extractable key.
//
// Probe first (2026-12-18, both engines identical):
// digest/HMAC/AES-GCM/AES-CBC/HKDF/PBKDF2 worked over the
// RustCrypto symmetric core; wrapKey/unwrapKey rejected
// NotSupportedError, AES-CTR/AES-KW and every asymmetric
// algorithm (ECDSA/ECDH/RSA/Ed25519/X25519) were
// unbuilt, CryptoKey carried own-property fields instead
// of prototype getters, and there was no CryptoKeyPair
// shape. R14 builds all of it in the Rust core (p256/
// p384/p521, rsa, ed25519-dalek, x25519-dalek, aes-kw,
// ghash for non-96-bit GCM IVs) and reshapes the JS
// surface here. CryptoKeyPair is a plain dictionary
// {publicKey, privateKey} per spec — there is no global
// CryptoKeyPair constructor in browsers either.
//
// Honesty: unsupported algorithms reject
// NotSupportedError (SHA-3, ML-KEM/ML-DSA, the
// encapsulate/decapsulate/getPublicKey additions are
// absent, not faked); crypto.timingSafeEqual is a
// nonstandard Node API and stays absent. Secure-context
// gating is still not enforced anywhere in Pluto, so
// subtle stays present wherever crypto is (record 164
// posture, unchanged).
(function () {
  "use strict";
  var G = globalThis;

  // ---------- host bridge ----------
  // tok-js: the prelude seeds __plutoCryptoHost over host
  // op 1085 (subtle) + the random op, then this family
  // captures and deletes it. QuickJS: the registry
  // subtleCall/randomBytes factories from dom.rs/subtle.rs.
  var host = null;
  if (G.__plutoCryptoHost) {
    host = G.__plutoCryptoHost;
    try { delete G.__plutoCryptoHost; } catch (e) { /* locked */ }
  } else if (G[Symbol.for("pluto.registry")] &&
      typeof G[Symbol.for("pluto.registry")].subtleCall === "function") {
    var reg = G[Symbol.for("pluto.registry")];
    host = {
      call: function (req, data, data2) {
        var out = reg.subtleCall(JSON.stringify(req),
          new Uint8Array(data || []), new Uint8Array(data2 || []));
        var bytes = null;
        if (out.bytes) {
          bytes = [];
          for (var i = 0; i < out.bytes.length; i++) {
            bytes.push(out.bytes[i]);
          }
        }
        return { ok: out.ok, bytes: bytes, json: out.json,
          bool: out.bool, name: out.name, message: out.message };
      },
      random: function (n) {
        var raw = reg.randomBytes(n);
        var out = [];
        for (var i = 0; i < raw.length; i++) out.push(raw[i]);
        return out;
      }
    };
  }
  if (!host) return; // no crypto host in this realm
  if (G.__plutoCryptoFamilyInstalled) return;
  Object.defineProperty(G, "__plutoCryptoFamilyInstalled", {
    value: true, writable: true, configurable: true
  });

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
  function finishCtor(ctor, name, proto) {
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: 0 });
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: false, enumerable: false,
        configurable: false
      });
    } catch (e) {
      try { ctor.prototype = proto; } catch (e2) { /* ignore */ }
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
    return finishCtor(ctor, name, proto);
  }
  function defGetter(proto, prop, get) {
    try {
      Object.defineProperty(get, "name", { value: "get " + prop });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, prop, {
      get: get, enumerable: true, configurable: true
    });
  }
  function defMethod(proto, prop, fn, length) {
    try {
      Object.defineProperty(fn, "name", { value: prop });
      Object.defineProperty(fn, "length", { value: length });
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
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
  }

  // ---------- byte conversion ----------
  function toBytes(value, what) {
    var view = null;
    if (value instanceof ArrayBuffer) {
      view = new Uint8Array(value);
    } else if (ArrayBuffer.isView(value)) {
      view = new Uint8Array(value.buffer, value.byteOffset,
        value.byteLength);
    } else {
      throw new TypeError(what + " must be a BufferSource");
    }
    var out = [];
    for (var i = 0; i < view.length; i++) out.push(view[i]);
    return out;
  }
  function bytesToBuffer(bytes) {
    var view = new Uint8Array(bytes.length);
    for (var i = 0; i < bytes.length; i++) view[i] = bytes[i];
    return view.buffer;
  }

  // ---------- CryptoKey ----------
  var keyMeta = new WeakMap();
  var CryptoKeyProto = {};
  function metaOf(self, member) {
    var meta = (self && typeof self === "object")
      ? keyMeta.get(self) : undefined;
    if (!meta) throw brandError("CryptoKey", member);
    return meta;
  }
  defGetter(CryptoKeyProto, "type", function () {
    return metaOf(this, "type").type;
  });
  defGetter(CryptoKeyProto, "extractable", function () {
    return metaOf(this, "extractable").extractable;
  });
  defGetter(CryptoKeyProto, "algorithm", function () {
    return metaOf(this, "algorithm").algorithm;
  });
  defGetter(CryptoKeyProto, "usages", function () {
    return metaOf(this, "usages").usages;
  });
  defGlobal("CryptoKey", illegalCtor("CryptoKey", CryptoKeyProto));
  // CryptoKeyPair is a dictionary, not an interface.
  try { delete G.CryptoKeyPair; } catch (e) { /* absent */ }

  function makeCryptoKey(meta) {
    var algorithm = meta.algorithm || {};
    if (Array.isArray(algorithm.publicExponent)) {
      var exponent = new Uint8Array(algorithm.publicExponent.length);
      for (var i = 0; i < algorithm.publicExponent.length; i++) {
        exponent[i] = algorithm.publicExponent[i];
      }
      algorithm.publicExponent = exponent;
    }
    var key = Object.create(CryptoKeyProto);
    keyMeta.set(key, {
      id: meta.id,
      type: meta.type,
      extractable: meta.extractable,
      algorithm: Object.freeze(algorithm),
      usages: Object.freeze((meta.usages || []).slice())
    });
    return key;
  }
  function keyIdOf(key) {
    var meta = (key && typeof key === "object")
      ? keyMeta.get(key) : undefined;
    if (!meta) throw new TypeError("argument is not a CryptoKey");
    return meta.id;
  }
  // R21 structuredClone depth: CryptoKey is
  // cloneable; mint a fresh key object over the
  // same host key id (algorithm/usages copied).
  Object.defineProperty(G, "__plutoCryptoKeyClone", {
    value: function (value) {
      var meta = (value && typeof value === "object")
        ? keyMeta.get(value) : undefined;
      if (!meta) return null;
      var algorithm = {};
      Object.keys(meta.algorithm || {}).forEach(
        function (k) {
          algorithm[k] = meta.algorithm[k];
        });
      return makeCryptoKey({
        id: meta.id, type: meta.type,
        extractable: meta.extractable,
        algorithm: algorithm,
        usages: (meta.usages || []).slice()
      });
    },
    writable: true, configurable: true
  });
  function keyFromMeta(meta) {
    if (meta && meta.pair) {
      // CryptoKeyPair dictionary: own enumerable
      // publicKey/privateKey, in that order.
      return {
        publicKey: makeCryptoKey(meta.publicKey),
        privateKey: makeCryptoKey(meta.privateKey)
      };
    }
    return makeCryptoKey(meta);
  }

  // ---------- algorithm normalisation ----------
  var KNOWN = ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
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
    if (KNOWN.indexOf(upper) < 0) {
      throw domError("NotSupportedError",
        "Unrecognized algorithm name: " + raw);
    }
    if (upper === "ED25519") return "Ed25519";
    if (upper === "X25519") return "X25519";
    if (upper === "RSASSA-PKCS1-V1_5") {
      return "RSASSA-PKCS1-v1_5";
    }
    return upper;
  }
  // The operation registry: a known algorithm that is not
  // registered for this operation is NotSupportedError.
  var REGISTRY = {
    digest: ["SHA-1", "SHA-256", "SHA-384", "SHA-512"],
    generateKey: ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
      "HMAC", "ECDSA", "ECDH", "RSA-OAEP", "RSA-PSS",
      "RSASSA-PKCS1-v1_5", "Ed25519", "X25519"],
    importKey: ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
      "HMAC", "HKDF", "PBKDF2", "ECDSA", "ECDH", "RSA-OAEP",
      "RSA-PSS", "RSASSA-PKCS1-v1_5", "Ed25519", "X25519"],
    encrypt: ["AES-GCM", "AES-CBC", "AES-CTR", "RSA-OAEP"],
    decrypt: ["AES-GCM", "AES-CBC", "AES-CTR", "RSA-OAEP"],
    sign: ["HMAC", "ECDSA", "RSA-PSS", "RSASSA-PKCS1-v1_5",
      "Ed25519"],
    verify: ["HMAC", "ECDSA", "RSA-PSS", "RSASSA-PKCS1-v1_5",
      "Ed25519"],
    deriveBits: ["HKDF", "PBKDF2", "ECDH", "X25519"],
    deriveKey: ["HKDF", "PBKDF2", "ECDH", "X25519"],
    wrapKey: ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
      "RSA-OAEP"],
    unwrapKey: ["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW",
      "RSA-OAEP"]
  };
  function opAlgName(op, alg) {
    var name = algName(alg);
    if (REGISTRY[op].indexOf(name) < 0) {
      throw domError("NotSupportedError",
        "Unrecognized algorithm name: " + name);
    }
    return name;
  }
  function isObj(v) { return v !== null && typeof v === "object"; }
  function required(alg, field) {
    if (!isObj(alg) || alg[field] === undefined) {
      throw new TypeError("algorithm." + field + " is required");
    }
    return alg[field];
  }
  function toUint(value) {
    var n = Number(value);
    if (!isFinite(n)) return 0;
    n = Math.trunc(n) % 4294967296;
    return n < 0 ? n + 4294967296 : n;
  }
  function hashName(hash) {
    if (hash === undefined || hash === null) {
      throw new TypeError("algorithm.hash is required");
    }
    var name = algName(hash);
    if (name.indexOf("SHA-") !== 0) {
      throw domError("NotSupportedError",
        "Unrecognized algorithm name: " + name);
    }
    return name;
  }
  var KEY_USAGES = ["encrypt", "decrypt", "sign", "verify",
    "deriveKey", "deriveBits", "wrapKey", "unwrapKey"];
  function checkUsages(usages) {
    if (!Array.isArray(usages)) {
      throw new TypeError("usages must be an array");
    }
    var out = [];
    for (var i = 0; i < usages.length; i++) {
      var usage = String(usages[i]);
      if (KEY_USAGES.indexOf(usage) < 0) {
        throw new TypeError("'" + usage +
          "' is not a valid KeyUsage");
      }
      if (out.indexOf(usage) < 0) out.push(usage);
    }
    return out;
  }
  function checkFormat(format) {
    var value = String(format);
    if (["raw", "spki", "pkcs8", "jwk"].indexOf(value) < 0) {
      throw new TypeError("'" + value +
        "' is not a valid KeyFormat");
    }
    return value;
  }

  // Extract the per-algorithm parameters for generateKey /
  // importKey (and the derived/unwrapped target algorithm)
  // into the Rust request shape.
  function keyAlgParams(req, prefix, name, alg) {
    if (name.indexOf("AES-") === 0) {
      if (prefix === "" && req.op === "generateKey") {
        req.length = toUint(required(alg, "length"));
      } else if (prefix !== "" && req.op === "deriveKey") {
        req[prefix + "Length"] = toUint(required(alg, "length"));
      } else if (prefix !== "" && isObj(alg) &&
                 alg.length !== undefined) {
        // unwrapKey target: length optional (inferred from
        // the unwrapped bytes when absent).
        req[prefix + "Length"] = toUint(alg.length);
      }
    } else if (name === "HMAC") {
      req[prefix + (prefix ? "Hash" : "hash")] =
        hashName(isObj(alg) ? alg.hash : undefined);
      if (isObj(alg) && alg.length !== undefined) {
        req[prefix + (prefix ? "Length" : "length")] =
          toUint(alg.length);
      }
    } else if (name === "ECDSA" || name === "ECDH") {
      req[prefix + (prefix ? "Curve" : "curve")] =
        String(required(alg, "namedCurve"));
    } else if (name.indexOf("RSA") === 0) {
      req[prefix + (prefix ? "Hash" : "hash")] =
        hashName(isObj(alg) ? alg.hash : undefined);
      if (prefix === "" && req.op === "generateKey") {
        req.modulusLength = toUint(required(alg, "modulusLength"));
        req.publicExponent = toBytes(
          required(alg, "publicExponent"), "publicExponent");
      }
    }
  }

  // Encrypt/decrypt/wrap/unwrap parameters; returns the
  // iv/counter bytes for the host call's second slot.
  function cryptParams(req, name, alg) {
    if (name === "AES-GCM") {
      var iv = toBytes(required(alg, "iv"), "iv");
      if (isObj(alg) && alg.additionalData !== undefined) {
        req.aad = toBytes(alg.additionalData, "additionalData");
      }
      if (isObj(alg) && alg.tagLength !== undefined) {
        req.tagLength = toUint(alg.tagLength);
      }
      return iv;
    }
    if (name === "AES-CBC") {
      return toBytes(required(alg, "iv"), "iv");
    }
    if (name === "AES-CTR") {
      var counter = toBytes(required(alg, "counter"), "counter");
      req.counterLength = toUint(required(alg, "length"));
      return counter;
    }
    if (name === "RSA-OAEP") {
      if (isObj(alg) && alg.label !== undefined) {
        req.label = toBytes(alg.label, "label");
      }
      return [];
    }
    return []; // AES-KW: no parameters
  }

  function deriveParams(req, name, alg, baseKey, usage) {
    req.alg = name;
    req.keyId = keyIdOf(baseKey);
    req.requiredUsage = usage;
    if (name === "HKDF" || name === "PBKDF2") {
      req.hash = hashName(isObj(alg) ? alg.hash : undefined);
      req.salt = toBytes(required(alg, "salt"), "salt");
      if (name === "HKDF") {
        req.info = toBytes(required(alg, "info"), "info");
      } else {
        req.iterations = toUint(required(alg, "iterations"));
      }
    } else {
      req.publicKeyId = keyIdOf(required(alg, "public"));
    }
    return req;
  }

  // ---------- host call ----------
  function call(req, data, data2) {
    var out = host.call(req, data || [], data2 || []);
    if (!out || !out.ok) {
      throw domError((out && out.name) || "OperationError",
        (out && out.message) || "subtle host unavailable");
    }
    return out;
  }

  // ---------- SubtleCrypto ----------
  var subtle = {};
  var subtleBrand = new WeakSet();
  subtleBrand.add(subtle);
  function subtleSelf(self, member) {
    if (!self || typeof self !== "object" ||
        !subtleBrand.has(self)) {
      throw brandError("SubtleCrypto", member);
    }
  }
  function requireArgs(member, args, count) {
    if (args.length < count) {
      throw new TypeError("Failed to execute '" + member +
        "' on 'SubtleCrypto': " + count +
        " arguments required, but only " + args.length +
        " present.");
    }
  }
  // Promise-returning methods: validation throws reject,
  // never throw synchronously.
  function asyncMethod(member, count, fn) {
    return function () {
      var args = arguments;
      var self = this;
      return Promise.resolve().then(function () {
        subtleSelf(self, member);
        requireArgs(member, args, count);
        return fn.apply(null, args);
      });
    };
  }

  var SubtleProto = {};
  // Spec IDL order: encrypt, decrypt, sign, verify, digest,
  // generateKey, deriveKey, deriveBits, importKey,
  // exportKey, wrapKey, unwrapKey.
  defMethod(SubtleProto, "encrypt",
    asyncMethod("encrypt", 3, function (algorithm, key, data) {
      var name = opAlgName("encrypt", algorithm);
      var req = { op: "encrypt", alg: name, keyId: keyIdOf(key) };
      var iv = cryptParams(req, name, algorithm);
      return bytesToBuffer(call(req, toBytes(data, "data"), iv).bytes);
    }), 3);
  defMethod(SubtleProto, "decrypt",
    asyncMethod("decrypt", 3, function (algorithm, key, data) {
      var name = opAlgName("decrypt", algorithm);
      var req = { op: "decrypt", alg: name, keyId: keyIdOf(key) };
      var iv = cryptParams(req, name, algorithm);
      return bytesToBuffer(call(req, toBytes(data, "data"), iv).bytes);
    }), 3);
  defMethod(SubtleProto, "sign",
    asyncMethod("sign", 3, function (algorithm, key, data) {
      var name = opAlgName("sign", algorithm);
      var req = { op: "sign", alg: name, keyId: keyIdOf(key) };
      if (name === "ECDSA") {
        req.hash = hashName(isObj(algorithm) ? algorithm.hash : undefined);
      }
      if (name === "RSA-PSS") {
        req.saltLength = toUint(required(algorithm, "saltLength"));
      }
      return bytesToBuffer(call(req, toBytes(data, "data")).bytes);
    }), 3);
  defMethod(SubtleProto, "verify",
    asyncMethod("verify", 4, function (algorithm, key, signature, data) {
      var name = opAlgName("verify", algorithm);
      var req = { op: "verify", alg: name, keyId: keyIdOf(key) };
      if (name === "ECDSA") {
        req.hash = hashName(isObj(algorithm) ? algorithm.hash : undefined);
      }
      if (name === "RSA-PSS") {
        req.saltLength = toUint(required(algorithm, "saltLength"));
      }
      return call(req, toBytes(data, "data"),
        toBytes(signature, "signature")).bool;
    }), 4);
  defMethod(SubtleProto, "digest",
    asyncMethod("digest", 2, function (algorithm, data) {
      var name = opAlgName("digest", algorithm);
      return bytesToBuffer(call(
        { op: "digest", hash: name }, toBytes(data, "data")).bytes);
    }), 2);
  defMethod(SubtleProto, "generateKey",
    asyncMethod("generateKey", 3, function (algorithm, extractable, usages) {
      var name = opAlgName("generateKey", algorithm);
      var req = { op: "generateKey", alg: name,
        extractable: !!extractable, usages: checkUsages(usages) };
      keyAlgParams(req, "", name, algorithm);
      return keyFromMeta(JSON.parse(call(req).json));
    }), 3);
  defMethod(SubtleProto, "deriveKey",
    asyncMethod("deriveKey", 5, function (algorithm, baseKey,
        derivedKeyAlgorithm, extractable, usages) {
      var name = opAlgName("deriveKey", algorithm);
      var target = opAlgName("importKey", derivedKeyAlgorithm);
      if (["AES-GCM", "AES-CBC", "AES-CTR", "AES-KW", "HMAC"]
          .indexOf(target) < 0) {
        throw domError("NotSupportedError",
          "Unrecognized algorithm name: " + target);
      }
      var req = deriveParams({ op: "deriveKey" }, name,
        algorithm, baseKey, "deriveKey");
      req.targetAlg = target;
      req.extractable = !!extractable;
      req.usages = checkUsages(usages);
      keyAlgParams(req, "target", target, derivedKeyAlgorithm);
      return keyFromMeta(JSON.parse(call(req).json));
    }), 5);
  defMethod(SubtleProto, "deriveBits",
    asyncMethod("deriveBits", 2, function (algorithm, baseKey, length) {
      var name = opAlgName("deriveBits", algorithm);
      var req = deriveParams({ op: "deriveBits" }, name,
        algorithm, baseKey, "deriveBits");
      if (length !== null && length !== undefined) {
        req.length = toUint(length);
      }
      return bytesToBuffer(call(req).bytes);
    }), 2);
  defMethod(SubtleProto, "importKey",
    asyncMethod("importKey", 5, function (format, keyData,
        algorithm, extractable, usages) {
      var name = opAlgName("importKey", algorithm);
      var req = { op: "importKey", format: checkFormat(format),
        alg: name, extractable: !!extractable,
        usages: checkUsages(usages) };
      keyAlgParams(req, "", name, algorithm);
      var data = null;
      if (req.format === "jwk") {
        if (!isObj(keyData)) {
          throw new TypeError("jwk keyData must be an object");
        }
        req.jwk = keyData;
      } else {
        data = toBytes(keyData, "keyData");
      }
      return keyFromMeta(JSON.parse(call(req, data).json));
    }), 5);
  defMethod(SubtleProto, "exportKey",
    asyncMethod("exportKey", 2, function (format, key) {
      var checked = checkFormat(format);
      var out = call({ op: "exportKey", format: checked,
        keyId: keyIdOf(key) });
      return out.json !== undefined
        ? JSON.parse(out.json) : bytesToBuffer(out.bytes);
    }), 2);
  defMethod(SubtleProto, "wrapKey",
    asyncMethod("wrapKey", 4, function (format, key,
        wrappingKey, wrapAlgorithm) {
      var name = opAlgName("wrapKey", wrapAlgorithm);
      var req = { op: "wrapKey", format: checkFormat(format),
        alg: name, keyId: keyIdOf(key),
        keyId2: keyIdOf(wrappingKey) };
      var iv = cryptParams(req, name, wrapAlgorithm);
      return bytesToBuffer(call(req, [], iv).bytes);
    }), 4);
  defMethod(SubtleProto, "unwrapKey",
    asyncMethod("unwrapKey", 7, function (format, wrappedKey,
        unwrappingKey, unwrapAlgorithm, unwrappedKeyAlgorithm,
        extractable, usages) {
      var name = opAlgName("unwrapKey", unwrapAlgorithm);
      var target = opAlgName("importKey", unwrappedKeyAlgorithm);
      var req = { op: "unwrapKey", format: checkFormat(format),
        alg: name, keyId2: keyIdOf(unwrappingKey),
        targetAlg: target, extractable: !!extractable,
        usages: checkUsages(usages) };
      keyAlgParams(req, "target", target, unwrappedKeyAlgorithm);
      var iv = cryptParams(req, name, unwrapAlgorithm);
      return keyFromMeta(JSON.parse(
        call(req, toBytes(wrappedKey, "wrappedKey"), iv).json));
    }), 7);
  Object.setPrototypeOf(subtle, SubtleProto);
  defGlobal("SubtleCrypto", illegalCtor("SubtleCrypto", SubtleProto));

  // ---------- Crypto ----------
  var cryptoObj = isObj(G.crypto) ? G.crypto : {};
  var cryptoBrand = new WeakSet();
  cryptoBrand.add(cryptoObj);
  var CryptoProto = {};
  var INTEGER_KINDS = ["[object Int8Array]",
    "[object Uint8Array]", "[object Uint8ClampedArray]",
    "[object Int16Array]", "[object Uint16Array]",
    "[object Int32Array]", "[object Uint32Array]",
    "[object BigInt64Array]", "[object BigUint64Array]"];
  defMethod(CryptoProto, "getRandomValues", function (array) {
    if (!this || typeof this !== "object" ||
        !cryptoBrand.has(this)) {
      throw new TypeError("called on a non-Crypto object");
    }
    var tag = Object.prototype.toString.call(array);
    if (INTEGER_KINDS.indexOf(tag) < 0) {
      throw domError("TypeMismatchError",
        "getRandomValues: argument must be an integer typed array");
    }
    if (array.byteLength > 65536) {
      throw domError("QuotaExceededError",
        "getRandomValues: byte length exceeds 65536");
    }
    var bytes = host.random(array.byteLength);
    var view = new Uint8Array(array.buffer, array.byteOffset,
      array.byteLength);
    for (var i = 0; i < bytes.length; i++) view[i] = bytes[i];
    return array;
  }, 1);
  defMethod(CryptoProto, "randomUUID", function () {
    if (!this || typeof this !== "object" ||
        !cryptoBrand.has(this)) {
      throw new TypeError("called on a non-Crypto object");
    }
    var b = host.random(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    var h = "";
    for (var i = 0; i < 16; i++) {
      h += (b[i] < 16 ? "0" : "") + b[i].toString(16);
    }
    return h.slice(0, 8) + "-" + h.slice(8, 12) + "-" +
      h.slice(12, 16) + "-" + h.slice(16, 20) + "-" +
      h.slice(20);
  }, 0);
  defGetter(CryptoProto, "subtle", function () {
    if (!this || typeof this !== "object" ||
        !cryptoBrand.has(this)) {
      throw new TypeError("called on a non-Crypto object");
    }
    return subtle;
  });
  // Adopt the existing crypto object (identity is stable
  // across the install), dropping the pre-family own
  // surface the prototype now carries.
  try { delete cryptoObj.subtle; } catch (e) { /* ignore */ }
  try { delete cryptoObj.__subtle; } catch (e) { /* ignore */ }
  try { delete cryptoObj.getRandomValues; } catch (e) { /* ignore */ }
  try { delete cryptoObj.randomUUID; } catch (e) { /* ignore */ }
  Object.setPrototypeOf(cryptoObj, CryptoProto);
  defGlobal("Crypto", illegalCtor("Crypto", CryptoProto));
  if (G.crypto !== cryptoObj) {
    Object.defineProperty(G, "crypto", {
      value: cryptoObj, writable: true, configurable: true,
      enumerable: true
    });
  }
})();

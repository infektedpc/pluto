// WebAssembly JS API + interpreter (round RT3, Erin
// 2026-12-18 Node/Deno/Bun/React/WinterTC programme).
// Closes the last ECMA-429 / WinterTC block missing on both
// paths (tok-js docs/RUNTIME-COMPAT.md): WebAssembly was
// `undefined` in the tok-js CLI and in both Pluto engines
// (QuickJS has no WebAssembly; tok-js prelude never had it).
//
// ONE implementation, three homes, byte-identical copies:
//   * tok-js CLI: runtime/wasm_family.js, spliced into the
//     runtime prelude closure by
//     scripts/gen_runtime_prelude.py (after node/deno/bun
//     compat, before globals install; it only touches
//     globalThis, so splice position is not load-bearing).
//   * Pluto QuickJS: crates/pluto-js/src/bindings/
//     wasm_family.js via bindings/api178.rs, every realm.
//   * Pluto tok-js: same Pluto copy as prelude part 18
//     (build.rs / tokjs.tok.in).
// The Pluto copy exists because feature-off Pluto builds
// must not depend on a tok-js checkout (include_str!);
// keep the two files byte-identical (`cmp` them).
// If a host already provides WebAssembly, this family
// leaves the native one alone.
//
// Engine: binary parser + full validation (abstract operand
// stack + control frames, the spec algorithm) + a
// deterministic interpreter, plus tok-wasm: when the tok-js
// host provides the __tokWasm bridge, eligible instances
// run as native x86-64 code emitted by a translator
// written in Tok (tok-js/wasm_jit.tok) and ineligible ones
// fall back to the interpreter with a logged reason code
// (see the tok-wasm section below). QuickJS has no bridge
// and always interprets; observables are identical either
// way (differential-tested). Implemented: MVP numeric ops
// (i32/i64-BigInt/f32/f64, conversions, reinterpret,
// sign-extension, saturating truncation), multi-value,
// block/loop/if/else/br/br_if/br_table/return/unreachable,
// call/call_indirect/return_call(_indirect) (tail calls),
// ref.null/ref.is_null/ref.func + funcref/externref,
// memories (all load/store widths+signs, size/grow,
// multi-memory memarg), tables (get/set/grow/size/fill/
// copy/init), globals, imports/exports of
// function/memory/table/global/tag, active+passive
// elem/data segments, memory.init/data.drop/elem.drop,
// start function, custom sections, name-section tolerant,
// exception handling (tag section, throw/throw_ref,
// try_table catch/catch_all/catch_ref/catch_all_ref,
// WebAssembly.Tag/Exception/JSTag; JS exceptions from
// imports are catchable via JSTag), extended-const
// arithmetic in constant expressions.
//
// Honest partials (CompileError / TypeError, never silent
// mis-execution): SIMD (v128), threads/atomics + shared
// memory (no SharedArrayBuffer), GC types, function-
// references typed funcrefs, legacy exception opcodes
// (try/catch/delegate/rethrow), memory64/table64,
// relaxed-SIMD, JSPI (WebAssembly.promising/suspending),
// type-reflection `.type()` (absent in Node 24/Bun 1.4.4
// too), Exception.stack (undefined, matching Node/Bun).
// Resource caps (RangeError/CompileError where a native
// engine might allocate): memory initial/grow capped at
// 16384 pages (1 GiB), table length capped at 10M
// elements, call depth capped (RuntimeError) instead of
// depending on the host JS stack. NaN payloads are not
// preserved through float ops (JS numbers); arithmetic
// NaN results are the host NaN. Detaching a grown
// memory's old buffer uses ArrayBuffer.prototype.transfer
// where the host has it; without it the old buffer stays
// readable (stale view), a stated partial.
(function () {
  "use strict";
  var G = globalThis;
  if (G.WebAssembly && typeof G.WebAssembly.compile === "function")
    return;
  // tok-wasm bridge (tok-js engine only): capture + delete
  // before any page/user code runs, the __tokHost shape.
  // __tokWasmBytes is the prelude hook returning the JS
  // byte array (small buffer) or native-buffer handle
  // number (large buffer, >= 64 KiB) behind an ArrayBuffer
  // for bulk memory sync; absent it, sync uses a
  // JS-copied shadow array.
  var tokWasm = typeof G.__tokWasm === "function"
    ? G.__tokWasm : null;
  if (tokWasm) delete G.__tokWasm;
  var tokWasmBytes = typeof G.__tokWasmBytes === "function"
    ? G.__tokWasmBytes : null;
  if (tokWasmBytes) delete G.__tokWasmBytes;

  // ---------- small helpers ----------
  function def(obj, name, value) {
    Object.defineProperty(obj, name, {
      value: value, writable: true, configurable: true,
      enumerable: true
    });
  }
  function defLen(fn, len) {
    try {
      Object.defineProperty(fn, "length", { value: len });
    } catch (e) { /* host may lock it */ }
  }
  function setTag(ctor, tag) {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
      value: tag, writable: false, enumerable: false,
      configurable: true
    });
  }
  function isObj(v) {
    return (typeof v === "object" && v !== null) ||
      typeof v === "function";
  }
  var fround = Math.fround || function (x) { return x; };

  // ---------- error classes ----------
  function makeErrorClass(name) {
    var C = function (message) {
      if (!(this instanceof C)) return new C(message);
      this.message = message === undefined ? "" : String(message);
      this.name = name;
      try {
        var e = new Error(this.message);
        if (e.stack) this.stack = e.stack;
      } catch (err) { /* no stack available */ }
    };
    defLen(C, 1);
    Object.defineProperty(C, "name", { value: name });
    C.prototype = Object.create(Error.prototype);
    Object.defineProperty(C.prototype, "constructor", {
      value: C, writable: true, configurable: true,
      enumerable: false
    });
    C.prototype.name = name;
    C.prototype.message = "";
    try { Object.setPrototypeOf(C, Error); } catch (e) {}
    return C;
  }
  var CompileError = makeErrorClass("CompileError");
  var LinkError = makeErrorClass("LinkError");
  var RuntimeError = makeErrorClass("RuntimeError");
  function compileFail(msg) { throw new CompileError(msg); }
  function linkFail(msg) { throw new LinkError(msg); }
  function trap(msg) {
    // Marked so try_table never catches traps (they are
    // not exceptions), unlike a RuntimeError thrown by JS.
    var e = new RuntimeError(msg);
    Object.defineProperty(e, "__wasmTrap", { value: true });
    throw e;
  }

  // ---------- brands ----------
  var moduleBrand = new WeakMap();
  var instanceBrand = new WeakMap();
  var memoryBrand = new WeakMap();
  var tableBrand = new WeakMap();
  var globalBrand = new WeakMap();
  var tagBrand = new WeakMap();
  var exceptionBrand = new WeakMap();
  var funcBrand = new WeakMap(); // exported JS fn -> func record

  // Value types are strings: i32 i64 f32 f64 funcref
  // externref exnref. JS API type strings use "anyfunc"
  // for funcref (WebIDL ValueType).
  function typeFromApiString(s) {
    if (s === "i32" || s === "i64" || s === "f32" ||
        s === "f64" || s === "externref") return s;
    if (s === "anyfunc") return "funcref";
    return null;
  }
  function typeToApiString(t) {
    return t === "funcref" ? "anyfunc" : t;
  }
  function isRefType(t) {
    return t === "funcref" || t === "externref" ||
      t === "exnref";
  }
  function defaultValue(t) {
    if (t === "i32") return 0;
    if (t === "i64") return 0n;
    if (t === "f32" || t === "f64") return 0;
    return null;
  }

  // JS -> wasm value (ToWebAssemblyValue).
  function toWasmValue(v, t) {
    if (t === "i32") {
      if (typeof v === "bigint")
        throw new TypeError("cannot convert BigInt to i32");
      return Number(v) | 0;
    }
    if (t === "i64") {
      if (typeof v === "number" || typeof v === "symbol" ||
          v === undefined || v === null)
        throw new TypeError("cannot convert " + typeof v +
          " to i64");
      return BigInt.asIntN(64, BigInt(v));
    }
    if (t === "f32") {
      if (typeof v === "bigint")
        throw new TypeError("cannot convert BigInt to f32");
      return fround(Number(v));
    }
    if (t === "f64") {
      if (typeof v === "bigint")
        throw new TypeError("cannot convert BigInt to f64");
      return Number(v);
    }
    if (t === "externref") return v === undefined ? null : v;
    if (t === "funcref") {
      if (v === null || v === undefined) return null;
      var rec = (typeof v === "function")
        ? funcBrand.get(v) : undefined;
      if (!rec)
        throw new TypeError(
          "value is not a WebAssembly function reference");
      return rec;
    }
    throw new TypeError("unsupported value type " + t);
  }
  // wasm -> JS value (ToJSValue).
  function toJsValue(v, t) {
    if (t === "funcref") return v === null ? null : funcJs(v);
    if (t === "externref") return v;
    return v;
  }

  // Scratch DataView for float bit tricks. Lazy: in the
  // CLI this family is spliced into the prelude closure
  // before typed-array globals are installed, so nothing
  // here may capture ArrayBuffer/DataView/Uint8Array at
  // load time; every use resolves through globalThis.
  var scratch = null;
  function scratchView() {
    if (!scratch)
      scratch = new G.DataView(new G.ArrayBuffer(8));
    return scratch;
  }
  function f32Bits(x) {
    scratchView().setFloat32(0, x, true);
    return scratchView().getInt32(0, true);
  }
  function bitsF32(i) {
    scratchView().setInt32(0, i, true);
    return scratchView().getFloat32(0, true);
  }
  function f64Bits(x) {
    scratchView().setFloat64(0, x, true);
    return scratchView().getBigInt64(0, true);
  }
  function bitsF64(b) {
    scratchView().setBigInt64(0, b, true);
    return scratchView().getFloat64(0, true);
  }

  // ---------- binary reader ----------
  function Reader(bytes, start, end) {
    this.b = bytes;
    this.pos = start;
    this.end = end;
  }
  Reader.prototype.byte = function () {
    if (this.pos >= this.end)
      compileFail("unexpected end of module");
    return this.b[this.pos++];
  };
  Reader.prototype.bytes = function (n) {
    if (n < 0 || this.pos + n > this.end)
      compileFail("unexpected end of module");
    var out = this.b.slice(this.pos, this.pos + n);
    this.pos += n;
    return out;
  };
  // Unsigned LEB128, at most maxBytes; returns BigInt.
  Reader.prototype.uleb = function (maxBytes) {
    var result = 0n, shift = 0n, count = 0, byte;
    do {
      byte = this.byte();
      count++;
      if (count > maxBytes)
        compileFail("LEB128 field too long");
      result |= BigInt(byte & 0x7f) << shift;
      shift += 7n;
    } while (byte & 0x80);
    return result;
  };
  Reader.prototype.u32 = function () {
    var v = this.uleb(5);
    if (v > 4294967295n) compileFail("u32 field overflow");
    return Number(v);
  };
  // Signed LEB128 with bit width; returns BigInt.
  Reader.prototype.sleb = function (bits) {
    var result = 0n, shift = 0n, byte, count = 0;
    var maxBytes = Math.ceil(bits / 7);
    do {
      byte = this.byte();
      count++;
      if (count > maxBytes)
        compileFail("LEB128 field too long");
      result |= BigInt(byte & 0x7f) << shift;
      shift += 7n;
    } while (byte & 0x80);
    if (shift < BigInt(bits) && (byte & 0x40))
      result |= -1n << shift;
    return BigInt.asIntN(bits, result);
  };
  Reader.prototype.name = function () {
    var len = this.u32();
    return utf8Decode(this.bytes(len));
  };
  function utf8Decode(bytes) {
    var out = "", i = 0;
    while (i < bytes.length) {
      var c = bytes[i++];
      if (c < 0x80) { out += String.fromCharCode(c); continue; }
      var need, cp, min;
      if ((c & 0xe0) === 0xc0) { need = 1; cp = c & 0x1f; min = 0x80; }
      else if ((c & 0xf0) === 0xe0) { need = 2; cp = c & 0x0f; min = 0x800; }
      else if ((c & 0xf8) === 0xf0) { need = 3; cp = c & 0x07; min = 0x10000; }
      else compileFail("invalid UTF-8 in name");
      if (i + need > bytes.length)
        compileFail("invalid UTF-8 in name");
      for (var k = 0; k < need; k++) {
        var cc = bytes[i++];
        if ((cc & 0xc0) !== 0x80)
          compileFail("invalid UTF-8 in name");
        cp = (cp << 6) | (cc & 0x3f);
      }
      if (cp < min || cp > 0x10ffff ||
          (cp >= 0xd800 && cp <= 0xdfff))
        compileFail("invalid UTF-8 in name");
      if (cp < 0x10000) out += String.fromCharCode(cp);
      else {
        cp -= 0x10000;
        out += String.fromCharCode(
          0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
      }
    }
    return out;
  }

  // ---------- type parsing ----------
  // Returns a type string, or null via compileFail.
  function readValType(r) {
    var b = r.byte();
    switch (b) {
      case 0x7f: return "i32";
      case 0x7e: return "i64";
      case 0x7d: return "f32";
      case 0x7c: return "f64";
      case 0x70: return "funcref";
      case 0x6f: return "externref";
      case 0x7b:
        compileFail("SIMD (v128) is not supported");
        break;
      case 0x63: case 0x64: { // (ref null ht) / (ref ht)
        var ht = Number(r.sleb(33));
        if (ht === -16) return "funcref";
        if (ht === -17) return "externref";
        if (ht === -23) return "exnref";
        compileFail("GC / typed reference types are not supported");
        break;
      }
      default:
        compileFail("invalid value type 0x" + b.toString(16));
    }
  }
  function readLimits(r, isMemory) {
    var flag = r.byte();
    if (flag & 0x04)
      compileFail((isMemory ? "memory64" : "table64") +
        " is not supported");
    if (flag & ~0x03)
      compileFail("invalid limits flag");
    var initial = r.u32();
    var maximum = null;
    if (flag & 0x01) maximum = r.u32();
    var shared = !!(flag & 0x02);
    if (shared && !(flag & 0x01))
      compileFail("shared limits require a maximum");
    if (maximum !== null && initial > maximum)
      compileFail("limits initial exceeds maximum");
    if (isMemory && (initial > 65536 ||
        (maximum !== null && maximum > 65536)))
      compileFail("memory size exceeds 65536 pages");
    return { initial: initial, maximum: maximum,
             shared: shared };
  }
  function readTableType(r) {
    var elemType = readValType(r);
    if (!isRefType(elemType) || elemType === "exnref")
      compileFail("table element type must be a reference type");
    var limits = readLimits(r, false);
    return { elemType: elemType, initial: limits.initial,
             maximum: limits.maximum };
  }
  function readMemoryType(r) {
    var limits = readLimits(r, true);
    return { initial: limits.initial,
             maximum: limits.maximum, shared: limits.shared };
  }
  function readGlobalType(r) {
    var t = readValType(r);
    var mut = r.byte();
    if (mut > 1) compileFail("invalid global mutability");
    return { type: t, mutable: mut === 1 };
  }
  function readBlockType(r, types) {
    var v = r.sleb(33);
    if (v === -64n) return { params: [], results: [] };
    if (v < 0n) {
      var map = { "-1": "i32", "-2": "i64", "-3": "f32",
                  "-4": "f64", "-16": "funcref",
                  "-17": "externref", "-23": "exnref" };
      var t = map[v.toString()];
      if (!t) {
        if (v === -5n)
          compileFail("SIMD (v128) is not supported");
        compileFail("invalid block type");
      }
      return { params: [], results: [t] };
    }
    var idx = Number(v);
    if (idx >= types.length)
      compileFail("block type index out of range");
    return types[idx];
  }

  // Constant expression: instruction list up to `end`.
  // Validated/evaluated later (needs the module context).
  function readConstExpr(r) {
    var instrs = [];
    for (;;) {
      var op = r.byte();
      if (op === 0x0b) break;
      switch (op) {
        case 0x41: instrs.push([op, Number(BigInt.asIntN(32, r.sleb(32)))]); break;
        case 0x42: instrs.push([op, r.sleb(64)]); break;
        case 0x43: {
          var b4 = r.bytes(4);
          scratchView().setUint8(0, b4[0]);
          scratchView().setUint8(1, b4[1]);
          scratchView().setUint8(2, b4[2]);
          scratchView().setUint8(3, b4[3]);
          instrs.push([op, scratchView().getFloat32(0, true)]);
          break;
        }
        case 0x44: {
          var b8 = r.bytes(8);
          for (var i = 0; i < 8; i++)
            scratchView().setUint8(i, b8[i]);
          instrs.push([op, scratchView().getFloat64(0, true)]);
          break;
        }
        case 0x23: instrs.push([op, r.u32()]); break; // global.get
        case 0xd0: { // ref.null
          var ht = Number(r.sleb(33));
          var t = ht === -16 ? "funcref" :
                  ht === -17 ? "externref" :
                  ht === -23 ? "exnref" : null;
          if (!t) compileFail("unsupported ref.null heap type");
          instrs.push([op, t]);
          break;
        }
        case 0xd2: instrs.push([op, r.u32()]); break; // ref.func
        case 0x6a: case 0x6b: case 0x6c: // i32 add/sub/mul (extended-const)
        case 0x7c: case 0x7d: case 0x7e: // i64 add/sub/mul
          instrs.push([op, 0]);
          break;
        default:
          compileFail("opcode 0x" + op.toString(16) +
            " is not allowed in constant expressions");
      }
      if (instrs.length > 1024)
        compileFail("constant expression too long");
    }
    return instrs;
  }

  var SECTION_RANK = { 1: 1, 2: 2, 3: 3, 4: 4, 5: 5,
                       13: 6, 6: 7, 7: 8, 8: 9, 9: 10,
                       12: 11, 10: 12, 11: 13 };

  function parseModule(bytes) {
    if (bytes.length < 8 ||
        bytes[0] !== 0x00 || bytes[1] !== 0x61 ||
        bytes[2] !== 0x73 || bytes[3] !== 0x6d)
      compileFail("invalid magic number");
    if (bytes[4] !== 0x01 || bytes[5] !== 0x00 ||
        bytes[6] !== 0x00 || bytes[7] !== 0x00)
      compileFail("unsupported binary version");
    var mod = {
      bytes: bytes, types: [], imports: [], funcTypeIdxs: [],
      tables: [], memories: [], globals: [], tagTypeIdxs: [],
      exports: [], start: null, elems: [], datas: [],
      code: [], customSections: [], dataCount: null
    };
    var r = new Reader(bytes, 8, bytes.length);
    var lastRank = 0, seen = {};
    while (r.pos < r.end) {
      var id = r.byte();
      var size = r.u32();
      if (r.pos + size > r.end)
        compileFail("section extends past end of module");
      var secEnd = r.pos + size;
      var sr = new Reader(bytes, r.pos, secEnd);
      if (id === 0) {
        var cname = sr.name();
        mod.customSections.push({
          name: cname, bytes: sr.bytes(secEnd - sr.pos)
        });
      } else {
        var rank = SECTION_RANK[id];
        if (rank === undefined)
          compileFail("invalid section id " + id);
        if (seen[id]) compileFail("duplicate section " + id);
        if (rank < lastRank)
          compileFail("section out of order");
        seen[id] = true;
        lastRank = rank;
        parseSection(mod, id, sr);
        if (sr.pos !== secEnd)
          compileFail("section size mismatch");
      }
      r.pos = secEnd;
    }
    if (mod.funcTypeIdxs.length !== mod.code.length)
      compileFail("function and code section have " +
        "inconsistent lengths");
    if (mod.dataCount !== null &&
        mod.dataCount !== mod.datas.length)
      compileFail("data count section mismatch");
    return mod;
  }

  function parseSection(mod, id, r) {
    var i, n;
    switch (id) {
      case 1: // type
        n = r.u32();
        for (i = 0; i < n; i++) {
          var form = r.byte();
          if (form !== 0x60) {
            if (form === 0x4e || form === 0x50 ||
                form === 0x5f || form === 0x5e)
              compileFail("GC types are not supported");
            compileFail("invalid type form");
          }
          var params = [], results = [], j, m;
          m = r.u32();
          for (j = 0; j < m; j++) params.push(readValType(r));
          m = r.u32();
          for (j = 0; j < m; j++) results.push(readValType(r));
          mod.types.push({ params: params, results: results });
        }
        break;
      case 2: // import
        n = r.u32();
        for (i = 0; i < n; i++) {
          var im = { module: r.name(), name: r.name() };
          var kind = r.byte();
          if (kind === 0) {
            im.kind = "function"; im.typeIdx = r.u32();
          } else if (kind === 1) {
            im.kind = "table"; im.table = readTableType(r);
          } else if (kind === 2) {
            im.kind = "memory"; im.memory = readMemoryType(r);
          } else if (kind === 3) {
            im.kind = "global"; im.global = readGlobalType(r);
          } else if (kind === 4) {
            im.kind = "tag";
            if (r.byte() !== 0) compileFail("invalid tag kind");
            im.typeIdx = r.u32();
          } else compileFail("invalid import kind");
          mod.imports.push(im);
        }
        break;
      case 3: // function
        n = r.u32();
        for (i = 0; i < n; i++) mod.funcTypeIdxs.push(r.u32());
        break;
      case 4: // table
        n = r.u32();
        for (i = 0; i < n; i++) mod.tables.push(readTableType(r));
        break;
      case 5: // memory
        n = r.u32();
        for (i = 0; i < n; i++) mod.memories.push(readMemoryType(r));
        break;
      case 13: // tag
        n = r.u32();
        for (i = 0; i < n; i++) {
          if (r.byte() !== 0) compileFail("invalid tag kind");
          mod.tagTypeIdxs.push(r.u32());
        }
        break;
      case 6: // global
        n = r.u32();
        for (i = 0; i < n; i++) {
          var gt = readGlobalType(r);
          mod.globals.push({ type: gt.type,
            mutable: gt.mutable, init: readConstExpr(r) });
        }
        break;
      case 7: // export
        n = r.u32();
        for (i = 0; i < n; i++) {
          var ename = r.name();
          var ekind = r.byte();
          var kinds = ["function", "table", "memory",
                       "global", "tag"];
          if (ekind > 4) compileFail("invalid export kind");
          mod.exports.push({ name: ename,
            kind: kinds[ekind], index: r.u32() });
        }
        break;
      case 8: // start
        mod.start = r.u32();
        break;
      case 9: // element
        n = r.u32();
        for (i = 0; i < n; i++) mod.elems.push(readElem(r));
        break;
      case 12: // data count
        mod.dataCount = r.u32();
        break;
      case 10: // code
        n = r.u32();
        for (i = 0; i < n; i++) {
          var bodySize = r.u32();
          if (r.pos + bodySize > r.end)
            compileFail("function body extends past section");
          mod.code.push({ start: r.pos, end: r.pos + bodySize });
          r.pos += bodySize;
        }
        break;
      case 11: // data
        n = r.u32();
        for (i = 0; i < n; i++) {
          var dkind = r.u32();
          var seg = { mode: "active", memory: 0, offset: null,
                      bytes: null };
          if (dkind === 0) {
            seg.offset = readConstExpr(r);
          } else if (dkind === 1) {
            seg.mode = "passive";
          } else if (dkind === 2) {
            seg.memory = r.u32();
            seg.offset = readConstExpr(r);
          } else compileFail("invalid data segment kind");
          var dlen = r.u32();
          seg.bytes = r.bytes(dlen);
          mod.datas.push(seg);
        }
        break;
    }
  }

  function readElem(r) {
    var kind = r.u32();
    var seg = { mode: "active", table: 0, offset: null,
                elemType: "funcref", items: [] };
    var i, n;
    function funcItems() {
      n = r.u32();
      for (i = 0; i < n; i++)
        seg.items.push({ func: r.u32() });
    }
    function exprItems() {
      n = r.u32();
      for (i = 0; i < n; i++)
        seg.items.push({ expr: readConstExpr(r) });
    }
    switch (kind) {
      case 0:
        seg.offset = readConstExpr(r); funcItems(); break;
      case 1:
        seg.mode = "passive";
        if (r.byte() !== 0) compileFail("invalid elemkind");
        funcItems(); break;
      case 2:
        seg.table = r.u32();
        seg.offset = readConstExpr(r);
        if (r.byte() !== 0) compileFail("invalid elemkind");
        funcItems(); break;
      case 3:
        seg.mode = "declarative";
        if (r.byte() !== 0) compileFail("invalid elemkind");
        funcItems(); break;
      case 4:
        seg.offset = readConstExpr(r); exprItems(); break;
      case 5:
        seg.mode = "passive";
        seg.elemType = readValType(r);
        if (!isRefType(seg.elemType))
          compileFail("invalid element type");
        exprItems(); break;
      case 6:
        seg.table = r.u32();
        seg.offset = readConstExpr(r);
        seg.elemType = readValType(r);
        if (!isRefType(seg.elemType))
          compileFail("invalid element type");
        exprItems(); break;
      case 7:
        seg.mode = "declarative";
        seg.elemType = readValType(r);
        if (!isRefType(seg.elemType))
          compileFail("invalid element type");
        exprItems(); break;
      default:
        compileFail("invalid element segment kind");
    }
    return seg;
  }

  // ---------- module context + validation ----------
  function buildContext(mod) {
    var ctx = {
      types: mod.types, funcs: [], tables: [], memories: [],
      globals: [], tags: [], importedFuncs: 0,
      importedTables: 0, importedMemories: 0,
      importedGlobals: 0, importedTags: 0, declared: {}
    };
    function typeAt(idx) {
      if (idx >= mod.types.length)
        compileFail("type index out of range");
      return mod.types[idx];
    }
    mod.imports.forEach(function (im) {
      if (im.kind === "function") {
        ctx.funcs.push({ type: typeAt(im.typeIdx) });
        ctx.importedFuncs++;
      } else if (im.kind === "table") {
        ctx.tables.push(im.table); ctx.importedTables++;
      } else if (im.kind === "memory") {
        ctx.memories.push(im.memory); ctx.importedMemories++;
      } else if (im.kind === "global") {
        ctx.globals.push(im.global); ctx.importedGlobals++;
      } else if (im.kind === "tag") {
        var tt = typeAt(im.typeIdx);
        if (tt.results.length !== 0)
          compileFail("tag type must have no results");
        ctx.tags.push({ type: tt }); ctx.importedTags++;
      }
    });
    mod.funcTypeIdxs.forEach(function (idx) {
      ctx.funcs.push({ type: typeAt(idx) });
    });
    mod.tables.forEach(function (t) { ctx.tables.push(t); });
    mod.memories.forEach(function (m) { ctx.memories.push(m); });
    mod.globals.forEach(function (g) {
      ctx.globals.push({ type: g.type, mutable: g.mutable });
    });
    mod.tagTypeIdxs.forEach(function (idx) {
      var tt = typeAt(idx);
      if (tt.results.length !== 0)
        compileFail("tag type must have no results");
      ctx.tags.push({ type: tt });
    });
    // Declared functions (ref.func targets): exports,
    // element segments, global initializers.
    function declareFromExpr(expr) {
      expr.forEach(function (ins) {
        if (ins[0] === 0xd2) ctx.declared[ins[1]] = true;
      });
    }
    mod.exports.forEach(function (e) {
      if (e.kind === "function") ctx.declared[e.index] = true;
    });
    mod.elems.forEach(function (seg) {
      seg.items.forEach(function (item) {
        if (item.func !== undefined) ctx.declared[item.func] = true;
        else declareFromExpr(item.expr);
      });
    });
    mod.globals.forEach(function (g) { declareFromExpr(g.init); });
    return ctx;
  }

  // Type-check a constant expression; returns its type.
  function validateConstExpr(mod, ctx, expr, expected) {
    var stack = [];
    expr.forEach(function (ins) {
      var op = ins[0];
      if (op === 0x41) stack.push("i32");
      else if (op === 0x42) stack.push("i64");
      else if (op === 0x43) stack.push("f32");
      else if (op === 0x44) stack.push("f64");
      else if (op === 0x23) {
        if (ins[1] >= ctx.importedGlobals)
          compileFail("global.get in constant expression " +
            "must reference an imported global");
        stack.push(ctx.globals[ins[1]].type);
      } else if (op === 0xd0) stack.push(ins[1]);
      else if (op === 0xd2) {
        if (ins[1] >= ctx.funcs.length)
          compileFail("ref.func index out of range");
        if (!ctx.declared[ins[1]])
          compileFail("ref.func of undeclared function");
        stack.push("funcref");
      } else { // extended-const arithmetic
        var t = (op === 0x6a || op === 0x6b || op === 0x6c)
          ? "i32" : "i64";
        if (stack.pop() !== t || stack.pop() !== t)
          compileFail("constant expression type mismatch");
        stack.push(t);
      }
    });
    if (stack.length !== 1 || stack[0] !== expected)
      compileFail("constant expression type mismatch: " +
        "expected " + expected);
  }

  function validateModule(mod) {
    var ctx = buildContext(mod);
    mod.ctx = ctx;
    var seenExports = {};
    mod.exports.forEach(function (e) {
      if (seenExports[e.name])
        compileFail("duplicate export name '" + e.name + "'");
      seenExports[e.name] = true;
      var space = e.kind === "function" ? ctx.funcs :
        e.kind === "table" ? ctx.tables :
        e.kind === "memory" ? ctx.memories :
        e.kind === "global" ? ctx.globals : ctx.tags;
      if (e.index >= space.length)
        compileFail("export index out of range");
    });
    if (mod.start !== null) {
      if (mod.start >= ctx.funcs.length)
        compileFail("start function index out of range");
      var st = ctx.funcs[mod.start].type;
      if (st.params.length !== 0 || st.results.length !== 0)
        compileFail("start function must have type [] -> []");
    }
    mod.globals.forEach(function (g) {
      validateConstExpr(mod, ctx, g.init, g.type);
    });
    mod.elems.forEach(function (seg) {
      if (seg.mode === "active") {
        if (seg.table >= ctx.tables.length)
          compileFail("element segment table out of range");
        if (ctx.tables[seg.table].elemType !== seg.elemType)
          compileFail("element segment type mismatch");
        validateConstExpr(mod, ctx, seg.offset, "i32");
      }
      seg.items.forEach(function (item) {
        if (item.func !== undefined) {
          if (item.func >= ctx.funcs.length)
            compileFail("element segment function out of range");
          if (seg.elemType !== "funcref")
            compileFail("element segment type mismatch");
        } else {
          validateConstExpr(mod, ctx, item.expr, seg.elemType);
        }
      });
    });
    mod.datas.forEach(function (seg) {
      if (seg.mode === "active") {
        if (seg.memory >= ctx.memories.length)
          compileFail("data segment memory out of range");
        validateConstExpr(mod, ctx, seg.offset, "i32");
      }
    });
    mod.funcs = mod.code.map(function (body, i) {
      var type = ctx.funcs[ctx.importedFuncs + i].type;
      return validateFunction(mod, ctx, body, type);
    });
    return mod;
  }

  // Numeric opcode signatures: op -> [pops, push]
  var NUMERIC_SIG = {};
  (function () {
    function range(a, b, pops, push) {
      for (var op = a; op <= b; op++)
        NUMERIC_SIG[op] = [pops, push];
    }
    NUMERIC_SIG[0x45] = [["i32"], "i32"];
    range(0x46, 0x4f, ["i32", "i32"], "i32");
    NUMERIC_SIG[0x50] = [["i64"], "i32"];
    range(0x51, 0x5a, ["i64", "i64"], "i32");
    range(0x5b, 0x60, ["f32", "f32"], "i32");
    range(0x61, 0x66, ["f64", "f64"], "i32");
    range(0x67, 0x69, ["i32"], "i32");
    range(0x6a, 0x78, ["i32", "i32"], "i32");
    range(0x79, 0x7b, ["i64"], "i64");
    range(0x7c, 0x8a, ["i64", "i64"], "i64");
    range(0x8b, 0x91, ["f32"], "f32");
    range(0x92, 0x98, ["f32", "f32"], "f32");
    range(0x99, 0x9f, ["f64"], "f64");
    range(0xa0, 0xa6, ["f64", "f64"], "f64");
    var conv = {
      0xa7: ["i64", "i32"], 0xa8: ["f32", "i32"],
      0xa9: ["f32", "i32"], 0xaa: ["f64", "i32"],
      0xab: ["f64", "i32"], 0xac: ["i32", "i64"],
      0xad: ["i32", "i64"], 0xae: ["f32", "i64"],
      0xaf: ["f32", "i64"], 0xb0: ["f64", "i64"],
      0xb1: ["f64", "i64"], 0xb2: ["i32", "f32"],
      0xb3: ["i32", "f32"], 0xb4: ["i64", "f32"],
      0xb5: ["i64", "f32"], 0xb6: ["f64", "f32"],
      0xb7: ["i32", "f64"], 0xb8: ["i32", "f64"],
      0xb9: ["i64", "f64"], 0xba: ["i64", "f64"],
      0xbb: ["f32", "f64"], 0xbc: ["f32", "i32"],
      0xbd: ["f64", "i64"], 0xbe: ["i32", "f32"],
      0xbf: ["i64", "f64"], 0xc0: ["i32", "i32"],
      0xc1: ["i32", "i32"], 0xc2: ["i64", "i64"],
      0xc3: ["i64", "i64"], 0xc4: ["i64", "i64"]
    };
    Object.keys(conv).forEach(function (k) {
      NUMERIC_SIG[k] = [[conv[k][0]], conv[k][1]];
    });
  })();
  // Load/store: op -> [result/value type, access bytes]
  var LOAD_SIG = {
    0x28: ["i32", 4], 0x29: ["i64", 8], 0x2a: ["f32", 4],
    0x2b: ["f64", 8], 0x2c: ["i32", 1], 0x2d: ["i32", 1],
    0x2e: ["i32", 2], 0x2f: ["i32", 2], 0x30: ["i64", 1],
    0x31: ["i64", 1], 0x32: ["i64", 2], 0x33: ["i64", 2],
    0x34: ["i64", 4], 0x35: ["i64", 4]
  };
  var STORE_SIG = {
    0x36: ["i32", 4], 0x37: ["i64", 8], 0x38: ["f32", 4],
    0x39: ["f64", 8], 0x3a: ["i32", 1], 0x3b: ["i32", 2],
    0x3c: ["i64", 1], 0x3d: ["i64", 2], 0x3e: ["i64", 4]
  };
  var TRUNC_SAT_SIG = [
    ["f32", "i32"], ["f32", "i32"], ["f64", "i32"],
    ["f64", "i32"], ["f32", "i64"], ["f32", "i64"],
    ["f64", "i64"], ["f64", "i64"]
  ];

  var UNKNOWN = "unknown";
  function validateFunction(mod, ctx, body, funcType) {
    var r = new Reader(mod.bytes, body.start, body.end);
    var locals = funcType.params.slice();
    var decls = r.u32(), i, j;
    for (i = 0; i < decls; i++) {
      var count = r.u32();
      var lt = readValType(r);
      if (locals.length + count > 1000000)
        compileFail("too many locals");
      for (j = 0; j < count; j++) locals.push(lt);
    }
    var instrs = [];
    var stack = [];
    var maxDepth = 0; // tok-wasm translator frame sizing
    var ctrls = [{
      op: "block", params: [], results: funcType.results,
      height: 0, unreachable: false, startPc: -1,
      branch: { ret: true, arity: funcType.results.length }
    }];
    function ctrl() { return ctrls[ctrls.length - 1]; }
    function push(t) {
      stack.push(t);
      if (stack.length > maxDepth) maxDepth = stack.length;
    }
    function popExpect(expected) {
      var c = ctrl();
      if (stack.length === c.height) {
        if (c.unreachable) return UNKNOWN;
        compileFail("type mismatch: stack underflow");
      }
      var actual = stack.pop();
      if (actual === UNKNOWN) return expected;
      if (expected === UNKNOWN) return actual;
      if (actual !== expected)
        compileFail("type mismatch: expected " + expected +
          ", got " + actual);
      return actual;
    }
    function popAny() { return popExpect(UNKNOWN); }
    function peekTypes(types) {
      var c = ctrl();
      for (var k = 0; k < types.length; k++) {
        var idx = stack.length - types.length + k;
        if (idx < c.height) {
          if (c.unreachable) continue;
          compileFail("type mismatch: stack underflow");
        }
        var actual = stack[idx];
        if (actual !== UNKNOWN && actual !== types[k])
          compileFail("type mismatch: expected " + types[k] +
            ", got " + actual);
      }
    }
    function labelTypes(c) {
      return c.op === "loop" ? c.params : c.results;
    }
    function ctrlAt(depth) {
      if (depth >= ctrls.length)
        compileFail("label index out of range");
      return ctrls[ctrls.length - 1 - depth];
    }
    function setUnreachable() {
      var c = ctrl();
      stack.length = c.height;
      c.unreachable = true;
    }
    function emit(op, a, b) {
      instrs.push([op, a, b]);
      if (instrs.length > 5000000)
        compileFail("function too large");
      return instrs.length - 1;
    }
    function popParams(types) {
      for (var k = types.length - 1; k >= 0; k--)
        popExpect(types[k]);
    }
    function pushAll(types) {
      types.forEach(push);
    }
    function memAt(idx) {
      if (idx >= ctx.memories.length)
        compileFail("memory index out of range");
    }
    function tableAt(idx) {
      if (idx >= ctx.tables.length)
        compileFail("table index out of range");
      return ctx.tables[idx];
    }
    function readMemarg(accessBytes) {
      var align = r.u32();
      var memIdx = 0;
      if (align & 0x40) {
        memIdx = r.u32();
        align &= ~0x40;
      }
      var offset = Number(r.uleb(10));
      var maxAlign = accessBytes === 1 ? 0 :
        accessBytes === 2 ? 1 : accessBytes === 4 ? 2 : 3;
      if (align > maxAlign)
        compileFail("alignment must not be larger than natural");
      memAt(memIdx);
      return { offset: offset, memIdx: memIdx };
    }

    for (;;) {
      if (r.pos >= r.end)
        compileFail("function body missing end");
      var op = r.byte();
      var pc = instrs.length;
      if (NUMERIC_SIG[op]) {
        var sig = NUMERIC_SIG[op];
        popParams(sig[0]);
        push(sig[1]);
        emit(op);
        continue;
      }
      if (LOAD_SIG[op]) {
        var lm = readMemarg(LOAD_SIG[op][1]);
        popExpect("i32");
        push(LOAD_SIG[op][0]);
        emit(op, lm.offset, lm.memIdx);
        continue;
      }
      if (STORE_SIG[op]) {
        var sm = readMemarg(STORE_SIG[op][1]);
        popExpect(STORE_SIG[op][0]);
        popExpect("i32");
        emit(op, sm.offset, sm.memIdx);
        continue;
      }
      switch (op) {
        case 0x00: emit(op); setUnreachable(); break;
        case 0x01: emit(op); break;
        case 0x02: case 0x03: case 0x04: case 0x1f: {
          var bt = readBlockType(r, ctx.types);
          var catches = null;
          if (op === 0x1f) {
            var nc = r.u32();
            catches = [];
            for (i = 0; i < nc; i++) {
              var ckind = r.byte();
              if (ckind > 3) compileFail("invalid catch kind");
              var ctag = (ckind < 2) ? r.u32() : null;
              var cdepth = r.u32();
              catches.push({ kind: ckind, tagIdx: ctag,
                             depth: cdepth });
            }
          }
          if (op === 0x04) popExpect("i32");
          popParams(bt.params);
          var blockArg = { elseTo: -1, endTo: -1,
                           catches: catches, endPc: -1,
                           params: bt.params.length,
                           results: bt.results.length };
          var newCtrl = {
            op: op === 0x03 ? "loop" : op === 0x04 ? "if" :
                "block",
            params: bt.params, results: bt.results,
            height: stack.length, unreachable: false,
            startPc: pc, arg: blockArg, elseSeen: false,
            branch: null
          };
          newCtrl.branch = {
            ret: false, kind: op === 0x03 ? 1 : 0,
            to: op === 0x03 ? pc + 1 : -1,
            height: newCtrl.height,
            arity: op === 0x03 ? bt.params.length
                               : bt.results.length
          };
          ctrls.push(newCtrl);
          pushAll(bt.params);
          if (catches) {
            catches.forEach(function (c) {
              var payload;
              if (c.kind < 2) {
                if (c.tagIdx >= ctx.tags.length)
                  compileFail("tag index out of range");
                payload = ctx.tags[c.tagIdx].type.params.slice();
                if (c.kind === 1) payload.push("exnref");
              } else {
                payload = c.kind === 3 ? ["exnref"] : [];
              }
              // Catch label depths count enclosing labels
              // only: the try_table itself is not a catch
              // target (depth 0 = innermost enclosing block).
              var target = ctrlAt(c.depth + 1);
              var lt2 = labelTypes(target);
              if (lt2.length !== payload.length ||
                  lt2.some(function (t, k) {
                    return t !== payload[k];
                  }))
                compileFail("catch label type mismatch");
              c.branch = target.branch;
              c.payload = payload.length;
            });
          }
          emit(op, blockArg);
          break;
        }
        case 0x05: { // else
          var ec = ctrl();
          if (ec.op !== "if" || ec.elseSeen)
            compileFail("else without matching if");
          popParams(ec.results);
          if (stack.length !== ec.height)
            compileFail("type mismatch at else");
          ec.elseSeen = true;
          ec.unreachable = false;
          ec.arg.elseTo = pc + 1;
          pushAll(ec.params);
          emit(op, ec.arg);
          break;
        }
        case 0x0b: { // end
          var xc = ctrl();
          if (xc.op === "if" && !xc.elseSeen &&
              (xc.params.length !== xc.results.length ||
               xc.params.some(function (t, k) {
                 return t !== xc.results[k];
               })))
            compileFail("if without else must have matching " +
              "param/result types");
          popParams(xc.results);
          if (stack.length !== xc.height)
            compileFail("type mismatch at end");
          ctrls.pop();
          if (xc.arg) {
            xc.arg.endPc = pc;
            xc.arg.endTo = pc + 1;
            if (xc.op !== "loop") xc.branch.to = pc + 1;
          }
          emit(op);
          if (ctrls.length === 0) {
            if (r.pos !== r.end)
              compileFail("trailing bytes in function body");
            return { locals: locals, instrs: instrs,
                     type: funcType, maxDepth: maxDepth };
          }
          pushAll(xc.results);
          break;
        }
        case 0x0c: { // br
          var bd = r.u32();
          var bc = ctrlAt(bd);
          peekTypes(labelTypes(bc));
          emit(op, bc.branch);
          setUnreachable();
          break;
        }
        case 0x0d: { // br_if
          var bid = r.u32();
          var bic = ctrlAt(bid);
          popExpect("i32");
          peekTypes(labelTypes(bic));
          emit(op, bic.branch);
          break;
        }
        case 0x0e: { // br_table
          var nt = r.u32();
          var depths = [];
          for (i = 0; i < nt; i++) depths.push(r.u32());
          var defDepth = r.u32();
          popExpect("i32");
          var defCtrl = ctrlAt(defDepth);
          var arity = labelTypes(defCtrl).length;
          peekTypes(labelTypes(defCtrl));
          var targets = depths.map(function (d) {
            var tc = ctrlAt(d);
            if (labelTypes(tc).length !== arity)
              compileFail("br_table arity mismatch");
            peekTypes(labelTypes(tc));
            return tc.branch;
          });
          emit(op, { targets: targets,
                     def: defCtrl.branch });
          setUnreachable();
          break;
        }
        case 0x0f: // return
          peekTypes(funcType.results);
          emit(op);
          setUnreachable();
          break;
        case 0x10: case 0x12: { // call / return_call
          var fidx = r.u32();
          if (fidx >= ctx.funcs.length)
            compileFail("function index out of range");
          var ft = ctx.funcs[fidx].type;
          if (op === 0x12 &&
              (ft.results.length !== funcType.results.length ||
               ft.results.some(function (t, k) {
                 return t !== funcType.results[k];
               })))
            compileFail("return_call result type mismatch");
          popParams(ft.params);
          emit(op, fidx);
          if (op === 0x12) setUnreachable();
          else pushAll(ft.results);
          break;
        }
        case 0x11: case 0x13: { // call_indirect / return_
          var tidx = r.u32();
          var tabIdx = r.u32();
          if (tidx >= ctx.types.length)
            compileFail("type index out of range");
          var tab = tableAt(tabIdx);
          if (tab.elemType !== "funcref")
            compileFail("call_indirect table must be funcref");
          var ct = ctx.types[tidx];
          if (op === 0x13 &&
              (ct.results.length !== funcType.results.length ||
               ct.results.some(function (t, k) {
                 return t !== funcType.results[k];
               })))
            compileFail("return_call_indirect result mismatch");
          popExpect("i32");
          popParams(ct.params);
          emit(op, tidx, tabIdx);
          if (op === 0x13) setUnreachable();
          else pushAll(ct.results);
          break;
        }
        case 0x08: { // throw
          var tagIdx = r.u32();
          if (tagIdx >= ctx.tags.length)
            compileFail("tag index out of range");
          popParams(ctx.tags[tagIdx].type.params);
          emit(op, tagIdx);
          setUnreachable();
          break;
        }
        case 0x0a: // throw_ref
          popExpect("exnref");
          emit(op);
          setUnreachable();
          break;
        case 0x1a: popAny(); emit(op); break;
        case 0x1b: { // select (untyped)
          popExpect("i32");
          var t1 = popAny();
          var t2 = popAny();
          if (t1 !== UNKNOWN && t2 !== UNKNOWN && t1 !== t2)
            compileFail("select operand type mismatch");
          var st = t1 !== UNKNOWN ? t1 : t2;
          if (st !== UNKNOWN && isRefType(st))
            compileFail("untyped select on reference type");
          push(st);
          emit(op, st === UNKNOWN ? "i32" : st);
          break;
        }
        case 0x1c: { // select (typed)
          var nsel = r.u32();
          if (nsel !== 1)
            compileFail("typed select needs exactly one type");
          var selType = readValType(r);
          popExpect("i32");
          popExpect(selType);
          popExpect(selType);
          push(selType);
          emit(op, selType);
          break;
        }
        case 0x20: case 0x21: case 0x22: {
          var lidx = r.u32();
          if (lidx >= locals.length)
            compileFail("local index out of range");
          if (op === 0x20) push(locals[lidx]);
          else if (op === 0x21) popExpect(locals[lidx]);
          else { popExpect(locals[lidx]); push(locals[lidx]); }
          emit(op, lidx);
          break;
        }
        case 0x23: case 0x24: {
          var gidx = r.u32();
          if (gidx >= ctx.globals.length)
            compileFail("global index out of range");
          var gt2 = ctx.globals[gidx];
          if (op === 0x23) push(gt2.type);
          else {
            if (!gt2.mutable)
              compileFail("global is immutable");
            popExpect(gt2.type);
          }
          emit(op, gidx);
          break;
        }
        case 0x25: case 0x26: {
          var tbidx = r.u32();
          var tb = tableAt(tbidx);
          if (op === 0x25) {
            popExpect("i32"); push(tb.elemType);
          } else {
            popExpect(tb.elemType); popExpect("i32");
          }
          emit(op, tbidx);
          break;
        }
        case 0x3f: case 0x40: {
          var midx = r.u32();
          memAt(midx);
          if (op === 0x40) popExpect("i32");
          push("i32");
          emit(op, midx);
          break;
        }
        case 0x41:
          push("i32");
          emit(op, Number(BigInt.asIntN(32, r.sleb(32))));
          break;
        case 0x42:
          push("i64");
          emit(op, r.sleb(64));
          break;
        case 0x43: {
          var fb = r.bytes(4);
          for (i = 0; i < 4; i++)
            scratchView().setUint8(i, fb[i]);
          push("f32");
          emit(op, scratchView().getFloat32(0, true));
          break;
        }
        case 0x44: {
          var db = r.bytes(8);
          for (i = 0; i < 8; i++)
            scratchView().setUint8(i, db[i]);
          push("f64");
          emit(op, scratchView().getFloat64(0, true));
          break;
        }
        case 0xd0: {
          var ht = Number(r.sleb(33));
          var rt = ht === -16 ? "funcref" :
                   ht === -17 ? "externref" :
                   ht === -23 ? "exnref" : null;
          if (!rt)
            compileFail("unsupported ref.null heap type");
          push(rt);
          emit(op, rt);
          break;
        }
        case 0xd1: {
          var popped = popAny();
          if (popped !== UNKNOWN && !isRefType(popped))
            compileFail("ref.is_null on non-reference");
          push("i32");
          emit(op);
          break;
        }
        case 0xd2: {
          var rf = r.u32();
          if (rf >= ctx.funcs.length)
            compileFail("ref.func index out of range");
          if (!ctx.declared[rf])
            compileFail("ref.func of undeclared function");
          push("funcref");
          emit(op, rf);
          break;
        }
        case 0xfc: {
          var sub = r.u32();
          validateMisc(mod, ctx, r, sub, {
            popExpect: popExpect, push: push, emit: emit,
            memAt: memAt, tableAt: tableAt
          });
          break;
        }
        case 0xfb:
          compileFail("GC instructions are not supported");
          break;
        case 0xfd:
          compileFail("SIMD instructions are not supported");
          break;
        case 0xfe:
          compileFail("atomic/thread instructions are " +
            "not supported");
          break;
        case 0x06: case 0x07: case 0x09: case 0x18:
        case 0x19:
          compileFail("legacy exception-handling opcodes " +
            "are not supported (use try_table)");
          break;
        case 0x14: case 0x15:
          compileFail("function-references call_ref is " +
            "not supported");
          break;
        default:
          compileFail("invalid opcode 0x" + op.toString(16));
      }
    }
  }

  function validateMisc(mod, ctx, r, sub, h) {
    var a, b;
    if (sub <= 7) { // trunc_sat
      h.popExpect(TRUNC_SAT_SIG[sub][0]);
      h.push(TRUNC_SAT_SIG[sub][1]);
      h.emit(0x100 + sub);
      return;
    }
    switch (sub) {
      case 8: // memory.init dataidx memidx
        a = r.u32(); b = r.u32();
        if (mod.dataCount === null)
          compileFail("memory.init requires a data count section");
        if (a >= mod.dataCount)
          compileFail("data segment index out of range");
        h.memAt(b);
        h.popExpect("i32"); h.popExpect("i32");
        h.popExpect("i32");
        h.emit(0x108, a, b);
        break;
      case 9: // data.drop
        a = r.u32();
        if (mod.dataCount === null)
          compileFail("data.drop requires a data count section");
        if (a >= mod.dataCount)
          compileFail("data segment index out of range");
        h.emit(0x109, a);
        break;
      case 10: // memory.copy dstmem srcmem
        a = r.u32(); b = r.u32();
        h.memAt(a); h.memAt(b);
        h.popExpect("i32"); h.popExpect("i32");
        h.popExpect("i32");
        h.emit(0x10a, a, b);
        break;
      case 11: // memory.fill memidx
        a = r.u32(); h.memAt(a);
        h.popExpect("i32"); h.popExpect("i32");
        h.popExpect("i32");
        h.emit(0x10b, a);
        break;
      case 12: // table.init elemidx tableidx
        a = r.u32(); b = r.u32();
        if (a >= mod.elems.length)
          compileFail("element segment index out of range");
        if (mod.elems[a].elemType !== h.tableAt(b).elemType)
          compileFail("table.init element type mismatch");
        h.popExpect("i32"); h.popExpect("i32");
        h.popExpect("i32");
        h.emit(0x10c, a, b);
        break;
      case 13: // elem.drop
        a = r.u32();
        if (a >= mod.elems.length)
          compileFail("element segment index out of range");
        h.emit(0x10d, a);
        break;
      case 14: // table.copy dst src
        a = r.u32(); b = r.u32();
        if (h.tableAt(a).elemType !== h.tableAt(b).elemType)
          compileFail("table.copy element type mismatch");
        h.popExpect("i32"); h.popExpect("i32");
        h.popExpect("i32");
        h.emit(0x10e, a, b);
        break;
      case 15: // table.grow
        a = r.u32();
        h.popExpect("i32");
        h.popExpect(h.tableAt(a).elemType);
        h.push("i32");
        h.emit(0x10f, a);
        break;
      case 16: // table.size
        a = r.u32(); h.tableAt(a);
        h.push("i32");
        h.emit(0x110, a);
        break;
      case 17: // table.fill
        a = r.u32();
        h.popExpect("i32");
        h.popExpect(h.tableAt(a).elemType);
        h.popExpect("i32");
        h.emit(0x111, a);
        break;
      default:
        compileFail("invalid misc opcode " + sub);
    }
  }

  // ---------- interpreter ----------
  var wasmDepth = 0;
  var MAX_DEPTH = 4096;

  function i64(x) { return BigInt.asIntN(64, x); }
  function u64(x) { return BigInt.asUintN(64, x); }

  function invokeRecord(record, args) {
    var rec = record, a = args;
    for (;;) {
      try {
        // Assign-then-return: tok-js loses exceptions
        // from `return f()` inside try-in-loop (RT3).
        var out = invokeOnce(rec, a);
        return out;
      } catch (e) {
        if (e && e.__wasmReturnCall) {
          rec = e.record; a = e.args;
          continue;
        }
        throw e;
      }
    }
  }
  function invokeOnce(record, args) {
    if (record.importFn) {
      var params = record.type.params;
      var jsArgs = [];
      for (var i = 0; i < params.length; i++)
        jsArgs.push(toJsValue(args[i], params[i]));
      var result;
      try {
        result = record.importFn.apply(undefined, jsArgs);
      } catch (e) {
        // Sentinel: JS-thrown values (any type) are
        // catchable in wasm via JSTag / catch_all; other
        // host errors (conversion TypeErrors, traps) are
        // not. Unwrapped at the JS boundary (funcJs/start).
        throw { __jsThrown: true, value: e };
      }
      var results = record.type.results;
      if (results.length === 0) return [];
      if (results.length === 1)
        return [toWasmValue(result, results[0])];
      if (!Array.isArray(result))
        throw new TypeError("imported function must return " +
          "an array for multi-value results");
      return results.map(function (t, k) {
        return toWasmValue(result[k], t);
      });
    }
    if (record.instance && record.instance.nat)
      return wjNativeInvoke(record.instance, record, args);
    if (wasmDepth >= MAX_DEPTH)
      trap("call stack exhausted");
    wasmDepth++;
    var result;
    try {
      result = runFrame(record.instance,
        record.instance.module.funcs[record.index], args);
    } catch (e) {
      // No finally: tok-js skips finally after a
      // catch-rethrow (RT3), which leaked the depth count.
      wasmDepth--;
      if (e instanceof RangeError &&
          !(e && e.__wasmReturnCall))
        trap("call stack exhausted");
      throw e;
    }
    wasmDepth--;
    return result;
  }

  function invokeFromJs(record, args) {
    try {
      var out = invokeRecord(record, args);
      return out;
    } catch (e) {
      if (e && e.__jsThrown) throw e.value;
      throw e;
    }
  }
  function funcJs(record) {
    if (record.js) return record.js;
    var type = record.type;
    var fn = function () {
      var args = [];
      for (var i = 0; i < type.params.length; i++)
        args.push(toWasmValue(arguments[i], type.params[i]));
      var results = invokeFromJs(record, args);
      if (type.results.length === 0) return undefined;
      if (type.results.length === 1)
        return toJsValue(results[0], type.results[0]);
      return results.map(function (v, k) {
        return toJsValue(v, type.results[k]);
      });
    };
    defLen(fn, type.params.length);
    try {
      // Node/Bun name exported functions by their
      // function index ("0", "1", ...).
      Object.defineProperty(fn, "name", {
        value: record.funcIdx === undefined
          ? "" : String(record.funcIdx)
      });
    } catch (e) {}
    funcBrand.set(fn, record);
    record.js = fn;
    return fn;
  }

  function doBranch(stack, branch) {
    var vals = stack.splice(stack.length - branch.arity,
                            branch.arity);
    stack.length = branch.height;
    for (var i = 0; i < vals.length; i++) stack.push(vals[i]);
    return branch.to;
  }

  function runFrame(inst, funcDef, args) {
    var locals = args;
    if (args.length !== funcDef.locals.length) {
      locals = args.slice();
      for (var li = args.length; li < funcDef.locals.length; li++)
        locals.push(defaultValue(funcDef.locals[li]));
    }
    var stack = [];
    var instrs = funcDef.instrs;
    var handlers = [];
    var pc = 0;
    for (;;) {
      try {
        while (pc < instrs.length) {
          var ins = instrs[pc];
          var op = ins[0];
          // Hot-path inlines (interpreter-of-interpreter
          // speed matters: fib-style recursion).
          if (op === 0x20) {
            stack.push(locals[ins[1]]); pc++; continue;
          }
          if (op === 0x6a) {
            var hb = stack.pop();
            stack.push((stack.pop() + hb) | 0); pc++; continue;
          }
          if (op === 0x6b) {
            var hb2 = stack.pop();
            stack.push((stack.pop() - hb2) | 0); pc++; continue;
          }
          if (op === 0x48) {
            var hb3 = stack.pop();
            stack.push(stack.pop() < hb3 ? 1 : 0); pc++; continue;
          }
          if (op === 0x45) {
            stack.push(stack.pop() === 0 ? 1 : 0); pc++; continue;
          }
          if (op >= 0x45 && op <= 0xc4) {
            execNumeric(op, stack);
            pc++;
            continue;
          }
          switch (op) {
            case 0x00: trap("unreachable"); break;
            case 0x01: case 0x02: case 0x03: pc++; break;
            case 0x04: // if
              pc = stack.pop() !== 0 ? pc + 1 :
                (ins[1].elseTo >= 0 ? ins[1].elseTo
                                    : ins[1].endTo);
              break;
            case 0x05: pc = ins[1].endTo; break; // else
            case 0x0b: pc++; break; // end
            case 0x1f: { // try_table
              handlers = handlers.filter(function (h) {
                return h.start < pc && pc <= h.end;
              });
              handlers.push({ start: pc, end: ins[1].endPc,
                              catches: ins[1].catches });
              pc++;
              break;
            }
            case 0x0c: // br
              if (ins[1].ret)
                return stack.splice(
                  stack.length - ins[1].arity, ins[1].arity);
              pc = doBranch(stack, ins[1]);
              break;
            case 0x0d: // br_if
              if (stack.pop() !== 0) {
                if (ins[1].ret)
                  return stack.splice(
                    stack.length - ins[1].arity, ins[1].arity);
                pc = doBranch(stack, ins[1]);
              } else pc++;
              break;
            case 0x0e: { // br_table
              var idx = stack.pop() >>> 0;
              var target = idx < ins[1].targets.length
                ? ins[1].targets[idx] : ins[1].def;
              if (target.ret)
                return stack.splice(
                  stack.length - target.arity, target.arity);
              pc = doBranch(stack, target);
              break;
            }
            case 0x0f: // return
              return stack.splice(
                stack.length - funcDef.type.results.length,
                funcDef.type.results.length);
            case 0x10: case 0x12: { // call / return_call
              var rec = inst.funcs[ins[1]];
              var cn = rec.type.params.length;
              var cargs = new Array(cn);
              for (var cj = cn - 1; cj >= 0; cj--)
                cargs[cj] = stack.pop();
              if (op === 0x12)
                throw { __wasmReturnCall: true, record: rec,
                        args: cargs };
              var cres = invokeRecord(rec, cargs);
              for (var ci = 0; ci < cres.length; ci++)
                stack.push(cres[ci]);
              pc++;
              break;
            }
            case 0x11: case 0x13: { // call_indirect
              var elemIdx = stack.pop() >>> 0;
              var table = tableBrand.get(inst.tables[ins[2]]);
              if (elemIdx >= table.elements.length)
                trap("undefined element");
              var elem = table.elements[elemIdx];
              if (elem === null || elem === undefined)
                trap("uninitialized element");
              var want = inst.module.types[ins[1]];
              if (!sameType(elem.type, want))
                trap("indirect call type mismatch");
              var iargs = new Array(want.params.length);
              for (var ij = want.params.length - 1; ij >= 0; ij--)
                iargs[ij] = stack.pop();
              if (op === 0x13)
                throw { __wasmReturnCall: true, record: elem,
                        args: iargs };
              var ires = invokeRecord(elem, iargs);
              for (var ii = 0; ii < ires.length; ii++)
                stack.push(ires[ii]);
              pc++;
              break;
            }
            case 0x08: { // throw
              var tagObj = inst.tags[ins[1]];
              var targs = stack.splice(
                stack.length -
                  tagBrand.get(tagObj).params.length,
                tagBrand.get(tagObj).params.length);
              throw makeException(tagObj, targs);
            }
            case 0x0a: { // throw_ref
              var ex = stack.pop();
              if (ex === null || ex === undefined)
                trap("throw_ref of null exception");
              var eb = exceptionBrand.get(ex);
              if (eb && eb.tag === JSTagObj)
                throw { __jsThrown: true, value: eb.args[0] };
              throw ex;
            }
            case 0x1a: stack.pop(); pc++; break;
            case 0x1b: case 0x1c: {
              var cond = stack.pop();
              var v2 = stack.pop();
              var v1 = stack.pop();
              stack.push(cond !== 0 ? v1 : v2);
              pc++;
              break;
            }
            case 0x20: stack.push(locals[ins[1]]); pc++; break;
            case 0x21: locals[ins[1]] = stack.pop(); pc++; break;
            case 0x22:
              locals[ins[1]] = stack[stack.length - 1];
              pc++;
              break;
            case 0x23:
              stack.push(globalBrand.get(
                inst.globals[ins[1]]).value);
              pc++;
              break;
            case 0x24:
              globalBrand.get(inst.globals[ins[1]]).value =
                stack.pop();
              pc++;
              break;
            case 0x25: { // table.get
              var tg = tableBrand.get(inst.tables[ins[1]]);
              var tgi = stack.pop() >>> 0;
              if (tgi >= tg.elements.length)
                trap("undefined element");
              stack.push(tg.elements[tgi]);
              pc++;
              break;
            }
            case 0x26: { // table.set
              var ts = tableBrand.get(inst.tables[ins[1]]);
              var tsv = stack.pop();
              var tsi = stack.pop() >>> 0;
              if (tsi >= ts.elements.length)
                trap("undefined element");
              ts.elements[tsi] = tsv;
              pc++;
              break;
            }
            case 0x3f: // memory.size
              stack.push(memoryBrand.get(
                inst.memories[ins[1]]).bytes.length / 65536);
              pc++;
              break;
            case 0x40: { // memory.grow
              var mb = memoryBrand.get(inst.memories[ins[1]]);
              stack.push(growMemory(mb, stack.pop() >>> 0,
                                    false));
              pc++;
              break;
            }
            case 0x41: case 0x42: case 0x43: case 0x44:
              stack.push(ins[1]); pc++; break;
            case 0xd0: stack.push(null); pc++; break;
            case 0xd1:
              stack.push(stack.pop() === null ? 1 : 0);
              pc++;
              break;
            case 0xd2:
              stack.push(inst.funcs[ins[1]]); pc++; break;
            default:
              if (LOAD_SIG[op]) {
                execLoad(inst, op, ins, stack); pc++;
              } else if (STORE_SIG[op]) {
                execStore(inst, op, ins, stack); pc++;
              } else if (op >= 0x100) {
                execMisc(inst, op, ins, stack); pc++;
              } else {
                trap("unimplemented opcode 0x" +
                  op.toString(16));
              }
          }
        }
        return stack.splice(
          stack.length - funcDef.type.results.length,
          funcDef.type.results.length);
      } catch (e) {
        if (e && e.__wasmReturnCall) throw e;
        var handled = handleException(inst, handlers, pc,
                                      e, stack);
        if (!handled) throw e;
        if (handled.ret) return handled.values;
        pc = handled.pc;
        handlers = handled.handlers;
      }
    }
  }

  function sameType(a, b) {
    return a.params.length === b.params.length &&
      a.results.length === b.results.length &&
      a.params.every(function (t, i) {
        return t === b.params[i];
      }) &&
      a.results.every(function (t, i) {
        return t === b.results[i];
      });
  }

  // Find a try_table handler in this frame for exception e
  // thrown at pc. Returns {pc, handlers} or {ret, values}
  // or null (propagate to caller).
  function handleException(inst, handlers, pc, e, stack) {
    if (e && e.__wasmTrap) return null;
    var eb = (e && typeof e === "object")
      ? exceptionBrand.get(e) : undefined;
    var isJs = !!(e && e.__jsThrown);
    if (!eb && !isJs) return null;
    for (var hi = handlers.length - 1; hi >= 0; hi--) {
      var h = handlers[hi];
      if (pc < h.start || pc > h.end) continue;
      for (var ci = 0; ci < h.catches.length; ci++) {
        var c = h.catches[ci];
        var payload = null;
        if (c.kind < 2) {
          var tagObj = inst.tags[c.tagIdx];
          if (eb && eb.tag === tagObj) {
            payload = eb.args.slice();
            if (c.kind === 1) payload.push(e);
          } else if (isJs && tagObj === JSTagObj) {
            payload = [e.value];
            if (c.kind === 1)
              payload.push(makeException(JSTagObj, [e.value]));
          }
        } else if (c.kind === 2) {
          payload = [];
        } else {
          payload = [eb ? e
                        : makeException(JSTagObj, [e.value])];
        }
        if (payload === null) continue;
        var branch = c.branch;
        if (branch.ret)
          return { ret: true, values: payload };
        stack.length = branch.height;
        payload.forEach(function (v) { stack.push(v); });
        return { pc: branch.to,
                 handlers: handlers.slice(0, hi) };
      }
    }
    return null;
  }

  // ---------- numeric execution ----------
  function clz32(x) { return Math.clz32(x >>> 0); }
  function ctz32(x) {
    x = x >>> 0;
    if (x === 0) return 32;
    var n = 0;
    while ((x & 1) === 0) { x >>>= 1; n++; }
    return n;
  }
  function popcnt32(x) {
    x = x >>> 0;
    x = x - ((x >> 1) & 0x55555555);
    x = (x & 0x33333333) + ((x >> 2) & 0x33333333);
    return (((x + (x >> 4)) & 0x0f0f0f0f) * 0x01010101) >> 24;
  }
  function clz64(x) {
    x = u64(x);
    if (x === 0n) return 64n;
    var hi = Number(x >> 32n);
    return BigInt(hi !== 0 ? Math.clz32(hi)
                           : 32 + Math.clz32(Number(x)));
  }
  function ctz64(x) {
    x = u64(x);
    if (x === 0n) return 64n;
    var lo = Number(x & 0xffffffffn);
    return BigInt(lo !== 0 ? ctz32(lo)
                           : 32 + ctz32(Number(x >> 32n)));
  }
  function popcnt64(x) {
    x = u64(x);
    return BigInt(popcnt32(Number(x & 0xffffffffn)) +
                  popcnt32(Number(x >> 32n)));
  }
  function floatMin(a, b) {
    if (a !== a || b !== b) return NaN;
    if (a === b) return (a === 0 && 1 / a < 0) ||
      (b === 0 && 1 / b < 0) ? -0 : a;
    return a < b ? a : b;
  }
  function floatMax(a, b) {
    if (a !== a || b !== b) return NaN;
    if (a === b) return (a === 0 && 1 / a > 0) ||
      (b === 0 && 1 / b > 0) ? 0 : a;
    return a > b ? a : b;
  }
  function nearestEven(x) {
    if (!isFinite(x) || x === 0) return x;
    var f = Math.floor(x);
    var diff = x - f;
    var out;
    if (diff < 0.5) out = f;
    else if (diff > 0.5) out = f + 1;
    else out = f % 2 === 0 ? f : f + 1;
    return out === 0 && x < 0 ? -0 : out;
  }
  function truncToInt(x, bits, signed, saturate) {
    if (x !== x) {
      if (saturate) return bits === 32 ? 0 : 0n;
      trap("invalid conversion to integer");
    }
    var t = Math.trunc(x);
    if (bits === 32) {
      var lo = signed ? -2147483648 : 0;
      var hi = signed ? 2147483647 : 4294967295;
      // Bounds are on the truncated value; -0.9 truncates
      // to -0 which is in range for unsigned.
      if (t < lo || t > hi) {
        if (!saturate) trap("integer overflow");
        t = t < lo ? lo : hi;
      }
      return t | 0;
    }
    var blo = signed ? -(1n << 63n) : 0n;
    var bhi = signed ? (1n << 63n) - 1n : (1n << 64n) - 1n;
    // Compare in float space first (BigInt(Infinity) throws).
    var flo = signed ? -9223372036854775808 : 0;
    var fhi = 18446744073709551616; // 2^64
    if (signed) fhi = 9223372036854775808; // 2^63
    if (t < flo || t >= fhi) {
      if (!saturate) trap("integer overflow");
      return t < flo ? blo : i64(bhi);
    }
    return i64(BigInt(t));
  }

  function execNumeric(op, stack) {
    var a, b;
    // Binary ops pop b then a; unary pop a.
    switch (op) {
      // i32 comparisons / unary
      case 0x45: stack.push(stack.pop() === 0 ? 1 : 0); return;
      case 0x67: stack.push(clz32(stack.pop())); return;
      case 0x68: stack.push(ctz32(stack.pop())); return;
      case 0x69: stack.push(popcnt32(stack.pop())); return;
      case 0x50: stack.push(stack.pop() === 0n ? 1 : 0); return;
      case 0x79: stack.push(clz64(stack.pop())); return;
      case 0x7a: stack.push(ctz64(stack.pop())); return;
      case 0x7b: stack.push(popcnt64(stack.pop())); return;
      // float unary
      case 0x8b: stack.push(fround(Math.abs(stack.pop()))); return;
      case 0x8c: stack.push(fround(-stack.pop())); return;
      case 0x8d: stack.push(fround(Math.ceil(stack.pop()))); return;
      case 0x8e: stack.push(fround(Math.floor(stack.pop()))); return;
      case 0x8f: stack.push(fround(Math.trunc(stack.pop()))); return;
      case 0x90: stack.push(fround(nearestEven(stack.pop()))); return;
      case 0x91: stack.push(fround(Math.sqrt(stack.pop()))); return;
      case 0x99: stack.push(Math.abs(stack.pop())); return;
      case 0x9a: stack.push(-stack.pop()); return;
      case 0x9b: stack.push(Math.ceil(stack.pop())); return;
      case 0x9c: stack.push(Math.floor(stack.pop())); return;
      case 0x9d: stack.push(Math.trunc(stack.pop())); return;
      case 0x9e: stack.push(nearestEven(stack.pop())); return;
      case 0x9f: stack.push(Math.sqrt(stack.pop())); return;
      // conversions
      case 0xa7: stack.push(Number(BigInt.asIntN(32, stack.pop()))); return;
      case 0xa8: case 0xaa:
        stack.push(truncToInt(stack.pop(), 32, true, false)); return;
      case 0xa9: case 0xab:
        stack.push(truncToInt(stack.pop(), 32, false, false)); return;
      case 0xac: stack.push(BigInt(stack.pop() | 0)); return;
      case 0xad: stack.push(BigInt(stack.pop() >>> 0)); return;
      case 0xae: case 0xb0:
        stack.push(truncToInt(stack.pop(), 64, true, false)); return;
      case 0xaf: case 0xb1:
        stack.push(truncToInt(stack.pop(), 64, false, false)); return;
      case 0xb2: stack.push(fround(stack.pop() | 0)); return;
      case 0xb3: stack.push(fround(stack.pop() >>> 0)); return;
      case 0xb4: stack.push(fround(Number(stack.pop()))); return;
      case 0xb5: stack.push(fround(Number(u64(stack.pop())))); return;
      case 0xb6: stack.push(fround(stack.pop())); return;
      case 0xb7: stack.push(stack.pop() | 0); return;
      case 0xb8: stack.push(stack.pop() >>> 0); return;
      case 0xb9: stack.push(Number(stack.pop())); return;
      case 0xba: stack.push(Number(u64(stack.pop()))); return;
      case 0xbb: stack.push(stack.pop()); return;
      case 0xbc: stack.push(f32Bits(stack.pop())); return;
      case 0xbd: stack.push(f64Bits(stack.pop())); return;
      case 0xbe: stack.push(bitsF32(stack.pop())); return;
      case 0xbf: stack.push(bitsF64(stack.pop())); return;
      case 0xc0: a = stack.pop(); stack.push((a << 24) >> 24); return;
      case 0xc1: a = stack.pop(); stack.push((a << 16) >> 16); return;
      case 0xc2: stack.push(i64(BigInt.asIntN(8, stack.pop()))); return;
      case 0xc3: stack.push(i64(BigInt.asIntN(16, stack.pop()))); return;
      case 0xc4: stack.push(i64(BigInt.asIntN(32, stack.pop()))); return;
    }
    b = stack.pop(); a = stack.pop();
    switch (op) {
      // i32 comparisons
      case 0x46: stack.push(a === b ? 1 : 0); return;
      case 0x47: stack.push(a !== b ? 1 : 0); return;
      case 0x48: stack.push(a < b ? 1 : 0); return;
      case 0x49: stack.push((a >>> 0) < (b >>> 0) ? 1 : 0); return;
      case 0x4a: stack.push(a > b ? 1 : 0); return;
      case 0x4b: stack.push((a >>> 0) > (b >>> 0) ? 1 : 0); return;
      case 0x4c: stack.push(a <= b ? 1 : 0); return;
      case 0x4d: stack.push((a >>> 0) <= (b >>> 0) ? 1 : 0); return;
      case 0x4e: stack.push(a >= b ? 1 : 0); return;
      case 0x4f: stack.push((a >>> 0) >= (b >>> 0) ? 1 : 0); return;
      // i64 comparisons
      case 0x51: stack.push(a === b ? 1 : 0); return;
      case 0x52: stack.push(a !== b ? 1 : 0); return;
      case 0x53: stack.push(a < b ? 1 : 0); return;
      case 0x54: stack.push(u64(a) < u64(b) ? 1 : 0); return;
      case 0x55: stack.push(a > b ? 1 : 0); return;
      case 0x56: stack.push(u64(a) > u64(b) ? 1 : 0); return;
      case 0x57: stack.push(a <= b ? 1 : 0); return;
      case 0x58: stack.push(u64(a) <= u64(b) ? 1 : 0); return;
      case 0x59: stack.push(a >= b ? 1 : 0); return;
      case 0x5a: stack.push(u64(a) >= u64(b) ? 1 : 0); return;
      // float comparisons (f32/f64 share JS semantics)
      case 0x5b: case 0x61: stack.push(a === b ? 1 : 0); return;
      case 0x5c: case 0x62: stack.push(a !== b ? 1 : 0); return;
      case 0x5d: case 0x63: stack.push(a < b ? 1 : 0); return;
      case 0x5e: case 0x64: stack.push(a > b ? 1 : 0); return;
      case 0x5f: case 0x65: stack.push(a <= b ? 1 : 0); return;
      case 0x60: case 0x66: stack.push(a >= b ? 1 : 0); return;
      // i32 arithmetic
      case 0x6a: stack.push((a + b) | 0); return;
      case 0x6b: stack.push((a - b) | 0); return;
      case 0x6c: stack.push(Math.imul(a, b)); return;
      case 0x6d:
        if (b === 0) trap("integer divide by zero");
        if (a === -2147483648 && b === -1)
          trap("integer overflow");
        stack.push(Math.trunc(a / b) | 0); return;
      case 0x6e:
        if (b === 0) trap("integer divide by zero");
        stack.push(Math.floor((a >>> 0) / (b >>> 0)) | 0); return;
      case 0x6f:
        if (b === 0) trap("integer divide by zero");
        stack.push((a % b) | 0); return;
      case 0x70:
        if (b === 0) trap("integer divide by zero");
        stack.push(((a >>> 0) % (b >>> 0)) | 0); return;
      case 0x71: stack.push(a & b); return;
      case 0x72: stack.push(a | b); return;
      case 0x73: stack.push(a ^ b); return;
      case 0x74: stack.push(a << (b & 31)); return;
      case 0x75: stack.push(a >> (b & 31)); return;
      case 0x76: stack.push((a >>> (b & 31)) | 0); return;
      case 0x77: {
        var s1 = b & 31;
        stack.push(((a << s1) | (a >>> ((32 - s1) & 31))) | 0);
        return;
      }
      case 0x78: {
        var s2 = b & 31;
        stack.push(((a >>> s2) | (a << ((32 - s2) & 31))) | 0);
        return;
      }
      // i64 arithmetic
      case 0x7c: stack.push(i64(a + b)); return;
      case 0x7d: stack.push(i64(a - b)); return;
      case 0x7e: stack.push(i64(a * b)); return;
      case 0x7f:
        if (b === 0n) trap("integer divide by zero");
        if (a === -(1n << 63n) && b === -1n)
          trap("integer overflow");
        stack.push(i64(a / b)); return;
      case 0x80:
        if (b === 0n) trap("integer divide by zero");
        stack.push(i64(u64(a) / u64(b))); return;
      case 0x81:
        if (b === 0n) trap("integer divide by zero");
        stack.push(i64(a % b)); return;
      case 0x82:
        if (b === 0n) trap("integer divide by zero");
        stack.push(i64(u64(a) % u64(b))); return;
      case 0x83: stack.push(i64(a & b)); return;
      case 0x84: stack.push(i64(a | b)); return;
      case 0x85: stack.push(i64(a ^ b)); return;
      case 0x86: stack.push(i64(a << (b & 63n))); return;
      case 0x87: stack.push(i64(a >> (b & 63n))); return;
      case 0x88: stack.push(i64(u64(a) >> (b & 63n))); return;
      case 0x89: {
        var s3 = b & 63n;
        stack.push(i64((a << s3) |
          (u64(a) >> ((64n - s3) & 63n))));
        return;
      }
      case 0x8a: {
        var s4 = b & 63n;
        stack.push(i64((u64(a) >> s4) |
          (a << ((64n - s4) & 63n))));
        return;
      }
      // f32 arithmetic
      case 0x92: stack.push(fround(a + b)); return;
      case 0x93: stack.push(fround(a - b)); return;
      case 0x94: stack.push(fround(a * b)); return;
      case 0x95: stack.push(fround(a / b)); return;
      case 0x96: stack.push(fround(floatMin(a, b))); return;
      case 0x97: stack.push(fround(floatMax(a, b))); return;
      case 0x98:
        stack.push(fround(Math.abs(a) *
          (b < 0 || (b === 0 && 1 / b < 0) ? -1 : 1)));
        return;
      // f64 arithmetic
      case 0xa0: stack.push(a + b); return;
      case 0xa1: stack.push(a - b); return;
      case 0xa2: stack.push(a * b); return;
      case 0xa3: stack.push(a / b); return;
      case 0xa4: stack.push(floatMin(a, b)); return;
      case 0xa5: stack.push(floatMax(a, b)); return;
      case 0xa6:
        stack.push(Math.abs(a) *
          (b < 0 || (b === 0 && 1 / b < 0) ? -1 : 1));
        return;
    }
    trap("unimplemented numeric opcode 0x" + op.toString(16));
  }

  // ---------- memory / table execution ----------
  var MAX_PAGES = 16384; // 1 GiB allocation cap (partial)
  var MAX_TABLE = 10000000;

  function memoryView(mb) {
    if (!mb.view || mb.view.buffer !== mb.buffer)
      mb.view = new G.DataView(mb.buffer);
    return mb.view;
  }
  // Returns old page count, or -1 on failure when
  // throwOnFail is false (wasm memory.grow); JS API grow
  // throws RangeError instead (Node/Bun behaviour).
  function growMemory(mb, delta, throwOnFail) {
    var oldPages = mb.bytes.length / 65536;
    var newPages = oldPages + delta;
    if (delta < 0 || newPages > 65536 ||
        (mb.maximum !== null && newPages > mb.maximum) ||
        newPages > MAX_PAGES) {
      if (throwOnFail)
        throw new RangeError(
          "WebAssembly.Memory.grow(): maximum memory " +
          "size exceeded");
      return -1;
    }
    var newBuffer;
    try {
      newBuffer = new G.ArrayBuffer(newPages * 65536);
    } catch (e) {
      if (throwOnFail) throw e;
      return -1;
    }
    var newBytes = new G.Uint8Array(newBuffer);
    newBytes.set(mb.bytes);
    var oldBuffer = mb.buffer;
    mb.buffer = newBuffer;
    mb.bytes = newBytes;
    mb.view = null;
    // Detach the old buffer where the host supports it.
    try {
      if (oldBuffer && typeof oldBuffer.transfer === "function")
        oldBuffer.transfer(0);
    } catch (e) { /* stale view partial, see header */ }
    return oldPages;
  }
  function memAddr(mb, base, offset, width) {
    var addr = (base >>> 0) + offset;
    if (addr + width > mb.bytes.length)
      trap("out of bounds memory access");
    return addr;
  }
  function execLoad(inst, op, ins, stack) {
    var mb = memoryBrand.get(inst.memories[ins[2]]);
    var width = LOAD_SIG[op][1];
    var addr = memAddr(mb, stack.pop(), ins[1], width);
    var v = memoryView(mb);
    switch (op) {
      case 0x28: stack.push(v.getInt32(addr, true)); break;
      case 0x29: stack.push(v.getBigInt64(addr, true)); break;
      case 0x2a: stack.push(v.getFloat32(addr, true)); break;
      case 0x2b: stack.push(v.getFloat64(addr, true)); break;
      case 0x2c: stack.push(v.getInt8(addr)); break;
      case 0x2d: stack.push(v.getUint8(addr)); break;
      case 0x2e: stack.push(v.getInt16(addr, true)); break;
      case 0x2f: stack.push(v.getUint16(addr, true)); break;
      case 0x30: stack.push(BigInt(v.getInt8(addr))); break;
      case 0x31: stack.push(BigInt(v.getUint8(addr))); break;
      case 0x32: stack.push(BigInt(v.getInt16(addr, true))); break;
      case 0x33: stack.push(BigInt(v.getUint16(addr, true))); break;
      case 0x34: stack.push(BigInt(v.getInt32(addr, true))); break;
      case 0x35: stack.push(BigInt(v.getUint32(addr, true))); break;
    }
  }
  function execStore(inst, op, ins, stack) {
    var mb = memoryBrand.get(inst.memories[ins[2]]);
    var width = STORE_SIG[op][1];
    var value = stack.pop();
    var addr = memAddr(mb, stack.pop(), ins[1], width);
    var v = memoryView(mb);
    switch (op) {
      case 0x36: v.setInt32(addr, value, true); break;
      case 0x37: v.setBigInt64(addr, value, true); break;
      case 0x38: v.setFloat32(addr, value, true); break;
      case 0x39: v.setFloat64(addr, value, true); break;
      case 0x3a: v.setUint8(addr, value & 0xff); break;
      case 0x3b: v.setUint16(addr, value & 0xffff, true); break;
      case 0x3c: v.setUint8(addr, Number(value & 0xffn)); break;
      case 0x3d: v.setUint16(addr, Number(value & 0xffffn), true); break;
      case 0x3e: v.setUint32(addr, Number(value & 0xffffffffn), true); break;
    }
  }
  function checkRange(start, len, limit) {
    if (start + len > limit)
      trap("out of bounds memory access");
  }
  function execMisc(inst, op, ins, stack) {
    var a, b, c;
    if (op >= 0x100 && op <= 0x107) { // trunc_sat
      var sig = TRUNC_SAT_SIG[op - 0x100];
      var signed = (op - 0x100) % 2 === 0;
      stack.push(truncToInt(stack.pop(),
        sig[1] === "i32" ? 32 : 64, signed, true));
      return;
    }
    switch (op) {
      case 0x108: { // memory.init
        c = stack.pop() >>> 0; b = stack.pop() >>> 0;
        a = stack.pop() >>> 0;
        var seg = inst.datasState[ins[1]];
        var mb = memoryBrand.get(inst.memories[ins[2]]);
        var src = seg.dropped ? [] : seg.bytes;
        checkRange(b, c, src.length);
        checkRange(a, c, mb.bytes.length);
        if (c > 0) mb.bytes.set(src.subarray(b, b + c), a);
        break;
      }
      case 0x109: // data.drop
        inst.datasState[ins[1]].dropped = true;
        inst.datasState[ins[1]].bytes = new G.Uint8Array(0);
        break;
      case 0x10a: { // memory.copy
        c = stack.pop() >>> 0; b = stack.pop() >>> 0;
        a = stack.pop() >>> 0;
        var dst = memoryBrand.get(inst.memories[ins[1]]);
        var srcM = memoryBrand.get(inst.memories[ins[2]]);
        checkRange(b, c, srcM.bytes.length);
        checkRange(a, c, dst.bytes.length);
        if (c > 0)
          dst.bytes.set(srcM.bytes.subarray(b, b + c), a);
        break;
      }
      case 0x10b: { // memory.fill
        c = stack.pop() >>> 0; b = stack.pop() & 0xff;
        a = stack.pop() >>> 0;
        var fm = memoryBrand.get(inst.memories[ins[1]]);
        checkRange(a, c, fm.bytes.length);
        fm.bytes.fill(b, a, a + c);
        break;
      }
      case 0x10c: { // table.init
        c = stack.pop() >>> 0; b = stack.pop() >>> 0;
        a = stack.pop() >>> 0;
        var eseg = inst.elemsState[ins[1]];
        var tb = tableBrand.get(inst.tables[ins[2]]);
        var items = eseg.dropped ? [] : eseg.items;
        if (b + c > items.length || a + c > tb.elements.length)
          trap("undefined element");
        for (var i = 0; i < c; i++)
          tb.elements[a + i] = items[b + i];
        break;
      }
      case 0x10d: // elem.drop
        inst.elemsState[ins[1]].dropped = true;
        inst.elemsState[ins[1]].items = [];
        break;
      case 0x10e: { // table.copy
        c = stack.pop() >>> 0; b = stack.pop() >>> 0;
        a = stack.pop() >>> 0;
        var dt = tableBrand.get(inst.tables[ins[1]]);
        var st2 = tableBrand.get(inst.tables[ins[2]]);
        if (b + c > st2.elements.length ||
            a + c > dt.elements.length)
          trap("undefined element");
        var tmp = st2.elements.slice(b, b + c);
        for (var j = 0; j < c; j++) dt.elements[a + j] = tmp[j];
        break;
      }
      case 0x10f: { // table.grow
        var delta = stack.pop() >>> 0;
        var init = stack.pop();
        var gt = tableBrand.get(inst.tables[ins[1]]);
        stack.push(growTable(gt, delta, init, false));
        break;
      }
      case 0x110: // table.size
        stack.push(tableBrand.get(
          inst.tables[ins[1]]).elements.length);
        break;
      case 0x111: { // table.fill
        c = stack.pop() >>> 0;
        var fv = stack.pop();
        a = stack.pop() >>> 0;
        var ft2 = tableBrand.get(inst.tables[ins[1]]);
        if (a + c > ft2.elements.length)
          trap("undefined element");
        for (var k = 0; k < c; k++) ft2.elements[a + k] = fv;
        break;
      }
      default:
        trap("unimplemented misc opcode");
    }
  }
  function growTable(tb, delta, init, throwOnFail) {
    var oldLen = tb.elements.length;
    var newLen = oldLen + delta;
    if (delta < 0 || newLen > MAX_TABLE ||
        (tb.maximum !== null && newLen > tb.maximum)) {
      if (throwOnFail)
        throw new RangeError(
          "WebAssembly.Table.grow(): maximum table " +
          "size exceeded");
      return -1;
    }
    for (var i = 0; i < delta; i++) tb.elements.push(init);
    return oldLen;
  }

  // ---------- JS API objects ----------
  function protoFor(C, nt) {
    return (nt && nt.prototype) || C.prototype;
  }
  function requireNew(self, C, name) {
    if (!(self instanceof C))
      throw new TypeError("WebAssembly." + name +
        " constructor requires new");
  }
  function descObject(v, what) {
    if (!isObj(v))
      throw new TypeError(what + " descriptor must be an object");
    return v;
  }
  function descIndex(v, what) {
    if (v === undefined)
      throw new TypeError(what + " is required");
    var n = Number(v);
    if (n !== n) n = 0;
    n = Math.trunc(n);
    if (n < 0) throw new RangeError(what + " must be >= 0");
    return n;
  }

  function Module(bytes) {
    requireNew(this, Module, "Module");
    var parsed = compileParsed(bytes);
    moduleBrand.set(this, parsed);
  }
  defLen(Module, 1);
  setTag(Module, "WebAssembly.Module");

  function Instance(module, importObject) {
    requireNew(this, Instance, "Instance");
    if (!isObj(module) || !moduleBrand.has(module))
      throw new TypeError(
        "WebAssembly.Instance: argument 0 must be a Module");
    var inst = instantiateModule(moduleBrand.get(module),
                                 importObject);
    instanceBrand.set(this, inst);
    inst.self = this;
  }
  defLen(Instance, 1);
  setTag(Instance, "WebAssembly.Instance");
  Object.defineProperty(Instance.prototype, "exports", {
    get: function () {
      var inst = instanceBrand.get(this);
      if (!inst) throw new TypeError("not an Instance");
      return inst.exports;
    },
    enumerable: true, configurable: true
  });

  function makeMemory(initial, maximum, proto) {
    if (initial > MAX_PAGES)
      throw new RangeError("WebAssembly.Memory: initial " +
        "size exceeds implementation limit");
    var buffer = new G.ArrayBuffer(initial * 65536);
    var obj = Object.create(proto || Memory.prototype);
    memoryBrand.set(obj, {
      buffer: buffer, bytes: new G.Uint8Array(buffer),
      maximum: maximum, view: null
    });
    return obj;
  }
  function Memory(descriptor) {
    requireNew(this, Memory, "Memory");
    descObject(descriptor, "Memory");
    var initial = descIndex(descriptor.initial,
                            "Memory initial");
    var maximum = descriptor.maximum === undefined ? null
      : descIndex(descriptor.maximum, "Memory maximum");
    if (descriptor.shared) {
      if (maximum === null)
        throw new TypeError("WebAssembly.Memory: shared " +
          "memory requires a maximum");
      throw new TypeError("WebAssembly.Memory: shared " +
        "memory (threads) is not supported");
    }
    if (initial > 65536 || (maximum !== null && maximum > 65536))
      throw new RangeError("WebAssembly.Memory: size " +
        "exceeds 65536 pages");
    if (maximum !== null && initial > maximum)
      throw new RangeError("WebAssembly.Memory: initial " +
        "exceeds maximum");
    var made = makeMemory(initial, maximum,
                          protoFor(Memory, new.target));
    memoryBrand.set(this, memoryBrand.get(made));
  }
  defLen(Memory, 1);
  setTag(Memory, "WebAssembly.Memory");
  Object.defineProperty(Memory.prototype, "buffer", {
    get: function () {
      var mb = memoryBrand.get(this);
      if (!mb) throw new TypeError("not a Memory");
      return mb.buffer;
    },
    enumerable: true, configurable: true
  });
  def(Memory.prototype, "grow", function (delta) {
    var mb = memoryBrand.get(this);
    if (!mb) throw new TypeError("not a Memory");
    var n = Number(delta);
    if (n !== n) n = 0;
    n = Math.trunc(n);
    if (n < 0)
      throw new TypeError("WebAssembly.Memory.grow(): " +
        "delta must be >= 0");
    return growMemory(mb, n, true);
  });

  function makeTable(elemType, initial, maximum, proto) {
    if (initial > MAX_TABLE)
      throw new RangeError("WebAssembly.Table: initial " +
        "size exceeds implementation limit");
    var obj = Object.create(proto || Table.prototype);
    var elements = [];
    for (var i = 0; i < initial; i++) elements.push(null);
    tableBrand.set(obj, { elements: elements,
      maximum: maximum, elemType: elemType });
    return obj;
  }
  function Table(descriptor, value) {
    requireNew(this, Table, "Table");
    descObject(descriptor, "Table");
    var elemType = typeFromApiString(descriptor.element);
    if (elemType !== "funcref" && elemType !== "externref")
      throw new TypeError("WebAssembly.Table: element " +
        "must be 'anyfunc' or 'externref'");
    var initial = descIndex(descriptor.initial,
                            "Table initial");
    var maximum = descriptor.maximum === undefined ? null
      : descIndex(descriptor.maximum, "Table maximum");
    if (maximum !== null && initial > maximum)
      throw new RangeError("WebAssembly.Table: initial " +
        "exceeds maximum");
    var made = makeTable(elemType, initial, maximum,
                         protoFor(Table, new.target));
    var tb = tableBrand.get(made);
    tableBrand.set(this, tb);
    if (value !== undefined) {
      var v = toWasmValue(value, elemType);
      for (var i = 0; i < tb.elements.length; i++)
        tb.elements[i] = v;
    }
  }
  defLen(Table, 1);
  setTag(Table, "WebAssembly.Table");
  Object.defineProperty(Table.prototype, "length", {
    get: function () {
      var tb = tableBrand.get(this);
      if (!tb) throw new TypeError("not a Table");
      return tb.elements.length;
    },
    enumerable: true, configurable: true
  });
  function tableIndex(tb, index) {
    var n = Number(index);
    if (n !== n) n = 0;
    n = Math.trunc(n);
    if (n < 0 || n >= tb.elements.length)
      throw new RangeError("WebAssembly.Table: index " +
        "out of bounds");
    return n;
  }
  def(Table.prototype, "get", function (index) {
    var tb = tableBrand.get(this);
    if (!tb) throw new TypeError("not a Table");
    return toJsValue(tb.elements[tableIndex(tb, index)],
                     tb.elemType);
  });
  def(Table.prototype, "set", function (index, value) {
    var tb = tableBrand.get(this);
    if (!tb) throw new TypeError("not a Table");
    var i = tableIndex(tb, index);
    tb.elements[i] = toWasmValue(value, tb.elemType);
  });
  def(Table.prototype, "grow", function (delta, value) {
    var tb = tableBrand.get(this);
    if (!tb) throw new TypeError("not a Table");
    var n = Number(delta);
    if (n !== n) n = 0;
    n = Math.trunc(n);
    if (n < 0)
      throw new TypeError("WebAssembly.Table.grow(): " +
        "delta must be >= 0");
    var init = value === undefined ? null
      : toWasmValue(value, tb.elemType);
    return growTable(tb, n, init, true);
  });

  function makeGlobal(type, mutable, value, proto) {
    var obj = Object.create(proto || Global.prototype);
    globalBrand.set(obj, { type: type, mutable: mutable,
                           value: value });
    return obj;
  }
  function Global(descriptor, value) {
    requireNew(this, Global, "Global");
    descObject(descriptor, "Global");
    var type = typeFromApiString(descriptor.value);
    if (!type)
      throw new TypeError("WebAssembly.Global: invalid " +
        "value type '" + String(descriptor.value) + "'");
    var mutable = !!descriptor.mutable;
    var init = value === undefined ? defaultValue(type)
      : toWasmValue(value, type);
    var made = makeGlobal(type, mutable, init,
                          protoFor(Global, new.target));
    globalBrand.set(this, globalBrand.get(made));
  }
  defLen(Global, 1);
  setTag(Global, "WebAssembly.Global");
  Object.defineProperty(Global.prototype, "value", {
    get: function () {
      var gb = globalBrand.get(this);
      if (!gb) throw new TypeError("not a Global");
      return toJsValue(gb.value, gb.type);
    },
    set: function (v) {
      var gb = globalBrand.get(this);
      if (!gb) throw new TypeError("not a Global");
      if (!gb.mutable)
        throw new TypeError("WebAssembly.Global: " +
          "global is immutable");
      gb.value = toWasmValue(v, gb.type);
    },
    enumerable: true, configurable: true
  });

  function makeTag(params, proto) {
    var obj = Object.create(proto || Tag.prototype);
    tagBrand.set(obj, { params: params, jsTag: false });
    return obj;
  }
  function Tag(descriptor) {
    requireNew(this, Tag, "Tag");
    descObject(descriptor, "Tag");
    if (!Array.isArray(descriptor.parameters))
      throw new TypeError("WebAssembly.Tag: parameters " +
        "array is required");
    var params = descriptor.parameters.map(function (s) {
      var t = typeFromApiString(s);
      if (!t)
        throw new TypeError("WebAssembly.Tag: invalid " +
          "parameter type '" + String(s) + "'");
      return t;
    });
    var made = makeTag(params, protoFor(Tag, new.target));
    tagBrand.set(this, tagBrand.get(made));
  }
  defLen(Tag, 1);
  setTag(Tag, "WebAssembly.Tag");
  var JSTagObj = makeTag(["externref"]);
  tagBrand.get(JSTagObj).jsTag = true;

  function makeException(tagObj, args) {
    var obj = Object.create(WasmException.prototype);
    exceptionBrand.set(obj, { tag: tagObj, args: args });
    return obj;
  }
  function WasmException(tag, payload, options) {
    requireNew(this, WasmException, "Exception");
    if (!isObj(tag) || !tagBrand.has(tag))
      throw new TypeError("WebAssembly.Exception: " +
        "argument 0 must be a Tag");
    if (tag === JSTagObj)
      throw new TypeError("WebAssembly.Exception: " +
        "argument 0 cannot be WebAssembly.JSTag");
    var params = tagBrand.get(tag).params;
    if (!isObj(payload) ||
        typeof payload.length !== "number" ||
        payload.length !== params.length)
      throw new TypeError("WebAssembly.Exception: " +
        "payload length must match tag parameters");
    var args = params.map(function (t, i) {
      return toWasmValue(payload[i], t);
    });
    exceptionBrand.set(this, { tag: tag, args: args });
    if (new.target && new.target.prototype &&
        new.target.prototype !== WasmException.prototype) {
      try { Object.setPrototypeOf(this, new.target.prototype); }
      catch (e) {}
    }
  }
  defLen(WasmException, 2);
  Object.defineProperty(WasmException, "name",
    { value: "Exception" });
  setTag(WasmException, "WebAssembly.Exception");
  def(WasmException.prototype, "is", function (tag) {
    var eb = exceptionBrand.get(this);
    if (!eb) throw new TypeError("not an Exception");
    if (!isObj(tag) || !tagBrand.has(tag))
      throw new TypeError("WebAssembly.Exception.is: " +
        "argument must be a Tag");
    return eb.tag === tag;
  });
  def(WasmException.prototype, "getArg", function (tag, index) {
    var eb = exceptionBrand.get(this);
    if (!eb) throw new TypeError("not an Exception");
    if (!isObj(tag) || !tagBrand.has(tag))
      throw new TypeError("WebAssembly.Exception.getArg: " +
        "argument 0 must be a Tag");
    if (eb.tag !== tag)
      throw new TypeError("WebAssembly.Exception.getArg: " +
        "tag does not match exception");
    var n = Number(index);
    if (n !== n) n = 0;
    n = Math.trunc(n);
    if (n < 0 || n >= eb.args.length)
      throw new RangeError("WebAssembly.Exception.getArg: " +
        "index out of bounds");
    return toJsValue(eb.args[n],
                     tagBrand.get(tag).params[n]);
  });
  Object.defineProperty(WasmException.prototype, "stack", {
    get: function () { return undefined; },
    enumerable: true, configurable: true
  });

  // ---------- tok-wasm (baseline JIT in Tok) ----------
  // When the host provides the __tokWasm bridge (tok-js
  // engine only; captured + deleted at family load, absent
  // in QuickJS), each instance is offered for native
  // compilation at instantiate time: eligible modules run
  // as x86-64 code emitted by wasm_jit.tok, ineligible
  // ones fall back to the interpreter above with a reason
  // code (host-logged once per module by the bridge,
  // counted in __tokWasmStats; page console stays silent
  // so QuickJS-vs-tok observables are identical). The
  // serializer below turns the validator's decoded IR
  // into the flat packed-double stream wasm_jit.tok
  // range-checks as untrusted input. IR v2 layout:
  //   header [2, nTypes, nFuncs, nImpFuncs, nGlobals,
  //           nImpGlobals, nMemories, nTables, startFunc,
  //           nTags]
  //   types [nParams, nResults, paramCodes, resultCodes]
  //   funcs [typeIdx, defined]; globals [typeCode,
  //     mutable, initKind, lo, hi] (initKind 0 imported,
  //     1 const bits, 2 global.get idx, 9 unsupported);
  //   memories [initial, maximum|-1, imported];
  //   tables [elemTypeCode, initial, maximum|-1, imported]
  //   defined funcs [funcIdx, nLocals, maxDepth, nInstrs,
  //     localTypeCodes, instrs]; instr [op,a,b,c,d] except
  //     br_table [0x0e, n, (to,height,arity,kind)*(n+1)];
  //     block/loop/if a=params b=results c=elseTo d=endTo;
  //     else a=endTo; br/br_if a=to b=height c=arity
  //     d=kind (0 block 1 loop 2 return); consts split
  //     lo/hi u32; select/ref.null a=typeCode; misc ops
  //     0x100+sub with validator a/b.
  //   data segs [n, (mode, memIdx, offKind, offVal, len,
  //     packed u32 words)]; elem segs [n, (mode, tableIdx,
  //     offKind, offVal, nItems, items)] item = funcIdx |
  //     -1 null | -2 unsupported expr; trailer [999999].
  // Type codes: 0 i32 1 i64 2 f32 3 f64 4 funcref
  // 5 externref 6 exnref. Every field is exact in a double.
  var WJ_TC = { i32: 0, i64: 1, f32: 2, f64: 3,
                funcref: 4, externref: 5, exnref: 6 };
  var WJ_TRAP_MSG = {
    1: "unreachable", 2: "out of bounds memory access",
    3: "integer divide by zero", 4: "integer overflow",
    5: "undefined element", 6: "uninitialized element",
    7: "indirect call type mismatch",
    8: "call stack exhausted",
    9: "invalid conversion to integer",
    20: "data segment out of bounds"
  };
  var wjStats = { deopts: 0, fallbacks: 0, lastReason: 0 };
  var wjSigCache = new WeakMap(); // type object -> sigId

  function wjF64LoHi(x) {
    scratchView().setFloat64(0, x, true);
    return [scratchView().getUint32(0, true),
            scratchView().getUint32(4, true)];
  }
  function wjI64LoHi(x) {
    var u = BigInt.asUintN(64, x);
    return [Number(u & 0xffffffffn), Number(u >> 32n)];
  }
  // Const expr -> {kind:1,lo,hi} | {kind:2,idx} | {kind:9}
  function wjEvalConstExpr(expr, type) {
    if (expr.length === 1 && expr[0][0] === 0x23)
      return { kind: 2, idx: expr[0][1] };
    var st = [];
    for (var i = 0; i < expr.length; i++) {
      var ins = expr[i], op = ins[0];
      if (op === 0x41) st.push(BigInt(ins[1]));
      else if (op === 0x42) st.push(ins[1]);
      else if (op === 0x43) st.push({ f32: ins[1] });
      else if (op === 0x44) st.push({ f64: ins[1] });
      else if (op === 0x6a || op === 0x6b || op === 0x6c ||
               op === 0x7c || op === 0x7d || op === 0x7e) {
        var b = st.pop(), a = st.pop();
        if (typeof a !== "bigint" || typeof b !== "bigint")
          return { kind: 9 };
        var r = (op === 0x6a || op === 0x7c) ? a + b :
                (op === 0x6b || op === 0x7d) ? a - b : a * b;
        st.push(op <= 0x6c ? BigInt.asIntN(32, r)
                           : BigInt.asIntN(64, r));
      } else return { kind: 9 };
    }
    if (st.length !== 1) return { kind: 9 };
    var v = st[0];
    if (type === "i32" && typeof v === "bigint") {
      var s = Number(BigInt.asIntN(32, v));
      return { kind: 1, lo: s >>> 0,
               hi: s < 0 ? 0xffffffff : 0 };
    }
    if (type === "i64" && typeof v === "bigint") {
      var lh = wjI64LoHi(v);
      return { kind: 1, lo: lh[0], hi: lh[1] };
    }
    if (type === "f32" && v && v.f32 !== undefined)
      return { kind: 1, lo: f32Bits(v.f32) >>> 0, hi: 0 };
    if (type === "f64" && v && v.f64 !== undefined) {
      var lh2 = wjF64LoHi(v.f64);
      return { kind: 1, lo: lh2[0], hi: lh2[1] };
    }
    return { kind: 9 };
  }
  function wjBranchFields(br) {
    if (br.ret) return [-1, br.height || 0, br.arity, 2];
    return [br.to, br.height, br.arity, br.kind || 0];
  }
  function wjSerialize(mod) {
    var ctx = mod.ctx, ir = [];
    ir.push(2, mod.types.length, ctx.funcs.length,
            ctx.importedFuncs, ctx.globals.length,
            ctx.importedGlobals, ctx.memories.length,
            ctx.tables.length,
            mod.start === null ? -1 : mod.start,
            ctx.tags.length);
    mod.types.forEach(function (t) {
      ir.push(t.params.length, t.results.length);
      t.params.forEach(function (p) { ir.push(WJ_TC[p]); });
      t.results.forEach(function (r) { ir.push(WJ_TC[r]); });
    });
    ctx.funcs.forEach(function (f, i) {
      ir.push(mod.types.indexOf(f.type),
              i >= ctx.importedFuncs ? 1 : 0);
    });
    for (var gi = 0; gi < ctx.importedGlobals; gi++) {
      var ig = ctx.globals[gi];
      ir.push(WJ_TC[ig.type], ig.mutable ? 1 : 0, 0, 0, 0);
    }
    mod.globals.forEach(function (g) {
      var ev = wjEvalConstExpr(g.init, g.type);
      if (ev.kind === 1)
        ir.push(WJ_TC[g.type], g.mutable ? 1 : 0, 1,
                ev.lo, ev.hi);
      else if (ev.kind === 2)
        ir.push(WJ_TC[g.type], g.mutable ? 1 : 0, 2,
                ev.idx, 0);
      else
        ir.push(WJ_TC[g.type], g.mutable ? 1 : 0, 9, 0, 0);
    });
    ctx.memories.forEach(function (m, i) {
      ir.push(m.initial,
              m.maximum === null ? -1 : m.maximum,
              i < ctx.importedMemories ? 1 : 0);
    });
    ctx.tables.forEach(function (t, i) {
      ir.push(WJ_TC[t.elemType], t.initial,
              t.maximum === null ? -1 : t.maximum,
              i < ctx.importedTables ? 1 : 0);
    });
    mod.funcs.forEach(function (fd, di) {
      ir.push(ctx.importedFuncs + di, fd.locals.length,
              fd.maxDepth || 0, fd.instrs.length);
      fd.locals.forEach(function (lt) { ir.push(WJ_TC[lt]); });
      fd.instrs.forEach(function (ins) {
        var op = ins[0], a = ins[1], b = ins[2];
        if (op === 0x02 || op === 0x03 || op === 0x04 ||
            op === 0x1f) {
          ir.push(op, a.params, a.results, a.elseTo,
                  a.endTo);
        } else if (op === 0x05) {
          ir.push(op, a.endTo, 0, 0, 0);
        } else if (op === 0x0c || op === 0x0d) {
          var bf = wjBranchFields(a);
          ir.push(op, bf[0], bf[1], bf[2], bf[3]);
        } else if (op === 0x0e) {
          ir.push(op, a.targets.length);
          a.targets.forEach(function (t) {
            var tf = wjBranchFields(t);
            ir.push(tf[0], tf[1], tf[2], tf[3]);
          });
          var df = wjBranchFields(a.def);
          ir.push(df[0], df[1], df[2], df[3]);
        } else if (op === 0x41) {
          ir.push(op, a, 0, 0, 0);
        } else if (op === 0x42) {
          var lh = wjI64LoHi(a);
          ir.push(op, lh[0], lh[1], 0, 0);
        } else if (op === 0x43) {
          ir.push(op, f32Bits(a) >>> 0, 0, 0, 0);
        } else if (op === 0x44) {
          var lh2 = wjF64LoHi(a);
          ir.push(op, lh2[0], lh2[1], 0, 0);
        } else if (op === 0x1b || op === 0x1c ||
                   op === 0xd0) {
          ir.push(op, WJ_TC[a], 0, 0, 0);
        } else {
          ir.push(op, a === undefined ? 0 : a,
                  b === undefined ? 0 : b, 0, 0);
        }
      });
    });
    ir.push(mod.datas.length);
    mod.datas.forEach(function (seg) {
      var mode = seg.mode === "passive" ? 1 : 0;
      var offKind = 0, offVal = 0;
      if (mode === 0) {
        var ev = wjEvalConstExpr(seg.offset, "i32");
        if (ev.kind === 1) { offKind = 0; offVal = ev.lo; }
        else if (ev.kind === 2) {
          offKind = 1; offVal = ev.idx;
        } else offKind = 9;
      }
      ir.push(mode, seg.memory, offKind, offVal,
              seg.bytes.length);
      for (var i = 0; i < seg.bytes.length; i += 4) {
        var w = 0;
        for (var j = 0; j < 4 && i + j < seg.bytes.length;
             j++)
          w |= seg.bytes[i + j] << (8 * j);
        ir.push(w >>> 0);
      }
    });
    ir.push(mod.elems.length);
    mod.elems.forEach(function (seg) {
      var mode = seg.mode === "passive" ? 1 :
                 seg.mode === "declarative" ? 2 : 0;
      var offKind = 0, offVal = 0;
      if (mode === 0) {
        var ev = wjEvalConstExpr(seg.offset, "i32");
        if (ev.kind === 1) { offKind = 0; offVal = ev.lo; }
        else if (ev.kind === 2) {
          offKind = 1; offVal = ev.idx;
        } else offKind = 9;
      }
      ir.push(mode, seg.table, offKind, offVal,
              seg.items.length);
      seg.items.forEach(function (item) {
        if (item.func !== undefined) ir.push(item.func);
        else if (item.expr.length === 1 &&
                 item.expr[0][0] === 0xd2)
          ir.push(item.expr[0][1]);
        else if (item.expr.length === 1 &&
                 item.expr[0][0] === 0xd0)
          ir.push(-1);
        else ir.push(-2);
      });
    });
    ir.push(999999);
    return ir;
  }

  // wasm value <-> lo/hi u32 pair in a packed array
  function wjValToArr(v, t, arr, i) {
    if (t === "i32") {
      arr[i] = v >>> 0;
      arr[i + 1] = v < 0 ? 0xffffffff : 0;
    } else if (t === "i64") {
      var lh = wjI64LoHi(v);
      arr[i] = lh[0]; arr[i + 1] = lh[1];
    } else if (t === "f32") {
      arr[i] = f32Bits(v) >>> 0; arr[i + 1] = 0;
    } else {
      var lh2 = wjF64LoHi(v);
      arr[i] = lh2[0]; arr[i + 1] = lh2[1];
    }
  }
  function wjArrToVal(arr, i, t) {
    if (t === "i32") return arr[i] | 0;
    if (t === "i64")
      return i64(BigInt(arr[i] >>> 0) |
                 (BigInt(arr[i + 1] >>> 0) << 32n));
    if (t === "f32") return bitsF32(arr[i] | 0);
    scratchView().setUint32(0, arr[i] >>> 0, true);
    scratchView().setUint32(4, arr[i + 1] >>> 0, true);
    return scratchView().getFloat64(0, true);
  }
  // Packed-double zero array (push-built: the bridge reads
  // the f64 element region directly, so element kind must
  // stay packed-double; fill/length-extension may not).
  function wjZeros(n) {
    var a = [];
    for (var i = 0; i < n; i++) a.push(0);
    return a;
  }
  function wjSigId(type) {
    var id = wjSigCache.get(type);
    if (id !== undefined) return id;
    var codes = [type.params.length, type.results.length];
    type.params.forEach(function (p) {
      codes.push(WJ_TC[p]);
    });
    type.results.forEach(function (r) {
      codes.push(WJ_TC[r]);
    });
    id = tokWasm(5, codes);
    if (id >= 0) wjSigCache.set(type, id);
    return id;
  }
  // Memory buffer storage: direct via the prelude hook
  // when present -- a JS byte array for small memories or
  // a native-buffer handle number for large ones (Tok
  // bulk-copies/memcpys either) -- else a shadow array
  // copied in/out in JS (correct, slower).
  function wjMemBytes(inst, nat, mi) {
    var mb = memoryBrand.get(inst.memories[mi]);
    if (tokWasmBytes) {
      var direct = tokWasmBytes(mb.buffer);
      if (typeof direct === "number" && direct > 0) {
        nat.memDirect[mi] = true;
        nat.memArrs[mi] = direct;
        return direct;
      }
      if (direct && direct.length === mb.bytes.length) {
        nat.memDirect[mi] = true;
        nat.memArrs[mi] = direct;
        return direct;
      }
    }
    nat.memDirect[mi] = false;
    var shadow = nat.memShadow[mi];
    if (!shadow) shadow = nat.memShadow[mi] = [];
    shadow.length = mb.bytes.length;
    for (var i = 0; i < mb.bytes.length; i++)
      shadow[i] = mb.bytes[i];
    nat.memArrs[mi] = shadow;
    return shadow;
  }
  function wjMemBytesOut(inst, nat, mi) {
    if (nat.memDirect[mi]) return;
    var mb = memoryBrand.get(inst.memories[mi]);
    var shadow = nat.memShadow[mi];
    if (!shadow) return;
    var n = Math.min(shadow.length, mb.bytes.length);
    for (var i = 0; i < n; i++) mb.bytes[i] = shadow[i];
  }
  // Encode JS table elements into the sync array triples
  // [kind, index, sigId]: kind 1 own defined func, 2 host
  // entry (import or foreign record), 0 null.
  function wjTableSyncIn(inst, nat, ti) {
    var tb = tableBrand.get(inst.tables[ti]);
    var sync = nat.tabArrs[ti];
    sync.length = 0;
    sync.push(tb.elements.length);
    for (var z = 0; z < tb.elements.length * 3; z++)
      sync.push(0);
    for (var i = 0; i < tb.elements.length; i++) {
      var rec = tb.elements[i];
      if (!rec) {
        sync[1 + i * 3] = 0;
        sync[2 + i * 3] = 0;
        sync[3 + i * 3] = 0;
        continue;
      }
      var sig = wjSigId(rec.type);
      if (sig < 0)
        throw new RuntimeError(
          "tok-wasm: signature table full");
      if (rec.instance === inst && rec.index >= 0 &&
          inst.funcs[rec.funcIdx] === rec) {
        sync[1 + i * 3] = 1;
        sync[2 + i * 3] = rec.funcIdx;
      } else {
        var hid = nat.hostEntryMap.get(rec);
        if (hid === undefined) {
          hid = nat.hostEntries.length;
          nat.hostEntries.push(rec);
          nat.hostEntryMap.set(rec, hid);
        }
        sync[1 + i * 3] = 2;
        sync[2 + i * 3] = hid;
      }
      sync[3 + i * 3] = sig;
    }
  }
  // Rebuild JS table elements from the sync array after a
  // native call / host callback (handles native grow via
  // the overflow marker + bridge re-sync).
  function wjTableSyncOut(inst, nat, ti) {
    var tb = tableBrand.get(inst.tables[ti]);
    var sync = nat.tabArrs[ti];
    if (sync[0] < 0) {
      var need = 1 + (-sync[0]) * 3;
      while (sync.length < need) sync.push(0);
      tokWasm(8, nat.id, nat.tabArrs);
    }
    var len = sync[0];
    tb.elements.length = len;
    for (var i = 0; i < len; i++) {
      var kind = sync[1 + i * 3];
      var a = sync[2 + i * 3];
      if (kind === 1) tb.elements[i] = inst.funcs[a];
      else if (kind === 2)
        tb.elements[i] = nat.hostEntries[a] || null;
      else tb.elements[i] = null;
    }
  }
  // Refresh sync-in arrays from JS state (visible globals,
  // memories, tables) before a native call, and after a
  // host callback returns (callback mutations included).
  function wjPrepareSyncIn(inst, nat) {
    var ctx = inst.module.ctx;
    for (var gi = 0; gi < ctx.globals.length; gi++) {
      if (!nat.globVis[gi]) continue;
      var gb = globalBrand.get(inst.globals[gi]);
      wjValToArr(gb.value, gb.type, nat.globSync, gi * 2);
    }
    for (var mi = 0; mi < ctx.memories.length; mi++)
      if (nat.memVis[mi]) wjMemBytes(inst, nat, mi);
    for (var ti = 0; ti < ctx.tables.length; ti++)
      if (nat.tabVis[ti]) wjTableSyncIn(inst, nat, ti);
  }
  // Apply sync-out arrays to JS state after a native call,
  // and before a host callback runs (so the callback sees
  // current memory/globals/tables).
  function wjApplySyncOut(inst, nat) {
    var ctx = inst.module.ctx;
    for (var gi = 0; gi < ctx.globals.length; gi++) {
      if (!nat.globVis[gi]) continue;
      var gb = globalBrand.get(inst.globals[gi]);
      gb.value = wjArrToVal(nat.globSync, gi * 2, gb.type);
    }
    for (var mi = 0; mi < ctx.memories.length; mi++)
      if (nat.memVis[mi]) wjMemBytesOut(inst, nat, mi);
    for (var ti = 0; ti < ctx.tables.length; ti++)
      if (nat.tabVis[ti]) wjTableSyncOut(inst, nat, ti);
  }
  // Host callback from native code (dispatch events 1/2):
  // memory.grow and import/host-entry calls with exact
  // interpreter semantics via invokeRecord.
  function wjHostFn(inst, nat, event, index, hostArgs,
                    hostRes) {
    wjApplySyncOut(inst, nat);
    var status = 0;
    if (event === 1) {
      var mb = memoryBrand.get(inst.memories[index]);
      hostRes[0] = growMemory(mb, hostArgs[0] >>> 0, false);
      if (nat.memVis[index]) wjMemBytes(inst, nat, index);
    } else {
      var rec = nat.hostEntries[index];
      if (!rec) {
        status = 12;
      } else {
        var args = rec.type.params.map(function (t, i) {
          return wjArrToVal(hostArgs, i * 2, t);
        });
        try {
          var results = invokeRecord(rec, args);
          rec.type.results.forEach(function (t, i) {
            wjValToArr(results[i], t, hostRes, i * 2);
          });
        } catch (e) {
          if (e && e.__jsThrown) {
            nat.thrown = e.value;
            status = 10;
          } else if (e && e.__wasmTrap) {
            status = 13;
            for (var code in WJ_TRAP_MSG) {
              if (WJ_TRAP_MSG[code] === e.message)
                status = Number(code);
            }
            if (status === 13) nat.thrown = e;
          } else {
            nat.thrown = e;
            status = 13;
          }
        }
      }
    }
    wjPrepareSyncIn(inst, nat);
    return status;
  }
  function wjTryNative(inst) {
    if (!tokWasm) return;
    if (G.__tokWasmForceFallback) {
      wjStats.fallbacks++;
      return;
    }
    var mod = inst.module, ctx = mod.ctx;
    if (mod.natModuleId === undefined) {
      var id;
      try {
        id = tokWasm(0, wjSerialize(mod));
      } catch (e) {
        id = -1; // serializer guard: interpreter fallback
      }
      mod.natModuleId = id;
      if (id <= 0) {
        wjStats.deopts++;
        wjStats.lastReason = -id;
      }
    }
    if (mod.natModuleId <= 0) {
      wjStats.fallbacks++;
      return;
    }
    var exported = { memory: {}, table: {}, global: {} };
    mod.exports.forEach(function (e) {
      if (exported[e.kind]) exported[e.kind][e.index] = true;
    });
    var nat = {
      id: 0, thrown: undefined,
      hostEntries: [], hostEntryMap: new Map(),
      argArr: wjZeros(64), resArr: wjZeros(64),
      hostArgs: wjZeros(64), hostRes: wjZeros(64),
      globSync: wjZeros(ctx.globals.length * 2),
      globVis: [], memVis: [], tabVis: [],
      memArrs: [], memDirect: [], memShadow: [],
      tabArrs: []
    };
    for (var fi = 0; fi < ctx.importedFuncs; fi++) {
      nat.hostEntryMap.set(inst.funcs[fi], fi);
      nat.hostEntries.push(inst.funcs[fi]);
    }
    var spec = [ctx.globals.length];
    ctx.globals.forEach(function (g, gi) {
      var vis = gi < ctx.importedGlobals ||
                !!exported.global[gi];
      nat.globVis.push(vis);
      var gb = globalBrand.get(inst.globals[gi]);
      var pair = [0, 0];
      wjValToArr(gb.value, gb.type, pair, 0);
      spec.push(vis ? 1 : 0, pair[0], pair[1]);
    });
    spec.push(ctx.memories.length);
    ctx.memories.forEach(function (m, mi) {
      var vis = mi < ctx.importedMemories ||
                !!exported.memory[mi];
      nat.memVis.push(vis);
      var mb = memoryBrand.get(inst.memories[mi]);
      spec.push(vis ? 1 : 0, mb.bytes.length / 65536,
                mb.maximum === null ? -1 : mb.maximum);
      wjMemBytes(inst, nat, mi);
    });
    spec.push(ctx.tables.length);
    ctx.tables.forEach(function (t, ti) {
      var vis = ti < ctx.importedTables ||
                !!exported.table[ti];
      nat.tabVis.push(vis);
      var tb = tableBrand.get(inst.tables[ti]);
      spec.push(vis ? 1 : 0, tb.elements.length,
                tb.maximum === null ? -1 : tb.maximum);
      nat.tabArrs.push([]);
      wjTableSyncIn(inst, nat, ti);
    });
    var hostFn = function (event, index, hostArgs, hostRes) {
      return wjHostFn(inst, nat, event, index, hostArgs,
                      hostRes);
    };
    // The bridge registry holds only the object id: keep
    // the closure (and every sync array, above) reachable
    // from nat for the instance's lifetime or GC reuses it.
    nat.hostFn = hostFn;
    var instId = tokWasm(1, mod.natModuleId, spec, hostFn,
                         nat.globSync, nat.memArrs,
                         nat.tabArrs, nat.hostArgs,
                         nat.hostRes);
    if (instId <= 0) {
      wjStats.deopts++;
      wjStats.fallbacks++;
      wjStats.lastReason = -instId;
      return;
    }
    nat.id = instId;
    inst.nat = nat;
  }
  function wjNativeInvoke(inst, record, args) {
    var nat = inst.nat;
    record.type.params.forEach(function (t, i) {
      wjValToArr(args[i], t, nat.argArr, i * 2);
    });
    wjPrepareSyncIn(inst, nat);
    var status = tokWasm(2, nat.id, record.funcIdx,
                         nat.argArr, nat.resArr,
                         nat.globSync, nat.memArrs,
                         nat.tabArrs);
    wjApplySyncOut(inst, nat);
    if (status === 0) {
      return record.type.results.map(function (t, i) {
        return wjArrToVal(nat.resArr, i * 2, t);
      });
    }
    if (status === 10) throw { __jsThrown: true,
                               value: nat.thrown };
    if (status === 13) throw nat.thrown;
    trap(WJ_TRAP_MSG[status] || "host/internal error");
  }

  // ---------- compile / instantiate ----------
  function bufferBytes(source) {
    var U8 = G.Uint8Array;
    if (source instanceof G.ArrayBuffer ||
        (typeof G.SharedArrayBuffer === "function" &&
         source instanceof G.SharedArrayBuffer)) {
      return new U8(source).slice();
    }
    var isView = false;
    try {
      isView = G.ArrayBuffer.isView &&
        G.ArrayBuffer.isView(source);
    } catch (e) { isView = false; }
    if (!isView && isObj(source) &&
        typeof source.byteLength === "number" &&
        typeof source.byteOffset === "number" &&
        source.buffer instanceof G.ArrayBuffer)
      isView = true;
    if (isView) {
      return new U8(source.buffer, source.byteOffset,
                    source.byteLength).slice();
    }
    throw new TypeError("WebAssembly: argument must be a " +
      "buffer source");
  }
  function compileParsed(source) {
    return validateModule(parseModule(bufferBytes(source)));
  }

  function evalConst(inst, expr) {
    var stack = [];
    expr.forEach(function (ins) {
      var op = ins[0];
      if (op === 0x41 || op === 0x42 || op === 0x43 ||
          op === 0x44) stack.push(ins[1]);
      else if (op === 0x23)
        stack.push(globalBrand.get(inst.globals[ins[1]]).value);
      else if (op === 0xd0) stack.push(null);
      else if (op === 0xd2) stack.push(inst.funcs[ins[1]]);
      else {
        var b = stack.pop(), a = stack.pop();
        if (op === 0x6a) stack.push((a + b) | 0);
        else if (op === 0x6b) stack.push((a - b) | 0);
        else if (op === 0x6c) stack.push(Math.imul(a, b));
        else if (op === 0x7c) stack.push(i64(a + b));
        else if (op === 0x7d) stack.push(i64(a - b));
        else if (op === 0x7e) stack.push(i64(a * b));
      }
    });
    return stack[0];
  }

  function instantiateModule(mod, importObject) {
    var ctx = mod.ctx;
    if (importObject === undefined) {
      if (mod.imports.length > 0)
        throw new TypeError("WebAssembly.Instance: " +
          "import object is required");
      importObject = {};
    }
    if (!isObj(importObject))
      throw new TypeError("WebAssembly.Instance: " +
        "import object must be an object");
    var inst = {
      module: mod, funcs: [], tables: [], memories: [],
      globals: [], tags: [], exports: null,
      elemsState: [], datasState: [], self: null
    };
    mod.imports.forEach(function (im) {
      var moduleObj = importObject[im.module];
      if (!isObj(moduleObj))
        throw new TypeError("WebAssembly.Instance: " +
          "import object field '" + im.module +
          "' is not an object");
      var value = moduleObj[im.name];
      if (value === undefined)
        linkFail("import '" + im.module + "." + im.name +
          "' is undefined");
      if (im.kind === "function") {
        if (typeof value !== "function")
          linkFail("import '" + im.module + "." + im.name +
            "' is not a function");
        var existing = funcBrand.get(value);
        var declared = ctx.types[im.typeIdx];
        if (existing) {
          if (!sameType(existing.type, declared))
            linkFail("imported function type mismatch");
          inst.funcs.push(existing);
        } else {
          inst.funcs.push({ type: declared, importFn: value,
            instance: null, index: -1, js: null });
        }
      } else if (im.kind === "memory") {
        var mb = isObj(value) ? memoryBrand.get(value)
                              : undefined;
        if (!mb)
          linkFail("import '" + im.module + "." + im.name +
            "' is not a Memory");
        var pages = mb.bytes.length / 65536;
        if (pages < im.memory.initial)
          linkFail("imported memory is smaller than declared");
        if (im.memory.maximum !== null &&
            (mb.maximum === null ||
             mb.maximum > im.memory.maximum))
          linkFail("imported memory maximum mismatch");
        if (im.memory.shared)
          throw new TypeError("shared memory (threads) " +
            "is not supported");
        inst.memories.push(value);
      } else if (im.kind === "table") {
        var tb = isObj(value) ? tableBrand.get(value)
                              : undefined;
        if (!tb)
          linkFail("import '" + im.module + "." + im.name +
            "' is not a Table");
        if (tb.elemType !== im.table.elemType)
          linkFail("imported table element type mismatch");
        if (tb.elements.length < im.table.initial)
          linkFail("imported table is smaller than declared");
        if (im.table.maximum !== null &&
            (tb.maximum === null ||
             tb.maximum > im.table.maximum))
          linkFail("imported table maximum mismatch");
        inst.tables.push(value);
      } else if (im.kind === "global") {
        var gb = isObj(value) ? globalBrand.get(value)
                              : undefined;
        if (!gb)
          linkFail("import '" + im.module + "." + im.name +
            "' is not a Global");
        if (gb.type !== im.global.type ||
            gb.mutable !== im.global.mutable)
          linkFail("imported global type mismatch");
        inst.globals.push(value);
      } else if (im.kind === "tag") {
        var tgb = isObj(value) ? tagBrand.get(value)
                               : undefined;
        if (!tgb)
          linkFail("import '" + im.module + "." + im.name +
            "' is not a Tag");
        var want = ctx.types[im.typeIdx].params;
        if (tgb.params.length !== want.length ||
            tgb.params.some(function (t, i) {
              return t !== want[i];
            }))
          linkFail("imported tag type mismatch");
        inst.tags.push(value);
      }
    });
    // Defined entities.
    mod.funcTypeIdxs.forEach(function (typeIdx, i) {
      inst.funcs.push({ type: ctx.types[typeIdx],
        importFn: null, instance: inst, index: i, js: null });
    });
    mod.tables.forEach(function (t) {
      inst.tables.push(makeTable(t.elemType, t.initial,
                                 t.maximum));
    });
    mod.memories.forEach(function (m) {
      if (m.shared)
        throw new TypeError("shared memory (threads) " +
          "is not supported");
      inst.memories.push(makeMemory(m.initial, m.maximum));
    });
    mod.globals.forEach(function (g) {
      inst.globals.push(makeGlobal(g.type, g.mutable,
                                   defaultValue(g.type)));
    });
    mod.tagTypeIdxs.forEach(function (typeIdx) {
      inst.tags.push(makeTag(ctx.types[typeIdx].params.slice()));
    });
    inst.funcs.forEach(function (rec, i) {
      if (rec.funcIdx === undefined) rec.funcIdx = i;
    });
    // Global initializers (imported globals + ref.func).
    mod.globals.forEach(function (g, i) {
      globalBrand.get(
        inst.globals[ctx.importedGlobals + i]).value =
        evalConst(inst, g.init);
    });
    // Element segments.
    mod.elems.forEach(function (seg) {
      var items = seg.items.map(function (item) {
        return item.func !== undefined
          ? inst.funcs[item.func]
          : evalConst(inst, item.expr);
      });
      var state = { items: items,
                    dropped: seg.mode === "declarative" };
      if (state.dropped) state.items = [];
      inst.elemsState.push(state);
      if (seg.mode === "active") {
        var offset = evalConst(inst, seg.offset) >>> 0;
        var tb = tableBrand.get(inst.tables[seg.table]);
        if (offset + items.length > tb.elements.length)
          trap("element segment out of bounds");
        items.forEach(function (v, i) {
          tb.elements[offset + i] = v;
        });
        state.dropped = true;
        state.items = [];
      }
    });
    // Data segments.
    mod.datas.forEach(function (seg) {
      var state = { bytes: seg.bytes, dropped: false };
      inst.datasState.push(state);
      if (seg.mode === "active") {
        var offset = evalConst(inst, seg.offset) >>> 0;
        var mb = memoryBrand.get(inst.memories[seg.memory]);
        if (offset + seg.bytes.length > mb.bytes.length)
          trap("data segment out of bounds");
        mb.bytes.set(seg.bytes, offset);
        state.dropped = true;
        state.bytes = new G.Uint8Array(0);
      }
    });
    // Exports (frozen, WebIDL-shaped).
    var exportsObj = {};
    mod.exports.forEach(function (e) {
      var value;
      if (e.kind === "function")
        value = funcJs(inst.funcs[e.index]);
      else if (e.kind === "table") value = inst.tables[e.index];
      else if (e.kind === "memory")
        value = inst.memories[e.index];
      else if (e.kind === "global")
        value = inst.globals[e.index];
      else value = inst.tags[e.index];
      Object.defineProperty(exportsObj, e.name, {
        value: value, writable: true, enumerable: true,
        configurable: true
      });
    });
    inst.exports = Object.freeze(exportsObj);
    wjTryNative(inst);
    if (mod.start !== null) {
      try {
        invokeFromJs(inst.funcs[mod.start], []);
      } catch (e) {
        if (inst.nat) tokWasm(6, inst.nat.id);
        throw e;
      }
    }
    return inst;
  }

  // ---------- namespace ----------
  function moduleArg(v, what) {
    if (!isObj(v) || !moduleBrand.has(v))
      throw new TypeError(what + ": argument must be a Module");
    return moduleBrand.get(v);
  }
  def(Module, "imports", function (module) {
    var mod = moduleArg(module, "WebAssembly.Module.imports");
    return mod.imports.map(function (im) {
      return { module: im.module, name: im.name,
               kind: im.kind };
    });
  });
  def(Module, "exports", function (module) {
    var mod = moduleArg(module, "WebAssembly.Module.exports");
    return mod.exports.map(function (e) {
      return { name: e.name, kind: e.kind };
    });
  });
  def(Module, "customSections", function (module, name) {
    var mod = moduleArg(module,
      "WebAssembly.Module.customSections");
    var wanted = String(name);
    return mod.customSections
      .filter(function (s) { return s.name === wanted; })
      .map(function (s) {
        var buf = new G.ArrayBuffer(s.bytes.length);
        new G.Uint8Array(buf).set(s.bytes);
        return buf;
      });
  });

  function validateFn(source) {
    var bytes = bufferBytes(source);
    try {
      validateModule(parseModule(bytes));
      return true;
    } catch (e) {
      if (e instanceof CompileError) return false;
      throw e;
    }
  }
  function compileFn(source) {
    return Promise.resolve().then(function () {
      var m = Object.create(Module.prototype);
      moduleBrand.set(m, compileParsed(source));
      return m;
    });
  }
  function instantiateFn(source, importObject) {
    return Promise.resolve().then(function () {
      if (isObj(source) && moduleBrand.has(source)) {
        return new Instance(source, importObject);
      }
      var m = Object.create(Module.prototype);
      moduleBrand.set(m, compileParsed(source));
      return { module: m,
               instance: new Instance(m, importObject) };
    });
  }
  function streamingBytes(source) {
    return Promise.resolve(source).then(function (resp) {
      if (!resp || typeof resp.arrayBuffer !== "function" ||
          !resp.headers ||
          typeof resp.headers.get !== "function")
        throw new TypeError("WebAssembly streaming: " +
          "argument must be a Response or a promise of one");
      var ct = resp.headers.get("content-type");
      if (ct === null ||
          String(ct).trim().toLowerCase() !==
            "application/wasm")
        throw new TypeError("WebAssembly response has " +
          "unsupported MIME type '" + String(ct) + "'");
      return resp.arrayBuffer();
    });
  }
  function compileStreamingFn(source) {
    return streamingBytes(source).then(function (bytes) {
      var m = Object.create(Module.prototype);
      moduleBrand.set(m, compileParsed(bytes));
      return m;
    });
  }
  function instantiateStreamingFn(source, importObject) {
    return compileStreamingFn(source).then(function (m) {
      return { module: m,
               instance: new Instance(m, importObject) };
    });
  }
  defLen(validateFn, 1);
  defLen(compileFn, 1);
  defLen(instantiateFn, 1);
  defLen(compileStreamingFn, 1);
  defLen(instantiateStreamingFn, 1);

  var WA = {};
  Object.defineProperty(WA, Symbol.toStringTag, {
    value: "WebAssembly", writable: false,
    enumerable: false, configurable: true
  });
  def(WA, "compile", compileFn);
  def(WA, "compileStreaming", compileStreamingFn);
  def(WA, "instantiate", instantiateFn);
  def(WA, "instantiateStreaming", instantiateStreamingFn);
  def(WA, "validate", validateFn);
  def(WA, "Module", Module);
  def(WA, "Instance", Instance);
  def(WA, "Memory", Memory);
  def(WA, "Table", Table);
  def(WA, "Global", Global);
  def(WA, "Tag", Tag);
  def(WA, "Exception", WasmException);
  def(WA, "CompileError", CompileError);
  def(WA, "LinkError", LinkError);
  def(WA, "RuntimeError", RuntimeError);
  def(WA, "JSTag", JSTagObj);
  Object.defineProperty(G, "WebAssembly", {
    value: WA, writable: true, enumerable: false,
    configurable: true
  });
  if (tokWasm) {
    // Test hook: tok-wasm counters (compiled modules,
    // instances, native calls, host events, deopts, last
    // reason, traps, sync bytes) + family fallback count.
    Object.defineProperty(G, "__tokWasmStats", {
      value: function () {
        var arr = [0, 0, 0, 0, 0, 0, 0, 0];
        tokWasm(7, arr);
        return {
          modulesCompiled: arr[0], instances: arr[1],
          nativeCalls: arr[2], hostEvents: arr[3],
          deopts: arr[4], lastReason: arr[5],
          traps: arr[6], syncBytes: arr[7],
          fallbacks: wjStats.fallbacks
        };
      },
      writable: true, enumerable: false, configurable: true
    });
  }
})();

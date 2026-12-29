// Intl depth + explicit resource management family
// (Tok-js/Pluto JS depth slice A, 2026-12-29).
//
// ONE implementation, run verbatim in both engines
// (house family precedent): QuickJS installs it last in
// every realm (bindings/api178.rs, after
// web_tail49_family.js); tok-js evals it as prelude
// parts 49/50/51/52 (build.rs splits at the markers
// below for bytecode budget, R16 lesson). The tok
// worker overlay turns the page realm into a worker,
// so workers/SW inherit the same surface.
//
// What is real, and where it came from:
// * Intl: tok-js/runtime/intl.js verbatim (only its
//   header note about Pluto updated). That replaces
//   tail_family.js's en-US-only Intl (removed there)
//   and overwrites the shallow api178.js/dom_prelude.js
//   stubs, which stay as dead fallbacks for now.
//   Honest locale data, not full CLDR: full formatting
//   rules for en (US/GB/IN grouping), de, fr, es, it,
//   pt, nl, ja, zh, ko, ru, pl, ar, sv/fi/da
//   collation tailoring, plural rules for ~14
//   languages, ~30 IANA time zones with DST. A locale
//   outside the data resolves to en-US and says so in
//   resolvedOptions; non-gregory calendars and
//   unknown time zones throw RangeError.
//   Number/BigInt/Date toLocaleString route through
//   it; String localeCompare is patched through
//   Intl.Collator at the end of this file (the tok-js
//   CLI relies on engine tailoring instead; QuickJS's
//   native localeCompare ignores the locale, so the
//   patch keeps both Pluto engines identical). The
//   head also installs a deterministic
//   String.localeCompare shim before the Intl
//   section, because intlCollate delegates to the
//   engine's localeCompare and QuickJS/tok-js
//   disagree there (QuickJS: "ä" > "z" in en;
//   tok-js sorts ä near a). Both engines capture
//   the shim, so Collator results match.
// * `using` / `await using` disposal helpers
//   (__tokUsingStack/Add/Dispose/Caught/DisposeAsync/
//   CaughtAsync, locked globals) plus
//   DisposableStack/AsyncDisposableStack: verbatim
//   from tok-js/runtime/prelude.js. tok-js compiles
//   `using` declarations to these helpers, so page
//   code can use them now; QuickJS cannot parse
//   `using` yet, so there the helpers/stacks are
//   present but the syntax still throws SyntaxError
//   (engine limit, stated not hidden).
// * Symbol.dispose/asyncDispose and SuppressedError
//   are defined only when the engine lacks them
//   (tok-js has all three natively; QuickJS may not).
(function () {
  "use strict";
  var G = globalThis;
  // defGlobal/defMethod/defGetter: tok-js prelude
  // semantics (intl.js is written against them).
  function defGlobal(name, value, enumerable) {
    if (typeof value === "function" &&
        (value.name === "" || value.name === name + "Fn")) {
      try {
        Object.defineProperty(value, "name",
          { value: name, configurable: true });
      } catch (e) {}
    }
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: !!enumerable
    });
  }
  function defMethod(obj, name, fn) {
    if (typeof fn === "function" && fn.name === "") {
      try {
        Object.defineProperty(fn, "name", {
          value: typeof name === "string" ? name
            : "[" + String(name) + "]",
          configurable: true
        });
      } catch (e) {}
    }
    Object.defineProperty(obj, name, {
      value: fn, writable: true, configurable: true,
      enumerable: false
    });
  }
  function defGetter(obj, name, get) {
    if (typeof get === "function" && get.name === "") {
      try {
        Object.defineProperty(get, "name", {
          value: "get " + (typeof name === "string" ? name
            : "[" + String(name) + "]"),
          configurable: true
        });
      } catch (e) {}
    }
    Object.defineProperty(obj, name, {
      get: get, configurable: true, enumerable: false
    });
  }

  // ---- deterministic localeCompare for intlCollate ----
  // Basic UCA-ish ordering: primary = case/accent
  // folded letters (numeric runs compared by value
  // when asked), then accent, then case tie-breaks
  // per sensitivity/caseFirst. intlCollate's sv/fi,
  // da and es tailoring runs before this, as
  // z\uFFFF / n\uFFFF rewrites this fold preserves.
  (function () {
    var FOLD = { "æ": "ae", "œ": "oe", "ø": "o",
      "å": "a", "ä": "a", "ö": "o", "ü": "u",
      "ß": "ss", "ñ": "n", "ç": "c", "ş": "s",
      "ğ": "g", "ı": "i", "đ": "d", "ł": "l",
      "þ": "th", "ð": "d" };
    function fold(s) {
      var lower = s.toLowerCase();
      var out = "";
      for (var i = 0; i < lower.length; i++) {
        var c = lower[i];
        out += FOLD[c] || c;
      }
      try {
        out = out.normalize("NFD")
          .replace(/[\u0300-\u036f]/g, "");
      } catch (e) { /* no normalize: fold map only */ }
      return out;
    }
    function cmpStr(a, b) {
      return a < b ? -1 : a > b ? 1 : 0;
    }
    function cmpPrimary(a, b, numeric) {
      if (!numeric) return cmpStr(a, b);
      var pa = a.split(/(\d+)/), pb = b.split(/(\d+)/);
      for (var i = 0; i < pa.length && i < pb.length;
           i++) {
        var x = pa[i], y = pb[i];
        if (/^\d+$/.test(x) && /^\d+$/.test(y)) {
          var nx = x.replace(/^0+/, ""),
            ny = y.replace(/^0+/, "");
          if (nx.length !== ny.length)
            return nx.length < ny.length ? -1 : 1;
          var r = cmpStr(nx, ny);
          if (r) return r;
          if (x.length !== y.length)
            return x.length < y.length ? -1 : 1;
        } else {
          var r2 = cmpStr(x, y);
          if (r2) return r2;
        }
      }
      return pa.length < pb.length ? -1
        : pa.length > pb.length ? 1 : 0;
    }
    defMethod(String.prototype, "localeCompare",
      function (that, locales, options) {
        void locales;
        var a = String(this), b = String(that);
        var opts = options || {};
        var sensitivity = opts.sensitivity || "variant";
        var r = cmpPrimary(fold(a), fold(b),
          !!opts.numeric);
        if (r || sensitivity === "base") return r;
        if (sensitivity === "accent" ||
            sensitivity === "variant") {
          r = cmpStr(a.toLowerCase(), b.toLowerCase());
          if (r || sensitivity === "accent") return r;
        }
        // case tie-break (case/variant sensitivity)
        if (a === b) return 0;
        var upperFirst = opts.caseFirst === "upper";
        for (var i = 0; i < a.length && i < b.length;
             i++) {
          if (a[i] !== b[i] &&
              a[i].toLowerCase() === b[i].toLowerCase()) {
            var aUpper = a[i] === a[i].toUpperCase();
            return (aUpper === upperFirst) ? -1 : 1;
          }
        }
        return cmpStr(a, b);
      });
  })();

  // ---- Symbol.dispose / SuppressedError (if missing) ----
  [["dispose", "Symbol.dispose"],
   ["asyncDispose", "Symbol.asyncDispose"]].forEach(
    function (pair) {
      if (typeof Symbol[pair[0]] !== "symbol") {
        try {
          Object.defineProperty(Symbol, pair[0], {
            value: Symbol(pair[1]), writable: false,
            enumerable: false, configurable: false
          });
        } catch (e) { /* locked Symbol */ }
      }
    });
  if (typeof G.SuppressedError !== "function") {
    var SuppressedErrorCtor = function (error, suppressed,
                                        message) {
      if (!new.target)
        throw new TypeError(
          "Constructor SuppressedError requires 'new'");
      var self = new Error(message === undefined
        ? "" : String(message));
      Object.setPrototypeOf(self,
        SuppressedErrorCtor.prototype);
      Object.defineProperty(self, "error", {
        value: error, writable: true, enumerable: false,
        configurable: true
      });
      Object.defineProperty(self, "suppressed", {
        value: suppressed, writable: true,
        enumerable: false, configurable: true
      });
      return self;
    };
    Object.setPrototypeOf(SuppressedErrorCtor, Error);
    SuppressedErrorCtor.prototype =
      Object.create(Error.prototype);
    Object.defineProperty(
      SuppressedErrorCtor.prototype, "constructor", {
        value: SuppressedErrorCtor, writable: true,
        enumerable: false, configurable: true
      });
    Object.defineProperty(
      SuppressedErrorCtor.prototype, "name", {
        value: "SuppressedError", writable: true,
        enumerable: false, configurable: true
      });
    Object.defineProperty(
      SuppressedErrorCtor.prototype, "message", {
        value: "", writable: true, enumerable: false,
        configurable: true
      });
    defGlobal("SuppressedError", SuppressedErrorCtor,
      false);
  }

  // ---- Explicit resource management ----
  // `using` / `await using` declarations compile to a hidden
  // resource stack per scope: __tokUsingAdd validates the
  // value and captures its dispose method at registration
  // (before the binding is initialised, so a dispose getter
  // still sees the binding in TDZ), and the dispose helpers
  // run the stack in reverse order at scope exit, aggregating
  // errors into SuppressedError chains exactly as
  // DisposeResources does. Async disposal yields a microtask
  // iff an `await using` registration actually executed
  // (even for null, which adds no entry); a scope where only
  // plain `using` resources registered -- or none did, e.g.
  // break before the declaration -- disposes synchronously
  // and the async helpers return undefined so the compiler
  // skips the await. Registration that throws does not set
  // the flag.
  // Entries are [method, value, awaitResult]: awaitResult is
  // true for `await using` resources (including the sync
  // Symbol.dispose fallback, whose result is awaited) and
  // false for plain `using` resources in a mixed block.
  function usingGetMethod(value, isAsync) {
    if (value === null || value === undefined) return null;
    if (typeof value !== "object" &&
        typeof value !== "function")
      throw new TypeError(
        "An object is expected with `using` declarations");
    var method;
    if (isAsync) {
      method = value[Symbol.asyncDispose];
      if (method === undefined || method === null) {
        method = value[Symbol.dispose];
        if (typeof method !== "function")
          throw new TypeError(
            "Symbol(Symbol.dispose) is not a function");
        return [method, value, true];
      }
      if (typeof method !== "function")
        throw new TypeError(
          "Symbol(Symbol.asyncDispose) is not a function");
      return [method, value, true];
    }
    method = value[Symbol.dispose];
    if (typeof method !== "function")
      throw new TypeError(
        "Symbol(Symbol.dispose) is not a function");
    return [method, value, false];
  }
  function usingDisposeSync(stack, hasExc, exc) {
    var list = stack.list;
    stack.list = [];
    stack.asyncSeen = false;
    var thrown = exc, hasThrown = hasExc;
    for (var i = list.length - 1; i >= 0; i--) {
      try { list[i][0].call(list[i][1]); }
      catch (e) {
        thrown = hasThrown
          ? new SuppressedError(e, thrown) : e;
        hasThrown = true;
      }
    }
    if (hasThrown) throw thrown;
    return undefined;
  }
  function usingDisposeAsync(stack, hasExc, exc) {
    var needAsync = stack.asyncSeen;
    stack.asyncSeen = false;
    if (!needAsync) return usingDisposeSync(stack, hasExc, exc);
    var list = stack.list;
    stack.list = [];
    return (async function () {
      var thrown = exc, hasThrown = hasExc;
      for (var i = list.length - 1; i >= 0; i--) {
        try {
          var r = list[i][0].call(list[i][1]);
          if (list[i][2]) await r;
        } catch (e) {
          thrown = hasThrown
            ? new SuppressedError(e, thrown) : e;
          hasThrown = true;
        }
      }
      // Caught path: resolve to the error the compiler must
      // throw (the original, or the SuppressedError chain).
      if (hasExc) return thrown;
      if (hasThrown) throw thrown;
      return undefined;
    })();
  }
  [["__tokUsingStack", function () { return { list: [], asyncSeen: false }; }],
   ["__tokUsingAdd", function (stack, value, isAsync) {
      var entry = usingGetMethod(value, isAsync);
      if (isAsync) stack.asyncSeen = true;
      if (entry) stack.list.push(entry);
      return value;
    }],
   ["__tokUsingDispose", function (stack) {
      return usingDisposeSync(stack, false, undefined);
    }],
   ["__tokUsingCaught", function (stack, exc) {
      return usingDisposeSync(stack, true, exc);
    }],
   ["__tokUsingDisposeAsync", function (stack) {
      return usingDisposeAsync(stack, false, undefined);
    }],
   ["__tokUsingCaughtAsync", function (stack, exc) {
      return usingDisposeAsync(stack, true, exc);
    }]].forEach(function (pair) {
    Object.defineProperty(globalThis, pair[0], {
      value: pair[1], writable: false, configurable: false,
      enumerable: false
    });
  });

  // ---- DisposableStack / AsyncDisposableStack ----
  function makeDisposableStack(async) {
    var state = new WeakMap();
    var name = async ? "AsyncDisposableStack" : "DisposableStack";
    function Stack() {
      if (!new.target)
        throw new TypeError(
          "Constructor " + name + " requires 'new'");
      state.set(this, { disposed: false, stack: [] });
    }
    function st(self, method) {
      var v = state.get(self);
      if (!v)
        throw new TypeError(name + ".prototype." + method +
          " called on incompatible receiver");
      return v;
    }
    function live(self, method) {
      var v = st(self, method);
      if (v.disposed)
        throw new ReferenceError("Cannot call " + name +
          ".prototype." + method +
          " on an already-disposed " + name);
      return v;
    }
    defMethod(Stack.prototype, "use", function (value) {
      var v = live(this, "use");
      var entry = usingGetMethod(value, async);
      if (entry) {
        var method = entry[0];
        v.stack.push(function () {
          return method.call(value);
        });
      }
      return value;
    });
    if (async) {
      defMethod(Stack.prototype, "disposeAsync", function () {
        var v;
        try { v = st(this, "disposeAsync"); }
        catch (e) { return Promise.reject(e); }
        if (v.disposed) return Promise.resolve(undefined);
        v.disposed = true;
        var stack = v.stack;
        v.stack = [];
        if (!stack.length)
          return Promise.resolve(undefined);
        return (async function () {
          var thrown, hasThrown = false;
          for (var i = stack.length - 1; i >= 0; i--) {
            try { await stack[i](); }
            catch (e) {
              thrown = hasThrown
                ? new SuppressedError(e, thrown) : e;
              hasThrown = true;
            }
          }
          if (hasThrown) throw thrown;
          return undefined;
        })();
      });
      defMethod(Stack.prototype, Symbol.asyncDispose, function () {
        return this.disposeAsync();
      });
    } else {
      defMethod(Stack.prototype, "dispose", function () {
        var v = st(this, "dispose");
        if (v.disposed) return undefined;
        v.disposed = true;
        var stack = v.stack;
        v.stack = [];
        var thrown, hasThrown = false;
        for (var i = stack.length - 1; i >= 0; i--) {
          try { stack[i](); }
          catch (e) {
            thrown = hasThrown
              ? new SuppressedError(e, thrown) : e;
            hasThrown = true;
          }
        }
        if (hasThrown) throw thrown;
        return undefined;
      });
      defMethod(Stack.prototype, Symbol.dispose, function () {
        return this.dispose();
      });
    }
    defMethod(Stack.prototype, "adopt", function (value, fn) {
      var v = live(this, "adopt");
      if (typeof fn !== "function")
        throw new TypeError(String(fn) + " is not a function");
      v.stack.push(function () { return fn(value); });
      return value;
    });
    defMethod(Stack.prototype, "defer", function (fn) {
      var v = live(this, "defer");
      if (typeof fn !== "function")
        throw new TypeError(String(fn) + " is not a function");
      v.stack.push(function () { return fn(); });
      return undefined;
    });
    defMethod(Stack.prototype, "move", function () {
      var v = live(this, "move");
      var out = new Stack();
      state.get(out).stack = v.stack;
      v.stack = [];
      v.disposed = true;
      return out;
    });
    defGetter(Stack.prototype, "disposed", function () {
      return st(this, "disposed").disposed;
    });
    try {
      Object.defineProperty(Stack.prototype, Symbol.toStringTag, {
        value: name, writable: false, configurable: true,
        enumerable: false
      });
    } catch (e) {}
    try {
      Object.defineProperty(Stack, "name",
        { value: name, configurable: true });
    } catch (e) {}
    Object.defineProperty(Stack, "prototype", {
      value: Stack.prototype, writable: false,
      enumerable: false, configurable: false
    });
    defGlobal(name, Stack, false);
    return Stack;
  }
  makeDisposableStack(false);
  makeDisposableStack(true);

  // ---- Intl (ECMA-402 core) ----
  // Honest locale data, not full CLDR: full formatting rules
  // for en (US/GB/IN grouping), de, fr, es, it, pt, nl, ja,
  // zh, ko, ru, pl, ar (digits/separators), sv/fi/da/es
  // collation tailoring, plural rules for ~14 languages, and
  // a rule table for ~30 IANA time zones. A requested locale
  // outside the data resolves to en-US (stated in
  // resolvedOptions), never silently pretends. Unsupported
  // calendars/time zones throw RangeError. (Pluto copy:
  // this is that shared layer, wired into the page realm
  // by intl_family.js; see the file header.)
  var intlBrand = new WeakMap();
  var INTL_LANGS = ["en", "de", "fr", "es", "it", "pt", "nl",
    "ja", "zh", "ko", "ru", "pl", "ar", "sv", "fi", "da"];
  function intlRange(msg) { throw new RangeError(msg); }
  function intlType(msg) { throw new TypeError(msg); }

  // BCP 47 parsing/canonicalisation (structural; no registry
  // validation beyond shape, grandfathered tags mapped).
  var INTL_GRANDFATHERED = {
    "i-klingon": "tlh", "i-pwn": "pwn", "i-tao": "tao",
    "i-tay": "tay", "i-tsu": "tsu", "zh-guoyu": "cmn",
    "zh-hakka": "hak", "zh-min-nan": "nan", "zh-xiang": "hsn",
    "art-lojban": "jbo", "cel-gaulish": "xtg",
    "no-bok": "nb", "no-nyn": "nn", "zh-min": "zh-min"
  };
  function intlParseLocale(tag) {
    if (typeof tag !== "string") {
      if (tag && typeof tag === "object" &&
          typeof tag.toString === "function")
        tag = String(tag);
      else intlType("Incorrect locale information provided");
    }
    var orig = tag;
    tag = tag.replace(/_/g, "-");
    var lower = tag.toLowerCase();
    if (INTL_GRANDFATHERED[lower]) tag = INTL_GRANDFATHERED[lower];
    var parts = tag.split("-");
    if (!/^[A-Za-z]{2,8}$/.test(parts[0]) ||
        parts.some(function (p) { return p === ""; }))
      intlRange("Incorrect locale information provided");
    var lang = parts[0].toLowerCase();
    if (lang === "iw") lang = "he";
    else if (lang === "in") lang = "id";
    else if (lang === "ji") lang = "yi";
    var out = { language: lang, script: undefined,
      region: undefined, variants: [], extensions: {},
      privateUse: undefined };
    var i = 1;
    if (i < parts.length && /^[A-Za-z]{4}$/.test(parts[i])) {
      out.script = parts[i][0].toUpperCase() +
        parts[i].slice(1).toLowerCase();
      i++;
    }
    if (i < parts.length &&
        (/^[A-Za-z]{2}$/.test(parts[i]) ||
         /^[0-9]{3}$/.test(parts[i]))) {
      out.region = parts[i].toUpperCase();
      i++;
    }
    while (i < parts.length &&
           (/^[A-Za-z0-9]{5,8}$/.test(parts[i]) ||
            /^[0-9][A-Za-z0-9]{3}$/.test(parts[i]))) {
      out.variants.push(parts[i].toLowerCase());
      i++;
    }
    while (i < parts.length) {
      var singleton = parts[i].toLowerCase();
      if (!/^[A-Za-z0-9]$/.test(singleton))
        intlRange("Incorrect locale information provided");
      i++;
      var sub = [];
      while (i < parts.length &&
             /^[A-Za-z0-9]{2,8}$/.test(parts[i])) {
        sub.push(parts[i].toLowerCase());
        i++;
      }
      if (sub.length === 0)
        intlRange("Incorrect locale information provided");
      if (singleton === "x") out.privateUse = sub.join("-");
      else out.extensions[singleton] = sub;
    }
    // -u- extension key/value pairs
    out.u = {};
    var u = out.extensions.u || [];
    for (var k = 0; k < u.length; k++) {
      if (u[k].length === 2) {
        var vals = [];
        while (k + 1 < u.length && u[k + 1].length > 2)
          vals.push(u[++k]);
        out.u[u[k]] = vals.length ? vals.join("-") : "true";
      } else {
        (out.u._attr = out.u._attr || []).push(u[k]);
      }
    }
    out.baseName = lang +
      (out.script ? "-" + out.script : "") +
      (out.region ? "-" + out.region : "") +
      (out.variants.length ? "-" + out.variants.join("-") : "");
    out.toString = function () {
      var s = this.baseName;
      var keys = Object.keys(this.extensions).sort();
      for (var e = 0; e < keys.length; e++)
        s += "-" + keys[e] + "-" +
          this.extensions[keys[e]].join("-");
      if (this.privateUse) s += "-x-" + this.privateUse;
      return s;
    };
    out.canonical = out.toString();
    return out;
  }
  function intlCanonicalLocales(locales) {
    if (locales === undefined) return [];
    var list;
    if (typeof locales === "string" ||
        (locales && typeof locales === "object" &&
         typeof locales.language === "string"))
      list = [locales];
    else if (locales && typeof locales === "object") {
      list = [];
      var len = locales.length;
      if (typeof len !== "number" || !(len >= 0))
        intlType("Incorrect locale information provided");
      for (var i = 0; i < len; i++)
        if (i in locales) list.push(locales[i]);
    } else intlType("Incorrect locale information provided");
    var seen = {}, out = [];
    list.forEach(function (t) {
      var c = intlParseLocale(
        t && typeof t === "object" &&
        typeof t.baseName === "string" ? t.toString() : t);
      if (!seen[c.canonical]) {
        seen[c.canonical] = 1;
        out.push(c.canonical);
      }
    });
    return out;
  }
  // Pick the first requested locale whose language we have
  // data for; resolved locale keeps the requested tag.
  function intlResolveLocale(locales) {
    var list = intlCanonicalLocales(locales);
    for (var i = 0; i < list.length; i++) {
      var p = intlParseLocale(list[i]);
      if (INTL_LANGS.indexOf(p.language) >= 0) return p;
    }
    return intlParseLocale("en-US");
  }
  function intlSupportedLocales(locales) {
    return intlCanonicalLocales(locales).filter(function (t) {
      return INTL_LANGS.indexOf(
        intlParseLocale(t).language) >= 0;
    });
  }
  function intlOptions(options, ctorName) {
    if (options === undefined) return {};
    if (options === null ||
        (typeof options !== "object" &&
         typeof options !== "function"))
      intlType("Options argument must be an object");
    return options;
  }
  function intlEnumOpt(opts, name, allowed, dflt, ctorName) {
    var v = opts[name];
    if (v === undefined) return dflt;
    v = String(v);
    if (allowed.indexOf(v) < 0)
      intlRange("Value " + v + " out of range for Intl." +
        ctorName + " options property " + name);
    return v;
  }
  function intlBoolOpt(opts, name, dflt) {
    var v = opts[name];
    return v === undefined ? dflt : !!v;
  }
  function intlIntOpt(opts, name, min, max, dflt, ctorName) {
    var v = opts[name];
    if (v === undefined) return dflt;
    v = Number(v);
    if (!isFinite(v) || Math.floor(v) !== v ||
        v < min || v > max)
      intlRange("Value " + opts[name] +
        " out of range for Intl." + ctorName +
        " options property " + name);
    return v;
  }
  // Locale data: number symbols, date names/patterns.
  // cur: [position pre/post, space between symbol and number]
  var INTL_DATA = {
    en: { group: ",", decimal: ".", percentSpace: "",
      cur: ["pre", ""], hourCycle: "h12", dateOrder: "MDY",
      dateSep: "/", timeJoiner: ", ",
      monthsLong: ["January", "February", "March", "April",
        "May", "June", "July", "August", "September",
        "October", "November", "December"],
      monthsShort: ["Jan", "Feb", "Mar", "Apr", "May", "Jun",
        "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
      monthsNarrow: ["J", "F", "M", "A", "M", "J", "J", "A",
        "S", "O", "N", "D"],
      daysLong: ["Sunday", "Monday", "Tuesday", "Wednesday",
        "Thursday", "Friday", "Saturday"],
      daysShort: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri",
        "Sat"],
      daysNarrow: ["S", "M", "T", "W", "T", "F", "S"],
      am: "AM", pm: "PM", era: ["BC", "AD"],
      compactShort: ["", "K", "M", "B", "T"],
      compactLong: ["", " thousand", " million", " billion",
        " trillion"] },
    de: { hourPad: true, group: ".", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: ".", timeJoiner: " um ", fullTimeJoiner: " um ",
      monthsLong: ["Januar", "Februar", "März", "April",
        "Mai", "Juni", "Juli", "August", "September",
        "Oktober", "November", "Dezember"],
      monthsShort: ["Jan.", "Feb.", "März", "Apr.", "Mai",
        "Juni", "Juli", "Aug.", "Sep.", "Okt.", "Nov.",
        "Dez."],
      daysLong: ["Sonntag", "Montag", "Dienstag", "Mittwoch",
        "Donnerstag", "Freitag", "Samstag"],
      daysShort: ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"],
      am: "AM", pm: "PM", era: ["v. Chr.", "n. Chr."],
      compactShort: ["", "\u00A0Tsd.", "\u00A0Mio.", "\u00A0Mrd.", "\u00A0Bio."],
      compactLong: ["", " Tausend", " Millionen",
        " Milliarden", " Billionen"] },
    fr: { hourPad: true, group: " ", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: "/", timeJoiner: " à ",
      monthsLong: ["janvier", "février", "mars", "avril",
        "mai", "juin", "juillet", "août", "septembre",
        "octobre", "novembre", "décembre"],
      monthsShort: ["janv.", "févr.", "mars", "avr.", "mai",
        "juin", "juil.", "août", "sept.", "oct.", "nov.",
        "déc."],
      daysLong: ["dimanche", "lundi", "mardi", "mercredi",
        "jeudi", "vendredi", "samedi"],
      daysShort: ["dim.", "lun.", "mar.", "mer.", "jeu.",
        "ven.", "sam."],
      am: "AM", pm: "PM", era: ["av. J.-C.", "ap. J.-C."],
      compactShort: ["", " k", " M", " Md", " Bn"],
      compactLong: ["", " mille", " millions", " milliards",
        " billions"] },
    es: { minGrouping: 2, group: ".", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: "/", timeJoiner: ", ", deJoiner: true,
      monthsLong: ["enero", "febrero", "marzo", "abril",
        "mayo", "junio", "julio", "agosto", "septiembre",
        "octubre", "noviembre", "diciembre"],
      monthsShort: ["ene", "feb", "mar", "abr", "may", "jun",
        "jul", "ago", "sep", "oct", "nov", "dic"],
      daysLong: ["domingo", "lunes", "martes", "miércoles",
        "jueves", "viernes", "sábado"],
      daysShort: ["dom", "lun", "mar", "mié", "jue", "vie",
        "sáb"],
      am: "a. m.", pm: "p. m.", era: ["a. C.", "d. C."],
      compactShort: ["", " mil", " M", " mil M", " B"],
      compactLong: ["", " mil", " millones", " mil millones",
        " billones"] },
    it: { hourPad: true, minGrouping: 2, group: ".", decimal: ",", percentSpace: "",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: "/", timeJoiner: ", ",
      monthsLong: ["gennaio", "febbraio", "marzo", "aprile",
        "maggio", "giugno", "luglio", "agosto", "settembre",
        "ottobre", "novembre", "dicembre"],
      monthsShort: ["gen", "feb", "mar", "apr", "mag", "giu",
        "lug", "ago", "set", "ott", "nov", "dic"],
      daysLong: ["domenica", "lunedì", "martedì", "mercoledì",
        "giovedì", "venerdì", "sabato"],
      daysShort: ["dom", "lun", "mar", "mer", "gio", "ven",
        "sab"],
      am: "AM", pm: "PM", era: ["a.C.", "d.C."] },
    pt: { hourPad: true, group: ".", decimal: ",", percentSpace: "",
      cur: ["pre", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: "/", timeJoiner: ", ", deJoiner: true,
      monthsLong: ["janeiro", "fevereiro", "março", "abril",
        "maio", "junho", "julho", "agosto", "setembro",
        "outubro", "novembro", "dezembro"],
      monthsShort: ["jan.", "fev.", "mar.", "abr.", "mai.",
        "jun.", "jul.", "ago.", "set.", "out.", "nov.",
        "dez."],
      daysLong: ["domingo", "segunda-feira", "terça-feira",
        "quarta-feira", "quinta-feira", "sexta-feira",
        "sábado"],
      daysShort: ["dom.", "seg.", "ter.", "qua.", "qui.",
        "sex.", "sáb."],
      am: "AM", pm: "PM", era: ["a.C.", "d.C."] },
    nl: { hourPad: true, group: ".", decimal: ",", percentSpace: "",
      cur: ["pre", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: "-", timeJoiner: " om ",
      monthsLong: ["januari", "februari", "maart", "april",
        "mei", "juni", "juli", "augustus", "september",
        "oktober", "november", "december"],
      monthsShort: ["jan", "feb", "mrt", "apr", "mei", "jun",
        "jul", "aug", "sep", "okt", "nov", "dec"],
      daysLong: ["zondag", "maandag", "dinsdag", "woensdag",
        "donderdag", "vrijdag", "zaterdag"],
      daysShort: ["zo", "ma", "di", "wo", "do", "vr", "za"],
      am: "AM", pm: "PM", era: ["v.Chr.", "n.Chr."] },
    ja: { group: ",", decimal: ".", percentSpace: "",
      cur: ["pre", ""], hourCycle: "h23", dateOrder: "YMD",
      dateSep: "/", timeJoiner: " ",
      monthsLong: ["1月", "2月", "3月", "4月", "5月", "6月",
        "7月", "8月", "9月", "10月", "11月", "12月"],
      monthsShort: ["1月", "2月", "3月", "4月", "5月", "6月",
        "7月", "8月", "9月", "10月", "11月", "12月"],
      daysLong: ["日曜日", "月曜日", "火曜日", "水曜日",
        "木曜日", "金曜日", "土曜日"],
      daysShort: ["日", "月", "火", "水", "木", "金", "土"],
      am: "午前", pm: "午後", era: ["紀元前", "西暦"],
      compactShort: ["", "万", "億", "兆", "京"],
      compactLong: ["", "万", "億", "兆", "京"],
      compactBase: 10000 },
    zh: { hourPad: true, group: ",", decimal: ".", percentSpace: "",
      cur: ["pre", ""], hourCycle: "h23", dateOrder: "YMD",
      dateSep: "/", timeJoiner: " ",
      monthsLong: ["1月", "2月", "3月", "4月", "5月", "6月",
        "7月", "8月", "9月", "10月", "11月", "12月"],
      monthsShort: ["1月", "2月", "3月", "4月", "5月", "6月",
        "7月", "8月", "9月", "10月", "11月", "12月"],
      daysLong: ["星期日", "星期一", "星期二", "星期三",
        "星期四", "星期五", "星期六"],
      daysShort: ["周日", "周一", "周二", "周三", "周四",
        "周五", "周六"],
      am: "上午", pm: "下午", era: ["公元前", "公元"],
      compactShort: ["", "万", "亿", "万亿", "亿亿"],
      compactLong: ["", "万", "亿", "万亿", "亿亿"],
      compactBase: 10000 },
    ko: { group: ",", decimal: ".", percentSpace: "",
      cur: ["pre", ""], hourCycle: "h12", dateOrder: "YMD",
      dateSep: ". ", timeJoiner: " ",
      monthsLong: ["1월", "2월", "3월", "4월", "5월", "6월",
        "7월", "8월", "9월", "10월", "11월", "12월"],
      monthsShort: ["1월", "2월", "3월", "4월", "5월", "6월",
        "7월", "8월", "9월", "10월", "11월", "12월"],
      daysLong: ["일요일", "월요일", "화요일", "수요일",
        "목요일", "금요일", "토요일"],
      daysShort: ["일", "월", "화", "수", "목", "금", "토"],
      am: "오전", pm: "오후", era: ["기원전", "서기"] },
    ru: { hourPad: true, group: " ", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: ".", timeJoiner: ", ",
      monthsLong: ["января", "февраля", "марта", "апреля",
        "мая", "июня", "июля", "августа", "сентября",
        "октября", "ноября", "декабря"],
      monthsShort: ["янв.", "февр.", "мар.", "апр.", "мая",
        "июн.", "июл.", "авг.", "сент.", "окт.", "нояб.",
        "дек."],
      daysLong: ["воскресенье", "понедельник", "вторник",
        "среда", "четверг", "пятница", "суббота"],
      daysShort: ["вс", "пн", "вт", "ср", "чт", "пт", "сб"],
      am: "AM", pm: "PM", era: ["до н. э.", "н. э."] },
    pl: { hourPad: true, minGrouping: 2, group: " ", decimal: ",", percentSpace: "",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: ".", timeJoiner: ", ",
      monthsLong: ["stycznia", "lutego", "marca", "kwietnia",
        "maja", "czerwca", "lipca", "sierpnia", "września",
        "października", "listopada", "grudnia"],
      monthsShort: ["sty", "lut", "mar", "kwi", "maj", "cze",
        "lip", "sie", "wrz", "paź", "lis", "gru"],
      daysLong: ["niedziela", "poniedziałek", "wtorek",
        "środa", "czwartek", "piątek", "sobota"],
      daysShort: ["niedz.", "pon.", "wt.", "śr.", "czw.",
        "pt.", "sob."],
      am: "AM", pm: "PM", era: ["p.n.e.", "n.e."] },
    ar: { percentSign: "٪؜", group: "٬", decimal: "٫", percentSpace: "",
      cur: ["post", " "], hourCycle: "h12", dateOrder: "DMY",
      dateSep: "/", timeJoiner: "، ", numberingSystem: "arab",
      monthsLong: ["يناير", "فبراير", "مارس", "أبريل",
        "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر",
        "أكتوبر", "نوفمبر", "ديسمبر"],
      monthsShort: ["يناير", "فبراير", "مارس", "أبريل",
        "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر",
        "أكتوبر", "نوفمبر", "ديسمبر"],
      daysLong: ["الأحد", "الاثنين", "الثلاثاء", "الأربعاء",
        "الخميس", "الجمعة", "السبت"],
      daysShort: ["الأحد", "الاثنين", "الثلاثاء", "الأربعاء",
        "الخميس", "الجمعة", "السبت"],
      am: "ص", pm: "م", era: ["ق.م", "م"] },
    sv: { hourPad: true, group: " ", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "YMD",
      dateSep: "-", timeJoiner: " ",
      monthsLong: ["januari", "februari", "mars", "april",
        "maj", "juni", "juli", "augusti", "september",
        "oktober", "november", "december"],
      monthsShort: ["jan.", "feb.", "mars", "apr.", "maj",
        "juni", "juli", "aug.", "sep.", "okt.", "nov.",
        "dec."],
      daysLong: ["söndag", "måndag", "tisdag", "onsdag",
        "torsdag", "fredag", "lördag"],
      daysShort: ["sön", "mån", "tis", "ons", "tors", "fre",
        "lör"],
      am: "fm", pm: "em", era: ["f.Kr.", "e.Kr."] },
    fi: { hourPad: true, group: " ", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: ".", timeJoiner: " ",
      monthsLong: ["tammikuuta", "helmikuuta", "maaliskuuta",
        "huhtikuuta", "toukokuuta", "kesäkuuta", "heinäkuuta",
        "elokuuta", "syyskuuta", "lokakuuta", "marraskuuta",
        "joulukuuta"],
      monthsShort: ["tammi", "helmi", "maalis", "huhti",
        "touko", "kesä", "heinä", "elo", "syys", "loka",
        "marras", "joulu"],
      daysLong: ["sunnuntai", "maanantai", "tiistai",
        "keskiviikko", "torstai", "perjantai", "lauantai"],
      daysShort: ["su", "ma", "ti", "ke", "to", "pe", "la"],
      am: "ap.", pm: "ip.", era: ["eaa.", "jaa."] },
    da: { hourPad: true, group: ".", decimal: ",", percentSpace: " ",
      cur: ["post", " "], hourCycle: "h23", dateOrder: "DMY",
      dateSep: ".", timeJoiner: " ",
      monthsLong: ["januar", "februar", "marts", "april",
        "maj", "juni", "juli", "august", "september",
        "oktober", "november", "december"],
      monthsShort: ["jan.", "feb.", "mar.", "apr.", "maj",
        "jun.", "jul.", "aug.", "sep.", "okt.", "nov.",
        "dec."],
      daysLong: ["søndag", "mandag", "tirsdag", "onsdag",
        "torsdag", "fredag", "lørdag"],
      daysShort: ["søn.", "man.", "tir.", "ons.", "tor.",
        "fre.", "lør."],
      am: "AM", pm: "PM", era: ["f.Kr.", "e.Kr."] }
  };
  function intlData(loc) {
    var d = INTL_DATA[loc.language] || INTL_DATA.en;
    // Region overrides that matter most.
    if (loc.language === "en" && loc.region === "GB")
      return Object.assign({}, d, { hourCycle: "h23",
        dateOrder: "DMY", dateSep: "/" });
    if (loc.language === "en" && loc.region === "IN")
      return Object.assign({}, d, { grouping: [3, 2] });
    if (loc.language === "en" && loc.region &&
        loc.region !== "US")
      return Object.assign({}, d, { hourCycle: "h23",
        dateOrder: "DMY" });
    if (loc.language === "es" && loc.region === "MX")
      return Object.assign({}, d, { cur: ["pre", ""] });
    if (loc.language === "pt" && loc.region === "BR")
      return Object.assign({}, d, { cur: ["pre", "\u00A0"] });
    if (loc.language === "fr" && loc.region === "CA")
      return Object.assign({}, d, { group: " " });
    return d;
  }
  var INTL_DIGITS = {
    latn: "0123456789",
    arab: "٠١٢٣٤٥٦٧٨٩",
    arabext: "۰۱۲۳۴۵۶۷۸۹",
    deva: "०१२३४५६७८९",
    beng: "০১২৩৪৫৬৭৮৯",
    thai: "๐๑๒๓๔๕๖๗๘๙",
    fullwide: "０１２３４５６７８９",
    hanidec: "〇一二三四五六七八九"
  };
  function intlDigits(str, system) {
    var table = INTL_DIGITS[system];
    if (!table || system === "latn") return str;
    return str.replace(/[0-9]/g, function (c) {
      return table[Number(c)];
    });
  }
  function intlNumberingSystem(loc, opts) {
    var ns = opts && opts.numberingSystem !== undefined
      ? String(opts.numberingSystem)
      : (loc.u.nu || intlData(loc).numberingSystem || "latn");
    if (!INTL_DIGITS[ns])
      intlRange("Invalid numbering system: " + ns);
    return ns;
  }
  // Currency: [symbol, fractionDigits, en name, narrowSymbol]
  var INTL_CURRENCIES = {
    USD: ["$", 2, "US Dollar"], EUR: ["€", 2, "Euro"],
    GBP: ["£", 2, "British Pound"], JPY: ["¥", 0,
      "Japanese Yen", "¥"], CNY: ["¥", 2, "Chinese Yuan",
      "¥"], INR: ["₹", 2, "Indian Rupee"],
    KRW: ["₩", 0, "South Korean Won"],
    CHF: ["CHF", 2, "Swiss Franc"], CAD: ["$", 2,
      "Canadian Dollar", "$"], AUD: ["$", 2,
      "Australian Dollar", "$"], NZD: ["$", 2,
      "New Zealand Dollar", "$"], BRL: ["R$", 2,
      "Brazilian Real"], MXN: ["$", 2, "Mexican Peso", "$"],
    ZAR: ["R", 2, "South African Rand"],
    RUB: ["₽", 2, "Russian Ruble"], PLN: ["zł", 2,
      "Polish Zloty"], SEK: ["kr", 2, "Swedish Krona"],
    NOK: ["kr", 2, "Norwegian Krone"],
    DKK: ["kr", 2, "Danish Krone"], TRY: ["₺", 2,
      "Turkish Lira"], AED: ["AED", 2, "UAE Dirham"],
    ILS: ["₪", 2, "Israeli New Shekel"],
    THB: ["฿", 2, "Thai Baht"], IDR: ["Rp", 2,
      "Indonesian Rupiah"], SGD: ["$", 2, "Singapore Dollar",
      "$"], HKD: ["$", 2, "Hong Kong Dollar", "$"],
    TWD: ["$", 2, "New Taiwan Dollar", "$"],
    PHP: ["₱", 2, "Philippine Peso"],
    VND: ["₫", 0, "Vietnamese Dong"],
    UAH: ["₴", 2, "Ukrainian Hryvnia"],
    CZK: ["Kč", 2, "Czech Koruna"], HUF: ["Ft", 2,
      "Hungarian Forint"], ISK: ["kr", 0, "Icelandic Krona"],
    BHD: ["BD", 3, "Bahraini Dinar"], KWD: ["KD", 3,
      "Kuwaiti Dinar"], OMR: ["OMR", 3, "Omani Rial"],
    SAR: ["SAR", 2, "Saudi Riyal"], QAR: ["QAR", 2,
      "Qatari Riyal"], EGP: ["EGP", 2, "Egyptian Pound"],
    NGN: ["₦", 2, "Nigerian Naira"], KES: ["KSh", 2,
      "Kenyan Shilling"], ARS: ["$", 2, "Argentine Peso",
      "$"], CLP: ["$", 0, "Chilean Peso", "$"],
    COP: ["$", 2, "Colombian Peso", "$"],
    PEN: ["S/", 2, "Peruvian Sol"], RON: ["lei", 2,
      "Romanian Leu"], BGN: ["лв.", 2, "Bulgarian Lev"],
    HRK: ["kn", 2, "Croatian Kuna"], RSD: ["din.", 2,
      "Serbian Dinar"], PKR: ["Rs", 2, "Pakistani Rupee"],
    BDT: ["৳", 2, "Bangladeshi Taka"],
    LKR: ["Rs", 2, "Sri Lankan Rupee"],
    MYR: ["RM", 2, "Malaysian Ringgit"]
  };
  var INTL_CURRENCY_CODES = ("AED AFN ALL AMD ANG AOA ARS " +
    "AUD AWG AZN BAM BBD BDT BGN BHD BIF BMD BND BOB BRL BSD " +
    "BTN BWP BYN BZD CAD CDF CHF CLP CNY COP CRC CUP CVE CZK " +
    "DJF DKK DOP DZD EGP ERN ETB EUR FJD FKP GBP GEL GHS GIP " +
    "GMD GNF GTQ GYD HKD HNL HRK HTG HUF IDR ILS INR IQD IRR " +
    "ISK JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK " +
    "LBP LKR LRD LSL LYD MAD MDL MGA MKD MMK MNT MOP MRU MUR " +
    "MVR MWK MXN MYR MZN NAD NGN NIO NOK NPR NZD OMR PAB PEN " +
    "PGK PHP PKR PLN PYG QAR RON RSD RUB RWF SAR SBD SCR SDG " +
    "SEK SGD SHP SLL SOS SRD SSP STN SYP SZL THB TJS TMT TND " +
    "TOP TRY TTD TWD TZS UAH UGX USD UYU UZS VES VND VUV WST " +
    "XAF XCD XOF XPF YER ZAR ZMW ZWL").split(" ");
  // Units: [short, long singular, long plural, narrow]
  var INTL_UNITS = {
    acre: ["ac", "acre", "acres"], bit: ["bit", "bit",
      "bits"], byte: ["byte", "byte", "bytes"],
    celsius: ["°C", "degree Celsius", "degrees Celsius"],
    centimeter: ["cm", "centimeter", "centimeters"],
    day: ["day", "day", "days"], degree: ["°", "degree",
      "degrees"], fahrenheit: ["°F", "degree Fahrenheit",
      "degrees Fahrenheit"], "fluid-ounce": ["fl oz",
      "fluid ounce", "fluid ounces"], foot: ["ft", "foot",
      "feet"], gallon: ["gal", "gallon", "gallons"],
    gigabit: ["Gb", "gigabit", "gigabits"],
    gigabyte: ["GB", "gigabyte", "gigabytes"],
    gram: ["g", "gram", "grams"], hectare: ["ha", "hectare",
      "hectares"], hour: ["hr", "hour", "hours"],
    inch: ["in", "inch", "inches"], kilobit: ["kb",
      "kilobit", "kilobits"], kilobyte: ["kB", "kilobyte",
      "kilobytes"], kilogram: ["kg", "kilogram",
      "kilograms"], kilometer: ["km", "kilometer",
      "kilometers"], liter: ["L", "liter", "liters"],
    megabit: ["Mb", "megabit", "megabits"],
    megabyte: ["MB", "megabyte", "megabytes"],
    meter: ["m", "meter", "meters"],
    microsecond: ["µs", "microsecond", "microseconds"],
    mile: ["mi", "mile", "miles"],
    "mile-scandinavian": ["smi", "mile-scandinavian",
      "miles-scandinavian"], milliliter: ["mL", "milliliter",
      "milliliters"], millimeter: ["mm", "millimeter",
      "millimeters"], millisecond: ["ms", "millisecond",
      "milliseconds"], minute: ["min", "minute", "minutes"],
    month: ["mo", "month", "months"],
    nanosecond: ["ns", "nanosecond", "nanoseconds"],
    ounce: ["oz", "ounce", "ounces"], percent: ["%",
      "percent", "percent"], petabyte: ["PB", "petabyte",
      "petabytes"], pound: ["lb", "pound", "pounds"],
    second: ["sec", "second", "seconds"],
    stone: ["st", "stone", "stones"], terabit: ["Tb",
      "terabit", "terabits"], terabyte: ["TB", "terabyte",
      "terabytes"], week: ["wk", "week", "weeks"],
    yard: ["yd", "yard", "yards"], year: ["yr", "year",
      "years"]
  };
  function intlUnitName(unit, display, value) {
    var parts = unit.split("-per-");
    function one(u, plural) {
      var t = INTL_UNITS[u];
      if (!t) intlRange("Invalid unit argument for " +
        "Intl.NumberFormat() '" + unit + "'");
      if (display === "long")
        return plural ? t[2] : t[1];
      return t[0];
    }
    if (parts.length === 1) return one(parts[0], value !== 1);
    if (display === "long")
      return one(parts[0], value !== 1) + " per " +
        one(parts[1], false);
    var denom = { hour: "h", minute: "min", second: "s",
      day: "d", week: "wk", month: "mo", year: "yr" };
    return one(parts[0], false) + "/" +
      (denom[parts[1]] || one(parts[1], false));
  }

  // ---- Intl.NumberFormat ----
  // === INTL SPLIT 1 (build.rs splits here) ===
  function intlRoundMode(x, mode) {
    // x already scaled so the digit to drop is the fraction.
    var f = Math.floor(x), frac = x - f;
    switch (mode) {
      case "ceil": return frac > 0 ? f + 1 : f;
      case "floor": return f;
      case "expand": return frac > 0 ? f + 1 : f;
      case "trunc": return f;
      case "halfCeil": return frac >= 0.5 ? f + 1 : f;
      case "halfFloor": return frac > 0.5 ? f + 1 : f;
      case "halfTrunc": return frac > 0.5 ? f + 1 : f;
      case "halfEven":
        if (frac > 0.5) return f + 1;
        if (frac < 0.5) return f;
        return f % 2 === 0 ? f : f + 1;
      default: return frac >= 0.5 ? f + 1 : f; // halfExpand
    }
  }
  // Format |value| (finite) to digit strings honouring the
  // resolved digit options. Returns {int, frac, exp} where
  // exp is set only for scientific/engineering.
  function intlFormatDigits(value, o) {
    var notation = o.notation;
    var exp = null;
    var v = value;
    if (notation === "scientific" ||
        notation === "engineering") {
      if (v === 0) exp = 0;
      else {
        exp = Math.floor(Math.log10(v));
        if (notation === "engineering")
          exp = Math.floor(exp / 3) * 3;
        v = v / Math.pow(10, exp);
      }
    } else if (notation === "compact") {
      var base = o.compactBase || 1000;
      var tier = 0;
      var scaled = v;
      while (scaled >= base && tier < 4) {
        scaled /= base;
        tier++;
      }
      // Rounding can push 999.95K to 1M.
      var probe = intlRoundDigits(scaled, o);
      if (Number(probe.int + "." + (probe.frac || "0")) >=
            base && tier < 4) {
        tier++;
        scaled /= base;
      }
      o._compactTier = tier;
      v = scaled;
      if (!o._userDigits) {
        o.minimumFractionDigits = 0;
        o.maximumFractionDigits = scaled < 10 ? 1 : 0;
        o.minimumSignificantDigits = undefined;
        o.maximumSignificantDigits = undefined;
      }
    }
    var r = intlRoundDigits(v, o);
    r.exp = exp;
    return r;
  }
  function intlRoundDigits(v, o) {
    var intStr, fracStr = "";
    if (o.minimumSignificantDigits !== undefined ||
        o.maximumSignificantDigits !== undefined) {
      var maxSig = o.maximumSignificantDigits || 21;
      var minSig = o.minimumSignificantDigits || 1;
      if (v === 0) {
        intStr = "0";
        fracStr = "0".repeat(Math.max(0, minSig - 1));
      } else {
        var s = v.toPrecision(maxSig);
        if (s.indexOf("e") >= 0) {
          var m = s.split("e");
          var mant = m[0].replace(".", "");
          var e = Number(m[1]);
          if (e >= mant.length - 1)
            s = mant + "0".repeat(e - mant.length + 1);
          else if (e >= 0)
            s = mant.slice(0, e + 1) + "." + mant.slice(e + 1);
          else s = "0." + "0".repeat(-e - 1) + mant;
        }
        var dot = s.indexOf(".");
        intStr = dot < 0 ? s : s.slice(0, dot);
        fracStr = dot < 0 ? "" : s.slice(dot + 1);
        fracStr = fracStr.replace(/0+$/, "");
        var sig = (intStr.replace(/^0+/, "") + fracStr).length;
        while (sig < minSig) { fracStr += "0"; sig++; }
      }
    } else {
      var maxFrac = o.maximumFractionDigits;
      var scaled = v * Math.pow(10, maxFrac);
      var rounded = o.roundingMode === "halfExpand" &&
          o.roundingIncrement === 1
        ? Math.round(scaled)
        : intlRoundMode(scaled / o.roundingIncrement,
            o.roundingMode) * o.roundingIncrement;
      var str = String(Math.round(rounded));
      if (maxFrac > 0) {
        while (str.length <= maxFrac) str = "0" + str;
        intStr = str.slice(0, str.length - maxFrac);
        fracStr = str.slice(str.length - maxFrac);
      } else intStr = str;
      while (fracStr.length > o.minimumFractionDigits &&
             fracStr.endsWith("0"))
        fracStr = fracStr.slice(0, -1);
      while (fracStr.length < o.minimumFractionDigits)
        fracStr += "0";
      if (o.trailingZeroDisplay === "stripIfInteger" &&
          /^0*$/.test(fracStr))
        fracStr = "";
    }
    while (intStr.length < o.minimumIntegerDigits)
      intStr = "0" + intStr;
    return { int: intStr, frac: fracStr };
  }
  function intlGroup(intStr, o, data) {
    var grouping = o.useGrouping;
    if (grouping === false || grouping === "false")
      return [{ type: "integer", value: intStr }];
    var sizes = data.grouping || [3];
    var first = sizes[0], rest = sizes[1] || sizes[0];
    if ((grouping === "min2" || data.minGrouping === 2) &&
        intStr.length <= first + 1)
      return [{ type: "integer", value: intStr }];
    if (intStr.length <= first)
      return [{ type: "integer", value: intStr }];
    var parts = [];
    var head = intStr.length - first;
    var headParts = [];
    while (head > rest) {
      headParts.unshift(intStr.slice(head - rest, head));
      head -= rest;
    }
    headParts.unshift(intStr.slice(0, head));
    headParts.forEach(function (p, idx) {
      if (idx > 0)
        parts.push({ type: "group", value: data.group });
      parts.push({ type: "integer", value: p });
    });
    parts.push({ type: "group", value: data.group });
    parts.push({ type: "integer",
      value: intStr.slice(intStr.length - first) });
    return parts;
  }
  function intlNumberFormatInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "NumberFormat");
    var o = { locale: loc.canonical, loc: loc,
      data: intlData(loc) };
    o.numberingSystem = intlNumberingSystem(loc, opts);
    o.style = intlEnumOpt(opts, "style",
      ["decimal", "currency", "percent", "unit"], "decimal",
      "NumberFormat");
    o.notation = intlEnumOpt(opts, "notation",
      ["standard", "scientific", "engineering", "compact"],
      "standard", "NumberFormat");
    if (o.notation === "compact")
      o.compactDisplay = intlEnumOpt(opts, "compactDisplay",
        ["short", "long"], "short", "NumberFormat");
    o.signDisplay = intlEnumOpt(opts, "signDisplay",
      ["auto", "never", "always", "exceptZero", "negative"],
      "auto", "NumberFormat");
    o.roundingMode = intlEnumOpt(opts, "roundingMode",
      ["ceil", "floor", "expand", "trunc", "halfCeil",
       "halfFloor", "halfExpand", "halfTrunc", "halfEven"],
      "halfExpand", "NumberFormat");
    o.roundingIncrement = intlIntOpt(opts,
      "roundingIncrement", 1, 5000, 1, "NumberFormat");
    if ([1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000,
         2000, 2500, 5000].indexOf(o.roundingIncrement) < 0)
      intlRange("Value " + o.roundingIncrement +
        " out of range for Intl.NumberFormat options " +
        "property roundingIncrement");
    o.roundingPriority = intlEnumOpt(opts,
      "roundingPriority",
      ["auto", "morePrecision", "lessPrecision"],
      o.notation === "compact" ? "morePrecision" : "auto",
      "NumberFormat");
    o.trailingZeroDisplay = intlEnumOpt(opts,
      "trailingZeroDisplay", ["auto", "stripIfInteger"],
      "auto", "NumberFormat");
    var ug = opts.useGrouping;
    if (ug === undefined)
      o.useGrouping = o.notation === "compact" ? "min2"
        : "auto";
    else if (ug === true) o.useGrouping = "always";
    else if (ug === false) o.useGrouping = false;
    else o.useGrouping = intlEnumOpt(opts, "useGrouping",
      ["auto", "always", "min2", "true", "false"],
      "auto", "NumberFormat") === "true" ? "always"
      : intlEnumOpt(opts, "useGrouping",
        ["auto", "always", "min2", "true", "false"],
        "auto", "NumberFormat");
    if (o.useGrouping === "false") o.useGrouping = false;
    o.minimumIntegerDigits = intlIntOpt(opts,
      "minimumIntegerDigits", 1, 21, 1, "NumberFormat");
    var curDigits = 2;
    if (o.style === "currency") {
      if (opts.currency === undefined)
        intlType("Currency code is required with currency " +
          "style.");
      o.currency = String(opts.currency).toUpperCase();
      if (!/^[A-Z]{3}$/.test(o.currency))
        intlRange("Invalid currency code : " + opts.currency);
      var cur = INTL_CURRENCIES[o.currency];
      curDigits = cur ? cur[1] : 2;
      o.currencyDisplay = intlEnumOpt(opts, "currencyDisplay",
        ["symbol", "narrowSymbol", "code", "name"], "symbol",
        "NumberFormat");
      o.currencySign = intlEnumOpt(opts, "currencySign",
        ["standard", "accounting"], "standard",
        "NumberFormat");
    }
    if (o.style === "unit") {
      if (opts.unit === undefined)
        intlType("Unit is required with unit style.");
      o.unit = String(opts.unit);
      o.unitDisplay = intlEnumOpt(opts, "unitDisplay",
        ["short", "long", "narrow"], "short",
        "NumberFormat");
      intlUnitName(o.unit, o.unitDisplay, 1); // validate
    }
    o._userDigits = opts.minimumSignificantDigits !== undefined ||
      opts.maximumSignificantDigits !== undefined ||
      opts.minimumFractionDigits !== undefined ||
      opts.maximumFractionDigits !== undefined;
    var hasSig = opts.minimumSignificantDigits !== undefined ||
      opts.maximumSignificantDigits !== undefined;
    var hasFrac = opts.minimumFractionDigits !== undefined ||
      opts.maximumFractionDigits !== undefined;
    if (hasSig || (o.notation === "compact" && !hasFrac)) {
      o.minimumSignificantDigits = intlIntOpt(opts,
        "minimumSignificantDigits", 1, 21,
        o.notation === "compact" ? 1 : 1, "NumberFormat");
      o.maximumSignificantDigits = intlIntOpt(opts,
        "maximumSignificantDigits", 1, 21,
        o.notation === "compact" ? 2 : 21, "NumberFormat");
      if (o.maximumSignificantDigits <
          o.minimumSignificantDigits)
        o.maximumSignificantDigits =
          o.minimumSignificantDigits;
    }
    if (!hasSig || hasFrac ||
        o.roundingPriority !== "auto") {
      var dfltMin = o.style === "currency" ? curDigits : 0;
      var dfltMax = o.style === "currency" ? curDigits
        : o.style === "percent" ? 0 : 3;
      if (o.notation === "compact" && !hasFrac) {
        dfltMin = 0; dfltMax = 0;
      }
      o.minimumFractionDigits = intlIntOpt(opts,
        "minimumFractionDigits", 0, 100, dfltMin,
        "NumberFormat");
      o.maximumFractionDigits = intlIntOpt(opts,
        "maximumFractionDigits", 0, 100,
        Math.max(dfltMax, o.minimumFractionDigits),
        "NumberFormat");
      if (o.maximumFractionDigits <
          o.minimumFractionDigits)
        intlRange("Value " + o.maximumFractionDigits +
          " out of range for Intl.NumberFormat options " +
          "property maximumFractionDigits");
    }
    o.compactBase = o.data.compactBase || 1000;
    return o;
  }
  function intlNumberParts(o, value) {
    var num, isBig = typeof value === "bigint";
    if (isBig) num = Number(value);
    else num = Number(value);
    var negative = num < 0 || (num === 0 && 1 / num < 0) ||
      (isBig && value < 0n);
    var parts = [];
    var data = o.data;
    var groupSep = data.group, decSep = data.decimal;
    if (o.numberingSystem === "arab") {
      groupSep = "٬"; decSep = "٫";
    }
    var d = Object.assign({}, data,
      { group: groupSep, decimal: decSep });
    function signPart() {
      if (o.signDisplay === "never") return;
      if (negative && o.signDisplay !== "exceptZero" ||
          negative)
        parts.push({ type: "minusSign", value: "-" });
      else if (o.signDisplay === "always" ||
          (o.signDisplay === "exceptZero" && num !== 0))
        parts.push({ type: "plusSign", value: "+" });
    }
    var accounting = o.style === "currency" &&
      o.currencySign === "accounting" && negative;
    if (accounting)
      parts.push({ type: "literal", value: "(" });
    else signPart();
    var body = [];
    if (!isFinite(num)) {
      body.push({ type: "nan",
        value: isNaN(num) ? "NaN" : "∞" });
    } else {
      var v = Math.abs(num);
      if (o.style === "percent") v *= 100;
      var digits;
      if (isBig && o.notation === "standard" &&
          o.style !== "percent") {
        var s = String(value < 0n ? -value : value);
        digits = { int: s, frac: "" };
        while (digits.frac.length <
               (o.minimumFractionDigits || 0))
          digits.frac += "0";
        while (digits.int.length < o.minimumIntegerDigits)
          digits.int = "0" + digits.int;
      } else digits = intlFormatDigits(v, o);
      body = intlGroup(digits.int, o, d);
      if (digits.frac) {
        body.push({ type: "decimal", value: decSep });
        body.push({ type: "fraction", value: digits.frac });
      }
      if (digits.exp !== null && digits.exp !== undefined) {
        body.push({ type: "exponentSeparator", value: "E" });
        if (digits.exp < 0)
          body.push({ type: "exponentMinusSign",
            value: "-" });
        body.push({ type: "exponentInteger",
          value: String(Math.abs(digits.exp)) });
      }
      if (o.notation === "compact" && o._compactTier > 0) {
        var table = o.compactDisplay === "long"
          ? (data.compactLong || INTL_DATA.en.compactLong)
          : (data.compactShort || INTL_DATA.en.compactShort);
        var suffix = table[o._compactTier] || "";
        if (suffix)
          body.push({ type: "compact", value: suffix });
      }
    }
    if (o.loc.language === "ar" && o.style === "currency" &&
        !negative)
      parts.push({ type: "literal", value: "\u200F" });
    // Style adornments around the digit body.
    if (o.style === "currency") {
      var cur = INTL_CURRENCIES[o.currency];
      var symbol;
      if (o.currencyDisplay === "code") symbol = o.currency;
      else if (o.currencyDisplay === "name") {
        var name = cur ? cur[2] : o.currency;
        var singular = Math.abs(num) === 1 &&
          (o.minimumFractionDigits || 0) === 0;
        if (!singular && !name.endsWith("s"))
          name += "s";
        symbol = name.toLowerCase() === name ? name
          : (o.loc.language === "en"
            ? name[0].toLowerCase() + name.slice(1) : name);
        if (o.loc.language === "en" && o.currency === "USD")
          symbol = singular ? "US dollar" : "US dollars";
        if (o.loc.language === "en" && o.currency === "EUR")
          symbol = singular ? "euro" : "euros";
      } else if (o.currencyDisplay === "narrowSymbol")
        symbol = cur ? (cur[3] || cur[0]) : o.currency;
      else {
        symbol = cur ? cur[0] : o.currency;
        if (o.currency === "USD") {
          var usdByLang = { fr: "$US", es: "US$", it: "USD",
            pt: "US$", nl: "US$", zh: "US$", ko: "US$",
            pl: "USD", ar: "US$", sv: "US$", fi: "US$",
            da: "US$" };
          if (usdByLang[o.loc.language])
            symbol = usdByLang[o.loc.language];
          else if (o.loc.language === "en" &&
              o.loc.region && o.loc.region !== "US" &&
              o.loc.region !== "CA" &&
              o.loc.region !== "IN")
            symbol = "US$";
        }
      }
      var pos = data.cur[0], space = data.cur[1];
      if (o.currencyDisplay === "code") space = " ";
      if (o.currencyDisplay === "name") {
        pos = "post"; space = " ";
      }
      var curPart = { type: "currency", value: symbol };
      if (pos === "pre") {
        parts.push(curPart);
        if (space)
          parts.push({ type: "literal", value: space });
        parts = parts.concat(body);
      } else {
        parts = parts.concat(body);
        if (space)
          parts.push({ type: "literal", value: space });
        parts.push(curPart);
      }
    } else if (o.style === "percent") {
      parts = parts.concat(body);
      if (data.percentSpace)
        parts.push({ type: "literal",
          value: data.percentSpace });
      parts.push({ type: "percentSign",
        value: data.percentSign || "%" });
    } else if (o.style === "unit") {
      parts = parts.concat(body);
      var uname = intlUnitName(o.unit, o.unitDisplay, num);
      if (o.unitDisplay !== "narrow")
        parts.push({ type: "literal", value: " " });
      parts.push({ type: "unit", value: uname });
    } else parts = parts.concat(body);
    if (accounting)
      parts.push({ type: "literal", value: ")" });
    // Digit transliteration.
    parts.forEach(function (p) {
      if (p.type === "integer" || p.type === "fraction" ||
          p.type === "exponentInteger")
        p.value = intlDigits(p.value, o.numberingSystem);
    });
    return parts;
  }
  function intlPartsToString(parts) {
    return parts.map(function (p) { return p.value; })
      .join("");
  }
  function intlMakeCtor(name, init, methods, opts) {
    opts = opts || {};
    function Ctor(locales, options) {
      if (!(this instanceof Ctor)) {
        if (opts.legacy)
          return new Ctor(locales, options);
        intlType("Constructor Intl." + name +
          " requires 'new'");
      }
      intlBrand.set(this, init(locales, options));
    }
    Object.defineProperty(Ctor, "name", { value: name });
    Object.defineProperty(Ctor, "length",
      { value: opts.length || 0 });
    Object.defineProperty(Ctor.prototype,
      Symbol.toStringTag,
      { value: "Intl." + name, writable: false,
        enumerable: false, configurable: true });
    Object.keys(methods).forEach(function (m) {
      if (m === "format" && opts.formatGetter) {
        Object.defineProperty(Ctor.prototype, "format", {
          get: function () {
            var self = this;
            var state = intlBrand.get(self);
            if (!state)
              intlType("Method Intl." + name +
                ".prototype.format called on incompatible " +
                "receiver");
            var fn = function (value) {
              return methods.format.call(self, value);
            };
            Object.defineProperty(fn, "name",
              { value: "format" });
            return fn;
          },
          enumerable: false, configurable: true
        });
      } else defMethod(Ctor.prototype, m, methods[m]);
    });
    if (!opts.noSupported)
      defMethod(Ctor, "supportedLocalesOf",
        function (locales, options) {
          intlOptions(options, name);
          return intlSupportedLocales(locales);
        });
    return Ctor;
  }
  function intlState(self, name) {
    var s = intlBrand.get(self);
    if (!s)
      intlType("Method Intl." + name +
        ".prototype called on incompatible receiver");
    return s;
  }
  var IntlNumberFormat = intlMakeCtor("NumberFormat",
    intlNumberFormatInit, {
      format: function (value) {
        return intlPartsToString(intlNumberParts(
          intlState(this, "NumberFormat"), value));
      },
      formatToParts: function (value) {
        return intlNumberParts(
          intlState(this, "NumberFormat"), value);
      },
      formatRange: function (start, end) {
        var o = intlState(this, "NumberFormat");
        if (start === undefined || end === undefined)
          intlType("Intl.NumberFormat formatRange requires " +
            "two arguments");
        var a = intlPartsToString(intlNumberParts(o, start));
        var b = intlPartsToString(intlNumberParts(o, end));
        if (a === b) return a;
        var sep = o.style === "decimal" ? "–" : " – ";
        return a + sep + b;
      },
      formatRangeToParts: function (start, end) {
        var o = intlState(this, "NumberFormat");
        var a = intlNumberParts(o, start);
        var b = intlNumberParts(o, end);
        a.forEach(function (p) { p.source = "startRange"; });
        b.forEach(function (p) { p.source = "endRange"; });
        var sep = o.style === "decimal" ? "–" : " – ";
        return a.concat([{ type: "literal", value: sep,
          source: "shared" }], b);
      },
      resolvedOptions: function () {
        var o = intlState(this, "NumberFormat");
        var r = { locale: o.locale,
          numberingSystem: o.numberingSystem, style: o.style };
        if (o.currency) {
          r.currency = o.currency;
          r.currencyDisplay = o.currencyDisplay;
          r.currencySign = o.currencySign;
        }
        if (o.unit) {
          r.unit = o.unit;
          r.unitDisplay = o.unitDisplay;
        }
        r.minimumIntegerDigits = o.minimumIntegerDigits;
        if (o.minimumFractionDigits !== undefined) {
          r.minimumFractionDigits = o.minimumFractionDigits;
          r.maximumFractionDigits = o.maximumFractionDigits;
        }
        if (o.minimumSignificantDigits !== undefined) {
          r.minimumSignificantDigits =
            o.minimumSignificantDigits;
          r.maximumSignificantDigits =
            o.maximumSignificantDigits;
        }
        r.useGrouping = o.useGrouping;
        r.notation = o.notation;
        if (o.notation === "compact")
          r.compactDisplay = o.compactDisplay;
        r.signDisplay = o.signDisplay;
        r.roundingIncrement = o.roundingIncrement;
        r.roundingMode = o.roundingMode;
        r.roundingPriority = o.roundingPriority;
        r.trailingZeroDisplay = o.trailingZeroDisplay;
        return r;
      }
    }, { legacy: true, formatGetter: true });

  // ---- Time zones: rule table (std offset minutes, DST
  // offset, start/end as [month, nthWeekday(0=Sun,5=last),
  // hourUTC], abbreviations). Southern hemisphere: start
  // month > end month.
  var INTL_ZONES = {
    "UTC": [0, null, null, null, "UTC", "UTC"],
    "Etc/UTC": [0, null, null, null, "UTC", "UTC"],
    "Europe/London": [0, 60, [3, 5, 1], [10, 5, 1],
      "GMT", "GMT+1"],
    "Europe/Dublin": [0, 60, [3, 5, 1], [10, 5, 1],
      "GMT", "IST"],
    "Europe/Paris": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Berlin": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Madrid": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Rome": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Amsterdam": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Stockholm": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Warsaw": [60, 120, [3, 5, 1], [10, 5, 1],
      "GMT+1", "GMT+2"],
    "Europe/Helsinki": [120, 180, [3, 5, 1], [10, 5, 1],
      "GMT+2", "GMT+3"],
    "Europe/Athens": [120, 180, [3, 5, 1], [10, 5, 1],
      "GMT+2", "GMT+3"],
    "Europe/Moscow": [180, null, null, null, "GMT+3",
      "GMT+3"],
    "Europe/Istanbul": [180, null, null, null, "GMT+3",
      "GMT+3"],
    "America/New_York": [-300, -240, [3, 2, 7], [11, 1, 6],
      "EST", "EDT"],
    "America/Toronto": [-300, -240, [3, 2, 7], [11, 1, 6],
      "EST", "EDT"],
    "America/Chicago": [-360, -300, [3, 2, 8], [11, 1, 7],
      "CST", "CDT"],
    "America/Denver": [-420, -360, [3, 2, 9], [11, 1, 8],
      "MST", "MDT"],
    "America/Phoenix": [-420, null, null, null, "MST",
      "MST"],
    "America/Los_Angeles": [-480, -420, [3, 2, 10],
      [11, 1, 9], "PST", "PDT"],
    "America/Vancouver": [-480, -420, [3, 2, 10],
      [11, 1, 9], "PST", "PDT"],
    "America/Anchorage": [-540, -480, [3, 2, 11],
      [11, 1, 10], "AKST", "AKDT"],
    "Pacific/Honolulu": [-600, null, null, null, "HST",
      "HST"],
    "America/Mexico_City": [-360, null, null, null, "CST",
      "CST"],
    "America/Sao_Paulo": [-180, null, null, null, "GMT-3",
      "GMT-3"],
    "America/Santiago": [-240, -180, [9, 1, 4], [4, 1, 3],
      "GMT-4", "GMT-3"],
    "Asia/Dubai": [240, null, null, null, "GMT+4", "GMT+4"],
    "Asia/Karachi": [300, null, null, null, "PKT", "PKT"],
    "Asia/Kolkata": [330, null, null, null, "GMT+5:30",
      "GMT+5:30"],
    "Asia/Calcutta": [330, null, null, null, "GMT+5:30",
      "GMT+5:30"],
    "Asia/Dhaka": [360, null, null, null, "GMT+6", "GMT+6"],
    "Asia/Bangkok": [420, null, null, null, "GMT+7",
      "GMT+7"],
    "Asia/Jakarta": [420, null, null, null, "GMT+7",
      "GMT+7"],
    "Asia/Singapore": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Asia/Shanghai": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Asia/Hong_Kong": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Asia/Taipei": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Asia/Manila": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Asia/Tokyo": [540, null, null, null, "GMT+9",
      "GMT+9"],
    "Asia/Seoul": [540, null, null, null, "GMT+9", "GMT+9"],
    "Asia/Jerusalem": [120, 180, [3, 5, 0], [10, 5, 23],
      "GMT+2", "GMT+3"],
    "Africa/Cairo": [120, 180, [4, 5, 22], [10, 4, 21],
      "GMT+2", "GMT+3"],
    "Africa/Lagos": [60, null, null, null, "GMT+1",
      "GMT+1"],
    "Africa/Johannesburg": [120, null, null, null, "GMT+2",
      "GMT+2"],
    "Australia/Perth": [480, null, null, null, "GMT+8",
      "GMT+8"],
    "Australia/Brisbane": [600, null, null, null, "GMT+10",
      "GMT+10"],
    "Australia/Sydney": [600, 660, [10, 1, 16], [4, 1, 16],
      "GMT+10", "GMT+11"],
    "Australia/Melbourne": [600, 660, [10, 1, 16],
      [4, 1, 16], "GMT+10", "GMT+11"],
    "Australia/Adelaide": [570, 630, [10, 1, 16],
      [4, 1, 16], "GMT+9:30", "GMT+10:30"],
    "Pacific/Auckland": [720, 780, [9, 5, 14], [4, 1, 14],
      "GMT+12", "GMT+13"]
  };
  function intlZoneTransition(year, rule) {
    // rule: [month, nth Sunday (5=last), hourUTC]
    var month = rule[0] - 1;
    var first = new Date(Date.UTC(year, month, 1));
    var dow = first.getUTCDay();
    var day;
    if (rule[1] === 5) {
      var last = new Date(Date.UTC(year, month + 1, 0));
      day = last.getUTCDate() - last.getUTCDay();
    } else {
      day = 1 + ((7 - dow) % 7) + (rule[1] - 1) * 7;
    }
    return Date.UTC(year, month, day, rule[2]);
  }
  function intlZoneOffset(zone, time) {
    var z = INTL_ZONES[zone];
    if (!z) return null;
    if (z[1] === null || z[1] === undefined)
      return { offset: z[0], abbr: z[4], dst: false };
    var year = new Date(time).getUTCFullYear();
    var start = intlZoneTransition(year, z[2]);
    var end = intlZoneTransition(year, z[3]);
    var dst;
    if (start < end) dst = time >= start && time < end;
    else dst = time >= start || time < end;
    return dst
      ? { offset: z[1], abbr: z[5], dst: true }
      : { offset: z[0], abbr: z[4], dst: false };
  }
  function intlLocalZoneName() {
    try {
      var tz = globalThis.process && globalThis.process.env &&
        globalThis.process.env.TZ;
      if (tz && INTL_ZONES[tz]) return tz;
    } catch (e) {}
    return "UTC";
  }

  // ---- Intl.DateTimeFormat ----
  // === INTL SPLIT 2 (build.rs splits here) ===
  var INTL_DATE_FIELDS = ["weekday", "era", "year", "month",
    "day", "dayPeriod", "hour", "minute", "second",
    "fractionalSecondDigits", "timeZoneName"];
  function intlDateTimeInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "DateTimeFormat");
    var o = { locale: loc.canonical, loc: loc,
      data: intlData(loc) };
    o.calendar = opts.calendar !== undefined
      ? String(opts.calendar)
      : (loc.u.ca || "gregory");
    if (o.calendar !== "gregory" &&
        o.calendar !== "gregorian")
      intlRange("Invalid calendar: " + o.calendar +
        " (only gregory is supported)");
    o.calendar = "gregory";
    o.numberingSystem = intlNumberingSystem(loc, opts);
    o.timeZone = opts.timeZone !== undefined
      ? String(opts.timeZone) : intlLocalZoneName();
    if (!INTL_ZONES[o.timeZone])
      intlRange("Invalid time zone specified: " + o.timeZone);
    o.dateStyle = intlEnumOpt(opts, "dateStyle",
      ["full", "long", "medium", "short"], undefined,
      "DateTimeFormat");
    o.timeStyle = intlEnumOpt(opts, "timeStyle",
      ["full", "long", "medium", "short"], undefined,
      "DateTimeFormat");
    var hasFields = INTL_DATE_FIELDS.some(function (f) {
      return opts[f] !== undefined;
    });
    if ((o.dateStyle || o.timeStyle) && hasFields)
      intlType("Intl.DateTimeFormat can't set option " +
        "dateStyle/timeStyle with other date-time options");
    o.fields = {};
    if (o.dateStyle || o.timeStyle) {
      intlExpandStyles(o);
    } else if (!hasFields) {
      o.fields = { year: "numeric", month: "numeric",
        day: "numeric" };
    } else {
      o.fields.weekday = intlEnumOpt(opts, "weekday",
        ["long", "short", "narrow"], undefined,
        "DateTimeFormat");
      o.fields.era = intlEnumOpt(opts, "era",
        ["long", "short", "narrow"], undefined,
        "DateTimeFormat");
      o.fields.year = intlEnumOpt(opts, "year",
        ["numeric", "2-digit"], undefined, "DateTimeFormat");
      o.fields.month = intlEnumOpt(opts, "month",
        ["numeric", "2-digit", "long", "short", "narrow"],
        undefined, "DateTimeFormat");
      o.fields.day = intlEnumOpt(opts, "day",
        ["numeric", "2-digit"], undefined, "DateTimeFormat");
      o.fields.dayPeriod = intlEnumOpt(opts, "dayPeriod",
        ["narrow", "short", "long"], undefined,
        "DateTimeFormat");
      o.fields.hour = intlEnumOpt(opts, "hour",
        ["numeric", "2-digit"], undefined, "DateTimeFormat");
      o.fields.minute = intlEnumOpt(opts, "minute",
        ["numeric", "2-digit"], undefined, "DateTimeFormat");
      o.fields.second = intlEnumOpt(opts, "second",
        ["numeric", "2-digit"], undefined, "DateTimeFormat");
      if (opts.fractionalSecondDigits !== undefined)
        o.fields.fractionalSecondDigits = intlIntOpt(opts,
          "fractionalSecondDigits", 1, 3, undefined,
          "DateTimeFormat");
      o.fields.timeZoneName = intlEnumOpt(opts, "timeZoneName",
        ["short", "long", "shortOffset", "longOffset",
         "shortGeneric", "longGeneric"], undefined,
        "DateTimeFormat");
      Object.keys(o.fields).forEach(function (k) {
        if (o.fields[k] === undefined) delete o.fields[k];
      });
    }
    if (o.fields.hour !== undefined ||
        o.fields.dayPeriod !== undefined) {
      o.hourCycle = intlEnumOpt(opts, "hourCycle",
        ["h11", "h12", "h23", "h24"],
        opts.hour12 !== undefined
          ? (opts.hour12 ? "h12" : "h23")
          : (loc.u.hc || o.data.hourCycle || "h23"),
        "DateTimeFormat");
      o.hour12 = o.hourCycle === "h11" ||
        o.hourCycle === "h12";
    }
    o.formatMatcher = intlEnumOpt(opts, "formatMatcher",
      ["basic", "best fit"], "best fit", "DateTimeFormat");
    return o;
  }
  function intlExpandStyles(o) {
    var f = {};
    var lang = o.loc.language;
    var region = o.loc.region;
    if (o.dateStyle) {
      var ds = o.dateStyle;
      if (ds === "full" || ds === "long") {
        if (ds === "full") f.weekday = "long";
        f.year = "numeric";
        f.month = "long";
        f.day = "numeric";
      } else if (ds === "medium") {
        if (lang === "de" || lang === "ru" || lang === "pl" ||
            lang === "fi" || lang === "sv" || lang === "da" ||
            lang === "nl" || lang === "ja" || lang === "zh" ||
            lang === "ko" || lang === "ar") {
          f.year = "numeric";
          f.month = lang === "de" || lang === "ru" ||
            lang === "pl" ? "2-digit" : "numeric";
          f.day = lang === "de" || lang === "ru" ||
            lang === "pl" ? "2-digit" : "numeric";
        } else {
          f.year = "numeric"; f.month = "short";
          f.day = "numeric";
        }
      } else { // short
        f.year = (lang === "en" && region !== "GB") ||
          lang === "de" ? "2-digit" : "numeric";
        f.month = "numeric";
        f.day = lang === "en" && region !== "GB"
          ? "numeric" : "2-digit";
        if (lang === "en" && region === "GB")
          f.month = "2-digit";
        if (lang === "de" || lang === "fr" ||
            lang === "es" || lang === "it")
          f.month = "2-digit";
      }
    }
    if (o.timeStyle) {
      f.hour = "numeric";
      f.minute = "2-digit";
      if (o.timeStyle !== "short") f.second = "2-digit";
      if (o.timeStyle === "full" || o.timeStyle === "long")
        f.timeZoneName = o.timeStyle === "full"
          ? "long" : "short";
      if (o.timeStyle === "full" && o.loc.language === "en" &&
          o.loc.region !== "GB")
        f.timeZoneName = "short";
    }
    o.fields = f;
  }
  function intlPad(n, width) {
    var s = String(Math.abs(n));
    while (s.length < width) s = "0" + s;
    return s;
  }
  function intlDateParts(o, value) {
    var time = value === undefined ? Date.now()
      : Number(value instanceof Date ? value.getTime()
          : value);
    if (!isFinite(time))
      intlRange("Invalid time value");
    var zone = intlZoneOffset(o.timeZone, time);
    var local = new Date(time + zone.offset * 60000);
    var f = o.fields, data = o.data, lang = o.loc.language;
    var year = local.getUTCFullYear();
    var month = local.getUTCMonth();
    var day = local.getUTCDate();
    var weekday = local.getUTCDay();
    var hour24 = local.getUTCHours();
    var minute = local.getUTCMinutes();
    var second = local.getUTCSeconds();
    var ms = local.getUTCMilliseconds();
    function num(n) {
      return intlDigits(String(n), o.numberingSystem);
    }
    var dateParts = [];
    function lit(s) {
      if (s) dateParts.push({ type: "literal", value: s });
    }
    function part(type, value) {
      dateParts.push({ type: type, value: value });
    }
    var hasDate = f.weekday || f.year || f.month || f.day ||
      f.era;
    if (hasDate) {
      var monthIsName = f.month === "long" ||
        f.month === "short" || f.month === "narrow";
      var monthStr = !f.month ? null
        : f.month === "long" ? data.monthsLong[month]
        : f.month === "short"
          ? (data.monthsShort || data.monthsLong)[month]
        : f.month === "narrow"
          ? (data.monthsNarrow || data.monthsShort ||
             data.monthsLong)[month]
        : f.month === "2-digit" ? num(intlPad(month + 1, 2))
        : num(month + 1);
      var dayStr = !f.day ? null
        : f.day === "2-digit" ? num(intlPad(day, 2))
        : num(day);
      var yearStr = !f.year ? null
        : f.year === "2-digit"
          ? num(intlPad(((year % 100) + 100) % 100, 2))
        : num(year <= 0 ? 1 - year : year);
      var weekdayStr = !f.weekday ? null
        : f.weekday === "long" ? data.daysLong[weekday]
        : f.weekday === "short"
          ? (data.daysShort || data.daysLong)[weekday]
        : (data.daysNarrow || data.daysShort ||
           data.daysLong)[weekday];
      var order = data.dateOrder || "DMY";
      if (!monthIsName && f.year && f.month && f.day &&
          !f.weekday) {
        // All-numeric date: M/D/Y, D.M.Y, Y/M/D per locale.
        var seq = order === "MDY"
          ? [["month", monthStr], ["day", dayStr],
             ["year", yearStr]]
          : order === "YMD"
          ? [["year", yearStr], ["month", monthStr],
             ["day", dayStr]]
          : [["day", dayStr], ["month", monthStr],
             ["year", yearStr]];
        seq.forEach(function (pair, idx) {
          if (idx > 0) lit(data.dateSep || "/");
          part(pair[0], pair[1]);
        });
      } else if (order === "YMD") {
        if (lang === "ja" || lang === "zh") {
          if (yearStr) { part("year", yearStr); lit("年"); }
          if (monthStr) {
            part("month", monthStr);
            if (!monthIsName) lit("月");
          }
          if (dayStr) { part("day", dayStr); lit("日"); }
          if (weekdayStr) part("weekday", weekdayStr);
        } else {
          if (yearStr) { part("year", yearStr); lit("년 "); }
          if (monthStr) {
            part("month", monthStr);
            if (!monthIsName) lit("월 ");
            else lit(" ");
          }
          if (dayStr) { part("day", dayStr); lit("일"); }
          if (weekdayStr) {
            lit(" ");
            part("weekday", weekdayStr);
          }
        }
      } else if (order === "MDY") {
        if (weekdayStr) { part("weekday", weekdayStr); lit(", "); }
        if (monthStr) part("month", monthStr);
        if (monthStr && dayStr) lit(" ");
        if (dayStr) part("day", dayStr);
        if (yearStr) {
          if (monthStr || dayStr) lit(", ");
          part("year", yearStr);
        }
      } else { // DMY
        if (weekdayStr) {
          part("weekday", weekdayStr);
          lit(lang === "fr" || lang === "nl" ||
            lang === "it" ? " " : ", ");
        }
        if (dayStr) {
          part("day", dayStr);
          if (monthIsName && lang === "de") lit(".");
          if (monthStr)
            lit(data.deJoiner && monthIsName ? " de " : " ");
        }
        if (monthStr) part("month", monthStr);
        if (yearStr) {
          if (monthStr || dayStr)
            lit(data.deJoiner && monthIsName ? " de "
              : lang === "ru" || lang === "pl" ? " " : " ");
          part("year", yearStr);
          if (lang === "ru" && monthIsName) lit(" г.");
        }
      }
      if (f.era) {
        lit(" ");
        part("era", data.era[year > 0 ? 1 : 0]);
      }
    }
    var timeParts = [];
    var hasTime = f.hour || f.minute || f.second ||
      f.dayPeriod;
    if (hasTime) {
      function tlit(s) {
        timeParts.push({ type: "literal", value: s });
      }
      function tpart(type, value) {
        timeParts.push({ type: type, value: value });
      }
      var cycle = o.hourCycle || data.hourCycle || "h23";
      var hour = hour24;
      if (cycle === "h12") hour = hour24 % 12 || 12;
      else if (cycle === "h11") hour = hour24 % 12;
      else if (cycle === "h24") hour = hour24 || 24;
      var isPM = hour24 >= 12;
      var period = null;
      if (f.dayPeriod) {
        if (f.dayPeriod === "long" && lang === "en")
          period = hour24 < 5 ? "at night"
            : hour24 < 12 ? "in the morning"
            : hour24 < 17 ? "in the afternoon"
            : hour24 < 21 ? "in the evening" : "at night";
        else period = isPM ? data.pm : data.am;
      } else if (f.hour && (cycle === "h11" ||
                 cycle === "h12"))
        period = isPM ? data.pm : data.am;
      var periodFirst = lang === "ja" || lang === "zh" ||
        lang === "ko";
      if (period && periodFirst) {
        tpart("dayPeriod", period);
        tlit(" ");
      }
      if (f.hour) {
        var hs = f.hour === "2-digit"
          ? intlPad(hour, 2) : String(hour);
        if ((cycle === "h23" || cycle === "h24") &&
            f.hour === "numeric" &&
            (data.hourPad ||
             (lang === "en" && o.loc.region === "GB")))
          hs = intlPad(hour, 2);
        tpart("hour", num(hs));
      }
      if (f.minute) {
        if (f.hour) tlit(":");
        tpart("minute", num(f.minute === "2-digit" ||
          f.hour ? intlPad(minute, 2) : String(minute)));
      }
      if (f.second) {
        if (f.hour || f.minute) tlit(":");
        tpart("second", num(f.second === "2-digit" ||
          f.minute ? intlPad(second, 2) : String(second)));
      }
      if (f.fractionalSecondDigits) {
        tlit(".");
        tpart("fractionalSecond",
          num(intlPad(ms, 3).slice(
            0, f.fractionalSecondDigits)));
      }
      if (period && !periodFirst) {
        tlit(" ");
        tpart("dayPeriod", period);
      }
      if (f.timeZoneName) {
        tlit(" ");
        var tzName;
        if (f.timeZoneName === "shortOffset" ||
            f.timeZoneName === "longOffset") {
          var off = zone.offset;
          var sign = off < 0 ? "-" : "+";
          var ah = Math.floor(Math.abs(off) / 60);
          var am = Math.abs(off) % 60;
          tzName = "GMT" + (off === 0 ? ""
            : sign + ah + (am ? ":" + intlPad(am, 2) : ""));
        } else if (f.timeZoneName === "long" ||
                   f.timeZoneName === "longGeneric") {
          tzName = o.timeZone === "UTC"
            ? "Coordinated Universal Time"
            : zone.abbr;
          if (o.dateStyle || o.timeStyle)
            tzName = o.timeZone === "UTC" ? "UTC" : zone.abbr;
        } else tzName = zone.abbr;
        tpart("timeZoneName", tzName);
      }
    }
    if (dateParts.length && timeParts.length) {
      var joiner = data.timeJoiner;
      if (o.timeStyle === "full" || o.dateStyle === "full") {
        var fullJoiners = { en: " at ", it: " alle ore ",
          pt: " \u00E0s ", ru: " \u0432 ", nl: " om ",
          de: " um ", fr: " \u00E0 " };
        if (fullJoiners[lang]) joiner = fullJoiners[lang];
      }
      if (lang === "ja" || lang === "zh" || lang === "ko")
        joiner = " ";
      return dateParts.concat(
        [{ type: "literal", value: joiner }], timeParts);
    }
    return dateParts.concat(timeParts);
  }
  var IntlDateTimeFormat = intlMakeCtor("DateTimeFormat",
    intlDateTimeInit, {
      format: function (value) {
        return intlPartsToString(intlDateParts(
          intlState(this, "DateTimeFormat"), value));
      },
      formatToParts: function (value) {
        return intlDateParts(
          intlState(this, "DateTimeFormat"), value);
      },
      formatRange: function (start, end) {
        var o = intlState(this, "DateTimeFormat");
        if (start === undefined || end === undefined)
          intlType("Intl.DateTimeFormat formatRange " +
            "requires two arguments");
        var a = intlPartsToString(intlDateParts(o, start));
        var b = intlPartsToString(intlDateParts(o, end));
        if (a === b) return a;
        // Collapse "Jan 5, 2026 – Jan 7, 2026" style ranges
        // when only the day differs in a named-month format.
        var pa = intlDateParts(o, start);
        var pb = intlDateParts(o, end);
        var dayIdx = -1, same = pa.length === pb.length;
        if (same) {
          for (var i = 0; i < pa.length; i++) {
            if (pa[i].value !== pb[i].value) {
              if (pa[i].type === "day" && dayIdx < 0)
                dayIdx = i;
              else { same = false; break; }
            }
          }
        }
        var monthNamed = pa.some(function (p) {
          return p.type === "month" &&
            /[^0-9]/.test(p.value);
        });
        if (same && dayIdx >= 0 && monthNamed) {
          var head = pa.slice(0, dayIdx + 1);
          var tail = pa.slice(dayIdx + 1);
          return intlPartsToString(head) + " – " +
            pb[dayIdx].value + intlPartsToString(tail);
        }
        return a + " – " + b;
      },
      formatRangeToParts: function (start, end) {
        var o = intlState(this, "DateTimeFormat");
        var a = intlDateParts(o, start);
        var b = intlDateParts(o, end);
        a.forEach(function (p) { p.source = "startRange"; });
        b.forEach(function (p) { p.source = "endRange"; });
        return a.concat([{ type: "literal", value: " – ",
          source: "shared" }], b);
      },
      resolvedOptions: function () {
        var o = intlState(this, "DateTimeFormat");
        var r = { locale: o.locale, calendar: o.calendar,
          numberingSystem: o.numberingSystem,
          timeZone: o.timeZone };
        if (o.hourCycle !== undefined) {
          r.hourCycle = o.hourCycle;
          r.hour12 = o.hour12;
        }
        if (o.dateStyle || o.timeStyle) {
          if (o.dateStyle) r.dateStyle = o.dateStyle;
          if (o.timeStyle) r.timeStyle = o.timeStyle;
        } else {
          ["weekday", "era", "year", "month", "day",
           "dayPeriod", "hour", "minute", "second",
           "fractionalSecondDigits", "timeZoneName"]
            .forEach(function (k) {
              if (o.fields[k] !== undefined)
                r[k] = o.fields[k];
            });
        }
        return r;
      }
    }, { legacy: true, formatGetter: true });

  // ---- Intl.Collator ----
  var intlEngineLocaleCompare =
    String.prototype.localeCompare;
  function intlCollatorInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "Collator");
    var o = { locale: loc.canonical, loc: loc };
    o.usage = intlEnumOpt(opts, "usage", ["sort", "search"],
      "sort", "Collator");
    o.sensitivity = intlEnumOpt(opts, "sensitivity",
      ["base", "accent", "case", "variant"],
      o.usage === "search" ? "base" : "variant", "Collator");
    o.ignorePunctuation = intlBoolOpt(opts,
      "ignorePunctuation", false);
    o.numeric = opts.numeric !== undefined
      ? !!opts.numeric : loc.u.kn === "true";
    o.caseFirst = intlEnumOpt(opts, "caseFirst",
      ["upper", "lower", "false"],
      loc.u.kf || "false", "Collator");
    o.collation = opts.collation !== undefined
      ? String(opts.collation) : (loc.u.co || "default");
    return o;
  }
  function intlCollate(o, a, b) {
    a = String(a); b = String(b);
    if (o.ignorePunctuation) {
      a = a.replace(/[\p{P}\p{S}\s]/gu, "");
      b = b.replace(/[\p{P}\p{S}\s]/gu, "");
    }
    // Tailoring the engine collation lacks: sv/fi å ä ö and
    // da æ ø å sort after z; es ñ after n.
    var lang = o.loc.language;
    function tailor(s) {
      if (lang === "sv" || lang === "fi")
        return s.replace(/[åäöÅÄÖ]/g, function (c) {
          return { "å": "z￿a", "ä": "z￿b", "ö": "z￿c",
            "Å": "Z￿A", "Ä": "Z￿B", "Ö": "Z￿C" }[c];
        });
      if (lang === "da")
        return s.replace(/[æøåÆØÅ]/g, function (c) {
          return { "æ": "z￿a", "ø": "z￿b", "å": "z￿c",
            "Æ": "Z￿A", "Ø": "Z￿B", "Å": "Z￿C" }[c];
        });
      if (lang === "es")
        return s.replace(/[ñÑ]/g, function (c) {
          return c === "ñ" ? "n￿" : "N￿";
        });
      return s;
    }
    var r = intlEngineLocaleCompare.call(tailor(a), tailor(b),
      o.locale, { sensitivity: o.sensitivity,
        numeric: o.numeric, caseFirst: o.caseFirst });
    return r < 0 ? -1 : r > 0 ? 1 : 0;
  }
  var IntlCollator = intlMakeCtor("Collator",
    intlCollatorInit, {
      compare: function (a, b) {
        return intlCollate(intlState(this, "Collator"), a, b);
      },
      resolvedOptions: function () {
        var o = intlState(this, "Collator");
        return { locale: o.locale, usage: o.usage,
          sensitivity: o.sensitivity,
          ignorePunctuation: o.ignorePunctuation,
          collation: o.collation, numeric: o.numeric,
          caseFirst: o.caseFirst };
      }
    }, { legacy: true });
  // Collator compare is a getter returning a bound function,
  // like format; and the constructor is legacy-callable.
  (function () {
    var proto = IntlCollator.prototype;
    var compareFn = Object.getOwnPropertyDescriptor(proto,
      "compare").value;
    Object.defineProperty(proto, "compare", {
      get: function () {
        var self = this;
        if (!intlBrand.get(self))
          intlType("Method Intl.Collator.prototype.compare " +
            "called on incompatible receiver");
        var fn = function (a, b) {
          return compareFn.call(self, a, b);
        };
        Object.defineProperty(fn, "name",
          { value: "compare" });
        return fn;
      },
      enumerable: false, configurable: true
    });
  })();

  // ---- Intl.PluralRules ----
  function intlPluralCategory(lang, type, n) {
    var a = Math.abs(n);
    var i = Math.floor(a);
    var v = Number.isInteger(a) ? 0 : 1;
    if (type === "ordinal") {
      if (lang === "en") {
        var mod10 = i % 10, mod100 = i % 100;
        if (mod10 === 1 && mod100 !== 11) return "one";
        if (mod10 === 2 && mod100 !== 12) return "two";
        if (mod10 === 3 && mod100 !== 13) return "few";
        return "other";
      }
      if (lang === "fr") return i === 1 ? "one" : "other";
      if (lang === "it")
        return [8, 11, 80, 800].indexOf(i) >= 0
          ? "many" : "other";
      if (lang === "sv" || lang === "fi")
        return (i % 10 === 1 || i % 10 === 2) &&
          i % 100 !== 11 && i % 100 !== 12 ? "one" : "other";
      return "other";
    }
    switch (lang) {
      case "ja": case "zh": case "ko": return "other";
      case "fr": case "pt":
        return i === 0 || i === 1 ? "one" : "other";
      case "ar": {
        if (a === 0) return "zero";
        if (a === 1) return "one";
        if (a === 2) return "two";
        var m100 = i % 100;
        if (v === 0 && m100 >= 3 && m100 <= 10) return "few";
        if (v === 0 && m100 >= 11 && m100 <= 99)
          return "many";
        return "other";
      }
      case "ru": case "pl": {
        if (v !== 0) return "other";
        var m10 = i % 10, m100b = i % 100;
        if (lang === "ru") {
          if (m10 === 1 && m100b !== 11) return "one";
          if (m10 >= 2 && m10 <= 4 &&
              (m100b < 12 || m100b > 14)) return "few";
          return "many";
        }
        if (i === 1) return "one";
        if (m10 >= 2 && m10 <= 4 &&
            (m100b < 12 || m100b > 14)) return "few";
        return "many";
      }
      case "es": case "it":
        return a === 1 ? "one" : "other";
      default: // en de nl sv fi da
        return a === 1 && v === 0 ? "one" : "other";
    }
  }
  function intlPluralCategories(lang, type) {
    if (type === "ordinal") {
      if (lang === "en") return ["few", "one", "other", "two"];
      if (lang === "fr" || lang === "sv" || lang === "fi")
        return ["one", "other"];
      if (lang === "it") return ["many", "other"];
      return ["other"];
    }
    switch (lang) {
      case "ja": case "zh": case "ko": return ["other"];
      case "ar":
        return ["few", "many", "one", "other", "two", "zero"];
      case "ru": case "pl":
        return ["few", "many", "one", "other"];
      default: return ["one", "other"];
    }
  }
  function intlPluralInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "PluralRules");
    var o = { locale: loc.canonical, loc: loc };
    o.type = intlEnumOpt(opts, "type",
      ["cardinal", "ordinal"], "cardinal", "PluralRules");
    // Reuse NumberFormat digit options for resolvedOptions.
    var nf = intlNumberFormatInit(locales, opts);
    o.minimumIntegerDigits = nf.minimumIntegerDigits;
    o.minimumFractionDigits = nf.minimumFractionDigits;
    o.maximumFractionDigits = nf.maximumFractionDigits;
    o.minimumSignificantDigits = nf.minimumSignificantDigits;
    o.maximumSignificantDigits = nf.maximumSignificantDigits;
    o.roundingIncrement = nf.roundingIncrement;
    o.roundingMode = nf.roundingMode;
    o.roundingPriority = nf.roundingPriority;
    o.trailingZeroDisplay = nf.trailingZeroDisplay;
    o.pluralCategories = intlPluralCategories(
      loc.language, o.type);
    return o;
  }
  var IntlPluralRules = intlMakeCtor("PluralRules",
    intlPluralInit, {
      select: function (value) {
        var o = intlState(this, "PluralRules");
        return intlPluralCategory(o.loc.language, o.type,
          Number(value));
      },
      selectRange: function (start, end) {
        var o = intlState(this, "PluralRules");
        if (start === undefined || end === undefined)
          intlType("Intl.PluralRules selectRange requires " +
            "two arguments");
        var a = intlPluralCategory(o.loc.language, o.type,
          Number(start));
        var b = intlPluralCategory(o.loc.language, o.type,
          Number(end));
        return b;
      },
      resolvedOptions: function () {
        var o = intlState(this, "PluralRules");
        var r = { locale: o.locale, type: o.type,
          minimumIntegerDigits: o.minimumIntegerDigits };
        if (o.minimumFractionDigits !== undefined) {
          r.minimumFractionDigits = o.minimumFractionDigits;
          r.maximumFractionDigits = o.maximumFractionDigits;
        }
        if (o.minimumSignificantDigits !== undefined) {
          r.minimumSignificantDigits =
            o.minimumSignificantDigits;
          r.maximumSignificantDigits =
            o.maximumSignificantDigits;
        }
        r.pluralCategories = o.pluralCategories.slice();
        r.roundingIncrement = o.roundingIncrement;
        r.roundingMode = o.roundingMode;
        r.roundingPriority = o.roundingPriority;
        r.trailingZeroDisplay = o.trailingZeroDisplay;
        return r;
      }
    });

  // ---- Intl.ListFormat ----
  // === INTL SPLIT 3 (build.rs splits here) ===
  var INTL_LIST = {
    en: { and: "and", or: "or", amp: "&" },
    de: { and: "und", or: "oder", amp: "&" },
    fr: { and: "et", or: "ou", amp: "et" },
    es: { and: "y", or: "o", amp: "y" },
    it: { and: "e", or: "o", amp: "e" },
    pt: { and: "e", or: "ou", amp: "e" },
    nl: { and: "en", or: "of", amp: "&" },
    ja: { and: "と", or: "または", amp: "と" },
    zh: { and: "和", or: "或", amp: "和" },
    ko: { and: "및", or: "또는", amp: "및" },
    ru: { and: "и", or: "или", amp: "и" },
    pl: { and: "i", or: "lub", amp: "i" },
    sv: { and: "och", or: "eller", amp: "&" },
    fi: { and: "ja", or: "tai", amp: "&" },
    da: { and: "og", or: "eller", amp: "&" },
    ar: { and: "و", or: "أو", amp: "و" }
  };
  function intlListInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "ListFormat");
    return { locale: loc.canonical, loc: loc,
      type: intlEnumOpt(opts, "type",
        ["conjunction", "disjunction", "unit"],
        "conjunction", "ListFormat"),
      style: intlEnumOpt(opts, "style",
        ["long", "short", "narrow"], "long", "ListFormat") };
  }
  function intlListParts(o, list) {
    if (list === undefined)
      intlType("Intl.ListFormat format requires an iterable");
    var items = [];
    for (var item of list) items.push(String(item));
    var words = INTL_LIST[o.loc.language] || INTL_LIST.en;
    var conj = o.type === "disjunction" ? words.or
      : o.style === "short" && o.type === "conjunction"
      ? words.amp : words.and;
    var parts = [];
    function elem(v) {
      parts.push({ type: "element", value: v });
    }
    function lit(v) {
      parts.push({ type: "literal", value: v });
    }
    var n = items.length;
    if (n === 0) return parts;
    if (n === 1) { elem(items[0]); return parts; }
    if (o.type === "unit" && o.style === "narrow") {
      items.forEach(function (it, idx) {
        if (idx > 0) lit(" ");
        elem(it);
      });
      return parts;
    }
    if (o.loc.language === "ja" || o.loc.language === "zh") {
      var sep = o.type === "disjunction"
        ? (o.loc.language === "ja" ? "または" : "或")
        : "、";
      items.forEach(function (it, idx) {
        if (idx > 0) lit(sep);
        elem(it);
      });
      return parts;
    }
    if (n === 2) {
      elem(items[0]);
      lit(o.type === "unit" && o.style !== "long"
        ? ", " : " " + conj + " ");
      elem(items[1]);
      return parts;
    }
    // 3+: Oxford comma for en conjunction/disjunction long.
    var oxford = o.loc.language === "en" &&
      o.type !== "unit";
    for (var i = 0; i < n - 1; i++) {
      elem(items[i]);
      lit(", ");
    }
    if (!oxford) {
      // Replace final ", " with " conj " (de/fr/es style).
      parts[parts.length - 1] = { type: "literal",
        value: " " + conj + " " };
    } else {
      parts[parts.length - 1] = { type: "literal",
        value: ", " + conj + " " };
    }
    elem(items[n - 1]);
    return parts;
  }
  var IntlListFormat = intlMakeCtor("ListFormat",
    intlListInit, {
      format: function (list) {
        return intlPartsToString(intlListParts(
          intlState(this, "ListFormat"), list));
      },
      formatToParts: function (list) {
        return intlListParts(
          intlState(this, "ListFormat"), list);
      },
      resolvedOptions: function () {
        var o = intlState(this, "ListFormat");
        return { locale: o.locale, type: o.type,
          style: o.style };
      }
    });

  // ---- Intl.RelativeTimeFormat ----
  var INTL_RTF_UNITS = {
    second: ["second", "seconds", "sec.", "s"],
    minute: ["minute", "minutes", "min.", "m"],
    hour: ["hour", "hours", "hr.", "h"],
    day: ["day", "days", "day", "d"],
    week: ["week", "weeks", "wk.", "w"],
    month: ["month", "months", "mo.", "mo"],
    quarter: ["quarter", "quarters", "qtr.", "q"],
    year: ["year", "years", "yr.", "y"]
  };
  var INTL_RTF_AUTO = {
    "second:-1": "1 second ago", "second:1": "in 1 second",
    "minute:-1": "1 minute ago", "minute:1": "in 1 minute",
    "hour:-1": "1 hour ago", "hour:1": "in 1 hour",
    "day:-1": "yesterday", "day:0": "today",
    "day:1": "tomorrow",
    "week:-1": "last week", "week:0": "this week",
    "week:1": "next week",
    "month:-1": "last month", "month:0": "this month",
    "month:1": "next month",
    "quarter:-1": "last quarter", "quarter:0":
      "this quarter", "quarter:1": "next quarter",
    "year:-1": "last year", "year:0": "this year",
    "year:1": "next year"
  };
  var INTL_RTF_LOCALE = {
    de: { past: "vor {n} {u}", future: "in {n} {u}",
      units: { second: ["Sekunde", "Sekunden"],
        minute: ["Minute", "Minuten"], hour: ["Stunde",
        "Stunden"], day: ["Tag", "Tagen"], week: ["Woche",
        "Wochen"], month: ["Monat", "Monaten"],
        quarter: ["Quartal", "Quartalen"],
        year: ["Jahr", "Jahren"] },
      auto: { "day:-1": "gestern", "day:0": "heute",
        "day:1": "morgen" } },
    fr: { past: "il y a {n} {u}", future: "dans {n} {u}",
      units: { second: ["seconde", "secondes"],
        minute: ["minute", "minutes"], hour: ["heure",
        "heures"], day: ["jour", "jours"], week: ["semaine",
        "semaines"], month: ["mois", "mois"],
        quarter: ["trimestre", "trimestres"],
        year: ["an", "ans"] },
      auto: { "day:-1": "hier", "day:0": "aujourd'hui",
        "day:1": "demain" } },
    es: { past: "hace {n} {u}", future: "dentro de {n} {u}",
      units: { second: ["segundo", "segundos"],
        minute: ["minuto", "minutos"], hour: ["hora",
        "horas"], day: ["día", "días"], week: ["semana",
        "semanas"], month: ["mes", "meses"],
        quarter: ["trimestre", "trimestres"],
        year: ["año", "años"] },
      auto: { "day:-1": "ayer", "day:0": "hoy",
        "day:1": "mañana" } }
  };
  function intlRtfInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "RelativeTimeFormat");
    var o = { locale: loc.canonical, loc: loc,
      style: intlEnumOpt(opts, "style",
        ["long", "short", "narrow"], "long",
        "RelativeTimeFormat"),
      numeric: intlEnumOpt(opts, "numeric",
        ["always", "auto"], "always", "RelativeTimeFormat") };
    o.numberingSystem = intlNumberingSystem(loc, opts);
    var nfOpts = Object.assign({}, opts);
    delete nfOpts.style;
    delete nfOpts.numeric;
    o.nf = intlNumberFormatInit(locales, nfOpts);
    return o;
  }
  function intlRtfParts(o, value, unit) {
    var v = Number(value);
    if (!isFinite(v))
      intlRange("Invalid value for Intl.RelativeTimeFormat");
    unit = String(unit);
    var singular = unit.replace(/s$/, "");
    if (!INTL_RTF_UNITS[singular])
      intlRange("Invalid unit argument for " +
        "Intl.RelativeTimeFormat() '" + unit + "'");
    var lang = o.loc.language;
    if (o.numeric === "auto" && lang === "en") {
      var auto = INTL_RTF_AUTO[singular + ":" + v];
      if (auto)
        return [{ type: "literal", value: auto }];
    }
    var local = INTL_RTF_LOCALE[lang];
    if (o.numeric === "auto" && local && local.auto) {
      var la = local.auto[singular + ":" + v];
      if (la) return [{ type: "literal", value: la }];
    }
    var numStr = intlPartsToString(
      intlNumberParts(o.nf, Math.abs(v)));
    var unitName;
    if (local) {
      var pair = local.units[singular];
      unitName = Math.abs(v) === 1 ? pair[0] : pair[1];
      var tmpl = v < 0 ? local.past : local.future;
      var text = tmpl.replace("{n}", numStr)
        .replace("{u}", unitName);
      return [{ type: "literal", value: text }];
    }
    var t = INTL_RTF_UNITS[singular];
    unitName = o.style === "long"
      ? (Math.abs(v) === 1 ? t[0] : t[1])
      : o.style === "short" ? t[2] : t[3];
    var parts = [];
    if (v < 0) {
      parts.push({ type: "integer", value: numStr,
        unit: singular });
      parts.push({ type: "literal",
        value: o.style === "narrow" ? unitName + " ago"
          : " " + unitName + " ago" });
    } else {
      parts.push({ type: "literal", value: "in " });
      parts.push({ type: "integer", value: numStr,
        unit: singular });
      parts.push({ type: "literal",
        value: o.style === "narrow" ? unitName
          : " " + unitName });
    }
    return parts;
  }
  var IntlRelativeTimeFormat = intlMakeCtor(
    "RelativeTimeFormat", intlRtfInit, {
      format: function (value, unit) {
        return intlPartsToString(intlRtfParts(
          intlState(this, "RelativeTimeFormat"), value, unit));
      },
      formatToParts: function (value, unit) {
        return intlRtfParts(
          intlState(this, "RelativeTimeFormat"), value, unit);
      },
      resolvedOptions: function () {
        var o = intlState(this, "RelativeTimeFormat");
        return { locale: o.locale, style: o.style,
          numeric: o.numeric,
          numberingSystem: o.numberingSystem };
      }
    });

  // ---- Intl.Locale ----
  var INTL_LIKELY = {
    en: ["Latn", "US"], de: ["Latn", "DE"],
    fr: ["Latn", "FR"], es: ["Latn", "ES"],
    it: ["Latn", "IT"], pt: ["Latn", "BR"],
    nl: ["Latn", "NL"], ja: ["Jpan", "JP"],
    zh: ["Hans", "CN"], ko: ["Kore", "KR"],
    ru: ["Cyrl", "RU"], ar: ["Arab", "EG"],
    pl: ["Latn", "PL"], sv: ["Latn", "SE"],
    fi: ["Latn", "FI"], da: ["Latn", "DK"],
    he: ["Hebr", "IL"], hi: ["Deva", "IN"],
    th: ["Thai", "TH"], tr: ["Latn", "TR"],
    uk: ["Cyrl", "UA"], vi: ["Latn", "VN"],
    id: ["Latn", "ID"], cs: ["Latn", "CZ"],
    el: ["Grek", "GR"], hu: ["Latn", "HU"],
    nb: ["Latn", "NO"], nn: ["Latn", "NO"]
  };
  function IntlLocale(tag, options) {
    if (!(this instanceof IntlLocale))
      intlType("Constructor Intl.Locale requires 'new'");
    if (tag === undefined)
      intlType("Intl.Locale requires a language tag");
    var parsed = intlParseLocale(
      tag && typeof tag === "object" &&
      typeof tag.baseName === "string" ? tag.toString() : tag);
    var opts = intlOptions(options, "Locale");
    ["language", "script", "region"].forEach(function (k) {
      if (opts[k] !== undefined) parsed[k] = String(opts[k]);
    });
    if (parsed.script)
      parsed.script = parsed.script[0].toUpperCase() +
        parsed.script.slice(1).toLowerCase();
    if (parsed.region)
      parsed.region = parsed.region.toUpperCase();
    parsed.language = parsed.language.toLowerCase();
    var uKeys = { calendar: "ca", collation: "co",
      hourCycle: "hc", caseFirst: "kf", numeric: "kn",
      numberingSystem: "nu" };
    var uTouched = false;
    Object.keys(uKeys).forEach(function (k) {
      if (opts[k] !== undefined) {
        uTouched = true;
        var val = k === "numeric"
          ? (opts[k] ? "true" : "false") : String(opts[k]);
        parsed.u[uKeys[k]] = val;
      }
    });
    // Rebuild -u- extension from parsed.u if options set any
    var uParts = [];
    if (uTouched) {
    Object.keys(parsed.u).sort().forEach(function (k) {
      if (k === "_attr") {
        parsed.u._attr.forEach(function (a) {
          uParts.push(a);
        });
        return;
      }
      uParts.push(k);
      if (parsed.u[k] !== "true")
        parsed.u[k].split("-").forEach(function (v) {
          uParts.push(v);
        });
    });
    if (uParts.length) parsed.extensions.u = uParts;
    else delete parsed.extensions.u;
    }
    parsed.baseName = parsed.language +
      (parsed.script ? "-" + parsed.script : "") +
      (parsed.region ? "-" + parsed.region : "") +
      (parsed.variants.length
        ? "-" + parsed.variants.join("-") : "");
    parsed.canonical = parsed.toString();
    intlBrand.set(this, parsed);
  }
  Object.defineProperty(IntlLocale, "name",
    { value: "Locale" });
  Object.defineProperty(IntlLocale, "length", { value: 1 });
  Object.defineProperty(IntlLocale.prototype,
    Symbol.toStringTag,
    { value: "Intl.Locale", writable: false,
      enumerable: false, configurable: true });
  ["language", "script", "region", "baseName"].forEach(
    function (k) {
      defGetter(IntlLocale.prototype, k, function () {
        return intlState(this, "Locale")[k];
      });
    });
  [["calendar", "ca"], ["collation", "co"],
   ["hourCycle", "hc"], ["caseFirst", "kf"],
   ["numberingSystem", "nu"]].forEach(function (pair) {
    defGetter(IntlLocale.prototype, pair[0], function () {
      return intlState(this, "Locale").u[pair[1]];
    });
  });
  defGetter(IntlLocale.prototype, "numeric", function () {
    var v = intlState(this, "Locale").u.kn;
    return v === undefined ? undefined : v === "true";
  });
  defMethod(IntlLocale.prototype, "toString", function () {
    return intlState(this, "Locale").toString();
  });
  defMethod(IntlLocale.prototype, "maximize", function () {
    var p = intlState(this, "Locale");
    var likely = INTL_LIKELY[p.language];
    var tag = p.language +
      "-" + (p.script || (likely && likely[0]) || "Latn") +
      "-" + (p.region || (likely && likely[1]) || "US");
    var rest = p.toString().slice(p.baseName.length);
    return new IntlLocale(tag + rest);
  });
  defMethod(IntlLocale.prototype, "minimize", function () {
    var p = intlState(this, "Locale");
    var likely = INTL_LIKELY[p.language];
    var script = p.script, region = p.region;
    if (likely) {
      if (script === likely[0] && region === likely[1]) {
        script = undefined; region = undefined;
      } else if (script === likely[0]) script = undefined;
    }
    var tag = p.language +
      (script ? "-" + script : "") +
      (region ? "-" + region : "");
    var rest = p.toString().slice(p.baseName.length);
    return new IntlLocale(tag + rest);
  });

  // ---- Intl.DisplayNames ----
  var INTL_DN = {
    language: { en: "English", de: "German", fr: "French",
      es: "Spanish", it: "Italian", pt: "Portuguese",
      nl: "Dutch", ja: "Japanese", zh: "Chinese",
      ko: "Korean", ru: "Russian", ar: "Arabic",
      hi: "Hindi", pl: "Polish", sv: "Swedish",
      fi: "Finnish", da: "Danish", nb: "Norwegian Bokmål",
      nn: "Norwegian Nynorsk", tr: "Turkish", uk: "Ukrainian",
      cs: "Czech", el: "Greek", he: "Hebrew", th: "Thai",
      vi: "Vietnamese", id: "Indonesian", hu: "Hungarian",
      ro: "Romanian", bg: "Bulgarian", hr: "Croatian",
      sk: "Slovak", sl: "Slovenian", lt: "Lithuanian",
      lv: "Latvian", et: "Estonian", fa: "Persian",
      ur: "Urdu", bn: "Bengali", ta: "Tamil", te: "Telugu",
      mr: "Marathi", gu: "Gujarati", kn: "Kannada",
      ml: "Malayalam", pa: "Punjabi", sw: "Swahili",
      am: "Amharic", az: "Azerbaijani", ka: "Georgian",
      kk: "Kazakh", ms: "Malay", tl: "Tagalog" },
    region: { US: "United States", GB: "United Kingdom",
      DE: "Germany", FR: "France", ES: "Spain", IT: "Italy",
      PT: "Portugal", NL: "Netherlands", JP: "Japan",
      CN: "China", KR: "South Korea", RU: "Russia",
      BR: "Brazil", MX: "Mexico", CA: "Canada",
      AU: "Australia", IN: "India", CH: "Switzerland",
      AT: "Austria", BE: "Belgium", SE: "Sweden",
      NO: "Norway", DK: "Denmark", FI: "Finland",
      PL: "Poland", TR: "Turkey", IL: "Israel",
      EG: "Egypt", ZA: "South Africa", NG: "Nigeria",
      KE: "Kenya", AR: "Argentina", CL: "Chile",
      CO: "Colombia", PE: "Peru", NZ: "New Zealand",
      IE: "Ireland", GR: "Greece", CZ: "Czechia",
      HU: "Hungary", RO: "Romania", UA: "Ukraine",
      VN: "Vietnam", TH: "Thailand", ID: "Indonesia",
      MY: "Malaysia", SG: "Singapore", PH: "Philippines",
      TW: "Taiwan", HK: "Hong Kong", SA: "Saudi Arabia",
      AE: "United Arab Emirates", IR: "Iran", IQ: "Iraq",
      PK: "Pakistan", BD: "Bangladesh" },
    script: { Latn: "Latin", Cyrl: "Cyrillic",
      Arab: "Arabic", Hans: "Simplified Han",
      Hant: "Traditional Han", Jpan: "Japanese",
      Kore: "Korean", Hebr: "Hebrew", Deva: "Devanagari",
      Grek: "Greek", Thai: "Thai", Armn: "Armenian",
      Geor: "Georgian", Ethi: "Ethiopic" },
    calendar: { gregory: "Gregorian Calendar",
      buddhist: "Buddhist Calendar", chinese:
      "Chinese Calendar", islamic: "Hijri Calendar",
      hebrew: "Hebrew Calendar", japanese:
      "Japanese Calendar", persian: "Persian Calendar",
      coptic: "Coptic Calendar", ethiopic:
      "Ethiopic Calendar", indian: "Indian National Calendar" },
    dateTimeField: { era: "era", year: "year",
      month: "month", day: "day", weekday: "day of the week",
      dayPeriod: "AM/PM", hour: "hour", minute: "minute",
      second: "second", timeZoneName: "time zone" }
  };
  var INTL_DN_LOCALE = {
    de: { region: { US: "Vereinigte Staaten",
        GB: "Vereinigtes Königreich", DE: "Deutschland",
        FR: "Frankreich", ES: "Spanien", IT: "Italien",
        JP: "Japan", CN: "China", RU: "Russland",
        BR: "Brasilien", MX: "Mexiko", CA: "Kanada",
        AU: "Australien", IN: "Indien", CH: "Schweiz",
        AT: "Österreich", NL: "Niederlande",
        PL: "Polen", TR: "Türkei" },
      language: { en: "Englisch", de: "Deutsch",
        fr: "Französisch", es: "Spanisch",
        it: "Italienisch", ja: "Japanisch",
        zh: "Chinesisch", ru: "Russisch" } },
    fr: { region: { US: "États-Unis", GB: "Royaume-Uni",
        DE: "Allemagne", FR: "France", ES: "Espagne",
        IT: "Italie", JP: "Japon", CN: "Chine",
        RU: "Russie", BR: "Brésil", CA: "Canada",
        CH: "Suisse", BE: "Belgique", NL: "Pays-Bas" },
      language: { en: "anglais", de: "allemand",
        fr: "français", es: "espagnol", it: "italien",
        ja: "japonais", zh: "chinois", ru: "russe" } },
    es: { region: { US: "Estados Unidos",
        GB: "Reino Unido", DE: "Alemania", FR: "Francia",
        ES: "España", IT: "Italia", JP: "Japón",
        CN: "China", RU: "Rusia", BR: "Brasil",
        MX: "México" },
      language: { en: "inglés", de: "alemán",
        fr: "francés", es: "español", it: "italiano",
        ja: "japonés", zh: "chino", ru: "ruso" } }
  };
  function intlDisplayNamesInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "DisplayNames");
    if (opts.type === undefined)
      intlType("Intl.DisplayNames requires a type option");
    return { locale: loc.canonical, loc: loc,
      style: intlEnumOpt(opts, "style",
        ["long", "short", "narrow"], "long", "DisplayNames"),
      type: intlEnumOpt(opts, "type",
        ["language", "region", "script", "currency",
         "calendar", "dateTimeField"], undefined,
        "DisplayNames"),
      fallback: intlEnumOpt(opts, "fallback",
        ["code", "none"], "code", "DisplayNames"),
      languageDisplay: intlEnumOpt(opts, "languageDisplay",
        ["dialect", "standard"], "dialect", "DisplayNames") };
  }
  var IntlDisplayNames = intlMakeCtor("DisplayNames",
    intlDisplayNamesInit, {
      of: function (code) {
        var o = intlState(this, "DisplayNames");
        code = String(code);
        var name;
        var local = INTL_DN_LOCALE[o.loc.language];
        if (o.type === "currency") {
          var cur = INTL_CURRENCIES[code.toUpperCase()];
          name = cur ? cur[2] : undefined;
        } else if (o.type === "language") {
          var parsed = intlParseLocale(code);
          var dialectNames = { "en-GB": "British English",
            "en-US": "American English",
            "en-AU": "Australian English",
            "en-CA": "Canadian English",
            "pt-BR": "Brazilian Portuguese",
            "pt-PT": "European Portuguese",
            "zh-Hans": "Simplified Chinese",
            "zh-Hant": "Traditional Chinese",
            "es-MX": "Mexican Spanish",
            "fr-CA": "Canadian French",
            "de-AT": "Austrian German",
            "de-CH": "Swiss High German" };
          if (dialectNames[parsed.baseName] &&
              o.languageDisplay === "dialect") {
            name = dialectNames[parsed.baseName];
            return name;
          }
          var base = INTL_DN.language[parsed.language];
          if (base && parsed.region &&
              INTL_DN.region[parsed.region] &&
              o.languageDisplay === "dialect")
            name = base + " (" +
              INTL_DN.region[parsed.region] + ")";
          else name = base;
          if (local && local.language &&
              local.language[parsed.language] &&
              !parsed.region)
            name = local.language[parsed.language];
        } else {
          var key = o.type === "region"
            ? code.toUpperCase()
            : o.type === "script"
            ? code[0].toUpperCase() +
              code.slice(1).toLowerCase() : code;
          if (local && local[o.type] && local[o.type][key])
            name = local[o.type][key];
          else name = INTL_DN[o.type][key];
        }
        if (o.type === "region" &&
            code.toUpperCase() === "ZZ")
          return "Unknown Region";
        if (name !== undefined) return name;
        return o.fallback === "code" ? code : undefined;
      },
      resolvedOptions: function () {
        var o = intlState(this, "DisplayNames");
        var r = { locale: o.locale, style: o.style,
          type: o.type, fallback: o.fallback };
        if (o.type === "language")
          r.languageDisplay = o.languageDisplay;
        return r;
      }
    });

  // ---- Intl.Segmenter ----
  function intlSegmenterInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "Segmenter");
    return { locale: loc.canonical, loc: loc,
      granularity: intlEnumOpt(opts, "granularity",
        ["grapheme", "word", "sentence"], "grapheme",
        "Segmenter") };
  }
  function intlSegments(o, input) {
    input = String(input);
    var out = [];
    if (o.granularity === "grapheme") {
      var re = /(?:\r\n|[\u{1F1E6}-\u{1F1FF}]{2}|.[\u0300-\u036F\u1AB0-\u1AFF\u1DC0-\u1DFF\u20D0-\u20FF\uFE00-\uFE0F\uFE20-\uFE2F\u{1F3FB}-\u{1F3FF}]*(?:\u200D.[\u0300-\u036F\uFE00-\uFE0F\u{1F3FB}-\u{1F3FF}]*)*)/gsu;
      var m;
      while ((m = re.exec(input)) !== null) {
        if (m[0] === "") { re.lastIndex++; continue; }
        out.push({ segment: m[0], index: m.index,
          input: input });
      }
    } else if (o.granularity === "word") {
      var wre = /[\p{L}\p{M}]+(?:['’][\p{L}\p{M}]+)*|\p{N}+(?:[.,]\p{N}+)*|\s+|./gsu;
      var wm;
      while ((wm = wre.exec(input)) !== null) {
        if (wm[0] === "") { wre.lastIndex++; continue; }
        out.push({ segment: wm[0], index: wm.index,
          input: input,
          isWordLike: /[\p{L}\p{N}]/u.test(wm[0]) });
      }
    } else {
      var sre = /[^.!?…]+(?:[.!?…]+["'”’)]*)?\s*|\s+/gsu;
      var sm;
      while ((sm = sre.exec(input)) !== null) {
        if (sm[0] === "") { sre.lastIndex++; continue; }
        out.push({ segment: sm[0], index: sm.index,
          input: input });
      }
    }
    return out;
  }
  var IntlSegmenter = intlMakeCtor("Segmenter",
    intlSegmenterInit, {
      segment: function (input) {
        var o = intlState(this, "Segmenter");
        var segments = intlSegments(o, input);
        var result = {};
        result.containing = function (index) {
          index = Number(index);
          for (var i = 0; i < segments.length; i++) {
            var s = segments[i];
            if (index >= s.index &&
                index < s.index + s.segment.length)
              return s;
          }
          return undefined;
        };
        result[Symbol.iterator] = function () {
          var i = 0;
          return { next: function () {
            return i < segments.length
              ? { value: segments[i++], done: false }
              : { value: undefined, done: true };
          } };
        };
        return result;
      },
      resolvedOptions: function () {
        var o = intlState(this, "Segmenter");
        return { locale: o.locale,
          granularity: o.granularity };
      }
    });

  // ---- Intl.DurationFormat ----
  var INTL_DURATION_UNITS = ["years", "months", "weeks",
    "days", "hours", "minutes", "seconds", "milliseconds",
    "microseconds", "nanoseconds"];
  var INTL_DURATION_NAMES = {
    years: ["year", "years", "yr", "y"],
    months: ["month", "months", "mo", "mo"],
    weeks: ["week", "weeks", "wk", "w"],
    days: ["day", "days", "day", "d"],
    hours: ["hour", "hours", "hr", "h"],
    minutes: ["minute", "minutes", "min", "m"],
    seconds: ["second", "seconds", "sec", "s"],
    milliseconds: ["millisecond", "milliseconds", "ms",
      "ms"],
    microseconds: ["microsecond", "microseconds", "µs",
      "µs"],
    nanoseconds: ["nanosecond", "nanoseconds", "ns", "ns"]
  };
  function intlDurationInit(locales, options) {
    var loc = intlResolveLocale(locales);
    var opts = intlOptions(options, "DurationFormat");
    var o = { locale: loc.canonical, loc: loc,
      style: intlEnumOpt(opts, "style",
        ["long", "short", "narrow", "digital"], "short",
        "DurationFormat") };
    o.numberingSystem = intlNumberingSystem(loc, opts);
    o.units = {};
    INTL_DURATION_UNITS.forEach(function (u) {
      o.units[u] = intlEnumOpt(opts, u,
        ["long", "short", "narrow", "numeric", "2-digit"],
        o.style === "digital" &&
          (u === "hours" || u === "minutes" ||
           u === "seconds")
          ? (u === "hours" ? "numeric" : "2-digit")
          : o.style, "DurationFormat");
      o.units[u + "Display"] = intlEnumOpt(opts,
        u + "Display", ["auto", "always"], "auto",
        "DurationFormat");
    });
    o.fractionalDigits = opts.fractionalDigits !== undefined
      ? intlIntOpt(opts, "fractionalDigits", 0, 9, undefined,
          "DurationFormat") : undefined;
    return o;
  }
  function intlDurationParts(o, duration) {
    if (!duration || typeof duration !== "object")
      intlType("Intl.DurationFormat format requires a " +
        "duration object");
    var vals = {};
    var any = false, negative = false;
    INTL_DURATION_UNITS.forEach(function (u) {
      var v = duration[u];
      vals[u] = v === undefined ? 0 : Number(v);
      if (!isFinite(vals[u]) ||
          Math.floor(vals[u]) !== vals[u])
        intlRange("Invalid duration value for " + u);
      if (vals[u] !== 0) any = true;
      if (vals[u] < 0) negative = true;
    });
    if (!any && o.style !== "digital" &&
        !INTL_DURATION_UNITS.some(function (u) {
          return o.units[u + "Display"] === "always";
        }))
      return [];
    var parts = [];
    if (negative)
      parts.push({ type: "minusSign", value: "-" });
    if (o.style === "digital") {
      var h = Math.abs(vals.hours), mi = Math.abs(vals.minutes),
        se = Math.abs(vals.seconds);
      var lead = [];
      ["years", "months", "weeks", "days"].forEach(
        function (u) {
          if (vals[u]) lead.push(Math.abs(vals[u]) + " " +
            INTL_DURATION_NAMES[u][2]);
        });
      if (lead.length)
        parts.push({ type: "literal",
          value: lead.join(", ") + ", " });
      var clock = (h || vals.hoursDisplay === "always"
        ? h + ":" + intlPad(mi, 2) : String(mi)) +
        ":" + intlPad(se, 2);
      var frac = vals.milliseconds * 1e6 +
        vals.microseconds * 1e3 + vals.nanoseconds;
      if (frac) {
        var fs = intlPad(Math.abs(frac), 9)
          .replace(/0+$/, "");
        clock += "." + fs;
      }
      parts.push({ type: "literal", value: clock });
      return parts;
    }
    var items = [];
    INTL_DURATION_UNITS.forEach(function (u) {
      var v = Math.abs(vals[u]);
      if (v === 0 && o.units[u + "Display"] !== "always")
        return;
      var names = INTL_DURATION_NAMES[u];
      var style = o.units[u];
      var unitName = style === "long"
        ? (v === 1 ? names[0] : names[1])
        : style === "narrow" ? names[3]
        : names[2];
      if (u === "seconds" && style === "short")
        unitName = "sec";
      items.push({ value: String(v), unit: u,
        unitName: unitName,
        narrow: style === "narrow" });
    });
    items.forEach(function (it, idx) {
      if (idx > 0)
        parts.push({ type: "literal", value: ", " });
      parts.push({ type: "integer", value: it.value,
        unit: it.unit.replace(/s$/, "") });
      parts.push({ type: "literal",
        value: it.narrow ? "" : " " });
      parts.push({ type: "unit", value: it.unitName });
    });
    return parts;
  }
  var IntlDurationFormat = intlMakeCtor("DurationFormat",
    intlDurationInit, {
      format: function (duration) {
        return intlPartsToString(intlDurationParts(
          intlState(this, "DurationFormat"), duration));
      },
      formatToParts: function (duration) {
        return intlDurationParts(
          intlState(this, "DurationFormat"), duration);
      },
      resolvedOptions: function () {
        var o = intlState(this, "DurationFormat");
        var r = { locale: o.locale,
          numberingSystem: o.numberingSystem,
          style: o.style };
        INTL_DURATION_UNITS.forEach(function (u) {
          r[u] = o.units[u];
          r[u + "Display"] = o.units[u + "Display"];
        });
        return r;
      }
    });

  // ---- The Intl namespace ----
  var IntlObj = {};
  Object.defineProperty(IntlObj, Symbol.toStringTag,
    { value: "Intl", writable: false, enumerable: false,
      configurable: true });
  defMethod(IntlObj, "getCanonicalLocales", function (locales) {
    return intlCanonicalLocales(locales);
  });
  defMethod(IntlObj, "supportedValuesOf", function (key) {
    switch (String(key)) {
      case "calendar":
        return ["buddhist", "chinese", "coptic", "dangi",
          "ethioaa", "ethiopic", "gregory", "hebrew",
          "indian", "islamic", "islamic-civil",
          "islamic-tbla", "islamic-umalqura", "iso8601",
          "japanese", "persian", "roc"];
      case "collation":
        return ["compat", "dict", "emoji", "eor", "phonebk",
          "phonetic", "pinyin", "searchjl", "stroke", "trad",
          "unihan", "zhuyin"];
      case "currency":
        return INTL_CURRENCY_CODES.slice();
      case "numberingSystem":
        return Object.keys(INTL_DIGITS).concat(
          ["adlm", "ahom", "bali", "bhks", "brah", "cakm",
           "cham", "diak", "gara", "gong", "gonm", "gujr",
           "gukh", "guru", "hmng", "hmnp", "java", "kali",
           "kawi", "khmr", "knda", "krai", "lana",
           "lanatham", "laoo", "lepc", "limb", "mathbold",
           "mathdbl", "mathmono", "mathsanb", "mathsans",
           "mlym", "modi", "mong", "mroo", "mtei", "mymr",
           "mymrepka", "mymrpao", "mymrshan", "mymrtlng",
           "nagm", "newa", "nkoo", "olck", "onao", "orya",
           "osma", "outlined", "rohg", "saur", "segment",
           "shrd", "sind", "sinh", "sora", "sund", "sunu",
           "takr", "talu", "tamldec", "telu", "tibt", "tirh",
           "tnsa", "tols", "vaii", "wara", "wcho"]).sort();
      case "timeZone":
        return Object.keys(INTL_ZONES).sort();
      case "unit":
        return Object.keys(INTL_UNITS).sort();
      default:
        intlRange("Invalid key : " + key);
    }
  });
  [["DateTimeFormat", IntlDateTimeFormat],
   ["NumberFormat", IntlNumberFormat],
   ["Collator", IntlCollator],
   ["PluralRules", IntlPluralRules],
   ["RelativeTimeFormat", IntlRelativeTimeFormat],
   ["ListFormat", IntlListFormat],
   ["Locale", IntlLocale],
   ["DisplayNames", IntlDisplayNames],
   ["Segmenter", IntlSegmenter],
   ["DurationFormat", IntlDurationFormat]
  ].forEach(function (pair) {
    Object.defineProperty(IntlObj, pair[0],
      { value: pair[1], writable: true, enumerable: false,
        configurable: true });
  });
  defGlobal("Intl", IntlObj, false);

  // ---- toLocaleString / localeCompare through Intl ----
  (function () {
    function patch(obj, name, fn) {
      try {
        Object.defineProperty(fn, "name", { value: name });
        Object.defineProperty(fn, "length", { value: 0 });
        Object.defineProperty(obj, name,
          { value: fn, writable: true, enumerable: false,
            configurable: true });
      } catch (e) {}
    }
    patch(Number.prototype, "toLocaleString",
      function (locales, options) {
        if (typeof this !== "number" &&
            !(this instanceof Number))
          intlType("Number.prototype.toLocaleString " +
            "requires that 'this' be a Number");
        return new IntlNumberFormat(locales, options)
          .format(Number(this));
      });
    patch(BigInt.prototype, "toLocaleString",
      function (locales, options) {
        return new IntlNumberFormat(locales, options)
          .format(BigInt(this));
      });
    patch(Date.prototype, "toLocaleString",
      function (locales, options) {
        if (isNaN(this.getTime())) return "Invalid Date";
        var opts = Object.assign({}, options);
        if (!opts.dateStyle && !opts.timeStyle &&
            !INTL_DATE_FIELDS.some(function (f) {
              return opts[f] !== undefined;
            })) {
          opts = Object.assign({}, opts,
            { year: "numeric", month: "numeric",
              day: "numeric", hour: "numeric",
              minute: "numeric", second: "numeric" });
        }
        return new IntlDateTimeFormat(locales, opts)
          .format(this);
      });
    patch(Date.prototype, "toLocaleDateString",
      function (locales, options) {
        if (isNaN(this.getTime())) return "Invalid Date";
        var opts = Object.assign({}, options);
        if (!opts.dateStyle && !opts.timeStyle &&
            !INTL_DATE_FIELDS.some(function (f) {
              return opts[f] !== undefined;
            }))
          opts = Object.assign({}, opts,
            { year: "numeric", month: "numeric",
              day: "numeric" });
        return new IntlDateTimeFormat(locales, opts)
          .format(this);
      });
    patch(Date.prototype, "toLocaleTimeString",
      function (locales, options) {
        if (isNaN(this.getTime())) return "Invalid Date";
        var opts = Object.assign({}, options);
        if (!opts.dateStyle && !opts.timeStyle &&
            !INTL_DATE_FIELDS.some(function (f) {
              return opts[f] !== undefined;
            }))
          opts = Object.assign({}, opts,
            { hour: "numeric", minute: "numeric",
              second: "numeric" });
        return new IntlDateTimeFormat(locales, opts)
          .format(this);
      });
  })();

  // ---- String localeCompare through Intl.Collator ----
  // (see header; intlCollate captured the engine's
  // localeCompare above, so this cannot recurse.)
  try {
    defMethod(String.prototype, "localeCompare",
      function (that, locales, options) {
        if (this === undefined || this === null)
          throw new TypeError(
            "String.prototype.localeCompare called on " +
            "null or undefined");
        return new IntlCollator(locales, options)
          .compare(String(this), String(that));
      });
  } catch (e) { /* frozen prototypes */ }
  try { delete G.__plutoIntlInternals; } catch (e) {}
})();

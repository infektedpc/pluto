// CSS Typed OM + Houdini-ish + CSSOM tail (round R18,
// Erin 2026-12-18 "continue to do rounds and rounds of
// js api's"; beyond-100 list in tok-js/docs/
// WEB-API-NEXT.md). One shared family file run verbatim
// in both engines (QuickJS via api178.rs after
// tail_family.js; tok-js prelude parts 32/33 split at
// the marker below for bytecode budget, helpers
// imported from R12 __plutoFamilyHelpers).
//
// Probe first (2026-12-18, both engines): every Typed
// OM name was undefined except a stub CSSStyleValue
// (legal ctor, parse returned the stub); the CSS
// namespace existed only in QuickJS (native
// supports/escape, supports("display:flex") wrongly
// false, no registerProperty/paintWorklet/unit
// factories) and not at all in tok-js; QuickJS
// attributeStyleMap/computedStyleMap were plain
// objects (computedStyleMap not even a method), tok-js
// had neither; @counter-style parsed as CSSStyleRule
// type 11 and @property/@layer/@container as
// CSSStyleRule type 0, CSSGroupingRule and the rest of
// the rule tail missing in both. CSSFontFaceRule /
// CSSConditionRule / MediaQueryList already existed
// identically (css_obs_family.js, R4).
//
// What is real: numeric values parse/serialize/convert
// and do add/sub/mul/div/min/max/equals with calc()
// expression parsing; keyword/unparsed/variable-
// reference/transform/image values; attributeStyleMap
// set/append/delete/clear reflected in inline style;
// computedStyleMap over getComputedStyle + inline +
// custom-property inheritance/registered initials;
// CSS.registerProperty validation with the registry
// feeding parse/styleMap typing and computed fallback;
// CSS.supports/escape + unit factories in both
// engines; the remaining CSS rule types parse through
// the css_obs rule machinery (extra-type registry).
//
// HONESTY RULE: no paint/layout/animation worklet host
// exists, so (Stage 1C) CSS.paintWorklet/layoutWorklet/
// animationWorklet are not exposed at all — presence
// sent sites to addModule, which always rejected,
// instead of their no-Houdini fallback. The Worklet
// interface + internal instances stay for host wiring;
// addModule would reject NotSupported
// (never fake-registers); computedStyleMap can only
// report what the host computed-style snapshot plus
// inline/custom state expose (the sandbox test host
// snapshot is empty); @property rules parse and expose
// descriptors but do not globally register (only
// CSS.registerProperty does); CSS.supports answers
// from Pluto's known-property registry, so properties
// the cascade does not implement answer false.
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
  var defMethod = H.defMethod, defConst = H.defConst;
  var domError = H.domError, domString = H.domString;
  var requireNew = H.requireNew;
  var brandError = H.brandError;
  var protoIncludes = H.protoIncludes;
  var fixHasInstance = H.fixHasInstance;
  var chainCtor = H.chainCtor;
  void defConst;

  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function fmtNum(n) {
    if (n === 0) return "0";
    var r = Math.round(n * 1e10) / 1e10;
    return String(r);
  }
  function isIdent(text) {
    return /^-{0,2}[a-zA-Z_\u0080-\uffff][a-zA-Z0-9_\-\u0080-\uffff]*$/
      .test(text);
  }

  // ---------- interface builder (shared slot maps) --
  function makeIface(name, parent, length, init,
                     slots) {
    var proto = Object.create(parent
      ? parent.proto : Object.prototype);
    var slotFn = function (obj, member) {
      var slot = (obj && typeof obj === "object")
        ? slots.get(obj) : undefined;
      if (!slot || slot.iface !== name &&
          !protoIncludes(proto, obj)) {
        throw brandError(name, member);
      }
      return slot;
    };
    var ctor;
    if (init === null) {
      ctor = illegalCtor(name, proto);
    } else {
      ctor = function () {
        requireNew(this, ctor, name);
        var slot = { iface: name };
        slots.set(this, slot);
        init(slot, arguments, this);
        return this;
      };
      finishCtor(ctor, name, length, proto);
    }
    if (parent) chainCtor(ctor, parent.ctor);
    else fixHasInstance(ctor);
    defGlobal(name, ctor);
    return { name: name, proto: proto, ctor: ctor,
      slots: slots, slot: slotFn,
      make: function (values) {
        var obj = Object.create(proto);
        var slot = { iface: name };
        Object.keys(values || {}).forEach(function (k) {
          slot[k] = values[k];
        });
        slots.set(obj, slot);
        return obj;
      } };
  }

  // ---------- units ----------
  // unit -> [category, factor-to-canonical]; factor 0
  // means relative (font/viewport/container) units that
  // cannot convert without layout context.
  var UNITS = {
    number: [null, 1], percent: ["percent", 1],
    px: ["length", 1], cm: ["length", 96 / 2.54],
    mm: ["length", 96 / 25.4], q: ["length", 96 / 101.6],
    "in": ["length", 96], pt: ["length", 96 / 72],
    pc: ["length", 16],
    em: ["length", 0], rem: ["length", 0],
    ex: ["length", 0], ch: ["length", 0],
    cap: ["length", 0], ic: ["length", 0],
    lh: ["length", 0], rlh: ["length", 0],
    vw: ["length", 0], vh: ["length", 0],
    vi: ["length", 0], vb: ["length", 0],
    vmin: ["length", 0], vmax: ["length", 0],
    svw: ["length", 0], svh: ["length", 0],
    svi: ["length", 0], svb: ["length", 0],
    svmin: ["length", 0], svmax: ["length", 0],
    lvw: ["length", 0], lvh: ["length", 0],
    lvi: ["length", 0], lvb: ["length", 0],
    lvmin: ["length", 0], lvmax: ["length", 0],
    dvw: ["length", 0], dvh: ["length", 0],
    dvi: ["length", 0], dvb: ["length", 0],
    dvmin: ["length", 0], dvmax: ["length", 0],
    cqw: ["length", 0], cqh: ["length", 0],
    cqi: ["length", 0], cqb: ["length", 0],
    cqmin: ["length", 0], cqmax: ["length", 0],
    deg: ["angle", 1], grad: ["angle", 0.9],
    rad: ["angle", 180 / Math.PI], turn: ["angle", 360],
    s: ["time", 1], ms: ["time", 0.001],
    hz: ["frequency", 1], khz: ["frequency", 1000],
    dpi: ["resolution", 1], dpcm: ["resolution", 2.54],
    dppx: ["resolution", 96], x: ["resolution", 96],
    fr: ["flex", 1]
  };
  function unitInfo(unit) {
    return Object.prototype.hasOwnProperty.call(
      UNITS, unit) ? UNITS[unit] : null;
  }
  function validUnit(unit) {
    var u = domString(unit).toLowerCase();
    if (!unitInfo(u)) {
      throw new TypeError("Invalid unit: " + unit);
    }
    return u;
  }
  function finiteNumber(value, what) {
    var n = Number(value);
    if (!isFinite(n)) {
      throw new TypeError(what +
        ": value must be a finite number");
    }
    return n;
  }

  var valueSlots = new WeakMap();
  function slotOf(obj) {
    return (obj && typeof obj === "object")
      ? valueSlots.get(obj) : undefined;
  }
  function isStyleValue(obj) {
    return !!slotOf(obj) &&
      protoIncludes(StyleValueIface.proto, obj);
  }
  function isNumeric(obj) {
    return !!slotOf(obj) &&
      protoIncludes(NumericIface.proto, obj);
  }

  // ---------- CSSStyleValue ----------
  var StyleValueIface = makeIface("CSSStyleValue",
    null, 0, null, valueSlots);
  function serializeValue(obj) {
    var slot = slotOf(obj);
    if (!slot) throw brandError("CSSStyleValue",
                                 "toString");
    switch (slot.kind) {
      case "unit":
        if (slot.unit === "number") {
          return fmtNum(slot.value);
        }
        if (slot.unit === "percent") {
          return fmtNum(slot.value) + "%";
        }
        return fmtNum(slot.value) + slot.unit;
      case "keyword": return slot.value;
      case "generic": case "image": return slot.text;
      case "varref":
        return "var(" + slot.variable +
          (slot.fallback
            ? ", " + serializeValue(slot.fallback)
            : "") + ")";
      case "unparsed":
        return slot.members.map(function (m) {
          return typeof m === "string"
            ? m : serializeValue(m);
        }).join("");
      case "math": return serializeMath(slot);
      case "transform":
        return slot.components.map(serializeValue)
          .join(" ");
      case "component": return serializeComponent(slot);
    }
    return "";
  }
  defMethod(StyleValueIface.proto, "toString",
    function () {
      if (!isStyleValue(this)) {
        throw brandError("CSSStyleValue", "toString");
      }
      return serializeValue(this);
    }, 0);

  // ---------- CSSNumericValue ----------
  var NumericIface = makeIface("CSSNumericValue",
    StyleValueIface, 0, null, valueSlots);

  var UnitIface = makeIface("CSSUnitValue",
    NumericIface, 2, function (slot, args) {
      slot.kind = "unit";
      slot.value = finiteNumber(args[0],
        "CSSUnitValue");
      slot.unit = validUnit(args[1]);
    }, valueSlots);
  defAccessor(UnitIface.proto, "value",
    function () {
      return UnitIface.slot(this, "value").value;
    },
    function (v) {
      UnitIface.slot(this, "value").value =
        finiteNumber(v, "CSSUnitValue.value");
    });
  defGetter(UnitIface.proto, "unit", function () {
    return UnitIface.slot(this, "unit").unit;
  });
  function makeUnit(value, unit) {
    return UnitIface.make({ kind: "unit",
      value: value, unit: unit });
  }

  var KeywordIface = makeIface("CSSKeywordValue",
    StyleValueIface, 1, function (slot, args) {
      var v = domString(args[0]);
      if (!isIdent(v)) {
        throw new TypeError("CSSKeywordValue: '" + v +
          "' is not a valid keyword");
      }
      slot.kind = "keyword";
      slot.value = v;
    }, valueSlots);
  defAccessor(KeywordIface.proto, "value",
    function () {
      return KeywordIface.slot(this, "value").value;
    },
    function (v) {
      var text = domString(v);
      if (!isIdent(text)) {
        throw new TypeError("CSSKeywordValue.value: '" +
          text + "' is not a valid keyword");
      }
      KeywordIface.slot(this, "value").value = text;
    });
  function makeKeyword(value) {
    return KeywordIface.make({ kind: "keyword",
      value: value });
  }

  // ---------- math values ----------
  var MathIface = makeIface("CSSMathValue",
    NumericIface, 0, null, valueSlots);
  defGetter(MathIface.proto, "operator", function () {
    var slot = MathIface.slot(this, "operator");
    if (slot.kind !== "math") {
      throw brandError("CSSMathValue", "operator");
    }
    return slot.op;
  });

  function toNumeric(value, what) {
    if (typeof value === "number") {
      return makeUnit(finiteNumber(value, what),
                      "number");
    }
    if (isNumeric(value)) return value;
    throw new TypeError(what +
      ": argument is not a CSSNumericValue");
  }
  function numericList(args, what) {
    var out = [];
    for (var i = 0; i < args.length; i++) {
      out.push(toNumeric(args[i], what));
    }
    return out;
  }

  // CSSNumericArray (values of math sum/product/...)
  var numericArraySlots = new WeakMap();
  var NumericArrayIface = makeIface("CSSNumericArray",
    null, 0, null, numericArraySlots);
  defGetter(NumericArrayIface.proto, "length",
    function () {
      return NumericArrayIface.slot(this,
        "length").items.length;
    });
  defMethod(NumericArrayIface.proto, Symbol.iterator,
    function () {
      var items = NumericArrayIface.slot(this,
        "iterator").items;
      var index = 0;
      return { next: function () {
        return index < items.length
          ? { value: items[index++], done: false }
          : { value: undefined, done: true };
      } };
    }, 0);
  function makeNumericArray(items) {
    var obj = NumericArrayIface.make({
      items: items.slice() });
    items.forEach(function (item, i) {
      Object.defineProperty(obj, i, {
        value: item, enumerable: true,
        writable: false, configurable: false });
    });
    return obj;
  }

  function mathIface(name, op, length, variadic) {
    var iface = makeIface(name, MathIface, length,
      function (slot, args) {
        var values = numericList(args, name);
        if (variadic && values.length === 0) {
          throw new TypeError(name +
            ": at least one argument is required");
        }
        if (!variadic && values.length !== length) {
          throw new TypeError(name + ": expected " +
            length + " arguments");
        }
        slot.kind = "math";
        slot.op = op;
        slot.values = values;
      }, valueSlots);
    if (variadic || op === "clamp") {
      defGetter(iface.proto, "values", function () {
        var slot = iface.slot(this, "values");
        if (!slot.valuesArray) {
          slot.valuesArray =
            makeNumericArray(slot.values);
        }
        return slot.valuesArray;
      });
    } else {
      defGetter(iface.proto, "value", function () {
        return iface.slot(this, "value").values[0];
      });
    }
    return iface;
  }
  var MathSumIface = mathIface("CSSMathSum", "sum",
                               0, true);
  var MathProductIface = mathIface("CSSMathProduct",
                                   "product", 0, true);
  var MathNegateIface = mathIface("CSSMathNegate",
                                  "negate", 1, false);
  var MathInvertIface = mathIface("CSSMathInvert",
                                  "invert", 1, false);
  var MathMinIface = mathIface("CSSMathMin", "min",
                               0, true);
  var MathMaxIface = mathIface("CSSMathMax", "max",
                               0, true);
  var MathClampIface = (function () {
    var iface = makeIface("CSSMathClamp", MathIface, 3,
      function (slot, args) {
        if (args.length !== 3) {
          throw new TypeError(
            "CSSMathClamp: expected 3 arguments");
        }
        slot.kind = "math";
        slot.op = "clamp";
        slot.values = numericList(args, "CSSMathClamp");
      }, valueSlots);
    ["lower", "value", "upper"].forEach(
      function (field, i) {
        defGetter(iface.proto, field, function () {
          return iface.slot(this, field).values[i];
        });
      });
    return iface;
  })();
  var MATH_IFACES = { sum: MathSumIface,
    product: MathProductIface, negate: MathNegateIface,
    invert: MathInvertIface, min: MathMinIface,
    max: MathMaxIface, clamp: MathClampIface };
  function makeMath(op, values) {
    return MATH_IFACES[op].make({ kind: "math",
      op: op, values: values.slice() });
  }
  function serializeMath(slot) {
    var parts = slot.values.map(serializeValue);
    switch (slot.op) {
      case "sum": {
        var out = parts[0];
        for (var i = 1; i < parts.length; i++) {
          out += parts[i].charAt(0) === "-"
            ? " - " + parts[i].slice(1)
            : " + " + parts[i];
        }
        return "calc(" + out + ")";
      }
      case "product":
        return "calc(" + parts.join(" * ") + ")";
      case "negate": {
        var inner = slot.values[0];
        var innerSlot = slotOf(inner);
        if (innerSlot.kind === "unit") {
          return "calc(" + fmtNum(-innerSlot.value) +
            (innerSlot.unit === "number" ? ""
              : innerSlot.unit === "percent" ? "%"
              : innerSlot.unit) + ")";
        }
        return "calc(-1 * " + parts[0] + ")";
      }
      case "invert":
        return "calc(1 / " + parts[0] + ")";
      case "min": return "min(" + parts.join(", ") + ")";
      case "max": return "max(" + parts.join(", ") + ")";
      case "clamp":
        return "clamp(" + parts.join(", ") + ")";
    }
    return "";
  }

  // ---------- numeric algebra ----------
  function categoryOf(unit) {
    var info = unitInfo(unit);
    return info ? info[0] : null;
  }
  function convertible(from, to) {
    if (from === to) return true;
    var a = unitInfo(from), b = unitInfo(to);
    return !!(a && b && a[0] && a[0] === b[0] &&
              a[1] > 0 && b[1] > 0);
  }
  function convertUnitValue(slot, unit) {
    if (slot.unit === unit) return slot.value;
    var a = unitInfo(slot.unit), b = unitInfo(unit);
    return slot.value * a[1] / b[1];
  }
  function typeOf(obj) {
    var slot = slotOf(obj);
    var type = {};
    if (!slot) return type;
    if (slot.kind === "unit") {
      var cat = categoryOf(slot.unit);
      if (cat) type[cat] = 1;
      return type;
    }
    if (slot.kind !== "math") return type;
    if (slot.op === "product") {
      slot.values.forEach(function (v) {
        var t = typeOf(v);
        Object.keys(t).forEach(function (k) {
          if (k === "percentHint") return;
          type[k] = (type[k] || 0) + t[k];
        });
      });
    } else if (slot.op === "invert") {
      var t2 = typeOf(slot.values[0]);
      Object.keys(t2).forEach(function (k) {
        if (k !== "percentHint") type[k] = -t2[k];
      });
    } else {
      slot.values.forEach(function (v) {
        var t = typeOf(v);
        Object.keys(t).forEach(function (k) {
          if (k !== "percentHint") type[k] = t[k];
        });
      });
    }
    Object.keys(type).forEach(function (k) {
      if (type[k] === 0) delete type[k];
    });
    if (type.percent && type.length) {
      type.percentHint = "length";
    }
    return type;
  }
  function sumCompatible(values, what) {
    var cats = {};
    values.forEach(function (v) {
      var t = typeOf(v);
      Object.keys(t).forEach(function (k) {
        if (k !== "percentHint") cats[k] = true;
      });
    });
    var keys = Object.keys(cats);
    var ok = keys.length <= 1 ||
      (keys.length === 2 && cats.length &&
       cats.percent);
    if (!ok) {
      throw new TypeError(what +
        ": incompatible types cannot be added");
    }
  }
  function flattenSum(values, sign, out) {
    values.forEach(function (v) {
      var slot = slotOf(v);
      if (slot.kind === "math" && slot.op === "sum") {
        flattenSum(slot.values, sign, out);
      } else if (slot.kind === "math" &&
                 slot.op === "negate") {
        flattenSum(slot.values, -sign, out);
      } else if (sign < 0) {
        out.push(negateValue(v));
      } else {
        out.push(v);
      }
    });
    return out;
  }
  function combineTerms(terms) {
    var combined = [];
    terms.forEach(function (term) {
      var slot = slotOf(term);
      var placed = false;
      if (slot.kind === "unit") {
        for (var i = 0; i < combined.length; i++) {
          var other = slotOf(combined[i]);
          if (other.kind === "unit" &&
              convertible(slot.unit, other.unit)) {
            combined[i] = makeUnit(
              other.value +
                convertUnitValue(slot, other.unit),
              other.unit);
            placed = true;
            break;
          }
        }
      }
      if (!placed) combined.push(term);
    });
    combined = combined.filter(function (term) {
      var slot = slotOf(term);
      return !(slot.kind === "unit" &&
               slot.value === 0 && combined.length > 1);
    });
    if (combined.length === 0) {
      return makeUnit(0, "number");
    }
    if (combined.length === 1) return combined[0];
    return makeMath("sum", combined);
  }
  function addValues(values, what) {
    sumCompatible(values, what);
    return combineTerms(flattenSum(values, 1, []));
  }
  function negateValue(v) {
    var slot = slotOf(v);
    if (slot.kind === "unit") {
      return makeUnit(-slot.value, slot.unit);
    }
    if (slot.kind === "math" && slot.op === "negate") {
      return slot.values[0];
    }
    if (slot.kind === "math" && slot.op === "sum") {
      return combineTerms(flattenSum([v], -1, []));
    }
    return makeMath("negate", [v]);
  }
  function scaleValue(v, factor) {
    var slot = slotOf(v);
    if (slot.kind === "unit") {
      return makeUnit(slot.value * factor, slot.unit);
    }
    if (slot.kind === "math" && slot.op === "sum") {
      return combineTerms(slot.values.map(
        function (term) {
          return scaleValue(term, factor);
        }));
    }
    if (slot.kind === "math" && slot.op === "negate") {
      return negateValue(scaleValue(slot.values[0],
                                    factor));
    }
    return makeMath("product",
      [makeUnit(factor, "number"), v]);
  }
  function isNumberValue(v) {
    var slot = slotOf(v);
    return slot.kind === "unit" &&
      slot.unit === "number";
  }
  function mulValues(values) {
    var factor = 1;
    var rest = [];
    values.forEach(function (v) {
      if (isNumberValue(v)) {
        factor *= slotOf(v).value;
      } else if (slotOf(v).kind === "math" &&
                 slotOf(v).op === "product") {
        slotOf(v).values.forEach(function (term) {
          if (isNumberValue(term)) {
            factor *= slotOf(term).value;
          } else {
            rest.push(term);
          }
        });
      } else {
        rest.push(v);
      }
    });
    if (rest.length === 0) {
      return makeUnit(factor, "number");
    }
    if (rest.length === 1) {
      return factor === 1 ? rest[0]
        : scaleValue(rest[0], factor);
    }
    var terms = factor === 1 ? rest
      : [makeUnit(factor, "number")].concat(rest);
    return makeMath("product", terms);
  }
  function invertValue(v) {
    var slot = slotOf(v);
    if (slot.kind === "unit") {
      if (slot.value === 0) {
        throw new TypeError(
          "CSSNumericValue.invert: division by zero");
      }
      if (slot.unit === "number") {
        return makeUnit(1 / slot.value, "number");
      }
    }
    if (slot.kind === "math" && slot.op === "invert") {
      return slot.values[0];
    }
    return makeMath("invert", [v]);
  }
  function divValues(self, values) {
    var result = self;
    values.forEach(function (v) {
      if (isNumberValue(v)) {
        if (slotOf(v).value === 0) {
          throw new TypeError(
            "CSSNumericValue.div: division by zero");
        }
        result = scaleValue(result,
                            1 / slotOf(v).value);
        return;
      }
      var a = slotOf(result), b = slotOf(v);
      if (a.kind === "unit" && b.kind === "unit" &&
          convertible(a.unit, b.unit)) {
        if (b.value === 0) {
          throw new TypeError(
            "CSSNumericValue.div: division by zero");
        }
        result = makeUnit(
          convertUnitValue(a, b.unit) / b.value,
          "number");
        return;
      }
      result = mulValues([result, invertValue(v)]);
    });
    return result;
  }
  function minMaxValues(op, values) {
    sumCompatible(values, "CSSNumericValue." + op);
    var allUnit = values.every(function (v) {
      return slotOf(v).kind === "unit";
    });
    if (allUnit) {
      var unit = slotOf(values[0]).unit;
      var convertibleAll = values.every(function (v) {
        return convertible(slotOf(v).unit, unit);
      });
      if (convertibleAll) {
        var nums = values.map(function (v) {
          return convertUnitValue(slotOf(v), unit);
        });
        return makeUnit(op === "min"
          ? Math.min.apply(null, nums)
          : Math.max.apply(null, nums), unit);
      }
    }
    return makeMath(op, values);
  }
  function numericEquals(a, b) {
    var sa = slotOf(a), sb = slotOf(b);
    if (sa.kind === "unit" && sb.kind === "unit") {
      return convertible(sa.unit, sb.unit) &&
        Math.abs(convertUnitValue(sa, sb.unit) -
                 sb.value) < 1e-9;
    }
    var na = addValues([a], "equals");
    var nb = addValues([b], "equals");
    var ta = slotOf(na), tb = slotOf(nb);
    if (ta.kind === "unit" || tb.kind === "unit") {
      return ta.kind === tb.kind &&
        numericEquals(na, nb);
    }
    if (ta.op !== tb.op ||
        ta.values.length !== tb.values.length) {
      return false;
    }
    return ta.values.every(function (v, i) {
      return numericEquals(v, tb.values[i]);
    });
  }
  function toUnit(obj, unit) {
    var slot = slotOf(obj);
    if (slot.kind === "unit") {
      if (!convertible(slot.unit, unit)) {
        throw new TypeError("CSSNumericValue.to: " +
          "cannot convert " + slot.unit + " to " + unit);
      }
      return makeUnit(convertUnitValue(slot, unit),
                      unit);
    }
    if (slot.kind === "math" &&
        (slot.op === "sum" || slot.op === "min" ||
         slot.op === "max" || slot.op === "clamp")) {
      var converted = slot.values.map(function (v) {
        return toUnit(v, unit);
      });
      if (slot.op === "sum") {
        return combineTerms(converted);
      }
      if (slot.op === "clamp") {
        return makeMath("clamp", converted);
      }
      return minMaxValues(slot.op, converted);
    }
    if (slot.kind === "math" && slot.op === "negate") {
      return negateValue(toUnit(slot.values[0], unit));
    }
    throw new TypeError("CSSNumericValue.to: " +
      "cannot convert to " + unit);
  }

  function numericSelf(self, member) {
    if (!isNumeric(self)) {
      throw brandError("CSSNumericValue", member);
    }
    return self;
  }
  defMethod(NumericIface.proto, "add", function () {
    numericSelf(this, "add");
    return addValues([this].concat(
      numericList(arguments, "CSSNumericValue.add")),
      "CSSNumericValue.add");
  }, 0);
  defMethod(NumericIface.proto, "sub", function () {
    numericSelf(this, "sub");
    var rest = numericList(arguments,
      "CSSNumericValue.sub");
    sumCompatible([this].concat(rest),
                  "CSSNumericValue.sub");
    return combineTerms(flattenSum([this], 1, [])
      .concat(flattenSum(rest, -1, [])));
  }, 0);
  defMethod(NumericIface.proto, "mul", function () {
    numericSelf(this, "mul");
    return mulValues([this].concat(
      numericList(arguments, "CSSNumericValue.mul")));
  }, 0);
  defMethod(NumericIface.proto, "div", function () {
    numericSelf(this, "div");
    return divValues(this, numericList(arguments,
      "CSSNumericValue.div"));
  }, 0);
  defMethod(NumericIface.proto, "min", function () {
    numericSelf(this, "min");
    return minMaxValues("min", [this].concat(
      numericList(arguments, "CSSNumericValue.min")));
  }, 0);
  defMethod(NumericIface.proto, "max", function () {
    numericSelf(this, "max");
    return minMaxValues("max", [this].concat(
      numericList(arguments, "CSSNumericValue.max")));
  }, 0);
  defMethod(NumericIface.proto, "equals", function () {
    numericSelf(this, "equals");
    var self = this;
    return numericList(arguments,
      "CSSNumericValue.equals").every(function (v) {
        return numericEquals(self, v);
      });
  }, 0);
  defMethod(NumericIface.proto, "to", function (unit) {
    numericSelf(this, "to");
    return toUnit(this, validUnit(unit));
  }, 1);
  defMethod(NumericIface.proto, "toSum", function () {
    numericSelf(this, "toSum");
    var units = [];
    for (var i = 0; i < arguments.length; i++) {
      units.push(validUnit(arguments[i]));
    }
    var terms = flattenSum([this], 1, []);
    if (units.length === 0) {
      var combined = combineTerms(terms);
      return slotOf(combined).kind === "math" &&
        slotOf(combined).op === "sum"
        ? combined : makeMath("sum", [combined]);
    }
    var buckets = units.map(function () { return []; });
    terms.forEach(function (term) {
      var slot = slotOf(term);
      var placed = false;
      if (slot.kind === "unit") {
        for (var j = 0; j < units.length; j++) {
          if (convertible(slot.unit, units[j])) {
            buckets[j].push(makeUnit(
              convertUnitValue(slot, units[j]),
              units[j]));
            placed = true;
            break;
          }
        }
      }
      if (!placed) {
        throw new TypeError("CSSNumericValue.toSum: " +
          "cannot convert " + serializeValue(term) +
          " to any of " + units.join(", "));
      }
    });
    var out = buckets.map(function (bucket, i) {
      return bucket.length
        ? combineTerms(bucket) : makeUnit(0, units[i]);
    });
    return makeMath("sum", out);
  }, 0);
  defMethod(NumericIface.proto, "type", function () {
    numericSelf(this, "type");
    return typeOf(this);
  }, 0);
  defMethod(NumericIface.proto, "neg", function () {
    numericSelf(this, "neg");
    return negateValue(this);
  }, 0);
  defMethod(NumericIface.proto, "invert", function () {
    numericSelf(this, "invert");
    return invertValue(this);
  }, 0);

  // ---------- variable reference / unparsed ----------
  var VarRefIface = makeIface(
    "CSSVariableReferenceValue", StyleValueIface, 1,
    function (slot, args) {
      var variable = domString(args[0]);
      if (!/^--[^\s:;{}()]+$/.test(variable)) {
        throw new TypeError(
          "CSSVariableReferenceValue: '" + variable +
          "' is not a custom property name");
      }
      slot.kind = "varref";
      slot.variable = variable;
      slot.fallback = null;
      if (args[1] !== undefined && args[1] !== null) {
        slot.fallback = toUnparsed(args[1],
          "CSSVariableReferenceValue");
      }
    }, valueSlots);
  defAccessor(VarRefIface.proto, "variable",
    function () {
      return VarRefIface.slot(this, "variable").variable;
    },
    function (v) {
      var text = domString(v);
      if (!/^--[^\s:;{}()]+$/.test(text)) {
        throw new TypeError(
          "CSSVariableReferenceValue.variable: '" +
          text + "' is not a custom property name");
      }
      VarRefIface.slot(this, "variable").variable = text;
    });
  defAccessor(VarRefIface.proto, "fallback",
    function () {
      return VarRefIface.slot(this, "fallback").fallback;
    },
    function (v) {
      VarRefIface.slot(this, "fallback").fallback =
        v === null || v === undefined ? null
          : toUnparsed(v,
              "CSSVariableReferenceValue.fallback");
    });
  function makeVarRef(variable, fallback) {
    return VarRefIface.make({ kind: "varref",
      variable: variable, fallback: fallback || null });
  }

  var UnparsedIface = makeIface("CSSUnparsedValue",
    StyleValueIface, 0, function (slot, args, self) {
      slot.kind = "unparsed";
      slot.members = [];
      for (var i = 0; i < args.length; i++) {
        slot.members.push(unparsedMember(args[i],
          "CSSUnparsedValue"));
      }
      slot.members.forEach(function (member, index) {
        Object.defineProperty(self, index, {
          value: member, enumerable: true,
          writable: false, configurable: false });
      });
    }, valueSlots);
  defGetter(UnparsedIface.proto, "length", function () {
    return UnparsedIface.slot(this, "length")
      .members.length;
  });
  defMethod(UnparsedIface.proto, Symbol.iterator,
    function () {
      var members = UnparsedIface.slot(this,
        "iterator").members;
      var index = 0;
      return { next: function () {
        return index < members.length
          ? { value: members[index++], done: false }
          : { value: undefined, done: true };
      } };
    }, 0);
  function unparsedMember(value, what) {
    if (typeof value === "string") return value;
    if (slotOf(value) && slotOf(value).kind === "varref") {
      return value;
    }
    throw new TypeError(what +
      ": member is not a string or " +
      "CSSVariableReferenceValue");
  }
  function makeUnparsed(members) {
    var obj = UnparsedIface.make({ kind: "unparsed",
      members: members.slice() });
    members.forEach(function (member, i) {
      Object.defineProperty(obj, i, {
        value: member, enumerable: true,
        writable: false, configurable: false });
    });
    return obj;
  }
  function toUnparsed(value, what) {
    if (slotOf(value) &&
        slotOf(value).kind === "unparsed") {
      return value;
    }
    if (typeof value === "string") {
      return parseUnparsedText(value);
    }
    throw new TypeError(what +
      ": argument is not a CSSUnparsedValue");
  }
  // Split text into string / var() members (one level
  // of var() nesting in fallbacks is kept whole).
  function parseUnparsedText(text) {
    var members = [];
    var rest = String(text);
    while (rest.length) {
      var at = rest.search(/var\(/i);
      if (at < 0) {
        members.push(rest);
        break;
      }
      if (at > 0) members.push(rest.slice(0, at));
      var depth = 0;
      var i = at + 3;
      for (; i < rest.length; i++) {
        if (rest[i] === "(") depth++;
        else if (rest[i] === ")") {
          depth--;
          if (depth === 0) { i++; break; }
        }
      }
      var inner = rest.slice(at + 4, i - 1);
      var comma = topLevelComma(inner);
      var name = (comma < 0 ? inner
        : inner.slice(0, comma)).trim();
      var fallback = comma < 0 ? null
        : parseUnparsedText(inner.slice(comma + 1)
            .replace(/^\s+/, ""));
      members.push(makeVarRef(name, fallback));
      rest = rest.slice(i);
    }
    if (members.length === 0) members.push("");
    return makeUnparsed(members);
  }
  function topLevelComma(text) {
    var depth = 0;
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (ch === "(" || ch === "[") depth++;
      else if (ch === ")" || ch === "]") depth--;
      else if (ch === "," && depth === 0) return i;
    }
    return -1;
  }
  function splitTopLevelText(text, separators) {
    var parts = [];
    var depth = 0;
    var quote = "";
    var start = 0;
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (quote) {
        if (ch === "\\") i++;
        else if (ch === quote) quote = "";
        continue;
      }
      if (ch === '"' || ch === "'") quote = ch;
      else if (ch === "(" || ch === "[") depth++;
      else if (ch === ")" || ch === "]") depth--;
      else if (depth === 0 &&
               separators.indexOf(ch) >= 0) {
        parts.push(text.slice(start, i));
        start = i + 1;
      }
    }
    parts.push(text.slice(start));
    return parts;
  }
  function balancedText(text) {
    var depth = 0;
    var quote = "";
    for (var i = 0; i < text.length; i++) {
      var ch = text[i];
      if (quote) {
        if (ch === "\\") i++;
        else if (ch === quote) quote = "";
        continue;
      }
      if (ch === '"' || ch === "'") quote = ch;
      else if (ch === "(" || ch === "[") depth++;
      else if (ch === ")" || ch === "]") {
        depth--;
        if (depth < 0) return false;
      } else if (ch === ";" || ch === "{" ||
                 ch === "}") {
        return false;
      }
    }
    return depth === 0 && !quote;
  }

  // ---------- calc() expression parser ----------
  function parseNumericText(text) {
    var src = String(text).trim();
    var pos = 0;
    function fail() {
      throw new TypeError(
        "Failed to parse CSS numeric value: " + text);
    }
    function skipWs() {
      while (pos < src.length && /\s/.test(src[pos])) {
        pos++;
      }
    }
    function parseExpr() {
      var left = parseTerm();
      for (;;) {
        var save = pos;
        skipWs();
        var ch = src[pos];
        if (ch !== "+" && ch !== "-") {
          pos = save;
          return left;
        }
        // calc() requires whitespace around + and -.
        if (!/\s/.test(src[pos - 1] || "") ||
            !/\s/.test(src[pos + 1] || "")) {
          fail();
        }
        pos++;
        var right = parseTerm();
        left = ch === "+"
          ? addValues([left, right], "calc")
          : combineTerms(flattenSum([left], 1, [])
              .concat(flattenSum([right], -1, [])));
        if (ch === "-") {
          sumCompatible([left], "calc");
        }
      }
    }
    function parseTerm() {
      var left = parseFactor();
      for (;;) {
        var save = pos;
        skipWs();
        var ch = src[pos];
        if (ch !== "*" && ch !== "/") {
          pos = save;
          return left;
        }
        pos++;
        var right = parseFactor();
        left = ch === "*"
          ? mulValues([left, right])
          : divValues(left, [right]);
      }
    }
    function parseFactor() {
      skipWs();
      if (src[pos] === "-") {
        pos++;
        return negateValue(parseFactor());
      }
      if (src[pos] === "+") {
        pos++;
        return parseFactor();
      }
      return parsePrimary();
    }
    function parsePrimary() {
      skipWs();
      if (src[pos] === "(") {
        pos++;
        var inner = parseExpr();
        skipWs();
        if (src[pos] !== ")") fail();
        pos++;
        return inner;
      }
      var fn = /^([a-zA-Z-]+)\(/.exec(src.slice(pos));
      if (fn) {
        var name = fn[1].toLowerCase();
        pos += fn[0].length;
        if (name === "calc") {
          var calcInner = parseExpr();
          skipWs();
          if (src[pos] !== ")") fail();
          pos++;
          return calcInner;
        }
        if (name === "min" || name === "max" ||
            name === "clamp") {
          var args = [parseExpr()];
          for (;;) {
            skipWs();
            if (src[pos] === ",") {
              pos++;
              args.push(parseExpr());
            } else {
              break;
            }
          }
          skipWs();
          if (src[pos] !== ")") fail();
          pos++;
          if (name === "clamp") {
            if (args.length !== 3) fail();
            sumCompatible(args, "clamp");
            return makeMath("clamp", args);
          }
          return minMaxValues(name, args);
        }
        if (name === "var") {
          // var() inside calc: keep as a math term via
          // an unparsed-backed numeric placeholder is
          // not spec; reject here, callers route whole
          // var() values to CSSUnparsedValue.
          fail();
        }
        fail();
      }
      var num = /^[0-9]*\.?[0-9]+(?:[eE][+-]?[0-9]+)?/
        .exec(src.slice(pos));
      if (!num) fail();
      pos += num[0].length;
      var value = parseFloat(num[0]);
      if (src[pos] === "%") {
        pos++;
        return makeUnit(value, "percent");
      }
      var unitMatch = /^[a-zA-Z]+/.exec(src.slice(pos));
      if (unitMatch) {
        var unit = unitMatch[0].toLowerCase();
        if (!unitInfo(unit) || unit === "number" ||
            unit === "percent") {
          fail();
        }
        pos += unitMatch[0].length;
        return makeUnit(value, unit);
      }
      return makeUnit(value, "number");
    }
    var result = parseExpr();
    skipWs();
    if (pos !== src.length) fail();
    return result;
  }
  function tryParseNumeric(text) {
    var result = null;
    try {
      result = parseNumericText(text);
    } catch (e) {
      result = null;
    }
    return result;
  }

  // ---------- property registry / supports ----------
  // Pluto's known-property registry (pluto-css
  // KNOWN_PROPERTIES): CSS.supports answers from the
  // same list the cascade implements.
  var KNOWN_PROPERTIES = {};
  ("display position top right bottom left width " +
   "height min-width min-height max-width max-height " +
   "margin margin-top margin-right margin-bottom " +
   "margin-left padding padding-top padding-right " +
   "padding-bottom padding-left border border-radius " +
   "border-collapse border-spacing box-shadow " +
   "box-sizing color background background-blend-mode " +
   "background-color background-image background-size " +
   "background-repeat background-position font " +
   "font-family font-size font-style font-variant " +
   "font-weight line-height text-align text-decoration " +
   "white-space vertical-align overflow overflow-x " +
   "overflow-y overscroll-behavior " +
   "overscroll-behavior-x overscroll-behavior-y flex " +
   "flex-direction flex-wrap flex-grow flex-shrink " +
   "flex-basis justify-content align-items " +
   "align-content place-items place-content place-self " +
   "grid grid-template-columns grid-template-rows " +
   "grid-column grid-row grid-area grid-auto-flow gap " +
   "grid-gap row-gap column-gap column-count " +
   "column-width columns column-rule break-inside " +
   "list-style list-style-type float clear visibility " +
   "text-overflow line-clamp -webkit-line-clamp " +
   "clip-path clip-rule text-anchor dominant-baseline " +
   "backdrop-filter object-fit object-position opacity " +
   "z-index cursor transform transform-origin " +
   "transform-box transform-style perspective " +
   "perspective-origin backface-visibility will-change " +
   "transition transition-property transition-duration " +
   "transition-timing-function transition-delay " +
   "transition-behavior animation animation-name " +
   "animation-duration animation-timing-function " +
   "animation-delay animation-iteration-count " +
   "animation-direction animation-fill-mode " +
   "animation-play-state inset content align-self " +
   "aspect-ratio border-block-end " +
   "border-block-end-color border-block-end-style " +
   "border-block-end-width border-block-start " +
   "border-block-start-color border-block-start-style " +
   "border-block-start-width border-bottom " +
   "border-bottom-color border-bottom-left-radius " +
   "border-bottom-right-radius border-bottom-style " +
   "border-bottom-width border-color border-end-end-" +
   "radius border-end-start-radius border-inline-end " +
   "border-inline-end-color border-inline-end-style " +
   "border-inline-end-width border-inline-start " +
   "border-inline-start-color border-inline-start-" +
   "style border-inline-start-width border-left " +
   "border-left-color border-left-style " +
   "border-left-width border-right border-right-color " +
   "border-right-style border-right-width border-start-" +
   "end-radius border-start-start-radius border-style " +
   "border-top border-top-color border-top-left-radius " +
   "border-top-right-radius border-top-style " +
   "border-top-width border-width column-rule-color " +
   "column-rule-style column-rule-width direction " +
   "empty-cells isolation grid-auto-columns " +
   "grid-auto-rows grid-column-end grid-column-start " +
   "grid-row-end grid-row-start grid-template-areas " +
   "inset-block inset-block-end inset-block-start " +
   "inset-inline inset-inline-end inset-inline-start " +
   "justify-items justify-self letter-spacing " +
   "margin-block margin-block-end margin-block-start " +
   "margin-inline margin-inline-end margin-inline-" +
   "start mix-blend-mode order overflow-wrap padding-" +
   "block padding-block-end padding-block-start " +
   "padding-inline padding-inline-end padding-inline-" +
   "start pointer-events stop-color stroke stroke-width " +
   "table-caption table-column-group table-footer-group " +
   "table-header-group table-row-group text-indent " +
   "text-transform word-spacing word-wrap")
    .split(" ").forEach(function (name) {
      KNOWN_PROPERTIES[name] = true;
    });
  var CSS_WIDE = { inherit: 1, initial: 1, unset: 1,
    revert: 1, "revert-layer": 1, "revert-rule": 1 };
  var ENUM_VALUES = {
    display: "none block inline inline-block flex " +
      "inline-flex grid inline-grid flow-root contents " +
      "list-item table inline-table table-caption " +
      "table-cell table-column table-column-group " +
      "table-footer-group table-header-group " +
      "table-row-group table-row run-in",
    position: "static relative absolute fixed sticky",
    visibility: "visible hidden collapse",
    float: "left right none inline-start inline-end",
    clear: "left right both none inline-start " +
      "inline-end",
    "box-sizing": "content-box border-box",
    "flex-direction": "row row-reverse column " +
      "column-reverse",
    "flex-wrap": "nowrap wrap wrap-reverse",
    "text-align": "left right center justify start " +
      "end match-parent",
    "font-style": "normal italic oblique",
    "white-space": "normal pre nowrap pre-wrap " +
      "pre-line break-spaces",
    overflow: "visible hidden clip scroll auto",
    "overflow-x": "visible hidden clip scroll auto",
    "overflow-y": "visible hidden clip scroll auto",
    "border-collapse": "collapse separate",
    "list-style-type": "none disc circle square " +
      "decimal decimal-leading-zero lower-roman " +
      "upper-roman lower-alpha upper-alpha lower-latin " +
      "upper-latin armenian georgian",
    "object-fit": "fill contain cover none scale-down",
    direction: "ltr rtl",
    "empty-cells": "show hide",
    isolation: "auto isolate",
    "pointer-events": "auto none visiblepainted " +
      "visiblefill visiblestroke visible painted fill " +
      "stroke all",
    "text-transform": "none capitalize uppercase " +
      "lowercase full-width full-size-kana",
    "vertical-align": "baseline sub super text-top " +
      "text-bottom middle top bottom",
    cursor: "auto default none context-menu help " +
      "pointer progress wait cell crosshair text " +
      "vertical-text alias copy move no-drop not-allowed " +
      "grab grabbing all-scroll col-resize row-resize " +
      "n-resize e-resize s-resize w-resize ne-resize " +
      "nw-resize se-resize sw-resize ew-resize " +
      "ns-resize nesw-resize nwse-resize zoom-in zoom-out"
  };
  Object.keys(ENUM_VALUES).forEach(function (prop) {
    var set = {};
    ENUM_VALUES[prop].split(" ").forEach(function (v) {
      set[v] = true;
    });
    ENUM_VALUES[prop] = set;
  });
  var LENGTH_PROPS = {};
  ("width height min-width min-height max-width " +
   "max-height top right bottom left font-size " +
   "margin-top margin-right margin-bottom margin-left " +
   "padding-top padding-right padding-bottom " +
   "padding-left flex-basis gap row-gap column-gap " +
   "border-top-width border-right-width " +
   "border-bottom-width border-left-width " +
   "letter-spacing word-spacing text-indent " +
   "column-width inset-block-start inset-block-end " +
   "inset-inline-start inset-inline-end " +
   "margin-block-start margin-block-end " +
   "margin-inline-start margin-inline-end " +
   "padding-block-start padding-block-end " +
   "padding-inline-start padding-inline-end")
    .split(" ").forEach(function (name) {
      LENGTH_PROPS[name] = true;
    });
  var COLOR_PROPS = { color: 1, "background-color": 1,
    "border-color": 1, "border-top-color": 1,
    "border-right-color": 1, "border-bottom-color": 1,
    "border-left-color": 1, "column-rule-color": 1,
    "stop-color": 1, stroke: 1 };
  var NAMED_COLORS = {};
  ("black silver gray white maroon red purple fuchsia " +
   "green lime olive yellow navy blue teal aqua orange " +
   "aliceblue antiquewhite aquamarine azure beige " +
   "bisque blanchedalmond blueviolet brown burlywood " +
   "cadetblue chartreuse chocolate coral cornflowerblue " +
   "cornsilk crimson cyan darkblue darkcyan darkgoldenrod " +
   "darkgray darkgreen darkgrey darkkhaki darkmagenta " +
   "darkolivegreen darkorange darkorchid darkred " +
   "darksalmon darkseagreen darkslateblue darkslategray " +
   "darkslategrey darkturquoise darkviolet deeppink " +
   "deepskyblue dimgray dimgrey dodgerblue firebrick " +
   "floralwhite forestgreen gainsboro ghostwhite gold " +
   "goldenrod greenyellow grey honeydew hotpink " +
   "indianred indigo ivory khaki lavender lavenderblush " +
   "lawngreen lemonchiffon lightblue lightcoral " +
   "lightcyan lightgoldenrodyellow lightgray lightgreen " +
   "lightgrey lightpink lightsalmon lightseagreen " +
   "lightskyblue lightslategray lightslategrey " +
   "lightsteelblue lightyellow limegreen linen magenta " +
   "mediumaquamarine mediumblue mediumorchid " +
   "mediumpurple mediumseagreen mediumslateblue " +
   "mediumspringgreen mediumturquoise mediumvioletred " +
   "midnightblue mintcream mistyrose moccasin " +
   "navajowhite oldlace olivedrab orangered orchid " +
   "palegoldenrod palegreen paleturquoise palevioletred " +
   "papayawhip peachpuff peru pink plum powderblue " +
   "rebeccapurple rosybrown royalblue saddlebrown salmon " +
   "sandybrown seagreen seashell sienna skyblue " +
   "slateblue slategray slategrey snow springgreen " +
   "steelblue tan thistle tomato turquoise violet wheat " +
   "whitesmoke yellowgreen transparent currentcolor")
    .split(" ").forEach(function (name) {
      NAMED_COLORS[name] = true;
    });
  function isColorText(text) {
    var t = text.trim().toLowerCase();
    if (NAMED_COLORS[t]) return true;
    if (/^#[0-9a-f]{3,8}$/.test(t) &&
        [4, 5, 7, 9].indexOf(t.length) >= 0) {
      return true;
    }
    return /^(rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|color|color-mix|light-dark)\(/.test(t) &&
      balancedText(t);
  }
  function supportsDeclaration(prop, value) {
    var property = domString(prop).trim();
    var text = domString(value).trim();
    if (!text || !balancedText(text)) return false;
    if (/!\s*important/i.test(text)) return false;
    if (property.indexOf("--") === 0) {
      return /^--[^\s:;{}()]+$/.test(property);
    }
    property = property.toLowerCase();
    if (!KNOWN_PROPERTIES[property]) return false;
    var lower = text.toLowerCase();
    if (CSS_WIDE[lower]) return true;
    if (/^var\(/i.test(text) || /^env\(/i.test(text)) {
      return balancedText(text);
    }
    if (ENUM_VALUES[property]) {
      return !!ENUM_VALUES[property][lower] ||
        (property === "vertical-align" &&
         !!tryParseNumeric(text));
    }
    if (LENGTH_PROPS[property]) {
      if (["auto", "none", "normal", "max-content",
           "min-content", "fit-content", "stretch"]
          .indexOf(lower) >= 0) {
        return true;
      }
      return splitTopLevelText(text, " \t")
        .filter(function (p) { return p.trim(); })
        .every(function (part) {
          var numeric = tryParseNumeric(part.trim());
          if (!numeric) return false;
          var t = typeOf(numeric);
          return !!(t.length || t.percent) ||
            (slotOf(numeric).kind === "unit" &&
             slotOf(numeric).value === 0);
        });
    }
    if (COLOR_PROPS[property]) {
      return isColorText(text) ||
        splitTopLevelText(text, " \t")
          .filter(function (p) { return p.trim(); })
          .every(function (part) {
            return isColorText(part);
          });
    }
    if (property === "opacity" ||
        property === "flex-grow" ||
        property === "flex-shrink" ||
        property === "order" ||
        property === "z-index" ||
        property === "column-count") {
      return lower === "auto" ||
        !!tryParseNumeric(text);
    }
    if (property === "font-weight") {
      return ["normal", "bold", "bolder", "lighter"]
        .indexOf(lower) >= 0 ||
        /^[0-9]+(\.[0-9]+)?$/.test(lower);
    }
    if (property === "line-height") {
      return lower === "normal" ||
        !!tryParseNumeric(text);
    }
    if (property === "transform") {
      return lower === "none" ||
        !!tryParseTransform(text);
    }
    // Remaining known properties: accept a balanced
    // value with no bare bogus punctuation; the cascade
    // is the authority for the long tail (stated).
    return !/[;{}]/.test(text);
  }
  function validSelector(selector) {
    if (!selector || !balancedText(selector)) {
      return false;
    }
    if (/^[>+~]/.test(selector) ||
        /[>+~]$/.test(selector) ||
        />\s*>/.test(selector) ||
        /\+\s*\+/.test(selector) ||
        /~\s*~/.test(selector) ||
        /,\s*,/.test(selector) ||
        /^,/.test(selector) || /,$/.test(selector)) {
      return false;
    }
    var allowed = " >+~,.#:=[]()|*^$\"'";
    for (var i = 0; i < selector.length; i++) {
      var ch = selector[i];
      if (/[a-zA-Z0-9_-]/.test(ch)) continue;
      if (allowed.indexOf(ch) < 0) return false;
    }
    return true;
  }
  function supportsCondition(text) {
    var src = domString(text).trim();
    if (!src) return false;
    // Top-level not/and/or combinators.
    var depth = 0;
    var i;
    for (i = 0; i < src.length; i++) {
      var ch = src[i];
      if (ch === "(") depth++;
      else if (ch === ")") depth--;
      else if (depth === 0) {
        var rest = src.slice(i);
        var m = /^\s+(and|or)\s+/i.exec(rest);
        if (m) {
          var left = src.slice(0, i);
          var right = src.slice(i + m[0].length);
          return m[1].toLowerCase() === "and"
            ? supportsCondition(left) &&
              supportsCondition(right)
            : supportsCondition(left) ||
              supportsCondition(right);
        }
      }
    }
    if (/^not\s+/i.test(src)) {
      return !supportsCondition(src.slice(4));
    }
    var fnMatch = /^([a-z-]+)\(/.exec(src);
    var fn = fnMatch && src.charAt(src.length - 1) === ")"
      ? [src, fnMatch[1],
         src.slice(fnMatch[0].length, -1)] : null;
    if (fn && fn[1].toLowerCase() !== "var") {
      var name = fn[1].toLowerCase();
      if (name === "selector") {
        return validSelector(fn[2].trim());
      }
      if (name === "font-tech" || name === "font-format") {
        return false; // no such font tech host
      }
      // General enclosed / unknown function: false.
      if (name !== "calc") return false;
    }
    if (src.charAt(0) === "(" &&
        src.charAt(src.length - 1) === ")") {
      var inner = src.slice(1, -1).trim();
      var colon = -1;
      depth = 0;
      for (i = 0; i < inner.length; i++) {
        if (inner[i] === "(") depth++;
        else if (inner[i] === ")") depth--;
        else if (inner[i] === ":" && depth === 0) {
          colon = i;
          break;
        }
      }
      if (colon > 0) {
        return supportsDeclaration(
          inner.slice(0, colon), inner.slice(colon + 1));
      }
      return supportsCondition(inner);
    }
    // Bare declaration form: CSS.supports("display:flex")
    var bareColon = src.indexOf(":");
    if (bareColon > 0) {
      return supportsDeclaration(src.slice(0, bareColon),
                                 src.slice(bareColon + 1));
    }
    return false;
  }
  function cssEscape(ident) {
    var text = domString(ident);
    var out = "";
    for (var i = 0; i < text.length; i++) {
      var code = text.charCodeAt(i);
      var ch = text[i];
      if (code === 0) {
        out += "\ufffd";
      } else if ((code >= 1 && code <= 0x1f) ||
                 code === 0x7f ||
                 (i === 0 && code >= 0x30 && code <= 0x39) ||
                 (i === 1 && code >= 0x30 && code <= 0x39 &&
                  text.charCodeAt(0) === 0x2d)) {
        out += "\\" + code.toString(16) + " ";
      } else if (i === 0 && code === 0x2d &&
                 text.length === 1) {
        out += "\\-";
      } else if (code >= 0x80 || ch === "-" || ch === "_" ||
                 (code >= 0x30 && code <= 0x39) ||
                 (code >= 0x41 && code <= 0x5a) ||
                 (code >= 0x61 && code <= 0x7a)) {
        out += ch;
      } else {
        out += "\\" + ch;
      }
    }
    return out;
  }

  // ---------- transform components ----------
  var TransformComponentIface = makeIface(
    "CSSTransformComponent", StyleValueIface, 0, null,
    valueSlots);
  defAccessor(TransformComponentIface.proto, "is2D",
    function () {
      var slot = TransformComponentIface.slot(this,
        "is2D");
      if (slot.kind !== "component") {
        throw brandError("CSSTransformComponent",
                         "is2D");
      }
      return slot.is2D;
    },
    function (v) {
      var slot = TransformComponentIface.slot(this,
        "is2D");
      if (slot.kind !== "component") {
        throw brandError("CSSTransformComponent",
                         "is2D");
      }
      slot.is2D = !!v;
    });
  defMethod(TransformComponentIface.proto, "toMatrix",
    function () {
      var slot = TransformComponentIface.slot(this,
        "toMatrix");
      if (slot.kind !== "component") {
        throw brandError("CSSTransformComponent",
                         "toMatrix");
      }
      return componentMatrix(slot);
    }, 0);
  function componentIface(name, length, init, fields) {
    var iface = makeIface(name,
      TransformComponentIface, length, function (slot,
                                                  args) {
        slot.kind = "component";
        slot.is2D = true;
        init(slot, args);
      }, valueSlots);
    (fields || []).forEach(function (field) {
      defAccessor(iface.proto, field,
        function () {
          return iface.slot(this, field)[field];
        },
        function (v) {
          var slot = iface.slot(this, field);
          slot[field] = coerceComponentField(
            slot.comp, field, v, name);
          refreshIs2D(slot);
        });
    });
    return iface;
  }
  function expectCategory(value, categories, what) {
    var numeric = toNumeric(value, what);
    var t = typeOf(numeric);
    var keys = Object.keys(t).filter(function (k) {
      return k !== "percentHint";
    });
    var ok = keys.length === 0 ||
      keys.every(function (k) {
        return categories.indexOf(k) >= 0;
      });
    if (!ok) {
      throw new TypeError(what + ": expected " +
        categories.join("/") + " value");
    }
    return numeric;
  }
  function coerceComponentField(comp, field, value,
                                what) {
    if (comp === "translate" ||
        comp === "perspective") {
      if (comp === "perspective" &&
          slotOf(value) &&
          slotOf(value).kind === "keyword") {
        return value;
      }
      return expectCategory(value,
        ["length", "percent"], what + "." + field);
    }
    if (comp === "rotate" && field === "angle" ||
        comp === "skew" || comp === "skewx" ||
        comp === "skewy") {
      return expectCategory(value, ["angle"],
                            what + "." + field);
    }
    if (comp === "matrix") {
      return toDOMMatrix(value, what);
    }
    // scale factors / rotate axis: plain numbers.
    return finiteNumber(value, what + "." + field);
  }
  function refreshIs2D(slot) {
    if (slot.comp === "translate") {
      slot.is2D = slotOf(slot.z).value === 0;
    } else if (slot.comp === "rotate") {
      slot.is2D = slot.x === 0 && slot.y === 0 &&
        slot.z !== 0;
    } else if (slot.comp === "scale") {
      slot.is2D = slot.z === 1;
    } else if (slot.comp === "matrix") {
      slot.is2D = !!slot.matrix.is2D;
    } else if (slot.comp === "perspective") {
      slot.is2D = false;
    }
  }
  var TranslateIface = componentIface("CSSTranslate",
    2, function (slot, args) {
      slot.comp = "translate";
      slot.x = expectCategory(args[0],
        ["length", "percent"], "CSSTranslate");
      slot.y = expectCategory(args[1],
        ["length", "percent"], "CSSTranslate");
      slot.z = args[2] === undefined
        ? makeUnit(0, "px")
        : expectCategory(args[2], ["length"],
                         "CSSTranslate");
      refreshIs2D(slot);
    }, ["x", "y", "z"]);
  var RotateIface = componentIface("CSSRotate", 1,
    function (slot, args) {
      slot.comp = "rotate";
      if (args.length >= 4) {
        slot.x = finiteNumber(args[0], "CSSRotate");
        slot.y = finiteNumber(args[1], "CSSRotate");
        slot.z = finiteNumber(args[2], "CSSRotate");
        slot.angle = expectCategory(args[3],
          ["angle"], "CSSRotate");
      } else {
        slot.x = 0;
        slot.y = 0;
        slot.z = 1;
        slot.angle = expectCategory(args[0],
          ["angle"], "CSSRotate");
      }
      refreshIs2D(slot);
    }, ["x", "y", "z", "angle"]);
  var ScaleIface = componentIface("CSSScale", 1,
    function (slot, args) {
      slot.comp = "scale";
      slot.x = finiteNumber(args[0], "CSSScale");
      slot.y = args[1] === undefined
        ? slot.x : finiteNumber(args[1], "CSSScale");
      slot.z = args[2] === undefined
        ? 1 : finiteNumber(args[2], "CSSScale");
      refreshIs2D(slot);
    }, ["x", "y", "z"]);
  var SkewIface = componentIface("CSSSkew", 2,
    function (slot, args) {
      slot.comp = "skew";
      slot.ax = expectCategory(args[0], ["angle"],
                               "CSSSkew");
      slot.ay = expectCategory(args[1], ["angle"],
                               "CSSSkew");
    }, ["ax", "ay"]);
  var SkewXIface = componentIface("CSSSkewX", 1,
    function (slot, args) {
      slot.comp = "skewx";
      slot.ax = expectCategory(args[0], ["angle"],
                               "CSSSkewX");
    }, ["ax"]);
  var SkewYIface = componentIface("CSSSkewY", 1,
    function (slot, args) {
      slot.comp = "skewy";
      slot.ay = expectCategory(args[0], ["angle"],
                               "CSSSkewY");
    }, ["ay"]);
  function toDOMMatrix(value, what) {
    if (typeof G.DOMMatrix !== "function") {
      throw new TypeError(what +
        ": DOMMatrix is not available");
    }
    var flat = null;
    if (Array.isArray(value) ||
        (value && typeof value === "object" &&
         typeof value.length === "number" &&
         typeof value[0] === "number")) {
      var nums = [];
      for (var i = 0; i < value.length; i++) {
        nums.push(finiteNumber(value[i], what));
      }
      if (nums.length === 6) {
        flat = [nums[0], nums[1], 0, 0,
                nums[2], nums[3], 0, 0,
                0, 0, 1, 0,
                nums[4], nums[5], 0, 1];
      } else if (nums.length === 16) {
        flat = nums;
      } else {
        throw new TypeError(what +
          ": sequence must have 6 or 16 items");
      }
    } else if (typeof value === "string") {
      var text = value.trim();
      if (!text || text === "none") {
        flat = [1, 0, 0, 0, 0, 1, 0, 0,
                0, 0, 1, 0, 0, 0, 0, 1];
      } else if (/^matrix(3d)?\(/.test(text)) {
        var inner = text.slice(text.indexOf("(") + 1,
                               text.lastIndexOf(")"));
        var parts = inner.split(",").map(
          function (part) {
            return finiteNumber(part.trim(), what);
          });
        return toDOMMatrix(parts, what);
      } else {
        var transform = tryParseTransform(text);
        if (!transform) {
          throw new TypeError(what +
            ": failed to parse transform");
        }
        flat = identityFlat();
        slotOf(transform).components.forEach(
          function (component) {
            flat = multiplyFlat(flat,
              componentFlat(slotOf(component)));
          });
      }
    } else if (value && typeof value === "object") {
      flat = [1, 0, 0, 0, 0, 1, 0, 0,
              0, 0, 1, 0, 0, 0, 0, 1];
      var names = ["m11", "m12", "m13", "m14",
        "m21", "m22", "m23", "m24", "m31", "m32",
        "m33", "m34", "m41", "m42", "m43", "m44"];
      names.forEach(function (name, index) {
        if (value[name] !== undefined) {
          flat[index] = finiteNumber(value[name],
                                     what);
        }
      });
      if (value.a !== undefined) flat[0] = Number(value.a);
      if (value.b !== undefined) flat[1] = Number(value.b);
      if (value.c !== undefined) flat[4] = Number(value.c);
      if (value.d !== undefined) flat[5] = Number(value.d);
      if (value.e !== undefined) flat[12] = Number(value.e);
      if (value.f !== undefined) flat[13] = Number(value.f);
    } else if (value === undefined || value === null) {
      flat = [1, 0, 0, 0, 0, 1, 0, 0,
              0, 0, 1, 0, 0, 0, 0, 1];
    } else {
      throw new TypeError(what +
        ": argument is not a DOMMatrixInit");
    }
    return makeDOMMatrix(flat);
  }
  var MatrixIface = componentIface(
    "CSSMatrixComponent", 1, function (slot, args) {
      slot.comp = "matrix";
      slot.matrix = toDOMMatrix(args[0],
        "CSSMatrixComponent");
      var options = args[1];
      slot.is2D = options &&
        options.is2D !== undefined
        ? !!options.is2D : !!slot.matrix.is2D;
    }, ["matrix"]);
  var PerspectiveIface = componentIface(
    "CSSPerspective", 1, function (slot, args) {
      slot.comp = "perspective";
      slot.length = coerceComponentField(
        "perspective", "length", args[0],
        "CSSPerspective");
      slot.is2D = false;
    }, ["length"]);
  function makeComponent(iface, values) {
    var slot = { kind: "component", is2D: true };
    Object.keys(values).forEach(function (k) {
      slot[k] = values[k];
    });
    refreshIs2D(slot);
    return iface.make(slot);
  }
  function serializeComponent(slot) {
    switch (slot.comp) {
      case "translate":
        return slot.is2D
          ? "translate(" + serializeValue(slot.x) +
            ", " + serializeValue(slot.y) + ")"
          : "translate3d(" + serializeValue(slot.x) +
            ", " + serializeValue(slot.y) + ", " +
            serializeValue(slot.z) + ")";
      case "rotate":
        return slot.is2D
          ? "rotate(" + serializeValue(slot.angle) + ")"
          : "rotate3d(" + fmtNum(slot.x) + ", " +
            fmtNum(slot.y) + ", " + fmtNum(slot.z) +
            ", " + serializeValue(slot.angle) + ")";
      case "scale":
        return slot.is2D
          ? "scale(" + fmtNum(slot.x) + ", " +
            fmtNum(slot.y) + ")"
          : "scale3d(" + fmtNum(slot.x) + ", " +
            fmtNum(slot.y) + ", " + fmtNum(slot.z) + ")";
      case "skew":
        return "skew(" + serializeValue(slot.ax) +
          ", " + serializeValue(slot.ay) + ")";
      case "skewx":
        return "skewX(" + serializeValue(slot.ax) + ")";
      case "skewy":
        return "skewY(" + serializeValue(slot.ay) + ")";
      case "matrix":
        return String(slot.matrix);
      case "perspective":
        return "perspective(" +
          serializeValue(slot.length) + ")";
    }
    return "";
  }
  function lengthPx(value, what) {
    var px = toUnit(value, "px");
    return slotOf(px).value;
  }
  function angleDeg(value) {
    return slotOf(toUnit(value, "deg")).value;
  }
  // Own 4x4 math (column-major flat): tok-js
  // DOMMatrix lacks rotateAxisAngle/skew helpers, so
  // component matrices are computed here and only the
  // DOMMatrix constructor is shared.
  function identityFlat() {
    return [1, 0, 0, 0, 0, 1, 0, 0,
            0, 0, 1, 0, 0, 0, 0, 1];
  }
  function multiplyFlat(a, b) {
    var out = identityFlat();
    for (var col = 0; col < 4; col++) {
      for (var row = 0; row < 4; row++) {
        var sum = 0;
        for (var k = 0; k < 4; k++) {
          sum += a[k * 4 + row] * b[col * 4 + k];
        }
        out[col * 4 + row] = sum;
      }
    }
    return out;
  }
  function componentFlat(slot) {
    var flat = identityFlat();
    switch (slot.comp) {
      case "translate":
        flat[12] = lengthPx(slot.x, "toMatrix");
        flat[13] = lengthPx(slot.y, "toMatrix");
        flat[14] = lengthPx(slot.z, "toMatrix");
        return flat;
      case "rotate": {
        var ax = slot.x, ay = slot.y, az = slot.z;
        var len = Math.sqrt(ax * ax + ay * ay +
                            az * az);
        if (len === 0) return flat;
        ax /= len; ay /= len; az /= len;
        var rad = angleDeg(slot.angle) *
          Math.PI / 180;
        var c = Math.cos(rad), sn = Math.sin(rad);
        var t = 1 - c;
        flat[0] = t * ax * ax + c;
        flat[1] = t * ax * ay + sn * az;
        flat[2] = t * ax * az - sn * ay;
        flat[4] = t * ax * ay - sn * az;
        flat[5] = t * ay * ay + c;
        flat[6] = t * ay * az + sn * ax;
        flat[8] = t * ax * az + sn * ay;
        flat[9] = t * ay * az - sn * ax;
        flat[10] = t * az * az + c;
        return flat;
      }
      case "scale":
        flat[0] = slot.x;
        flat[5] = slot.y;
        flat[10] = slot.z;
        return flat;
      case "skew":
        flat[4] = Math.tan(angleDeg(slot.ax) *
                           Math.PI / 180);
        flat[1] = Math.tan(angleDeg(slot.ay) *
                           Math.PI / 180);
        return flat;
      case "skewx":
        flat[4] = Math.tan(angleDeg(slot.ax) *
                           Math.PI / 180);
        return flat;
      case "skewy":
        flat[1] = Math.tan(angleDeg(slot.ay) *
                           Math.PI / 180);
        return flat;
      case "matrix": {
        var m = slot.matrix;
        var names = ["m11", "m12", "m13", "m14",
          "m21", "m22", "m23", "m24", "m31", "m32",
          "m33", "m34", "m41", "m42", "m43", "m44"];
        names.forEach(function (name, i) {
          flat[i] = Number(m[name]) || 0;
        });
        return flat;
      }
      case "perspective": {
        if (slotOf(slot.length).kind === "keyword") {
          return flat;
        }
        var d = lengthPx(slot.length, "toMatrix");
        if (d !== 0) flat[11] = -1 / d;
        return flat;
      }
    }
    return flat;
  }
  function makeDOMMatrix(flat) {
    var matrix = new G.DOMMatrix();
    var names = ["m11", "m12", "m13", "m14",
      "m21", "m22", "m23", "m24", "m31", "m32",
      "m33", "m34", "m41", "m42", "m43", "m44"];
    names.forEach(function (name, i) {
      try { matrix[name] = flat[i]; } catch (e) {}
    });
    // tok-js DOMMatrix is a 2D stub with own a-f/is2D
    // data properties; QuickJS derives them.
    try { matrix.a = flat[0]; } catch (e) {}
    try { matrix.b = flat[1]; } catch (e) {}
    try { matrix.c = flat[4]; } catch (e) {}
    try { matrix.d = flat[5]; } catch (e) {}
    try { matrix.e = flat[12]; } catch (e) {}
    try { matrix.f = flat[13]; } catch (e) {}
    var is2D = flat[2] === 0 && flat[3] === 0 &&
      flat[6] === 0 && flat[7] === 0 &&
      flat[8] === 0 && flat[9] === 0 &&
      flat[10] === 1 && flat[11] === 0 &&
      flat[14] === 0 && flat[15] === 1;
    try { matrix.is2D = is2D; } catch (e) {}
    return matrix;
  }
  function componentMatrix(slot) {
    return makeDOMMatrix(componentFlat(slot));
  }

  var TransformIface = makeIface("CSSTransformValue",
    StyleValueIface, 1, function (slot, args, self) {
      var list = args[0];
      if (!list || typeof list.length !== "number") {
        throw new TypeError("CSSTransformValue: " +
          "argument is not a sequence");
      }
      slot.kind = "transform";
      slot.components = [];
      for (var i = 0; i < list.length; i++) {
        var component = list[i];
        if (!slotOf(component) ||
            slotOf(component).kind !== "component") {
          throw new TypeError("CSSTransformValue: " +
            "member is not a CSSTransformComponent");
        }
        slot.components.push(component);
      }
      slot.components.forEach(function (component,
                                        index) {
        Object.defineProperty(self, index, {
          value: component, enumerable: true,
          writable: false, configurable: false });
      });
    }, valueSlots);
  defGetter(TransformIface.proto, "length", function () {
    return TransformIface.slot(this, "length")
      .components.length;
  });
  defGetter(TransformIface.proto, "is2D", function () {
    return TransformIface.slot(this, "is2D")
      .components.every(function (c) {
        return slotOf(c).is2D;
      });
  });
  defMethod(TransformIface.proto, Symbol.iterator,
    function () {
      var components = TransformIface.slot(this,
        "iterator").components;
      var index = 0;
      return { next: function () {
        return index < components.length
          ? { value: components[index++], done: false }
          : { value: undefined, done: true };
      } };
    }, 0);
  defMethod(TransformIface.proto, "toMatrix",
    function () {
      var slot = TransformIface.slot(this, "toMatrix");
      var flat = identityFlat();
      slot.components.forEach(function (component) {
        flat = multiplyFlat(flat,
          componentFlat(slotOf(component)));
      });
      return makeDOMMatrix(flat);
    }, 0);
  function makeTransform(components) {
    var obj = TransformIface.make({ kind: "transform",
      components: components.slice() });
    components.forEach(function (component, i) {
      Object.defineProperty(obj, i, {
        value: component, enumerable: true,
        writable: false, configurable: false });
    });
    return obj;
  }
  function parseTransformText(text) {
    var src = String(text).trim();
    var components = [];
    var pos = 0;
    function fail() {
      throw new TypeError(
        "Failed to parse CSS transform: " + text);
    }
    while (pos < src.length) {
      while (pos < src.length && /\s/.test(src[pos])) {
        pos++;
      }
      if (pos >= src.length) break;
      var fn = /^([a-zA-Z][a-zA-Z0-9]*)\(/.exec(
        src.slice(pos));
      if (!fn) fail();
      var name = fn[1].toLowerCase();
      var start = pos + fn[0].length;
      var depth = 1;
      var i = start;
      for (; i < src.length; i++) {
        if (src[i] === "(") depth++;
        else if (src[i] === ")") {
          depth--;
          if (depth === 0) break;
        }
      }
      if (depth !== 0) fail();
      var argsText = src.slice(start, i);
      pos = i + 1;
      var args = splitTopLevelText(argsText, ",")
        .map(function (a) { return a.trim(); })
        .filter(function (a) { return a !== ""; });
      if (args.length === 1 && /\s/.test(args[0]) &&
          name !== "matrix" && name !== "matrix3d") {
        args = splitTopLevelText(args[0], " \t")
          .filter(function (a) { return a.trim(); });
      }
      function numArg(index, unit) {
        var numeric = parseNumericText(args[index]);
        if (slotOf(numeric).kind === "unit" &&
            slotOf(numeric).unit === "number" &&
            slotOf(numeric).value === 0 && unit) {
          return makeUnit(0, unit);
        }
        return numeric;
      }
      switch (name) {
        case "translate":
          components.push(makeComponent(TranslateIface,
            { comp: "translate", x: numArg(0, "px"),
              y: args.length > 1 ? numArg(1, "px")
                : makeUnit(0, "px"),
              z: makeUnit(0, "px") }));
          break;
        case "translatex":
          components.push(makeComponent(TranslateIface,
            { comp: "translate", x: numArg(0, "px"),
              y: makeUnit(0, "px"),
              z: makeUnit(0, "px") }));
          break;
        case "translatey":
          components.push(makeComponent(TranslateIface,
            { comp: "translate", x: makeUnit(0, "px"),
              y: numArg(0, "px"),
              z: makeUnit(0, "px") }));
          break;
        case "translatez":
          components.push(makeComponent(TranslateIface,
            { comp: "translate", x: makeUnit(0, "px"),
              y: makeUnit(0, "px"),
              z: numArg(0, "px") }));
          break;
        case "translate3d":
          components.push(makeComponent(TranslateIface,
            { comp: "translate", x: numArg(0, "px"),
              y: numArg(1, "px"), z: numArg(2, "px") }));
          break;
        case "rotate":
          components.push(makeComponent(RotateIface,
            { comp: "rotate", x: 0, y: 0, z: 1,
              angle: numArg(0, "deg") }));
          break;
        case "rotatex":
          components.push(makeComponent(RotateIface,
            { comp: "rotate", x: 1, y: 0, z: 0,
              angle: numArg(0, "deg") }));
          break;
        case "rotatey":
          components.push(makeComponent(RotateIface,
            { comp: "rotate", x: 0, y: 1, z: 0,
              angle: numArg(0, "deg") }));
          break;
        case "rotatez":
          components.push(makeComponent(RotateIface,
            { comp: "rotate", x: 0, y: 0, z: 1,
              angle: numArg(0, "deg") }));
          break;
        case "rotate3d":
          components.push(makeComponent(RotateIface,
            { comp: "rotate",
              x: parseFloat(args[0]),
              y: parseFloat(args[1]),
              z: parseFloat(args[2]),
              angle: numArg(3, "deg") }));
          break;
        case "scale": {
          var sx = parseFloat(args[0]);
          components.push(makeComponent(ScaleIface,
            { comp: "scale", x: sx,
              y: args.length > 1
                ? parseFloat(args[1]) : sx, z: 1 }));
          break;
        }
        case "scalex":
          components.push(makeComponent(ScaleIface,
            { comp: "scale", x: parseFloat(args[0]),
              y: 1, z: 1 }));
          break;
        case "scaley":
          components.push(makeComponent(ScaleIface,
            { comp: "scale", x: 1,
              y: parseFloat(args[0]), z: 1 }));
          break;
        case "scalez":
          components.push(makeComponent(ScaleIface,
            { comp: "scale", x: 1, y: 1,
              z: parseFloat(args[0]) }));
          break;
        case "scale3d":
          components.push(makeComponent(ScaleIface,
            { comp: "scale", x: parseFloat(args[0]),
              y: parseFloat(args[1]),
              z: parseFloat(args[2]) }));
          break;
        case "skew":
          components.push(makeComponent(SkewIface,
            { comp: "skew", ax: numArg(0, "deg"),
              ay: args.length > 1 ? numArg(1, "deg")
                : makeUnit(0, "deg") }));
          break;
        case "skewx":
          components.push(makeComponent(SkewXIface,
            { comp: "skewx", ax: numArg(0, "deg") }));
          break;
        case "skewy":
          components.push(makeComponent(SkewYIface,
            { comp: "skewy", ay: numArg(0, "deg") }));
          break;
        case "matrix":
        case "matrix3d": {
          var matrix = toDOMMatrix(
            name + "(" + argsText + ")",
            "CSSTransformValue");
          components.push(makeComponent(MatrixIface,
            { comp: "matrix", matrix: matrix,
              is2D: name === "matrix" }));
          break;
        }
        case "perspective":
          components.push(makeComponent(
            PerspectiveIface,
            { comp: "perspective",
              length: args[0].toLowerCase() === "none"
                ? makeKeyword("none")
                : numArg(0, "px") }));
          break;
        default:
          fail();
      }
    }
    if (components.length === 0) fail();
    return makeTransform(components);
  }
  function tryParseTransform(text) {
    var result = null;
    try {
      result = parseTransformText(text);
    } catch (e) {
      result = null;
    }
    return result;
  }

  // ---------- CSSImageValue ----------
  var ImageIface = makeIface("CSSImageValue",
    StyleValueIface, 0, null, valueSlots);
  function makeImage(text) {
    return ImageIface.make({ kind: "image",
      text: text });
  }
  function isImageText(text) {
    return /^(url|image|image-set|cross-fade|element|linear-gradient|radial-gradient|conic-gradient|repeating-linear-gradient|repeating-radial-gradient|repeating-conic-gradient)\(/i
      .test(text.trim());
  }

  // === TYPED-OM SPLIT 1 (build.rs splits here) ===
  // ---------- @property registry ----------
  var registeredProperties = {};
  var SYNTAX_TYPES = { length: 1, number: 1,
    percentage: 1, "length-percentage": 1, color: 1,
    angle: 1, time: 1, resolution: 1, image: 1,
    url: 1, integer: 1, "transform-list": 1,
    "transform-function": 1, "custom-ident": 1,
    string: 1, "alpha-value": 1, flex: 1,
    frequency: 1 };
  function parseSyntax(syntax) {
    var text = domString(syntax).trim();
    if (text === "*") return { universal: true,
                               alternatives: [] };
    if (!text) return null;
    var parts = splitTopLevelText(text, "|");
    var alternatives = [];
    for (var i = 0; i < parts.length; i++) {
      var part = parts[i].trim();
      var mult = "";
      if (/[+#]$/.test(part)) {
        mult = part.charAt(part.length - 1);
        part = part.slice(0, -1).trim();
      }
      var typeMatch = /^<([a-z-]+)>$/.exec(part);
      if (typeMatch) {
        if (!SYNTAX_TYPES[typeMatch[1]]) return null;
        alternatives.push({ type: typeMatch[1],
                            mult: mult });
      } else if (isIdent(part) &&
                 !CSS_WIDE[part.toLowerCase()]) {
        alternatives.push({ keyword: part, mult: mult });
      } else {
        return null;
      }
    }
    return { universal: false,
             alternatives: alternatives };
  }
  function componentMatchesSyntax(alt, text) {
    var t = text.trim();
    if (alt.keyword) return t === alt.keyword;
    switch (alt.type) {
      case "length": {
        var n = tryParseNumeric(t);
        return !!n && !!(typeOf(n).length ||
          (slotOf(n).kind === "unit" &&
           slotOf(n).value === 0));
      }
      case "percentage": {
        var p = tryParseNumeric(t);
        return !!p && !!typeOf(p).percent;
      }
      case "length-percentage": {
        var lp = tryParseNumeric(t);
        return !!lp && !!(typeOf(lp).length ||
                          typeOf(lp).percent);
      }
      case "number": case "alpha-value": {
        var num = tryParseNumeric(t);
        return !!num && Object.keys(typeOf(num))
          .length === 0;
      }
      case "integer":
        return /^[+-]?[0-9]+$/.test(t);
      case "angle": {
        var a = tryParseNumeric(t);
        return !!a && !!typeOf(a).angle;
      }
      case "time": {
        var tm = tryParseNumeric(t);
        return !!tm && !!typeOf(tm).time;
      }
      case "frequency": {
        var f = tryParseNumeric(t);
        return !!f && !!typeOf(f).frequency;
      }
      case "resolution": {
        var r = tryParseNumeric(t);
        return !!r && !!typeOf(r).resolution;
      }
      case "flex": {
        var fx = tryParseNumeric(t);
        return !!fx && !!typeOf(fx).flex;
      }
      case "color": return isColorText(t);
      case "image": case "url": return isImageText(t);
      case "transform-list":
        return t.toLowerCase() === "none" ||
          !!tryParseTransform(t);
      case "transform-function":
        return !!tryParseTransform(t) &&
          slotOf(tryParseTransform(t))
            .components.length === 1;
      case "custom-ident":
        return isIdent(t) &&
          !CSS_WIDE[t.toLowerCase()];
      case "string":
        return /^("[^"]*"|'[^']*')$/.test(t);
    }
    return false;
  }
  function valueMatchesSyntax(parsed, text) {
    if (parsed.universal) return balancedText(text);
    var t = String(text).trim();
    if (!t) return false;
    return parsed.alternatives.some(function (alt) {
      if (!alt.mult) {
        return componentMatchesSyntax(alt, t);
      }
      var parts = alt.mult === "#"
        ? splitTopLevelText(t, ",")
        : splitTopLevelText(t, " \t");
      parts = parts.map(function (p) {
        return p.trim();
      }).filter(function (p) { return p; });
      return parts.length > 0 && parts.every(
        function (part) {
          return componentMatchesSyntax(alt, part);
        });
    });
  }
  function parseBySyntax(parsed, text) {
    var t = String(text).trim();
    if (!parsed.universal &&
        parsed.alternatives.length === 1 &&
        !parsed.alternatives[0].mult) {
      var alt = parsed.alternatives[0];
      if (alt.keyword) return makeKeyword(t);
      switch (alt.type) {
        case "length": case "percentage":
        case "length-percentage": case "number":
        case "integer": case "angle": case "time":
        case "frequency": case "resolution":
        case "flex": case "alpha-value":
          return parseNumericText(t);
        case "transform-list":
          return t.toLowerCase() === "none"
            ? makeKeyword("none")
            : parseTransformText(t);
        case "transform-function":
          return parseTransformText(t).components
            ? slotOf(parseTransformText(t))
                .components[0]
            : makeKeyword(t);
        case "image": case "url":
          return makeImage(t);
        case "custom-ident":
          return makeKeyword(t);
        case "color":
          return isIdent(t) ? makeKeyword(t)
            : StyleValueIface.make({ kind: "generic",
                                     text: t });
        case "string":
          return StyleValueIface.make({ kind: "generic",
                                       text: t });
      }
    }
    var numeric = tryParseNumeric(t);
    if (numeric) return numeric;
    if (isIdent(t)) return makeKeyword(t);
    return parseUnparsedText(t);
  }
  function registerProperty(definition) {
    if (!definition || typeof definition !== "object") {
      throw new TypeError("CSS.registerProperty: " +
        "argument is not an object");
    }
    var name = domString(definition.name);
    if (!/^--[^\s:;{}()]+$/.test(name)) {
      throw domError("SyntaxError",
        "CSS.registerProperty: '" + name +
        "' is not a custom property name");
    }
    if (definition.inherits === undefined) {
      throw new TypeError("CSS.registerProperty: " +
        "inherits is required");
    }
    var syntax = definition.syntax === undefined
      ? "*" : domString(definition.syntax);
    var parsed = parseSyntax(syntax);
    if (!parsed) {
      throw domError("SyntaxError",
        "CSS.registerProperty: '" + syntax +
        "' is not a valid syntax");
    }
    var initialValue = definition.initialValue ===
      undefined ? null
      : domString(definition.initialValue);
    if (!parsed.universal) {
      if (initialValue === null) {
        throw domError("SyntaxError",
          "CSS.registerProperty: initialValue is " +
          "required for syntax '" + syntax + "'");
      }
      if (!valueMatchesSyntax(parsed, initialValue)) {
        throw domError("SyntaxError",
          "CSS.registerProperty: initialValue '" +
          initialValue + "' does not match syntax '" +
          syntax + "'");
      }
    }
    if (registeredProperties[name]) {
      throw domError("InvalidModificationError",
        "CSS.registerProperty: '" + name +
        "' is already registered");
    }
    registeredProperties[name] = { syntax: syntax,
      parsed: parsed, inherits: !!definition.inherits,
      initialValue: initialValue };
    return undefined;
  }

  // ---------- value parsing for a property ----------
  function makeGeneric(text) {
    return StyleValueIface.make({ kind: "generic",
                                  text: text });
  }
  function parseSingleComponent(text) {
    var t = String(text).trim();
    if (!t) {
      throw new TypeError("Failed to parse CSS value");
    }
    if (/^var\(/i.test(t)) return parseUnparsedText(t);
    var numeric = tryParseNumeric(t);
    if (numeric) return numeric;
    if (isImageText(t) && balancedText(t)) {
      return makeImage(t);
    }
    if (isIdent(t)) return makeKeyword(t);
    if (isColorText(t)) return makeGeneric(t);
    if (/^("[^"]*"|'[^']*')$/.test(t)) {
      return makeGeneric(t);
    }
    if (/^[a-z-]+\(/i.test(t) && balancedText(t)) {
      return makeGeneric(t);
    }
    throw new TypeError(
      "Failed to parse CSS value: " + text);
  }
  function normalizeProperty(prop, what) {
    var property = domString(prop).trim();
    if (property.indexOf("--") === 0) {
      if (!/^--[^\s:;{}()]+$/.test(property)) {
        throw new TypeError(what + ": '" + property +
          "' is not a valid property name");
      }
      return property;
    }
    property = property.toLowerCase();
    if (!KNOWN_PROPERTIES[property]) {
      throw new TypeError(what + ": '" + property +
        "' is not a known property");
    }
    return property;
  }
  function parseValueForProperty(prop, text, what) {
    var property = normalizeProperty(prop, what);
    var t = domString(text).trim();
    if (!t || !balancedText(t)) {
      throw new TypeError(what +
        ": failed to parse value for '" + property +
        "'");
    }
    if (property.indexOf("--") === 0) {
      var registered = registeredProperties[property];
      if (registered && !registered.parsed.universal) {
        if (!valueMatchesSyntax(registered.parsed, t)) {
          throw new TypeError(what + ": '" + t +
            "' does not match the registered syntax " +
            "for '" + property + "'");
        }
        return parseBySyntax(registered.parsed, t);
      }
      return parseUnparsedText(t);
    }
    if (!supportsDeclaration(property, t)) {
      throw new TypeError(what + ": '" + t +
        "' is not a valid value for '" + property +
        "'");
    }
    if (CSS_WIDE[t.toLowerCase()]) {
      return makeKeyword(t.toLowerCase());
    }
    if (/^var\(/i.test(t)) return parseUnparsedText(t);
    if (property === "transform") {
      return t.toLowerCase() === "none"
        ? makeKeyword("none") : parseTransformText(t);
    }
    if (isImageText(t)) return makeImage(t);
    var components = splitComponents(t);
    return parseSingleComponent(components[0]);
  }
  function splitComponents(text) {
    return splitTopLevelText(text, " \t,")
      .map(function (p) { return p.trim(); })
      .filter(function (p) { return p !== ""; });
  }
  function parseAllForProperty(prop, text, what) {
    var property = normalizeProperty(prop, what);
    var t = domString(text).trim();
    if (property.indexOf("--") === 0 ||
        property === "transform" ||
        /^var\(/i.test(t) || isImageText(t) ||
        CSS_WIDE[t.toLowerCase()]) {
      return [parseValueForProperty(property, t, what)];
    }
    if (!supportsDeclaration(property, t)) {
      throw new TypeError(what + ": '" + t +
        "' is not a valid value for '" + property +
        "'");
    }
    return splitComponents(t).map(function (part) {
      return parseSingleComponent(part);
    });
  }
  defMethod(StyleValueIface.ctor, "parse",
    function (property, cssText) {
      return parseValueForProperty(property, cssText,
        "CSSStyleValue.parse");
    }, 2);
  defMethod(StyleValueIface.ctor, "parseAll",
    function (property, cssText) {
      return parseAllForProperty(property, cssText,
        "CSSStyleValue.parseAll");
    }, 2);
  defMethod(NumericIface.ctor, "parse",
    function (cssText) {
      return parseNumericText(domString(cssText));
    }, 1);

  // === TYPED-OM SPLIT 2 (build.rs splits here) ===
  // ---------- StylePropertyMap ----------
  var styleMapSlots = new WeakMap();
  function declsFromStyle(style) {
    var decls = [];
    if (!style) return decls;
    var length = style.length || 0;
    for (var i = 0; i < length; i++) {
      var name = style.item(i);
      if (!name) continue;
      decls.push({ name: name,
        value: style.getPropertyValue(name) });
    }
    return decls;
  }
  function mapDecls(slot) {
    return slot.decls();
  }
  function findDecl(decls, property) {
    for (var i = 0; i < decls.length; i++) {
      if (decls[i].name === property) return decls[i];
    }
    return null;
  }
  function typedFromDecl(property, value) {
    var result = null;
    try {
      result = parseValueForProperty(property, value,
        "StylePropertyMap.get");
    } catch (e) {
      // A declaration the loose style layer accepted
      // but Typed OM cannot type: surface it unparsed
      // rather than throwing on read.
      result = parseUnparsedText(value);
    }
    return result;
  }
  function typedAllFromDecl(property, value) {
    var result = null;
    try {
      result = parseAllForProperty(property, value,
        "StylePropertyMap.getAll");
    } catch (e) {
      result = [parseUnparsedText(value)];
    }
    return result;
  }
  function styleMapIface(name, parent, writable) {
    var iface = makeIface(name, parent, 0, null,
                          styleMapSlots);
    if (!writable) {
      defMethod(iface.proto, "get", function (prop) {
        var slot = iface.slot(this, "get");
        var property = normalizeProperty(prop,
          name + ".get");
        var decl = findDecl(mapDecls(slot), property);
        return decl
          ? typedFromDecl(property, decl.value) : null;
      }, 1);
      defMethod(iface.proto, "getAll", function (prop) {
        var slot = iface.slot(this, "getAll");
        var property = normalizeProperty(prop,
          name + ".getAll");
        var decl = findDecl(mapDecls(slot), property);
        return decl
          ? typedAllFromDecl(property, decl.value)
          : [];
      }, 1);
      defMethod(iface.proto, "has", function (prop) {
        var slot = iface.slot(this, "has");
        var property = normalizeProperty(prop,
          name + ".has");
        return !!findDecl(mapDecls(slot), property);
      }, 1);
      defGetter(iface.proto, "size", function () {
        return mapDecls(iface.slot(this, "size"))
          .length;
      });
      defMethod(iface.proto, "entries", function () {
        var decls = mapDecls(iface.slot(this,
                                        "entries"));
        var index = 0;
        return { next: function () {
          if (index >= decls.length) {
            return { value: undefined, done: true };
          }
          var decl = decls[index++];
          return { value: [decl.name,
            typedAllFromDecl(decl.name, decl.value)],
            done: false };
        } };
      }, 0);
      defMethod(iface.proto, "keys", function () {
        var decls = mapDecls(iface.slot(this, "keys"));
        var index = 0;
        return { next: function () {
          return index < decls.length
            ? { value: decls[index++].name,
                done: false }
            : { value: undefined, done: true };
        } };
      }, 0);
      defMethod(iface.proto, "values", function () {
        var decls = mapDecls(iface.slot(this,
                                        "values"));
        var index = 0;
        return { next: function () {
          if (index >= decls.length) {
            return { value: undefined, done: true };
          }
          var decl = decls[index++];
          return { value: typedAllFromDecl(decl.name,
                                           decl.value),
                   done: false };
        } };
      }, 0);
      defMethod(iface.proto, "forEach",
        function (callback, thisArg) {
          var slot = iface.slot(this, "forEach");
          if (typeof callback !== "function") {
            throw new TypeError(name +
              ".forEach: argument is not a function");
          }
          var self = this;
          mapDecls(slot).forEach(function (decl) {
            callback.call(thisArg,
              typedAllFromDecl(decl.name, decl.value),
              decl.name, self);
          });
          return undefined;
        }, 1);
      defMethod(iface.proto, Symbol.iterator,
        function () {
          return iface.proto.entries.call(this);
        }, 0);
    } else {
      defMethod(iface.proto, "set", function (prop) {
        var slot = iface.slot(this, "set");
        var property = normalizeProperty(prop,
          name + ".set");
        var values = [];
        for (var i = 1; i < arguments.length; i++) {
          values.push(arguments[i]);
        }
        slot.write(property,
          serializeStyleMapValues(property, values,
            name + ".set"));
        return undefined;
      }, 1);
      defMethod(iface.proto, "append", function (prop) {
        var slot = iface.slot(this, "append");
        var property = normalizeProperty(prop,
          name + ".append");
        var values = [];
        for (var i = 1; i < arguments.length; i++) {
          values.push(arguments[i]);
        }
        var text = serializeStyleMapValues(property,
          values, name + ".append");
        var existing = findDecl(mapDecls(slot),
                                property);
        slot.write(property, existing
          ? existing.value + " " + text : text);
        return undefined;
      }, 1);
      defMethod(iface.proto, "delete", function (prop) {
        var slot = iface.slot(this, "delete");
        var property = normalizeProperty(prop,
          name + ".delete");
        slot.write(property, null);
        return undefined;
      }, 1);
      defMethod(iface.proto, "clear", function () {
        iface.slot(this, "clear").clear();
        return undefined;
      }, 0);
    }
    return iface;
  }
  function serializeStyleMapValues(property, values,
                                   what) {
    if (values.length === 0) {
      throw new TypeError(what +
        ": at least one value is required");
    }
    var parts = values.map(function (value) {
      if (typeof value === "string") {
        // Validate (and normalize through the parser).
        return serializeValue(parseValueForProperty(
          property, value, what));
      }
      if (typeof value === "number") {
        return serializeValue(parseValueForProperty(
          property, String(value), what));
      }
      if (isStyleValue(value)) {
        var text = serializeValue(value);
        // Re-validate against the property (registered
        // custom syntax, transform shape, ...). A
        // transform component is valid for transform
        // even though parse expects a list.
        if (slotOf(value).kind === "component" &&
            property === "transform") {
          return text;
        }
        parseValueForProperty(property, text, what);
        return text;
      }
      throw new TypeError(what +
        ": value is not a string or CSSStyleValue");
    });
    return parts.join(" ");
  }
  var StyleMapReadOnlyIface = styleMapIface(
    "StylePropertyMapReadOnly", null, false);
  var StyleMapIface = styleMapIface(
    "StylePropertyMap", StyleMapReadOnlyIface, true);
  function makeStyleMap(writable, decls, write, clear) {
    var iface = writable ? StyleMapIface
      : StyleMapReadOnlyIface;
    return iface.make({ decls: decls, write: write,
                        clear: clear });
  }
  var attributeMapCache = new WeakMap();
  function attributeStyleMapFor(el) {
    var cached = attributeMapCache.get(el);
    if (cached) return cached;
    var map = makeStyleMap(true,
      function () { return declsFromStyle(el.style); },
      function (property, value) {
        if (value === null) {
          el.style.removeProperty(property);
        } else {
          el.style.setProperty(property, value);
        }
      },
      function () { el.removeAttribute("style"); });
    attributeMapCache.set(el, map);
    return map;
  }
  function computedDeclsFor(el) {
    var byName = {};
    var order = [];
    function put(name, value) {
      if (!byName[name]) order.push(name);
      byName[name] = value;
    }
    // Host computed-style snapshot first.
    try {
      var computed = G.getComputedStyle(el);
      declsFromStyle(computed).forEach(function (d) {
        if (d.value !== "") put(d.name, d.value);
      });
    } catch (e) { /* no computed host */ }
    // Custom properties inherit: ancestors' inline
    // custom declarations, nearest last.
    var chain = [];
    var node = el.parentElement;
    while (node) {
      chain.unshift(node);
      node = node.parentElement;
    }
    chain.forEach(function (ancestor) {
      declsFromStyle(ancestor.style)
        .forEach(function (d) {
          if (d.name.indexOf("--") === 0) {
            var registered =
              registeredProperties[d.name];
            if (!registered || registered.inherits) {
              put(d.name, d.value);
            }
          }
        });
    });
    // Inline declarations win the cascade for this
    // element (and are all the sandbox host exposes).
    declsFromStyle(el.style).forEach(function (d) {
      put(d.name, d.value);
    });
    // Registered custom properties fall back to their
    // initial value when nothing sets them.
    Object.keys(registeredProperties).forEach(
      function (name) {
        var registered = registeredProperties[name];
        if (!byName[name] &&
            registered.initialValue !== null) {
          put(name, registered.initialValue);
        }
      });
    return order.map(function (name) {
      return { name: name, value: byName[name] };
    });
  }
  function installElementStyleMaps() {
    if (!isPage || typeof G.Element !== "function") {
      return;
    }
    var proto = G.Element.prototype;
    function brandElement(self, member) {
      if (!self || typeof self !== "object" ||
          !protoIncludes(proto, self)) {
        throw brandError("Element", member);
      }
      return self;
    }
    defGetter(proto, "attributeStyleMap", function () {
      return attributeStyleMapFor(
        brandElement(this, "attributeStyleMap"));
    });
    defMethod(proto, "computedStyleMap", function () {
      var el = brandElement(this, "computedStyleMap");
      return makeStyleMap(false, function () {
        return computedDeclsFor(el);
      }, null, null);
    }, 0);
  }
  installElementStyleMaps();

  if (typeof G.DOMMatrix === "function") {
    setTag(G.DOMMatrix.prototype, "DOMMatrix");
  }
  if (typeof G.DOMMatrixReadOnly === "function") {
    setTag(G.DOMMatrixReadOnly.prototype,
           "DOMMatrixReadOnly");
  }

  // ---------- Worklet (honest: no host) ----------
  var workletSlots = new WeakMap();
  var WorkletIface = makeIface("Worklet", null, 0,
                               null, workletSlots);
  defMethod(WorkletIface.proto, "addModule",
    function (url) {
      var slot = WorkletIface.slot(this, "addModule");
      var text = domString(url);
      if (!text) {
        return Promise.reject(new TypeError(
          "Worklet.addModule: URL is required"));
      }
      return Promise.reject(domError(
        "NotSupportedError",
        "CSS." + slot.kind + "Worklet.addModule: " +
        "Pluto has no " + slot.kind +
        " worklet host"));
    }, 1);
  function makeWorklet(kind) {
    return WorkletIface.make({ kind: kind });
  }

  // ---------- CSS namespace ----------
  var cssNamespace = {};
  setTag(cssNamespace, "CSS");
  function defNamespace(name, value) {
    Object.defineProperty(cssNamespace, name, {
      value: value, writable: true, enumerable: true,
      configurable: true });
  }
  defNamespace("supports", function supports() {
    if (arguments.length >= 2) {
      return supportsDeclaration(arguments[0],
                                 arguments[1]);
    }
    if (arguments.length === 1) {
      return supportsCondition(arguments[0]);
    }
    throw new TypeError(
      "CSS.supports: at least one argument required");
  });
  Object.defineProperty(cssNamespace.supports,
    "length", { value: 1 });
  defNamespace("escape", function escape(ident) {
    return cssEscape(ident);
  });
  defNamespace("registerProperty",
    function registerPropertyFn(definition) {
      return registerProperty(definition);
    });
  Object.defineProperty(
    cssNamespace.registerProperty, "name",
    { value: "registerProperty" });
  // Stage 1C: worklet namespaces hidden (see header).
  void makeWorklet;
  Object.keys(UNITS).forEach(function (unit) {
    var factory = function (value) {
      return makeUnit(finiteNumber(value,
        "CSS." + unit), unit);
    };
    Object.defineProperty(factory, "name",
      { value: unit });
    Object.defineProperty(factory, "length",
      { value: 1 });
    defNamespace(unit, factory);
  });
  defGlobal("CSS", cssNamespace);

  // ---------- CSSOM rule tail ----------
  var WINDOW_ONLY = ["StylePropertyMap",
    "StylePropertyMapReadOnly", "Worklet",
    "CSSGroupingRule", "CSSCounterStyleRule",
    "CSSPropertyRule", "CSSLayerBlockRule",
    "CSSLayerStatementRule", "CSSContainerRule",
    "CSSScopeRule", "CSSStartingStyleRule",
    "CSSFontFeatureValuesRule",
    "CSSFontPaletteValuesRule", "CSSPositionTryRule",
    "CSSViewTransitionRule", "CSSNestedDeclarations",
    "CSSDocumentRule",
    // css_obs_family.js is skipped in worker realms in
    // QuickJS; delete its names in the tok worker
    // overlay so both workers agree.
    "CSSRule", "CSSStyleRule", "CSSConditionRule",
    "CSSMediaRule", "CSSSupportsRule", "CSSImportRule",
    "CSSFontFaceRule", "CSSPageRule",
    "CSSKeyframesRule", "CSSKeyframeRule",
    "CSSNamespaceRule", "CSSCharsetRule",
    "CSSStyleSheet", "StyleSheet", "StyleSheetList",
    "CSSRuleList", "MediaList",
    "CSSStyleDeclaration", "MediaQueryList",
    "MediaQueryListEvent"];
  (function installRuleTail() {
    var cssom = G.__plutoCssomHelpers;
    if (!cssom || typeof G.CSSRule !== "function") {
      return; // worker realm: no CSSOM
    }
    var ruleParent = { proto: G.CSSRule.prototype,
                       ctor: G.CSSRule };
    var ruleSlotsUnused = new WeakMap();
    function ruleIface(name, parent) {
      return makeIface(name, parent, 0, null,
                       ruleSlotsUnused);
    }
    function slot(self, member) {
      return cssom.ruleSlot(self, member);
    }
    var GroupingIface = ruleIface("CSSGroupingRule",
                                  ruleParent);
    defGetter(GroupingIface.proto, "cssRules",
      function () {
        var s = slot(this, "cssRules");
        return cssom.makeRuleList(function () {
          return s.childRules();
        });
      });
    defMethod(GroupingIface.proto, "insertRule",
      function (rule, index) {
        return slot(this, "insertRule")
          .insertChildRule(domString(rule), index);
      }, 1);
    defMethod(GroupingIface.proto, "deleteRule",
      function (index) {
        slot(this, "deleteRule")
          .deleteChildRule(index);
      }, 1);
    // CSSConditionRule now groups (spec chain:
    // CSSMediaRule/CSSSupportsRule -> CSSConditionRule
    // -> CSSGroupingRule -> CSSRule).
    if (typeof G.CSSConditionRule === "function") {
      try {
        Object.setPrototypeOf(
          G.CSSConditionRule.prototype,
          GroupingIface.proto);
        Object.setPrototypeOf(G.CSSConditionRule,
                              GroupingIface.ctor);
      } catch (e) { /* locked */ }
    }
    function descriptorField(iface, field, kebab) {
      defAccessor(iface.proto, field,
        function () {
          var decls = cssom.parseDecls(
            slot(this, field).bodyText);
          for (var i = 0; i < decls.length; i++) {
            if (decls[i].name === kebab) {
              return decls[i].value;
            }
          }
          return "";
        },
        function (v) {
          var s = slot(this, field);
          var decls = cssom.parseDecls(s.bodyText)
            .filter(function (d) {
              return d.name !== kebab;
            });
          var text = domString(v).trim();
          if (text) {
            decls.push({ name: kebab, value: text,
                         important: false });
          }
          s.bodyText = cssom.serializeDecls(decls);
          s.rebuild();
        });
    }
    function preludeField(iface, field, parse) {
      defGetter(iface.proto, field, function () {
        return parse(slot(this, field));
      });
    }
    function firstToken(text) {
      var parts = String(text || "").trim()
        .split(/\s+/);
      return parts[0] || "";
    }

    var CounterStyleIface = ruleIface(
      "CSSCounterStyleRule", ruleParent);
    defAccessor(CounterStyleIface.proto, "name",
      function () {
        return firstToken(slot(this, "name").prelude);
      },
      function (v) {
        var s = slot(this, "name");
        s.prelude = domString(v).trim();
        s.name = s.prelude;
        s.rebuild();
      });
    [["system", "system"], ["symbols", "symbols"],
     ["additiveSymbols", "additive-symbols"],
     ["negative", "negative"], ["prefix", "prefix"],
     ["suffix", "suffix"], ["range", "range"],
     ["pad", "pad"], ["speakAs", "speak-as"],
     ["fallback", "fallback"]].forEach(function (pair) {
      descriptorField(CounterStyleIface, pair[0],
                      pair[1]);
    });

    var PropertyRuleIface = ruleIface("CSSPropertyRule",
                                      ruleParent);
    preludeField(PropertyRuleIface, "name",
      function (s) { return firstToken(s.prelude); });
    preludeField(PropertyRuleIface, "syntax",
      function (s) {
        var decls = cssom.parseDecls(s.bodyText);
        for (var i = 0; i < decls.length; i++) {
          if (decls[i].name === "syntax") {
            return decls[i].value
              .replace(/^["']|["']$/g, "");
          }
        }
        return "*";
      });
    preludeField(PropertyRuleIface, "inherits",
      function (s) {
        var decls = cssom.parseDecls(s.bodyText);
        for (var i = 0; i < decls.length; i++) {
          if (decls[i].name === "inherits") {
            return decls[i].value.trim()
              .toLowerCase() === "true";
          }
        }
        return false;
      });
    preludeField(PropertyRuleIface, "initialValue",
      function (s) {
        var decls = cssom.parseDecls(s.bodyText);
        for (var i = 0; i < decls.length; i++) {
          if (decls[i].name === "initial-value") {
            return decls[i].value;
          }
        }
        return null;
      });

    var LayerBlockIface = ruleIface(
      "CSSLayerBlockRule", GroupingIface);
    preludeField(LayerBlockIface, "name",
      function (s) { return s.prelude.trim(); });
    var LayerStatementIface = ruleIface(
      "CSSLayerStatementRule", ruleParent);
    preludeField(LayerStatementIface, "nameList",
      function (s) {
        if (!s.nameListCache) {
          s.nameListCache = Object.freeze(
            splitTopLevelText(s.prelude, ",")
              .map(function (p) { return p.trim(); })
              .filter(function (p) { return p; }));
        }
        return s.nameListCache;
      });

    var ContainerIface = ruleIface("CSSContainerRule",
      { proto: G.CSSConditionRule.prototype,
        ctor: G.CSSConditionRule });
    preludeField(ContainerIface, "containerName",
      function (s) {
        var text = s.prelude.trim();
        return text.charAt(0) === "("
          ? "" : firstToken(text);
      });
    preludeField(ContainerIface, "containerQuery",
      function (s) {
        var text = s.prelude.trim();
        if (text.charAt(0) === "(") return text;
        var at = text.indexOf("(");
        return at < 0 ? "" : text.slice(at).trim();
      });

    var ScopeIface = ruleIface("CSSScopeRule",
                               GroupingIface);
    preludeField(ScopeIface, "start", function (s) {
      var parts = s.prelude.split(/\s+to\s+/i);
      return (parts[0] || "").trim() || null;
    });
    preludeField(ScopeIface, "end", function (s) {
      var parts = s.prelude.split(/\s+to\s+/i);
      return parts.length > 1
        ? parts.slice(1).join(" to ").trim() : null;
    });

    var StartingStyleIface = ruleIface(
      "CSSStartingStyleRule", GroupingIface);

    var FontFeatureValuesIface = ruleIface(
      "CSSFontFeatureValuesRule", GroupingIface);
    defAccessor(FontFeatureValuesIface.proto,
      "fontFamily",
      function () {
        return slot(this, "fontFamily").prelude.trim();
      },
      function (v) {
        var s = slot(this, "fontFamily");
        s.prelude = domString(v).trim();
        s.rebuild();
      });

    var FontPaletteValuesIface = ruleIface(
      "CSSFontPaletteValuesRule", ruleParent);
    preludeField(FontPaletteValuesIface, "name",
      function (s) { return firstToken(s.prelude); });
    [["fontFamily", "font-family"],
     ["basePalette", "base-palette"],
     ["overrideColors", "override-colors"]]
      .forEach(function (pair) {
        descriptorField(FontPaletteValuesIface,
                        pair[0], pair[1]);
      });

    var PositionTryIface = ruleIface(
      "CSSPositionTryRule", ruleParent);
    preludeField(PositionTryIface, "name",
      function (s) { return firstToken(s.prelude); });
    defGetter(PositionTryIface.proto, "style",
      function () {
        return cssom.ruleStyle(slot(this, "style"));
      });

    var ViewTransitionRuleIface = ruleIface(
      "CSSViewTransitionRule", ruleParent);
    [["navigation", "navigation"],
     ["types", "types"]].forEach(function (pair) {
      descriptorField(ViewTransitionRuleIface,
                      pair[0], pair[1]);
    });

    var NestedDeclarationsIface = ruleIface(
      "CSSNestedDeclarations", ruleParent);
    defGetter(NestedDeclarationsIface.proto, "style",
      function () {
        return cssom.ruleStyle(slot(this, "style"));
      });

    var DocumentRuleIface = ruleIface("CSSDocumentRule",
      { proto: G.CSSConditionRule.prototype,
        ctor: G.CSSConditionRule });

    // Extra at-rule registry consumed by
    // css_obs_family.js parseRule (lazy lookup, so
    // install order does not matter).
    var extra = {
      "counter-style": { proto: CounterStyleIface.proto,
                         type: 11 },
      "property": { proto: PropertyRuleIface.proto,
                    type: 0 },
      "layer": { proto: LayerBlockIface.proto,
                 type: 0,
                 statementProto:
                   LayerStatementIface.proto },
      "container": { proto: ContainerIface.proto,
                     type: 0, condition: true },
      "scope": { proto: ScopeIface.proto, type: 0 },
      "starting-style": {
        proto: StartingStyleIface.proto, type: 0 },
      "font-feature-values": {
        proto: FontFeatureValuesIface.proto, type: 14 },
      "font-palette-values": {
        proto: FontPaletteValuesIface.proto, type: 0 },
      "position-try": {
        proto: PositionTryIface.proto, type: 0 },
      "view-transition": {
        proto: ViewTransitionRuleIface.proto, type: 0 },
      "document": { proto: DocumentRuleIface.proto,
                    type: 13, condition: true },
      "-moz-document": {
        proto: DocumentRuleIface.proto, type: 13,
        condition: true }
    };
    Object.defineProperty(G, "__plutoExtraRuleTypes", {
      value: extra, writable: true, configurable: true
    });

    // CSSStyleRule.styleMap (Typed OM).
    if (typeof G.CSSStyleRule === "function") {
      var ruleMapCache = new WeakMap();
      defGetter(G.CSSStyleRule.prototype, "styleMap",
        function () {
          var s = slot(this, "styleMap");
          var cached = ruleMapCache.get(this);
          if (cached) return cached;
          var style = cssom.ruleStyle(s);
          var map = makeStyleMap(true,
            function () {
              return declsFromStyle(style);
            },
            function (property, value) {
              if (value === null) {
                style.removeProperty(property);
              } else {
                style.setProperty(property, value);
              }
            },
            function () { style.cssText = ""; });
          ruleMapCache.set(this, map);
          return map;
        });
    }
  })();

  // ---------- worker shaping + reset ----------
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    // CSS namespace stays (supports/escape/
    // registerProperty/unit factories are worker
    // surface) minus the worklets.
    try { delete cssNamespace.paintWorklet; }
    catch (e) {}
    try { delete cssNamespace.layoutWorklet; }
    catch (e) {}
    try { delete cssNamespace.animationWorklet; }
    catch (e) {}
    void mode;
  }
  Object.defineProperty(G, "__plutoTypedOmApplyWorker",
    { value: applyWorkerShape, writable: true,
      configurable: true });
  if (!isPage) applyWorkerShape(realmKind);
  Object.defineProperty(G, "__plutoResetTypedOm", {
    value: function () {
      Object.keys(registeredProperties)
        .forEach(function (name) {
          delete registeredProperties[name];
        });
      attributeMapCache = new WeakMap();
    },
    writable: true, configurable: true
  });
})();

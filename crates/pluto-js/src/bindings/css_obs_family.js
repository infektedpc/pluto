// CSSOM / storage / observers / performance interface
// shape (round R4, Erin 2026-12-18 top-50 interfaces):
// CSSStyleDeclaration, DOMTokenList, Storage,
// IntersectionObserver, MutationObserver, ResizeObserver
// (+ MutationRecord / IntersectionObserverEntry /
// ResizeObserverEntry / ResizeObserverSize), Performance,
// PerformanceObserver (+ entry interfaces), MediaQueryList,
// DOMRect (+ CSSStyleSheet / CSSRule family / MediaList /
// Screen / VisualViewport adjacent shape).
//
// ONE implementation, run verbatim in both engines (the
// xml_family.js / dom_core_family.js precedent): QuickJS
// installs it after dom_core_family.js (bindings/api178.rs),
// tok-js evals it as prelude part 15 (build.rs). The native
// layers keep owning the real state (host style text, class
// attribute, storage backend, observer registries,
// performance clock, viewport); this file finishes the
// observable interface shape identically in both engines:
// constructor presence/name/length, prototype chains,
// instanceof, Symbol.toStringTag, prototype-vs-instance
// members, descriptors, illegal constructors, subclassing,
// and the behaviour edges the native layers diverged on
// (!important priority, token replace/value/supports,
// storage named access, observer entry objects and
// callback `this`, the performance timeline, live
// MediaQueryList change events on window resize).
//
// Known partials: computed style is a snapshot key set with
// live values (no pseudo-element styles); media query
// evaluation covers the common feature set over the window
// size (no display channel, so screen == viewport and
// prefers-color-scheme reports light); resource entries
// come from fetch/XHR completions only; worker realms skip
// this file (no Node global), like dom_core_family.js.
(function () {
  "use strict";
  var G = globalThis;
  if (typeof G.Node === "undefined" ||
      typeof G.Element === "undefined" ||
      typeof G.Event === "undefined" ||
      typeof G.EventTarget === "undefined") {
    return; // worker realms: no DOM surface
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
    } catch (e) { /* frozen proto: leave it */ }
  }
  function illegalCtor(name, proto) {
    var ctor = function () {
      throw new TypeError("Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: 0 });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    setTag(proto, name);
    return ctor;
  }
  // tok-js instanceof mis-walks Proxy prototype chains, so
  // proxy-backed interfaces carry a correct @@hasInstance
  // in both engines (dom_core_family.js precedent).
  function fixHasInstance(ctor) {
    try {
      Object.defineProperty(ctor, Symbol.hasInstance, {
        value: function (instance) {
          if (!instance ||
              (typeof instance !== "object" &&
               typeof instance !== "function")) {
            return false;
          }
          var proto = this.prototype;
          var p = Object.getPrototypeOf(instance);
          var guard = 0;
            while (p && guard++ < 100) {
            if (p === proto) return true;
            p = Object.getPrototypeOf(p);
          }
          return false;
        },
        writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
  }
  function normalizeCtor(name, length) {
    var ctor = G[name];
    if (typeof ctor !== "function") return null;
    var proto = ctor.prototype;
    if (!proto || typeof proto !== "object") return ctor;
    try {
      Object.defineProperty(ctor, "name", { value: name });
    } catch (e) { /* ignore */ }
    if (length !== undefined) {
      try {
        Object.defineProperty(ctor, "length",
          { value: length });
      } catch (e) { /* ignore */ }
    }
    setTag(proto, name);
    try {
      Object.defineProperty(proto, "constructor", {
        value: ctor, writable: true, configurable: true
      });
    } catch (e) { /* ignore */ }
    try {
      Object.defineProperty(ctor, "prototype", {
        value: proto, writable: false, enumerable: false,
        configurable: false
      });
    } catch (e) { /* already locked */ }
    var desc = Object.getOwnPropertyDescriptor(G, name);
    if (desc && desc.enumerable) {
      try {
        Object.defineProperty(G, name, {
          value: ctor, writable: true, configurable: true,
          enumerable: false
        });
      } catch (e) { /* ignore */ }
    }
    return ctor;
  }
  function normalizeMembers(proto) {
    if (!proto || typeof proto !== "object") return;
    Object.getOwnPropertyNames(proto).forEach(function (name) {
      if (name === "constructor" ||
          name.indexOf("__pluto") === 0) return;
      var desc = Object.getOwnPropertyDescriptor(proto, name);
      if (!desc || !desc.configurable) return;
      try {
        if ("value" in desc) {
          if (typeof desc.value === "function") {
            Object.defineProperty(proto, name, {
              value: desc.value, writable: true,
              enumerable: true, configurable: true
            });
          }
        } else {
          Object.defineProperty(proto, name, {
            get: desc.get, set: desc.set,
            enumerable: true, configurable: true
          });
        }
      } catch (e) { /* ignore */ }
    });
  }
  function defMethod(proto, name, fn, length) {
    if (length !== undefined) {
      try {
        Object.defineProperty(fn, "length",
          { value: length });
      } catch (e) { /* ignore */ }
    }
    try {
      Object.defineProperty(fn, "name", { value: name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      value: fn, writable: true, configurable: true,
      enumerable: true
    });
    return fn;
  }
  function defGetter(proto, name, get) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      get: get, configurable: true, enumerable: true
    });
  }
  function defAccessor(proto, name, get, set) {
    try {
      Object.defineProperty(get, "name",
        { value: "get " + name });
      if (set) {
        Object.defineProperty(set, "name",
          { value: "set " + name });
      }
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      get: get, set: set, configurable: true,
      enumerable: true
    });
  }
  function domError(name, message) {
    if (typeof G.DOMException === "function") {
      return new G.DOMException(message, name);
    }
    var e = new Error(message);
    e.name = name;
    return e;
  }
  function domString(value) {
    if (typeof value === "symbol") {
      throw new TypeError(
        "Cannot convert a Symbol value to a string");
    }
    return String(value);
  }
  function isIndex(prop) {
    if (typeof prop !== "string" || prop === "") return false;
    var n = Number(prop);
    return String(n) === prop && n >= 0 &&
      Math.floor(n) === n && n < 4294967295;
  }
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
  }
  function requireNew(self, ctor, name) {
    if (!self || typeof self !== "object" ||
        !(self instanceof ctor)) {
      throw new TypeError("Failed to construct '" + name +
        "': Please use the 'new' operator, this DOM object " +
        "constructor cannot be called as a function.");
    }
  }
  function findDescriptor(proto, name) {
    var p = proto;
    while (p) {
      var desc = Object.getOwnPropertyDescriptor(p, name);
      if (desc) return { proto: p, desc: desc };
      p = Object.getPrototypeOf(p);
    }
    return null;
  }
  function makeIterator(items, kind) {
    var i = 0;
    var iterator = {
      next: function () {
        if (i >= items.length) {
          return { value: undefined, done: true };
        }
        var index = i++;
        if (kind === "keys") {
          return { value: index, done: false };
        }
        if (kind === "entries") {
          return { value: [index, items[index]],
                   done: false };
        }
        return { value: items[index], done: false };
      }
    };
    iterator[Symbol.iterator] = function () { return this; };
    return iterator;
  }
  // Indexed platform-object proxy (length / item / index /
  // iterator come from itemsFn, everything else from the
  // target prototype).
  function makeListProxy(proto, itemsFn) {
    var target = Object.create(proto);
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var idx = Number(prop);
          return idx < list.length ? list[idx] : undefined;
        }
        return Reflect.get(t, prop, receiver);
      },
      has: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          return Number(prop) < itemsFn().length;
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = itemsFn().map(function (_v, i) {
          return String(i);
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var idx = Number(prop);
          if (idx < list.length) {
            return { value: list[idx], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    listSlots.set(proxy, itemsFn);
    listSlots.set(target, itemsFn);
    return proxy;
  }
  var listSlots = new WeakMap();
  function defineListProto(name, proto) {
    function items(self) {
      var fn = listSlots.get(self);
      if (!fn) throw brandError(name, "length");
      return fn();
    }
    defGetter(proto, "length", function () {
      return items(this).length;
    });
    defMethod(proto, "item", function (index) {
      var list = items(this);
      var i = Number(index) >>> 0;
      return i < list.length ? list[i] : null;
    }, 1);
    defMethod(proto, "forEach", function (callback, thisArg) {
      if (typeof callback !== "function") {
        throw new TypeError(name +
          ".forEach: callback is not a function");
      }
      var list = items(this);
      for (var i = 0; i < list.length; i++) {
        callback.call(thisArg, list[i], i, this);
      }
    }, 1);
    ["entries", "keys", "values"].forEach(function (kind) {
      defMethod(proto, kind, function () {
        return makeIterator(items(this), kind);
      }, 0);
    });
    Object.defineProperty(proto, Symbol.iterator, {
      value: proto.values, writable: true, configurable: true
    });
  }

  var ElementProto = G.Element.prototype;
  var EventTargetProto = G.EventTarget.prototype;
  var EventProto = G.Event.prototype;

  // ---------- DOMRect / DOMRectReadOnly ----------
  var rectSlots = new WeakMap();
  function rectSlot(self, iface, member) {
    var slot = (self && typeof self === "object")
      ? rectSlots.get(self) : undefined;
    if (!slot) throw brandError(iface, member);
    return slot;
  }
  var DOMRectReadOnlyProto = Object.create(Object.prototype);
  var DOMRectProto = Object.create(DOMRectReadOnlyProto);
  function rectInit(self, x, y, width, height) {
    rectSlots.set(self, {
      x: Number(x) || 0, y: Number(y) || 0,
      width: Number(width) || 0,
      height: Number(height) || 0
    });
    return self;
  }
  var DOMRectReadOnlyCtor = function DOMRectReadOnly(
      x, y, width, height) {
    requireNew(this, DOMRectReadOnlyCtor, "DOMRectReadOnly");
    return rectInit(this, x, y, width, height);
  };
  DOMRectReadOnlyCtor.prototype = DOMRectReadOnlyProto;
  var DOMRectCtor = function DOMRect(x, y, width, height) {
    requireNew(this, DOMRectCtor, "DOMRect");
    return rectInit(this, x, y, width, height);
  };
  DOMRectCtor.prototype = DOMRectProto;
  Object.setPrototypeOf(DOMRectCtor, DOMRectReadOnlyCtor);
  ["x", "y", "width", "height"].forEach(function (name) {
    defGetter(DOMRectReadOnlyProto, name, function () {
      return rectSlot(this, "DOMRectReadOnly", name)[name];
    });
    defAccessor(DOMRectProto, name,
      function () {
        return rectSlot(this, "DOMRect", name)[name];
      },
      function (v) {
        rectSlot(this, "DOMRect", name)[name] =
          Number(v) || 0;
      });
  });
  [["left", function (s) {
      return Math.min(s.x, s.x + s.width); }],
   ["right", function (s) {
      return Math.max(s.x, s.x + s.width); }],
   ["top", function (s) {
      return Math.min(s.y, s.y + s.height); }],
   ["bottom", function (s) {
      return Math.max(s.y, s.y + s.height); }]]
  .forEach(function (pair) {
    defGetter(DOMRectReadOnlyProto, pair[0], function () {
      return pair[1](rectSlot(this, "DOMRectReadOnly",
                              pair[0]));
    });
  });
  defMethod(DOMRectReadOnlyProto, "toJSON", function () {
    var s = rectSlot(this, "DOMRectReadOnly", "toJSON");
    return { x: s.x, y: s.y, width: s.width,
             height: s.height, top: this.top,
             right: this.right, bottom: this.bottom,
             left: this.left };
  }, 0);
  function rectFromRect(ctor, other) {
    var o = other || {};
    return new ctor(o.x, o.y, o.width, o.height);
  }
  DOMRectReadOnlyCtor.fromRect = function (other) {
    return rectFromRect(DOMRectReadOnlyCtor, other);
  };
  DOMRectCtor.fromRect = function (other) {
    return rectFromRect(DOMRectCtor, other);
  };
  [DOMRectReadOnlyCtor.fromRect, DOMRectCtor.fromRect]
    .forEach(function (fn) {
      Object.defineProperty(fn, "name",
        { value: "fromRect" });
      Object.defineProperty(fn, "length", { value: 0 });
    });
  defGlobal("DOMRectReadOnly", DOMRectReadOnlyCtor);
  defGlobal("DOMRect", DOMRectCtor);
  function makeRectReadOnly(x, y, width, height) {
    return rectInit(Object.create(DOMRectReadOnlyProto),
                    x, y, width, height);
  }
  function makeRect(x, y, width, height) {
    return rectInit(Object.create(DOMRectProto),
                    x, y, width, height);
  }
  function rectFromPlain(r) {
    if (!r || typeof r !== "object") return null;
    if (r instanceof DOMRectCtor) return r;
    return makeRect(r.x, r.y, r.width, r.height);
  }
  // DOMRectList (getClientRects).
  var DOMRectListProto = Object.create(Object.prototype);
  var DOMRectListCtor =
    illegalCtor("DOMRectList", DOMRectListProto);
  defineListProto("DOMRectList", DOMRectListProto);
  defGlobal("DOMRectList", DOMRectListCtor);
  fixHasInstance(DOMRectListCtor);
  (function () {
    var found = findDescriptor(ElementProto,
                               "getBoundingClientRect");
    if (found && typeof found.desc.value === "function") {
      var original = found.desc.value;
      defMethod(found.proto, "getBoundingClientRect",
        function () {
          return rectFromPlain(original.apply(this, arguments));
        }, 0);
    }
    var foundRects = findDescriptor(ElementProto,
                                    "getClientRects");
    if (foundRects &&
        typeof foundRects.desc.value === "function") {
      var originalRects = foundRects.desc.value;
      defMethod(foundRects.proto, "getClientRects",
        function () {
          var self = this;
          return makeListProxy(DOMRectListProto, function () {
            var list = originalRects.call(self) || [];
            var out = [];
            for (var i = 0; i < list.length; i++) {
              out.push(rectFromPlain(list[i]));
            }
            return out;
          });
        }, 0);
    }
  })();

  // ---------- CSSStyleDeclaration ----------
  // Declaration text parsing/serialisation shared by inline
  // style, computed style and CSSStyleRule.style. Native
  // layers store the host style text split on ';' (first
  // duplicate wins, !important left in the value, custom
  // property names lowercased); this layer normalises to
  // CSSOM: last duplicate wins at its own position,
  // priority split out of the value, custom names keep
  // their case, bogus declarations dropped.
  function splitTopLevel(text, separator) {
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
      else if (ch === "(" || ch === "[" || ch === "{") depth++;
      else if (ch === ")" || ch === "]" || ch === "}") {
        if (depth > 0) depth--;
      } else if (ch === separator && depth === 0) {
        parts.push(text.slice(start, i));
        start = i + 1;
      }
    }
    parts.push(text.slice(start));
    return parts;
  }
  function parseDecls(css) {
    var decls = [];
    splitTopLevel(String(css || ""), ";")
      .forEach(function (decl) {
        var colon = -1;
        var depth = 0;
        var quote = "";
        for (var i = 0; i < decl.length; i++) {
          var ch = decl[i];
          if (quote) {
            if (ch === "\\") i++;
            else if (ch === quote) quote = "";
            continue;
          }
          if (ch === '"' || ch === "'") quote = ch;
          else if (ch === "(" || ch === "[") depth++;
          else if (ch === ")" || ch === "]") {
            if (depth > 0) depth--;
          } else if (ch === ":" && depth === 0) {
            colon = i;
            break;
          }
        }
        if (colon < 0) return;
        var rawName = decl.slice(0, colon).trim();
        var value = decl.slice(colon + 1).trim();
        if (!rawName || !value) return;
        var custom = rawName.indexOf("--") === 0;
        var name = custom ? rawName : rawName.toLowerCase();
        if (custom) {
          if (!/^--[^\s:;{}()]+$/.test(name)) return;
        } else if (!/^-?[a-z_][a-z0-9_-]*$/.test(name)) {
          return;
        }
        var important = false;
        var m = /!\s*important\s*$/i.exec(value);
        if (m) {
          important = true;
          value = value.slice(0, m.index).trim();
          if (!value) return;
        }
        decls = decls.filter(function (d) {
          return d.name !== name;
        });
        decls.push({ name: name, value: value,
                     important: important });
      });
    return decls;
  }
  function serializeDecls(decls) {
    return decls.map(function (d) {
      return d.name + ": " + d.value +
        (d.important ? " !important" : "") + ";";
    }).join(" ");
  }
  function declName(name) {
    var text = domString(name).trim();
    return text.indexOf("--") === 0
      ? text : text.toLowerCase();
  }
  function camelToKebab(prop) {
    if (prop === "cssFloat") return "float";
    var out = "";
    for (var i = 0; i < prop.length; i++) {
      var ch = prop[i];
      if (ch >= "A" && ch <= "Z") {
        out += "-" + ch.toLowerCase();
      } else {
        out += ch;
      }
    }
    return out;
  }
  function kebabToCamel(name) {
    var out = "";
    var upper = false;
    for (var i = 0; i < name.length; i++) {
      var ch = name[i];
      if (ch === "-") upper = true;
      else if (upper) {
        out += ch.toUpperCase();
        upper = false;
      } else {
        out += ch;
      }
    }
    return out;
  }

  var styleSlots = new WeakMap();
  // Adopt the native style prototype when one is reachable
  // through a probe element (tok-js installs the ctor; the
  // QuickJS registry prototype has no global ctor), so
  // native identity (styleHandles / domkey) keeps working.
  var StyleProto = null;
  if (typeof G.CSSStyleDeclaration === "function" &&
      G.CSSStyleDeclaration.prototype) {
    StyleProto = G.CSSStyleDeclaration.prototype;
  }
  function styleSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? styleSlots.get(self) : undefined;
    if (!slot) {
      throw brandError("CSSStyleDeclaration", member);
    }
    return slot;
  }
  function nativeCssText(slot) {
    return slot.nativeOps.getCssText.call(slot.native);
  }
  function setNativeCssText(slot, text) {
    slot.nativeOps.setCssText.call(slot.native, text);
  }
  function styleDecls(slot) {
    if (slot.computed) {
      return slot.computed.names.map(function (name) {
        return { name: name,
                 value: slot.computed.value(name),
                 important: false };
      }).filter(function (d) { return d.value !== ""; });
    }
    if (slot.rule) return slot.rule.decls();
    return parseDecls(nativeCssText(slot));
  }
  function writeStyleDecls(slot, decls) {
    if (slot.rule) {
      slot.rule.write(decls);
      return;
    }
    setNativeCssText(slot, serializeDecls(decls));
  }
  function styleSetProperty(slot, rawName, rawValue,
                            rawPriority) {
    if (slot.computed) return; // readonly declaration
    var name = declName(rawName);
    var value = domString(rawValue).trim();
    var priority = rawPriority === undefined
      ? "" : domString(rawPriority).trim().toLowerCase();
    if (priority !== "" && priority !== "important") return;
    var important = priority === "important";
    var m = /!\s*important\s*$/i.exec(value);
    if (m) {
      important = true;
      value = value.slice(0, m.index).trim();
    }
    if (!name) return;
    if (value === "") {
      writeStyleDecls(slot, styleDecls(slot).filter(
        function (d) { return d.name !== name; }));
      return;
    }
    if (name.indexOf("--") === 0 || slot.rule) {
      var decls = styleDecls(slot).filter(function (d) {
        return d.name !== name;
      });
      decls.push({ name: name, value: value,
                   important: important });
      writeStyleDecls(slot, decls);
      return;
    }
    // Inline: let the native layer grammar-check the value
    // (an invalid value for a grammar-checked property is
    // silently ignored, CSSOM), then normalise priority
    // into the serialised text.
    var before = styleDecls(slot);
    slot.nativeOps.setProperty.call(slot.native, name, value);
    var after = parseDecls(nativeCssText(slot));
    var found = null;
    after.forEach(function (d) {
      if (d.name === name) found = d;
    });
    if (!found) return; // grammar-rejected, nothing stored
    var wasPresent = before.some(function (d) {
      return d.name === name;
    });
    if (!wasPresent && found.value !== value &&
        found.value.toLowerCase() !== value.toLowerCase()) {
      // Native stored something else entirely; keep it.
    }
    found.important = important;
    setNativeCssText(slot, serializeDecls(after));
  }
  function installStyleProto(proto) {
    defAccessor(proto, "cssText",
      function () {
        return serializeDecls(
          styleDecls(styleSlot(this, "cssText")));
      },
      function (v) {
        var slot = styleSlot(this, "cssText");
        if (slot.computed) return;
        writeStyleDecls(slot, parseDecls(domString(v)));
      });
    defGetter(proto, "length", function () {
      return styleDecls(styleSlot(this, "length")).length;
    });
    defGetter(proto, "parentRule", function () {
      var slot = styleSlot(this, "parentRule");
      return slot.rule ? slot.rule.rule : null;
    });
    defMethod(proto, "item", function (index) {
      var decls = styleDecls(styleSlot(this, "item"));
      var i = Number(index) >>> 0;
      return i < decls.length ? decls[i].name : "";
    }, 1);
    defMethod(proto, "getPropertyValue", function (name) {
      var slot = styleSlot(this, "getPropertyValue");
      var prop = declName(name);
      if (slot.computed) return slot.computed.value(prop);
      var found = "";
      styleDecls(slot).forEach(function (d) {
        if (d.name === prop) found = d.value;
      });
      return found;
    }, 1);
    defMethod(proto, "getPropertyPriority", function (name) {
      var slot = styleSlot(this, "getPropertyPriority");
      var prop = declName(name);
      var found = "";
      styleDecls(slot).forEach(function (d) {
        if (d.name === prop && d.important) {
          found = "important";
        }
      });
      return found;
    }, 1);
    defMethod(proto, "setProperty",
      function (name, value, priority) {
        if (arguments.length < 2) {
          throw new TypeError("CSSStyleDeclaration." +
            "setProperty: 2 arguments required");
        }
        styleSetProperty(styleSlot(this, "setProperty"),
                         name, value, priority);
      }, 2);
    defMethod(proto, "removeProperty", function (name) {
      var slot = styleSlot(this, "removeProperty");
      if (slot.computed) return "";
      var prop = declName(name);
      var old = "";
      var decls = styleDecls(slot).filter(function (d) {
        if (d.name === prop) {
          old = d.value;
          return false;
        }
        return true;
      });
      writeStyleDecls(slot, decls);
      return old;
    }, 1);
  }
  function makeStyleProxy(slot) {
    var target = Object.create(StyleProto);
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (typeof prop === "string") {
          if (isIndex(prop)) {
            var decls = styleDecls(slot);
            var idx = Number(prop);
            return idx < decls.length
              ? decls[idx].name : undefined;
          }
          if (prop in t) return Reflect.get(t, prop, receiver);
          if (prop.indexOf("--") === 0) {
            var custom = "";
            styleDecls(slot).forEach(function (d) {
              if (d.name === prop) custom = d.value;
            });
            return custom;
          }
          var kebab = camelToKebab(prop);
          var known = slot.computed
            ? slot.computed.names.indexOf(kebab) >= 0 ||
              (slot.element &&
               prop in slot.element.style)
            : slot.rule
              ? styleDecls(slot).some(function (d) {
                  return d.name === kebab;
                }) || /^[a-z][a-zA-Z]*$/.test(prop)
              : prop in slot.native;
          if (known) {
            if (slot.computed) {
              return slot.computed.value(kebab);
            }
            var found = "";
            styleDecls(slot).forEach(function (d) {
              if (d.name === kebab) found = d.value;
            });
            return found;
          }
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value, receiver) {
        if (typeof prop === "string" && !(prop in t)) {
          if (slot.computed) return true; // readonly
          if (prop.indexOf("--") === 0) {
            styleSetProperty(slot, prop, value);
            return true;
          }
          var known = slot.rule
            ? /^[a-z][a-zA-Z-]*$/.test(prop)
            : prop in slot.native;
          if (known) {
            styleSetProperty(slot, camelToKebab(prop), value);
            return true;
          }
        }
        if (typeof prop === "string" && prop in t &&
            slot.computed && prop !== "cssText") {
          return true;
        }
        return Reflect.set(t, prop, value, receiver);
      },
      deleteProperty: function (t, prop) {
        if (typeof prop === "string" && !(prop in t)) {
          if (slot.computed) return true;
          var known = prop.indexOf("--") === 0 ||
            (slot.rule ? /^[a-z][a-zA-Z-]*$/.test(prop)
                       : prop in slot.native);
          if (known) {
            var name = prop.indexOf("--") === 0
              ? prop : camelToKebab(prop);
            writeStyleDecls(slot, styleDecls(slot).filter(
              function (d) { return d.name !== name; }));
            return true;
          }
        }
        return Reflect.deleteProperty(t, prop);
      },
      has: function (t, prop) {
        if (typeof prop === "string") {
          if (isIndex(prop)) {
            return Number(prop) < styleDecls(slot).length;
          }
          if (prop.indexOf("--") === 0) return true;
          if (!slot.computed && !slot.rule &&
              prop in slot.native) {
            return true;
          }
          if (slot.computed &&
              slot.computed.names.indexOf(
                camelToKebab(prop)) >= 0) {
            return true;
          }
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = styleDecls(slot).map(function (_d, i) {
          return String(i);
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var decls = styleDecls(slot);
          var idx = Number(prop);
          if (idx < decls.length) {
            return { value: decls[idx].name,
                     writable: false, enumerable: true,
                     configurable: true };
          }
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    styleSlots.set(proxy, slot);
    styleSlots.set(target, slot);
    if (slot.native) styleSlots.set(slot.native, slot);
    return proxy;
  }
  var styleCache = new WeakMap();
  var computedCache = new WeakMap();
  (function () {
    var found = findDescriptor(ElementProto, "style");
    if (!found || !found.desc.get) return;
    var originalGet = found.desc.get;
    // Probe the native prototype through a detached element
    // when no ctor global exists yet (QuickJS).
    var probeStyle = null;
    try {
      var probe = G.document.createElement("div");
      probeStyle = originalGet.call(probe);
      if (!StyleProto) {
        StyleProto = Object.getPrototypeOf(probeStyle);
      }
    } catch (e) { /* fall through */ }
    if (!StyleProto ||
        StyleProto === Object.prototype) {
      StyleProto = Object.create(Object.prototype);
    }
    // Capture the native cssText/setProperty operations
    // before the family prototype members replace them
    // (calling them through the prototype would recurse).
    var cssTextDesc = (probeStyle &&
        Object.getOwnPropertyDescriptor(probeStyle,
                                      "cssText")) ||
      (function () {
        var found = findDescriptor(StyleProto, "cssText");
        return found ? found.desc : null;
      })();
    var nativeStyleOps = {
      getCssText: cssTextDesc && cssTextDesc.get,
      setCssText: cssTextDesc && cssTextDesc.set,
      setProperty: probeStyle
        ? probeStyle.setProperty : StyleProto.setProperty
    };
    installStyleProto(StyleProto);
    var StyleCtor = illegalCtor("CSSStyleDeclaration",
                                StyleProto);
    defGlobal("CSSStyleDeclaration", StyleCtor);
    fixHasInstance(StyleCtor);
    Object.defineProperty(found.proto, "style", {
      configurable: true, enumerable: true,
      get: function () {
        var cached = styleCache.get(this);
        if (cached) return cached;
        var native = originalGet.call(this);
        if (!nativeStyleOps.getCssText && native) {
          // Install-time probe can fail before the host
          // document attaches (QuickJS): capture the
          // native operations from the first real style.
          var foundDesc = findDescriptor(
            Object.getPrototypeOf(native), "cssText");
          if (foundDesc) {
            nativeStyleOps.getCssText = foundDesc.desc.get;
            nativeStyleOps.setCssText = foundDesc.desc.set;
          }
          if (!nativeStyleOps.setProperty) {
            nativeStyleOps.setProperty =
              native.setProperty;
          }
        }
        var proxy = makeStyleProxy({
          native: native, element: this,
          computed: null, rule: null,
          nativeOps: nativeStyleOps
        });
        styleCache.set(this, proxy);
        return proxy;
      }
    });
    // getComputedStyle: readonly CSSStyleDeclaration over
    // the native snapshot key set with live values.
    var originalGCS = G.getComputedStyle;
    if (typeof originalGCS === "function") {
      var gcs = function getComputedStyle(el, pseudo) {
        var cached = (el && typeof el === "object")
          ? computedCache.get(el) : undefined;
        if (cached && !pseudo) return cached;
        var snapshot = originalGCS.call(G, el, pseudo);
        var names = Object.keys(snapshot).filter(
          function (key) {
            return key !== "getPropertyValue" &&
              key === key.toLowerCase();
          });
        var slot = {
          native: null, element: el, rule: null,
          computed: {
            names: names,
            value: function (name) {
              var v = snapshot.getPropertyValue(name);
              return v === null || v === undefined
                ? "" : String(v);
            }
          }
        };
        var proxy = makeStyleProxy(slot);
        if (!pseudo && el && typeof el === "object") {
          computedCache.set(el, proxy);
        }
        return proxy;
      };
      Object.defineProperty(gcs, "length", { value: 1 });
      Object.defineProperty(G, "getComputedStyle", {
        value: gcs, writable: true, configurable: true,
        enumerable: true
      });
    }
  })();

  // ---------- DOMTokenList ----------
  var tokenSlots = new WeakMap();
  function tokenSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? tokenSlots.get(self) : undefined;
    if (!slot) throw brandError("DOMTokenList", member);
    return slot;
  }
  function tokensOf(slot) {
    var value = slot.element.getAttribute(slot.attr) || "";
    return value.split(/\s+/).filter(function (t) {
      return t !== "";
    });
  }
  function writeTokens(slot, tokens) {
    slot.element.setAttribute(slot.attr, tokens.join(" "));
  }
  function validateToken(token) {
    if (token === "") {
      throw domError("SyntaxError", "the token is empty");
    }
    if (/\s/.test(token)) {
      throw domError("InvalidCharacterError",
        "the token contains whitespace");
    }
  }
  var TokenListProto = (typeof G.DOMTokenList === "function" &&
      G.DOMTokenList.prototype)
    ? G.DOMTokenList.prototype
    : Object.create(Object.prototype);
  (function () {
    defGetter(TokenListProto, "length", function () {
      return tokensOf(tokenSlot(this, "length")).length;
    });
    defAccessor(TokenListProto, "value",
      function () {
        var slot = tokenSlot(this, "value");
        return slot.element.getAttribute(slot.attr) || "";
      },
      function (v) {
        var slot = tokenSlot(this, "value");
        slot.element.setAttribute(slot.attr, domString(v));
      });
    defMethod(TokenListProto, "item", function (index) {
      var list = tokensOf(tokenSlot(this, "item"));
      var i = Number(index) >>> 0;
      return i < list.length ? list[i] : null;
    }, 1);
    defMethod(TokenListProto, "contains", function (token) {
      var slot = tokenSlot(this, "contains");
      var text = domString(token);
      validateToken(text);
      return tokensOf(slot).indexOf(text) >= 0;
    }, 1);
    defMethod(TokenListProto, "add", function () {
      var slot = tokenSlot(this, "add");
      var tokens = [];
      for (var i = 0; i < arguments.length; i++) {
        tokens.push(domString(arguments[i]));
      }
      tokens.forEach(validateToken);
      var list = tokensOf(slot);
      tokens.forEach(function (t) {
        if (list.indexOf(t) < 0) list.push(t);
      });
      writeTokens(slot, list);
    }, 0);
    defMethod(TokenListProto, "remove", function () {
      var slot = tokenSlot(this, "remove");
      var tokens = [];
      for (var i = 0; i < arguments.length; i++) {
        tokens.push(domString(arguments[i]));
      }
      tokens.forEach(validateToken);
      writeTokens(slot, tokensOf(slot).filter(function (t) {
        return tokens.indexOf(t) < 0;
      }));
    }, 0);
    defMethod(TokenListProto, "toggle",
      function (token, force) {
        var slot = tokenSlot(this, "toggle");
        var text = domString(token);
        validateToken(text);
        var list = tokensOf(slot);
        var present = list.indexOf(text) >= 0;
        var want = force === undefined ? !present : !!force;
        if (want && !present) list.push(text);
        if (!want && present) {
          list = list.filter(function (t) {
            return t !== text;
          });
        }
        writeTokens(slot, list);
        return want;
      }, 1);
    defMethod(TokenListProto, "replace",
      function (oldToken, newToken) {
        var slot = tokenSlot(this, "replace");
        var oldText = domString(oldToken);
        var newText = domString(newToken);
        validateToken(oldText);
        validateToken(newText);
        var list = tokensOf(slot);
        var at = list.indexOf(oldText);
        if (at < 0) return false;
        if (list.indexOf(newText) >= 0 &&
            newText !== oldText) {
          list.splice(at, 1);
        } else {
          list[at] = newText;
        }
        writeTokens(slot, list);
        return true;
      }, 2);
    defMethod(TokenListProto, "supports", function (token) {
      var slot = tokenSlot(this, "supports");
      var text = domString(token);
      validateToken(text);
      if (!slot.supported) {
        throw new TypeError("Failed to execute 'supports' " +
          "on 'DOMTokenList': DOMTokenList has no " +
          "supported tokens.");
      }
      return slot.supported.indexOf(
        text.toLowerCase()) >= 0;
    }, 1);
    defMethod(TokenListProto, "forEach",
      function (callback, thisArg) {
        var slot = tokenSlot(this, "forEach");
        if (typeof callback !== "function") {
          throw new TypeError("DOMTokenList.forEach: " +
            "callback is not a function");
        }
        var list = tokensOf(slot);
        for (var i = 0; i < list.length; i++) {
          callback.call(thisArg, list[i], i, this);
        }
      }, 1);
    ["entries", "keys", "values"].forEach(function (kind) {
      defMethod(TokenListProto, kind, function () {
        return makeIterator(
          tokensOf(tokenSlot(this, kind)), kind);
      }, 0);
    });
    Object.defineProperty(TokenListProto, Symbol.iterator, {
      value: TokenListProto.values, writable: true,
      configurable: true
    });
    defMethod(TokenListProto, "toString", function () {
      var slot = tokenSlot(this, "toString");
      return slot.element.getAttribute(slot.attr) || "";
    }, 0);
  })();
  var TokenListCtor = illegalCtor("DOMTokenList",
                                  TokenListProto);
  defGlobal("DOMTokenList", TokenListCtor);
  fixHasInstance(TokenListCtor);
  function makeTokenList(element, attr, supported) {
    var slot = { element: element, attr: attr,
                 supported: supported || null };
    var target = Object.create(TokenListProto);
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = tokensOf(slot);
          var idx = Number(prop);
          return idx < list.length ? list[idx] : undefined;
        }
        return Reflect.get(t, prop, receiver);
      },
      has: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          return Number(prop) < tokensOf(slot).length;
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = tokensOf(slot).map(function (_v, i) {
          return String(i);
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = tokensOf(slot);
          var idx = Number(prop);
          if (idx < list.length) {
            return { value: list[idx], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    tokenSlots.set(proxy, slot);
    tokenSlots.set(target, slot);
    return proxy;
  }
  (function () {
    var caches = { class: new WeakMap(), rel: new WeakMap() };
    function tokenListGetter(attr, supported) {
      return function () {
        var cache = caches[attr];
        var cached = cache.get(this);
        if (cached) return cached;
        var list = makeTokenList(this, attr, supported);
        cache.set(this, list);
        return list;
      };
    }
    var found = findDescriptor(ElementProto, "classList");
    if (found) {
      Object.defineProperty(found.proto, "classList", {
        configurable: true, enumerable: true,
        get: tokenListGetter("class", null)
      });
    }
    var REL_SUPPORTED = [
      "alternate", "author", "bookmark", "canonical",
      "dns-prefetch", "external", "help", "icon", "license",
      "manifest", "me", "modulepreload", "next", "nofollow",
      "noopener", "noreferrer", "opener", "pingback",
      "preconnect", "prefetch", "preload", "prerender",
      "prev", "search", "stylesheet", "tag", "ugc",
      "sponsored"
    ];
    ["HTMLAnchorElement", "HTMLAreaElement",
     "HTMLLinkElement"].forEach(function (name) {
      var ctor = G[name];
      if (typeof ctor !== "function" || !ctor.prototype) {
        return;
      }
      Object.defineProperty(ctor.prototype, "relList", {
        configurable: true, enumerable: true,
        get: tokenListGetter("rel", REL_SUPPORTED)
      });
    });
  })();

  // ---------- Storage ----------
  var storageSlots = new WeakMap();
  function storageSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? storageSlots.get(self) : undefined;
    if (!slot) throw brandError("Storage", member);
    return slot;
  }
  var StorageProto = (typeof G.Storage === "function" &&
      G.Storage.prototype &&
      G.localStorage &&
      G.localStorage instanceof G.Storage)
    ? G.Storage.prototype
    : Object.create(Object.prototype);
  // Snapshot native operations before prototype members
  // replace them (delegating through the prototype would
  // recurse).
  var nativeStorageOps = {};
  [["localStorage", "local"],
   ["sessionStorage", "session"]].forEach(function (pair) {
    var native = G[pair[0]];
    if (!native) return;
    // tok-js storage is a named-access Proxy: reading an
    // own descriptor for "length" would hit the backend
    // (and throw on an opaque origin), so take the
    // prototype getter there; QuickJS carries it as an
    // own accessor.
    var shaped =
      Object.getPrototypeOf(native) === StorageProto;
    var lengthDesc = shaped
      ? findDescriptor(StorageProto, "length") : null;
    var ownLength = shaped ? null
      : Object.getOwnPropertyDescriptor(native, "length");
    nativeStorageOps[pair[1]] = {
      getItem: native.getItem, setItem: native.setItem,
      removeItem: native.removeItem, clear: native.clear,
      key: native.key,
      getLength: ownLength && ownLength.get
        ? ownLength.get
        : lengthDesc && lengthDesc.desc.get
    };
  });
  (function () {
    defGetter(StorageProto, "length", function () {
      var slot = storageSlot(this, "length");
      var length = 0;
      try {
        length = slot.getLength
          ? slot.getLength.call(slot.native) : 0;
      } catch (e) {
        if (!e || e.name !== "SecurityError") throw e;
      }
      return length;
    });
    defMethod(StorageProto, "getItem", function (name) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Storage.getItem: 1 argument required");
      }
      return storageSlot(this, "getItem")
        .getItem(domString(name));
    }, 1);
    defMethod(StorageProto, "setItem",
      function (name, value) {
        if (arguments.length < 2) {
          throw new TypeError(
            "Storage.setItem: 2 arguments required");
        }
        storageSlot(this, "setItem")
          .setItem(domString(name), domString(value));
      }, 2);
    defMethod(StorageProto, "removeItem", function (name) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Storage.removeItem: 1 argument required");
      }
      storageSlot(this, "removeItem")
        .removeItem(domString(name));
    }, 1);
    defMethod(StorageProto, "clear", function () {
      storageSlot(this, "clear").clear();
    }, 0);
    defMethod(StorageProto, "key", function (index) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Storage.key: 1 argument required");
      }
      var slot = storageSlot(this, "key");
      var i = Number(index) >>> 0;
      var length = slot.getLength
        ? slot.getLength.call(slot.native) : 0;
      if (i >= length) return null;
      return slot.key(i);
    }, 1);
  })();
  var StorageCtor = illegalCtor("Storage", StorageProto);
  defGlobal("Storage", StorageCtor);
  fixHasInstance(StorageCtor);
  function adoptStorage(native, kind) {
    if (!native || typeof native !== "object") return native;
    var existing = storageSlots.get(native);
    if (existing) return existing.proxy;
    // Capture the native operations before prototype
    // members shadow the instance's own (QuickJS) ones.
    var ops = nativeStorageOps[kind] || {};
    var slot = {
      native: native, kind: kind, proxy: null,
      getLength: ops.getLength || null,
      getItem: function (n) {
        return ops.getItem.call(native, n);
      },
      setItem: function (n, v) {
        ops.setItem.call(native, n, v);
      },
      removeItem: function (n) {
        ops.removeItem.call(native, n);
      },
      clear: function () { ops.clear.call(native); },
      key: function (i) { return ops.key.call(native, i); }
    };
    // Wrap both engines: tok-js storage is a Proxy whose
    // get trap reads t[prop], so the prototype length
    // getter runs with this === the hidden target, which
    // no slot can be keyed on; the family proxy answers
    // length itself. QuickJS instances get the prototype
    // adopted and their own methods deleted first.
    var alreadyShaped =
      Object.getPrototypeOf(native) === StorageProto;
    if (!alreadyShaped) {
      try {
        Object.setPrototypeOf(native, StorageProto);
      } catch (e) { /* ignore */ }
      ["length", "getItem", "setItem", "removeItem",
       "clear", "key"].forEach(function (name) {
        try { delete native[name]; } catch (e) {}
      });
    }
    var proxy = new Proxy(native, {
      get: function (t, prop, receiver) {
        if (prop === "length") {
          // Opaque origin: length reads 0 (house shape,
          // both engines); other ops throw SecurityError.
          var length = 0;
          try {
            length = slot.getLength
              ? slot.getLength.call(native) : 0;
          } catch (e) {
            if (!e || e.name !== "SecurityError") throw e;
          }
          return length;
        }
        if (typeof prop === "string" && !(prop in t)) {
          var value = slot.getItem(prop);
          return value === null ? undefined : value;
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value, receiver) {
        if (typeof prop === "string" && !(prop in t)) {
          slot.setItem(prop, domString(value));
          return true;
        }
        return Reflect.set(t, prop, value, receiver);
      },
      deleteProperty: function (t, prop) {
        if (typeof prop === "string" && !(prop in t)) {
          slot.removeItem(prop);
          return true;
        }
        return Reflect.deleteProperty(t, prop);
      },
      has: function (t, prop) {
        if (prop in t) return true;
        if (typeof prop !== "string") return false;
        return slot.getItem(prop) !== null;
      },
      ownKeys: function (t) {
        var keys = [];
        var length = 0;
        try {
          length = slot.getLength
            ? slot.getLength.call(native) : 0;
        } catch (e) {}
        for (var i = 0; i < length; i++) {
          var k = slot.key(i);
          if (k !== null && k !== undefined) keys.push(k);
        }
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        var desc = Reflect.getOwnPropertyDescriptor(t, prop);
        if (desc) return desc;
        if (typeof prop !== "string") return undefined;
        var value = slot.getItem(prop);
        if (value === null || value === undefined) {
          return undefined;
        }
        return { value: value, writable: true,
                 enumerable: true, configurable: true };
      }
    });
    slot.proxy = proxy;
    storageSlots.set(proxy, slot);
    storageSlots.set(native, slot);
    return proxy;
  }
  [["localStorage", "local"],
   ["sessionStorage", "session"]].forEach(function (pair) {
    var native = G[pair[0]];
    if (!native) return;
    var adopted = adoptStorage(native, pair[1]);
    if (adopted !== native) {
      Object.defineProperty(G, pair[0], {
        value: adopted, writable: true, configurable: true,
        enumerable: true
      });
    }
  });
  // navigator.storage (StorageManager): estimate over the
  // two buckets this realm can see; quota is the backend's
  // 5 MiB per bucket. Persisted storage is not granted.
  var StorageManagerProto = Object.create(Object.prototype);
  var StorageManagerCtor =
    illegalCtor("StorageManager", StorageManagerProto);
  defGlobal("StorageManager", StorageManagerCtor);
  var storageManagerSlots = new WeakMap();
  function storageManagerSlot(self, member) {
    if (!self || !storageManagerSlots.get(self)) {
      throw brandError("StorageManager", member);
    }
  }
  defMethod(StorageManagerProto, "estimate", function () {
    storageManagerSlot(this, "estimate");
    var usage = 0;
    [G.localStorage, G.sessionStorage].forEach(
      function (store) {
        if (!store) return;
        try {
          for (var i = 0; i < store.length; i++) {
            var k = store.key(i);
            var v = k === null ? "" : store.getItem(k);
            usage += ((k || "").length +
                      (v || "").length) * 2;
          }
        } catch (e) { /* opaque origin: usage unknown */ }
      });
    return Promise.resolve({
      usage: usage, quota: 5 * 1024 * 1024
    });
  }, 0);
  defMethod(StorageManagerProto, "persisted", function () {
    storageManagerSlot(this, "persisted");
    return Promise.resolve(false);
  }, 0);
  defMethod(StorageManagerProto, "persist", function () {
    storageManagerSlot(this, "persist");
    return Promise.resolve(false);
  }, 0);
  (function () {
    if (typeof G.Navigator !== "function" ||
        !G.Navigator.prototype) {
      return;
    }
    var manager = Object.create(StorageManagerProto);
    storageManagerSlots.set(manager, true);
    Object.defineProperty(G.Navigator.prototype, "storage", {
      configurable: true, enumerable: true,
      get: function () { return manager; }
    });
  })();

  // ---------- observer entries ----------
  function entryInterface(name, fields) {
    var proto = Object.create(Object.prototype);
    var slots = new WeakMap();
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        var slot = slots.get(this);
        if (!slot) throw brandError(name, field);
        return slot[field];
      });
    });
    var ctor = illegalCtor(name, proto);
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, values);
        return obj;
      }
    };
  }
  var MutationRecordIface = entryInterface("MutationRecord", [
    "type", "target", "addedNodes", "removedNodes",
    "previousSibling", "nextSibling", "attributeName",
    "attributeNamespace", "oldValue"
  ]);
  var IntersectionEntryIface = entryInterface(
    "IntersectionObserverEntry", [
      "target", "time", "rootBounds", "boundingClientRect",
      "intersectionRect", "intersectionRatio",
      "isIntersecting"
    ]);
  var ResizeEntryIface = entryInterface(
    "ResizeObserverEntry", [
      "target", "contentRect", "borderBoxSize",
      "contentBoxSize", "devicePixelContentBoxSize"
    ]);
  var ResizeSizeIface = entryInterface("ResizeObserverSize", [
    "inlineSize", "blockSize"
  ]);
  function nodeListFrom(nodes) {
    var list = (nodes || []).slice();
    if (typeof G.NodeList === "function" &&
        G.NodeList.prototype) {
      try {
        Object.setPrototypeOf(list, G.NodeList.prototype);
      } catch (e) { /* ignore */ }
    }
    // NodeList prototype methods brand-check dom_core's
    // collection slot; shadow them with array-backed ones.
    var shadow = {
      item: function (index) {
        var i = Number(index) >>> 0;
        return i < list.length ? list[i] : null;
      },
      forEach: function (callback, thisArg) {
        if (typeof callback !== "function") {
          throw new TypeError(
            "NodeList.forEach: callback is not a function");
        }
        for (var i = 0; i < list.length; i++) {
          callback.call(thisArg, list[i], i, list);
        }
      },
      entries: function () {
        return makeIterator(list, "entries");
      },
      keys: function () { return makeIterator(list, "keys"); },
      values: function () {
        return makeIterator(list, "values");
      }
    };
    Object.keys(shadow).forEach(function (name) {
      Object.defineProperty(list, name, {
        value: shadow[name], writable: true,
        configurable: true
      });
    });
    Object.defineProperty(list, Symbol.iterator, {
      value: shadow.values, writable: true,
      configurable: true
    });
    return list;
  }
  function toMutationRecord(rec) {
    if (rec instanceof MutationRecordIface.ctor) return rec;
    return MutationRecordIface.make({
      type: rec.type,
      target: rec.target,
      addedNodes: nodeListFrom(rec.addedNodes),
      removedNodes: nodeListFrom(rec.removedNodes),
      previousSibling: rec.previousSibling || null,
      nextSibling: rec.nextSibling || null,
      attributeName: rec.attributeName === undefined
        ? null : rec.attributeName,
      attributeNamespace:
        rec.attributeNamespace === undefined
          ? null : rec.attributeNamespace,
      oldValue: rec.oldValue === undefined
        ? null : rec.oldValue
    });
  }
  function toResizeEntry(entry) {
    if (entry instanceof ResizeEntryIface.ctor) return entry;
    function sizes(list) {
      return Object.freeze((list || []).map(function (s) {
        return ResizeSizeIface.make({
          inlineSize: s.inlineSize, blockSize: s.blockSize
        });
      }));
    }
    return ResizeEntryIface.make({
      target: entry.target,
      contentRect: rectFromPlain(entry.contentRect) &&
        makeRectReadOnly(entry.contentRect.x,
          entry.contentRect.y, entry.contentRect.width,
          entry.contentRect.height),
      borderBoxSize: sizes(entry.borderBoxSize),
      contentBoxSize: sizes(entry.contentBoxSize),
      devicePixelContentBoxSize:
        sizes(entry.devicePixelContentBoxSize)
    });
  }
  function toIntersectionEntry(entry) {
    if (entry instanceof IntersectionEntryIface.ctor) {
      return entry;
    }
    function rect(r) {
      return r ? makeRectReadOnly(r.x, r.y, r.width,
                                  r.height)
               : null;
    }
    return IntersectionEntryIface.make({
      target: entry.target,
      time: entry.time,
      rootBounds: rect(entry.rootBounds),
      boundingClientRect: rect(entry.boundingClientRect),
      intersectionRect: rect(entry.intersectionRect),
      intersectionRatio: entry.intersectionRatio,
      isIntersecting: !!entry.isIntersecting
    });
  }

  // ---------- observers ----------
  // Wrap the native constructors: the callback is
  // intercepted so entries arrive as interface instances
  // and `this` is the observer (the native layers called
  // back with this === window); options are validated here
  // so error names/messages match in both engines.
  function wrapObserver(name, convert, validate) {
    var Native = G[name];
    if (typeof Native !== "function") return null;
    var proto = Native.prototype;
    var slots = new WeakMap();
    var nativeObserve = proto.observe;
    var nativeDisconnect = proto.disconnect;
    var nativeTakeRecords = proto.takeRecords;
    var nativeUnobserve = proto.unobserve;
    function slotOf(self, member) {
      var slot = (self && typeof self === "object")
        ? slots.get(self) : undefined;
      if (!slot) throw brandError(name, member);
      return slot;
    }
    var ctor = function (callback, options) {
      requireNew(this, ctor, name);
      if (typeof callback !== "function") {
        throw new TypeError(name +
          ": callback is not a function");
      }
      var checked = validate ? validate(options) : {};
      var instance = null;
      var wrapped = function (entries, _observer) {
        return callback.call(instance,
          entries.map(convert), instance);
      };
      instance = new Native(wrapped, options);
      try {
        Object.setPrototypeOf(instance,
                              Object.getPrototypeOf(this));
      } catch (e) { /* ignore */ }
      slots.set(instance, { options: checked });
      // tok-js subclassing keeps `this` instead of the
      // returned instance; register the slot there too.
      if (this && typeof this === "object") {
        slots.set(this, { options: checked });
        // The native registry id lives on the returned
        // instance; without copying it, observe() on the
        // subclass `this` passes slotOf then dies in the
        // native layer ("called on an object that is not
        // a …Observer", dom_prelude observerIdOf). Copy
        // it so both objects address the same registry
        // entry (DDG observer queue, 2026-12-19).
        if (this !== instance &&
            typeof instance.__pluto_id === "number" &&
            typeof this.__pluto_id !== "number") {
          try {
            Object.defineProperty(this, "__pluto_id",
              { value: instance.__pluto_id });
          } catch (e) { /* frozen this: leave it */ }
        }
      }
      return instance;
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    // Preserve native statics/helpers hung off the ctor
    // (QuickJS __pluto_* host functions resolve through the
    // global constructor name in prototype methods).
    // Walk the ctor prototype chain, not just own props:
    // api178.js runs first and its IntersectionObserver
    // Wrapped inherits __pluto_observe/__pluto_new from
    // OrigIO via Object.setPrototypeOf, so an own-only
    // copy dropped them and the native observe (which
    // resolves helpers through the global ctor) died
    // "not a function" on DuckDuckGo in both engines
    // (live probe 2026-12-22). First definition wins.
    var seen = {};
    for (var link = Native;
         link && link !== Function.prototype;
         link = Object.getPrototypeOf(link)) {
      Object.getOwnPropertyNames(link).forEach(
        function (key) {
          if (key === "prototype" || key === "name" ||
              key === "length" || seen[key]) {
            return;
          }
          seen[key] = true;
          try {
            Object.defineProperty(ctor, key,
              Object.getOwnPropertyDescriptor(link, key));
          } catch (e) { /* ignore */ }
        });
    }
    defGlobal(name, ctor);
    // Guarantee the spec prototype surface even when a
    // native layer omits a member: previously a missing
    // native method left `instance.observe` undefined, so
    // page code died with "observe is not a function"
    // (DuckDuckGo flaky runs, painting queue 2026-12-19)
    // instead of observing nothing. The fallback keeps
    // the brand check and is an honest no-op — callbacks
    // simply never fire for that member, the page paints.
    // Only spec members per interface are installed:
    // MutationObserver has no unobserve, ResizeObserver
    // has no takeRecords.
    if (typeof nativeObserve === "function") {
      defMethod(proto, "observe", function (target, options) {
        slotOf(this, "observe");
        return nativeObserve.apply(this, arguments);
      }, name === "MutationObserver" ? 2 : 1);
    } else {
      defMethod(proto, "observe", function (target, options) {
        slotOf(this, "observe");
      }, name === "MutationObserver" ? 2 : 1);
    }
    if (name !== "MutationObserver") {
      if (typeof nativeUnobserve === "function") {
        defMethod(proto, "unobserve", function (target) {
          slotOf(this, "unobserve");
          return nativeUnobserve.apply(this, arguments);
        }, 1);
      } else {
        defMethod(proto, "unobserve", function (target) {
          slotOf(this, "unobserve");
        }, 1);
      }
    }
    if (typeof nativeDisconnect === "function") {
      defMethod(proto, "disconnect", function () {
        slotOf(this, "disconnect");
        return nativeDisconnect.apply(this, arguments);
      }, 0);
    } else {
      defMethod(proto, "disconnect", function () {
        slotOf(this, "disconnect");
      }, 0);
    }
    if (name !== "ResizeObserver") {
      if (typeof nativeTakeRecords === "function") {
        defMethod(proto, "takeRecords", function () {
          slotOf(this, "takeRecords");
          var records = nativeTakeRecords.apply(this,
                                                arguments);
          return (records || []).map(convert);
        }, 0);
      } else {
        defMethod(proto, "takeRecords", function () {
          slotOf(this, "takeRecords");
          return [];
        }, 0);
      }
    }
    return { ctor: ctor, proto: proto, slots: slots,
             slotOf: slotOf };
  }
  function requireElement(target, name) {
    if (!target || typeof target !== "object" ||
        !(target instanceof G.Element)) {
      throw new TypeError(name +
        ".observe: target is not an Element");
    }
  }
  var mutationObserver = wrapObserver("MutationObserver",
    toMutationRecord, null);
  if (mutationObserver) {
    var nativeMoObserve =
      mutationObserver.proto.observe;
    defMethod(mutationObserver.proto, "observe",
      function (target, options) {
        mutationObserver.slotOf(this, "observe");
        if (arguments.length < 2) {
          throw new TypeError("MutationObserver.observe: " +
            "2 arguments required");
        }
        var opts = (options && typeof options === "object")
          ? options : {};
        var filter = opts.attributeFilter;
        var hasFilter = filter !== undefined &&
          filter !== null;
        if (opts.attributeOldValue && !opts.attributes &&
            !hasFilter) {
          throw new TypeError("MutationObserver.observe: " +
            "attributeOldValue requires attributes or " +
            "attributeFilter");
        }
        if (opts.characterDataOldValue &&
            !opts.characterData) {
          throw new TypeError("MutationObserver.observe: " +
            "characterDataOldValue requires characterData");
        }
        if (!opts.childList && !opts.attributes &&
            !opts.characterData && !hasFilter) {
          throw new TypeError("MutationObserver.observe: " +
            "at least one of childList, attributes, or " +
            "characterData must be true");
        }
        return nativeMoObserve.apply(this, arguments);
      }, 2);
  }
  var resizeObserver = wrapObserver("ResizeObserver",
    toResizeEntry, null);
  if (resizeObserver) {
    var nativeRoObserve = resizeObserver.proto.observe;
    defMethod(resizeObserver.proto, "observe",
      function (target, options) {
        resizeObserver.slotOf(this, "observe");
        requireElement(target, "ResizeObserver");
        var box = options && typeof options === "object"
          ? options.box : undefined;
        if (box !== undefined && box !== "content-box" &&
            box !== "border-box" &&
            box !== "device-pixel-content-box") {
          throw new TypeError("ResizeObserver.observe: " +
            "invalid box option");
        }
        return nativeRoObserve.apply(this, arguments);
      }, 1);
  }
  function parseMargin(text, name) {
    var parts = String(text).split(/\s+/).filter(
      function (p) { return p !== ""; });
    if (parts.length === 0 || parts.length > 4) {
      throw new TypeError(name + ": invalid rootMargin");
    }
    var values = parts.map(function (part) {
      var m = /^(-?\d+(?:\.\d+)?)(px|%)$/.exec(part);
      if (m) return m[1] + m[2];
      if (part === "0") return "0px";
      throw new TypeError(name + ": invalid rootMargin");
    });
    var top = values[0];
    var right = values.length > 1 ? values[1] : top;
    var bottom = values.length > 2 ? values[2] : top;
    var left = values.length > 3 ? values[3] : right;
    return [top, right, bottom, left].join(" ");
  }
  var intersectionObserver = wrapObserver(
    "IntersectionObserver", toIntersectionEntry,
    function (options) {
      var opts = (options && typeof options === "object")
        ? options : {};
      var root = opts.root === undefined ? null : opts.root;
      if (root !== null &&
          !(root instanceof G.Element)) {
        throw new TypeError("IntersectionObserver: root " +
          "is not an Element");
      }
      var rootMargin = opts.rootMargin === undefined
        ? "0px 0px 0px 0px"
        : parseMargin(domString(opts.rootMargin),
                      "IntersectionObserver");
      var scrollMargin = opts.scrollMargin === undefined
        ? "0px 0px 0px 0px"
        : parseMargin(domString(opts.scrollMargin),
                      "IntersectionObserver");
      var thresholds;
      if (opts.threshold === undefined) {
        thresholds = [0];
      } else if (typeof opts.threshold === "number") {
        thresholds = [opts.threshold];
      } else if (opts.threshold &&
                 typeof opts.threshold.length === "number") {
        thresholds = [];
        for (var i = 0; i < opts.threshold.length; i++) {
          thresholds.push(Number(opts.threshold[i]));
        }
        if (thresholds.length === 0) thresholds = [0];
      } else {
        thresholds = [Number(opts.threshold)];
      }
      thresholds.forEach(function (t) {
        if (!(t >= 0 && t <= 1)) {
          throw new RangeError("IntersectionObserver: " +
            "threshold must be between 0 and 1");
        }
      });
      thresholds.sort(function (a, b) { return a - b; });
      thresholds = thresholds.filter(function (t, i) {
        return i === 0 || t !== thresholds[i - 1];
      });
      return {
        root: root, rootMargin: rootMargin,
        scrollMargin: scrollMargin,
        thresholds: Object.freeze(thresholds)
      };
    });
  if (intersectionObserver) {
    // The deferred api178 page surface wraps
    // IntersectionObserver to add root/rootMargin/
    // thresholds own properties; this family provides them
    // as prototype accessors, so mark the ctor as done.
    try {
      Object.defineProperty(intersectionObserver.ctor,
        "__pluto178", { value: true });
    } catch (e) { /* ignore */ }
    ["root", "rootMargin", "scrollMargin", "thresholds"]
      .forEach(function (name) {
        defGetter(intersectionObserver.proto, name,
          function () {
            return intersectionObserver
              .slotOf(this, name).options[name];
          });
      });
    var nativeIoObserve =
      intersectionObserver.proto.observe;
    defMethod(intersectionObserver.proto, "observe",
      function (target) {
        intersectionObserver.slotOf(this, "observe");
        requireElement(target, "IntersectionObserver");
        return nativeIoObserve.apply(this, arguments);
      }, 1);
  }

  // ---------- Performance / PerformanceObserver ----------
  var perfTimeline = {
    entries: [], observers: [], resourceBufferSize: 150,
    navEntry: null, navFields: null
  };
  var PerformanceProto = Object.create(EventTargetProto);
  var PerformanceCtor = illegalCtor("Performance",
                                    PerformanceProto);
  defGlobal("Performance", PerformanceCtor);
  var perfInstance = G.performance || null;
  var perfNowFn = perfInstance &&
    typeof perfInstance.now === "function"
    ? perfInstance.now : function () { return 0; };
  var perfTimeOrigin = perfInstance &&
    typeof perfInstance.timeOrigin === "number"
    ? perfInstance.timeOrigin
    : Date.now() - perfNowFn.call(perfInstance);
  function perfSlot(self, member) {
    if (self !== perfInstance) {
      throw brandError("Performance", member);
    }
  }
  function perfNow() {
    return perfNowFn.call(perfInstance);
  }
  // Entry interfaces: fields behind prototype accessors.
  function perfEntryInterface(name, parentProto, fields,
                              constructable) {
    var proto = Object.create(parentProto ||
                              Object.prototype);
    var slots = new WeakMap();
    fields.forEach(function (field) {
      defGetter(proto, field, function () {
        var slot = slots.get(this);
        if (!slot) throw brandError(name, field);
        return slot[field];
      });
    });
    var ctor;
    if (constructable) {
      ctor = constructable(proto, slots);
      ctor.prototype = proto;
      Object.defineProperty(proto, "constructor", {
        value: ctor, writable: true, configurable: true
      });
      setTag(proto, name);
    } else {
      ctor = illegalCtor(name, proto);
    }
    defGlobal(name, ctor);
    return {
      proto: proto, ctor: ctor, slots: slots,
      make: function (values, instanceProto) {
        var obj = Object.create(instanceProto || proto);
        slots.set(obj, values);
        return obj;
      },
      slotOf: function (self) { return slots.get(self); }
    };
  }
  var ENTRY_FIELDS = ["name", "entryType", "startTime",
                      "duration"];
  var PerformanceEntryIface = perfEntryInterface(
    "PerformanceEntry", null, ENTRY_FIELDS, null);
  defMethod(PerformanceEntryIface.proto, "toJSON",
    function () {
      var slot = PerformanceEntryIface.slotOf(this);
      if (!slot) {
        throw brandError("PerformanceEntry", "toJSON");
      }
      return { name: slot.name, entryType: slot.entryType,
               startTime: slot.startTime,
               duration: slot.duration };
    }, 0);
  function entryValues(name, entryType, startTime, duration,
                       extra) {
    var values = {
      name: String(name), entryType: String(entryType),
      startTime: Number(startTime) || 0,
      duration: Number(duration) || 0
    };
    if (extra) {
      Object.keys(extra).forEach(function (k) {
        values[k] = extra[k];
      });
    }
    return values;
  }
  function cloneDetail(detail) {
    if (detail === undefined) return null;
    if (typeof G.structuredClone === "function") {
      return G.structuredClone(detail);
    }
    return detail;
  }
  var PerformanceMarkIface = perfEntryInterface(
    "PerformanceMark", PerformanceEntryIface.proto,
    ENTRY_FIELDS.concat(["detail"]),
    function (proto, slots) {
      var ctor = function PerformanceMark(name, options) {
        requireNew(this, ctor, "PerformanceMark");
        if (arguments.length < 1) {
          throw new TypeError(
            "PerformanceMark: 1 argument required");
        }
        var opts = (options && typeof options === "object")
          ? options : {};
        var startTime = opts.startTime === undefined
          ? perfNow() : Number(opts.startTime);
        if (startTime < 0) {
          throw new TypeError("PerformanceMark: startTime " +
            "cannot be negative");
        }
        slots.set(this, entryValues(name, "mark", startTime,
          0, { detail: cloneDetail(opts.detail) }));
        return this;
      };
      return ctor;
    });
  Object.setPrototypeOf(PerformanceMarkIface.ctor,
                        PerformanceEntryIface.ctor);
  defMethod(PerformanceMarkIface.proto, "toJSON",
    function () {
      var slot = PerformanceMarkIface.slotOf(this);
      if (!slot) throw brandError("PerformanceMark",
                                  "toJSON");
      return { name: slot.name, entryType: slot.entryType,
               startTime: slot.startTime,
               duration: slot.duration,
               detail: slot.detail };
    }, 0);
  var PerformanceMeasureIface = perfEntryInterface(
    "PerformanceMeasure", PerformanceEntryIface.proto,
    ENTRY_FIELDS.concat(["detail"]), null);
  Object.setPrototypeOf(PerformanceMeasureIface.ctor,
                        PerformanceEntryIface.ctor);
  defMethod(PerformanceMeasureIface.proto, "toJSON",
    function () {
      var slot = PerformanceMeasureIface.slotOf(this);
      if (!slot) {
        throw brandError("PerformanceMeasure", "toJSON");
      }
      return { name: slot.name, entryType: slot.entryType,
               startTime: slot.startTime,
               duration: slot.duration,
               detail: slot.detail };
    }, 0);
  var RESOURCE_FIELDS = [
    "initiatorType", "nextHopProtocol",
    "renderBlockingStatus", "workerStart", "redirectStart",
    "redirectEnd", "fetchStart", "domainLookupStart",
    "domainLookupEnd", "connectStart", "connectEnd",
    "secureConnectionStart", "requestStart",
    "responseStart", "responseEnd", "transferSize",
    "encodedBodySize", "decodedBodySize", "responseStatus"
  ];
  var PerformanceResourceIface = perfEntryInterface(
    "PerformanceResourceTiming",
    PerformanceEntryIface.proto,
    ENTRY_FIELDS.concat(RESOURCE_FIELDS), null);
  Object.setPrototypeOf(PerformanceResourceIface.ctor,
                        PerformanceEntryIface.ctor);
  defMethod(PerformanceResourceIface.proto, "toJSON",
    function () {
      var slot = PerformanceResourceIface.slotOf(this);
      if (!slot) {
        throw brandError("PerformanceResourceTiming",
                         "toJSON");
      }
      var out = { name: slot.name,
                  entryType: slot.entryType,
                  startTime: slot.startTime,
                  duration: slot.duration };
      RESOURCE_FIELDS.forEach(function (field) {
        out[field] = slot[field];
      });
      return out;
    }, 0);
  var NAV_FIELDS = [
    "type", "redirectCount", "unloadEventStart",
    "unloadEventEnd", "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd", "domComplete",
    "loadEventStart", "loadEventEnd"
  ];
  var PerformanceNavIface = perfEntryInterface(
    "PerformanceNavigationTiming",
    PerformanceResourceIface.proto,
    ENTRY_FIELDS.concat(RESOURCE_FIELDS).concat(NAV_FIELDS),
    null);
  Object.setPrototypeOf(PerformanceNavIface.ctor,
                        PerformanceResourceIface.ctor);
  defMethod(PerformanceNavIface.proto, "toJSON",
    function () {
      var slot = PerformanceNavIface.slotOf(this);
      if (!slot) {
        throw brandError("PerformanceNavigationTiming",
                         "toJSON");
      }
      var out = { name: slot.name,
                  entryType: slot.entryType,
                  startTime: slot.startTime,
                  duration: slot.duration };
      RESOURCE_FIELDS.concat(NAV_FIELDS).forEach(
        function (field) { out[field] = slot[field]; });
      return out;
    }, 0);
  function resourceValues(name, initiatorType, startTime,
                          duration, transferSize, status) {
    return entryValues(name, "resource", startTime,
      duration, {
        initiatorType: String(initiatorType || ""),
        nextHopProtocol: "",
        renderBlockingStatus: "non-blocking",
        workerStart: 0, redirectStart: 0, redirectEnd: 0,
        fetchStart: Number(startTime) || 0,
        domainLookupStart: 0, domainLookupEnd: 0,
        connectStart: 0, connectEnd: 0,
        secureConnectionStart: 0,
        requestStart: Number(startTime) || 0,
        responseStart: 0,
        responseEnd: (Number(startTime) || 0) +
          (Number(duration) || 0),
        transferSize: transferSize || 0,
        encodedBodySize: 0, decodedBodySize: 0,
        responseStatus: status || 0
      });
  }
  function ensureNavEntry() {
    // Worker realms have no navigation entry (round R5:
    // the tok worker overlay deletes document after the
    // page-phase install, so check at call time).
    if (typeof G.document === "undefined") return null;
    if (perfTimeline.ensureNavListeners) {
      perfTimeline.ensureNavListeners();
    }
    if (perfTimeline.navEntry) return perfTimeline.navEntry;
    var fields = resourceValues("", "navigation", 0, 0, 0, 0);
    fields.entryType = "navigation";
    fields.type = "navigate";
    fields.redirectCount = 0;
    fields.unloadEventStart = 0;
    fields.unloadEventEnd = 0;
    fields.domInteractive = 0;
    fields.domContentLoadedEventStart = 0;
    fields.domContentLoadedEventEnd = 0;
    fields.domComplete = 0;
    fields.loadEventStart = 0;
    fields.loadEventEnd = 0;
    try {
      fields.name = String(G.location.href);
    } catch (e) { fields.name = ""; }
    perfTimeline.navFields = fields;
    perfTimeline.navEntry =
      PerformanceNavIface.make(fields);
    perfTimeline.entries.push(perfTimeline.navEntry);
    return perfTimeline.navEntry;
  }
  function queuePerfEntry(entry) {
    var type = entry.entryType;
    if (type === "resource") {
      var resources = perfTimeline.entries.filter(
        function (e) { return e.entryType === "resource"; });
      if (resources.length >=
          perfTimeline.resourceBufferSize) {
        var idx = perfTimeline.entries.indexOf(resources[0]);
        if (idx >= 0) perfTimeline.entries.splice(idx, 1);
      }
    }
    perfTimeline.entries.push(entry);
    perfTimeline.observers.slice().forEach(function (obs) {
      var slot = perfObserverSlots.get(obs);
      if (!slot || !slot.types[type]) return;
      slot.queue.push(entry);
      schedulePerfObserver(obs, slot);
    });
  }
  function sortedEntries() {
    ensureNavEntry();
    return perfTimeline.entries.slice().sort(
      function (a, b) { return a.startTime - b.startTime; });
  }
  // PerformanceObserverEntryList
  var PerfEntryListProto = Object.create(Object.prototype);
  var PerfEntryListCtor = illegalCtor(
    "PerformanceObserverEntryList", PerfEntryListProto);
  defGlobal("PerformanceObserverEntryList",
            PerfEntryListCtor);
  var perfEntryListSlots = new WeakMap();
  function entryListOf(list) {
    var obj = Object.create(PerfEntryListProto);
    perfEntryListSlots.set(obj, list);
    return obj;
  }
  function entryListSlot(self, member) {
    var list = perfEntryListSlots.get(self);
    if (!list) {
      throw brandError("PerformanceObserverEntryList",
                       member);
    }
    return list;
  }
  defMethod(PerfEntryListProto, "getEntries", function () {
    return entryListSlot(this, "getEntries").slice();
  }, 0);
  defMethod(PerfEntryListProto, "getEntriesByType",
    function (type) {
      var wanted = domString(type);
      return entryListSlot(this, "getEntriesByType")
        .filter(function (e) {
          return e.entryType === wanted;
        });
    }, 1);
  defMethod(PerfEntryListProto, "getEntriesByName",
    function (name, type) {
      var wanted = domString(name);
      return entryListSlot(this, "getEntriesByName")
        .filter(function (e) {
          return e.name === wanted &&
            (type === undefined || e.entryType === type);
        });
    }, 1);
  // PerformanceObserver
  var SUPPORTED_ENTRY_TYPES = Object.freeze(
    ["mark", "measure", "navigation", "resource"]);
  var PerformanceObserverProto =
    Object.create(Object.prototype);
  var perfObserverSlots = new WeakMap();
  function perfObserverSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? perfObserverSlots.get(self) : undefined;
    if (!slot) {
      throw brandError("PerformanceObserver", member);
    }
    return slot;
  }
  function schedulePerfObserver(observer, slot) {
    if (slot.scheduled) return;
    slot.scheduled = true;
    var deliver = function () {
      slot.scheduled = false;
      if (slot.queue.length === 0) return;
      var records = slot.queue;
      slot.queue = [];
      try {
        slot.callback.call(observer, entryListOf(records),
                           observer);
      } catch (e) {
        if (typeof G.reportError === "function") {
          G.reportError(e);
        } else if (G.console && G.console.error) {
          G.console.error(e);
        }
      }
    };
    if (typeof G.queueMicrotask === "function") {
      G.queueMicrotask(deliver);
    } else {
      Promise.resolve().then(deliver);
    }
  }
  var PerformanceObserverCtor =
    function PerformanceObserver(callback) {
      requireNew(this, PerformanceObserverCtor,
                 "PerformanceObserver");
      if (typeof callback !== "function") {
        throw new TypeError("PerformanceObserver callback " +
          "must be a function");
      }
      perfObserverSlots.set(this, {
        callback: callback, types: {}, queue: [],
        scheduled: false
      });
      return this;
    };
  PerformanceObserverCtor.prototype =
    PerformanceObserverProto;
  Object.defineProperty(PerformanceObserverProto,
    "constructor", {
      value: PerformanceObserverCtor, writable: true,
      configurable: true
    });
  setTag(PerformanceObserverProto, "PerformanceObserver");
  Object.defineProperty(PerformanceObserverCtor,
    "supportedEntryTypes", {
      get: function () { return SUPPORTED_ENTRY_TYPES; },
      configurable: true, enumerable: true
    });
  defGlobal("PerformanceObserver",
            PerformanceObserverCtor);
  defMethod(PerformanceObserverProto, "observe",
    function (options) {
      var slot = perfObserverSlot(this, "observe");
      var opts = (options && typeof options === "object")
        ? options : {};
      var hasTypes = opts.entryTypes !== undefined;
      var hasType = opts.type !== undefined;
      if (hasTypes && hasType) {
        throw new TypeError("PerformanceObserver.observe: " +
          "entryTypes and type cannot both be specified");
      }
      if (hasTypes && opts.buffered) {
        throw new TypeError("PerformanceObserver.observe: " +
          "buffered cannot be used with entryTypes");
      }
      var types;
      if (hasTypes) {
        types = [];
        var raw = opts.entryTypes;
        var length = raw && typeof raw.length === "number"
          ? raw.length : 0;
        for (var i = 0; i < length; i++) {
          var t = domString(raw[i]);
          if (SUPPORTED_ENTRY_TYPES.indexOf(t) >= 0) {
            types.push(t);
          }
        }
      } else if (hasType) {
        var single = domString(opts.type);
        if (SUPPORTED_ENTRY_TYPES.indexOf(single) < 0) {
          return; // unsupported type: observe is a no-op
        }
        types = [single];
      } else {
        throw new TypeError("PerformanceObserver.observe: " +
          "entryTypes or type is required");
      }
      var self = this;
      types.forEach(function (t) { slot.types[t] = true; });
      if (perfTimeline.observers.indexOf(self) < 0) {
        perfTimeline.observers.push(self);
      }
      if (opts.buffered) {
        sortedEntries().forEach(function (entry) {
          if (slot.types[entry.entryType] &&
              slot.queue.indexOf(entry) < 0) {
            slot.queue.push(entry);
          }
        });
        if (slot.queue.length) {
          schedulePerfObserver(self, slot);
        }
      }
    }, 0);
  defMethod(PerformanceObserverProto, "disconnect",
    function () {
      var slot = perfObserverSlot(this, "disconnect");
      slot.types = {};
      slot.queue = [];
      var at = perfTimeline.observers.indexOf(this);
      if (at >= 0) perfTimeline.observers.splice(at, 1);
    }, 0);
  defMethod(PerformanceObserverProto, "takeRecords",
    function () {
      var slot = perfObserverSlot(this, "takeRecords");
      var records = slot.queue;
      slot.queue = [];
      return records;
    }, 0);
  // Performance prototype members.
  var NAV_MARK_NAMES = NAV_FIELDS.concat([
    "navigationStart", "fetchStart", "domainLookupStart",
    "domainLookupEnd", "connectStart", "connectEnd",
    "secureConnectionStart", "requestStart",
    "responseStart", "responseEnd", "redirectStart",
    "redirectEnd", "unloadEventStart", "unloadEventEnd"
  ]);
  function resolvePerfTimestamp(value, fallback) {
    if (value === undefined || value === null) {
      return fallback;
    }
    if (typeof value === "number") return value;
    var name = domString(value);
    if (name === "navigationStart") return 0;
    var found = null;
    perfTimeline.entries.forEach(function (e) {
      if (e.entryType === "mark" && e.name === name) {
        found = e;
      }
    });
    if (found) return found.startTime;
    var nav = ensureNavEntry();
    var fields = perfTimeline.navFields;
    if (fields && typeof fields[name] === "number") {
      return fields[name];
    }
    void nav;
    throw domError("SyntaxError",
      "The mark '" + name + "' does not exist.");
  }
  defGetter(PerformanceProto, "timeOrigin", function () {
    perfSlot(this, "timeOrigin");
    return perfTimeOrigin;
  });
  defMethod(PerformanceProto, "now", function () {
    perfSlot(this, "now");
    return perfNow();
  }, 0);
  defMethod(PerformanceProto, "mark",
    function (name, options) {
      perfSlot(this, "mark");
      if (arguments.length < 1) {
        throw new TypeError(
          "Performance.mark: 1 argument required");
      }
      var markName = domString(name);
      if (NAV_MARK_NAMES.indexOf(markName) >= 0) {
        throw domError("SyntaxError", "The mark '" +
          markName + "' is a navigation timing attribute " +
          "name.");
      }
      var entry = new PerformanceMarkIface.ctor(markName,
                                                options);
      queuePerfEntry(entry);
      return entry;
    }, 1);
  defMethod(PerformanceProto, "measure",
    function (name, startOrOptions, endMark) {
      perfSlot(this, "measure");
      if (arguments.length < 1) {
        throw new TypeError(
          "Performance.measure: 1 argument required");
      }
      var startTime;
      var endTime;
      var detail = null;
      if (startOrOptions &&
          typeof startOrOptions === "object") {
        var opts = startOrOptions;
        detail = cloneDetail(opts.detail);
        if (opts.duration !== undefined) {
          if (opts.start !== undefined &&
              opts.end !== undefined) {
            throw new TypeError("performance.measure: " +
              "start, end, and duration cannot all be " +
              "specified");
          }
          if (opts.start !== undefined) {
            startTime = resolvePerfTimestamp(opts.start, 0);
            endTime = startTime + Number(opts.duration);
          } else if (opts.end !== undefined) {
            endTime = resolvePerfTimestamp(opts.end,
                                           perfNow());
            startTime = endTime - Number(opts.duration);
          } else {
            endTime = perfNow();
            startTime = endTime - Number(opts.duration);
          }
        } else {
          startTime = resolvePerfTimestamp(opts.start, 0);
          endTime = resolvePerfTimestamp(opts.end,
                                         perfNow());
        }
      } else {
        startTime = resolvePerfTimestamp(startOrOptions, 0);
        endTime = resolvePerfTimestamp(endMark, perfNow());
      }
      var entry = PerformanceMeasureIface.make(
        entryValues(domString(name), "measure", startTime,
                    endTime - startTime,
                    { detail: detail }));
      queuePerfEntry(entry);
      return entry;
    }, 1);
  defMethod(PerformanceProto, "clearMarks", function (name) {
    perfSlot(this, "clearMarks");
    perfTimeline.entries = perfTimeline.entries.filter(
      function (e) {
        return !(e.entryType === "mark" &&
          (name === undefined || e.name === domString(name)));
      });
  }, 0);
  defMethod(PerformanceProto, "clearMeasures",
    function (name) {
      perfSlot(this, "clearMeasures");
      perfTimeline.entries = perfTimeline.entries.filter(
        function (e) {
          return !(e.entryType === "measure" &&
            (name === undefined ||
             e.name === domString(name)));
        });
    }, 0);
  defMethod(PerformanceProto, "getEntries", function () {
    perfSlot(this, "getEntries");
    return sortedEntries();
  }, 0);
  defMethod(PerformanceProto, "getEntriesByType",
    function (type) {
      perfSlot(this, "getEntriesByType");
      var wanted = domString(type);
      return sortedEntries().filter(function (e) {
        return e.entryType === wanted;
      });
    }, 1);
  defMethod(PerformanceProto, "getEntriesByName",
    function (name, type) {
      perfSlot(this, "getEntriesByName");
      var wanted = domString(name);
      return sortedEntries().filter(function (e) {
        return e.name === wanted &&
          (type === undefined || e.entryType === type);
      });
    }, 1);
  defMethod(PerformanceProto, "clearResourceTimings",
    function () {
      perfSlot(this, "clearResourceTimings");
      perfTimeline.entries = perfTimeline.entries.filter(
        function (e) { return e.entryType !== "resource"; });
    }, 0);
  defMethod(PerformanceProto, "setResourceTimingBufferSize",
    function (size) {
      perfSlot(this, "setResourceTimingBufferSize");
      perfTimeline.resourceBufferSize =
        Math.max(0, Number(size) >>> 0);
    }, 1);
  defMethod(PerformanceProto, "toJSON", function () {
    perfSlot(this, "toJSON");
    return { timeOrigin: perfTimeOrigin };
  }, 0);
  var perfListeners = [];
  defMethod(PerformanceProto, "addEventListener",
    function (type, fn, options) {
      perfSlot(this, "addEventListener");
      if (typeof fn !== "function" &&
          !(fn && typeof fn === "object" &&
            typeof fn.handleEvent === "function")) {
        return;
      }
      var capture = !!(options &&
        (options === true || options.capture));
      var exists = perfListeners.some(function (e) {
        return e.type === domString(type) && e.fn === fn &&
          e.capture === capture;
      });
      if (!exists) {
        perfListeners.push({
          type: domString(type), fn: fn, capture: capture,
          once: !!(options &&
                   typeof options === "object" &&
                   options.once)
        });
      }
    }, 2);
  defMethod(PerformanceProto, "removeEventListener",
    function (type, fn, options) {
      perfSlot(this, "removeEventListener");
      var capture = !!(options &&
        (options === true || options.capture));
      perfListeners = perfListeners.filter(function (e) {
        return !(e.type === domString(type) && e.fn === fn &&
                 e.capture === capture);
      });
    }, 2);
  defMethod(PerformanceProto, "dispatchEvent",
    function (event) {
      perfSlot(this, "dispatchEvent");
      if (!event || typeof event !== "object" ||
          typeof event.type !== "string") {
        throw new TypeError("Performance.dispatchEvent: " +
          "event is not an Event");
      }
      try {
        Object.defineProperty(event, "target",
                              { value: this });
      } catch (e) { /* already set */ }
      try {
        Object.defineProperty(event, "currentTarget",
                              { value: this });
      } catch (e) { /* already set */ }
      var self = this;
      perfListeners.slice().forEach(function (entry) {
        if (entry.type !== event.type) return;
        if (entry.once) {
          perfListeners = perfListeners.filter(
            function (e) { return e !== entry; });
        }
        if (typeof entry.fn === "function") {
          entry.fn.call(self, event);
        } else if (entry.fn &&
                   typeof entry.fn.handleEvent ===
                     "function") {
          entry.fn.handleEvent(event);
        }
      });
      return !event.defaultPrevented;
    }, 1);
  if (perfInstance) {
    try {
      Object.setPrototypeOf(perfInstance, PerformanceProto);
    } catch (e) { /* ignore */ }
    ["now", "timeOrigin", "mark", "measure", "clearMarks",
     "clearMeasures", "getEntries", "getEntriesByType",
     "getEntriesByName", "clearResourceTimings",
     "setResourceTimingBufferSize", "toJSON",
     "__plutoTimeline", "addEventListener",
     "removeEventListener", "dispatchEvent"]
    .forEach(function (name) {
      try { delete perfInstance[name]; } catch (e) {}
    });
    // Rust fetch/XHR completions report resource entries
    // through this hook (bindings/fetch.rs; tok prelude).
    try { delete perfInstance.__plutoAddResourceEntry; }
    catch (e) { /* non-configurable native hook */ }
    Object.defineProperty(perfInstance,
      "__plutoAddResourceEntry", {
        value: function (name, initiatorType, startTime,
                         duration, transferSize, status) {
          queuePerfEntry(PerformanceResourceIface.make(
            resourceValues(name, initiatorType, startTime,
                           duration, transferSize, status)));
        },
        writable: true, configurable: true
      });
    try {
      Object.defineProperty(G, "performance", {
        value: perfInstance, writable: true,
        configurable: true, enumerable: true
      });
    } catch (e) { /* non-configurable global: keep it */ }
    // Navigation lifecycle fields fill in as the document
    // loads; observers of "navigation" are notified at
    // DOMContentLoaded, as in performance.js.
    var navListenersRegistered = false;
    function ensureNavListeners() {
      if (navListenersRegistered) return;
      navListenersRegistered = true;
      try {
      G.document.addEventListener("DOMContentLoaded",
        function () {
          var nav = ensureNavEntry();
          var fields = perfTimeline.navFields;
          try {
            fields.name = String(G.location.href);
          } catch (e) { /* keep */ }
          var t = perfNow();
          fields.domInteractive = t;
          fields.domContentLoadedEventStart = t;
          fields.domContentLoadedEventEnd = t;
          perfTimeline.observers.slice().forEach(
            function (obs) {
              var slot = perfObserverSlots.get(obs);
              if (slot && slot.types.navigation) {
                slot.queue.push(nav);
                schedulePerfObserver(obs, slot);
              }
            });
        });
      G.addEventListener("load", function () {
        ensureNavEntry();
        var fields = perfTimeline.navFields;
        try {
          fields.name = String(G.location.href);
        } catch (e) { /* keep */ }
        var t = perfNow();
        fields.domComplete = t;
        fields.loadEventStart = t;
        fields.loadEventEnd = t;
        fields.duration = t;
      });
      } catch (e) { /* no document yet */ }
    }
    // Registered on first timeline access, not at install:
    // snapshot-restored realms lose install-time window
    // listeners (tok-js), and realms that never read the
    // timeline carry no extra load listener.
    perfTimeline.ensureNavListeners = ensureNavListeners;
    perfTimeline.resetNavListeners = function () {
      navListenersRegistered = false;
    };
  }

  // ---------- MediaQueryList / matchMedia ----------
  function mediaLengthPx(value) {
    var m = /^(-?\d+(?:\.\d+)?)(px|em|rem|vw|vh|vmin|vmax|%)?$/
      .exec(String(value).trim());
    if (!m) return null;
    var n = Number(m[1]);
    var unit = m[2] || "px";
    if (unit === "px") return n;
    if (unit === "em" || unit === "rem") return n * 16;
    if (unit === "vw" || unit === "%") {
      return n * (G.innerWidth || 0) / 100;
    }
    if (unit === "vh") return n * (G.innerHeight || 0) / 100;
    if (unit === "vmin") {
      return n * Math.min(G.innerWidth || 0,
                          G.innerHeight || 0) / 100;
    }
    return n * Math.max(G.innerWidth || 0,
                        G.innerHeight || 0) / 100;
  }
  function mediaFeature(name, value) {
    var width = G.innerWidth || 0;
    var height = G.innerHeight || 0;
    var dpr = G.devicePixelRatio || 1;
    function range(actual, raw) {
      var px = mediaLengthPx(raw);
      if (px === null) return false;
      if (name.indexOf("min-") === 0) return actual >= px;
      if (name.indexOf("max-") === 0) return actual <= px;
      return actual === px;
    }
    switch (name) {
      case "width": case "min-width": case "max-width":
      case "device-width": case "min-device-width":
      case "max-device-width":
        return value === undefined ? width > 0
                                   : range(width, value);
      case "height": case "min-height": case "max-height":
      case "device-height": case "min-device-height":
      case "max-device-height":
        return value === undefined ? height > 0
                                   : range(height, value);
      case "orientation":
        if (value === "landscape") return width >= height;
        if (value === "portrait") return height > width;
        return false;
      case "aspect-ratio": case "min-aspect-ratio":
      case "max-aspect-ratio": {
        var parts = String(value || "").split("/");
        if (parts.length !== 2) return false;
        var wanted = Number(parts[0]) / Number(parts[1]);
        var actual = height === 0 ? 0 : width / height;
        if (name.indexOf("min-") === 0) {
          return actual >= wanted;
        }
        if (name.indexOf("max-") === 0) {
          return actual <= wanted;
        }
        return Math.abs(actual - wanted) < 0.01;
      }
      case "resolution": case "min-resolution":
      case "max-resolution": {
        var rm = /^(\d+(?:\.\d+)?)(dppx|dpi|dpcm|x)$/
          .exec(String(value || "").trim());
        if (!rm) return false;
        var wantedDpr = Number(rm[1]);
        if (rm[2] === "dpi") wantedDpr /= 96;
        if (rm[2] === "dpcm") wantedDpr *= 2.54 / 96;
        if (name.indexOf("min-") === 0) {
          return dpr >= wantedDpr;
        }
        if (name.indexOf("max-") === 0) {
          return dpr <= wantedDpr;
        }
        return dpr === wantedDpr;
      }
      case "hover": case "any-hover":
        return value === undefined || value === "hover";
      case "pointer": case "any-pointer":
        return value === undefined || value === "fine";
      // Desktop-truth keyword features must agree with the
      // CSS evaluator (pluto-css MediaCondition::eval), or
      // page JS and page CSS see opposite environments.
      // Bare boolean forms follow MQ: `(prefers-reduced-
      // motion)` means reduce — false here, NOT true; the
      // old `value === undefined ||` made matchMedia report
      // reduced motion while CSS applied no-preference
      // rules (mozilla.org allowsMotion queue, 2026-12-19).
      case "prefers-reduced-motion":
      case "prefers-reduced-transparency":
      case "prefers-reduced-data":
      case "prefers-contrast":
        return value === "no-preference";
      case "prefers-color-scheme":
        return value === "light";
      case "forced-colors":
      case "inverted-colors":
        return value === "none";
      case "display-mode":
        return value === "browser";
      case "color-gamut":
        return value === "srgb";
      case "dynamic-range": case "video-dynamic-range":
        return value === "standard";
      case "environment-blending":
        return value === "opaque";
      // Integer features, mirroring pluto-css: 8 bits per
      // colour channel, no monochrome, not a grid terminal.
      // Boolean form is actual !== 0; exact form is
      // equality (the old color/monochrome arms merged
      // min/max and had monochrome's comparisons swapped).
      case "color":
        return value === undefined || Number(value) === 8;
      case "min-color":
        return value === undefined || 8 >= Number(value);
      case "max-color":
        return value === undefined || 8 <= Number(value);
      case "monochrome":
        return value !== undefined && Number(value) === 0;
      case "min-monochrome":
        return value !== undefined && 0 >= Number(value);
      case "max-monochrome":
        return value !== undefined && 0 <= Number(value);
      case "grid":
        return value !== undefined && Number(value) === 0;
      case "update":
        return value === "fast";
      case "overflow-block":
        return value === "scroll";
      case "overflow-inline":
        return value === "scroll";
      case "scripting":
        return value === "enabled";
      default:
        return false;
    }
  }
  function evaluateMediaQuery(query) {
    var text = String(query || "").trim();
    if (text === "") return true;
    return splitTopLevel(text, ",").some(function (part) {
      return evaluateSingleQuery(part.trim());
    });
  }
  function evaluateSingleQuery(part) {
    if (part === "") return false;
    var negated = false;
    var rest = part;
    var m = /^(only|not)\s+/i.exec(rest);
    if (m) {
      negated = m[1].toLowerCase() === "not";
      rest = rest.slice(m[0].length).trim();
    }
    // Split on top-level " and ".
    var terms = [];
    var depth = 0;
    var start = 0;
    for (var i = 0; i < rest.length; i++) {
      var ch = rest[i];
      if (ch === "(") depth++;
      else if (ch === ")") depth--;
      else if (depth === 0 &&
               rest.slice(i, i + 5).toLowerCase() ===
                 " and ") {
        terms.push(rest.slice(start, i).trim());
        start = i + 5;
        i += 4;
      }
    }
    terms.push(rest.slice(start).trim());
    var result = terms.every(function (term) {
      if (term === "") return false;
      if (term[0] === "(" &&
          term[term.length - 1] === ")") {
        var inner = term.slice(1, -1).trim();
        // Range syntax: (width >= 600px) / (600px <= width)
        var range = /^([a-z-]+)\s*(>=|<=|>|<|=)\s*(.+)$/i
          .exec(inner);
        if (range && inner.indexOf(":") < 0) {
          var feature = range[1].toLowerCase();
          var actual = feature === "height" ||
              feature === "device-height"
            ? (G.innerHeight || 0) : (G.innerWidth || 0);
          var px = mediaLengthPx(range[3]);
          if (px === null) return false;
          if (range[2] === ">=") return actual >= px;
          if (range[2] === "<=") return actual <= px;
          if (range[2] === ">") return actual > px;
          if (range[2] === "<") return actual < px;
          return actual === px;
        }
        var colon = inner.indexOf(":");
        if (colon < 0) {
          return mediaFeature(inner.toLowerCase(),
                              undefined);
        }
        return mediaFeature(
          inner.slice(0, colon).trim().toLowerCase(),
          inner.slice(colon + 1).trim().toLowerCase());
      }
      var type = term.toLowerCase();
      if (type === "screen" || type === "all") return true;
      return false; // print / speech / unknown types
    });
    return negated ? !result : result;
  }
  var mqlSlots = new WeakMap();
  var mqlRegistry = [];
  var MediaQueryListProto = Object.create(EventTargetProto);
  var MediaQueryListCtor = illegalCtor("MediaQueryList",
                                       MediaQueryListProto);
  defGlobal("MediaQueryList", MediaQueryListCtor);
  function mqlSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? mqlSlots.get(self) : undefined;
    if (!slot) throw brandError("MediaQueryList", member);
    return slot;
  }
  defGetter(MediaQueryListProto, "media", function () {
    return mqlSlot(this, "media").media;
  });
  defGetter(MediaQueryListProto, "matches", function () {
    return evaluateMediaQuery(mqlSlot(this, "matches").media);
  });
  defAccessor(MediaQueryListProto, "onchange",
    function () {
      return mqlSlot(this, "onchange").onchange;
    },
    function (fn) {
      var slot = mqlSlot(this, "onchange");
      slot.listeners = slot.listeners.filter(function (e) {
        return !e.handler;
      });
      slot.onchange = typeof fn === "function" ? fn : null;
      if (slot.onchange) {
        slot.listeners.push({ fn: slot.onchange,
                              once: false, capture: false,
                              handler: true });
      }
    });
  function mqlAddListener(slot, fn, options, legacy) {
    if (typeof fn !== "function" &&
        !(fn && typeof fn === "object" &&
          typeof fn.handleEvent === "function")) {
      return;
    }
    var capture = !!(options &&
      (options === true || options.capture));
    var once = !!(options && typeof options === "object" &&
                  options.once);
    var exists = slot.listeners.some(function (e) {
      return e.fn === fn && e.capture === capture &&
        !e.handler;
    });
    if (!exists) {
      slot.listeners.push({ fn: fn, once: once,
                            capture: capture,
                            handler: false,
                            legacy: !!legacy });
    }
  }
  defMethod(MediaQueryListProto, "addEventListener",
    function (type, fn, options) {
      var slot = mqlSlot(this, "addEventListener");
      if (domString(type) !== "change") return;
      mqlAddListener(slot, fn, options, false);
    }, 2);
  defMethod(MediaQueryListProto, "removeEventListener",
    function (type, fn, options) {
      var slot = mqlSlot(this, "removeEventListener");
      if (domString(type) !== "change") return;
      var capture = !!(options &&
        (options === true || options.capture));
      slot.listeners = slot.listeners.filter(function (e) {
        return !(e.fn === fn && e.capture === capture &&
                 !e.handler);
      });
    }, 2);
  defMethod(MediaQueryListProto, "addListener",
    function (fn) {
      mqlAddListener(mqlSlot(this, "addListener"), fn,
                     null, true);
    }, 1);
  defMethod(MediaQueryListProto, "removeListener",
    function (fn) {
      var slot = mqlSlot(this, "removeListener");
      slot.listeners = slot.listeners.filter(function (e) {
        return !(e.fn === fn && !e.handler);
      });
    }, 1);
  defMethod(MediaQueryListProto, "dispatchEvent",
    function (event) {
      var slot = mqlSlot(this, "dispatchEvent");
      if (!event || typeof event !== "object" ||
          typeof event.type !== "string") {
        throw new TypeError("MediaQueryList.dispatchEvent: " +
          "event is not an Event");
      }
      try {
        Object.defineProperty(event, "target",
                              { value: this });
      } catch (e) { /* already set */ }
      try {
        Object.defineProperty(event, "currentTarget",
                              { value: this });
      } catch (e) { /* already set */ }
      var self = this;
      slot.listeners.slice().forEach(function (entry) {
        if (entry.once) {
          slot.listeners = slot.listeners.filter(
            function (e) { return e !== entry; });
        }
        if (typeof entry.fn === "function") {
          entry.fn.call(self, event);
        } else if (entry.fn &&
                   typeof entry.fn.handleEvent ===
                     "function") {
          entry.fn.handleEvent(event);
        }
      });
      return !event.defaultPrevented;
    }, 1);
  // MediaQueryListEvent
  var mqlEventSlots = new WeakMap();
  var MediaQueryListEventProto = Object.create(EventProto);
  var MediaQueryListEventCtor =
    function MediaQueryListEvent(type, init) {
      requireNew(this, MediaQueryListEventCtor,
                 "MediaQueryListEvent");
      var event = new G.Event(domString(type), init || {});
      Object.setPrototypeOf(event,
                            Object.getPrototypeOf(this));
      var opts = (init && typeof init === "object")
        ? init : {};
      var slot = {
        matches: !!opts.matches,
        media: opts.media === undefined
          ? "" : domString(opts.media)
      };
      mqlEventSlots.set(event, slot);
      if (this && typeof this === "object" && this !== event) {
        mqlEventSlots.set(this, slot);
        Object.getOwnPropertyNames(event).forEach(
          function (key) {
            try {
              Object.defineProperty(this, key,
                Object.getOwnPropertyDescriptor(event, key));
            } catch (e) { /* ignore */ }
          }.bind(this));
      }
      return event;
    };
  MediaQueryListEventCtor.prototype =
    MediaQueryListEventProto;
  Object.setPrototypeOf(MediaQueryListEventCtor, G.Event);
  Object.defineProperty(MediaQueryListEventProto,
    "constructor", {
      value: MediaQueryListEventCtor, writable: true,
      configurable: true
    });
  setTag(MediaQueryListEventProto, "MediaQueryListEvent");
  ["matches", "media"].forEach(function (name) {
    defGetter(MediaQueryListEventProto, name, function () {
      var slot = mqlEventSlots.get(this);
      if (!slot) {
        throw brandError("MediaQueryListEvent", name);
      }
      return slot[name];
    });
  });
  defGlobal("MediaQueryListEvent",
            MediaQueryListEventCtor);
  function matchMediaFn(query) {
    if (mqlRegistry.length === 0) ensureMqlResizeListener();
    var media = domString(query);
    var mql = Object.create(MediaQueryListProto);
    mqlSlots.set(mql, {
      media: media, listeners: [], onchange: null,
      lastMatches: evaluateMediaQuery(media)
    });
    mqlRegistry.push(mql);
    return mql;
  }
  Object.defineProperty(matchMediaFn, "name",
                        { value: "matchMedia" });
  Object.defineProperty(matchMediaFn, "length",
                        { value: 1 });
  Object.defineProperty(G, "matchMedia", {
    value: matchMediaFn, writable: true, configurable: true,
    enumerable: true
  });
  // Change events fire on window resize (the renderer
  // dispatches resize after set_viewport); matches itself
  // is always evaluated live.
  var mqlResizeGeneration = 0;
  function ensureMqlResizeListener() {
    // Re-registered when the registry empties (realm reset
    // clears window listeners in tok-js); generation guard
    // stops stale registrations double-firing.
    var generation = ++mqlResizeGeneration;
    try {
      G.addEventListener("resize", function () {
        if (generation !== mqlResizeGeneration) return;
        mqlRegistry.slice().forEach(function (mql) {
        var slot = mqlSlots.get(mql);
        if (!slot || slot.listeners.length === 0) return;
        var now = evaluateMediaQuery(slot.media);
        if (now === slot.lastMatches) return;
        slot.lastMatches = now;
          mql.dispatchEvent(new MediaQueryListEventCtor(
            "change", { matches: now, media: slot.media }));
        });
      });
    } catch (e) { /* no window listeners */ }
  }
  // Registered lazily on first matchMedia so realms that
  // never query media carry no extra window listener.

  // ---------- CSSStyleSheet / CSSRule family ----------
  var MediaListProto = Object.create(Object.prototype);
  var MediaListCtor = illegalCtor("MediaList",
                                  MediaListProto);
  defGlobal("MediaList", MediaListCtor);
  fixHasInstance(MediaListCtor);
  var mediaListSlots = new WeakMap();
  function mediaListItems(slot) {
    var text = slot.getText();
    if (!text) return [];
    return splitTopLevel(text, ",").map(function (part) {
      return part.trim();
    }).filter(function (part) { return part !== ""; });
  }
  function makeMediaList(getText, setText) {
    var slot = { getText: getText, setText: setText };
    var proxy = makeListProxy(MediaListProto, function () {
      return mediaListItems(slot);
    });
    mediaListSlots.set(proxy, slot);
    return proxy;
  }
  function mediaListSlot(self, member) {
    var slot = mediaListSlots.get(self);
    if (!slot) throw brandError("MediaList", member);
    return slot;
  }
  defAccessor(MediaListProto, "mediaText",
    function () {
      return mediaListSlot(this, "mediaText").getText() || "";
    },
    function (v) {
      mediaListSlot(this, "mediaText")
        .setText(domString(v));
    });
  defMethod(MediaListProto, "appendMedium",
    function (medium) {
      var slot = mediaListSlot(this, "appendMedium");
      var text = domString(medium).trim();
      var items = mediaListItems(slot).filter(
        function (item) { return item !== text; });
      items.push(text);
      slot.setText(items.join(", "));
    }, 1);
  defMethod(MediaListProto, "deleteMedium",
    function (medium) {
      var slot = mediaListSlot(this, "deleteMedium");
      var text = domString(medium).trim();
      var items = mediaListItems(slot);
      if (items.indexOf(text) < 0) {
        throw domError("NotFoundError",
          "MediaList.deleteMedium: medium not found");
      }
      slot.setText(items.filter(function (item) {
        return item !== text;
      }).join(", "));
    }, 1);
  defineListProto("MediaList", MediaListProto);

  var StyleSheetProto = Object.create(Object.prototype);
  var StyleSheetCtor = illegalCtor("StyleSheet",
                                   StyleSheetProto);
  defGlobal("StyleSheet", StyleSheetCtor);
  var sheetSlots = new WeakMap();
  function sheetSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? sheetSlots.get(self) : undefined;
    if (!slot) throw brandError("CSSStyleSheet", member);
    return slot;
  }
  // Rule interfaces.
  var CSSRuleProto = Object.create(Object.prototype);
  var CSSRuleCtor = illegalCtor("CSSRule", CSSRuleProto);
  defGlobal("CSSRule", CSSRuleCtor);
  var CSS_RULE_CONSTANTS = {
    STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3,
    MEDIA_RULE: 4, FONT_FACE_RULE: 5, PAGE_RULE: 6,
    KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8,
    NAMESPACE_RULE: 10, COUNTER_STYLE_RULE: 11,
    SUPPORTS_RULE: 12, DOCUMENT_RULE: 13,
    FONT_FEATURE_VALUES_RULE: 14, VIEWPORT_RULE: 15,
    REGION_STYLE_RULE: 16
  };
  Object.keys(CSS_RULE_CONSTANTS).forEach(function (name) {
    [CSSRuleCtor, CSSRuleProto].forEach(function (obj) {
      try {
        Object.defineProperty(obj, name, {
          value: CSS_RULE_CONSTANTS[name], writable: false,
          enumerable: true, configurable: false
        });
      } catch (e) { /* already constant */ }
    });
  });
  var ruleSlots = new WeakMap();
  function ruleSlot(self, member) {
    var slot = (self && typeof self === "object")
      ? ruleSlots.get(self) : undefined;
    if (!slot) throw brandError("CSSRule", member);
    return slot;
  }
  defGetter(CSSRuleProto, "type", function () {
    return ruleSlot(this, "type").type;
  });
  defAccessor(CSSRuleProto, "cssText",
    function () { return ruleSlot(this, "cssText").cssText; },
    function (v) {
      var slot = ruleSlot(this, "cssText");
      slot.setCssText(domString(v));
    });
  defGetter(CSSRuleProto, "parentRule", function () {
    return ruleSlot(this, "parentRule").parentRule || null;
  });
  defGetter(CSSRuleProto, "parentStyleSheet", function () {
    return ruleSlot(this, "parentStyleSheet")
      .parentStyleSheet || null;
  });
  function ruleInterface(name, parentProto, parentCtor,
                         fields) {
    var proto = Object.create(parentProto);
    var ctor = illegalCtor(name, proto);
    Object.setPrototypeOf(ctor, parentCtor);
    defGlobal(name, ctor);
    (fields || []).forEach(function (field) {
      if (typeof field === "string") {
        defGetter(proto, field, function () {
          return ruleSlot(this, field)[field];
        });
      }
    });
    return { proto: proto, ctor: ctor };
  }
  var CSSStyleRuleIface = ruleInterface("CSSStyleRule",
    CSSRuleProto, CSSRuleCtor, []);
  var CSSConditionRuleIface = ruleInterface(
    "CSSConditionRule", CSSRuleProto, CSSRuleCtor,
    ["conditionText"]);
  var CSSMediaRuleIface = ruleInterface("CSSMediaRule",
    CSSConditionRuleIface.proto, CSSConditionRuleIface.ctor,
    []);
  var CSSSupportsRuleIface = ruleInterface("CSSSupportsRule",
    CSSConditionRuleIface.proto, CSSConditionRuleIface.ctor,
    []);
  var CSSImportRuleIface = ruleInterface("CSSImportRule",
    CSSRuleProto, CSSRuleCtor, ["href", "layerName",
                                "supportsText"]);
  var CSSFontFaceRuleIface = ruleInterface("CSSFontFaceRule",
    CSSRuleProto, CSSRuleCtor, []);
  var CSSPageRuleIface = ruleInterface("CSSPageRule",
    CSSRuleProto, CSSRuleCtor, []);
  var CSSKeyframesRuleIface = ruleInterface(
    "CSSKeyframesRule", CSSRuleProto, CSSRuleCtor, []);
  var CSSKeyframeRuleIface = ruleInterface("CSSKeyframeRule",
    CSSRuleProto, CSSRuleCtor, []);
  var CSSNamespaceRuleIface = ruleInterface(
    "CSSNamespaceRule", CSSRuleProto, CSSRuleCtor,
    ["namespaceURI", "prefix"]);
  var CSSCharsetRuleIface = ruleInterface("CSSCharsetRule",
    CSSRuleProto, CSSRuleCtor, ["encoding"]);
  // selectorText / keyText / name accessors (writable).
  defAccessor(CSSStyleRuleIface.proto, "selectorText",
    function () {
      return ruleSlot(this, "selectorText").selectorText;
    },
    function (v) {
      var slot = ruleSlot(this, "selectorText");
      slot.selectorText = domString(v).trim();
      slot.rebuild();
    });
  defAccessor(CSSPageRuleIface.proto, "selectorText",
    function () {
      return ruleSlot(this, "selectorText").selectorText;
    },
    function (v) {
      var slot = ruleSlot(this, "selectorText");
      slot.selectorText = domString(v).trim();
      slot.rebuild();
    });
  defAccessor(CSSKeyframeRuleIface.proto, "keyText",
    function () { return ruleSlot(this, "keyText").keyText; },
    function (v) {
      var slot = ruleSlot(this, "keyText");
      slot.keyText = domString(v).trim();
      slot.rebuild();
    });
  defAccessor(CSSKeyframesRuleIface.proto, "name",
    function () { return ruleSlot(this, "name").name; },
    function (v) {
      var slot = ruleSlot(this, "name");
      slot.name = domString(v).trim();
      slot.rebuild();
    });
  // Rule style declarations, backed by the rule body.
  function ruleStyle(slot) {
    if (slot.styleProxy) return slot.styleProxy;
    var ruleRef = { rule: slot.ruleObj };
    var proxy = makeStyleProxy({
      native: null, element: null, computed: null,
      rule: {
        rule: slot.ruleObj,
        decls: function () {
          return parseDecls(slot.bodyText);
        },
        write: function (decls) {
          slot.bodyText = serializeDecls(decls);
          slot.rebuild();
        }
      }
    });
    void ruleRef;
    slot.styleProxy = proxy;
    return proxy;
  }
  [CSSStyleRuleIface, CSSFontFaceRuleIface,
   CSSPageRuleIface, CSSKeyframeRuleIface]
  .forEach(function (iface) {
    defGetter(iface.proto, "style", function () {
      return ruleStyle(ruleSlot(this, "style"));
    });
  });
  defGetter(CSSMediaRuleIface.proto, "media", function () {
    var slot = ruleSlot(this, "media");
    if (!slot.mediaList) {
      slot.mediaList = makeMediaList(
        function () { return slot.conditionText; },
        function (text) {
          slot.conditionText = text;
          slot.rebuild();
        });
    }
    return slot.mediaList;
  });
  defGetter(CSSImportRuleIface.proto, "media", function () {
    var slot = ruleSlot(this, "media");
    if (!slot.mediaList) {
      slot.mediaList = makeMediaList(
        function () { return slot.mediaText || ""; },
        function (text) {
          slot.mediaText = text;
          slot.rebuild();
        });
    }
    return slot.mediaList;
  });
  defGetter(CSSImportRuleIface.proto, "styleSheet",
    function () {
      ruleSlot(this, "styleSheet");
      return null;
    });
  // CSSRuleList
  var CSSRuleListProto = Object.create(Object.prototype);
  var CSSRuleListCtor = illegalCtor("CSSRuleList",
                                    CSSRuleListProto);
  defGlobal("CSSRuleList", CSSRuleListCtor);
  fixHasInstance(CSSRuleListCtor);
  defineListProto("CSSRuleList", CSSRuleListProto);
  function makeRuleList(itemsFn) {
    return makeListProxy(CSSRuleListProto, itemsFn);
  }
  [CSSConditionRuleIface, CSSKeyframesRuleIface]
  .forEach(function (iface) {
    defGetter(iface.proto, "cssRules", function () {
      var slot = ruleSlot(this, "cssRules");
      return makeRuleList(function () {
        return slot.childRules();
      });
    });
  });
  defMethod(CSSConditionRuleIface.proto, "insertRule",
    function (rule, index) {
      var slot = ruleSlot(this, "insertRule");
      return slot.insertChildRule(domString(rule), index);
    }, 1);
  defMethod(CSSConditionRuleIface.proto, "deleteRule",
    function (index) {
      ruleSlot(this, "deleteRule").deleteChildRule(index);
    }, 1);
  defMethod(CSSKeyframesRuleIface.proto, "appendRule",
    function (rule) {
      var slot = ruleSlot(this, "appendRule");
      slot.insertChildRule(domString(rule),
                           slot.childRules().length);
    }, 1);
  defMethod(CSSKeyframesRuleIface.proto, "deleteRule",
    function (select) {
      var slot = ruleSlot(this, "deleteRule");
      var wanted = domString(select).trim();
      var children = slot.childRules();
      for (var i = 0; i < children.length; i++) {
        if (ruleSlots.get(children[i]).keyText === wanted) {
          slot.deleteChildRule(i);
          return;
        }
      }
    }, 1);
  defMethod(CSSKeyframesRuleIface.proto, "findRule",
    function (select) {
      var slot = ruleSlot(this, "findRule");
      var wanted = domString(select).trim();
      var children = slot.childRules();
      for (var i = 0; i < children.length; i++) {
        if (ruleSlots.get(children[i]).keyText === wanted) {
          return children[i];
        }
      }
      return null;
    }, 1);

  // Stylesheet text -> rule slots. One level of nesting is
  // materialised eagerly (condition/keyframes children);
  // deeper text round-trips through cssText.
  function splitRuleTexts(text) {
    var src = String(text || "")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    var rules = [];
    var i = 0;
    while (i < src.length) {
      while (i < src.length && /\s/.test(src[i])) i++;
      if (i >= src.length) break;
      var brace = src.indexOf("{", i);
      var semi = src.indexOf(";", i);
      if (semi >= 0 && (brace < 0 || semi < brace) &&
          src[i] === "@") {
        rules.push(src.slice(i, semi + 1).trim());
        i = semi + 1;
        continue;
      }
      if (brace < 0) break;
      var depth = 0;
      var quote = "";
      var j = brace;
      for (; j < src.length; j++) {
        var ch = src[j];
        if (quote) {
          if (ch === "\\") j++;
          else if (ch === quote) quote = "";
          continue;
        }
        if (ch === '"' || ch === "'") quote = ch;
        else if (ch === "{") depth++;
        else if (ch === "}") {
          depth--;
          if (depth === 0) { j++; break; }
        }
      }
      rules.push(src.slice(i, j).trim());
      i = j;
    }
    return rules.filter(function (r) { return r !== ""; });
  }
  function parseRule(cssText, parentStyleSheet, parentRule,
                     commit) {
    var text = String(cssText || "").trim();
    var slot = {
      cssText: text, type: 1, selectorText: "",
      conditionText: "", bodyText: "", href: "",
      layerName: null, supportsText: null,
      namespaceURI: "", prefix: "", encoding: "",
      keyText: "", name: "", mediaText: "",
      atName: "", prelude: "", statement: false,
      parentStyleSheet: parentStyleSheet || null,
      parentRule: parentRule || null,
      styleProxy: null, mediaList: null, ruleObj: null,
      childrenCache: null, childrenText: null,
      commit: commit || function () {}
    };
    var brace = text.indexOf("{");
    var prelude = brace >= 0 ? text.slice(0, brace).trim()
                             : text.replace(/;$/, "").trim();
    var body = "";
    if (brace >= 0) {
      var close = text.lastIndexOf("}");
      body = close > brace ? text.slice(brace + 1, close)
                           : text.slice(brace + 1);
    }
    slot.bodyText = body.trim();
    var iface = CSSStyleRuleIface;
    var at = /^@([a-z-]+)\s*/i.exec(prelude);
    if (at) {
      var atName = at[1].toLowerCase();
      var rest = prelude.slice(at[0].length).trim();
      if (atName === "media") {
        slot.type = 4;
        slot.conditionText = rest;
        iface = CSSMediaRuleIface;
      } else if (atName === "supports") {
        slot.type = 12;
        slot.conditionText = rest;
        iface = CSSSupportsRuleIface;
      } else if (atName === "import") {
        slot.type = 3;
        var hrefMatch =
          /url\(\s*["']?([^"')]+)["']?\s*\)/.exec(rest) ||
          /["']([^"']+)["']/.exec(rest);
        slot.href = hrefMatch ? hrefMatch[1] : "";
        slot.mediaText = rest
          .replace(/url\(\s*["']?[^"')]+["']?\s*\)/, "")
          .replace(/["'][^"']*["']/, "").trim();
        iface = CSSImportRuleIface;
      } else if (atName === "font-face") {
        slot.type = 5;
        iface = CSSFontFaceRuleIface;
      } else if (atName === "page") {
        slot.type = 6;
        slot.selectorText = rest;
        iface = CSSPageRuleIface;
      } else if (atName === "keyframes" ||
                 atName === "-webkit-keyframes") {
        slot.type = 7;
        slot.name = rest;
        iface = CSSKeyframesRuleIface;
      } else if (atName === "charset") {
        slot.type = 2;
        slot.encoding = rest.replace(/["']/g, "");
        iface = CSSCharsetRuleIface;
      } else if (atName === "namespace") {
        slot.type = 10;
        var nsParts = rest.split(/\s+/);
        if (nsParts.length > 1) {
          slot.prefix = nsParts[0];
          slot.namespaceURI =
            nsParts[1].replace(/url\(|\)|["']/g, "");
        } else {
          slot.namespaceURI =
            rest.replace(/url\(|\)|["']/g, "");
        }
        iface = CSSNamespaceRuleIface;
      } else if (G.__plutoExtraRuleTypes &&
                 G.__plutoExtraRuleTypes[atName]) {
        // Round R18 rule tail (typed_om_family.js
        // registers counter-style/property/layer/
        // container/scope/... prototypes here; lazy
        // lookup so install order does not matter).
        var extra = G.__plutoExtraRuleTypes[atName];
        slot.type = extra.type;
        slot.atName = atName;
        slot.prelude = rest.replace(/;$/, "").trim();
        slot.name = slot.prelude;
        slot.statement = brace < 0;
        if (extra.condition) {
          slot.conditionText = slot.prelude;
        }
        iface = { proto: slot.statement &&
                  extra.statementProto
                  ? extra.statementProto : extra.proto };
      } else if (atName === "counter-style") {
        slot.type = 11;
        slot.name = rest;
      } else {
        slot.type = 0;
        slot.selectorText = prelude;
      }
    } else if (parentRule &&
               ruleSlots.get(parentRule) &&
               ruleSlots.get(parentRule).type === 7) {
      slot.type = 8;
      slot.keyText = prelude;
      iface = CSSKeyframeRuleIface;
    } else {
      slot.type = 1;
      slot.selectorText = prelude;
    }
    slot.rebuild = function () {
      if (slot.type === 1) {
        slot.cssText = slot.selectorText + " { " +
          serializeDecls(parseDecls(slot.bodyText)) + " }";
      } else if (slot.type === 4 || slot.type === 12) {
        slot.cssText = "@" +
          (slot.type === 4 ? "media" : "supports") + " " +
          slot.conditionText + " { " + slot.bodyText + " }";
      } else if (slot.type === 7) {
        slot.cssText = "@keyframes " + slot.name + " { " +
          slot.bodyText + " }";
      } else if (slot.type === 8) {
        slot.cssText = slot.keyText + " { " +
          serializeDecls(parseDecls(slot.bodyText)) + " }";
      } else if (slot.type === 5) {
        slot.cssText = "@font-face { " +
          serializeDecls(parseDecls(slot.bodyText)) + " }";
      } else if (slot.type === 6) {
        slot.cssText = "@page " + slot.selectorText +
          " { " + serializeDecls(parseDecls(slot.bodyText)) +
          " }";
      } else if (slot.type === 3) {
        slot.cssText = "@import url(\"" + slot.href + "\")" +
          (slot.mediaText ? " " + slot.mediaText : "") + ";";
      } else if (slot.atName) {
        slot.cssText = "@" + slot.atName +
          (slot.prelude ? " " + slot.prelude : "") +
          (slot.statement ? ";"
            : " { " + slot.bodyText + " }");
      }
      slot.commit(slot);
    };
    slot.setCssText = function (value) {
      var parsed = parseRule(value, slot.parentStyleSheet,
                             slot.parentRule, slot.commit);
      var parsedSlot = ruleSlots.get(parsed);
      Object.keys(parsedSlot).forEach(function (key) {
        if (key !== "ruleObj" && key !== "commit" &&
            key !== "rebuild" && key !== "setCssText" &&
            key !== "childRules" &&
            key !== "insertChildRule" &&
            key !== "deleteChildRule") {
          slot[key] = parsedSlot[key];
        }
      });
      slot.childrenCache = null;
      slot.commit(slot);
    };
    slot.childRules = function () {
      if (slot.childrenCache &&
          slot.childrenText === slot.bodyText) {
        return slot.childrenCache;
      }
      var children = splitRuleTexts(slot.bodyText).map(
        function (childText, index) {
          return parseRule(childText,
            slot.parentStyleSheet, slot.ruleObj,
            function (childSlot) {
              var texts = splitRuleTexts(slot.bodyText);
              texts[index] = childSlot.cssText;
              slot.bodyText = texts.join("\n");
              slot.childrenCache = null;
              slot.rebuild();
            });
        });
      slot.childrenCache = children;
      slot.childrenText = slot.bodyText;
      return children;
    };
    slot.insertChildRule = function (rule, index) {
      var texts = splitRuleTexts(slot.bodyText);
      var at = index === undefined ? texts.length
                                   : Number(index) >>> 0;
      if (at > texts.length) {
        throw domError("IndexSizeError",
          "Index out of bounds");
      }
      texts.splice(at, 0, rule.trim());
      slot.bodyText = texts.join("\n");
      slot.childrenCache = null;
      slot.rebuild();
      return at;
    };
    slot.deleteChildRule = function (index) {
      var texts = splitRuleTexts(slot.bodyText);
      var at = Number(index) >>> 0;
      if (at >= texts.length) {
        throw domError("IndexSizeError",
          "Index out of bounds");
      }
      texts.splice(at, 1);
      slot.bodyText = texts.join("\n");
      slot.childrenCache = null;
      slot.rebuild();
    };
    var obj = Object.create(iface.proto);
    slot.ruleObj = obj;
    ruleSlots.set(obj, slot);
    return obj;
  }
  var CSSStyleSheetProto = Object.create(StyleSheetProto);
  var nativeSheetCtor = typeof G.CSSStyleSheet === "function"
    ? G.CSSStyleSheet : null;
  if (nativeSheetCtor && nativeSheetCtor.prototype) {
    // Adopt the tok-js prototype so sheets the prelude
    // creates internally chain here.
    CSSStyleSheetProto = nativeSheetCtor.prototype;
    try {
      Object.setPrototypeOf(CSSStyleSheetProto,
                            StyleSheetProto);
    } catch (e) { /* ignore */ }
  }
  function sheetRules(slot) {
    var text = slot.getText();
    if (slot.rulesCache && slot.rulesText === text) {
      return slot.rulesCache;
    }
    var sheet = slot.sheetObj;
    var rules = splitRuleTexts(text).map(
      function (ruleText, index) {
        return parseRule(ruleText, sheet, null,
          function (ruleSlot) {
            var texts = splitRuleTexts(slot.getText());
            texts[index] = ruleSlot.cssText;
            slot.setText(texts.join("\n"));
            slot.rulesCache = null;
          });
      });
    slot.rulesCache = rules;
    slot.rulesText = text;
    return rules;
  }
  function sheetIsConstructed(slot) {
    // sheetForElement flips _constructed to false after
    // constructing through the family ctor (QuickJS), so
    // read it live rather than trusting adoption time.
    if (slot.sheetObj &&
        slot.sheetObj._constructed !== undefined) {
      return slot.sheetObj._constructed === true;
    }
    return !!slot.constructed;
  }
  function installSheetProto(proto) {
    // Setters exist so the native sheet factories
    // (api178.js / tok prelude, strict mode) can assign
    // href/ownerNode/media/... on a fresh sheet before
    // adoption; they write through the slot when adopted
    // and shadow as own properties before that.
    function sheetField(name, get, set) {
      defAccessor(proto, name,
        function () {
          var slot = sheetSlots.get(this);
          if (!slot) {
            var own = Object.getOwnPropertyDescriptor(
              this, name);
            return own ? own.value : get(null);
          }
          return get(slot);
        },
        function (v) {
          var slot = sheetSlots.get(this);
          if (!slot) {
            Object.defineProperty(this, name, {
              value: v, writable: true, configurable: true,
              enumerable: true
            });
            return;
          }
          set(slot, v);
        });
    }
    sheetField("type",
      function () { return "text/css"; },
      function () {});
    sheetField("href",
      function (slot) { return slot ? slot.href : null; },
      function (slot, v) { slot.href = v; });
    sheetField("ownerNode",
      function (slot) {
        return slot ? slot.ownerNode : null;
      },
      function (slot, v) { slot.ownerNode = v; });
    sheetField("parentStyleSheet",
      function () { return null; },
      function () {});
    sheetField("ownerRule",
      function () { return null; },
      function () {});
    sheetField("title",
      function (slot) { return slot ? slot.title : ""; },
      function (slot, v) { slot.title = domString(v); });
    sheetField("media",
      function (slot) {
        if (!slot) return null;
        if (!slot.mediaList) {
          slot.mediaList = makeMediaList(
            function () { return slot.mediaText; },
            function (text) { slot.mediaText = text; });
        }
        return slot.mediaList;
      },
      function (slot, v) {
        slot.mediaText = typeof v === "string" ? v
          : (v && typeof v.mediaText === "string"
             ? v.mediaText : "");
        slot.mediaList = null;
      });
    defAccessor(proto, "disabled",
      function () {
        var slot = sheetSlots.get(this);
        if (!slot) {
          var own = Object.getOwnPropertyDescriptor(
            this, "disabled");
          return own && "value" in own ? !!own.value
            : false;
        }
        return slot.getDisabled
          ? !!slot.getDisabled() : !!slot.disabled;
      },
      function (v) {
        var slot = sheetSlots.get(this);
        if (!slot) {
          // Native sheet ctor assigns disabled before
          // adoption; shadow it as an own property.
          Object.defineProperty(this, "disabled", {
            value: !!v, writable: true,
            configurable: true, enumerable: true
          });
          return;
        }
        if (slot.setDisabled) slot.setDisabled(!!v);
        else slot.disabled = !!v;
      });
    defGetter(proto, "cssRules", function () {
      var slot = sheetSlot(this, "cssRules");
      return makeRuleList(function () {
        return sheetRules(slot);
      });
    });
    defGetter(proto, "rules", function () {
      var slot = sheetSlot(this, "rules");
      return makeRuleList(function () {
        return sheetRules(slot);
      });
    });
    defMethod(proto, "insertRule", function (rule, index) {
      var slot = sheetSlot(this, "insertRule");
      var texts = splitRuleTexts(slot.getText());
      var at = index === undefined ? texts.length
                                   : Number(index) >>> 0;
      if (at > texts.length) {
        throw domError("IndexSizeError",
          "Index out of bounds");
      }
      var parsed = splitRuleTexts(domString(rule));
      if (parsed.length !== 1) {
        throw domError("SyntaxError",
          "CSSStyleSheet.insertRule: invalid rule");
      }
      texts.splice(at, 0, parsed[0]);
      slot.setText(texts.join("\n"));
      slot.rulesCache = null;
      return at;
    }, 1);
    defMethod(proto, "deleteRule", function (index) {
      var slot = sheetSlot(this, "deleteRule");
      var texts = splitRuleTexts(slot.getText());
      var at = Number(index) >>> 0;
      if (at >= texts.length) {
        throw domError("IndexSizeError",
          "Index out of bounds");
      }
      texts.splice(at, 1);
      slot.setText(texts.join("\n"));
      slot.rulesCache = null;
    }, 1);
    defMethod(proto, "replaceSync", function (text) {
      var slot = sheetSlot(this, "replaceSync");
      if (!sheetIsConstructed(slot)) {
        throw domError("NotAllowedError",
          "CSSStyleSheet.replaceSync: sheet is not " +
          "constructed");
      }
      slot.setText(domString(text));
      slot.rulesCache = null;
    }, 1);
    defMethod(proto, "replace", function (text) {
      var slot = sheetSlot(this, "replace");
      if (!sheetIsConstructed(slot)) {
        return Promise.reject(domError("NotAllowedError",
          "CSSStyleSheet.replace: sheet is not " +
          "constructed"));
      }
      slot.setText(domString(text));
      slot.rulesCache = null;
      return Promise.resolve(this);
    }, 1);
    defMethod(proto, "addRule",
      function (selector, style, index) {
        sheetSlot(this, "addRule");
        return this.insertRule(
          domString(selector) + " { " +
            domString(style) + " }",
          index === undefined ? undefined : index);
      }, 2);
    defMethod(proto, "removeRule", function (index) {
      sheetSlot(this, "removeRule");
      this.deleteRule(index === undefined ? 0 : index);
    }, 0);
  }
  installSheetProto(CSSStyleSheetProto);
  function adoptSheet(sheet) {
    if (!sheet || typeof sheet !== "object") return sheet;
    var existing = sheetSlots.get(sheet);
    if (existing) return sheet;
    // Capture the native sheet shape (api178.js /
    // tok prelude sheetForElement + constructed sheets):
    // _text may be an accessor over the owner element.
    var textDesc =
      Object.getOwnPropertyDescriptor(sheet, "_text");
    var disabledDesc =
      Object.getOwnPropertyDescriptor(sheet, "disabled");
    // Read own properties only: the prototype accessors
    // brand-check against slots that do not exist yet.
    function ownValue(name) {
      var desc =
        Object.getOwnPropertyDescriptor(sheet, name);
      return desc && "value" in desc ? desc.value
        : undefined;
    }
    var ownMedia = ownValue("media");
    var slot = {
      sheetObj: sheet,
      constructed: ownValue("_constructed") === true,
      ownerNode: ownValue("ownerNode") ||
        ownValue("_ownerNode") || null,
      href: ownValue("href") === undefined
        ? null : ownValue("href"),
      title: ownValue("title") || "",
      mediaText: typeof ownMedia === "string" ? ownMedia
        : (ownMedia &&
           typeof ownMedia.mediaText === "string"
           ? ownMedia.mediaText : ""),
      disabled: disabledDesc && "value" in disabledDesc
        ? !!disabledDesc.value : false,
      getDisabled: disabledDesc && disabledDesc.get
        ? function () { return disabledDesc.get.call(sheet); }
        : null,
      setDisabled: disabledDesc && disabledDesc.set
        ? function (v) { disabledDesc.set.call(sheet, v); }
        : null,
      mediaList: null, rulesCache: null, rulesText: null,
      getText: function () {
        if (textDesc && textDesc.get) {
          return textDesc.get.call(sheet) || "";
        }
        return sheet._text || "";
      },
      setText: function (text) {
        if (textDesc && textDesc.set) {
          textDesc.set.call(sheet, text);
        } else {
          sheet._text = text;
        }
        slot.rulesCache = null;
        if (slot.onTextChange) slot.onTextChange();
      },
      onTextChange: null
    };
    sheetSlots.set(sheet, slot);
    var sheetProto = Object.getPrototypeOf(sheet);
    var protoOk = false;
    while (sheetProto) {
      if (sheetProto === CSSStyleSheetProto) {
        protoOk = true;
        break;
      }
      sheetProto = Object.getPrototypeOf(sheetProto);
    }
    if (!protoOk) {
      try {
        Object.setPrototypeOf(sheet, CSSStyleSheetProto);
      } catch (e) { /* ignore */ }
    }
    // Own data properties would shadow the prototype
    // accessors; _text/_constructed/_ownerNode stay as the
    // native backing store (adopted-sheet sync reads them).
    ["href", "title", "media", "type",
     "parentStyleSheet", "ownerNode"].forEach(
      function (name) {
        try { delete sheet[name]; } catch (e) {}
      });
    if (!disabledDesc || !disabledDesc.get) {
      try { delete sheet.disabled; } catch (e) {}
    }
    return sheet;
  }
  var adoptedSheetsByOwner = new WeakMap();
  function adoptSheetCached(sheet) {
    if (!sheet || typeof sheet !== "object") return sheet;
    var owner = sheet.ownerNode || sheet._ownerNode;
    if (owner && typeof owner === "object") {
      var cached = adoptedSheetsByOwner.get(owner);
      if (cached) {
        // Refresh the backing accessors from the fresh
        // native sheet (text/disabled live on the element).
        var slot = sheetSlots.get(cached);
        var freshDesc =
          Object.getOwnPropertyDescriptor(sheet, "_text");
        if (slot && freshDesc && freshDesc.get) {
          slot.getText = function () {
            return freshDesc.get.call(sheet) || "";
          };
          slot.setText = function (text) {
            if (freshDesc.set) freshDesc.set.call(sheet,
                                                  text);
            slot.rulesCache = null;
            if (slot.onTextChange) slot.onTextChange();
          };
        }
        return cached;
      }
      var adopted = adoptSheet(sheet);
      adoptedSheetsByOwner.set(owner, adopted);
      return adopted;
    }
    return adoptSheet(sheet);
  }
  var CSSStyleSheetCtor =
    function CSSStyleSheet(options) {
      requireNew(this, CSSStyleSheetCtor, "CSSStyleSheet");
      var sheet;
      if (nativeSheetCtor) {
        sheet = new nativeSheetCtor(options);
        try {
          Object.setPrototypeOf(sheet,
                                Object.getPrototypeOf(this));
        } catch (e) { /* ignore */ }
      } else {
        sheet = Object.create(
          Object.getPrototypeOf(this));
        sheet._constructed = true;
        sheet._text = "";
        sheet._ownerNode = null;
        sheet.href = null;
        sheet.title = "";
        sheet.disabled = false;
        sheet.media = { mediaText: "" };
        sheet.type = "text/css";
        sheet.parentStyleSheet = null;
      }
      var opts = (options && typeof options === "object")
        ? options : {};
      if (opts.media !== undefined) {
        sheet.media = {
          mediaText: typeof opts.media === "string"
            ? opts.media
            : String(opts.media.mediaText || "")
        };
      }
      if (opts.disabled !== undefined) {
        sheet.disabled = !!opts.disabled;
      }
      adoptSheet(sheet);
      var slot = sheetSlots.get(sheet);
      slot.constructed = true;
      // Adopted-sheet sync (api178) reads _text directly;
      // keep it current through the slot writer.
      return sheet;
    };
  CSSStyleSheetCtor.prototype = CSSStyleSheetProto;
  Object.setPrototypeOf(CSSStyleSheetCtor, StyleSheetCtor);
  Object.defineProperty(CSSStyleSheetProto, "constructor", {
    value: CSSStyleSheetCtor, writable: true,
    configurable: true
  });
  setTag(CSSStyleSheetProto, "CSSStyleSheet");
  defGlobal("CSSStyleSheet", CSSStyleSheetCtor);
  // StyleSheetList + document.styleSheets /
  // adoptedStyleSheets / element.sheet adoption.
  var StyleSheetListProto = Object.create(Object.prototype);
  var StyleSheetListCtor = illegalCtor("StyleSheetList",
                                       StyleSheetListProto);
  defGlobal("StyleSheetList", StyleSheetListCtor);
  fixHasInstance(StyleSheetListCtor);
  defineListProto("StyleSheetList", StyleSheetListProto);
  function wrapStyleSheetsGetter(owner, name) {
    var desc = Object.getOwnPropertyDescriptor(owner, name);
    if (!desc || !desc.get || desc.get.__plutoCssObs) {
      return;
    }
    var originalGet = desc.get;
    var cachedList = null;
    var get = function () {
      if (cachedList) return cachedList;
      var self = this;
      cachedList = makeListProxy(StyleSheetListProto,
        function () {
          var list = originalGet.call(self) || [];
          var out = [];
          for (var i = 0; i < list.length; i++) {
            out.push(adoptSheetCached(list[i]));
          }
          return out;
        });
      return cachedList;
    };
    get.__plutoCssObs = true;
    Object.defineProperty(owner, name, {
      configurable: true, enumerable: true, get: get
    });
  }
  function wrapAdoptedGetter(owner) {
    var desc = Object.getOwnPropertyDescriptor(
      owner, "adoptedStyleSheets");
    if (!desc || !desc.get || desc.get.__plutoCssObs) {
      return;
    }
    var originalGet = desc.get;
    var originalSet = desc.set;
    var get = function () {
      var list = originalGet.call(this) || [];
      return Object.freeze(list.map(function (sheet) {
        return adoptSheetCached(sheet);
      }));
    };
    get.__plutoCssObs = true;
    Object.defineProperty(owner, "adoptedStyleSheets", {
      configurable: true, enumerable: true,
      get: get,
      set: function (sheets) {
        var list = [];
        var length = sheets &&
            typeof sheets.length === "number"
          ? sheets.length : 0;
        for (var i = 0; i < length; i++) {
          var sheet = sheets[i];
          if (!(sheet instanceof CSSStyleSheetCtor)) {
            throw new TypeError("adoptedStyleSheets: " +
              "value is not a CSSStyleSheet");
          }
          adoptSheet(sheet);
          list.push(sheet);
        }
        if (originalSet) originalSet.call(this, list);
      }
    });
  }
  function wrapSheetGetter(proto) {
    var desc = Object.getOwnPropertyDescriptor(proto,
                                               "sheet");
    if (!desc || !desc.get || desc.get.__plutoCssObs) {
      return;
    }
    var originalGet = desc.get;
    var get = function () {
      var sheet = originalGet.call(this);
      return sheet ? adoptSheetCached(sheet) : sheet;
    };
    get.__plutoCssObs = true;
    Object.defineProperty(proto, "sheet", {
      configurable: true, enumerable: true, get: get
    });
  }
  function installLateCssSurface() {
    // QuickJS deferred api178 page surface defines
    // document.styleSheets / adoptedStyleSheets / element
    // .sheet on set_dom_host, after this family runs;
    // wrap whatever exists now (idempotent).
    try {
      var doc = G.document;
      if (doc) {
        wrapStyleSheetsGetter(doc, "styleSheets");
        wrapAdoptedGetter(doc);
      }
    } catch (e) { /* no document yet */ }
    if (typeof G.Document === "function" &&
        G.Document.prototype) {
      wrapStyleSheetsGetter(G.Document.prototype,
                            "styleSheets");
      wrapAdoptedGetter(G.Document.prototype);
    }
    ["HTMLStyleElement", "HTMLLinkElement"].forEach(
      function (name) {
        var ctor = G[name];
        if (typeof ctor === "function" && ctor.prototype) {
          wrapSheetGetter(ctor.prototype);
        }
      });
    if (typeof G.ShadowRoot === "function" &&
        G.ShadowRoot.prototype) {
      wrapAdoptedGetter(G.ShadowRoot.prototype);
    }
    // Deferred api178 may define getClientRects after the
    // family (when no native one existed at install):
    // wrap it so the list is a DOMRectList.
    try {
      var ep = G.Element && G.Element.prototype;
      if (ep && typeof ep.getClientRects === "function" &&
          !ep.getClientRects.__plutoCssObs) {
        var originalRects = ep.getClientRects;
        var wrappedRects = function () {
          var self = this;
          return makeListProxy(DOMRectListProto,
            function () {
              var list = originalRects.call(self) || [];
              var out = [];
              for (var i = 0; i < list.length; i++) {
                out.push(rectFromPlain(list[i]));
              }
              return out;
            });
        };
        wrappedRects.__plutoCssObs = true;
        Object.defineProperty(ep, "getClientRects", {
          value: wrappedRects, writable: true,
          configurable: true, enumerable: true
        });
      }
    } catch (e) { /* ignore */ }
  }
  installLateCssSurface();
  if (typeof G.__pluto_install_page178 === "function") {
    var originalInstallPage178 = G.__pluto_install_page178;
    G.__pluto_install_page178 = function () {
      var result = originalInstallPage178.apply(this,
                                                arguments);
      installLateCssSurface();
      return result;
    };
  }

  // ---------- Screen / VisualViewport ----------
  function adoptSingleton(instance, name, members,
                            parentProto) {
    if (!instance || typeof instance !== "object") {
      return null;
    }
    var proto = Object.create(parentProto ||
                              Object.prototype);
    var captured = {};
    members.forEach(function (member) {
      var desc = Object.getOwnPropertyDescriptor(instance,
                                               member);
      captured[member] = desc || null;
      if (desc && typeof desc.value === "function") {
        // Capture the function itself, not the descriptor
        // object: snapshot-restored closures lose desc.value.
        var fn = desc.value;
        defMethod(proto, member, function () {
          return fn.apply(instance, arguments);
        }, fn.length);
      } else if (desc && desc.get) {
        var getter = desc.get;
        var setter = desc.set;
        defAccessor(proto, member,
          function () { return getter.call(instance); },
          setter
            ? function (v) { setter.call(instance, v); }
            : undefined);
      } else {
        var stored = desc ? desc.value : undefined;
        defAccessor(proto, member,
          function () { return stored; },
          function (v) { stored = v; });
      }
    });
    var ctor = illegalCtor(name, proto);
    defGlobal(name, ctor);
    try {
      Object.setPrototypeOf(instance, proto);
    } catch (e) { /* ignore */ }
    members.forEach(function (member) {
      try { delete instance[member]; } catch (e) {}
    });
    return { proto: proto, ctor: ctor, captured: captured };
  }
  (function () {
    var orientation = G.screen && G.screen.orientation;
    if (orientation) {
      adoptSingleton(orientation, "ScreenOrientation", [
        "type", "angle", "onchange", "lock", "unlock",
        "addEventListener", "removeEventListener",
        "dispatchEvent"
      ], EventTargetProto);
    }
    if (G.screen) {
      adoptSingleton(G.screen, "Screen", [
        "width", "height", "availWidth", "availHeight",
        "colorDepth", "pixelDepth", "orientation"
      ], null);
    }
    if (G.visualViewport) {
      adoptSingleton(G.visualViewport, "VisualViewport", [
        "width", "height", "scale", "offsetLeft",
        "offsetTop", "pageLeft", "pageTop", "onresize",
        "onscroll", "addEventListener",
        "removeEventListener", "dispatchEvent"
      ], EventTargetProto);
    }
  })();

  // Shared with R18 typed_om_family.js (rule tail +
  // CSSStyleRule.styleMap): rule slot/style access and
  // declaration parsing, so the tail does not duplicate
  // the CSSOM machinery.
  Object.defineProperty(G, "__plutoCssomHelpers", {
    value: { ruleSlot: ruleSlot, ruleStyle: ruleStyle,
      parseDecls: parseDecls,
      serializeDecls: serializeDecls,
      makeRuleList: makeRuleList },
    writable: true, configurable: true
  });

  // ---------- reset (differential harness / navigation) --
  function resetCssObs() {
    perfTimeline.entries = [];
    perfTimeline.observers.slice().forEach(function (obs) {
      var slot = perfObserverSlots.get(obs);
      if (slot) {
        slot.types = {};
        slot.queue = [];
      }
    });
    perfTimeline.observers = [];
    perfTimeline.resourceBufferSize = 150;
    perfTimeline.navEntry = null;
    perfTimeline.navFields = null;
    if (perfTimeline.resetNavListeners) {
      perfTimeline.resetNavListeners();
    }
    mqlRegistry = [];
  }
  Object.defineProperty(G, "__plutoResetCssObs", {
    value: resetCssObs, writable: true, configurable: true
  });
  if (typeof G.__plutoResetStageL === "function") {
    var originalResetStageL = G.__plutoResetStageL;
    G.__plutoResetStageL = function () {
      resetCssObs();
      return originalResetStageL.apply(this, arguments);
    };
  }

  // ---------- final shape normalisation ----------
  var CTOR_LENGTHS = {
    CSSStyleDeclaration: 0, DOMTokenList: 0, Storage: 0,
    StorageManager: 0, IntersectionObserver: 1,
    MutationObserver: 1, ResizeObserver: 1,
    Performance: 0, PerformanceObserver: 1,
    PerformanceEntry: 0, PerformanceMark: 1,
    PerformanceMeasure: 0, PerformanceResourceTiming: 0,
    PerformanceNavigationTiming: 0,
    PerformanceObserverEntryList: 0,
    MediaQueryList: 0, MediaQueryListEvent: 1,
    DOMRect: 0, DOMRectReadOnly: 0, DOMRectList: 0,
    MutationRecord: 0, IntersectionObserverEntry: 0,
    ResizeObserverEntry: 0, ResizeObserverSize: 0,
    CSSStyleSheet: 0, CSSRule: 0, CSSStyleRule: 0,
    CSSConditionRule: 0, CSSMediaRule: 0,
    CSSSupportsRule: 0, CSSImportRule: 0,
    CSSFontFaceRule: 0, CSSPageRule: 0,
    CSSKeyframesRule: 0, CSSKeyframeRule: 0,
    CSSNamespaceRule: 0, CSSCharsetRule: 0,
    StyleSheet: 0, StyleSheetList: 0, CSSRuleList: 0,
    MediaList: 0, Screen: 0, VisualViewport: 0,
    ScreenOrientation: 0
  };
  Object.keys(CTOR_LENGTHS).forEach(function (name) {
    var ctor = normalizeCtor(name, CTOR_LENGTHS[name]);
    if (ctor && ctor.prototype) {
      normalizeMembers(ctor.prototype);
    }
  });
  if (typeof G.StorageEvent === "function") {
    if (typeof G.Event === "function") {
      try {
        Object.setPrototypeOf(G.StorageEvent, G.Event);
      } catch (e) { /* ignore */ }
    }
    normalizeCtor("StorageEvent", 1);
    normalizeMembers(G.StorageEvent.prototype);
  }
})();

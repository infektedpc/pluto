// DOM core + events interface shape (round R3, Erin
// 2026-12-18): Window / Document / Element / HTMLElement /
// Node / EventTarget / Event + subclasses / Navigator /
// Location / History / NodeList / HTMLCollection /
// DocumentFragment / tag interfaces / CharacterData /
// Text / Comment / Attr / NamedNodeMap.
//
// ONE implementation, run verbatim in both engines (the
// xml_family.js precedent): QuickJS installs it after
// xml_family.js (bindings/api178.rs), tok-js evals it as
// prelude part 14 (build.rs). The native layers provide the
// real prototype objects and wrapper identity (HTMLElement /
// CharacterData / HTMLDocument intermediates landed in
// bindings/dom.rs + tok/dom_prelude.js this round); this
// file finishes the observable interface shape identically
// in both engines: constructor presence/name/length,
// prototype chains, instanceof, Symbol.toStringTag,
// prototype-vs-instance members, descriptors, illegal
// constructors, live NodeList/HTMLCollection/NamedNodeMap
// identity, and event fields as prototype accessors over a
// hidden slot (no own enumerable fields, no __pluto leaks).
//
// Known partials: event field setters exist (internal
// dispatch writes through them), so page assignment to a
// readonly field stores instead of failing; window's
// addEventListener/removeEventListener/dispatchEvent stay
// own properties of the global object; several instance
// members (navigator/location/history/document extras)
// remain own properties shadowed over delegating prototype
// accessors; worker realms skip this file (no Node global).
(function () {
  "use strict";
  var G = globalThis;
  if (typeof G.Node === "undefined" ||
      typeof G.Element === "undefined" ||
      typeof G.Document === "undefined" ||
      typeof G.Event === "undefined" ||
      typeof G.EventTarget === "undefined") {
    return; // worker realms: no DOM core surface
  }

  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: false
    });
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
    Object.defineProperty(proto, Symbol.toStringTag, {
      value: name, configurable: true
    });
    return ctor;
  }
  // tok-js instanceof mis-walks Proxy prototype chains
  // (any collection proxy matched any interface), so the
  // proxy-backed interfaces carry a correct @@hasInstance
  // in both engines (identical observable shape).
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
  function setTag(proto, name) {
    try {
      Object.defineProperty(proto, Symbol.toStringTag, {
        value: name, configurable: true
      });
    } catch (e) { /* frozen proto: leave it */ }
  }
  function isIndex(prop) {
    if (typeof prop !== "string" || prop === "") return false;
    var n = Number(prop);
    return String(n) === prop && n >= 0 &&
      Math.floor(n) === n && n < 4294967295;
  }
  function domError(name, message) {
    if (typeof G.DOMException === "function") {
      return new G.DOMException(message, name);
    }
    var e = new Error(message);
    e.name = name;
    return e;
  }
  // WebIDL descriptor shape for an interface object +
  // prototype: global non-enumerable, prototype
  // non-writable/non-enumerable/non-configurable,
  // prototype.constructor + @@toStringTag in place.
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
  // WebIDL member descriptors on a prototype: operations
  // and attributes are enumerable + configurable (methods
  // also writable). Internal __pluto members and the
  // constructor stay non-enumerable.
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
  function defineConstant(obj, name, value) {
    try {
      Object.defineProperty(obj, name, {
        value: value, writable: false, enumerable: true,
        configurable: false
      });
    } catch (e) { /* already constant */ }
  }
  function defMethod(proto, name, fn) {
    Object.defineProperty(proto, name, {
      value: fn, writable: true, configurable: true,
      enumerable: true
    });
  }
  function defGetter(proto, name, get) {
    Object.defineProperty(proto, name, {
      get: get, configurable: true, enumerable: true
    });
  }
  function defAccessor(proto, name, get, set) {
    Object.defineProperty(proto, name, {
      get: get, set: set, configurable: true,
      enumerable: true
    });
  }

  var NodeProto = G.Node.prototype;
  var ElementProto = G.Element.prototype;
  var HTMLElementProto = G.HTMLElement.prototype;
  var DocumentProto = G.Document.prototype;
  var EventTargetProto = G.EventTarget.prototype;
  var EventProto = G.Event.prototype;

  // ---------- constants ----------
  var NODE_CONSTANTS = {
    ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3,
    CDATA_SECTION_NODE: 4, ENTITY_REFERENCE_NODE: 5,
    ENTITY_NODE: 6, PROCESSING_INSTRUCTION_NODE: 7,
    COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
    NOTATION_NODE: 12
  };
  Object.keys(NODE_CONSTANTS).forEach(function (name) {
    defineConstant(G.Node, name, NODE_CONSTANTS[name]);
    defineConstant(NodeProto, name, NODE_CONSTANTS[name]);
  });
  var EVENT_CONSTANTS = {
    NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2,
    BUBBLING_PHASE: 3
  };
  Object.keys(EVENT_CONSTANTS).forEach(function (name) {
    defineConstant(G.Event, name, EVENT_CONSTANTS[name]);
    defineConstant(EventProto, name, EVENT_CONSTANTS[name]);
  });
  if (typeof G.KeyboardEvent === "function") {
    var KB_CONSTANTS = {
      DOM_KEY_LOCATION_STANDARD: 0, DOM_KEY_LOCATION_LEFT: 1,
      DOM_KEY_LOCATION_RIGHT: 2, DOM_KEY_LOCATION_NUMPAD: 3
    };
    Object.keys(KB_CONSTANTS).forEach(function (name) {
      defineConstant(G.KeyboardEvent, name, KB_CONSTANTS[name]);
      defineConstant(G.KeyboardEvent.prototype, name,
                     KB_CONSTANTS[name]);
    });
  }

  // ---------- event fields as prototype accessors ----------
  // Fields live in a hidden WeakMap slot; the constructor
  // and dispatch assignments (this.type = ..., event.target
  // = ...) write through the setters, reads come back
  // through the getters. Own enumerable keys on an event
  // are therefore empty, matching WebIDL.
  var eventSlots = new WeakMap();
  function eventSlot(self, create) {
    var slot = eventSlots.get(self);
    if (!slot && create) {
      slot = {};
      eventSlots.set(self, slot);
    }
    return slot;
  }
  function defineEventField(proto, name, fallback) {
    var existing = Object.getOwnPropertyDescriptor(proto, name);
    if (existing && existing.get &&
        existing.get.__plutoEventField) return;
    var get = function () {
      if (!this || typeof this !== "object" ||
          !(this instanceof G.Event)) {
        throw new TypeError(
          "Event." + name + " called on incompatible receiver");
      }
      var slot = eventSlot(this, false);
      if (slot && name in slot) return slot[name];
      return fallback;
    };
    get.__plutoEventField = true;
    try {
      Object.defineProperty(get, "name",
        { value: "get " + name });
    } catch (e) { /* ignore */ }
    var set = function (value) {
        if (!this || typeof this !== "object") return;
        eventSlot(this, true)[name] = value;
      };
    try {
      Object.defineProperty(set, "name",
        { value: "set " + name });
    } catch (e) { /* ignore */ }
    Object.defineProperty(proto, name, {
      get: get,
      set: set,
      configurable: true,
      enumerable: name.indexOf("__pluto") !== 0
    });
  }
  var EVENT_FIELDS = {
    Event: ["type", "bubbles", "cancelable", "composed",
      "isTrusted", "target", "srcElement", "currentTarget",
      "eventPhase", "defaultPrevented", "timeStamp",
      "__pluto_cancel_bubble", "__pluto_initialized",
      "__pluto_dispatching", "__pluto_stop_immediate",
      "__pluto_in_passive", "__pluto_path",
      "__pluto_mouse_event"],
    UIEvent: ["view", "detail"],
    MouseEvent: ["screenX", "screenY", "clientX", "clientY",
      "ctrlKey", "shiftKey", "altKey", "metaKey", "button",
      "buttons", "relatedTarget"],
    KeyboardEvent: ["key", "code", "location", "repeat",
      "isComposing", "ctrlKey", "shiftKey", "altKey",
      "metaKey", "charCode", "keyCode", "which"],
    PointerEvent: ["pointerId", "width", "height",
      "pressure", "tangentialPressure", "tiltX", "tiltY",
      "twist", "pointerType", "isPrimary"],
    CustomEvent: ["detail"],
    MessageEvent: ["data", "origin", "lastEventId",
      "source", "ports"],
    FocusEvent: ["relatedTarget"],
    WheelEvent: ["deltaX", "deltaY", "deltaZ", "deltaMode"],
    InputEvent: ["data", "inputType", "isComposing"],
    CompositionEvent: ["data"],
    TouchEvent: ["touches", "targetTouches",
      "changedTouches", "ctrlKey", "shiftKey", "altKey",
      "metaKey"],
    DragEvent: ["dataTransfer"],
    ClipboardEvent: ["clipboardData"],
    StorageEvent: ["key", "oldValue", "newValue", "url",
      "storageArea"],
    ErrorEvent: ["message", "filename", "lineno", "colno",
      "error"],
    PopStateEvent: ["state"],
    HashChangeEvent: ["oldURL", "newURL"],
    PageTransitionEvent: ["persisted"],
    AnimationEvent: ["animationName", "elapsedTime",
      "pseudoElement"],
    TransitionEvent: ["propertyName", "elapsedTime",
      "pseudoElement"],
    BeforeUnloadEvent: ["returnValue"],
    GamepadEvent: ["gamepad"]
  };
  var EVENT_FALLBACKS = {
    type: "", bubbles: false, cancelable: false,
    composed: false, isTrusted: false, target: null,
    srcElement: null, currentTarget: null, eventPhase: 0,
    defaultPrevented: false, timeStamp: 0, view: null,
    detail: null, relatedTarget: null
  };
  // Mouse coordinate aliases some pages read; the
  // constructors do not set them, so they read as 0.
  ["offsetX", "offsetY", "pageX", "pageY", "x", "y",
   "movementX", "movementY", "layerX", "layerY"
  ].forEach(function (name) {
    if (typeof G.MouseEvent === "function" &&
        !(name in G.MouseEvent.prototype)) {
      defineEventField(G.MouseEvent.prototype, name, 0);
    }
  });
  Object.keys(EVENT_FIELDS).forEach(function (name) {
    var ctor = G[name];
    if (typeof ctor !== "function" || !ctor.prototype) return;
    EVENT_FIELDS[name].forEach(function (field) {
      defineEventField(ctor.prototype, field,
                       EVENT_FALLBACKS[field]);
    });
  });
  // Any other *Event constructor: sample-construct once to
  // learn its own fields, then move them to the prototype
  // the same way (covers the long tail identically).
  Object.getOwnPropertyNames(G).forEach(function (name) {
    if (!/Event$/.test(name) || EVENT_FIELDS[name]) return;
    var ctor = G[name];
    if (typeof ctor !== "function" || !ctor.prototype ||
        !(ctor.prototype instanceof G.Event)) return;
    var sample = null;
    try { sample = new ctor("pluto-probe", {}); }
    catch (e) { sample = null; }
    if (!sample) return;
    Object.keys(sample).forEach(function (field) {
      if (field.indexOf("__pluto") === 0) return;
      defineEventField(ctor.prototype, field, undefined);
    });
  });

  // ---------- NodeList / HTMLCollection ----------
  var NodeListProto = Object.create(Object.prototype);
  var NodeListCtor = illegalCtor("NodeList", NodeListProto);
  fixHasInstance(NodeListCtor);
  defGlobal("NodeList", NodeListCtor);
  var HTMLCollectionProto = Object.create(Object.prototype);
  var HTMLCollectionCtor =
    illegalCtor("HTMLCollection", HTMLCollectionProto);
  fixHasInstance(HTMLCollectionCtor);
  defGlobal("HTMLCollection", HTMLCollectionCtor);
  var FormControlsProto = Object.create(HTMLCollectionProto);
  var FormControlsCtor = illegalCtor(
    "HTMLFormControlsCollection", FormControlsProto);
  fixHasInstance(FormControlsCtor);
  defGlobal("HTMLFormControlsCollection", FormControlsCtor);
  if (typeof G.RadioNodeList === "function" &&
      G.RadioNodeList.prototype) {
    try {
      Object.setPrototypeOf(G.RadioNodeList.prototype,
                            NodeListProto);
    } catch (e) { /* ignore */ }
    setTag(G.RadioNodeList.prototype, "RadioNodeList");
    try {
      Object.defineProperty(G.RadioNodeList.prototype,
        "constructor", {
          value: G.RadioNodeList, writable: true,
          configurable: true
        });
    } catch (e) { /* ignore */ }
  }

  // itemsFn() returns a fresh Array of nodes on every read
  // (live collections recompute; static ones capture).
  var collectionSlots = new WeakMap();
  function collectionItems(self, iface) {
    var slot = collectionSlots.get(self);
    if (slot) return slot.items();
    // Generic fallback (RadioNodeList instances, adopted
    // host collections): read length + indices.
    if (self && typeof self === "object" &&
        typeof self.length === "number") {
      var out = [];
      for (var i = 0; i < self.length; i++) out.push(self[i]);
      return out;
    }
    throw new TypeError(
      iface + " method called on incompatible receiver");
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
  function makeCollectionProxy(proto, itemsFn, namedFn) {
    var target = Object.create(proto);
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (prop === "length") return itemsFn().length;
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var idx = Number(prop);
          return idx < list.length ? list[idx] : undefined;
        }
        if (namedFn && typeof prop === "string" &&
            prop !== "" &&
            !Object.getOwnPropertyDescriptor(proto, prop)) {
          var named = namedFn(prop);
          if (named !== null && named !== undefined) {
            return named;
          }
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value, receiver) {
        if (receiver === proxy && typeof prop === "string" &&
            (prop === "length" || isIndex(prop) ||
             (namedFn && namedFn(prop) != null))) {
          return false;
        }
        return Reflect.set(t, prop, value, receiver);
      },
      deleteProperty: function (t, prop) {
        if (typeof prop === "string" &&
            ((isIndex(prop) &&
              Number(prop) < itemsFn().length) ||
             (namedFn && namedFn(prop) != null))) {
          return false;
        }
        return Reflect.deleteProperty(t, prop);
      },
      defineProperty: function (t, prop, desc) {
        if (typeof prop === "string" &&
            (isIndex(prop) || prop === "length" ||
             (namedFn && namedFn(prop) != null))) {
          return false;
        }
        return Reflect.defineProperty(t, prop, desc);
      },
      has: function (t, prop) {
        if (prop === "length") return true;
        if (typeof prop === "string" && isIndex(prop)) {
          return Number(prop) < itemsFn().length;
        }
        if (namedFn && typeof prop === "string" &&
            namedFn(prop) != null) return true;
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = [];
        var list = itemsFn();
        for (var i = 0; i < list.length; i++) {
          keys.push(String(i));
        }
        if (namedFn && namedFn.names) {
          namedFn.names().forEach(function (name) {
            if (keys.indexOf(name) < 0) keys.push(name);
          });
        }
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = itemsFn();
          var i = Number(prop);
          if (i < list.length) {
            return { value: list[i], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        if (namedFn && typeof prop === "string" &&
            prop !== "length") {
          var named = namedFn(prop);
          if (named !== null && named !== undefined) {
            return { value: named, writable: false,
                     enumerable: false, configurable: true };
          }
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    collectionSlots.set(proxy,
      { items: itemsFn, named: namedFn || null });
    return proxy;
  }
  function namedFromItems(itemsFn) {
    function named(name) {
      if (!name) return null;
      var list = itemsFn();
      for (var i = 0; i < list.length; i++) {
        var el = list[i];
        if (el && el.nodeType === 1 &&
            (el.id === name ||
             (typeof el.getAttribute === "function" &&
              el.getAttribute("name") === name))) {
          // Named access is HTML-namespace only.
          if (!el.namespaceURI ||
              el.namespaceURI ===
                "http://www.w3.org/1999/xhtml") {
            return el;
          }
        }
      }
      return null;
    }
    named.names = function () {
      var out = [];
      itemsFn().forEach(function (el) {
        if (!el || el.nodeType !== 1) return;
        if (el.namespaceURI &&
            el.namespaceURI !==
              "http://www.w3.org/1999/xhtml") return;
        [el.id,
         typeof el.getAttribute === "function"
           ? el.getAttribute("name") : null
        ].forEach(function (v) {
          if (v && out.indexOf(v) < 0) out.push(v);
        });
      });
      return out;
    };
    return named;
  }
  function makeNodeList(itemsFn) {
    return makeCollectionProxy(NodeListProto, itemsFn, null);
  }
  function makeHTMLCollection(itemsFn, proto) {
    return makeCollectionProxy(proto || HTMLCollectionProto,
                               itemsFn,
                               namedFromItems(itemsFn));
  }
  // Normalize a host collection result (live Proxy, plain
  // Array, or array-like) to an HTMLCollection instance.
  // Arrays become live by recomputing through recomputeFn.
  function asHTMLCollection(result, recomputeFn, proto) {
    if (!result || typeof result !== "object") return result;
    if (Array.isArray(result)) {
      var itemsFn = recomputeFn || function () {
        return result.slice();
      };
      return makeHTMLCollection(function () {
        var fresh = itemsFn();
        return Array.isArray(fresh) ? fresh : toArray(fresh);
      }, proto);
    }
    try {
      Object.setPrototypeOf(result,
                            proto || HTMLCollectionProto);
    } catch (e) { /* frozen: leave it */ }
    if (!collectionSlots.get(result)) {
      collectionSlots.set(result, {
        items: function () { return toArray(result); },
        named: null
      });
    }
    return result;
  }
  function toArray(list) {
    var out = [];
    if (!list) return out;
    var n = typeof list.length === "number" ? list.length : 0;
    for (var i = 0; i < n; i++) out.push(list[i]);
    return out;
  }

  defGetter(NodeListProto, "length", function () {
    return collectionItems(this, "NodeList").length;
  });
  defMethod(NodeListProto, "item", function (index) {
    var list = collectionItems(this, "NodeList");
    var i = Number(index) >>> 0;
    return i < list.length ? list[i] : null;
  });
  defMethod(NodeListProto, "forEach",
    function (callback, thisArg) {
      var list = collectionItems(this, "NodeList");
      for (var i = 0; i < list.length; i++) {
        callback.call(thisArg, list[i], i, this);
      }
    });
  defMethod(NodeListProto, "entries", function () {
    return makeIterator(
      collectionItems(this, "NodeList"), "entries");
  });
  defMethod(NodeListProto, "keys", function () {
    return makeIterator(
      collectionItems(this, "NodeList"), "keys");
  });
  defMethod(NodeListProto, "values", function () {
    return makeIterator(
      collectionItems(this, "NodeList"), "values");
  });
  Object.defineProperty(NodeListProto, Symbol.iterator, {
    value: NodeListProto.values, writable: true,
    configurable: true
  });

  defGetter(HTMLCollectionProto, "length", function () {
    return collectionItems(this, "HTMLCollection").length;
  });
  defMethod(HTMLCollectionProto, "item", function (index) {
    var list = collectionItems(this, "HTMLCollection");
    var i = Number(index) >>> 0;
    return i < list.length ? list[i] : null;
  });
  defMethod(HTMLCollectionProto, "namedItem",
    function (name) {
      var slot = collectionSlots.get(this);
      if (slot && slot.named) return slot.named(String(name));
      var list = collectionItems(this, "HTMLCollection");
      return namedFromItems(function () { return list; })(
        String(name));
    });
  defMethod(HTMLCollectionProto, Symbol.iterator,
    function () {
      return makeIterator(
        collectionItems(this, "HTMLCollection"), "values");
    });

  // ---------- wrap collection-returning surface ----------
  function findDescriptor(obj, name) {
    var p = obj;
    while (p) {
      var desc = Object.getOwnPropertyDescriptor(p, name);
      if (desc) return { proto: p, desc: desc };
      p = Object.getPrototypeOf(p);
    }
    return null;
  }
  var wrappedGetters = new WeakMap(); // proto -> {name:true}
  function markWrapped(proto, name) {
    var set = wrappedGetters.get(proto);
    if (!set) { set = {}; wrappedGetters.set(proto, set); }
    if (set[name]) return false;
    set[name] = true;
    return true;
  }
  // childNodes: live NodeList, SameObject per node.
  function wrapChildNodes(proto) {
    if (!proto) return;
    var found = findDescriptor(proto, "childNodes");
    if (!found || !found.desc.get) return;
    var owner = found.proto;
    if (!markWrapped(owner, "childNodes")) return;
    var originalGet = found.desc.get;
    var cache = new WeakMap();
    Object.defineProperty(owner, "childNodes", {
      configurable: true, enumerable: true,
      get: function () {
        var self = this;
        var cached = cache.get(self);
        if (cached) return cached;
        var list = makeNodeList(function () {
          return toArray(originalGet.call(self));
        });
        cache.set(self, list);
        return list;
      }
    });
  }
  // querySelectorAll: static NodeList snapshot.
  function wrapQuerySelectorAll(proto) {
    if (!proto) return;
    var found = findDescriptor(proto, "querySelectorAll");
    if (!found || typeof found.desc.value !== "function") {
      return;
    }
    var owner = found.proto;
    if (!markWrapped(owner, "querySelectorAll")) return;
    var original = found.desc.value;
    defMethod(owner, "querySelectorAll", function (selector) {
      var result = original.call(this, selector);
      if (result && result instanceof NodeListCtor) {
        return result;
      }
      var snapshot = toArray(result);
      return makeNodeList(function () { return snapshot; });
    });
  }
  // children: live HTMLCollection, SameObject per node.
  function wrapChildren(proto) {
    if (!proto) return;
    var found = findDescriptor(proto, "children");
    if (!found || !found.desc.get) return;
    var owner = found.proto;
    if (!markWrapped(owner, "children")) return;
    var originalGet = found.desc.get;
    var cache = new WeakMap();
    Object.defineProperty(owner, "children", {
      configurable: true, enumerable: true,
      get: function () {
        var self = this;
        var cached = cache.get(self);
        if (cached) return cached;
        var result = originalGet.call(self);
        var collection = asHTMLCollection(result, function () {
          return originalGet.call(self);
        });
        cache.set(self, collection);
        return collection;
      }
    });
  }
  function wrapGetElements(proto, name) {
    if (!proto) return;
    var found = findDescriptor(proto, name);
    if (!found || typeof found.desc.value !== "function") {
      return;
    }
    var owner = found.proto;
    if (!markWrapped(owner, name)) return;
    var original = found.desc.value;
    defMethod(owner, name, function () {
      var self = this;
      var args = arguments;
      var result = original.apply(self, args);
      return asHTMLCollection(result, function () {
        return original.apply(self, args);
      });
    });
  }
  // A collection-valued getter (document.forms, form.elements,
  // select.options, table.rows, ...): live HTMLCollection,
  // SameObject per receiver.
  function wrapCollectionGetter(proto, name, collectionProto) {
    if (!proto) return;
    var found = findDescriptor(proto, name);
    if (!found || !found.desc.get) return;
    var owner = found.proto;
    if (!markWrapped(owner, name)) return;
    var originalGet = found.desc.get;
    var cache = new WeakMap();
    Object.defineProperty(owner, name, {
      configurable: true, enumerable: true,
      get: function () {
        var self = this;
        var cached = cache.get(self);
        if (cached) return cached;
        var result = originalGet.call(self);
        if (!result || typeof result !== "object") {
          return result;
        }
        var collection = asHTMLCollection(result, function () {
          return originalGet.call(self);
        }, collectionProto);
        cache.set(self, collection);
        return collection;
      }
    });
  }

  var FragmentProto = G.DocumentFragment &&
    G.DocumentFragment.prototype;
  [NodeProto].forEach(wrapChildNodes);
  [ElementProto, DocumentProto, FragmentProto]
    .forEach(wrapQuerySelectorAll);
  [ElementProto, DocumentProto, FragmentProto]
    .forEach(wrapChildren);
  [ElementProto, DocumentProto, FragmentProto].forEach(
    function (proto) {
      wrapGetElements(proto, "getElementsByTagName");
      wrapGetElements(proto, "getElementsByClassName");
      wrapGetElements(proto, "getElementsByTagNameNS");
      wrapGetElements(proto, "getElementsByName");
    });
  var DOCUMENT_COLLECTIONS = {
    forms: "form", images: "img",
    links: "a[href], area[href]", scripts: "script",
    embeds: "embed", plugins: "embed",
    anchors: "a[name]", applets: "applet"
  };
  Object.keys(DOCUMENT_COLLECTIONS).forEach(function (name) {
    var found = findDescriptor(DocumentProto, name) ||
      (G.HTMLDocument &&
       findDescriptor(G.HTMLDocument.prototype, name));
    if (!found) {
      var selector = DOCUMENT_COLLECTIONS[name];
      var cache = new WeakMap();
      Object.defineProperty(DocumentProto, name, {
        configurable: true, enumerable: true,
        get: function () {
          var self = this;
          var cached = cache.get(self);
          if (cached) return cached;
          var collection = makeHTMLCollection(function () {
            return toArray(
              self.querySelectorAll(selector));
          });
          cache.set(self, collection);
          return collection;
        }
      });
      markWrapped(DocumentProto, name);
      return;
    }
    wrapCollectionGetter(DocumentProto, name);
    if (G.HTMLDocument) {
      wrapCollectionGetter(G.HTMLDocument.prototype, name);
    }
  });
  if (G.HTMLFormElement) {
    wrapCollectionGetter(G.HTMLFormElement.prototype,
                         "elements", FormControlsProto);
  }
  if (G.HTMLSelectElement) {
    wrapCollectionGetter(G.HTMLSelectElement.prototype,
                         "options");
    wrapCollectionGetter(G.HTMLSelectElement.prototype,
                         "selectedOptions");
  }
  if (G.HTMLTableElement) {
    wrapCollectionGetter(G.HTMLTableElement.prototype, "rows");
    wrapCollectionGetter(G.HTMLTableElement.prototype,
                         "tBodies");
  }
  if (G.HTMLTableSectionElement) {
    wrapCollectionGetter(G.HTMLTableSectionElement.prototype,
                         "rows");
  }
  if (G.HTMLTableRowElement) {
    wrapCollectionGetter(G.HTMLTableRowElement.prototype,
                         "cells");
  }
  if (G.HTMLDataListElement) {
    wrapCollectionGetter(G.HTMLDataListElement.prototype,
                         "options");
  }

  // XML document/element/fragment prototypes (xml_family):
  // sample a parsed tree to find the owning prototypes and
  // wrap the same surface there. XML childNodes recomputes
  // from the record tree, so the NodeList stays live.
  try {
    if (typeof G.DOMParser === "function") {
      var xmlDoc = new G.DOMParser().parseFromString(
        "<r a='1'><c/></r>", "text/xml");
      var xmlEl = xmlDoc && xmlDoc.documentElement;
      var xmlFrag = xmlDoc &&
        xmlDoc.createDocumentFragment();
      [xmlDoc, xmlEl, xmlFrag].forEach(function (node) {
        if (!node) return;
        wrapChildNodes(node);
        wrapQuerySelectorAll(node);
        wrapChildren(node);
        wrapGetElements(node, "getElementsByTagName");
        wrapGetElements(node, "getElementsByClassName");
        wrapGetElements(node, "getElementsByTagNameNS");
      });
    }
  } catch (e) { /* XML surface stays unwrapped */ }

  // ---------- Attr / NamedNodeMap ----------
  var AttrProto = G.Attr && G.Attr.prototype;
  var NamedNodeMapProto = G.NamedNodeMap &&
    G.NamedNodeMap.prototype;
  if (!NamedNodeMapProto) {
    NamedNodeMapProto = Object.create(Object.prototype);
    defGlobal("NamedNodeMap",
      illegalCtor("NamedNodeMap", NamedNodeMapProto));
  }
  // Host Attr objects are plain {name, value, specified,
  // ownerElement}; adopt them onto Attr.prototype (instanceof
  // Attr/Node/EventTarget) and give them the Node-shaped
  // accessors the XML Attr prototype getters cannot serve
  // (they require an XML record). XML attrs already chain
  // correctly and are left alone.
  var attrSlots = new WeakMap();
  function adoptAttr(attr, ownerElement) {
    if (!attr || typeof attr !== "object") return attr;
    // XML attrs carry no own name (record-backed proto
    // getters); leave them exactly as xml_family made them.
    if (!Object.getOwnPropertyDescriptor(attr, "name")) {
      return attr;
    }
    if (attr instanceof G.Attr &&
        Object.getOwnPropertyDescriptor(attr, "nodeType")) {
      var existingSlot = attrSlots.get(attr);
      if (existingSlot && ownerElement !== undefined) {
        existingSlot.ownerElement = ownerElement;
      }
      return attr; // already adopted / XML attr with shape
    }
    var slot = attrSlots.get(attr);
    if (!slot) {
      slot = {
        name: attr.name,
        value: attr.value === undefined ? "" : attr.value,
        ownerElement: ownerElement !== undefined
          ? ownerElement : (attr.ownerElement || null)
      };
      attrSlots.set(attr, slot);
    } else if (ownerElement !== undefined) {
      slot.ownerElement = ownerElement;
    }
    try { Object.setPrototypeOf(attr, AttrProto); }
    catch (e) { /* ignore */ }
    function slotGet(key) {
      return function () { return attrSlots.get(this)[key]; };
    }
    var defs = {
      name: { get: slotGet("name") },
      ownerElement: { get: slotGet("ownerElement") },
      specified: { get: function () { return true; } },
      nodeType: { get: function () { return 2; } },
      nodeName: { get: slotGet("name") },
      localName: {
        get: function () {
          var n = attrSlots.get(this).name;
          var at = n.indexOf(":");
          return at < 0 ? n : n.slice(at + 1);
        }
      },
      prefix: {
        get: function () {
          var n = attrSlots.get(this).name;
          var at = n.indexOf(":");
          return at < 0 ? null : n.slice(0, at);
        }
      },
      namespaceURI: { get: function () { return null; } },
      ownerDocument: {
        get: function () {
          var owner = attrSlots.get(this).ownerElement;
          return owner ? owner.ownerDocument : null;
        }
      }
    };
    Object.keys(defs).forEach(function (key) {
      try {
        Object.defineProperty(attr, key, {
          get: defs[key].get, configurable: true,
          enumerable: true
        });
      } catch (e) { /* ignore */ }
    });
    function valueGet() {
      var s = attrSlots.get(this);
      if (s.ownerElement &&
          typeof s.ownerElement.getAttribute === "function") {
        var v = s.ownerElement.getAttribute(s.name);
        if (v !== null && v !== undefined) return v;
      }
      return s.value;
    }
    function valueSet(v) {
      var s = attrSlots.get(this);
      s.value = String(v);
      if (s.ownerElement &&
          typeof s.ownerElement.setAttribute === "function") {
        s.ownerElement.setAttribute(s.name, s.value);
      }
    }
    ["value", "nodeValue", "textContent"].forEach(
      function (key) {
        try {
          Object.defineProperty(attr, key, {
            get: valueGet, set: valueSet,
            configurable: true, enumerable: true
          });
        } catch (e) { /* ignore */ }
      });
    return attr;
  }
  var namedNodeMapSlots = new WeakMap();
  function makeNamedNodeMap(element, originalGet) {
    var attrCache = new Map(); // name -> adopted Attr
    function rawAttrs() {
      var raw = originalGet.call(element);
      var out = [];
      var n = raw && typeof raw.length === "number"
        ? raw.length : 0;
      for (var i = 0; i < n; i++) {
        var rawAttr = raw[i];
        if (!rawAttr) continue;
        var cached = attrCache.get(rawAttr.name);
        if (cached) {
          var slot = attrSlots.get(cached);
          if (slot) {
            slot.value = rawAttr.value;
            slot.ownerElement = element;
          }
          out.push(cached);
        } else {
          var adopted = adoptAttr(rawAttr, element);
          attrCache.set(rawAttr.name, adopted);
          out.push(adopted);
        }
      }
      return out;
    }
    var target = Object.create(NamedNodeMapProto);
    var proxy = new Proxy(target, {
      get: function (t, prop, receiver) {
        if (prop === "length") return rawAttrs().length;
        if (typeof prop === "string" && isIndex(prop)) {
          var list = rawAttrs();
          var idx = Number(prop);
          return idx < list.length ? list[idx] : undefined;
        }
        if (typeof prop === "string" && prop !== "" &&
            !Object.getOwnPropertyDescriptor(
              NamedNodeMapProto, prop)) {
          var list2 = rawAttrs();
          for (var i = 0; i < list2.length; i++) {
            if (list2[i].name === prop) return list2[i];
          }
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value, receiver) {
        if (receiver === proxy && typeof prop === "string" &&
            (prop === "length" || isIndex(prop))) {
          return false;
        }
        return Reflect.set(t, prop, value, receiver);
      },
      has: function (t, prop) {
        if (prop === "length") return true;
        if (typeof prop === "string" && isIndex(prop)) {
          return Number(prop) < rawAttrs().length;
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = [];
        var list = rawAttrs();
        for (var i = 0; i < list.length; i++) {
          keys.push(String(i));
        }
        list.forEach(function (attr) {
          if (keys.indexOf(attr.name) < 0) {
            keys.push(attr.name);
          }
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string" && isIndex(prop)) {
          var list = rawAttrs();
          var i = Number(prop);
          if (i < list.length) {
            return { value: list[i], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        if (typeof prop === "string" && prop !== "length") {
          var list2 = rawAttrs();
          for (var j = 0; j < list2.length; j++) {
            if (list2[j].name === prop) {
              return { value: list2[j], writable: false,
                       enumerable: false,
                       configurable: true };
            }
          }
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    namedNodeMapSlots.set(proxy, {
      element: element, attrs: rawAttrs, cache: attrCache
    });
    return proxy;
  }
  function namedNodeMapSlot(self) {
    var slot = namedNodeMapSlots.get(self);
    if (!slot) {
      throw new TypeError(
        "NamedNodeMap method called on incompatible " +
        "receiver");
    }
    return slot;
  }
  defGetter(NamedNodeMapProto, "length", function () {
    return namedNodeMapSlot(this).attrs().length;
  });
  defMethod(NamedNodeMapProto, "item", function (index) {
    var list = namedNodeMapSlot(this).attrs();
    var i = Number(index) >>> 0;
    return i < list.length ? list[i] : null;
  });
  defMethod(NamedNodeMapProto, "getNamedItem",
    function (name) {
      var list = namedNodeMapSlot(this).attrs();
      name = String(name);
      for (var i = 0; i < list.length; i++) {
        if (list[i].name === name) return list[i];
      }
      return null;
    });
  defMethod(NamedNodeMapProto, "getNamedItemNS",
    function (ns, local) {
      var list = namedNodeMapSlot(this).attrs();
      local = String(local);
      for (var i = 0; i < list.length; i++) {
        if (list[i].localName === local &&
            (list[i].namespaceURI || null) ===
              (ns ? String(ns) : null)) {
          return list[i];
        }
      }
      return null;
    });
  function setNamedItemImpl(self, attr) {
    var slot = namedNodeMapSlot(self);
    if (!attr || typeof attr !== "object" ||
        typeof attr.name !== "string") {
      throw new TypeError("argument is not an Attr");
    }
    var existing = null;
    slot.attrs().forEach(function (a) {
      if (a.name === attr.name) existing = a;
    });
    if (attr.ownerElement &&
        attr.ownerElement !== slot.element) {
      throw domError("InUseAttributeError",
        "the attribute is in use by another element");
    }
    slot.element.setAttribute(attr.name, attr.value);
    var adopted = adoptAttr(attr, slot.element);
    slot.cache.set(attr.name, adopted);
    return existing && existing !== adopted ? existing : null;
  }
  defMethod(NamedNodeMapProto, "setNamedItem",
    function (attr) { return setNamedItemImpl(this, attr); });
  defMethod(NamedNodeMapProto, "setNamedItemNS",
    function (attr) { return setNamedItemImpl(this, attr); });
  function removeNamedItemImpl(self, name, ns, local) {
    var slot = namedNodeMapSlot(self);
    var found = null;
    slot.attrs().forEach(function (a) {
      if (local !== undefined
          ? a.localName === local &&
            (a.namespaceURI || null) === (ns || null)
          : a.name === name) {
        found = a;
      }
    });
    if (!found) {
      throw domError("NotFoundError",
        "no attribute with that name");
    }
    slot.element.removeAttribute(found.name);
    var s = attrSlots.get(found);
    if (s) s.ownerElement = null;
    slot.cache.delete(found.name);
    return found;
  }
  defMethod(NamedNodeMapProto, "removeNamedItem",
    function (name) {
      return removeNamedItemImpl(this, String(name));
    });
  defMethod(NamedNodeMapProto, "removeNamedItemNS",
    function (ns, local) {
      return removeNamedItemImpl(this, null,
        ns ? String(ns) : null, String(local));
    });
  if (typeof G.NamedNodeMap === "function") {
    fixHasInstance(G.NamedNodeMap);
  }
  // Host Element.attributes -> live NamedNodeMap SameObject.
  (function () {
    var found = findDescriptor(ElementProto, "attributes");
    if (!found || !found.desc.get) return;
    var owner = found.proto;
    if (!markWrapped(owner, "attributes")) return;
    var originalGet = found.desc.get;
    var cache = new WeakMap();
    Object.defineProperty(owner, "attributes", {
      configurable: true, enumerable: true,
      get: function () {
        var cached = cache.get(this);
        if (cached) return cached;
        var map = makeNamedNodeMap(this, originalGet);
        cache.set(this, map);
        return map;
      }
    });
  })();
  // XML element attributes: adopt the map object onto
  // NamedNodeMap.prototype (its methods stay its own).
  try {
    if (typeof G.DOMParser === "function") {
      var xmlDoc2 = new G.DOMParser().parseFromString(
        "<r a='1'/>", "text/xml");
      var xmlEl2 = xmlDoc2 && xmlDoc2.documentElement;
      if (xmlEl2) {
        var found2 = findDescriptor(xmlEl2, "attributes");
        if (found2 && found2.desc.get &&
            found2.proto !== ElementProto &&
            markWrapped(found2.proto, "attributes")) {
          var originalGet2 = found2.desc.get;
          Object.defineProperty(found2.proto, "attributes", {
            configurable: true, enumerable: true,
            get: function () {
              var map = originalGet2.call(this);
              if (map && typeof map === "object") {
                try {
                  Object.setPrototypeOf(map,
                                        NamedNodeMapProto);
                } catch (e) { /* ignore */ }
              }
              return map;
            }
          });
        }
      }
    }
  } catch (e) { /* ignore */ }
  // getAttributeNode / createAttribute results are Attrs.
  // Neither engine ships getAttributeNode on the host
  // element prototype; implement it over the NamedNodeMap.
  if (!findDescriptor(ElementProto, "getAttributeNode")) {
    defMethod(ElementProto, "getAttributeNode",
      function (name) {
        return this.attributes.getNamedItem(String(name));
      });
    defMethod(ElementProto, "getAttributeNodeNS",
      function (ns, local) {
        return this.attributes.getNamedItemNS(
          ns ? String(ns) : null, String(local));
      });
    defMethod(ElementProto, "setAttributeNode",
      function (attr) {
        return this.attributes.setNamedItem(attr);
      });
    defMethod(ElementProto, "setAttributeNodeNS",
      function (attr) {
        return this.attributes.setNamedItemNS(attr);
      });
    defMethod(ElementProto, "removeAttributeNode",
      function (attr) {
        if (!attr || attr.ownerElement !== this) {
          throw domError("NotFoundError",
            "the attribute is not on this element");
        }
        return this.attributes.removeNamedItem(attr.name);
      });
  }
  ["getAttributeNode", "getAttributeNodeNS"].forEach(
    function (name) {
      var found = findDescriptor(ElementProto, name);
      if (!found || typeof found.desc.value !== "function") {
        return;
      }
      var owner = found.proto;
      if (!markWrapped(owner, name)) return;
      var original = found.desc.value;
      defMethod(owner, name, function () {
        var result = original.apply(this, arguments);
        if (!result) return result;
        var adopted = adoptAttr(result, this);
        // Identity with attributes[i] when the map exists.
        var map = null;
        try { map = this.attributes; } catch (e) { map = null; }
        if (map) {
          var fromMap = map.getNamedItem(adopted.name);
          if (fromMap) return fromMap;
        }
        return adopted;
      });
    });
  if (!findDescriptor(DocumentProto, "createAttribute")) {
    defMethod(DocumentProto, "createAttribute",
      function (name) {
        name = String(name).toLowerCase();
        if (!/^[a-z_:][a-z0-9_.:-]*$/.test(name)) {
          throw domError("InvalidCharacterError",
            "the attribute name contains an invalid " +
            "character");
        }
        return adoptAttr({
          name: name, value: "", specified: true,
          ownerElement: null
        }, null);
      });
    defMethod(DocumentProto, "createAttributeNS",
      function (ns, qname) {
        return adoptAttr({
          name: String(qname), value: "", specified: true,
          ownerElement: null
        }, null);
      });
  }
  ["createAttribute", "createAttributeNS"].forEach(
    function (name) {
      var found = findDescriptor(DocumentProto, name);
      if (!found || typeof found.desc.value !== "function") {
        return;
      }
      var owner = found.proto;
      if (!markWrapped(owner, name)) return;
      var original = found.desc.value;
      defMethod(owner, name, function () {
        var result = original.apply(this, arguments);
        if (!result || typeof result !== "object") {
          return result;
        }
        if (result instanceof G.Attr &&
            Object.getOwnPropertyDescriptor(result,
                                           "nodeType")) {
          return result; // XML document attr
        }
        return adoptAttr(result, null);
      });
    });

  // Constructors the deferred api178 page surface would
  // otherwise define after us (QuickJS set_dom_host):
  // define/adopt them now so normalization applies and
  // classList method adoption has a prototype to land on.
  ["DOMTokenList", "SVGElement", "MathMLElement"].forEach(
    function (name) {
      var existing = G[name];
      if (name !== "DOMTokenList" &&
          typeof existing === "function" &&
          existing.prototype) {
        // Replace with our illegal ctor (identical message
        // both engines), adopting the existing prototype.
        var adopted = illegalCtor(name, existing.prototype);
        try {
          Object.setPrototypeOf(existing.prototype,
                                ElementProto);
        } catch (e) { /* ignore */ }
        defGlobal(name, adopted);
      } else if (typeof existing !== "function") {
        var proto = name === "DOMTokenList"
          ? Object.create(Object.prototype)
          : Object.create(ElementProto);
        var ctor = illegalCtor(name, proto);
        if (name === "DOMTokenList") fixHasInstance(ctor);
        defGlobal(name, ctor);
      }
    });
  if (typeof G.DOMTokenList === "function") {
    fixHasInstance(G.DOMTokenList);
  }

  // ---------- dataset / classList ----------
  var DOMStringMapProto = Object.create(Object.prototype);
  var DOMStringMapCtor =
    illegalCtor("DOMStringMap", DOMStringMapProto);
  fixHasInstance(DOMStringMapCtor);
  defGlobal("DOMStringMap", DOMStringMapCtor);
  function datasetAttrName(prop) {
    return "data-" + prop.replace(/[A-Z]/g, function (c) {
      return "-" + c.toLowerCase();
    });
  }
  function datasetPropName(attr) {
    return attr.slice(5).replace(/-([a-z])/g,
      function (m, c) { return c.toUpperCase(); });
  }
  function makeDataset(element) {
    var target = Object.create(DOMStringMapProto);
    return new Proxy(target, {
      get: function (t, prop, receiver) {
        if (typeof prop === "string" &&
            prop !== "constructor") {
          var value = element.getAttribute(
            datasetAttrName(prop));
          if (value !== null && value !== undefined) {
            return value;
          }
        }
        return Reflect.get(t, prop, receiver);
      },
      set: function (t, prop, value) {
        if (typeof prop !== "string") return false;
        if (/-[a-z]/.test(prop)) {
          throw domError("SyntaxError",
            "dataset property name contains '-' followed " +
            "by a lowercase letter");
        }
        element.setAttribute(datasetAttrName(prop),
                             String(value));
        return true;
      },
      deleteProperty: function (t, prop) {
        if (typeof prop === "string") {
          element.removeAttribute(datasetAttrName(prop));
        }
        return true;
      },
      has: function (t, prop) {
        if (typeof prop === "string" &&
            element.hasAttribute(datasetAttrName(prop))) {
          return true;
        }
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = [];
        element.getAttributeNames().forEach(function (name) {
          if (name.indexOf("data-") === 0) {
            keys.push(datasetPropName(name));
          }
        });
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (typeof prop === "string") {
          var value = element.getAttribute(
            datasetAttrName(prop));
          if (value !== null && value !== undefined) {
            return { value: value, writable: true,
                     enumerable: true, configurable: true };
          }
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
  }
  (function () {
    var found = findDescriptor(HTMLElementProto, "dataset") ||
      findDescriptor(ElementProto, "dataset");
    if (found && found.desc.get &&
        markWrapped(found.proto, "dataset")) {
      var cache = new WeakMap();
      Object.defineProperty(found.proto, "dataset", {
        configurable: true, enumerable: true,
        get: function () {
          var cached = cache.get(this);
          if (cached) return cached;
          var dataset = makeDataset(this);
          cache.set(this, dataset);
          return dataset;
        }
      });
    }
  })();

  var tokenListSlots = new WeakMap();
  (function () {
    var found = findDescriptor(ElementProto, "classList");
    if (!found || !found.desc.get) return;
    if (!markWrapped(found.proto, "classList")) return;
    var originalGet = found.desc.get;
    var cache = new WeakMap();
    Object.defineProperty(found.proto, "classList", {
      configurable: true, enumerable: true,
      get: function () {
        var cached = cache.get(this);
        if (cached) return cached;
        var list = originalGet.call(this);
        if (list && typeof list === "object" &&
            typeof G.DOMTokenList === "function") {
          var proto = G.DOMTokenList.prototype;
          // Adopt the instance prototype's methods onto
          // DOMTokenList.prototype when they live elsewhere
          // (QuickJS registry token-list prototype), then
          // chain the instance here: instanceof holds and
          // no method is lost.
          var instanceProto = Object.getPrototypeOf(list);
          if (instanceProto && instanceProto !== proto &&
              instanceProto !== Object.prototype) {
            Object.getOwnPropertyNames(instanceProto)
              .forEach(function (name) {
                if (name === "constructor") return;
                if (Object.getOwnPropertyDescriptor(
                      proto, name)) return;
                var desc = Object.getOwnPropertyDescriptor(
                  instanceProto, name);
                try {
                  Object.defineProperty(proto, name, desc);
                } catch (e) { /* ignore */ }
              });
            var tagDesc = Object.getOwnPropertyDescriptor(
              instanceProto, Symbol.toStringTag);
            if (tagDesc &&
                !Object.getOwnPropertyDescriptor(
                  proto, Symbol.toStringTag)) {
              try {
                Object.defineProperty(proto,
                  Symbol.toStringTag, tagDesc);
              } catch (e) { /* ignore */ }
            }
          }
          try { Object.setPrototypeOf(list, proto); }
          catch (e) { /* ignore */ }
          tokenListSlots.set(list, this);
        }
        cache.set(this, list);
        return list;
      }
    });
  })();
  if (typeof G.DOMTokenList === "function") {
    var TokenListProto = G.DOMTokenList.prototype;
    function tokenListElement(self) {
      var el = tokenListSlots.get(self);
      if (!el) {
        throw new TypeError(
          "DOMTokenList method called on incompatible " +
          "receiver");
      }
      return el;
    }
    function tokensOf(self) {
      var el = tokenListElement(self);
      var value = el.getAttribute("class") || "";
      return value.split(/\s+/).filter(function (t) {
        return t !== "";
      });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "length")) {
      defGetter(TokenListProto, "length", function () {
        return tokensOf(this).length;
      });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "value")) {
      defAccessor(TokenListProto, "value",
        function () {
          return tokenListElement(this)
            .getAttribute("class") || "";
        },
        function (v) {
          tokenListElement(this)
            .setAttribute("class", String(v));
        });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "item")) {
      defMethod(TokenListProto, "item", function (index) {
        var list = tokensOf(this);
        var i = Number(index) >>> 0;
        return i < list.length ? list[i] : null;
      });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "replace")) {
      defMethod(TokenListProto, "replace",
        function (oldToken, newToken) {
          var list = tokensOf(this);
          var at = list.indexOf(String(oldToken));
          if (at < 0) return false;
          list[at] = String(newToken);
          tokenListElement(this)
            .setAttribute("class", list.join(" "));
          return true;
        });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "supports")) {
      defMethod(TokenListProto, "supports", function () {
        return false;
      });
    }
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         "forEach")) {
      defMethod(TokenListProto, "forEach",
        function (callback, thisArg) {
          var list = tokensOf(this);
          for (var i = 0; i < list.length; i++) {
            callback.call(thisArg, list[i], i, this);
          }
        });
    }
    ["entries", "keys", "values"].forEach(function (name) {
      if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                           name)) {
        defMethod(TokenListProto, name, function () {
          return makeIterator(tokensOf(this), name);
        });
      }
    });
    if (!Object.getOwnPropertyDescriptor(TokenListProto,
                                         Symbol.iterator)) {
      Object.defineProperty(TokenListProto, Symbol.iterator, {
        value: TokenListProto.values, writable: true,
        configurable: true
      });
    }
  }

  // ---------- Window / Navigator / Location / History ----------
  // Adopt an existing singleton instance onto a real
  // interface prototype: reuse its current prototype when
  // it already has one (tok History), else mint one.
  function adoptInstance(instance, name) {
    var proto = Object.getPrototypeOf(instance);
    if (!proto || proto === Object.prototype) {
      proto = Object.create(Object.prototype);
      try { Object.setPrototypeOf(instance, proto); }
      catch (e) { /* ignore */ }
    }
    setTag(proto, name);
    return proto;
  }
  // Prototype members delegating to the singleton's own
  // members (which stay in place and shadow these).
  function delegateInstanceMembers(proto, instance, names) {
    names.forEach(function (name) {
      if (Object.getOwnPropertyDescriptor(proto, name)) return;
      var own = Object.getOwnPropertyDescriptor(instance,
                                                name);
      if (!own) return;
      if ("value" in own &&
          typeof own.value === "function") {
        defMethod(proto, name, function () {
          return instance[name].apply(instance, arguments);
        });
      } else if ("value" in own) {
        defGetter(proto, name, function () {
          return instance[name];
        });
      } else {
        defAccessor(proto, name,
          function () { return instance[name]; },
          own.set ? function (v) { instance[name] = v; }
                  : undefined);
      }
    });
  }
  var navigatorInstance = null;
  var locationInstance = null;
  var historyInstance = null;
  try { navigatorInstance = G.navigator || null; }
  catch (e) { navigatorInstance = null; }
  try { locationInstance = G.location || null; }
  catch (e) { locationInstance = null; }
  try { historyInstance = G.history || null; }
  catch (e) { historyInstance = null; }

  if (navigatorInstance) {
    var NavigatorProto = adoptInstance(navigatorInstance,
                                       "Navigator");
    defGlobal("Navigator",
      illegalCtor("Navigator", NavigatorProto));
    delegateInstanceMembers(NavigatorProto,
      navigatorInstance,
      Object.getOwnPropertyNames(navigatorInstance));
  }
  if (locationInstance) {
    var LocationProto = adoptInstance(locationInstance,
                                      "Location");
    defGlobal("Location",
      illegalCtor("Location", LocationProto));
    delegateInstanceMembers(LocationProto, locationInstance,
      ["href", "origin", "protocol", "host", "hostname",
       "port", "pathname", "search", "hash",
       "ancestorOrigins", "assign", "replace", "reload",
       "toString"]);
  }
  if (historyInstance) {
    var HistoryProto = adoptInstance(historyInstance,
                                     "History");
    defGlobal("History",
      illegalCtor("History", HistoryProto));
    delegateInstanceMembers(HistoryProto, historyInstance,
      ["length", "state", "scrollRestoration", "back",
       "forward", "go", "pushState", "replaceState"]);
  }

  // Window: window -> Window.prototype -> WindowProperties
  // -> EventTarget.prototype -> Object.prototype.
  var WindowPropertiesProto = Object.create(EventTargetProto);
  var WindowProto = Object.create(WindowPropertiesProto);
  defGlobal("Window", illegalCtor("Window", WindowProto));
  try { Object.setPrototypeOf(G, WindowProto); }
  catch (e) { /* global proto locked: instanceof partial */ }
  try {
    Object.defineProperty(G, Symbol.toStringTag, {
      value: "Window", configurable: true
    });
  } catch (e) { /* ignore */ }
  (function () {
    var documentGetterBusy = false;
    defGetter(WindowProto, "window", function () {
      return G;
    });
    defGetter(WindowProto, "self", function () { return G; });
    defGetter(WindowProto, "document", function () {
      var own = Object.getOwnPropertyDescriptor(G,
                                                "document");
      if (own && "value" in own) return own.value;
      if (documentGetterBusy) return undefined;
      documentGetterBusy = true;
      try { return G.document; }
      finally { documentGetterBusy = false; }
    });
    if (navigatorInstance) {
      defGetter(WindowProto, "navigator", function () {
        return navigatorInstance;
      });
    }
    if (locationInstance) {
      defAccessor(WindowProto, "location",
        function () { return locationInstance; },
        function (v) { locationInstance.href = v; });
    }
    if (historyInstance) {
      defGetter(WindowProto, "history", function () {
        return historyInstance;
      });
    }
    ["top", "parent", "frames"].forEach(function (name) {
      defGetter(WindowProto, name, function () {
        var own = Object.getOwnPropertyDescriptor(G, name);
        if (own && "value" in own) return own.value;
        return G;
      });
    });
  })();

  // ---------- delegating prototype members ----------
  // HTMLElement members that currently live on
  // Element.prototype get their spec home too (the Element
  // copies remain; SVG elements keeping them is a partial).
  ["dataset", "click", "focus", "blur", "tabIndex",
   "hidden", "contentEditable", "isContentEditable",
   "draggable", "spellcheck", "title", "lang", "dir",
   "accessKey", "innerText", "offsetParent", "offsetTop",
   "offsetLeft", "offsetWidth", "offsetHeight",
   "autofocus", "nonce", "translate", "inputMode",
   "enterKeyHint", "popover"
  ].forEach(function (name) {
    if (Object.getOwnPropertyDescriptor(HTMLElementProto,
                                        name)) return;
    var found = findDescriptor(ElementProto, name);
    if (found && found.proto === ElementProto) {
      try {
        Object.defineProperty(HTMLElementProto, name,
                              found.desc);
      } catch (e) { /* ignore */ }
    }
  });
  // Tag-interface members living on Element/HTMLElement
  // prototypes get copied to their spec prototype.
  var TAG_MEMBERS = {
    HTMLAnchorElement: ["href", "target", "rel", "hreflang",
      "type", "text", "download", "ping", "referrerPolicy",
      "origin", "protocol", "host", "hostname", "port",
      "pathname", "search", "hash"],
    HTMLImageElement: ["src", "alt", "width", "height",
      "naturalWidth", "naturalHeight", "complete",
      "currentSrc", "srcset", "sizes", "crossOrigin",
      "decoding", "loading", "referrerPolicy"],
    HTMLInputElement: ["value", "type", "name", "checked",
      "disabled", "readOnly", "required", "placeholder",
      "min", "max", "step", "pattern", "maxLength",
      "minLength", "size", "multiple", "accept", "alt",
      "src", "form", "labels", "files", "selectionStart",
      "selectionEnd", "setSelectionRange", "select",
      "stepUp", "stepDown", "valueAsNumber", "valueAsDate"],
    HTMLFormElement: ["method", "enctype",
      "target", "name", "noValidate", "acceptCharset",
      "autocomplete", "rel", "submit", "reset",
      "requestSubmit", "checkValidity", "reportValidity"]
  };
  Object.keys(TAG_MEMBERS).forEach(function (iface) {
    var ctor = G[iface];
    if (typeof ctor !== "function" || !ctor.prototype) return;
    TAG_MEMBERS[iface].forEach(function (name) {
      if (Object.getOwnPropertyDescriptor(ctor.prototype,
                                          name)) return;
      var found = findDescriptor(HTMLElementProto, name);
      if (found) {
        try {
          Object.defineProperty(ctor.prototype, name,
                                found.desc);
        } catch (e) { /* ignore */ }
      }
    });
  });
  // Document.title is an own property of the tok document
  // singleton; give it a delegating prototype accessor
  // (QuickJS already has it on Document.prototype). Other
  // document properties (readyState, URL, compatMode, ...)
  // are deliberately NOT defined here: the deferred api178
  // page surface installs them as own properties in
  // QuickJS and tok carries them natively, and a prototype
  // accessor would block that install.
  if (!Object.getOwnPropertyDescriptor(DocumentProto,
                                       "title")) {
    defAccessor(DocumentProto, "title",
      function () {
        var own = Object.getOwnPropertyDescriptor(this,
                                                  "title");
        if (own && own.get) return own.get.call(this);
        if (own && "value" in own) return own.value;
        return "";
      },
      function (v) {
        var own = Object.getOwnPropertyDescriptor(this,
                                                  "title");
        if (own && own.set) { own.set.call(this, v); return; }
        Object.defineProperty(this, "title", {
          value: String(v), writable: true,
          enumerable: true, configurable: true
        });
      });
  }
  // document.location / document.defaultView identity:
  // the same Location object as window.location, and the
  // window itself. (QuickJS lacked both on the prototype;
  // tok carries them as own properties, which shadow.)
  if (locationInstance &&
      !Object.getOwnPropertyDescriptor(DocumentProto,
                                       "location")) {
    defAccessor(DocumentProto, "location",
      function () { return locationInstance; },
      function (v) { locationInstance.href = v; });
  }
  if (!Object.getOwnPropertyDescriptor(DocumentProto,
                                       "defaultView")) {
    defGetter(DocumentProto, "defaultView", function () {
      return G;
    });
  }
  // CharacterData members beyond data (length + mutators),
  // implemented over the data accessor both engines have.
  if (typeof G.CharacterData === "function") {
    var CharacterDataProto = G.CharacterData.prototype;
    if (!Object.getOwnPropertyDescriptor(CharacterDataProto,
                                         "length")) {
      defGetter(CharacterDataProto, "length", function () {
        var data = this.data;
        return typeof data === "string" ? data.length : 0;
      });
    }
    var cdMethods = {
      substringData: function (offset, count) {
        var data = String(this.data || "");
        var at = Number(offset) >>> 0;
        if (at > data.length) {
          throw domError("IndexSizeError",
            "offset out of range");
        }
        return data.slice(at, at + (Number(count) >>> 0));
      },
      appendData: function (data) {
        this.data = String(this.data || "") + String(data);
      },
      insertData: function (offset, data) {
        var current = String(this.data || "");
        var at = Number(offset) >>> 0;
        if (at > current.length) {
          throw domError("IndexSizeError",
            "offset out of range");
        }
        this.data = current.slice(0, at) + String(data) +
          current.slice(at);
      },
      deleteData: function (offset, count) {
        var current = String(this.data || "");
        var at = Number(offset) >>> 0;
        if (at > current.length) {
          throw domError("IndexSizeError",
            "offset out of range");
        }
        this.data = current.slice(0, at) +
          current.slice(at + (Number(count) >>> 0));
      },
      replaceData: function (offset, count, data) {
        var current = String(this.data || "");
        var at = Number(offset) >>> 0;
        if (at > current.length) {
          throw domError("IndexSizeError",
            "offset out of range");
        }
        this.data = current.slice(0, at) + String(data) +
          current.slice(at + (Number(count) >>> 0));
      }
    };
    Object.keys(cdMethods).forEach(function (name) {
      if (!Object.getOwnPropertyDescriptor(
            CharacterDataProto, name)) {
        defMethod(CharacterDataProto, name, cdMethods[name]);
      }
    });
    // Text.splitText / wholeText over the node surface.
    if (typeof G.Text === "function") {
      if (!Object.getOwnPropertyDescriptor(G.Text.prototype,
                                           "wholeText")) {
        defGetter(G.Text.prototype, "wholeText", function () {
          var out = "";
          var node = this;
          while (node && node.previousSibling &&
                 node.previousSibling.nodeType === 3) {
            node = node.previousSibling;
          }
          while (node && node.nodeType === 3) {
            out += node.data || "";
            node = node.nextSibling;
          }
          return out;
        });
      }
      if (!Object.getOwnPropertyDescriptor(G.Text.prototype,
                                           "splitText")) {
        defMethod(G.Text.prototype, "splitText",
          function (offset) {
            var data = String(this.data || "");
            var at = Number(offset) >>> 0;
            if (at > data.length) {
              throw domError("IndexSizeError",
                "offset out of range");
            }
            var rest = data.slice(at);
            this.data = data.slice(0, at);
            var doc = this.ownerDocument;
            var created = doc
              ? doc.createTextNode(rest)
              : new G.Text(rest);
            if (this.parentNode) {
              this.parentNode.insertBefore(
                created, this.nextSibling);
            }
            return created;
          });
      }
    }
  }

  // HTMLFormElement.action: resolved URL getter + setter
  // on the form prototype (the Element.prototype getter is
  // getter-only and resolves "" to ""; spec resolves the
  // absent attribute to the document URL). Defining it
  // here also keeps the deferred api178 urlReflect from
  // installing a second, divergent accessor in QuickJS.
  if (typeof G.HTMLFormElement === "function") {
    defAccessor(G.HTMLFormElement.prototype, "action",
      function () {
        var attr = this.getAttribute("action");
        var base = locationInstance
          ? locationInstance.href : "";
        if (!attr) return base;
        try {
          return new G.URL(attr, base).href;
        } catch (e) { return attr; }
      },
      function (v) {
        this.setAttribute("action", String(v));
      });
  }
  // HTMLFormElement.method/length (QuickJS lacked them;
  // tok carries them on the form prototype).
  if (typeof G.HTMLFormElement === "function") {
    var FormProto = G.HTMLFormElement.prototype;
    if (!Object.getOwnPropertyDescriptor(FormProto,
                                         "method")) {
      defAccessor(FormProto, "method",
        function () {
          var value = (this.getAttribute("method") || "")
            .toLowerCase();
          return value === "post" || value === "dialog"
            ? value : "get";
        },
        function (v) {
          this.setAttribute("method", String(v));
        });
    }
    if (!Object.getOwnPropertyDescriptor(FormProto,
                                         "length")) {
      defGetter(FormProto, "length", function () {
        return this.elements ? this.elements.length : 0;
      });
    }
    if (!Object.getOwnPropertyDescriptor(FormProto,
                                         "elements")) {
      var elementsFound = findDescriptor(ElementProto,
                                         "elements");
      if (elementsFound) {
        try {
          Object.defineProperty(FormProto, "elements",
                                elementsFound.desc);
        } catch (e) { /* ignore */ }
      }
    }
  }
  if (typeof G.HTMLSelectElement === "function" &&
      !Object.getOwnPropertyDescriptor(
        G.HTMLSelectElement.prototype, "options")) {
    var optionsFound = findDescriptor(ElementProto,
                                      "options");
    if (optionsFound) {
      try {
        Object.defineProperty(
          G.HTMLSelectElement.prototype, "options",
          optionsFound.desc);
      } catch (e) { /* ignore */ }
    }
  }
  // HTMLAnchorElement URL components over the href IDL
  // attribute (absent in both engines).
  if (typeof G.HTMLAnchorElement === "function") {
    var AnchorProto = G.HTMLAnchorElement.prototype;
    ["protocol", "host", "hostname", "port", "pathname",
     "search", "hash", "origin"].forEach(function (name) {
      if (Object.getOwnPropertyDescriptor(AnchorProto,
                                          name)) return;
      defAccessor(AnchorProto, name,
        function () {
          try {
            return new G.URL(this.href)[name];
          } catch (e) { return ""; }
        },
        name === "origin" ? undefined : function (v) {
          try {
            var url = new G.URL(this.href);
            url[name] = v;
            this.href = url.href;
          } catch (e) { /* ignore */ }
        });
    });
  }

  // ---------- normalize constructors + members ----------
  var CTOR_LENGTHS = {
    Window: 0, Document: 0, HTMLDocument: 0,
    XMLDocument: 0, Element: 0, HTMLElement: 0, Node: 0,
    EventTarget: 0, Event: 1, UIEvent: 1, MouseEvent: 1,
    KeyboardEvent: 1, PointerEvent: 1, CustomEvent: 1,
    MessageEvent: 1, FocusEvent: 1, WheelEvent: 1,
    InputEvent: 1, Navigator: 0, Location: 0, History: 0,
    DocumentFragment: 0, CharacterData: 0, Text: 0,
    Comment: 0, Attr: 0, NamedNodeMap: 0, NodeList: 0,
    HTMLCollection: 0, HTMLFormControlsCollection: 0,
    DOMStringMap: 0, DOMTokenList: 0, ShadowRoot: 0,
    SVGElement: 0, MathMLElement: 0
  };
  Object.keys(CTOR_LENGTHS).forEach(function (name) {
    normalizeCtor(name, CTOR_LENGTHS[name]);
  });
  // Tag interfaces + remaining event interfaces.
  Object.getOwnPropertyNames(G).forEach(function (name) {
    if (/^(HTML|SVG|MathML).*Element$/.test(name) ||
        /Event$/.test(name)) {
      normalizeCtor(name, /Event$/.test(name) ? 1 : 0);
    }
  });
  [EventTargetProto, EventProto, NodeProto, ElementProto,
   HTMLElementProto, DocumentProto, FragmentProto,
   WindowProto, NodeListProto, HTMLCollectionProto,
   NamedNodeMapProto, DOMStringMapProto
  ].forEach(normalizeMembers);
  Object.getOwnPropertyNames(G).forEach(function (name) {
    if (/^(HTML|SVG).*Element$/.test(name) ||
        /Event$/.test(name) ||
        name === "CharacterData" || name === "Text" ||
        name === "Comment" || name === "Attr" ||
        name === "Navigator" || name === "Location" ||
        name === "History" || name === "DOMTokenList") {
      var ctor = G[name];
      if (typeof ctor === "function" && ctor.prototype) {
        normalizeMembers(ctor.prototype);
      }
    }
  });
})();

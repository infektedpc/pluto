// Selection / Range / DataTransfer / clipboard family
// (round R7, Erin 2026-12-18 "continue to do rounds and
// rounds of js api's"; ranking + audit in
// tok-js/docs/WEB-API-NEXT.md — Selection 56, Range 57,
// DataTransfer 63, Clipboard 64, DragEvent/ClipboardEvent
// 72).
//
// ONE implementation, run verbatim in both engines (the
// xml/dom_core/css_obs/worker_canvas/wintertc/wasm/
// webaudio precedent): QuickJS installs it after
// webaudio_family.js in every realm (bindings/api178.rs);
// tok-js evals it as prelude part 20 (build.rs), and the
// tok worker overlay re-invokes
// __plutoSelectionApplyWorker after turning the page realm
// into a worker realm (the whole family is Window-only).
//
// What already existed: the Range/Selection core —
// QuickJS in Rust (bindings/range.rs), tok-js mirrored in
// dom_prelude.js stage K — with the same semantics but
// divergent shape (QuickJS instances tagged
// [object Object], no constructor property, enumerable
// globals, method names empty; tok-only intersectsNode /
// comparePoint / isPointInRange / createContextual-
// Fragment / Selection.empty/setPosition/modify /
// selectionchange). This family is the shape + missing-
// surface layer over that core, identical in both:
// AbstractRange (the boundary getters move there, per
// spec) + StaticRange, a legal `new Range()` (both
// engines threw Illegal constructor; spec creates a range
// collapsed at the document), Range constants on ctor +
// prototype, detach, the tok-only Range/Selection methods
// in both engines, selectionchange in QuickJS (tok
// already fired it async/coalesced on document; detected
// via the pre-existing modify so tok does not double-
// fire), document.onselectionchange, DOMRect/DOMRectList
// range rects (were plain objects / Array), and
// deleteContents returning undefined (was null).
//
// DataTransfer is reimplemented whole (was a minimal
// class in api178.js / a prelude twin: own-property
// methods, types a plain mutable Array, "text" and
// "text/plain" stored as different formats): spec format
// normalisation (text -> text/plain, url ->
// text/uri-list, ASCII lowercase), DataTransferItem /
// DataTransferItemList (add/remove/clear, getAsString /
// getAsFile), FileList, frozen types (with "Files"),
// dropEffect/effectAllowed enum validation,
// setDragImage. DragEvent/ClipboardEvent/InputEvent get
// validated init + spec prototype chains (InputEvent was
// chained to Event, not UIEvent, and dropped
// isComposing); InputEvent.getTargetRanges returns the
// init targetRanges.
//
// Clipboard: Clipboard + ClipboardItem constructors and
// navigator.clipboard as a real Clipboard instance
// (EventTarget) with read/readText/write/writeText.
// Pluto has NO clipboard backend (permissions.rs: the
// feature is deferred, query() reports "denied" for (R12; was "prompt")
// clipboard-read/write and no prompt UI exists), so every
// operation rejects NotAllowedError with that reason —
// never a fake grant, never a silent success. (Stage 5b
// supersedes this: registry.hostCompletion is a real
// clipboard backend — platform command or logged memory
// fallback — so read/write and execCommand copy/cut/
// paste work, and queryCommandSupported/Enabled report
// the truth.) ClipboardItem
// itself is real: types/getType/presentationStyle/
// supports, Blob/string/Promise data.
//
// Honest partials: ranges are not live (existing core
// gap: boundaries do not adjust on DOM mutation, a
// removed boundary node goes stale and touching it
// throws TypeError); range rects are border-box unions,
// not line boxes (existing core gap); Selection.modify
// granularity is UA-defined over document text (word =
// whitespace runs, line/sentence/paragraph = text-node
// boundaries — no layout line boxes at this layer);
// setDragImage records the image but no host drag image
// is painted (Pluto dispatches no host drag events with
// a DataTransfer yet, so protected/read-only drag modes
// are unreachable from page code); caretRangeFromPoint /
// caretPositionFromPoint resolve to the element under
// the point, collapsed at its start (no text caret
// mapping exposed to JS); clipboard has no backend (see
// above).
(function () {
  "use strict";
  var G = globalThis;

  var WINDOW_ONLY = ["Selection", "Range", "AbstractRange",
    "StaticRange", "DataTransfer", "DataTransferItem",
    "DataTransferItemList", "DragEvent", "ClipboardEvent",
    "Clipboard", "ClipboardItem", "InputEvent", "FileList",
    "CaretPosition"];
  function applyWorker() {
    WINDOW_ONLY.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
    try {
      if (G.navigator &&
          Object.prototype.hasOwnProperty.call(
            G.navigator, "clipboard")) {
        delete G.navigator.clipboard;
      }
    } catch (e) { /* locked */ }
  }
  Object.defineProperty(G, "__plutoSelectionApplyWorker", {
    value: applyWorker, writable: true, configurable: true
  });
  // NB: do not touch G.document here — in QuickJS the
  // document global getter throws before a host is
  // attached at install time (dom_core/css_obs guard on
  // constructors for the same reason).
  if (typeof G.Range !== "function" ||
      typeof G.Selection !== "function" ||
      typeof G.Node !== "function") {
    // Worker / service-worker realm: the family is
    // Window-only; drop the api178 leftovers.
    applyWorker();
    return;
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
    } catch (e) { /* frozen proto */ }
  }
  function finishCtor(ctor, name, length, proto) {
    Object.defineProperty(ctor, "name", { value: name });
    Object.defineProperty(ctor, "length", { value: length });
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
  // WebIDL unsigned long: NaN/Infinity -> 0, truncate,
  // modulo 2^32 (negatives wrap).
  function toUint32(value) {
    var n = Number(value);
    if (!isFinite(n)) return 0;
    n = Math.trunc(n) % 4294967296;
    return n < 0 ? n + 4294967296 : n;
  }
  function toLong(value) {
    var n = Number(value);
    if (!isFinite(n)) return 0;
    return Math.trunc(n);
  }
  function requireNew(self, ctor, name) {
    if (!self || typeof self !== "object" ||
        !(self instanceof ctor)) {
      throw new TypeError("Failed to construct '" + name +
        "': Please use the 'new' operator, this DOM object " +
        "constructor cannot be called as a function.");
    }
  }
  function brandError(iface, member) {
    return new TypeError(iface + "." + member +
      " called on incompatible receiver");
  }
  // tok-js has no Object.prototype.isPrototypeOf.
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
  // tok-js instanceof mis-walks Proxy prototype chains
  // (css_obs precedent): proxy-backed list interfaces
  // carry a correct @@hasInstance in both engines.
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
  function isIndex(prop) {
    if (typeof prop !== "string" || prop === "") return false;
    var n = Number(prop);
    return String(n) === prop && n >= 0 &&
      Math.floor(n) === n && n < 4294967295;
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
  // Indexed platform-object proxy over itemsFn (the
  // css_obs makeListProxy shape).
  function makeListProxy(proto, itemsFn, slots) {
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
    slots.set(proxy, itemsFn);
    slots.set(target, itemsFn);
    return proxy;
  }
  function defineListProto(name, proto, slots) {
    function items(self) {
      var fn = slots.get(self);
      if (!fn) throw brandError(name, "length");
      return fn();
    }
    defGetter(proto, "length", function () {
      return items(this).length;
    });
    defMethod(proto, "item", function (index) {
      var list = items(this);
      var i = toUint32(index);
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

  // ---------- boundary helpers over the live DOM ----------
  function isNode(value) {
    return !!value && typeof value === "object" &&
      value instanceof G.Node;
  }
  function nodeArg(value) {
    if (!isNode(value)) {
      throw new TypeError("argument is not a Node");
    }
    return value;
  }
  function nodeLength(node) {
    var t = node.nodeType;
    if (t === 3 || t === 8 || t === 4) {
      return (node.data || "").length;
    }
    if (t === 1 || t === 9 || t === 11) {
      return node.childNodes.length;
    }
    return null;
  }
  function validateBoundary(node, offset) {
    var t = node.nodeType;
    if (t === 10 || t === 2) {
      throw domError("InvalidNodeTypeError",
        "the node cannot be a range boundary");
    }
    var len = nodeLength(node);
    if (len === null) {
      throw domError("InvalidNodeTypeError",
        "the node cannot be a range boundary");
    }
    if (offset > len) {
      throw domError("IndexSizeError",
        "the offset is outside the node");
    }
  }
  function ancestorChain(node) {
    var chain = [node];
    var cur = node.parentNode;
    var guard = 0;
    while (cur && guard++ < 10000) {
      chain.push(cur);
      cur = cur.parentNode;
    }
    return chain;
  }
  function rootOf(node) {
    var chain = ancestorChain(node);
    return chain[chain.length - 1];
  }
  function childIndex(parent, child) {
    return Array.prototype.indexOf.call(
      parent.childNodes, child);
  }
  // Document-order compare of two boundary points; null
  // when the nodes are in different trees (the range.rs /
  // prelude compareBoundaries algorithm over wrappers).
  function compareBoundaries(aNode, aOff, bNode, bOff) {
    if (aNode === bNode) {
      return aOff < bOff ? -1 : aOff > bOff ? 1 : 0;
    }
    var ca = ancestorChain(aNode);
    var cb = ancestorChain(bNode);
    if (ca[ca.length - 1] !== cb[cb.length - 1]) return null;
    var idx = cb.indexOf(aNode);
    if (idx > 0) {
      return aOff <= childIndex(aNode, cb[idx - 1]) ? -1 : 1;
    }
    idx = ca.indexOf(bNode);
    if (idx > 0) {
      return bOff <= childIndex(bNode, ca[idx - 1]) ? 1 : -1;
    }
    var common = null;
    for (var i = 0; i < ca.length; i++) {
      if (cb.indexOf(ca[i]) >= 0) { common = ca[i]; break; }
    }
    if (!common) return null;
    var childA = ca[ca.indexOf(common) - 1];
    var childB = cb[cb.indexOf(common) - 1];
    var ia = childIndex(common, childA);
    var ib = childIndex(common, childB);
    return ia < ib ? -1 : ia > ib ? 1 : 0;
  }

  // ---------- AbstractRange / Range / StaticRange ----------
  var RangeProto = G.Range.prototype;
  var SelectionProto = G.Selection.prototype;
  // tok-js already fires selectionchange (and has
  // modify); QuickJS has neither. Detect before this
  // family installs modify in both.
  var hostFiresSelectionChange =
    typeof SelectionProto.modify === "function";

  var rangeDelegates = new WeakMap();
  var AbstractRangeProto = Object.create(Object.prototype);
  var AbstractRangeCtor =
    illegalCtor("AbstractRange", AbstractRangeProto);

  var staticRangeSlots = new WeakMap();
  var StaticRangeProto = Object.create(AbstractRangeProto);
  var StaticRangeCtor = function StaticRange(init) {
    requireNew(this, StaticRangeCtor, "StaticRange");
    if (!init || typeof init !== "object") {
      throw new TypeError("Failed to construct " +
        "'StaticRange': parameter 1 is not of type " +
        "'StaticRangeInit'.");
    }
    var startNode = nodeArg(init.startContainer);
    var endNode = nodeArg(init.endContainer);
    var startOffset = toUint32(init.startOffset);
    var endOffset = toUint32(init.endOffset);
    validateBoundary(startNode, startOffset);
    validateBoundary(endNode, endOffset);
    // Initialise `this`, not a fresh object: tok-js
    // derived-class constructors ignore a base
    // constructor's return-override object, so a
    // subclass instance would lose its slot.
    var obj = this;
    staticRangeSlots.set(obj, {
      startContainer: startNode, startOffset: startOffset,
      endContainer: endNode, endOffset: endOffset
    });
    return obj;
  };
  finishCtor(StaticRangeCtor, "StaticRange", 1,
             StaticRangeProto);
  Object.setPrototypeOf(StaticRangeCtor, AbstractRangeCtor);

  // Move the boundary getters to AbstractRange.prototype
  // (spec home), delegating to the captured core getters
  // for live Range instances and reading the slot for
  // StaticRange instances.
  ["startContainer", "startOffset", "endContainer",
   "endOffset", "collapsed"].forEach(function (name) {
    var desc = Object.getOwnPropertyDescriptor(
      RangeProto, name);
    var coreGet = desc && desc.get;
    if (desc && desc.configurable) {
      try { delete RangeProto[name]; } catch (e) {}
    }
    defGetter(AbstractRangeProto, name, function () {
      var slot = staticRangeSlots.get(this);
      if (slot) {
        if (name === "collapsed") {
          return slot.startContainer === slot.endContainer &&
            slot.startOffset === slot.endOffset;
        }
        return slot[name];
      }
      if (protoIncludes(RangeProto, this)) {
        if (coreGet) {
          return coreGet.call(
            rangeDelegates.get(this) || this);
        }
      }
      throw new TypeError(
        "called on a non-Range object");
    });
  });
  Object.setPrototypeOf(RangeProto, AbstractRangeProto);

  // Subclass instances: tok-js derived constructors
  // ignore the return-override range object, so map the
  // subclass `this` to the core range and resolve the
  // receiver in every Range member below.
  var RangeCtor = function Range() {
    requireNew(this, RangeCtor, "Range");
    var range = G.document.createRange();
    var proto = Object.getPrototypeOf(this);
    if (proto && proto !== RangeProto) {
      try { Object.setPrototypeOf(range, proto); }
      catch (e) { /* subclass proto locked */ }
      rangeDelegates.set(this, range);
    }
    return range;
  };
  finishCtor(RangeCtor, "Range", 0, RangeProto);
  Object.setPrototypeOf(RangeCtor, AbstractRangeCtor);
  defGlobal("AbstractRange", AbstractRangeCtor);
  defGlobal("Range", RangeCtor);
  defGlobal("StaticRange", StaticRangeCtor);
  [["START_TO_START", 0], ["START_TO_END", 1],
   ["END_TO_END", 2], ["END_TO_START", 3]
  ].forEach(function (pair) {
    [RangeCtor, RangeProto].forEach(function (target) {
      Object.defineProperty(target, pair[0], {
        value: pair[1], writable: false, enumerable: true,
        configurable: false
      });
    });
  });

  function rangeBrand(self) {
    if (!self || typeof self !== "object" ||
        !protoIncludes(RangeProto, self)) {
      throw new TypeError("called on a non-Range object");
    }
  }
  // Normalise the core Range members: WebIDL name/length/
  // enumerable, offset conversion, boolean conversion,
  // deleteContents undefined. Wrapping (not just renaming)
  // where conversion differs between the engines.
  var RANGE_LENGTHS = {
    setStart: 2, setEnd: 2, setStartBefore: 1,
    setStartAfter: 1, setEndBefore: 1, setEndAfter: 1,
    selectNode: 1, selectNodeContents: 1, collapse: 0,
    cloneRange: 0, toString: 0, cloneContents: 0,
    extractContents: 0, deleteContents: 0, insertNode: 1,
    surroundContents: 1, compareBoundaryPoints: 2
  };
  Object.keys(RANGE_LENGTHS).forEach(function (name) {
    var desc = Object.getOwnPropertyDescriptor(
      RangeProto, name);
    if (!desc || typeof desc.value !== "function") return;
    var original = desc.value;
    var wrapped = function () {
      return original.apply(
        rangeDelegates.get(this) || this, arguments);
    };
    if (name === "setStart" || name === "setEnd") {
      wrapped = function (node, offset) {
        return original.call(
          rangeDelegates.get(this) || this,
          node, toUint32(offset));
      };
    } else if (name === "compareBoundaryPoints") {
      wrapped = function (how, other) {
        return original.call(
          rangeDelegates.get(this) || this,
          toUint32(how), other);
      };
    } else if (name === "collapse") {
      wrapped = function (toStart) {
        return original.call(
          rangeDelegates.get(this) || this, !!toStart);
      };
    } else if (name === "deleteContents") {
      wrapped = function () {
        original.call(rangeDelegates.get(this) || this);
        return undefined;
      };
    }
    defMethod(RangeProto, name, wrapped, RANGE_LENGTHS[name]);
  });
  var cacDesc = Object.getOwnPropertyDescriptor(
    RangeProto, "commonAncestorContainer");
  if (cacDesc && cacDesc.get) {
    var cacGet = cacDesc.get;
    defGetter(RangeProto, "commonAncestorContainer",
      function () {
        rangeBrand(this);
        return cacGet.call(rangeDelegates.get(this) || this);
      });
  }

  // Range methods tok had and QuickJS lacked (now one
  // implementation in both), plus legacy detach.
  defMethod(RangeProto, "intersectsNode", function (node) {
    rangeBrand(this);
    node = nodeArg(node);
    if (rootOf(node) !== rootOf(this.startContainer)) {
      return false;
    }
    var parent = node.parentNode;
    if (!parent) return true;
    var offset = childIndex(parent, node);
    return compareBoundaries(parent, offset,
             this.endContainer, this.endOffset) === -1 &&
           compareBoundaries(parent, offset + 1,
             this.startContainer, this.startOffset) === 1;
  }, 1);
  defMethod(RangeProto, "comparePoint",
    function (node, offset) {
      rangeBrand(this);
      node = nodeArg(node);
      offset = toUint32(offset);
      validateBoundary(node, offset);
      if (rootOf(node) !== rootOf(this.startContainer)) {
        throw domError("WrongDocumentError",
          "the node is in a different document");
      }
      if (compareBoundaries(node, offset,
            this.startContainer, this.startOffset) === -1) {
        return -1;
      }
      if (compareBoundaries(node, offset,
            this.endContainer, this.endOffset) === 1) {
        return 1;
      }
      return 0;
    }, 2);
  defMethod(RangeProto, "isPointInRange",
    function (node, offset) {
      rangeBrand(this);
      node = nodeArg(node);
      if (rootOf(node) !== rootOf(this.startContainer)) {
        return false;
      }
      offset = toUint32(offset);
      validateBoundary(node, offset);
      return compareBoundaries(node, offset,
               this.startContainer,
               this.startOffset) !== -1 &&
             compareBoundaries(node, offset,
               this.endContainer, this.endOffset) !== 1;
    }, 2);
  defMethod(RangeProto, "createContextualFragment",
    function (html) {
      rangeBrand(this);
      var text = domString(html);
      var context = this.startContainer;
      if (!context || context.nodeType !== 1) {
        context = context && context.parentNode;
      }
      var tag = context && context.tagName
        ? context.tagName.toLowerCase() : "div";
      if (tag === "html") tag = "body";
      var scratch = G.document.createElement(tag);
      scratch.innerHTML = text;
      var frag = G.document.createDocumentFragment();
      while (scratch.firstChild) {
        frag.appendChild(scratch.firstChild);
      }
      return frag;
    }, 1);
  defMethod(RangeProto, "detach", function () {
    rangeBrand(this);
    return undefined;
  }, 0);

  // Range rects as DOMRect / DOMRectList (were plain
  // objects / Array in both engines). DOMRectList's own
  // members brand-check through the css_obs slot map, so
  // patch them to fall back to this family's slot.
  var rectListSlots = new WeakMap();
  if (typeof G.DOMRect === "function" &&
      typeof G.DOMRectList === "function") {
    var rectListProto = G.DOMRectList.prototype;
    ["length", "item", "forEach", "entries", "keys",
     "values"].forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(
        rectListProto, name);
      if (!desc) return;
      if (name === "length" && desc.get) {
        var coreLength = desc.get;
        defGetter(rectListProto, "length", function () {
          var fn = rectListSlots.get(this);
          if (fn) return fn().length;
          return coreLength.call(this);
        });
      } else if (typeof desc.value === "function") {
        var core = desc.value;
        var len = name === "item" || name === "forEach"
          ? 1 : 0;
        defMethod(rectListProto, name, function () {
          var fn = rectListSlots.get(this);
          if (!fn) return core.apply(this, arguments);
          var list = fn();
          if (name === "item") {
            var i = toUint32(arguments[0]);
            return i < list.length ? list[i] : null;
          }
          if (name === "forEach") {
            var cb = arguments[0];
            if (typeof cb !== "function") {
              throw new TypeError("DOMRectList.forEach: " +
                "callback is not a function");
            }
            for (var j = 0; j < list.length; j++) {
              cb.call(arguments[1], list[j], j, this);
            }
            return undefined;
          }
          return makeIterator(list, name);
        }, len);
      }
    });
    try {
      Object.defineProperty(rectListProto, Symbol.iterator, {
        value: rectListProto.values, writable: true,
        configurable: true
      });
    } catch (e) { /* locked */ }
    var toRect = function (r) {
      if (r instanceof G.DOMRect) return r;
      return new G.DOMRect(r.x, r.y, r.width, r.height);
    };
    var rectsDesc = Object.getOwnPropertyDescriptor(
      RangeProto, "getClientRects");
    var boxDesc = Object.getOwnPropertyDescriptor(
      RangeProto, "getBoundingClientRect");
    if (rectsDesc && typeof rectsDesc.value === "function") {
      var coreRects = rectsDesc.value;
      defMethod(RangeProto, "getClientRects", function () {
        rangeBrand(this);
        var self = this;
        var cache = null;
        return makeListProxy(rectListProto, function () {
          if (!cache) {
            cache = Array.prototype.map.call(
              coreRects.call(
                rangeDelegates.get(self) || self), toRect);
          }
          return cache;
        }, rectListSlots);
      }, 0);
    }
    if (boxDesc && typeof boxDesc.value === "function") {
      var coreBox = boxDesc.value;
      defMethod(RangeProto, "getBoundingClientRect",
        function () {
          rangeBrand(this);
          return toRect(coreBox.call(
            rangeDelegates.get(this) || this));
        }, 0);
    }
  }

  // ---------- Selection ----------
  var SelectionCtor = illegalCtor("Selection", SelectionProto);
  defGlobal("Selection", SelectionCtor);
  function selectionBrand(self) {
    if (!self || typeof self !== "object" ||
        !protoIncludes(SelectionProto, self)) {
      throw new TypeError(
        "called on a non-Selection object");
    }
  }
  var selectionChangeScheduled = false;
  function fireSelectionChange() {
    if (hostFiresSelectionChange) return; // tok core fires
    if (selectionChangeScheduled) return;
    selectionChangeScheduled = true;
    Promise.resolve().then(function () {
      selectionChangeScheduled = false;
      if (G.document) {
        G.document.dispatchEvent(new G.Event(
          "selectionchange",
          { bubbles: true, cancelable: false }));
      }
    });
  }
  // Getters: brand + WebIDL shape.
  ["anchorNode", "anchorOffset", "focusNode",
   "focusOffset", "isCollapsed", "rangeCount", "type",
   "direction"].forEach(function (name) {
    var desc = Object.getOwnPropertyDescriptor(
      SelectionProto, name);
    if (!desc || !desc.get) return;
    var coreGet = desc.get;
    defGetter(SelectionProto, name, function () {
      selectionBrand(this);
      return coreGet.call(this);
    });
  });
  var SELECTION_LENGTHS = {
    getRangeAt: 1, addRange: 1, removeRange: 1,
    removeAllRanges: 0, collapse: 0, collapseToStart: 0,
    collapseToEnd: 0, extend: 1, selectAllChildren: 1,
    setBaseAndExtent: 4, deleteFromDocument: 0,
    toString: 0, containsNode: 1
  };
  var SELECTION_MUTATORS = {
    addRange: true, removeRange: true,
    removeAllRanges: true, collapse: true,
    collapseToStart: true, collapseToEnd: true,
    extend: true, selectAllChildren: true,
    setBaseAndExtent: true, deleteFromDocument: true
  };
  var selectionCore = {};
  Object.keys(SELECTION_LENGTHS).forEach(function (name) {
    var desc = Object.getOwnPropertyDescriptor(
      SelectionProto, name);
    if (!desc || typeof desc.value !== "function") return;
    selectionCore[name] = desc.value;
  });
  Object.keys(SELECTION_LENGTHS).forEach(function (name) {
    var original = selectionCore[name];
    if (!original) return;
    var wrapped = function () {
      selectionBrand(this);
      var args = Array.prototype.slice.call(arguments);
      if (name === "getRangeAt") {
        args[0] = toLong(args[0]);
      } else if (name === "collapse") {
        // Spec: collapse(null) removes all ranges.
        if (args[0] === null || args[0] === undefined) {
          var cleared = selectionCore.removeAllRanges
            .call(this);
          fireSelectionChange();
          return cleared;
        }
        args[1] = args[1] === undefined
          ? 0 : toUint32(args[1]);
      } else if (name === "extend") {
        args[1] = args[1] === undefined
          ? 0 : toUint32(args[1]);
      } else if (name === "setBaseAndExtent") {
        args[1] = toUint32(args[1]);
        args[3] = toUint32(args[3]);
      } else if (name === "containsNode") {
        args[1] = !!args[1];
      }
      var result = original.apply(this, args);
      if (SELECTION_MUTATORS[name]) fireSelectionChange();
      return result;
    };
    defMethod(SelectionProto, name, wrapped,
              SELECTION_LENGTHS[name]);
  });
  // empty / setPosition (tok-only before this round).
  defMethod(SelectionProto, "empty", function () {
    selectionBrand(this);
    var result = selectionCore.removeAllRanges.call(this);
    fireSelectionChange();
    return result;
  }, 0);
  defMethod(SelectionProto, "setPosition",
    function (node, offset) {
      selectionBrand(this);
      if (node === null || node === undefined) {
        var cleared = selectionCore.removeAllRanges
          .call(this);
        fireSelectionChange();
        return cleared;
      }
      var result = selectionCore.collapse.call(
        this, node,
        offset === undefined ? 0 : toUint32(offset));
      fireSelectionChange();
      return result;
    }, 0);
  // modify(alter, direction, granularity): UA-defined
  // granularity over the document's text in order. Flat
  // text index maps focus <-> (text node, offset).
  function documentTextNodes() {
    var out = [];
    var stack = [G.document];
    while (stack.length) {
      var node = stack.pop();
      if (node.nodeType === 3) out.push(node);
      var kids = node.childNodes;
      for (var i = kids.length - 1; i >= 0; i--) {
        stack.push(kids[i]);
      }
    }
    return out;
  }
  defMethod(SelectionProto, "modify",
    function (alter, direction, granularity) {
      selectionBrand(this);
      if (!this.focusNode) return undefined;
      var extendSelection =
        domString(alter === undefined ? "" : alter) ===
          "extend";
      var dir = domString(
        direction === undefined ? "" : direction);
      var forward = dir !== "backward" && dir !== "left";
      var gran = domString(
        granularity === undefined ? "" : granularity);
      var texts = documentTextNodes();
      if (!texts.length) return undefined;
      var starts = [];
      var flat = "";
      texts.forEach(function (t) {
        starts.push(flat.length);
        flat += t.data || "";
      });
      var focusNode = this.focusNode;
      var focusOffset = this.focusOffset;
      var pos;
      var ti = texts.indexOf(focusNode);
      if (ti >= 0) {
        pos = starts[ti] + focusOffset;
      } else {
        // Focus on an element/document boundary: the flat
        // position of the first text at/after it (forward)
        // or the end of the last text before it.
        pos = forward ? flat.length : 0;
        for (var i = 0; i < texts.length; i++) {
          var cmp = compareBoundaries(
            texts[i], 0, focusNode, focusOffset);
          if (forward && cmp !== null && cmp >= 0) {
            pos = starts[i];
            break;
          }
          if (!forward && cmp !== null && cmp < 0) {
            pos = starts[i] + (texts[i].data || "").length;
          }
        }
      }
      var target = pos;
      if (gran === "document" ||
          gran === "documentboundary") {
        target = forward ? flat.length : 0;
      } else if (gran === "word") {
        if (forward) {
          while (target < flat.length &&
                 /\s/.test(flat.charAt(target))) target++;
          while (target < flat.length &&
                 !/\s/.test(flat.charAt(target))) target++;
        } else {
          while (target > 0 &&
                 /\s/.test(flat.charAt(target - 1))) {
            target--;
          }
          while (target > 0 &&
                 !/\s/.test(flat.charAt(target - 1))) {
            target--;
          }
        }
      } else if (gran === "line" ||
                 gran === "lineboundary" ||
                 gran === "paragraph" ||
                 gran === "sentence") {
        // No layout line boxes: text-node boundaries.
        var idx = 0;
        for (var j = 0; j < texts.length; j++) {
          if (starts[j] <= pos) idx = j;
        }
        if (forward) {
          target = starts[idx] +
            (texts[idx].data || "").length;
          if (target === pos && idx + 1 < texts.length) {
            target = starts[idx + 1] +
              (texts[idx + 1].data || "").length;
          }
        } else {
          target = starts[idx];
          if (target === pos && idx > 0) {
            target = starts[idx - 1];
          }
        }
      } else { // character (default)
        target = pos + (forward ? 1 : -1);
      }
      if (target < 0) target = 0;
      if (target > flat.length) target = flat.length;
      var node = texts[texts.length - 1];
      var offset = (node.data || "").length;
      for (var k = 0; k < texts.length; k++) {
        var len = (texts[k].data || "").length;
        if (target <= starts[k] + len) {
          node = texts[k];
          offset = target - starts[k];
          break;
        }
      }
      if (extendSelection) {
        selectionCore.extend.call(this, node, offset);
      } else {
        selectionCore.collapse.call(this, node, offset);
      }
      fireSelectionChange();
      return undefined;
    }, 0);

  // getSelection / createRange shape (QuickJS installs
  // window.getSelection as an enumerable own property).
  try {
    var gsDesc = Object.getOwnPropertyDescriptor(
      G, "getSelection");
    if (gsDesc && typeof gsDesc.value === "function") {
      try {
        Object.defineProperty(gsDesc.value, "name",
          { value: "getSelection" });
        Object.defineProperty(gsDesc.value, "length",
          { value: 0 });
      } catch (e) { /* locked */ }
      if (gsDesc.enumerable) {
        Object.defineProperty(G, "getSelection", {
          value: gsDesc.value, writable: true,
          configurable: true, enumerable: false
        });
      }
    }
  } catch (e) { /* locked */ }
  if (typeof G.Document === "function" &&
      G.Document.prototype) {
    ["getSelection", "createRange"].forEach(function (name) {
      var desc = Object.getOwnPropertyDescriptor(
        G.Document.prototype, name);
      if (desc && typeof desc.value === "function") {
        defMethod(G.Document.prototype, name, desc.value, 0);
      }
    });
  }

  // document.onselectionchange (handler property over
  // addEventListener, so dispatch above reaches it).
  if (typeof G.Document === "function" &&
      G.Document.prototype) {
    var docProto = G.Document.prototype;
    if (!Object.getOwnPropertyDescriptor(
          docProto, "onselectionchange")) {
      var selectionHandler = null;
      defAccessor(docProto, "onselectionchange",
        function () { return selectionHandler; },
        function (handler) {
          if (selectionHandler) {
            this.removeEventListener(
              "selectionchange", selectionHandler);
            selectionHandler = null;
          }
          if (typeof handler === "function") {
            selectionHandler = handler;
            this.addEventListener(
              "selectionchange", handler);
          }
        });
    }
  }

  // ---------- FileList ----------
  var fileListSlots = new WeakMap();
  var FileListProto = Object.create(Object.prototype);
  var FileListCtor = illegalCtor("FileList", FileListProto);
  defineListProto("FileList", FileListProto, fileListSlots);
  defGlobal("FileList", FileListCtor);
  fixHasInstance(FileListCtor);

  // ---------- DataTransfer ----------
  var dtSlots = new WeakMap();
  var dtItemSlots = new WeakMap();
  var dtItemListSlots = new WeakMap(); // list -> itemsFn
  var dtListOwners = new WeakMap(); // list -> DT slot
  var DataTransferItemProto = Object.create(Object.prototype);
  var DataTransferItemCtor = illegalCtor(
    "DataTransferItem", DataTransferItemProto);
  defGlobal("DataTransferItem", DataTransferItemCtor);
  var DataTransferItemListProto =
    Object.create(Object.prototype);
  var DataTransferItemListCtor = illegalCtor(
    "DataTransferItemList", DataTransferItemListProto);
  defGlobal("DataTransferItemList", DataTransferItemListCtor);
  fixHasInstance(DataTransferItemListCtor);
  var DataTransferProto = Object.create(Object.prototype);

  function normalizeFormat(format) {
    var f = domString(format).toLowerCase();
    if (f === "text") return "text/plain";
    if (f === "url") return "text/uri-list";
    return f;
  }
  function dtSlot(self, member) {
    var slot = dtSlots.get(self);
    if (!slot) throw brandError("DataTransfer", member);
    return slot;
  }
  function invalidateTypes(slot) { slot.typesCache = null; }
  function makeItem(entry) {
    var obj = Object.create(DataTransferItemProto);
    dtItemSlots.set(obj, entry);
    entry.obj = obj;
    return obj;
  }
  function addEntry(slot, entry) {
    makeItem(entry);
    slot.entries.push(entry);
    invalidateTypes(slot);
    return entry;
  }
  function findStringEntry(slot, type) {
    for (var i = 0; i < slot.entries.length; i++) {
      var e = slot.entries[i];
      if (e.kind === "string" && e.type === type) return e;
    }
    return null;
  }
  var DataTransferCtor = function DataTransfer() {
    requireNew(this, DataTransferCtor, "DataTransfer");
    var obj = this; // see StaticRange: initialise this
    var slot = {
      entries: [], dropEffect: "none",
      effectAllowed: "uninitialized", typesCache: null,
      dragImage: null, items: null, files: null
    };
    dtSlots.set(obj, slot);
    slot.items = makeListProxy(DataTransferItemListProto,
      function () {
        return slot.entries.map(function (e) { return e.obj; });
      }, dtItemListSlots);
    dtListOwners.set(slot.items, slot);
    slot.files = makeListProxy(FileListProto, function () {
      return slot.entries.filter(function (e) {
        return e.kind === "file";
      }).map(function (e) { return e.file; });
    }, fileListSlots);
    return obj;
  };
  finishCtor(DataTransferCtor, "DataTransfer", 0,
             DataTransferProto);
  defGlobal("DataTransfer", DataTransferCtor);

  var DROP_EFFECTS = ["none", "copy", "link", "move"];
  var EFFECTS_ALLOWED = ["none", "copy", "copyLink",
    "copyMove", "link", "linkMove", "move", "all",
    "uninitialized"];
  function enumAccessor(prop, values, typeName) {
    defAccessor(DataTransferProto, prop,
      function () { return dtSlot(this, prop)[prop]; },
      function (value) {
        var slot = dtSlot(this, prop);
        var v = domString(value);
        if (values.indexOf(v) < 0) {
          throw new TypeError("The provided value '" + v +
            "' is not a valid enum value of type " +
            typeName + ".");
        }
        slot[prop] = v;
      });
  }
  enumAccessor("dropEffect", DROP_EFFECTS, "DropEffect");
  enumAccessor("effectAllowed", EFFECTS_ALLOWED,
               "EffectAllowed");
  defGetter(DataTransferProto, "types", function () {
    var slot = dtSlot(this, "types");
    if (!slot.typesCache) {
      var types = [];
      slot.entries.forEach(function (e) {
        var t = e.kind === "file" ? "Files" : e.type;
        if (types.indexOf(t) < 0) types.push(t);
      });
      slot.typesCache = Object.freeze(types);
    }
    return slot.typesCache;
  });
  defGetter(DataTransferProto, "files", function () {
    return dtSlot(this, "files").files;
  });
  defGetter(DataTransferProto, "items", function () {
    return dtSlot(this, "items").items;
  });
  defMethod(DataTransferProto, "setData",
    function (format, data) {
      var slot = dtSlot(this, "setData");
      var type = normalizeFormat(format);
      var existing = findStringEntry(slot, type);
      if (existing) {
        slot.entries.splice(
          slot.entries.indexOf(existing), 1);
      }
      addEntry(slot, { kind: "string", type: type,
                       data: domString(data) });
      return undefined;
    }, 2);
  defMethod(DataTransferProto, "getData", function (format) {
    var slot = dtSlot(this, "getData");
    var entry = findStringEntry(
      slot, normalizeFormat(format));
    return entry ? entry.data : "";
  }, 1);
  defMethod(DataTransferProto, "clearData",
    function (format) {
      var slot = dtSlot(this, "clearData");
      if (format === undefined) {
        slot.entries = slot.entries.filter(function (e) {
          return e.kind !== "string";
        });
      } else {
        var entry = findStringEntry(
          slot, normalizeFormat(format));
        if (entry) {
          slot.entries.splice(
            slot.entries.indexOf(entry), 1);
        }
      }
      invalidateTypes(slot);
      return undefined;
    }, 0);
  defMethod(DataTransferProto, "setDragImage",
    function (image, x, y) {
      var slot = dtSlot(this, "setDragImage");
      if (!image || typeof image !== "object" ||
          typeof G.Element !== "function" ||
          !(image instanceof G.Element)) {
        throw new TypeError("DataTransfer.setDragImage: " +
          "parameter 1 is not of type 'Element'.");
      }
      // Recorded, not painted: Pluto dispatches no host
      // drag with a drag image yet (stated partial).
      slot.dragImage = { image: image,
        x: toLong(x), y: toLong(y) };
      return undefined;
    }, 3);

  // DataTransferItem
  function itemSlot(self, member) {
    var slot = dtItemSlots.get(self);
    if (!slot) {
      throw brandError("DataTransferItem", member);
    }
    return slot;
  }
  defGetter(DataTransferItemProto, "kind", function () {
    return itemSlot(this, "kind").kind;
  });
  defGetter(DataTransferItemProto, "type", function () {
    return itemSlot(this, "type").type;
  });
  defMethod(DataTransferItemProto, "getAsString",
    function (callback) {
      var slot = itemSlot(this, "getAsString");
      if (typeof callback !== "function") {
        throw new TypeError("DataTransferItem." +
          "getAsString: parameter 1 is not of type " +
          "'Function'.");
      }
      if (slot.kind !== "string") return undefined;
      var data = slot.data;
      var self = this;
      Promise.resolve().then(function () {
        callback.call(self, data);
      });
      return undefined;
    }, 1);
  defMethod(DataTransferItemProto, "getAsFile",
    function () {
      var slot = itemSlot(this, "getAsFile");
      return slot.kind === "file" ? slot.file : null;
    }, 0);

  // DataTransferItemList (list members via the shared
  // list proto helper, then add/remove/clear).
  defineListProto("DataTransferItemList",
                  DataTransferItemListProto,
                  dtItemListSlots);
  function listOwnerSlot(self, member) {
    var slot = dtListOwners.get(self);
    if (!slot || typeof slot !== "object" ||
        !slot.entries) {
      throw brandError("DataTransferItemList", member);
    }
    return slot;
  }
  defMethod(DataTransferItemListProto, "add",
    function (data, type) {
      var slot = listOwnerSlot(this, "add");
      if (typeof G.File === "function" &&
          data instanceof G.File) {
        var fileEntry = addEntry(slot, {
          kind: "file", type: data.type || "", file: data
        });
        return fileEntry.obj;
      }
      if (type === undefined) {
        throw new TypeError("DataTransferItemList.add: " +
          "parameter 2 is required when parameter 1 is " +
          "a string.");
      }
      var t = domString(type).toLowerCase();
      if (findStringEntry(slot, t)) return null;
      var entry = addEntry(slot, {
        kind: "string", type: t, data: domString(data)
      });
      return entry.obj;
    }, 1);
  defMethod(DataTransferItemListProto, "remove",
    function (index) {
      var slot = listOwnerSlot(this, "remove");
      var i = toUint32(index);
      if (i < slot.entries.length) {
        slot.entries.splice(i, 1);
        invalidateTypes(slot);
      }
      return undefined;
    }, 1);
  defMethod(DataTransferItemListProto, "clear",
    function () {
      var slot = listOwnerSlot(this, "clear");
      slot.entries = [];
      invalidateTypes(slot);
      return undefined;
    }, 0);

  // ---------- DragEvent / ClipboardEvent / InputEvent --
  // Wrap the core constructors (Rust events.rs / prelude
  // apiEventClass in QuickJS/tok): validated init, spec
  // chains, getTargetRanges. Instances keep the core
  // prototype, so host-dispatched events stay instanceof.
  var inputEventSlots = new WeakMap();
  function wrapEventCtor(name, baseName, validate) {
    var original = G[name];
    if (typeof original !== "function" ||
        !original.prototype) return null;
    var proto = original.prototype;
    var base = typeof G[baseName] === "function"
      ? G[baseName] : G.Event;
    if (base && base.prototype &&
        Object.getPrototypeOf(proto) !== base.prototype) {
      try { Object.setPrototypeOf(proto, base.prototype); }
      catch (e) { /* locked */ }
    }
    var ctor = function (type, init) {
      requireNew(this, ctor, name);
      var checked = validate(init);
      var ev = new original(type, checked.init);
      var thisProto = Object.getPrototypeOf(this);
      if (thisProto && thisProto !== proto) {
        try { Object.setPrototypeOf(ev, thisProto); }
        catch (e) { /* locked */ }
      }
      checked.apply(ev);
      if (this !== ev) {
        // tok-js derived constructors ignore the
        // return-override event; initialise the subclass
        // `this` with the same fields so its getters
        // read the same values.
        checked.apply(this);
        ["type", "bubbles", "cancelable", "composed",
         "isTrusted", "eventPhase", "defaultPrevented",
         "timeStamp", "view", "detail", "screenX",
         "screenY", "clientX", "clientY", "ctrlKey",
         "shiftKey", "altKey", "metaKey", "button",
         "buttons", "relatedTarget"].forEach(
          function (field) {
            try {
              if (ev[field] !== undefined) {
                this[field] = ev[field];
              }
            } catch (e) { /* read-only field */ }
          }.bind(this));
      }
      return ev;
    };
    finishCtor(ctor, name, 1, proto);
    if (base) {
      try { Object.setPrototypeOf(ctor, base); }
      catch (e) { /* locked */ }
    }
    defGlobal(name, ctor);
    return ctor;
  }
  function dataTransferInit(init, prop, iface) {
    var dict = init && typeof init === "object" ? init : {};
    var value = dict[prop];
    if (value !== undefined && value !== null &&
        !dtSlots.get(value)) {
      throw new TypeError("Failed to construct '" + iface +
        "': The provided value is not of type " +
        "'DataTransfer'.");
    }
    return {
      init: dict,
      apply: function (ev) {
        try {
          ev[prop] = value === undefined ? null : value;
        } catch (e) { /* core setter absent */ }
      }
    };
  }
  wrapEventCtor("DragEvent", "MouseEvent", function (init) {
    return dataTransferInit(init, "dataTransfer",
                            "DragEvent");
  });
  wrapEventCtor("ClipboardEvent", "Event", function (init) {
    return dataTransferInit(init, "clipboardData",
                            "ClipboardEvent");
  });
  var InputEventCtor = wrapEventCtor("InputEvent",
    "UIEvent", function (init) {
      var dict = init && typeof init === "object"
        ? init : {};
      var data = dict.data;
      if (data !== undefined && data !== null) {
        data = domString(data);
      }
      var inputType = dict.inputType === undefined
        ? "" : domString(dict.inputType);
      var isComposing = !!dict.isComposing;
      var targetRanges = [];
      if (dict.targetRanges !== undefined) {
        if (!dict.targetRanges ||
            typeof dict.targetRanges.length !== "number") {
          throw new TypeError("Failed to construct " +
            "'InputEvent': targetRanges is not a sequence.");
        }
        for (var i = 0; i < dict.targetRanges.length; i++) {
          var r = dict.targetRanges[i];
          if (!staticRangeSlots.get(r)) {
            throw new TypeError("Failed to construct " +
              "'InputEvent': targetRanges entries must " +
              "be StaticRange objects.");
          }
          targetRanges.push(r);
        }
      }
      return {
        init: dict,
        apply: function (ev) {
          inputEventSlots.set(ev, targetRanges);
          try {
            ev.data = data === undefined ? null : data;
            ev.inputType = inputType;
            ev.isComposing = isComposing;
            ev.view = dict.view || null;
            ev.detail = toLong(dict.detail);
          } catch (e) { /* core setters absent */ }
        }
      };
    });
  if (InputEventCtor) {
    defMethod(InputEventCtor.prototype, "getTargetRanges",
      function () {
        if (!this || typeof this !== "object" ||
            !(this instanceof InputEventCtor)) {
          throw brandError("InputEvent", "getTargetRanges");
        }
        var ranges = inputEventSlots.get(this) || [];
        return ranges.slice();
      }, 0);
  }

  // ---------- Clipboard / ClipboardItem ----------
  // Stage 5b: a real host backend exists
  // (registry.hostCompletion, bindings/host_completion.rs:
  // wl-copy/xclip/xsel/pbcopy command, in-process memory
  // fallback honestly logged host-side when no command
  // answers). read/write/readText/writeText and
  // execCommand copy/cut/paste go through it; only a
  // realm with no host object at all rejects.
  var CLIPBOARD_READ_MSG = "clipboard read is not " +
    "available in this realm (no clipboard host)";
  var CLIPBOARD_WRITE_MSG = "clipboard write is not " +
    "available in this realm (no clipboard host)";
  function clipboardHostCall(kind, request) {
    var reg = G[Symbol.for("pluto.registry")];
    if (!reg || !reg.hostCompletion ||
        typeof reg.hostCompletion.call !== "function") {
      return null;
    }
    try {
      return JSON.parse(reg.hostCompletion.call(kind,
        JSON.stringify(request || {})));
    } catch (e) {
      return null;
    }
  }
  function clipboardHostWrite(text) {
    var answer = clipboardHostCall("clipboardWrite",
      { text: text });
    return !!(answer && answer.ok);
  }
  function clipboardHostRead() {
    var answer = clipboardHostCall("clipboardRead", {});
    return answer && answer.ok &&
      typeof answer.text === "string" ? answer.text : null;
  }
  var clipboardItemSlots = new WeakMap();
  var ClipboardItemProto = Object.create(Object.prototype);
  var SUPPORTED_CLIPBOARD_TYPES = ["text/plain",
    "text/html", "text/uri-list", "image/png",
    "image/jpeg", "image/gif", "image/svg+xml",
    "image/webp"];
  function clipboardTypeSupported(type) {
    return SUPPORTED_CLIPBOARD_TYPES.indexOf(type) >= 0 ||
      type.indexOf("web ") === 0;
  }
  var ClipboardItemCtor = function ClipboardItem(items,
                                                 options) {
    requireNew(this, ClipboardItemCtor, "ClipboardItem");
    if (!items || typeof items !== "object") {
      throw new TypeError("Failed to construct " +
        "'ClipboardItem': parameter 1 is not of type " +
        "'object'.");
    }
    var presentationStyle = "unspecified";
    if (options && typeof options === "object" &&
        options.presentationStyle !== undefined) {
      presentationStyle =
        domString(options.presentationStyle);
      if (["unspecified", "inline", "attachment"]
            .indexOf(presentationStyle) < 0) {
        throw new TypeError("The provided value '" +
          presentationStyle + "' is not a valid enum " +
          "value of type PresentationStyle.");
      }
    }
    var types = Object.keys(items);
    if (!types.length) {
      throw new TypeError("Failed to construct " +
        "'ClipboardItem': At least one type must be " +
        "provided.");
    }
    var data = {};
    types.forEach(function (type) {
      if (!clipboardTypeSupported(type)) {
        throw new TypeError("Failed to construct " +
          "'ClipboardItem': Type " + type +
          " not supported.");
      }
      data[type] = items[type];
    });
    var obj = this; // see StaticRange: initialise this
    clipboardItemSlots.set(obj, {
      types: Object.freeze(types.slice()), data: data,
      presentationStyle: presentationStyle
    });
    return obj;
  };
  finishCtor(ClipboardItemCtor, "ClipboardItem", 1,
             ClipboardItemProto);
  defGlobal("ClipboardItem", ClipboardItemCtor);
  function clipboardItemSlot(self, member) {
    var slot = clipboardItemSlots.get(self);
    if (!slot) throw brandError("ClipboardItem", member);
    return slot;
  }
  defGetter(ClipboardItemProto, "types", function () {
    return clipboardItemSlot(this, "types").types;
  });
  defGetter(ClipboardItemProto, "presentationStyle",
    function () {
      return clipboardItemSlot(
        this, "presentationStyle").presentationStyle;
    });
  defMethod(ClipboardItemProto, "getType", function (type) {
    var slot;
    try {
      slot = clipboardItemSlot(this, "getType");
    } catch (e) {
      return Promise.reject(e);
    }
    var t = domString(type);
    if (!Object.prototype.hasOwnProperty.call(
          slot.data, t)) {
      return Promise.reject(domError("NotFoundError",
        "The type '" + t + "' was not found in this " +
        "ClipboardItem."));
    }
    var value = slot.data[t];
    return Promise.resolve(value).then(function (resolved) {
      if (typeof G.Blob === "function" &&
          resolved instanceof G.Blob) {
        return resolved;
      }
      return new G.Blob([domString(resolved)],
                        { type: t });
    });
  }, 1);
  defMethod(ClipboardItemCtor, "supports", function (type) {
    return clipboardTypeSupported(domString(type));
  }, 1);
  // supports lives on the constructor, not the prototype;
  // defMethod put it on the ctor object above.

  var clipboardSlots = new WeakMap();
  var EventTargetProto = typeof G.EventTarget === "function"
    ? G.EventTarget.prototype : Object.prototype;
  var ClipboardProto = Object.create(EventTargetProto);
  var ClipboardCtor = illegalCtor("Clipboard",
                                  ClipboardProto);
  if (typeof G.EventTarget === "function") {
    try {
      Object.setPrototypeOf(ClipboardCtor, G.EventTarget);
    } catch (e) { /* locked */ }
  }
  defGlobal("Clipboard", ClipboardCtor);
  var clipboardInstance = Object.create(ClipboardProto);
  clipboardSlots.set(clipboardInstance, true);
  function clipboardBrand(self, member) {
    if (!clipboardSlots.get(self)) {
      throw brandError("Clipboard", member);
    }
  }
  defMethod(ClipboardProto, "readText", function () {
    try { clipboardBrand(this, "readText"); }
    catch (e) { return Promise.reject(e); }
    var text = clipboardHostRead();
    if (text === null) {
      return Promise.reject(domError("NotAllowedError",
        CLIPBOARD_READ_MSG));
    }
    return Promise.resolve(text);
  }, 0);
  defMethod(ClipboardProto, "read", function () {
    try { clipboardBrand(this, "read"); }
    catch (e) { return Promise.reject(e); }
    var text = clipboardHostRead();
    if (text === null) {
      return Promise.reject(domError("NotAllowedError",
        CLIPBOARD_READ_MSG));
    }
    if (text === "") return Promise.resolve([]);
    return Promise.resolve([new ClipboardItemCtor({
      "text/plain": text
    })]);
  }, 0);
  defMethod(ClipboardProto, "writeText", function (data) {
    var text;
    try {
      clipboardBrand(this, "writeText");
      text = domString(data);
    } catch (e) { return Promise.reject(e); }
    if (!clipboardHostWrite(text)) {
      return Promise.reject(domError("NotAllowedError",
        CLIPBOARD_WRITE_MSG));
    }
    return Promise.resolve(undefined);
  }, 1);
  defMethod(ClipboardProto, "write", function (data) {
    try {
      clipboardBrand(this, "write");
      if (!data || typeof data.length !== "number") {
        throw new TypeError("Clipboard.write: parameter " +
          "1 is not a sequence of ClipboardItem.");
      }
      for (var i = 0; i < data.length; i++) {
        if (!clipboardItemSlots.get(data[i])) {
          throw new TypeError("Clipboard.write: " +
            "parameter 1 entries must be ClipboardItem " +
            "objects.");
        }
      }
    } catch (e) { return Promise.reject(e); }
    // Text items write through the host; a write with no
    // text/plain item (image-only) has no host route yet
    // and rejects honestly instead of faking success.
    var textPromise = null;
    for (var j = 0; j < data.length; j++) {
      var slot = clipboardItemSlots.get(data[j]);
      if (slot && Object.prototype.hasOwnProperty.call(
            slot.data, "text/plain")) {
        textPromise = Promise.resolve(
          slot.data["text/plain"]).then(function (value) {
          if (value && typeof value.text === "function") {
            return value.text();
          }
          return domString(value);
        });
        break;
      }
    }
    if (!textPromise) {
      return Promise.reject(domError("NotSupportedError",
        "Clipboard.write: only text/plain items can be " +
        "written by this host"));
    }
    return textPromise.then(function (text) {
      if (!clipboardHostWrite(text)) {
        throw domError("NotAllowedError",
          CLIPBOARD_WRITE_MSG);
      }
      return undefined;
    });
  }, 1);
  // navigator.clipboard: getter on Navigator.prototype
  // returning the singleton (was an own plain object).
  if (G.navigator) {
    var navProto = typeof G.Navigator === "function"
      ? G.Navigator.prototype : null;
    var installed = false;
    if (navProto) {
      try {
        defGetter(navProto, "clipboard", function () {
          if (this !== G.navigator &&
              !(this instanceof G.Navigator)) {
            throw brandError("Navigator", "clipboard");
          }
          return clipboardInstance;
        });
        installed = true;
      } catch (e) { /* locked */ }
    }
    if (installed) {
      try { delete G.navigator.clipboard; }
      catch (e) { /* own prop locked */ }
      if (Object.prototype.hasOwnProperty.call(
            G.navigator, "clipboard")) {
        try {
          Object.defineProperty(G.navigator, "clipboard", {
            get: function () { return clipboardInstance; },
            enumerable: true, configurable: true
          });
        } catch (e) { /* locked */ }
      }
    } else {
      try {
        Object.defineProperty(G.navigator, "clipboard", {
          value: clipboardInstance, writable: true,
          enumerable: true, configurable: true
        });
      } catch (e) { /* locked */ }
    }
  }

  // ---------- document commands + caret ----------
  if (typeof G.Document === "function" &&
      G.Document.prototype) {
    var docProto2 = G.Document.prototype;
    // Drop QuickJS's own-property copies (api178 def on
    // the document instance) so the prototype methods
    // below are the surface in both engines.
    try {
      ["execCommand", "queryCommandSupported",
       "queryCommandEnabled", "queryCommandState",
       "queryCommandValue", "caretRangeFromPoint",
       "caretPositionFromPoint"].forEach(function (name) {
        if (Object.prototype.hasOwnProperty.call(
              G.document, name)) {
          try { delete G.document[name]; } catch (e) {}
        }
      });
    } catch (e) { /* no document attached yet (QuickJS
                    install); own copies, if any, are
                    shadowed by identical behaviour */ }
    var KNOWN_COMMANDS = ["selectall", "copy", "cut",
                          "paste"];
    // Stage 5b: copy/cut/paste run against the host
    // clipboard (above) and the live selection / focused
    // editable, firing the cancelable clipboard event so
    // page handlers can override the data.
    function activeEditable(doc) {
      var el = doc.activeElement;
      if (!el) return null;
      var tag = el.tagName;
      if (tag === "TEXTAREA" ||
          (tag === "INPUT" &&
           typeof el.selectionStart === "number")) {
        return el;
      }
      if (el.isContentEditable) return el;
      return null;
    }
    function selectionText(doc) {
      var el = activeEditable(doc);
      if (el && typeof el.selectionStart === "number" &&
          typeof el.value === "string") {
        return el.value.substring(el.selectionStart,
          el.selectionEnd);
      }
      var sel = typeof G.getSelection === "function"
        ? G.getSelection() : null;
      return sel ? sel.toString() : "";
    }
    function fireClipboardEvent(doc, type, text) {
      var dt = null;
      try {
        dt = new DataTransferCtor();
        if (text) dt.setData("text/plain", text);
      } catch (e) { dt = null; }
      var ev = null;
      try {
        ev = new G.ClipboardEvent(type, {
          bubbles: true, cancelable: true,
          clipboardData: dt
        });
      } catch (e) {
        ev = new G.Event(type, { bubbles: true,
          cancelable: true });
        try { ev.clipboardData = dt; } catch (e2) {}
      }
      var target = doc.activeElement || doc.body || doc;
      try { target.dispatchEvent(ev); } catch (e) {}
      return { event: ev, data: dt };
    }
    function deleteSelection(doc) {
      var el = activeEditable(doc);
      if (el && typeof el.selectionStart === "number" &&
          typeof el.value === "string") {
        var start = el.selectionStart;
        el.value = el.value.substring(0, start) +
          el.value.substring(el.selectionEnd);
        try {
          el.selectionStart = el.selectionEnd = start;
        } catch (e) {}
        return true;
      }
      var sel = typeof G.getSelection === "function"
        ? G.getSelection() : null;
      if (sel && sel.rangeCount && !sel.isCollapsed) {
        sel.getRangeAt(0).deleteContents();
        return true;
      }
      return false;
    }
    function insertText(doc, text) {
      var el = activeEditable(doc);
      if (el && typeof el.selectionStart === "number" &&
          typeof el.value === "string") {
        var start = el.selectionStart;
        el.value = el.value.substring(0, start) + text +
          el.value.substring(el.selectionEnd);
        try {
          el.selectionStart = el.selectionEnd =
            start + text.length;
        } catch (e) {}
        try {
          el.dispatchEvent(new G.Event("input",
            { bubbles: true }));
        } catch (e) {}
        return true;
      }
      var sel = typeof G.getSelection === "function"
        ? G.getSelection() : null;
      if (sel && sel.rangeCount) {
        var range = sel.getRangeAt(0);
        range.deleteContents();
        var node = doc.createTextNode(text);
        range.insertNode(node);
        range.setStartAfter(node);
        range.collapse(true);
        sel.removeAllRanges();
        sel.addRange(range);
        return true;
      }
      return false;
    }
    defMethod(docProto2, "execCommand", function (command) {
      var cmd = domString(command).toLowerCase();
      if (cmd === "selectall") {
        var sel = typeof G.getSelection === "function"
          ? G.getSelection() : null;
        if (sel && this.body) {
          sel.removeAllRanges();
          var range = this.createRange();
          range.selectNodeContents(this.body);
          sel.addRange(range);
          return true;
        }
        return false;
      }
      if (cmd === "copy" || cmd === "cut") {
        var text = selectionText(this);
        var fired = fireClipboardEvent(this, cmd, text);
        if (fired.data) {
          var overridden = fired.data.getData("text/plain");
          if (overridden) text = overridden;
        }
        if (!text && !fired.event.defaultPrevented) {
          return false;
        }
        if (text && !clipboardHostWrite(text)) {
          return false;
        }
        if (cmd === "cut") deleteSelection(this);
        return true;
      }
      if (cmd === "paste") {
        var pasted = clipboardHostRead();
        if (pasted === null) return false;
        var pasteFired = fireClipboardEvent(this, "paste",
          pasted);
        if (pasteFired.event.defaultPrevented) {
          return true;
        }
        if (pasteFired.data) {
          var dataText =
            pasteFired.data.getData("text/plain");
          if (dataText) pasted = dataText;
        }
        return insertText(this, pasted);
      }
      return false;
    }, 1);
    defMethod(docProto2, "queryCommandSupported",
      function (command) {
        return KNOWN_COMMANDS.indexOf(
          domString(command).toLowerCase()) >= 0;
      }, 1);
    defMethod(docProto2, "queryCommandEnabled",
      function (command) {
        var cmd = domString(command).toLowerCase();
        if (cmd === "selectall") return true;
        if (cmd === "copy" || cmd === "cut") {
          return selectionText(this).length > 0;
        }
        if (cmd === "paste") {
          return !!activeEditable(this);
        }
        return false;
      }, 1);
    defMethod(docProto2, "queryCommandState", function () {
      return false;
    }, 1);
    defMethod(docProto2, "queryCommandValue", function () {
      return "";
    }, 1);

    // CaretPosition + caret*FromPoint: element under the
    // point, collapsed at its start (no text caret
    // mapping exposed to JS — stated partial).
    var caretSlots = new WeakMap();
    var CaretPositionProto = Object.create(Object.prototype);
    var CaretPositionCtor = illegalCtor("CaretPosition",
                                        CaretPositionProto);
    defGlobal("CaretPosition", CaretPositionCtor);
    defGetter(CaretPositionProto, "offsetNode", function () {
      var slot = caretSlots.get(this);
      if (!slot) throw brandError("CaretPosition",
                                  "offsetNode");
      return slot.node;
    });
    defGetter(CaretPositionProto, "offset", function () {
      var slot = caretSlots.get(this);
      if (!slot) throw brandError("CaretPosition", "offset");
      return slot.offset;
    });
    defMethod(CaretPositionProto, "getClientRect",
      function () {
        var slot = caretSlots.get(this);
        if (!slot) {
          throw brandError("CaretPosition",
                           "getClientRect");
        }
        var range = G.document.createRange();
        range.setStart(slot.node, slot.offset);
        range.collapse(true);
        return range.getBoundingClientRect();
      }, 0);
    defMethod(docProto2, "caretRangeFromPoint",
      function (x, y) {
        var el = typeof this.elementFromPoint === "function"
          ? this.elementFromPoint(Number(x), Number(y))
          : null;
        if (!el) return null;
        var range = this.createRange();
        range.setStart(el, 0);
        range.collapse(true);
        return range;
      }, 2);
    defMethod(docProto2, "caretPositionFromPoint",
      function (x, y) {
        var range = this.caretRangeFromPoint(x, y);
        if (!range) return null;
        var obj = Object.create(CaretPositionProto);
        caretSlots.set(obj, {
          node: range.startContainer,
          offset: range.startOffset
        });
        return obj;
      }, 2);
  }
})();

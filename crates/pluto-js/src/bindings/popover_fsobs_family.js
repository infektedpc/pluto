// Popover/dialog depth + FileSystemObserver + SAB/
// Atomics family (round R21, Erin 2026-12-18
// "continue to do rounds and rounds of js api's";
// beyond-100 list in tok-js/docs/WEB-API-NEXT.md).
// One shared family file run verbatim in both engines
// (QuickJS via api178.rs after devices_family.js;
// tok-js prelude parts 41/42/43/44/45 split at
// the markers
// below for bytecode budget, helpers imported from
// R12 __plutoFamilyHelpers + R16 __plutoTailHelpers).
//
// Probe first (2026-12-18, both engines): popover and
// dialog existed identically but shallow (api178.js /
// tok prelude mirror): showPopover on a non-popover
// succeeded, :popover-open never matched, popover
// reflection returned ""/bogus/null verbatim,
// beforetoggle was a plain Event, Esc did not close a
// modal dialog, detached showModal succeeded, no
// closedBy, no invoker command/popoverTarget/
// interestFor surface. FileSystemObserver,
// ToggleEvent, CommandEvent, DevicePosture, Ink and
// the handwriting interfaces were undefined in both.
// QuickJS had a native SharedArrayBuffer/Atomics
// (growable SAB threw an allocator error, waitAsync
// missing, structuredClone of a SAB lost the brand);
// tok-js had neither; crossOriginIsolated is false in
// both. structuredClone was identical but shallow:
// transfer rejected outright, Blob/File/ImageData
// uncloneable, Error cause and boxed primitives lost.
// ViewTransition existed (R17) with skipTransition a
// flag only and no pseudo-element tree. WebAssembly
// SIMD/GC/atomics modules validate false in both and
// shared Memory throws TypeError in both (wasm_family
// honest partials, unchanged this round).
//
// What is real here: the popover stack (auto/hint/
// manual, ancestor-aware closing, light dismiss, Esc,
// ToggleEvent beforetoggle/toggle, :popover-open /
// :modal / :open matching), modal dialog stack
// (show/showModal/close/requestClose, closedBy,
// cancel on Esc, backdrop click for closedby=any,
// ::backdrop computed style, form method=dialog),
// invoker commands (command/commandForElement +
// CommandEvent default actions, popoverTargetElement/
// Action, interestForElement with interest delay),
// view-transition pseudo-element computed styles +
// skip/second-transition promise semantics,
// FileSystemObserver over OPFS with real same-realm
// change records (appeared/disappeared/modified/
// moved/errored, recursive + direct-children scope)
// derived by diffing the OPFS host state at commit,
// a shared SharedArrayBuffer/Atomics (single-realm
// backing; waitAsync/notify real in-realm, wait
// cannot-block on the page like the spec), a deeper
// structuredClone (Blob/File/ImageData/CryptoKey/
// FileSystemHandle, Error cause, boxed primitives,
// ArrayBuffer transfer), DevicePosture (continuous,
// no foldable host), Ink + handwriting shape with
// honest no-host failures.
//
// HONESTY RULE: crossOriginIsolated stays false (no
// COOP/COEP enforcement in Pluto), so Stage 1C hides
// SharedArrayBuffer/Atomics while !crossOriginIsolated
// (Chrome gating: presence without isolation trapped
// sites into a non-shared buffer). The implementation
// stays internal (structuredClone still recognises
// SABs) and is exposed if isolation ever lands; the
// buffer is NOT shared across realms or workers and
// structuredClone returns the same object (writes are
// visible, identity is not browser-shaped). FileSystemObserver sees same-realm
// OPFS commits only (other tabs/workers/processes are
// not observed — no host watch). No top-layer
// painting, inertness or focus trap is modelled in
// the host compositor; popover/dialog display is the
// inline-display discipline the shallow version used.
// Ink/handwriting have no host: presenters/recognizers
// are never minted. View-transition pseudo styles are
// computed-style shape only; no snapshot painting.
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";
  var H = G.__plutoFamilyHelpers;
  var T = G.__plutoTailHelpers;
  var defGlobal = H.defGlobal;
  var finishCtor = H.finishCtor;
  var illegalCtor = H.illegalCtor;
  var defGetter = H.defGetter;
  var defAccessor = H.defAccessor;
  var defMethod = H.defMethod;
  var domError = H.domError, domString = H.domString;
  var requireNew = H.requireNew;
  var brandError = H.brandError;
  var fixHasInstance = H.fixHasInstance;
  var chainCtor = H.chainCtor;
  var queueTask = H.queueTask;
  var defEventMethods = H.defEventMethods;
  var defHandler = H.defHandler, newSlot = H.newSlot;
  var slotGetter = H.slotGetter;
  var EventTargetProto = H.EventTargetProto;
  var eventCtor = T.eventCtor, bytesOf = T.bytesOf;
  var isBlob = T.isBlob;

  // Shared state across the split parts.
  var D = {
    popovers: [],        // open popover elements, stack
    popState: new WeakMap(),
    modals: [],          // modal dialog elements, stack
    dlgState: new WeakMap(),
    observers: [],       // FileSystemObserver slots
    handleCache: {},     // OPFS pathKey -> handle
    waiters: [],         // Atomics.waitAsync waiters
    vt: null,            // active view transition slot
    listenersInstalled: false,
    docListenersInstalled: false,
    interestTimer: null,
    interestTarget: null,
    installPageListeners: function () {}
  };
  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function isObject(v) {
    return !!v && (typeof v === "object" ||
      typeof v === "function");
  }
  function dictArg(value, iface, member, required) {
    if (value === undefined || value === null) {
      if (required) {
        throw new TypeError("Failed to execute '" +
          member + "' on '" + iface +
          "': parameter 1 is not of type 'object'.");
      }
      return {};
    }
    if (!isObject(value)) {
      throw new TypeError("Failed to execute '" +
        member + "' on '" + iface +
        "': parameter 1 is not of type 'object'.");
    }
    return value;
  }
  // Generic interface (devices_family pattern): illegal
  // ctor unless opts.legal; opts.et EventTarget chain.
  function defIface(name, fields, opts) {
    opts = opts || {};
    var proto = Object.create(opts.parentProto ||
      (opts.et ? EventTargetProto : Object.prototype));
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    (fields || []).forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor;
    if (opts.legal !== undefined) {
      ctor = function () {
        requireNew(this, ctor, name);
        var slot = newSlot({});
        slots.set(this, slot);
        if (opts.init) opts.init(slot, arguments, this);
        return this;
      };
      finishCtor(ctor, name, opts.legal, proto);
    } else {
      ctor = illegalCtor(name, proto);
    }
    if (opts.parentCtor) chainCtor(ctor, opts.parentCtor);
    else if (opts.et &&
             typeof G.EventTarget === "function") {
      chainCtor(ctor, G.EventTarget);
    } else fixHasInstance(ctor);
    if (opts.et) defEventMethods(proto, name, slotFn);
    defGlobal(name, ctor);
    return { proto: proto, ctor: ctor, slots: slots,
      slot: slotFn, name: name,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, newSlot(values || {}));
        return obj;
      } };
  }
  function addMethods(iface, methods) {
    methods.forEach(function (m) {
      defMethod(iface.proto, m[0], m[2], m[1]);
    });
  }
  function addHandlers(iface, props) {
    props.forEach(function (prop) {
      defHandler(iface.proto, iface.slot, prop);
    });
  }
  function isElement(v) {
    return !!v && typeof v === "object" &&
      v.nodeType === 1 &&
      typeof v.getAttribute === "function";
  }
  function isConnected(el) {
    if (typeof el.isConnected === "boolean") {
      return el.isConnected;
    }
    var node = el;
    while (node && node.parentNode) node = node.parentNode;
    return !!node && node.nodeType === 9;
  }
  function contains(ancestor, el) {
    var node = el;
    while (node) {
      if (node === ancestor) return true;
      node = node.parentNode;
    }
    return false;
  }

  // ---------- ToggleEvent / CommandEvent ----------
  var toggleEventI = eventCtor("ToggleEvent", "Event", [
    ["oldState", function (v) { return domString(v); },
      ""],
    ["newState", function (v) { return domString(v); },
      ""],
    ["source", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.source !== null &&
        !isElement(slot.source)) {
      throw new TypeError("ToggleEvent: source is " +
        "not an Element");
    }
  });
  var commandEventI = eventCtor("CommandEvent",
    "Event", [
    ["command", function (v) { return domString(v); },
      ""],
    ["source", function (v) { return v; }, null]
  ], function (slot) {
    if (slot.source !== null &&
        !isElement(slot.source)) {
      throw new TypeError("CommandEvent: source is " +
        "not an Element");
    }
  });
  void toggleEventI; void commandEventI;
  function fireToggle(el, type, oldState, newState,
                      cancelable, source) {
    var ev = new G.ToggleEvent(type, {
      oldState: oldState, newState: newState,
      source: source || null, cancelable: !!cancelable
    });
    return el.dispatchEvent(ev);
  }

  // ---------- popover ----------
  function popoverMode(el) {
    if (!el.hasAttribute("popover")) return null;
    var v = (el.getAttribute("popover") || "")
      .toLowerCase();
    if (v === "manual") return "manual";
    if (v === "hint") return "hint";
    return "auto"; // "", "auto", invalid -> auto
  }
  function isPopoverOpen(el) {
    return !!D.popState.get(el);
  }
  function showDisplay(el, slot) {
    slot.prevDisplay = el.style ? el.style.display : "";
    try {
      var cs = G.getComputedStyle(el);
      if (cs && (cs.display === "none" ||
                 cs.display === "") && el.style &&
          el.style.display !== "none") {
        el.style.display = "block";
      }
    } catch (e) { /* no computed style */ }
  }
  function hideDisplay(el, slot) {
    if (el.style) {
      el.style.display = slot.prevDisplay || "";
    }
  }
  function removeFrom(list, el) {
    var i = list.indexOf(el);
    if (i >= 0) list.splice(i, 1);
  }
  // Close open popovers above `el` in the stack (nested
  // descendants / later siblings) before hiding `el`.
  function closeAbove(el) {
    var idx = D.popovers.indexOf(el);
    if (idx < 0) return;
    var above = D.popovers.slice(idx + 1);
    for (var i = above.length - 1; i >= 0; i--) {
      hidePopoverInternal(above[i], null, true);
    }
  }
  function hidePopoverInternal(el, source, force) {
    var slot = D.popState.get(el);
    if (!slot) return false;
    closeAbove(el);
    // beforetoggle on hide is not cancelable.
    fireToggle(el, "beforetoggle", "open", "closed",
      false, source || slot.source);
    D.popState.delete(el);
    removeFrom(D.popovers, el);
    hideDisplay(el, slot);
    queueTask(function () {
      fireToggle(el, "toggle", "open", "closed",
        false, source || slot.source);
    });
    void force;
    return true;
  }
  function ancestorPopovers(el, source) {
    var keep = [];
    D.popovers.forEach(function (p) {
      if (contains(p, el) ||
          (source && contains(p, source)) ||
          p === source) {
        keep.push(p);
      }
    });
    return keep;
  }
  function showPopoverInternal(el, source) {
    var mode = popoverMode(el);
    if (mode === null) {
      throw domError("InvalidStateError",
        "Failed to execute 'showPopover' on " +
        "'HTMLElement': element does not have a " +
        "popover attribute");
    }
    if (!isConnected(el)) {
      throw domError("InvalidStateError",
        "Failed to execute 'showPopover' on " +
        "'HTMLElement': element is not connected");
    }
    if (isPopoverOpen(el)) {
      throw domError("InvalidStateError",
        "Failed to execute 'showPopover' on " +
        "'HTMLElement': popover is already showing");
    }
    // Auto/hint stack discipline: showing an auto
    // popover closes other auto+hint popovers that are
    // not its ancestors; showing a hint closes other
    // hints; manual closes nothing.
    if (mode === "auto" || mode === "hint") {
      var keep = ancestorPopovers(el, source);
      var stack = D.popovers.slice();
      for (var i = stack.length - 1; i >= 0; i--) {
        var p = stack[i];
        var pMode = popoverMode(p);
        if (keep.indexOf(p) >= 0) continue;
        if (mode === "auto" &&
            (pMode === "auto" || pMode === "hint")) {
          hidePopoverInternal(p, null, true);
        } else if (mode === "hint" &&
                   pMode === "hint") {
          hidePopoverInternal(p, null, true);
        }
      }
    }
    var proceed = fireToggle(el, "beforetoggle",
      "closed", "open", true, source);
    if (!proceed) return false;
    var slot = { mode: mode, source: source || null,
      prevDisplay: "" };
    D.popState.set(el, slot);
    D.popovers.push(el);
    showDisplay(el, slot);
    queueTask(function () {
      fireToggle(el, "toggle", "closed", "open",
        false, source);
    });
    // Autofocus: first [autofocus] descendant.
    try {
      var auto = el.querySelector("[autofocus]");
      if (auto && typeof auto.focus === "function") {
        auto.focus();
      }
    } catch (e) { /* no autofocus target */ }
    D.installPageListeners();
    return true;
  }
  function popoverBrand(self, member) {
    if (!isElement(self)) {
      throw brandError("HTMLElement", member);
    }
  }
  function sourceFromOptions(options, member) {
    var dict = dictArg(options, "HTMLElement", member,
      false);
    var source = dict.source;
    if (source === undefined || source === null) {
      return null;
    }
    if (!isElement(source)) {
      throw new TypeError("Failed to execute '" +
        member + "' on 'HTMLElement': source is not " +
        "an Element");
    }
    return source;
  }
  function installPopoverOn(proto) {
    if (!proto) return;
    defAccessor(proto, "popover",
      function () {
        popoverBrand(this, "popover");
        return popoverMode(this);
      },
      function (v) {
        popoverBrand(this, "popover");
        if (v === null || v === undefined) {
          this.removeAttribute("popover");
        } else {
          this.setAttribute("popover", domString(v));
        }
      });
    defMethod(proto, "showPopover", function (options) {
      popoverBrand(this, "showPopover");
      showPopoverInternal(this,
        sourceFromOptions(options, "showPopover"));
      return undefined;
    }, 0);
    defMethod(proto, "hidePopover", function () {
      popoverBrand(this, "hidePopover");
      if (!isPopoverOpen(this)) {
        throw domError("InvalidStateError",
          "Failed to execute 'hidePopover' on " +
          "'HTMLElement': popover is not showing");
      }
      hidePopoverInternal(this, null, false);
      return undefined;
    }, 0);
    defMethod(proto, "togglePopover",
      function (forceOrOptions) {
        popoverBrand(this, "togglePopover");
        var force;
        var source = null;
        if (isObject(forceOrOptions)) {
          var dict = dictArg(forceOrOptions,
            "HTMLElement", "togglePopover", false);
          force = dict.force === undefined
            ? undefined : !!dict.force;
          source = sourceFromOptions(dict,
            "togglePopover");
        } else if (forceOrOptions !== undefined) {
          force = !!forceOrOptions;
        }
        var open = isPopoverOpen(this);
        var want = force === undefined ? !open : force;
        if (want && !open) {
          return showPopoverInternal(this, source);
        }
        if (!want && open) {
          hidePopoverInternal(this, source, false);
          return false;
        }
        return want;
      }, 0);
  }
  if (isPage) {
    // Remove the shallow Element.prototype surface so
    // non-HTML elements do not grow popover methods.
    if (typeof G.Element === "function") {
      ["showPopover", "hidePopover", "togglePopover",
       "popover"].forEach(function (name) {
        try { delete G.Element.prototype[name]; }
        catch (e) { /* locked */ }
      });
    }
    if (typeof G.HTMLElement === "function") {
      installPopoverOn(G.HTMLElement.prototype);
    }
    if (typeof G.SVGElement === "function") {
      installPopoverOn(G.SVGElement.prototype);
    }
  }

  // ---------- dialog ----------
  function dlgSlot(el) {
    var slot = D.dlgState.get(el);
    if (!slot) {
      slot = { modal: false, returnValue: "",
        prevDisplay: "" };
      D.dlgState.set(el, slot);
    }
    return slot;
  }
  function dialogBrand(self, member) {
    if (!isElement(self) ||
        self.tagName !== "DIALOG") {
      throw brandError("HTMLDialogElement", member);
    }
  }
  function closedByMode(el) {
    var v = (el.getAttribute("closedby") || "")
      .toLowerCase();
    if (v === "any" || v === "none") return v;
    return "auto";
  }
  function closeDialogInternal(el, returnValue,
                               hasReturnValue) {
    if (!el.hasAttribute("open")) return false;
    var slot = dlgSlot(el);
    if (hasReturnValue) {
      slot.returnValue = domString(returnValue);
    }
    el.removeAttribute("open");
    slot.modal = false;
    removeFrom(D.modals, el);
    hideDisplay(el, slot);
    queueTask(function () {
      el.dispatchEvent(new G.Event("close"));
    });
    return true;
  }
  function requestCloseInternal(el, returnValue,
                                hasReturnValue) {
    if (!el.hasAttribute("open")) return false;
    var cancel = new G.Event("cancel",
      { cancelable: true });
    if (el.dispatchEvent(cancel)) {
      return closeDialogInternal(el, returnValue,
        hasReturnValue);
    }
    return false;
  }
  function openDialog(el, modal) {
    if (el.hasAttribute("open")) {
      throw domError("InvalidStateError",
        "Failed to execute '" +
        (modal ? "showModal" : "show") +
        "' on 'HTMLDialogElement': dialog is " +
        "already open");
    }
    if (modal && !isConnected(el)) {
      throw domError("InvalidStateError",
        "Failed to execute 'showModal' on " +
        "'HTMLDialogElement': dialog is not " +
        "connected");
    }
    var slot = dlgSlot(el);
    el.setAttribute("open", "");
    slot.modal = !!modal;
    if (modal) D.modals.push(el);
    showDisplay(el, slot);
    try {
      var auto = el.querySelector("[autofocus]");
      if (auto && typeof auto.focus === "function") {
        auto.focus();
      } else if (modal &&
                 typeof el.focus === "function") {
        el.focus();
      }
    } catch (e) { /* focus is best-effort */ }
    D.installPageListeners();
  }
  if (isPage &&
      typeof G.HTMLDialogElement === "function") {
    var DP = G.HTMLDialogElement.prototype;
    defAccessor(DP, "open",
      function () {
        dialogBrand(this, "open");
        return this.hasAttribute("open");
      },
      function (v) {
        dialogBrand(this, "open");
        if (v) this.setAttribute("open", "");
        else this.removeAttribute("open");
      });
    defAccessor(DP, "returnValue",
      function () {
        dialogBrand(this, "returnValue");
        return dlgSlot(this).returnValue;
      },
      function (v) {
        dialogBrand(this, "returnValue");
        dlgSlot(this).returnValue = domString(v);
      });
    defAccessor(DP, "closedBy",
      function () {
        dialogBrand(this, "closedBy");
        return closedByMode(this);
      },
      function (v) {
        dialogBrand(this, "closedBy");
        this.setAttribute("closedby", domString(v));
      });
    defMethod(DP, "show", function () {
      dialogBrand(this, "show");
      openDialog(this, false);
      return undefined;
    }, 0);
    defMethod(DP, "showModal", function () {
      dialogBrand(this, "showModal");
      openDialog(this, true);
      return undefined;
    }, 0);
    defMethod(DP, "close", function (returnValue) {
      dialogBrand(this, "close");
      closeDialogInternal(this, returnValue,
        arguments.length > 0);
      return undefined;
    }, 0);
    defMethod(DP, "requestClose",
      function (returnValue) {
        dialogBrand(this, "requestClose");
        requestCloseInternal(this, returnValue,
          arguments.length > 0);
        return undefined;
      }, 0);
  }

  // === POPOVER_FSOBS SPLIT 1 (build.rs splits here) ===

  // ---------- invoker commands / interest ----------
  var elementRefs = new WeakMap(); // el -> {prop: el}
  function elementRefGet(el, attr) {
    var refs = elementRefs.get(el);
    var prop = attr;
    if (refs && refs[prop]) return refs[prop];
    var id = el.getAttribute(attr);
    if (!id) return null;
    var root = el;
    while (root && root.parentNode) {
      root = root.parentNode;
    }
    var doc = root && root.nodeType === 9 ? root
      : el.ownerDocument;
    if (!doc || typeof doc.getElementById !==
        "function") return null;
    return doc.getElementById(id);
  }
  function elementRefSet(el, attr, target) {
    var refs = elementRefs.get(el);
    if (!refs) {
      refs = {};
      elementRefs.set(el, refs);
    }
    if (target === null || target === undefined) {
      refs[attr] = null;
      el.removeAttribute(attr);
      return;
    }
    if (!isElement(target)) {
      throw new TypeError("Failed to set '" + attr +
        "': value is not an Element");
    }
    refs[attr] = target;
    if (target.id) el.setAttribute(attr, target.id);
    else el.removeAttribute(attr);
  }
  function installInvokerOn(proto, withCommand) {
    if (!proto) return;
    if (withCommand) {
      defAccessor(proto, "command",
        function () {
          return this.getAttribute("command") || "";
        },
        function (v) {
          this.setAttribute("command", domString(v));
        });
      defAccessor(proto, "commandForElement",
        function () {
          return elementRefGet(this, "commandfor");
        },
        function (v) {
          elementRefSet(this, "commandfor", v);
        });
    }
    defAccessor(proto, "popoverTargetElement",
      function () {
        return elementRefGet(this, "popovertarget");
      },
      function (v) {
        elementRefSet(this, "popovertarget", v);
      });
    defAccessor(proto, "popoverTargetAction",
      function () {
        var v = (this.getAttribute(
          "popovertargetaction") || "").toLowerCase();
        if (v === "show" || v === "hide") return v;
        return "toggle";
      },
      function (v) {
        this.setAttribute("popovertargetaction",
          domString(v));
      });
    defAccessor(proto, "interestForElement",
      function () {
        return elementRefGet(this, "interestfor");
      },
      function (v) {
        elementRefSet(this, "interestfor", v);
      });
  }
  if (isPage) {
    if (typeof G.HTMLButtonElement === "function") {
      installInvokerOn(G.HTMLButtonElement.prototype,
        true);
    }
    if (typeof G.HTMLInputElement === "function") {
      installInvokerOn(G.HTMLInputElement.prototype,
        true);
    }
    if (typeof G.HTMLAnchorElement === "function") {
      installInvokerOn(G.HTMLAnchorElement.prototype,
        false);
    }
  }
  var BUILTIN_COMMANDS = ["show-modal", "close",
    "request-close", "toggle-popover", "show-popover",
    "hide-popover"];
  function runCommand(source, target, command) {
    var ev = new G.CommandEvent("command", {
      command: command, source: source,
      bubbles: true, cancelable: true
    });
    var proceed = target.dispatchEvent(ev);
    if (!proceed) return;
    try {
      if (command === "show-modal" &&
          target.tagName === "DIALOG") {
        if (!target.hasAttribute("open")) {
          openDialog(target, true);
        }
      } else if (command === "close" &&
                 target.tagName === "DIALOG") {
        closeDialogInternal(target,
          source.value !== undefined &&
          source.value !== "" ? source.value
            : undefined,
          source.value !== undefined &&
          source.value !== "");
      } else if (command === "request-close" &&
                 target.tagName === "DIALOG") {
        requestCloseInternal(target,
          source.value !== undefined &&
          source.value !== "" ? source.value
            : undefined,
          source.value !== undefined &&
          source.value !== "");
      } else if (command === "toggle-popover") {
        if (isPopoverOpen(target)) {
          hidePopoverInternal(target, source, false);
        } else {
          showPopoverInternal(target, source);
        }
      } else if (command === "show-popover") {
        if (!isPopoverOpen(target)) {
          showPopoverInternal(target, source);
        }
      } else if (command === "hide-popover") {
        if (isPopoverOpen(target)) {
          hidePopoverInternal(target, source, false);
        }
      }
    } catch (e) { /* invoker default action failed
                      silently, like a spec no-op */ }
  }
  function invokerFromEvent(ev) {
    var node = ev.target;
    while (node && node.nodeType === 1) {
      if (node.tagName === "BUTTON" ||
          node.tagName === "INPUT" ||
          node.tagName === "A") {
        return node;
      }
      node = node.parentElement;
    }
    return null;
  }
  function alreadyProcessed(ev) {
    // Expando, not a WeakSet: tok-js WeakMap/WeakSet
    // lookups through host-object proxies can
    // false-hit an unrelated event.
    if (!ev || typeof ev !== "object") return false;
    if (ev.__plutoPfProcessed) return true;
    try {
      Object.defineProperty(ev, "__plutoPfProcessed",
        { value: true, configurable: true });
    } catch (e) {
      try { ev.__plutoPfProcessed = true; }
      catch (e2) {}
    }
    return false;
  }
  function onPageClick(ev) {
    if (alreadyProcessed(ev)) return;
    if (ev.defaultPrevented) return;
    var invoker = invokerFromEvent(ev);
    var handled = false;
    if (invoker) {
      // form method=dialog submit button.
      var form = invoker.form ||
        (invoker.closest
          ? invoker.closest("form") : null);
      var type = (invoker.getAttribute("type") ||
        (invoker.tagName === "BUTTON" ? "submit" : ""))
        .toLowerCase();
      if (form && type === "submit" &&
          (form.getAttribute("method") || "")
            .toLowerCase() === "dialog") {
        var dlg = invoker.closest
          ? invoker.closest("dialog") : null;
        if (dlg && dlg.hasAttribute("open")) {
          ev.preventDefault();
          closeDialogInternal(dlg,
            invoker.value || "", true);
          handled = true;
        }
      }
      if (!handled &&
          typeof invoker.commandForElement !==
            "undefined") {
        var target = null;
        try { target = invoker.commandForElement; }
        catch (e) { target = null; }
        var command = invoker.getAttribute("command");
        if (target && command) {
          command = command.toLowerCase();
          if (BUILTIN_COMMANDS.indexOf(command) >= 0 ||
              command.indexOf("--") === 0) {
            runCommand(invoker, target, command);
            handled = true;
          }
        }
      }
      if (!handled) {
        var pTarget = null;
        try { pTarget = invoker.popoverTargetElement; }
        catch (e) { pTarget = null; }
        if (pTarget) {
          var action = invoker.popoverTargetAction;
          try {
            if (action === "show") {
              if (!isPopoverOpen(pTarget)) {
                showPopoverInternal(pTarget, invoker);
              }
            } else if (action === "hide") {
              if (isPopoverOpen(pTarget)) {
                hidePopoverInternal(pTarget, invoker,
                  false);
              }
            } else if (isPopoverOpen(pTarget)) {
              hidePopoverInternal(pTarget, invoker,
                false);
            } else {
              showPopoverInternal(pTarget, invoker);
            }
          } catch (e) { /* not a popover: no-op */ }
          handled = true;
        }
      }
    }
    if (handled) return;
    // Light dismiss: click outside open auto/hint
    // popovers closes the topmost such popover (and
    // anything above it). Clicks inside a popover or
    // on its source do not dismiss.
    for (var i = D.popovers.length - 1; i >= 0; i--) {
      var p = D.popovers[i];
      var mode = popoverMode(p);
      if (mode !== "auto" && mode !== "hint") continue;
      var slot = D.popState.get(p);
      if (contains(p, ev.target) ||
          (slot && slot.source &&
           contains(slot.source, ev.target))) {
        break;
      }
      hidePopoverInternal(p, null, true);
      return;
    }
    // closedby=any modal: click outside the dialog
    // (on the backdrop) request-closes it.
    if (D.modals.length) {
      var top = D.modals[D.modals.length - 1];
      if (closedByMode(top) === "any" &&
          !contains(top, ev.target)) {
        requestCloseInternal(top, undefined, false);
      }
    }
  }
  function onPageKeydown(ev) {
    if (alreadyProcessed(ev)) return;
    if (ev.key !== "Escape" && ev.key !== "Esc") {
      return;
    }
    if (ev.defaultPrevented) return;
    for (var i = D.popovers.length - 1; i >= 0; i--) {
      var mode = popoverMode(D.popovers[i]);
      if (mode === "auto" || mode === "hint") {
        ev.preventDefault();
        hidePopoverInternal(D.popovers[i], null, true);
        return;
      }
    }
    if (D.modals.length) {
      var top = D.modals[D.modals.length - 1];
      if (closedByMode(top) !== "none") {
        ev.preventDefault();
        requestCloseInternal(top, undefined, false);
      }
    }
  }
  // Interest invokers: hover/focus shows the target
  // popover after an interest delay, losing interest
  // hides it. Delay is the UA default shape (500ms
  // show / 500ms hide); CSS interest-delay is not
  // read (stated partial).
  function interestTargetOf(node) {
    var el = node;
    while (el && el.nodeType === 1) {
      if (el.hasAttribute &&
          el.hasAttribute("interestfor")) {
        try { return { invoker: el,
          target: el.interestForElement }; }
        catch (e) { return null; }
      }
      el = el.parentElement;
    }
    return null;
  }
  function onInterestGain(ev) {
    var found = interestTargetOf(ev.target);
    if (!found || !found.target) return;
    if (D.interestTimer) {
      G.clearTimeout(D.interestTimer);
    }
    D.interestTarget = found;
    D.interestTimer = G.setTimeout(function () {
      D.interestTimer = null;
      try {
        if (!isPopoverOpen(found.target)) {
          showPopoverInternal(found.target,
            found.invoker);
        }
      } catch (e) { /* not a popover */ }
    }, 500);
  }
  function onInterestLose(ev) {
    var found = interestTargetOf(ev.target);
    if (!found || !found.target) return;
    if (ev.relatedTarget &&
        (contains(found.invoker, ev.relatedTarget) ||
         contains(found.target, ev.relatedTarget))) {
      return;
    }
    if (D.interestTimer) {
      G.clearTimeout(D.interestTimer);
      D.interestTimer = null;
    }
    G.setTimeout(function () {
      if (isPopoverOpen(found.target) &&
          popoverMode(found.target) !== "manual") {
        hidePopoverInternal(found.target,
          found.invoker, true);
      }
    }, 500);
  }
  function installPageListenersReal() {
    if (!isPage) return;
    // Remove+add on every call: in tok-js, listeners
    // registered before the host attaches are
    // orphaned when the document/window listener
    // registry is replaced, so a once-only install
    // silently stops receiving clicks/keys. The
    // dispatchEvent wrap below re-installs before
    // any relevant dispatch; alreadyProcessed
    // dedupes document+window double delivery.
    var pairs = [["click", onPageClick],
      ["keydown", onPageKeydown],
      ["mouseover", onInterestGain],
      ["focusin", onInterestGain],
      ["mouseout", onInterestLose],
      ["focusout", onInterestLose]];
    function wire(target) {
      if (!target ||
          typeof target.addEventListener !==
            "function") return;
      pairs.forEach(function (pair) {
        try {
          target.removeEventListener(pair[0], pair[1],
            false);
        } catch (e) { /* ignore */ }
        // __pluto_internal: UA page listeners, not page
        // listeners (host-event counts exclude them).
        target.addEventListener(pair[0], pair[1],
          { capture: false, __pluto_internal: true });
      });
    }
    wire(G);
    var doc = null;
    try { doc = G.document; } catch (e) { doc = null; }
    wire(doc);
    D.listenersInstalled = true;
    D.docListenersInstalled = !!doc;
    D.docInstalledFor = doc;
  }
  D.installPageListeners = installPageListenersReal;
  if (isPage) D.installPageListeners();
  if (isPage && typeof G.EventTarget === "function" &&
      typeof G.EventTarget.prototype.dispatchEvent ===
        "function") {
    var nativeDispatch =
      G.EventTarget.prototype.dispatchEvent;
    defMethod(G.EventTarget.prototype, "dispatchEvent",
      function (ev) {
        if (ev && (ev.type === "click" ||
            ev.type === "keydown" ||
            ev.type === "mouseover" ||
            ev.type === "mouseout" ||
            ev.type === "focusin" ||
            ev.type === "focusout")) {
          D.installPageListeners();
        }
        return nativeDispatch.apply(this, arguments);
      }, 1);
  }

  // ---------- :popover-open / :modal / :open ----------
  function pseudoState(el, pseudo) {
    if (pseudo === ":popover-open") {
      return isPopoverOpen(el);
    }
    if (pseudo === ":modal") {
      var slot = D.dlgState.get(el);
      return !!(slot && slot.modal &&
        el.hasAttribute && el.hasAttribute("open"));
    }
    if (pseudo === ":open") {
      return isPopoverOpen(el) ||
        !!(el.hasAttribute && el.hasAttribute("open") &&
           (el.tagName === "DIALOG" ||
            el.tagName === "DETAILS" ||
            el.tagName === "SELECT"));
    }
    return null;
  }
  var STATE_PSEUDOS = [":popover-open", ":modal",
    ":open"];
  function matchWithPseudos(el, selector,
                            nativeMatches) {
    var rest = selector;
    for (var i = 0; i < STATE_PSEUDOS.length; i++) {
      var pseudo = STATE_PSEUDOS[i];
      if (rest.indexOf(pseudo) >= 0) {
        if (!pseudoState(el, pseudo)) return false;
        rest = rest.split(pseudo).join("");
      }
    }
    rest = rest.replace(/^\s+|\s+$/g, "");
    if (!rest || rest === "*") return true;
    return nativeMatches.call(el, rest);
  }
  if (isPage && typeof G.Element === "function") {
    var EP = G.Element.prototype;
    var nativeMatches = EP.matches;
    if (typeof nativeMatches === "function") {
      defMethod(EP, "matches", function (selector) {
        var sel = domString(selector);
        var has = STATE_PSEUDOS.some(function (p) {
          return sel.indexOf(p) >= 0;
        });
        if (!has) return nativeMatches.call(this, sel);
        return matchWithPseudos(this, sel,
          nativeMatches);
      }, 1);
    }
    var nativeClosest = EP.closest;
    if (typeof nativeClosest === "function") {
      defMethod(EP, "closest", function (selector) {
        var sel = domString(selector);
        var has = STATE_PSEUDOS.some(function (p) {
          return sel.indexOf(p) >= 0;
        });
        if (!has) return nativeClosest.call(this, sel);
        var node = this;
        while (node && node.nodeType === 1) {
          if (node.matches(sel)) return node;
          node = node.parentElement;
        }
        return null;
      }, 1);
    }
    ["querySelector", "querySelectorAll"].forEach(
      function (name) {
        var native = EP[name];
        if (typeof native !== "function") return;
        defMethod(EP, name, function (selector) {
          var sel = domString(selector);
          var has = STATE_PSEUDOS.some(function (p) {
            return sel.indexOf(p) >= 0;
          });
          if (!has) return native.call(this, sel);
          // Single-compound selectors only; combinator
          // selectors with state pseudos fall through
          // to the native engine (which may reject).
          if (/[\s>+~,]/.test(sel)) {
            return native.call(this, sel);
          }
          var all = native.call(this, "*");
          var out = [];
          for (var i = 0; i < all.length; i++) {
            if (all[i].matches(sel)) out.push(all[i]);
          }
          if (name === "querySelector") {
            return out.length ? out[0] : null;
          }
          out.item = function (idx) {
            return out[idx] || null;
          };
          return out;
        }, 1);
      });
  }

  // ---------- view transition + pseudo styles ------
  function typeSetOf(types) {
    var set = new Set(types || []);
    var obj = {};
    Object.defineProperty(obj, "size", {
      get: function () { return set.size; },
      enumerable: true, configurable: true
    });
    obj.add = function (v) {
      set.add(domString(v)); return obj;
    };
    obj.delete = function (v) {
      return set.delete(domString(v));
    };
    obj.has = function (v) {
      return set.has(domString(v));
    };
    obj.clear = function () { set.clear(); };
    obj.forEach = function (fn, thisArg) {
      set.forEach(function (v) {
        fn.call(thisArg, v, v, obj);
      });
    };
    try {
      Object.defineProperty(obj, Symbol.iterator, {
        value: function () { return set.values(); },
        writable: true, configurable: true
      });
    } catch (e) { /* no Symbol.iterator */ }
    return obj;
  }
  var viewTransitionI = defIface("ViewTransition",
    ["updateCallbackDone", "ready", "finished",
     "types"]);
  addMethods(viewTransitionI, [
    ["skipTransition", 0, function () {
      var slot = viewTransitionI.slot(this,
        "skipTransition");
      skipTransition(slot);
      return undefined;
    }]
  ]);
  function skipTransition(slot) {
    if (slot.phase === "finished" || slot.skipped) {
      return;
    }
    slot.skipped = true;
    if (slot.phase === "pending") {
      // ready rejects; finished settles once the
      // update callback is done.
      slot.rejectReady(domError("AbortError",
        "View transition was skipped"));
    } else {
      slot.resolveFinished(undefined);
      if (D.vt === slot) D.vt = null;
      slot.phase = "finished";
    }
  }
  function startViewTransition(callback) {
    var update = null;
    var types = [];
    if (typeof callback === "function") {
      update = callback;
    } else if (callback !== undefined &&
               callback !== null) {
      var dict = dictArg(callback, "Document",
        "startViewTransition", false);
      if (dict.update !== undefined &&
          dict.update !== null &&
          typeof dict.update !== "function") {
        throw new TypeError(
          "Document.startViewTransition: update " +
          "is not a function");
      }
      update = dict.update || null;
      if (dict.types !== undefined &&
          dict.types !== null) {
        if (typeof dict.types.length !== "number") {
          throw new TypeError(
            "Document.startViewTransition: types " +
            "is not a sequence");
        }
        for (var i = 0; i < dict.types.length; i++) {
          types.push(domString(dict.types[i]));
        }
      }
    }
    if (D.vt && D.vt.phase !== "finished") {
      skipTransition(D.vt);
    }
    var transition = viewTransitionI.make({
      types: typeSetOf(types) });
    var slot = viewTransitionI.slots.get(transition);
    slot.phase = "pending";
    slot.skipped = false;
    slot.updateCallbackDone = new Promise(
      function (res, rej) {
        slot.resolveUpdate = res;
        slot.rejectUpdate = rej;
      });
    slot.ready = new Promise(function (res, rej) {
      slot.resolveReady = res;
      slot.rejectReady = rej;
    });
    slot.finished = new Promise(function (res, rej) {
      slot.resolveFinished = res;
      slot.rejectFinished = rej;
    });
    slot.updateCallbackDone.catch(function () {});
    slot.ready.catch(function () {});
    slot.finished.catch(function () {});
    slot.self = transition;
    D.vt = slot;
    queueTask(function () {
      var result;
      try {
        result = update ? update() : undefined;
      } catch (e) {
        slot.rejectUpdate(e);
        if (!slot.skipped) slot.rejectReady(e);
        slot.rejectFinished(e);
        slot.phase = "finished";
        if (D.vt === slot) D.vt = null;
        return;
      }
      Promise.resolve(result).then(function () {
        slot.resolveUpdate(undefined);
        if (slot.skipped) {
          slot.resolveFinished(undefined);
          slot.phase = "finished";
          if (D.vt === slot) D.vt = null;
          return;
        }
        slot.phase = "ready";
        slot.resolveReady(undefined);
        queueTask(function () {
          if (slot.phase !== "finished") {
            slot.resolveFinished(undefined);
            slot.phase = "finished";
            if (D.vt === slot) D.vt = null;
          }
        });
      }, function (e) {
        slot.rejectUpdate(e);
        if (!slot.skipped) slot.rejectReady(e);
        slot.rejectFinished(e);
        slot.phase = "finished";
        if (D.vt === slot) D.vt = null;
      });
    });
    return transition;
  }
  if (isPage && typeof G.Document === "function") {
    defMethod(G.Document.prototype,
      "startViewTransition", function (callback) {
        return startViewTransition(callback);
      }, 0);
    defGetter(G.Document.prototype,
      "activeViewTransition", function () {
        return D.vt && D.vt.phase !== "finished"
          ? D.vt.self : null;
      });
  }
  // Pseudo-element computed styles: ::backdrop for
  // modal dialogs and the view-transition pseudo tree
  // while a transition is active. Shape only — author
  // pseudo rules and snapshot painting are host work
  // that does not exist yet (stated partial).
  function pseudoStyle(el, pseudo, nativeFn) {
    var base = null;
    try { base = nativeFn.call(G, el); }
    catch (e) { base = null; }
    var out = {};
    if (base) {
      for (var k in base) {
        try { out[k] = base[k]; } catch (e) {}
      }
    }
    var vtActive = !!(D.vt &&
      D.vt.phase !== "finished" && !D.vt.skipped);
    if (pseudo === "::backdrop") {
      var slot = isElement(el) ? D.dlgState.get(el)
        : null;
      var modal = !!(slot && slot.modal &&
        el.hasAttribute("open"));
      out.display = modal ? "block" : "none";
      out.backgroundColor = modal
        ? "rgba(0, 0, 0, 0.1)" : "rgba(0, 0, 0, 0)";
      out.position = "fixed";
    } else if (pseudo.indexOf(
        "::view-transition") === 0) {
      out.display = vtActive ? "block" : "none";
      out.position = "absolute";
      out.animationDuration = "0.25s";
      out.animationFillMode = "both";
      if (pseudo.indexOf("::view-transition-old") ===
          0) {
        out.animationName =
          "-ua-view-transition-fade-out";
      } else if (pseudo.indexOf(
          "::view-transition-new") === 0) {
        out.animationName =
          "-ua-view-transition-fade-in";
      } else if (pseudo.indexOf(
          "::view-transition-group") === 0) {
        out.animationName =
          "-ua-view-transition-group-anim-root";
      } else {
        out.animationName = "none";
      }
    }
    out.getPropertyValue = function (prop) {
      var camel = domString(prop).replace(
        /-([a-z])/g, function (m, c) {
          return c.toUpperCase();
        });
      var v = out[camel];
      return v === undefined ? "" : String(v);
    };
    out.getPropertyPriority = function () { return ""; };
    out.item = function () { return ""; };
    out.length = 0;
    return out;
  }
  if (isPage &&
      typeof G.getComputedStyle === "function") {
    var nativeGCS = G.getComputedStyle;
    var wrappedGCS = function (el, pseudo) {
      if (typeof pseudo === "string" && pseudo &&
          (pseudo === "::backdrop" ||
           pseudo.indexOf("::view-transition") === 0)) {
        return pseudoStyle(el, pseudo, nativeGCS);
      }
      return nativeGCS.apply(G, arguments);
    };
    try {
      Object.defineProperty(wrappedGCS, "name",
        { value: "getComputedStyle" });
      Object.defineProperty(wrappedGCS, "length",
        { value: 1 });
    } catch (e) { /* ignore */ }
    defGlobal("getComputedStyle", wrappedGCS);
    if (typeof G.Window === "function" &&
        G.Window.prototype) {
      try {
        defMethod(G.Window.prototype,
          "getComputedStyle", wrappedGCS, 1);
      } catch (e) { /* locked */ }
    }
  }

  // === POPOVER_FSOBS SPLIT 2 (build.rs splits here) ===

  // ---------- FileSystemObserver ----------
  // Same-realm OPFS observation: the family wraps the
  // OPFS host object's begin/commit (the exact object
  // file_payment_family.js captured), diffs the state
  // tree at each successful commit, and delivers
  // change records to observers whose scope covers
  // the changed paths. Other realms/processes commit
  // through their own host objects and are not seen
  // (stated partial; no host filesystem watch).
  var changeRecordI = defIface(
    "FileSystemChangeRecord",
    ["type", "changedHandle",
     "relativePathComponents",
     "relativePathMovedFrom"]);
  var fsObserverI = defIface("FileSystemObserver", [],
    { legal: 1, init: function (slot, args, self) {
      if (typeof args[0] !== "function") {
        throw new TypeError(
          "Failed to construct " +
          "'FileSystemObserver': parameter 1 is not " +
          "a function.");
      }
      slot.callback = args[0];
      slot.self = self;
      slot.observations = [];
      slot.pending = [];
      slot.scheduled = false;
      D.observers.push(slot);
    } });
  function pathKey(path) { return path.join("/"); }
  function flattenTree(state) {
    var out = {};
    function walk(node, path) {
      if (path.length) {
        out[pathKey(path)] = { path: path.slice(),
          kind: node.kind,
          data: node.kind === "file" ? node.data : null,
          type: node.type || "",
          json: JSON.stringify(node) };
      }
      if (node.kind === "directory" && node.children) {
        Object.keys(node.children).sort()
          .forEach(function (name) {
            walk(node.children[name],
              path.concat([name]));
          });
      }
    }
    if (state && state.root) walk(state.root, []);
    return out;
  }
  function parseState(text) {
    if (!text) return { root: { kind: "directory",
      children: {} } };
    try {
      var state = JSON.parse(text);
      if (state && state.root) return state;
    } catch (e) { /* corrupt = empty */ }
    return { root: { kind: "directory",
      children: {} } };
  }
  function isPrefix(prefix, path) {
    if (prefix.length > path.length) return false;
    for (var i = 0; i < prefix.length; i++) {
      if (prefix[i] !== path[i]) return false;
    }
    return true;
  }
  function relativeTo(base, path) {
    return path.slice(base.length);
  }
  function inScope(obs, path) {
    if (obs.kind === "file") {
      return pathKey(path) === pathKey(obs.path);
    }
    if (!isPrefix(obs.path, path)) return false;
    if (path.length === obs.path.length) return true;
    if (obs.recursive) return true;
    return path.length === obs.path.length + 1;
  }
  function diffStates(oldText, newText) {
    var oldFlat = flattenTree(parseState(oldText));
    var newFlat = flattenTree(parseState(newText));
    var changes = [];
    var appeared = [];
    var disappeared = [];
    Object.keys(newFlat).forEach(function (key) {
      var n = newFlat[key];
      var o = oldFlat[key];
      if (!o) {
        appeared.push({ type: "appeared",
          path: n.path, kind: n.kind, json: n.json });
      } else if (o.kind !== n.kind) {
        disappeared.push({ type: "disappeared",
          path: o.path, kind: o.kind, json: o.json });
        appeared.push({ type: "appeared",
          path: n.path, kind: n.kind, json: n.json });
      } else if (n.kind === "file" &&
                 (o.data !== n.data ||
                  o.type !== n.type)) {
        changes.push({ type: "modified",
          path: n.path, kind: n.kind });
      }
    });
    Object.keys(oldFlat).forEach(function (key) {
      if (!newFlat[key]) {
        var o = oldFlat[key];
        disappeared.push({ type: "disappeared",
          path: o.path, kind: o.kind, json: o.json });
      }
    });
    // Pair disappeared+appeared with identical subtree
    // JSON as a move (only the topmost pair: children
    // of a moved directory pair identically too and
    // are dropped as covered by the parent move).
    var movedFrom = {};
    var movedTo = {};
    disappeared.forEach(function (d) {
      for (var i = 0; i < appeared.length; i++) {
        var a = appeared[i];
        if (movedTo[pathKey(a.path)]) continue;
        if (a.kind === d.kind && a.json === d.json) {
          movedFrom[pathKey(d.path)] = a;
          movedTo[pathKey(a.path)] = d;
          break;
        }
      }
    });
    function coveredByMove(path, map) {
      for (var i = 1; i < path.length; i++) {
        if (map[pathKey(path.slice(0, i))]) {
          return true;
        }
      }
      return false;
    }
    disappeared.forEach(function (d) {
      var a = movedFrom[pathKey(d.path)];
      if (a) {
        if (!coveredByMove(d.path, movedFrom)) {
          changes.push({ type: "moved",
            path: a.path, fromPath: d.path,
            kind: d.kind });
        }
      } else if (!coveredByMove(d.path, movedFrom)) {
        changes.push(d);
      }
    });
    appeared.forEach(function (a) {
      if (!movedTo[pathKey(a.path)] &&
          !coveredByMove(a.path, movedTo)) {
        changes.push(a);
      }
    });
    changes.sort(function (x, y) {
      var kx = pathKey(x.path), ky = pathKey(y.path);
      return kx < ky ? -1 : kx > ky ? 1 : 0;
    });
    return changes;
  }
  // Walk the live OPFS tree minting handles into
  // D.handleCache (pathKey -> handle). Resolves the
  // path of `wanted` handle when given.
  function walkOpfs(wanted) {
    var found = null;
    function check(handle, path) {
      if (!wanted || found) {
        return Promise.resolve();
      }
      return handle.isSameEntry(wanted)
        .then(function (same) {
          if (same) found = path.slice();
        }, function () {});
    }
    function walkDir(dir, path) {
      D.handleCache[pathKey(path)] = dir;
      return check(dir, path).then(function () {
        var iter;
        try { iter = dir.entries(); }
        catch (e) { return undefined; }
        function step() {
          return iter.next().then(function (res) {
            if (res.done) return undefined;
            var name = res.value[0];
            var handle = res.value[1];
            var childPath = path.concat([name]);
            D.handleCache[pathKey(childPath)] = handle;
            var inner = check(handle, childPath);
            if (handle.kind === "directory") {
              inner = inner.then(function () {
                return walkDir(handle, childPath);
              });
            }
            return inner.then(step);
          });
        }
        return step();
      });
    }
    if (!G.navigator || !G.navigator.storage ||
        typeof G.navigator.storage.getDirectory !==
          "function") {
      return Promise.reject(domError(
        "NotSupportedError",
        "origin private file system is not " +
        "available in this realm"));
    }
    return G.navigator.storage.getDirectory()
      .then(function (root) {
        return walkDir(root, []).then(function () {
          return found;
        });
      });
  }
  function scheduleDelivery(slot) {
    if (slot.scheduled) return;
    slot.scheduled = true;
    queueTask(function () {
      slot.scheduled = false;
      if (!slot.pending.length) return;
      var records = slot.pending;
      slot.pending = [];
      try {
        slot.callback.call(slot.self, records,
          slot.self);
      } catch (e) { /* observer callback errors
                      stay local */ }
    });
  }
  function deliverChanges(changes) {
    if (!changes.length || !D.observers.length) {
      return;
    }
    // Refresh handle cache against the new tree so
    // appeared/modified/moved records carry live
    // handles; disappeared keep their cached handle.
    walkOpfs(null).then(function () {
      D.observers.slice().forEach(function (slot) {
        var records = [];
        slot.observations.slice()
          .forEach(function (obs) {
            changes.forEach(function (change) {
              var record = recordFor(slot, obs,
                change);
              if (record) records.push(record);
            });
          });
        if (records.length) {
          slot.pending = slot.pending.concat(records);
          scheduleDelivery(slot);
        }
      });
    }, function () { /* tree unreadable: drop */ });
  }
  function recordFor(slot, obs, change) {
    var type = change.type;
    var path = change.path;
    var fromPath = change.fromPath || null;
    var selfPath = pathKey(path) ===
      pathKey(obs.path);
    var selfFrom = fromPath &&
      pathKey(fromPath) === pathKey(obs.path);
    if (type === "moved") {
      var toIn = inScope(obs, path);
      var fromIn = inScope(obs, fromPath);
      if (selfFrom) {
        // The observed handle itself moved: follow it.
        obs.path = path.slice();
        return makeRecord("moved", path, obs,
          fromPath);
      }
      if (toIn && fromIn) {
        return makeRecord("moved", path, obs,
          fromPath);
      }
      if (fromIn) {
        return makeRecord("disappeared", fromPath,
          obs, null);
      }
      if (toIn) {
        return makeRecord("appeared", path, obs,
          null);
      }
      return null;
    }
    if (!inScope(obs, path)) return null;
    if (selfPath && type === "disappeared") {
      // Observed handle deleted: errored, and the
      // observation ends.
      slot.observations = slot.observations.filter(
        function (o) { return o !== obs; });
      return changeRecordI.make({
        type: "errored",
        changedHandle: obs.handle,
        relativePathComponents: Object.freeze([]),
        relativePathMovedFrom: null
      });
    }
    return makeRecord(type, path, obs, null);
  }
  function makeRecord(type, path, obs, fromPath) {
    var handle = D.handleCache[pathKey(path)] ||
      (type === "disappeared" ? null : null);
    return changeRecordI.make({
      type: type,
      changedHandle: handle,
      relativePathComponents: Object.freeze(
        relativeTo(obs.path, path)),
      relativePathMovedFrom: fromPath
        ? Object.freeze(relativeTo(obs.path,
            fromPath))
        : null
    });
  }
  var opfsWrapped = false;
  function wrapOpfsHost() {
    if (opfsWrapped) return;
    var host = null;
    try {
      var registry = G[Symbol.for("pluto.registry")];
      if (registry && registry.opfsHost) {
        host = registry.opfsHost;
      }
    } catch (e) { /* no registry */ }
    if (!host || host.__plutoFsObsWrapped) {
      opfsWrapped = !!host;
      return;
    }
    opfsWrapped = true;
    try { host.__plutoFsObsWrapped = true; }
    catch (e) { /* locked host */ }
    var nativeBegin = host.begin;
    var nativeCommit = host.commit;
    var nativeAbort = host.abort;
    var begunStates = {};
    host.begin = function () {
      var begun = nativeBegin.call(host);
      if (begun && begun.token !== undefined) {
        begunStates[String(begun.token)] =
          begun.state;
      }
      return begun;
    };
    host.commit = function (token, text) {
      var before = begunStates[String(token)];
      delete begunStates[String(token)];
      var error = nativeCommit.call(host, token,
        text);
      if (!error && D.observers.length &&
          before !== text) {
        try {
          deliverChanges(diffStates(before, text));
        } catch (e) { /* observation never breaks
                          the commit */ }
      }
      return error;
    };
    if (typeof nativeAbort === "function") {
      host.abort = function (token) {
        delete begunStates[String(token)];
        return nativeAbort.call(host, token);
      };
    }
  }
  wrapOpfsHost();
  function isFsHandle(v) {
    return !!v && typeof v === "object" &&
      (v.kind === "file" || v.kind === "directory") &&
      typeof v.isSameEntry === "function" &&
      typeof G.FileSystemHandle === "function" &&
      v instanceof G.FileSystemHandle;
  }
  addMethods(fsObserverI, [
    ["observe", 1, function (handle, options) {
      var slot = fsObserverI.slot(this, "observe");
      if (!isFsHandle(handle)) {
        // WebIDL argument conversion throws sync.
        throw new TypeError(
          "Failed to execute 'observe' on " +
          "'FileSystemObserver': parameter 1 is " +
          "not of type 'FileSystemHandle'.");
      }
      var dict = dictArg(options,
        "FileSystemObserver", "observe", false);
      var recursive = !!dict.recursive;
      if (recursive && handle.kind === "file") {
        return Promise.reject(new TypeError(
          "Failed to execute 'observe' on " +
          "'FileSystemObserver': recursive " +
          "observation requires a directory " +
          "handle."));
      }
      wrapOpfsHost();
      return walkOpfs(handle).then(function (path) {
        if (!path) {
          throw domError("NotFoundError",
            "FileSystemObserver.observe: handle " +
            "is not in the origin private file " +
            "system");
        }
        // Re-observing the same entry replaces the
        // previous observation options.
        slot.observations = slot.observations.filter(
          function (obs) {
            return pathKey(obs.path) !==
              pathKey(path);
          });
        slot.observations.push({
          handle: handle, path: path,
          kind: handle.kind, recursive: recursive
        });
        return undefined;
      });
    }],
    ["unobserve", 1, function (handle) {
      var slot = fsObserverI.slot(this, "unobserve");
      if (!isFsHandle(handle)) {
        throw new TypeError(
          "Failed to execute 'unobserve' on " +
          "'FileSystemObserver': parameter 1 is " +
          "not of type 'FileSystemHandle'.");
      }
      slot.observations = slot.observations.filter(
        function (obs) { return obs.handle !== handle; });
      // A different handle object for the same entry
      // also unobserves (checked async; the identity
      // case above is synchronous).
      slot.observations.slice().forEach(
        function (obs) {
          obs.handle.isSameEntry(handle)
            .then(function (same) {
              if (same) {
                slot.observations =
                  slot.observations.filter(
                    function (o) { return o !== obs; });
              }
            }, function () {});
        });
      return undefined;
    }],
    ["disconnect", 0, function () {
      var slot = fsObserverI.slot(this, "disconnect");
      slot.observations = [];
      slot.pending = [];
      return undefined;
    }]
  ]);

  // === POPOVER_FSOBS SPLIT 3 (build.rs splits here) ===

  // ---------- SharedArrayBuffer / Atomics ----------
  // One shared implementation replacing QuickJS's
  // native (growable SAB threw an allocator error,
  // waitAsync missing, clone lost the brand) and
  // tok-js's absence. Backing is a real ArrayBuffer
  // object with the SAB prototype adopted, so typed
  // array/DataView views work in both engines.
  // crossOriginIsolated stays false (no COOP/COEP
  // enforcement), so Stage 1C hides the globals while
  // !crossOriginIsolated (Chrome gating); the buffer
  // is not shared across realms — stated partials,
  // never fake isolation.
  var sabSlots = new WeakMap();
  var sabProto = Object.create(Object.prototype);
  var SabCtor = function (length, options) {
    requireNew(this, SabCtor, "SharedArrayBuffer");
    var n = Number(length);
    if (!isFinite(n) || n < 0) {
      throw new RangeError(
        "SharedArrayBuffer length is out of range");
    }
    n = Math.trunc(n);
    var max = null;
    if (options !== undefined && options !== null) {
      var dict = dictArg(options,
        "SharedArrayBuffer", "constructor", false);
      if (dict.maxByteLength !== undefined) {
        max = Number(dict.maxByteLength);
        if (!isFinite(max) || max < n) {
          throw new RangeError(
            "SharedArrayBuffer maxByteLength is " +
            "out of range");
        }
        max = Math.trunc(max);
      }
    }
    var buffer;
    if (max !== null) {
      try {
        buffer = new ArrayBuffer(n,
          { maxByteLength: max });
      } catch (e) {
        buffer = new ArrayBuffer(max);
        // No resizable backing (tok-js): allocate at
        // max and report byteLength from the slot;
        // views see the full allocation (stated).
        buffer.__plutoSabAllocatedMax = true;
      }
    } else {
      buffer = new ArrayBuffer(n);
    }
    try { Object.setPrototypeOf(buffer, sabProto); }
    catch (e) { /* locked */ }
    try { Object.setPrototypeOf(this, sabProto); }
    catch (e) { /* locked */ }
    sabSlots.set(buffer, { byteLength: n,
      maxByteLength: max, allocatedMax:
        !!buffer.__plutoSabAllocatedMax });
    sabSlots.set(this, sabSlots.get(buffer));
    return buffer;
  };
  finishCtor(SabCtor, "SharedArrayBuffer", 1,
    sabProto);
  fixHasInstance(SabCtor);
  function sabSlot(self, member) {
    var slot = self && typeof self === "object"
      ? sabSlots.get(self) : undefined;
    if (!slot) {
      throw brandError("SharedArrayBuffer", member);
    }
    return slot;
  }
  function isSab(v) {
    return !!v && typeof v === "object" &&
      !!sabSlots.get(v);
  }
  defGetter(sabProto, "byteLength", function () {
    return sabSlot(this, "byteLength").byteLength;
  });
  defGetter(sabProto, "maxByteLength", function () {
    var slot = sabSlot(this, "maxByteLength");
    return slot.maxByteLength === null
      ? slot.byteLength : slot.maxByteLength;
  });
  defGetter(sabProto, "growable", function () {
    return sabSlot(this, "growable")
      .maxByteLength !== null;
  });
  defMethod(sabProto, "grow", function (newLength) {
    var slot = sabSlot(this, "grow");
    var n = Number(newLength);
    if (!isFinite(n) || n < 0) {
      throw new RangeError(
        "SharedArrayBuffer.grow length is out of " +
        "range");
    }
    n = Math.trunc(n);
    if (slot.maxByteLength === null ||
        n > slot.maxByteLength ||
        n < slot.byteLength) {
      throw new RangeError(
        "SharedArrayBuffer.grow: new length " + n +
        " is outside the growable range");
    }
    if (!slot.allocatedMax &&
        typeof this.resize === "function") {
      // ArrayBuffer.prototype.resize brand-checks the
      // internal slots, which this object has.
      ArrayBuffer.prototype.resize.call(this, n);
    }
    slot.byteLength = n;
    return undefined;
  }, 1);
  defMethod(sabProto, "slice", function (start, end) {
    var slot = sabSlot(this, "slice");
    var len = slot.byteLength;
    var from = start === undefined ? 0
      : Math.trunc(Number(start)) || 0;
    if (from < 0) from = Math.max(len + from, 0);
    if (from > len) from = len;
    var to = end === undefined ? len
      : Math.trunc(Number(end)) || 0;
    if (to < 0) to = Math.max(len + to, 0);
    if (to > len) to = len;
    if (to < from) to = from;
    var out = new SabCtor(to - from);
    new Uint8Array(out).set(
      new Uint8Array(this).subarray(from, to));
    return out;
  }, 0);
  try {
    Object.defineProperty(SabCtor,
      Symbol.species, {
        get: function () { return SabCtor; },
        configurable: true
      });
  } catch (e) { /* no Symbol.species */ }
  // Stage 1C: exposed only under cross-origin
  // isolation (currently never); delete any native
  // QuickJS name so both engines agree.
  if (G.crossOriginIsolated === true) {
    defGlobal("SharedArrayBuffer", SabCtor);
  } else {
    deleteGlobals(["SharedArrayBuffer"]);
  }
  D.isSab = isSab;

  var INT_VIEW_NAMES = ["Int8Array", "Uint8Array",
    "Uint8ClampedArray", "Int16Array", "Uint16Array",
    "Int32Array", "Uint32Array", "BigInt64Array",
    "BigUint64Array"];
  function viewKindName(view) {
    for (var i = 0; i < INT_VIEW_NAMES.length; i++) {
      var ctor = G[INT_VIEW_NAMES[i]];
      if (typeof ctor === "function" &&
          view instanceof ctor) {
        // tok-js views pass instanceof for several
        // kinds; the constructor name disambiguates.
        if (view.constructor &&
            view.constructor.name ===
              INT_VIEW_NAMES[i]) {
          return INT_VIEW_NAMES[i];
        }
      }
    }
    if (view && view.constructor &&
        INT_VIEW_NAMES.indexOf(view.constructor.name)
          >= 0) {
      return view.constructor.name;
    }
    return null;
  }
  function atomicsView(view, member, waitable) {
    var kind = ArrayBuffer.isView(view)
      ? viewKindName(view) : null;
    if (!kind || kind === "Uint8ClampedArray") {
      throw new TypeError("Atomics." + member +
        ": argument is not an integer typed array");
    }
    if (waitable && kind !== "Int32Array" &&
        kind !== "BigInt64Array") {
      throw new TypeError("Atomics." + member +
        ": argument is not an Int32Array or " +
        "BigInt64Array");
    }
    return kind;
  }
  function atomicsIndex(view, index, member) {
    var i = Math.trunc(Number(index)) || 0;
    if (i < 0 || i >= view.length) {
      throw new RangeError("Atomics." + member +
        ": index " + i + " is out of bounds");
    }
    return i;
  }
  function atomicsValue(kind, value, member) {
    var big = kind === "BigInt64Array" ||
      kind === "BigUint64Array";
    if (big) {
      if (typeof value !== "bigint") {
        throw new TypeError("Atomics." + member +
          ": value is not a BigInt");
      }
      return value;
    }
    if (typeof value === "bigint") {
      throw new TypeError("Atomics." + member +
        ": value is a BigInt for a non-BigInt " +
        "typed array");
    }
    return Number(value);
  }
  function atomicsOld(kind, view, i) {
    var old = view[i];
    // tok-js BigInt64Array reads return Number;
    // normalise so BigInt ops do not mix types.
    if ((kind === "BigInt64Array" ||
         kind === "BigUint64Array") &&
        typeof old !== "bigint") {
      old = BigInt(Math.trunc(Number(old)) || 0);
    }
    return old;
  }
  function atomicsWrite(view, i, value) {
    try {
      view[i] = value;
    } catch (e) {
      // tok-js BigInt64Array writes of a BigInt land
      // as 0 (Number(BigInt) in its viewWrite);
      // Number(value) writes the low bits there and
      // is only reached where BigInt write failed.
      view[i] = Number(String(value));
    }
    if (typeof value === "bigint" &&
        typeof view[i] === "number" &&
        view[i] === 0 && value !== 0n) {
      view[i] = Number(String(value));
    }
  }
  function atomicsBinary(member, op) {
    return function (view, index, value) {
      var kind = atomicsView(view, member, false);
      var i = atomicsIndex(view, index, member);
      var v = atomicsValue(kind, value, member);
      var old = atomicsOld(kind, view, i);
      atomicsWrite(view, i, op(old, v));
      return old;
    };
  }
  var AtomicsObj = {};
  try {
    Object.defineProperty(AtomicsObj,
      Symbol.toStringTag, {
        value: "Atomics", configurable: true
      });
  } catch (e) { /* ignore */ }
  function defAtomic(name, fn, length) {
    defMethod(AtomicsObj, name, fn, length);
  }
  defAtomic("load", function (view, index) {
    var kind = atomicsView(view, "load", false);
    return atomicsOld(kind, view,
      atomicsIndex(view, index, "load"));
  }, 2);
  defAtomic("store", function (view, index, value) {
    var kind = atomicsView(view, "store", false);
    var i = atomicsIndex(view, index, "store");
    var v = atomicsValue(kind, value, "store");
    atomicsWrite(view, i, v);
    return v;
  }, 3);
  defAtomic("add", atomicsBinary("add",
    function (a, b) { return a + b; }), 3);
  defAtomic("sub", atomicsBinary("sub",
    function (a, b) { return a - b; }), 3);
  defAtomic("and", atomicsBinary("and",
    function (a, b) { return a & b; }), 3);
  defAtomic("or", atomicsBinary("or",
    function (a, b) { return a | b; }), 3);
  defAtomic("xor", atomicsBinary("xor",
    function (a, b) { return a ^ b; }), 3);
  defAtomic("exchange", atomicsBinary("exchange",
    function (a, b) { return b; }), 3);
  defAtomic("compareExchange",
    function (view, index, expected, replacement) {
      var kind = atomicsView(view,
        "compareExchange", false);
      var i = atomicsIndex(view, index,
        "compareExchange");
      var exp = atomicsValue(kind, expected,
        "compareExchange");
      var rep = atomicsValue(kind, replacement,
        "compareExchange");
      var old = atomicsOld(kind, view, i);
      // Compare after typed-array conversion.
      var probe = new view.constructor(1);
      probe[0] = exp;
      if (old === atomicsOld(kind, probe, 0)) {
        atomicsWrite(view, i, rep);
      }
      return old;
    }, 4);
  defAtomic("isLockFree", function (size) {
    var n = Number(size);
    return n === 1 || n === 2 || n === 4 || n === 8;
  }, 1);
  defAtomic("notify", function (view, index, count) {
    atomicsView(view, "notify", true);
    var i = atomicsIndex(view, index, "notify");
    var max = count === undefined ? Infinity
      : Math.max(0, Math.trunc(Number(count)) || 0);
    var woken = 0;
    D.waiters = D.waiters.filter(function (w) {
      if (woken >= max) return true;
      if (w.buffer === view.buffer && w.index === i) {
        woken++;
        if (w.timer) G.clearTimeout(w.timer);
        w.resolve("ok");
        return false;
      }
      return true;
    });
    return woken;
  }, 3);
  defAtomic("wait", function (view, index, value,
                              timeout) {
    var kind = atomicsView(view, "wait", true);
    var i = atomicsIndex(view, index, "wait");
    var v = atomicsValue(kind, value, "wait");
    if (isPage) {
      throw new TypeError("Atomics.wait: the main " +
        "thread cannot block in this agent");
    }
    var probe = new view.constructor(1);
    probe[0] = v;
    if (atomicsOld(kind, view, i) !==
        atomicsOld(kind, probe, 0)) {
      return "not-equal";
    }
    var ms = timeout === undefined ? Infinity
      : Number(timeout);
    if (isNaN(ms)) ms = Infinity;
    if (ms <= 0) return "timed-out";
    // Worker realm: single-realm backing means no
    // other agent can notify; spin until the timeout
    // (an infinite wait with a matching value blocks
    // like the spec — callers must not do that here).
    var deadline = Date.now() + ms;
    while (atomicsOld(kind, view, i) ===
             atomicsOld(kind, probe, 0) &&
           Date.now() < deadline) {
      // busy wait
    }
    return atomicsOld(kind, view, i) ===
      atomicsOld(kind, probe, 0)
      ? "timed-out" : "ok";
  }, 4);
  defAtomic("waitAsync", function (view, index, value,
                                   timeout) {
    var kind = atomicsView(view, "waitAsync", true);
    var i = atomicsIndex(view, index, "waitAsync");
    var v = atomicsValue(kind, value, "waitAsync");
    var probe = new view.constructor(1);
    probe[0] = v;
    if (atomicsOld(kind, view, i) !==
        atomicsOld(kind, probe, 0)) {
      return { async: false, value: "not-equal" };
    }
    var ms = timeout === undefined ? Infinity
      : Number(timeout);
    if (isNaN(ms)) ms = Infinity;
    if (ms <= 0) {
      return { async: false, value: "timed-out" };
    }
    var waiter = { buffer: view.buffer, index: i,
      resolve: null, timer: null };
    var promise = new Promise(function (res) {
      waiter.resolve = res;
    });
    if (isFinite(ms)) {
      waiter.timer = G.setTimeout(function () {
        D.waiters = D.waiters.filter(function (w) {
          return w !== waiter;
        });
        waiter.resolve("timed-out");
      }, ms);
    }
    D.waiters.push(waiter);
    return { async: true, value: promise };
  }, 4);
  defAtomic("pause", function () {
    return undefined;
  }, 0);
  if (G.crossOriginIsolated === true) {
    defGlobal("Atomics", AtomicsObj);
  } else {
    deleteGlobals(["Atomics"]);
  }
  if (typeof G.crossOriginIsolated !== "boolean") {
    defGlobal("crossOriginIsolated", false);
  }

  // === POPOVER_FSOBS SPLIT 4 (build.rs splits here) ===

  // ---------- structuredClone depth ----------
  function cloneError(message) {
    return domError("DataCloneError", message);
  }
  function blobSyncBytes(blob) {
    var hook = G.__plutoBodyBytes;
    if (typeof hook === "function") {
      try {
        var got = hook(blob);
        var bytes = got && got.bytes ? got.bytes : got;
        if (bytes && typeof bytes.length === "number") {
          return bytes instanceof Uint8Array ? bytes
            : new Uint8Array(bytes);
        }
      } catch (e) { /* fall through */ }
    }
    return null;
  }
  function structuredCloneImpl(value, options) {
    var transfer = [];
    if (options !== undefined && options !== null) {
      var dict = dictArg(options, "Window",
        "structuredClone", false);
      if (dict.transfer !== undefined &&
          dict.transfer !== null) {
        if (typeof dict.transfer.length !== "number") {
          throw new TypeError(
            "structuredClone: transfer is not a " +
            "sequence");
        }
        for (var ti = 0; ti < dict.transfer.length;
             ti++) {
          transfer.push(dict.transfer[ti]);
        }
      }
    }
    var transferSet = new Set();
    transfer.forEach(function (item) {
      if (transferSet.has(item)) {
        throw cloneError("structuredClone: duplicate " +
          "transferable in transfer list");
      }
      transferSet.add(item);
      var ok = item instanceof ArrayBuffer &&
        !D.isSab(item) && !ArrayBuffer.isView(item);
      if (!ok) {
        throw cloneError("structuredClone: value in " +
          "transfer list is not transferable in " +
          "this build (ArrayBuffer only)");
      }
      if (item.detached) {
        throw cloneError("structuredClone: cannot " +
          "transfer a detached ArrayBuffer");
      }
    });
    var seen = new Map();
    function clone(v) {
      if (v === null || typeof v !== "object") {
        if (typeof v === "function" ||
            typeof v === "symbol") {
          throw cloneError(
            "Value cannot be cloned");
        }
        return v;
      }
      // Views first: tok-js Map lookups through a
      // view Proxy can false-hit an earlier key.
      if (ArrayBuffer.isView(v)) {
        if (seen.has(v)) return seen.get(v);
        var bufferClone = clone(v.buffer);
        var viewOut;
        if (typeof G.DataView === "function" &&
            v instanceof G.DataView &&
            v.constructor &&
            v.constructor.name === "DataView") {
          viewOut = new G.DataView(bufferClone,
            v.byteOffset, v.byteLength);
        } else {
          viewOut = new v.constructor(bufferClone,
            v.byteOffset, v.length);
        }
        seen.set(v, viewOut);
        return viewOut;
      }
      if (seen.has(v)) return seen.get(v);
      if (D.isSab(v)) {
        // Same-realm sharing: the clone is the same
        // object (writes visible both ways; identity
        // is not browser-shaped, stated partial).
        seen.set(v, v);
        return v;
      }
      if (v instanceof ArrayBuffer) {
        if (v.detached) {
          throw cloneError("structuredClone: cannot " +
            "clone a detached ArrayBuffer");
        }
        var bufOut;
        if (transferSet.has(v)) {
          bufOut = typeof v.transfer === "function"
            ? v.transfer() : v.slice(0);
        } else {
          bufOut = v.slice(0);
        }
        seen.set(v, bufOut);
        return bufOut;
      }
      if (v instanceof Date) {
        var dateOut = new Date(v.getTime());
        seen.set(v, dateOut);
        return dateOut;
      }
      if (v instanceof RegExp) {
        var reOut = new RegExp(v.source, v.flags);
        seen.set(v, reOut);
        return reOut;
      }
      if (typeof G.DOMException === "function" &&
          v instanceof G.DOMException) {
        var domOut = new G.DOMException(v.message,
          v.name);
        seen.set(v, domOut);
        return domOut;
      }
      if (v instanceof Error) {
        var errOut = new Error(v.message);
        errOut.name = v.name;
        if (v.stack) errOut.stack = v.stack;
        seen.set(v, errOut);
        if ("cause" in v) errOut.cause = clone(v.cause);
        return errOut;
      }
      if (v instanceof Number ||
          v instanceof String ||
          v instanceof Boolean) {
        var BoxedCtor = v instanceof Number ? Number
          : v instanceof String ? String : Boolean;
        var boxed = new BoxedCtor(v.valueOf());
        seen.set(v, boxed);
        return boxed;
      }
      if (typeof G.BigInt === "function" &&
          Object.prototype.toString.call(v) ===
            "[object BigInt]") {
        var bigOut = Object(v.valueOf());
        seen.set(v, bigOut);
        return bigOut;
      }
      if (isBlob(v)) {
        var bytes = blobSyncBytes(v);
        if (!bytes) {
          throw cloneError("structuredClone: Blob " +
            "bytes are not available synchronously");
        }
        var blobOut;
        if (typeof G.File === "function" &&
            v instanceof G.File &&
            typeof v.name === "string") {
          blobOut = new G.File([bytes], v.name, {
            type: v.type || "",
            lastModified: v.lastModified || 0
          });
        } else {
          blobOut = new G.Blob([bytes],
            { type: v.type || "" });
        }
        seen.set(v, blobOut);
        return blobOut;
      }
      if (typeof G.ImageData === "function" &&
          v instanceof G.ImageData) {
        var imgOut = new G.ImageData(
          new Uint8ClampedArray(v.data),
          v.width, v.height,
          v.colorSpace
            ? { colorSpace: v.colorSpace }
            : undefined);
        seen.set(v, imgOut);
        return imgOut;
      }
      if (typeof G.__plutoCryptoKeyClone ===
          "function") {
        var keyOut = G.__plutoCryptoKeyClone(v);
        if (keyOut) {
          seen.set(v, keyOut);
          return keyOut;
        }
      }
      if (typeof G.__plutoFsHandleClone ===
          "function") {
        var handleOut = G.__plutoFsHandleClone(v);
        if (handleOut) {
          seen.set(v, handleOut);
          return handleOut;
        }
      }
      if (Array.isArray(v)) {
        var arrOut = new Array(v.length);
        seen.set(v, arrOut);
        for (var i = 0; i < v.length; i++) {
          arrOut[i] = clone(v[i]);
        }
        return arrOut;
      }
      if (v instanceof Map) {
        var mapOut = new Map();
        seen.set(v, mapOut);
        v.forEach(function (val, key) {
          mapOut.set(clone(key), clone(val));
        });
        return mapOut;
      }
      if (v instanceof Set) {
        var setOut = new Set();
        seen.set(v, setOut);
        v.forEach(function (val) {
          setOut.add(clone(val));
        });
        return setOut;
      }
      if (isElement(v) || v.nodeType !== undefined) {
        throw cloneError(
          "DOM nodes cannot be cloned");
      }
      // Host objects with a non-Object prototype and
      // no clone hook are not cloneable (spec); plain
      // objects (incl. null-prototype) clone own
      // enumerable string keys.
      var proto = Object.getPrototypeOf(v);
      if (proto !== null &&
          proto !== Object.prototype) {
        throw cloneError("structuredClone: " +
          Object.prototype.toString.call(v) +
          " could not be cloned");
      }
      var out = {};
      seen.set(v, out);
      Object.keys(v).forEach(function (k) {
        out[k] = clone(v[k]);
      });
      return out;
    }
    return clone(value);
  }
  var structuredCloneFn = function (value, options) {
    return structuredCloneImpl(value, options);
  };
  try {
    Object.defineProperty(structuredCloneFn, "name",
      { value: "structuredClone" });
    Object.defineProperty(structuredCloneFn, "length",
      { value: 1 });
  } catch (e) { /* ignore */ }
  defGlobal("structuredClone", structuredCloneFn);

  // ---------- DevicePosture ----------
  var devicePostureI = defIface("DevicePosture",
    ["type"], { et: true });
  addHandlers(devicePostureI, ["onchange"]);
  D.devicePostureInstance = devicePostureI.make({
    type: "continuous" });
  // matchMedia device-posture feature: continuous is
  // the only posture (no foldable host).
  if (isPage && typeof G.matchMedia === "function") {
    var nativeMatchMedia = G.matchMedia;
    var wrappedMatchMedia = function (query) {
      var q = domString(query);
      if (q.indexOf("device-posture") >= 0) {
        var matches = /device-posture\s*:\s*continuous/
          .test(q);
        var listeners = [];
        var mql = {
          matches: matches, media: q, onchange: null,
          addEventListener: function (type, fn) {
            if (type === "change" &&
                typeof fn === "function") {
              listeners.push(fn);
            }
          },
          removeEventListener: function (type, fn) {
            listeners = listeners.filter(
              function (f) { return f !== fn; });
          },
          addListener: function (fn) {
            if (typeof fn === "function") {
              listeners.push(fn);
            }
          },
          removeListener: function (fn) {
            listeners = listeners.filter(
              function (f) { return f !== fn; });
          },
          dispatchEvent: function () { return true; }
        };
        return mql;
      }
      return nativeMatchMedia.call(G, q);
    };
    try {
      Object.defineProperty(wrappedMatchMedia, "name",
        { value: "matchMedia" });
      Object.defineProperty(wrappedMatchMedia,
        "length", { value: 1 });
    } catch (e) { /* ignore */ }
    defGlobal("matchMedia", wrappedMatchMedia);
    if (typeof G.Window === "function" &&
        G.Window.prototype) {
      try {
        defMethod(G.Window.prototype, "matchMedia",
          wrappedMatchMedia, 1);
      } catch (e) { /* locked */ }
    }
  }

  // ---------- Ink / handwriting ----------
  var inkPresenterI = defIface("InkPresenter", []);
  addMethods(inkPresenterI, [
    ["updateInkTrailStartPoint", 1,
      function (event, style) {
        inkPresenterI.slot(this,
          "updateInkTrailStartPoint");
        if (!event || typeof event !== "object") {
          throw new TypeError(
            "InkPresenter.updateInkTrailStartPoint: " +
            "parameter 1 is not an Event");
        }
        if (style !== undefined && style !== null) {
          dictArg(style, "InkPresenter",
            "updateInkTrailStartPoint", false);
        }
        return undefined;
      }]
  ]);
  var inkI = defIface("Ink", []);
  addMethods(inkI, [
    ["requestPresenter", 0, function (options) {
      inkI.slot(this, "requestPresenter");
      var dict = dictArg(options, "Ink",
        "requestPresenter", false);
      if (dict.presentationArea !== undefined &&
          dict.presentationArea !== null &&
          !isElement(dict.presentationArea)) {
        return Promise.reject(new TypeError(
          "Failed to execute 'requestPresenter' " +
          "on 'Ink': presentationArea is not an " +
          "Element"));
      }
      return Promise.reject(domError(
        "NotAllowedError",
        "Ink presenter is not available: Pluto " +
        "has no ink presentation host"));
    }]
  ]);
  D.inkInstance = inkI.make({});

  var handwritingStrokeI = defIface(
    "HandwritingStroke", [],
    { legal: 0, init: function (slot) {
      slot.points = [];
    } });
  addMethods(handwritingStrokeI, [
    ["addPoint", 1, function (point) {
      var slot = handwritingStrokeI.slot(this,
        "addPoint");
      var dict = dictArg(point, "HandwritingStroke",
        "addPoint", true);
      var x = Number(dict.x), y = Number(dict.y);
      if (!isFinite(x) || !isFinite(y)) {
        throw new TypeError(
          "HandwritingStroke.addPoint: x and y " +
          "must be finite numbers");
      }
      var stored = { x: x, y: y };
      if (dict.t !== undefined) {
        stored.t = Number(dict.t);
      }
      slot.points.push(stored);
      return undefined;
    }],
    ["getPoints", 0, function () {
      var slot = handwritingStrokeI.slot(this,
        "getPoints");
      return slot.points.map(function (p) {
        var out = { x: p.x, y: p.y };
        if (p.t !== undefined) out.t = p.t;
        return out;
      });
    }],
    ["clear", 0, function () {
      var slot = handwritingStrokeI.slot(this,
        "clear");
      slot.points = [];
      return undefined;
    }]
  ]);
  var handwritingDrawingI = defIface(
    "HandwritingDrawing", []);
  function drawingOp(member) {
    return function () {
      handwritingDrawingI.slot(this, member);
      throw domError("NotSupportedError",
        "HandwritingDrawing." + member +
        ": no handwriting recognizer host in " +
        "this build");
    };
  }
  addMethods(handwritingDrawingI, [
    ["addStroke", 1, drawingOp("addStroke")],
    ["removeStroke", 1, drawingOp("removeStroke")],
    ["clear", 0, drawingOp("clear")],
    ["getStrokes", 0, drawingOp("getStrokes")],
    ["getPrediction", 0, drawingOp("getPrediction")]
  ]);
  var handwritingRecognizerI = defIface(
    "HandwritingRecognizer", []);
  addMethods(handwritingRecognizerI, [
    ["startDrawing", 0, function (hints) {
      handwritingRecognizerI.slot(this,
        "startDrawing");
      if (hints !== undefined && hints !== null) {
        dictArg(hints, "HandwritingRecognizer",
          "startDrawing", false);
      }
      throw domError("NotSupportedError",
        "HandwritingRecognizer.startDrawing: no " +
        "handwriting recognizer host in this build");
    }],
    ["finish", 0, function () {
      handwritingRecognizerI.slot(this, "finish");
      return undefined;
    }]
  ]);
  defIface("HandwritingRecognizerQueryResult",
    ["textAlternatives", "textSegmentation"]);
  function handwritingConstraint(value, member) {
    var dict = dictArg(value, "Navigator", member,
      true);
    if (dict.languages !== undefined) {
      if (!dict.languages ||
          typeof dict.languages.length !== "number") {
        throw new TypeError("Failed to execute '" +
          member + "' on 'Navigator': languages " +
          "is not a sequence");
      }
      for (var i = 0; i < dict.languages.length; i++) {
        domString(dict.languages[i]);
      }
    }
    return dict;
  }
  D.queryHandwritingRecognizer = function (constraint) {
    handwritingConstraint(constraint,
      "queryHandwritingRecognizer");
    return Promise.resolve(null);
  };
  D.createHandwritingRecognizer =
    function (constraint) {
      handwritingConstraint(constraint,
        "createHandwritingRecognizer");
      return Promise.reject(domError(
        "NotSupportedError",
        "Handwriting recognition is not " +
        "supported: no recognizer host in this " +
        "build"));
    };

  // ---------- Navigator install ----------
  function navBrand(self, member) {
    if (!G.navigator || self !== G.navigator) {
      throw brandError("Navigator", member);
    }
  }
  if (isPage && typeof G.Navigator === "function") {
    var navProto = G.Navigator.prototype;
    defGetter(navProto, "devicePosture", function () {
      navBrand(this, "devicePosture");
      return D.devicePostureInstance;
    });
    defGetter(navProto, "ink", function () {
      navBrand(this, "ink");
      return D.inkInstance;
    });
    defMethod(navProto, "queryHandwritingRecognizer",
      function (constraint) {
        navBrand(this, "queryHandwritingRecognizer");
        return D.queryHandwritingRecognizer(
          constraint);
      }, 1);
    defMethod(navProto, "createHandwritingRecognizer",
      function (constraint) {
        navBrand(this, "createHandwritingRecognizer");
        return D.createHandwritingRecognizer(
          constraint);
      }, 1);
    ["devicePosture", "ink",
     "queryHandwritingRecognizer",
     "createHandwritingRecognizer"].forEach(
      function (name) {
        try { delete G.navigator[name]; }
        catch (e) { /* locked */ }
      });
  }

  // ---------- worker / SW shaping + reset ----------
  // Window-only: popover/dialog/invoker surface,
  // Toggle/Command events, ViewTransition,
  // DevicePosture, Ink, handwriting. Kept in workers:
  // FileSystemObserver (+ change record),
  // structuredClone. SharedArrayBuffer/Atomics stay
  // hidden while !crossOriginIsolated (Stage 1C).
  // SW drops FileSystemObserver too.
  var WINDOW_ONLY = ["ToggleEvent", "CommandEvent",
    "ViewTransition", "DevicePosture", "Ink",
    "InkPresenter", "HandwritingRecognizer",
    "HandwritingDrawing", "HandwritingStroke",
    "HandwritingRecognizerQueryResult"];
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    if (mode === "sw") {
      deleteGlobals(["FileSystemObserver",
        "FileSystemChangeRecord"]);
    }
    if (G.navigator) {
      ["devicePosture", "ink",
       "queryHandwritingRecognizer",
       "createHandwritingRecognizer"].forEach(
        function (name) {
          try { delete G.navigator[name]; }
          catch (e) { /* locked */ }
        });
    }
  }
  Object.defineProperty(G,
    "__plutoPopoverFsobsApplyWorker", {
      value: applyWorkerShape, writable: true,
      configurable: true
    });
  if (!isPage) applyWorkerShape(realmKind);
  Object.defineProperty(G,
    "__plutoResetPopoverFsobs", {
      value: function () {
        D.popovers.slice().forEach(function (el) {
          var slot = D.popState.get(el);
          if (slot) hideDisplay(el, slot);
          D.popState.delete(el);
        });
        D.popovers.length = 0;
        D.modals.length = 0;
        D.observers.forEach(function (slot) {
          slot.observations = [];
          slot.pending = [];
        });
        D.observers.length = 0;
        D.waiters.forEach(function (w) {
          if (w.timer) G.clearTimeout(w.timer);
          w.resolve("timed-out");
        });
        D.waiters.length = 0;
        if (D.interestTimer) {
          G.clearTimeout(D.interestTimer);
          D.interestTimer = null;
        }
        D.vt = null;
      },
      writable: true, configurable: true
    });
  void bytesOf;
})();

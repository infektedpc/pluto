// Long-tail family (round R17, Erin 2026-12-18
// "continue to do rounds and rounds of js api's";
// ranking + audit in tok-js/docs/WEB-API-NEXT.md rows
// 88-100: TrustedTypes/Sanitizer 88, ReportingObserver
// + performance-entry tail 89, WebTransport 90,
// Scheduler/LockManager 91, IdleDetector/EyeDropper 92,
// Close/Progress/Submit events 94, FileReaderSync 95,
// Intl depth 97, WebOTP/Digital Credentials 99,
// WebGPU 100, plus DocumentPictureInPicture and
// ViewTransition).
//
// ONE implementation, run verbatim in both engines
// (house family precedent): QuickJS installs it after
// file_payment_family.js in every realm
// (bindings/api178.rs); tok-js evals it as prelude
// parts 29/30/31 (build.rs splits at the markers
// below), and the tok worker overlay re-invokes
// __plutoTailApplyWorker. BYTECODE BUDGET (R16 lesson:
// one duplicated-helper family exhausted tok CAP_CODE
// and broke react_proof): helpers are imported from
// R12 __plutoFamilyHelpers + R16 __plutoTailHelpers,
// interfaces are table-driven, and the file is split
// into three prelude programs from the start.
//
// Probe first (2026-12-18, both engines): every R17
// name was undefined except scheduler/locks/scheduling
// (plain objects, no Scheduler/LockManager shape;
// LockManager/Lock ctor names "" in QuickJS),
// TaskController/TaskPriorityChangeEvent (own-property
// shape, no TaskSignal), and the older event ctors
// (HashChange/PopState/PageTransition/Storage/
// BeforeUnload/SecurityPolicyViolation present with
// own-property fields). Intl existed in both engines
// but diverged: QuickJS had a real en-US surface,
// tok-js a stub (no formatToParts/Locale, wrong
// RelativeTime/List/Segmenter/DisplayNames output,
// ungrouped currency). PerformanceObserver supported
// only mark/measure/navigation/resource and no entry
// subclass beyond mark/measure/resource/navigation
// existed. setHTML/startViewTransition/navigator.gpu
// were absent.
//
// What is real: Trusted Types policies mint branded
// TrustedHTML/Script/ScriptURL and enforce rule
// presence; Sanitizer/setHTML really strip script-
// capable markup (elements, on* attributes, unsafe
// URLs) through the live DOM; scheduler postTask/yield
// run with priority queues, delay, abort and
// TaskController priority changes; Web Locks queue
// exclusive/shared really within the realm;
// ReportingObserver registers/takeRecords (no report
// source exists, so no report is ever fabricated);
// performance-entry tail interfaces exist with spec
// fields but supportedEntryTypes stays honest
// (mark/measure/navigation/resource — Pluto produces
// no paint/LCP/layout-shift/longtask entries yet);
// event ctors validate init; FileReaderSync really
// reads Blob bytes synchronously in workers; Intl is
// one shared en-US implementation (other locales
// resolve and format with en-US rules, stated);
// startViewTransition runs the update callback and
// settles ready/finished (no visual transition).
// (Stage 1C supersedes the IdleDetector/EyeDropper/
// DocumentPictureInPicture/WebGPU presence described
// in the probe notes above: all hidden, see HONESTY
// RULE; Intl supportedLocalesOf/resolvedOptions now
// report en-US only, matching the formatting.)
//
// HONESTY RULE: no QUIC host (WebTransport ready/closed
// reject, streams never connect), no OTP/digital-
// credential host. Stage 1C: IdleDetector, EyeDropper,
// DocumentPictureInPicture (+ documentPictureInPicture)
// and WebGPU (navigator.gpu + GPU*) are NOT exposed at
// all — presence alone sent sites down paths that
// always denied/rejected/resolved-null instead of their
// fallback. Implementations stay internal for host
// wiring. Intl is honestly en-US only (see below).
// Nothing fakes a grant, a connection, or an adapter.
(function () {
  "use strict";
  var G = globalThis;
  var realmKind = typeof G.__pluto_realm === "string"
    ? G.__pluto_realm : "page";
  var isPage = realmKind === "page";
  var H = G.__plutoFamilyHelpers;
  var T = G.__plutoTailHelpers;
  var defGlobal = H.defGlobal, setTag = H.setTag;
  var finishCtor = H.finishCtor;
  var illegalCtor = H.illegalCtor;
  var defGetter = H.defGetter;
  var defAccessor = H.defAccessor;
  var defMethod = H.defMethod, defConst = H.defConst;
  var domError = H.domError, domString = H.domString;
  var requireNew = H.requireNew;
  var brandError = H.brandError;
  var fixHasInstance = H.fixHasInstance;
  var chainCtor = H.chainCtor, queueTask = H.queueTask;
  var fireEvent = H.fireEvent;
  var defEventMethods = H.defEventMethods;
  var defHandler = H.defHandler, newSlot = H.newSlot;
  var slotGetter = H.slotGetter;
  var EventTargetProto = H.EventTargetProto;
  var fieldInterface = T.fieldInterface;
  var eventCtor = T.eventCtor, bytesOf = T.bytesOf;
  var isBlob = T.isBlob;

  function deleteGlobals(names) {
    names.forEach(function (name) {
      try { delete G[name]; } catch (e) { /* locked */ }
    });
  }
  function str(v) { return domString(v); }
  function bool(v) { return !!v; }
  function num(v) { return Number(v); }
  function ulong(v) {
    var n = Number(v);
    if (!isFinite(n)) return 0;
    n = Math.trunc(n) % 4294967296;
    return n < 0 ? n + 4294967296 : n;
  }
  function any(v) { return v; }
  function nullableStr(v) {
    return v === null || v === undefined
      ? null : domString(v);
  }
  function enumOf(value, allowed, iface, member) {
    var v = domString(value);
    if (allowed.indexOf(v) < 0) {
      throw new TypeError(iface + "." + member +
        ": '" + v + "' is not a valid enum value");
    }
    return v;
  }
  // Legal-ctor interface with slot fields + methods
  // added by the caller. init(slot, args, self).
  function legalInterface(name, fields, length, opts) {
    opts = opts || {};
    var proto = Object.create(opts.parentProto ||
      Object.prototype);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, name);
    (fields || []).forEach(function (field) {
      defGetter(proto, field, function () {
        return slotFn(this, field)[field];
      });
    });
    var ctor = function () {
      requireNew(this, ctor, name);
      var slot = newSlot({});
      slots.set(this, slot);
      if (opts.init) {
        opts.init(slot, arguments, this);
      }
      return this;
    };
    finishCtor(ctor, name, length, proto);
    if (opts.parentCtor) chainCtor(ctor, opts.parentCtor);
    else fixHasInstance(ctor);
    if (opts.eventTarget) {
      // EventTarget chain + own listener plumbing.
      try {
        Object.setPrototypeOf(proto, EventTargetProto);
      } catch (e) { /* locked */ }
      if (typeof G.EventTarget === "function") {
        chainCtor(ctor, G.EventTarget);
      }
      defEventMethods(proto, name, slotFn);
    }
    if (!opts.noGlobal) defGlobal(name, ctor);
    return { proto: proto, ctor: ctor, slots: slots,
      slot: slotFn,
      make: function (values) {
        var obj = Object.create(proto);
        slots.set(obj, newSlot(values || {}));
        return obj;
      } };
  }
  function navProto() {
    try {
      return G.navigator
        ? Object.getPrototypeOf(G.navigator) : null;
    } catch (e) { return null; }
  }
  function defNavGetter(prop, value) {
    // Instance getter on Navigator/WorkerNavigator
    // prototype (brand: any navigator-shaped receiver
    // gets the realm singleton, matching R12 identity
    // getters); own data property deleted first.
    var proto = navProto();
    try { delete G.navigator[prop]; } catch (e) {}
    if (proto && proto !== Object.prototype) {
      defGetter(proto, prop, function () {
        return value;
      });
    } else if (G.navigator) {
      Object.defineProperty(G.navigator, prop, {
        get: function () { return value; },
        enumerable: true, configurable: true
      });
    }
  }
  var tailState = { policies: {}, policyNames: [],
    reporting: [], idle: [], locksReset: null,
    schedulerReset: null, windowOnly: [] };

  // ---------- Trusted Types ----------
  function trustedKind(name) {
    var iface = fieldInterface(name, [], null, null,
      false);
    defMethod(iface.proto, "toString", function () {
      return iface.slot(this, "toString").value;
    }, 0);
    defMethod(iface.proto, "toJSON", function () {
      return iface.slot(this, "toJSON").value;
    }, 0);
    return iface;
  }
  var TrustedHTMLI = trustedKind("TrustedHTML");
  var TrustedScriptI = trustedKind("TrustedScript");
  var TrustedScriptURLI =
    trustedKind("TrustedScriptURL");
  var policyI = fieldInterface("TrustedTypePolicy",
    ["name"], null, null, false);
  [["createHTML", TrustedHTMLI],
   ["createScript", TrustedScriptI],
   ["createScriptURL", TrustedScriptURLI]
  ].forEach(function (pair) {
    defMethod(policyI.proto, pair[0],
      function (input) {
        var slot = policyI.slot(this, pair[0]);
        var rule = slot.rules[pair[0]];
        if (typeof rule !== "function") {
          throw new TypeError("TrustedTypePolicy." +
            pair[0] + ": policy '" + slot.name +
            "' has no " + pair[0] + " rule");
        }
        var args = [domString(input)];
        for (var i = 1; i < arguments.length; i++) {
          args.push(arguments[i]);
        }
        var result = rule.apply(null, args);
        if (result === null || result === undefined) {
          throw new TypeError("TrustedTypePolicy." +
            pair[0] + ": rule returned " + result);
        }
        return pair[1].make({ value: String(result) });
      }, 1);
  });
  var factoryI = fieldInterface(
    "TrustedTypePolicyFactory", [], null, null, false);
  var trustedTypesInstance = factoryI.make({});
  defMethod(factoryI.proto, "createPolicy",
    function (name, rules) {
      factoryI.slot(this, "createPolicy");
      if (arguments.length < 1) {
        throw new TypeError(
          "TrustedTypePolicyFactory.createPolicy: " +
          "1 argument required");
      }
      var policyName = domString(name);
      if (!policyName) {
        throw new TypeError(
          "TrustedTypePolicyFactory.createPolicy: " +
          "policy name must not be empty");
      }
      if (tailState.policies[policyName]) {
        throw new TypeError(
          "TrustedTypePolicyFactory.createPolicy: " +
          "policy with name '" + policyName +
          "' already exists");
      }
      var r = (rules && typeof rules === "object")
        ? rules : {};
      ["createHTML", "createScript",
       "createScriptURL"].forEach(function (key) {
        if (r[key] !== undefined &&
            typeof r[key] !== "function") {
          throw new TypeError(
            "TrustedTypePolicyFactory.createPolicy: " +
            key + " is not a function");
        }
      });
      var policy = policyI.make({ name: policyName,
        rules: { createHTML: r.createHTML,
          createScript: r.createScript,
          createScriptURL: r.createScriptURL } });
      tailState.policies[policyName] = policy;
      tailState.policyNames.push(policyName);
      return policy;
    }, 1);
  defGetter(factoryI.proto, "defaultPolicy",
    function () {
      factoryI.slot(this, "defaultPolicy");
      return tailState.policies["default"] || null;
    });
  defGetter(factoryI.proto, "emptyHTML", function () {
    factoryI.slot(this, "emptyHTML");
    if (!tailState.emptyHTML) {
      tailState.emptyHTML =
        TrustedHTMLI.make({ value: "" });
    }
    return tailState.emptyHTML;
  });
  defGetter(factoryI.proto, "emptyScript",
    function () {
      factoryI.slot(this, "emptyScript");
      if (!tailState.emptyScript) {
        tailState.emptyScript =
          TrustedScriptI.make({ value: "" });
      }
      return tailState.emptyScript;
    });
  var ATTR_TYPES = {
    "iframe:srcdoc": "TrustedHTML",
    "script:src": "TrustedScriptURL",
    "script:text": "TrustedScript",
    "object:codebase": "TrustedScriptURL",
    "embed:src": "TrustedScriptURL",
    "a:href": null, "area:href": null,
    "form:action": null, "button:formaction": null,
    "input:formaction": null, "blockquote:cite": null
  };
  defMethod(factoryI.proto, "getAttributeType",
    function (tagName, attribute, elementNs, attrNs) {
      factoryI.slot(this, "getAttributeType");
      void elementNs; void attrNs;
      var key = domString(tagName).toLowerCase() +
        ":" + domString(attribute).toLowerCase();
      return key in ATTR_TYPES ? ATTR_TYPES[key] : null;
    }, 2);
  var PROP_TYPES = {
    "element:innerhtml": "TrustedHTML",
    "element:outerhtml": "TrustedHTML",
    "shadowroot:innerhtml": "TrustedHTML",
    "script:src": "TrustedScriptURL",
    "script:text": "TrustedScript",
    "script:innertext": "TrustedScript",
    "script:textcontent": "TrustedScript",
    "iframe:srcdoc": "TrustedHTML",
    "document:domain": null
  };
  defMethod(factoryI.proto, "getPropertyType",
    function (tagName, property, elementNs) {
      factoryI.slot(this, "getPropertyType");
      void elementNs;
      var key = domString(tagName).toLowerCase() +
        ":" + domString(property).toLowerCase();
      if (key in PROP_TYPES) return PROP_TYPES[key];
      var bare = "element:" +
        domString(property).toLowerCase();
      return bare in PROP_TYPES ? PROP_TYPES[bare]
        : null;
    }, 2);
  [["isHTML", TrustedHTMLI],
   ["isScript", TrustedScriptI],
   ["isScriptURL", TrustedScriptURLI]
  ].forEach(function (pair) {
    defMethod(factoryI.proto, pair[0], function (v) {
      factoryI.slot(this, pair[0]);
      return !!v && typeof v === "object" &&
        pair[1].slots.has(v);
    }, 1);
  });
  defGlobal("trustedTypes", trustedTypesInstance);
  function trustedString(value) {
    if (value && typeof value === "object" &&
        (TrustedHTMLI.slots.has(value) ||
         TrustedScriptI.slots.has(value) ||
         TrustedScriptURLI.slots.has(value))) {
      return value.toString();
    }
    return domString(value);
  }

  // ---------- Sanitizer ----------
  var SANITIZE_DROP = { script: 1, iframe: 1,
    object: 1, embed: 1, base: 1, link: 1, meta: 1,
    title: 1, frame: 1, frameset: 1, applet: 1,
    form: 0, math: 1, svg: 0, template: 0,
    noscript: 1, noframes: 1, xmp: 1, listing: 1,
    plaintext: 1, style: 1 };
  function sanitizeNode(node, config) {
    // Walk a parsed fragment/element in place.
    var children = [];
    var list = node.childNodes;
    if (!list) return;
    for (var i = 0; i < list.length; i++) {
      children.push(list[i]);
    }
    children.forEach(function (child) {
      if (child.nodeType === 8) { // comment
        if (config.comments === false &&
            child.parentNode) {
          child.parentNode.removeChild(child);
        }
        return;
      }
      if (child.nodeType !== 1) return;
      var tag = String(child.tagName || "")
        .toLowerCase();
      var allowed = config.elements
        ? config.elements.indexOf(tag) >= 0
        : !SANITIZE_DROP[tag];
      if (config.removeElements &&
          config.removeElements.indexOf(tag) >= 0) {
        allowed = false;
      }
      if (!allowed) {
        if (child.parentNode) {
          child.parentNode.removeChild(child);
        }
        return;
      }
      if (child.attributes) {
        var drop = [];
        for (var a = 0; a < child.attributes.length;
             a++) {
          var attr = child.attributes[a];
          var an = String(attr.name).toLowerCase();
          var av = String(attr.value || "");
          if (an.indexOf("on") === 0 ||
              an === "srcdoc" || an === "formaction" ||
              an === "xlink:href" ||
              (config.attributes &&
               config.attributes.indexOf(an) < 0) ||
              (config.removeAttributes &&
               config.removeAttributes.indexOf(an) >= 0) ||
              ((an === "href" || an === "src" ||
                an === "action" || an === "cite" ||
                an === "background" || an === "poster") &&
               /^\s*(javascript|vbscript|data\s*:\s*text\/html)/i
                 .test(av))) {
            drop.push(attr.name);
          }
        }
        drop.forEach(function (name) {
          try { child.removeAttribute(name); }
          catch (e) { /* locked */ }
        });
      }
      sanitizeNode(child, config);
    });
  }
  function parseFragment(html) {
    var doc = G.document;
    var host = doc.createElement("div");
    host.innerHTML = html;
    var frag = doc.createDocumentFragment();
    while (host.firstChild) {
      frag.appendChild(host.firstChild);
    }
    return frag;
  }
  function normalizeSanitizerConfig(config) {
    if (config === undefined || config === null) {
      return {};
    }
    if (typeof config !== "object") {
      throw new TypeError(
        "Sanitizer: config is not an object");
    }
    var out = {};
    ["elements", "removeElements", "attributes",
     "removeAttributes"].forEach(function (key) {
      if (config[key] !== undefined) {
        if (!config[key] ||
            typeof config[key].length !== "number") {
          throw new TypeError("Sanitizer: " + key +
            " is not a sequence");
        }
        out[key] = [];
        for (var i = 0; i < config[key].length; i++) {
          out[key].push(
            domString(config[key][i]).toLowerCase());
        }
      }
    });
    if (config.comments !== undefined) {
      out.comments = !!config.comments;
    }
    if (config.dataAttributes !== undefined) {
      out.dataAttributes = !!config.dataAttributes;
    }
    return out;
  }
  var sanitizerI = legalInterface("Sanitizer", [], 0, {
    init: function (slot, args) {
      slot.config =
        normalizeSanitizerConfig(args[0]);
    } });
  defMethod(sanitizerI.proto, "sanitize",
    function (input) {
      var slot = sanitizerI.slot(this, "sanitize");
      if (!input || typeof input !== "object" ||
          !input.childNodes) {
        throw new TypeError("Sanitizer.sanitize: " +
          "parameter 1 is not a Document or " +
          "DocumentFragment");
      }
      var frag = G.document.createDocumentFragment();
      var clone = input.cloneNode
        ? input.cloneNode(true) : input;
      var kids = [];
      var src = clone.body || clone;
      for (var i = 0; i < src.childNodes.length; i++) {
        kids.push(src.childNodes[i]);
      }
      kids.forEach(function (kid) {
        frag.appendChild(kid);
      });
      sanitizeNode(frag, slot.config);
      return frag;
    }, 1);
  defMethod(sanitizerI.proto, "sanitizeFor",
    function (element, input) {
      var slot = sanitizerI.slot(this, "sanitizeFor");
      var tag = domString(element).toLowerCase();
      var el = G.document.createElement(tag);
      el.innerHTML = trustedString(input);
      sanitizeNode(el, slot.config);
      return el;
    }, 2);
  defMethod(sanitizerI.proto, "getConfiguration",
    function () {
      var slot = sanitizerI.slot(this,
        "getConfiguration");
      var out = {};
      Object.keys(slot.config).forEach(function (k) {
        out[k] = Array.isArray(slot.config[k])
          ? slot.config[k].slice() : slot.config[k];
      });
      return out;
    }, 0);
  function sanitizerFromOptions(options) {
    if (options && typeof options === "object" &&
        options.sanitizer !== undefined) {
      var s = options.sanitizer;
      if (s && typeof s === "object" &&
          sanitizerI.slots.has(s)) {
        return sanitizerI.slots.get(s).config;
      }
      return normalizeSanitizerConfig(s);
    }
    return {};
  }
  if (isPage && typeof G.Element === "function") {
    defMethod(G.Element.prototype, "setHTML",
      function (input, options) {
        var frag = parseFragment(trustedString(input));
        sanitizeNode(frag,
          sanitizerFromOptions(options));
        this.textContent = "";
        this.appendChild(frag);
        return undefined;
      }, 1);
    defMethod(G.Element.prototype, "setHTMLUnsafe",
      function (input) {
        this.innerHTML = trustedString(input);
        return undefined;
      }, 1);
    if (typeof G.Document === "function") {
      defMethod(G.Document, "parseHTML",
        function (input, options) {
          var doc = G.document.implementation
            .createHTMLDocument("");
          var frag = parseFragment(
            trustedString(input));
          sanitizeNode(frag,
            sanitizerFromOptions(options));
          doc.body.textContent = "";
          doc.body.appendChild(frag);
          return doc;
        }, 1);
      defMethod(G.Document, "parseHTMLUnsafe",
        function (input) {
          var doc = G.document.implementation
            .createHTMLDocument("");
          doc.documentElement.innerHTML =
            trustedString(input);
          return doc;
        }, 1);
    }
  }

  // ---------- Reporting ----------
  var reportBodyI = fieldInterface("ReportBody", [],
    null, null, false);
  defMethod(reportBodyI.proto, "toJSON", function () {
    var slot = reportBodyI.slot(this, "toJSON");
    var out = {};
    Object.keys(slot).forEach(function (k) {
      if (k !== "listeners" && k !== "handlers") {
        out[k] = slot[k];
      }
    });
    return out;
  }, 0);
  function reportBodyKind(name, fields) {
    var iface = fieldInterface(name, fields,
      reportBodyI.proto, reportBodyI.ctor, false);
    defMethod(iface.proto, "toJSON", function () {
      var slot = iface.slot(this, "toJSON");
      var out = {};
      fields.forEach(function (f) { out[f] = slot[f]; });
      return out;
    }, 0);
    return iface;
  }
  reportBodyKind("DeprecationReportBody",
    ["id", "anticipatedRemoval", "message",
     "sourceFile", "lineNumber", "columnNumber"]);
  reportBodyKind("InterventionReportBody",
    ["id", "message", "sourceFile", "lineNumber",
     "columnNumber"]);
  reportBodyKind("CrashReportBody",
    ["reason", "crashId"]);
  var reportI = fieldInterface("Report",
    ["type", "url", "body"], null, null, false);
  defMethod(reportI.proto, "toJSON", function () {
    var slot = reportI.slot(this, "toJSON");
    return { type: slot.type, url: slot.url,
      body: slot.body && slot.body.toJSON
        ? slot.body.toJSON() : null };
  }, 0);
  var REPORT_TYPES = ["deprecation", "intervention",
    "crash"];
  var reportingI = legalInterface(
    "ReportingObserver", [], 1, {
      init: function (slot, args, self) {
        if (typeof args[0] !== "function") {
          throw new TypeError(
            "ReportingObserver: callback is not " +
            "a function");
        }
        slot.callback = args[0];
        slot.types = null;
        slot.buffered = false;
        slot.queue = [];
        slot.observing = false;
        var opts = (args[1] &&
          typeof args[1] === "object") ? args[1] : {};
        if (opts.types !== undefined) {
          slot.types = [];
          for (var i = 0; i < opts.types.length; i++) {
            var t = domString(opts.types[i]);
            if (REPORT_TYPES.indexOf(t) >= 0) {
              slot.types.push(t);
            }
          }
        }
        slot.buffered = !!opts.buffered;
        tailState.reporting.push(self);
      } });
  defMethod(reportingI.proto, "observe",
    function () {
      reportingI.slot(this, "observe").observing =
        true;
      return undefined;
    }, 0);
  defMethod(reportingI.proto, "disconnect",
    function () {
      var slot = reportingI.slot(this, "disconnect");
      slot.observing = false;
      slot.queue = [];
      return undefined;
    }, 0);
  defMethod(reportingI.proto, "takeRecords",
    function () {
      var slot = reportingI.slot(this, "takeRecords");
      var out = slot.queue;
      slot.queue = [];
      return out;
    }, 0);

  // ---------- Performance entry tail ----------
  // Interfaces exist; supportedEntryTypes is NOT
  // extended — Pluto produces none of these entries.
  var ENTRY_BASE = ["name", "entryType", "startTime",
    "duration"];
  function perfEntryKind(name, extra) {
    var fields = ENTRY_BASE.concat(extra || []);
    var parent = typeof G.PerformanceEntry ===
      "function" ? G.PerformanceEntry : null;
    var iface = fieldInterface(name, fields,
      parent ? parent.prototype : null, parent, false);
    defMethod(iface.proto, "toJSON", function () {
      var slot = iface.slot(this, "toJSON");
      var out = {};
      fields.forEach(function (f) { out[f] = slot[f]; });
      return out;
    }, 0);
    return iface;
  }
  perfEntryKind("PerformancePaintTiming", []);
  perfEntryKind("LargestContentfulPaint",
    ["renderTime", "loadTime", "size", "id", "url",
     "element"]);
  perfEntryKind("LayoutShift",
    ["value", "hadRecentInput", "lastInputTime",
     "sources"]);
  perfEntryKind("PerformanceEventTiming",
    ["processingStart", "processingEnd", "cancelable",
     "target", "interactionId"]);
  perfEntryKind("PerformanceLongTaskTiming",
    ["attribution"]);
  perfEntryKind("TaskAttributionTiming",
    ["containerType", "containerSrc", "containerId",
     "containerName"]);
  perfEntryKind("PerformanceElementTiming",
    ["renderTime", "loadTime", "id", "identifier",
     "naturalWidth", "naturalHeight", "element", "url",
     "intersectionRect"]);
  perfEntryKind("PerformanceServerTiming",
    ["description"]);
  var perfTimingI = fieldInterface(
    "PerformanceTiming",
    ["navigationStart", "unloadEventStart",
     "unloadEventEnd", "redirectStart", "redirectEnd",
     "fetchStart", "domainLookupStart",
     "domainLookupEnd", "connectStart", "connectEnd",
     "secureConnectionStart", "requestStart",
     "responseStart", "responseEnd", "domLoading",
     "domInteractive", "domContentLoadedEventStart",
     "domContentLoadedEventEnd", "domComplete",
     "loadEventStart", "loadEventEnd"],
    null, null, false);
  defMethod(perfTimingI.proto, "toJSON", function () {
    var slot = perfTimingI.slot(this, "toJSON");
    var out = {};
    Object.keys(slot).forEach(function (k) {
      if (k !== "listeners" && k !== "handlers") {
        out[k] = slot[k];
      }
    });
    return out;
  }, 0);
  var perfNavI = fieldInterface(
    "PerformanceNavigation", ["type", "redirectCount"],
    null, null, false);
  ["TYPE_NAVIGATE", "TYPE_RELOAD",
   "TYPE_BACK_FORWARD", "TYPE_RESERVED"]
    .forEach(function (name, i) {
      defConst(perfNavI.ctor, name, i);
      defConst(perfNavI.proto, name, i);
    });
  var perfMemoryI = fieldInterface(
    "PerformanceMemory",
    ["usedJSHeapSize", "totalJSHeapSize",
     "jsHeapSizeLimit"], null, null, false);
  if (isPage && G.performance &&
      typeof G.performance === "object") {
    var timingValues = {};
    ["navigationStart", "unloadEventStart",
     "unloadEventEnd", "redirectStart", "redirectEnd",
     "fetchStart", "domainLookupStart",
     "domainLookupEnd", "connectStart", "connectEnd",
     "secureConnectionStart", "requestStart",
     "responseStart", "responseEnd", "domLoading",
     "domInteractive", "domContentLoadedEventStart",
     "domContentLoadedEventEnd", "domComplete",
     "loadEventStart", "loadEventEnd"]
      .forEach(function (k) { timingValues[k] = 0; });
    try {
      timingValues.navigationStart =
        Math.floor(G.performance.timeOrigin || 0);
    } catch (e) { /* no timeOrigin */ }
    var timingInstance = perfTimingI.make(timingValues);
    var navInstance = perfNavI.make(
      { type: 0, redirectCount: 0 });
    var perfProto = Object.getPrototypeOf(
      G.performance);
    if (perfProto && perfProto !== Object.prototype) {
      defGetter(perfProto, "timing", function () {
        return timingInstance;
      });
      defGetter(perfProto, "navigation", function () {
        return navInstance;
      });
      // performance.memory deliberately absent: heap
      // sizes are not measured; a zeroed object would
      // fake a measurement. Interface shape only.
    }
  }
  void perfMemoryI;
  // === TAIL SPLIT 1 (build.rs splits here) ===

  // ---------- WebTransport (no QUIC host) ----------
  var wtErrorI = legalInterface("WebTransportError",
    ["source", "streamErrorCode"], 0, {
      init: function (slot, args, self) {
        var opts = (args[0] &&
          typeof args[0] === "object") ? args[0] : {};
        slot.source = opts.source !== undefined
          ? enumOf(opts.source, ["stream", "session"],
              "WebTransportError", "source")
          : "session";
        slot.streamErrorCode =
          opts.streamErrorCode !== undefined
            ? (opts.streamErrorCode === null ? null
              : ulong(opts.streamErrorCode))
            : null;
        try {
          Object.defineProperty(self, "name", {
            value: "WebTransportError",
            configurable: true, enumerable: true });
          Object.defineProperty(self, "message", {
            value: opts.message !== undefined
              ? domString(opts.message)
              : "WebTransport session failed: no " +
                "QUIC host in Pluto",
            configurable: true, enumerable: true });
        } catch (e) { /* locked */ }
      } });
  function wtStreamKind(name, fields, parentName) {
    var parent = typeof G[parentName] === "function"
      ? G[parentName] : null;
    return fieldInterface(name, fields || [],
      parent ? parent.prototype : null, parent, false);
  }
  var wtDatagramI = wtStreamKind(
    "WebTransportDatagramDuplexStream",
    ["readable", "writable", "maxDatagramSize",
     "incomingMaxAge", "outgoingMaxAge",
     "incomingHighWaterMark",
     "outgoingHighWaterMark"], null);
  var wtBidiI = wtStreamKind(
    "WebTransportBidirectionalStream",
    ["readable", "writable"], null);
  wtStreamKind("WebTransportReceiveStream", [],
    "ReadableStream");
  wtStreamKind("WebTransportSendStream", [],
    "WritableStream");
  void wtBidiI;
  function erroredReadable(error) {
    if (typeof G.ReadableStream !== "function") {
      return null;
    }
    return new G.ReadableStream({
      start: function (controller) {
        try { controller.error(error); }
        catch (e) { /* closed */ }
      } });
  }
  var webTransportI = legalInterface("WebTransport",
    ["datagrams", "ready", "closed",
     "incomingBidirectionalStreams",
     "incomingUnidirectionalStreams", "congestionControl",
     "reliability", "supportsReliableOnly"], 1, {
      init: function (slot, args) {
        if (args.length < 1) {
          throw new TypeError(
            "WebTransport: 1 argument required");
        }
        var url = domString(args[0]);
        var parsed = null;
        try { parsed = new G.URL(url); }
        catch (e) {
          throw new TypeError("WebTransport: '" + url +
            "' is not a valid URL");
        }
        if (parsed.protocol !== "https:") {
          throw domError("SyntaxError",
            "WebTransport: URL scheme must be https");
        }
        var opts = (args[1] &&
          typeof args[1] === "object") ? args[1] : {};
        slot.url = parsed.href;
        slot.congestionControl =
          opts.congestionControl !== undefined
            ? enumOf(opts.congestionControl,
                ["default", "throughput", "low-latency"],
                "WebTransport", "congestionControl")
            : "default";
        slot.reliability = "pending";
        slot.supportsReliableOnly = false;
        slot.closedFlag = false;
        var failure = wtErrorI.make({
          source: "session", streamErrorCode: null });
        try {
          Object.defineProperty(failure, "name", {
            value: "WebTransportError",
            configurable: true, enumerable: true });
          Object.defineProperty(failure, "message", {
            value: "WebTransport session failed: " +
              "no QUIC host in Pluto",
            configurable: true, enumerable: true });
        } catch (e) { /* locked */ }
        slot.failure = failure;
        // ready/closed reject asynchronously; attach a
        // sink so an unobserved rejection is not fatal.
        slot.ready = Promise.reject(failure);
        slot.ready.catch(function () {});
        slot.closed = Promise.reject(failure);
        slot.closed.catch(function () {});
        slot.incomingBidirectionalStreams =
          erroredReadable(failure);
        slot.incomingUnidirectionalStreams =
          erroredReadable(failure);
        var writable = null;
        if (typeof G.WritableStream === "function") {
          writable = new G.WritableStream({
            write: function () {
              return Promise.reject(failure);
            } });
        }
        slot.datagrams = wtDatagramI.make({
          readable: erroredReadable(failure),
          writable: writable, maxDatagramSize: 0,
          incomingMaxAge: null, outgoingMaxAge: null,
          incomingHighWaterMark: 1,
          outgoingHighWaterMark: 1 });
      } });
  defMethod(webTransportI.proto, "close", function () {
    var slot = webTransportI.slot(this, "close");
    slot.closedFlag = true;
    return undefined;
  }, 0);
  ["createBidirectionalStream",
   "createUnidirectionalStream", "getStats"]
    .forEach(function (name) {
      defMethod(webTransportI.proto, name,
        function () {
          var slot = webTransportI.slot(this, name);
          return Promise.reject(slot.failure);
        }, 0);
    });
  defMethod(webTransportI.proto, "exportKeyingMaterial",
    function () {
      var slot = webTransportI.slot(this,
        "exportKeyingMaterial");
      return Promise.reject(slot.failure);
    }, 1);

  // ---------- Scheduler / TaskController ----------
  var PRIORITIES = ["user-blocking", "user-visible",
    "background"];
  function validPriority(value, iface) {
    return enumOf(value, PRIORITIES, iface, "priority");
  }
  var taskSignalI = fieldInterface("TaskSignal",
    ["priority"], typeof G.AbortSignal === "function"
      ? G.AbortSignal.prototype : null,
    typeof G.AbortSignal === "function"
      ? G.AbortSignal : null, false);
  defHandler(taskSignalI.proto, taskSignalI.slot,
    "onprioritychange");
  var taskPriorityEvent = eventCtor(
    "TaskPriorityChangeEvent", "Event",
    [["previousPriority",
      function (v) {
        return validPriority(v,
          "TaskPriorityChangeEvent");
      }, "user-visible"]], null);
  var taskControllerI = legalInterface(
    "TaskController", ["signal"], 0, {
      parentProto: typeof G.AbortController ===
        "function" ? G.AbortController.prototype : null,
      parentCtor: typeof G.AbortController ===
        "function" ? G.AbortController : null,
      init: function (slot, args) {
        var opts = (args[0] &&
          typeof args[0] === "object") ? args[0] : {};
        var priority = opts.priority !== undefined
          ? validPriority(opts.priority,
              "TaskController")
          : "user-visible";
        var inner = new G.AbortController();
        var signal = inner.signal;
        try {
          Object.setPrototypeOf(signal,
            taskSignalI.proto);
        } catch (e) { /* locked */ }
        taskSignalI.slots.set(signal, newSlot(
          { priority: priority }));
        slot.inner = inner;
        slot.signal = signal;
      } });
  defMethod(taskControllerI.proto, "abort",
    function (reason) {
      var slot = taskControllerI.slot(this, "abort");
      if (arguments.length > 0) {
        slot.inner.abort(reason);
      } else {
        slot.inner.abort();
      }
      return undefined;
    }, 0);
  defMethod(taskControllerI.proto, "setPriority",
    function (priority) {
      var slot = taskControllerI.slot(this,
        "setPriority");
      var next = validPriority(priority,
        "TaskController");
      var sigSlot = taskSignalI.slots.get(slot.signal);
      var previous = sigSlot.priority;
      if (next === previous) return undefined;
      sigSlot.priority = next;
      var ev = new taskPriorityEvent.ctor(
        "prioritychange",
        { previousPriority: previous });
      fireEvent(slot.signal, sigSlot, ev);
      return undefined;
    }, 1);
  var schedulerI = fieldInterface("Scheduler", [],
    null, null, false);
  var schedulerInstance = schedulerI.make({});
  var taskQueues = { "user-blocking": [],
    "user-visible": [], "background": [] };
  var taskScheduled = false;
  function runTask() {
    taskScheduled = false;
    for (var i = 0; i < PRIORITIES.length; i++) {
      var item = taskQueues[PRIORITIES[i]].shift();
      if (item) {
        if (item.signal && item.signal.aborted) {
          item.reject(item.signal.reason);
        } else {
          try { item.resolve(item.fn()); }
          catch (e) { item.reject(e); }
        }
        break;
      }
    }
    var pending = PRIORITIES.some(function (p) {
      return taskQueues[p].length > 0;
    });
    if (pending) scheduleTask();
  }
  function scheduleTask() {
    if (!taskScheduled) {
      taskScheduled = true;
      queueTask(runTask);
    }
  }
  function postTask(fn, options) {
    if (typeof fn !== "function") {
      throw new TypeError(
        "Scheduler.postTask: callback is not " +
        "a function");
    }
    var opts = (options &&
      typeof options === "object") ? options : {};
    var priority = opts.priority !== undefined
      ? validPriority(opts.priority, "Scheduler")
      : (opts.signal && taskSignalI.slots.has(
            opts.signal)
          ? taskSignalI.slots.get(opts.signal).priority
          : "user-visible");
    var delay = opts.delay !== undefined
      ? Math.max(0, Number(opts.delay) || 0) : 0;
    return new Promise(function (resolve, reject) {
      var item = { fn: fn, resolve: resolve,
        reject: reject, signal: opts.signal || null };
      function enqueue() {
        if (item.signal && item.signal.aborted) {
          reject(item.signal.reason);
          return;
        }
        taskQueues[priority].push(item);
        scheduleTask();
      }
      if (delay > 0 && typeof G.setTimeout ===
          "function") {
        G.setTimeout(enqueue, delay);
      } else {
        enqueue();
      }
    });
  }
  defMethod(schedulerI.proto, "postTask",
    function (fn, options) {
      schedulerI.slot(this, "postTask");
      return postTask(fn, options);
    }, 1);
  defMethod(schedulerI.proto, "yield",
    function (options) {
      schedulerI.slot(this, "yield");
      return postTask(function () {
        return undefined;
      }, options);
    }, 0);
  defGlobal("scheduler", schedulerInstance);
  tailState.schedulerReset = function () {
    PRIORITIES.forEach(function (p) {
      taskQueues[p] = [];
    });
  };
  var schedulingI = fieldInterface("Scheduling", [],
    null, null, false);
  var schedulingInstance = schedulingI.make({});
  defMethod(schedulingI.proto, "isInputPending",
    function (options) {
      schedulingI.slot(this, "isInputPending");
      if (options && typeof options === "object" &&
          options.includeContinuous !== undefined) {
        void !!options.includeContinuous;
      }
      // No input pipeline reaches JS; honestly false.
      return false;
    }, 0);
  tailState.schedulingInstance = schedulingInstance;
  if (G.navigator) {
    defNavGetter("scheduling", schedulingInstance);
  }

  // ---------- Web Locks (real same-realm) ----------
  var lockI = fieldInterface("Lock", ["name", "mode"],
    null, null, false);
  var lockManagerI = fieldInterface("LockManager", [],
    null, null, false);
  var lockManagerInstance = lockManagerI.make({});
  var heldLocks = {};   // name -> {mode, count}
  var lockQueues = {};  // name -> [waiters]
  function canGrant(name, mode) {
    var held = heldLocks[name];
    if (!held) return true;
    return mode === "shared" && held.mode === "shared";
  }
  function grantLock(name, mode) {
    var held = heldLocks[name];
    if (held) held.count++;
    else heldLocks[name] = { mode: mode, count: 1 };
  }
  function releaseLock(name) {
    var held = heldLocks[name];
    if (held) {
      held.count--;
      if (held.count <= 0) delete heldLocks[name];
    }
    var queue = lockQueues[name] || [];
    while (queue.length &&
           canGrant(name, queue[0].mode)) {
      var waiter = queue.shift();
      grantLock(name, waiter.mode);
      waiter.resolve();
      if (waiter.mode === "exclusive") break;
    }
  }
  defMethod(lockManagerI.proto, "request",
    function (name, optionsOrCallback, maybeCallback) {
      lockManagerI.slot(this, "request");
      if (arguments.length < 2) {
        throw new TypeError(
          "LockManager.request: 2 arguments required");
      }
      var lockName = domString(name);
      if (lockName.charAt(0) === "-") {
        return Promise.reject(domError(
          "NotSupportedError",
          "LockManager.request: lock names must " +
          "not start with '-'"));
      }
      var options = typeof optionsOrCallback ===
        "function" ? {} : (optionsOrCallback || {});
      var callback = typeof optionsOrCallback ===
        "function" ? optionsOrCallback : maybeCallback;
      if (typeof callback !== "function") {
        throw new TypeError(
          "LockManager.request: callback is not " +
          "a function");
      }
      var mode = options.mode !== undefined
        ? enumOf(options.mode,
            ["exclusive", "shared"],
            "LockManager", "mode")
        : "exclusive";
      if (options.steal && options.ifAvailable) {
        return Promise.reject(new TypeError(
          "LockManager.request: steal and " +
          "ifAvailable cannot both be set"));
      }
      if (options.signal &&
          (options.steal || options.ifAvailable)) {
        return Promise.reject(new TypeError(
          "LockManager.request: signal cannot be " +
          "combined with steal or ifAvailable"));
      }
      var signal = options.signal || null;
      function runWithLock() {
        var lock = lockI.make(
          { name: lockName, mode: mode });
        var result;
        try {
          result = callback(lock);
        } catch (e) {
          releaseLock(lockName);
          return Promise.reject(e);
        }
        return Promise.resolve(result).then(
          function (value) {
            releaseLock(lockName);
            return value;
          }, function (error) {
            releaseLock(lockName);
            throw error;
          });
      }
      if (signal && signal.aborted) {
        return Promise.reject(signal.reason);
      }
      var queued = (lockQueues[lockName] || []).length;
      if (canGrant(lockName, mode) && !queued) {
        grantLock(lockName, mode);
        return runWithLock();
      }
      if (options.ifAvailable) {
        try {
          return Promise.resolve(callback(null));
        } catch (e) {
          return Promise.reject(e);
        }
      }
      if (options.steal) {
        delete heldLocks[lockName];
        grantLock(lockName, mode);
        return runWithLock();
      }
      return new Promise(function (resolve, reject) {
        var waiter = { mode: mode,
          resolve: function () {
            runWithLock().then(resolve, reject);
          },
          reject: reject };
        if (!lockQueues[lockName]) {
          lockQueues[lockName] = [];
        }
        lockQueues[lockName].push(waiter);
        if (signal &&
            typeof signal.addEventListener ===
              "function") {
          signal.addEventListener("abort",
            function () {
              var queue = lockQueues[lockName] || [];
              var at = queue.indexOf(waiter);
              if (at >= 0) {
                queue.splice(at, 1);
                reject(signal.reason);
              }
            }, { once: true });
        }
      });
    }, 2);
  defMethod(lockManagerI.proto, "query",
    function () {
      lockManagerI.slot(this, "query");
      var held = [];
      Object.keys(heldLocks).forEach(function (name) {
        var entry = heldLocks[name];
        for (var i = 0; i < entry.count; i++) {
          held.push({ name: name, mode: entry.mode,
            clientId: "" });
        }
      });
      var pending = [];
      Object.keys(lockQueues).forEach(function (name) {
        lockQueues[name].forEach(function (waiter) {
          pending.push({ name: name,
            mode: waiter.mode, clientId: "" });
        });
      });
      return Promise.resolve(
        { held: held, pending: pending });
    }, 0);
  tailState.lockManagerInstance = lockManagerInstance;
  if (G.navigator) {
    defNavGetter("locks", lockManagerInstance);
  }
  tailState.locksReset = function () {
    heldLocks = {};
    lockQueues = {};
  };

  // ---------- Remaining event constructors ----------
  eventCtor("CloseEvent", "Event",
    [["wasClean", bool, false], ["code", ulong, 0],
     ["reason", str, ""]], null);
  eventCtor("ProgressEvent", "Event",
    [["lengthComputable", bool, false],
     ["loaded", num, 0], ["total", num, 0]], null);
  eventCtor("SubmitEvent", "Event",
    [["submitter", any, null]], null);
  eventCtor("FormDataEvent", "Event",
    [["formData", any, null]], null);
  eventCtor("BeforeUnloadEvent", "Event",
    [["returnValue", str, ""]], null);
  eventCtor("HashChangeEvent", "Event",
    [["oldURL", str, ""], ["newURL", str, ""]], null);
  eventCtor("PopStateEvent", "Event",
    [["state", any, null]], null);
  eventCtor("PageTransitionEvent", "Event",
    [["persisted", bool, false]], null);
  eventCtor("StorageEvent", "Event",
    [["key", nullableStr, null],
     ["oldValue", nullableStr, null],
     ["newValue", nullableStr, null],
     ["url", str, ""], ["storageArea", any, null]],
    null);
  eventCtor("SecurityPolicyViolationEvent", "Event",
    [["documentURI", str, ""], ["referrer", str, ""],
     ["blockedURI", str, ""],
     ["effectiveDirective", str, ""],
     ["originalPolicy", str, ""],
     ["sourceFile", str, ""],
     ["violatedDirective", str, ""],
     ["lineNumber", ulong, 0],
     ["columnNumber", ulong, 0],
     ["statusCode", ulong, 0],
     ["disposition",
      function (v) {
        return enumOf(v, ["enforce", "report"],
          "SecurityPolicyViolationEvent",
          "disposition");
      }, "enforce"],
     ["sample", str, ""]], null);

  // ---------- FileReaderSync (worker only) ----------
  function syncBlobBytes(blob, iface) {
    if (!isBlob(blob)) {
      throw new TypeError(iface +
        ": parameter 1 is not a Blob");
    }
    var hook = G.__plutoBodyBytes;
    if (typeof hook === "function") {
      var got = hook(blob);
      var bytes = got && got.bytes ? got.bytes : got;
      if (bytes && typeof bytes.length === "number") {
        return bytes instanceof Uint8Array ? bytes
          : new Uint8Array(bytes);
      }
    }
    throw domError("InvalidStateError",
      iface + ": blob bytes are not available " +
      "synchronously");
  }
  var fileReaderSyncI = legalInterface(
    "FileReaderSync", [], 0, { noGlobal: true });
  defMethod(fileReaderSyncI.proto, "readAsArrayBuffer",
    function (blob) {
      fileReaderSyncI.slot(this, "readAsArrayBuffer");
      var bytes = syncBlobBytes(blob,
        "FileReaderSync.readAsArrayBuffer");
      var copy = new Uint8Array(bytes.length);
      copy.set(bytes);
      return copy.buffer;
    }, 1);
  defMethod(fileReaderSyncI.proto, "readAsText",
    function (blob, encoding) {
      fileReaderSyncI.slot(this, "readAsText");
      var bytes = syncBlobBytes(blob,
        "FileReaderSync.readAsText");
      var label = encoding !== undefined
        ? domString(encoding) : "utf-8";
      return new G.TextDecoder(label).decode(bytes);
    }, 1);
  defMethod(fileReaderSyncI.proto, "readAsDataURL",
    function (blob) {
      fileReaderSyncI.slot(this, "readAsDataURL");
      var bytes = syncBlobBytes(blob,
        "FileReaderSync.readAsDataURL");
      var text = "";
      var chunk = 8192;
      for (var i = 0; i < bytes.length; i += chunk) {
        var part = bytes.subarray(i,
          Math.min(bytes.length, i + chunk));
        var s = "";
        for (var j = 0; j < part.length; j++) {
          s += String.fromCharCode(part[j]);
        }
        text += G.btoa(s);
      }
      return "data:" + (blob.type || "") +
        ";base64," + text;
    }, 1);
  defMethod(fileReaderSyncI.proto,
    "readAsBinaryString", function (blob) {
      fileReaderSyncI.slot(this, "readAsBinaryString");
      var bytes = syncBlobBytes(blob,
        "FileReaderSync.readAsBinaryString");
      var text = "";
      for (var i = 0; i < bytes.length; i++) {
        text += String.fromCharCode(bytes[i]);
      }
      return text;
    }, 1);
  tailState.fileReaderSyncCtor = fileReaderSyncI.ctor;
  if (!isPage && realmKind === "worker") {
    defGlobal("FileReaderSync", fileReaderSyncI.ctor);
  }

  // ---------- IdleDetector / EyeDropper ----------
  var idleI = legalInterface("IdleDetector",
    ["userState", "screenState"], 0, {
      noGlobal: true, // Stage 1C: hidden, no idle host
      eventTarget: true,
      init: function (slot, args, self) {
        slot.userState = null;
        slot.screenState = null;
        tailState.idle.push(self);
        void args;
      } });
  defHandler(idleI.proto, idleI.slot, "onchange");
  defMethod(idleI.ctor, "requestPermission",
    function () {
      // No idle host / permission UI: denied, and
      // start() fails the same way.
      return Promise.resolve("denied");
    }, 0);
  defMethod(idleI.proto, "start", function (options) {
    idleI.slot(this, "start");
    var opts = (options &&
      typeof options === "object") ? options : {};
    if (opts.threshold !== undefined &&
        Number(opts.threshold) < 60000) {
      return Promise.reject(new TypeError(
        "IdleDetector.start: threshold must be " +
        "at least 60000"));
    }
    if (opts.signal && opts.signal.aborted) {
      return Promise.reject(opts.signal.reason);
    }
    return Promise.reject(domError("NotAllowedError",
      "IdleDetector.start: idle detection " +
      "permission denied (no idle host in Pluto)"));
  }, 0);
  defMethod(idleI.proto, "stop", function () {
    idleI.slot(this, "stop");
    return undefined;
  }, 0);
  var eyeDropperI = legalInterface("EyeDropper", [],
    0, { noGlobal: true }); // Stage 1C: hidden
  defMethod(eyeDropperI.proto, "open",
    function (options) {
      eyeDropperI.slot(this, "open");
      var opts = (options &&
        typeof options === "object") ? options : {};
      if (opts.signal && opts.signal.aborted) {
        return Promise.reject(opts.signal.reason);
      }
      return Promise.reject(domError("NotAllowedError",
        "EyeDropper.open: no eye dropper host " +
        "in Pluto"));
    }, 0);

  // ---------- WebOTP / Digital Credentials ----------
  var credentialProto = typeof G.Credential ===
    "function" ? G.Credential.prototype : null;
  var credentialCtor = typeof G.Credential ===
    "function" ? G.Credential : null;
  fieldInterface("OTPCredential", ["code"],
    credentialProto, credentialCtor, false);
  fieldInterface("DigitalCredential",
    ["protocol", "data"], credentialProto,
    credentialCtor, false);
  fieldInterface("IdentityCredential",
    ["token", "isAutoSelected"], credentialProto,
    credentialCtor, false);
  if (typeof G.CredentialsContainer === "function") {
    var ccProto = G.CredentialsContainer.prototype;
    var nativeGet = ccProto.get;
    if (typeof nativeGet === "function" &&
        !nativeGet.__plutoTail) {
      var wrappedGet = function (options) {
        var opts = (options &&
          typeof options === "object") ? options : {};
        if (opts.otp !== undefined) {
          return Promise.reject(domError(
            "NotAllowedError",
            "CredentialsContainer.get: WebOTP is " +
            "not available (no SMS host in Pluto)"));
        }
        if (opts.digital !== undefined) {
          return Promise.reject(domError(
            "NotAllowedError",
            "CredentialsContainer.get: digital " +
            "credentials are not available (no " +
            "wallet host in Pluto)"));
        }
        if (opts.identity !== undefined) {
          return Promise.reject(domError(
            "NotAllowedError",
            "CredentialsContainer.get: federated " +
            "identity is not available (no identity " +
            "provider host in Pluto)"));
        }
        return nativeGet.apply(this, arguments);
      };
      wrappedGet.__plutoTail = true;
      try {
        Object.defineProperty(wrappedGet, "name",
          { value: "get" });
        Object.defineProperty(wrappedGet, "length",
          { value: 0 });
      } catch (e) { /* locked */ }
      Object.defineProperty(ccProto, "get", {
        value: wrappedGet, writable: true,
        enumerable: true, configurable: true });
    }
  }

  // ---------- WebGPU shape tail ----------
  var gpuI = fieldInterface("GPU", [], null, null,
    false);
  var gpuInstance = gpuI.make({});
  defMethod(gpuI.proto, "requestAdapter",
    function (options) {
      gpuI.slot(this, "requestAdapter");
      if (options && typeof options === "object" &&
          options.powerPreference !== undefined) {
        enumOf(options.powerPreference,
          ["low-power", "high-performance"], "GPU",
          "powerPreference");
      }
      // Honest absence: no GPU adapter host.
      return Promise.resolve(null);
    }, 0);
  defMethod(gpuI.proto, "getPreferredCanvasFormat",
    function () {
      gpuI.slot(this, "getPreferredCanvasFormat");
      return "bgra8unorm";
    }, 0);
  defGetter(gpuI.proto, "wgslLanguageFeatures",
    function () {
      gpuI.slot(this, "wgslLanguageFeatures");
      return Object.freeze([]);
    });
  tailState.gpuInstance = gpuInstance;
  // Stage 1C: navigator.gpu not exposed (no adapter
  // host; presence + requestAdapter()->null trapped
  // sites that would have fallen back to WebGL/canvas).
  if (G.navigator) {
    try { delete G.navigator.gpu; } catch (e) {}
    try {
      delete Object.getPrototypeOf(G.navigator).gpu;
    } catch (e) {}
  }
  ["GPUAdapter", "GPUDevice", "GPUBuffer",
   "GPUTexture", "GPUTextureView", "GPUSampler",
   "GPUBindGroup", "GPUBindGroupLayout",
   "GPUPipelineLayout", "GPUShaderModule",
   "GPUComputePipeline", "GPURenderPipeline",
   "GPUCommandEncoder", "GPUComputePassEncoder",
   "GPURenderPassEncoder", "GPURenderBundleEncoder",
   "GPURenderBundle", "GPUCommandBuffer", "GPUQueue",
   "GPUQuerySet", "GPUCanvasContext",
   "GPUCompilationInfo", "GPUCompilationMessage",
   "GPUError", "GPUValidationError",
   "GPUOutOfMemoryError", "GPUInternalError",
   "GPUPipelineError", "GPUSupportedFeatures",
   "GPUSupportedLimits", "GPUAdapterInfo"]
    .forEach(function (name) {
      var isDevice = name === "GPUDevice";
      fieldInterface(name, [],
        isDevice ? EventTargetProto : null,
        isDevice && typeof G.EventTarget === "function"
          ? G.EventTarget : null, isDevice);
    });
  eventCtor("GPUUncapturedErrorEvent", "Event",
    [["error", any, null]], null);
  // Stage 1C: GPU* interface names hidden with
  // navigator.gpu (implementations stay internal).
  deleteGlobals(tailState.gpuNames = ["GPU",
    "GPUAdapter", "GPUDevice",    "GPUBuffer", "GPUTexture", "GPUTextureView",
    "GPUSampler", "GPUBindGroup",
    "GPUBindGroupLayout", "GPUPipelineLayout",
    "GPUShaderModule", "GPUComputePipeline",
    "GPURenderPipeline", "GPUCommandEncoder",
    "GPUComputePassEncoder", "GPURenderPassEncoder",
    "GPURenderBundleEncoder", "GPURenderBundle",
    "GPUCommandBuffer", "GPUQueue", "GPUQuerySet",
    "GPUCanvasContext", "GPUCompilationInfo",
    "GPUCompilationMessage", "GPUError",
    "GPUValidationError", "GPUOutOfMemoryError",
    "GPUInternalError", "GPUPipelineError",
    "GPUSupportedFeatures", "GPUSupportedLimits",
    "GPUAdapterInfo",
    "GPUUncapturedErrorEvent"]);

  // ---------- DocumentPictureInPicture ----------
  var docPipI = fieldInterface(
    "DocumentPictureInPicture", ["window"], 
    EventTargetProto,
    typeof G.EventTarget === "function"
      ? G.EventTarget : null, true);
  defHandler(docPipI.proto, docPipI.slot, "onenter");
  var docPipInstance = docPipI.make({ window: null });
  defMethod(docPipI.proto, "requestWindow",
    function (options) {
      docPipI.slot(this, "requestWindow");
      void options;
      return Promise.reject(domError(
        "NotSupportedError",
        "DocumentPictureInPicture.requestWindow: " +
        "no picture-in-picture host in Pluto"));
    }, 0);
  // Stage 1C: DocumentPictureInPicture +
  // documentPictureInPicture hidden (no PiP host;
  // requestWindow always rejected). Internal instance
  // stays for host wiring.
  void docPipInstance;
  deleteGlobals(["DocumentPictureInPicture",
    "documentPictureInPicture"]);

  // ---------- ViewTransition ----------
  var viewTransitionI = fieldInterface(
    "ViewTransition",
    ["updateCallbackDone", "ready", "finished",
     "types"], null, null, false);
  defMethod(viewTransitionI.proto, "skipTransition",
    function () {
      var slot = viewTransitionI.slot(this,
        "skipTransition");
      slot.skipped = true;
      return undefined;
    }, 0);
  tailState.activeViewTransition = null;
  // Do not touch G.document at install: the QuickJS
  // document getter throws before a host is attached.
  if (isPage && typeof G.Document === "function") {
    defMethod(G.Document.prototype,
      "startViewTransition", function (callback) {
        var update = null;
        var types = [];
        if (typeof callback === "function") {
          update = callback;
        } else if (callback &&
            typeof callback === "object") {
          if (callback.update !== undefined &&
              typeof callback.update !== "function") {
            throw new TypeError(
              "Document.startViewTransition: update " +
              "is not a function");
          }
          update = callback.update || null;
          if (callback.types) {
            for (var i = 0;
                 i < callback.types.length; i++) {
              types.push(domString(callback.types[i]));
            }
          }
        }
        var resolveUpdate, rejectUpdate;
        var resolveReady, rejectReady;
        var resolveFinished, rejectFinished;
        var updateDone = new Promise(
          function (res, rej) {
            resolveUpdate = res; rejectUpdate = rej;
          });
        var ready = new Promise(function (res, rej) {
          resolveReady = res; rejectReady = rej;
        });
        var finished = new Promise(
          function (res, rej) {
            resolveFinished = res;
            rejectFinished = rej;
          });
        // Unobserved rejections must not be fatal.
        updateDone.catch(function () {});
        ready.catch(function () {});
        finished.catch(function () {});
        var typeSet = new Set(types);
        var transition = viewTransitionI.make({
          updateCallbackDone: updateDone,
          ready: ready, finished: finished,
          types: typeSet, skipped: false });
        tailState.activeViewTransition = transition;
        queueTask(function () {
          var result;
          try {
            result = update ? update() : undefined;
          } catch (e) {
            rejectUpdate(e);
            rejectReady(e);
            rejectFinished(e);
            if (tailState.activeViewTransition ===
                transition) {
              tailState.activeViewTransition = null;
            }
            return;
          }
          Promise.resolve(result).then(function () {
            resolveUpdate(undefined);
            resolveReady(undefined);
            queueTask(function () {
              resolveFinished(undefined);
              if (tailState.activeViewTransition ===
                  transition) {
                tailState.activeViewTransition = null;
              }
            });
          }, function (e) {
            rejectUpdate(e);
            rejectReady(e);
            rejectFinished(e);
            if (tailState.activeViewTransition ===
                transition) {
              tailState.activeViewTransition = null;
            }
          });
        });
        return transition;
      }, 0);
    defGetter(G.Document.prototype,
      "activeViewTransition", function () {
        return tailState.activeViewTransition;
      });
  }
  // === TAIL SPLIT 2 (build.rs splits here) ===

  // ---------- Intl (one shared implementation) ----------
  // Stage 1C: honestly en-US only. Formatting always
  // used en-US rules, but supportedLocalesOf echoed
  // every requested locale and resolvedOptions().locale
  // reported the request — sites that checked either
  // believed e.g. fr formatting existed. Now
  // supportedLocalesOf returns only en/en-US requests
  // and resolvedOptions().locale is always "en-US"
  // (requested tags are still validated, and
  // getCanonicalLocales/Intl.Locale still canonicalise
  // any tag — that part is real). timeZone conversion
  // is real for UTC and the local zone only.
  var MONTHS = ["January", "February", "March",
    "April", "May", "June", "July", "August",
    "September", "October", "November", "December"];
  var MONTHS_S = ["Jan", "Feb", "Mar", "Apr", "May",
    "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  var DAYS = ["Sunday", "Monday", "Tuesday",
    "Wednesday", "Thursday", "Friday", "Saturday"];
  var DAYS_S = ["Sun", "Mon", "Tue", "Wed", "Thu",
    "Fri", "Sat"];
  function pad2(n) {
    var s = String(Math.abs(Math.trunc(n)));
    return s.length < 2 ? "0" + s : s;
  }
  function canonicalLocale(tag) {
    if (tag && typeof tag === "object" &&
        typeof tag.toString === "function" &&
        tag.__plutoLocale) {
      return tag.toString();
    }
    var parts = domString(tag).replace(/_/g, "-")
      .split("-");
    if (!/^[a-zA-Z]{2,8}$/.test(parts[0]) ||
        parts.some(function (p) { return !p; })) {
      throw new RangeError(
        "Incorrect locale information provided");
    }
    return parts.map(function (p, i) {
      if (i === 0) return p.toLowerCase();
      if (/^[a-zA-Z]{4}$/.test(p)) {
        return p.charAt(0).toUpperCase() +
          p.slice(1).toLowerCase();
      }
      if (/^[a-zA-Z]{2}$/.test(p) ||
          /^[0-9]{3}$/.test(p)) {
        return p.toUpperCase();
      }
      return p.toLowerCase();
    }).join("-");
  }
  function localeList(locales) {
    if (locales === undefined || locales === null) {
      return [];
    }
    var list = Array.isArray(locales) ? locales
      : [locales];
    return list.map(canonicalLocale);
  }
  function pickLocale(locales) {
    localeList(locales); // validate requested tags
    return "en-US"; // Stage 1C: only locale we format
  }
  function supportedLocalesOf(locales) {
    return localeList(locales).filter(function (tag) {
      return tag === "en" || tag === "en-US";
    });
  }
  function intlOptions(options, iface) {
    if (options === undefined || options === null) {
      return {};
    }
    if (typeof options !== "object") {
      throw new TypeError(iface +
        ": options is not an object");
    }
    return options;
  }
  function optEnum(opts, key, allowed, fallback,
                   iface) {
    if (opts[key] === undefined) return fallback;
    return enumOf(opts[key], allowed, iface, key);
  }
  function optInt(opts, key, min, max, fallback,
                  iface) {
    if (opts[key] === undefined) return fallback;
    var n = Math.trunc(Number(opts[key]));
    if (!isFinite(n) || n < min || n > max) {
      throw new RangeError(iface + ": " + key +
        " value is out of range");
    }
    return n;
  }
  // Intl ctor: callable with or without new, slot
  // brand, format/compare bound accessor.
  function intlCtor(name, init, methods, boundMethod) {
    var proto = Object.create(Object.prototype);
    var slots = new WeakMap();
    var slotFn = slotGetter(slots, "Intl." + name);
    var ctor = function (locales, options) {
      var self = this instanceof ctor ? this
        : Object.create(proto);
      var slot = newSlot({});
      slots.set(self, slot);
      init(slot, locales, options);
      return self;
    };
    finishCtor(ctor, name, 0, proto);
    fixHasInstance(ctor);
    Object.keys(methods).forEach(function (key) {
      defMethod(proto, key, function () {
        var slot = slotFn(this, key);
        return methods[key].apply(null,
          [slot, this].concat(
            Array.prototype.slice.call(arguments)));
      }, methods[key].length > 2
        ? methods[key].length - 2 : 0);
    });
    if (boundMethod) {
      defGetter(proto, boundMethod, function () {
        var slot = slotFn(this, boundMethod);
        if (!slot.bound) {
          var self = this;
          var fn = function () {
            return methods[boundMethod].apply(null,
              [slot, self].concat(
                Array.prototype.slice.call(
                  arguments)));
          };
          try {
            Object.defineProperty(fn, "name",
              { value: "bound " + boundMethod });
          } catch (e) { /* locked */ }
          slot.bound = fn;
        }
        return slot.bound;
      });
    }
    defMethod(ctor, "supportedLocalesOf",
      function (locales, options) {
        void options;
        return supportedLocalesOf(locales);
      }, 1);
    return { ctor: ctor, proto: proto, slots: slots,
      slot: slotFn };
  }

  // Intl.Locale
  var localeI = legalInterface("Locale",
    ["baseName", "language", "script", "region",
     "variants", "calendar", "collation",
     "hourCycle", "caseFirst", "numeric",
     "numberingSystem"], 1, {
      noGlobal: true,
      init: function (slot, args, self) {
        if (args.length < 1) {
          throw new TypeError(
            "Intl.Locale: 1 argument required");
        }
        var tag = canonicalLocale(args[0]);
        var opts = intlOptions(args[1],
          "Intl.Locale");
        var parts = tag.split("-");
        slot.language = opts.language !== undefined
          ? domString(opts.language).toLowerCase()
          : parts[0];
        var rest = parts.slice(1);
        slot.script = undefined;
        slot.region = undefined;
        var variants = [];
        var extensions = [];
        var inExtension = false;
        rest.forEach(function (p) {
          if (p.length === 1) inExtension = true;
          if (inExtension) { extensions.push(p); return; }
          if (!slot.script &&
              /^[A-Z][a-z]{3}$/.test(p)) {
            slot.script = p;
          } else if (!slot.region &&
              (/^[A-Z]{2}$/.test(p) ||
               /^[0-9]{3}$/.test(p))) {
            slot.region = p;
          } else {
            variants.push(p);
          }
        });
        if (opts.script !== undefined) {
          slot.script = domString(opts.script);
          slot.script = slot.script.charAt(0)
            .toUpperCase() +
            slot.script.slice(1).toLowerCase();
        }
        if (opts.region !== undefined) {
          slot.region =
            domString(opts.region).toUpperCase();
        }
        slot.variants = variants.length
          ? variants.join("-") : undefined;
        slot.calendar = opts.calendar !== undefined
          ? domString(opts.calendar) : undefined;
        slot.collation = opts.collation !== undefined
          ? domString(opts.collation) : undefined;
        slot.hourCycle = opts.hourCycle !== undefined
          ? enumOf(opts.hourCycle,
              ["h11", "h12", "h23", "h24"],
              "Intl.Locale", "hourCycle")
          : undefined;
        slot.caseFirst = opts.caseFirst !== undefined
          ? enumOf(opts.caseFirst,
              ["upper", "lower", "false"],
              "Intl.Locale", "caseFirst")
          : undefined;
        slot.numeric = opts.numeric !== undefined
          ? !!opts.numeric : undefined;
        slot.numberingSystem =
          opts.numberingSystem !== undefined
            ? domString(opts.numberingSystem)
            : undefined;
        var base = [slot.language];
        if (slot.script) base.push(slot.script);
        if (slot.region) base.push(slot.region);
        if (slot.variants) base.push(slot.variants);
        slot.baseName = base.join("-");
        slot.extensions = extensions;
        try {
          Object.defineProperty(self,
            "__plutoLocale", { value: true });
        } catch (e) { /* locked */ }
      } });
  function localeTag(slot) {
    var parts = [slot.baseName];
    var ext = [];
    if (slot.calendar) ext.push("ca", slot.calendar);
    if (slot.collation) ext.push("co", slot.collation);
    if (slot.hourCycle) ext.push("hc", slot.hourCycle);
    if (slot.caseFirst) ext.push("kf", slot.caseFirst);
    if (slot.numeric !== undefined) {
      ext.push("kn", slot.numeric ? "true" : "false");
    }
    if (slot.numberingSystem) {
      ext.push("nu", slot.numberingSystem);
    }
    if (ext.length) {
      parts.push("u-" + ext.join("-"));
    } else if (slot.extensions &&
               slot.extensions.length) {
      parts.push(slot.extensions.join("-"));
    }
    return parts.join("-");
  }
  defMethod(localeI.proto, "toString", function () {
    return localeTag(localeI.slot(this, "toString"));
  }, 0);
  var MAXIMIZE = { en: ["Latn", "US"],
    es: ["Latn", "ES"], fr: ["Latn", "FR"],
    de: ["Latn", "DE"], ja: ["Jpan", "JP"],
    zh: ["Hans", "CN"], ko: ["Kore", "KR"],
    ru: ["Cyrl", "RU"], ar: ["Arab", "EG"],
    pt: ["Latn", "BR"], it: ["Latn", "IT"] };
  defMethod(localeI.proto, "maximize", function () {
    var slot = localeI.slot(this, "maximize");
    var hit = MAXIMIZE[slot.language];
    var opts = {};
    if (!slot.script && hit) opts.script = hit[0];
    if (!slot.region && hit) opts.region = hit[1];
    return new localeI.ctor(localeTag(slot), opts);
  }, 0);
  defMethod(localeI.proto, "minimize", function () {
    var slot = localeI.slot(this, "minimize");
    var hit = MAXIMIZE[slot.language];
    var keepScript = slot.script &&
      !(hit && hit[0] === slot.script);
    var keepRegion = slot.region &&
      !(hit && hit[1] === slot.region);
    var parts = [slot.language];
    if (keepScript) parts.push(slot.script);
    if (keepRegion) parts.push(slot.region);
    if (slot.variants) parts.push(slot.variants);
    return new localeI.ctor(parts.join("-"));
  }, 0);

  // Intl.NumberFormat
  var CURRENCIES = { USD: "$", EUR: "€", GBP: "£",
    JPY: "¥", CNY: "¥", INR: "₹", KRW: "₩",
    RUB: "₽", BRL: "R$", CAD: "$", AUD: "$",
    CHF: "CHF ", MXN: "$", ZAR: "R", PLN: "zł",
    SEK: "kr", NOK: "kr", DKK: "kr", TRY: "₺",
    THB: "฿", PHP: "₱", IDR: "Rp", MYR: "RM",
    SGD: "$", HKD: "$", NZD: "$", ILS: "₪" };
  var ZERO_DECIMAL = { JPY: 1, KRW: 1, VND: 1,
    CLP: 1, ISK: 1, HUF: 1, TWD: 1, UGX: 1 };
  function numberResolved(slot) {
    var o = slot.options;
    var out = { locale: slot.locale,
      numberingSystem: "latn", style: slot.style,
      minimumIntegerDigits: slot.minInt,
      minimumFractionDigits: slot.minFrac,
      maximumFractionDigits: slot.maxFrac,
      useGrouping: slot.useGrouping,
      notation: slot.notation,
      signDisplay: slot.signDisplay,
      roundingMode: "halfExpand",
      roundingIncrement: 1,
      trailingZeroDisplay: "auto" };
    if (slot.style === "currency") {
      out.currency = slot.currency;
      out.currencyDisplay = slot.currencyDisplay;
      out.currencySign = slot.currencySign;
    }
    if (slot.style === "unit") {
      out.unit = slot.unit;
      out.unitDisplay = slot.unitDisplay;
    }
    void o;
    return out;
  }
  function numberParts(slot, value) {
    var n = Number(value);
    var parts = [];
    function push(type, v) {
      parts.push({ type: type, value: String(v) });
    }
    if (isNaN(n)) { push("nan", "NaN"); return parts; }
    var negative = n < 0 ||
      (n === 0 && 1 / n === -Infinity);
    n = Math.abs(n);
    var suffix = "";
    if (slot.style === "percent") {
      n = n * 100;
      suffix = "%";
    }
    var compactSuffix = "";
    if (slot.notation === "compact" && isFinite(n) &&
        n >= 1000) {
      var units = [[1e12, "T"], [1e9, "B"],
        [1e6, "M"], [1e3, "K"]];
      for (var u = 0; u < units.length; u++) {
        if (n >= units[u][0]) {
          n = n / units[u][0];
          compactSuffix = units[u][1];
          break;
        }
      }
    }
    function sign() {
      if (negative && slot.signDisplay !== "never") {
        push("minusSign", "-");
      } else if (!negative &&
          (slot.signDisplay === "always" ||
           slot.signDisplay === "exceptZero")) {
        push("plusSign", "+");
      }
    }
    if (!isFinite(n)) {
      sign();
      push("infinity", "∞");
      if (suffix) push("percentSign", suffix);
      return parts;
    }
    if (slot.notation === "scientific" ||
        slot.notation === "engineering") {
      var exp = n === 0 ? 0
        : Math.floor(Math.log(n) / Math.LN10);
      if (slot.notation === "engineering") {
        exp = Math.floor(exp / 3) * 3;
      }
      var mant = n / Math.pow(10, exp);
      sign();
      push("integer", mant.toFixed(slot.maxFrac)
        .replace(/\.?0+$/, ""));
      push("exponentSeparator", "E");
      if (exp < 0) push("exponentMinusSign", "-");
      push("exponentInteger", Math.abs(exp));
      return parts;
    }
    var fixed = n.toFixed(Math.min(slot.maxFrac, 20));
    var dotAt = fixed.indexOf(".");
    var intPart = dotAt < 0 ? fixed
      : fixed.slice(0, dotAt);
    var fracPart = dotAt < 0 ? ""
      : fixed.slice(dotAt + 1);
    fracPart = fracPart.replace(/0+$/, "");
    while (fracPart.length < slot.minFrac) {
      fracPart += "0";
    }
    while (intPart.length < slot.minInt) {
      intPart = "0" + intPart;
    }
    var groups = [];
    if (slot.useGrouping && intPart.length > 3) {
      var rest = intPart;
      while (rest.length > 3) {
        groups.unshift(rest.slice(-3));
        rest = rest.slice(0, -3);
      }
      groups.unshift(rest);
    } else {
      groups.push(intPart);
    }
    var accounting = slot.style === "currency" &&
      slot.currencySign === "accounting" && negative;
    if (slot.style === "currency") {
      var sym = slot.currencyDisplay === "code"
        ? slot.currency + " "
        : slot.currencyDisplay === "name" ? ""
        : (CURRENCIES[slot.currency] ||
           slot.currency + " ");
      if (accounting) {
        push("literal", "(");
        push("currency", sym.replace(/\s+$/, ""));
      } else {
        sign();
        if (sym) push("currency", sym);
      }
    } else {
      sign();
    }
    groups.forEach(function (g, i) {
      if (i > 0) push("group", ",");
      push("integer", g);
    });
    if (fracPart) {
      push("decimal", ".");
      push("fraction", fracPart);
    }
    if (compactSuffix) push("compact", compactSuffix);
    if (suffix) push("percentSign", suffix);
    if (slot.style === "currency" &&
        slot.currencyDisplay === "name") {
      push("literal", " ");
      push("currency", slot.currency);
    }
    if (accounting) push("literal", ")");
    if (slot.style === "unit" && slot.unit) {
      push("literal", " ");
      push("unit", slot.unitDisplay === "long"
        ? slot.unit : slot.unit.split("-").pop());
    }
    return parts;
  }
  function joinParts(parts) {
    return parts.map(function (p) {
      return p.value;
    }).join("");
  }
  var numberFormatI = intlCtor("NumberFormat",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.NumberFormat");
      slot.options = o;
      slot.style = optEnum(o, "style",
        ["decimal", "percent", "currency", "unit"],
        "decimal", "Intl.NumberFormat");
      slot.notation = optEnum(o, "notation",
        ["standard", "scientific", "engineering",
         "compact"], "standard", "Intl.NumberFormat");
      slot.signDisplay = optEnum(o, "signDisplay",
        ["auto", "never", "always", "exceptZero",
         "negative"], "auto", "Intl.NumberFormat");
      slot.currency = o.currency !== undefined
        ? domString(o.currency).toUpperCase()
        : undefined;
      if (slot.style === "currency") {
        if (!slot.currency) {
          throw new TypeError(
            "Intl.NumberFormat: currency code is " +
            "required with currency style");
        }
        if (!/^[A-Z]{3}$/.test(slot.currency)) {
          throw new RangeError(
            "Intl.NumberFormat: invalid currency " +
            "code '" + slot.currency + "'");
        }
      }
      slot.currencyDisplay = optEnum(o,
        "currencyDisplay",
        ["symbol", "narrowSymbol", "code", "name"],
        "symbol", "Intl.NumberFormat");
      slot.currencySign = optEnum(o, "currencySign",
        ["standard", "accounting"], "standard",
        "Intl.NumberFormat");
      slot.unit = o.unit !== undefined
        ? domString(o.unit) : undefined;
      if (slot.style === "unit" && !slot.unit) {
        throw new TypeError(
          "Intl.NumberFormat: unit is required " +
          "with unit style");
      }
      slot.unitDisplay = optEnum(o, "unitDisplay",
        ["short", "narrow", "long"], "short",
        "Intl.NumberFormat");
      slot.minInt = optInt(o, "minimumIntegerDigits",
        1, 21, 1, "Intl.NumberFormat");
      var defaultFrac = slot.style === "currency"
        ? (ZERO_DECIMAL[slot.currency] ? 0 : 2) : 0;
      slot.minFrac = optInt(o, "minimumFractionDigits",
        0, 100, defaultFrac, "Intl.NumberFormat");
      var defaultMax = Math.max(slot.minFrac,
        slot.style === "currency" ? defaultFrac
          : slot.notation === "compact" ? 1 : 3);
      slot.maxFrac = optInt(o, "maximumFractionDigits",
        0, 100, defaultMax, "Intl.NumberFormat");
      if (slot.maxFrac < slot.minFrac) {
        throw new RangeError(
          "Intl.NumberFormat: maximumFractionDigits " +
          "is less than minimumFractionDigits");
      }
      slot.useGrouping = o.useGrouping === undefined
        ? true : o.useGrouping === "always" ||
            o.useGrouping === "auto" ||
            o.useGrouping === "min2" ||
            !!o.useGrouping;
      if (o.useGrouping === false ||
          o.useGrouping === "never") {
        slot.useGrouping = false;
      }
    }, {
      format: function (slot, self, value) {
        return joinParts(numberParts(slot, value));
      },
      formatToParts: function (slot, self, value) {
        return numberParts(slot, value);
      },
      formatRange: function (slot, self, a, b) {
        return joinParts(numberParts(slot, a)) +
          "–" + joinParts(numberParts(slot, b));
      },
      formatRangeToParts: function (slot, self, a, b) {
        return numberParts(slot, a).map(
          function (p) {
            return { type: p.type, value: p.value,
              source: "startRange" };
          }).concat([{ type: "literal", value: "–",
            source: "shared" }]).concat(
          numberParts(slot, b).map(function (p) {
            return { type: p.type, value: p.value,
              source: "endRange" };
          }));
      },
      resolvedOptions: function (slot) {
        return numberResolved(slot);
      }
    }, "format");

  // Intl.DateTimeFormat
  function localTimeZone() {
    var off = -new Date().getTimezoneOffset();
    if (off === 0) return "UTC";
    return "Etc/GMT" + (off > 0 ? "-" : "+") +
      Math.round(Math.abs(off) / 60);
  }
  function dateParts(slot, date) {
    var o = slot.options;
    var utc = slot.timeZone === "UTC" ||
      slot.timeZone === "Etc/UTC" ||
      slot.timeZone === "GMT";
    function get(name) {
      return utc ? date["getUTC" + name]()
        : date["get" + name]();
    }
    var year = get("FullYear"), month = get("Month");
    var day = get("Date"), weekday = get("Day");
    var hour = get("Hours"), minute = get("Minutes");
    var second = get("Seconds");
    var parts = [];
    function push(type, value) {
      parts.push({ type: type, value: String(value) });
    }
    function lit(value) {
      parts.push({ type: "literal", value: value });
    }
    var hour12 = slot.hourCycle === "h11" ||
      slot.hourCycle === "h12";
    function hourStr() {
      var h = hour;
      if (slot.hourCycle === "h24" && h === 0) h = 24;
      if (hour12) {
        h = h % 12;
        if (slot.hourCycle === "h12" && h === 0) {
          h = 12;
        }
      }
      return o.hour === "2-digit" ? pad2(h)
        : String(h);
    }
    function monthStr(style) {
      if (style === "long") return MONTHS[month];
      if (style === "short") return MONTHS_S[month];
      if (style === "narrow") {
        return MONTHS[month].charAt(0);
      }
      if (style === "2-digit") return pad2(month + 1);
      return String(month + 1);
    }
    function dateStylePart(style) {
      if (style === "full" || style === "long") {
        if (style === "full") {
          push("weekday", DAYS[weekday]);
          lit(", ");
        }
        push("month", MONTHS[month]);
        lit(" ");
        push("day", day);
        lit(", ");
        push("year", year);
      } else if (style === "medium") {
        push("month", MONTHS_S[month]);
        lit(" ");
        push("day", day);
        lit(", ");
        push("year", year);
      } else {
        push("month", month + 1);
        lit("/");
        push("day", day);
        lit("/");
        push("year", pad2(year % 100));
      }
    }
    function timeStylePart(style) {
      var withSeconds = style !== "short";
      push("hour", hourStr());
      lit(":");
      push("minute", pad2(minute));
      if (withSeconds) {
        lit(":");
        push("second", pad2(second));
      }
      if (hour12) {
        lit(" ");
        push("dayPeriod", hour < 12 ? "AM" : "PM");
      }
      if (style === "full" || style === "long") {
        lit(" ");
        push("timeZoneName", utc ? "UTC" : "GMT");
      }
    }
    if (slot.dateStyle || slot.timeStyle) {
      if (slot.dateStyle) {
        dateStylePart(slot.dateStyle);
      }
      if (slot.dateStyle && slot.timeStyle) {
        lit(" at ");
      }
      if (slot.timeStyle) {
        timeStylePart(slot.timeStyle);
      }
      return parts;
    }
    if (!slot.hasFields) {
      dateStylePart("short");
      return parts;
    }
    var first = true;
    function sep(s) {
      if (!first) lit(s);
      first = false;
    }
    if (o.weekday) {
      sep(", ");
      push("weekday", o.weekday === "long"
        ? DAYS[weekday]
        : o.weekday === "narrow"
          ? DAYS[weekday].charAt(0) : DAYS_S[weekday]);
    }
    if (o.year || o.month || o.day) {
      sep(", ");
      if (o.month === "long" || o.month === "short" ||
          o.month === "narrow") {
        push("month", monthStr(o.month));
        if (o.day) {
          lit(" ");
          push("day", o.day === "2-digit"
            ? pad2(day) : day);
        }
        if (o.year) {
          lit(", ");
          push("year", o.year === "2-digit"
            ? pad2(year % 100) : year);
        }
      } else {
        if (o.month) push("month", monthStr(o.month));
        if (o.day) {
          if (o.month) lit("/");
          push("day", o.day === "2-digit"
            ? pad2(day) : day);
        }
        if (o.year) {
          if (o.month || o.day) lit("/");
          push("year", o.year === "2-digit"
            ? pad2(year % 100) : year);
        }
      }
    }
    if (o.hour || o.minute || o.second ||
        o.fractionalSecondDigits) {
      sep(", ");
      push("hour", hourStr());
      lit(":");
      push("minute", pad2(minute));
      if (o.second) {
        lit(":");
        push("second", pad2(second));
      }
      if (o.fractionalSecondDigits) {
        lit(".");
        push("fractionalSecond",
          String(date.getMilliseconds() + 1000)
            .slice(1, 1 + o.fractionalSecondDigits));
      }
      if (hour12) {
        lit(" ");
        push("dayPeriod", hour < 12 ? "AM" : "PM");
      }
    }
    if (o.timeZoneName) {
      lit(" ");
      push("timeZoneName", utc ? "UTC" : "GMT");
    }
    return parts;
  }
  function toDateValue(value) {
    var d = value === undefined ? new Date()
      : value instanceof Date ? value
      : new Date(Number(value));
    if (isNaN(d.getTime())) {
      throw new RangeError("Invalid time value");
    }
    return d;
  }
  var dateTimeFormatI = intlCtor("DateTimeFormat",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.DateTimeFormat");
      slot.options = o;
      slot.dateStyle = optEnum(o, "dateStyle",
        ["full", "long", "medium", "short"],
        undefined, "Intl.DateTimeFormat");
      slot.timeStyle = optEnum(o, "timeStyle",
        ["full", "long", "medium", "short"],
        undefined, "Intl.DateTimeFormat");
      ["weekday", "era", "year", "month", "day",
       "dayPeriod", "hour", "minute", "second"]
        .forEach(function (field) {
          if (o[field] !== undefined) {
            optEnum(o, field,
              ["long", "short", "narrow", "numeric",
               "2-digit"], undefined,
              "Intl.DateTimeFormat");
          }
        });
      slot.hasFields = ["weekday", "era", "year",
        "month", "day", "dayPeriod", "hour", "minute",
        "second", "fractionalSecondDigits",
        "timeZoneName"].some(function (f) {
          return o[f] !== undefined;
        });
      slot.timeZone = o.timeZone !== undefined
        ? domString(o.timeZone) : localTimeZone();
      slot.hourCycle = o.hourCycle !== undefined
        ? enumOf(o.hourCycle,
            ["h11", "h12", "h23", "h24"],
            "Intl.DateTimeFormat", "hourCycle")
        : o.hour12 === false ? "h23" : "h12";
    }, {
      format: function (slot, self, value) {
        return joinParts(
          dateParts(slot, toDateValue(value)));
      },
      formatToParts: function (slot, self, value) {
        return dateParts(slot, toDateValue(value));
      },
      formatRange: function (slot, self, a, b) {
        return joinParts(dateParts(slot,
          toDateValue(a))) + " – " +
          joinParts(dateParts(slot, toDateValue(b)));
      },
      formatRangeToParts: function (slot, self, a, b) {
        return dateParts(slot, toDateValue(a)).map(
          function (p) {
            return { type: p.type, value: p.value,
              source: "startRange" };
          }).concat([{ type: "literal", value: " – ",
            source: "shared" }]).concat(
          dateParts(slot, toDateValue(b)).map(
            function (p) {
              return { type: p.type, value: p.value,
                source: "endRange" };
            }));
      },
      resolvedOptions: function (slot) {
        var o = slot.options;
        var out = { locale: slot.locale,
          calendar: "gregory",
          numberingSystem: "latn",
          timeZone: slot.timeZone,
          hourCycle: slot.hourCycle,
          hour12: slot.hourCycle === "h11" ||
            slot.hourCycle === "h12" };
        if (slot.dateStyle) {
          out.dateStyle = slot.dateStyle;
        }
        if (slot.timeStyle) {
          out.timeStyle = slot.timeStyle;
        }
        ["weekday", "year", "month", "day", "hour",
         "minute", "second", "timeZoneName"]
          .forEach(function (f) {
            if (o[f] !== undefined) out[f] = o[f];
          });
        if (!slot.dateStyle && !slot.timeStyle &&
            !slot.hasFields) {
          out.year = "numeric";
          out.month = "numeric";
          out.day = "numeric";
        }
        return out;
      }
    }, "format");

  // Intl.Collator / PluralRules / RelativeTimeFormat
  // / ListFormat / Segmenter / DisplayNames
  var collatorI = intlCtor("Collator",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options, "Intl.Collator");
      slot.usage = optEnum(o, "usage",
        ["sort", "search"], "sort", "Intl.Collator");
      slot.sensitivity = optEnum(o, "sensitivity",
        ["base", "accent", "case", "variant"],
        "variant", "Intl.Collator");
      slot.ignorePunctuation = !!o.ignorePunctuation;
      slot.numeric = !!o.numeric;
      slot.caseFirst = optEnum(o, "caseFirst",
        ["upper", "lower", "false"], "false",
        "Intl.Collator");
    }, {
      compare: function (slot, self, a, b) {
        var sa = domString(a), sb = domString(b);
        if (slot.numeric) {
          var na = parseFloat(sa), nb = parseFloat(sb);
          if (!isNaN(na) && !isNaN(nb) && na !== nb) {
            return na < nb ? -1 : 1;
          }
          // Numeric runs inside strings.
          var ra = sa.match(/\d+|\D+/g) || [];
          var rb = sb.match(/\d+|\D+/g) || [];
          for (var i = 0;
               i < Math.min(ra.length, rb.length);
               i++) {
            if (/^\d+$/.test(ra[i]) &&
                /^\d+$/.test(rb[i])) {
              var diff = Number(ra[i]) - Number(rb[i]);
              if (diff) return diff < 0 ? -1 : 1;
            }
          }
        }
        var x = sa, y = sb;
        if (slot.ignorePunctuation) {
          x = x.replace(/[^\w\s]/g, "");
          y = y.replace(/[^\w\s]/g, "");
        }
        if (slot.sensitivity !== "case" &&
            slot.sensitivity !== "variant") {
          x = x.toLowerCase();
          y = y.toLowerCase();
        } else if (slot.sensitivity === "variant") {
          var lx = x.toLowerCase(), ly = y.toLowerCase();
          if (lx !== ly) return lx < ly ? -1 : 1;
          if (x === y) return 0;
          // Lowercase sorts before uppercase (en).
          return x > y ? -1 : 1;
        }
        return x < y ? -1 : x > y ? 1 : 0;
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale,
          usage: slot.usage,
          sensitivity: slot.sensitivity,
          ignorePunctuation: slot.ignorePunctuation,
          collation: "default",
          numeric: slot.numeric,
          caseFirst: slot.caseFirst };
      }
    }, "compare");
  var pluralRulesI = intlCtor("PluralRules",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.PluralRules");
      slot.type = optEnum(o, "type",
        ["cardinal", "ordinal"], "cardinal",
        "Intl.PluralRules");
      slot.minInt = optInt(o, "minimumIntegerDigits",
        1, 21, 1, "Intl.PluralRules");
      slot.minFrac = optInt(o,
        "minimumFractionDigits", 0, 100, 0,
        "Intl.PluralRules");
      slot.maxFrac = optInt(o,
        "maximumFractionDigits", 0, 100,
        Math.max(3, slot.minFrac),
        "Intl.PluralRules");
    }, {
      select: function (slot, self, value) {
        var n = Number(value);
        if (slot.type === "ordinal") {
          var v = Math.abs(Math.trunc(n)) % 100;
          if (v >= 11 && v <= 13) return "other";
          var d = v % 10;
          if (d === 1) return "one";
          if (d === 2) return "two";
          if (d === 3) return "few";
          return "other";
        }
        return n === 1 ? "one" : "other";
      },
      selectRange: function (slot, self, a, b) {
        void a;
        return slot.type === "ordinal"
          ? pluralRulesI.proto.select.call(self, b)
          : Number(b) === 1 ? "one" : "other";
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale, type: slot.type,
          pluralCategories: slot.type === "ordinal"
            ? ["few", "one", "other", "two"]
            : ["one", "other"],
          minimumIntegerDigits: slot.minInt,
          minimumFractionDigits: slot.minFrac,
          maximumFractionDigits: slot.maxFrac };
      }
    }, null);
  var RTF_UNITS = {
    second: ["second", "seconds", "sec."],
    minute: ["minute", "minutes", "min."],
    hour: ["hour", "hours", "hr."],
    day: ["day", "days", "day"],
    week: ["week", "weeks", "wk."],
    month: ["month", "months", "mo."],
    quarter: ["quarter", "quarters", "qtr."],
    year: ["year", "years", "yr."] };
  function rtfParts(slot, value, unit) {
    var u = domString(unit).replace(/s$/, "");
    if (!RTF_UNITS[u]) {
      throw new RangeError(
        "Intl.RelativeTimeFormat: invalid unit '" +
        unit + "'");
    }
    var n = Number(value);
    if (!isFinite(n)) {
      throw new RangeError(
        "Intl.RelativeTimeFormat: value must be " +
        "finite");
    }
    if (slot.numeric === "auto") {
      var special = { "day,-1": "yesterday",
        "day,0": "today", "day,1": "tomorrow",
        "week,-1": "last week", "week,0": "this week",
        "week,1": "next week",
        "month,-1": "last month",
        "month,0": "this month",
        "month,1": "next month",
        "quarter,-1": "last quarter",
        "quarter,0": "this quarter",
        "quarter,1": "next quarter",
        "year,-1": "last year", "year,0": "this year",
        "year,1": "next year",
        "hour,0": "this hour",
        "minute,0": "this minute",
        "second,0": "now" };
      var hit = special[u + "," + n];
      if (hit) {
        return [{ type: "literal", value: hit }];
      }
    }
    var word = slot.style === "long"
      ? RTF_UNITS[u][Math.abs(n) === 1 ? 0 : 1]
      : RTF_UNITS[u][2];
    var parts = [];
    if (n < 0) {
      parts.push({ type: "integer",
        value: String(Math.abs(n)), unit: u });
      parts.push({ type: "literal",
        value: " " + word + " ago" });
    } else {
      parts.push({ type: "literal", value: "in " });
      parts.push({ type: "integer",
        value: String(n), unit: u });
      parts.push({ type: "literal",
        value: " " + word });
    }
    return parts;
  }
  var relativeTimeI = intlCtor("RelativeTimeFormat",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.RelativeTimeFormat");
      slot.style = optEnum(o, "style",
        ["long", "short", "narrow"], "long",
        "Intl.RelativeTimeFormat");
      slot.numeric = optEnum(o, "numeric",
        ["always", "auto"], "always",
        "Intl.RelativeTimeFormat");
    }, {
      format: function (slot, self, value, unit) {
        return joinParts(rtfParts(slot, value, unit));
      },
      formatToParts: function (slot, self, value,
                               unit) {
        return rtfParts(slot, value, unit);
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale,
          style: slot.style, numeric: slot.numeric,
          numberingSystem: "latn" };
      }
    }, "format");
  function listParts(slot, list) {
    if (!list || typeof list.length !== "number" &&
        typeof list[Symbol.iterator] !== "function") {
      throw new TypeError(
        "Intl.ListFormat.format: parameter 1 is " +
        "not iterable");
    }
    var items = [];
    var iterator = typeof list[Symbol.iterator] ===
      "function" ? list[Symbol.iterator]() : null;
    if (iterator) {
      var step;
      while (!(step = iterator.next()).done) {
        items.push(domString(step.value));
      }
    } else {
      for (var i = 0; i < list.length; i++) {
        items.push(domString(list[i]));
      }
    }
    if (!items.length) return [];
    var conj = slot.type === "disjunction" ? "or"
      : slot.type === "unit" ? "" : "and";
    var parts = [];
    items.forEach(function (item, index) {
      if (index > 0) {
        var last = index === items.length - 1;
        var sep;
        if (!conj) sep = ", ";
        else if (items.length === 2) {
          sep = " " + conj + " ";
        } else if (last) {
          sep = slot.style === "narrow"
            ? ", " : ", " + conj + " ";
        } else sep = ", ";
        parts.push({ type: "literal", value: sep });
      }
      parts.push({ type: "element", value: item });
    });
    return parts;
  }
  var listFormatI = intlCtor("ListFormat",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.ListFormat");
      slot.type = optEnum(o, "type",
        ["conjunction", "disjunction", "unit"],
        "conjunction", "Intl.ListFormat");
      slot.style = optEnum(o, "style",
        ["long", "short", "narrow"], "long",
        "Intl.ListFormat");
    }, {
      format: function (slot, self, list) {
        return joinParts(listParts(slot, list));
      },
      formatToParts: function (slot, self, list) {
        return listParts(slot, list);
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale,
          type: slot.type, style: slot.style };
      }
    }, "format");
  function isWordChar(ch) {
    var c = ch.charCodeAt(0);
    return (c >= 48 && c <= 57) ||
      (c >= 65 && c <= 90) || (c >= 97 && c <= 122) ||
      c === 95 || c >= 192;
  }
  function segmentString(slot, input) {
    var str = domString(input);
    var segs = [];
    if (slot.granularity === "grapheme") {
      var cur = "", start = 0, ri = 0;
      for (var i = 0; i < str.length; i++) {
        var code = str.charCodeAt(i);
        var ch = str.charAt(i);
        // Surrogate pair stays together.
        if (code >= 0xd800 && code <= 0xdbff &&
            i + 1 < str.length) {
          ch = str.slice(i, i + 2);
          i++;
          code = 0x10000 +
            ((code - 0xd800) << 10) +
            (str.charCodeAt(i) - 0xdc00);
        }
        var joiner = (code >= 0x300 &&
            code <= 0x36f) ||
          (code >= 0xfe00 && code <= 0xfe0f) ||
          code === 0x200d ||
          (code >= 0x1f3fb && code <= 0x1f3ff);
        var isRI = code >= 0x1f1e6 &&
          code <= 0x1f1ff;
        var prevZwj = cur.length > 0 &&
          cur.charCodeAt(cur.length - 1) === 0x200d;
        if (cur && !joiner && !prevZwj &&
            !(isRI && ri % 2 === 1)) {
          segs.push({ segment: cur, index: start,
            input: str });
          start = i - ch.length + 1;
          cur = ch;
          ri = isRI ? 1 : 0;
        } else {
          if (!cur) start = i - ch.length + 1;
          cur += ch;
          if (isRI) ri++;
        }
      }
      if (cur) {
        segs.push({ segment: cur, index: start,
          input: str });
      }
    } else if (slot.granularity === "word") {
      var at = 0;
      while (at < str.length) {
        var begin = at;
        var word = isWordChar(str.charAt(at));
        var space = /\s/.test(str.charAt(at));
        at++;
        while (at < str.length) {
          var c2 = str.charAt(at);
          if (word && (isWordChar(c2) ||
              ((c2 === "'" || c2 === "’") &&
               at + 1 < str.length &&
               isWordChar(str.charAt(at + 1))))) {
            at++;
          } else if (space && /\s/.test(c2)) {
            at++;
          } else break;
        }
        var text = str.slice(begin, at);
        segs.push({ segment: text, index: begin,
          input: str,
          isWordLike: word && /[\w]/.test(text) ||
            word });
      }
    } else { // sentence
      var re = /[^.!?]+[.!?]*\s*/g;
      var match;
      while ((match = re.exec(str)) !== null) {
        if (!match[0]) break;
        segs.push({ segment: match[0],
          index: match.index, input: str });
      }
    }
    var result = {
      containing: function (index) {
        var n = Math.trunc(Number(index));
        for (var j = 0; j < segs.length; j++) {
          if (n >= segs[j].index &&
              n < segs[j].index +
                segs[j].segment.length) {
            return segs[j];
          }
        }
        return undefined;
      } };
    result[Symbol.iterator] = function () {
      var index = 0;
      return { next: function () {
        if (index < segs.length) {
          return { value: segs[index++],
            done: false };
        }
        return { value: undefined, done: true };
      } };
    };
    return result;
  }
  var segmenterI = intlCtor("Segmenter",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options, "Intl.Segmenter");
      slot.granularity = optEnum(o, "granularity",
        ["grapheme", "word", "sentence"], "grapheme",
        "Intl.Segmenter");
    }, {
      segment: function (slot, self, input) {
        return segmentString(slot, input);
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale,
          granularity: slot.granularity };
      }
    }, null);
  var DISPLAY = {
    language: { en: "English", es: "Spanish",
      fr: "French", de: "German", it: "Italian",
      pt: "Portuguese", ja: "Japanese",
      ko: "Korean", zh: "Chinese", ru: "Russian",
      ar: "Arabic", hi: "Hindi", nl: "Dutch",
      pl: "Polish", tr: "Turkish", sv: "Swedish",
      da: "Danish", fi: "Finnish",
      nb: "Norwegian Bokmål", cs: "Czech",
      uk: "Ukrainian", he: "Hebrew", th: "Thai",
      vi: "Vietnamese", id: "Indonesian",
      ms: "Malay" },
    region: { US: "United States",
      GB: "United Kingdom", DE: "Germany",
      FR: "France", ES: "Spain", IT: "Italy",
      JP: "Japan", CN: "China", KR: "South Korea",
      IN: "India", BR: "Brazil", CA: "Canada",
      AU: "Australia", MX: "Mexico", RU: "Russia" },
    currency: { USD: "US Dollar", EUR: "Euro",
      GBP: "British Pound", JPY: "Japanese Yen",
      CNY: "Chinese Yuan", INR: "Indian Rupee" },
    script: { Latn: "Latin", Cyrl: "Cyrillic",
      Arab: "Arabic", Hans: "Simplified",
      Hant: "Traditional", Jpan: "Japanese",
      Kore: "Korean" },
    calendar: { gregory: "Gregorian Calendar",
      buddhist: "Buddhist Calendar",
      islamic: "Islamic Calendar" },
    dateTimeField: { year: "year", month: "month",
      day: "day", hour: "hour", minute: "minute",
      second: "second", weekday: "day of the week" }
  };
  var displayNamesI = intlCtor("DisplayNames",
    function (slot, locales, options) {
      slot.locale = pickLocale(locales);
      var o = intlOptions(options,
        "Intl.DisplayNames");
      if (o.type === undefined) {
        throw new TypeError(
          "Intl.DisplayNames: type is required");
      }
      slot.type = enumOf(o.type,
        ["language", "region", "script", "currency",
         "calendar", "dateTimeField"],
        "Intl.DisplayNames", "type");
      slot.style = optEnum(o, "style",
        ["long", "short", "narrow"], "long",
        "Intl.DisplayNames");
      slot.fallback = optEnum(o, "fallback",
        ["code", "none"], "code",
        "Intl.DisplayNames");
      slot.languageDisplay = optEnum(o,
        "languageDisplay", ["dialect", "standard"],
        "dialect", "Intl.DisplayNames");
    }, {
      of: function (slot, self, code) {
        if (arguments.length < 3) {
          throw new TypeError(
            "Intl.DisplayNames.of: 1 argument " +
            "required");
        }
        var table = DISPLAY[slot.type] || {};
        var key = slot.type === "language"
          ? domString(code).split("-")[0].toLowerCase()
          : slot.type === "region"
            ? domString(code).toUpperCase()
            : slot.type === "script"
              ? domString(code).charAt(0)
                  .toUpperCase() +
                domString(code).slice(1).toLowerCase()
              : domString(code);
        if (table[key]) return table[key];
        if (slot.fallback === "none") {
          return undefined;
        }
        return domString(code);
      },
      resolvedOptions: function (slot) {
        return { locale: slot.locale,
          style: slot.style, type: slot.type,
          fallback: slot.fallback,
          languageDisplay: slot.languageDisplay };
      }
    }, null);
  var intlObject = {
    DateTimeFormat: dateTimeFormatI.ctor,
    NumberFormat: numberFormatI.ctor,
    Collator: collatorI.ctor,
    PluralRules: pluralRulesI.ctor,
    RelativeTimeFormat: relativeTimeI.ctor,
    ListFormat: listFormatI.ctor,
    Segmenter: segmenterI.ctor,
    DisplayNames: displayNamesI.ctor,
    Locale: localeI.ctor,
    getCanonicalLocales: function (locales) {
      return localeList(locales);
    },
    supportedValuesOf: function (key) {
      switch (domString(key)) {
        case "calendar":
          return ["buddhist", "chinese", "coptic",
            "dangi", "ethioaa", "ethiopic", "gregory",
            "hebrew", "indian", "islamic",
            "islamic-civil", "islamic-rgsa",
            "islamic-tbla", "islamic-umalqura",
            "iso8601", "japanese", "persian", "roc"];
        case "collation":
          return ["big5han", "compat", "dict",
            "ducet", "emoji", "eor", "gb2312",
            "phonebk", "phonetic", "pinyin", "reformed",
            "searchjl", "stroke", "trad", "unihan",
            "zhuyin"];
        case "currency":
          return Object.keys(CURRENCIES).sort();
        case "numberingSystem":
          return ["adlm", "ahom", "arab", "arabext",
            "bali", "beng", "bhks", "brah", "cakm",
            "cham", "deva", "diak", "fullwide", "gong",
            "gonm", "gujr", "guru", "hanidec", "hmng",
            "hmnp", "java", "kali", "khmr", "knda",
            "lana", "lanatham", "laoo", "latn", "lepc",
            "limb", "lisu", "mlym", "modi", "mong",
            "mroo", "mtei", "mymr", "mymrshan", "nkoo",
            "olck", "orya", "osma", "rohg", "saur",
            "segment", "shrd", "sind", "sinh", "sora",
            "sund", "takr", "talu", "tamldec", "telu",
            "thai", "tirh", "tnsa", "vaii", "wcho"];
        case "timeZone":
          return ["Africa/Abidjan", "Africa/Accra",
            "America/Chicago", "America/Denver",
            "America/Los_Angeles", "America/New_York",
            "America/Phoenix", "America/Sao_Paulo",
            "America/Toronto", "Asia/Dubai",
            "Asia/Kolkata", "Asia/Shanghai",
            "Asia/Singapore", "Asia/Tokyo",
            "Australia/Sydney", "Europe/Berlin",
            "Europe/London", "Europe/Moscow",
            "Europe/Paris", "Pacific/Auckland", "UTC"];
        case "unit":
          return ["acre", "bit", "byte", "celsius",
            "centimeter", "day", "degree",
            "fahrenheit", "fluid-ounce", "foot",
            "gallon", "gigabit", "gigabyte", "gram",
            "hectare", "hour", "inch", "kilobit",
            "kilobyte", "kilogram", "kilometer",
            "liter", "megabit", "megabyte", "meter",
            "microsecond", "mile",
            "mile-scandinavian", "milliliter",
            "millimeter", "millisecond", "minute",
            "month", "nanosecond", "ounce", "percent",
            "petabyte", "pound", "second", "stone",
            "terabit", "terabyte", "week", "yard",
            "year"];
        default:
          throw new RangeError(
            "Invalid key: " + key);
      }
    }
  };
  setTag(intlObject, "Intl");
  defGlobal("Intl", intlObject);
  // Locale helpers route through the shared Intl.
  try {
    defMethod(Number.prototype, "toLocaleString",
      function (locales, options) {
        return new numberFormatI.ctor(locales, options)
          .format(Number(this));
      }, 0);
    defMethod(Date.prototype, "toLocaleString",
      function (locales, options) {
        var opts = options || { dateStyle: "short",
          timeStyle: "medium" };
        return new dateTimeFormatI.ctor(locales, opts)
          .format(this);
      }, 0);
    defMethod(Date.prototype, "toLocaleDateString",
      function (locales, options) {
        return new dateTimeFormatI.ctor(locales,
          options).format(this);
      }, 0);
    defMethod(Date.prototype, "toLocaleTimeString",
      function (locales, options) {
        var opts = options || { hour: "numeric",
          minute: "2-digit", second: "2-digit" };
        return new dateTimeFormatI.ctor(locales, opts)
          .format(this);
      }, 0);
    defMethod(String.prototype, "localeCompare",
      function (that, locales, options) {
        return new collatorI.ctor(locales, options)
          .compare(String(this), domString(that));
      }, 1);
  } catch (e) { /* frozen prototypes */ }

  // ---------- worker / SW shaping + reset ----------
  var WINDOW_ONLY = ["Sanitizer", "IdleDetector",
    "EyeDropper", "SubmitEvent", "FormDataEvent",
    "BeforeUnloadEvent", "HashChangeEvent",
    "PopStateEvent", "PageTransitionEvent",
    "StorageEvent", "SecurityPolicyViolationEvent",
    "OTPCredential", "DigitalCredential",
    "IdentityCredential",
    "DocumentPictureInPicture",
    "documentPictureInPicture", "ViewTransition",
    "PerformancePaintTiming",
    "LargestContentfulPaint", "LayoutShift",
    "PerformanceEventTiming",
    "PerformanceLongTaskTiming",
    "TaskAttributionTiming",
    "PerformanceElementTiming",
    "PerformanceServerTiming", "PerformanceTiming",
    "PerformanceNavigation", "PerformanceMemory"];
  var SW_ONLY_DELETE = ["WebTransport",
    "WebTransportError",
    "WebTransportDatagramDuplexStream",
    "WebTransportBidirectionalStream",
    "WebTransportReceiveStream",
    "WebTransportSendStream"].concat(
      tailState.gpuNames);
  function applyWorkerShape(mode) {
    deleteGlobals(WINDOW_ONLY);
    // Stage 1C: GPU* + navigator.gpu hidden in every
    // realm (no adapter host), worker and SW alike.
    deleteGlobals(tailState.gpuNames);
    if (G.navigator) {
      try { delete G.navigator.gpu; } catch (e) {}
      try {
        delete Object.getPrototypeOf(G.navigator).gpu;
      } catch (e) {}
    }
    if (mode === "sw") {
      deleteGlobals(SW_ONLY_DELETE);
      deleteGlobals(["FileReaderSync"]);
    } else {
      defGlobal("FileReaderSync",
        tailState.fileReaderSyncCtor);
    }
    // Navigator singletons live on the (new) worker
    // navigator prototype too.
    if (G.navigator) {
      defNavGetter("locks",
        tailState.lockManagerInstance);
      defNavGetter("scheduling",
        tailState.schedulingInstance);
    }
  }
  Object.defineProperty(G, "__plutoTailApplyWorker",
    { value: applyWorkerShape, writable: true,
      configurable: true });
  if (!isPage) applyWorkerShape(realmKind);
  Object.defineProperty(G, "__plutoResetTail", {
    value: function () {
      tailState.policies = {};
      tailState.policyNames = [];
      tailState.reporting = [];
      tailState.idle = [];
      tailState.activeViewTransition = null;
      if (tailState.locksReset) {
        tailState.locksReset();
      }
      if (tailState.schedulerReset) {
        tailState.schedulerReset();
      }
    },
    writable: true, configurable: true
  });
})();

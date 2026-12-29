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
// reads Blob bytes synchronously in workers; Intl
// was one shared en-US implementation here, now
// intl_family.js (real multi-locale, see below);
// startViewTransition runs the update callback and
// settles ready/finished (no visual transition).
// (Stage 1C supersedes the IdleDetector/EyeDropper/
// DocumentPictureInPicture/WebGPU presence described
// in the probe notes above: all hidden, see HONESTY
// RULE. Intl moved to intl_family.js 2026-12-29:
// supportedLocalesOf/resolvedOptions now report the
// locales its data really formats.)
//
// HONESTY RULE: no QUIC host (WebTransport ready/closed
// reject, streams never connect), no OTP/digital-
// credential host. Stage 1C: IdleDetector, EyeDropper,
// DocumentPictureInPicture (+ documentPictureInPicture)
// and WebGPU (navigator.gpu + GPU*) are NOT exposed at
// all — presence alone sent sites down paths that
// always denied/rejected/resolved-null instead of their
// fallback. Implementations stay internal for host
// wiring. Intl honesty lives in intl_family.js.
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

  // ---------- Intl: moved ----------
  // The en-US-only Intl that lived here (R17/Stage 1C)
  // is superseded by intl_family.js (tok-js
  // runtime/intl.js verbatim, real multi-locale data),
  // installed after this file in both engines
  // (api178.rs last; tok prelude parts 49-52). It also
  // owns Number/BigInt/Date toLocaleString and String
  // localeCompare now.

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

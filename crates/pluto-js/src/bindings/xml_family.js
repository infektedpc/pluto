// SOAP family (round R2, Erin 2026-12-18): DOMParser /
// XMLSerializer / XMLDocument + XML node surface / XPath
// basics / XHR responseXML parsing hook.
//
// ONE implementation, run verbatim in both engines (the
// webgl.js / indexed_db.js precedent): QuickJS installs it
// after api178.js (bindings/api178.rs), tok-js evals it as
// prelude part 13 (build.rs). Differential identity is by
// construction; the host DOM (HTML document/elements) is
// only touched through its public JS surface, so a SOAP
// envelope built with document.createElementNS serializes
// the same in both engines, and a parsed XML tree is pure
// JS objects chained on the real Node/Element/Document
// prototypes (instanceof works, host methods are shadowed
// by XML implementations on the XML prototypes).
//
// Parser: namespace-aware well-formedness, predefined +
// numeric + internal-DTD entities with a hard expansion
// budget (billion-laughs bounded), external entities /
// external DTD subsets are NEVER fetched (XXE-safe: an
// external entity reference is a parsererror document).
// Malformed input yields a parsererror document
// (http://www.mozilla.org/newlayout/xml/parsererror.xml),
// never a throw, per DOMParser spec shape.
(function () {
  "use strict";
  var G = globalThis;
  // Note: G.document itself may throw at install time
  // (QuickJS installs before a DOM host attaches), so the
  // guard is on the interface globals only; host-document
  // patches are applied lazily (ensureHostPatches).
  if (typeof G.Node === "undefined" ||
      typeof G.Element === "undefined" ||
      typeof G.Document === "undefined") {
    return; // worker realms: no DOMParser surface (spec)
  }
  function hostDocument() {
    var doc = null;
    try { doc = G.document || null; } catch (e) { doc = null; }
    return doc;
  }
  var HTML_NS = "http://www.w3.org/1999/xhtml";
  var SVG_NS = "http://www.w3.org/2000/svg";
  var XML_NS = "http://www.w3.org/XML/1998/namespace";
  var XMLNS_NS = "http://www.w3.org/2000/xmlns/";
  var PARSERERROR_NS =
    "http://www.mozilla.org/newlayout/xml/parsererror.xml";
  var EXPANSION_BUDGET = 100000; // chars, entity expansion
  var MAX_DEPTH = 512;

  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, configurable: true,
      enumerable: false
    });
  }
  function defMethod(proto, name, fn) {
    Object.defineProperty(proto, name, {
      value: fn, writable: true, configurable: true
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
  function domError(name, message) {
    if (typeof G.DOMException === "function") {
      return new G.DOMException(message, name);
    }
    var e = new Error(message);
    e.name = name;
    return e;
  }
  function brandError(what) {
    return new TypeError(what + " called on incompatible " +
      "receiver");
  }
  function illegalCtor(name, proto) {
    var ctor = function () {
      throw new TypeError(name + " constructor: " +
        "Illegal constructor");
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    Object.defineProperty(proto, Symbol.toStringTag, {
      value: name, configurable: true
    });
    return ctor;
  }
  function realCtor(name, proto, impl) {
    var ctor = function () {
      if (!(this instanceof ctor)) {
        throw new TypeError(name + " constructor requires new");
      }
      return impl.apply(this, arguments);
    };
    Object.defineProperty(ctor, "name", { value: name });
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, configurable: true
    });
    Object.defineProperty(proto, Symbol.toStringTag, {
      value: name, configurable: true
    });
    return ctor;
  }

  // ---------- XML node model ----------
  var records = new WeakMap(); // node object -> record
  function recOf(node) {
    return (node && typeof node === "object")
      ? records.get(node) : undefined;
  }
  function isXmlNode(node) { return !!recOf(node); }

  var NodeProto = G.Node.prototype;
  var ElementProto = G.Element.prototype;
  var DocumentProto = G.Document.prototype;
  var TextProto = G.Text ? G.Text.prototype : NodeProto;
  var CommentProto = G.Comment ? G.Comment.prototype : TextProto;
  var FragmentProto = G.DocumentFragment
    ? G.DocumentFragment.prototype : NodeProto;

  function xmlProto(base, tag) {
    var proto = Object.create(base);
    Object.defineProperty(proto, Symbol.toStringTag, {
      value: tag, configurable: true
    });
    return proto;
  }
  var XmlElementProto = xmlProto(ElementProto, "Element");
  var XmlDocumentProto = xmlProto(DocumentProto, "XMLDocument");
  var XmlTextProto = xmlProto(TextProto, "Text");
  var XmlCommentProto = xmlProto(CommentProto, "Comment");
  var XmlCdataProto = xmlProto(TextProto, "CDATASection");
  var XmlPiProto = xmlProto(NodeProto, "ProcessingInstruction");
  var XmlAttrProto = xmlProto(NodeProto, "Attr");
  var XmlDoctypeProto = xmlProto(NodeProto, "DocumentType");
  var XmlFragmentProto = xmlProto(FragmentProto,
    "DocumentFragment");

  function makeNode(proto, record) {
    var node = Object.create(proto);
    records.set(node, record);
    record.node = node;
    return node;
  }
  function newRecord(kind, nodeType) {
    return {
      kind: kind, nodeType: nodeType, node: null,
      qname: "", prefix: null, local: null, ns: null,
      data: "", target: "", attrs: [], children: [],
      parent: null, ownerDoc: null, ownerElement: null,
      contentType: "application/xml", url: "about:blank",
      doctypeName: "", publicId: "", systemId: "",
      internalSubset: null
    };
  }
  function splitQName(qname) {
    var at = qname.indexOf(":");
    if (at < 0) return { prefix: null, local: qname };
    return { prefix: qname.slice(0, at),
             local: qname.slice(at + 1) };
  }
  var NAME_RE =
    /^[A-Za-z_\u00C0-\uFFFF][A-Za-z0-9_.\-\u00B7\u00C0-\uFFFF]*$/;
  function isXmlName(name) {
    return typeof name === "string" && NAME_RE.test(name);
  }
  function validateQName(qname) {
    var parts = String(qname).split(":");
    if (parts.length > 2 || !isXmlName(parts[0]) ||
        (parts.length === 2 && !isXmlName(parts[1]))) {
      throw domError("InvalidCharacterError",
        "the qualified name contains an invalid character");
    }
    return splitQName(String(qname));
  }
  // DOM "validate and extract" for createElementNS /
  // setAttributeNS / createAttributeNS.
  function validateNs(namespace, qname) {
    var ns = (namespace === null || namespace === undefined ||
              namespace === "") ? null : String(namespace);
    var parts = validateQName(qname);
    if (parts.prefix && !ns) {
      throw domError("NamespaceError",
        "a prefix requires a namespace");
    }
    if (parts.prefix === "xml" && ns !== XML_NS) {
      throw domError("NamespaceError",
        "the xml prefix must bind to the XML namespace");
    }
    if ((parts.prefix === "xmlns" || qname === "xmlns") &&
        ns !== XMLNS_NS) {
      throw domError("NamespaceError",
        "xmlns must bind to the xmlns namespace");
    }
    if (ns === XMLNS_NS && parts.prefix !== "xmlns" &&
        qname !== "xmlns") {
      throw domError("NamespaceError",
        "the xmlns namespace requires the xmlns prefix");
    }
    return { ns: ns, prefix: parts.prefix, local: parts.local };
  }

  function textOf(record) {
    if (record.nodeType === 3 || record.nodeType === 4 ||
        record.nodeType === 8 || record.nodeType === 7) {
      return record.data;
    }
    var out = "";
    record.children.forEach(function (child) {
      var cr = recOf(child);
      if (cr && cr.nodeType !== 8 && cr.nodeType !== 7) {
        out += textOf(cr);
      }
    });
    return out;
  }
  function descendants(record, out) {
    record.children.forEach(function (child) {
      out.push(child);
      var cr = recOf(child);
      if (cr) descendants(cr, out);
    });
    return out;
  }
  function makeCollection(itemsFn) {
    // HTMLCollection-shaped snapshot-per-access (house
    // childNodes/querySelectorAll are plain Arrays; this
    // keeps length/item/namedItem/iterator/index).
    var target = {};
    function items() { return itemsFn(); }
    function isIndex(prop) {
      if (typeof prop !== "string" || prop === "") return false;
      var n = Number(prop);
      return String(n) === prop && n >= 0 &&
        Math.floor(n) === n && n < 4294967295;
    }
    var proxy = new Proxy(target, {
      get: function (t, prop) {
        if (prop === "length") return items().length;
        if (prop === "item") {
          return function (index) {
            var list = items();
            var i = Number(index) >>> 0;
            return i < list.length ? list[i] : null;
          };
        }
        if (prop === "namedItem") {
          return function (name) {
            var list = items();
            for (var i = 0; i < list.length; i++) {
              var el = list[i];
              if (el.getAttribute &&
                  (el.getAttribute("id") === String(name) ||
                   el.getAttribute("name") === String(name))) {
                return el;
              }
            }
            return null;
          };
        }
        if (prop === Symbol.iterator) {
          return function () {
            var list = items(), i = 0;
            return { next: function () {
              return i < list.length
                ? { value: list[i++], done: false }
                : { value: undefined, done: true };
            } };
          };
        }
        if (prop === Symbol.toStringTag) return "HTMLCollection";
        if (isIndex(prop)) {
          var list2 = items();
          var idx = Number(prop);
          return idx < list2.length ? list2[idx] : undefined;
        }
        return Reflect.get(t, prop);
      },
      has: function (t, prop) {
        if (prop === "length" || prop === "item" ||
            prop === "namedItem") return true;
        if (isIndex(prop)) return Number(prop) < items().length;
        return Reflect.has(t, prop);
      },
      ownKeys: function (t) {
        var keys = [];
        var list = items();
        for (var i = 0; i < list.length; i++) keys.push(String(i));
        Reflect.ownKeys(t).forEach(function (k) {
          if (keys.indexOf(k) < 0) keys.push(k);
        });
        return keys;
      },
      getOwnPropertyDescriptor: function (t, prop) {
        if (isIndex(prop)) {
          var list = items();
          var i = Number(prop);
          if (i < list.length) {
            return { value: list[i], writable: false,
                     enumerable: true, configurable: true };
          }
          return undefined;
        }
        if (prop === "length") {
          return { value: items().length, writable: false,
                   enumerable: true, configurable: true };
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
    });
    return proxy;
  }
  function tagMatches(el, ns, local) {
    var r = recOf(el);
    var elNs, elLocal;
    if (r) { elNs = r.ns; elLocal = r.local; }
    else {
      elNs = el.namespaceURI || null;
      elLocal = el.localName ||
        String(el.tagName || "").toLowerCase();
    }
    if (local !== "*" && elLocal !== local) return false;
    if (ns === "*") return true;
    var want = (ns === null || ns === undefined || ns === "")
      ? null : String(ns);
    return (elNs || null) === want;
  }
  function elementsByTagNs(rootNode, ns, local) {
    var out = [];
    function walk(node) {
      var kids = node.childNodes || [];
      for (var i = 0; i < kids.length; i++) {
        var kid = kids[i];
        if (kid.nodeType === 1) {
          if (tagMatches(kid, ns, local)) out.push(kid);
          walk(kid);
        }
      }
    }
    walk(rootNode);
    return out;
  }
  function elementsByTag(rootNode, tag) {
    var want = String(tag);
    var out = [];
    var isXml = !!recOf(rootNode) &&
      recOf(rootNode).kind !== "htmlwrap";
    function walk(node) {
      var kids = node.childNodes || [];
      for (var i = 0; i < kids.length; i++) {
        var kid = kids[i];
        if (kid.nodeType === 1) {
          var name = isXml ? kid.nodeName
            : String(kid.tagName || "");
          if (want === "*" || name === want ||
              (!isXml && name.toLowerCase() ===
                want.toLowerCase())) {
            out.push(kid);
          }
          walk(kid);
        }
      }
    }
    walk(rootNode);
    return out;
  }

  function setOwnerDoc(record, docNode) {
    record.ownerDoc = docNode;
    record.attrs.forEach(function (a) {
      var ar = recOf(a);
      if (ar) ar.ownerDoc = docNode;
    });
    record.children.forEach(function (c) {
      var cr = recOf(c);
      if (cr) setOwnerDoc(cr, docNode);
    });
  }
  function detach(record) {
    if (record.parent) {
      var pr = recOf(record.parent);
      if (pr) {
        var at = pr.children.indexOf(record.node);
        if (at >= 0) pr.children.splice(at, 1);
      }
      record.parent = null;
    }
  }
  function insertNodes(parentRec, nodes, beforeNode) {
    var flat = [];
    nodes.forEach(function (n) {
      var r = recOf(n);
      if (!r) {
        throw new TypeError("argument is not a Node");
      }
      if (r.nodeType === 11) {
        flat = flat.concat(r.children.slice());
      } else {
        flat.push(n);
      }
    });
    // Hierarchy checks: no cycles, document single root.
    flat.forEach(function (n) {
      var cur = parentRec.node;
      while (cur) {
        if (cur === n) {
          throw domError("HierarchyRequestError",
            "the node cannot be inserted into itself");
        }
        var cr = recOf(cur);
        cur = cr ? cr.parent : null;
      }
      var r = recOf(n);
      if (parentRec.nodeType === 9) {
        if (r.nodeType === 3 || r.nodeType === 4) {
          throw domError("HierarchyRequestError",
            "text cannot be a child of a document");
        }
        if (r.nodeType === 1) {
          var hasRoot = parentRec.children.some(function (c) {
            return c.nodeType === 1 && c !== n;
          });
          if (hasRoot) {
            throw domError("HierarchyRequestError",
              "a document can have only one root element");
          }
        }
        if (r.nodeType === 10 && parentRec.children.some(
            function (c) { return c.nodeType === 10 && c !== n; })) {
          throw domError("HierarchyRequestError",
            "a document can have only one doctype");
        }
      }
      if (r.nodeType === 9 || r.nodeType === 2) {
        throw domError("HierarchyRequestError",
          "this node type cannot be inserted");
      }
    });
    flat.forEach(function (n) {
      var r = recOf(n);
      detach(r);
      r.parent = parentRec.node;
      if (parentRec.nodeType === 9) {
        setOwnerDoc(r, parentRec.node);
      } else if (parentRec.ownerDoc) {
        setOwnerDoc(r, parentRec.ownerDoc);
      }
      var at = beforeNode
        ? parentRec.children.indexOf(beforeNode) : -1;
      if (at < 0) parentRec.children.push(n);
      else parentRec.children.splice(at, 0, n);
    });
    return flat;
  }
  function cloneRecord(record, deep) {
    var copy = newRecord(record.kind, record.nodeType);
    copy.qname = record.qname;
    copy.prefix = record.prefix;
    copy.local = record.local;
    copy.ns = record.ns;
    copy.data = record.data;
    copy.target = record.target;
    copy.contentType = record.contentType;
    copy.url = record.url;
    copy.doctypeName = record.doctypeName;
    copy.publicId = record.publicId;
    copy.systemId = record.systemId;
    copy.internalSubset = record.internalSubset;
    copy.ownerDoc = record.nodeType === 9
      ? null : record.ownerDoc;
    var proto = protoFor(record);
    var node = makeNode(proto, copy);
    record.attrs.forEach(function (a) {
      var ar = recOf(a);
      var attrCopy = cloneRecord(ar, false);
      var acr = recOf(attrCopy);
      acr.ownerElement = node;
      acr.ownerDoc = copy.ownerDoc;
      copy.attrs.push(attrCopy);
    });
    if (deep) {
      record.children.forEach(function (c) {
        var childCopy = cloneRecord(recOf(c), true);
        var ccr = recOf(childCopy);
        ccr.parent = node;
        if (copy.nodeType === 9) setOwnerDoc(ccr, node);
        copy.children.push(childCopy);
      });
    }
    return node;
  }
  function protoFor(record) {
    switch (record.nodeType) {
      case 1: return XmlElementProto;
      case 2: return XmlAttrProto;
      case 3: return XmlTextProto;
      case 4: return XmlCdataProto;
      case 7: return XmlPiProto;
      case 8: return XmlCommentProto;
      case 9: return XmlDocumentProto;
      case 10: return XmlDoctypeProto;
      case 11: return XmlFragmentProto;
      default: return NodeProto;
    }
  }
  function nodeNameOf(record) {
    switch (record.nodeType) {
      case 1: case 2: return record.qname;
      case 3: return "#text";
      case 4: return "#cdata-section";
      case 7: return record.target;
      case 8: return "#comment";
      case 9: return "#document";
      case 10: return record.doctypeName;
      case 11: return "#document-fragment";
      default: return record.qname;
    }
  }
  function requireRec(self, what) {
    var r = recOf(self);
    if (!r) throw brandError(what);
    return r;
  }
  function siblingOf(record, step, elementsOnly) {
    if (!record.parent) return null;
    var pr = recOf(record.parent);
    if (!pr) return null;
    var at = pr.children.indexOf(record.node);
    for (var i = at + step; i >= 0 && i < pr.children.length;
         i += step) {
      var sib = pr.children[i];
      if (!elementsOnly || sib.nodeType === 1) return sib;
    }
    return null;
  }
  function installNodeMembers(proto) {
    defGetter(proto, "nodeType", function () {
      return requireRec(this, "Node.nodeType").nodeType;
    });
    defGetter(proto, "nodeName", function () {
      return nodeNameOf(requireRec(this, "Node.nodeName"));
    });
    defAccessor(proto, "nodeValue",
      function () {
        var r = requireRec(this, "Node.nodeValue");
        if (r.nodeType === 2) return r.data;
        if (r.nodeType === 3 || r.nodeType === 4 ||
            r.nodeType === 7 || r.nodeType === 8) return r.data;
        return null;
      },
      function (v) {
        var r = requireRec(this, "Node.nodeValue");
        if (r.nodeType === 2 || r.nodeType === 3 ||
            r.nodeType === 4 || r.nodeType === 7 ||
            r.nodeType === 8) {
          r.data = (v === null || v === undefined)
            ? "" : String(v);
        }
      });
    defGetter(proto, "namespaceURI", function () {
      return requireRec(this, "Node.namespaceURI").ns;
    });
    defGetter(proto, "prefix", function () {
      return requireRec(this, "Node.prefix").prefix;
    });
    defGetter(proto, "localName", function () {
      return requireRec(this, "Node.localName").local;
    });
    defGetter(proto, "ownerDocument", function () {
      var r = requireRec(this, "Node.ownerDocument");
      return r.nodeType === 9 ? null : r.ownerDoc;
    });
    defGetter(proto, "parentNode", function () {
      return requireRec(this, "Node.parentNode").parent;
    });
    defGetter(proto, "parentElement", function () {
      var p = requireRec(this, "Node.parentElement").parent;
      return (p && p.nodeType === 1) ? p : null;
    });
    defGetter(proto, "childNodes", function () {
      return requireRec(this, "Node.childNodes").children.slice();
    });
    defGetter(proto, "firstChild", function () {
      var kids = requireRec(this, "Node.firstChild").children;
      return kids.length ? kids[0] : null;
    });
    defGetter(proto, "lastChild", function () {
      var kids = requireRec(this, "Node.lastChild").children;
      return kids.length ? kids[kids.length - 1] : null;
    });
    defGetter(proto, "nextSibling", function () {
      return siblingOf(requireRec(this, "Node.nextSibling"),
        1, false);
    });
    defGetter(proto, "previousSibling", function () {
      return siblingOf(requireRec(this, "Node.previousSibling"),
        -1, false);
    });
    defGetter(proto, "nextElementSibling", function () {
      return siblingOf(
        requireRec(this, "Node.nextElementSibling"), 1, true);
    });
    defGetter(proto, "previousElementSibling", function () {
      return siblingOf(
        requireRec(this, "Node.previousElementSibling"),
        -1, true);
    });
    defGetter(proto, "isConnected", function () {
      var r = requireRec(this, "Node.isConnected");
      var cur = r;
      while (cur.parent) cur = recOf(cur.parent);
      return cur.nodeType === 9;
    });
    defAccessor(proto, "textContent",
      function () {
        var r = requireRec(this, "Node.textContent");
        if (r.nodeType === 10) return null;
        if (r.nodeType === 2) return r.data;
        return textOf(r);
      },
      function (v) {
        var r = requireRec(this, "Node.textContent");
        var text = (v === null || v === undefined)
          ? "" : String(v);
        if (r.nodeType === 3 || r.nodeType === 4 ||
            r.nodeType === 7 || r.nodeType === 8 ||
            r.nodeType === 2) {
          r.data = text;
          return;
        }
        r.children.forEach(function (c) {
          var cr = recOf(c);
          if (cr) cr.parent = null;
        });
        r.children = [];
        if (text !== "") {
          var doc = r.nodeType === 9 ? r.node : r.ownerDoc;
          var t = makeText(doc, text);
          var tr = recOf(t);
          tr.parent = r.node;
          r.children.push(t);
        }
      });
    defMethod(proto, "appendChild", function (child) {
      var r = requireRec(this, "Node.appendChild");
      insertNodes(r, [child], null);
      return child;
    });
    defMethod(proto, "insertBefore", function (child, before) {
      var r = requireRec(this, "Node.insertBefore");
      if (before !== null && before !== undefined &&
          r.children.indexOf(before) < 0) {
        throw domError("NotFoundError",
          "the reference node is not a child");
      }
      insertNodes(r, [child], before || null);
      return child;
    });
    defMethod(proto, "removeChild", function (child) {
      var r = requireRec(this, "Node.removeChild");
      var at = r.children.indexOf(child);
      if (at < 0) {
        throw domError("NotFoundError",
          "the node is not a child");
      }
      r.children.splice(at, 1);
      recOf(child).parent = null;
      return child;
    });
    defMethod(proto, "replaceChild", function (node, child) {
      var r = requireRec(this, "Node.replaceChild");
      if (r.children.indexOf(child) < 0) {
        throw domError("NotFoundError",
          "the node is not a child");
      }
      insertNodes(r, [node], child);
      var at = r.children.indexOf(child);
      if (at >= 0) r.children.splice(at, 1);
      recOf(child).parent = null;
      return child;
    });
    defMethod(proto, "append", function () {
      var r = requireRec(this, "ParentNode.append");
      var nodes = [];
      for (var i = 0; i < arguments.length; i++) {
        nodes.push(toNode(r, arguments[i]));
      }
      insertNodes(r, nodes, null);
    });
    defMethod(proto, "prepend", function () {
      var r = requireRec(this, "ParentNode.prepend");
      var nodes = [];
      for (var i = 0; i < arguments.length; i++) {
        nodes.push(toNode(r, arguments[i]));
      }
      insertNodes(r, nodes,
        r.children.length ? r.children[0] : null);
    });
    defMethod(proto, "remove", function () {
      var r = requireRec(this, "ChildNode.remove");
      detach(r);
    });
    defMethod(proto, "before", function () {
      var r = requireRec(this, "ChildNode.before");
      if (!r.parent) return;
      var pr = recOf(r.parent);
      var nodes = [];
      for (var i = 0; i < arguments.length; i++) {
        nodes.push(toNode(pr, arguments[i]));
      }
      insertNodes(pr, nodes, r.node);
    });
    defMethod(proto, "after", function () {
      var r = requireRec(this, "ChildNode.after");
      if (!r.parent) return;
      var pr = recOf(r.parent);
      var nodes = [];
      for (var i = 0; i < arguments.length; i++) {
        nodes.push(toNode(pr, arguments[i]));
      }
      insertNodes(pr, nodes, siblingOf(r, 1, false));
    });
    defMethod(proto, "replaceWith", function () {
      var r = requireRec(this, "ChildNode.replaceWith");
      if (!r.parent) return;
      var pr = recOf(r.parent);
      var nodes = [];
      for (var i = 0; i < arguments.length; i++) {
        nodes.push(toNode(pr, arguments[i]));
      }
      insertNodes(pr, nodes, r.node);
      detach(r);
    });
    defMethod(proto, "cloneNode", function (deep) {
      var r = requireRec(this, "Node.cloneNode");
      return cloneRecord(r, !!deep);
    });
    defMethod(proto, "contains", function (other) {
      var r = requireRec(this, "Node.contains");
      if (!other || typeof other !== "object") return false;
      var cur = other;
      while (cur) {
        if (cur === r.node) return true;
        var cr = recOf(cur);
        cur = cr ? cr.parent : null;
      }
      return false;
    });
    defMethod(proto, "hasChildNodes", function () {
      return requireRec(this, "Node.hasChildNodes")
        .children.length > 0;
    });
    defMethod(proto, "getRootNode", function () {
      var r = requireRec(this, "Node.getRootNode");
      var cur = r;
      while (cur.parent) cur = recOf(cur.parent);
      return cur.node;
    });
    defMethod(proto, "normalize", function () {
      var r = requireRec(this, "Node.normalize");
      normalizeRec(r);
    });
    defMethod(proto, "compareDocumentPosition",
      function (other) {
        var r = requireRec(this,
          "Node.compareDocumentPosition");
        if (other === r.node) return 0;
        var or = recOf(other);
        if (!or) return 1 | 32 | 2;
        function chain(rec) {
          var out = [];
          var cur = rec;
          while (cur) {
            out.push(cur.node);
            cur = cur.parent ? recOf(cur.parent) : null;
          }
          return out;
        }
        var a = chain(r), b = chain(or);
        if (a[a.length - 1] !== b[b.length - 1]) {
          return 1 | 32 | 2;
        }
        if (b.indexOf(r.node) >= 0) return 16 | 4;
        if (a.indexOf(other) >= 0) return 8 | 2;
        var order = [];
        (function walk(rec) {
          order.push(rec.node);
          rec.children.forEach(function (c) {
            walk(recOf(c));
          });
        })(recOf(a[a.length - 1]));
        return order.indexOf(r.node) < order.indexOf(other)
          ? 4 : 2;
      });
    // ParentNode element views.
    defGetter(proto, "children", function () {
      var r = requireRec(this, "ParentNode.children");
      return makeCollection(function () {
        return r.children.filter(function (c) {
          return c.nodeType === 1;
        });
      });
    });
    defGetter(proto, "childElementCount", function () {
      return requireRec(this, "ParentNode.childElementCount")
        .children.filter(function (c) {
          return c.nodeType === 1;
        }).length;
    });
    defGetter(proto, "firstElementChild", function () {
      var kids = requireRec(this,
        "ParentNode.firstElementChild").children;
      for (var i = 0; i < kids.length; i++) {
        if (kids[i].nodeType === 1) return kids[i];
      }
      return null;
    });
    defGetter(proto, "lastElementChild", function () {
      var kids = requireRec(this,
        "ParentNode.lastElementChild").children;
      for (var i = kids.length - 1; i >= 0; i--) {
        if (kids[i].nodeType === 1) return kids[i];
      }
      return null;
    });
  }
  function toNode(parentRec, value) {
    if (value && typeof value === "object" && recOf(value)) {
      return value;
    }
    var doc = parentRec.nodeType === 9
      ? parentRec.node : parentRec.ownerDoc;
    return makeText(doc, String(value));
  }
  function normalizeRec(record) {
    var merged = [];
    record.children.forEach(function (child) {
      var cr = recOf(child);
      if (cr.nodeType === 3 && cr.data === "") {
        cr.parent = null;
        return;
      }
      var last = merged[merged.length - 1];
      if (cr.nodeType === 3 && last &&
          recOf(last).nodeType === 3) {
        recOf(last).data += cr.data;
        cr.parent = null;
        return;
      }
      merged.push(child);
    });
    record.children = merged;
    merged.forEach(function (child) {
      normalizeRec(recOf(child));
    });
  }
  function makeText(docNode, data) {
    var r = newRecord("text", 3);
    r.data = String(data);
    r.ownerDoc = docNode || null;
    return makeNode(XmlTextProto, r);
  }
  function makeComment(docNode, data) {
    var r = newRecord("comment", 8);
    r.data = String(data);
    r.ownerDoc = docNode || null;
    return makeNode(XmlCommentProto, r);
  }
  function makeCdata(docNode, data) {
    var r = newRecord("cdata", 4);
    r.data = String(data);
    r.ownerDoc = docNode || null;
    return makeNode(XmlCdataProto, r);
  }
  function makePi(docNode, target, data) {
    var r = newRecord("pi", 7);
    r.target = String(target);
    r.data = String(data);
    r.ownerDoc = docNode || null;
    return makeNode(XmlPiProto, r);
  }
  function makeAttr(docNode, ns, qname, value) {
    var parts = splitQName(qname);
    var r = newRecord("attr", 2);
    r.qname = qname;
    r.prefix = parts.prefix;
    r.local = parts.local;
    r.ns = ns || null;
    r.data = value === undefined ? "" : String(value);
    r.ownerDoc = docNode || null;
    return makeNode(XmlAttrProto, r);
  }
  function makeElement(docNode, ns, qname) {
    var parts = splitQName(qname);
    var r = newRecord("element", 1);
    r.qname = qname;
    r.prefix = parts.prefix;
    r.local = parts.local;
    r.ns = ns || null;
    r.ownerDoc = docNode || null;
    return makeNode(XmlElementProto, r);
  }
  function makeDoctype(docNode, name, publicId, systemId) {
    var r = newRecord("doctype", 10);
    r.doctypeName = String(name);
    r.publicId = publicId || "";
    r.systemId = systemId || "";
    r.ownerDoc = docNode || null;
    return makeNode(XmlDoctypeProto, r);
  }

  // ---------- element / attr / character-data members ----------
  function findAttr(record, ns, local) {
    for (var i = 0; i < record.attrs.length; i++) {
      var ar = recOf(record.attrs[i]);
      if (ar.local === local && (ar.ns || null) === (ns || null)) {
        return record.attrs[i];
      }
    }
    return null;
  }
  function findAttrByQName(record, qname) {
    for (var i = 0; i < record.attrs.length; i++) {
      if (recOf(record.attrs[i]).qname === qname) {
        return record.attrs[i];
      }
    }
    return null;
  }
  function setAttrRecord(record, ns, qname, value) {
    var parts = splitQName(qname);
    var existing = findAttr(record, ns, parts.local);
    if (existing) {
      var er = recOf(existing);
      er.qname = qname;
      er.prefix = parts.prefix;
      er.data = String(value);
      return existing;
    }
    var attr = makeAttr(record.ownerDoc, ns, qname, value);
    recOf(attr).ownerElement = record.node;
    record.attrs.push(attr);
    return attr;
  }
  function namedNodeMap(record) {
    var map = {};
    var attrs = record.attrs.slice();
    attrs.forEach(function (attr, i) {
      map[String(i)] = attr;
      map[recOf(attr).qname] = attr;
    });
    Object.defineProperty(map, "length", {
      value: attrs.length, enumerable: true
    });
    Object.defineProperty(map, Symbol.toStringTag, {
      value: "NamedNodeMap", configurable: true
    });
    map.item = function (index) {
      var i = Number(index) >>> 0;
      return i < attrs.length ? attrs[i] : null;
    };
    map.getNamedItem = function (name) {
      return findAttrByQName(record, String(name));
    };
    map.getNamedItemNS = function (ns, local) {
      return findAttr(record,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
    };
    map.setNamedItem = function (attr) {
      return setNamedAttr(record, attr, false);
    };
    map.setNamedItemNS = function (attr) {
      return setNamedAttr(record, attr, true);
    };
    map.removeNamedItem = function (name) {
      var attr = findAttrByQName(record, String(name));
      if (!attr) {
        throw domError("NotFoundError",
          "no attribute with that name");
      }
      removeAttrNode(record, attr);
      return attr;
    };
    map.removeNamedItemNS = function (ns, local) {
      var attr = findAttr(record,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
      if (!attr) {
        throw domError("NotFoundError",
          "no attribute with that name");
      }
      removeAttrNode(record, attr);
      return attr;
    };
    return map;
  }
  function removeAttrNode(record, attr) {
    var at = record.attrs.indexOf(attr);
    if (at >= 0) record.attrs.splice(at, 1);
    recOf(attr).ownerElement = null;
  }
  function setNamedAttr(record, attr, nsAware) {
    var ar = recOf(attr);
    if (!ar || ar.nodeType !== 2) {
      throw new TypeError("argument is not an Attr");
    }
    if (ar.ownerElement && ar.ownerElement !== record.node) {
      throw domError("InUseAttributeError",
        "the attribute is already in use");
    }
    var existing = nsAware
      ? findAttr(record, ar.ns, ar.local)
      : findAttrByQName(record, ar.qname);
    if (existing === attr) return attr;
    if (existing) removeAttrNode(record, existing);
    ar.ownerElement = record.node;
    ar.ownerDoc = record.ownerDoc;
    record.attrs.push(attr);
    return existing || null;
  }
  function installElementMembers() {
    var proto = XmlElementProto;
    defGetter(proto, "tagName", function () {
      return requireRec(this, "Element.tagName").qname;
    });
    defGetter(proto, "attributes", function () {
      return namedNodeMap(requireRec(this, "Element.attributes"));
    });
    [["id", "id"], ["className", "class"]].forEach(
      function (pair) {
        defAccessor(proto, pair[0],
          function () {
            var r = requireRec(this, "Element." + pair[0]);
            var a = findAttr(r, null, pair[1]);
            return a ? recOf(a).data : "";
          },
          function (v) {
            var r = requireRec(this, "Element." + pair[0]);
            setAttrRecord(r, null, pair[1], String(v));
          });
      });
    defMethod(proto, "getAttribute", function (name) {
      var r = requireRec(this, "Element.getAttribute");
      var a = findAttrByQName(r, String(name));
      return a ? recOf(a).data : null;
    });
    defMethod(proto, "setAttribute", function (name, value) {
      var r = requireRec(this, "Element.setAttribute");
      validateQName(String(name));
      setAttrRecord(r, null, String(name), String(value));
    });
    defMethod(proto, "removeAttribute", function (name) {
      var r = requireRec(this, "Element.removeAttribute");
      var a = findAttrByQName(r, String(name));
      if (a) removeAttrNode(r, a);
    });
    defMethod(proto, "hasAttribute", function (name) {
      var r = requireRec(this, "Element.hasAttribute");
      return !!findAttrByQName(r, String(name));
    });
    defMethod(proto, "toggleAttribute", function (name, force) {
      var r = requireRec(this, "Element.toggleAttribute");
      validateQName(String(name));
      var a = findAttrByQName(r, String(name));
      var want = force === undefined ? !a : !!force;
      if (want && !a) setAttrRecord(r, null, String(name), "");
      if (!want && a) removeAttrNode(r, a);
      return want;
    });
    defMethod(proto, "getAttributeNames", function () {
      var r = requireRec(this, "Element.getAttributeNames");
      return r.attrs.map(function (a) { return recOf(a).qname; });
    });
    defMethod(proto, "getAttributeNS", function (ns, local) {
      var r = requireRec(this, "Element.getAttributeNS");
      var a = findAttr(r,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
      return a ? recOf(a).data : null;
    });
    defMethod(proto, "setAttributeNS",
      function (ns, qname, value) {
        var r = requireRec(this, "Element.setAttributeNS");
        var v = validateNs(ns, String(qname));
        setAttrRecord(r, v.ns, String(qname), String(value));
      });
    defMethod(proto, "removeAttributeNS", function (ns, local) {
      var r = requireRec(this, "Element.removeAttributeNS");
      var a = findAttr(r,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
      if (a) removeAttrNode(r, a);
    });
    defMethod(proto, "hasAttributeNS", function (ns, local) {
      var r = requireRec(this, "Element.hasAttributeNS");
      return !!findAttr(r,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
    });
    defMethod(proto, "getAttributeNode", function (name) {
      var r = requireRec(this, "Element.getAttributeNode");
      return findAttrByQName(r, String(name));
    });
    defMethod(proto, "getAttributeNodeNS", function (ns, local) {
      var r = requireRec(this, "Element.getAttributeNodeNS");
      return findAttr(r,
        (ns === null || ns === undefined || ns === "")
          ? null : String(ns), String(local));
    });
    defMethod(proto, "setAttributeNode", function (attr) {
      return setNamedAttr(
        requireRec(this, "Element.setAttributeNode"),
        attr, false);
    });
    defMethod(proto, "setAttributeNodeNS", function (attr) {
      return setNamedAttr(
        requireRec(this, "Element.setAttributeNodeNS"),
        attr, true);
    });
    defMethod(proto, "removeAttributeNode", function (attr) {
      var r = requireRec(this, "Element.removeAttributeNode");
      if (r.attrs.indexOf(attr) < 0) {
        throw domError("NotFoundError",
          "the attribute is not on this element");
      }
      removeAttrNode(r, attr);
      return attr;
    });
    defMethod(proto, "hasAttributes", function () {
      return requireRec(this, "Element.hasAttributes")
        .attrs.length > 0;
    });
    defMethod(proto, "getElementsByTagName", function (tag) {
      var r = requireRec(this, "Element.getElementsByTagName");
      return makeCollection(function () {
        return elementsByTag(r.node, tag);
      });
    });
    defMethod(proto, "getElementsByTagNameNS",
      function (ns, local) {
        var r = requireRec(this,
          "Element.getElementsByTagNameNS");
        return makeCollection(function () {
          return elementsByTagNs(r.node, ns, String(local));
        });
      });
    defMethod(proto, "getElementsByClassName",
      function (classes) {
        var r = requireRec(this,
          "Element.getElementsByClassName");
        return makeCollection(function () {
          return elementsByClass(r.node, classes);
        });
      });
    defMethod(proto, "querySelector", function (selector) {
      var r = requireRec(this, "Element.querySelector");
      var found = queryAll(r.node, selector);
      return found.length ? found[0] : null;
    });
    defMethod(proto, "querySelectorAll", function (selector) {
      var r = requireRec(this, "Element.querySelectorAll");
      return queryAll(r.node, selector);
    });
    defMethod(proto, "matches", function (selector) {
      requireRec(this, "Element.matches");
      return matchesSelector(this, selector);
    });
    defMethod(proto, "closest", function (selector) {
      requireRec(this, "Element.closest");
      var cur = this;
      while (cur && cur.nodeType === 1) {
        if (matchesSelector(cur, selector)) return cur;
        cur = cur.parentElement;
      }
      return null;
    });
    defAccessor(proto, "innerHTML",
      function () {
        var r = requireRec(this, "Element.innerHTML");
        return r.children.map(function (c) {
          return serializeNode(c, scopeOf(r));
        }).join("");
      },
      function (v) {
        var r = requireRec(this, "Element.innerHTML");
        var nodes = parseFragment(String(v), r);
        r.children.forEach(function (c) {
          recOf(c).parent = null;
        });
        r.children = [];
        insertNodes(r, nodes, null);
      });
    defAccessor(proto, "outerHTML",
      function () {
        var r = requireRec(this, "Element.outerHTML");
        var scope = r.parent ? scopeOf(recOf(r.parent)) : {};
        return serializeNode(r.node, scope);
      },
      function (v) {
        var r = requireRec(this, "Element.outerHTML");
        if (!r.parent) {
          throw domError("NoModificationAllowedError",
            "the element has no parent");
        }
        var pr = recOf(r.parent);
        var nodes = parseFragment(String(v), pr);
        insertNodes(pr, nodes, r.node);
        detach(r);
      });
  }
  function elementsByClass(rootNode, classes) {
    var want = String(classes).split(/\s+/).filter(Boolean);
    if (!want.length) return [];
    return elementsByTag(rootNode, "*").filter(function (el) {
      var have = String(el.getAttribute("class") || "")
        .split(/\s+/);
      return want.every(function (c) {
        return have.indexOf(c) >= 0;
      });
    });
  }
  // Small selector engine for XML trees: tag, *, #id, .class,
  // [attr], [attr=value], descendant, child >, comma groups.
  function parseSelector(selector) {
    var groups = String(selector).split(",").map(function (g) {
      return g.trim();
    }).filter(Boolean);
    if (!groups.length) {
      throw domError("SyntaxError", "invalid selector");
    }
    return groups.map(function (group) {
      var parts = [];
      var rest = group;
      var combinator = " ";
      while (rest.length) {
        rest = rest.replace(/^\s+/, "");
        if (rest.charAt(0) === ">") {
          combinator = ">";
          rest = rest.slice(1).replace(/^\s+/, "");
        }
        var m = /^(\*|[A-Za-z_][\w-]*(?::(?:[A-Za-z_][\w-]*|\*))?)?((?:[#.][\w-]+|\[[^\]]*\])*)/.exec(rest);
        if (!m || (!m[1] && !m[2])) {
          throw domError("SyntaxError",
            "invalid selector: " + selector);
        }
        parts.push({ combinator: combinator, tag: m[1] || "*",
                     rest: m[2] || "" });
        combinator = " ";
        rest = rest.slice(m[0].length);
      }
      return parts;
    });
  }
  function matchesCompound(el, part) {
    if (part.tag !== "*") {
      var r = recOf(el);
      var name = r ? r.qname : String(el.tagName || "");
      var local = r ? r.local : el.localName;
      if (name !== part.tag && local !== part.tag) return false;
    }
    var rest = part.rest;
    var m;
    while (rest.length) {
      if ((m = /^#([\w-]+)/.exec(rest))) {
        if (el.getAttribute("id") !== m[1]) return false;
      } else if ((m = /^\.([\w-]+)/.exec(rest))) {
        var have = String(el.getAttribute("class") || "")
          .split(/\s+/);
        if (have.indexOf(m[1]) < 0) return false;
      } else if ((m = /^\[([\w:.-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\]]*)))?\]/.exec(rest))) {
        var value = el.getAttribute(m[1]);
        if (value === null) return false;
        var want = m[2] !== undefined ? m[2]
          : (m[3] !== undefined ? m[3] : m[4]);
        if (want !== undefined && value !== want.trim()) {
          return false;
        }
      } else {
        throw domError("SyntaxError", "invalid selector");
      }
      rest = rest.slice(m[0].length);
    }
    return true;
  }
  function matchesSelector(el, selector) {
    var groups = parseSelector(selector);
    return groups.some(function (parts) {
      var at = parts.length - 1;
      if (!matchesCompound(el, parts[at])) return false;
      var cur = el;
      while (at > 0) {
        var combinator = parts[at].combinator;
        at--;
        if (combinator === ">") {
          cur = cur.parentElement;
          if (!cur || !matchesCompound(cur, parts[at])) {
            return false;
          }
        } else {
          cur = cur.parentElement;
          var found = null;
          while (cur) {
            if (matchesCompound(cur, parts[at])) {
              found = cur;
              break;
            }
            cur = cur.parentElement;
          }
          if (!found) return false;
          cur = found;
        }
      }
      return true;
    });
  }
  function queryAll(rootNode, selector) {
    parseSelector(selector); // validate first
    return elementsByTag(rootNode, "*").filter(function (el) {
      return matchesSelector(el, selector);
    });
  }
  function installCharacterData(proto) {
    defAccessor(proto, "data",
      function () {
        return requireRec(this, "CharacterData.data").data;
      },
      function (v) {
        requireRec(this, "CharacterData.data").data =
          String(v);
      });
    defGetter(proto, "length", function () {
      return requireRec(this, "CharacterData.length")
        .data.length;
    });
    defMethod(proto, "substringData", function (offset, count) {
      var r = requireRec(this, "CharacterData.substringData");
      var at = Number(offset) >>> 0;
      if (at > r.data.length) {
        throw domError("IndexSizeError", "offset out of range");
      }
      return r.data.slice(at, at + (Number(count) >>> 0));
    });
    defMethod(proto, "appendData", function (data) {
      requireRec(this, "CharacterData.appendData").data +=
        String(data);
    });
    defMethod(proto, "insertData", function (offset, data) {
      var r = requireRec(this, "CharacterData.insertData");
      var at = Number(offset) >>> 0;
      if (at > r.data.length) {
        throw domError("IndexSizeError", "offset out of range");
      }
      r.data = r.data.slice(0, at) + String(data) +
        r.data.slice(at);
    });
    defMethod(proto, "deleteData", function (offset, count) {
      var r = requireRec(this, "CharacterData.deleteData");
      var at = Number(offset) >>> 0;
      if (at > r.data.length) {
        throw domError("IndexSizeError", "offset out of range");
      }
      r.data = r.data.slice(0, at) +
        r.data.slice(at + (Number(count) >>> 0));
    });
    defMethod(proto, "replaceData",
      function (offset, count, data) {
        var r = requireRec(this, "CharacterData.replaceData");
        var at = Number(offset) >>> 0;
        if (at > r.data.length) {
          throw domError("IndexSizeError",
            "offset out of range");
        }
        r.data = r.data.slice(0, at) + String(data) +
          r.data.slice(at + (Number(count) >>> 0));
      });
  }
  function installAttrMembers() {
    var proto = XmlAttrProto;
    defGetter(proto, "name", function () {
      return requireRec(this, "Attr.name").qname;
    });
    defAccessor(proto, "value",
      function () {
        return requireRec(this, "Attr.value").data;
      },
      function (v) {
        requireRec(this, "Attr.value").data = String(v);
      });
    defGetter(proto, "ownerElement", function () {
      return requireRec(this, "Attr.ownerElement").ownerElement;
    });
    defGetter(proto, "specified", function () { return true; });
  }
  function installPiMembers() {
    defGetter(XmlPiProto, "target", function () {
      return requireRec(this, "ProcessingInstruction.target")
        .target;
    });
  }
  function installDoctypeMembers() {
    defGetter(XmlDoctypeProto, "name", function () {
      return requireRec(this, "DocumentType.name").doctypeName;
    });
    defGetter(XmlDoctypeProto, "publicId", function () {
      return requireRec(this, "DocumentType.publicId").publicId;
    });
    defGetter(XmlDoctypeProto, "systemId", function () {
      return requireRec(this, "DocumentType.systemId").systemId;
    });
    defGetter(XmlDoctypeProto, "internalSubset", function () {
      return requireRec(this, "DocumentType.internalSubset")
        .internalSubset;
    });
  }

  // ---------- document ----------
  function makeDocument(contentType, url) {
    var r = newRecord("document", 9);
    r.contentType = contentType || "application/xml";
    r.url = url || currentUrl();
    return makeNode(XmlDocumentProto, r);
  }
  function currentUrl() {
    var url = "about:blank";
    try {
      url = String(G.location && G.location.href ||
        "about:blank");
    } catch (e) {
      url = "about:blank";
    }
    return url;
  }
  function documentElementOf(record) {
    for (var i = 0; i < record.children.length; i++) {
      if (record.children[i].nodeType === 1) {
        return record.children[i];
      }
    }
    return null;
  }
  function findChildElement(el, local) {
    if (!el) return null;
    var kids = el.childNodes || [];
    for (var i = 0; i < kids.length; i++) {
      if (kids[i].nodeType === 1 &&
          (kids[i].localName === local)) return kids[i];
    }
    return null;
  }
  var implementationCache = new WeakMap();
  function implementationFor(docNode) {
    var cached = implementationCache.get(docNode);
    if (cached) return cached;
    var impl = {};
    Object.defineProperty(impl, Symbol.toStringTag, {
      value: "DOMImplementation", configurable: true
    });
    impl.createDocument = function (ns, qname, doctype) {
      var doc = makeDocument("application/xml");
      var dr = recOf(doc);
      if (doctype) {
        var dt = recOf(doctype);
        if (!dt || dt.nodeType !== 10) {
          throw new TypeError("argument is not a DocumentType");
        }
        if (dt.parent) {
          throw domError("WrongDocumentError",
            "the doctype is already in a document");
        }
        insertNodes(dr, [doctype], null);
      }
      if (qname !== null && qname !== undefined &&
          String(qname) !== "") {
        var v = validateNs(ns, String(qname));
        var root = makeElement(doc, v.ns, String(qname));
        insertNodes(dr, [root], null);
      }
      return doc;
    };
    impl.createDocumentType = function (name, publicId,
                                        systemId) {
      validateQName(String(name));
      return makeDoctype(null, String(name),
        publicId === undefined ? "" : String(publicId),
        systemId === undefined ? "" : String(systemId));
    };
    impl.createHTMLDocument = function (title) {
      return parseHtmlDocument(
        "<!DOCTYPE html><html><head>" +
        (title === undefined ? ""
          : "<title></title>") +
        "</head><body></body></html>",
        title === undefined ? null : String(title));
    };
    impl.hasFeature = function () { return true; };
    implementationCache.set(docNode, impl);
    return impl;
  }
  function installDocumentMembers() {
    var proto = XmlDocumentProto;
    defGetter(proto, "documentElement", function () {
      return documentElementOf(
        requireRec(this, "Document.documentElement"));
    });
    defGetter(proto, "doctype", function () {
      var r = requireRec(this, "Document.doctype");
      for (var i = 0; i < r.children.length; i++) {
        if (r.children[i].nodeType === 10) return r.children[i];
      }
      return null;
    });
    defGetter(proto, "implementation", function () {
      requireRec(this, "Document.implementation");
      return implementationFor(this);
    });
    defGetter(proto, "contentType", function () {
      return requireRec(this, "Document.contentType")
        .contentType;
    });
    defGetter(proto, "URL", function () {
      return requireRec(this, "Document.URL").url;
    });
    defGetter(proto, "documentURI", function () {
      return requireRec(this, "Document.documentURI").url;
    });
    defGetter(proto, "baseURI", function () {
      return requireRec(this, "Document.baseURI").url;
    });
    defGetter(proto, "characterSet", function () {
      return "UTF-8";
    });
    defGetter(proto, "charset", function () { return "UTF-8"; });
    defGetter(proto, "inputEncoding", function () {
      return "UTF-8";
    });
    defGetter(proto, "compatMode", function () {
      return "CSS1Compat";
    });
    defGetter(proto, "readyState", function () {
      return "complete";
    });
    defGetter(proto, "head", function () {
      var r = requireRec(this, "Document.head");
      return findChildElement(documentElementOf(r), "head");
    });
    defGetter(proto, "body", function () {
      var r = requireRec(this, "Document.body");
      return findChildElement(documentElementOf(r), "body");
    });
    defAccessor(proto, "title",
      function () {
        var r = requireRec(this, "Document.title");
        var root = documentElementOf(r);
        var head = findChildElement(root, "head");
        var title = findChildElement(head, "title") ||
          findChildElement(root, "title");
        return title ? title.textContent : "";
      },
      function (v) {
        var r = requireRec(this, "Document.title");
        var root = documentElementOf(r);
        var head = findChildElement(root, "head");
        var title = findChildElement(head, "title");
        if (!title && head) {
          title = makeElement(this, HTML_NS, "title");
          insertNodes(recOf(head), [title],
            head.firstChild);
        }
        if (title) title.textContent = String(v);
      });
    defMethod(proto, "createElement", function (tag) {
      var r = requireRec(this, "Document.createElement");
      validateQName(String(tag));
      return makeElement(r.node, null, String(tag));
    });
    defMethod(proto, "createElementNS", function (ns, qname) {
      var r = requireRec(this, "Document.createElementNS");
      var v = validateNs(ns, String(qname));
      return makeElement(r.node, v.ns, String(qname));
    });
    defMethod(proto, "createTextNode", function (data) {
      var r = requireRec(this, "Document.createTextNode");
      return makeText(r.node, String(data));
    });
    defMethod(proto, "createComment", function (data) {
      var r = requireRec(this, "Document.createComment");
      return makeComment(r.node, String(data));
    });
    defMethod(proto, "createCDATASection", function (data) {
      var r = requireRec(this, "Document.createCDATASection");
      if (String(data).indexOf("]]>") >= 0) {
        throw domError("InvalidCharacterError",
          "CDATA data must not contain ]]>");
      }
      return makeCdata(r.node, String(data));
    });
    defMethod(proto, "createProcessingInstruction",
      function (target, data) {
        var r = requireRec(this,
          "Document.createProcessingInstruction");
        if (!isXmlName(String(target)) ||
            String(target).toLowerCase() === "xml" ||
            String(data).indexOf("?>") >= 0) {
          throw domError("InvalidCharacterError",
            "invalid processing instruction target or data");
        }
        return makePi(r.node, String(target), String(data));
      });
    defMethod(proto, "createDocumentFragment", function () {
      var r = requireRec(this,
        "Document.createDocumentFragment");
      var fr = newRecord("fragment", 11);
      fr.ownerDoc = r.node;
      return makeNode(XmlFragmentProto, fr);
    });
    defMethod(proto, "createAttribute", function (name) {
      var r = requireRec(this, "Document.createAttribute");
      validateQName(String(name));
      return makeAttr(r.node, null, String(name), "");
    });
    defMethod(proto, "createAttributeNS", function (ns, qname) {
      var r = requireRec(this, "Document.createAttributeNS");
      var v = validateNs(ns, String(qname));
      return makeAttr(r.node, v.ns, String(qname), "");
    });
    defMethod(proto, "getElementById", function (id) {
      var r = requireRec(this, "Document.getElementById");
      var want = String(id);
      var all = descendants(r, []);
      for (var i = 0; i < all.length; i++) {
        if (all[i].nodeType === 1 &&
            all[i].getAttribute("id") === want) return all[i];
      }
      return null;
    });
    defMethod(proto, "getElementsByTagName", function (tag) {
      var r = requireRec(this, "Document.getElementsByTagName");
      return makeCollection(function () {
        return elementsByTag(r.node, tag);
      });
    });
    defMethod(proto, "getElementsByTagNameNS",
      function (ns, local) {
        var r = requireRec(this,
          "Document.getElementsByTagNameNS");
        return makeCollection(function () {
          return elementsByTagNs(r.node, ns, String(local));
        });
      });
    defMethod(proto, "getElementsByClassName",
      function (classes) {
        var r = requireRec(this,
          "Document.getElementsByClassName");
        return makeCollection(function () {
          return elementsByClass(r.node, classes);
        });
      });
    defMethod(proto, "querySelector", function (selector) {
      var r = requireRec(this, "Document.querySelector");
      var found = queryAll(r.node, selector);
      return found.length ? found[0] : null;
    });
    defMethod(proto, "querySelectorAll", function (selector) {
      var r = requireRec(this, "Document.querySelectorAll");
      return queryAll(r.node, selector);
    });
    defMethod(proto, "adoptNode", function (node) {
      var r = requireRec(this, "Document.adoptNode");
      var nr = recOf(node);
      if (!nr) throw new TypeError("argument is not a Node");
      detach(nr);
      setOwnerDoc(nr, r.node);
      return node;
    });
    defMethod(proto, "importNode", function (node, deep) {
      var r = requireRec(this, "Document.importNode");
      var nr = recOf(node);
      if (!nr) throw new TypeError("argument is not a Node");
      var copy = cloneRecord(nr, !!deep);
      setOwnerDoc(recOf(copy), r.node);
      return copy;
    });
  }
  [XmlElementProto, XmlDocumentProto, XmlTextProto,
   XmlCommentProto, XmlCdataProto, XmlPiProto, XmlAttrProto,
   XmlDoctypeProto, XmlFragmentProto].forEach(
    installNodeMembers);
  installElementMembers();
  installDocumentMembers();
  installCharacterData(XmlTextProto);
  installCharacterData(XmlCommentProto);
  installCharacterData(XmlCdataProto);
  installCharacterData(XmlPiProto);
  installAttrMembers();
  installPiMembers();
  installDoctypeMembers();
  // Fragment query surface (ParentNode).
  defMethod(XmlFragmentProto, "querySelector",
    function (selector) {
      var r = requireRec(this, "DocumentFragment.querySelector");
      var found = queryAll(r.node, selector);
      return found.length ? found[0] : null;
    });
  defMethod(XmlFragmentProto, "querySelectorAll",
    function (selector) {
      var r = requireRec(this,
        "DocumentFragment.querySelectorAll");
      return queryAll(r.node, selector);
    });
  defMethod(XmlFragmentProto, "getElementById", function (id) {
    var r = requireRec(this, "DocumentFragment.getElementById");
    var all = descendants(r, []);
    for (var i = 0; i < all.length; i++) {
      if (all[i].nodeType === 1 &&
          all[i].getAttribute("id") === String(id)) return all[i];
    }
    return null;
  });

  // ---------- serializer ----------
  // Host-element attribute namespaces (setAttributeNS on the
  // HTML document): the host stores attributes by qualified
  // name; the namespace rides this side table so
  // getAttributeNS / serialization agree in both engines.
  var hostAttrNs = new WeakMap(); // element -> {qname: ns}
  function hostAttrNamespace(el, qname) {
    var table = hostAttrNs.get(el);
    return (table && table[qname]) || null;
  }
  function escapeText(text) {
    return String(text).replace(/&/g, "&amp;")
      .replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/\r/g, "&#13;");
  }
  function escapeAttr(text) {
    return String(text).replace(/&/g, "&amp;")
      .replace(/</g, "&lt;").replace(/"/g, "&quot;")
      .replace(/\t/g, "&#9;").replace(/\n/g, "&#10;")
      .replace(/\r/g, "&#13;");
  }
  function scopeOf(record) {
    // In-scope namespace declarations from ancestors (for
    // innerHTML/outerHTML of a subtree).
    var chain = [];
    var cur = record;
    while (cur) {
      chain.unshift(cur);
      cur = cur.parent ? recOf(cur.parent) : null;
    }
    var scope = {};
    chain.forEach(function (rec) {
      rec.attrs.forEach(function (a) {
        var ar = recOf(a);
        if (ar.qname === "xmlns") scope[""] = ar.data || null;
        else if (ar.prefix === "xmlns") {
          scope[ar.local] = ar.data || null;
        }
      });
      if (rec.nodeType === 1 && rec.ns) {
        scope[rec.prefix || ""] = rec.ns;
      }
    });
    return scope;
  }
  function serializeNode(node, scope) {
    if (!node || typeof node !== "object" ||
        typeof node.nodeType !== "number") {
      throw new TypeError(
        "serializeToString requires a Node");
    }
    scope = scope || {};
    switch (node.nodeType) {
      case 9: case 11: {
        var out = "";
        var kids = node.childNodes || [];
        for (var i = 0; i < kids.length; i++) {
          out += serializeNode(kids[i], scope);
        }
        return out;
      }
      case 10: {
        var dt = "<!DOCTYPE " + node.name;
        if (node.publicId) {
          dt += " PUBLIC \"" + node.publicId + "\" \"" +
            (node.systemId || "") + "\"";
        } else if (node.systemId) {
          dt += " SYSTEM \"" + node.systemId + "\"";
        }
        return dt + ">";
      }
      case 3:
        return escapeText(node.data !== undefined
          ? node.data : node.textContent);
      case 4:
        return "<![CDATA[" +
          String(node.data).split("]]>").join("]]]]><![CDATA[>") +
          "]]>";
      case 8:
        return "<!--" + node.data + "-->";
      case 7:
        return "<?" + node.target +
          (node.data ? " " + node.data : "") + "?>";
      case 2:
        return node.name + "=\"" + escapeAttr(node.value) + "\"";
      case 1:
        return serializeElement(node, scope);
      default:
        return escapeText(node.textContent || "");
    }
  }
  function serializeElement(el, scope) {
    var r = recOf(el);
    var qname, ns, prefix;
    var attrList = []; // {qname, ns, prefix, local, value}
    if (r) {
      qname = r.qname; ns = r.ns; prefix = r.prefix;
      r.attrs.forEach(function (a) {
        var ar = recOf(a);
        attrList.push({ qname: ar.qname, ns: ar.ns,
                        prefix: ar.prefix, local: ar.local,
                        value: ar.data });
      });
    } else {
      ns = el.namespaceURI || null;
      if (ns === HTML_NS) {
        qname = String(el.tagName || "").toLowerCase();
        prefix = null;
        ns = null; // HTML elements serialize unqualified
      } else {
        qname = String(el.tagName || "");
        prefix = el.prefix || null;
      }
      var names = el.getAttributeNames
        ? el.getAttributeNames() : [];
      names.forEach(function (name) {
        var parts = splitQName(name);
        attrList.push({
          qname: name,
          ns: hostAttrNamespace(el, name),
          prefix: parts.prefix, local: parts.local,
          value: el.getAttribute(name) || ""
        });
      });
    }
    var childScope = {};
    Object.keys(scope).forEach(function (k) {
      childScope[k] = scope[k];
    });
    // Explicit xmlns declarations in the attribute list
    // register into scope and are emitted as-is.
    var declared = {};
    attrList.forEach(function (a) {
      if (a.qname === "xmlns") {
        childScope[""] = a.value || null;
        declared[""] = a.value || null;
      } else if (a.prefix === "xmlns") {
        childScope[a.local] = a.value || null;
        declared[a.local] = a.value || null;
      }
    });
    var decls = "";
    function needDecl(pfx, uri) {
      var key = pfx || "";
      if (!uri) {
        // Unqualified element inside a default-ns scope
        // needs xmlns="" to stay unqualified.
        if (key === "" && childScope[""]) {
          decls += " xmlns=\"\"";
          childScope[""] = null;
        }
        return;
      }
      if (childScope[key] !== uri) {
        decls += " xmlns" + (key ? ":" + key : "") + "=\"" +
          escapeAttr(uri) + "\"";
        childScope[key] = uri;
      }
    }
    needDecl(prefix, ns);
    attrList.forEach(function (a) {
      if (a.prefix && a.prefix !== "xmlns" && a.ns) {
        needDecl(a.prefix, a.ns);
      }
    });
    var attrs = "";
    attrList.forEach(function (a) {
      attrs += " " + a.qname + "=\"" + escapeAttr(a.value) +
        "\"";
    });
    var kids = el.childNodes || [];
    if (!kids.length) {
      return "<" + qname + decls + attrs + "/>";
    }
    var inner = "";
    for (var i = 0; i < kids.length; i++) {
      inner += serializeNode(kids[i], childScope);
    }
    return "<" + qname + decls + attrs + ">" + inner +
      "</" + qname + ">";
  }

  // ---------- XML parser ----------
  var PREDEFINED = { amp: "&", lt: "<", gt: ">",
                     quot: "\"", apos: "'" };
  function XmlFail(message) {
    return { __xmlFail: true, message: message };
  }
  function isXmlChar(cp) {
    return cp === 0x9 || cp === 0xA || cp === 0xD ||
      (cp >= 0x20 && cp <= 0xD7FF) ||
      (cp >= 0xE000 && cp <= 0xFFFD) ||
      (cp >= 0x10000 && cp <= 0x10FFFF);
  }
  function charFromCodePoint(cp) {
    if (cp <= 0xFFFF) return String.fromCharCode(cp);
    cp -= 0x10000;
    return String.fromCharCode(0xD800 + (cp >> 10),
      0xDC00 + (cp & 0x3FF));
  }
  function Parser(source) {
    this.s = source;
    this.i = 0;
    this.entities = {}; // name -> {value} | {external:true}
    this.expanded = 0;
    this.doctype = null;
  }
  Parser.prototype.fail = function (message) {
    var before = this.s.slice(0, this.i);
    var line = before.split("\n").length;
    var col = this.i - before.lastIndexOf("\n");
    throw XmlFail(message + " (line " + line +
      ", column " + col + ")");
  };
  Parser.prototype.starts = function (text) {
    return this.s.slice(this.i, this.i + text.length) === text;
  };
  Parser.prototype.skipWs = function () {
    var n = 0;
    while (this.i < this.s.length &&
           " \t\r\n".indexOf(this.s.charAt(this.i)) >= 0) {
      this.i++;
      n++;
    }
    return n;
  };
  Parser.prototype.parseQName = function () {
    var m = /^[A-Za-z_\u00C0-\uFFFF][A-Za-z0-9_.\-\u00B7\u00C0-\uFFFF]*(?::[A-Za-z_\u00C0-\uFFFF][A-Za-z0-9_.\-\u00B7\u00C0-\uFFFF]*)?/
      .exec(this.s.slice(this.i));
    if (!m) this.fail("expected a name");
    this.i += m[0].length;
    return m[0];
  };
  Parser.prototype.expect = function (text) {
    if (!this.starts(text)) this.fail("expected '" + text + "'");
    this.i += text.length;
  };
  // Decode references in a raw text/attribute chunk.
  // inAttr: literal whitespace normalizes to space.
  Parser.prototype.decodeRefs = function (raw, inAttr, depth) {
    depth = depth || 0;
    if (depth > 32) this.fail("entity expansion too deep");
    var out = "";
    var at = 0;
    while (at < raw.length) {
      var amp = raw.indexOf("&", at);
      if (amp < 0) {
        out += this.normalizeChunk(raw.slice(at), inAttr);
        break;
      }
      out += this.normalizeChunk(raw.slice(at, amp), inAttr);
      var semi = raw.indexOf(";", amp);
      if (semi < 0) this.fail("unterminated reference");
      var ref = raw.slice(amp + 1, semi);
      out += this.resolveRef(ref, inAttr, depth);
      at = semi + 1;
    }
    return out;
  };
  Parser.prototype.normalizeChunk = function (chunk, inAttr) {
    var text = chunk.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    if (inAttr) text = text.replace(/[\t\n]/g, " ");
    return text;
  };
  Parser.prototype.resolveRef = function (ref, inAttr, depth) {
    if (ref.charAt(0) === "#") {
      var cp;
      if (ref.charAt(1) === "x" || ref.charAt(1) === "X") {
        if (!/^[0-9A-Fa-f]+$/.test(ref.slice(2))) {
          this.fail("invalid character reference '&" + ref + ";'");
        }
        cp = parseInt(ref.slice(2), 16);
      } else {
        if (!/^[0-9]+$/.test(ref.slice(1))) {
          this.fail("invalid character reference '&" + ref + ";'");
        }
        cp = parseInt(ref.slice(1), 10);
      }
      if (!isXmlChar(cp)) {
        this.fail("character reference to invalid XML " +
          "character '&" + ref + ";'");
      }
      return charFromCodePoint(cp);
    }
    if (!isXmlName(ref)) {
      this.fail("invalid entity reference '&" + ref + ";'");
    }
    if (Object.prototype.hasOwnProperty.call(PREDEFINED, ref)) {
      return PREDEFINED[ref];
    }
    var entity = this.entities[ref];
    if (!entity) {
      this.fail("undefined entity '&" + ref + ";'");
    }
    if (entity.external) {
      // XXE-safe: external entities are never fetched.
      this.fail("external entity '&" + ref +
        ";' is not read");
    }
    this.expanded += entity.value.length;
    if (this.expanded > EXPANSION_BUDGET) {
      this.fail("entity expansion budget exceeded");
    }
    if (inAttr && entity.value.indexOf("<") >= 0) {
      this.fail("entity '&" + ref +
        ";' contains markup in an attribute value");
    }
    return this.decodeRefs(entity.value, inAttr, depth + 1);
  };
  Parser.prototype.parseComment = function (doc) {
    this.expect("<!--");
    var end = this.s.indexOf("-->", this.i);
    if (end < 0) this.fail("unterminated comment");
    var data = this.s.slice(this.i, end);
    if (data.indexOf("--") >= 0 ||
        data.charAt(data.length - 1) === "-") {
      this.fail("'--' is not allowed inside a comment");
    }
    this.i = end + 3;
    return makeComment(doc, this.normalizeChunk(data, false));
  };
  Parser.prototype.parsePi = function (doc) {
    this.expect("<?");
    var target = this.parseQName();
    if (target.indexOf(":") >= 0) {
      this.fail("processing instruction target must not " +
        "contain ':'");
    }
    if (target.toLowerCase() === "xml") {
      this.fail("xml declaration is only allowed at the " +
        "start of the document");
    }
    var data = "";
    if (this.starts("?>")) {
      this.i += 2;
    } else {
      if (!this.skipWs()) {
        this.fail("expected whitespace after PI target");
      }
      var end = this.s.indexOf("?>", this.i);
      if (end < 0) {
        this.fail("unterminated processing instruction");
      }
      data = this.s.slice(this.i, end);
      this.i = end + 2;
    }
    return makePi(doc, target, this.normalizeChunk(data, false));
  };
  Parser.prototype.parseDoctype = function (doc) {
    this.expect("<!DOCTYPE");
    if (!this.skipWs()) this.fail("expected whitespace");
    var name = this.parseQName();
    var publicId = "", systemId = "";
    var hadWs = this.skipWs();
    if (this.starts("SYSTEM") || this.starts("PUBLIC")) {
      if (!hadWs) this.fail("expected whitespace");
      var kind = this.starts("PUBLIC") ? "PUBLIC" : "SYSTEM";
      this.i += kind.length;
      if (!this.skipWs()) this.fail("expected whitespace");
      var first = this.parseLiteral();
      if (kind === "PUBLIC") {
        publicId = first;
        if (!this.skipWs()) this.fail("expected whitespace");
        systemId = this.parseLiteral();
      } else {
        systemId = first;
      }
      this.skipWs();
    }
    var internalSubset = null;
    if (this.s.charAt(this.i) === "[") {
      var start = this.i + 1;
      this.parseInternalSubset();
      internalSubset = this.s.slice(start, this.i - 1);
      this.skipWs();
    }
    this.expect(">");
    var dt = makeDoctype(doc, name, publicId, systemId);
    recOf(dt).internalSubset = internalSubset;
    this.doctype = dt;
    return dt;
  };
  Parser.prototype.parseLiteral = function () {
    var quote = this.s.charAt(this.i);
    if (quote !== "\"" && quote !== "'") {
      this.fail("expected a quoted literal");
    }
    var end = this.s.indexOf(quote, this.i + 1);
    if (end < 0) this.fail("unterminated literal");
    var value = this.s.slice(this.i + 1, end);
    this.i = end + 1;
    return value;
  };
  Parser.prototype.parseInternalSubset = function () {
    this.expect("[");
    for (;;) {
      this.skipWs();
      if (this.i >= this.s.length) {
        this.fail("unterminated internal DTD subset");
      }
      if (this.s.charAt(this.i) === "]") {
        this.i++;
        return;
      }
      if (this.starts("<!--")) {
        this.parseComment(null);
      } else if (this.starts("<?")) {
        this.parsePi(null);
      } else if (this.starts("<!ENTITY")) {
        this.parseEntityDecl();
      } else if (this.starts("<!")) {
        this.skipDecl();
      } else if (this.s.charAt(this.i) === "%") {
        // Parameter-entity reference: never expanded
        // (external parameter entities are an XXE vector).
        var semi = this.s.indexOf(";", this.i);
        if (semi < 0) this.fail("unterminated parameter entity");
        this.i = semi + 1;
      } else {
        this.fail("unexpected content in internal DTD subset");
      }
    }
  };
  Parser.prototype.skipDecl = function () {
    // <!ELEMENT/ATTLIST/NOTATION ...> respecting quotes and
    // parenthesized groups.
    var depth = 0;
    while (this.i < this.s.length) {
      var ch = this.s.charAt(this.i);
      if (ch === "\"" || ch === "'") {
        this.parseLiteral();
        continue;
      }
      if (ch === "(") depth++;
      if (ch === ")") depth--;
      this.i++;
      if (ch === ">" && depth <= 0) return;
    }
    this.fail("unterminated DTD declaration");
  };
  Parser.prototype.parseEntityDecl = function () {
    this.expect("<!ENTITY");
    if (!this.skipWs()) this.fail("expected whitespace");
    var parameter = false;
    if (this.s.charAt(this.i) === "%") {
      parameter = true;
      this.i++;
      if (!this.skipWs()) this.fail("expected whitespace");
    }
    var name = this.parseQName();
    if (name.indexOf(":") >= 0) {
      this.fail("entity name must not contain ':'");
    }
    if (!this.skipWs()) this.fail("expected whitespace");
    var ch = this.s.charAt(this.i);
    if (ch === "\"" || ch === "'") {
      var value = this.parseLiteral();
      if (!parameter &&
          !Object.prototype.hasOwnProperty.call(
            this.entities, name)) {
        // First declaration wins (XML spec). Character and
        // parameter references in the value are bypassed
        // until use; predefined/general refs stay literal
        // here and resolve at expansion time.
        this.entities[name] = { value: value };
      }
    } else if (this.starts("SYSTEM") || this.starts("PUBLIC")) {
      var kind = this.starts("PUBLIC") ? "PUBLIC" : "SYSTEM";
      this.i += kind.length;
      if (!this.skipWs()) this.fail("expected whitespace");
      this.parseLiteral();
      if (kind === "PUBLIC") {
        if (!this.skipWs()) this.fail("expected whitespace");
        this.parseLiteral();
      }
      this.skipWs();
      if (this.starts("NDATA")) {
        this.i += 5;
        this.skipWs();
        this.parseQName();
      }
      if (!parameter &&
          !Object.prototype.hasOwnProperty.call(
            this.entities, name)) {
        this.entities[name] = { external: true };
      }
    } else {
      this.fail("invalid entity declaration");
    }
    this.skipWs();
    this.expect(">");
  };
  Parser.prototype.parseElement = function (doc, scope, depth) {
    if (depth > MAX_DEPTH) this.fail("element nesting too deep");
    this.expect("<");
    var qname = this.parseQName();
    var rawAttrs = [];
    var seenQNames = {};
    var selfClosing = false;
    for (;;) {
      var hadWs = this.skipWs();
      if (this.starts("/>")) {
        this.i += 2;
        selfClosing = true;
        break;
      }
      if (this.s.charAt(this.i) === ">") {
        this.i++;
        break;
      }
      if (!hadWs) {
        this.fail("expected whitespace before attribute");
      }
      var attrName = this.parseQName();
      if (seenQNames[attrName]) {
        this.fail("duplicate attribute '" + attrName + "'");
      }
      seenQNames[attrName] = true;
      this.skipWs();
      this.expect("=");
      this.skipWs();
      var quote = this.s.charAt(this.i);
      if (quote !== "\"" && quote !== "'") {
        this.fail("attribute value must be quoted");
      }
      var end = this.s.indexOf(quote, this.i + 1);
      if (end < 0) this.fail("unterminated attribute value");
      var rawValue = this.s.slice(this.i + 1, end);
      if (rawValue.indexOf("<") >= 0) {
        this.fail("'<' is not allowed in an attribute value");
      }
      this.i = end + 1;
      rawAttrs.push({ qname: attrName,
                      value: this.decodeRefs(rawValue, true) });
    }
    // Namespace resolution.
    var childScope = {};
    Object.keys(scope).forEach(function (k) {
      childScope[k] = scope[k];
    });
    rawAttrs.forEach(function (a) {
      var parts = splitQName(a.qname);
      if (a.qname === "xmlns") {
        if (a.value === XMLNS_NS || a.value === XML_NS) {
          this.fail("invalid default namespace binding");
        }
        childScope[""] = a.value || null;
      } else if (parts.prefix === "xmlns") {
        if (!a.value) {
          this.fail("cannot undeclare prefix '" +
            parts.local + "'");
        }
        if (parts.local === "xmlns" && a.value !== XMLNS_NS) {
          this.fail("the xmlns prefix must bind to the " +
            "xmlns namespace");
        }
        if (parts.local === "xml" && a.value !== XML_NS) {
          this.fail("the xml prefix must bind to the XML " +
            "namespace");
        }
        if (parts.local !== "xml" && a.value === XML_NS) {
          this.fail("only the xml prefix may bind to the " +
            "XML namespace");
        }
        if (a.value === XMLNS_NS && parts.local !== "xmlns") {
          this.fail("only xmlns may bind to the xmlns " +
            "namespace");
        }
        childScope[parts.local] = a.value;
      }
    }.bind(this));
    function lookup(prefix) {
      if (prefix === "xml") return XML_NS;
      if (prefix === "xmlns") return XMLNS_NS;
      return Object.prototype.hasOwnProperty.call(
        childScope, prefix) ? childScope[prefix] : undefined;
    }
    var elParts = splitQName(qname);
    var elNs;
    if (elParts.prefix) {
      elNs = lookup(elParts.prefix);
      if (!elNs) {
        this.fail("undeclared namespace prefix '" +
          elParts.prefix + "'");
      }
    } else {
      elNs = childScope[""] || null;
    }
    var el = makeElement(doc, elNs, qname);
    var er = recOf(el);
    var seenExpanded = {};
    rawAttrs.forEach(function (a) {
      var parts = splitQName(a.qname);
      var attrNs = null;
      if (a.qname === "xmlns" || parts.prefix === "xmlns") {
        attrNs = XMLNS_NS;
      } else if (parts.prefix) {
        attrNs = lookup(parts.prefix);
        if (!attrNs) {
          this.fail("undeclared namespace prefix '" +
            parts.prefix + "'");
        }
      }
      var key = (attrNs || "") + "\n" + parts.local;
      if (seenExpanded[key] && a.qname !== "xmlns" &&
          parts.prefix !== "xmlns") {
        this.fail("duplicate attribute '" + a.qname +
          "' after namespace expansion");
      }
      seenExpanded[key] = true;
      var attr = makeAttr(doc, attrNs, a.qname, a.value);
      recOf(attr).ownerElement = el;
      er.attrs.push(attr);
    }.bind(this));
    if (selfClosing) return el;
    this.parseContent(doc, er, qname, childScope, depth + 1);
    return el;
  };
  Parser.prototype.parseContent = function (doc, parentRec,
                                            endQName, scope,
                                            depth) {
    for (;;) {
      if (this.i >= this.s.length) {
        this.fail("unterminated element '" + endQName + "'");
      }
      if (this.starts("</")) {
        this.i += 2;
        var close = this.parseQName();
        this.skipWs();
        this.expect(">");
        if (close !== endQName) {
          this.fail("mismatched end tag '</" + close +
            ">' for '<" + endQName + ">'");
        }
        return;
      }
      var nodes = this.parseContentNode(doc, scope, depth);
      if (nodes) {
        if (!Array.isArray(nodes)) nodes = [nodes];
        nodes.forEach(function (node) {
          var nr = recOf(node);
          // Merge adjacent text.
          var last = parentRec.children[
            parentRec.children.length - 1];
          if (nr.nodeType === 3 && last &&
              recOf(last).nodeType === 3) {
            recOf(last).data += nr.data;
          } else {
            nr.parent = parentRec.node;
            parentRec.children.push(node);
          }
        });
      }
    }
  };
  Parser.prototype.parseContentNode = function (doc, scope,
                                                depth) {
    if (this.starts("<!--")) return this.parseComment(doc);
    if (this.starts("<![CDATA[")) {
      this.i += 9;
      var end = this.s.indexOf("]]>", this.i);
      if (end < 0) this.fail("unterminated CDATA section");
      var data = this.s.slice(this.i, end);
      this.i = end + 3;
      return makeCdata(doc, this.normalizeChunk(data, false));
    }
    if (this.starts("<?")) return this.parsePi(doc);
    if (this.starts("<!")) {
      this.fail("unexpected markup declaration in content");
    }
    if (this.s.charAt(this.i) === "<") {
      return this.parseElement(doc, scope, depth);
    }
    // Character data up to the next '<', expanding general
    // entities as parsed content (replacement text may
    // contain markup).
    var start = this.i;
    var lt = this.s.indexOf("<", this.i);
    if (lt < 0) lt = this.s.length;
    var raw = this.s.slice(start, lt);
    this.i = lt;
    if (raw.indexOf("]]>") >= 0) {
      this.fail("']]>' is not allowed in character data");
    }
    // Internal general entity: parse its replacement text
    // as content in a sub-parser sharing the entity table
    // and expansion budget (replacement may contain
    // markup). The budget bounds billion-laughs; external
    // entities never reach here — decodeRefs rejects them
    // (XXE-safe).
    var refRe = /&([A-Za-z_][A-Za-z0-9_.-]*);/g;
    var m;
    while ((m = refRe.exec(raw)) !== null) {
      var entity = this.entities[m[1]];
      if (entity && !entity.external) {
        if (m.index > 0) {
          this.i = start + m.index;
          return makeText(doc,
            this.decodeRefs(raw.slice(0, m.index), false));
        }
        this.expanded += entity.value.length;
        if (this.expanded > EXPANSION_BUDGET) {
          this.fail("entity expansion budget exceeded");
        }
        this.i = start + m[0].length;
        var sub = new Parser(entity.value);
        sub.entities = this.entities;
        sub.expanded = this.expanded;
        var holder = newRecord("fragment", 11);
        holder.node = null;
        while (sub.i < sub.s.length) {
          if (sub.starts("</")) {
            sub.fail("unbalanced markup in entity '&" +
              m[1] + ";'");
          }
          var subNodes = sub.parseContentNode(doc, scope,
            depth);
          if (subNodes) {
            if (!Array.isArray(subNodes)) {
              subNodes = [subNodes];
            }
            subNodes.forEach(function (n) {
              var nr = recOf(n);
              var last = holder.children[
                holder.children.length - 1];
              if (nr.nodeType === 3 && last &&
                  recOf(last).nodeType === 3) {
                recOf(last).data += nr.data;
              } else {
                holder.children.push(n);
              }
            });
          }
        }
        this.expanded = sub.expanded;
        return holder.children;
      }
    }
    return makeText(doc, this.decodeRefs(raw, false));
  };
  Parser.prototype.parseMisc = function (doc, out) {
    for (;;) {
      this.skipWs();
      if (this.starts("<!--")) {
        out.push(this.parseComment(doc));
      } else if (this.starts("<?")) {
        out.push(this.parsePi(doc));
      } else {
        return;
      }
    }
  };
  function parseXmlDocument(source, contentType) {
    var text = String(source);
    if (text.charCodeAt(0) === 0xFEFF) text = text.slice(1);
    var parser = new Parser(text);
    var doc = makeDocument(contentType);
    var dr = recOf(doc);
    // XML declaration.
    if (parser.starts("<?xml") &&
        " \t\r\n?".indexOf(text.charAt(5)) >= 0) {
      var end = text.indexOf("?>", 5);
      if (end < 0) parser.fail("unterminated XML declaration");
      var decl = text.slice(5, end);
      if (!/^\s+version\s*=\s*("[^"]*"|'[^']*')/.test(decl)) {
        parser.fail("XML declaration must start with version");
      }
      parser.i = end + 2;
    }
    var prolog = [];
    parser.parseMisc(doc, prolog);
    var doctype = null;
    if (parser.starts("<!DOCTYPE")) {
      doctype = parser.parseDoctype(doc);
      parser.parseMisc(doc, prolog);
    }
    if (parser.i >= text.length ||
        text.charAt(parser.i) !== "<" ||
        parser.starts("</") || parser.starts("<!") ||
        parser.starts("<?")) {
      parser.fail("document must have a root element");
    }
    var root = parser.parseElement(doc, {}, 0);
    var epilog = [];
    parser.parseMisc(doc, epilog);
    if (parser.i < text.length) {
      parser.fail("content after the root element");
    }
    if (doctype && recOf(doctype).doctypeName !==
        recOf(root).qname) {
      // Validity, not well-formedness: browsers accept.
    }
    prolog.forEach(function (n) {
      recOf(n).parent = doc;
      dr.children.push(n);
    });
    if (doctype) {
      recOf(doctype).parent = doc;
      dr.children.push(doctype);
    }
    recOf(root).parent = doc;
    dr.children.push(root);
    epilog.forEach(function (n) {
      recOf(n).parent = doc;
      dr.children.push(n);
    });
    return doc;
  }
  function parserErrorDocument(message, contentType) {
    var doc = makeDocument(contentType);
    var dr = recOf(doc);
    var root = makeElement(doc, PARSERERROR_NS, "parsererror");
    var rr = recOf(root);
    rr.parent = doc;
    var text = makeText(doc,
      "XML Parsing Error: " + message);
    recOf(text).parent = root;
    rr.children.push(text);
    dr.children.push(root);
    return doc;
  }
  function parseXml(source, contentType) {
    var doc;
    try {
      doc = parseXmlDocument(source, contentType);
    } catch (e) {
      if (e && e.__xmlFail) {
        doc = parserErrorDocument(e.message, contentType);
      } else {
        throw e;
      }
    }
    return doc;
  }
  function parseFragment(source, contextRec) {
    var scope = scopeOf(contextRec);
    var decls = "";
    Object.keys(scope).forEach(function (prefix) {
      if (scope[prefix]) {
        decls += " xmlns" + (prefix ? ":" + prefix : "") +
          "=\"" + escapeAttr(scope[prefix]) + "\"";
      }
    });
    var doc;
    try {
      doc = parseXmlDocument(
        "<__pluto_fragment" + decls + ">" + source +
        "</__pluto_fragment>", "application/xml");
    } catch (e) {
      if (e && e.__xmlFail) {
        throw domError("SyntaxError",
          "innerHTML is not well-formed XML: " + e.message);
      }
      throw e;
    }
    var root = documentElementOf(recOf(doc));
    var ownerDoc = contextRec.nodeType === 9
      ? contextRec.node : contextRec.ownerDoc;
    var nodes = recOf(root).children.slice();
    nodes.forEach(function (n) {
      recOf(n).parent = null;
      setOwnerDoc(recOf(n), ownerDoc);
    });
    return nodes;
  }

  // ---------- text/html ----------
  function parseHtmlDocument(source, titleOverride) {
    var text = String(source);
    var hostDoc = hostDocument();
    ensureHostPatches();
    var underlying = null;
    try {
      var impl = hostDoc.implementation;
      var original = originalCreateHTML.get(impl);
      if (original) underlying = original.call(impl, "");
    } catch (e) { underlying = null; }
    var html, head, body;
    if (underlying && underlying.documentElement) {
      html = underlying.documentElement;
      head = underlying.head ||
        findChildElement(html, "head");
      body = underlying.body ||
        findChildElement(html, "body");
    }
    if (!html) {
      html = hostDoc.createElement("html");
      head = hostDoc.createElement("head");
      body = hostDoc.createElement("body");
      html.appendChild(head);
      html.appendChild(body);
    }
    if (!head) {
      head = hostDoc.createElement("head");
      html.insertBefore(head, html.firstChild);
    }
    if (!body) {
      body = hostDoc.createElement("body");
      html.appendChild(body);
    }
    // indexOf extraction, not lazy-quantifier regex:
    // tok-js's regex engine returns null for [\s\S]*?
    // (probed 2026-12-18).
    function extractSection(source, tag) {
      var lower = source.toLowerCase();
      var open = lower.indexOf("<" + tag);
      if (open < 0) return null;
      var gt = source.indexOf(">", open);
      if (gt < 0) return null;
      var close = lower.indexOf("</" + tag + ">", gt);
      if (close < 0) return null;
      return source.slice(gt + 1, close);
    }
    var headHtml = extractSection(text, "head");
    var bodySection = extractSection(text, "body");
    var bodyHtml;
    if (bodySection !== null) {
      bodyHtml = bodySection;
    } else {
      bodyHtml = text
        .replace(/^\s*<!doctype[^>]*>/i, "")
        .replace(/<html[^>]*>/i, "").replace(/<\/html>/i, "");
      var headStart = bodyHtml.toLowerCase().indexOf("<head");
      var headEnd = bodyHtml.toLowerCase().indexOf("</head>");
      if (headStart >= 0 && headEnd > headStart) {
        bodyHtml = bodyHtml.slice(0, headStart) +
          bodyHtml.slice(headEnd + 7);
      }
      // A bare <title> belongs to head, not body.
      if (headHtml === null) {
        headHtml = extractSection(bodyHtml, "title") !== null
          ? "<title>" + extractSection(bodyHtml, "title") +
            "</title>"
          : null;
        var titleStart = bodyHtml.toLowerCase()
          .indexOf("<title");
        var titleEnd = bodyHtml.toLowerCase()
          .indexOf("</title>");
        if (titleStart >= 0 && titleEnd > titleStart) {
          bodyHtml = bodyHtml.slice(0, titleStart) +
            bodyHtml.slice(titleEnd + 8);
        }
      }
    }
    try { body.innerHTML = bodyHtml; } catch (e) {}
    if (headHtml !== null) {
      var titleText = extractSection(headHtml, "title");
      if (titleText !== null) {
        var tStart = headHtml.toLowerCase().indexOf("<title");
        var tEnd = headHtml.toLowerCase().indexOf("</title>");
        headHtml = headHtml.slice(0, tStart) +
          headHtml.slice(tEnd + 8);
      }
      try { head.innerHTML = headHtml; } catch (e) {}
      if (titleText !== null) {
        var titleEl = hostDoc.createElement("title");
        titleEl.textContent = titleText;
        head.appendChild(titleEl);
      }
    }
    if (titleOverride !== null && titleOverride !== undefined) {
      var existing = head.querySelector
        ? head.querySelector("title") : null;
      if (!existing) {
        existing = hostDoc.createElement("title");
        head.appendChild(existing);
      }
      existing.textContent = titleOverride;
    }
    // Wrapper with the Document prototype so instanceof /
    // tag / member shape are identical in both engines
    // (tok's detached document is a plain object, QuickJS's
    // is a host document; the wrapper normalizes them).
    var doc = Object.create(DocumentProto);
    Object.defineProperty(doc, Symbol.toStringTag, {
      value: "HTMLDocument", configurable: true
    });
    function own(name, value) {
      Object.defineProperty(doc, name, {
        value: value, writable: true, configurable: true,
        enumerable: true
      });
    }
    function ownGet(name, get, set) {
      Object.defineProperty(doc, name, {
        get: get, set: set, configurable: true,
        enumerable: true
      });
    }
    own("nodeType", 9);
    own("nodeName", "#document");
    own("nodeValue", null);
    own("ownerDocument", null);
    own("parentNode", null);
    own("parentElement", null);
    own("documentElement", html);
    own("head", head);
    own("body", body);
    own("doctype", null);
    own("contentType", "text/html");
    own("characterSet", "UTF-8");
    own("charset", "UTF-8");
    own("inputEncoding", "UTF-8");
    own("compatMode", "CSS1Compat");
    own("readyState", "complete");
    own("URL", currentUrl());
    own("documentURI", currentUrl());
    own("baseURI", currentUrl());
    own("implementation", implementationFor(doc));
    ownGet("childNodes", function () { return [html]; });
    ownGet("children", function () {
      return makeCollection(function () { return [html]; });
    });
    ownGet("firstChild", function () { return html; });
    ownGet("lastChild", function () { return html; });
    ownGet("firstElementChild", function () { return html; });
    ownGet("lastElementChild", function () { return html; });
    ownGet("childElementCount", function () { return 1; });
    ownGet("textContent", function () {
      return html.textContent;
    }, function () {});
    ownGet("title", function () {
      var t = head.querySelector
        ? head.querySelector("title") : null;
      return t ? t.textContent : "";
    }, function (v) {
      var t = head.querySelector
        ? head.querySelector("title") : null;
      if (!t) {
        t = hostDoc.createElement("title");
        head.appendChild(t);
      }
      t.textContent = String(v);
    });
    function pinOwner(node) {
      try {
        Object.defineProperty(node, "ownerDocument", {
          value: doc, configurable: true, enumerable: true
        });
      } catch (e) { /* host wrapper may refuse */ }
      return node;
    }
    pinOwner(html);
    pinOwner(head);
    pinOwner(body);
    own("createElement", function (tag) {
      return pinOwner(hostDoc.createElement(tag));
    });
    own("createElementNS", function (ns, qname) {
      return pinOwner(hostDoc.createElementNS(ns, qname));
    });
    own("createTextNode", function (data) {
      return pinOwner(hostDoc.createTextNode(data));
    });
    own("createComment", function (data) {
      return pinOwner(hostDoc.createComment(data));
    });
    own("createDocumentFragment", function () {
      return hostDoc.createDocumentFragment();
    });
    own("getElementById", function (id) {
      return html.querySelector
        ? html.querySelector("#" + String(id)) : null;
    });
    own("querySelector", function (selector) {
      return html.querySelector(selector);
    });
    own("querySelectorAll", function (selector) {
      return html.querySelectorAll(selector);
    });
    own("getElementsByTagName", function (tag) {
      return makeCollection(function () {
        return elementsByTag(html, tag);
      });
    });
    own("getElementsByTagNameNS", function (ns, local) {
      return makeCollection(function () {
        return elementsByTagNs(html, ns, String(local));
      });
    });
    own("getElementsByClassName", function (classes) {
      return makeCollection(function () {
        return elementsByClass(html, classes);
      });
    });
    own("evaluate", function (expr, context, resolver, type,
                              result) {
      return xpathEvaluate(expr, context || doc, resolver,
        type, result);
    });
    own("createExpression", function (expr, resolver) {
      return makeXPathExpression(expr, resolver);
    });
    own("createNSResolver", function (node) {
      return makeNSResolver(node || html);
    });
    return doc;
  }

  // ---------- DOMParser / XMLSerializer ----------
  var parserBrand = new WeakSet();
  var serializerBrand = new WeakSet();
  var DOMParserProto = {};
  var DOMParserCtor = realCtor("DOMParser", DOMParserProto,
    function () {
      parserBrand.add(this);
      return this;
    });
  defMethod(DOMParserProto, "parseFromString",
    function (text, type) {
      if (!parserBrand.has(this)) {
        throw brandError("DOMParser.parseFromString");
      }
      if (arguments.length < 2) {
        throw new TypeError(
          "parseFromString requires 2 arguments");
      }
      ensureHostPatches();
      var kind = String(type);
      var source = String(text);
      if (kind === "text/html") {
        return parseHtmlDocument(source, null);
      }
      if (kind === "text/xml" || kind === "application/xml" ||
          kind === "application/xhtml+xml" ||
          kind === "image/svg+xml") {
        return parseXml(source, kind);
      }
      throw new TypeError("invalid type: " + kind);
    });
  var XMLSerializerProto = {};
  var XMLSerializerCtor = realCtor("XMLSerializer",
    XMLSerializerProto, function () {
      serializerBrand.add(this);
      return this;
    });
  defMethod(XMLSerializerProto, "serializeToString",
    function (node) {
      if (!serializerBrand.has(this)) {
        throw brandError("XMLSerializer.serializeToString");
      }
      if (arguments.length < 1) {
        throw new TypeError(
          "serializeToString requires 1 argument");
      }
      return serializeNode(node, {});
    });
  defMethod(XMLSerializerProto, "serializeToStream",
    function (node, stream) {
      if (!serializerBrand.has(this)) {
        throw brandError("XMLSerializer.serializeToStream");
      }
      var text = serializeNode(node, {});
      if (stream && typeof stream.write === "function") {
        stream.write(text);
      } else if (stream &&
                 typeof stream.getWriter === "function") {
        var writer = stream.getWriter();
        writer.write(new G.TextEncoder().encode(text));
        writer.releaseLock();
      } else {
        throw new TypeError(
          "serializeToStream requires a writable stream");
      }
    });

  // ---------- XPath 1.0 subset ----------
  var hostAttrCache = new WeakMap(); // el -> {qname: attrObj}
  function genericAttrs(node) {
    var r = recOf(node);
    if (r) return r.attrs.slice();
    if (!node || node.nodeType !== 1 ||
        !node.getAttributeNames) return [];
    var cache = hostAttrCache.get(node);
    if (!cache) {
      cache = {};
      hostAttrCache.set(node, cache);
    }
    return node.getAttributeNames().map(function (name) {
      var attr = cache[name];
      if (!attr) {
        var parts = splitQName(name);
        attr = {
          nodeType: 2, nodeName: name, name: name,
          prefix: parts.prefix, localName: parts.local,
          namespaceURI: hostAttrNamespace(node, name),
          ownerElement: node, specified: true
        };
        Object.defineProperty(attr, "value", {
          enumerable: true,
          get: function () {
            return node.getAttribute(name) || "";
          },
          set: function (v) { node.setAttribute(name, v); }
        });
        Object.defineProperty(attr, "textContent", {
          enumerable: true,
          get: function () {
            return node.getAttribute(name) || "";
          }
        });
        Object.defineProperty(attr, "nodeValue", {
          enumerable: true,
          get: function () {
            return node.getAttribute(name) || "";
          }
        });
        Object.defineProperty(attr, "parentNode", {
          value: null, enumerable: true
        });
        cache[name] = attr;
      }
      attr.namespaceURI = hostAttrNamespace(node, name);
      return attr;
    });
  }
  function genericParent(node) {
    if (!node) return null;
    if (node.nodeType === 2) return node.ownerElement || null;
    return node.parentNode || null;
  }
  function genericKids(node) {
    if (!node || node.nodeType === 2) return [];
    var kids = node.childNodes || [];
    var out = [];
    for (var i = 0; i < kids.length; i++) out.push(kids[i]);
    return out;
  }
  function stringValue(node) {
    if (!node) return "";
    if (node.nodeType === 2) return String(node.value);
    if (node.nodeType === 3 || node.nodeType === 4 ||
        node.nodeType === 7 || node.nodeType === 8) {
      return String(node.data !== undefined
        ? node.data : node.textContent || "");
    }
    return String(node.textContent || "");
  }
  function rootOf(node) {
    var cur = node;
    var parent = genericParent(cur);
    while (parent) {
      cur = parent;
      parent = genericParent(cur);
    }
    return cur;
  }
  function sortDocumentOrder(nodes) {
    var seen = [];
    var unique = [];
    nodes.forEach(function (n) {
      if (seen.indexOf(n) < 0) {
        seen.push(n);
        unique.push(n);
      }
    });
    if (unique.length < 2) return unique;
    var order = new Map();
    var counter = 0;
    function walk(node) {
      if (!order.has(node)) order.set(node, counter++);
      genericAttrs(node).forEach(function (a) {
        if (!order.has(a)) order.set(a, counter++);
      });
      genericKids(node).forEach(walk);
    }
    walk(rootOf(unique[0]));
    return unique.sort(function (a, b) {
      var ai = order.has(a) ? order.get(a) : 1e9;
      var bi = order.has(b) ? order.get(b) : 1e9;
      return ai - bi;
    });
  }
  function lookupNs(resolver, prefix, contextNode) {
    if (prefix === "xml") return XML_NS;
    if (prefix === "xmlns") return XMLNS_NS;
    if (typeof resolver === "function") {
      return resolver(prefix) || null;
    }
    if (resolver && typeof resolver.lookupNamespaceURI ===
        "function") {
      return resolver.lookupNamespaceURI(prefix) || null;
    }
    // Default: in-scope declarations on the context node.
    var cur = contextNode;
    if (cur && cur.nodeType === 9) cur = cur.documentElement;
    while (cur && cur.nodeType === 1) {
      var decl = prefix
        ? cur.getAttribute("xmlns:" + prefix)
        : cur.getAttribute("xmlns");
      if (decl) return decl;
      cur = cur.parentElement;
    }
    return null;
  }
  function makeNSResolver(node) {
    return {
      lookupNamespaceURI: function (prefix) {
        return lookupNs(null,
          prefix === null || prefix === undefined
            ? "" : String(prefix), node);
      }
    };
  }
  function xpathError(message) {
    return domError("SyntaxError", message);
  }
  function tokenizeXPath(source) {
    var tokens = [];
    var i = 0;
    var s = String(source);
    while (i < s.length) {
      var ch = s.charAt(i);
      if (" \t\r\n".indexOf(ch) >= 0) { i++; continue; }
      var rest = s.slice(i);
      var m;
      if ((m = /^(\/\/|\.\.|\/|\.|::|@|\[|\]|\(|\)|,|\||\+|-|\*|!=|<=|>=|=|<|>)/.exec(rest))) {
        tokens.push({ kind: m[1], value: m[1] });
        i += m[1].length;
      } else if ((m = /^'([^']*)'/.exec(rest)) ||
                 (m = /^"([^"]*)"/.exec(rest))) {
        tokens.push({ kind: "literal", value: m[1] });
        i += m[0].length;
      } else if ((m = /^[0-9]+(\.[0-9]*)?|^\.[0-9]+/.exec(rest))) {
        tokens.push({ kind: "number",
                      value: parseFloat(m[0]) });
        i += m[0].length;
      } else if ((m = /^[A-Za-z_][A-Za-z0-9_.-]*(?::(?:[A-Za-z_][A-Za-z0-9_.-]*|\*))?/.exec(rest))) {
        tokens.push({ kind: "name", value: m[0] });
        i += m[0].length;
      } else {
        throw xpathError(
          "invalid XPath expression: " + source);
      }
    }
    tokens.push({ kind: "eof", value: "" });
    return tokens;
  }
  function XPathParser(source) {
    this.tokens = tokenizeXPath(source);
    this.at = 0;
    this.source = String(source);
  }
  XPathParser.prototype.peek = function (ahead) {
    return this.tokens[Math.min(this.at + (ahead || 0),
      this.tokens.length - 1)];
  };
  XPathParser.prototype.next = function () {
    return this.tokens[this.at++];
  };
  XPathParser.prototype.expect = function (kind) {
    var t = this.next();
    if (t.kind !== kind) {
      throw xpathError("invalid XPath expression: " +
        this.source);
    }
    return t;
  };
  XPathParser.prototype.parse = function () {
    var expr = this.parseOr();
    if (this.peek().kind !== "eof") {
      throw xpathError("invalid XPath expression: " +
        this.source);
    }
    return expr;
  };
  XPathParser.prototype.parseOr = function () {
    var left = this.parseAnd();
    while (this.peek().kind === "name" &&
           this.peek().value === "or") {
      this.next();
      left = { op: "or", left: left, right: this.parseAnd() };
    }
    return left;
  };
  XPathParser.prototype.parseAnd = function () {
    var left = this.parseEquality();
    while (this.peek().kind === "name" &&
           this.peek().value === "and") {
      this.next();
      left = { op: "and", left: left,
               right: this.parseEquality() };
    }
    return left;
  };
  XPathParser.prototype.parseEquality = function () {
    var left = this.parseRelational();
    while (this.peek().kind === "=" ||
           this.peek().kind === "!=") {
      var op = this.next().kind;
      left = { op: op, left: left,
               right: this.parseRelational() };
    }
    return left;
  };
  XPathParser.prototype.parseRelational = function () {
    var left = this.parseAdditive();
    while (["<", ">", "<=", ">="].indexOf(
        this.peek().kind) >= 0) {
      var op = this.next().kind;
      left = { op: op, left: left,
               right: this.parseAdditive() };
    }
    return left;
  };
  XPathParser.prototype.parseAdditive = function () {
    var left = this.parseMultiplicative();
    while (this.peek().kind === "+" ||
           this.peek().kind === "-") {
      var op = this.next().kind;
      left = { op: op, left: left,
               right: this.parseMultiplicative() };
    }
    return left;
  };
  XPathParser.prototype.parseMultiplicative = function () {
    var left = this.parseUnary();
    for (;;) {
      var t = this.peek();
      if (t.kind === "*") {
        this.next();
        left = { op: "*", left: left,
                 right: this.parseUnary() };
      } else if (t.kind === "name" &&
                 (t.value === "div" || t.value === "mod")) {
        this.next();
        left = { op: t.value, left: left,
                 right: this.parseUnary() };
      } else {
        return left;
      }
    }
  };
  XPathParser.prototype.parseUnary = function () {
    if (this.peek().kind === "-") {
      this.next();
      return { op: "neg", arg: this.parseUnary() };
    }
    return this.parseUnion();
  };
  XPathParser.prototype.parseUnion = function () {
    var left = this.parsePathExpr();
    while (this.peek().kind === "|") {
      this.next();
      left = { op: "union", left: left,
               right: this.parsePathExpr() };
    }
    return left;
  };
  XPathParser.prototype.parsePathExpr = function () {
    var t = this.peek();
    if (t.kind === "/" || t.kind === "//") {
      var absolute = this.parseLocationPath();
      return absolute;
    }
    // FilterExpr, possibly followed by a relative path.
    if (t.kind === "(" || t.kind === "literal" ||
        t.kind === "number" ||
        (t.kind === "name" && this.peek(1).kind === "(" &&
         ["node", "text", "comment",
          "processing-instruction"].indexOf(t.value) < 0)) {
      var primary = this.parsePrimary();
      var predicates = this.parsePredicates();
      var filtered = predicates.length
        ? { op: "filter", arg: primary,
            predicates: predicates }
        : primary;
      if (this.peek().kind === "/" ||
          this.peek().kind === "//") {
        var sep = this.next().kind;
        var steps = this.parseRelativeSteps();
        return { op: "pathFrom", base: filtered, sep: sep,
                 steps: steps };
      }
      return filtered;
    }
    return { op: "relative",
             steps: this.parseRelativeSteps() };
  };
  XPathParser.prototype.parseLocationPath = function () {
    var sep = this.next().kind; // / or //
    if (this.peek().kind === "eof" ||
        this.peek().kind === "]" ||
        this.peek().kind === ")" ||
        this.peek().kind === "|" ||
        this.peek().kind === ",") {
      if (sep === "//") {
        throw xpathError("invalid XPath expression: " +
          this.source);
      }
      return { op: "root" };
    }
    return { op: "absolute", sep: sep,
             steps: this.parseRelativeSteps() };
  };
  XPathParser.prototype.parseRelativeSteps = function () {
    var steps = [this.parseStep()];
    while (this.peek().kind === "/" ||
           this.peek().kind === "//") {
      var sep = this.next().kind;
      steps.push({ sep: sep, step: this.parseStep() });
    }
    return steps;
  };
  var AXES = ["child", "descendant", "descendant-or-self",
    "parent", "ancestor", "ancestor-or-self", "self",
    "attribute", "following-sibling", "preceding-sibling",
    "following", "preceding", "namespace"];
  XPathParser.prototype.parseStep = function () {
    var t = this.peek();
    if (t.kind === ".") {
      this.next();
      return { axis: "self", test: { kind: "node" },
               predicates: this.parsePredicates() };
    }
    if (t.kind === "..") {
      this.next();
      return { axis: "parent", test: { kind: "node" },
               predicates: this.parsePredicates() };
    }
    var axis = "child";
    if (t.kind === "@") {
      this.next();
      axis = "attribute";
    } else if (t.kind === "name" &&
               this.peek(1).kind === "::") {
      axis = this.next().value;
      this.next();
      if (AXES.indexOf(axis) < 0) {
        throw xpathError("unknown axis: " + axis);
      }
    }
    var test = this.parseNodeTest(axis);
    return { axis: axis, test: test,
             predicates: this.parsePredicates() };
  };
  XPathParser.prototype.parseNodeTest = function (axis) {
    var t = this.next();
    if (t.kind === "*") return { kind: "star" };
    if (t.kind !== "name") {
      throw xpathError("invalid XPath expression: " +
        this.source);
    }
    if (this.peek().kind === "(") {
      if (["node", "text", "comment",
           "processing-instruction"].indexOf(t.value) < 0) {
        throw xpathError("invalid node test: " + t.value);
      }
      this.next();
      var arg = null;
      if (t.value === "processing-instruction" &&
          this.peek().kind === "literal") {
        arg = this.next().value;
      }
      this.expect(")");
      return { kind: t.value, arg: arg };
    }
    var parts = splitQName(t.value);
    if (parts.local === "*") {
      return { kind: "prefixStar", prefix: parts.prefix };
    }
    return { kind: "name", prefix: parts.prefix,
             local: parts.local };
  };
  XPathParser.prototype.parsePredicates = function () {
    var predicates = [];
    while (this.peek().kind === "[") {
      this.next();
      predicates.push(this.parseOr());
      this.expect("]");
    }
    return predicates;
  };
  XPathParser.prototype.parsePrimary = function () {
    var t = this.next();
    if (t.kind === "(") {
      var expr = this.parseOr();
      this.expect(")");
      return expr;
    }
    if (t.kind === "literal") {
      return { op: "literal", value: t.value };
    }
    if (t.kind === "number") {
      return { op: "number", value: t.value };
    }
    if (t.kind === "name" && this.peek().kind === "(") {
      this.next();
      var args = [];
      if (this.peek().kind !== ")") {
        args.push(this.parseOr());
        while (this.peek().kind === ",") {
          this.next();
          args.push(this.parseOr());
        }
      }
      this.expect(")");
      return { op: "call", name: t.value, args: args };
    }
    throw xpathError("invalid XPath expression: " +
      this.source);
  };
  function axisNodes(node, axis) {
    var out = [];
    function collectDescendants(n, includeSelf) {
      if (includeSelf) out.push(n);
      genericKids(n).forEach(function (kid) {
        out.push(kid);
        collectDescendants(kid, false);
      });
    }
    switch (axis) {
      case "self": return [node];
      case "child": return genericKids(node);
      case "descendant":
        collectDescendants(node, false);
        return out;
      case "descendant-or-self":
        collectDescendants(node, true);
        return out;
      case "parent": {
        var p = genericParent(node);
        return p ? [p] : [];
      }
      case "ancestor": {
        var cur = genericParent(node);
        while (cur) {
          out.push(cur);
          cur = genericParent(cur);
        }
        return out.reverse();
      }
      case "ancestor-or-self": {
        var cur2 = node;
        while (cur2) {
          out.push(cur2);
          cur2 = genericParent(cur2);
        }
        return out.reverse();
      }
      case "attribute": return genericAttrs(node);
      case "following-sibling":
      case "preceding-sibling": {
        var parent = genericParent(node);
        if (!parent || node.nodeType === 2) return [];
        var sibs = genericKids(parent);
        var at = sibs.indexOf(node);
        return axis === "following-sibling"
          ? sibs.slice(at + 1) : sibs.slice(0, at);
      }
      case "following":
      case "preceding": {
        var root = rootOf(node);
        var all = [];
        (function walk(n) {
          all.push(n);
          genericKids(n).forEach(walk);
        })(root);
        var index = all.indexOf(node);
        if (axis === "following") {
          return all.slice(index + 1).filter(function (n) {
            var cur = n;
            while (cur) {
              if (cur === node) return false;
              cur = genericParent(cur);
            }
            return true;
          });
        }
        return all.slice(0, index).filter(function (n) {
          var cur = node;
          while (cur) {
            if (cur === n) return false;
            cur = genericParent(cur);
          }
          return true;
        });
      }
      case "namespace":
        throw xpathError(
          "the namespace axis is not supported");
      default:
        throw xpathError("unknown axis: " + axis);
    }
  }
  function nodeTestMatches(node, test, axis, ctx) {
    var principal = axis === "attribute" ? 2 : 1;
    switch (test.kind) {
      case "node": return true;
      case "text":
        return node.nodeType === 3 || node.nodeType === 4;
      case "comment": return node.nodeType === 8;
      case "processing-instruction":
        return node.nodeType === 7 &&
          (!test.arg || node.target === test.arg);
      case "star": return node.nodeType === principal;
      case "prefixStar": {
        if (node.nodeType !== principal) return false;
        var ns = lookupNs(ctx.resolver, test.prefix, ctx.node);
        if (!ns) {
          throw domError("NamespaceError",
            "undefined namespace prefix: " + test.prefix);
        }
        return (node.namespaceURI || null) === ns;
      }
      case "name": {
        if (node.nodeType !== principal) return false;
        var local = node.localName;
        if (local === null || local === undefined) {
          local = splitQName(String(node.nodeName)).local;
        }
        if (local !== test.local) return false;
        if (test.prefix) {
          var want = lookupNs(ctx.resolver, test.prefix,
            ctx.node);
          if (!want) {
            throw domError("NamespaceError",
              "undefined namespace prefix: " + test.prefix);
          }
          return (node.namespaceURI || null) === want;
        }
        return !node.namespaceURI;
      }
      default: return false;
    }
  }
  function applyPredicates(nodes, predicates, ctx) {
    var current = nodes;
    predicates.forEach(function (predicate) {
      var kept = [];
      current.forEach(function (node, index) {
        var sub = { node: node, position: index + 1,
                    size: current.length,
                    resolver: ctx.resolver };
        var value = evalXPath(predicate, sub);
        if (value.type === "number") {
          if (value.value === index + 1) kept.push(node);
        } else if (toBoolean(value)) {
          kept.push(node);
        }
      });
      current = kept;
    });
    return current;
  }
  function evalSteps(contextNodes, steps, ctx) {
    var current = contextNodes;
    steps.forEach(function (entry, index) {
      var step = index === 0 && !entry.step ? entry : entry.step;
      var sep = index === 0 ? null : entry.sep;
      var bases = current;
      if (sep === "//") {
        var expanded = [];
        bases.forEach(function (node) {
          axisNodes(node, "descendant-or-self")
            .forEach(function (n) { expanded.push(n); });
        });
        bases = sortDocumentOrder(expanded);
      }
      var out = [];
      bases.forEach(function (base) {
        var candidates = axisNodes(base, step.axis)
          .filter(function (node) {
            return nodeTestMatches(node, step.test,
              step.axis,
              { node: base, resolver: ctx.resolver });
          });
        // Reverse axes: predicate positions count from the
        // context node outward; our axis lists are document
        // order, so reverse for predicate evaluation.
        var reverse = ["ancestor", "ancestor-or-self",
          "preceding", "preceding-sibling"]
          .indexOf(step.axis) >= 0;
        var forPredicates = reverse
          ? candidates.slice().reverse() : candidates;
        var kept = applyPredicates(forPredicates,
          step.predicates, ctx);
        kept.forEach(function (n) { out.push(n); });
      });
      current = sortDocumentOrder(out);
    });
    return current;
  }
  function toBoolean(value) {
    if (value.type === "boolean") return value.value;
    if (value.type === "nodes") return value.nodes.length > 0;
    if (value.type === "number") {
      return value.value !== 0 && !isNaN(value.value);
    }
    return value.value.length > 0;
  }
  function toNumber(value) {
    if (value.type === "number") return value.value;
    if (value.type === "boolean") return value.value ? 1 : 0;
    return Number(toStringValue(value).trim());
  }
  function toStringValue(value) {
    if (value.type === "string") return value.value;
    if (value.type === "nodes") {
      return value.nodes.length
        ? stringValue(sortDocumentOrder(value.nodes)[0]) : "";
    }
    if (value.type === "boolean") {
      return value.value ? "true" : "false";
    }
    var n = value.value;
    if (isNaN(n)) return "NaN";
    if (n === Infinity) return "Infinity";
    if (n === -Infinity) return "-Infinity";
    return String(n);
  }
  function compareValues(op, left, right) {
    // Node-set comparisons are existential.
    if (left.type === "nodes" || right.type === "nodes") {
      if (left.type === "nodes" && right.type === "nodes") {
        return left.nodes.some(function (a) {
          return right.nodes.some(function (b) {
            return compareValues(op,
              { type: "string", value: stringValue(a) },
              { type: "string", value: stringValue(b) });
          });
        });
      }
      var nodes = left.type === "nodes" ? left : right;
      var other = left.type === "nodes" ? right : left;
      var flip = left.type !== "nodes";
      if (other.type === "boolean" &&
          (op === "=" || op === "!=")) {
        var eq = toBoolean(nodes) === other.value;
        return op === "=" ? eq : !eq;
      }
      return nodes.nodes.some(function (node) {
        var nodeValue = other.type === "number"
          ? { type: "number",
              value: Number(stringValue(node).trim()) }
          : { type: "string", value: stringValue(node) };
        return flip
          ? compareValues(op, other, nodeValue)
          : compareValues(op, nodeValue, other);
      });
    }
    if (op === "=" || op === "!=") {
      var equal;
      if (left.type === "boolean" || right.type === "boolean") {
        equal = toBoolean(left) === toBoolean(right);
      } else if (left.type === "number" ||
                 right.type === "number") {
        equal = toNumber(left) === toNumber(right);
      } else {
        equal = toStringValue(left) === toStringValue(right);
      }
      return op === "=" ? equal : !equal;
    }
    var a = toNumber(left), b = toNumber(right);
    if (op === "<") return a < b;
    if (op === ">") return a > b;
    if (op === "<=") return a <= b;
    return a >= b;
  }
  function evalCall(expr, ctx) {
    var name = expr.name;
    function arg(i) {
      return expr.args[i]
        ? evalXPath(expr.args[i], ctx) : null;
    }
    function nodeArg() {
      var value = arg(0);
      if (!value) return ctx.node;
      if (value.type === "nodes") {
        return value.nodes.length
          ? sortDocumentOrder(value.nodes)[0] : null;
      }
      return ctx.node;
    }
    switch (name) {
      case "last":
        return { type: "number", value: ctx.size };
      case "position":
        return { type: "number", value: ctx.position };
      case "count": {
        var counted = arg(0);
        if (!counted || counted.type !== "nodes") {
          throw xpathError("count() requires a node-set");
        }
        return { type: "number", value: counted.nodes.length };
      }
      case "local-name": {
        var n1 = nodeArg();
        return { type: "string",
                 value: n1 ? (n1.localName || "") : "" };
      }
      case "namespace-uri": {
        var n2 = nodeArg();
        return { type: "string",
                 value: n2 ? (n2.namespaceURI || "") : "" };
      }
      case "name": {
        var n3 = nodeArg();
        return { type: "string",
                 value: n3 ? String(n3.nodeName) : "" };
      }
      case "string":
        return { type: "string",
                 value: expr.args.length
                   ? toStringValue(arg(0))
                   : stringValue(ctx.node) };
      case "concat":
        return { type: "string",
                 value: expr.args.map(function (a) {
                   return toStringValue(evalXPath(a, ctx));
                 }).join("") };
      case "starts-with":
        return { type: "boolean",
                 value: toStringValue(arg(0))
                   .indexOf(toStringValue(arg(1))) === 0 };
      case "contains":
        return { type: "boolean",
                 value: toStringValue(arg(0))
                   .indexOf(toStringValue(arg(1))) >= 0 };
      case "substring-before": {
        var s1 = toStringValue(arg(0));
        var at1 = s1.indexOf(toStringValue(arg(1)));
        return { type: "string",
                 value: at1 < 0 ? "" : s1.slice(0, at1) };
      }
      case "substring-after": {
        var s2 = toStringValue(arg(0));
        var needle = toStringValue(arg(1));
        var at2 = s2.indexOf(needle);
        return { type: "string",
                 value: at2 < 0 ? ""
                   : s2.slice(at2 + needle.length) };
      }
      case "substring": {
        var s3 = toStringValue(arg(0));
        var start = Math.round(toNumber(arg(1)));
        var length = expr.args[2]
          ? Math.round(toNumber(arg(2))) : Infinity;
        var out = "";
        for (var i = 0; i < s3.length; i++) {
          var pos = i + 1;
          if (pos >= start && pos < start + length) {
            out += s3.charAt(i);
          }
        }
        return { type: "string", value: out };
      }
      case "string-length":
        return { type: "number",
                 value: (expr.args.length
                   ? toStringValue(arg(0))
                   : stringValue(ctx.node)).length };
      case "normalize-space":
        return { type: "string",
                 value: (expr.args.length
                   ? toStringValue(arg(0))
                   : stringValue(ctx.node))
                   .replace(/\s+/g, " ").trim() };
      case "boolean":
        return { type: "boolean", value: toBoolean(arg(0)) };
      case "not":
        return { type: "boolean", value: !toBoolean(arg(0)) };
      case "true":
        return { type: "boolean", value: true };
      case "false":
        return { type: "boolean", value: false };
      case "number":
        return { type: "number",
                 value: expr.args.length
                   ? toNumber(arg(0))
                   : Number(stringValue(ctx.node).trim()) };
      case "sum": {
        var set = arg(0);
        if (!set || set.type !== "nodes") {
          throw xpathError("sum() requires a node-set");
        }
        return { type: "number",
                 value: set.nodes.reduce(function (total, n) {
                   return total +
                     Number(stringValue(n).trim());
                 }, 0) };
      }
      case "floor":
        return { type: "number",
                 value: Math.floor(toNumber(arg(0))) };
      case "ceiling":
        return { type: "number",
                 value: Math.ceil(toNumber(arg(0))) };
      case "round":
        return { type: "number",
                 value: Math.round(toNumber(arg(0))) };
      default:
        throw xpathError("unknown XPath function: " + name);
    }
  }
  function evalXPath(expr, ctx) {
    switch (expr.op) {
      case "literal":
        return { type: "string", value: expr.value };
      case "number":
        return { type: "number", value: expr.value };
      case "root":
        return { type: "nodes", nodes: [rootOf(ctx.node)] };
      case "absolute": {
        var root = rootOf(ctx.node);
        var bases = expr.sep === "//"
          ? axisNodes(root, "descendant-or-self") : [root];
        return { type: "nodes",
                 nodes: evalSteps(bases, expr.steps, ctx) };
      }
      case "relative":
        return { type: "nodes",
                 nodes: evalSteps([ctx.node], expr.steps, ctx) };
      case "pathFrom": {
        var base = evalXPath(expr.base, ctx);
        if (base.type !== "nodes") {
          throw xpathError(
            "location path requires a node-set");
        }
        var startNodes = base.nodes;
        if (expr.sep === "//") {
          var expanded = [];
          startNodes.forEach(function (node) {
            axisNodes(node, "descendant-or-self")
              .forEach(function (n) { expanded.push(n); });
          });
          startNodes = sortDocumentOrder(expanded);
        }
        return { type: "nodes",
                 nodes: evalSteps(startNodes, expr.steps,
                   ctx) };
      }
      case "filter": {
        var filtered = evalXPath(expr.arg, ctx);
        if (filtered.type !== "nodes") {
          throw xpathError("predicates require a node-set");
        }
        return { type: "nodes",
                 nodes: applyPredicates(
                   sortDocumentOrder(filtered.nodes),
                   expr.predicates, ctx) };
      }
      case "union": {
        var l = evalXPath(expr.left, ctx);
        var r = evalXPath(expr.right, ctx);
        if (l.type !== "nodes" || r.type !== "nodes") {
          throw xpathError("union requires node-sets");
        }
        return { type: "nodes",
                 nodes: sortDocumentOrder(
                   l.nodes.concat(r.nodes)) };
      }
      case "or":
        return { type: "boolean",
                 value: toBoolean(evalXPath(expr.left, ctx)) ||
                   toBoolean(evalXPath(expr.right, ctx)) };
      case "and":
        return { type: "boolean",
                 value: toBoolean(evalXPath(expr.left, ctx)) &&
                   toBoolean(evalXPath(expr.right, ctx)) };
      case "=": case "!=": case "<": case ">":
      case "<=": case ">=":
        return { type: "boolean",
                 value: compareValues(expr.op,
                   evalXPath(expr.left, ctx),
                   evalXPath(expr.right, ctx)) };
      case "+": case "-": case "*": case "div": case "mod": {
        var a = toNumber(evalXPath(expr.left, ctx));
        var b = toNumber(evalXPath(expr.right, ctx));
        var value = expr.op === "+" ? a + b
          : expr.op === "-" ? a - b
          : expr.op === "*" ? a * b
          : expr.op === "div" ? a / b : a % b;
        return { type: "number", value: value };
      }
      case "neg":
        return { type: "number",
                 value: -toNumber(evalXPath(expr.arg, ctx)) };
      case "call":
        return evalCall(expr, ctx);
      default:
        throw xpathError("invalid XPath expression");
    }
  }
  var XPATH_CONSTANTS = {
    ANY_TYPE: 0, NUMBER_TYPE: 1, STRING_TYPE: 2,
    BOOLEAN_TYPE: 3, UNORDERED_NODE_ITERATOR_TYPE: 4,
    ORDERED_NODE_ITERATOR_TYPE: 5,
    UNORDERED_NODE_SNAPSHOT_TYPE: 6,
    ORDERED_NODE_SNAPSHOT_TYPE: 7,
    ANY_UNORDERED_NODE_TYPE: 8, FIRST_ORDERED_NODE_TYPE: 9
  };
  var resultState = new WeakMap();
  var XPathResultProto = {};
  var XPathResultCtor = illegalCtor("XPathResult",
    XPathResultProto);
  Object.keys(XPATH_CONSTANTS).forEach(function (name) {
    Object.defineProperty(XPathResultCtor, name, {
      value: XPATH_CONSTANTS[name], enumerable: true
    });
    Object.defineProperty(XPathResultProto, name, {
      value: XPATH_CONSTANTS[name], enumerable: true
    });
  });
  function requireResult(self) {
    var state = resultState.get(self);
    if (!state) throw brandError("XPathResult");
    return state;
  }
  defGetter(XPathResultProto, "resultType", function () {
    return requireResult(this).resultType;
  });
  defGetter(XPathResultProto, "numberValue", function () {
    var state = requireResult(this);
    if (state.resultType !== 1) {
      throw domError("TypeError",
        "result is not a number");
    }
    return state.value;
  });
  defGetter(XPathResultProto, "stringValue", function () {
    var state = requireResult(this);
    if (state.resultType !== 2) {
      throw domError("TypeError",
        "result is not a string");
    }
    return state.value;
  });
  defGetter(XPathResultProto, "booleanValue", function () {
    var state = requireResult(this);
    if (state.resultType !== 3) {
      throw domError("TypeError",
        "result is not a boolean");
    }
    return state.value;
  });
  defGetter(XPathResultProto, "singleNodeValue", function () {
    var state = requireResult(this);
    if (state.resultType !== 8 && state.resultType !== 9) {
      throw domError("TypeError",
        "result is not a single node");
    }
    return state.nodes.length ? state.nodes[0] : null;
  });
  defGetter(XPathResultProto, "snapshotLength", function () {
    var state = requireResult(this);
    if (state.resultType !== 6 && state.resultType !== 7) {
      throw domError("TypeError",
        "result is not a snapshot");
    }
    return state.nodes.length;
  });
  defGetter(XPathResultProto, "invalidIteratorState",
    function () {
      requireResult(this);
      return false;
    });
  defMethod(XPathResultProto, "snapshotItem", function (index) {
    var state = requireResult(this);
    if (state.resultType !== 6 && state.resultType !== 7) {
      throw domError("TypeError",
        "result is not a snapshot");
    }
    var i = Number(index) >>> 0;
    return i < state.nodes.length ? state.nodes[i] : null;
  });
  defMethod(XPathResultProto, "iterateNext", function () {
    var state = requireResult(this);
    if (state.resultType !== 4 && state.resultType !== 5) {
      throw domError("TypeError",
        "result is not an iterator");
    }
    return state.at < state.nodes.length
      ? state.nodes[state.at++] : null;
  });
  function makeXPathResult(value, requestedType, reuse) {
    var type = requestedType === undefined ||
      requestedType === null ? 0 : Number(requestedType);
    if (type < 0 || type > 9 || Math.floor(type) !== type) {
      throw new TypeError("invalid XPath result type");
    }
    var state = { resultType: type, value: null,
                  nodes: [], at: 0 };
    if (type === 0) {
      state.resultType = value.type === "number" ? 1
        : value.type === "string" ? 2
        : value.type === "boolean" ? 3 : 4;
    }
    if (state.resultType === 1) {
      state.value = toNumber(value);
    } else if (state.resultType === 2) {
      state.value = toStringValue(value);
    } else if (state.resultType === 3) {
      state.value = toBoolean(value);
    } else {
      if (value.type !== "nodes") {
        throw new TypeError(
          "XPath result is not a node-set");
      }
      state.nodes = sortDocumentOrder(value.nodes);
    }
    var result = reuse && resultState.has(reuse)
      ? reuse : Object.create(XPathResultProto);
    resultState.set(result, state);
    return result;
  }
  var expressionState = new WeakMap();
  var XPathExpressionProto = {};
  var XPathExpressionCtor = illegalCtor("XPathExpression",
    XPathExpressionProto);
  function makeXPathExpression(source, resolver) {
    var ast = new XPathParser(String(source)).parse();
    var expression = Object.create(XPathExpressionProto);
    expressionState.set(expression,
      { ast: ast, resolver: resolver || null });
    return expression;
  }
  defMethod(XPathExpressionProto, "evaluate",
    function (contextNode, type, result) {
      var state = expressionState.get(this);
      if (!state) throw brandError("XPathExpression.evaluate");
      return runXPath(state.ast, contextNode,
        state.resolver, type, result);
    });
  function runXPath(ast, contextNode, resolver, type, result) {
    if (!contextNode || typeof contextNode !== "object" ||
        typeof contextNode.nodeType !== "number") {
      throw new TypeError(
        "XPath context must be a Node");
    }
    var value = evalXPath(ast, {
      node: contextNode, position: 1, size: 1,
      resolver: resolver || null
    });
    return makeXPathResult(value, type, result);
  }
  function xpathEvaluate(source, contextNode, resolver, type,
                         result) {
    var ast = new XPathParser(String(source)).parse();
    return runXPath(ast, contextNode, resolver, type, result);
  }
  var evaluatorBrand = new WeakSet();
  var XPathEvaluatorProto = {};
  var XPathEvaluatorCtor = realCtor("XPathEvaluator",
    XPathEvaluatorProto, function () {
      evaluatorBrand.add(this);
      return this;
    });
  defMethod(XPathEvaluatorProto, "evaluate",
    function (source, contextNode, resolver, type, result) {
      if (!evaluatorBrand.has(this)) {
        throw brandError("XPathEvaluator.evaluate");
      }
      return xpathEvaluate(source, contextNode, resolver,
        type, result);
    });
  defMethod(XPathEvaluatorProto, "createExpression",
    function (source, resolver) {
      if (!evaluatorBrand.has(this)) {
        throw brandError("XPathEvaluator.createExpression");
      }
      return makeXPathExpression(source, resolver);
    });
  defMethod(XPathEvaluatorProto, "createNSResolver",
    function (node) {
      if (!evaluatorBrand.has(this)) {
        throw brandError("XPathEvaluator.createNSResolver");
      }
      return makeNSResolver(node);
    });
  // Document XPath surface (XML documents; host document
  // patched below).
  defMethod(XmlDocumentProto, "evaluate",
    function (source, contextNode, resolver, type, result) {
      requireRec(this, "Document.evaluate");
      return xpathEvaluate(source, contextNode || this,
        resolver, type, result);
    });
  defMethod(XmlDocumentProto, "createExpression",
    function (source, resolver) {
      requireRec(this, "Document.createExpression");
      return makeXPathExpression(source, resolver);
    });
  defMethod(XmlDocumentProto, "createNSResolver",
    function (node) {
      requireRec(this, "Document.createNSResolver");
      return makeNSResolver(node || this.documentElement);
    });

  // ---------- host DOM patches (both engines) ----------
  function tryDef(proto, name, descriptor) {
    try {
      Object.defineProperty(proto, name, descriptor);
    } catch (e) { /* frozen host prototype: leave as-is */ }
  }
  // localName / prefix on Node.prototype (modern DOM puts
  // all three of namespaceURI/prefix/localName on Node).
  if (!("localName" in NodeProto)) {
    tryDef(NodeProto, "localName", {
      configurable: true, enumerable: true,
      get: function () {
        if (this.nodeType !== 1 && this.nodeType !== 2) {
          return null;
        }
        var tag = String(this.tagName || this.nodeName || "");
        var ns = this.namespaceURI;
        if (!ns || ns === HTML_NS) return tag.toLowerCase();
        return splitQName(tag).local;
      }
    });
  }
  if (!("prefix" in NodeProto)) {
    tryDef(NodeProto, "prefix", {
      configurable: true, enumerable: true,
      get: function () {
        if (this.nodeType !== 1 && this.nodeType !== 2) {
          return null;
        }
        var ns = this.namespaceURI;
        if (!ns || ns === HTML_NS) return null;
        return splitQName(
          String(this.tagName || this.nodeName || "")).prefix;
      }
    });
  }
  // Attribute-namespace methods on host elements.
  function hostSetAttributeNS(ns, qname, value) {
    var v = validateNs(ns, String(qname));
    this.setAttribute(String(qname), String(value));
    var table = hostAttrNs.get(this);
    if (!table) {
      table = {};
      hostAttrNs.set(this, table);
    }
    table[String(qname)] = v.ns;
  }
  function hostFindAttrQName(el, ns, local) {
    var want = (ns === null || ns === undefined || ns === "")
      ? null : String(ns);
    var names = el.getAttributeNames
      ? el.getAttributeNames() : [];
    for (var i = 0; i < names.length; i++) {
      var parts = splitQName(names[i]);
      if (parts.local !== String(local)) continue;
      var attrNs = hostAttrNamespace(el, names[i]);
      if ((attrNs || null) === want) return names[i];
      if (!want && !parts.prefix) return names[i];
    }
    return null;
  }
  [["setAttributeNS", hostSetAttributeNS],
   ["getAttributeNS", function (ns, local) {
     var qname = hostFindAttrQName(this, ns, local);
     return qname ? this.getAttribute(qname) : null;
   }],
   ["hasAttributeNS", function (ns, local) {
     return !!hostFindAttrQName(this, ns, local);
   }],
   ["removeAttributeNS", function (ns, local) {
     var qname = hostFindAttrQName(this, ns, local);
     if (qname) this.removeAttribute(qname);
   }],
   ["getAttributeNodeNS", function (ns, local) {
     var qname = hostFindAttrQName(this, ns, local);
     if (!qname) return null;
     var attrs = genericAttrs(this);
     for (var i = 0; i < attrs.length; i++) {
       if (attrs[i].name === qname) return attrs[i];
     }
     return null;
   }],
   ["setAttributeNodeNS", function (attr) {
     if (!attr || attr.nodeType !== 2) {
       throw new TypeError("argument is not an Attr");
     }
     var existing = this.getAttributeNodeNS(
       attr.namespaceURI, attr.localName);
     hostSetAttributeNS.call(this, attr.namespaceURI,
       attr.name, attr.value);
     return existing;
   }],
   ["getElementsByTagNameNS", function (ns, local) {
     var self = this;
     return makeCollection(function () {
       return elementsByTagNs(self, ns, String(local));
     });
   }]].forEach(function (pair) {
    // XML elements shadow these on XmlElementProto; host
    // elements get the JS implementation in both engines
    // (QuickJS's host getElementsByTagNameNS is replaced so
    // collection shape matches tok).
    tryDef(ElementProto, pair[0], {
      value: pair[1], writable: true, configurable: true
    });
  });
  // Host document: createCDATASection / createAttributeNS /
  // getElementsByTagNameNS / evaluate family / implementation
  // createDocument. XML documents shadow on XmlDocumentProto.
  [["createCDATASection", function (data) {
     if (String(data).indexOf("]]>") >= 0) {
       throw domError("InvalidCharacterError",
         "CDATA data must not contain ]]>");
     }
     // Host DOM has no CDATA node kind; a text node is the
     // honest host shape (XML documents get real CDATA).
     return this.createTextNode(String(data));
   }],
   ["createAttributeNS", function (ns, qname) {
     var v = validateNs(ns, String(qname));
     var attr = makeAttr(null, v.ns, String(qname), "");
     return attr;
   }],
   ["getElementsByTagNameNS", function (ns, local) {
     var self = this;
     return makeCollection(function () {
       return elementsByTagNs(self, ns, String(local));
     });
   }],
   ["evaluate", function (source, contextNode, resolver,
                          type, result) {
     return xpathEvaluate(source, contextNode || this,
       resolver, type, result);
   }],
   ["createExpression", function (source, resolver) {
     return makeXPathExpression(source, resolver);
   }],
   ["createNSResolver", function (node) {
     return makeNSResolver(node || this.documentElement);
   }]].forEach(function (pair) {
    tryDef(DocumentProto, pair[0], {
      value: pair[1], writable: true, configurable: true
    });
  });
  // document.implementation.createDocument /
  // createDocumentType / createHTMLDocument on the host
  // document. Applied lazily: at install time QuickJS has
  // no DOM host attached and G.document throws. The
  // original createHTMLDocument is captured first (the
  // HTML parser builds on the host's detached tree).
  var originalCreateHTML = new WeakMap();
  var patchedImpls = new WeakSet();
  var ensuringPatches = false;
  function ensureHostPatches() {
    if (ensuringPatches) return;
    var doc = hostDocument();
    if (!doc) return;
    ensuringPatches = true;
    try {
      var hostImpl = doc.implementation;
      if (!hostImpl || patchedImpls.has(hostImpl)) return;
      if (hostImpl.createHTMLDocument) {
        originalCreateHTML.set(hostImpl,
          hostImpl.createHTMLDocument);
      }
      var xmlImpl = implementationFor(doc);
      hostImpl.createDocument = xmlImpl.createDocument;
      hostImpl.createDocumentType =
        xmlImpl.createDocumentType;
      hostImpl.createHTMLDocument =
        xmlImpl.createHTMLDocument;
      patchedImpls.add(hostImpl);
    } catch (e) { /* implementation may be frozen */ }
    ensuringPatches = false;
  }
  ensureHostPatches();
  // QuickJS installs before a DOM host attaches, so the
  // implementation patch above may not have run yet; wrap
  // the getter so first access patches the returned object.
  try {
    var implDesc = Object.getOwnPropertyDescriptor(
      DocumentProto, "implementation");
    if (implDesc && typeof implDesc.get === "function" &&
        implDesc.configurable) {
      var origImplGet = implDesc.get;
      Object.defineProperty(DocumentProto, "implementation", {
        configurable: true, enumerable: true,
        get: function () {
          var impl = origImplGet.call(this);
          ensureHostPatches();
          return impl;
        }
      });
    }
  } catch (e) { /* getter may be frozen */ }

  // ---------- globals ----------
  defGlobal("DOMParser", DOMParserCtor);
  defGlobal("XMLSerializer", XMLSerializerCtor);
  defGlobal("XMLDocument",
    illegalCtor("XMLDocument", XmlDocumentProto));
  if (!("HTMLDocument" in G)) {
    var HtmlDocumentProto = Object.create(DocumentProto);
    defGlobal("HTMLDocument",
      illegalCtor("HTMLDocument", HtmlDocumentProto));
  }
  defGlobal("CDATASection",
    illegalCtor("CDATASection", XmlCdataProto));
  defGlobal("ProcessingInstruction",
    illegalCtor("ProcessingInstruction", XmlPiProto));
  defGlobal("Attr", illegalCtor("Attr", XmlAttrProto));
  defGlobal("DocumentType",
    illegalCtor("DocumentType", XmlDoctypeProto));
  defGlobal("NamedNodeMap",
    illegalCtor("NamedNodeMap", {}));
  defGlobal("XPathEvaluator", XPathEvaluatorCtor);
  defGlobal("XPathExpression", XPathExpressionCtor);
  defGlobal("XPathResult", XPathResultCtor);
  if (!("DOMImplementation" in G)) {
    defGlobal("DOMImplementation",
      illegalCtor("DOMImplementation", {}));
  }

  // XHR responseXML / responseType=document hook (tok
  // prelude + QuickJS xhr.rs call this with the decoded
  // body and the final MIME type; null = not XML/HTML).
  Object.defineProperty(G, "__plutoXmlParseForXhr", {
    configurable: true,
    value: function (text, mime) {
      ensureHostPatches();
      var essence = String(mime || "").split(";")[0]
        .trim().toLowerCase();
      if (essence === "text/html") {
        return parseHtmlDocument(String(text), null);
      }
      if (essence === "text/xml" ||
          essence === "application/xml" ||
          essence.slice(-4) === "+xml") {
        return parseXml(String(text), essence);
      }
      return null;
    }
  });
})();

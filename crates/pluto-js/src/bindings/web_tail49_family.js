// Web tail 49 (Erin 2026-12-29 "finish em"): remaining
// named web APIs from the 426-interface audit — SVG element
// interfaces + XSLT, sensors/detectors/worklets/media,
// navigation/cookie-store/scheduler/misc. One shared file
// run verbatim in both engines (QuickJS via api178.rs;
// tok-js prelude parts 46/47/48 split at markers below).
// Honest limits documented per section: no sensor host,
// no media encoder, no GPU adapter, navigation single-entry.
/*
 * section-svg.js -- SVG element interfaces, XSLTProcessor, HTMLModElement,
 * HTMLUnknownElement and DOMQuad for Pluto.
 *
 * Standalone IIFE, ES5-ish (var/function only; Symbol, WeakMap and
 * Object.setPrototypeOf are feature-detected), so it runs under QuickJS
 * and tok-js as well as Node/browsers.
 *
 * Honesty notes / deliberate deviations, so nobody mistakes this for a
 * renderer:
 *  - Only globals that are missing are installed. A native implementation
 *    is never overwritten, and document.createElement{,NS} is only wrapped
 *    when at least one class here was installed and wrapping succeeds.
 *  - SVG geometry properties (x/y/width/height/cx/cy/r/x1..y2, text x/y,
 *    use/image x/y/width/height) are plain numbers parsed from the
 *    attribute (units/% ignored, missing/invalid -> 0), NOT spec
 *    SVGAnimatedLength objects. Setters write the attribute back.
 *  - viewBox is a plain {x,y,width,height} that also carries baseVal and
 *    animVal copies of the same box. points is a real Array of {x,y}
 *    with numberOfItems/getItem/etc. attached. href is a plain string
 *    (href attribute, falling back to xlink:href).
 *  - getBBox() is approximated from geometry attributes / children;
 *    there is no layout, transform or stroke contribution. getCTM() and
 *    getScreenCTM() return null (not rendered), as the spec allows.
 *  - Path length/point sampling parses M/L/H/V/C/S/Q/T/A/Z (absolute and
 *    relative, implicit repeats); curves/arcs are flattened by sampling.
 *  - Text metrics are approximated at 0.6 * font-size per character
 *    (font-size attribute, else 16), unless textLength is set.
 *  - XSLTProcessor stores the stylesheet and parameters, but there is no
 *    XSLT engine here. transformToFragment() only runs a small, explicit
 *    subset (literal result elements, xsl:text, xsl:value-of and
 *    xsl:copy-of with simple selects, xsl:apply-templates to a matching
 *    template) and only when DOMParser is available to parse the
 *    stylesheet/source; anything else throws NotSupportedError rather
 *    than returning a faked empty fragment. transformToDocument() always
 *    throws NotSupportedError.
 */
(function (global) {
  'use strict';

  var hasOwn = Object.prototype.hasOwnProperty;

  function isObject(v) {
    return v !== null && (typeof v === 'object' || typeof v === 'function');
  }

  function define(obj, name, descriptor) {
    descriptor.configurable = true;
    if (!hasOwn.call(descriptor, 'enumerable')) descriptor.enumerable = true;
    try { Object.defineProperty(obj, name, descriptor); } catch (e) { /* frozen proto: leave it */ }
  }

  function makeError(name, message) {
    var err = null;
    if (typeof global.DOMException === 'function') {
      try { err = new global.DOMException(message, name); } catch (e) { err = null; }
    }
    if (!err) {
      err = new Error(message);
      err.name = name;
    }
    return err;
  }
  function notSupported(message) { return makeError('NotSupportedError', message); }
  function typeError(message) { return new TypeError(message); }

  function setProto(obj, proto) {
    if (typeof Object.setPrototypeOf === 'function') {
      Object.setPrototypeOf(obj, proto);
    } else {
      obj.__proto__ = proto; // eslint-disable-line no-proto
    }
  }
  function getProto(obj) {
    if (typeof Object.getPrototypeOf === 'function') return Object.getPrototypeOf(obj);
    return obj.__proto__; // eslint-disable-line no-proto
  }
  function chainContains(obj, target) {
    var p = obj;
    var guard = 0;
    while (p && guard < 100) {
      if (p === target) return true;
      p = getProto(p);
      guard++;
    }
    return false;
  }

  /* ---- attribute helpers (work on real elements and plain stubs) ---- */

  function getAttr(el, name) {
    var v = null;
    if (el && typeof el.getAttribute === 'function') {
      try { v = el.getAttribute(name); } catch (e) { v = null; }
      if (v !== null && v !== undefined) return String(v);
      return null;
    }
    if (el && isObject(el.attributes)) {
      var a = el.attributes[name];
      if (typeof a === 'string') return a;
      if (a && typeof a.value === 'string') return a.value;
      if (typeof el.attributes.length === 'number') {
        for (var i = 0; i < el.attributes.length; i++) {
          var item = el.attributes[i];
          if (item && item.name === name) return String(item.value);
        }
      }
    }
    return null;
  }

  function setAttr(el, name, value) {
    if (!el) return false;
    if (value === null || value === undefined) {
      if (typeof el.removeAttribute === 'function') {
        try { el.removeAttribute(name); return true; } catch (e) { return false; }
      }
      return false;
    }
    if (typeof el.setAttribute === 'function') {
      try { el.setAttribute(name, String(value)); return true; } catch (e) { return false; }
    }
    return false;
  }

  function parseNumber(value, fallback) {
    if (value === null || value === undefined) return fallback;
    var n = parseFloat(String(value));
    return isFinite(n) ? n : fallback;
  }
  function numAttr(el, name, fallback) {
    return parseNumber(getAttr(el, name), fallback);
  }

  function numericProp(proto, prop, attr, fallback) {
    define(proto, prop, {
      get: function () { return numAttr(this, attr, fallback); },
      set: function (v) { setAttr(this, attr, Number(v)); }
    });
  }
  function stringProp(proto, prop, attr, fallback) {
    define(proto, prop, {
      get: function () {
        var v = getAttr(this, attr);
        return v === null ? fallback : v;
      },
      set: function (v) { setAttr(this, attr, v === null || v === undefined ? null : String(v)); }
    });
  }
  function hrefProp(proto) {
    define(proto, 'href', {
      get: function () {
        var v = getAttr(this, 'href');
        if (v === null && typeof this.getAttributeNS === 'function') {
          try { v = this.getAttributeNS('http://www.w3.org/1999/xlink', 'href'); } catch (e) { v = null; }
        }
        if (v === null) v = getAttr(this, 'xlink:href');
        return v === null ? '' : String(v);
      },
      set: function (v) { setAttr(this, 'href', v === null || v === undefined ? '' : String(v)); }
    });
  }

  /* ---- plain geometry value objects ---- */

  function bboxObject(x, y, width, height) {
    x = Number(x) || 0; y = Number(y) || 0;
    width = Math.max(0, Number(width) || 0);
    height = Math.max(0, Number(height) || 0);
    if (typeof global.DOMRect === 'function') {
      try { return new global.DOMRect(x, y, width, height); } catch (e) { /* fall through */ }
    }
    return {
      x: x, y: y, width: width, height: height,
      top: y, left: x, right: x + width, bottom: y + height,
      toJSON: function () { return { x: x, y: y, width: width, height: height }; }
    };
  }

  function pointObject(x, y) {
    x = Number(x) || 0; y = Number(y) || 0;
    if (typeof global.DOMPoint === 'function') {
      try {
        var p = new global.DOMPoint({ x: x, y: y, z: 0, w: 1 });
        if (p && p.x === x && p.y === y) return p;
      } catch (e) { /* fall through */ }
    }
    return {
      x: x, y: y, z: 0, w: 1,
      toJSON: function () { return { x: x, y: y, z: 0, w: 1 }; }
    };
  }

  function parseNumberList(text) {
    if (!text) return [];
    var parts = String(text).match(/[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g);
    if (!parts) return [];
    var out = [];
    for (var i = 0; i < parts.length; i++) out.push(parseFloat(parts[i]));
    return out;
  }

  /* ---- class factory: illegal constructors, correct chains ---- */

  // info[name] = { ctor, installed, baseWasObject, reparented }
  var info = {};

  function baseCtor(kind) {
    if (kind === 'svg' && typeof global.SVGElement === 'function') return global.SVGElement;
    if (kind === 'html' && typeof global.HTMLElement === 'function') return global.HTMLElement;
    if (kind !== 'object' && typeof global.Element === 'function') return global.Element;
    return null;
  }

  function makeIllegalCtor(name, kind) {
    // A named function expression gives the right .name in every engine.
    var ctor = (function (n) {
      var f = function () { throw typeError('Illegal constructor'); };
      try { Object.defineProperty(f, 'name', { value: n, configurable: true }); } catch (e) { /* ok */ }
      return f;
    })(name);
    var base = baseCtor(kind);
    var baseProto = base && isObject(base.prototype) ? base.prototype : Object.prototype;
    ctor.prototype = Object.create(baseProto);
    define(ctor.prototype, 'constructor', { value: ctor, enumerable: false, writable: true });
    if (typeof Symbol !== 'undefined' && Symbol.toStringTag) {
      define(ctor.prototype, Symbol.toStringTag, { value: name, enumerable: false });
    }
    if (base) {
      try { setProto(ctor, base); } catch (e) { /* keep Function.prototype */ }
    }
    return { ctor: ctor, baseWasObject: baseProto === Object.prototype };
  }

  function installIllegal(name, kind) {
    if (typeof global[name] !== 'undefined') {
      info[name] = { ctor: global[name], installed: false, baseWasObject: false, reparented: false };
      return global[name];
    }
    var made = makeIllegalCtor(name, kind);
    global[name] = made.ctor;
    info[name] = { ctor: made.ctor, installed: true, baseWasObject: made.baseWasObject, reparented: false };
    return made.ctor;
  }

  function installConstructible(name, ctor) {
    if (typeof global[name] !== 'undefined') {
      info[name] = { ctor: global[name], installed: false, baseWasObject: false, reparented: false };
      return global[name];
    }
    define(ctor.prototype, 'constructor', { value: ctor, enumerable: false, writable: true });
    if (typeof Symbol !== 'undefined' && Symbol.toStringTag) {
      define(ctor.prototype, Symbol.toStringTag, { value: name, enumerable: false });
    }
    global[name] = ctor;
    info[name] = { ctor: ctor, installed: true, baseWasObject: false, reparented: false };
    return ctor;
  }

  /* ---- shared SVG behaviour ---- */

  function childrenOf(el) {
    var kids = el && (el.children || el.childNodes);
    var out = [];
    if (kids && typeof kids.length === 'number') {
      for (var i = 0; i < kids.length; i++) {
        if (kids[i] && (kids[i].nodeType === undefined || kids[i].nodeType === 1)) out.push(kids[i]);
      }
    }
    return out;
  }

  function unionBBox(el) {
    var kids = childrenOf(el);
    var found = false;
    var minX = 0, minY = 0, maxX = 0, maxY = 0;
    for (var i = 0; i < kids.length; i++) {
      var kid = kids[i];
      if (typeof kid.getBBox !== 'function') continue;
      var b = null;
      try { b = kid.getBBox(); } catch (e) { b = null; }
      if (!b || !isFinite(b.x) || !isFinite(b.y)) continue;
      if (!found) {
        minX = b.x; minY = b.y; maxX = b.x + (b.width || 0); maxY = b.y + (b.height || 0);
        found = true;
      } else {
        minX = Math.min(minX, b.x); minY = Math.min(minY, b.y);
        maxX = Math.max(maxX, b.x + (b.width || 0));
        maxY = Math.max(maxY, b.y + (b.height || 0));
      }
    }
    return found ? bboxObject(minX, minY, maxX - minX, maxY - minY) : null;
  }

  var bboxDepth = 0;
  function bboxFor(el, kind) {
    if (bboxDepth > 16) return bboxObject(0, 0, 0, 0); // <use> cycles etc.
    bboxDepth++;
    try {
      var w, h, r, pts, i, minX, minY, maxX, maxY;
      switch (kind) {
        case 'rect':
        case 'image':
          return bboxObject(numAttr(el, 'x', 0), numAttr(el, 'y', 0),
            numAttr(el, 'width', 0), numAttr(el, 'height', 0));
        case 'use':
          w = numAttr(el, 'width', 0); h = numAttr(el, 'height', 0);
          if ((w === 0 || h === 0)) {
            var ref = resolveUseTarget(el);
            if (ref && typeof ref.getBBox === 'function') {
              var rb = null;
              try { rb = ref.getBBox(); } catch (e) { rb = null; }
              if (rb) {
                return bboxObject(numAttr(el, 'x', 0) + (rb.x || 0),
                  numAttr(el, 'y', 0) + (rb.y || 0),
                  w || rb.width || 0, h || rb.height || 0);
              }
            }
          }
          return bboxObject(numAttr(el, 'x', 0), numAttr(el, 'y', 0), w, h);
        case 'circle':
          r = Math.max(0, numAttr(el, 'r', 0));
          return bboxObject(numAttr(el, 'cx', 0) - r, numAttr(el, 'cy', 0) - r, r * 2, r * 2);
        case 'line':
          minX = Math.min(numAttr(el, 'x1', 0), numAttr(el, 'x2', 0));
          maxX = Math.max(numAttr(el, 'x1', 0), numAttr(el, 'x2', 0));
          minY = Math.min(numAttr(el, 'y1', 0), numAttr(el, 'y2', 0));
          maxY = Math.max(numAttr(el, 'y1', 0), numAttr(el, 'y2', 0));
          return bboxObject(minX, minY, maxX - minX, maxY - minY);
        case 'polygon':
          pts = parsePoints(getAttr(el, 'points'));
          if (!pts.length) return bboxObject(0, 0, 0, 0);
          minX = maxX = pts[0].x; minY = maxY = pts[0].y;
          for (i = 1; i < pts.length; i++) {
            minX = Math.min(minX, pts[i].x); maxX = Math.max(maxX, pts[i].x);
            minY = Math.min(minY, pts[i].y); maxY = Math.max(maxY, pts[i].y);
          }
          return bboxObject(minX, minY, maxX - minX, maxY - minY);
        case 'path': {
          var flat = flattenPath(getAttr(el, 'd') || '');
          if (!flat.points.length) return bboxObject(0, 0, 0, 0);
          minX = maxX = flat.points[0].x; minY = maxY = flat.points[0].y;
          for (i = 1; i < flat.points.length; i++) {
            minX = Math.min(minX, flat.points[i].x); maxX = Math.max(maxX, flat.points[i].x);
            minY = Math.min(minY, flat.points[i].y); maxY = Math.max(maxY, flat.points[i].y);
          }
          return bboxObject(minX, minY, maxX - minX, maxY - minY);
        }
        case 'text': {
          var fs = fontSizeOf(el);
          return bboxObject(numAttr(el, 'x', 0), numAttr(el, 'y', 0) - fs,
            computedTextLength(el), fs);
        }
        case 'svg': {
          var ub = unionBBox(el);
          if (ub) return ub;
          var vb = parseViewBox(getAttr(el, 'viewBox'));
          if (vb.width || vb.height) return bboxObject(vb.x, vb.y, vb.width, vb.height);
          return bboxObject(numAttr(el, 'x', 0), numAttr(el, 'y', 0),
            numAttr(el, 'width', 0), numAttr(el, 'height', 0));
        }
        case 'g':
        default: {
          var gb = unionBBox(el);
          return gb || bboxObject(0, 0, 0, 0);
        }
      }
    } finally {
      bboxDepth--;
    }
  }

  function resolveUseTarget(el) {
    var href = getAttr(el, 'href') || getAttr(el, 'xlink:href') || '';
    if (href.charAt(0) !== '#' || href.length < 2) return null;
    var id = href.slice(1);
    var doc = el.ownerDocument || global.document;
    if (doc && typeof doc.getElementById === 'function') {
      try { return doc.getElementById(id); } catch (e) { return null; }
    }
    return null;
  }

  function addGraphicsCommon(proto, kind) {
    define(proto, 'getBBox', {
      value: function () { return bboxFor(this, kind); }, writable: true
    });
    // No layout in this layer: null is the spec answer for "not rendered".
    define(proto, 'getCTM', { value: function () { return null; }, writable: true });
    define(proto, 'getScreenCTM', { value: function () { return null; }, writable: true });
  }

  function parseViewBox(text) {
    var nums = parseNumberList(text);
    if (nums.length !== 4) return { x: 0, y: 0, width: 0, height: 0 };
    return { x: nums[0], y: nums[1], width: nums[2], height: nums[3] };
  }
  function viewBoxObject(box) {
    var base = { x: box.x, y: box.y, width: box.width, height: box.height };
    return {
      x: box.x, y: box.y, width: box.width, height: box.height,
      baseVal: base,
      animVal: { x: box.x, y: box.y, width: box.width, height: box.height }
    };
  }

  function parsePoints(text) {
    var nums = parseNumberList(text);
    var pts = [];
    for (var i = 0; i + 1 < nums.length; i += 2) pts.push({ x: nums[i], y: nums[i + 1] });
    return pts;
  }
  function formatPoints(pts) {
    var parts = [];
    for (var i = 0; i < pts.length; i++) parts.push(pts[i].x + ',' + pts[i].y);
    return parts.join(' ');
  }
  function pointsProp(proto) {
    define(proto, 'points', {
      get: function () {
        var el = this;
        var pts = parsePoints(getAttr(el, 'points'));
        function write() { setAttr(el, 'points', formatPoints(pts)); sync(); }
        function sync() { pts.numberOfItems = pts.length; }
        function checkItem(item) {
          if (!item || !isFinite(Number(item.x)) || !isFinite(Number(item.y))) {
            throw typeError('points item must have numeric x and y');
          }
          return { x: Number(item.x), y: Number(item.y) };
        }
        pts.numberOfItems = pts.length;
        pts.getItem = function (index) {
          index = Number(index) || 0;
          if (index < 0 || index >= pts.length) throw makeError('IndexSizeError', 'points index out of range');
          return pts[index];
        };
        pts.clear = function () { pts.length = 0; write(); };
        pts.initialize = function (item) {
          var p = checkItem(item); pts.length = 0; pts.push(p); write(); return p;
        };
        pts.appendItem = function (item) {
          var p = checkItem(item); pts.push(p); write(); return p;
        };
        pts.insertItemBefore = function (item, index) {
          var p = checkItem(item);
          index = Math.max(0, Math.min(pts.length, Number(index) || 0));
          pts.splice(index, 0, p); write(); return p;
        };
        pts.replaceItem = function (item, index) {
          var p = checkItem(item);
          index = Number(index) || 0;
          if (index < 0 || index >= pts.length) throw makeError('IndexSizeError', 'points index out of range');
          pts[index] = p; write(); return p;
        };
        pts.removeItem = function (index) {
          index = Number(index) || 0;
          if (index < 0 || index >= pts.length) throw makeError('IndexSizeError', 'points index out of range');
          var removed = pts.splice(index, 1)[0]; write(); return removed;
        };
        return pts;
      },
      set: function (v) {
        if (typeof v === 'string') { setAttr(this, 'points', v); return; }
        if (v && typeof v.length === 'number') {
          var pts = [];
          for (var i = 0; i < v.length; i++) pts.push({ x: Number(v[i].x) || 0, y: Number(v[i].y) || 0 });
          setAttr(this, 'points', formatPoints(pts));
          return;
        }
        setAttr(this, 'points', '');
      }
    });
    // animatedPoints: same attribute-backed list (no animation here).
    define(proto, 'animatedPoints', {
      get: function () { return this.points; }
    });
  }

  /* ---- path flattening: M/L/H/V/C/S/Q/T/A/Z, abs + rel ---- */

  function flattenPath(d) {
    var tokens = String(d || '').match(/[MmLlHhVvCcSsQqTtAaZz]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || [];
    var segments = []; // {x1,y1,x2,y2,length}
    var points = [];
    var cur = { x: 0, y: 0 };
    var start = { x: 0, y: 0 };
    var haveCur = false;
    var prevCmd = '';
    var prevCubicCtrl = null;
    var prevQuadCtrl = null;
    var i = 0;

    function isCmd(t) { return t !== undefined && /^[A-Za-z]$/.test(t); }
    function nextNum() {
      if (i >= tokens.length || isCmd(tokens[i])) return null;
      return parseFloat(tokens[i++]);
    }
    function lineTo(x, y) {
      if (haveCur) {
        var dx = x - cur.x, dy = y - cur.y;
        segments.push({ x1: cur.x, y1: cur.y, x2: x, y2: y, length: Math.sqrt(dx * dx + dy * dy) });
      }
      cur = { x: x, y: y };
      haveCur = true;
      points.push({ x: x, y: y });
    }
    function sampleCubic(x1, y1, x2, y2, x, y) {
      var sx = cur.x, sy = cur.y;
      var approx = Math.abs(x1 - sx) + Math.abs(y1 - sy) + Math.abs(x2 - x1) +
        Math.abs(y2 - y1) + Math.abs(x - x2) + Math.abs(y - y2);
      var steps = Math.max(16, Math.min(128, Math.ceil(approx / 4)));
      for (var s = 1; s <= steps; s++) {
        var t = s / steps, u = 1 - t;
        var px = u * u * u * sx + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t * t * t * x;
        var py = u * u * u * sy + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t * t * t * y;
        lineTo(px, py);
      }
      cur = { x: x, y: y };
    }
    function sampleQuad(x1, y1, x, y) {
      var sx = cur.x, sy = cur.y;
      var approx = Math.abs(x1 - sx) + Math.abs(y1 - sy) + Math.abs(x - x1) + Math.abs(y - y1);
      var steps = Math.max(16, Math.min(128, Math.ceil(approx / 4)));
      for (var s = 1; s <= steps; s++) {
        var t = s / steps, u = 1 - t;
        lineTo(u * u * sx + 2 * u * t * x1 + t * t * x,
               u * u * sy + 2 * u * t * y1 + t * t * y);
      }
      cur = { x: x, y: y };
    }
    function sampleArc(rx, ry, rotation, largeArc, sweep, x, y) {
      // Endpoint -> centre parameterisation (SVG spec F.6.5), sampled.
      var sx = cur.x, sy = cur.y;
      rx = Math.abs(rx); ry = Math.abs(ry);
      if (rx === 0 || ry === 0 || (sx === x && sy === y)) { lineTo(x, y); return; }
      var phi = (rotation % 360) * Math.PI / 180;
      var cosPhi = Math.cos(phi), sinPhi = Math.sin(phi);
      var dx = (sx - x) / 2, dy = (sy - y) / 2;
      var x1p = cosPhi * dx + sinPhi * dy;
      var y1p = -sinPhi * dx + cosPhi * dy;
      var lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
      if (lambda > 1) { var scale = Math.sqrt(lambda); rx *= scale; ry *= scale; }
      var num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
      var den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
      var co = den === 0 ? 0 : Math.sqrt(Math.max(0, num / den));
      if ((largeArc ? 1 : 0) === (sweep ? 1 : 0)) co = -co;
      var cxp = co * rx * y1p / ry;
      var cyp = -co * ry * x1p / rx;
      var cx = cosPhi * cxp - sinPhi * cyp + (sx + x) / 2;
      var cy = sinPhi * cxp + cosPhi * cyp + (sy + y) / 2;
      function angle(ux, uy, vx, vy) {
        var dot = ux * vx + uy * vy;
        var len = Math.sqrt((ux * ux + uy * uy) * (vx * vx + vy * vy));
        var a = Math.acos(Math.max(-1, Math.min(1, len === 0 ? 1 : dot / len)));
        return (ux * vy - uy * vx < 0) ? -a : a;
      }
      var theta1 = angle(1, 0, (x1p - cxp) / rx, (y1p - cyp) / ry);
      var dTheta = angle((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
      if (!sweep && dTheta > 0) dTheta -= 2 * Math.PI;
      if (sweep && dTheta < 0) dTheta += 2 * Math.PI;
      var steps = Math.max(16, Math.min(128, Math.ceil(Math.abs(dTheta) * Math.max(rx, ry) / 4)));
      for (var s = 1; s <= steps; s++) {
        var t = theta1 + dTheta * (s / steps);
        var ex = rx * Math.cos(t), ey = ry * Math.sin(t);
        lineTo(cx + cosPhi * ex - sinPhi * ey, cy + sinPhi * ex + cosPhi * ey);
      }
      cur = { x: x, y: y };
    }

    var cmd = '';
    while (i < tokens.length) {
      if (isCmd(tokens[i])) { cmd = tokens[i++]; }
      else if (!cmd) { break; }
      // else: implicit repeat of cmd (M/m repeats become L/l below)
      var upper = cmd.toUpperCase();
      var rel = cmd !== upper;
      var a, b, c, e, f, g, x, y;
      if (upper === 'Z') {
        if (haveCur && (cur.x !== start.x || cur.y !== start.y)) lineTo(start.x, start.y);
        cur = { x: start.x, y: start.y };
        prevCmd = 'Z'; prevCubicCtrl = null; prevQuadCtrl = null;
        cmd = '';
        continue;
      }
      if (upper === 'M' || upper === 'L' || upper === 'T') {
        a = nextNum(); b = nextNum();
        if (a === null || b === null) break;
        x = rel ? cur.x + a : a; y = rel ? cur.y + b : b;
        if (upper === 'M') {
          cur = { x: x, y: y }; start = { x: x, y: y }; haveCur = true;
          points.push({ x: x, y: y });
          cmd = rel ? 'l' : 'L'; // implicit lineto for following pairs
          prevCubicCtrl = null; prevQuadCtrl = null;
        } else if (upper === 'L') {
          lineTo(x, y); prevCubicCtrl = null; prevQuadCtrl = null;
        } else { // T: smooth quadratic
          var qx = (prevCmd === 'Q' || prevCmd === 'T') && prevQuadCtrl
            ? 2 * cur.x - prevQuadCtrl.x : cur.x;
          var qy = (prevCmd === 'Q' || prevCmd === 'T') && prevQuadCtrl
            ? 2 * cur.y - prevQuadCtrl.y : cur.y;
          prevQuadCtrl = { x: qx, y: qy }; prevCubicCtrl = null;
          sampleQuad(qx, qy, x, y);
        }
        prevCmd = upper;
      } else if (upper === 'H') {
        a = nextNum(); if (a === null) break;
        lineTo(rel ? cur.x + a : a, cur.y);
        prevCmd = 'H'; prevCubicCtrl = null; prevQuadCtrl = null;
      } else if (upper === 'V') {
        a = nextNum(); if (a === null) break;
        lineTo(cur.x, rel ? cur.y + a : a);
        prevCmd = 'V'; prevCubicCtrl = null; prevQuadCtrl = null;
      } else if (upper === 'C') {
        a = nextNum(); b = nextNum(); c = nextNum(); e = nextNum(); f = nextNum(); g = nextNum();
        if (a === null || b === null || c === null || e === null || f === null || g === null) break;
        var cx1 = rel ? cur.x + a : a, cy1 = rel ? cur.y + b : b;
        var cx2 = rel ? cur.x + c : c, cy2 = rel ? cur.y + e : e;
        x = rel ? cur.x + f : f; y = rel ? cur.y + g : g;
        prevCubicCtrl = { x: cx2, y: cy2 }; prevQuadCtrl = null;
        sampleCubic(cx1, cy1, cx2, cy2, x, y);
        prevCmd = 'C';
      } else if (upper === 'S') {
        a = nextNum(); b = nextNum(); c = nextNum(); e = nextNum();
        if (a === null || b === null || c === null || e === null) break;
        var sx1 = (prevCmd === 'C' || prevCmd === 'S') && prevCubicCtrl
          ? 2 * cur.x - prevCubicCtrl.x : cur.x;
        var sy1 = (prevCmd === 'C' || prevCmd === 'S') && prevCubicCtrl
          ? 2 * cur.y - prevCubicCtrl.y : cur.y;
        var sx2 = rel ? cur.x + a : a, sy2 = rel ? cur.y + b : b;
        x = rel ? cur.x + c : c; y = rel ? cur.y + e : e;
        prevCubicCtrl = { x: sx2, y: sy2 }; prevQuadCtrl = null;
        sampleCubic(sx1, sy1, sx2, sy2, x, y);
        prevCmd = 'S';
      } else if (upper === 'Q') {
        a = nextNum(); b = nextNum(); c = nextNum(); e = nextNum();
        if (a === null || b === null || c === null || e === null) break;
        var qx2 = rel ? cur.x + a : a, qy2 = rel ? cur.y + b : b;
        x = rel ? cur.x + c : c; y = rel ? cur.y + e : e;
        prevQuadCtrl = { x: qx2, y: qy2 }; prevCubicCtrl = null;
        sampleQuad(qx2, qy2, x, y);
        prevCmd = 'Q';
      } else if (upper === 'A') {
        a = nextNum(); b = nextNum(); c = nextNum(); e = nextNum(); f = nextNum(); g = nextNum();
        var h = nextNum();
        if (a === null || b === null || c === null || e === null || f === null || g === null || h === null) break;
        x = rel ? cur.x + g : g; y = rel ? cur.y + h : h;
        prevCubicCtrl = null; prevQuadCtrl = null;
        sampleArc(a, b, c, e !== 0, f !== 0, x, y);
        prevCmd = 'A';
      } else {
        break;
      }
    }

    var total = 0;
    for (var s2 = 0; s2 < segments.length; s2++) total += segments[s2].length;
    return { segments: segments, points: points, totalLength: total, end: cur };
  }

  /* ---- text metrics (approximate, see header) ---- */

  function fontSizeOf(el) {
    var v = parseNumber(getAttr(el, 'font-size'), NaN);
    if (isFinite(v) && v > 0) return v;
    var style = el && el.style;
    if (style && typeof style === 'object' && style.fontSize) {
      v = parseFloat(style.fontSize);
      if (isFinite(v) && v > 0) return v;
    }
    if (typeof style === 'string') {
      var m = /font-size\s*:\s*([\d.]+)/.exec(style);
      if (m) { v = parseFloat(m[1]); if (isFinite(v) && v > 0) return v; }
    }
    return 16;
  }
  function textOf(el) {
    if (el && typeof el.textContent === 'string') return el.textContent;
    return '';
  }
  function charWidthOf(el) {
    var text = textOf(el);
    var declared = parseNumber(getAttr(el, 'textLength'), NaN);
    if (isFinite(declared) && declared > 0 && text.length > 0) return declared / text.length;
    return fontSizeOf(el) * 0.6;
  }
  function computedTextLength(el) {
    var declared = parseNumber(getAttr(el, 'textLength'), NaN);
    if (isFinite(declared) && declared >= 0 && getAttr(el, 'textLength') !== null) return declared;
    return textOf(el).length * charWidthOf(el);
  }

  /* ---- SVG element interfaces ---- */

  function makeMatrix(a, b, c, d, e, f) {
    var m = { a: a, b: b, c: c, d: d, e: e, f: f };
    m.multiply = function (o) {
      o = o || {};
      var oa = Number(o.a), ob = Number(o.b), oc = Number(o.c),
          od = Number(o.d), oe = Number(o.e), of_ = Number(o.f);
      if (!isFinite(oa)) oa = 1; if (!isFinite(ob)) ob = 0;
      if (!isFinite(oc)) oc = 0; if (!isFinite(od)) od = 1;
      if (!isFinite(oe)) oe = 0; if (!isFinite(of_)) of_ = 0;
      return makeMatrix(
        m.a * oa + m.c * ob, m.b * oa + m.d * ob,
        m.a * oc + m.c * od, m.b * oc + m.d * od,
        m.a * oe + m.c * of_ + m.e, m.b * oe + m.d * of_ + m.f);
    };
    m.inverse = function () {
      var det = m.a * m.d - m.b * m.c;
      if (!det) throw makeError('InvalidStateError', 'matrix is not invertible');
      return makeMatrix(m.d / det, -m.b / det, -m.c / det, m.a / det,
        (m.c * m.f - m.d * m.e) / det, (m.b * m.e - m.a * m.f) / det);
    };
    m.translate = function (tx, ty) {
      return m.multiply(makeMatrix(1, 0, 0, 1, Number(tx) || 0, Number(ty) || 0));
    };
    m.scale = function (sx, sy) {
      sx = Number(sx); sy = sy === undefined ? sx : Number(sy);
      return m.multiply(makeMatrix(sx, 0, 0, sy, 0, 0));
    };
    m.rotate = function (degrees) {
      var rad = (Number(degrees) || 0) * Math.PI / 180;
      var cos = Math.cos(rad), sin = Math.sin(rad);
      return m.multiply(makeMatrix(cos, sin, -sin, cos, 0, 0));
    };
    m.flipX = function () { return m.multiply(makeMatrix(-1, 0, 0, 1, 0, 0)); };
    m.flipY = function () { return m.multiply(makeMatrix(1, 0, 0, -1, 0, 0)); };
    m.skewX = function (degrees) {
      return m.multiply(makeMatrix(1, 0, Math.tan((Number(degrees) || 0) * Math.PI / 180), 1, 0, 0));
    };
    m.skewY = function (degrees) {
      return m.multiply(makeMatrix(1, Math.tan((Number(degrees) || 0) * Math.PI / 180), 0, 1, 0, 0));
    };
    return m;
  }

  function makeSVGPoint(x, y) {
    var p = { x: Number(x) || 0, y: Number(y) || 0 };
    p.matrixTransform = function (matrix) {
      var m = matrix || {};
      var a = isFinite(Number(m.a)) ? Number(m.a) : 1;
      var b = Number(m.b) || 0, c = Number(m.c) || 0;
      var d = isFinite(Number(m.d)) ? Number(m.d) : 1;
      var e = Number(m.e) || 0, f = Number(m.f) || 0;
      return makeSVGPoint(a * p.x + c * p.y + e, b * p.x + d * p.y + f);
    };
    return p;
  }

  var SVGSVGElement = installIllegal('SVGSVGElement', 'svg');
  if (info.SVGSVGElement.installed) {
    var svgProto = SVGSVGElement.prototype;
    numericProp(svgProto, 'x', 'x', 0);
    numericProp(svgProto, 'y', 'y', 0);
    numericProp(svgProto, 'width', 'width', 0);
    numericProp(svgProto, 'height', 'height', 0);
    stringProp(svgProto, 'preserveAspectRatio', 'preserveAspectRatio', 'xMidYMid meet');
    define(svgProto, 'viewBox', {
      get: function () { return viewBoxObject(parseViewBox(getAttr(this, 'viewBox'))); },
      set: function (v) {
        if (typeof v === 'string') { setAttr(this, 'viewBox', v); return; }
        if (v && typeof v === 'object') {
          var box = v.baseVal && typeof v.baseVal === 'object' ? v.baseVal : v;
          setAttr(this, 'viewBox',
            (Number(box.x) || 0) + ' ' + (Number(box.y) || 0) + ' ' +
            (Number(box.width) || 0) + ' ' + (Number(box.height) || 0));
          return;
        }
        setAttr(this, 'viewBox', null);
      }
    });
    define(svgProto, 'currentScale', {
      get: function () { return isFinite(this.__plutoCurrentScale) ? this.__plutoCurrentScale : 1; },
      set: function (v) { this.__plutoCurrentScale = Number(v); }
    });
    define(svgProto, 'currentTranslate', {
      get: function () {
        if (!this.__plutoCurrentTranslate) this.__plutoCurrentTranslate = makeSVGPoint(0, 0);
        return this.__plutoCurrentTranslate;
      },
      set: function (v) {
        this.__plutoCurrentTranslate = makeSVGPoint(v && v.x, v && v.y);
      }
    });
    define(svgProto, 'createSVGPoint', {
      value: function () { return makeSVGPoint(0, 0); }, writable: true
    });
    define(svgProto, 'createSVGMatrix', {
      value: function () { return makeMatrix(1, 0, 0, 1, 0, 0); }, writable: true
    });
    define(svgProto, 'createSVGRect', {
      value: function () { return { x: 0, y: 0, width: 0, height: 0 }; }, writable: true
    });
    define(svgProto, 'createSVGLength', {
      value: function () {
        return {
          value: 0, unitType: 1, valueInSpecifiedUnits: 0, valueAsString: '0',
          newValueSpecifiedUnits: function (unitType, value) {
            this.unitType = unitType; this.value = value;
            this.valueInSpecifiedUnits = value; this.valueAsString = String(value);
          },
          convertToSpecifiedUnits: function (unitType) { this.unitType = unitType; }
        };
      }, writable: true
    });
    define(svgProto, 'getElementById', {
      value: function (id) {
        var doc = this.ownerDocument || global.document;
        if (doc && typeof doc.getElementById === 'function') {
          try {
            var found = doc.getElementById(id);
            if (found) return found;
          } catch (e) { /* search below */ }
        }
        var stack = childrenOf(this);
        while (stack.length) {
          var node = stack.shift();
          if (getAttr(node, 'id') === String(id)) return node;
          var kids = childrenOf(node);
          for (var i = 0; i < kids.length; i++) stack.push(kids[i]);
        }
        return null;
      }, writable: true
    });
    addGraphicsCommon(svgProto, 'svg');
  }

  var SVGPathElement = installIllegal('SVGPathElement', 'svg');
  if (info.SVGPathElement.installed) {
    var pathProto = SVGPathElement.prototype;
    define(pathProto, 'pathLength', {
      get: function () {
        var v = getAttr(this, 'pathLength');
        return v === null ? null : parseNumber(v, null);
      },
      set: function (v) { setAttr(this, 'pathLength', v === null || v === undefined ? null : Number(v)); }
    });
    define(pathProto, 'getTotalLength', {
      value: function () { return flattenPath(getAttr(this, 'd') || '').totalLength; },
      writable: true
    });
    define(pathProto, 'getPointAtLength', {
      value: function (distance) {
        var flat = flattenPath(getAttr(this, 'd') || '');
        if (!flat.segments.length) {
          var only = flat.points.length ? flat.points[0] : { x: 0, y: 0 };
          return pointObject(only.x, only.y);
        }
        var target = Number(distance);
        if (!isFinite(target) || target < 0) target = 0;
        if (target > flat.totalLength) target = flat.totalLength;
        var walked = 0;
        for (var i = 0; i < flat.segments.length; i++) {
          var seg = flat.segments[i];
          if (walked + seg.length >= target) {
            var t = seg.length === 0 ? 0 : (target - walked) / seg.length;
            return pointObject(seg.x1 + (seg.x2 - seg.x1) * t,
                               seg.y1 + (seg.y2 - seg.y1) * t);
          }
          walked += seg.length;
        }
        var last = flat.segments[flat.segments.length - 1];
        return pointObject(last.x2, last.y2);
      }, writable: true
    });
    addGraphicsCommon(pathProto, 'path');
  }

  var SVGRectElement = installIllegal('SVGRectElement', 'svg');
  if (info.SVGRectElement.installed) {
    var rectProto = SVGRectElement.prototype;
    numericProp(rectProto, 'x', 'x', 0);
    numericProp(rectProto, 'y', 'y', 0);
    numericProp(rectProto, 'width', 'width', 0);
    numericProp(rectProto, 'height', 'height', 0);
    numericProp(rectProto, 'rx', 'rx', 0);
    numericProp(rectProto, 'ry', 'ry', 0);
    addGraphicsCommon(rectProto, 'rect');
  }

  var SVGCircleElement = installIllegal('SVGCircleElement', 'svg');
  if (info.SVGCircleElement.installed) {
    var circleProto = SVGCircleElement.prototype;
    numericProp(circleProto, 'cx', 'cx', 0);
    numericProp(circleProto, 'cy', 'cy', 0);
    numericProp(circleProto, 'r', 'r', 0);
    addGraphicsCommon(circleProto, 'circle');
  }

  var SVGLineElement = installIllegal('SVGLineElement', 'svg');
  if (info.SVGLineElement.installed) {
    var lineProto = SVGLineElement.prototype;
    numericProp(lineProto, 'x1', 'x1', 0);
    numericProp(lineProto, 'y1', 'y1', 0);
    numericProp(lineProto, 'x2', 'x2', 0);
    numericProp(lineProto, 'y2', 'y2', 0);
    addGraphicsCommon(lineProto, 'line');
  }

  var SVGPolygonElement = installIllegal('SVGPolygonElement', 'svg');
  if (info.SVGPolygonElement.installed) {
    pointsProp(SVGPolygonElement.prototype);
    addGraphicsCommon(SVGPolygonElement.prototype, 'polygon');
  }

  var SVGGElement = installIllegal('SVGGElement', 'svg');
  if (info.SVGGElement.installed) {
    addGraphicsCommon(SVGGElement.prototype, 'g');
  }

  var SVGImageElement = installIllegal('SVGImageElement', 'svg');
  if (info.SVGImageElement.installed) {
    var imageProto = SVGImageElement.prototype;
    numericProp(imageProto, 'x', 'x', 0);
    numericProp(imageProto, 'y', 'y', 0);
    numericProp(imageProto, 'width', 'width', 0);
    numericProp(imageProto, 'height', 'height', 0);
    hrefProp(imageProto);
    stringProp(imageProto, 'preserveAspectRatio', 'preserveAspectRatio', 'xMidYMid meet');
    stringProp(imageProto, 'crossOrigin', 'crossorigin', null);
    addGraphicsCommon(imageProto, 'image');
  }

  var SVGUseElement = installIllegal('SVGUseElement', 'svg');
  if (info.SVGUseElement.installed) {
    var useProto = SVGUseElement.prototype;
    numericProp(useProto, 'x', 'x', 0);
    numericProp(useProto, 'y', 'y', 0);
    numericProp(useProto, 'width', 'width', 0);
    numericProp(useProto, 'height', 'height', 0);
    hrefProp(useProto);
    // No shadow tree is built here, so there is honestly no instance root.
    define(useProto, 'instanceRoot', { get: function () { return null; } });
    define(useProto, 'animatedInstanceRoot', { get: function () { return null; } });
    addGraphicsCommon(useProto, 'use');
  }

  var SVGTextElement = installIllegal('SVGTextElement', 'svg');
  if (info.SVGTextElement.installed) {
    var textProto = SVGTextElement.prototype;
    numericProp(textProto, 'x', 'x', 0);
    numericProp(textProto, 'y', 'y', 0);
    numericProp(textProto, 'dx', 'dx', 0);
    numericProp(textProto, 'dy', 'dy', 0);
    define(textProto, 'textLength', {
      get: function () {
        var v = getAttr(this, 'textLength');
        return v === null ? null : parseNumber(v, null);
      },
      set: function (v) { setAttr(this, 'textLength', v === null || v === undefined ? null : Number(v)); }
    });
    stringProp(textProto, 'lengthAdjust', 'lengthAdjust', 'spacing');
    function checkCharIndex(el, index) {
      index = Number(index);
      if (!isFinite(index) || index < 0 || index >= textOf(el).length) {
        throw makeError('IndexSizeError', 'character index out of range');
      }
      return Math.floor(index);
    }
    define(textProto, 'getNumberOfChars', {
      value: function () { return textOf(this).length; }, writable: true
    });
    define(textProto, 'getComputedTextLength', {
      value: function () { return computedTextLength(this); }, writable: true
    });
    define(textProto, 'getSubStringLength', {
      value: function (charnum, nchars) {
        var start = checkCharIndex(this, charnum);
        var count = Number(nchars);
        if (!isFinite(count) || count < 0) {
          throw makeError('IndexSizeError', 'character count out of range');
        }
        count = Math.min(Math.floor(count), textOf(this).length - start);
        return count * charWidthOf(this);
      }, writable: true
    });
    define(textProto, 'getStartPositionOfChar', {
      value: function (charnum) {
        var index = checkCharIndex(this, charnum);
        return pointObject(numAttr(this, 'x', 0) + index * charWidthOf(this),
                           numAttr(this, 'y', 0));
      }, writable: true
    });
    define(textProto, 'getEndPositionOfChar', {
      value: function (charnum) {
        var index = checkCharIndex(this, charnum);
        return pointObject(numAttr(this, 'x', 0) + (index + 1) * charWidthOf(this),
                           numAttr(this, 'y', 0));
      }, writable: true
    });
    define(textProto, 'getExtentOfChar', {
      value: function (charnum) {
        var index = checkCharIndex(this, charnum);
        var fs = fontSizeOf(this);
        return bboxObject(numAttr(this, 'x', 0) + index * charWidthOf(this),
                          numAttr(this, 'y', 0) - fs, charWidthOf(this), fs);
      }, writable: true
    });
    define(textProto, 'getRotationOfChar', {
      value: function (charnum) { checkCharIndex(this, charnum); return 0; },
      writable: true
    });
    define(textProto, 'getCharNumAtPosition', {
      value: function (point) {
        if (!point || !isFinite(Number(point.x))) return -1;
        var cw = charWidthOf(this);
        if (cw <= 0) return -1;
        var index = Math.floor((Number(point.x) - numAttr(this, 'x', 0)) / cw);
        return index >= 0 && index < textOf(this).length ? index : -1;
      }, writable: true
    });
    define(textProto, 'selectSubString', {
      value: function () {
        throw notSupported('text selection is not implemented in this layer');
      }, writable: true
    });
    addGraphicsCommon(textProto, 'text');
  }

  /* ---- HTML element interfaces ---- */

  var HTMLModElement = installIllegal('HTMLModElement', 'html');
  if (info.HTMLModElement.installed) {
    stringProp(HTMLModElement.prototype, 'cite', 'cite', '');
    stringProp(HTMLModElement.prototype, 'dateTime', 'datetime', '');
  }

  var HTMLUnknownElement = installIllegal('HTMLUnknownElement', 'html');
  // No extra members: that is the point of the interface.

  /* ---- DOMQuad ---- */

  function quadPoint(init) {
    init = init && typeof init === 'object' ? init : {};
    var x = init.x === undefined ? 0 : Number(init.x);
    var y = init.y === undefined ? 0 : Number(init.y);
    var z = init.z === undefined ? 0 : Number(init.z);
    var w = init.w === undefined ? 1 : Number(init.w);
    if (typeof global.DOMPointReadOnly === 'function') {
      try {
        var p = new global.DOMPointReadOnly({ x: x, y: y, z: z, w: w });
        if (p && p.x === x && p.y === y) return p;
      } catch (e) { /* fall through */ }
    }
    var point = {};
    define(point, 'x', { value: x });
    define(point, 'y', { value: y });
    define(point, 'z', { value: z });
    define(point, 'w', { value: w });
    define(point, 'toJSON', {
      value: function () { return { x: x, y: y, z: z, w: w }; }, writable: true
    });
    if (typeof Symbol !== 'undefined' && Symbol.toStringTag) {
      define(point, Symbol.toStringTag, { value: 'DOMPointReadOnly', enumerable: false });
    }
    return point;
  }

  function DOMQuad(p1, p2, p3, p4) {
    if (!(this instanceof DOMQuad)) {
      throw typeError("Failed to construct 'DOMQuad': Please use the 'new' operator");
    }
    define(this, 'p1', { value: quadPoint(p1) });
    define(this, 'p2', { value: quadPoint(p2) });
    define(this, 'p3', { value: quadPoint(p3) });
    define(this, 'p4', { value: quadPoint(p4) });
  }
  define(DOMQuad.prototype, 'getBounds', {
    value: function () {
      var xs = [this.p1.x, this.p2.x, this.p3.x, this.p4.x];
      var ys = [this.p1.y, this.p2.y, this.p3.y, this.p4.y];
      var minX = Math.min.apply(null, xs), maxX = Math.max.apply(null, xs);
      var minY = Math.min.apply(null, ys), maxY = Math.max.apply(null, ys);
      return bboxObject(minX, minY, maxX - minX, maxY - minY);
    }, writable: true
  });
  define(DOMQuad.prototype, 'toJSON', {
    value: function () {
      function pt(p) { return { x: p.x, y: p.y, z: p.z, w: p.w }; }
      return { p1: pt(this.p1), p2: pt(this.p2), p3: pt(this.p3), p4: pt(this.p4) };
    }, writable: true
  });
  define(DOMQuad, 'fromRect', {
    value: function (rect) {
      rect = rect && typeof rect === 'object' ? rect : {};
      var x = Number(rect.x) || 0, y = Number(rect.y) || 0;
      var w = Number(rect.width) || 0, h = Number(rect.height) || 0;
      return new DOMQuad(
        { x: x, y: y }, { x: x + w, y: y },
        { x: x + w, y: y + h }, { x: x, y: y + h });
    }, writable: true
  });
  define(DOMQuad, 'fromQuad', {
    value: function (other) {
      other = other && typeof other === 'object' ? other : {};
      return new DOMQuad(other.p1, other.p2, other.p3, other.p4);
    }, writable: true
  });
  var DOMQuadCtor = installConstructible('DOMQuad', DOMQuad);

  /* ---- XSLTProcessor (stored stylesheet + small honest subset) ---- */

  var xsltState = null;
  if (typeof WeakMap === 'function') {
    try { xsltState = new WeakMap(); } catch (e) { xsltState = null; }
  }
  function stateOf(processor) {
    if (xsltState) {
      var s = xsltState.get(processor);
      if (!s) { s = { stylesheet: null, parameters: {} }; xsltState.set(processor, s); }
      return s;
    }
    if (!processor.__plutoXsltState) {
      try {
        Object.defineProperty(processor, '__plutoXsltState', {
          value: { stylesheet: null, parameters: {} },
          writable: true, configurable: true, enumerable: false
        });
      } catch (e) {
        processor.__plutoXsltState = { stylesheet: null, parameters: {} };
      }
    }
    return processor.__plutoXsltState;
  }

  function localNameOf(node) {
    if (!node) return '';
    if (node.localName) return String(node.localName);
    var tag = String(node.tagName || node.nodeName || '');
    var colon = tag.indexOf(':');
    return colon === -1 ? tag : tag.slice(colon + 1);
  }
  function isXslNode(node) {
    if (!node || node.nodeType !== 1) return false;
    if (node.namespaceURI === 'http://www.w3.org/1999/XSL/Transform') return true;
    var tag = String(node.tagName || node.nodeName || '');
    return tag.indexOf('xsl:') === 0;
  }
  function nodeChildren(node) {
    var kids = node && node.childNodes;
    var out = [];
    if (kids && typeof kids.length === 'number') {
      for (var i = 0; i < kids.length; i++) out.push(kids[i]);
    }
    return out;
  }
  function textContentOf(node) {
    if (!node) return '';
    if (typeof node.textContent === 'string') return node.textContent;
    if (node.nodeType === 3 || node.nodeType === 4) return String(node.nodeValue || '');
    var parts = [];
    var kids = nodeChildren(node);
    for (var i = 0; i < kids.length; i++) parts.push(textContentOf(kids[i]));
    return parts.join('');
  }

  function serializeNode(node) {
    if (typeof node === 'string') return node;
    if (typeof global.XMLSerializer === 'function') {
      try { return new global.XMLSerializer().serializeToString(node); } catch (e) { /* below */ }
    }
    if (node && typeof node.outerHTML === 'string') return node.outerHTML;
    if (node && node.documentElement && typeof node.documentElement.outerHTML === 'string') {
      return node.documentElement.outerHTML;
    }
    return null;
  }
  function parseXml(xml) {
    var doc = new global.DOMParser().parseFromString(xml, 'text/xml');
    if (!doc || !doc.documentElement) return null;
    if (localNameOf(doc.documentElement) === 'parsererror') return null;
    return doc;
  }

  // Simple select support: ".", "text()", "@attr", "a/b", "/a/b".
  // Anything richer is reported as unsupported, never guessed.
  function resolveSelectNode(context, select, sourceDoc) {
    select = String(select === null || select === undefined ? '.' : select).replace(/^\s+|\s+$/g, '');
    if (select === '.' || select === '') return context;
    if (select === '/') return sourceDoc;
    var node = context;
    var path = select;
    if (path.charAt(0) === '/') { node = sourceDoc; path = path.slice(1); }
    var steps = path.split('/');
    for (var i = 0; i < steps.length; i++) {
      var step = steps[i];
      if (!step || step === '.') continue;
      if (step === 'text()' || step.charAt(0) === '@') return node; // handled as value
      if (/[\[\]():*|]/.test(step)) {
        throw notSupported('XSLT select "' + select + '" is beyond the supported subset');
      }
      var kids = nodeChildren(node);
      var next = null;
      for (var j = 0; j < kids.length; j++) {
        if (kids[j].nodeType === 1 && localNameOf(kids[j]) === step) { next = kids[j]; break; }
      }
      if (!next) return null;
      node = next;
    }
    return node;
  }
  function resolveSelectValue(context, select, sourceDoc) {
    var trimmed = String(select === null || select === undefined ? '.' : select)
      .replace(/^\s+|\s+$/g, '');
    if (trimmed.charAt(0) === '@') {
      var attr = trimmed.slice(1);
      if (/[\[\]():*|/]/.test(attr)) {
        throw notSupported('XSLT select "' + trimmed + '" is beyond the supported subset');
      }
      var v = context && typeof context.getAttribute === 'function'
        ? context.getAttribute(attr) : getAttr(context, attr);
      return v === null || v === undefined ? '' : String(v);
    }
    if (/\/@/.test(trimmed)) {
      var slash = trimmed.lastIndexOf('/@');
      var owner = resolveSelectNode(context, trimmed.slice(0, slash), sourceDoc);
      return owner ? resolveSelectValue(owner, trimmed.slice(slash + 1), sourceDoc) : '';
    }
    var node = resolveSelectNode(context, trimmed.replace(/\/text\(\)$/, ''), sourceDoc);
    return node ? textContentOf(node) : '';
  }

  function appendNode(parent, node) {
    if (parent && typeof parent.appendChild === 'function') parent.appendChild(node);
    else if (parent && parent.childNodes && typeof parent.childNodes.push === 'function') {
      parent.childNodes.push(node);
    } else {
      throw notSupported('output document cannot accept result nodes');
    }
  }
  function makeText(outputDoc, text) {
    if (typeof outputDoc.createTextNode === 'function') return outputDoc.createTextNode(text);
    throw notSupported('output document has no createTextNode');
  }
  function makeElement(outputDoc, node) {
    var tag = String(node.tagName || node.nodeName || localNameOf(node));
    var el = null;
    if (node.namespaceURI && typeof outputDoc.createElementNS === 'function') {
      el = outputDoc.createElementNS(node.namespaceURI, tag);
    } else if (typeof outputDoc.createElement === 'function') {
      el = outputDoc.createElement(tag);
    }
    if (!el) throw notSupported('output document cannot create elements');
    var attrs = node.attributes;
    if (attrs && typeof attrs.length === 'number') {
      for (var i = 0; i < attrs.length; i++) {
        var attr = attrs[i];
        if (!attr || !attr.name) continue;
        if (attr.name.indexOf('xsl:') === 0 || attr.name.indexOf('xmlns') === 0) continue;
        if (typeof el.setAttribute === 'function') el.setAttribute(attr.name, String(attr.value));
      }
    }
    return el;
  }

  function processTemplateChildren(nodes, context, sourceDoc, outputDoc, parent, templates) {
    for (var i = 0; i < nodes.length; i++) {
      var node = nodes[i];
      if (!node) continue;
      if (node.nodeType === 3 || node.nodeType === 4) {
        // Whitespace-only template text is stripped by XSLT; keep real text.
        var text = String(node.nodeValue !== undefined ? node.nodeValue : textContentOf(node));
        if (/^\s+$/.test(text)) continue;
        appendNode(parent, makeText(outputDoc, text));
        continue;
      }
      if (node.nodeType === 8) continue; // comments in the stylesheet
      if (node.nodeType !== 1) continue;
      if (isXslNode(node)) {
        var name = localNameOf(node);
        if (name === 'text') {
          appendNode(parent, makeText(outputDoc, textContentOf(node)));
        } else if (name === 'value-of') {
          appendNode(parent, makeText(outputDoc,
            resolveSelectValue(context, getAttr(node, 'select'), sourceDoc)));
        } else if (name === 'copy-of') {
          var target = resolveSelectNode(context, getAttr(node, 'select'), sourceDoc);
          if (target && target.nodeType === 1) {
            var copy = null;
            if (typeof outputDoc.importNode === 'function') {
              try { copy = outputDoc.importNode(target, true); } catch (e) { copy = null; }
            }
            if (!copy && typeof target.cloneNode === 'function') copy = target.cloneNode(true);
            if (!copy) throw notSupported('cannot copy the selected node into the output document');
            appendNode(parent, copy);
          } else if (target) {
            appendNode(parent, makeText(outputDoc, textContentOf(target)));
          }
        } else if (name === 'apply-templates') {
          var select = getAttr(node, 'select');
          var targetNode = select === null ? context
            : resolveSelectNode(context, select, sourceDoc);
          var template = null;
          var wanted = targetNode && targetNode.nodeType === 1 ? localNameOf(targetNode) : null;
          for (var t = 0; t < templates.length; t++) {
            var match = getAttr(templates[t], 'match');
            if (match === wanted || match === '*' || match === '/*') { template = templates[t]; break; }
          }
          if (!template) {
            // Built-in rule: recurse into children, text passes through.
            if (targetNode) {
              appendNode(parent, makeText(outputDoc, textContentOf(targetNode)));
            }
          } else {
            processTemplateChildren(nodeChildren(template), targetNode, sourceDoc,
              outputDoc, parent, templates);
          }
        } else {
          throw notSupported('xsl:' + name + ' is beyond the supported XSLT subset');
        }
        continue;
      }
      // Literal result element: copy it, processing its children.
      var el = makeElement(outputDoc, node);
      appendNode(parent, el);
      processTemplateChildren(nodeChildren(node), context, sourceDoc, outputDoc, el, templates);
    }
  }

  function XSLTProcessor() {
    if (!(this instanceof XSLTProcessor)) {
      throw typeError("Failed to construct 'XSLTProcessor': Please use the 'new' operator");
    }
    stateOf(this);
  }
  define(XSLTProcessor.prototype, 'importStylesheet', {
    value: function (style) {
      if (!isObject(style)) {
        throw typeError('importStylesheet requires a stylesheet node');
      }
      stateOf(this).stylesheet = style;
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'setParameter', {
    value: function (namespaceURI, localName, value) {
      var key = String(namespaceURI || '') + '\u0000' + String(localName);
      stateOf(this).parameters[key] = value;
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'getParameter', {
    value: function (namespaceURI, localName) {
      var key = String(namespaceURI || '') + '\u0000' + String(localName);
      var params = stateOf(this).parameters;
      return hasOwn.call(params, key) ? params[key] : null;
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'removeParameter', {
    value: function (namespaceURI, localName) {
      var key = String(namespaceURI || '') + '\u0000' + String(localName);
      delete stateOf(this).parameters[key];
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'clearParameters', {
    value: function () { stateOf(this).parameters = {}; }, writable: true
  });
  define(XSLTProcessor.prototype, 'reset', {
    value: function () {
      var s = stateOf(this);
      s.stylesheet = null;
      s.parameters = {};
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'transformToFragment', {
    value: function (source, outputDocument) {
      var s = stateOf(this);
      if (!s.stylesheet) {
        throw makeError('InvalidStateError', 'no stylesheet has been imported');
      }
      if (!isObject(source)) throw typeError('transformToFragment requires a source node');
      if (!isObject(outputDocument) ||
          typeof outputDocument.createDocumentFragment !== 'function') {
        throw typeError('transformToFragment requires an output document');
      }
      if (typeof global.DOMParser !== 'function') {
        throw notSupported('XSLT transformation is not supported: no DOMParser available');
      }
      var sheetXml = serializeNode(s.stylesheet);
      var sourceXml = serializeNode(source);
      if (sheetXml === null || sourceXml === null) {
        throw notSupported('XSLT transformation is not supported: stylesheet/source cannot be serialized');
      }
      var sheetDoc = parseXml(sheetXml);
      var sourceDoc = parseXml(sourceXml);
      if (!sheetDoc || !sourceDoc) {
        throw notSupported('XSLT transformation is not supported: stylesheet/source could not be parsed');
      }
      var root = sheetDoc.documentElement;
      var templates = [];
      var entryChildren = null;
      var entryContext = sourceDoc;
      if (isXslNode(root) &&
          (localNameOf(root) === 'stylesheet' || localNameOf(root) === 'transform')) {
        var top = nodeChildren(root);
        for (var i = 0; i < top.length; i++) {
          var child = top[i];
          if (child.nodeType !== 1) continue;
          if (isXslNode(child) && localNameOf(child) === 'template') {
            templates.push(child);
          } else if (isXslNode(child) &&
              (localNameOf(child) === 'output' || localNameOf(child) === 'strip-space' ||
               localNameOf(child) === 'preserve-space')) {
            continue; // no rendering options to honour in a fragment
          } else if (isXslNode(child)) {
            throw notSupported('xsl:' + localNameOf(child) +
              ' is beyond the supported XSLT subset');
          }
          // Non-XSL top-level elements are user data; XSLT ignores them.
        }
        var entry = null;
        for (var j = 0; j < templates.length; j++) {
          var match = getAttr(templates[j], 'match');
          if (match === '/' || match === '/*') { entry = templates[j]; break; }
        }
        if (!entry && templates.length === 1) entry = templates[0];
        if (!entry) {
          throw notSupported('stylesheet has no template matching the document root');
        }
        entryChildren = nodeChildren(entry);
        var entryMatch = getAttr(entry, 'match');
        entryContext = entryMatch === '/*' ? sourceDoc.documentElement : sourceDoc;
      } else {
        // Literal result element stylesheet: the root itself is the result.
        entryChildren = [root];
        entryContext = sourceDoc;
      }
      var fragment = outputDocument.createDocumentFragment();
      processTemplateChildren(entryChildren, entryContext, sourceDoc,
        outputDocument, fragment, templates);
      return fragment;
    }, writable: true
  });
  define(XSLTProcessor.prototype, 'transformToDocument', {
    value: function () {
      throw notSupported('transformToDocument is not supported; use transformToFragment');
    }, writable: true
  });
  var XSLTProcessorCtor = installConstructible('XSLTProcessor', XSLTProcessor);

  /* ---- document.createElement{,NS} prototype fix-up (only if safe) ---- */

  var SVG_NS = 'http://www.w3.org/2000/svg';
  var XHTML_NS = 'http://www.w3.org/1999/xhtml';

  var svgTagClasses = {
    svg: 'SVGSVGElement', path: 'SVGPathElement', rect: 'SVGRectElement',
    circle: 'SVGCircleElement', image: 'SVGImageElement', text: 'SVGTextElement',
    use: 'SVGUseElement', g: 'SVGGElement', line: 'SVGLineElement',
    polygon: 'SVGPolygonElement'
  };

  // Known HTML tags: anything else (without a hyphen, which would make it a
  // valid custom-element name) is an HTMLUnknownElement. Obsolete tags that
  // have their own interfaces are listed so we never claim them.
  var knownHtmlTags = {};
  ('a abbr address area article aside audio b base bdi bdo blockquote body br ' +
   'button canvas caption cite code col colgroup data datalist dd del details ' +
   'dfn dialog div dl dt em embed fieldset figcaption figure footer form h1 h2 ' +
   'h3 h4 h5 h6 head header hgroup hr html i iframe img input ins kbd label ' +
   'legend li link main map mark math menu meta meter nav noscript object ol ' +
   'optgroup option output p param picture portal pre progress q rp rt ruby s ' +
   'samp script search section select slot small source span strong style sub ' +
   'summary sup svg table tbody td template textarea tfoot th thead time title ' +
   'tr track u ul var video wbr acronym applet basefont bgsound big blink ' +
   'center dir font frame frameset isindex keygen listing marquee menuitem ' +
   'multicol nextid nobr noembed noframes plaintext rb rtc spacer strike tt xmp'
  ).split(' ').forEach(function (tag) { knownHtmlTags[tag] = true; });

  function classInfoForHtmlTag(tag) {
    if (tag === 'ins' || tag === 'del') return info.HTMLModElement;
    if (tag === 'svg') return info.SVGSVGElement;
    if (knownHtmlTags[tag]) return null;
    if (tag.indexOf('-') !== -1) return null; // custom element name
    if (!/^[a-z][a-z0-9]*$/.test(tag)) return null;
    return info.HTMLUnknownElement;
  }

  function adjustPrototype(el, classInfo) {
    if (!el || (typeof el !== 'object' && typeof el !== 'function')) return el;
    if (!classInfo || !classInfo.installed) return el;
    var ctor = classInfo.ctor;
    try {
      if (el instanceof ctor) return el;
    } catch (e) { return el; }
    var origProto = null;
    try { origProto = getProto(el); } catch (e) { return el; }

    if (origProto && origProto !== Object.prototype &&
        !chainContains(ctor.prototype, origProto)) {
      if (classInfo.baseWasObject && !classInfo.reparented) {
        // No SVGElement/HTMLElement/Element chain to preserve: adopt the
        // element's own prototype as our parent so its methods survive.
        try {
          setProto(ctor.prototype, origProto);
          classInfo.reparented = true;
        } catch (e) { /* keep Object.prototype parent */ }
      } else if (classInfo.baseWasObject && classInfo.reparented) {
        // A second, unrelated element prototype: adjusting would drop its
        // methods, so leave this element alone rather than break it.
        return el;
      } else {
        // Preserve any methods living on the element's own prototype by
        // copying the ones our prototype does not already provide.
        try {
          var names = Object.getOwnPropertyNames(origProto);
          for (var i = 0; i < names.length; i++) {
            var name = names[i];
            if (name === 'constructor' || hasOwn.call(ctor.prototype, name)) continue;
            var descriptor = Object.getOwnPropertyDescriptor(origProto, name);
            if (descriptor) {
              try { Object.defineProperty(ctor.prototype, name, descriptor); } catch (e) { /* skip */ }
            }
          }
        } catch (e) { /* copying is best-effort */ }
      }
    }
    try { setProto(el, ctor.prototype); } catch (e) { /* frozen element: return as-is */ }
    return el;
  }

  function localPart(qualifiedName) {
    var name = String(qualifiedName === null || qualifiedName === undefined ? '' : qualifiedName);
    var colon = name.indexOf(':');
    return colon === -1 ? name : name.slice(colon + 1);
  }

  function patchDocument(doc) {
    if (!doc || (typeof doc !== 'object' && typeof doc !== 'function')) return false;
    var anyInstalled = false;
    for (var name in info) {
      if (hasOwn.call(info, name) && info[name].installed) { anyInstalled = true; break; }
    }
    if (!anyInstalled) return false;

    var patched = false;

    if (typeof doc.createElementNS === 'function' &&
        !doc.createElementNS.__plutoSvgWrapped) {
      var originalNS = doc.createElementNS;
      var wrappedNS = function (namespaceURI, qualifiedName) {
        var el = originalNS.apply(this, arguments);
        try {
          var local = localPart(qualifiedName);
          if (namespaceURI === SVG_NS && hasOwn.call(svgTagClasses, local)) {
            adjustPrototype(el, info[svgTagClasses[local]]);
          } else if (namespaceURI === XHTML_NS || namespaceURI === null ||
                     namespaceURI === undefined || namespaceURI === '') {
            adjustPrototype(el, classInfoForHtmlTag(local.toLowerCase()));
          }
          // Other namespaces (MathML, custom, ...) are left untouched.
        } catch (e) { /* never break element creation */ }
        return el;
      };
      wrappedNS.__plutoSvgWrapped = true;
      try {
        doc.createElementNS = wrappedNS;
        if (doc.createElementNS === wrappedNS) patched = true;
      } catch (e) { /* read-only document: leave it */ }
    }

    if (typeof doc.createElement === 'function' &&
        !doc.createElement.__plutoSvgWrapped) {
      var original = doc.createElement;
      var wrapped = function (tagName) {
        var el = original.apply(this, arguments);
        try {
          adjustPrototype(el, classInfoForHtmlTag(String(tagName).toLowerCase()));
        } catch (e) { /* never break element creation */ }
        return el;
      };
      wrapped.__plutoSvgWrapped = true;
      try {
        doc.createElement = wrapped;
        if (doc.createElement === wrapped) patched = true;
      } catch (e) { /* read-only document: leave it */ }
    }

    return patched;
  }

  try {
    if (typeof global.document !== 'undefined') patchDocument(global.document);
  } catch (e) { /* guard: no document, no patch */ }

  var api = {
    SVGSVGElement: SVGSVGElement,
    SVGPathElement: SVGPathElement,
    SVGRectElement: SVGRectElement,
    SVGCircleElement: SVGCircleElement,
    SVGImageElement: SVGImageElement,
    SVGTextElement: SVGTextElement,
    SVGUseElement: SVGUseElement,
    SVGGElement: SVGGElement,
    SVGLineElement: SVGLineElement,
    SVGPolygonElement: SVGPolygonElement,
    XSLTProcessor: XSLTProcessorCtor,
    HTMLModElement: HTMLModElement,
    HTMLUnknownElement: HTMLUnknownElement,
    DOMQuad: DOMQuadCtor
  };
  if (typeof module !== 'undefined' && module && module.exports) {
    module.exports = api;
  }
  return api;
})(typeof globalThis !== 'undefined' ? globalThis
  : typeof self !== 'undefined' ? self
  : typeof window !== 'undefined' ? window
  : typeof global !== 'undefined' ? global
  : this);

// === WEB_TAIL49 SPLIT 1 (build.rs splits here) ===
/*
 * section-devices.js -- device / worklet / recording interfaces for Pluto.
 *
 * Standalone IIFE, ES5-ish syntax (var/function/prototypes only), so it runs
 * under QuickJS and tok-js as well as in a browser-like host and under Node
 * for the stub test.  It defines each interface only when the host does not
 * already provide it; a native implementation is never overwritten.
 *
 * Honesty rules for this section (there is no sensor host, no shape-detection
 * engine, no worklet realm and no media encoder behind these interfaces):
 *   - Sensors construct, report null readings / null timestamp, and start()
 *     asynchronously fires an "error" event carrying a NotReadableError.
 *     They never invent readings.
 *   - Detectors' detect() always rejects with NotSupportedError and
 *     getSupportedFormats() resolves to an empty list.
 *   - Worklet global-scope constructors are illegal (as in the specs: those
 *     objects only exist inside a worklet realm, which this is not), the
 *     register* functions throw NotSupportedError, and addModule() rejects
 *     with NotSupportedError instead of pretending a module was loaded.
 *   - MediaRecorder is a real state machine over a MediaStream-like object,
 *     but with no encoder its dataavailable Blobs are empty (size 0).
 *   - navigator.mediaCapabilities answers supported/not from the MIME type
 *     alone and always reports smooth:false, powerEfficient:false, because
 *     nothing here can promise smooth or power-efficient playback.
 *   - PictureInPictureWindow is illegal to construct; width/height read 0
 *     for any object that somehow carries its prototype.
 */
(function (global) {
  'use strict';

  /* ------------------------------------------------------------------ */
  /* Small helpers                                                       */
  /* ------------------------------------------------------------------ */

  function isObject(v) {
    return v !== null && (typeof v === 'object' || typeof v === 'function');
  }

  function hasOwn(obj, name) {
    return Object.prototype.hasOwnProperty.call(obj, name);
  }

  function defineGlobal(name, value) {
    if (typeof global[name] === 'undefined') {
      try {
        Object.defineProperty(global, name, {
          value: value, writable: true, enumerable: false, configurable: true
        });
      } catch (e) {
        try { global[name] = value; } catch (e2) { /* host said no */ }
      }
    }
    return global[name];
  }

  /* Hidden (non-enumerable) writable field. */
  function hidden(obj, name, value) {
    try {
      Object.defineProperty(obj, name, {
        value: value, writable: true, enumerable: false, configurable: true
      });
    } catch (e) {
      obj[name] = value;
    }
    return obj;
  }

  function getter(obj, name, fn) {
    try {
      Object.defineProperty(obj, name, {
        get: fn, enumerable: true, configurable: true
      });
    } catch (e) { /* prototype frozen by host; leave it */ }
  }

  function schedule(fn) {
    if (typeof global.queueMicrotask === 'function') {
      global.queueMicrotask(fn);
    } else if (typeof Promise !== 'undefined' && Promise && Promise.resolve) {
      Promise.resolve().then(fn);
    } else if (typeof setTimeout === 'function') {
      setTimeout(fn, 0);
    } else {
      fn();
    }
  }

  /* Promise helpers with a minimal thenable fallback for hosts without
   * Promise, so the async APIs still behave asynchronously-ish. */
  function thenable(ok, value) {
    return {
      then: function (onFulfilled, onRejected) {
        var cb = ok ? onFulfilled : onRejected;
        if (typeof cb !== 'function') {
          return thenable(ok, value);
        }
        try {
          var result = cb(value);
          if (result && typeof result.then === 'function') { return result; }
          return thenable(true, result);
        } catch (e) {
          return thenable(false, e);
        }
      },
      'catch': function (onRejected) { return this.then(null, onRejected); }
    };
  }

  function promiseResolve(value) {
    if (typeof Promise !== 'undefined' && Promise && Promise.resolve) {
      return Promise.resolve(value);
    }
    return thenable(true, value);
  }

  function promiseReject(error) {
    if (typeof Promise !== 'undefined' && Promise && Promise.reject) {
      return Promise.reject(error);
    }
    return thenable(false, error);
  }

  /* ------------------------------------------------------------------ */
  /* DOMException / Event / EventTarget / Blob fallbacks (only if the   */
  /* host lacks them; native ones are used untouched).                   */
  /* ------------------------------------------------------------------ */

  var NativeDOMException = (typeof global.DOMException === 'function')
    ? global.DOMException : null;
  var NativeEvent = (typeof global.Event === 'function') ? global.Event : null;
  var NativeEventTarget = (typeof global.EventTarget === 'function')
    ? global.EventTarget : null;
  var NativeBlob = (typeof global.Blob === 'function') ? global.Blob : null;

  function makeDOMException(message, name) {
    if (NativeDOMException) {
      try { return new NativeDOMException(message, name); } catch (e) { /* fall through */ }
    }
    var err = new Error(message);
    err.name = name;
    return err;
  }

  function notSupported(message) {
    return makeDOMException(message, 'NotSupportedError');
  }

  function illegalConstructor(name) {
    return new TypeError(
      'Failed to construct \'' + name + '\': Illegal constructor');
  }

  /* Minimal Event, only installed when the host has none. */
  function FallbackEvent(type, init) {
    if (!(this instanceof FallbackEvent)) {
      throw new TypeError('Failed to construct \'Event\': ' +
        'Please use the \'new\' operator');
    }
    if (typeof type === 'undefined') {
      throw new TypeError('Failed to construct \'Event\': ' +
        '1 argument required, but only 0 present.');
    }
    init = isObject(init) ? init : {};
    hidden(this, '_type', String(type));
    hidden(this, '_bubbles', !!init.bubbles);
    hidden(this, '_cancelable', !!init.cancelable);
    hidden(this, '_composed', !!init.composed);
    hidden(this, '_target', null);
    hidden(this, '_currentTarget', null);
    hidden(this, '_defaultPrevented', false);
    hidden(this, '_stopPropagation', false);
    hidden(this, '_stopImmediate', false);
    hidden(this, '_timeStamp',
      (typeof Date !== 'undefined' && Date.now) ? Date.now() : 0);
  }
  getter(FallbackEvent.prototype, 'type', function () { return this._type; });
  getter(FallbackEvent.prototype, 'bubbles', function () { return !!this._bubbles; });
  getter(FallbackEvent.prototype, 'cancelable', function () { return !!this._cancelable; });
  getter(FallbackEvent.prototype, 'composed', function () { return !!this._composed; });
  getter(FallbackEvent.prototype, 'target', function () { return this._target || null; });
  getter(FallbackEvent.prototype, 'currentTarget', function () {
    return this._currentTarget || null;
  });
  getter(FallbackEvent.prototype, 'defaultPrevented', function () {
    return !!this._defaultPrevented;
  });
  getter(FallbackEvent.prototype, 'timeStamp', function () { return this._timeStamp || 0; });
  FallbackEvent.prototype.preventDefault = function () {
    if (this._cancelable) { this._defaultPrevented = true; }
  };
  FallbackEvent.prototype.stopPropagation = function () {
    this._stopPropagation = true;
  };
  FallbackEvent.prototype.stopImmediatePropagation = function () {
    this._stopPropagation = true;
    this._stopImmediate = true;
  };

  if (!NativeEvent) {
    defineGlobal('Event', FallbackEvent);
    NativeEvent = null; /* keep flag: events we build use FallbackEvent */
  }
  var EventCtor = (typeof global.Event === 'function') ? global.Event : FallbackEvent;

  function makeEvent(type) {
    try {
      return new EventCtor(type);
    } catch (e) {
      return new FallbackEvent(type);
    }
  }

  /* Attach a readonly-ish payload property (event.error, event.data, ...)
   * to an event object, shadowing any inherited accessor. */
  function eventPayload(event, name, value) {
    try {
      Object.defineProperty(event, name, {
        value: value, writable: false, enumerable: true, configurable: true
      });
    } catch (e) {
      try { event[name] = value; } catch (e2) { /* ignore */ }
    }
    return event;
  }

  /* EventTarget behaviour.
   *
   * Each instance carries its own listener registry and the prototype
   * methods below dispatch through it, while the prototype chain runs
   * through EventTarget.prototype when one exists, so
   * `instanceof EventTarget` holds.  Deliberately NOT Reflect.constructing
   * the host EventTarget: host brand checks are not portable (Node, for
   * example, rejects Reflect-constructed instances once the subclass
   * prototype carries its own `constructor` property, and a QuickJS/tok-js
   * host may have its own internal-slot rules).  The registry behaves the
   * same everywhere. */
  function initRegistry(obj) {
    if (!obj._listeners) { hidden(obj, '_listeners', {}); }
    return obj;
  }

  function makeEventTargetInstance(ctor, thisObj) {
    void ctor;
    return initRegistry(thisObj);
  }

  function listenerOptions(options) {
    if (typeof options === 'boolean') {
      return { capture: options, once: false, passive: false };
    }
    if (isObject(options)) {
      return {
        capture: !!options.capture,
        once: !!options.once,
        passive: !!options.passive
      };
    }
    return { capture: false, once: false, passive: false };
  }

  function addEventListenerImpl(type, listener, options) {
    if (!isObject(this)) {
      throw new TypeError('Failed to execute \'addEventListener\': ' +
        'Value of "this" must be of type EventTarget');
    }
    if (listener === null || typeof listener === 'undefined') { return; }
    if (typeof listener !== 'function' && !isObject(listener)) { return; }
    type = String(type);
    initRegistry(this); /* also covers Object.create(proto) instances */
    var opts = listenerOptions(options);
    var list = this._listeners[type];
    if (!list) { list = this._listeners[type] = []; }
    var i;
    for (i = 0; i < list.length; i++) {
      if (list[i].listener === listener && list[i].capture === opts.capture) {
        return; /* duplicate registration is a no-op */
      }
    }
    list.push({ listener: listener, capture: opts.capture, once: opts.once });
  }

  function removeEventListenerImpl(type, listener, options) {
    if (!isObject(this)) {
      throw new TypeError('Failed to execute \'removeEventListener\': ' +
        'Value of "this" must be of type EventTarget');
    }
    type = String(type);
    if (!this._listeners) { return; }
    var opts = listenerOptions(options);
    var list = this._listeners[type];
    if (!list) { return; }
    var i;
    for (i = 0; i < list.length; i++) {
      if (list[i].listener === listener && list[i].capture === opts.capture) {
        list.splice(i, 1);
        return;
      }
    }
  }

  function dispatchEventImpl(event) {
    if (!isObject(this)) {
      throw new TypeError('Failed to execute \'dispatchEvent\': ' +
        'Value of "this" must be of type EventTarget');
    }
    if (!isObject(event) || typeof event.type !== 'string') {
      throw new TypeError('Failed to execute \'dispatchEvent\': ' +
        'parameter 1 is not of type \'Event\'.');
    }
    initRegistry(this);
    /* Stamp target/currentTarget (own properties shadow the native
     * Event accessors), and observe stopImmediatePropagation on native
     * Events, whose internal flag is not readable, by wrapping it for
     * the duration of this dispatch. */
    var stopImmediate = false;
    var patchedStop = false;
    if (event instanceof FallbackEvent) {
      event._target = this;
      event._currentTarget = this;
      event._stopImmediate = false;
    } else {
      eventPayload(event, 'target', this);
      eventPayload(event, 'currentTarget', this);
      if (typeof event.stopImmediatePropagation === 'function') {
        var originalStop = event.stopImmediatePropagation;
        try {
          Object.defineProperty(event, 'stopImmediatePropagation', {
            value: function () {
              stopImmediate = true;
              return originalStop.call(event);
            },
            writable: true, enumerable: false, configurable: true
          });
          patchedStop = true;
        } catch (e) { /* frozen event; dispatch without observation */ }
      }
    }
    var list = this._listeners[event.type];
    if (list && list.length) {
      var snapshot = list.slice();
      var i, entry;
      for (i = 0; i < snapshot.length; i++) {
        entry = snapshot[i];
        if (stopImmediate || event._stopImmediate) { break; }
        /* Skip entries removed since the snapshot (unless once-removed). */
        if (list.indexOf(entry) === -1 && !entry.once) { continue; }
        if (entry.once) {
          var idx = list.indexOf(entry);
          if (idx !== -1) { list.splice(idx, 1); }
        }
        try {
          if (typeof entry.listener === 'function') {
            entry.listener.call(this, event);
          } else if (entry.listener &&
                     typeof entry.listener.handleEvent === 'function') {
            entry.listener.handleEvent(event);
          }
        } catch (e) {
          /* Listener exceptions are reported, not propagated, per DOM. */
          if (typeof global.reportError === 'function') {
            try { global.reportError(e); } catch (e2) { /* ignore */ }
          }
        }
      }
    }
    if (event instanceof FallbackEvent) {
      event._currentTarget = null;
    } else {
      eventPayload(event, 'currentTarget', null);
      if (patchedStop) {
        try { delete event.stopImmediatePropagation; } catch (e) { /* ignore */ }
      }
    }
    return !(event.cancelable && event.defaultPrevented);
  }

  /* Fallback EventTarget global, only when the host has none. */
  function FallbackEventTarget() {
    if (!(this instanceof FallbackEventTarget)) {
      throw new TypeError('Failed to construct \'EventTarget\': ' +
        'Please use the \'new\' operator');
    }
    initRegistry(this);
  }
  FallbackEventTarget.prototype.addEventListener = addEventListenerImpl;
  FallbackEventTarget.prototype.removeEventListener = removeEventListenerImpl;
  FallbackEventTarget.prototype.dispatchEvent = dispatchEventImpl;
  if (!NativeEventTarget) {
    defineGlobal('EventTarget', FallbackEventTarget);
  }
  var EventTargetProto = (typeof global.EventTarget === 'function' &&
    global.EventTarget.prototype)
    ? global.EventTarget.prototype : FallbackEventTarget.prototype;

  /* Wire a constructor's prototype: chain, constructor, toStringTag, and
   * (for EventTarget-derived interfaces) our registry dispatch trio. */
  function setupPrototype(ctor, name, baseProto, isEventTarget) {
    ctor.prototype = Object.create(baseProto || Object.prototype);
    try {
      Object.defineProperty(ctor.prototype, 'constructor', {
        value: ctor, writable: true, enumerable: false, configurable: true
      });
    } catch (e) { ctor.prototype.constructor = ctor; }
    if (typeof Symbol !== 'undefined' && Symbol && Symbol.toStringTag) {
      try {
        Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
          value: name, writable: false, enumerable: false, configurable: true
        });
      } catch (e) { /* ignore */ }
    }
    if (isEventTarget) {
      ctor.prototype.addEventListener = addEventListenerImpl;
      ctor.prototype.removeEventListener = removeEventListenerImpl;
      ctor.prototype.dispatchEvent = dispatchEventImpl;
    }
    return ctor.prototype;
  }

  /* on<event> handler property backed by a hidden slot plus a single
   * wrapper listener registered on first non-null assignment, so handler
   * ordering relative to addEventListener listeners is stable. */
  function handlerProperty(proto, propName, type) {
    var slot = '_on_' + type;
    var wrapperSlot = '_onwrap_' + type;
    try {
      Object.defineProperty(proto, propName, {
        enumerable: true,
        configurable: true,
        get: function () {
          return (typeof this[slot] === 'function') ? this[slot] : null;
        },
        set: function (fn) {
          hidden(this, slot, (typeof fn === 'function') ? fn : null);
          if (typeof fn === 'function' && !this[wrapperSlot]) {
            var self = this;
            var wrapper = function (event) {
              var handler = self[slot];
              if (typeof handler === 'function') {
                return handler.call(self, event);
              }
              return undefined;
            };
            hidden(this, wrapperSlot, wrapper);
            this.addEventListener(type, wrapper);
          }
        }
      });
    } catch (e) { /* ignore */ }
  }

  /* Minimal Blob, only installed when the host has none.  MediaRecorder's
   * dataavailable payload is an empty Blob, so this mostly needs size/type
   * and slice/text/arrayBuffer to not lie about emptiness. */
  function FallbackBlob(parts, options) {
    if (!(this instanceof FallbackBlob)) {
      throw new TypeError('Failed to construct \'Blob\': ' +
        'Please use the \'new\' operator');
    }
    var size = 0;
    var chunks = [];
    if (parts && typeof parts.length === 'number') {
      var i, part;
      for (i = 0; i < parts.length; i++) {
        part = parts[i];
        if (typeof part === 'string') {
          size += part.length;
          chunks.push(part);
        } else if (part && typeof part.size === 'number') {
          size += part.size;
          chunks.push(part);
        } else if (part && typeof part.byteLength === 'number') {
          size += part.byteLength;
          chunks.push(part);
        } else if (part !== null && typeof part !== 'undefined') {
          var s = String(part);
          size += s.length;
          chunks.push(s);
        }
      }
    }
    hidden(this, '_size', size);
    hidden(this, '_chunks', chunks);
    hidden(this, '_type',
      (options && typeof options.type === 'string') ? options.type : '');
  }
  getter(FallbackBlob.prototype, 'size', function () { return this._size || 0; });
  getter(FallbackBlob.prototype, 'type', function () { return this._type || ''; });
  FallbackBlob.prototype.slice = function (start, end, contentType) {
    var size = this._size || 0;
    var s = (typeof start === 'number') ? start : 0;
    var e = (typeof end === 'number') ? end : size;
    if (s < 0) { s = Math.max(size + s, 0); }
    if (e < 0) { e = Math.max(size + e, 0); }
    var blob = new FallbackBlob([], { type: contentType || '' });
    hidden(blob, '_size', Math.max(Math.min(e, size) - Math.min(s, size), 0));
    return blob;
  };
  FallbackBlob.prototype.text = function () {
    var out = '';
    var chunks = this._chunks || [];
    var i;
    for (i = 0; i < chunks.length; i++) {
      if (typeof chunks[i] === 'string') { out += chunks[i]; }
    }
    return promiseResolve(out);
  };
  FallbackBlob.prototype.arrayBuffer = function () {
    if (typeof ArrayBuffer !== 'undefined') {
      return promiseResolve(new ArrayBuffer(this._size || 0));
    }
    return promiseReject(notSupported('ArrayBuffer is not available'));
  };
  if (!NativeBlob) {
    defineGlobal('Blob', FallbackBlob);
  }
  var BlobCtor = (typeof global.Blob === 'function') ? global.Blob : FallbackBlob;

  function emptyBlob(type) {
    try {
      return new BlobCtor([], { type: type || '' });
    } catch (e) {
      return new FallbackBlob([], { type: type || '' });
    }
  }

  /* ------------------------------------------------------------------ */
  /* MIME type checking (shared by MediaRecorder + MediaCapabilities)    */
  /* ------------------------------------------------------------------ */

  var VIDEO_CODECS = {
    vp8: 1, vp9: 1, vp09: 1, av1: 1, av01: 1,
    avc1: 1, avc3: 1, hev1: 1, hvc1: 1, theora: 1, mp4v: 1
  };
  var AUDIO_CODECS = {
    opus: 1, vorbis: 1, mp4a: 1, aac: 1, mp3: 1, flac: 1,
    alac: 1, pcm: 1, 'ac-3': 1, 'ec-3': 1
  };

  /* Container family -> codec prefixes that container can honestly carry. */
  var CONTAINER_CODECS = {
    webm: { vp8: 1, vp9: 1, vp09: 1, av1: 1, av01: 1, opus: 1, vorbis: 1 },
    mp4: { avc1: 1, avc3: 1, hev1: 1, hvc1: 1, av01: 1, av1: 1, mp4a: 1, aac: 1, mp3: 1, alac: 1, flac: 1, 'ac-3': 1, 'ec-3': 1 },
    ogg: { theora: 1, vorbis: 1, opus: 1, flac: 1 },
    wav: { pcm: 1 },
    mpeg: { mp3: 1, mp4a: 1, aac: 1 },
    aac: { aac: 1, mp4a: 1 },
    flac: { flac: 1 },
    opus: { opus: 1 },
    quicktime: { avc1: 1, hev1: 1, hvc1: 1, mp4a: 1, aac: 1 },
    'x-matroska': { vp8: 1, vp9: 1, av1: 1, avc1: 1, hev1: 1, opus: 1, vorbis: 1, aac: 1, mp3: 1, flac: 1 }
  };

  var RECORDABLE_TYPES = {
    'video/webm': 1, 'audio/webm': 1,
    'video/mp4': 1, 'audio/mp4': 1,
    'video/ogg': 1, 'audio/ogg': 1,
    'audio/mpeg': 1, 'audio/wav': 1, 'audio/x-wav': 1,
    'audio/aac': 1, 'audio/flac': 1, 'audio/opus': 1,
    'video/x-matroska': 1, 'video/quicktime': 1
  };

  var DECODABLE_TYPES = {
    'video/webm': 1, 'audio/webm': 1,
    'video/mp4': 1, 'audio/mp4': 1,
    'video/ogg': 1, 'audio/ogg': 1,
    'audio/mpeg': 1, 'video/mpeg': 1,
    'audio/wav': 1, 'audio/x-wav': 1,
    'audio/aac': 1, 'audio/flac': 1, 'audio/opus': 1, 'audio/vorbis': 1,
    'audio/x-m4a': 1, 'audio/mp3': 1,
    'video/x-matroska': 1, 'video/quicktime': 1,
    'video/3gpp': 1, 'audio/3gpp': 1, 'video/mp2t': 1
  };

  /* Parse "type/subtype; codecs=...; other=..." or return null if the
   * string is not a syntactically valid MIME type. */
  function parseMime(type) {
    if (typeof type !== 'string') { return null; }
    var trimmed = type.replace(/^\s+|\s+$/g, '');
    if (!trimmed) { return null; }
    var semi = trimmed.indexOf(';');
    var base = (semi === -1 ? trimmed : trimmed.slice(0, semi))
      .replace(/^\s+|\s+$/g, '').toLowerCase();
    var match = /^([a-z0-9!#$&^_.+-]+)\/([a-z0-9!#$&^_.+-]+)$/.exec(base);
    if (!match) { return null; }
    var params = {};
    if (semi !== -1) {
      var rest = trimmed.slice(semi + 1);
      var pieces = rest.split(';');
      var i, piece, eq, key, value;
      for (i = 0; i < pieces.length; i++) {
        piece = pieces[i].replace(/^\s+|\s+$/g, '');
        if (!piece) { continue; }
        eq = piece.indexOf('=');
        if (eq === -1) { return null; }
        key = piece.slice(0, eq).replace(/^\s+|\s+$/g, '').toLowerCase();
        value = piece.slice(eq + 1).replace(/^\s+|\s+$/g, '');
        if (value.length >= 2 &&
            value.charAt(0) === '"' &&
            value.charAt(value.length - 1) === '"') {
          value = value.slice(1, -1);
        }
        if (!key) { return null; }
        params[key] = value;
      }
    }
    return {
      base: base,
      type: match[1],
      subtype: match[2],
      params: params
    };
  }

  function codecPrefix(codec) {
    var c = String(codec).replace(/^\s+|\s+$/g, '').toLowerCase();
    var dot = c.indexOf('.');
    return (dot === -1) ? c : c.slice(0, dot);
  }

  /* Is this MIME type one we claim to handle, with codecs that fit the
   * container and the audio/video nature of the type? */
  function mimeSupported(type, table) {
    var parsed = parseMime(type);
    if (!parsed) { return false; }
    if (!table[parsed.base]) { return false; }
    if (typeof parsed.params.codecs !== 'undefined') {
      var family = parsed.subtype;
      if (family === 'x-wav') { family = 'wav'; }
      if (family === 'x-m4a') { family = 'mp4'; }
      var allowed = CONTAINER_CODECS[family];
      var codecs = String(parsed.params.codecs).split(',');
      var i, prefix;
      for (i = 0; i < codecs.length; i++) {
        prefix = codecPrefix(codecs[i]);
        if (!prefix) { return false; }
        if (!VIDEO_CODECS[prefix] && !AUDIO_CODECS[prefix]) { return false; }
        if (parsed.type === 'audio' && VIDEO_CODECS[prefix] &&
            !AUDIO_CODECS[prefix]) {
          return false;
        }
        if (allowed && !allowed[prefix]) { return false; }
      }
    }
    return true;
  }

  /* ------------------------------------------------------------------ */
  /* Generic sensors                                                     */
  /*                                                                     */
  /* No sensor host exists here: readings stay null, timestamp stays     */
  /* null, activated/hasReading stay false, and start() fails            */
  /* asynchronously with a NotReadableError "error" event.               */
  /* ------------------------------------------------------------------ */

  function SensorErrorEvent(type, init) {
    if (!(this instanceof SensorErrorEvent)) {
      throw new TypeError('Failed to construct \'SensorErrorEvent\': ' +
        'Please use the \'new\' operator');
    }
    if (typeof type === 'undefined') {
      throw new TypeError('Failed to construct \'SensorErrorEvent\': ' +
        '1 argument required, but only 0 present.');
    }
    init = isObject(init) ? init : {};
    var event = makeEvent(String(type));
    /* Re-prototype the plain event so instanceof works where the host
     * allows it; payload assignment below works regardless. */
    if (typeof Object.setPrototypeOf === 'function') {
      try { Object.setPrototypeOf(event, SensorErrorEvent.prototype); }
      catch (e) { /* keep plain event */ }
    }
    eventPayload(event, 'error',
      (typeof init.error !== 'undefined') ? init.error : null);
    return event;
  }
  setupPrototype(SensorErrorEvent, 'SensorErrorEvent', EventCtor.prototype, false);
  getter(SensorErrorEvent.prototype, 'error', function () { return null; });
  defineGlobal('SensorErrorEvent', SensorErrorEvent);

  function sensorOptions(options, allowReferenceFrame, name) {
    if (typeof options === 'undefined' || options === null) { options = {}; }
    if (!isObject(options)) {
      throw new TypeError('Failed to construct \'' + name + '\': ' +
        'parameter 1 is not of type \'SensorOptions\'.');
    }
    var frequency = null;
    if (typeof options.frequency !== 'undefined') {
      frequency = Number(options.frequency);
      if (!isFinite(frequency) || frequency <= 0) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'frequency must be a positive finite number.');
      }
    }
    var referenceFrame = 'device';
    if (allowReferenceFrame &&
        typeof options.referenceFrame !== 'undefined') {
      referenceFrame = String(options.referenceFrame);
      if (referenceFrame !== 'device' && referenceFrame !== 'screen') {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'referenceFrame \'' + referenceFrame + '\' is not a valid ' +
          'enumeration value of type ReferenceFrame.');
      }
    }
    return { frequency: frequency, referenceFrame: referenceFrame };
  }

  function initSensor(obj, options, allowReferenceFrame, name) {
    var opts = sensorOptions(options, allowReferenceFrame, name);
    hidden(obj, '_sensorName', name);
    hidden(obj, '_frequency', opts.frequency);
    hidden(obj, '_referenceFrame', opts.referenceFrame);
    hidden(obj, '_activated', false);
    hidden(obj, '_hasReading', false);
    hidden(obj, '_timestamp', null);
    hidden(obj, '_pendingStart', 0); /* generation counter; 0 = not pending */
    return obj;
  }

  function Sensor() {
    throw illegalConstructor('Sensor');
  }
  var sensorProto = setupPrototype(Sensor, 'Sensor', EventTargetProto, true);
  defineGlobal('Sensor', Sensor);

  getter(sensorProto, 'activated', function () { return !!this._activated; });
  getter(sensorProto, 'hasReading', function () { return !!this._hasReading; });
  getter(sensorProto, 'timestamp', function () {
    return (typeof this._timestamp === 'number') ? this._timestamp : null;
  });

  sensorProto.start = function () {
    if (this._pendingStart || this._activated) {
      return; /* already activating/activated: spec no-op */
    }
    var self = this;
    var generation = (this._startGeneration || 0) + 1;
    hidden(this, '_startGeneration', generation);
    hidden(this, '_pendingStart', generation);
    schedule(function () {
      if (self._pendingStart !== generation) {
        return; /* stop() cancelled this activation attempt */
      }
      hidden(self, '_pendingStart', 0);
      hidden(self, '_activated', false);
      hidden(self, '_hasReading', false);
      hidden(self, '_timestamp', null);
      var error = makeDOMException(
        'Failed to start ' + (self._sensorName || 'sensor') +
        ': no sensor host is available in this environment.',
        'NotReadableError');
      var event;
      try {
        event = new SensorErrorEvent('error', { error: error });
      } catch (e) {
        event = makeEvent('error');
        eventPayload(event, 'error', error);
      }
      self.dispatchEvent(event);
    });
  };

  sensorProto.stop = function () {
    hidden(this, '_pendingStart', 0);
    hidden(this, '_activated', false);
    /* Readings were never produced; they stay null after stop() too. */
  };

  handlerProperty(sensorProto, 'onreading', 'reading');
  handlerProperty(sensorProto, 'onactivate', 'activate');
  handlerProperty(sensorProto, 'onerror', 'error');

  function defineSensor(name, readingFields) {
    var ctor = function () {
      if (!(this instanceof ctor)) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'Please use the \'new\' operator');
      }
      var self = makeEventTargetInstance(ctor, this);
      return initSensor(self, arguments[0], false, name);
    };
    var proto = setupPrototype(ctor, name, sensorProto, false);
    var i;
    for (i = 0; i < readingFields.length; i++) {
      (function (field) {
        getter(proto, field, function () {
          var v = this['_' + field];
          return (typeof v === 'number') ? v : null;
        });
      })(readingFields[i]);
    }
    defineGlobal(name, ctor);
    return ctor;
  }

  defineSensor('Accelerometer', ['x', 'y', 'z']);
  defineSensor('LinearAccelerationSensor', ['x', 'y', 'z']);
  defineSensor('GravitySensor', ['x', 'y', 'z']);
  defineSensor('Gyroscope', ['x', 'y', 'z']);
  defineSensor('Magnetometer', ['x', 'y', 'z']);
  defineSensor('AmbientLightSensor', ['illuminance']);

  /* Orientation sensors share the abstract OrientationSensor base. */
  function OrientationSensor() {
    throw illegalConstructor('OrientationSensor');
  }
  var orientationProto = setupPrototype(
    OrientationSensor, 'OrientationSensor', sensorProto, false);
  defineGlobal('OrientationSensor', OrientationSensor);

  getter(orientationProto, 'quaternion', function () {
    return (this._quaternion && this._quaternion.length === 4)
      ? this._quaternion : null;
  });

  orientationProto.populateMatrix = function (targetMatrix) {
    var isFloatArray = false;
    if (typeof Float32Array !== 'undefined' &&
        targetMatrix instanceof Float32Array) { isFloatArray = true; }
    if (typeof Float64Array !== 'undefined' &&
        targetMatrix instanceof Float64Array) { isFloatArray = true; }
    if (!isFloatArray || targetMatrix.length !== 16) {
      throw new TypeError('Failed to execute \'populateMatrix\': ' +
        'parameter 1 is not a Float32Array or Float64Array of length 16.');
    }
    if (!this._quaternion) {
      /* No reading has ever arrived, so there is no matrix to fill. */
      throw makeDOMException(
        'Failed to execute \'populateMatrix\': no orientation reading ' +
        'is available (no sensor host).', 'NotReadableError');
    }
    return undefined;
  };

  function defineOrientationSensor(name) {
    var ctor = function () {
      if (!(this instanceof ctor)) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'Please use the \'new\' operator');
      }
      var self = makeEventTargetInstance(ctor, this);
      initSensor(self, arguments[0], true, name);
      hidden(self, '_quaternion', null);
      return self;
    };
    setupPrototype(ctor, name, orientationProto, false);
    defineGlobal(name, ctor);
    return ctor;
  }

  defineOrientationSensor('AbsoluteOrientationSensor');
  defineOrientationSensor('RelativeOrientationSensor');

  /* ------------------------------------------------------------------ */
  /* Shape detectors: no detection engine, so detect() rejects and no    */
  /* formats are supported.                                              */
  /* ------------------------------------------------------------------ */

  var BARCODE_FORMATS = {
    aztec: 1, code_128: 1, code_39: 1, code_93: 1, codabar: 1,
    data_matrix: 1, ean_13: 1, ean_8: 1, itf: 1, pdf417: 1,
    qr_code: 1, upc_a: 1, upc_e: 1, unknown: 1
  };

  function detectorDetect(name) {
    return function (image) {
      void image;
      return promiseReject(notSupported(
        name + '.detect() is not supported: no shape-detection engine ' +
        'is available in this environment.'));
    };
  }

  function defineDetector(name, validateOptions) {
    var ctor = function () {
      if (!(this instanceof ctor)) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'Please use the \'new\' operator');
      }
      var options = arguments[0];
      if (typeof options === 'undefined' || options === null) { options = {}; }
      if (!isObject(options)) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'parameter 1 is not of type \'object\'.');
      }
      if (validateOptions) { validateOptions(this, options, name); }
    };
    var proto = setupPrototype(ctor, name, Object.prototype, false);
    proto.detect = detectorDetect(name);
    /* BarcodeDetector.getSupportedFormats is the spec'd one; the same
     * honest empty answer is exposed on the other detectors too. */
    ctor.getSupportedFormats = function () {
      return promiseResolve([]);
    };
    defineGlobal(name, ctor);
    return ctor;
  }

  defineDetector('BarcodeDetector', function (self, options, name) {
    var formats = [];
    if (typeof options.formats !== 'undefined') {
      if (!options.formats ||
          typeof options.formats.length !== 'number') {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'formats is not a sequence.');
      }
      var i, format;
      for (i = 0; i < options.formats.length; i++) {
        format = String(options.formats[i]);
        if (!BARCODE_FORMATS[format]) {
          throw new TypeError('Failed to construct \'' + name + '\': ' +
            'format \'' + format + '\' is not a valid enumeration value ' +
            'of type BarcodeFormat.');
        }
        formats.push(format);
      }
    }
    hidden(self, '_formats', formats);
  });

  defineDetector('FaceDetector', function (self, options, name) {
    if (typeof options.maxDetectedFaces !== 'undefined') {
      var max = Number(options.maxDetectedFaces);
      if (!isFinite(max) || max < 0) {
        throw new TypeError('Failed to construct \'' + name + '\': ' +
          'maxDetectedFaces must be a non-negative number.');
      }
      hidden(self, '_maxDetectedFaces', Math.floor(max));
    }
    hidden(self, '_fastMode', !!options.fastMode);
  });

  defineDetector('TextDetector', null);

  /* ------------------------------------------------------------------ */
  /* Worklets                                                            */
  /*                                                                     */
  /* This is not a worklet realm, so the global-scope interfaces exist   */
  /* (feature detection / instanceof plumbing) but cannot be             */
  /* constructed, their register* functions throw NotSupportedError,     */
  /* and the Worklet objects' addModule() rejects.  Nothing pretends a   */
  /* worklet module was loaded or a painter/layout/animator/processor    */
  /* was registered.                                                     */
  /* ------------------------------------------------------------------ */

  function Worklet() {
    throw illegalConstructor('Worklet');
  }
  var workletProto = setupPrototype(Worklet, 'Worklet', Object.prototype, false);
  defineGlobal('Worklet', Worklet);

  workletProto.addModule = function (moduleURL, options) {
    void options;
    if (typeof moduleURL === 'undefined' || moduleURL === null ||
        String(moduleURL) === '') {
      return promiseReject(new TypeError(
        'Failed to execute \'addModule\' on \'Worklet\': ' +
        '1 argument required, but only 0 present.'));
    }
    return promiseReject(notSupported(
      'Worklet.addModule() is not supported: no ' +
      (this._workletKind || 'worklet') +
      ' worklet host is available in this environment; module \'' +
      String(moduleURL) + '\' was not loaded.'));
  };

  function makeWorkletInstance(kind) {
    var obj = Object.create(workletProto);
    hidden(obj, '_workletKind', kind);
    return obj;
  }

  /* Internal abstract base (not installed as a global: claiming a
   * WorkerGlobalScope/WorkletGlobalScope realm would be a lie). */
  function WorkletGlobalScopeBase() {
    throw illegalConstructor('WorkletGlobalScope');
  }
  var workletScopeProto = setupPrototype(
    WorkletGlobalScopeBase, 'WorkletGlobalScope', EventTargetProto, true);

  function makeRegister(kind, fnName, argName) {
    return function (name, ctor) {
      if (typeof name === 'undefined' || typeof ctor === 'undefined') {
        throw new TypeError('Failed to execute \'' + fnName + '\': ' +
          '2 arguments required, but only ' +
          ((typeof name === 'undefined') ? 0 : 1) + ' present.');
      }
      if (typeof name !== 'string' || name === '') {
        throw new TypeError('Failed to execute \'' + fnName + '\': ' +
          'parameter 1 is not a non-empty string.');
      }
      if (typeof ctor !== 'function') {
        throw new TypeError('Failed to execute \'' + fnName + '\': ' +
          'parameter 2 (' + argName + ') is not a constructor.');
      }
      throw notSupported(
        fnName + '() is not supported here: this is not a ' + kind +
        ' worklet realm, so \'' + name + '\' was not registered.');
    };
  }

  function defineWorkletScope(name, kind, registerName, argName, extra) {
    var ctor = function () {
      throw illegalConstructor(name);
    };
    var proto = setupPrototype(ctor, name, workletScopeProto, false);
    hidden(proto, '_workletKind', kind);
    var register = makeRegister(kind, registerName, argName);
    /* Spec position: a method of the global-scope interface (exposed as a
     * global only inside a real worklet realm, which we do not fake).
     * A static alias is provided too so feature checks that look there
     * get the same honest NotSupportedError instead of silence. */
    proto[registerName] = register;
    ctor[registerName] = register;
    if (extra) { extra(proto); }
    defineGlobal(name, ctor);
    return ctor;
  }

  defineWorkletScope('PaintWorkletGlobalScope', 'paint',
    'registerPaint', 'paintCtor', function (proto) {
      getter(proto, 'devicePixelRatio', function () {
        return (typeof global.devicePixelRatio === 'number' &&
                global.devicePixelRatio > 0)
          ? global.devicePixelRatio : 1;
      });
    });

  defineWorkletScope('LayoutWorkletGlobalScope', 'layout',
    'registerLayout', 'layoutCtor', null);

  defineWorkletScope('AnimationWorkletGlobalScope', 'animation',
    'registerAnimator', 'animatorCtor', null);

  defineWorkletScope('AudioWorkletGlobalScope', 'audio',
    'registerProcessor', 'processorCtor', function (proto) {
      /* No audio rendering thread: clocks read zero, not invented time. */
      getter(proto, 'currentTime', function () { return 0; });
      getter(proto, 'currentFrame', function () { return 0; });
      getter(proto, 'sampleRate', function () { return 0; });
    });

  /* CSS.paintWorklet / CSS.layoutWorklet / window.animationWorklet,
   * installed only where the host exposes the container and does not
   * already provide the worklet. */
  function installWorklet(container, prop, kind) {
    if (!isObject(container)) { return; }
    if (typeof container[prop] !== 'undefined') { return; }
    var instance = makeWorkletInstance(kind);
    try {
      Object.defineProperty(container, prop, {
        value: instance, writable: false, enumerable: true, configurable: true
      });
    } catch (e) {
      try { container[prop] = instance; } catch (e2) { /* host said no */ }
    }
  }

  if (typeof global.CSS !== 'undefined' && isObject(global.CSS)) {
    installWorklet(global.CSS, 'paintWorklet', 'paint');
    installWorklet(global.CSS, 'layoutWorklet', 'layout');
  }
  installWorklet(global, 'animationWorklet', 'animation');

  /* ------------------------------------------------------------------ */
  /* MediaRecorder: real state machine, no encoder (empty Blobs).        */
  /* ------------------------------------------------------------------ */

  function BlobEvent(type, init) {
    if (!(this instanceof BlobEvent)) {
      throw new TypeError('Failed to construct \'BlobEvent\': ' +
        'Please use the \'new\' operator');
    }
    if (typeof type === 'undefined') {
      throw new TypeError('Failed to construct \'BlobEvent\': ' +
        '1 argument required, but only 0 present.');
    }
    init = isObject(init) ? init : {};
    var event = makeEvent(String(type));
    if (typeof Object.setPrototypeOf === 'function') {
      try { Object.setPrototypeOf(event, BlobEvent.prototype); }
      catch (e) { /* keep plain event */ }
    }
    eventPayload(event, 'data',
      (typeof init.data !== 'undefined') ? init.data : emptyBlob(''));
    eventPayload(event, 'timecode',
      (typeof init.timecode === 'number') ? init.timecode : 0);
    return event;
  }
  setupPrototype(BlobEvent, 'BlobEvent', EventCtor.prototype, false);
  getter(BlobEvent.prototype, 'data', function () { return emptyBlob(''); });
  getter(BlobEvent.prototype, 'timecode', function () { return 0; });
  defineGlobal('BlobEvent', BlobEvent);

  function isStreamLike(stream) {
    if (!isObject(stream)) { return false; }
    return typeof stream.getTracks === 'function' ||
      typeof stream.getAudioTracks === 'function' ||
      typeof stream.getVideoTracks === 'function' ||
      (stream.tracks && typeof stream.tracks.length === 'number');
  }

  function streamTracks(stream) {
    var tracks = [];
    try {
      if (typeof stream.getTracks === 'function') {
        tracks = stream.getTracks() || [];
      } else if (stream.tracks) {
        tracks = stream.tracks;
      } else {
        if (typeof stream.getAudioTracks === 'function') {
          tracks = tracks.concat(stream.getAudioTracks() || []);
        }
        if (typeof stream.getVideoTracks === 'function') {
          tracks = tracks.concat(stream.getVideoTracks() || []);
        }
      }
    } catch (e) {
      tracks = [];
    }
    return (tracks && typeof tracks.length === 'number') ? tracks : [];
  }

  function defaultMimeType(stream) {
    var tracks = streamTracks(stream);
    var hasAudio = false;
    var hasVideo = false;
    var i, kind;
    for (i = 0; i < tracks.length; i++) {
      kind = tracks[i] && tracks[i].kind;
      if (kind === 'audio') { hasAudio = true; }
      if (kind === 'video') { hasVideo = true; }
    }
    if (hasAudio && !hasVideo) { return 'audio/webm;codecs=opus'; }
    if (hasVideo && !hasAudio) { return 'video/webm;codecs=vp8'; }
    return 'video/webm;codecs=vp8,opus';
  }

  function bitrateOption(options, name, recorderName) {
    if (typeof options[name] === 'undefined') { return null; }
    var value = Number(options[name]);
    if (!isFinite(value) || value < 0) {
      throw new TypeError('Failed to construct \'' + recorderName + '\': ' +
        name + ' must be a non-negative finite number.');
    }
    return Math.floor(value);
  }

  function MediaRecorder(stream) {
    if (!(this instanceof MediaRecorder)) {
      throw new TypeError('Failed to construct \'MediaRecorder\': ' +
        'Please use the \'new\' operator');
    }
    if (typeof stream === 'undefined') {
      throw new TypeError('Failed to construct \'MediaRecorder\': ' +
        '1 argument required, but only 0 present.');
    }
    if (!isStreamLike(stream)) {
      throw new TypeError('Failed to construct \'MediaRecorder\': ' +
        'parameter 1 is not of type \'MediaStream\'.');
    }
    var options = arguments[1];
    if (typeof options === 'undefined' || options === null) { options = {}; }
    if (!isObject(options)) {
      throw new TypeError('Failed to construct \'MediaRecorder\': ' +
        'parameter 2 is not of type \'MediaRecorderOptions\'.');
    }
    var mimeType;
    if (typeof options.mimeType !== 'undefined' && options.mimeType !== '') {
      mimeType = String(options.mimeType);
      if (!mimeSupported(mimeType, RECORDABLE_TYPES)) {
        throw notSupported(
          'Failed to construct \'MediaRecorder\': mimeType \'' + mimeType +
          '\' is not supported.');
      }
    } else {
      mimeType = defaultMimeType(stream);
    }
    var bits = bitrateOption(options, 'bitsPerSecond', 'MediaRecorder');
    var audioBits = bitrateOption(options, 'audioBitsPerSecond', 'MediaRecorder');
    var videoBits = bitrateOption(options, 'videoBitsPerSecond', 'MediaRecorder');

    var self = makeEventTargetInstance(MediaRecorder, this);
    hidden(self, '_stream', stream);
    hidden(self, '_mimeType', mimeType);
    hidden(self, '_state', 'inactive');
    hidden(self, '_audioBitsPerSecond',
      (audioBits !== null) ? audioBits : (bits !== null ? bits : 0));
    hidden(self, '_videoBitsPerSecond',
      (videoBits !== null) ? videoBits : (bits !== null ? bits : 0));
    hidden(self, '_timesliceTimer', null);
    hidden(self, '_startedAt', 0);
    hidden(self, '_endedHandlers', null);
    return self;
  }
  var recorderProto = setupPrototype(
    MediaRecorder, 'MediaRecorder', EventTargetProto, true);
  defineGlobal('MediaRecorder', MediaRecorder);

  getter(recorderProto, 'stream', function () {
    return (typeof this._stream !== 'undefined') ? this._stream : null;
  });
  getter(recorderProto, 'mimeType', function () { return this._mimeType || ''; });
  getter(recorderProto, 'state', function () { return this._state || 'inactive'; });
  getter(recorderProto, 'audioBitsPerSecond', function () {
    return this._audioBitsPerSecond || 0;
  });
  getter(recorderProto, 'videoBitsPerSecond', function () {
    return this._videoBitsPerSecond || 0;
  });

  MediaRecorder.isTypeSupported = function (type) {
    if (typeof type === 'undefined') {
      throw new TypeError('Failed to execute \'isTypeSupported\' on ' +
        '\'MediaRecorder\': 1 argument required, but only 0 present.');
    }
    return mimeSupported(String(type), RECORDABLE_TYPES);
  };

  function recorderEvent(recorder, type) {
    schedule(function () {
      recorder.dispatchEvent(makeEvent(type));
    });
  }

  function recorderDataAvailable(recorder) {
    /* No encoder: the Blob is honestly empty, typed as the recorder's
     * mimeType, with a real elapsed timecode. */
    var elapsed = 0;
    if (recorder._startedAt && typeof Date !== 'undefined' && Date.now) {
      elapsed = Math.max(Date.now() - recorder._startedAt, 0);
    }
    var event;
    try {
      event = new BlobEvent('dataavailable', {
        data: emptyBlob(recorder._mimeType || ''),
        timecode: elapsed
      });
    } catch (e) {
      event = makeEvent('dataavailable');
      eventPayload(event, 'data', emptyBlob(recorder._mimeType || ''));
      eventPayload(event, 'timecode', elapsed);
    }
    schedule(function () { recorder.dispatchEvent(event); });
  }

  function clearTimeslice(recorder) {
    if (recorder._timesliceTimer !== null &&
        typeof recorder._timesliceTimer !== 'undefined' &&
        typeof clearInterval === 'function') {
      clearInterval(recorder._timesliceTimer);
    }
    hidden(recorder, '_timesliceTimer', null);
  }

  function detachEndedHandlers(recorder) {
    var handlers = recorder._endedHandlers;
    hidden(recorder, '_endedHandlers', null);
    if (!handlers) { return; }
    var i;
    for (i = 0; i < handlers.length; i++) {
      try {
        handlers[i].track.removeEventListener('ended', handlers[i].handler);
      } catch (e) { /* fake track; ignore */ }
    }
  }

  function finishRecording(recorder) {
    clearTimeslice(recorder);
    detachEndedHandlers(recorder);
    hidden(recorder, '_state', 'inactive');
    recorderDataAvailable(recorder); /* final (empty) chunk first ... */
    recorderEvent(recorder, 'stop'); /* ... then stop, in that order */
  }

  function invalidState(method, state) {
    return makeDOMException(
      'Failed to execute \'' + method + '\' on \'MediaRecorder\': ' +
      'the MediaRecorder\'s state is \'' + state + '\'.',
      'InvalidStateError');
  }

  recorderProto.start = function (timeslice) {
    var state = this._state || 'inactive';
    if (state !== 'inactive') {
      throw invalidState('start', state);
    }
    var slice = 0;
    if (typeof timeslice !== 'undefined') {
      slice = Number(timeslice);
      if (!isFinite(slice) || slice < 0) {
        throw new RangeError('Failed to execute \'start\' on ' +
          '\'MediaRecorder\': timeslice must be a non-negative finite number.');
      }
      slice = Math.floor(slice);
    }
    hidden(this, '_state', 'recording');
    hidden(this, '_startedAt',
      (typeof Date !== 'undefined' && Date.now) ? Date.now() : 0);

    /* If every track ends under us, recording finishes like stop(). */
    var self = this;
    var tracks = streamTracks(this._stream);
    var handlers = [];
    var i, track;
    for (i = 0; i < tracks.length; i++) {
      track = tracks[i];
      if (track && typeof track.addEventListener === 'function' &&
          typeof track.removeEventListener === 'function') {
        (function (t) {
          var handler = function () {
            if ((self._state || 'inactive') === 'inactive') { return; }
            var current = streamTracks(self._stream);
            var j, allEnded = current.length > 0;
            for (j = 0; j < current.length; j++) {
              if (!current[j] || current[j].readyState !== 'ended') {
                allEnded = false;
                break;
              }
            }
            if (allEnded) { finishRecording(self); }
          };
          try {
            t.addEventListener('ended', handler);
            handlers.push({ track: t, handler: handler });
          } catch (e) { /* ignore */ }
        })(track);
      }
    }
    hidden(this, '_endedHandlers', handlers.length ? handlers : null);

    if (slice > 0 && typeof setInterval === 'function') {
      var timer = setInterval(function () {
        if (self._state === 'recording') {
          recorderDataAvailable(self);
        }
      }, slice);
      /* Do not keep a Node process alive just for an empty-Blob timer. */
      if (timer && typeof timer.unref === 'function') { timer.unref(); }
      hidden(this, '_timesliceTimer', timer);
    }

    recorderEvent(this, 'start');
  };

  recorderProto.stop = function () {
    var state = this._state || 'inactive';
    if (state === 'inactive') {
      throw invalidState('stop', state);
    }
    finishRecording(this);
  };

  recorderProto.pause = function () {
    var state = this._state || 'inactive';
    if (state === 'inactive') {
      throw invalidState('pause', state);
    }
    if (state === 'paused') { return; }
    hidden(this, '_state', 'paused');
    recorderEvent(this, 'pause');
  };

  recorderProto.resume = function () {
    var state = this._state || 'inactive';
    if (state === 'inactive') {
      throw invalidState('resume', state);
    }
    if (state === 'recording') { return; }
    hidden(this, '_state', 'recording');
    recorderEvent(this, 'resume');
  };

  recorderProto.requestData = function () {
    var state = this._state || 'inactive';
    if (state === 'inactive') {
      throw invalidState('requestData', state);
    }
    recorderDataAvailable(this);
  };

  handlerProperty(recorderProto, 'onstart', 'start');
  handlerProperty(recorderProto, 'onstop', 'stop');
  handlerProperty(recorderProto, 'ondataavailable', 'dataavailable');
  handlerProperty(recorderProto, 'onpause', 'pause');
  handlerProperty(recorderProto, 'onresume', 'resume');
  handlerProperty(recorderProto, 'onerror', 'error');

  /* ------------------------------------------------------------------ */
  /* MediaCapabilities                                                   */
  /*                                                                     */
  /* supported is judged from the MIME type(s) alone; smooth and         */
  /* powerEfficient are always false because nothing here decodes or     */
  /* encodes, so neither quality can be promised.  DRM (keySystemConfig) */
  /* is unsupported.                                                     */
  /* ------------------------------------------------------------------ */

  function MediaCapabilities() {
    throw illegalConstructor('MediaCapabilities');
  }
  var capabilitiesProto = setupPrototype(
    MediaCapabilities, 'MediaCapabilities', Object.prototype, false);
  defineGlobal('MediaCapabilities', MediaCapabilities);

  function capabilitiesInfo(config, kind) {
    /* kind: 'decoding' or 'encoding'.  Returns an info object or throws
     * a TypeError describing the invalid configuration; callers turn the
     * throw into a promise rejection. */
    var method = (kind === 'decoding') ? 'decodingInfo' : 'encodingInfo';
    if (typeof config === 'undefined' || config === null ||
        !isObject(config)) {
      throw new TypeError('Failed to execute \'' + method + '\' on ' +
        '\'MediaCapabilities\': parameter 1 is not of type ' +
        '\'MediaConfiguration\'.');
    }
    var validTypes = (kind === 'decoding')
      ? { 'file': 1, 'media-source': 1, 'webrtc': 1 }
      : { 'record': 1, 'webrtc': 1 };
    if (typeof config.type === 'undefined' ||
        !validTypes[String(config.type)]) {
      throw new TypeError('Failed to execute \'' + method + '\' on ' +
        '\'MediaCapabilities\': type \'' + String(config.type) +
        '\' is not a valid enumeration value of type ' +
        (kind === 'decoding'
          ? 'MediaDecodingType' : 'MediaEncodingType') + '.');
    }
    var hasVideo = typeof config.video !== 'undefined' && config.video !== null;
    var hasAudio = typeof config.audio !== 'undefined' && config.audio !== null;
    if (!hasVideo && !hasAudio) {
      throw new TypeError('Failed to execute \'' + method + '\' on ' +
        '\'MediaCapabilities\': configuration must specify audio ' +
        'and/or video.');
    }
    var supported = true;
    var sections = [];
    if (hasVideo) { sections.push({ name: 'video', value: config.video }); }
    if (hasAudio) { sections.push({ name: 'audio', value: config.audio }); }
    var i, section, parsed;
    for (i = 0; i < sections.length; i++) {
      section = sections[i];
      if (!isObject(section.value) ||
          typeof section.value.contentType === 'undefined') {
        throw new TypeError('Failed to execute \'' + method + '\' on ' +
          '\'MediaCapabilities\': ' + section.name +
          '.contentType is required.');
      }
      parsed = parseMime(String(section.value.contentType));
      if (!parsed) {
        throw new TypeError('Failed to execute \'' + method + '\' on ' +
          '\'MediaCapabilities\': ' + section.name + '.contentType \'' +
          String(section.value.contentType) +
          '\' is not a valid MIME type.');
      }
      if (parsed.type !== section.name) {
        supported = false;
      } else if (!mimeSupported(String(section.value.contentType),
                                  DECODABLE_TYPES)) {
        supported = false;
      }
      /* Numeric fields, when present, must be sane; their values do not
       * upgrade smooth/powerEfficient from false. */
      var numericFields = ['width', 'height', 'bitrate', 'framerate',
        'channels', 'samplerate'];
      var j, fieldValue;
      for (j = 0; j < numericFields.length; j++) {
        if (typeof section.value[numericFields[j]] !== 'undefined') {
          fieldValue = Number(section.value[numericFields[j]]);
          if (!isFinite(fieldValue) || fieldValue <= 0) {
            throw new TypeError('Failed to execute \'' + method +
              '\' on \'MediaCapabilities\': ' + section.name + '.' +
              numericFields[j] + ' must be a positive finite number.');
          }
        }
      }
    }
    if (typeof config.keySystemConfig !== 'undefined' &&
        config.keySystemConfig !== null) {
      supported = false; /* no DRM/key-system support here */
    }
    return {
      supported: supported,
      smooth: false,
      powerEfficient: false
    };
  }

  capabilitiesProto.decodingInfo = function (configuration) {
    try {
      return promiseResolve(capabilitiesInfo(configuration, 'decoding'));
    } catch (e) {
      return promiseReject(e);
    }
  };

  capabilitiesProto.encodingInfo = function (configuration) {
    try {
      return promiseResolve(capabilitiesInfo(configuration, 'encoding'));
    } catch (e) {
      return promiseReject(e);
    }
  };

  /* navigator.mediaCapabilities (creating a bare navigator only when the
   * host has none at all; never replacing a native mediaCapabilities). */
  (function installMediaCapabilities() {
    var nav = global.navigator;
    if (!isObject(nav)) {
      nav = {};
      defineGlobal('navigator', nav);
      nav = global.navigator;
      if (!isObject(nav)) { return; }
    }
    if (typeof nav.mediaCapabilities !== 'undefined' &&
        nav.mediaCapabilities !== null) {
      return;
    }
    var instance = Object.create(capabilitiesProto);
    try {
      Object.defineProperty(nav, 'mediaCapabilities', {
        value: instance, writable: false, enumerable: true, configurable: true
      });
    } catch (e) {
      try { nav.mediaCapabilities = instance; } catch (e2) { /* host said no */ }
    }
  })();

  /* ------------------------------------------------------------------ */
  /* PictureInPictureWindow: illegal constructor, EventTarget with       */
  /* width/height and a resize event.  No PiP window exists here, so     */
  /* dimensions read 0 unless a host stamps real ones on an instance.    */
  /* ------------------------------------------------------------------ */

  function PictureInPictureWindow() {
    throw illegalConstructor('PictureInPictureWindow');
  }
  var pipProto = setupPrototype(
    PictureInPictureWindow, 'PictureInPictureWindow', EventTargetProto, true);
  defineGlobal('PictureInPictureWindow', PictureInPictureWindow);

  getter(pipProto, 'width', function () {
    return (typeof this._width === 'number' && this._width > 0)
      ? this._width : 0;
  });
  getter(pipProto, 'height', function () {
    return (typeof this._height === 'number' && this._height > 0)
      ? this._height : 0;
  });
  handlerProperty(pipProto, 'onresize', 'resize');

})(typeof globalThis !== 'undefined' ? globalThis
  : (typeof self !== 'undefined' ? self
    : (typeof window !== 'undefined' ? window : this)));

// === WEB_TAIL49 SPLIT 2 (build.rs splits here) ===
/* section-nav.js -- standalone navigation / misc web-platform polyfills.
 *
 * Honest scope:
 *  - window.navigation is a single-entry shim over location/history. It does
 *    not know the real session-history list, so canGoBack/canGoForward are
 *    false, entries() has at most the current entry, and traverseTo() only
 *    accepts the current entry's key. navigate() dispatches a NavigateEvent;
 *    intercept() handlers run in-page, otherwise location.assign() is used.
 *  - CookieStore is real, backed by document.cookie (so HttpOnly cookies are
 *    invisible, exactly as with document.cookie). Change events fire only
 *    for writes made through this CookieStore, not for other scripts/server.
 *  - scheduler.postTask()/yield() are real (setTimeout + priority queue).
 *  - ContentIndex is in-memory only; BackgroundFetchManager reports
 *    unsupported (getIds() -> [], fetch() rejects) -- there is no service
 *    worker background-fetch engine behind it.
 *  - navigator.gpu, when missing, is a shape-only object whose
 *    requestAdapter() resolves null (no adapter), never a fake GPU.
 *  - Data interfaces (NavigationHistoryEntry, NavigationTransition,
 *    LaunchParams, PaymentAddress) accept an init dict as a polyfill
 *    convenience; GPUNavigator is an illegal constructor per spec.
 * Existing native implementations are never overwritten.
 */
(function () {
  "use strict";

  var root = (typeof globalThis !== "undefined") ? globalThis
    : (typeof window !== "undefined") ? window
    : (typeof self !== "undefined") ? self : this;
  var win = (typeof window !== "undefined") ? window : root;

  function doc() { return root.document || win.document || null; }
  function navObj() { return root.navigator || win.navigator || null; }
  function locObj() { return root.location || win.location || null; }
  function histObj() { return root.history || win.history || null; }

  function defineGlobal(name, value) {
    if (typeof root[name] === "undefined") {
      try {
        Object.defineProperty(root, name,
          { value: value, writable: true, configurable: true, enumerable: false });
      } catch (e) { try { root[name] = value; } catch (e2) {} }
    }
    if (win !== root && typeof win[name] === "undefined") {
      try {
        Object.defineProperty(win, name,
          { value: value, writable: true, configurable: true, enumerable: false });
      } catch (e) { try { win[name] = value; } catch (e2) {} }
    }
    return root[name];
  }
  function defineInstance(name, value) { /* navigation / cookieStore / scheduler */
    if (typeof root[name] === "undefined" || root[name] === null) {
      try {
        Object.defineProperty(root, name,
          { value: value, writable: true, configurable: true, enumerable: true });
      } catch (e) { try { root[name] = value; } catch (e2) {} }
    }
    if (win !== root && (typeof win[name] === "undefined" || win[name] === null)) {
      try {
        Object.defineProperty(win, name,
          { value: value, writable: true, configurable: true, enumerable: true });
      } catch (e) { try { win[name] = value; } catch (e2) {} }
    }
    return root[name];
  }
  function ro(obj, name, value) {
    Object.defineProperty(obj, name,
      { value: value, writable: false, configurable: true, enumerable: true });
  }
  function hidden(obj, name, value) {
    Object.defineProperty(obj, name,
      { value: value, writable: true, configurable: true, enumerable: false });
  }
  function makeError(name, message) {
    try { return new DOMException(message, name); } catch (e) {
      var err = new Error(message); err.name = name; return err;
    }
  }
  function rejected(name, message) { return Promise.reject(makeError(name, message)); }
  var uidCounter = 0;
  function uid() {
    uidCounter += 1;
    return "nav-" + uidCounter + "-" +
      Math.floor(Math.random() * 0xffffffff).toString(36);
  }
  function copyList(list) {
    var out = [], i;
    if (list && typeof list.length === "number") {
      for (i = 0; i < list.length; i++) out.push(list[i]);
    }
    return out;
  }

  /* ---- minimal Event / EventTarget fallbacks (only if missing) ---- */
  var EventCtor = root.Event, EventTargetCtor = root.EventTarget;
  if (typeof EventCtor !== "function") {
    EventCtor = function Event(type, init) {
      if (!(this instanceof EventCtor)) throw new TypeError("Illegal constructor");
      init = init || {};
      ro(this, "type", String(type));
      ro(this, "bubbles", !!init.bubbles);
      ro(this, "cancelable", !!init.cancelable);
      ro(this, "composed", !!init.composed);
      ro(this, "timeStamp", Date.now());
      this.defaultPrevented = false;
      this.target = null; this.currentTarget = null; this.eventPhase = 0;
      hidden(this, "_stop", false); hidden(this, "_stopNow", false);
    };
    EventCtor.prototype.preventDefault = function () {
      if (this.cancelable) this.defaultPrevented = true;
    };
    EventCtor.prototype.stopPropagation = function () { this._stop = true; };
    EventCtor.prototype.stopImmediatePropagation = function () {
      this._stop = true; this._stopNow = true;
    };
    EventCtor.prototype.composedPath = function () {
      return this.target ? [this.target] : [];
    };
    defineGlobal("Event", EventCtor);
  }
  if (typeof EventTargetCtor !== "function") {
    EventTargetCtor = function EventTarget() {
      if (!(this instanceof EventTargetCtor)) throw new TypeError("Illegal constructor");
      hidden(this, "_listeners", {});
    };
    EventTargetCtor.prototype.addEventListener = function (type, listener) {
      if (!listener) return;
      if (!this._listeners) hidden(this, "_listeners", {});
      var list = this._listeners[type] || (this._listeners[type] = []);
      if (list.indexOf(listener) === -1) list.push(listener);
    };
    EventTargetCtor.prototype.removeEventListener = function (type, listener) {
      var list = this._listeners && this._listeners[type], i;
      if (!list) return;
      i = list.indexOf(listener);
      if (i !== -1) list.splice(i, 1);
    };
    EventTargetCtor.prototype.dispatchEvent = function (event) {
      var list, i, listener;
      if (!event || typeof event.type !== "string") {
        throw new TypeError("dispatchEvent: event with a type is required");
      }
      try { event.target = this; } catch (e) {}
      try { event.currentTarget = this; } catch (e) {}
      try { event.eventPhase = 2; } catch (e) {}
      list = (this._listeners && this._listeners[event.type]) || [];
      list = list.slice();
      for (i = 0; i < list.length; i++) {
        if (event._stopNow) break;
        listener = list[i];
        try {
          if (typeof listener === "function") listener.call(this, event);
          else if (listener && listener.handleEvent) listener.handleEvent(event);
        } catch (e) { /* listener errors do not stop dispatch */ }
      }
      try { event.currentTarget = null; } catch (e) {}
      try { event.eventPhase = 0; } catch (e) {}
      return !event.defaultPrevented;
    };
    defineGlobal("EventTarget", EventTargetCtor);
  }

  function setProto(obj, proto) {
    if (Object.setPrototypeOf) Object.setPrototypeOf(obj, proto);
    else obj.__proto__ = proto; /* eslint-disable-line */
    return obj;
  }
  /* Native Event/EventTarget cannot be super-called ES5-style, so build a
   * real instance and re-prototype it; constructors return that object. */
  function makeEvent(ctor, type, init) {
    var ev = new EventCtor(String(type), init || {});
    setProto(ev, ctor.prototype);
    return ev;
  }
  function eventSubclass(ctor) {
    ctor.prototype = Object.create(EventCtor.prototype);
    ctor.prototype.constructor = ctor;
    return ctor;
  }
  function makeEventTarget(proto) {
    var obj;
    try { obj = new EventTargetCtor(); } catch (e) { obj = {}; }
    setProto(obj, proto);
    try { hidden(obj, "_listeners", {}); } catch (e) {}
    return obj;
  }
  /* Listener registry for our EventTarget subclasses. The prototype chain
   * still runs through EventTarget (instanceof holds), but add/remove/
   * dispatch are implemented here because some engines' native EventTarget
   * brand checks reject re-prototyped instances. on<type> handler
   * properties are honoured after registered listeners. */
  function installEmitter(proto) {
    proto.addEventListener = function (type, listener, options) {
      if (!listener) return;
      if (options && options.signal && options.signal.aborted) return;
      if (!this._listeners) hidden(this, "_listeners", {});
      var list = this._listeners[type] || (this._listeners[type] = []);
      for (var i = 0; i < list.length; i++) {
        if (list[i].listener === listener) return;
      }
      var entry = { listener: listener, once: !!(options && options.once) };
      list.push(entry);
      if (options && options.signal &&
          typeof options.signal.addEventListener === "function") {
        var self = this;
        try {
          options.signal.addEventListener("abort", function () {
            self.removeEventListener(type, listener);
          }, { once: true });
        } catch (e) {}
      }
    };
    proto.removeEventListener = function (type, listener) {
      var list = this._listeners && this._listeners[type];
      if (!list) return;
      for (var i = 0; i < list.length; i++) {
        if (list[i].listener === listener) { list.splice(i, 1); return; }
      }
    };
    proto.dispatchEvent = function (event) {
      if (!event || typeof event.type !== "string") {
        throw new TypeError("dispatchEvent: event with a type is required");
      }
      var self = this;
      function setField(name, value) {
        try {
          Object.defineProperty(event, name,
            { value: value, writable: true, configurable: true, enumerable: true });
        } catch (e) { try { event[name] = value; } catch (e2) {} }
      }
      setField("target", self);
      setField("currentTarget", self);
      setField("eventPhase", 2);
      var stopNow = false;
      var origStopNow = event.stopImmediatePropagation;
      try {
        hidden(event, "stopImmediatePropagation", function () {
          stopNow = true;
          if (origStopNow) origStopNow.call(event);
        });
      } catch (e) {}
      var list = ((self._listeners && self._listeners[event.type]) || []).slice();
      for (var i = 0; i < list.length; i++) {
        if (stopNow) break;
        var entry = list[i];
        if (entry.once) self.removeEventListener(event.type, entry.listener);
        try {
          if (typeof entry.listener === "function") entry.listener.call(self, event);
          else if (entry.listener.handleEvent) entry.listener.handleEvent(event);
        } catch (e) { /* listener errors do not stop dispatch */ }
      }
      if (!stopNow) {
        var handler = self["on" + event.type];
        if (typeof handler === "function") {
          try { handler.call(self, event); } catch (e) {}
        }
      }
      try { delete event.stopImmediatePropagation; } catch (e) {}
      setField("currentTarget", null);
      setField("eventPhase", 0);
      return !event.defaultPrevented;
    };
  }

  /* ---- NavigationHistoryEntry / NavigationTransition ---- */
  function NavigationHistoryEntry(init) {
    if (!(this instanceof NavigationHistoryEntry)) {
      throw new TypeError("Illegal constructor");
    }
    init = init || {};
    ro(this, "url", init.url != null ? String(init.url) : "");
    ro(this, "key", init.key != null ? String(init.key) : uid());
    ro(this, "id", init.id != null ? String(init.id) : uid());
    ro(this, "index", typeof init.index === "number" ? init.index : -1);
    ro(this, "sameDocument", !!init.sameDocument);
    hidden(this, "_state", ("state" in init) ? init.state : null);
    this.ondispose = null;
  }
  NavigationHistoryEntry.prototype.getState = function () {
    return this._state === undefined ? null : this._state;
  };

  function NavigationTransition(init) {
    if (!(this instanceof NavigationTransition)) {
      throw new TypeError("Illegal constructor");
    }
    init = init || {};
    ro(this, "navigationType", init.navigationType || "push");
    ro(this, "from", init.from || null);
    var finished = init.finished || Promise.resolve(init.from || null);
    if (finished && finished.catch) finished.catch(function () {});
    ro(this, "finished", finished);
  }

  /* ---- events ---- */
  function PageRevealEvent(type, init) {
    if (!(this instanceof PageRevealEvent)) throw new TypeError("Illegal constructor");
    init = init || {};
    var ev = makeEvent(PageRevealEvent, type, init);
    ro(ev, "viewTransition", init.viewTransition || null);
    return ev;
  }
  eventSubclass(PageRevealEvent);

  function PageSwapEvent(type, init) {
    if (!(this instanceof PageSwapEvent)) throw new TypeError("Illegal constructor");
    init = init || {};
    var ev = makeEvent(PageSwapEvent, type, init);
    ro(ev, "viewTransition", init.viewTransition || null);
    ro(ev, "activation", init.activation || null);
    return ev;
  }
  eventSubclass(PageSwapEvent);

  function BeforeInstallPromptEvent(type, init) {
    if (!(this instanceof BeforeInstallPromptEvent)) {
      throw new TypeError("Illegal constructor");
    }
    init = init || {};
    var ev = makeEvent(BeforeInstallPromptEvent, type, init);
    ro(ev, "platforms", Object.freeze(copyList(init.platforms)));
    hidden(ev, "_prompted", false);
    /* No install prompt exists behind a script-made event: dismissed. */
    ro(ev, "userChoice",
      Promise.resolve({ outcome: "dismissed", platform: "" }));
    return ev;
  }
  eventSubclass(BeforeInstallPromptEvent);
  BeforeInstallPromptEvent.prototype.prompt = function () {
    this._prompted = true;
    return Promise.resolve();
  };

  var NAV_TYPES = { push: 1, replace: 1, reload: 1, traverse: 1 };
  function NavigateEvent(type, init) {
    if (!(this instanceof NavigateEvent)) throw new TypeError("Illegal constructor");
    init = init || {};
    var ev = makeEvent(NavigateEvent, type, init);
    var navType = init.navigationType || "push";
    if (!NAV_TYPES[navType]) navType = "push";
    ro(ev, "navigationType", navType);
    var dest = init.destination;
    if (typeof dest === "string") dest = new NavigationHistoryEntry({ url: dest });
    if (!dest) {
      dest = new NavigationHistoryEntry({ url: "", index: -1, sameDocument: false });
    }
    ro(ev, "destination", dest);
    ro(ev, "canIntercept", !!init.canIntercept);
    ro(ev, "userInitiated", !!init.userInitiated);
    ro(ev, "hashChange", !!init.hashChange);
    ro(ev, "signal", init.signal || null);
    ro(ev, "formData", init.formData || null);
    ro(ev, "downloadRequest", init.downloadRequest || null);
    ro(ev, "info", ("info" in init) ? init.info : undefined);
    ro(ev, "sourceElement", init.sourceElement || null);
    hidden(ev, "_intercepted", false);
    hidden(ev, "_interceptHandler", null);
    hidden(ev, "_interceptOptions", null);
    return ev;
  }
  eventSubclass(NavigateEvent);
  NavigateEvent.prototype.intercept = function (options) {
    options = options || {};
    this._intercepted = true;
    this._interceptOptions = options;
    this._interceptHandler =
      (typeof options.handler === "function") ? options.handler : null;
  };
  NavigateEvent.prototype.scroll = function () { /* no scroll restoration here */ };

  function CookieChangeEvent(type, init) {
    if (!(this instanceof CookieChangeEvent)) throw new TypeError("Illegal constructor");
    init = init || {};
    var ev = makeEvent(CookieChangeEvent, type, init);
    ro(ev, "changed", Object.freeze(copyList(init.changed)));
    ro(ev, "deleted", Object.freeze(copyList(init.deleted)));
    return ev;
  }
  eventSubclass(CookieChangeEvent);

  function NotificationEvent(type, init) {
    if (!(this instanceof NotificationEvent)) throw new TypeError("Illegal constructor");
    init = init || {};
    var ev = makeEvent(NotificationEvent, type, init);
    ro(ev, "notification", init.notification || null);
    ro(ev, "action", init.action != null ? String(init.action) : "");
    return ev;
  }
  eventSubclass(NotificationEvent);

  /* ---- AsyncIterator: abstract ctor shape over the async-iterator proto ---- */
  function AsyncIterator() {
    if (!this || this.constructor === AsyncIterator) {
      throw new TypeError("AsyncIterator is abstract and cannot be constructed directly");
    }
  }
  if (typeof Symbol !== "undefined") {
    if (Symbol.asyncIterator) {
      AsyncIterator.prototype[Symbol.asyncIterator] = function () { return this; };
    }
    if (Symbol.toStringTag) {
      Object.defineProperty(AsyncIterator.prototype, Symbol.toStringTag,
        { value: "AsyncIterator", configurable: true });
    }
  }

  /* ---- BackgroundFetchManager (unsupported engine, honest answers) ---- */
  function BackgroundFetchManager() {
    if (!(this instanceof BackgroundFetchManager)) {
      throw new TypeError("Illegal constructor");
    }
  }
  BackgroundFetchManager.prototype.fetch = function () {
    return rejected("NotSupportedError",
      "Background Fetch is not supported in this browser");
  };
  BackgroundFetchManager.prototype.get = function () {
    return Promise.resolve(undefined);
  };
  BackgroundFetchManager.prototype.getIds = function () {
    return Promise.resolve([]);
  };

  /* ---- ContentIndex (in-memory) ---- */
  function ContentIndex() {
    if (!(this instanceof ContentIndex)) throw new TypeError("Illegal constructor");
    hidden(this, "_items", {});
    hidden(this, "_order", []);
  }
  function contentCopy(item) {
    return {
      id: item.id, title: item.title, description: item.description,
      category: item.category, icons: copyList(item.icons), url: item.url
    };
  }
  ContentIndex.prototype.add = function (description) {
    var self = this;
    if (!description || typeof description.id !== "string" || !description.id) {
      return rejected("TypeError", "ContentIndex.add: description.id is required");
    }
    var item = {
      id: description.id,
      title: description.title != null ? String(description.title) : "",
      description: description.description != null ? String(description.description) : "",
      category: description.category != null ? String(description.category) : "",
      icons: copyList(description.icons),
      url: description.url != null ? String(description.url) : ""
    };
    if (!Object.prototype.hasOwnProperty.call(self._items, item.id)) {
      self._order.push(item.id);
    }
    self._items[item.id] = item;
    return Promise.resolve(undefined);
  };
  ContentIndex.prototype.delete = function (id) {
    if (!Object.prototype.hasOwnProperty.call(this._items, id)) {
      return Promise.resolve(false);
    }
    delete this._items[id];
    var i = this._order.indexOf(id);
    if (i !== -1) this._order.splice(i, 1);
    return Promise.resolve(true);
  };
  ContentIndex.prototype.getAll = function () {
    var out = [], i;
    for (i = 0; i < this._order.length; i++) {
      out.push(contentCopy(this._items[this._order[i]]));
    }
    return Promise.resolve(out);
  };

  /* ---- LaunchParams ---- */
  function LaunchParams(init) {
    if (!(this instanceof LaunchParams)) throw new TypeError("Illegal constructor");
    init = init || {};
    var url = init.targetURL;
    ro(this, "targetURL",
      url == null ? "" : String(url.href != null ? url.href : url));
    ro(this, "files", Object.freeze(copyList(init.files)));
  }

  /* ---- PrioritizedTaskScheduler + scheduler.postTask (real) ---- */
  var PRIORITY_RANK = { "user-blocking": 0, "user-visible": 1, "background": 2 };
  function PrioritizedTaskScheduler() {
    if (!(this instanceof PrioritizedTaskScheduler)) {
      throw new TypeError("Illegal constructor");
    }
    hidden(this, "_queue", []);
    hidden(this, "_seq", 0);
    hidden(this, "_pumpScheduled", false);
  }
  PrioritizedTaskScheduler.prototype.postTask = function (callback, options) {
    var self = this;
    options = options || {};
    if (typeof callback !== "function") {
      return rejected("TypeError", "scheduler.postTask: callback must be a function");
    }
    var priority = options.priority || "user-visible";
    if (!Object.prototype.hasOwnProperty.call(PRIORITY_RANK, priority)) {
      return rejected("TypeError",
        "scheduler.postTask: invalid priority '" + priority + "'");
    }
    var signal = options.signal || null;
    if (signal && signal.aborted) {
      return rejected("AbortError", "The task was aborted");
    }
    var delay = typeof options.delay === "number" && options.delay > 0
      ? options.delay : 0;
    return new Promise(function (resolve, reject) {
      var task = {
        callback: callback, rank: PRIORITY_RANK[priority],
        seq: self._seq++, resolve: resolve, reject: reject,
        signal: signal, timer: null, done: false
      };
      function onAbort() {
        if (task.done) return;
        task.done = true;
        if (task.timer !== null) clearTimeout(task.timer);
        var i = self._queue.indexOf(task);
        if (i !== -1) self._queue.splice(i, 1);
        reject(makeError("AbortError", "The task was aborted"));
      }
      if (signal && typeof signal.addEventListener === "function") {
        try { signal.addEventListener("abort", onAbort, { once: true }); }
        catch (e) { try { signal.addEventListener("abort", onAbort); } catch (e2) {} }
      }
      function enqueue() {
        if (task.done) return;
        if (signal && signal.aborted) { onAbort(); return; }
        self._queue.push(task);
        if (!self._pumpScheduled) {
          self._pumpScheduled = true;
          setTimeout(function () { pump(self); }, 0);
        }
      }
      if (delay > 0) task.timer = setTimeout(enqueue, delay);
      else enqueue();
    });
  };
  function pump(self) {
    self._pumpScheduled = false;
    var queue = self._queue;
    self._queue = [];
    queue.sort(function (a, b) {
      return (a.rank - b.rank) || (a.seq - b.seq);
    });
    for (var i = 0; i < queue.length; i++) {
      var task = queue[i];
      if (task.done) continue;
      task.done = true;
      if (task.signal && task.signal.aborted) {
        task.reject(makeError("AbortError", "The task was aborted"));
        continue;
      }
      try { task.resolve(task.callback()); }
      catch (e) { task.reject(e); }
    }
  }
  PrioritizedTaskScheduler.prototype["yield"] = function (options) {
    options = options || {};
    var opts = { priority: options.priority, signal: options.signal };
    return this.postTask(function () { return undefined; }, opts);
  };

  /* ---- CookieStore over document.cookie ---- */
  function parseCookies() {
    var d = doc(), out = [], raw, parts, i, part, eq, name, value;
    if (!d || typeof d.cookie !== "string" || !d.cookie) return out;
    raw = d.cookie;
    parts = raw.split(";");
    for (i = 0; i < parts.length; i++) {
      part = parts[i].replace(/^\s+|\s+$/g, "");
      if (!part) continue;
      eq = part.indexOf("=");
      if (eq === -1) { name = part; value = ""; }
      else { name = part.slice(0, eq); value = part.slice(eq + 1); }
      try { name = decodeURIComponent(name); } catch (e) {}
      try { value = decodeURIComponent(value); } catch (e) {}
      out.push({ name: name, value: value });
    }
    return out;
  }
  function cookieNameOf(arg) {
    if (typeof arg === "string") return arg;
    if (arg && typeof arg.name === "string") return arg.name;
    return null;
  }
  function writeCookie(str) {
    var d = doc();
    if (!d) throw makeError("NotSupportedError", "document.cookie is unavailable");
    d.cookie = str;
  }
  function CookieStore() {
    if (!(this instanceof CookieStore)) throw new TypeError("Illegal constructor");
    var self = makeEventTarget(CookieStore.prototype);
    self.onchange = null;
    return self;
  }
  CookieStore.prototype = Object.create(EventTargetCtor.prototype);
  CookieStore.prototype.constructor = CookieStore;
  installEmitter(CookieStore.prototype);
  CookieStore.prototype.get = function (arg) {
    var name = cookieNameOf(arg), all = parseCookies(), i;
    if (name === null) return Promise.resolve(all.length ? all[0] : null);
    for (i = 0; i < all.length; i++) {
      if (all[i].name === name) return Promise.resolve(all[i]);
    }
    return Promise.resolve(null);
  };
  CookieStore.prototype.getAll = function (arg) {
    var name = cookieNameOf(arg), all = parseCookies();
    if (name === null) return Promise.resolve(all);
    return Promise.resolve(all.filter(function (c) { return c.name === name; }));
  };
  CookieStore.prototype.set = function (nameOrOptions, value) {
    var self = this, opts;
    if (nameOrOptions && typeof nameOrOptions === "object") opts = nameOrOptions;
    else opts = { name: nameOrOptions, value: value };
    if (typeof opts.name !== "string" || !opts.name) {
      return rejected("TypeError", "cookieStore.set: name is required");
    }
    var val = opts.value != null ? String(opts.value) : "";
    var str = encodeURIComponent(opts.name) + "=" + encodeURIComponent(val);
    str += "; path=" + (opts.path ? String(opts.path) : "/");
    if (opts.domain) str += "; domain=" + String(opts.domain);
    if (opts.expires != null) {
      var when = (opts.expires instanceof Date) ? opts.expires
        : new Date(opts.expires);
      if (!isNaN(when.getTime())) str += "; expires=" + when.toUTCString();
    }
    if (opts.sameSite) {
      var ss = String(opts.sameSite).toLowerCase();
      if (ss === "strict" || ss === "lax" || ss === "none") {
        str += "; SameSite=" + ss.charAt(0).toUpperCase() + ss.slice(1);
      }
    }
    if (opts.partitioned) str += "; Partitioned";
    if (opts.secure) str += "; Secure";
    try { writeCookie(str); } catch (e) { return Promise.reject(e); }
    try {
      self.dispatchEvent(new CookieChangeEvent("change", {
        changed: [{ name: opts.name, value: val }], deleted: []
      }));
    } catch (e) {}
    return Promise.resolve(undefined);
  };
  CookieStore.prototype.delete = function (nameOrOptions) {
    var self = this, opts = (nameOrOptions && typeof nameOrOptions === "object")
      ? nameOrOptions : { name: nameOrOptions };
    if (typeof opts.name !== "string" || !opts.name) {
      return rejected("TypeError", "cookieStore.delete: name is required");
    }
    var str = encodeURIComponent(opts.name) +
      "=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=" +
      (opts.path ? String(opts.path) : "/");
    if (opts.domain) str += "; domain=" + String(opts.domain);
    if (opts.partitioned) str += "; Partitioned";
    try { writeCookie(str); } catch (e) { return Promise.reject(e); }
    try {
      self.dispatchEvent(new CookieChangeEvent("change", {
        changed: [], deleted: [{ name: opts.name }]
      }));
    } catch (e) {}
    return Promise.resolve(undefined);
  };

  /* ---- ScrollTimeline ---- */
  var AnimationTimelineCtor = root.AnimationTimeline;
  function ScrollTimeline(options) {
    if (!(this instanceof ScrollTimeline)) throw new TypeError("Illegal constructor");
    options = options || {};
    var d = doc();
    var source = ("source" in options) ? options.source
      : (d ? (d.scrollingElement || d.documentElement || null) : null);
    var orientation = options.orientation || null;
    if (!orientation && options.axis) { /* deprecated alias */
      orientation = options.axis === "vertical" ? "block"
        : options.axis === "horizontal" ? "inline" : options.axis;
    }
    if (!orientation) orientation = "block";
    if (orientation !== "block" && orientation !== "inline") {
      throw new TypeError(
        "ScrollTimeline: orientation must be 'block' or 'inline'");
    }
    ro(this, "source", source || null);
    ro(this, "orientation", orientation);
    /* No scroll-position clock is wired up, so currentTime stays null
     * (an inactive timeline) rather than inventing a progress value. */
    Object.defineProperty(this, "currentTime",
      { value: null, writable: false, configurable: true, enumerable: true });
  }
  if (typeof AnimationTimelineCtor === "function") {
    ScrollTimeline.prototype = Object.create(AnimationTimelineCtor.prototype);
    ScrollTimeline.prototype.constructor = ScrollTimeline;
  }

  /* ---- PaymentAddress ---- */
  function PaymentAddress(init) {
    if (!(this instanceof PaymentAddress)) throw new TypeError("Illegal constructor");
    init = init || {};
    var fields = ["country", "region", "city", "dependentLocality",
      "postalCode", "sortingCode", "organization", "recipient", "phone"];
    for (var i = 0; i < fields.length; i++) {
      ro(this, fields[i],
        init[fields[i]] != null ? String(init[fields[i]]) : "");
    }
    ro(this, "addressLine", Object.freeze(copyList(init.addressLine).map(String)));
  }
  PaymentAddress.prototype.toJSON = function () {
    return {
      country: this.country, addressLine: copyList(this.addressLine),
      region: this.region, city: this.city,
      dependentLocality: this.dependentLocality,
      postalCode: this.postalCode, sortingCode: this.sortingCode,
      organization: this.organization, recipient: this.recipient,
      phone: this.phone
    };
  };

  /* ---- GPUNavigator (illegal) + navigator.gpu shape ---- */
  function GPUNavigator() { throw new TypeError("Illegal constructor"); }
  Object.defineProperty(GPUNavigator.prototype, "gpu", {
    get: function () { var n = navObj(); return n ? (n.gpu || null) : null; },
    configurable: true, enumerable: true
  });

  /* ---- window.navigation shim ---- */
  function Navigation() { throw new TypeError("Illegal constructor"); }
  Navigation.prototype = Object.create(EventTargetCtor.prototype);
  Navigation.prototype.constructor = Navigation;
  installEmitter(Navigation.prototype);

  function navResult(committed, finished) {
    if (committed && committed.catch) committed.catch(function () {});
    if (finished && finished.catch) finished.catch(function () {});
    var result = { committed: committed, finished: finished };
    /* Thenable convenience delegating to finished; spec shape is above. */
    hidden(result, "then", function (onF, onR) {
      return finished.then(onF, onR);
    });
    hidden(result, "catch", function (onR) { return finished.catch(onR); });
    if (finished && finished.finally) {
      hidden(result, "finally", function (onF) { return finished.finally(onF); });
    }
    return result;
  }
  function rejectedResult(name, message) {
    var p = rejected(name, message);
    return navResult(p, p);
  }
  function currentHref() {
    var loc = locObj();
    return loc && loc.href != null ? String(loc.href) : "";
  }
  function resolveUrl(url) {
    var href = currentHref();
    if (typeof URL === "function" && href) {
      try { return new URL(String(url), href).href; } catch (e) {}
    }
    return String(url);
  }

  function createNavigation() {
    var navigation = makeEventTarget(Navigation.prototype);
    var hist = histObj();
    var state = null;
    try { state = hist ? hist.state : null; } catch (e) {}
    hidden(navigation, "_currentEntry", new NavigationHistoryEntry({
      url: currentHref(), index: 0, sameDocument: true, state: state
    }));
    navigation.onnavigate = null;
    navigation.onnavigatesuccess = null;
    navigation.onnavigateerror = null;
    navigation.oncurrententrychange = null;

    Object.defineProperty(navigation, "currentEntry", {
      get: function () { return navigation._currentEntry; },
      configurable: true, enumerable: true
    });
    Object.defineProperty(navigation, "canGoBack", {
      get: function () { return false; }, configurable: true, enumerable: true
    });
    Object.defineProperty(navigation, "canGoForward", {
      get: function () { return false; }, configurable: true, enumerable: true
    });
    ro(navigation, "transition", null);
    ro(navigation, "activation", null);

    navigation.entries = function () {
      return navigation._currentEntry ? [navigation._currentEntry] : [];
    };
    navigation.updateCurrentEntry = function (options) {
      options = options || {};
      var entry = navigation._currentEntry, h = histObj();
      if (entry) entry._state = ("state" in options) ? options.state : null;
      if (h && typeof h.replaceState === "function") {
        try { h.replaceState(entry ? entry._state : null, "", currentHref()); }
        catch (e) {}
      }
    };
    navigation.navigate = function (url, options) {
      options = options || {};
      if (url == null) {
        return rejectedResult("TypeError", "navigation.navigate: url is required");
      }
      if (options.signal && options.signal.aborted) {
        return rejectedResult("AbortError", "The navigation was aborted");
      }
      var resolved = resolveUrl(url);
      var replace = options.history === "replace";
      var destination = new NavigationHistoryEntry({
        url: resolved,
        index: replace ? navigation._currentEntry.index
          : navigation._currentEntry.index + 1,
        sameDocument: true,
        state: ("state" in options) ? options.state : null
      });
      var hashChange = false;
      try {
        hashChange = resolved.split("#")[0] === currentHref().split("#")[0] &&
          resolved !== currentHref();
      } catch (e) {}
      var event = new NavigateEvent("navigate", {
        navigationType: replace ? "replace" : "push",
        destination: destination, canIntercept: true, userInitiated: false,
        hashChange: hashChange, signal: options.signal || null,
        info: options.info, cancelable: true
      });
      try { navigation.dispatchEvent(event); } catch (e) {}
      if (event.defaultPrevented) {
        return rejectedResult("AbortError", "The navigation was prevented");
      }
      if (event._intercepted) {
        navigation._currentEntry = destination;
        var h = histObj();
        if (h) {
          try {
            if (replace && typeof h.replaceState === "function") {
              h.replaceState(destination._state, "", resolved);
            } else if (typeof h.pushState === "function") {
              h.pushState(destination._state, "", resolved);
            }
          } catch (e) { /* cross-origin etc.: handler still runs */ }
        }
        var finished = Promise.resolve()
          .then(function () {
            if (event._interceptHandler) return event._interceptHandler();
            return undefined;
          })
          .then(function () { return destination; });
        return navResult(Promise.resolve(destination), finished);
      }
      var loc = locObj(), h2 = histObj();
      try {
        if (loc && typeof loc.assign === "function") loc.assign(resolved);
        else if (loc && "href" in loc) loc.href = resolved;
        else if (h2 && typeof h2.pushState === "function") {
          h2.pushState(destination._state, "", resolved);
        } else {
          return rejectedResult("NotSupportedError",
            "navigation.navigate: no location/history to navigate with");
        }
      } catch (e) {
        return navResult(Promise.reject(e), Promise.reject(e));
      }
      navigation._currentEntry = destination;
      var done = Promise.resolve(destination);
      return navResult(done, done);
    };
    navigation.reload = function () {
      var loc = locObj(), h = histObj();
      try {
        if (loc && typeof loc.reload === "function") loc.reload();
        else if (h && typeof h.go === "function") h.go(0);
        else {
          return rejectedResult("NotSupportedError",
            "navigation.reload: no location/history to reload with");
        }
      } catch (e) {
        return navResult(Promise.reject(e), Promise.reject(e));
      }
      var done = Promise.resolve(navigation._currentEntry);
      return navResult(done, done);
    };
    navigation.traverseTo = function (key) {
      if (navigation._currentEntry && key === navigation._currentEntry.key) {
        var done = Promise.resolve(navigation._currentEntry);
        return navResult(done, done);
      }
      return rejectedResult("InvalidStateError",
        "navigation.traverseTo: unknown history entry key " +
        "(only the current entry is known)");
    };
    navigation.back = function () {
      var h = histObj();
      if (!h || typeof h.back !== "function") {
        return rejectedResult("NotSupportedError",
          "navigation.back: history.back is unavailable");
      }
      try { h.back(); } catch (e) {
        return navResult(Promise.reject(e), Promise.reject(e));
      }
      var done = Promise.resolve(navigation._currentEntry);
      return navResult(done, done);
    };
    navigation.forward = function () {
      var h = histObj();
      if (!h || typeof h.forward !== "function") {
        return rejectedResult("NotSupportedError",
          "navigation.forward: history.forward is unavailable");
      }
      try { h.forward(); } catch (e) {
        return navResult(Promise.reject(e), Promise.reject(e));
      }
      var done = Promise.resolve(navigation._currentEntry);
      return navResult(done, done);
    };
    return navigation;
  }

  /* ---- install globals (never overwriting natives) ---- */
  defineGlobal("NavigationHistoryEntry", NavigationHistoryEntry);
  defineGlobal("PageRevealEvent", PageRevealEvent);
  defineGlobal("PageSwapEvent", PageSwapEvent);
  defineGlobal("BeforeInstallPromptEvent", BeforeInstallPromptEvent);
  defineGlobal("NavigateEvent", NavigateEvent);
  defineGlobal("NavigationTransition", NavigationTransition);
  defineGlobal("AsyncIterator", AsyncIterator);
  defineGlobal("BackgroundFetchManager", BackgroundFetchManager);
  defineGlobal("ContentIndex", ContentIndex);
  defineGlobal("LaunchParams", LaunchParams);
  defineGlobal("PrioritizedTaskScheduler", PrioritizedTaskScheduler);
  defineGlobal("CookieStore", CookieStore);
  defineGlobal("CookieChangeEvent", CookieChangeEvent);
  defineGlobal("ScrollTimeline", ScrollTimeline);
  defineGlobal("NotificationEvent", NotificationEvent);
  defineGlobal("PaymentAddress", PaymentAddress);
  defineGlobal("GPUNavigator", GPUNavigator);

  /* window.navigation */
  if (!root.navigation && !win.navigation) {
    defineInstance("navigation", createNavigation());
  } else if (win !== root && !win.navigation && root.navigation) {
    defineInstance("navigation", root.navigation);
  }

  /* scheduler.postTask */
  var schedulerInstance = null;
  function ourScheduler() {
    if (!schedulerInstance) schedulerInstance = new PrioritizedTaskScheduler();
    return schedulerInstance;
  }
  var existingScheduler = root.scheduler || win.scheduler;
  if (!existingScheduler) {
    defineInstance("scheduler", ourScheduler());
  } else if (typeof existingScheduler.postTask !== "function") {
    var sched = ourScheduler();
    try {
      existingScheduler.postTask = function (cb, opts) {
        return sched.postTask(cb, opts);
      };
      if (typeof existingScheduler["yield"] !== "function") {
        existingScheduler["yield"] = function (opts) {
          return sched["yield"](opts);
        };
      }
    } catch (e) {}
  }

  /* window.cookieStore */
  if (!root.cookieStore && !win.cookieStore) {
    var store = null;
    var CookieStoreCtor = root.CookieStore;
    try { store = new CookieStoreCtor(); } catch (e) {}
    if (!store || typeof store.get !== "function") store = new CookieStore();
    defineInstance("cookieStore", store);
  } else if (win !== root && !win.cookieStore && root.cookieStore) {
    defineInstance("cookieStore", root.cookieStore);
  }

  /* ServiceWorkerRegistration.prototype.backgroundFetch / .index */
  var SWReg = root.ServiceWorkerRegistration || win.ServiceWorkerRegistration;
  if (SWReg && SWReg.prototype) {
    try {
      if (!("backgroundFetch" in SWReg.prototype)) {
        Object.defineProperty(SWReg.prototype, "backgroundFetch", {
          get: function () {
            if (!this._backgroundFetch) {
              hidden(this, "_backgroundFetch", new BackgroundFetchManager());
            }
            return this._backgroundFetch;
          },
          configurable: true, enumerable: true
        });
      }
      if (!("index" in SWReg.prototype)) {
        Object.defineProperty(SWReg.prototype, "index", {
          get: function () {
            if (!this._contentIndex) {
              hidden(this, "_contentIndex", new ContentIndex());
            }
            return this._contentIndex;
          },
          configurable: true, enumerable: true
        });
      }
    } catch (e) {}
  }

  /* navigator.gpu shape (requestAdapter -> null: no adapter) */
  var navigatorObject = navObj();
  if (!navigatorObject) {
    navigatorObject = {};
    try {
      Object.defineProperty(root, "navigator",
        { value: navigatorObject, writable: true, configurable: true, enumerable: true });
    } catch (e) {}
  }
  if (navigatorObject && typeof navigatorObject.gpu === "undefined") {
    var gpu = {
      requestAdapter: function () { return Promise.resolve(null); },
      wgslLanguageFeatures: (typeof Set === "function") ? new Set() : []
    };
    if (typeof Symbol !== "undefined" && Symbol.toStringTag) {
      try {
        Object.defineProperty(gpu, Symbol.toStringTag,
          { value: "GPU", configurable: true });
      } catch (e) {}
    }
    try {
      Object.defineProperty(navigatorObject, "gpu",
        { value: gpu, writable: true, configurable: true, enumerable: true });
    } catch (e) {
      try { navigatorObject.gpu = gpu; } catch (e2) {}
    }
  }
})();

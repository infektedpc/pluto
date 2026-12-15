//! `document.fonts` / `FontFace` / `FontFaceSet` (record 176).
//!
//! Before this, `document.fonts` was `undefined`, so the very
//! common `document.fonts.ready.then(measure)` shape threw —
//! and WPT files using `setup({explicit_done: true})` with a
//! `fonts.ready` continuation (both float TIMEOUT files in
//! the subset) never finished at all. The host owns the real
//! state: the tab thread publishes `(settled, faces)` through
//! [`DomHost::fonts_state`] as `@font-face` fetches run, and
//! this shim polls it to resolve `ready` / `load()` and fire
//! `loadingdone`.
//!
//! Honest limits: a JS-constructed `FontFace` added to the
//! set does not reach the layout `FontSystem` (its `load()`
//! fetches the source so the HTTP cache warms, and reports
//! `loaded`, but text does not re-shape in it); faces from
//! late stylesheets are not fetched by the host pipeline, so
//! they never appear here either.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{Ctx, Function};

use crate::bindings::{registry, BindingState};

/// Install the fonts bridge + shim into a fresh realm. Runs
/// after `install_window` (the shim reads `document`).
pub fn install_fonts<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let b = Rc::clone(bindings);
    let state = Function::new(ctx.clone(), move |_ctx: Ctx<'js>| -> String {
        // One JSON string across the bridge:
        // `{"settled":bool,"faces":[[family,status],…]}`.
        let (settled, faces) = match b.borrow().host.clone() {
            Some(host) => host.borrow().fonts_state(),
            None => (true, Vec::new()),
        };
        let faces_json: Vec<String> = faces
            .iter()
            .map(|(family, status)| {
                format!(
                    "[{},{}]",
                    serde_json::to_string(family).unwrap_or_else(|_| "\"\"".into()),
                    serde_json::to_string(status).unwrap_or_else(|_| "\"\"".into())
                )
            })
            .collect();
        format!(
            "{{\"settled\":{},\"faces\":[{}]}}",
            settled,
            faces_json.join(",")
        )
    })
    .map_err(|e| format!("install fonts bridge: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("fontsState", state)
        .map_err(|e| format!("install fonts bridge: {e}"))?;
    ctx.eval::<(), _>(FONTS_SHIM)
        .map_err(|e| {
            let caught = ctx.catch();
            format!("install document.fonts: {e}: {caught:?}")
        })?;
    Ok(())
}

/// The JS half: `FontFace`, `FontFaceSet`, `document.fonts`.
const FONTS_SHIM: &str = r##"
(() => {
  const reg = globalThis[Symbol.for('pluto.registry')];

  function hostState() {
    try { return JSON.parse(reg.fontsState()); }
    catch (e) { return { settled: true, faces: [] }; }
  }

  // Families named by a CSS font shorthand / family list:
  // quoted names anywhere, plus the comma list after the size.
  function familiesOf(font) {
    const text = String(font);
    const out = [];
    const quoted = /"([^"]+)"|'([^']+)'/g;
    let m;
    while ((m = quoted.exec(text)) !== null) out.push(m[1] || m[2]);
    if (out.length) return out;
    const sizeAt = text.search(/\d+(?:\.\d+)?(?:px|pt|em|rem|%|vh|vw|cm|mm|in|pc|ex|ch)\b/);
    const tail = sizeAt >= 0 ? text.slice(sizeAt).replace(/^\S+\s*/, '') : text;
    for (const part of tail.split(',')) {
      const name = part.trim().replace(/^["']|["']$/g, '');
      if (name) out.push(name);
    }
    return out;
  }
  const norm = (s) => String(s).trim().replace(/^["']|["']$/g, '').toLowerCase();

  class FontFace {
    constructor(family, source, descriptors) {
      this.family = String(family);
      this.source = source;
      const d = descriptors || {};
      this.style = d.style || 'normal';
      this.weight = d.weight || 'normal';
      this.stretch = d.stretch || 'normal';
      this.unicodeRange = d.unicodeRange || 'U+0-10FFFF';
      this.variant = d.variant || 'normal';
      this.featureSettings = d.featureSettings || 'normal';
      this.display = d.display || 'auto';
      this.status = 'unloaded';
      this._loaded = null;
    }
    get loaded() {
      if (!this._loaded) {
        if (this.status === 'loaded') this._loaded = Promise.resolve(this);
        else if (this.status === 'error') this._loaded = Promise.reject(new Error('font load failed'));
        else this._loaded = this.load();
      }
      return this._loaded;
    }
    load() {
      if (this.status === 'loaded') return Promise.resolve(this);
      if (this._loading) return this._loading;
      this.status = 'loading';
      const src = this.source;
      let work = Promise.resolve();
      if (typeof src === 'string') {
        const m = /url\(\s*"?([^")]+)"?\s*\)/.exec(src);
        if (m && typeof fetch === 'function') {
          work = fetch(m[1]).then((r) => {
            if (!r.ok) throw new Error('font fetch ' + r.status);
            return r.arrayBuffer();
          });
        }
      }
      this._loading = work.then(
        () => { this.status = 'loaded'; return this; },
        (e) => { this.status = 'error'; this._loaded = Promise.reject(e); throw e; }
      );
      return this._loading;
    }
  }

  // Not `extends EventTarget`: Pluto's EventTarget is a Rust
  // constructor, and subclassing it via `super()` yields the
  // subclass constructor function itself as `this` (record
  // 176 probe: `document.fonts` was the FontFaceSet function,
  // so `.ready` was undefined and fonts.ready pages hung).
  // Carry a small listener table instead, and chain the
  // prototype to EventTarget.prototype below so
  // `instanceof EventTarget` still holds.
  class FontFaceSet {
    constructor() {
      this._listeners = new Map();
      this._added = new Set();
      this._removed = new Set();
      this._hostFaces = new Map();
      this._ready = null;
      this._polling = false;
      this._wasSettled = true;
      this.onloading = null;
      this.onloadingdone = null;
      this.onloadingerror = null;
    }
    addEventListener(type, callback) {
      if (typeof callback !== 'function') return;
      const list = this._listeners.get(type) || [];
      if (!list.includes(callback)) list.push(callback);
      this._listeners.set(type, list);
    }
    removeEventListener(type, callback) {
      const list = this._listeners.get(type);
      if (!list) return;
      const i = list.indexOf(callback);
      if (i >= 0) list.splice(i, 1);
    }
    dispatchEvent(event) {
      event.target = this;
      event.currentTarget = this;
      const list = (this._listeners.get(event.type) || []).slice();
      for (const callback of list) {
        try { callback.call(this, event); } catch (e) { /* reported by realm */ }
      }
      event.currentTarget = null;
      return !event.defaultPrevented;
    }
    _syncHostFaces() {
      const { faces } = hostState();
      const seen = new Set();
      for (const [family, status] of faces) {
        const key = norm(family);
        seen.add(key);
        let face = this._hostFaces.get(key);
        if (!face) {
          face = new FontFace(family, '');
          this._hostFaces.set(key, face);
        }
        face.status = status;
      }
      for (const key of [...this._hostFaces.keys()]) {
        if (!seen.has(key)) this._hostFaces.delete(key);
      }
    }
    _faces() {
      this._syncHostFaces();
      const out = [];
      for (const [key, face] of this._hostFaces) {
        if (!this._removed.has(key)) out.push(face);
      }
      for (const face of this._added) out.push(face);
      return out;
    }
    get status() {
      const { settled, faces } = hostState();
      if (!settled || faces.some(([, s]) => s === 'loading')) return 'loading';
      for (const face of this._added) if (face.status === 'loading') return 'loading';
      return 'loaded';
    }
    _poll() {
      if (this._polling) return;
      this._polling = true;
      const step = () => {
        const { settled } = hostState();
        if (!settled) {
          this._wasSettled = false;
          setTimeout(step, 5);
          return;
        }
        this._polling = false;
        if (!this._wasSettled) {
          this._wasSettled = true;
          this._syncHostFaces();
          const event = new Event('loadingdone');
          this.dispatchEvent(event);
          if (typeof this.onloadingdone === 'function') this.onloadingdone(event);
        }
        if (this._readyResolve) {
          const resolve = this._readyResolve;
          this._readyResolve = null;
          resolve(this);
        }
      };
      setTimeout(step, 5);
    }
    get ready() {
      const { settled } = hostState();
      if (settled) return Promise.resolve(this);
      if (!this._ready) {
        this._ready = new Promise((resolve) => { this._readyResolve = resolve; });
        this._ready.then(() => { this._ready = null; });
      }
      this._poll();
      return this._ready;
    }
    check(font, _text) {
      const { faces } = hostState();
      const byFamily = new Map(faces.map(([f, s]) => [norm(f), s]));
      for (const family of familiesOf(font)) {
        const status = byFamily.get(norm(family));
        if (status === 'loading') return false;
        for (const face of this._added) {
          if (norm(face.family) === norm(family) && face.status !== 'loaded') return false;
        }
      }
      return true;
    }
    load(font, _text) {
      const families = familiesOf(font).map(norm);
      return this.ready.then(() =>
        this._faces().filter((face) => families.includes(norm(face.family))));
    }
    add(face) { this._added.add(face); return this; }
    delete(face) {
      if (this._added.delete(face)) return true;
      for (const [key, hostFace] of this._hostFaces) {
        if (hostFace === face) { this._removed.add(key); return true; }
      }
      return false;
    }
    clear() {
      this._added.clear();
      this._syncHostFaces();
      for (const key of this._hostFaces.keys()) this._removed.add(key);
    }
    has(face) { return this._faces().includes(face); }
    get size() { return this._faces().length; }
    forEach(callback, thisArg) {
      for (const face of this._faces()) callback.call(thisArg, face, face, this);
    }
    entries() { return this._faces().map((f) => [f, f]); }
    keys() { return this._faces(); }
    values() { return this._faces(); }
    [Symbol.iterator]() { return this._faces()[Symbol.iterator](); }
  }

  if (typeof EventTarget === 'function' && EventTarget.prototype) {
    Object.setPrototypeOf(FontFaceSet.prototype, EventTarget.prototype);
  }
  const set = new FontFaceSet();
  globalThis.FontFace = FontFace;
  globalThis.FontFaceSet = FontFaceSet;
  // The document prototype from the registry — reading the
  // `document` global itself throws before a host attaches.
  const docProto = reg.prototypes.document;
  Object.defineProperty(docProto, 'fonts', {
    configurable: true,
    enumerable: true,
    get() { return set; },
  });
})();
"##;

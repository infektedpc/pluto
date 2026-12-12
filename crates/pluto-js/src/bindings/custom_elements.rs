//! Web Components, first slice (Record 156): `customElements`
//! (`define` / `get` / `whenDefined` / `upgrade` / `getName`),
//! upgrade of parser-created / `createElement` / cloned elements,
//! and the `connectedCallback` / `disconnectedCallback` /
//! `attributeChangedCallback` lifecycle reactions.
//!
//! Joel's 2026-12-10 log: `customElements is not defined` ×7 —
//! the single most-hit missing API. Pages that define custom
//! elements threw immediately and downstream scripts failed with
//! them.
//!
//! # Shape
//!
//! The registry itself is a JS shim (like `DOMException` and the
//! dataset/style proxies): definitions hold page constructors, so
//! they must live on the JS side — Rust never stores a JS value
//! past one `with_ctx` entry (the bindings safety model). The
//! shim's state (definitions, per-element upgrade state, the
//! reaction queue) lives in a closure; the Rust side reaches it
//! only through hook functions the shim parks on the registry
//! object (`ceCreated` / `ceSubtree` / `ceRemoved` /
//! `ceAttribute` / `ceSweep`), and only after the first
//! `define()` flips [`BindingState::custom_elements_active`] via
//! the `__pluto_ce_activated` host function — a page with no
//! custom elements pays one bool check per mutation, nothing
//! more. Bindings still hold generational `DomKey` integers
//! only; the shim sees ordinary element wrappers.
//!
//! `HTMLElement` is replaced by a shim constructor whose
//! `.prototype` is the same element prototype object the old
//! illegal-constructor global used, so `instanceof` chains are
//! unchanged. It has exactly two legal paths, mirroring the
//! spec's construction stack: (1) a pending upgrade —
//! `Reflect.construct(ctor)` for an element that already exists
//! (parser-created, `createElement`, clone, `upgrade()`), where
//! `super()` returns that element with its prototype swapped to
//! the definition's; (2) direct construction (`new MyEl()`),
//! where `new.target` is a defined constructor and `super()`
//! creates the element. Every other call is the old
//! `TypeError: Illegal constructor`.
//!
//! Reactions are queued, never re-entrant mid-mutation: each
//! hook enqueues, then flushes at the end of the initiating
//! operation (the `[CEReactions]` shape). A callback that
//! mutates the DOM enqueues more reactions, which the outer
//! flush drains in order. A throwing constructor or callback is
//! reported (`console.error`) and never breaks the operation
//! that triggered it; a failed upgrade marks the element failed
//! and is not retried, per spec.
//!
//! Parser-inserted elements (defined in a head script, inserted
//! by the parser afterwards) have no Rust hook — the parser
//! works host-side. They are caught by a sweep
//! ([`ce_sweep_realm`]) the tab loop runs before and after
//! script/host tasks once any definition exists: walk the
//! document, upgrade defined names, sync connected state, and
//! diff observed attributes / disconnects for tracked elements
//! (which also backstops attribute paths with no hook, e.g.
//! `style`). The sweep is O(document) per such task — only on
//! pages that define custom elements.
//!
//! # Explicitly NOT built (absent, not faked)
//!
//! `<template>` content semantics beyond what already exists,
//! form-associated custom elements, customized built-in
//! elements (`define(..., { extends })` throws
//! `NotSupportedError`), and `ElementInternals`.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{Ctx, Function, Value};

use crate::bindings::dom::{composed_chain, host_of, wrap_node};
use crate::bindings::{BindingState, registry};
use crate::host::DomKey;
use crate::realm::TabRealm;

/// True once the page has defined at least one custom element.
/// Every hook checks this first, so pages without custom
/// elements pay one bool read per mutation.
fn ce_active(bindings: &Rc<RefCell<BindingState>>) -> bool {
    bindings.borrow().custom_elements_active
}

/// True when `key`'s tree root is a document (the `isConnected`
/// definition, computed host-side so hooks can capture it
/// *before* a mutation moves the node).
pub(crate) fn key_is_connected(bindings: &Rc<RefCell<BindingState>>, key: DomKey) -> bool {
    let Ok(host) = host_of(bindings) else {
        return false;
    };
    let root = composed_chain(&host, key).into_iter().last().unwrap_or(key);
    host.borrow().node_type(root) == Some(9)
}

/// Call one shim hook by registry name. Errors are recorded,
/// never propagated: a lifecycle problem must not break the DOM
/// operation that triggered it (the shim already reports
/// throwing constructors/callbacks itself; an error reaching
/// here is an internal one).
fn call_hook<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    name: &str,
    args: Vec<Value<'js>>,
) {
    if !ce_active(bindings) {
        return;
    }
    let result = (|| -> rquickjs::Result<()> {
        let reg = registry(ctx)?;
        let hook: Function = reg.get(name)?;
        let _: Value = hook.call((rquickjs::function::Rest(args),))?;
        Ok(())
    })();
    if let Err(e) = result {
        bindings
            .borrow_mut()
            .errors
            .push(format!("custom elements hook {name} failed: {e}"));
    }
}

/// Wrap `key` for a hook call, or `None` when the key is stale
/// (a removed-then-destroyed subtree has nothing to notify).
fn hook_arg<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
) -> Option<Value<'js>> {
    wrap_node(ctx, bindings, key).ok().map(Value::from)
}

/// Shadow roots in `key`'s light subtree (record 160), including
/// `key`'s own and nested ones. The JS shim's walk sees light
/// children only (and cannot see closed roots at all), so the
/// Rust hooks expand into shadow trees explicitly — custom
/// elements inside a shadow tree upgrade and connect/disconnect
/// with their host.
fn shadow_roots_in(bindings: &Rc<RefCell<BindingState>>, key: DomKey) -> Vec<DomKey> {
    let Ok(host) = host_of(bindings) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    let mut stack = vec![key];
    while let Some(node) = stack.pop() {
        if let Some(root) = host.borrow().shadow_root(node) {
            roots.push(root);
            stack.extend(host.borrow().children(root));
        }
        stack.extend(host.borrow().children(node));
    }
    roots
}

/// `document.createElement` / `createElementNS` (HTML
/// namespace) created `key`: upgrade it now (constructor runs;
/// detached, so no `connectedCallback` yet).
pub(crate) fn ce_created<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
) {
    if !ce_active(bindings) {
        return;
    }
    if let Some(el) = hook_arg(ctx, bindings, key) {
        call_hook(ctx, bindings, "ceCreated", vec![el]);
    }
}

/// The subtree at `key` was just inserted (or cloned, or
/// produced by `innerHTML`): upgrade defined names in it and
/// sync connected state. `was_connected` is whether the subtree
/// root was connected *before* the operation — a move within
/// the document fires `disconnectedCallback` then
/// `connectedCallback`, per spec.
pub(crate) fn ce_subtree<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
    was_connected: bool,
) {
    if !ce_active(bindings) {
        return;
    }
    if let Some(el) = hook_arg(ctx, bindings, key) {
        call_hook(
            ctx,
            bindings,
            "ceSubtree",
            vec![el.clone(), crate::bindings::js(ctx, was_connected)],
        );
    }
    for root in shadow_roots_in(bindings, key) {
        if let Some(el) = hook_arg(ctx, bindings, root) {
            call_hook(
                ctx,
                bindings,
                "ceSubtree",
                vec![el, crate::bindings::js(ctx, was_connected)],
            );
        }
    }
}

/// The subtree at `key` was just removed: fire
/// `disconnectedCallback` for upgraded elements in it that were
/// connected.
pub(crate) fn ce_removed<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
) {
    if !ce_active(bindings) {
        return;
    }
    if let Some(el) = hook_arg(ctx, bindings, key) {
        call_hook(ctx, bindings, "ceRemoved", vec![el]);
    }
    for root in shadow_roots_in(bindings, key) {
        if let Some(el) = hook_arg(ctx, bindings, root) {
            call_hook(ctx, bindings, "ceRemoved", vec![el]);
        }
    }
}

/// An attribute on `key` changed (`old`/`new` are `None` for
/// absent): fire `attributeChangedCallback` when the attribute
/// is observed and the element is upgraded.
pub(crate) fn ce_attribute<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
    name: &str,
    old: Option<&str>,
    new: Option<&str>,
) {
    if !ce_active(bindings) || old == new {
        return;
    }
    let Some(el) = hook_arg(ctx, bindings, key) else {
        return;
    };
    let opt = |v: Option<&str>| match v {
        Some(s) => crate::bindings::js(ctx, s.to_string()),
        None => crate::bindings::js_null(ctx),
    };
    call_hook(
        ctx,
        bindings,
        "ceAttribute",
        vec![
            el,
            crate::bindings::js(ctx, name.to_string()),
            opt(old),
            opt(new),
        ],
    );
}

/// The parser-insertion sweep, run by the tab loop around
/// script/host tasks. No-op until the first `define()`.
pub fn ce_sweep_realm(realm: &mut TabRealm, bindings: &Rc<RefCell<BindingState>>) {
    if !ce_active(bindings) {
        return;
    }
    let bindings = Rc::clone(bindings);
    realm.with_ctx(|ctx| {
        call_hook(&ctx, &bindings, "ceSweep", vec![]);
        // Record 160: parser-inserted custom elements inside
        // shadow trees (the shim's document walk cannot see
        // them, closed roots especially).
        if let Ok(host) = host_of(&bindings)
            && let Some(doc) = host.borrow().document_node()
        {
            for root in shadow_roots_in(&bindings, doc) {
                if let Some(el) = hook_arg(&ctx, &bindings, root) {
                    call_hook(
                        &ctx,
                        &bindings,
                        "ceSubtree",
                        vec![el, crate::bindings::js(&ctx, false)],
                    );
                }
            }
        }
    });
}

/// Install `customElements`, `CustomElementRegistry`, and the
/// construction-aware `HTMLElement`. Runs after
/// `install_dom_constructors` (whose `HTMLElement.prototype` —
/// the shared element prototype — the shim adopts) and
/// `install_window` (the shim reads `document` at call time).
pub fn install_custom_elements<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    // The activation flag flip: `define()` calls this once, so
    // the Rust hooks can stay a bool check on pages that never
    // define anything.
    let b = Rc::clone(bindings);
    let activated = Function::new(ctx.clone(), move || {
        b.borrow_mut().custom_elements_active = true;
    })
    .map_err(|e| format!("install __pluto_ce_activated: {e}"))?;
    ctx.globals()
        .set("__pluto_ce_activated", activated)
        .map_err(|e| format!("install __pluto_ce_activated: {e}"))?;
    ctx.eval::<(), _>(CUSTOM_ELEMENTS_SHIM)
        .map_err(|e| format!("install customElements shim: {e}"))?;
    Ok(())
}

/// The registry shim. Plain JS, closure state, hooks parked on
/// the registry object for the Rust side. See the module docs
/// for the shape and the honest limits.
const CUSTOM_ELEMENTS_SHIM: &str = r#"
(() => {
  const registry = globalThis[Symbol.for('pluto.registry')];
  const elementProto = globalThis.HTMLElement.prototype;
  const definitions = new Map(); // name -> { name, ctor, observed }
  const waiters = new Map(); // name -> [resolve]
  const states = new Map(); // element -> upgrade state
  const queue = []; // pending reactions
  const pendingConstruction = []; // { el, name } upgrade stack
  let flushing = false;
  let suppressCreateUpgrade = 0;

  const RESERVED = new Set([
    'annotation-xml', 'color-profile', 'font-face', 'font-face-src',
    'font-face-uri', 'font-face-format', 'font-face-name', 'missing-glyph',
  ]);
  // PotentialCustomElementName, ASCII + the common PCEN ranges:
  // starts [a-z], contains a hyphen, then PCEN chars only.
  const NAME_RE = /^[a-z][0-9a-z._\u00b7\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u037d\u037f-\u1fff\u200c-\u200d\u203f-\u2040\u2070-\u218f\u2c00-\u2fef\u3001-\ud7ff\uf900-\ufdcf\ufdf0-\ufffd-]*-[0-9a-z._\u00b7\u00c0-\u00d6\u00d8-\u00f6\u00f8-\u037d\u037f-\u1fff\u200c-\u200d\u203f-\u2040\u2070-\u218f\u2c00-\u2fef\u3001-\ud7ff\uf900-\ufdcf\ufdf0-\ufffd-]*$/;
  function isValidName(name) {
    return NAME_RE.test(name) && !RESERVED.has(name);
  }
  function syntaxError(name) {
    return new DOMException(
      "'" + name + "' is not a valid custom element name", 'SyntaxError');
  }
  function report(e) {
    try { console.error(e); } catch (_) {}
  }

  function definitionFor(el) {
    if (!el || el.nodeType !== 1) return undefined;
    const ns = el.namespaceURI;
    if (ns !== null && ns !== 'http://www.w3.org/1999/xhtml') return undefined;
    return definitions.get(el.tagName.toLowerCase());
  }
  function stateFor(el, def) {
    let st = states.get(el);
    if (!st) {
      st = {
        el, name: def.name, upgraded: false, failed: false,
        constructing: false, connected: false, attrs: new Map(),
      };
      states.set(el, st);
    }
    return st;
  }

  function enqueue(reaction) { queue.push(reaction); }
  function flush() {
    if (flushing) return;
    flushing = true;
    try {
      while (queue.length > 0) {
        const r = queue.shift();
        try {
          if (r.kind === 'attribute') {
            const cb = r.el.attributeChangedCallback;
            if (typeof cb === 'function') {
              cb.call(r.el, r.name, r.oldValue, r.newValue);
            }
          } else {
            const cb = r.el[r.kind + 'Callback'];
            if (typeof cb === 'function') cb.call(r.el);
          }
        } catch (e) { report(e); }
      }
    } finally { flushing = false; }
  }

  // Run the constructor for an element that already exists.
  // attributeChanged reactions for observed attributes present
  // queue before the connected reaction, per spec.
  function upgrade(el) {
    const def = definitionFor(el);
    if (!def) return false;
    const st = stateFor(el, def);
    if (st.upgraded) return true;
    if (st.failed || st.constructing) return false;
    st.constructing = true;
    pendingConstruction.push({ el, name: def.name });
    try {
      const result = Reflect.construct(def.ctor, [], def.ctor);
      if (result !== el) {
        throw new TypeError(
          'custom element constructor for ' + def.name +
          ' did not return the element (did it call super()?)');
      }
      st.upgraded = true;
    } catch (e) {
      st.failed = true;
      report(e);
    } finally {
      const i = pendingConstruction.findIndex((p) => p.el === el);
      if (i >= 0) pendingConstruction.splice(i, 1);
      st.constructing = false;
    }
    if (st.upgraded) {
      for (const attr of def.observed) {
        const v = el.getAttribute(attr);
        st.attrs.set(attr, v);
        if (v !== null) {
          enqueue({ kind: 'attribute', el, name: attr, oldValue: null, newValue: v });
        }
      }
      if (el.isConnected && !st.connected) {
        st.connected = true;
        enqueue({ kind: 'connected', el });
      }
    }
    return st.upgraded;
  }

  // Connected-state sync for one element. `wasConnected` is
  // whether its subtree root was connected before the operation
  // that brought us here: a move within the document fires
  // disconnected then connected.
  function syncElement(el, wasConnected) {
    const def = definitionFor(el);
    if (!def) return;
    const st = states.get(el);
    if (!st || (!st.upgraded && !st.failed && !st.constructing)) {
      upgrade(el);
      return;
    }
    if (!st.upgraded) return;
    const now = el.isConnected;
    if (wasConnected && st.connected && now) {
      enqueue({ kind: 'disconnected', el });
      enqueue({ kind: 'connected', el });
    } else if (now && !st.connected) {
      st.connected = true;
      enqueue({ kind: 'connected', el });
    } else if (!now && st.connected) {
      st.connected = false;
      enqueue({ kind: 'disconnected', el });
    }
  }

  function walk(root, fn) {
    const stack = [root];
    while (stack.length > 0) {
      const node = stack.pop();
      if (!node) continue;
      fn(node);
      const kids = node.childNodes;
      if (kids) {
        for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
      }
    }
  }
  function syncSubtree(root, wasConnected) {
    walk(root, (node) => {
      if (node.nodeType === 1) syncElement(node, wasConnected);
    });
  }

  function define(name, ctor, options) {
    name = String(name);
    if (!isValidName(name)) throw syntaxError(name);
    if (typeof ctor !== 'function' || typeof ctor.prototype !== 'object' ||
        ctor.prototype === null) {
      throw new TypeError('custom element constructor is not a constructor');
    }
    if (options !== undefined && options !== null &&
        options.extends !== undefined) {
      throw new DOMException(
        'customized built-in elements (extends) are not supported yet',
        'NotSupportedError');
    }
    if (definitions.has(name)) {
      throw new DOMException(
        "the name '" + name + "' has already been used with this registry",
        'NotSupportedError');
    }
    for (const def of definitions.values()) {
      if (def.ctor === ctor) {
        throw new DOMException(
          'this constructor has already been used with this registry',
          'NotSupportedError');
      }
    }
    let observed = [];
    const declared = ctor.observedAttributes;
    if (declared !== undefined && declared !== null) {
      // Spec: read once, at define time; must be iterable.
      observed = Array.from(declared, (a) => String(a).toLowerCase());
    }
    definitions.set(name, { name, ctor, observed });
    globalThis.__pluto_ce_activated();
    const waiting = waiters.get(name);
    if (waiting) {
      waiters.delete(name);
      for (const resolve of waiting) resolve(ctor);
    }
    // Upgrade everything already in the document.
    const doc = globalThis.document;
    if (doc) syncSubtree(doc, false);
    flush();
  }

  class CustomElementRegistry {
    constructor() {
      throw new TypeError('Illegal constructor');
    }
    define(name, ctor, options) {
      if (this !== registryInstance) throw new TypeError('Illegal invocation');
      define(name, ctor, options);
    }
    get(name) {
      if (this !== registryInstance) throw new TypeError('Illegal invocation');
      const def = definitions.get(String(name));
      return def ? def.ctor : undefined;
    }
    getName(ctor) {
      if (this !== registryInstance) throw new TypeError('Illegal invocation');
      for (const def of definitions.values()) {
        if (def.ctor === ctor) return def.name;
      }
      return null;
    }
    whenDefined(name) {
      if (this !== registryInstance) throw new TypeError('Illegal invocation');
      name = String(name);
      if (!isValidName(name)) return Promise.reject(syntaxError(name));
      const def = definitions.get(name);
      if (def) return Promise.resolve(def.ctor);
      return new Promise((resolve) => {
        const list = waiters.get(name) || [];
        list.push(resolve);
        waiters.set(name, list);
      });
    }
    upgrade(root) {
      if (this !== registryInstance) throw new TypeError('Illegal invocation');
      if (!root || typeof root !== 'object' ||
          typeof root.nodeType !== 'number') {
        throw new TypeError('upgrade root is not a Node');
      }
      syncSubtree(root, false);
      flush();
    }
  }
  const registryInstance = Object.create(CustomElementRegistry.prototype);
  globalThis.CustomElementRegistry = CustomElementRegistry;
  globalThis.customElements = registryInstance;

  // The construction-aware HTMLElement. Two legal paths (see
  // the Rust module docs); everything else is the old
  // Illegal constructor.
  function HTMLElement() {
    if (!new.target) throw new TypeError('Illegal constructor');
    const pending = pendingConstruction[pendingConstruction.length - 1];
    if (pending) {
      const el = pending.el;
      Object.setPrototypeOf(el, new.target.prototype);
      return el;
    }
    for (const def of definitions.values()) {
      if (def.ctor === new.target) {
        suppressCreateUpgrade++;
        let el;
        try {
          el = globalThis.document.createElement(def.name);
        } finally {
          suppressCreateUpgrade--;
        }
        Object.setPrototypeOf(el, new.target.prototype);
        const st = stateFor(el, def);
        st.upgraded = true;
        for (const attr of def.observed) st.attrs.set(attr, null);
        return el;
      }
    }
    throw new TypeError('Illegal constructor');
  }
  HTMLElement.prototype = elementProto;
  globalThis.HTMLElement = HTMLElement;

  // Hooks for the Rust bindings (see the module docs). Each
  // enqueues reactions, then flushes at the end of the
  // initiating operation.
  registry.ceCreated = (el) => {
    if (suppressCreateUpgrade > 0) return;
    if (definitionFor(el)) {
      upgrade(el);
      flush();
    }
  };
  registry.ceSubtree = (root, wasConnected) => {
    syncSubtree(root, !!wasConnected);
    flush();
  };
  registry.ceRemoved = (root) => {
    walk(root, (node) => {
      if (node.nodeType !== 1) return;
      const st = states.get(node);
      if (st && st.upgraded && st.connected && !node.isConnected) {
        st.connected = false;
        enqueue({ kind: 'disconnected', el: node });
      }
    });
    flush();
  };
  registry.ceAttribute = (el, name, oldValue, newValue) => {
    const st = states.get(el);
    if (!st || !st.upgraded) return;
    const def = definitions.get(st.name);
    if (!def || !def.observed.includes(name)) return;
    st.attrs.set(name, newValue);
    enqueue({ kind: 'attribute', el, name, oldValue, newValue });
    flush();
  };
  registry.ceSweep = () => {
    if (definitions.size === 0) return;
    const doc = globalThis.document;
    if (doc) syncSubtree(doc, false);
    // Tracked elements the walk cannot see: removed through a
    // path with no hook, or observed attributes changed through
    // one (style, form setters, ...).
    for (const st of states.values()) {
      if (!st.upgraded) continue;
      const el = st.el;
      try {
        if (st.connected && !el.isConnected) {
          st.connected = false;
          enqueue({ kind: 'disconnected', el });
        }
        const def = definitions.get(st.name);
        if (def) {
          for (const attr of def.observed) {
            const v = el.getAttribute(attr);
            if (v !== st.attrs.get(attr)) {
              const oldValue = st.attrs.get(attr);
              st.attrs.set(attr, v);
              enqueue({ kind: 'attribute', el, name: attr, oldValue, newValue: v });
            }
          }
        }
      } catch (_) { /* stale wrapper: nothing to notify */ }
    }
    flush();
  };
})();
"#;

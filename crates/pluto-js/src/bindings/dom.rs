//! `window`, `document`, `Node` / `Element`, `console` (binding
//! items 1–3, window/document half).
//!
//! Prototypes are plain JS objects chained
//! `Element → Node → EventTarget → Object.prototype` (and
//! `Document → Node → EventTarget`), created once per realm and kept
//! in the registry's `prototypes` Map. Methods are Rust host
//! functions; every method validates `this` (wrong `this` ⇒
//! `TypeError`) and its `DomKey` (stale ⇒ `null` for getters, a
//! no-op / `TypeError` for setters).
//!
//! M4 departures, flagged here (see also the README):
//! * `querySelector` with an invalid selector returns `null` / `[]`
//!   instead of throwing `SyntaxError` — the `DomHost` query methods
//!   cannot yet distinguish "invalid" from "no match".
//! * `style` supports `cssText` + `setProperty` / `getPropertyValue`
//!   / `removeProperty`; direct named access (`el.style.color = …`)
//!   is a TODO (Proxy-based named properties, later wave).
//! * `getAttribute` returns `String|null`, no namespace support.
//! * `childNodes` returns a plain JS `Array` here; round R3's
//!   shared `dom_core_family.js` wraps it into a live
//!   `NodeList` (and finishes Window/Navigator/Location/
//!   History/collection/event interface shape) in both
//!   engines.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use rquickjs::function::{Opt, Rest, This};
use rquickjs::object::{Accessor, Property};
use rquickjs::{Array, Coerced, Ctx, FromJs, Function, Object, Symbol, Value};
use url::Url;

use crate::bindings::blob;
use crate::bindings::custom_elements::{
    ce_attribute, ce_created, ce_removed, ce_subtree, key_is_connected,
};
use crate::bindings::events::{
    GLOBAL_EVENT_HANDLER_NAMES, dispatch_to_target, install_element_event_handler_property,
    install_event_handler_property, install_window_listeners,
};
use crate::bindings::media;
use crate::bindings::range;
use crate::bindings::{
    BindingState, CANVAS_GRADIENT_SYMBOL, DOMKEY_SYMBOL, URL_SYMBOL, WINDOW_TARGET_ID,
    dom_key_of_this, dom_key_of_this_opt, format_console_arg, js, js_null, map_get, map_set,
    registry, registry_map, throw_dom, throw_host_error, throw_named, throw_type_error,
    to_dom_string, wrapper_delete, wrapper_get, wrapper_id_of, wrapper_set,
};
use crate::event_loop::{TaskKind, TaskSource};
use crate::host::{
    AnimateSpec, AnimationInfo, BoxMetrics, CanvasCall, CanvasGradientKindSpec, CanvasGradientSpec,
    CanvasOutcome, CanvasPaintSpec, DomHost, DomKey, ShadowInit, WaapiOp, WaapiStep,
};

/// One `URL` / `URLSearchParams` value, by id.
///
/// * URL objects store the full serialised URL (`is_url = true`).
/// * Standalone `URLSearchParams` store the serialised query
///   (`is_url = false`, no leading `?`).
/// * A URL's `searchParams` shares the URL's id, so the two stay
///   live-linked: param mutations re-serialise the URL's query.
#[derive(Debug, Clone)]
pub struct UrlEntry {
    pub is_url: bool,
    pub text: String,
}

/// Load state for an `Image()` / `<img>` node, by `DomKey`.
/// Written by the `src` setter (not loaded) and by
/// [`fire_image_event`] when the shell reports the outcome.
#[derive(Debug, Clone, Default)]
pub struct ImageLoadState {
    /// The resolved `src` URL ("" when no `src` was set).
    pub current_src: String,
    /// True once the shell reported a successful load.
    pub complete: bool,
    /// Intrinsic width / height from the decoded image (0 until loaded).
    pub width: u32,
    pub height: u32,
}

/// Local play-state + clock for one `Animation` object (M6 Phase 3,
/// Rec 11). The animation engine is the authority for sampled
/// values; this is only the JS-visible `playState` / `currentTime`
/// bookkeeping, kept in [`BindingState::animation_locals`].
#[derive(Debug, Clone)]
pub struct AnimationLocal {
    /// `"running"` | `"paused"` | `"finished"` | `"idle"`.
    pub play_state: String,
    /// When the animation started (binding-side clock).
    pub started: Instant,
    /// Duration in ms (`f32::INFINITY` for infinite / CSS).
    pub duration_ms: f32,
    /// When the current pause began (`None` while running).
    pub paused_at: Option<Instant>,
    /// Total time spent paused so far.
    pub paused_total: std::time::Duration,
    /// True for CSS animations (`currentTime` reads `null`).
    pub is_css: bool,
}

impl AnimationLocal {
    /// `currentTime` in ms, or `None` for CSS / idle animations.
    /// Clamped to `[0, duration]` for finite durations.
    pub fn current_time_ms(&self) -> Option<f64> {
        if self.is_css || self.play_state == "idle" {
            return None;
        }
        let end = self.paused_at.unwrap_or_else(Instant::now);
        let elapsed = end
            .duration_since(self.started)
            .saturating_sub(self.paused_total);
        let ms = elapsed.as_secs_f64() * 1000.0;
        if self.duration_ms.is_finite() {
            Some(ms.min(self.duration_ms as f64))
        } else {
            Some(ms)
        }
    }
}

/// `CSS.escape(ident)` (record 126): serialize an identifier the
/// way CSS Syntax §4.1 does, so the result is safe to drop into a
/// selector. A lone `-` escapes; a leading digit (or a digit after
/// a leading `-`) escapes as a code point; controls and NUL escape
/// as code points; anything else that is not a name character gets
/// a backslash.
fn css_escape(ident: &str) -> String {
    if ident.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(ident.len());
    let chars: Vec<char> = ident.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == '\0' {
            out.push('\u{FFFD}');
        } else if ('\u{1}'..='\u{1f}').contains(&c)
            || c == '\u{7f}'
            || (c.is_ascii_digit() && (i == 0 || (i == 1 && chars[0] == '-')))
        {
            // Controls and leading digits both escape as a code
            // point (`\1f `, `\31 `).
            out.push_str(&format!("\\{:x} ", c as u32));
        } else if c == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80 {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

/// `camelCase` → `kebab-case` (JS keyframe / style property names
/// arrive camelCased; the CSS side wants kebab-case).
fn camel_to_kebab(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `kebab-case` → `camelCase` (for `getComputedStyle` aliases).
fn kebab_to_camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for c in name.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The host document for a binding call, or a `TypeError`-style
/// internal error when no document is attached yet.
pub(crate) fn host_of(
    state: &Rc<RefCell<BindingState>>,
) -> Result<Rc<RefCell<Box<dyn DomHost>>>, String> {
    state
        .borrow()
        .host
        .clone()
        .ok_or_else(|| "no document attached to this tab".to_string())
}

/// Read one element's layout metrics, or `None` for a stale key,
/// a missing host, or an element with no box (`display: none`).
/// (Record 102: shared by the layout-metrics getters.)
fn metrics_for<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
) -> rquickjs::Result<Option<BoxMetrics>> {
    let Some(key) = dom_key_of_this_opt(ctx, bindings, this)? else {
        return Ok(None);
    };
    let Ok(host) = host_of(bindings) else {
        return Ok(None);
    };
    Ok(host.borrow_mut().box_metrics(key))
}

/// Set one scroll axis on `this` (record 102): clamp to the
/// scrollable range, ignore non-finite values, route `<html>` /
/// `<body>` to the viewport. A stale key or an element with no
/// box is a silent no-op.
fn set_scroll_axis<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
    value: f64,
    is_top: bool,
) -> rquickjs::Result<()> {
    if !value.is_finite() {
        return Ok(());
    }
    let key = dom_key_of_this(ctx, bindings, this)?;
    let host = host_of(bindings).map_err(|e| throw_type_error(ctx, &e))?;
    let mut host = host.borrow_mut();
    let Some(m) = host.box_metrics(key) else {
        return Ok(());
    };
    let (scroll_size, client_size) = if is_top {
        (m.scroll_height, m.client_height)
    } else {
        (m.scroll_width, m.client_width)
    };
    let v = value.clamp(0.0, (scroll_size - client_size).max(0.0));
    let is_root = host.document_element() == Some(key) || host.body() == Some(key);
    if is_root {
        // The other axis reads from the document element (the
        // viewport scroll), not from `<body>`'s own box.
        let other = host
            .document_element()
            .and_then(|d| host.box_metrics(d))
            .map(|dm| {
                if is_top {
                    dm.scroll_left
                } else {
                    dm.scroll_top
                }
            })
            .unwrap_or(if is_top { m.scroll_left } else { m.scroll_top });
        let (x, y) = if is_top { (other, v) } else { (v, other) };
        host.request_viewport_scroll(x, y);
    } else {
        let (x, y) = if is_top {
            (m.scroll_left, v)
        } else {
            (v, m.scroll_top)
        };
        host.set_scroll_offset(key, x, y);
    }
    Ok(())
}

/// One `scrollTo` / `scrollBy` argument list, as `(left, top)`:
/// either two numbers, or an options object with `left` / `top`
/// (`behavior` is accepted and treated as instant — no smooth
/// scrolling yet). Missing / non-finite components are `None`
/// (keep the current offset).
fn parse_scroll_args<'js>(
    ctx: &Ctx<'js>,
    arg0: &Value<'js>,
    arg1: Option<&Value<'js>>,
) -> (Option<f64>, Option<f64>) {
    let num = |v: &Value<'js>| -> Option<f64> {
        if v.is_null() || v.is_undefined() {
            return None;
        }
        f64::from_js(ctx, v.clone()).ok().filter(|n| n.is_finite())
    };
    if let Some(obj) = arg0.as_object() {
        let left = obj.get::<_, Value<'js>>("left").ok().and_then(|v| num(&v));
        let top = obj.get::<_, Value<'js>>("top").ok().and_then(|v| num(&v));
        (left, top)
    } else {
        (num(arg0), arg1.and_then(num))
    }
}

/// One axis mode for `scrollIntoView`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollIntoViewMode {
    Start,
    End,
    Center,
    Nearest,
}

impl ScrollIntoViewMode {
    fn parse(s: &str) -> Self {
        match s {
            "end" => Self::End,
            "center" => Self::Center,
            "nearest" => Self::Nearest,
            _ => Self::Start,
        }
    }
}

/// Parse `scrollIntoView`'s options argument: `(block, inline)`,
/// defaulting to `("start", "nearest")`.
fn parse_scroll_into_view_options<'js>(
    ctx: &Ctx<'js>,
    options: Option<&Value<'js>>,
) -> (ScrollIntoViewMode, ScrollIntoViewMode) {
    let Some(obj) = options.and_then(|v| v.as_object()) else {
        return (ScrollIntoViewMode::Start, ScrollIntoViewMode::Nearest);
    };
    let read = |name: &str, default: ScrollIntoViewMode| {
        obj.get::<_, Value<'js>>(name)
            .ok()
            .and_then(|v| {
                if v.is_null() || v.is_undefined() {
                    return None;
                }
                String::from_js(ctx, v).ok()
            })
            .map(|s| ScrollIntoViewMode::parse(&s))
            .unwrap_or(default)
    };
    (
        read("block", ScrollIntoViewMode::Start),
        read("inline", ScrollIntoViewMode::Nearest),
    )
}

/// One axis of `scrollIntoView`: the new scroll offset for a
/// container whose visible window is `[cur, cur + client]`, given
/// the element's layout start `rel` and size `size` in the same
/// (padding-origin) coordinates, clamped to `[0, max]`.
fn scroll_into_view_axis(
    rel: f64,
    size: f64,
    cur: f64,
    client: f64,
    max: f64,
    mode: ScrollIntoViewMode,
) -> f64 {
    let target = match mode {
        ScrollIntoViewMode::Start => rel,
        ScrollIntoViewMode::End => rel + size - client,
        ScrollIntoViewMode::Center => rel + size / 2.0 - client / 2.0,
        ScrollIntoViewMode::Nearest => {
            if rel < cur {
                rel
            } else if rel + size > cur + client {
                rel + size - client
            } else {
                cur
            }
        }
    };
    target.clamp(0.0, max.max(0.0))
}

/// Whether `key` is a block-level box (record 102, `innerText`):
/// the computed `display` when the host knows it, else a tag
/// fallback for hosts without styles.
fn is_block_display(host: &mut dyn DomHost, key: DomKey, tag: &str) -> bool {
    if let Some(display) = host.computed_style(key, "display") {
        return matches!(
            display.as_str(),
            "block"
                | "list-item"
                | "table"
                | "table-row"
                | "table-cell"
                | "table-caption"
                | "flex"
                | "grid"
                | "table-header-group"
                | "table-footer-group"
                | "table-row-group"
        );
    }
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "div"
            | "dl"
            | "dt"
            | "dd"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "table"
            | "td"
            | "th"
            | "tr"
            | "ul"
    )
}

/// One node of an `innerText` walk: text data with whitespace
/// collapsed (except inside `<pre>`), a newline at each block
/// boundary and `<br>`, skipping `display: none` subtrees and
/// `script` / `style` / `noscript` / `template` / `head`
/// contents. Trailing spaces before a newline are trimmed, so
/// each rendered line is clean; `<pre>` interior spacing
/// survives (only whole-result blank lines collapse).
fn inner_text_walk(host: &mut dyn DomHost, key: DomKey, in_pre: bool, out: &mut String) {
    let Some(node_type) = host.node_type(key) else {
        return;
    };
    match node_type {
        3 | 4 => {
            if let Some(data) = host.character_data(key) {
                if in_pre {
                    out.push_str(&data);
                } else {
                    let mut prev_space =
                        out.is_empty() || out.ends_with(' ') || out.ends_with('\n');
                    for ch in data.chars() {
                        if ch.is_whitespace() {
                            if !prev_space {
                                out.push(' ');
                                prev_space = true;
                            }
                        } else {
                            out.push(ch);
                            prev_space = false;
                        }
                    }
                }
            }
        }
        1 => {
            let tag = host.tag_name(key).unwrap_or_default();
            let tag = tag.as_str();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "template" | "head" | "title" | "meta" | "link"
            ) {
                return;
            }
            if host
                .computed_style(key, "display")
                .map(|d| d.eq_ignore_ascii_case("none"))
                .unwrap_or(false)
            {
                return;
            }
            if tag == "br" {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
                return;
            }
            let is_block = is_block_display(host, key, tag);
            let pre = in_pre
                || tag == "pre"
                || host
                    .computed_style(key, "white-space")
                    .map(|w| {
                        w.eq_ignore_ascii_case("pre") || w.to_ascii_lowercase().starts_with("pre-")
                    })
                    .unwrap_or(false);
            // Record 116: a `<select>` shows only its selected
            // option — `innerText` is the text of the selected
            // option, not every option concatenated. Walk only
            // that option (through the same walk, so its text
            // collapses exactly like any other text); no
            // selection (`None` / out of range) yields nothing.
            // The host already knows the selection: the default
            // is the last `selected` option, else the first.
            if tag == "select" {
                if let Some(index) = host.form_selected_index(key)
                    && index >= 0
                    && let Some(option) = host.form_options(key).get(index as usize)
                {
                    inner_text_walk(host, *option, pre, out);
                }
                return;
            }
            if is_block && !out.is_empty() && !out.ends_with('\n') {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
            for child in host.children(key) {
                inner_text_walk(host, child, pre, out);
            }
            if is_block && !out.is_empty() && !out.ends_with('\n') {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
        }
        _ => {}
    }
}

/// `innerText` (record 102): the rendered text of `key` — see
/// [`inner_text_walk`]. Blank lines collapse to one; the result
/// has no leading/trailing whitespace. A `<select>` reads the
/// text of its selected option only (record 116), not every
/// option concatenated.
fn inner_text_of(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> String {
    let mut host = host.borrow_mut();
    inner_text_of_host(&mut **host, key)
}

/// `innerText` over a bare host (tok-js op 1092 shares this
/// exact computation with the QuickJS getter).
pub(crate) fn inner_text_of_host(host: &mut dyn DomHost, key: DomKey) -> String {
    let mut out = String::new();
    inner_text_walk(host, key, false, &mut out);
    let mut result = String::new();
    let mut prev_nl = true;
    for ch in out.chars() {
        if ch == '\n' {
            if !prev_nl {
                result.push('\n');
            }
            prev_nl = true;
        } else {
            result.push(ch);
            prev_nl = false;
        }
    }
    while result.ends_with('\n') || result.ends_with(' ') {
        result.pop();
    }
    result
}

/// Wrap `key` in its JS wrapper object, creating and caching it on
/// first access (`document.body === document.body`). Returns `Err`
/// when the key is stale or no document is attached.
pub fn wrap_node<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
) -> rquickjs::Result<Object<'js>> {
    // Cached wrapper? (Record 180: cache first — YouTube's
    // bundle walks childNodes millions of times, and every
    // wrap paid a host validate (mutex + arena lookup) before
    // the cache check. A cached key is generational: if the
    // slot were reused the key would differ and miss here, so
    // skipping validate on a hit cannot alias a new node.)
    let cached_id = state.borrow().wrapper_ids.get(&key).copied();
    if let Some(id) = cached_id {
        let wrappers = registry_map(ctx, "wrappers")?;
        let existing = wrapper_get(ctx, &wrappers, id)?;
        if let Some(obj) = existing.as_object() {
            return Ok(obj.clone());
        }
        // The JS entry died without the Rust map knowing (it cannot
        // — nothing deletes wrappers except navigation, which drops
        // the whole state); fall through and recreate it.
    }
    let host =
        host_of(state).map_err(|e| rquickjs::Error::new_from_js_message("DomKey", "Object", e))?;
    if !host.borrow().validate(key) {
        return Err(rquickjs::Error::new_from_js_message(
            "DomKey",
            "Object",
            "stale DomKey",
        ));
    }
    let node_type = host.borrow().node_type(key).unwrap_or(0);
    let proto_name = match node_type {
        9 => "htmlDocument",
        // WHATWG fix round 3: a <template>'s `content` fragment
        // (DOM nodeType 11) gets the fragment prototype, not the
        // document one — it has `children` / `querySelector` but
        // no `documentElement` / `body` / `title`.
        11 if host.borrow().is_shadow_root(key) => "shadowRoot",
        11 => "fragment",
        // `<img>` elements get the image prototype (HTMLImageElement:
        // `src` / `complete` / `naturalWidth` / `naturalHeight`);
        // `<canvas>` elements get the canvas prototype
        // (HTMLCanvasElement: `width` / `height` / `getContext` /
        // `toDataURL`); `<video>` / `<audio>` get the media
        // prototypes (HTMLMediaElement + video/audio extras);
        // every other element gets the plain element prototype.
        1 => {
            let tag = host.borrow().tag_name(key).unwrap_or_default();
            let key_name = element_proto_key(&tag);
            if key_name == "element" {
                // Unknown tag: HTML-namespace elements are
                // HTMLElements, other namespaces plain Elements
                // (round R3; "" is the host's HTML convention).
                match host.borrow().namespace_uri(key) {
                    Some(ref ns) if !ns.is_empty() && ns != "http://www.w3.org/1999/xhtml" => {
                        "element"
                    }
                    _ => "htmlElement",
                }
            } else {
                key_name
            }
        }
        3 => "text",
        // Comment nodes are CharacterData (round R3: distinct
        // Comment.prototype inheriting CharacterData, whose
        // `data` accessor reads/writes the comment — React's
        // flight loader flips `<!--$?-->` markers that way).
        8 => "comment",
        _ => "node",
    };
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get(proto_name)?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let id = {
        let mut s = state.borrow_mut();
        let id = s.next_wrapper_id;
        s.next_wrapper_id += 1;
        s.wrapper_keys.insert(id, key);
        s.wrapper_ids.insert(key, id);
        id
    };
    let sym = Symbol::new_global(ctx.clone(), DOMKEY_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let wrappers = registry_map(ctx, "wrappers")?;
    wrapper_set(ctx, &wrappers, id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// Evict a wrapper from the identity cache (stale key discovered on
/// access). The Rust maps drop the id; the JS Map entry is deleted
/// too, so a later access recreates a fresh wrapper if the slot is
/// ever reused by a different node.
pub fn evict_wrapper(ctx: &Ctx<'_>, state: &Rc<RefCell<BindingState>>, key: DomKey) {
    // The first borrow must end before the second begins: a
    // `borrow_mut()` in an `if let` scrutinee lives for the whole
    // statement, so taking both maps in one borrow panics.
    let id = state.borrow_mut().wrapper_ids.remove(&key);
    if let Some(id) = id {
        state.borrow_mut().wrapper_keys.remove(&id);
        if let Ok(wrappers) = registry_map(ctx, "wrappers") {
            wrapper_delete(ctx, &wrappers, id);
        }
    }
}

/// The `document` wrapper, creating it on first access.
pub fn document_wrapper<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<Object<'js>> {
    let host =
        host_of(state).map_err(|e| rquickjs::Error::new_from_js_message("DomKey", "Object", e))?;
    let Some(root) = host.borrow().document_node() else {
        return Err(rquickjs::Error::new_from_js_message(
            "DomKey",
            "Object",
            "host has no document node",
        ));
    };
    wrap_node(ctx, state, root)
}

/// Wrap an `Option<DomKey>` as a JS value (`null` for `None`).
fn wrap_or_null<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: Option<DomKey>,
) -> rquickjs::Result<Value<'js>> {
    match key {
        Some(k) => wrap_node(ctx, state, k).map(Value::from),
        None => Ok(js_null(ctx)),
    }
}

/// The `DomKey` a JS value wraps, if it is one of our node
/// wrappers (the identity symbol `wrap_node` stamps), with
/// the symbol already minted — the named-access sync checks
/// every installed name per mutation, and minting a global
/// symbol per check was its hot spot on the WPT
/// interpolation harness.
fn wrapper_key_with_symbol<'js>(
    state: &Rc<RefCell<BindingState>>,
    value: &Value<'js>,
    sym: &Symbol<'js>,
) -> Option<DomKey> {
    let obj = value.as_object()?;
    let id: f64 = obj.get(sym.as_atom()).ok()?;
    state.borrow().wrapper_keys.get(&(id as u64)).copied()
}

/// Sync window named access (record 176, HTML "named access
/// on the `Window` object"): an element's `id` (and `name` on
/// embed/form/frame/iframe/img/object) is reachable as a
/// global — `removeMe.style…`, `getComputedStyle(test1)` —
/// with no `getElementById`. QuickJS gives no named-properties
/// object in the global's prototype chain to hang this on, so
/// the sync materialises the names as own global properties
/// before each task/eval and removes them when the element
/// goes away. Own properties shadow named ones in the spec's
/// lookup order, so a name the page (or the bindings) already
/// defined is never overwritten, and a page assignment over an
/// installed name shadows it permanently for this realm.
/// A name matching several elements installs an array of the
/// wrappers (the spec's live `HTMLCollection` is not modelled
/// here). An unchanged document revision skips the sync.
pub fn sync_named_properties(ctx: &Ctx<'_>, state: &Rc<RefCell<BindingState>>) {
    let Some(host) = state.borrow().host.clone() else {
        return;
    };
    let known = state.borrow().named_revision;
    let (revision, pairs) = host.borrow().named_elements(known);
    if state.borrow().named_revision == Some(revision) {
        return;
    }
    // Group by name, preserving first-seen order.
    let mut grouped: Vec<(String, Vec<DomKey>)> = Vec::new();
    let mut group_index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (name, key) in pairs {
        match group_index.get(&name) {
            Some(&i) => {
                if !grouped[i].1.contains(&key) {
                    grouped[i].1.push(key);
                }
            }
            None => {
                group_index.insert(name.clone(), grouped.len());
                grouped.push((name, vec![key]));
            }
        }
    }
    let globals = ctx.globals();
    let sym = Symbol::new_global(ctx.clone(), DOMKEY_SYMBOL).ok();
    let previously = std::mem::take(&mut state.borrow_mut().named_installed);
    let previous_by_name: std::collections::HashMap<&str, Option<DomKey>> =
        previously.iter().map(|(n, k)| (n.as_str(), *k)).collect();
    let mut installed: Vec<(String, Option<DomKey>)> = Vec::new();
    // Names that vanished (or whose element changed) come off
    // the global — unless the page shadowed them meanwhile.
    for (name, key) in &previously {
        let still = group_index.contains_key(name);
        if still {
            continue;
        }
        if let Some(k) = key
            && let Ok(current) = globals.get::<_, Value>(name.as_str())
            && sym
                .as_ref()
                .and_then(|s| wrapper_key_with_symbol(state, &current, s))
                != Some(*k)
        {
            // The page assigned its own value over ours.
            state.borrow_mut().named_shadowed.push(name.clone());
            continue;
        }
        let _ = globals.remove(name.as_str());
    }
    for (name, keys) in &grouped {
        if state.borrow().named_shadowed.contains(name) {
            continue;
        }
        let was_installed = previous_by_name.get(name.as_str()).map(|k| (name, k));
        if was_installed.is_none() && globals.contains_key(name.as_str()).unwrap_or(false) {
            // An own (or inherited) property already answers to
            // this name — it shadows the named property.
            continue;
        }
        if let Some((_, Some(old_key))) = was_installed
            && let Ok(current) = globals.get::<_, Value>(name.as_str())
            && sym
                .as_ref()
                .and_then(|s| wrapper_key_with_symbol(state, &current, s))
                != Some(*old_key)
        {
            state.borrow_mut().named_shadowed.push(name.clone());
            continue;
        }
        // Unchanged single match: the global already holds
        // this element's wrapper — re-wrapping and re-setting
        // every named element on every mutation made the sync
        // the slowest thing on the page.
        if let Some((_, Some(old_key))) = was_installed
            && keys.len() == 1
            && *old_key == keys[0]
        {
            installed.push((name.clone(), Some(keys[0])));
            continue;
        }
        if keys.len() == 1 {
            if let Ok(wrapper) = wrap_node(ctx, state, keys[0]) {
                let _ = globals.set(name.as_str(), wrapper);
                installed.push((name.clone(), Some(keys[0])));
            }
        } else {
            let arr = rquickjs::Array::new(ctx.clone());
            if let Ok(arr) = arr {
                for (i, &key) in keys.iter().enumerate() {
                    if let Ok(wrapper) = wrap_node(ctx, state, key) {
                        let _ = arr.set(i, wrapper);
                    }
                }
                let _ = globals.set(name.as_str(), arr);
                installed.push((name.clone(), None));
            }
        }
    }
    let mut s = state.borrow_mut();
    s.named_installed = installed;
    s.named_revision = Some(revision);
}

/// Per-tag element interfaces (record 177): tag -> constructor
/// name. Each gets its own prototype object chained to
/// Element.prototype, so `instanceof HTMLButtonElement` is
/// true only for `<button>` — github.com modules threw
/// `HTMLButtonElement is not defined` before these existed.
/// Tags with dedicated method installs (img/canvas/video/
/// audio/slot) keep their existing prototypes; their
/// constructors are added in `install_dom_constructors`.
const TAG_ELEMENT_INTERFACES: &[(&str, &str)] = &[
    ("a", "HTMLAnchorElement"),
    ("area", "HTMLAreaElement"),
    ("base", "HTMLBaseElement"),
    ("blockquote", "HTMLQuoteElement"),
    ("body", "HTMLBodyElement"),
    ("br", "HTMLBRElement"),
    ("button", "HTMLButtonElement"),
    ("data", "HTMLDataElement"),
    ("datalist", "HTMLDataListElement"),
    ("details", "HTMLDetailsElement"),
    ("dialog", "HTMLDialogElement"),
    ("div", "HTMLDivElement"),
    ("dl", "HTMLDListElement"),
    ("embed", "HTMLEmbedElement"),
    ("fieldset", "HTMLFieldSetElement"),
    ("form", "HTMLFormElement"),
    ("h1", "HTMLHeadingElement"),
    ("h2", "HTMLHeadingElement"),
    ("h3", "HTMLHeadingElement"),
    ("h4", "HTMLHeadingElement"),
    ("h5", "HTMLHeadingElement"),
    ("h6", "HTMLHeadingElement"),
    ("head", "HTMLHeadElement"),
    ("hr", "HTMLHRElement"),
    ("html", "HTMLHtmlElement"),
    ("iframe", "HTMLIFrameElement"),
    ("input", "HTMLInputElement"),
    ("label", "HTMLLabelElement"),
    ("legend", "HTMLLegendElement"),
    ("li", "HTMLLIElement"),
    ("link", "HTMLLinkElement"),
    ("map", "HTMLMapElement"),
    ("menu", "HTMLMenuElement"),
    ("meta", "HTMLMetaElement"),
    ("meter", "HTMLMeterElement"),
    ("object", "HTMLObjectElement"),
    ("ol", "HTMLOListElement"),
    ("optgroup", "HTMLOptGroupElement"),
    ("option", "HTMLOptionElement"),
    ("output", "HTMLOutputElement"),
    ("p", "HTMLParagraphElement"),
    ("picture", "HTMLPictureElement"),
    ("pre", "HTMLPreElement"),
    ("progress", "HTMLProgressElement"),
    ("q", "HTMLQuoteElement"),
    ("script", "HTMLScriptElement"),
    ("select", "HTMLSelectElement"),
    ("source", "HTMLSourceElement"),
    ("span", "HTMLSpanElement"),
    ("style", "HTMLStyleElement"),
    ("table", "HTMLTableElement"),
    ("tbody", "HTMLTableSectionElement"),
    ("td", "HTMLTableCellElement"),
    ("template", "HTMLTemplateElement"),
    ("textarea", "HTMLTextAreaElement"),
    ("tfoot", "HTMLTableSectionElement"),
    ("th", "HTMLTableCellElement"),
    ("thead", "HTMLTableSectionElement"),
    ("time", "HTMLTimeElement"),
    ("title", "HTMLTitleElement"),
    ("tr", "HTMLTableRowElement"),
    ("track", "HTMLTrackElement"),
    ("ul", "HTMLUListElement"),
];

/// The prototype-registry key for an element tag (record 177).
fn element_proto_key(tag: &str) -> &'static str {
    match tag {
        "img" => "imageElement",
        "canvas" => "canvasElement",
        "video" => "videoElement",
        "audio" => "audioElement",
        "slot" => "slotElement",
        _ => TAG_ELEMENT_INTERFACES
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, name)| *name)
            .unwrap_or("element"),
    }
}

/// Install the prototype objects into the registry. Requires
/// `EventTarget.prototype` (installed by `events::install_events`).
pub fn install_prototypes<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    let event_target: Object = protos
        .get("eventTarget")
        .map_err(|e| format!("EventTarget prototype missing: {e}"))?;

    // --- Node.prototype (proto: EventTarget.prototype) ---
    let node = Object::new_proto(ctx.clone(), Some(&event_target))
        .map_err(|e| format!("Node prototype: {e}"))?;
    install_node_methods(ctx, bindings, &node)?;
    protos
        .set("node", node.clone())
        .map_err(|e| format!("prototypes node: {e}"))?;

    // --- Element.prototype (proto: Node.prototype) ---
    let element = Object::new_proto(ctx.clone(), Some(&node))
        .map_err(|e| format!("Element prototype: {e}"))?;
    install_element_methods(ctx, bindings, &element)?;
    // `on*` handler properties (record 129): assigning e.g.
    // `el.onclick = fn` registers a listener, so the handler
    // fires on `dispatchEvent` — without this the assignment was
    // a dead expando and click activation never saw the
    // handler's `preventDefault` / type morph.
    for name in GLOBAL_EVENT_HANDLER_NAMES {
        install_element_event_handler_property(ctx, bindings, &element, name)
            .map_err(|e| format!("install element.on{name}: {e}"))?;
    }
    protos
        .set("element", element.clone())
        .map_err(|e| format!("prototypes element: {e}"))?;

    // --- HTMLElement.prototype (proto: Element.prototype) ---
    // Round R3: a distinct prototype (was Element.prototype
    // itself, so SVG elements were HTMLElements). Tag
    // prototypes and unknown HTML-namespace elements chain
    // here; the custom-elements shim adopts it via
    // `HTMLElement.prototype`.
    let html_element = Object::new_proto(ctx.clone(), Some(&element))
        .map_err(|e| format!("HTMLElement prototype: {e}"))?;
    protos
        .set("htmlElement", html_element.clone())
        .map_err(|e| format!("prototypes htmlElement: {e}"))?;

    // --- HTMLImageElement.prototype (proto: HTMLElement.prototype) ---
    // Only `<img>` wrappers chain here (see `wrap_node`); the
    // methods read the tag so a non-`img` can never reach them.
    let image = Object::new_proto(ctx.clone(), Some(&html_element))
        .map_err(|e| format!("HTMLImageElement prototype: {e}"))?;
    install_image_methods(ctx, bindings, &image)?;
    protos
        .set("imageElement", image)
        .map_err(|e| format!("prototypes imageElement: {e}"))?;
    // --- HTMLCanvasElement.prototype (proto: HTMLElement.prototype) ---
    // Only `<canvas>` wrappers chain here (see `wrap_node`); the
    // methods read the tag so a non-`canvas` can never reach them.
    let canvas = Object::new_proto(ctx.clone(), Some(&html_element))
        .map_err(|e| format!("HTMLCanvasElement prototype: {e}"))?;
    install_canvas_methods(ctx, bindings, &canvas)?;
    protos
        .set("canvasElement", canvas)
        .map_err(|e| format!("prototypes canvasElement: {e}"))?;
    install_image_constructor(ctx, bindings).map_err(|e| format!("install Image: {e}"))?;

    // --- HTMLMediaElement.prototype (proto: HTMLElement.prototype) ---
    // Only `<video>` / `<audio>` wrappers chain here (via the
    // video/audio prototypes below); the methods read the state
    // map, so a non-media element can never reach them.
    let media_proto = Object::new_proto(ctx.clone(), Some(&html_element))
        .map_err(|e| format!("HTMLMediaElement prototype: {e}"))?;
    media::install_media_methods(ctx, bindings, &media_proto)?;
    protos
        .set("mediaElement", media_proto.clone())
        .map_err(|e| format!("prototypes mediaElement: {e}"))?;
    // --- HTMLVideoElement.prototype (proto: media) ---
    let video = Object::new_proto(ctx.clone(), Some(&media_proto))
        .map_err(|e| format!("HTMLVideoElement prototype: {e}"))?;
    media::install_video_methods(ctx, bindings, &video)?;
    protos
        .set("videoElement", video)
        .map_err(|e| format!("prototypes videoElement: {e}"))?;
    // --- HTMLAudioElement.prototype (proto: media) ---
    let audio = Object::new_proto(ctx.clone(), Some(&media_proto))
        .map_err(|e| format!("HTMLAudioElement prototype: {e}"))?;
    media::install_audio_methods(ctx, bindings, &audio)?;
    protos
        .set("audioElement", audio)
        .map_err(|e| format!("prototypes audioElement: {e}"))?;

    // --- HTMLSlotElement.prototype (proto: HTMLElement.prototype) ---
    // Record 160: only `<slot>` wrappers chain here.
    let slot = Object::new_proto(ctx.clone(), Some(&html_element))
        .map_err(|e| format!("HTMLSlotElement prototype: {e}"))?;
    install_slot_methods(ctx, bindings, &slot)?;
    protos
        .set("slotElement", slot)
        .map_err(|e| format!("prototypes slotElement: {e}"))?;

    // --- Per-tag element prototypes (record 177) ---
    // Plain child objects of HTMLElement.prototype, one per
    // interface in TAG_ELEMENT_INTERFACES; wrappers chain
    // here via `element_proto_key`, constructors are
    // installed in `install_dom_constructors`.
    for (_, name) in TAG_ELEMENT_INTERFACES {
        if protos.get::<_, Object>(*name).is_ok() {
            continue;
        }
        let proto = Object::new_proto(ctx.clone(), Some(&html_element))
            .map_err(|e| format!("{name} prototype: {e}"))?;
        protos
            .set(*name, proto)
            .map_err(|e| format!("prototypes {name}: {e}"))?;
    }

    // --- CharacterData.prototype (proto: Node.prototype) ---
    // Round R3 + record 180 (YouTube): the `CharacterData`
    // global did not exist at all, so webcomponents-all threw
    // "CharacterData is not defined" and the app shell never
    // upgraded past its skeleton. Text/Comment inherit this
    // intermediate (the `data` accessor lives here), so
    // `text instanceof CharacterData` / `instanceof Node` hold.
    let character_data = Object::new_proto(ctx.clone(), Some(&node))
        .map_err(|e| format!("CharacterData prototype: {e}"))?;
    install_text_methods(ctx, bindings, &character_data)?;
    protos
        .set("characterData", character_data.clone())
        .map_err(|e| format!("prototypes characterData: {e}"))?;

    // --- Text.prototype / Comment.prototype ---
    let text = Object::new_proto(ctx.clone(), Some(&character_data))
        .map_err(|e| format!("Text prototype: {e}"))?;
    protos
        .set("text", text)
        .map_err(|e| format!("prototypes text: {e}"))?;
    let comment = Object::new_proto(ctx.clone(), Some(&character_data))
        .map_err(|e| format!("Comment prototype: {e}"))?;
    protos
        .set("comment", comment)
        .map_err(|e| format!("prototypes comment: {e}"))?;

    // --- Attr.prototype (proto: Node.prototype) (record 129) ---
    // `document.createAttribute` returns a plain object chained
    // here, so `attribute instanceof Node` and
    // `Attr.prototype instanceof Node` hold. Attrs are NOT host
    // nodes — they carry no DomKey — so tree surgery rejects
    // them (see `is_attr_value`).
    let attr =
        Object::new_proto(ctx.clone(), Some(&node)).map_err(|e| format!("Attr prototype: {e}"))?;
    protos
        .set("attr", attr)
        .map_err(|e| format!("prototypes attr: {e}"))?;

    // --- Document.prototype (proto: Node.prototype) ---
    let document = Object::new_proto(ctx.clone(), Some(&node))
        .map_err(|e| format!("Document prototype: {e}"))?;
    install_document_methods(ctx, bindings, &document)?;
    for name in GLOBAL_EVENT_HANDLER_NAMES {
        install_element_event_handler_property(ctx, bindings, &document, name)
            .map_err(|e| format!("install document.on{name}: {e}"))?;
    }
    protos
        .set("document", document.clone())
        .map_err(|e| format!("prototypes document: {e}"))?;

    // --- HTMLDocument.prototype (proto: Document.prototype) ---
    // Round R3: the host document wrapper chains here, so
    // `document instanceof HTMLDocument` holds; xml_family.js
    // adopts this constructor instead of minting its own.
    let html_document = Object::new_proto(ctx.clone(), Some(&document))
        .map_err(|e| format!("HTMLDocument prototype: {e}"))?;
    protos
        .set("htmlDocument", html_document)
        .map_err(|e| format!("prototypes htmlDocument: {e}"))?;

    // --- DocumentFragment.prototype (proto: Node.prototype) ---
    // WHATWG fix round 3: a <template>'s `content` fragment.
    // ParentNode methods only (`children`, `querySelector` /
    // `querySelectorAll`) — no document or element extras.
    let fragment = Object::new_proto(ctx.clone(), Some(&node))
        .map_err(|e| format!("DocumentFragment prototype: {e}"))?;
    install_fragment_methods(ctx, bindings, &fragment)?;
    protos
        .set("fragment", fragment.clone())
        .map_err(|e| format!("prototypes fragment: {e}"))?;

    // --- ShadowRoot.prototype (proto: DocumentFragment) ---
    // Record 160: host / mode / innerHTML / getElementById; the
    // ParentNode surface inherits from the fragment prototype.
    let shadow_root = Object::new_proto(ctx.clone(), Some(&fragment))
        .map_err(|e| format!("ShadowRoot prototype: {e}"))?;
    install_shadow_root_methods(ctx, bindings, &shadow_root)?;
    protos
        .set("shadowRoot", shadow_root)
        .map_err(|e| format!("prototypes shadowRoot: {e}"))?;

    // --- Range.prototype (plain object: Range is not an
    // EventTarget) ---
    let range_proto = Object::new(ctx.clone()).map_err(|e| format!("Range prototype: {e}"))?;
    range::install_range_methods(ctx, bindings, &range_proto)?;
    protos
        .set("range", range_proto)
        .map_err(|e| format!("prototypes range: {e}"))?;

    // --- Selection.prototype (plain object, same) ---
    let selection_proto =
        Object::new(ctx.clone()).map_err(|e| format!("Selection prototype: {e}"))?;
    range::install_selection_methods(ctx, bindings, &selection_proto)?;
    protos
        .set("selection", selection_proto)
        .map_err(|e| format!("prototypes selection: {e}"))?;

    // --- DOMTokenList.prototype (classList) ---
    let token_list = Object::new(ctx.clone()).map_err(|e| format!("DOMTokenList proto: {e}"))?;
    install_token_list_methods(ctx, bindings, &token_list)?;
    protos
        .set("domTokenList", token_list)
        .map_err(|e| format!("prototypes domTokenList: {e}"))?;

    // --- CSSStyleDeclaration.prototype (style) ---
    let style = Object::new(ctx.clone()).map_err(|e| format!("CSSStyleDeclaration proto: {e}"))?;
    install_style_methods(ctx, bindings, &style)?;
    protos
        .set("styleDeclaration", style)
        .map_err(|e| format!("prototypes styleDeclaration: {e}"))?;
    Ok(())
}

/// Install the DOM constructor globals (`Node`, `Element`,
/// `HTMLElement`, `Text`, `Comment`, `Document`, `NodeList`)
/// on `globalThis` (which is `window`). Compat round 1: no DOM
/// constructor existed at all, so Apple's analytics threw
/// `NodeList is not defined` and its modules threw
/// `HTMLElement is not defined` — the pages could not even
/// name the types they check against.
///
/// Each constructor is a plain function whose `.prototype` is
/// the installed prototype object from the registry, so
/// `instanceof` reads the real wrapper chains:
/// `document.body instanceof HTMLElement` / `Element` /
/// `Node` are all true, a text node is an `instanceof Text`,
/// `document instanceof Document` is true. Calling one as a
/// constructor throws `TypeError: Illegal constructor` per
/// WebIDL (the function body throws; `class X extends
/// HTMLElement {}` itself still evaluates — only
/// instantiation throws, as in a browser without a
/// custom-elements definition).
///
/// Round R3: `HTMLElement.prototype` is a distinct object
/// inheriting Element (SVG elements are not HTMLElements),
/// CharacterData/HTMLDocument intermediates exist, and the
/// shared `dom_core_family.js` replaces the bare `NodeList`
/// class below with the real illegal constructor + live
/// collections in both engines.
pub fn install_dom_constructors<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    let globals = ctx.globals();
    // Pure-JS install (no Rust closure capturing a JS value):
    // a Rust `Function::new` closure holding a prototype
    // object is a GC-invisible root — the captured object
    // survives to `JS_FreeRuntime` and aborts the process
    // (same hazard as `install_entries_iterator` documents).
    let make: Function = ctx
        .eval(
            "(proto, name) => { const ctor = function() { throw new TypeError('Illegal constructor'); }; Object.defineProperty(ctor, 'name', { value: name }); ctor.prototype = proto; return ctor; }",
        )
        .map_err(|e| format!("dom constructors factory: {e}"))?;
    for (proto_name, global_name) in [
        ("node", "Node"),
        ("element", "Element"),
        ("htmlElement", "HTMLElement"),
        ("characterData", "CharacterData"),
        ("attr", "Attr"),
        ("document", "Document"),
        ("htmlDocument", "HTMLDocument"),
        ("fragment", "DocumentFragment"),
        ("shadowRoot", "ShadowRoot"),
        ("slotElement", "HTMLSlotElement"),
        ("imageElement", "HTMLImageElement"),
        ("canvasElement", "HTMLCanvasElement"),
        ("mediaElement", "HTMLMediaElement"),
        ("videoElement", "HTMLVideoElement"),
        ("audioElement", "HTMLAudioElement"),
        ("range", "Range"),
        ("selection", "Selection"),
    ] {
        let proto: Object = protos
            .get(proto_name)
            .map_err(|e| format!("prototype {proto_name}: {e}"))?;
        let ctor: Object = make
            .call((proto, global_name))
            .map_err(|e| format!("constructor {global_name}: {e}"))?;
        globals
            .set(global_name, ctor)
            .map_err(|e| format!("install {global_name}: {e}"))?;
    }
    // Per-tag element constructors (record 177).
    for (_, name) in TAG_ELEMENT_INTERFACES {
        if globals.get::<_, Object>(*name).is_ok() {
            continue;
        }
        let proto: Object = protos
            .get(*name)
            .map_err(|e| format!("prototype {name}: {e}"))?;
        let ctor: Object = make
            .call((proto, *name))
            .map_err(|e| format!("constructor {name}: {e}"))?;
        globals
            .set(*name, ctor)
            .map_err(|e| format!("install {name}: {e}"))?;
    }
    // `Text` / `Comment` are real constructors (record 129):
    // `new Text(data)` / `new Comment(data)` create a detached
    // character-data node via the host and return its wrapper
    // (the fresh `this` is discarded — the wrapper is the node
    // object, so `instanceof` still works). Only the bindings
    // `Rc` is captured — no JS value, so no GC-invisible root.
    // Called without `new`, they throw like `EventTarget`.
    for (global_name, is_comment) in [("Text", false), ("Comment", true)] {
        let b = Rc::clone(bindings);
        let ctor = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Value<'js>>,
                  data: Opt<Coerced<String>>|
                  -> rquickjs::Result<Value<'js>> {
                let Some(obj) = this.as_object() else {
                    return Err(throw_type_error(
                        &ctx,
                        &format!("{global_name} constructor requires new"),
                    ));
                };
                if Value::from(obj.clone()) == Value::from(ctx.globals()) {
                    return Err(throw_type_error(
                        &ctx,
                        &format!("{global_name} constructor requires new"),
                    ));
                }
                let data = data.0.map(|c| c.0).unwrap_or_default();
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let key = if is_comment {
                    host.borrow_mut().create_comment(&data)
                } else {
                    host.borrow_mut().create_text_node(&data)
                };
                let Some(key) = key else {
                    return Err(throw_type_error(
                        &ctx,
                        &format!("could not create {global_name} node"),
                    ));
                };
                wrap_node(&ctx, &b, key).map(Value::from)
            },
        )
        .map(|f| f.with_constructor(true))
        .map_err(|e| format!("{global_name} constructor: {e}"))?;
        let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
        let proto_name = if is_comment { "comment" } else { "text" };
        let proto: Object = protos
            .get(proto_name)
            .map_err(|e| format!("prototype {proto_name}: {e}"))?;
        ctor.set("prototype", proto)
            .map_err(|e| format!("{global_name}.prototype: {e}"))?;
        globals
            .set(global_name, ctor)
            .map_err(|e| format!("install {global_name}: {e}"))?;
    }
    // `Range` comparison constants (DOM §4.2): the `how` values
    // for `compareBoundaryPoints`.
    let range_ctor: Object = globals
        .get("Range")
        .map_err(|e| format!("Range constructor: {e}"))?;
    for (name, value) in [
        ("START_TO_START", 0),
        ("START_TO_END", 1),
        ("END_TO_END", 2),
        ("END_TO_START", 3),
    ] {
        range_ctor
            .set(name, value)
            .map_err(|e| format!("Range.{name}: {e}"))?;
    }
    let node_list: Object = ctx
        .eval("(class NodeList {})")
        .map_err(|e| format!("NodeList class: {e}"))?;
    globals
        .set("NodeList", node_list)
        .map_err(|e| format!("install NodeList: {e}"))?;
    Ok(())
}

/// Helper: define a method on a prototype object.
pub(crate) fn def_method<'js>(
    _ctx: &Ctx<'js>,
    proto: &Object<'js>,
    name: &str,
    func: Function<'js>,
) -> Result<(), String> {
    proto
        .set(name, func)
        .map_err(|e| format!("install {name}: {e}"))
}

/// Helper: define an accessor on a prototype object.
pub(crate) fn def_accessor<'js, G, S>(
    ctx: &Ctx<'js>,
    proto: &Object<'js>,
    name: &str,
    get: G,
    set: S,
) -> Result<(), String>
where
    G: rquickjs::function::IntoJsFunc<'js, (Ctx<'js>, rquickjs::function::This<Object<'js>>)> + 'js,
    S: rquickjs::function::IntoJsFunc<
            'js,
            (Ctx<'js>, rquickjs::function::This<Object<'js>>, Value<'js>),
        > + 'js,
{
    let _ = ctx;
    proto
        .prop(name, Accessor::new(get, set).enumerable().configurable())
        .map_err(|e| format!("install accessor {name}: {e}"))
}

/// A getter-only accessor.
pub(crate) fn def_getter<'js, G>(
    ctx: &Ctx<'js>,
    proto: &Object<'js>,
    name: &str,
    get: G,
) -> Result<(), String>
where
    G: rquickjs::function::IntoJsFunc<'js, (Ctx<'js>, rquickjs::function::This<Object<'js>>)> + 'js,
{
    let _ = ctx;
    proto
        .prop(name, Accessor::from(get).enumerable().configurable())
        .map_err(|e| format!("install getter {name}: {e}"))
}

/// Which neighbour of a node a sibling/child getter wants.
#[derive(Clone, Copy)]
enum SiblingWhich {
    Previous,
    Next,
    First,
    Last,
    PreviousElement,
    NextElement,
}

/// One sibling/child navigation read: the wrapped neighbour, or
/// `null` when there is none (no parent, first/last child, no
/// element neighbour) or the key is stale. `Previous` /
/// `Next` / the element variants walk the parent's child list;
/// `First` / `Last` read the node's own children.
fn sibling_value<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
    which: SiblingWhich,
) -> rquickjs::Result<Value<'js>> {
    let Some(key) = dom_key_of_this_opt(ctx, bindings, this)? else {
        return Ok(js_null(ctx));
    };
    let host = match host_of(bindings) {
        Ok(h) => h,
        Err(_) => return Ok(js_null(ctx)),
    };
    if !host.borrow().validate(key) {
        evict_wrapper(ctx, bindings, key);
        return Ok(js_null(ctx));
    }
    let is_element = |k: DomKey| host.borrow().node_type(k) == Some(1);
    let neighbour = match which {
        SiblingWhich::First => host.borrow().children(key).into_iter().next(),
        SiblingWhich::Last => host.borrow().children(key).into_iter().last(),
        SiblingWhich::Previous
        | SiblingWhich::Next
        | SiblingWhich::PreviousElement
        | SiblingWhich::NextElement => {
            let Some(parent) = host.borrow().parent(key) else {
                return Ok(js_null(ctx));
            };
            let kids = host.borrow().children(parent);
            let Some(pos) = kids.iter().position(|k| *k == key) else {
                return Ok(js_null(ctx));
            };
            match which {
                SiblingWhich::Previous => pos.checked_sub(1).and_then(|i| kids.get(i).copied()),
                SiblingWhich::Next => kids.get(pos + 1).copied(),
                SiblingWhich::PreviousElement => {
                    kids[..pos].iter().rev().copied().find(|k| is_element(*k))
                }
                SiblingWhich::NextElement => {
                    kids[pos + 1..].iter().copied().find(|k| is_element(*k))
                }
                _ => unreachable!(),
            }
        }
    };
    wrap_or_null(ctx, bindings, neighbour)
}

// ---------------------------------------------------------------- Node

/// `compareDocumentPosition` bitmask values (DOM §4.5).
const DOC_POS_DISCONNECTED: u32 = 1;
const DOC_POS_PRECEDING: u32 = 2;
const DOC_POS_FOLLOWING: u32 = 4;
const DOC_POS_CONTAINS: u32 = 8;
const DOC_POS_CONTAINED_BY: u32 = 16;
const DOC_POS_IMPLEMENTATION_SPECIFIC: u32 = 32;

/// Ancestor chain for `key`, self first, root last (Record 101:
/// the shared walk behind `contains` / `compareDocumentPosition` /
/// `isConnected` / `getRootNode`; record 108 reuses it for range
/// boundary comparison).
pub(crate) fn ancestor_chain(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Vec<DomKey> {
    let mut chain = vec![key];
    let mut cur = key;
    while let Some(p) = host.borrow().parent(cur) {
        chain.push(p);
        cur = p;
    }
    chain
}

/// Parent in the flattened tree (record 160): an assigned node's
/// slot, a shadow root's host, otherwise the light parent.
pub(crate) fn composed_parent(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Option<DomKey> {
    if let Some(h) = host.borrow().shadow_host(key) {
        return Some(h);
    }
    if let Some(slot) = host.borrow().assigned_slot(key) {
        return Some(slot);
    }
    host.borrow().parent(key)
}

/// Ancestor chain in the flattened tree, self first (record 160).
pub(crate) fn composed_chain(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Vec<DomKey> {
    let mut chain = vec![key];
    let mut cur = key;
    while let Some(p) = composed_parent(host, cur) {
        chain.push(p);
        cur = p;
    }
    chain
}

/// Retarget `key` for a viewer in `current`'s tree (record 160,
/// `elementFromPoint`): climb out of shadow trees until the
/// key's tree is the viewer's tree.
pub(crate) fn retarget_key(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    key: DomKey,
    current: Option<DomKey>,
) -> DomKey {
    let tree_root = |mut k: DomKey| -> DomKey {
        while let Some(parent) = host.borrow().parent(k) {
            k = parent;
        }
        k
    };
    let current_root = current.map(tree_root);
    let mut seen = key;
    loop {
        let root = tree_root(seen);
        if Some(root) == current_root {
            return seen;
        }
        match host.borrow().shadow_host(root) {
            Some(h) => seen = h,
            None => return seen,
        }
    }
}

/// Convert `ParentNode.append` / `ChildNode.before|after|replaceWith`
/// arguments into node keys (Record 101): a Node argument is moved
/// (never duplicated); anything else is stringified into a new text
/// node. Mirrors the inline conversion in `prepend`.
fn nodes_from_args<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    args: &Rest<Value<'js>>,
) -> rquickjs::Result<Vec<DomKey>> {
    let mut nodes = Vec::with_capacity(args.len());
    for arg in args.iter() {
        let is_node = arg
            .as_object()
            .and_then(|o| wrapper_id_of(ctx, o))
            .is_some();
        if is_node {
            nodes.push(node_arg(ctx, bindings, arg)?);
        } else {
            let text = to_dom_string(ctx, arg)?;
            let key = host
                .borrow_mut()
                .create_text_node(&text)
                .ok_or_else(|| throw_type_error(ctx, "could not create a text node"))?;
            nodes.push(key);
        }
    }
    Ok(nodes)
}

/// Merge adjacent text nodes and drop empty ones through `key`'s
/// whole subtree (Record 101: `Node.normalize`). A fixable spot is
/// repaired, then the children are re-read — the tree is small and
/// the loop terminates because every repair removes one node (a
/// repair that fails leaves `fixed` false, so the loop exits).
fn normalize_subtree(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) {
    loop {
        let kids = host.borrow().children(key);
        let mut fixed = false;
        let mut i = 0;
        while i < kids.len() {
            let kid = kids[i];
            if host.borrow().node_type(kid) == Some(3) {
                let data = host.borrow().character_data(kid).unwrap_or_default();
                if data.is_empty() {
                    if host.borrow_mut().remove_child(key, kid).is_ok() {
                        fixed = true;
                    }
                    break;
                }
                if i + 1 < kids.len() && host.borrow().node_type(kids[i + 1]) == Some(3) {
                    let next = host
                        .borrow()
                        .character_data(kids[i + 1])
                        .unwrap_or_default();
                    let merged = format!("{data}{next}");
                    if host.borrow_mut().set_character_data(kid, &merged)
                        && host.borrow_mut().remove_child(key, kids[i + 1]).is_ok()
                    {
                        fixed = true;
                    }
                    break;
                }
            }
            i += 1;
        }
        if !fixed {
            break;
        }
    }
    for kid in host.borrow().children(key) {
        normalize_subtree(host, kid);
    }
}

fn install_node_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    node: &Object<'js>,
) -> Result<(), String> {
    // textContent (getter + setter).
    let b = Rc::clone(bindings);
    let get_text =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(js_null(&ctx));
            }
            Ok(match host.borrow().text_content(key) {
                Some(t) => js(&ctx, t),
                None => js_null(&ctx),
            })
        };
    let b = Rc::clone(bindings);
    let set_text = move |ctx: Ctx<'js>,
                         This(this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        if !host.borrow().validate(key) {
            evict_wrapper(&ctx, &b, key);
            return Err(throw_type_error(
                &ctx,
                "the node is no longer in the document",
            ));
        }
        let text = to_dom_string(&ctx, &value)?;
        // Record 156: the old children are about to be removed;
        // upgraded custom elements among them disconnect.
        let old_children = host.borrow().children(key);
        if !host.borrow_mut().set_text_content(key, &text) {
            return Err(throw_type_error(
                &ctx,
                "the node is no longer in the document",
            ));
        }
        for child in old_children {
            ce_removed(&ctx, &b, child);
        }
        Ok(())
    };
    def_accessor(ctx, node, "textContent", get_text, set_text)?;

    // parentNode.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "parentNode",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(js_null(&ctx));
            }
            wrap_or_null(&ctx, &b, host.borrow().parent(key))
        },
    )?;

    // parentElement (record 126): the parent, but only when it is
    // an Element — `null` for a Document / DocumentFragment parent.
    // testharness support code reads `target.parentElement` on
    // elements inside plain divs, so a missing getter (which reads
    // as `undefined`) broke whole WPT files at setup time: the
    // setup threw, zero tests registered, and `all_done()` stayed
    // false forever.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "parentElement",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(js_null(&ctx));
            }
            let parent = host.borrow().parent(key);
            match parent {
                Some(p) if host.borrow().node_type(p) == Some(1) => wrap_or_null(&ctx, &b, Some(p)),
                _ => Ok(js_null(&ctx)),
            }
        },
    )?;

    // childNodes (a plain JS Array in M4, not a live NodeList).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "childNodes",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(Value::from(Array::new(ctx.clone())?));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            let kids = host.borrow().children(key);
            let arr = Array::new(ctx.clone())?;
            for (i, kid) in kids.into_iter().enumerate() {
                if let Ok(w) = wrap_node(&ctx, &b, kid) {
                    arr.set(i, Value::from(w))?;
                }
            }
            Ok(Value::from(arr))
        },
    )?;

    // Sibling / child navigation (compat round 1: Yahoo's React
    // flight loader walks `previousSibling` to find its
    // `<!--$?-->` Suspense marker, and the getters did not exist
    // at all — the read was `undefined`, so `$RC` threw
    // "cannot set property 'data' of undefined"). All six read
    // the parent's child list; the element variants skip
    // non-elements (`nodeType` 1). A missing neighbour is `null`
    // per spec; a stale key evicts the wrapper and reads `null`.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "previousSibling",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::Previous)
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "nextSibling",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::Next)
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "firstChild",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::First)
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "lastChild",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::Last)
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "previousElementSibling",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::PreviousElement)
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "nextElementSibling",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            sibling_value(&ctx, &b, &this, SiblingWhich::NextElement)
        },
    )?;

    // nodeType / nodeName.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "nodeType",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            Ok(match host.borrow().node_type(key) {
                Some(t) => js(&ctx, t as f64),
                None => js_null(&ctx),
            })
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "nodeName",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            Ok(match host.borrow().node_name(key) {
                Some(n) => js(&ctx, n),
                None => js_null(&ctx),
            })
        },
    )?;

    // nodeValue (RT6 React proof): character-data nodes
    // (Text/CDATA/PI/Comment) read/write their data; every
    // other node reads null and ignores writes. It was
    // missing entirely, so React's commitTextUpdate
    // (`textInstance.nodeValue = next`) set a plain expando
    // and re-rendered text never reached the DOM. Mirrors
    // the tok-js prelude accessor.
    let b = Rc::clone(bindings);
    let get_node_value =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            let host = host.borrow();
            Ok(match host.node_type(key) {
                Some(3 | 4 | 7 | 8) => match host.character_data(key) {
                    Some(t) => js(&ctx, t),
                    None => js_null(&ctx),
                },
                _ => js_null(&ctx),
            })
        };
    let b = Rc::clone(bindings);
    let set_node_value = move |ctx: Ctx<'js>,
                               This(this): This<Object<'js>>,
                               value: Value<'js>|
          -> rquickjs::Result<()> {
        let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
            return Ok(());
        };
        let host = match host_of(&b) {
            Ok(h) => h,
            Err(_) => return Ok(()),
        };
        if matches!(host.borrow().node_type(key), Some(3 | 4 | 7 | 8)) {
            let data = if value.is_null() {
                String::new()
            } else {
                to_dom_string(&ctx, &value)?
            };
            host.borrow_mut().set_character_data(key, &data);
        }
        Ok(())
    };
    def_accessor(ctx, node, "nodeValue", get_node_value, set_node_value)?;

    // namespaceURI (Stage 15, M7 Phase 1, Rec 1): the element's
    // namespace URI. The host stores "" for the HTML namespace
    // (the parser's convention); the DOM spec reports that as
    // "http://www.w3.org/1999/xhtml". Non-elements report null.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "namespaceURI",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            Ok(match host.borrow().namespace_uri(key) {
                Some(ns) if ns.is_empty() => js(&ctx, "http://www.w3.org/1999/xhtml".to_string()),
                Some(ns) => js(&ctx, ns),
                None => js_null(&ctx),
            })
        },
    )?;

    // ownerDocument (record 155): null for a Document itself;
    // otherwise the document at the root of the node's tree, or
    // the recorded owner for a node created through a detached
    // document and not yet appended, or the tab's document.
    // (It did not exist at all — reads were `undefined`, which
    // feature tests and jQuery treat as a broken DOM.)
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "ownerDocument",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if host.borrow().node_type(key) == Some(9) {
                return Ok(js_null(&ctx));
            }
            // Walk to the composed root (record 160: shadow-internal
            // nodes are owned by the host's document); a Document
            // root is the owner.
            let mut cur = key;
            while let Some(parent) = composed_parent(&host, cur) {
                cur = parent;
            }
            if host.borrow().node_type(cur) == Some(9) {
                return wrap_or_null(&ctx, &b, Some(cur));
            }
            if let Some(doc) = b.borrow().owner_documents.get(&key).copied() {
                return wrap_or_null(&ctx, &b, Some(doc));
            }
            wrap_or_null(&ctx, &b, host.borrow().document_node())
        },
    )?;

    // Tree surgery. The child argument must be a wrapper object;
    // anything else is a WebIDL `TypeError` ("not a Node").
    let b = Rc::clone(bindings);
    let append = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              child: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            if is_attr_value(&child) {
                return Err(throw_dom(
                    &ctx,
                    "HierarchyRequestError",
                    "an attribute node cannot be inserted as a child",
                ));
            }
            let child_key = node_arg(&ctx, &b, &child)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Record 156: capture connectedness before the move
            // (a move within the document fires disconnected +
            // connected), notify after it lands.
            let was_connected = key_is_connected(&b, child_key);
            host.borrow_mut()
                .append_child(parent, child_key)
                .map_err(|e| throw_host_error(&ctx, e))?;
            ce_subtree(&ctx, &b, child_key, was_connected);
            Ok(child)
        },
    )
    .map_err(|e| format!("appendChild: {e}"))?;
    def_method(ctx, node, "appendChild", append)?;

    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              child: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            let child_key = node_arg(&ctx, &b, &child)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            host.borrow_mut()
                .remove_child(parent, child_key)
                .map_err(|e| throw_host_error(&ctx, e))?;
            ce_removed(&ctx, &b, child_key);
            Ok(child)
        },
    )
    .map_err(|e| format!("removeChild: {e}"))?;
    def_method(ctx, node, "removeChild", remove)?;

    let b = Rc::clone(bindings);
    let insert = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              child: Value<'js>,
              sibling: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            if is_attr_value(&child) {
                return Err(throw_dom(
                    &ctx,
                    "HierarchyRequestError",
                    "an attribute node cannot be inserted as a child",
                ));
            }
            let child_key = node_arg(&ctx, &b, &child)?;
            let sibling_key = match sibling.0 {
                Some(v) if !v.is_null() && !v.is_undefined() => Some(node_arg(&ctx, &b, &v)?),
                _ => None,
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let was_connected = key_is_connected(&b, child_key);
            host.borrow_mut()
                .insert_before(parent, child_key, sibling_key)
                .map_err(|e| throw_host_error(&ctx, e))?;
            ce_subtree(&ctx, &b, child_key, was_connected);
            Ok(child)
        },
    )
    .map_err(|e| format!("insertBefore: {e}"))?;
    def_method(ctx, node, "insertBefore", insert)?;

    let b = Rc::clone(bindings);
    let replace = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              new_node: Value<'js>,
              old_node: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            if is_attr_value(&new_node) {
                return Err(throw_dom(
                    &ctx,
                    "HierarchyRequestError",
                    "an attribute node cannot be inserted as a child",
                ));
            }
            let new_key = node_arg(&ctx, &b, &new_node)?;
            let old_key = node_arg(&ctx, &b, &old_node)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let was_connected = key_is_connected(&b, new_key);
            host.borrow_mut()
                .replace_child(parent, old_key, new_key)
                .map_err(|e| throw_host_error(&ctx, e))?;
            ce_removed(&ctx, &b, old_key);
            ce_subtree(&ctx, &b, new_key, was_connected);
            Ok(old_node)
        },
    )
    .map_err(|e| format!("replaceChild: {e}"))?;
    def_method(ctx, node, "replaceChild", replace)?;

    // cloneNode(deep): the host clones (attributes + optionally
    // children); the clone is detached. A stale key throws
    // `TypeError` (a method, not a getter). WHATWG fix round 3:
    // this lives on Node, not Element — a <template>'s `content`
    // fragment must clone too (`content.cloneNode(true)` is the
    // standard stamp-out-a-template pattern), and the element
    // prototype inherits it from here.
    let b = Rc::clone(bindings);
    let clone = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              deep: Opt<bool>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Bind the clone first: the `borrow_mut()` guard must be
            // dropped before `wrap_or_null` borrows the state again.
            let cloned = host.borrow_mut().clone_node(key, deep.0.unwrap_or(false));
            // Record 156: a clone of a custom element upgrades
            // (its constructor runs), detached.
            if let Some(cloned_key) = cloned {
                ce_subtree(&ctx, &b, cloned_key, false);
            }
            wrap_or_null(&ctx, &b, cloned)
        },
    )
    .map_err(|e| format!("cloneNode: {e}"))?;
    def_method(ctx, node, "cloneNode", clone)?;

    // ChildNode.remove() (Record 101): detach this node from its
    // parent. No parent means no-op per spec — a detached node
    // removes cleanly, and the document itself has no parent.
    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Bind the parent first: a borrow held in an `if let`
            // scrutinee lives for the whole block, so `borrow_mut`
            // below would panic on the still-held borrow.
            let parent = host.borrow().parent(key);
            if let Some(parent) = parent {
                host.borrow_mut()
                    .remove_child(parent, key)
                    .map_err(|e| throw_host_error(&ctx, e))?;
                ce_removed(&ctx, &b, key);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("remove: {e}"))?;
    def_method(ctx, node, "remove", remove)?;

    // Node.contains(other) (Record 101): `true` when `other` is
    // this node or one of its descendants. `null` / `undefined`
    // is `false` (the IDL argument is nullable); anything else
    // that is not a Node is a `TypeError`.
    let b = Rc::clone(bindings);
    let contains = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              other: Value<'js>|
              -> rquickjs::Result<bool> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            if other.is_null() || other.is_undefined() {
                return Ok(false);
            }
            let other_key = node_arg(&ctx, &b, &other)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(ancestor_chain(&host, other_key).contains(&key))
        },
    )
    .map_err(|e| format!("contains: {e}"))?;
    def_method(ctx, node, "contains", contains)?;

    // Node.compareDocumentPosition(other) (Record 101): the
    // DOCUMENT_POSITION_* bitmask, computed from ancestor chains
    // (no host support needed — `parent` / `children` suffice).
    // Same node is 0; different trees are DISCONNECTED (1) |
    // IMPLEMENTATION_SPECIFIC (32) | PRECEDING (2) = 35, the value
    // Chrome reports. An ancestor reports CONTAINS (8) |
    // PRECEDING (2) from the ancestor's side and CONTAINED_BY
    // (16) | FOLLOWING (4) from the descendant's side; siblings
    // compare by their order under the common ancestor.
    let b = Rc::clone(bindings);
    let cdp = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              other: Value<'js>|
              -> rquickjs::Result<f64> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let other_key = node_arg(&ctx, &b, &other)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if key == other_key {
                return Ok(0.0);
            }
            let self_chain = ancestor_chain(&host, key);
            let other_chain = ancestor_chain(&host, other_key);
            let self_root = *self_chain.last().unwrap();
            let other_root = *other_chain.last().unwrap();
            if self_root != other_root {
                return Ok((DOC_POS_DISCONNECTED
                    | DOC_POS_IMPLEMENTATION_SPECIFIC
                    | DOC_POS_PRECEDING) as f64);
            }
            if other_chain.contains(&key) {
                return Ok((DOC_POS_CONTAINED_BY | DOC_POS_FOLLOWING) as f64);
            }
            if self_chain.contains(&other_key) {
                return Ok((DOC_POS_CONTAINS | DOC_POS_PRECEDING) as f64);
            }
            // First common ancestor, walking up from `this`.
            let mut common = self_root;
            for a in &self_chain {
                if other_chain.contains(a) {
                    common = *a;
                    break;
                }
            }
            // The child of `common` on each node's path: the
            // element just below `common` in its chain.
            let child_on_path = |chain: &[DomKey]| -> DomKey {
                let pos = chain
                    .iter()
                    .position(|k| *k == common)
                    .unwrap_or(chain.len() - 1);
                chain[pos.saturating_sub(1)]
            };
            let self_child = child_on_path(&self_chain);
            let other_child = child_on_path(&other_chain);
            let kids = host.borrow().children(common);
            let s = kids.iter().position(|k| *k == self_child);
            let o = kids.iter().position(|k| *k == other_child);
            Ok(match (s, o) {
                (Some(s), Some(o)) if s < o => DOC_POS_FOLLOWING as f64,
                _ => DOC_POS_PRECEDING as f64,
            })
        },
    )
    .map_err(|e| format!("compareDocumentPosition: {e}"))?;
    def_method(ctx, node, "compareDocumentPosition", cdp)?;

    // Node.assignedSlot (record 160): the slot this node is
    // assigned to, or null.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "assignedSlot",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            wrap_or_null(&ctx, &b, host.borrow().assigned_slot(key))
        },
    )?;

    // Node.isConnected (Record 101; record 160: through shadow
    // boundaries — a shadow-internal node is connected iff its
    // host is).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        node,
        "isConnected",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(false);
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(false),
            };
            let root = composed_chain(&host, key).into_iter().last().unwrap();
            Ok(host.borrow().node_type(root) == Some(9))
        },
    )?;

    // Node.getRootNode(options?) (Record 101; record 160): the
    // root of this node's tree — the shadow root for
    // shadow-internal nodes; `{composed: true}` climbs through
    // hosts to the document (or detached composed root).
    let b = Rc::clone(bindings);
    let root_node = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let composed = options
                .0
                .as_ref()
                .and_then(|v| v.as_object())
                .and_then(|o| o.get::<_, bool>("composed").ok())
                .unwrap_or(false);
            let root = if composed {
                composed_chain(&host, key).into_iter().last().unwrap()
            } else {
                ancestor_chain(&host, key).into_iter().last().unwrap()
            };
            wrap_or_null(&ctx, &b, Some(root))
        },
    )
    .map_err(|e| format!("getRootNode: {e}"))?;
    def_method(ctx, node, "getRootNode", root_node)?;

    // Node.hasChildNodes() (Record 101).
    let b = Rc::clone(bindings);
    let has_kids = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(!host.borrow().children(key).is_empty())
        },
    )
    .map_err(|e| format!("hasChildNodes: {e}"))?;
    def_method(ctx, node, "hasChildNodes", has_kids)?;

    // Node.normalize() (Record 101): merge adjacent text nodes
    // and drop empty ones through the whole subtree.
    let b = Rc::clone(bindings);
    let normalize = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            normalize_subtree(&host, key);
            Ok(())
        },
    )
    .map_err(|e| format!("normalize: {e}"))?;
    def_method(ctx, node, "normalize", normalize)?;

    Ok(())
}

/// The `DomKey` for a method argument that must be a `Node` wrapper.
/// True when `value` is an `Attr` object created by
/// `document.createAttribute` (record 129): it carries the
/// `__pluto_attr` marker. Attr nodes are not host nodes, so
/// `node_arg` would reject them with a TypeError — but the DOM
/// requires `HierarchyRequestError` from tree surgery, so the
/// callers check this first.
fn is_attr_value(value: &Value<'_>) -> bool {
    value
        .as_object()
        .and_then(|o| o.get::<_, bool>("__pluto_attr").ok())
        .unwrap_or(false)
}

/// A permissive XML `Name` check (record 129): first char a
/// letter, `_` or `:`; the rest a letter, digit, `.`, `-`, `_`
/// or `:`. Good enough for `createProcessingInstruction` /
/// `createAttribute` validation — the WPT files only exercise
/// clearly-valid and clearly-invalid names.
fn is_valid_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == ':') {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
}

fn node_arg<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    value: &Value<'js>,
) -> rquickjs::Result<DomKey> {
    let Some(obj) = value.as_object() else {
        return Err(throw_type_error(ctx, "argument is not a Node"));
    };
    let Some(id) = wrapper_id_of(ctx, obj) else {
        return Err(throw_type_error(ctx, "argument is not a Node"));
    };
    state
        .borrow()
        .wrapper_keys
        .get(&id)
        .copied()
        .ok_or_else(|| throw_type_error(ctx, "argument is not a Node"))
}

// ---------------------------------------------------------------- Element

/// Build a JS `Array` of wrappers for `keys` (a fresh snapshot per
/// access — M4 `getElementsBy*` / `querySelectorAll` collections
/// are not live `HTMLCollection`s; see the binding notes).
pub(crate) fn elements_array<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    keys: Vec<DomKey>,
) -> rquickjs::Result<Value<'js>> {
    let arr = Array::new(ctx.clone())?;
    for (i, k) in keys.into_iter().enumerate() {
        if let Ok(w) = wrap_node(ctx, state, k) {
            arr.set(i, Value::from(w))?;
        }
    }
    Ok(Value::from(arr))
}

// ---------------------------------------------------------------- HTMLCollection

/// Resolve a collection query's scope (a wrapper id, as passed
/// from the JS Proxy) to its live items, via the host's
/// `collection_items` walk.
fn collection_items_for(
    bindings: &Rc<RefCell<BindingState>>,
    kind: &str,
    scope: f64,
    arg: &str,
    arg2: &str,
) -> Vec<DomKey> {
    let Some(key) = bindings.borrow().wrapper_keys.get(&(scope as u64)).copied() else {
        return Vec::new();
    };
    let Ok(host) = host_of(bindings) else {
        return Vec::new();
    };
    host.borrow().collection_items(kind, key, arg, arg2)
}

/// The first element in `items` whose `id` or `name` attribute
/// equals `name` (record 129): named properties come only from
/// HTML-namespace elements, in document order, first match wins.
/// An empty name never matches.
fn collection_named_item(
    bindings: &Rc<RefCell<BindingState>>,
    items: &[DomKey],
    name: &str,
) -> Option<DomKey> {
    if name.is_empty() {
        return None;
    }
    let Ok(host) = host_of(bindings) else {
        return None;
    };
    let host = host.borrow();
    for &key in items {
        if !matches!(host.namespace_uri(key), Some(ref ns) if ns.is_empty()) {
            continue;
        }
        if host.get_attribute(key, "id").as_deref() == Some(name)
            || host.get_attribute(key, "name").as_deref() == Some(name)
        {
            return Some(key);
        }
    }
    None
}

/// Every named property of the collection, in document order of
/// first appearance, deduplicated, empty names excluded (record
/// 129): the `id` then `name` of each HTML-namespace element.
fn collection_names(bindings: &Rc<RefCell<BindingState>>, items: &[DomKey]) -> Vec<String> {
    let Ok(host) = host_of(bindings) else {
        return Vec::new();
    };
    let host = host.borrow();
    let mut out: Vec<String> = Vec::new();
    for &key in items {
        if !matches!(host.namespace_uri(key), Some(ref ns) if ns.is_empty()) {
            continue;
        }
        for attr in ["id", "name"] {
            if let Some(v) = host.get_attribute(key, attr)
                && !v.is_empty()
                && !out.contains(&v)
            {
                out.push(v);
            }
        }
    }
    out
}

/// Build a live `HTMLCollection` Proxy for `kind` under `scope`
/// (record 129). Falls back to an empty array when the factory
/// is missing (it is installed by
/// `install_collection_helpers`).
pub(crate) fn make_collection<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    kind: &str,
    scope: DomKey,
    arg: &str,
    arg2: &str,
) -> rquickjs::Result<Value<'js>> {
    let Some(scope_id) = bindings.borrow().wrapper_ids.get(&scope).copied() else {
        return Ok(Value::from(Array::new(ctx.clone())?));
    };
    let globals = ctx.globals();
    let factory: Function = globals.get("__pluto_make_collection")?;
    factory.call((kind, scope_id as f64, arg, arg2))
}

/// Install the `HTMLCollection` helpers (record 129): the Rust
/// query functions the JS Proxy traps call, and the
/// `__pluto_make_collection` factory. The Proxy queries the
/// host live on every access (no snapshots), through the
/// `collection_items` walk — so `children` and the
/// `getElementsBy*` results are live collections, as the DOM
/// requires.
pub fn install_collection_helpers<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();

    let b = Rc::clone(bindings);
    let length = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>,
              kind: Coerced<String>,
              scope: f64,
              arg: Coerced<String>,
              arg2: Coerced<String>|
              -> rquickjs::Result<usize> {
            Ok(collection_items_for(&b, &kind, scope, &arg, &arg2).len())
        },
    )
    .map_err(|e| format!("collection length: {e}"))?;
    globals
        .set("__pluto_collection_length", length)
        .map_err(|e| format!("install collection length: {e}"))?;

    let b = Rc::clone(bindings);
    let item = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              kind: Coerced<String>,
              scope: f64,
              arg: Coerced<String>,
              arg2: Coerced<String>,
              index: f64|
              -> rquickjs::Result<Value<'js>> {
            let items = collection_items_for(&b, &kind, scope, &arg, &arg2);
            let i = index as usize;
            match items.get(i) {
                Some(&key) => wrap_node(&ctx, &b, key).map(Value::from),
                None => Ok(js_null(&ctx)),
            }
        },
    )
    .map_err(|e| format!("collection item: {e}"))?;
    globals
        .set("__pluto_collection_item", item)
        .map_err(|e| format!("install collection item: {e}"))?;

    let b = Rc::clone(bindings);
    let named = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              kind: Coerced<String>,
              scope: f64,
              arg: Coerced<String>,
              arg2: Coerced<String>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let items = collection_items_for(&b, &kind, scope, &arg, &arg2);
            match collection_named_item(&b, &items, &name) {
                Some(key) => wrap_node(&ctx, &b, key).map(Value::from),
                None => Ok(js_null(&ctx)),
            }
        },
    )
    .map_err(|e| format!("collection named: {e}"))?;
    globals
        .set("__pluto_collection_named", named)
        .map_err(|e| format!("install collection named: {e}"))?;

    // Record 177: every element matching a name, for
    // `HTMLFormControlsCollection.namedItem` — more than one
    // match is a `RadioNodeList`, not the first element.
    let b = Rc::clone(bindings);
    let named_all = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              kind: Coerced<String>,
              scope: f64,
              arg: Coerced<String>,
              arg2: Coerced<String>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let items = collection_items_for(&b, &kind, scope, &arg, &arg2);
            let arr = Array::new(ctx.clone())?;
            if !name.is_empty() {
                let mut i = 0;
                if let Ok(host) = host_of(&b) {
                    let host = host.borrow();
                    for &key in &items {
                        if !matches!(host.namespace_uri(key), Some(ref ns) if ns.is_empty()) {
                            continue;
                        }
                        if (host.get_attribute(key, "id").as_deref() == Some(name.as_str())
                            || host.get_attribute(key, "name").as_deref() == Some(name.as_str()))
                            && let Ok(w) = wrap_node(&ctx, &b, key)
                        {
                            arr.set(i, Value::from(w))?;
                            i += 1;
                        }
                    }
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("collection named_all: {e}"))?;
    globals
        .set("__pluto_collection_named_all", named_all)
        .map_err(|e| format!("install collection named_all: {e}"))?;

    let b = Rc::clone(bindings);
    let names = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              kind: Coerced<String>,
              scope: f64,
              arg: Coerced<String>,
              arg2: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let items = collection_items_for(&b, &kind, scope, &arg, &arg2);
            let names = collection_names(&b, &items);
            let arr = Array::new(ctx.clone())?;
            for (i, name) in names.into_iter().enumerate() {
                arr.set(i, name)?;
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("collection names: {e}"))?;
    globals
        .set("__pluto_collection_names", names)
        .map_err(|e| format!("install collection names: {e}"))?;

    ctx.eval::<(), _>(
        "globalThis.RadioNodeList = function RadioNodeList() { throw new TypeError('Illegal constructor'); }; \
         globalThis.__pluto_make_radio_node_list = function (items) { \
           const list = Object.create(globalThis.RadioNodeList.prototype); \
           items.forEach((el, i) => { Object.defineProperty(list, i, { value: el, enumerable: true }); }); \
           Object.defineProperty(list, 'length', { value: items.length }); \
           list.item = function (index) { const i = Number(index) >>> 0; return i < items.length ? items[i] : null; }; \
           Object.defineProperty(list, 'value', { \
             get() { const checked = items.find((el) => el.checked); return checked ? String(checked.value) : ''; }, \
             set(v) { const want = String(v); for (const el of items) { if (String(el.value) === want) { el.checked = true; return; } } } \
           }); \
           list[Symbol.iterator] = function* () { yield* items; }; \
           return list; \
         }; \
         globalThis.__pluto_make_collection = function (kind, scopeKey, arg, arg2) { \
           const target = {}; \
           const len = () => globalThis.__pluto_collection_length(kind, scopeKey, arg, arg2); \
           const itemAt = (i) => globalThis.__pluto_collection_item(kind, scopeKey, arg, arg2, i); \
           const namedAt = (name) => { \
             if (kind === 'form-controls') { \
               const all = globalThis.__pluto_collection_named_all(kind, scopeKey, arg, arg2, name); \
               if (all.length === 0) return null; \
               if (all.length === 1) return all[0]; \
               return globalThis.__pluto_make_radio_node_list(all); \
             } \
             return globalThis.__pluto_collection_named(kind, scopeKey, arg, arg2, name); \
           }; \
           const namesOf = () => globalThis.__pluto_collection_names(kind, scopeKey, arg, arg2); \
           const isIndex = (prop) => { \
             if (typeof prop !== 'string' || prop === '') return false; \
             const n = Number(prop); \
             return String(n) === prop && Number.isInteger(n) && n >= 0 && n < 4294967295; \
           }; \
           const proxy = new Proxy(target, { \
             get(t, prop, receiver) { \
               if (prop === 'length' || prop === 'item' || prop === 'namedItem') { \
                 if (receiver !== proxy) throw new TypeError('HTMLCollection method called on incompatible receiver'); \
                 if (prop === 'length') return len(); \
                 if (prop === 'item') return function (index) { const i = Number(index) >>> 0; return i < len() ? itemAt(i) : null; }; \
                 return function (name) { const el = namedAt(String(name)); return (el === null || el === undefined) ? null : el; }; \
               } \
               if (prop === Symbol.iterator) { \
                 return function* () { const n = len(); for (let i = 0; i < n; i++) yield itemAt(i); }; \
               } \
               if (typeof prop === 'string') { \
                 if (isIndex(prop)) { \
                   const i = Number(prop); \
                   return i < len() ? itemAt(i) : undefined; \
                 } \
                 if (prop !== '') { \
                   const el = namedAt(prop); \
                   if (el !== null && el !== undefined) return el; \
                 } \
                 return Reflect.get(t, prop, receiver); \
               } \
               return Reflect.get(t, prop, receiver); \
             }, \
             set(t, prop, value, receiver) { \
               if (receiver !== proxy) return Reflect.set(t, prop, value, receiver); \
               if (typeof prop === 'string') { \
                 if (prop === 'length' || prop === 'item' || prop === 'namedItem') return false; \
                 if (isIndex(prop)) return false; \
                 if (prop !== '' && namedAt(prop) !== null && namedAt(prop) !== undefined) return false; \
               } \
               return Reflect.set(t, prop, value); \
             }, \
             deleteProperty(t, prop) { \
               if (typeof prop === 'string') { \
                 if (isIndex(prop) && Number(prop) < len()) return false; \
                 if (prop !== '' && namedAt(prop) !== null && namedAt(prop) !== undefined) return false; \
               } \
               return Reflect.deleteProperty(t, prop); \
             }, \
             defineProperty(t, prop, desc) { \
               if (typeof prop === 'string') { \
                 if (isIndex(prop)) return false; \
                 if (prop !== '' && namedAt(prop) !== null && namedAt(prop) !== undefined) return false; \
               } \
               return Reflect.defineProperty(t, prop, desc); \
             }, \
             has(t, prop) { \
               if (prop === 'length' || prop === 'item' || prop === 'namedItem') return true; \
               if (prop === Symbol.iterator) return true; \
               if (typeof prop === 'string') { \
                 if (isIndex(prop)) return Number(prop) < len(); \
                 if (prop !== '') return namedAt(prop) !== null && namedAt(prop) !== undefined; \
               } \
               return Reflect.has(t, prop); \
             }, \
             ownKeys(t) { \
               const keys = []; \
               const n = len(); \
               for (let i = 0; i < n; i++) keys.push(String(i)); \
               for (const name of namesOf()) keys.push(name); \
               for (const k of Reflect.ownKeys(t)) { \
                 if (!keys.includes(k)) keys.push(k); \
               } \
               return keys; \
             }, \
             getOwnPropertyDescriptor(t, prop) { \
               if (typeof prop === 'string') { \
                 if (isIndex(prop)) { \
                   const i = Number(prop); \
                   if (i < len()) return { value: itemAt(i), writable: false, enumerable: true, configurable: true }; \
                   return undefined; \
                 } \
                 if (prop === 'length') return { value: len(), writable: false, enumerable: true, configurable: true }; \
                 if (prop !== '') { \
                   const el = namedAt(prop); \
                   if (el !== null && el !== undefined) return { value: el, writable: false, enumerable: false, configurable: true }; \
                 } \
               } \
               return Reflect.getOwnPropertyDescriptor(t, prop); \
             } \
           }); \
           return proxy; \
         };",
    )
    .map_err(|e| format!("install make_collection: {e}"))?;
    Ok(())
}

/// True when `key` matches `selector`: the host's
/// `query_selector_all` over the whole document, checked for
/// membership. (The binding never matches selectors itself; the
/// production host uses the Stage-6 matcher, the test host its
/// own — either way the answer comes from the host.)
fn matches_selector<'js>(
    _ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    selector: &str,
) -> bool {
    let host = match host_of(state) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let Some(root) = host.borrow().document_node() else {
        return false;
    };
    host.borrow()
        .query_selector_all(root, selector)
        .contains(&key)
}

/// Resolve `input` against the document base URL. Returns the
/// absolute URL, or `input` unchanged when it cannot be resolved
/// (no base known / unparseable — the caller records it as-is).
/// Resolve `input` against the document's effective base URL
/// (record 106: the `<base>` URL when one is present, else the
/// document URL). Used by the JS-side URL setters (`img.src`,
/// media `src`, …) — the same base the host's fetch path uses.
pub(crate) fn resolve_url(state: &Rc<RefCell<BindingState>>, input: &str) -> String {
    let base = host_of(state)
        .ok()
        .and_then(|h| h.borrow().effective_base_url())
        .unwrap_or_default();
    if base.is_empty() {
        return input.to_string();
    }
    match Url::parse(&base) {
        Ok(base_url) => match base_url.join(input) {
            Ok(joined) => joined.to_string(),
            Err(_) => input.to_string(),
        },
        Err(_) => input.to_string(),
    }
}

/// `data-foo-bar` → `fooBar` (for `dataset` keys).
fn dataset_key_from_attr(attr: &str) -> Option<String> {
    let rest = attr.strip_prefix("data-")?;
    if rest.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut cap_next = false;
    for c in rest.chars() {
        if c == '-' {
            cap_next = true;
        } else if cap_next {
            out.push(c.to_ascii_uppercase());
            cap_next = false;
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// `fooBar` → `data-foo-bar` (for `dataset` reads / writes).
/// A `-` already in the name passes through, so `foo-bar` and
/// `fooBar` address the same attribute.
fn dataset_attr_from_key(prop: &str) -> String {
    let mut out = String::from("data-");
    for c in prop.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------- Animations
//
// M6 Phase 3 (Rec 11): `Element.animate` / `getAnimations` /
// `window.getComputedStyle`. Only the array-of-objects keyframe
// form is supported (the property-indexed form throws
// `TypeError`); per-step `easing` / `composite` are ignored.
// The host owns the ids and the engine; the binding owns the
// JS-visible `Animation` objects (identity via the registry's
// `animations` Map) and their local `playState` / `currentTime`.

/// Parse a duration value: a number (ms) or a `"1s"` / `"500ms"` string.
fn parse_duration_ms(ctx: &Ctx<'_>, value: &Value<'_>) -> rquickjs::Result<f32> {
    if let Some(n) = value.as_number() {
        return Ok(n as f32);
    }
    if let Some(s) = value.as_string() {
        let text = s.to_string().map_err(|e| {
            rquickjs::Error::new_from_js_message("TypeError", "duration", e.to_string())
        })?;
        let text = text.trim();
        if let Some(ms) = text.strip_suffix("ms") {
            return ms
                .trim()
                .parse::<f32>()
                .map_err(|_| throw_type_error(ctx, "invalid duration"));
        }
        if let Some(sec) = text.strip_suffix('s') {
            return sec
                .trim()
                .parse::<f32>()
                .map(|v| v * 1000.0)
                .map_err(|_| throw_type_error(ctx, "invalid duration"));
        }
    }
    Err(throw_type_error(ctx, "invalid duration"))
}

/// Parse `Element.animate` keyframes (array of objects) into
/// (offset, declarations) steps. Missing offsets are distributed
/// linearly between the surrounding explicit ones (0 at the start,
/// 1 at the end), per the Web Animations spec.
/// A keyframe step before offsets are resolved: the optional explicit
/// offset plus the property declarations.
type KeyframeStep = (Option<f32>, Vec<(String, String)>);

fn parse_keyframes<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> rquickjs::Result<Vec<WaapiStep>> {
    // Record 180 (YouTube): `animate(null)` / `animate([])` are
    // legal — an animation with no effect — and the
    // property-indexed form (`{opacity: [0, 1]}`) is the other
    // spec shape. Pluto threw TypeError "no keyframes" for
    // both; YouTube's web-animations polyfill feature-detects
    // with exactly such a call and the throw killed its init.
    if value.is_null() || value.is_undefined() {
        return Ok(Vec::new());
    }
    let Some(arr) = value.as_object() else {
        return Err(throw_type_error(
            ctx,
            "keyframes must be an array of objects",
        ));
    };
    let len: Option<u32> = arr.get("length").ok().flatten();
    let Some(len) = len else {
        // Property-indexed keyframes: each property maps to a
        // value or list of values; `offset` (number or list)
        // positions them, otherwise they spread evenly.
        let offsets: Vec<Option<f32>> = match arr.get::<_, Value>("offset") {
            Ok(v) if v.is_number() => vec![v.as_number().map(|n| n as f32)],
            Ok(v) => match v.as_object() {
                Some(o) => {
                    let n: u32 = o.get("length").unwrap_or(0);
                    (0..n)
                        .map(|i| {
                            o.get::<_, Option<f64>>(i.to_string())
                                .ok()
                                .flatten()
                                .map(|x| x as f32)
                        })
                        .collect()
                }
                None => Vec::new(),
            },
            Err(_) => Vec::new(),
        };
        let mut per_prop: Vec<(String, Vec<String>)> = Vec::new();
        for key in arr.keys::<String>().flatten() {
            if key == "offset" || key == "easing" || key == "composite" {
                continue;
            }
            let v: Value = arr.get(key.as_str())?;
            let values: Vec<String> = match v.as_object() {
                Some(o) if o.get::<_, Option<u32>>("length").ok().flatten().is_some() => {
                    let n: u32 = o.get("length").unwrap_or(0);
                    (0..n)
                        .map(|i| {
                            o.get::<_, Coerced<String>>(i.to_string())
                                .map(|c| c.to_string())
                                .unwrap_or_default()
                        })
                        .collect()
                }
                _ => vec![
                    Coerced::<String>::from_js(ctx, v)
                        .map(|c| c.to_string())
                        .unwrap_or_default(),
                ],
            };
            let prop = match key.as_str() {
                "cssFloat" => "float".to_string(),
                "cssOffset" => "offset".to_string(),
                _ => camel_to_kebab(&key),
            };
            per_prop.push((prop, values));
        }
        let count = per_prop
            .iter()
            .map(|(_, vs)| vs.len())
            .max()
            .unwrap_or(0)
            .max(offsets.len());
        let mut steps: Vec<KeyframeStep> = Vec::new();
        for i in 0..count {
            let mut decls = Vec::new();
            for (prop, values) in &per_prop {
                if let Some(v) = values.get(i).or_else(|| values.last()) {
                    decls.push((prop.clone(), v.clone()));
                }
            }
            steps.push((offsets.get(i).copied().flatten(), decls));
        }
        return Ok(distribute_offsets(steps));
    };
    let mut steps: Vec<KeyframeStep> = Vec::new();
    for i in 0..len {
        let item: Value = arr
            .get(i.to_string())
            .map_err(|_| throw_type_error(ctx, "keyframes must be an array of objects"))?;
        let Some(step_obj) = item.as_object() else {
            return Err(throw_type_error(ctx, "each keyframe must be an object"));
        };
        let offset: Option<f64> = step_obj.get("offset")?;
        let mut decls = Vec::new();
        for key in step_obj.keys::<String>().flatten() {
            if key == "offset" || key == "easing" || key == "composite" {
                continue;
            }
            let v: Coerced<String> = step_obj.get(key.as_str())?;
            // Record 176: the Web Animations keyframe property
            // names are the CSSOM names — `float` arrives as
            // `cssFloat` and `offset` (the motion-path property)
            // as `cssOffset`, exactly as on `CSSStyleDeclaration`.
            // Kebab-casing them verbatim produced `css-float` /
            // `css-offset`, which no engine property matches, so
            // a WAAPI `float` animation sampled nothing and the
            // computed value stayed `none` at every progress.
            let prop = match key.as_str() {
                "cssFloat" => "float".to_string(),
                "cssOffset" => "offset".to_string(),
                _ => camel_to_kebab(&key),
            };
            decls.push((prop, v.to_string()));
        }
        steps.push((offset.map(|o| o as f32), decls));
    }
    Ok(distribute_offsets(steps))
}

/// Distribute missing keyframe offsets (record 180: shared by
/// the array and property-indexed forms; an empty step list —
/// `animate([])` — distributes to nothing, not an error).
fn distribute_offsets(steps: Vec<KeyframeStep>) -> Vec<WaapiStep> {
    let n = steps.len();
    let mut filled: Vec<f32> = vec![0.0; n];
    let mut prev_idx: Option<usize> = None;
    for i in 0..n {
        if let Some(o) = steps[i].0 {
            filled[i] = o.clamp(0.0, 1.0);
            if let Some(p) = prev_idx {
                // Fill the gap between p and i linearly.
                let gap = i - p;
                let start = filled[p];
                let end = filled[i];
                for (j, slot) in filled.iter_mut().enumerate().take(i).skip(p + 1) {
                    *slot = start + (end - start) * ((j - p) as f32 / gap as f32);
                }
            }
            prev_idx = Some(i);
        }
    }
    match prev_idx {
        None => {
            // No explicit offset at all: spread evenly (a single
            // step sits at 0 — the engine holds it for the duration).
            for (i, slot) in filled.iter_mut().enumerate().take(n) {
                *slot = if n == 1 {
                    0.0
                } else {
                    i as f32 / (n - 1) as f32
                };
            }
        }
        Some(last) => {
            for i in 0..last {
                if steps[i].0.is_none() && i == 0 {
                    filled[i] = 0.0;
                }
            }
            for slot in filled.iter_mut().take(n).skip(last + 1) {
                *slot = 1.0;
            }
        }
    }
    steps
        .into_iter()
        .enumerate()
        .map(|(i, (_, decls))| (filled[i], decls))
        .collect()
}

/// Parse the `Element.animate` options argument: a number (duration
/// in ms) or an object. Defaults: duration 0, delay 0, easing
/// `"linear"`, iterations 1, direction `"normal"`, fill `"none"`.
fn parse_animate_options(
    ctx: &Ctx<'_>,
    value: &Option<Value<'_>>,
) -> rquickjs::Result<AnimateSpec> {
    let mut spec = AnimateSpec {
        steps: Vec::new(),
        duration_ms: 0.0,
        delay_ms: 0.0,
        easing: "linear".to_string(),
        iterations: Some(1.0),
        direction: "normal".to_string(),
        fill: "none".to_string(),
    };
    let Some(value) = value else {
        return Ok(spec);
    };
    if value.is_number() {
        spec.duration_ms = parse_duration_ms(ctx, value)?;
        return Ok(spec);
    }
    let Some(obj) = value.as_object() else {
        return Err(throw_type_error(
            ctx,
            "animate options must be a number or an object",
        ));
    };
    if let Ok(v) = obj.get::<_, Value>("duration")
        && !v.is_undefined()
        && !v.is_null()
    {
        spec.duration_ms = parse_duration_ms(ctx, &v)?;
    }
    if let Ok(v) = obj.get::<_, Value>("delay")
        && !v.is_undefined()
        && !v.is_null()
    {
        spec.delay_ms = parse_duration_ms(ctx, &v)?;
    }
    if let Ok(s) = obj.get::<_, String>("easing") {
        spec.easing = s;
    }
    if let Ok(v) = obj.get::<_, Value>("iterations")
        && !v.is_undefined()
        && !v.is_null()
        && let Some(n) = v.as_number()
    {
        spec.iterations = if n.is_infinite() {
            None
        } else {
            Some(n as f32)
        };
    }
    if let Ok(s) = obj.get::<_, String>("direction") {
        spec.direction = s;
    }
    if let Ok(s) = obj.get::<_, String>("fill") {
        spec.fill = s;
    }
    Ok(spec)
}

/// Get-or-create the JS `Animation` object for a running animation,
/// with its `playState` / `currentTime` getters and the
/// pause/play/cancel/finish methods. `anim_id` is `Some` for WAAPI
/// (host id) and `None` for CSS (identified by `name`).
#[allow(clippy::too_many_arguments)]
fn animation_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
    anim_id: Option<u64>,
    name: Option<String>,
    reg_id: u64,
    is_css: bool,
    duration_ms: f32,
) -> rquickjs::Result<Object<'js>> {
    let animations = registry_map(ctx, "animations")?;
    if let Ok(existing) = map_get(ctx, &animations, reg_id)
        && let Some(obj) = existing.as_object()
    {
        return Ok(obj.clone());
    }
    let obj = Object::new(ctx.clone())?;

    // CSS animations carry their name (round R8:
    // animation_family.js adopts these objects as
    // CSSAnimation instances and reads the name here;
    // WAAPI objects have no animationName).
    if let Some(css_name) = &name {
        obj.set("animationName", css_name.as_str())?;
    }

    // playState (live from the local bookkeeping).
    let b = Rc::clone(bindings);
    let get_state =
        move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let state = b
                .borrow()
                .animation_locals
                .get(&reg_id)
                .map(|l| l.play_state.clone())
                .unwrap_or_else(|| "idle".to_string());
            Ok(js(&ctx, state))
        };
    obj.prop(
        "playState",
        Accessor::from(get_state).enumerable().configurable(),
    )?;

    // currentTime (ms since start, less paused time; null for CSS).
    // Settable (record 126): `animation.currentTime = t` seeks the
    // playhead — the getter-only accessor threw "no setter for
    // property", which broke every WPT interpolation file at setup
    // time (`animation.currentTime = 50 * 1000` is the harness's
    // standard way to sample a midpoint). Record 175: the seek
    // now reaches the host engine (`WaapiOp::Seek`), so sampled
    // values move with it — before, only the local bookkeeping
    // clock moved and `getComputedStyle` stayed at the pre-seek
    // point.
    let b = Rc::clone(bindings);
    let get_time =
        move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let ms = b
                .borrow()
                .animation_locals
                .get(&reg_id)
                .and_then(|l| l.current_time_ms());
            Ok(match ms {
                Some(v) => js(&ctx, v),
                None => js_null(&ctx),
            })
        };
    let b = Rc::clone(bindings);
    let set_time = move |ctx: Ctx<'js>,
                         This(_this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        // `null` clears the start time: the animation becomes idle.
        // `undefined` coerces to NaN, which is a no-op per spec.
        if value.is_null() {
            let mut state = b.borrow_mut();
            if let Some(l) = state.animation_locals.get_mut(&reg_id) {
                l.play_state = "idle".to_string();
                l.paused_at = None;
                l.paused_total = std::time::Duration::ZERO;
            }
            return Ok(());
        }
        if value.is_undefined() {
            return Ok(());
        }
        let ms = f64::from_js(&ctx, value)?;
        if ms.is_nan() {
            return Ok(());
        }
        let mut state = b.borrow_mut();
        let Some(l) = state.animation_locals.get_mut(&reg_id) else {
            return Ok(());
        };
        if l.is_css {
            // CSS animations have no seek plumbing locally; accept
            // the assignment and ignore it rather than throwing.
            return Ok(());
        }
        // Clamp into [0, duration] (the getter clamps the same
        // way); an unbounded duration caps the seek at a day so the
        // `Instant` arithmetic below cannot underflow.
        let cap = if l.duration_ms.is_finite() {
            l.duration_ms as f64
        } else {
            86_400_000.0
        };
        let target = ms.clamp(0.0, cap);
        let end = l.paused_at.unwrap_or_else(Instant::now);
        let back = std::time::Duration::from_secs_f64(target / 1000.0) + l.paused_total;
        l.started = end.checked_sub(back).unwrap_or(end);
        if l.play_state == "idle" {
            // Seeking an idle animation sets a hold time: it
            // becomes paused at the sought time.
            l.play_state = "paused".to_string();
            l.paused_at = Some(end);
        }
        if l.duration_ms.is_finite() && target >= l.duration_ms as f64 {
            l.play_state = "finished".to_string();
            l.paused_at = None;
        }
        drop(state);
        // Record 175: forward the seek to the host engine so
        // sampled values move. Unclamped (past-the-end seeks
        // finish the animation, holding under a forwards
        // fill); the local clock above keeps its clamp.
        if let Some(id) = anim_id
            && let Ok(host) = host_of(&b)
        {
            host.borrow_mut()
                .waapi_control(key, id, WaapiOp::Seek(ms as f32));
        }
        Ok(())
    };
    obj.prop(
        "currentTime",
        rquickjs::object::Accessor::new(get_time, set_time)
            .enumerable()
            .configurable(),
    )?;

    // pause / play / cancel / finish — each forwards to the host
    // (which queues it for the tab thread's engine) and updates
    // the local state so the getters move at once.
    for (method, op) in [
        ("pause", WaapiOp::Pause),
        ("play", WaapiOp::Play),
        ("cancel", WaapiOp::Cancel),
        ("finish", WaapiOp::Finish),
    ] {
        let b = Rc::clone(bindings);
        let name2 = name.clone();
        let f = Function::new(
            ctx.clone(),
            move |_ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<()> {
                let host = match host_of(&b) {
                    Ok(h) => h,
                    Err(_) => return Ok(()),
                };
                if let Some(id) = anim_id {
                    host.borrow_mut().waapi_control(key, id, op);
                } else if let Some(n) = &name2 {
                    host.borrow_mut().css_animation_control(key, n, op);
                }
                let now = Instant::now();
                let mut state = b.borrow_mut();
                match op {
                    WaapiOp::Pause => {
                        if let Some(l) = state.animation_locals.get_mut(&reg_id)
                            && l.play_state == "running"
                        {
                            l.play_state = "paused".to_string();
                            l.paused_at = Some(now);
                        }
                    }
                    WaapiOp::Play => {
                        if let Some(l) = state.animation_locals.get_mut(&reg_id)
                            && l.play_state == "paused"
                        {
                            if let Some(p) = l.paused_at.take() {
                                l.paused_total += now.duration_since(p);
                            }
                            l.play_state = "running".to_string();
                        }
                        // A finished WAAPI animation is gone from
                        // the engine, so `play()` restarts it with
                        // the same spec (a fresh host id; the
                        // object keeps its identity). A finished
                        // CSS animation has no spec to replay with
                        // — `play()` leaves it finished.
                        if anim_id.is_some() {
                            let finished = state
                                .animation_locals
                                .get(&reg_id)
                                .map(|l| l.play_state == "finished")
                                .unwrap_or(false);
                            if finished
                                && let Some(spec) = state.animation_specs.get(&reg_id).cloned()
                            {
                                drop(state);
                                let new_id = host.borrow_mut().request_animate(key, spec);
                                let mut state = b.borrow_mut();
                                if let Some(new_id) = new_id {
                                    if let Some(old) = anim_id {
                                        state.animation_objects.remove(&(key, old));
                                    }
                                    state.animation_objects.insert((key, new_id), reg_id);
                                    if let Some(l) = state.animation_locals.get_mut(&reg_id) {
                                        l.play_state = "running".to_string();
                                        l.started = Instant::now();
                                        l.paused_at = None;
                                        l.paused_total = std::time::Duration::ZERO;
                                    }
                                }
                            }
                        }
                    }
                    WaapiOp::Cancel => {
                        if let Some(l) = state.animation_locals.get_mut(&reg_id) {
                            l.play_state = "idle".to_string();
                        }
                        if let Some(id) = anim_id {
                            state.animation_objects.remove(&(key, id));
                            state.animation_tombstones.insert((key, id));
                        } else if let Some(n) = &name2 {
                            state.css_animation_objects.remove(&(key, n.clone()));
                        }
                    }
                    WaapiOp::Finish => {
                        if let Some(l) = state.animation_locals.get_mut(&reg_id) {
                            l.play_state = "finished".to_string();
                            l.paused_at = None;
                        }
                    }
                    // Seek arrives only via the `currentTime`
                    // setter, never through this method loop.
                    WaapiOp::Seek(_) => {}
                }
                Ok(())
            },
        )?;
        def_method(ctx, &obj, method, f)
            .map_err(|e| rquickjs::Error::new_from_js_message("TypeError", "Animation", e))?;
    }

    let _ = (is_css, duration_ms);
    map_set(ctx, &animations, reg_id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// Create the `Animation` object for a freshly started animation
/// (WAAPI or CSS) and record its local state.
#[allow(clippy::too_many_arguments)]
fn new_animation_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
    anim_id: Option<u64>,
    name: Option<String>,
    is_css: bool,
    duration_ms: f32,
    spec: Option<AnimateSpec>,
    initial_play_state: Option<&str>,
) -> rquickjs::Result<Object<'js>> {
    let reg_id = {
        let mut state = bindings.borrow_mut();
        let id = state.next_animation_id;
        state.next_animation_id += 1;
        state.animation_locals.insert(
            id,
            AnimationLocal {
                play_state: initial_play_state.unwrap_or("running").to_string(),
                started: Instant::now(),
                duration_ms,
                paused_at: None,
                paused_total: std::time::Duration::ZERO,
                is_css,
            },
        );
        if let Some(aid) = anim_id {
            state.animation_objects.insert((key, aid), id);
        } else if let Some(n) = &name {
            state.css_animation_objects.insert((key, n.clone()), id);
        }
        if let Some(spec) = spec {
            state.animation_specs.insert(id, spec);
        }
        id
    };
    animation_object(
        ctx,
        bindings,
        key,
        anim_id,
        name,
        reg_id,
        is_css,
        duration_ms,
    )
}

fn install_element_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    element: &Object<'js>,
) -> Result<(), String> {
    // tagName: the qualified name — uppercase for HTML elements,
    // as-is for foreign elements (Stage 15, M7 Phase 1, Rec 1:
    // case matters in SVG: `foreignObject`, not `FOREIGNOBJECT`).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "tagName",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            let (tag, ns) = {
                let h = host.borrow();
                (h.tag_name(key), h.namespace_uri(key))
            };
            Ok(match tag {
                Some(t) if ns.is_none_or(|n| n.is_empty()) => js(&ctx, t.to_ascii_uppercase()),
                Some(t) => js(&ctx, t),
                None => js_null(&ctx),
            })
        },
    )?;

    // id / className / lang / hreflang: live content-attribute
    // accessors. (`hreflang`: compat round 1 — Apple's locale
    // switcher reads `link.hreflang.split("-")` for every
    // `[hreflang]` element, and the property did not exist, so
    // the read was `undefined` and `.split` threw.)
    install_attr_accessor(ctx, bindings, element, "id", "id")?;
    install_attr_accessor(ctx, bindings, element, "className", "class")?;
    install_attr_accessor(ctx, bindings, element, "lang", "lang")?;
    install_attr_accessor(ctx, bindings, element, "hreflang", "hreflang")?;

    // children: the element children only (a plain JS Array in
    // M4, like childNodes — not a live HTMLCollection).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "children",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(Value::from(Array::new(ctx.clone())?));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            // Record 129: a live `HTMLCollection`, not a snapshot
            // array.
            make_collection(&ctx, &b, "children", key, "", "")
        },
    )?;

    // content: the <template> element's `content` DocumentFragment
    // (WHATWG HTML §4.12.3, fix round 3). Only <template> has
    // one — any other element reads `null` (the property itself
    // lives on the shared element prototype; a per-tag prototype
    // split is a later refinement).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "content",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(js_null(&ctx));
            }
            if host
                .borrow()
                .tag_name(key)
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("template"))
            {
                wrap_or_null(&ctx, &b, host.borrow().template_content(key))
            } else {
                Ok(js_null(&ctx))
            }
        },
    )?;

    // attachShadow / shadowRoot (record 160, completed):
    // mode validation is WebIDL (missing/invalid mode or
    // slotAssignment is a TypeError); a second attach (or an
    // invalid host element) is NotSupportedError from the host.
    // delegatesFocus / clonable / serializable / manual slot
    // assignment are stored and honoured, not ignored.
    let b = Rc::clone(bindings);
    let attach = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let Some(opts) = options.0.as_ref().and_then(|v| v.as_object()) else {
                return Err(throw_type_error(
                    &ctx,
                    "attachShadow requires an options object with a mode",
                ));
            };
            let mode = match opts.get::<_, Value>("mode") {
                Ok(v) => match v.as_string() {
                    Some(s) => s.to_string().ok(),
                    None => None,
                },
                Err(_) => None,
            };
            let Some(mode) = mode.filter(|m| m == "open" || m == "closed") else {
                return Err(throw_type_error(
                    &ctx,
                    "attachShadow mode must be \"open\" or \"closed\"",
                ));
            };
            let slot_assignment = match opts.get::<_, Value>("slotAssignment") {
                Ok(v) if v.is_undefined() => "named".to_string(),
                Ok(v) => match v.as_string().and_then(|s| s.to_string().ok()) {
                    Some(sa) if sa == "named" || sa == "manual" => sa,
                    _ => {
                        return Err(throw_type_error(
                            &ctx,
                            "attachShadow slotAssignment must be \"named\" or \"manual\"",
                        ));
                    }
                },
                Err(_) => "named".to_string(),
            };
            let flag = |name: &str| {
                opts.get::<_, Value>(name)
                    .map(|v| v.as_bool().unwrap_or(false))
                    .unwrap_or(false)
            };
            let init = ShadowInit {
                mode,
                delegates_focus: flag("delegatesFocus"),
                clonable: flag("clonable"),
                serializable: flag("serializable"),
                slot_assignment,
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let root = host
                .borrow_mut()
                .attach_shadow(key, &init)
                .map_err(|e| throw_host_error(&ctx, e))?;
            wrap_node(&ctx, &b, root).map(Value::from)
        },
    )
    .map_err(|e| format!("attachShadow: {e}"))?;
    def_method(ctx, element, "attachShadow", attach)?;

    // shadowRoot: the open root, or null (closed / none).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "shadowRoot",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            let root = host
                .borrow()
                .shadow_root(key)
                .filter(|root| host.borrow().shadow_mode(*root).as_deref() == Some("open"));
            wrap_or_null(&ctx, &b, root)
        },
    )?;

    // Attributes. M4: `getAttribute` returns `String|null`, no
    // namespace support.
    let b = Rc::clone(bindings);
    let get_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            Ok(
                match host.borrow().get_attribute(key, &name.to_ascii_lowercase()) {
                    Some(v) => js(&ctx, v),
                    None => js_null(&ctx),
                },
            )
        },
    )
    .map_err(|e| format!("getAttribute: {e}"))?;
    def_method(ctx, element, "getAttribute", get_attr)?;

    let b = Rc::clone(bindings);
    let set_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            validate_attr_name(&ctx, &name)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let name = name.to_ascii_lowercase();
            let old = host.borrow().get_attribute(key, &name);
            if !host.borrow_mut().set_attribute(key, &name, &value) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            ce_attribute(&ctx, &b, key, &name, old.as_deref(), Some(&value));
            Ok(())
        },
    )
    .map_err(|e| format!("setAttribute: {e}"))?;
    def_method(ctx, element, "setAttribute", set_attr)?;

    let b = Rc::clone(bindings);
    let remove_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            validate_attr_name(&ctx, &name)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let name = name.to_ascii_lowercase();
            let old = host.borrow().get_attribute(key, &name);
            if !host.borrow_mut().remove_attribute(key, &name) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            ce_attribute(&ctx, &b, key, &name, old.as_deref(), None);
            Ok(())
        },
    )
    .map_err(|e| format!("removeAttribute: {e}"))?;
    def_method(ctx, element, "removeAttribute", remove_attr)?;

    let b = Rc::clone(bindings);
    let has_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<bool> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(false),
            };
            Ok(host.borrow().has_attribute(key, &name.to_ascii_lowercase()))
        },
    )
    .map_err(|e| format!("hasAttribute: {e}"))?;
    def_method(ctx, element, "hasAttribute", has_attr)?;

    // getAttributeNames() (Record 101): live attribute names in
    // source order, via the host (same list `Element.attributes`
    // reads).
    let b = Rc::clone(bindings);
    let attr_names = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let names = host.borrow().attribute_names(key);
            let arr = Array::new(ctx.clone())?;
            for (i, n) in names.into_iter().enumerate() {
                arr.set(i, n)?;
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("getAttributeNames: {e}"))?;
    def_method(ctx, element, "getAttributeNames", attr_names)?;

    // toggleAttribute(name, force?) (Record 101): flip presence
    // (or force it), returning the presence afterwards. Name
    // validation and lowercasing match `setAttribute`.
    let b = Rc::clone(bindings);
    let toggle_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              force: Opt<bool>|
              -> rquickjs::Result<bool> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            validate_attr_name(&ctx, &name)?;
            let name = name.0.to_ascii_lowercase();
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let present = host.borrow().has_attribute(key, &name);
            let old = host.borrow().get_attribute(key, &name);
            let want = force.0.unwrap_or(!present);
            if want && !present {
                if !host.borrow_mut().set_attribute(key, &name, "") {
                    return Err(throw_type_error(
                        &ctx,
                        "the element is no longer in the document",
                    ));
                }
                ce_attribute(&ctx, &b, key, &name, old.as_deref(), Some(""));
            } else if !want && present {
                if !host.borrow_mut().remove_attribute(key, &name) {
                    return Err(throw_type_error(
                        &ctx,
                        "the element is no longer in the document",
                    ));
                }
                ce_attribute(&ctx, &b, key, &name, old.as_deref(), None);
            }
            Ok(want)
        },
    )
    .map_err(|e| format!("toggleAttribute: {e}"))?;
    def_method(ctx, element, "toggleAttribute", toggle_attr)?;

    // querySelector / querySelectorAll (host does the matching with
    // the Stage-6 selector machinery; the binding never matches).
    let b = Rc::clone(bindings);
    let qs = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            wrap_or_null(&ctx, &b, host.borrow().query_selector(key, &selector))
        },
    )
    .map_err(|e| format!("querySelector: {e}"))?;
    def_method(ctx, element, "querySelector", qs)?;

    let b = Rc::clone(bindings);
    let qsa = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let keys = host.borrow().query_selector_all(key, &selector);
            let arr = Array::new(ctx.clone())?;
            for (i, k) in keys.into_iter().enumerate() {
                if let Ok(w) = wrap_node(&ctx, &b, k) {
                    arr.set(i, Value::from(w))?;
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("querySelectorAll: {e}"))?;
    def_method(ctx, element, "querySelectorAll", qsa)?;

    // classList (cached per element, so `el.classList === el.classList`).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "classList",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let id = wrapper_id_of(&ctx, &this).unwrap_or(0);
            let map = registry_map(&ctx, "classLists")?;
            let existing = map_get(&ctx, &map, id)?;
            if let Some(obj) = existing.as_object() {
                return Ok(obj.clone().into_value());
            }
            let protos = registry_map(&ctx, "prototypes")?;
            let proto: Object = protos.get("domTokenList")?;
            let list = Object::new_proto(ctx.clone(), Some(&proto))?;
            let sym = Symbol::new_global(ctx.clone(), DOMKEY_SYMBOL)?;
            list.set(sym.as_atom(), id as f64)?;
            map_set(&ctx, &map, id, Value::from(list.clone()))?;
            let _ = key;
            Ok(Value::from(list))
        },
    )?;

    // attributes (record 91): a NamedNodeMap-shaped object built
    // fresh each access (like `childNodes`, which is a fresh
    // Array): `length`, indexed + named access, `item(i)` /
    // `getNamedItem(name)`, each entry an Attr-shaped object with
    // `name` / `value` / `specified` / `ownerElement`. jQuery
    // 1.9.1's support test reads
    // `div.attributes["onsubmit"].expando` — without this the
    // read throws "cannot read property 'onsubmit' of
    // undefined" and jQuery never defines `$`. A name colliding
    // with `length` / `item` / `getNamedItem` loses to the
    // built-in below; real attribute names are not those words.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "attributes",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(Value::from(Object::new(ctx.clone())?));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Object::new(ctx.clone())?)),
            };
            let names = host.borrow().attribute_names(key);
            let map = Object::new(ctx.clone())?;
            let mut attrs: Vec<(String, Object<'js>)> = Vec::new();
            for (i, name) in names.iter().enumerate() {
                let value = host.borrow().get_attribute(key, name).unwrap_or_default();
                let attr = Object::new(ctx.clone())?;
                attr.set("name", name.clone())?;
                attr.set("value", value)?;
                attr.set("specified", true)?;
                attr.set("ownerElement", this.clone())?;
                map.set(i.to_string(), attr.clone())?;
                let _ = map.set(name.as_str(), attr.clone());
                attrs.push((name.clone(), attr));
            }
            map.set("length", names.len())?;
            let attrs = Rc::new(attrs);
            let by_index = Rc::clone(&attrs);
            let item = Function::new(
                ctx.clone(),
                move |_ctx: Ctx<'js>,
                      This(_this): This<Object<'js>>,
                      index: Coerced<i32>|
                      -> rquickjs::Result<Value<'js>> {
                    let idx = index.0;
                    if idx < 0 {
                        return Ok(js_null(&_ctx));
                    }
                    match by_index.get(idx as usize) {
                        Some((_, attr)) => Ok(Value::from(attr.clone())),
                        None => Ok(js_null(&_ctx)),
                    }
                },
            )?;
            map.set("item", item)?;
            let by_name = Rc::clone(&attrs);
            let named = Function::new(
                ctx.clone(),
                move |_ctx: Ctx<'js>,
                      This(_this): This<Object<'js>>,
                      name: Coerced<String>|
                      -> rquickjs::Result<Value<'js>> {
                    let lower = name.to_ascii_lowercase();
                    match by_name
                        .iter()
                        .find(|(n, _)| n == &*name || n == &lower)
                        .map(|(_, attr)| attr.clone())
                    {
                        Some(attr) => Ok(Value::from(attr)),
                        None => Ok(js_null(&_ctx)),
                    }
                },
            )?;
            map.set("getNamedItem", named)?;
            Ok(Value::from(map))
        },
    )?;

    // style (cached per element, like classList).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "style",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let id = wrapper_id_of(&ctx, &this).unwrap_or(0);
            let map = registry_map(&ctx, "styles")?;
            let existing = map_get(&ctx, &map, id)?;
            if let Some(obj) = existing.as_object() {
                return Ok(obj.clone().into_value());
            }
            let protos = registry_map(&ctx, "prototypes")?;
            let proto: Object = protos.get("styleDeclaration")?;
            let decl = Object::new_proto(ctx.clone(), Some(&proto))?;
            let sym = Symbol::new_global(ctx.clone(), DOMKEY_SYMBOL)?;
            decl.set(sym.as_atom(), id as f64)?;
            // Record 129: wrap the declaration in the style Proxy
            // (`install_style_helpers`) so IDL attribute access
            // (`style.color`, `style['background-blend-mode']`)
            // routes through the host style text live.
            let reg = registry(&ctx)?;
            let factory: Function = reg.get("styleFactory")?;
            let proxy: Object = factory.call((id as f64, decl.clone()))?;
            map_set(&ctx, &map, id, Value::from(proxy.clone()))?;
            let _ = key;
            Ok(Value::from(proxy))
        },
    )?;

    // innerHTML (fragment parse, scripts inert — via the host).
    let b = Rc::clone(bindings);
    let get_html =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, ""));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(match host.borrow().inner_html(key) {
                Some(h) => js(&ctx, h),
                None => js(&ctx, ""),
            })
        };
    let b = Rc::clone(bindings);
    let set_html = move |ctx: Ctx<'js>,
                         This(this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let html = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        // Record 156: old children disconnect, new children
        // upgrade + connect.
        let old_children = host.borrow().children(key);
        if !host.borrow_mut().set_inner_html(key, &html) {
            return Err(throw_type_error(
                &ctx,
                "the element is no longer in the document",
            ));
        }
        for child in old_children {
            ce_removed(&ctx, &b, child);
        }
        ce_subtree(&ctx, &b, key, false);
        Ok(())
    };
    def_accessor(ctx, element, "innerHTML", get_html, set_html)?;

    // insertAdjacentHTML(position, html) (site-compat round,
    // example.com's s.js): parse the fragment in the right
    // context and insert it adjacent to this element. An invalid
    // position is a SyntaxError (WHATWG); a stale element is a
    // TypeError, like the innerHTML setter.
    let b = Rc::clone(bindings);
    let iah = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              position: Coerced<String>,
              html: Coerced<String>|
              -> rquickjs::Result<()> {
            let pos = position.to_ascii_lowercase();
            if !matches!(
                pos.as_str(),
                "beforebegin" | "afterbegin" | "beforeend" | "afterend"
            ) {
                return Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    "invalid insertAdjacentHTML position",
                ));
            }
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if !host.borrow_mut().insert_adjacent_html(key, &pos, &html) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            // Record 156: the new nodes may be siblings
            // (beforebegin/afterend), so sync from the parent
            // when there is one.
            let scope = host.borrow().parent(key).unwrap_or(key);
            ce_subtree(&ctx, &b, scope, false);
            Ok(())
        },
    )
    .map_err(|e| format!("insertAdjacentHTML: {e}"))?;
    def_method(ctx, element, "insertAdjacentHTML", iah)?;

    // prepend(...nodes) (site-compat round, example.com's s.js):
    // insert each argument before the first child, in order.
    // A Node argument is moved (never duplicated); a string
    // becomes a text node. The anchor is the ORIGINAL first
    // child, so the order is kept even when a prepended node was
    // already a child.
    let b = Rc::clone(bindings);
    let prepend = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let mut nodes: Vec<DomKey> = Vec::with_capacity(args.len());
            for arg in args.iter() {
                let is_node = arg
                    .as_object()
                    .and_then(|o| wrapper_id_of(&ctx, o))
                    .is_some();
                if is_node {
                    nodes.push(node_arg(&ctx, &b, arg)?);
                } else {
                    let text = to_dom_string(&ctx, arg)?;
                    let key = host
                        .borrow_mut()
                        .create_text_node(&text)
                        .ok_or_else(|| throw_type_error(&ctx, "could not create a text node"))?;
                    nodes.push(key);
                }
            }
            let first = host.borrow().children(parent).into_iter().next();
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            // Observer record: one coalesced insertion record
            // for the whole argument run.
            host.borrow_mut()
                .insert_nodes(parent, first, &nodes)
                .map_err(|e| throw_host_error(&ctx, e))?;
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("prepend: {e}"))?;
    def_method(ctx, element, "prepend", prepend)?;

    // ParentNode.append(...nodes) (Record 101): insert each
    // argument after the last child, in order. A Node argument is
    // moved; a string becomes a text node.
    let b = Rc::clone(bindings);
    let append = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let nodes = nodes_from_args(&ctx, &b, &host, &args)?;
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            host.borrow_mut()
                .insert_nodes(parent, None, &nodes)
                .map_err(|e| throw_host_error(&ctx, e))?;
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("append: {e}"))?;
    def_method(ctx, element, "append", append)?;

    // ParentNode.replaceChildren(...nodes) (observer record):
    // replace all children with the argument run as one
    // observer-visible replacement.
    let b = Rc::clone(bindings);
    let replace_children = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let parent = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let nodes = nodes_from_args(&ctx, &b, &host, &args)?;
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            host.borrow_mut()
                .replace_all_children(parent, &nodes)
                .map_err(|e| throw_host_error(&ctx, e))?;
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("replaceChildren: {e}"))?;
    def_method(ctx, element, "replaceChildren", replace_children)?;

    // ChildNode.before(...nodes) (Record 101): insert each
    // argument before this node, in order. No parent means no-op;
    // an argument that IS this node is skipped (spec: "if node
    // is context object, continue").
    let b = Rc::clone(bindings);
    let before = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(parent) = host.borrow().parent(key) else {
                return Ok(());
            };
            let nodes = nodes_from_args(&ctx, &b, &host, &args)?;
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .filter(|n| **n != key)
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            for node in nodes {
                if node == key {
                    continue;
                }
                host.borrow_mut()
                    .insert_before(parent, node, Some(key))
                    .map_err(|e| throw_host_error(&ctx, e))?;
            }
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("before: {e}"))?;
    def_method(ctx, element, "before", before)?;

    // ChildNode.after(...nodes) (Record 101): insert each
    // argument after this node, in order. The anchor is the
    // sibling captured BEFORE any insert, so the order is kept.
    let b = Rc::clone(bindings);
    let after = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(parent) = host.borrow().parent(key) else {
                return Ok(());
            };
            let kids = host.borrow().children(parent);
            let anchor = kids
                .iter()
                .position(|k| *k == key)
                .and_then(|i| kids.get(i + 1).copied());
            let nodes = nodes_from_args(&ctx, &b, &host, &args)?;
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .filter(|n| **n != key)
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            for node in nodes {
                if node == key {
                    continue;
                }
                host.borrow_mut()
                    .insert_before(parent, node, anchor)
                    .map_err(|e| throw_host_error(&ctx, e))?;
            }
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("after: {e}"))?;
    def_method(ctx, element, "after", after)?;

    // ChildNode.replaceWith(...nodes) (Record 101): insert each
    // argument before this node, then remove this node. No parent
    // means no-op.
    let b = Rc::clone(bindings);
    let replace_with = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(parent) = host.borrow().parent(key) else {
                return Ok(());
            };
            let nodes = nodes_from_args(&ctx, &b, &host, &args)?;
            let moved: Vec<(DomKey, bool)> = nodes
                .iter()
                .filter(|n| **n != key)
                .map(|n| (*n, key_is_connected(&b, *n)))
                .collect();
            for node in nodes {
                if node == key {
                    continue;
                }
                host.borrow_mut()
                    .insert_before(parent, node, Some(key))
                    .map_err(|e| throw_host_error(&ctx, e))?;
            }
            host.borrow_mut()
                .remove_child(parent, key)
                .map_err(|e| throw_host_error(&ctx, e))?;
            for (node, was) in moved {
                ce_subtree(&ctx, &b, node, was);
            }
            ce_removed(&ctx, &b, key);
            Ok(())
        },
    )
    .map_err(|e| format!("replaceWith: {e}"))?;
    def_method(ctx, element, "replaceWith", replace_with)?;

    // insertAdjacentElement(position, element) (Record 101):
    // beforebegin / afterbegin / beforeend / afterend. Returns
    // the element, or null when beforebegin / afterend has no
    // parent; an invalid position is a SyntaxError. Inserting the
    // element next to itself is a no-op (the host's insert would
    // detach-then-reinsert it; the spec's self-insert is a no-op).
    let b = Rc::clone(bindings);
    let iae = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              position: Coerced<String>,
              element: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let el_key = node_arg(&ctx, &b, &element)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if el_key == key {
                return wrap_or_null(&ctx, &b, Some(el_key));
            }
            let pos = position.0.as_str();
            let was_connected = key_is_connected(&b, el_key);
            match pos {
                "beforebegin" | "afterend" => {
                    let Some(parent) = host.borrow().parent(key) else {
                        return Ok(js_null(&ctx));
                    };
                    let anchor = if pos == "beforebegin" {
                        Some(key)
                    } else {
                        let kids = host.borrow().children(parent);
                        kids.iter()
                            .position(|k| *k == key)
                            .and_then(|i| kids.get(i + 1).copied())
                    };
                    host.borrow_mut()
                        .insert_before(parent, el_key, anchor)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                "afterbegin" => {
                    let first = host.borrow().children(key).into_iter().next();
                    host.borrow_mut()
                        .insert_before(key, el_key, first)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                "beforeend" => {
                    host.borrow_mut()
                        .append_child(key, el_key)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                _ => {
                    return Err(throw_dom(
                        &ctx,
                        "SyntaxError",
                        &format!("insertAdjacentElement: invalid position {pos:?}"),
                    ));
                }
            }
            ce_subtree(&ctx, &b, el_key, was_connected);
            wrap_or_null(&ctx, &b, Some(el_key))
        },
    )
    .map_err(|e| format!("insertAdjacentElement: {e}"))?;
    def_method(ctx, element, "insertAdjacentElement", iae)?;

    // insertAdjacentText(position, text) (Record 101): the same
    // four positions, creating one text node. An empty string
    // inserts nothing (spec: return, no node). Returns undefined.
    let b = Rc::clone(bindings);
    let iat = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              position: Coerced<String>,
              text: Coerced<String>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let pos = position.0.as_str();
            if !matches!(pos, "beforebegin" | "afterbegin" | "beforeend" | "afterend") {
                return Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    &format!("insertAdjacentText: invalid position {pos:?}"),
                ));
            }
            if text.0.is_empty() {
                return Ok(());
            }
            let text_key = host
                .borrow_mut()
                .create_text_node(&text.0)
                .ok_or_else(|| throw_type_error(&ctx, "could not create a text node"))?;
            match pos {
                "beforebegin" | "afterend" => {
                    let Some(parent) = host.borrow().parent(key) else {
                        return Ok(());
                    };
                    let anchor = if pos == "beforebegin" {
                        Some(key)
                    } else {
                        let kids = host.borrow().children(parent);
                        kids.iter()
                            .position(|k| *k == key)
                            .and_then(|i| kids.get(i + 1).copied())
                    };
                    host.borrow_mut()
                        .insert_before(parent, text_key, anchor)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                "afterbegin" => {
                    let first = host.borrow().children(key).into_iter().next();
                    host.borrow_mut()
                        .insert_before(key, text_key, first)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                "beforeend" => {
                    host.borrow_mut()
                        .append_child(key, text_key)
                        .map_err(|e| throw_host_error(&ctx, e))?;
                }
                _ => {
                    return Err(throw_dom(
                        &ctx,
                        "SyntaxError",
                        &format!("insertAdjacentText: invalid position {pos:?}"),
                    ));
                }
            }
            Ok(())
        },
    )
    .map_err(|e| format!("insertAdjacentText: {e}"))?;
    def_method(ctx, element, "insertAdjacentText", iat)?;

    // click(): run the synthetic click activation steps — a
    // `MouseEvent` click (a plain `Event('click')` does NOT
    // trigger activation, "basic with wrong event class").
    // A disabled control's `click()` does nothing at all
    // (HTML: "if the element is disabled, return").
    let b = Rc::clone(bindings);
    let click = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let id = wrapper_id_of(&ctx, &this)
                .ok_or_else(|| throw_type_error(&ctx, "called on a non-Element object"))?;
            if let Ok(host) = host_of(&b)
                && host.borrow().is_disabled(key)
            {
                return Ok(());
            }
            let event: Object =
                ctx.eval("new MouseEvent('click', { bubbles: true, cancelable: true })")?;
            let _ = key;
            dispatch_to_target(&ctx, &b, id, &event, "click")?;
            Ok(())
        },
    )
    .map_err(|e| format!("click: {e}"))?;
    def_method(ctx, element, "click", click)?;

    // Geometry reads (wave 2b, Rec 7): force a synchronous layout
    // flush through the host first, then read the box. This is the
    // ONLY sanctioned synchronous cross-thread call in the design;
    // a read/write loop therefore flushes once per iteration (layout
    // thrash, by design — the host counts forced flushes so it is
    // measurable), while batched writes flush once. A stale key
    // throws `TypeError`; no layout tree yet (or a dead layout
    // actor) yields a zero rect rather than a throw.
    let b = Rc::clone(bindings);
    let rect = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Object<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let g = host
                .borrow_mut()
                .geometry(key)
                .unwrap_or(crate::host::Geometry {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                });
            let out = Object::new(ctx.clone())?;
            out.set("x", g.x)?;
            out.set("y", g.y)?;
            out.set("width", g.width)?;
            out.set("height", g.height)?;
            out.set("top", g.y)?;
            out.set("left", g.x)?;
            out.set("right", g.x + g.width)?;
            out.set("bottom", g.y + g.height)?;
            Ok(out)
        },
    )
    .map_err(|e| format!("getBoundingClientRect: {e}"))?;
    def_method(ctx, element, "getBoundingClientRect", rect)?;

    // SVG geometry (record 182): getBBox /
    // getComputedTextLength. Spec puts these on
    // SVGGraphicsElement / SVGTextContentElement; Pluto has
    // one Element prototype, so they live here and answer a
    // zero box / 0 for non-SVG elements. The box includes
    // the element's own transform (documented deviation in
    // pluto-paint svg_element_bbox).
    let b = Rc::clone(bindings);
    let bbox = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Object<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let g = host
                .borrow_mut()
                .svg_geometry(key)
                .map(|(g, _)| g)
                .unwrap_or(crate::host::Geometry {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                });
            let out = Object::new(ctx.clone())?;
            out.set("x", g.x)?;
            out.set("y", g.y)?;
            out.set("width", g.width)?;
            out.set("height", g.height)?;
            Ok(out)
        },
    )
    .map_err(|e| format!("getBBox: {e}"))?;
    def_method(ctx, element, "getBBox", bbox)?;
    let b = Rc::clone(bindings);
    let text_length = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(host
                .borrow_mut()
                .svg_geometry(key)
                .and_then(|(_, length)| length)
                .unwrap_or(0.0))
        },
    )
    .map_err(|e| format!("getComputedTextLength: {e}"))?;
    def_method(ctx, element, "getComputedTextLength", text_length)?;

    // offsetWidth / offsetHeight: border-box size, rounded to whole
    // CSS pixels per spec (integer layout pixels).
    for (prop, is_width) in [("offsetWidth", true), ("offsetHeight", false)] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            element,
            prop,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                    return Ok(0.0);
                };
                let host = match host_of(&b) {
                    Ok(h) => h,
                    Err(_) => return Ok(0.0),
                };
                Ok(match host.borrow_mut().geometry(key) {
                    Some(g) => {
                        if is_width {
                            g.width.round()
                        } else {
                            g.height.round()
                        }
                    }
                    None => 0.0,
                })
            },
        )?;
    }

    // Layout metrics (record 102): clientWidth / clientHeight /
    // scrollWidth / scrollHeight / offsetTop / offsetLeft /
    // offsetParent / scrollTop / scrollLeft, from the host's
    // `box_metrics` (one forced layout flush, like
    // `getBoundingClientRect`). Integer-valued reads round per
    // spec; scroll offsets are fractional. A stale key or an
    // element with no box (`display: none`) reads 0 / null.
    // One layout-metrics field reader (record 102): a plain fn
    // pointer so the table below stays a uniform array.
    type MetricReader = fn(&BoxMetrics) -> f64;
    let metric_getters: [(&str, MetricReader); 6] = [
        ("clientWidth", |m: &BoxMetrics| m.client_width),
        ("clientHeight", |m: &BoxMetrics| m.client_height),
        ("scrollWidth", |m: &BoxMetrics| m.scroll_width),
        ("scrollHeight", |m: &BoxMetrics| m.scroll_height),
        ("offsetTop", |m: &BoxMetrics| m.offset_top),
        ("offsetLeft", |m: &BoxMetrics| m.offset_left),
    ];
    for (prop, read) in metric_getters {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            element,
            prop,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                let Some(m) = metrics_for(&ctx, &b, &this)? else {
                    return Ok(0.0);
                };
                Ok(read(&m).round())
            },
        )?;
    }

    // offsetParent: the nearest positioned ancestor's wrapper,
    // `<body>` when none, `null` for `<body>` / `<html>` /
    // `position: fixed` / no box.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "offsetParent",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(m) = metrics_for(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            match m.offset_parent {
                Some(parent) => Ok(wrap_node(&ctx, &b, parent)?.into_value()),
                None => Ok(js_null(&ctx)),
            }
        },
    )?;

    // scrollTop / scrollLeft: read-write accessors, via
    // `set_scroll_axis` (clamp, non-finite ignored, root routes
    // to the viewport).
    for (prop, is_top) in [("scrollTop", true), ("scrollLeft", false)] {
        let b = Rc::clone(bindings);
        let get = move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
            let Some(m) = metrics_for(&ctx, &b, &this)? else {
                return Ok(0.0);
            };
            Ok(if is_top { m.scroll_top } else { m.scroll_left })
        };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let v = f64::from_js(&ctx, value).unwrap_or(f64::NAN);
            set_scroll_axis(&ctx, &b, &this, v, is_top)
        };
        def_accessor(ctx, element, prop, get, set)?;
    }

    // scrollTo(options | x, y) / scrollBy(options | x, y)
    // (record 102): absolute / relative scroll, clamped to the
    // scrollable range; `<html>` / `<body>` scroll the viewport.
    for (name, is_by) in [("scrollTo", false), ("scrollBy", true)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Object<'js>>,
                  arg0: Value<'js>,
                  arg1: Opt<Value<'js>>|
                  -> rquickjs::Result<()> {
                let (left, top) = parse_scroll_args(&ctx, &arg0, arg1.0.as_ref());
                let key = dom_key_of_this(&ctx, &b, &this)?;
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let mut host = host.borrow_mut();
                let Some(m) = host.box_metrics(key) else {
                    return Ok(());
                };
                let new_x = left
                    .map(|v| if is_by { m.scroll_left + v } else { v })
                    .unwrap_or(m.scroll_left);
                let new_y = top
                    .map(|v| if is_by { m.scroll_top + v } else { v })
                    .unwrap_or(m.scroll_top);
                let x = new_x.clamp(0.0, (m.scroll_width - m.client_width).max(0.0));
                let y = new_y.clamp(0.0, (m.scroll_height - m.client_height).max(0.0));
                let is_root = host.document_element() == Some(key) || host.body() == Some(key);
                if is_root {
                    host.request_viewport_scroll(x, y);
                } else {
                    host.set_scroll_offset(key, x, y);
                }
                Ok(())
            },
        )
        .map_err(|e| format!("{name}: {e}"))?;
        def_method(ctx, element, name, f)?;
    }

    // scrollIntoView(options?) (record 102): scroll every
    // scrollable ancestor (and finally the viewport) just enough
    // to bring the element into view, per the `block` / `inline`
    // modes. Layout positions are scroll-independent, so the
    // whole walk reads the original metrics and applies the new
    // offsets at the end; `behavior` is accepted and treated as
    // instant.
    let b = Rc::clone(bindings);
    let siv = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let (block, inline) = parse_scroll_into_view_options(&ctx, options.0.as_ref());
            let mut host = host.borrow_mut();
            let Some(m0) = host.box_metrics(key) else {
                return Ok(());
            };
            let doc_el = host.document_element();
            // Walk the ancestors, nearest first, accumulating the
            // scroll offsets of the containers between the element
            // and each ancestor (layout rel = stored difference +
            // those offsets, per axis). `<html>` is the viewport
            // step, not a container step.
            let mut pending: Vec<(DomKey, f64, f64)> = Vec::new();
            let mut sum_top = 0.0f64;
            let mut sum_left = 0.0f64;
            let mut cur = host.parent(key);
            while let Some(anc) = cur {
                if Some(anc) == doc_el {
                    break;
                }
                let Some(ma) = host.box_metrics(anc) else {
                    break;
                };
                let rel_top = (m0.y - ma.y - ma.border_top) + ma.scroll_top + sum_top;
                let rel_left = (m0.x - ma.x - ma.border_left) + ma.scroll_left + sum_left;
                let max_top = (ma.scroll_height - ma.client_height).max(0.0);
                let max_left = (ma.scroll_width - ma.client_width).max(0.0);
                let new_top = scroll_into_view_axis(
                    rel_top,
                    m0.height,
                    ma.scroll_top,
                    ma.client_height,
                    max_top,
                    block,
                );
                let new_left = scroll_into_view_axis(
                    rel_left,
                    m0.width,
                    ma.scroll_left,
                    ma.client_width,
                    max_left,
                    inline,
                );
                if (new_top - ma.scroll_top).abs() > f64::EPSILON
                    || (new_left - ma.scroll_left).abs() > f64::EPSILON
                {
                    pending.push((anc, new_left, new_top));
                }
                sum_top += ma.scroll_top;
                sum_left += ma.scroll_left;
                cur = host.parent(anc);
            }
            // The viewport: the element's document position is its
            // stored position plus every ancestor's scroll offset
            // (including `<html>`'s, which is the viewport scroll).
            let (vw, vh) = b.borrow().viewport.get();
            if let Some(mh) = doc_el.and_then(|d| host.box_metrics(d)) {
                let doc_y = m0.y + sum_top + mh.scroll_top;
                let doc_x = m0.x + sum_left + mh.scroll_left;
                let max_y = (mh.scroll_height - mh.client_height).max(0.0);
                let max_x = (mh.scroll_width - mh.client_width).max(0.0);
                let new_y =
                    scroll_into_view_axis(doc_y, m0.height, mh.scroll_top, vh as f64, max_y, block);
                let new_x = scroll_into_view_axis(
                    doc_x,
                    m0.width,
                    mh.scroll_left,
                    vw as f64,
                    max_x,
                    inline,
                );
                if (new_y - mh.scroll_top).abs() > f64::EPSILON
                    || (new_x - mh.scroll_left).abs() > f64::EPSILON
                {
                    host.request_viewport_scroll(new_x, new_y);
                }
            }
            for (anc, x, y) in pending {
                host.set_scroll_offset(anc, x, y);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("scrollIntoView: {e}"))?;
    def_method(ctx, element, "scrollIntoView", siv)?;

    // innerText (record 102): the rendered text — whitespace
    // collapsed, block boundaries as newlines, `display: none`
    // subtrees and script/style contents skipped. Unlike
    // `textContent`, this is what the user sees.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "innerText",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, ""));
            };
            let Ok(host) = host_of(&b) else {
                return Ok(js(&ctx, ""));
            };
            Ok(js(&ctx, inner_text_of(&host, key)))
        },
    )?;

    // dataset: a cached per-element Proxy object (see
    // `install_dataset_helpers`); reads/writes go through the
    // `data-*` attributes live.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        element,
        "dataset",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let id = wrapper_id_of(&ctx, &this).unwrap_or(0);
            let map = registry_map(&ctx, "datasets")?;
            let existing = map_get(&ctx, &map, id)?;
            if let Some(obj) = existing.as_object() {
                return Ok(obj.clone().into_value());
            }
            let reg = registry(&ctx)?;
            let factory: Function = reg.get("datasetFactory")?;
            let dataset: Value = factory.call((id as f64,))?;
            map_set(&ctx, &map, id, dataset.clone())?;
            let _ = key;
            Ok(dataset)
        },
    )?;

    // matches(selector): host-side selector test over the document.
    let b = Rc::clone(bindings);
    let matches = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<bool> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            Ok(matches_selector(&ctx, &b, key, &selector))
        },
    )
    .map_err(|e| format!("matches: {e}"))?;
    def_method(ctx, element, "matches", matches)?;

    // closest(selector): the nearest ancestor-or-self matching the
    // selector (element ancestors only — the document node never
    // matches an element selector).
    let b = Rc::clone(bindings);
    let closest = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let mut cur = Some(dom_key_of_this(&ctx, &b, &this)?);
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            while let Some(key) = cur {
                if host.borrow().node_type(key) == Some(1)
                    && matches_selector(&ctx, &b, key, &selector)
                {
                    return wrap_or_null(&ctx, &b, Some(key));
                }
                cur = host.borrow().parent(key);
            }
            Ok(js_null(&ctx))
        },
    )
    .map_err(|e| format!("closest: {e}"))?;
    def_method(ctx, element, "closest", closest)?;

    // getElementsByTagName / getElementsByClassName /
    // getElementsByName: fresh snapshot arrays per access (M4: not
    // live HTMLCollections — documented in the module header).
    // Implemented through the host's `query_selector_all`, so the
    // matcher stays host-side.
    let b = Rc::clone(bindings);
    let by_tag = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              tag: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            // Record 129: a live `HTMLCollection` (the host walk
            // matches case-insensitively, so the raw tag goes in).
            make_collection(&ctx, &b, "tag", key, &tag, "")
        },
    )
    .map_err(|e| format!("getElementsByTagName: {e}"))?;
    def_method(ctx, element, "getElementsByTagName", by_tag)?;

    let b = Rc::clone(bindings);
    let by_class = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              classes: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            if classes.split_ascii_whitespace().next().is_none() {
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            // Record 129: a live `HTMLCollection`.
            make_collection(&ctx, &b, "class", key, &classes, "")
        },
    )
    .map_err(|e| format!("getElementsByClassName: {e}"))?;
    def_method(ctx, element, "getElementsByClassName", by_class)?;

    let b = Rc::clone(bindings);
    let by_name = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
            let selector = format!("[name=\"{escaped}\"]");
            elements_array(&ctx, &b, host.borrow().query_selector_all(key, &selector))
        },
    )
    .map_err(|e| format!("getElementsByName: {e}"))?;
    def_method(ctx, element, "getElementsByName", by_name)?;

    // getElementsByTagNameNS(namespace, localName) (record 129):
    // the element-scoped form, same host walk as the document
    // form above.
    let b = Rc::clone(bindings);
    let by_tag_ns = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              ns: Coerced<String>,
              local: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            // Record 129: a live `HTMLCollection`.
            make_collection(&ctx, &b, "tagNS", key, &local, &ns)
        },
    )
    .map_err(|e| format!("getElementsByTagNameNS: {e}"))?;
    def_method(ctx, element, "getElementsByTagNameNS", by_tag_ns)?;

    // Form element APIs + validation + FormData (Stage 13 Rec 5/7/8).
    crate::bindings::forms::install_form_methods(ctx, bindings, element)?;

    // Web Animations API (M6 Phase 3, Rec 11): `Element.animate`
    // queues the animation with the host (the tab thread starts it
    // in the engine on the next tick) and returns an `Animation`
    // object; `getAnimations` returns the running animations for
    // this element (WAAPI by id, CSS by name).
    let b = Rc::clone(bindings);
    let animate = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              keyframes: Value<'js>,
              options: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if !host.borrow().validate(key) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            let steps = parse_keyframes(&ctx, &keyframes)?;
            let mut spec = parse_animate_options(&ctx, &options.0)?;
            spec.steps = steps;
            let duration_ms = spec.duration_ms;
            let anim_id = host.borrow_mut().request_animate(key, spec.clone());
            let obj = match anim_id {
                Some(id) => new_animation_object(
                    &ctx,
                    &b,
                    key,
                    Some(id),
                    None,
                    false,
                    duration_ms,
                    Some(spec),
                    None,
                )?,
                // No host: a stillborn Animation whose playState
                // is "idle" (it never runs anywhere).
                None => new_animation_object(
                    &ctx,
                    &b,
                    key,
                    None,
                    None,
                    false,
                    duration_ms,
                    Some(spec),
                    Some("idle"),
                )?,
            };
            Ok(Value::from(obj))
        },
    )
    .map_err(|e| format!("animate: {e}"))?;
    def_method(ctx, element, "animate", animate)?;

    let b = Rc::clone(bindings);
    let get_anims = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let infos: Vec<AnimationInfo> = host.borrow().get_animations(key);
            let arr = Array::new(ctx.clone())?;
            let mut i = 0usize;
            for info in infos {
                // A cancelled WAAPI animation stays reported by
                // the host until the tab thread drains the cancel
                // — the tombstone keeps `getAnimations` from
                // resurrecting it in between.
                if let Some(id) = info.id
                    && b.borrow().animation_tombstones.contains(&(key, id))
                {
                    continue;
                }
                let obj = match (info.id, info.name) {
                    (Some(id), _) => {
                        let reg_id = b.borrow().animation_objects.get(&(key, id)).copied();
                        match reg_id {
                            Some(reg_id) => {
                                // Refresh the local playState from
                                // the host's finished flag.
                                if info.finished
                                    && let Some(l) =
                                        b.borrow_mut().animation_locals.get_mut(&reg_id)
                                {
                                    l.play_state = "finished".to_string();
                                }
                                animation_object(
                                    &ctx,
                                    &b,
                                    key,
                                    Some(id),
                                    None,
                                    reg_id,
                                    false,
                                    f32::INFINITY,
                                )?
                            }
                            None => new_animation_object(
                                &ctx,
                                &b,
                                key,
                                Some(id),
                                None,
                                false,
                                f32::INFINITY,
                                None,
                                None,
                            )?,
                        }
                    }
                    (None, Some(name)) => {
                        let reg_id = b
                            .borrow()
                            .css_animation_objects
                            .get(&(key, name.clone()))
                            .copied();
                        match reg_id {
                            Some(reg_id) => animation_object(
                                &ctx,
                                &b,
                                key,
                                None,
                                Some(name),
                                reg_id,
                                true,
                                f32::INFINITY,
                            )?,
                            None => new_animation_object(
                                &ctx,
                                &b,
                                key,
                                None,
                                Some(name),
                                true,
                                f32::INFINITY,
                                None,
                                None,
                            )?,
                        }
                    }
                    (None, None) => continue,
                };
                arr.set(i, Value::from(obj))?;
                i += 1;
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("getAnimations: {e}"))?;
    def_method(ctx, element, "getAnimations", get_anims)?;

    Ok(())
}

/// `HTMLImageElement` methods (Stage 12 Rec 7). The prototype
/// chains off `Element.prototype`; only `<img>` wrappers reach it
/// (see `wrap_node`). `src` writes go through the host's
/// `request_image` hook — the shell decodes via the Stage 11 store
/// and reports back with `TabJs::notify_image_loaded` /
/// `notify_image_failed`, which fire `load` / `error` here.
fn install_image_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    image: &Object<'js>,
) -> Result<(), String> {
    // src (getter: the resolved URL; setter: record + ask the host
    // to fetch/decode).
    let b = Rc::clone(bindings);
    let get_src =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, ""));
            };
            if let Some(state) = b.borrow().image_states.get(&key)
                && !state.current_src.is_empty()
            {
                return Ok(js(&ctx, state.current_src.clone()));
            }
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(match host.borrow().get_attribute(key, "src") {
                Some(v) => js(&ctx, resolve_url(&b, &v)),
                None => js(&ctx, ""),
            })
        };
    let b = Rc::clone(bindings);
    let set_src = move |ctx: Ctx<'js>,
                        This(this): This<Object<'js>>,
                        value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let src = to_dom_string(&ctx, &value)?;
        set_image_src(&ctx, &b, key, &src)
    };
    def_accessor(ctx, image, "src", get_src, set_src)?;

    // loading (Record 119): reflects the content attribute,
    // limited to the known values — "lazy" when the attribute
    // says so (ASCII case-insensitive, like the scanner), "eager"
    // otherwise (absent, invalid, or explicitly eager — the
    // missing-value default per the HTML spec). The setter writes
    // the attribute through, so `set_image_src` sees it below.
    let b = Rc::clone(bindings);
    let get_loading =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, "eager"));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "eager")),
            };
            let value = host
                .borrow()
                .get_attribute(key, "loading")
                .map(|v| {
                    if v.trim().eq_ignore_ascii_case("lazy") {
                        "lazy".to_string()
                    } else {
                        "eager".to_string()
                    }
                })
                .unwrap_or_else(|| "eager".to_string());
            Ok(js(&ctx, value))
        };
    let b = Rc::clone(bindings);
    let set_loading = move |ctx: Ctx<'js>,
                            This(this): This<Object<'js>>,
                            value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let text = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        if !host.borrow_mut().set_attribute(key, "loading", &text) {
            return Err(throw_type_error(
                &ctx,
                "the element is no longer in the document",
            ));
        }
        Ok(())
    };
    def_accessor(ctx, image, "loading", get_loading, set_loading)?;

    // currentSrc (the resolved URL of the current request, "" if none).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        image,
        "currentSrc",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, ""));
            };
            if let Some(state) = b.borrow().image_states.get(&key) {
                return Ok(js(&ctx, state.current_src.clone()));
            }
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(match host.borrow().get_attribute(key, "src") {
                Some(v) => js(&ctx, resolve_url(&b, &v)),
                None => js(&ctx, ""),
            })
        },
    )?;

    // complete / naturalWidth / naturalHeight (from the load state
    // the shell reports; 0 / false until a load completes).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        image,
        "complete",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(false);
            };
            Ok(b.borrow()
                .image_states
                .get(&key)
                .map(|s| s.complete)
                .unwrap_or(false))
        },
    )?;
    for (prop, is_width) in [("naturalWidth", true), ("naturalHeight", false)] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            image,
            prop,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
                let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                    return Ok(0.0);
                };
                Ok(b.borrow()
                    .image_states
                    .get(&key)
                    .map(|s| if is_width { s.width } else { s.height } as f64)
                    .unwrap_or(0.0))
            },
        )?;
    }

    // width / height: reflect the content attributes (0 when absent).
    for prop in ["width", "height"] {
        install_attr_int_accessor(ctx, bindings, image, prop)?;
    }
    Ok(())
}

/// An integer content-attribute accessor (`width`, `height` on
/// `HTMLImageElement`): reads the attribute as a number, writes it
/// back as a decimal string.
fn install_attr_int_accessor<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    proto: &Object<'js>,
    prop: &str,
) -> Result<(), String> {
    let attr = prop.to_string();
    let b = Rc::clone(bindings);
    let a = attr.clone();
    let get = move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
        let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
            return Ok(0.0);
        };
        let host = match host_of(&b) {
            Ok(h) => h,
            Err(_) => return Ok(0.0),
        };
        Ok(host
            .borrow()
            .get_attribute(key, &a)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0))
    };
    let b = Rc::clone(bindings);
    let set = move |ctx: Ctx<'js>,
                    This(this): This<Object<'js>>,
                    value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let n = to_dom_string(&ctx, &value)?.parse::<f64>().unwrap_or(0.0);
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        if !host
            .borrow_mut()
            .set_attribute(key, &attr, &format!("{}", n as u64))
        {
            return Err(throw_type_error(
                &ctx,
                "the element is no longer in the document",
            ));
        }
        Ok(())
    };
    def_accessor(ctx, proto, prop, get, set)
}

/// Set an image's `src`: write the attribute, resolve the URL
/// against the document base, ask the host to fetch/decode it, and
/// reset the load state to "not loaded". The `load` / `error`
/// event fires later, from the shell's report
/// (`fire_image_event`). Record 119: when the element is marked
/// `loading="lazy"` (attribute or the `loading` IDL property),
/// the fetch is NOT requested here — the tab thread's lazy sweep
/// owns it from here on and fetches only when the image nears
/// the viewport. An image whose fetch already started (eager
/// `src` set before `loading="lazy"`) keeps loading; nothing
/// here cancels in-flight work.
fn set_image_src(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    src: &str,
) -> rquickjs::Result<()> {
    let host = host_of(state).map_err(|e| throw_type_error(ctx, &e))?;
    if !host.borrow_mut().set_attribute(key, "src", src) {
        return Err(throw_type_error(
            ctx,
            "the element is no longer in the document",
        ));
    }
    let resolved = resolve_url(state, src);
    let base = host.borrow().document_url().unwrap_or_default();
    let is_lazy = host
        .borrow()
        .get_attribute(key, "loading")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
    if !is_lazy {
        host.borrow_mut().request_image(&resolved, &base);
    }
    state.borrow_mut().image_states.insert(
        key,
        ImageLoadState {
            current_src: resolved,
            complete: false,
            width: 0,
            height: 0,
        },
    );
    Ok(())
}

/// Fire a `load` or `error` event on an image element (called by
/// `TabJs::notify_image_loaded` / `notify_image_failed` when the
/// shell's Stage 11 store reports the outcome). Updates the load
/// state first, then dispatches to listeners, then calls the
/// `onload` / `onerror` property handler if one is set.
pub fn fire_image_event<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    kind: &str,
    width: u32,
    height: u32,
) -> rquickjs::Result<()> {
    {
        let mut s = state.borrow_mut();
        let entry = s.image_states.entry(key).or_default();
        if kind == "load" {
            entry.complete = true;
            entry.width = width;
            entry.height = height;
        } else {
            entry.complete = false;
        }
    }
    let Some(id) = state.borrow().wrapper_ids.get(&key).copied() else {
        return Ok(()); // Never wrapped in JS: nothing can listen.
    };
    let wrappers = registry_map(ctx, "wrappers")?;
    let wrapper = wrapper_get(ctx, &wrappers, id)?;
    let Some(obj) = wrapper.as_object() else {
        return Ok(());
    };
    let event: Object = ctx.eval(format!(
        "new Event({kind:?}, {{ bubbles: false, cancelable: false }})"
    ))?;
    dispatch_to_target(ctx, state, id, &event, kind)?;
    let prop = if kind == "load" { "onload" } else { "onerror" };
    if let Ok(handler) = obj.get::<_, Value>(prop)
        && handler.is_function()
    {
        let func = Function::from_js(ctx, handler)?;
        let _: Value = func.call((This(Value::from(obj.clone())), Value::from(event)))?;
    }
    Ok(())
}

/// Install the `Image(width?, height?)` constructor on the global
/// object (Stage 12 Rec 7). A Rust `Function::new` is not
/// constructable, so — like `Response` / `Headers` — the
/// constructor is a JS function delegating to a Rust factory in
/// the registry; the factory returns the wrapper object, which
/// `new` then adopts.
fn install_image_constructor<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let b = Rc::clone(bindings);
    let factory = Function::new(
        ctx.clone(),
        // `Value` params, not `Opt<f64>`: rquickjs's `Opt` only
        // covers *missing* arguments — the `Image` wrapper below
        // always passes both slots, so `new Image()` arrives as
        // two explicit `undefined`s and `Opt<f64>` throws
        // "converting from js 'undefined' into type 'f64'".
        // `undefined` / `null` here mean "absent" (no attribute
        // set); anything else coerces the way `f64::from_js`
        // coerces it (so `new Image("100")` still works).
        move |ctx: Ctx<'js>,
              width: Value<'js>,
              height: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let opt_number = |v: Value<'js>| -> rquickjs::Result<Option<f64>> {
                if v.is_undefined() || v.is_null() {
                    Ok(None)
                } else {
                    f64::from_js(&ctx, v).map(Some)
                }
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_element("img") else {
                return Err(throw_type_error(&ctx, "could not create image element"));
            };
            if let Some(w) = opt_number(width)? {
                host.borrow_mut()
                    .set_attribute(key, "width", &format!("{}", w as u64));
            }
            if let Some(h) = opt_number(height)? {
                host.borrow_mut()
                    .set_attribute(key, "height", &format!("{}", h as u64));
            }
            let obj = wrap_node(&ctx, &b, key).map(Value::from)?;
            if let Some(o) = obj.as_object() {
                // `onload` / `onerror` start as `null` (IDL attributes).
                o.set("onload", js_null(&ctx))?;
                o.set("onerror", js_null(&ctx))?;
            }
            Ok(obj)
        },
    )
    .map_err(|e| format!("Image factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("imageFactory", factory)
        .map_err(|e| format!("install Image factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.Image = function Image(width, height) { \
           if (!(this instanceof Image)) throw new TypeError('Image constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].imageFactory(width, height); \
         };",
    )
    .map_err(|e| format!("install Image: {e}"))?;
    let globals = ctx.globals();
    let ctor: Object = globals.get("Image").map_err(|e| e.to_string())?;
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    ctor.set(
        "prototype",
        protos
            .get::<_, Object>("imageElement")
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Image.prototype: {e}"))?;
    Ok(())
}

/// `HTMLCanvasElement` + `CanvasRenderingContext2D` (Stage 15,
/// M7 Phase 3, Rec 8/9). The prototype chains off
/// `Element.prototype`; only `<canvas>` wrappers reach it (see
/// `wrap_node`). The bitmap lives in the host (one `Canvas2d`
/// per canvas element, in `pluto-paint`); the binding only
/// forwards calls through [`DomHost::canvas_call`] and formats
/// results. `getContext('2d')` returns the same context object
/// on every call (registry-cached by wrapper id, like
/// `classList` / `style`); a host without canvas support
/// returns `null` from `getContext` instead of a context.
///
/// Departures, flagged here: `ImageData.data` is a real
/// `Uint8ClampedArray`; `getTransform()` returns a plain
/// `{a, b, c, d, e, f}` object (not a `DOMMatrix`);
/// `measureText()` returns `{width}` only; `fillText` honours
/// the `font` size but not its family (system font);
/// `putImageData` ignores the dirty-rect arguments;
/// `arcTo` / `ellipse` are not exposed natively (the shared
/// family JS implements them over the path methods). Stage
/// 5a2: `globalAlpha` / `globalCompositeOperation` / shadows /
/// `setLineDash` / `filter` / image smoothing /
/// `createConicGradient` / `createPattern` forward to the
/// raster through `CanvasCall`.
fn install_canvas_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    canvas: &Object<'js>,
) -> Result<(), String> {
    // width / height: reflect the content attributes (300×150
    // default); setting one resizes the bitmap AND resets the
    // context state, per spec (the host's `Resize`).
    for (prop, is_width, default) in [("width", true, 300.0), ("height", false, 150.0)] {
        let b = Rc::clone(bindings);
        let get = move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<f64> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(default);
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(default),
            };
            let attr = if is_width { "width" } else { "height" };
            Ok(host
                .borrow()
                .get_attribute(key, attr)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(default))
        };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let n = to_dom_string(&ctx, &value)?
                .parse::<f64>()
                .unwrap_or(0.0)
                .max(0.0) as u64;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if !host.borrow().validate(key) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            // The sibling dimension comes from the live bitmap
            // (or the attribute default when there is none yet).
            let (w, h) = match host.borrow_mut().canvas_call(key, CanvasCall::Ensure) {
                CanvasOutcome::Size(w, h) => (w, h),
                _ => (300, 150),
            };
            let (nw, nh) = if is_width {
                (n as u32, h)
            } else {
                (w, n as u32)
            };
            let attr = if is_width { "width" } else { "height" };
            if !host.borrow_mut().set_attribute(key, attr, &format!("{n}")) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            // A refused resize (over the raster cap) leaves the
            // bitmap as it was — the attribute still reads the
            // requested size (the spec sets the attribute; the
            // bitmap is what the host could allocate).
            let _ = host
                .borrow_mut()
                .canvas_call(key, CanvasCall::Resize(nw, nh));
            Ok(())
        };
        def_accessor(ctx, canvas, prop, get, set)?;
    }

    // getContext(kind, attrs): '2d' (cached 2D context),
    // 'webgl' / 'experimental-webgl' (record 170), 'webgl2'
    // (round R15: shape only, creation always fails
    // honestly — no WebGL2 host), or `null` for any other
    // kind, a host without support, or a canvas already
    // owned by another context mode.
    let b = Rc::clone(bindings);
    let get_context = move |ctx: Ctx<'js>,
                            This(this): This<Object<'js>>,
                            kind: Value<'js>,
                            attrs: Opt<Value<'js>>|
          -> rquickjs::Result<Value<'js>> {
        let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
            return Ok(js_null(&ctx));
        };
        let kind = to_dom_string(&ctx, &kind).unwrap_or_default();
        match kind.as_str() {
            "2d" => match call_canvas(&ctx, &b, key, CanvasCall::Ensure2d) {
                Ok(CanvasOutcome::Unsupported) => Ok(js_null(&ctx)),
                Ok(_) => Ok(Value::from(get_or_create_context(&ctx, &b, key)?)),
                Err(e) => Err(e),
            },
            "webgl" | "experimental-webgl" | "webgl2" => {
                let version = if kind == "webgl2" { 2 } else { 1 };
                let attrs = attrs.0.unwrap_or_else(|| js_null(&ctx));
                crate::bindings::webgl::get_or_create_webgl_context(
                    &ctx, &b, key, &this, &attrs, version,
                )
            }
            _ => Ok(js_null(&ctx)),
        }
    };
    def_method(
        ctx,
        canvas,
        "getContext",
        Function::new(ctx.clone(), get_context).map_err(|e| format!("getContext: {e}"))?,
    )?;

    // toDataURL(): the bitmap as a PNG data URL — refused
    // (`SecurityError`) when the canvas is tainted (Rec 9).
    let b = Rc::clone(bindings);
    let to_data_url =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            match call_canvas(&ctx, &b, key, CanvasCall::ToDataUrl)? {
                CanvasOutcome::Text(url) => Ok(js(&ctx, url)),
                CanvasOutcome::Tainted => Err(throw_dom(
                    &ctx,
                    "SecurityError",
                    "toDataURL: the canvas is tainted by cross-origin data",
                )),
                _ => Ok(js(&ctx, "data:,")),
            }
        };
    def_method(
        ctx,
        canvas,
        "toDataURL",
        Function::new(ctx.clone(), to_data_url).map_err(|e| format!("toDataURL: {e}"))?,
    )?;
    Ok(())
}

/// Format a solid paint colour the way the `fillStyle` /
/// `strokeStyle` getters return it.
fn format_canvas_color(color: [u8; 4]) -> String {
    if color[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            color[0],
            color[1],
            color[2],
            color[3] as f32 / 255.0
        )
    }
}

/// Call the host's canvas operation for `key` (a stale key
/// throws `TypeError`).
fn call_canvas(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    call: CanvasCall,
) -> rquickjs::Result<CanvasOutcome> {
    let host = host_of(state).map_err(|e| throw_type_error(ctx, &e))?;
    if !host.borrow().validate(key) {
        return Err(throw_type_error(
            ctx,
            "the node is no longer in the document",
        ));
    }
    Ok(host.borrow_mut().canvas_call(key, call))
}

/// The host gradient id carried by a `CanvasGradient` object,
/// if `obj` is one.
fn gradient_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> rquickjs::Result<Option<u64>> {
    let sym = Symbol::new_global(ctx.clone(), CANVAS_GRADIENT_SYMBOL)?;
    let value: Value = obj.get(sym.as_atom())?;
    Ok(value.as_number().map(|n| n as u64))
}

/// Symbol carrying the host pattern id on a `CanvasPattern`
/// object (Stage 5a2, the gradient symbol's sibling).
const CANVAS_PATTERN_SYMBOL: &str = "pluto.canvasPattern";

/// The host pattern id carried by a `CanvasPattern` object,
/// if `obj` is one.
fn pattern_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> rquickjs::Result<Option<u64>> {
    let sym = Symbol::new_global(ctx.clone(), CANVAS_PATTERN_SYMBOL)?;
    let value: Value = obj.get(sym.as_atom())?;
    Ok(value.as_number().map(|n| n as u64))
}

/// A `CanvasPaintSpec` as a JS value: a colour string, or the
/// live `CanvasGradient` object for a gradient id.
fn paint_to_js<'js>(
    ctx: &Ctx<'js>,
    _state: &Rc<RefCell<BindingState>>,
    paint: &CanvasPaintSpec,
) -> rquickjs::Result<Value<'js>> {
    match paint {
        CanvasPaintSpec::Color(c) => Ok(js(ctx, format_canvas_color(*c))),
        CanvasPaintSpec::Gradient(id) => {
            let map = registry_map(ctx, "canvasGradients")?;
            let v = map_get(ctx, &map, *id)?;
            if v.is_undefined() || v.is_null() {
                Ok(js_null(ctx))
            } else {
                Ok(v)
            }
        }
        CanvasPaintSpec::Pattern(id) => {
            let map = registry_map(ctx, "canvasPatterns")?;
            let v = map_get(ctx, &map, *id)?;
            if v.is_undefined() || v.is_null() {
                Ok(js_null(ctx))
            } else {
                Ok(v)
            }
        }
    }
}

/// Argument helpers for the variadic context methods: numbers
/// coerce leniently (a missing / non-numeric argument is 0).
fn carg<'js>(ctx: &Ctx<'js>, args: &[Value<'js>], i: usize) -> f64 {
    args.get(i)
        .and_then(|v| f64::from_js(ctx, v.clone()).ok())
        .unwrap_or(0.0)
}

fn carg_opt<'js>(ctx: &Ctx<'js>, args: &[Value<'js>], i: usize) -> Option<f64> {
    args.get(i).and_then(|v| {
        if v.is_undefined() || v.is_null() {
            None
        } else {
            f64::from_js(ctx, v.clone()).ok()
        }
    })
}

fn sarg<'js>(ctx: &Ctx<'js>, args: &[Value<'js>], i: usize) -> rquickjs::Result<String> {
    match args.get(i) {
        Some(v) => to_dom_string(ctx, v),
        None => Ok(String::new()),
    }
}

/// The `CanvasRenderingContext2D` object for `key`, creating and
/// registry-caching it on first `getContext` (identity-stable).
fn get_or_create_context<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
) -> rquickjs::Result<Object<'js>> {
    let wid = state
        .borrow()
        .wrapper_ids
        .get(&key)
        .copied()
        .ok_or_else(|| throw_type_error(ctx, "canvas has no wrapper"))?;
    let map = registry_map(ctx, "canvasContexts")?;
    let existing = map_get(ctx, &map, wid)?;
    if let Some(obj) = existing.as_object() {
        return Ok(obj.clone());
    }
    let obj = Object::new(ctx.clone())?;
    install_context_methods(ctx, state, key, &obj)
        .map_err(|e| throw_named(ctx, "TypeError", &e))?;
    map_set(ctx, &map, wid, Value::from(obj.clone()))?;
    Ok(obj)
}

/// One `CanvasGradient` object for a host gradient id: an
/// `addColorStop` method closing over the id (and the canvas
/// key, which the host call routes through).
fn make_gradient_object<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    id: u64,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let sym = Symbol::new_global(ctx.clone(), CANVAS_GRADIENT_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let b = Rc::clone(state);
    let add = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, offset: Value<'js>, color: Value<'js>| -> rquickjs::Result<()> {
            let off = f64::from_js(&ctx, offset).unwrap_or(0.0) as f32;
            let col = to_dom_string(&ctx, &color)?;
            match call_canvas(&ctx, &b, key, CanvasCall::AddColorStop(id, off, col))? {
                CanvasOutcome::Bool(true) => Ok(()),
                CanvasOutcome::Bool(false) => Err(throw_dom(
                    &ctx,
                    "SyntaxError",
                    "addColorStop: the colour could not be parsed",
                )),
                _ => Ok(()),
            }
        },
    )
    .map_err(|e| throw_named(ctx, "TypeError", &format!("addColorStop: {e}")))?;
    obj.set("addColorStop", add)?;
    let map = registry_map(ctx, "canvasGradients")?;
    map_set(ctx, &map, id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// One `CanvasPattern` object for a host pattern id: a
/// `setTransform(matrix?)` method closing over the id (and
/// the canvas key, which the host call routes through). No
/// argument resets to the identity transform, per spec.
fn make_pattern_object<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    id: u64,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let sym = Symbol::new_global(ctx.clone(), CANVAS_PATTERN_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let b = Rc::clone(state);
    let set_transform = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, matrix: Rest<Value<'js>>| -> rquickjs::Result<()> {
            let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
            if let Some(value) = matrix.0.first()
                && !value.is_undefined()
                && !value.is_null()
            {
                let Some(obj) = value.as_object() else {
                    return Err(throw_type_error(
                        &ctx,
                        "setTransform: argument is not a DOMMatrix",
                    ));
                };
                for (i, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
                    let v: Value = obj.get(*name)?;
                    m[i] = f64::from_js(&ctx, v).unwrap_or(m[i]);
                }
            }
            let _ = call_canvas(&ctx, &b, key, CanvasCall::SetPatternTransform(id, m))?;
            Ok(())
        },
    )
    .map_err(|e| throw_named(ctx, "TypeError", &format!("setTransform: {e}")))?;
    obj.set("setTransform", set_transform)?;
    let map = registry_map(ctx, "canvasPatterns")?;
    map_set(ctx, &map, id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// The methods + accessors of one `CanvasRenderingContext2D`
/// object. Every method closes over the canvas `key` and
/// forwards to [`DomHost::canvas_call`]; `getImageData` /
/// `toDataURL` refusals (`Tainted`) become `SecurityError`s
/// (Rec 9).
fn install_context_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    key: DomKey,
    obj: &Object<'js>,
) -> Result<(), String> {
    // A no-argument method forwarding one `CanvasCall`.
    macro_rules! simple {
        ($name:literal, $call:expr) => {{
            let b = Rc::clone(bindings);
            let f = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<()> {
                    let _ = call_canvas(&ctx, &b, key, $call)?;
                    Ok(())
                },
            )
            .map_err(|e| format!("{}: {e}", $name))?;
            obj.set($name, f).map_err(|e| format!("{}: {e}", $name))?;
        }};
    }
    // A 4-number rect method (`fillRect` / `clearRect` /
    // `strokeRect`).
    macro_rules! rect {
        ($name:literal, $call:expr) => {{
            let b = Rc::clone(bindings);
            let f = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                    let a = &args.0;
                    let _ = call_canvas(
                        &ctx,
                        &b,
                        key,
                        $call(
                            carg(&ctx, a, 0),
                            carg(&ctx, a, 1),
                            carg(&ctx, a, 2),
                            carg(&ctx, a, 3),
                        ),
                    )?;
                    Ok(())
                },
            )
            .map_err(|e| format!("{}: {e}", $name))?;
            obj.set($name, f).map_err(|e| format!("{}: {e}", $name))?;
        }};
    }
    rect!("fillRect", CanvasCall::FillRect);
    rect!("clearRect", CanvasCall::ClearRect);
    rect!("strokeRect", CanvasCall::StrokeRect);
    simple!("beginPath", CanvasCall::BeginPath);
    simple!("closePath", CanvasCall::ClosePath);
    simple!("stroke", CanvasCall::Stroke);
    simple!("clip", CanvasCall::Clip);
    simple!("save", CanvasCall::Save);
    simple!("restore", CanvasCall::Restore);
    simple!("resetTransform", CanvasCall::ResetTransform);

    // moveTo / lineTo.
    for (name, is_move) in [("moveTo", true), ("lineTo", false)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let call = if is_move {
                    CanvasCall::MoveTo(carg(&ctx, a, 0), carg(&ctx, a, 1))
                } else {
                    CanvasCall::LineTo(carg(&ctx, a, 0), carg(&ctx, a, 1))
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                Ok(())
            },
        )
        .map_err(|e| format!("{name}: {e}"))?;
        obj.set(name, f).map_err(|e| format!("{name}: {e}"))?;
    }

    // rect(x, y, w, h) — the path method (not fillRect).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let _ = call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::RectPath(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                    ),
                )?;
                Ok(())
            },
        )
        .map_err(|e| format!("rect: {e}"))?;
        obj.set("rect", f).map_err(|e| format!("rect: {e}"))?;
    }

    // arc(x, y, r, start, end, anticlockwise?).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let ccw = a
                    .get(5)
                    .and_then(|v| bool::from_js(&ctx, v.clone()).ok())
                    .unwrap_or(false);
                let _ = call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::Arc(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                        ccw,
                    ),
                )?;
                Ok(())
            },
        )
        .map_err(|e| format!("arc: {e}"))?;
        obj.set("arc", f).map_err(|e| format!("arc: {e}"))?;
    }

    // quadraticCurveTo / bezierCurveTo.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let _ = call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::QuadraticCurveTo(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                    ),
                )?;
                Ok(())
            },
        )
        .map_err(|e| format!("quadraticCurveTo: {e}"))?;
        obj.set("quadraticCurveTo", f)
            .map_err(|e| format!("quadraticCurveTo: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let _ = call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::BezierCurveTo(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                        carg(&ctx, a, 5),
                    ),
                )?;
                Ok(())
            },
        )
        .map_err(|e| format!("bezierCurveTo: {e}"))?;
        obj.set("bezierCurveTo", f)
            .map_err(|e| format!("bezierCurveTo: {e}"))?;
    }

    // fill(rule?) — "evenodd" selects the evenodd rule.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let evenodd = args
                    .0
                    .first()
                    .and_then(|v| String::from_js(&ctx, v.clone()).ok())
                    .is_some_and(|s| s == "evenodd");
                let _ = call_canvas(&ctx, &b, key, CanvasCall::Fill(evenodd))?;
                Ok(())
            },
        )
        .map_err(|e| format!("fill: {e}"))?;
        obj.set("fill", f).map_err(|e| format!("fill: {e}"))?;
    }

    // translate / scale / rotate (radians).
    for (name, kind) in [("translate", 0u8), ("scale", 1u8), ("rotate", 2u8)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let call = match kind {
                    0 => CanvasCall::Translate(carg(&ctx, a, 0), carg(&ctx, a, 1)),
                    1 => CanvasCall::Scale(carg(&ctx, a, 0), carg(&ctx, a, 1)),
                    _ => CanvasCall::Rotate(carg(&ctx, a, 0)),
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                Ok(())
            },
        )
        .map_err(|e| format!("{name}: {e}"))?;
        obj.set(name, f).map_err(|e| format!("{name}: {e}"))?;
    }

    // setTransform(a, b, c, d, e, f) — no arguments resets.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let call = if a.is_empty() {
                    CanvasCall::ResetTransform
                } else {
                    CanvasCall::SetTransform([
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                        carg(&ctx, a, 5),
                    ])
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                Ok(())
            },
        )
        .map_err(|e| format!("setTransform: {e}"))?;
        obj.set("setTransform", f)
            .map_err(|e| format!("setTransform: {e}"))?;
    }

    // getTransform() — a plain {a, b, c, d, e, f} object.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Object<'js>> {
                let m = match call_canvas(&ctx, &b, key, CanvasCall::GetTransform)? {
                    CanvasOutcome::Transform(m) => m,
                    _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                };
                let o = Object::new(ctx.clone())?;
                for (i, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
                    o.set(*name, m[i])?;
                }
                Ok(o)
            },
        )
        .map_err(|e| format!("getTransform: {e}"))?;
        obj.set("getTransform", f)
            .map_err(|e| format!("getTransform: {e}"))?;
    }

    // fillText / strokeText (text, x, y, maxWidth?).
    for (name, is_stroke) in [("fillText", false), ("strokeText", true)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let text = sarg(&ctx, a, 0)?;
                let call = if is_stroke {
                    CanvasCall::StrokeText(
                        text,
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg_opt(&ctx, a, 3),
                    )
                } else {
                    CanvasCall::FillText(
                        text,
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg_opt(&ctx, a, 3),
                    )
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                Ok(())
            },
        )
        .map_err(|e| format!("{name}: {e}"))?;
        obj.set(name, f).map_err(|e| format!("{name}: {e}"))?;
    }

    // measureText(text) — {width} only (see the header note).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, text: Value<'js>| -> rquickjs::Result<Object<'js>> {
                let text = to_dom_string(&ctx, &text)?;
                let w = match call_canvas(&ctx, &b, key, CanvasCall::MeasureText(text))? {
                    CanvasOutcome::Number(w) => w,
                    _ => 0.0,
                };
                let o = Object::new(ctx.clone())?;
                o.set("width", w)?;
                Ok(o)
            },
        )
        .map_err(|e| format!("measureText: {e}"))?;
        obj.set("measureText", f)
            .map_err(|e| format!("measureText: {e}"))?;
    }

    // createLinearGradient / createRadialGradient.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Object<'js>> {
                let a = &args.0;
                let spec = CanvasGradientSpec {
                    kind: CanvasGradientKindSpec::Linear(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                    ),
                    stops: Vec::new(),
                };
                match call_canvas(&ctx, &b, key, CanvasCall::CreateGradient(spec))? {
                    CanvasOutcome::GradientId(id) => make_gradient_object(&ctx, &b, key, id),
                    _ => Err(throw_type_error(&ctx, "the canvas has no gradient support")),
                }
            },
        )
        .map_err(|e| format!("createLinearGradient: {e}"))?;
        obj.set("createLinearGradient", f)
            .map_err(|e| format!("createLinearGradient: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Object<'js>> {
                let a = &args.0;
                let spec = CanvasGradientSpec {
                    kind: CanvasGradientKindSpec::Radial(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                        carg(&ctx, a, 5),
                    ),
                    stops: Vec::new(),
                };
                match call_canvas(&ctx, &b, key, CanvasCall::CreateGradient(spec))? {
                    CanvasOutcome::GradientId(id) => make_gradient_object(&ctx, &b, key, id),
                    _ => Err(throw_type_error(&ctx, "the canvas has no gradient support")),
                }
            },
        )
        .map_err(|e| format!("createRadialGradient: {e}"))?;
        obj.set("createRadialGradient", f)
            .map_err(|e| format!("createRadialGradient: {e}"))?;
    }

    // createConicGradient(startAngle, x, y) (Stage 5a2: the
    // raster sweeps stops clockwise from the start angle).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Object<'js>> {
                let a = &args.0;
                let spec = CanvasGradientSpec {
                    kind: CanvasGradientKindSpec::Conic(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                    ),
                    stops: Vec::new(),
                };
                match call_canvas(&ctx, &b, key, CanvasCall::CreateGradient(spec))? {
                    CanvasOutcome::GradientId(id) => make_gradient_object(&ctx, &b, key, id),
                    _ => Err(throw_type_error(&ctx, "the canvas has no gradient support")),
                }
            },
        )
        .map_err(|e| format!("createConicGradient: {e}"))?;
        obj.set("createConicGradient", f)
            .map_err(|e| format!("createConicGradient: {e}"))?;
    }

    // createPattern(image, repetition) (Stage 5a2): the host
    // snapshots the source pixels; a source with no pixels
    // (an unloaded `<img>`, a zero-size canvas) answers
    // `null`, an invalid repetition throws `SyntaxError`.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let a = &args.0;
                let Some(src_obj) = a.first().and_then(|v| v.as_object()) else {
                    return Err(throw_type_error(
                        &ctx,
                        "createPattern: the source is not an image or canvas",
                    ));
                };
                let Some(wid) = wrapper_id_of(&ctx, src_obj) else {
                    return Err(throw_type_error(
                        &ctx,
                        "createPattern: the source is not an image or canvas",
                    ));
                };
                let Some(src_key) = b.borrow().wrapper_keys.get(&wid).copied() else {
                    return Err(throw_type_error(
                        &ctx,
                        "createPattern: the source is not an image or canvas",
                    ));
                };
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let tag = host.borrow().tag_name(src_key);
                drop(host);
                if !matches!(tag.as_deref(), Some("canvas") | Some("img")) {
                    return Err(throw_type_error(
                        &ctx,
                        "createPattern: the source is not an image or canvas",
                    ));
                }
                let repetition = match a.get(1) {
                    None => "repeat".to_string(),
                    Some(v) if v.is_undefined() || v.is_null() => "repeat".to_string(),
                    Some(v) => to_dom_string(&ctx, v)?,
                };
                if !matches!(
                    repetition.as_str(),
                    "repeat" | "repeat-x" | "repeat-y" | "no-repeat"
                ) {
                    return Err(throw_dom(
                        &ctx,
                        "SyntaxError",
                        &format!("createPattern: repetition '{repetition}' is not valid"),
                    ));
                }
                match call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::CreatePattern {
                        src: src_key,
                        repetition,
                    },
                )? {
                    CanvasOutcome::PatternId(id) => {
                        Ok(Value::from(make_pattern_object(&ctx, &b, key, id)?))
                    }
                    _ => Ok(js_null(&ctx)),
                }
            },
        )
        .map_err(|e| format!("createPattern: {e}"))?;
        obj.set("createPattern", f)
            .map_err(|e| format!("createPattern: {e}"))?;
    }

    // setLineDash(segments) / getLineDash() (Stage 5a2).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, segments: Value<'js>| -> rquickjs::Result<()> {
                let Some(list) = segments.as_object() else {
                    return Err(throw_type_error(
                        &ctx,
                        "setLineDash: argument is not a sequence",
                    ));
                };
                let len = list.get::<_, f64>("length").unwrap_or(0.0);
                if !len.is_finite() || len < 0.0 {
                    return Err(throw_type_error(
                        &ctx,
                        "setLineDash: argument is not a sequence",
                    ));
                }
                let mut out = Vec::with_capacity(len as usize);
                for i in 0..len as usize {
                    let v: Value = list.get(i as i32)?;
                    let n = f64::from_js(&ctx, v).unwrap_or(f64::NAN);
                    if !n.is_finite() || n < 0.0 {
                        return Err(throw_type_error(
                            &ctx,
                            "setLineDash: segment lengths must be non-negative and finite",
                        ));
                    }
                    out.push(n);
                }
                let _ = call_canvas(&ctx, &b, key, CanvasCall::SetLineDash(out))?;
                Ok(())
            },
        )
        .map_err(|e| format!("setLineDash: {e}"))?;
        obj.set("setLineDash", f)
            .map_err(|e| format!("setLineDash: {e}"))?;
    }
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Array<'js>> {
                let dash = match call_canvas(&ctx, &b, key, CanvasCall::LineDash)? {
                    CanvasOutcome::Numbers(dash) => dash,
                    _ => Vec::new(),
                };
                let arr = Array::new(ctx.clone())?;
                for (i, v) in dash.iter().enumerate() {
                    arr.set(i, *v)?;
                }
                Ok(arr)
            },
        )
        .map_err(|e| format!("getLineDash: {e}"))?;
        obj.set("getLineDash", f)
            .map_err(|e| format!("getLineDash: {e}"))?;
    }

    // drawImage(source, dx, dy) / (source, dx, dy, dw, dh) /
    // (source, sx, sy, sw, sh, dx, dy, dw, dh). A source that is
    // not fully loaded draws nothing (spec); a cross-origin
    // `<img>` source taints the canvas in the host (Rec 9).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<bool> {
                let a = &args.0;
                let Some(src_obj) = a.first().and_then(|v| v.as_object()) else {
                    return Err(throw_type_error(
                        &ctx,
                        "drawImage: the source is not an image or canvas",
                    ));
                };
                let Some(wid) = wrapper_id_of(&ctx, src_obj) else {
                    return Err(throw_type_error(
                        &ctx,
                        "drawImage: the source is not an image or canvas",
                    ));
                };
                let Some(src_key) = b.borrow().wrapper_keys.get(&wid).copied() else {
                    return Err(throw_type_error(
                        &ctx,
                        "drawImage: the source is not an image or canvas",
                    ));
                };
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let tag = host.borrow().tag_name(src_key);
                let (sw, sh) = match tag.as_deref() {
                    Some("canvas") => {
                        match host.borrow_mut().canvas_call(src_key, CanvasCall::Ensure) {
                            CanvasOutcome::Size(w, h) => (w as f64, h as f64),
                            _ => (0.0, 0.0),
                        }
                    }
                    Some("img") => {
                        let s = b.borrow();
                        match s.image_states.get(&src_key) {
                            Some(st) if st.complete => (st.width as f64, st.height as f64),
                            _ => (0.0, 0.0),
                        }
                    }
                    _ => {
                        return Err(throw_type_error(
                            &ctx,
                            "drawImage: the source is not an image or canvas",
                        ));
                    }
                };
                drop(host);
                if sw == 0.0 || sh == 0.0 {
                    return Ok(false);
                }
                let (sx, sy, s_w, s_h, dx, dy, d_w, d_h) = match a.len() {
                    3 => (0.0, 0.0, sw, sh, carg(&ctx, a, 1), carg(&ctx, a, 2), sw, sh),
                    5 => (
                        0.0,
                        0.0,
                        sw,
                        sh,
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                    ),
                    _ => (
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                        carg(&ctx, a, 4),
                        carg(&ctx, a, 5),
                        carg(&ctx, a, 6),
                        carg(&ctx, a, 7),
                        carg(&ctx, a, 8),
                    ),
                };
                let call = match tag.as_deref() {
                    Some("canvas") => CanvasCall::DrawImageCanvas {
                        src: src_key,
                        sx,
                        sy,
                        sw: s_w,
                        sh: s_h,
                        dx,
                        dy,
                        dw: d_w,
                        dh: d_h,
                    },
                    _ => CanvasCall::DrawImageElement {
                        src: src_key,
                        sx,
                        sy,
                        sw: s_w,
                        sh: s_h,
                        dx,
                        dy,
                        dw: d_w,
                        dh: d_h,
                    },
                };
                match call_canvas(&ctx, &b, key, call)? {
                    CanvasOutcome::Bool(drawn) => Ok(drawn),
                    _ => Ok(false),
                }
            },
        )
        .map_err(|e| format!("drawImage: {e}"))?;
        obj.set("drawImage", f)
            .map_err(|e| format!("drawImage: {e}"))?;
    }

    // getImageData(x, y, w, h) — SecurityError when tainted.
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Object<'js>> {
                let a = &args.0;
                let img = match call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::GetImageData(
                        carg(&ctx, a, 0),
                        carg(&ctx, a, 1),
                        carg(&ctx, a, 2),
                        carg(&ctx, a, 3),
                    ),
                )? {
                    CanvasOutcome::ImageData(img) => img,
                    CanvasOutcome::Tainted => {
                        return Err(throw_dom(
                            &ctx,
                            "SecurityError",
                            "getImageData: the canvas is tainted by cross-origin data",
                        ));
                    }
                    _ => {
                        return Err(throw_type_error(
                            &ctx,
                            "getImageData: the canvas has no pixel support",
                        ));
                    }
                };
                let o = Object::new(ctx.clone())?;
                o.set("width", img.width as f64)?;
                o.set("height", img.height as f64)?;
                // A real `Uint8ClampedArray` (clamped values, the
                // `.length` JS reads, indexed access): built via
                // rquickjs's `TypedArray`, not by calling the
                // constructor (a class constructor called without
                // `new` throws "must be called with new").
                let clamped: Vec<rquickjs::U8Clamped> =
                    img.data.into_iter().map(rquickjs::U8Clamped).collect();
                let arr = rquickjs::TypedArray::<rquickjs::U8Clamped>::new_copy(
                    ctx.clone(),
                    clamped.as_slice(),
                )?;
                o.set("data", arr.into_value())?;
                Ok(o)
            },
        )
        .map_err(|e| format!("getImageData: {e}"))?;
        obj.set("getImageData", f)
            .map_err(|e| format!("getImageData: {e}"))?;
    }

    // putImageData(imageData, dx, dy) — allowed on a tainted
    // canvas (it exposes nothing); the dirty rect is ignored
    // (see the header note).
    {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let a = &args.0;
                let Some(data_obj) = a.first().and_then(|v| v.as_object()) else {
                    return Err(throw_type_error(&ctx, "putImageData: expected ImageData"));
                };
                let width = data_obj.get::<_, f64>("width").unwrap_or(0.0) as u32;
                let height = data_obj.get::<_, f64>("height").unwrap_or(0.0) as u32;
                let data_value: Value = data_obj.get("data")?;
                let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
                if let Some(data_obj) = data_value.as_object() {
                    let len = data_obj.get::<_, f64>("length").unwrap_or(0.0) as usize;
                    for i in 0..len {
                        let v: Value = data_obj.get(i as i32)?;
                        data.push(f64::from_js(&ctx, v).unwrap_or(0.0) as u8);
                    }
                }
                let _ = call_canvas(
                    &ctx,
                    &b,
                    key,
                    CanvasCall::PutImageData {
                        width,
                        height,
                        data,
                        dx: carg(&ctx, a, 1),
                        dy: carg(&ctx, a, 2),
                    },
                )?;
                Ok(())
            },
        )
        .map_err(|e| format!("putImageData: {e}"))?;
        obj.set("putImageData", f)
            .map_err(|e| format!("putImageData: {e}"))?;
    }

    // --- accessors: fillStyle / strokeStyle / lineWidth /
    // lineCap / lineJoin / font / textAlign / textBaseline ---

    // fillStyle / strokeStyle (colour string or gradient object).
    for (name, is_fill) in [("fillStyle", true), ("strokeStyle", false)] {
        let b = Rc::clone(bindings);
        let get =
            move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let call = if is_fill {
                    CanvasCall::FillStyle
                } else {
                    CanvasCall::StrokeStyle
                };
                match call_canvas(&ctx, &b, key, call)? {
                    CanvasOutcome::Paint(p) => paint_to_js(&ctx, &b, &p),
                    _ => Ok(js(&ctx, "#000000")),
                }
            };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(_this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            if let Some(obj) = value.as_object()
                && let Some(id) = gradient_id_of(&ctx, obj)?
            {
                let call = if is_fill {
                    CanvasCall::SetFill(CanvasPaintSpec::Gradient(id))
                } else {
                    CanvasCall::SetStroke(CanvasPaintSpec::Gradient(id))
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                return Ok(());
            }
            if let Some(obj) = value.as_object()
                && let Some(id) = pattern_id_of(&ctx, obj)?
            {
                let call = if is_fill {
                    CanvasCall::SetFill(CanvasPaintSpec::Pattern(id))
                } else {
                    CanvasCall::SetStroke(CanvasPaintSpec::Pattern(id))
                };
                let _ = call_canvas(&ctx, &b, key, call)?;
                return Ok(());
            }
            let text = to_dom_string(&ctx, &value)?;
            let call = if is_fill {
                CanvasCall::SetFillText(text)
            } else {
                CanvasCall::SetStrokeText(text)
            };
            let _ = call_canvas(&ctx, &b, key, call)?;
            Ok(())
        };
        def_accessor(ctx, obj, name, get, set)?;
    }

    // Number accessors: lineWidth + the Stage 5a2 state
    // (globalAlpha / shadows / lineDashOffset / miterLimit).
    // Invalid values are ignored by the raster, per spec.
    for (name, get_call, set_call, default) in [
        (
            "lineWidth",
            CanvasCall::LineWidth,
            (|w: f64| CanvasCall::SetLineWidth(w)) as fn(f64) -> CanvasCall,
            1.0,
        ),
        (
            "globalAlpha",
            CanvasCall::GlobalAlpha,
            (|w: f64| CanvasCall::SetGlobalAlpha(w)) as fn(f64) -> CanvasCall,
            1.0,
        ),
        (
            "shadowBlur",
            CanvasCall::ShadowBlur,
            (|w: f64| CanvasCall::SetShadowBlur(w)) as fn(f64) -> CanvasCall,
            0.0,
        ),
        (
            "shadowOffsetX",
            CanvasCall::ShadowOffsetX,
            (|w: f64| CanvasCall::SetShadowOffsetX(w)) as fn(f64) -> CanvasCall,
            0.0,
        ),
        (
            "shadowOffsetY",
            CanvasCall::ShadowOffsetY,
            (|w: f64| CanvasCall::SetShadowOffsetY(w)) as fn(f64) -> CanvasCall,
            0.0,
        ),
        (
            "lineDashOffset",
            CanvasCall::LineDashOffset,
            (|w: f64| CanvasCall::SetLineDashOffset(w)) as fn(f64) -> CanvasCall,
            0.0,
        ),
        (
            "miterLimit",
            CanvasCall::MiterLimit,
            (|w: f64| CanvasCall::SetMiterLimit(w)) as fn(f64) -> CanvasCall,
            10.0,
        ),
    ] {
        let b = Rc::clone(bindings);
        let get = move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<f64> {
            match call_canvas(&ctx, &b, key, get_call.clone())? {
                CanvasOutcome::Number(w) => Ok(w),
                _ => Ok(default),
            }
        };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(_this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            // Non-numeric: NaN, which every raster setter
            // ignores (the previous value stays, per spec).
            let w = f64::from_js(&ctx, value).unwrap_or(f64::NAN);
            let _ = call_canvas(&ctx, &b, key, set_call(w))?;
            Ok(())
        };
        def_accessor(ctx, obj, name, get, set)?;
    }

    // imageSmoothingEnabled (bool, Stage 5a2).
    {
        let b = Rc::clone(bindings);
        let get = move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<bool> {
            match call_canvas(&ctx, &b, key, CanvasCall::ImageSmoothingEnabled)? {
                CanvasOutcome::Bool(enabled) => Ok(enabled),
                _ => Ok(true),
            }
        };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(_this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let enabled = bool::from_js(&ctx, value).unwrap_or(true);
            let _ = call_canvas(
                &ctx,
                &b,
                key,
                CanvasCall::SetImageSmoothingEnabled(enabled),
            )?;
            Ok(())
        };
        def_accessor(ctx, obj, "imageSmoothingEnabled", get, set)?;
    }

    // lineCap / lineJoin / font / textAlign / textBaseline
    // (string accessors, one shape each).
    for (name, get_call, set_call) in [
        (
            "lineCap",
            CanvasCall::LineCap,
            (|s: String| CanvasCall::SetLineCap(s)) as fn(String) -> CanvasCall,
        ),
        (
            "lineJoin",
            CanvasCall::LineJoin,
            (|s: String| CanvasCall::SetLineJoin(s)) as fn(String) -> CanvasCall,
        ),
        (
            "font",
            CanvasCall::Font,
            (|s: String| CanvasCall::SetFont(s)) as fn(String) -> CanvasCall,
        ),
        (
            "textAlign",
            CanvasCall::TextAlign,
            (|s: String| CanvasCall::SetTextAlign(s)) as fn(String) -> CanvasCall,
        ),
        (
            "textBaseline",
            CanvasCall::TextBaseline,
            (|s: String| CanvasCall::SetTextBaseline(s)) as fn(String) -> CanvasCall,
        ),
        (
            "globalCompositeOperation",
            CanvasCall::GlobalCompositeOperation,
            (|s: String| CanvasCall::SetGlobalCompositeOperation(s))
                as fn(String) -> CanvasCall,
        ),
        (
            "shadowColor",
            CanvasCall::ShadowColor,
            (|s: String| CanvasCall::SetShadowColorText(s)) as fn(String) -> CanvasCall,
        ),
        (
            "filter",
            CanvasCall::Filter,
            (|s: String| CanvasCall::SetFilter(s)) as fn(String) -> CanvasCall,
        ),
        (
            "imageSmoothingQuality",
            CanvasCall::ImageSmoothingQuality,
            (|s: String| CanvasCall::SetImageSmoothingQuality(s))
                as fn(String) -> CanvasCall,
        ),
    ] {
        let b = Rc::clone(bindings);
        let get =
            move |ctx: Ctx<'js>, This(_this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                match call_canvas(&ctx, &b, key, get_call.clone())? {
                    CanvasOutcome::Text(t) => Ok(js(&ctx, t)),
                    _ => Ok(js(&ctx, "")),
                }
            };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(_this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let text = to_dom_string(&ctx, &value)?;
            let _ = call_canvas(&ctx, &b, key, set_call(text))?;
            Ok(())
        };
        def_accessor(ctx, obj, name, get, set)?;
    }
    Ok(())
}

/// Install the `dataset` helpers: Rust functions in the registry
/// plus a JS factory that builds a `Proxy` over them. The `dataset`
/// getter on `Element.prototype` calls the factory once per
/// element and caches the Proxy (like `classList` / `style`).
/// Property reads/writes go through the `data-*` attributes live:
/// `el.dataset.fooBar` reads `data-foo-bar`, writing it sets the
/// attribute, `delete` removes it, `Object.keys` lists the
/// camelCase names.
pub fn install_dataset_helpers<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;

    // datasetGet(wrapperId, prop) -> string | undefined.
    let b = Rc::clone(bindings);
    let get = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, id: f64, prop: Coerced<String>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied() else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            // Absent attributes read as `undefined`, not `null`
            // (the Proxy's `get` trap distinguishes them).
            let attr = dataset_attr_from_key(&prop);
            Ok(match host.borrow().get_attribute(key, &attr) {
                Some(v) => js(&ctx, v),
                None => js(&ctx, rquickjs::Undefined),
            })
        },
    )
    .map_err(|e| format!("datasetGet: {e}"))?;
    reg.set("datasetGet", get)
        .map_err(|e| format!("install datasetGet: {e}"))?;

    // datasetSet(wrapperId, prop, value) -> bool.
    let b = Rc::clone(bindings);
    let set = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              id: f64,
              prop: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<bool> {
            let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied() else {
                return Ok(false);
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(false),
            };
            let attr = dataset_attr_from_key(&prop);
            let old = host.borrow().get_attribute(key, &attr);
            let ok = host.borrow_mut().set_attribute(key, &attr, &value);
            if ok {
                ce_attribute(&ctx, &b, key, &attr, old.as_deref(), Some(&value));
            }
            Ok(ok)
        },
    )
    .map_err(|e| format!("datasetSet: {e}"))?;
    reg.set("datasetSet", set)
        .map_err(|e| format!("install datasetSet: {e}"))?;

    // datasetDelete(wrapperId, prop).
    let b = Rc::clone(bindings);
    let delete = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, id: f64, prop: Coerced<String>| -> rquickjs::Result<()> {
            if let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied()
                && let Ok(host) = host_of(&b)
            {
                let attr = dataset_attr_from_key(&prop);
                let old = host.borrow().get_attribute(key, &attr);
                if host.borrow_mut().remove_attribute(key, &attr) {
                    ce_attribute(&ctx, &b, key, &attr, old.as_deref(), None);
                }
            }
            Ok(())
        },
    )
    .map_err(|e| format!("datasetDelete: {e}"))?;
    reg.set("datasetDelete", delete)
        .map_err(|e| format!("install datasetDelete: {e}"))?;

    // datasetKeys(wrapperId) -> [camelCase names].
    let b = Rc::clone(bindings);
    let keys = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, id: f64| -> rquickjs::Result<Value<'js>> {
            let arr = Array::new(ctx.clone())?;
            if let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied()
                && let Ok(host) = host_of(&b)
            {
                let names = host.borrow().attribute_names(key);
                let mut i = 0;
                for name in names {
                    if let Some(camel) = dataset_key_from_attr(&name) {
                        arr.set(i, js(&ctx, camel))?;
                        i += 1;
                    }
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("datasetKeys: {e}"))?;
    reg.set("datasetKeys", keys)
        .map_err(|e| format!("install datasetKeys: {e}"))?;

    ctx.eval::<(), _>(
        "globalThis[Symbol.for('pluto.registry')].datasetFactory = function (id) { \
           const reg = globalThis[Symbol.for('pluto.registry')]; \
           return new Proxy({}, { \
             get(t, p) { \
               if (typeof p !== 'string') return undefined; \
               return reg.datasetGet(id, p); \
             }, \
             set(t, p, v) { \
               if (typeof p !== 'string') return false; \
               reg.datasetSet(id, p, String(v)); \
               return true; \
             }, \
             deleteProperty(t, p) { \
               if (typeof p === 'string') reg.datasetDelete(id, p); \
               return true; \
             }, \
             has(t, p) { \
               return typeof p === 'string' && reg.datasetGet(id, p) !== undefined; \
             }, \
             ownKeys(t) { return reg.datasetKeys(id); }, \
             getOwnPropertyDescriptor(t, p) { \
               const v = reg.datasetGet(id, p); \
               if (v === undefined) return undefined; \
               return { value: v, writable: true, enumerable: true, configurable: true }; \
             } \
           }); \
         };",
    )
    .map_err(|e| format!("install datasetFactory: {e}"))?;
    Ok(())
}
/// Record 129: `CSSStyleDeclaration` IDL attributes. The style
/// object used to be a plain object, so `el.style.color = "red"`
/// (or `el.style["background-blend-mode"] = "multiply"`, the form
/// the WPT parsing/computed/inheritance helpers all use) set an
/// unread expando and the host style never changed — every
/// parsing/computed/inheritance test failed at the assignment,
/// whatever the cascade modelled. The `style` getter now wraps
/// the declaration object in a Proxy (same shape as `dataset`):
/// reads/writes of a known CSS property name — camelCase
/// (`backgroundColor`) or kebab-case (`background-color`),
/// `cssFloat` for `float` — route through the host style text
/// live, while `cssText` / `setProperty` / `getPropertyValue` /
/// `removeProperty` keep working through the prototype. Setting
/// a value outside a grammar-checked property's grammar
/// (`isolation: none`, `mix-blend-mode: auto`) is silently
/// ignored, per CSSOM; other properties are stored as written,
/// preserving the existing lenient behaviour.
pub fn install_style_helpers<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;

    // styleKebab(name) -> kebab-case known property, or "".
    let kebab = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>, name: Coerced<String>| -> rquickjs::Result<String> {
            let name = name.0;
            if name == "cssFloat" {
                return Ok("float".to_string());
            }
            let kebab = camel_to_kebab(&name);
            if pluto_css::KNOWN_PROPERTIES.contains(&kebab.as_str()) {
                Ok(kebab)
            } else {
                Ok(String::new())
            }
        },
    )
    .map_err(|e| format!("styleKebab: {e}"))?;
    reg.set("styleKebab", kebab)
        .map_err(|e| format!("install styleKebab: {e}"))?;

    // styleGet(wrapperId, kebab) -> string | undefined.
    let b = Rc::clone(bindings);
    let get = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, id: f64, prop: Coerced<String>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied() else {
                return Ok(js(&ctx, rquickjs::Undefined));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, rquickjs::Undefined)),
            };
            let css = host.borrow().style_text(key).unwrap_or_default();
            let name = prop.to_ascii_lowercase();
            Ok(
                match parse_style_text(&css).into_iter().find(|(n, _)| *n == name) {
                    Some((_, v)) => js(&ctx, v),
                    None => js(&ctx, rquickjs::Undefined),
                },
            )
        },
    )
    .map_err(|e| format!("styleGet: {e}"))?;
    reg.set("styleGet", get)
        .map_err(|e| format!("install styleGet: {e}"))?;

    // styleSet(wrapperId, kebab, value) -> bool (stored?).
    let b = Rc::clone(bindings);
    let set = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>,
              id: f64,
              prop: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<bool> {
            let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied() else {
                return Ok(false);
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(false),
            };
            let name = prop.to_ascii_lowercase();
            let value = value.0;
            // An empty value removes the declaration (CSSOM);
            // a value outside a grammar-checked property's
            // grammar is silently ignored, never stored.
            if value.is_empty() {
                return Ok(write_style_declaration(&host, key, &name, None));
            }
            if let Some(valid) = pluto_css::grammar_checked_value(&name, &value)
                && !valid
            {
                return Ok(false);
            }
            Ok(write_style_declaration(
                &host,
                key,
                &name,
                Some(value.as_str()),
            ))
        },
    )
    .map_err(|e| format!("styleSet: {e}"))?;
    reg.set("styleSet", set)
        .map_err(|e| format!("install styleSet: {e}"))?;

    // styleRemove(wrapperId, kebab).
    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>, id: f64, prop: Coerced<String>| -> rquickjs::Result<()> {
            if let Some(key) = b.borrow().wrapper_keys.get(&(id as u64)).copied()
                && let Ok(host) = host_of(&b)
            {
                let name = prop.to_ascii_lowercase();
                write_style_declaration(&host, key, &name, None);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("styleRemove: {e}"))?;
    reg.set("styleRemove", remove)
        .map_err(|e| format!("install styleRemove: {e}"))?;

    ctx.eval::<(), _>(
        "globalThis[Symbol.for('pluto.registry')].styleFactory = function (id, target) { \
           const reg = globalThis[Symbol.for('pluto.registry')]; \
           return new Proxy(target, { \
             get(t, p, receiver) { \
               if (typeof p === 'symbol') return Reflect.get(t, p, receiver); \
               if (typeof p === 'string') { \
                 if (p in t) return Reflect.get(t, p, receiver); \
                 const kebab = reg.styleKebab(p); \
                 if (kebab) { \
                   const v = reg.styleGet(id, kebab); \
                   return v === undefined ? '' : v; \
                 } \
               } \
               return Reflect.get(t, p, receiver); \
             }, \
             set(t, p, v, receiver) { \
               if (typeof p === 'symbol') return Reflect.set(t, p, v, receiver); \
               if (typeof p === 'string') { \
                 if (p in t) return Reflect.set(t, p, v, receiver); \
                 const kebab = reg.styleKebab(p); \
                 if (kebab) { reg.styleSet(id, kebab, String(v)); return true; } \
               } \
               return Reflect.set(t, p, v, receiver); \
             }, \
             deleteProperty(t, p) { \
               if (typeof p === 'string') { \
                 const kebab = reg.styleKebab(p); \
                 if (kebab) { reg.styleRemove(id, kebab); return true; } \
               } \
               return Reflect.deleteProperty(t, p); \
             }, \
             has(t, p) { \
               if (typeof p === 'string' && reg.styleKebab(p)) return true; \
               return Reflect.has(t, p); \
             } \
           }); \
         };",
    )
    .map_err(|e| format!("install styleFactory: {e}"))?;
    Ok(())
}

/// Write one declaration into an element's inline `style` text:
/// replace the existing value or append it, or remove it when
/// `value` is `None` (shared by `setProperty` and the style
/// Proxy's `styleSet` / `styleRemove`).
fn write_style_declaration(
    host: &Rc<RefCell<Box<dyn crate::host::DomHost>>>,
    key: crate::host::DomKey,
    name: &str,
    value: Option<&str>,
) -> bool {
    let css = host.borrow().style_text(key).unwrap_or_default();
    let mut decls = parse_style_text(&css);
    match value {
        Some(v) => match decls.iter_mut().find(|(n, _)| *n == name) {
            Some((_, old)) => *old = v.to_string(),
            None => decls.push((name.to_string(), v.to_string())),
        },
        None => decls.retain(|(n, _)| *n != name),
    }
    host.borrow_mut()
        .set_style_text(key, &serialise_style_text(&decls))
}

/// `CharacterData.data` on the Text prototype (Stage 8 Rec 7):
/// the JS-visible character-data mutation — setting it queues a
/// `characterData` record (old text) for observing
/// `MutationObserver`s.
fn install_text_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    text: &Object<'js>,
) -> Result<(), String> {
    let b = Rc::clone(bindings);
    let get_data =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // The node's OWN character data (text or comment), not
            // the subtree text: `textContent` of a comment is "" —
            // the comment's data lives only in `character_data`.
            Ok(match host.borrow().character_data(key) {
                Some(t) => js(&ctx, t),
                None => js_null(&ctx),
            })
        };
    let b = Rc::clone(bindings);
    let set_data = move |ctx: Ctx<'js>,
                         This(this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        let data = to_dom_string(&ctx, &value)?;
        if !host.borrow_mut().set_character_data(key, &data) {
            return Err(throw_type_error(
                &ctx,
                "CharacterData.data: the node is not a text or comment node",
            ));
        }
        Ok(())
    };
    def_accessor(ctx, text, "data", get_data, set_data)?;
    Ok(())
}

fn install_attr_accessor<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    element: &Object<'js>,
    prop: &str,
    attr: &str,
) -> Result<(), String> {
    let attr = attr.to_string();
    let b = Rc::clone(bindings);
    let a = attr.clone();
    let get = move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
        let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
            return Ok(js(&ctx, ""));
        };
        let host = match host_of(&b) {
            Ok(h) => h,
            Err(_) => return Ok(js(&ctx, "")),
        };
        Ok(match host.borrow().get_attribute(key, &a) {
            Some(v) => js(&ctx, v),
            None => js(&ctx, ""),
        })
    };
    let b = Rc::clone(bindings);
    let set = move |ctx: Ctx<'js>,
                    This(this): This<Object<'js>>,
                    value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let text = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        let old = host.borrow().get_attribute(key, &attr);
        if !host.borrow_mut().set_attribute(key, &attr, &text) {
            return Err(throw_type_error(
                &ctx,
                "the element is no longer in the document",
            ));
        }
        ce_attribute(&ctx, &b, key, &attr, old.as_deref(), Some(&text));
        Ok(())
    };
    def_accessor(ctx, element, prop, get, set)
}

/// XML `Name` sanity for attribute names (M4 subset: ASCII letters,
/// digits, `_`, `-`, `.`, `:` after a valid first character).
fn validate_attr_name(ctx: &Ctx<'_>, name: &str) -> rquickjs::Result<()> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_' || c == ':')
        .unwrap_or(false);
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'));
    if !first_ok || !rest_ok {
        return Err(throw_dom(
            ctx,
            "InvalidCharacterError",
            "the attribute name contains an invalid character",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- classList

/// Split a `class` attribute value into tokens.
fn class_tokens(class: &str) -> Vec<String> {
    class
        .split_ascii_whitespace()
        .map(|s| s.to_string())
        .collect()
}

fn install_token_list_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    list: &Object<'js>,
) -> Result<(), String> {
    // The element key behind a classList object (via its domkey id).
    let key_of = |ctx: &Ctx<'js>,
                  b: &Rc<RefCell<BindingState>>,
                  this: &Object<'js>|
     -> rquickjs::Result<DomKey> { dom_key_of_this(ctx, b, this) };
    let b = Rc::clone(bindings);
    let contains = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              token: Coerced<String>|
              -> rquickjs::Result<bool> {
            let key = key_of(&ctx, &b, &this)?;
            validate_token(&ctx, &token)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(false),
            };
            let class = host
                .borrow()
                .get_attribute(key, "class")
                .unwrap_or_default();
            Ok(class_tokens(&class).iter().any(|t| t == token.as_str()))
        },
    )
    .map_err(|e| format!("classList.contains: {e}"))?;
    def_method(ctx, list, "contains", contains)?;

    let b = Rc::clone(bindings);
    let add = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              tokens: Rest<Coerced<String>>|
              -> rquickjs::Result<()> {
            let key = key_of(&ctx, &b, &this)?;
            for t in &tokens.0 {
                validate_token(&ctx, t)?;
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let old = host.borrow().get_attribute(key, "class");
            let class = old.clone().unwrap_or_default();
            let mut list = class_tokens(&class);
            for t in &tokens.0 {
                if !list.iter().any(|x| x == t.as_str()) {
                    list.push(t.to_string());
                }
            }
            let new_class = list.join(" ");
            if !host.borrow_mut().set_attribute(key, "class", &new_class) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            ce_attribute(&ctx, &b, key, "class", old.as_deref(), Some(&new_class));
            Ok(())
        },
    )
    .map_err(|e| format!("classList.add: {e}"))?;
    def_method(ctx, list, "add", add)?;

    let b = Rc::clone(bindings);
    let remove = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              tokens: Rest<Coerced<String>>|
              -> rquickjs::Result<()> {
            let key = key_of(&ctx, &b, &this)?;
            for t in &tokens.0 {
                validate_token(&ctx, t)?;
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let old = host.borrow().get_attribute(key, "class");
            let class = old.clone().unwrap_or_default();
            let mut list = class_tokens(&class);
            for t in &tokens.0 {
                list.retain(|x| x != t.as_str());
            }
            let new_class = list.join(" ");
            if !host.borrow_mut().set_attribute(key, "class", &new_class) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            ce_attribute(&ctx, &b, key, "class", old.as_deref(), Some(&new_class));
            Ok(())
        },
    )
    .map_err(|e| format!("classList.remove: {e}"))?;
    def_method(ctx, list, "remove", remove)?;

    let b = Rc::clone(bindings);
    let toggle = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              token: Coerced<String>,
              force: Opt<bool>|
              -> rquickjs::Result<bool> {
            let key = key_of(&ctx, &b, &this)?;
            validate_token(&ctx, &token)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let old = host.borrow().get_attribute(key, "class");
            let class = old.clone().unwrap_or_default();
            let mut list = class_tokens(&class);
            let present = list.iter().any(|x| x == token.as_str());
            let want = force.0.unwrap_or(!present);
            if want && !present {
                list.push(token.to_string());
            } else if !want && present {
                list.retain(|x| x != token.as_str());
            }
            let new_class = list.join(" ");
            if !host.borrow_mut().set_attribute(key, "class", &new_class) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            ce_attribute(&ctx, &b, key, "class", old.as_deref(), Some(&new_class));
            Ok(want)
        },
    )
    .map_err(|e| format!("classList.toggle: {e}"))?;
    def_method(ctx, list, "toggle", toggle)?;

    // `value`: the serialized token list.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        list,
        "value",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = key_of(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(js(
                &ctx,
                host.borrow()
                    .get_attribute(key, "class")
                    .unwrap_or_default(),
            ))
        },
    )?;
    Ok(())
}

fn validate_token(ctx: &Ctx<'_>, token: &str) -> rquickjs::Result<()> {
    if token.is_empty() {
        return Err(throw_dom(ctx, "SyntaxError", "the token is empty"));
    }
    if token.chars().any(|c| c.is_whitespace()) {
        return Err(throw_dom(
            ctx,
            "InvalidCharacterError",
            "the token contains whitespace",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- style

/// Parse a `style` attribute into `(name, value)` pairs, preserving
/// order. Values are kept verbatim (M4: no CSS parsing — the full
/// CSSOM is later; `cssText` round-trips through this split).
fn parse_style_text(css: &str) -> Vec<(String, String)> {
    css.split(';')
        .filter_map(|decl| {
            let (name, value) = decl.split_once(':')?;
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name.is_empty() {
                None
            } else {
                Some((name, value))
            }
        })
        .collect()
}

fn serialise_style_text(decls: &[(String, String)]) -> String {
    decls
        .iter()
        .map(|(n, v)| format!("{n}: {v};"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn install_style_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    style: &Object<'js>,
) -> Result<(), String> {
    let key_of = |ctx: &Ctx<'js>,
                  b: &Rc<RefCell<BindingState>>,
                  this: &Object<'js>|
     -> rquickjs::Result<DomKey> { dom_key_of_this(ctx, b, this) };
    // cssText accessor.
    let b = Rc::clone(bindings);
    let get_css =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let key = key_of(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(js(&ctx, host.borrow().style_text(key).unwrap_or_default()))
        };
    let b = Rc::clone(bindings);
    let set_css = move |ctx: Ctx<'js>,
                        This(this): This<Object<'js>>,
                        value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = key_of(&ctx, &b, &this)?;
        let css = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        if !host.borrow_mut().set_style_text(key, &css) {
            return Err(throw_type_error(
                &ctx,
                "the element is no longer in the document",
            ));
        }
        Ok(())
    };
    def_accessor(ctx, style, "cssText", get_css, set_css)?;

    // setProperty / getPropertyValue / removeProperty.
    let b = Rc::clone(bindings);
    let set_prop = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<()> {
            let key = key_of(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let name = name.to_ascii_lowercase();
            // Record 129: same grammar validation as the IDL
            // attribute path — an invalid value for a
            // grammar-checked property is ignored, per CSSOM.
            // An empty value removes the declaration.
            let stored = if value.is_empty() {
                write_style_declaration(&host, key, &name, None)
            } else if pluto_css::grammar_checked_value(&name, &value).is_none_or(|v| v) {
                write_style_declaration(&host, key, &name, Some(value.as_str()))
            } else {
                true
            };
            if !stored {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            Ok(())
        },
    )
    .map_err(|e| format!("style.setProperty: {e}"))?;
    def_method(ctx, style, "setProperty", set_prop)?;

    let b = Rc::clone(bindings);
    let get_prop = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = key_of(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            let css = host.borrow().style_text(key).unwrap_or_default();
            let name = name.to_ascii_lowercase();
            Ok(
                match parse_style_text(&css).into_iter().find(|(n, _)| *n == name) {
                    Some((_, v)) => js(&ctx, v),
                    None => js(&ctx, ""),
                },
            )
        },
    )
    .map_err(|e| format!("style.getPropertyValue: {e}"))?;
    def_method(ctx, style, "getPropertyValue", get_prop)?;

    let b = Rc::clone(bindings);
    let remove_prop = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = key_of(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let css = host.borrow().style_text(key).unwrap_or_default();
            let name = name.to_ascii_lowercase();
            let old = parse_style_text(&css)
                .into_iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v);
            if !write_style_declaration(&host, key, &name, None) {
                return Err(throw_type_error(
                    &ctx,
                    "the element is no longer in the document",
                ));
            }
            Ok(match old {
                Some(v) => js(&ctx, v),
                None => js(&ctx, ""),
            })
        },
    )
    .map_err(|e| format!("style.removeProperty: {e}"))?;
    def_method(ctx, style, "removeProperty", remove_prop)?;
    Ok(())
}

// ---------------------------------------------------------------- document

/// DocumentFragment methods (WHATWG fix round 3): the ParentNode
/// surface a `<template>`'s `content` fragment needs — `children`
/// plus `querySelector` / `querySelectorAll` scoped at the
/// fragment. Everything else comes from the Node prototype above
/// it (`childNodes`, `textContent`, `appendChild`, `cloneNode`,
/// …). No `getElementById` yet (follow-up with the rest of the
/// NonElementParentNode surface).
fn install_fragment_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    fragment: &Object<'js>,
) -> Result<(), String> {
    // children: the element children only (a plain JS Array in
    // M4, like the element getter).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        fragment,
        "children",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(Value::from(Array::new(ctx.clone())?));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            if !host.borrow().validate(key) {
                evict_wrapper(&ctx, &b, key);
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            // Record 129: a live `HTMLCollection`, not a snapshot
            // array.
            make_collection(&ctx, &b, "children", key, "", "")
        },
    )?;

    // querySelector / querySelectorAll, scoped at the fragment.
    let b = Rc::clone(bindings);
    let qs = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            wrap_or_null(&ctx, &b, host.borrow().query_selector(key, &selector))
        },
    )
    .map_err(|e| format!("fragment.querySelector: {e}"))?;
    def_method(ctx, fragment, "querySelector", qs)?;

    let b = Rc::clone(bindings);
    let qsa = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let keys = host.borrow().query_selector_all(key, &selector);
            let arr = Array::new(ctx.clone())?;
            for (i, k) in keys.into_iter().enumerate() {
                if let Ok(w) = wrap_node(&ctx, &b, k) {
                    arr.set(i, Value::from(w))?;
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("fragment.querySelectorAll: {e}"))?;
    def_method(ctx, fragment, "querySelectorAll", qsa)?;
    Ok(())
}

/// ShadowRoot methods (record 160): `host`, `mode`, `innerHTML`,
/// `getElementById`. The ParentNode surface (`children`,
/// `querySelector`, …) inherits from DocumentFragment.prototype;
/// tree surgery from Node.prototype.
fn install_shadow_root_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    shadow_root: &Object<'js>,
) -> Result<(), String> {
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        shadow_root,
        "host",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            wrap_or_null(&ctx, &b, host.borrow().shadow_host(key))
        },
    )?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        shadow_root,
        "mode",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js_null(&ctx));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            Ok(match host.borrow().shadow_mode(key) {
                Some(m) => js(&ctx, m),
                None => js_null(&ctx),
            })
        },
    )?;
    // delegatesFocus / clonable / serializable / slotAssignment
    // read back the stored init (Shadow DOM completion).
    for (name, which) in [
        ("delegatesFocus", 0u8),
        ("clonable", 1),
        ("serializable", 2),
        ("slotAssignment", 3),
    ] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            shadow_root,
            name,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                    return Ok(js_null(&ctx));
                };
                let host = match host_of(&b) {
                    Ok(h) => h,
                    Err(_) => return Ok(js_null(&ctx)),
                };
                let Some(init) = host.borrow().shadow_options(key) else {
                    return Ok(js_null(&ctx));
                };
                Ok(match which {
                    0 => js(&ctx, init.delegates_focus),
                    1 => js(&ctx, init.clonable),
                    2 => js(&ctx, init.serializable),
                    _ => js(&ctx, init.slot_assignment),
                })
            },
        )?;
    }
    // innerHTML on the shadow tree (fragment parse, scripts
    // inert — via the host, same path as Element.innerHTML).
    let b = Rc::clone(bindings);
    let get_html =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = dom_key_of_this_opt(&ctx, &b, &this)? else {
                return Ok(js(&ctx, ""));
            };
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(match host.borrow().inner_html(key) {
                Some(h) => js(&ctx, h),
                None => js(&ctx, ""),
            })
        };
    let b = Rc::clone(bindings);
    let set_html = move |ctx: Ctx<'js>,
                         This(this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        let key = dom_key_of_this(&ctx, &b, &this)?;
        let html = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        let old_children = host.borrow().children(key);
        if !host.borrow_mut().set_inner_html(key, &html) {
            return Err(throw_type_error(
                &ctx,
                "the shadow root is no longer in the document",
            ));
        }
        for child in old_children {
            ce_removed(&ctx, &b, child);
        }
        ce_subtree(&ctx, &b, key, false);
        Ok(())
    };
    def_accessor(ctx, shadow_root, "innerHTML", get_html, set_html)?;
    // getElementById scoped to the shadow tree.
    let b = Rc::clone(bindings);
    let by_id = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              id: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            let found = find_by_id_in(&**host.borrow(), key, &id);
            wrap_or_null(&ctx, &b, found)
        },
    )
    .map_err(|e| format!("shadowRoot.getElementById: {e}"))?;
    def_method(ctx, shadow_root, "getElementById", by_id)?;
    // elementFromPoint scoped to the shadow tree (record 160):
    // internals report themselves; deeper shadow trees retarget
    // to their host within this tree.
    let b = Rc::clone(bindings);
    let efp = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              x: Coerced<f64>,
              y: Coerced<f64>|
              -> rquickjs::Result<Value<'js>> {
            let root_key = dom_key_of_this(&ctx, &b, &this)?;
            if !x.is_finite() || !y.is_finite() {
                return Ok(js_null(&ctx));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let key = { host.borrow_mut().hit_test(*x as f32, *y as f32) }
                .map(|k| retarget_key(&host, k, Some(root_key)));
            match key {
                Some(key) => wrap_node(&ctx, &b, key).map(Value::from),
                None => Ok(js_null(&ctx)),
            }
        },
    )
    .map_err(|e| format!("shadowRoot.elementFromPoint: {e}"))?;
    def_method(ctx, shadow_root, "elementFromPoint", efp)?;
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        shadow_root,
        "activeElement",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let root_key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            let key = host.borrow().active_element().and_then(|k| {
                let r = retarget_key(&host, k, Some(root_key));
                // Only report focus inside this shadow tree.
                let mut cur = r;
                loop {
                    if cur == root_key {
                        return Some(r);
                    }
                    match host.borrow().parent(cur) {
                        Some(p) => cur = p,
                        None => return None,
                    }
                }
            });
            wrap_or_null(&ctx, &b, key)
        },
    )?;
    Ok(())
}

/// HTMLSlotElement methods (record 160, completed): `name`,
/// `assignedNodes(options?)`, `assignedElements(options?)`,
/// `assign(...nodes)` for manual-assignment roots.
fn install_slot_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    slot: &Object<'js>,
) -> Result<(), String> {
    install_attr_accessor(ctx, bindings, slot, "name", "name")?;
    for (name, elements_only) in [("assignedNodes", false), ("assignedElements", true)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Object<'js>>,
                  options: Opt<Value<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let key = dom_key_of_this(&ctx, &b, &this)?;
                let host = match host_of(&b) {
                    Ok(h) => h,
                    Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
                };
                let flatten = options
                    .0
                    .as_ref()
                    .and_then(|v| v.as_object())
                    .and_then(|o| o.get::<_, bool>("flatten").ok())
                    .unwrap_or(false);
                let mut keys = host.borrow().assigned_nodes(key, flatten);
                if elements_only {
                    keys.retain(|k| host.borrow().node_type(*k) == Some(1));
                }
                elements_array(&ctx, &b, keys)
            },
        )
        .map_err(|e| format!("slot.{name}: {e}"))?;
        def_method(ctx, slot, name, f)?;
    }
    // assign(...nodes): manual assignment only; the host
    // validates (NotSupportedError outside a manual tree,
    // NotFoundError for a non-host-child) before mutating.
    let b = Rc::clone(bindings);
    let assign = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            let mut nodes: Vec<DomKey> = Vec::with_capacity(args.len());
            for arg in args.iter() {
                nodes.push(node_arg(&ctx, &b, arg)?);
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            host.borrow_mut()
                .assign_slot(key, &nodes)
                .map_err(|e| throw_host_error(&ctx, e))?;
            Ok(())
        },
    )
    .map_err(|e| format!("slot.assign: {e}"))?;
    def_method(ctx, slot, "assign", assign)?;
    Ok(())
}

/// True when `key` is the tab's own document node (as opposed to a
/// detached `createHTMLDocument` tree, record 155). The document
/// getters below read the host's main-document answers for the
/// former and walk the detached tree for the latter — a detached
/// document must never report the tab's body/head/title.
fn is_main_document(bindings: &Rc<RefCell<BindingState>>, key: DomKey) -> bool {
    match host_of(bindings) {
        Ok(h) => h.borrow().document_node() == Some(key),
        Err(_) => true,
    }
}

/// First child element of `parent` with tag `tag`, if any.
fn child_element(host: &dyn DomHost, parent: DomKey, tag: &str) -> Option<DomKey> {
    host.children(parent)
        .into_iter()
        .find(|&k| host.tag_name(k).as_deref() == Some(tag))
}

/// A part of a detached document tree: 0 = documentElement,
/// 1 = body, 2 = head (the `install_document_methods` getter ids).
fn detached_part(host: &dyn DomHost, doc: DomKey, which: u8) -> Option<DomKey> {
    let html = child_element(host, doc, "html")?;
    match which {
        0 => Some(html),
        1 => child_element(host, html, "body"),
        _ => child_element(host, html, "head"),
    }
}

/// First node in `root`'s subtree (inclusive, document order)
/// whose `id` attribute is `id` — `getElementById` scoped to a
/// detached document, whose nodes the host's id index (connected
/// nodes only) deliberately does not contain.
fn find_by_id_in(host: &dyn DomHost, root: DomKey, id: &str) -> Option<DomKey> {
    let mut stack = vec![root];
    while let Some(key) = stack.pop() {
        if host.get_attribute(key, "id").as_deref() == Some(id) {
            return Some(key);
        }
        let kids = host.children(key);
        for kid in kids.iter().rev() {
            stack.push(*kid);
        }
    }
    None
}

/// Record `doc` as the owner document of every node in its tree
/// (record 155), so `ownerDocument` answers correctly even for
/// nodes later detached from the tree.
fn record_owner_tree(bindings: &Rc<RefCell<BindingState>>, doc: DomKey) {
    let Ok(host) = host_of(bindings) else { return };
    let mut stack = vec![doc];
    let mut keys = Vec::new();
    while let Some(key) = stack.pop() {
        keys.push(key);
        stack.extend(host.borrow().children(key));
    }
    let mut state = bindings.borrow_mut();
    for key in keys {
        state.owner_documents.insert(key, doc);
    }
}

fn install_document_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    document: &Object<'js>,
) -> Result<(), String> {
    // documentElement / body / head.
    for (prop, getter) in [("documentElement", 0u8), ("body", 1u8), ("head", 2u8)] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            document,
            prop,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                // `this` is the document wrapper; validate it, then read
                // the part from THAT document (record 155: a detached
                // `createHTMLDocument` tree reports its own
                // html/body/head, never the tab's).
                let this_key = dom_key_of_this(&ctx, &b, &this)?;
                let host = match host_of(&b) {
                    Ok(h) => h,
                    Err(_) => return Ok(js_null(&ctx)),
                };
                let key = if is_main_document(&b, this_key) {
                    match getter {
                        0 => host.borrow().document_element(),
                        1 => host.borrow().body(),
                        _ => host.borrow().head(),
                    }
                } else {
                    detached_part(&**host.borrow(), this_key, getter)
                };
                wrap_or_null(&ctx, &b, key)
            },
        )?;
    }

    // title.
    let b = Rc::clone(bindings);
    let get_title =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let this_key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            if is_main_document(&b, this_key) {
                return Ok(js(&ctx, host.borrow().title().unwrap_or_default()));
            }
            // Detached document (record 155): its own head > title.
            let host = host.borrow();
            let title = detached_part(&**host, this_key, 2)
                .and_then(|head| child_element(&**host, head, "title"))
                .and_then(|t| host.text_content(t))
                .unwrap_or_default();
            Ok(js(&ctx, title))
        };
    let b = Rc::clone(bindings);
    let set_title = move |ctx: Ctx<'js>,
                          This(this): This<Object<'js>>,
                          value: Value<'js>|
          -> rquickjs::Result<()> {
        let this_key = dom_key_of_this(&ctx, &b, &this)?;
        let text = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        if is_main_document(&b, this_key) {
            if !host.borrow_mut().set_title(&text) {
                return Err(throw_type_error(&ctx, "the document has no head"));
            }
            return Ok(());
        }
        // Detached document (record 155): update (or create) its
        // own head > title, leaving the tab's title untouched.
        let mut host = host.borrow_mut();
        let Some(head) = detached_part(&**host, this_key, 2) else {
            return Err(throw_type_error(&ctx, "the document has no head"));
        };
        let title_el = match child_element(&**host, head, "title") {
            Some(t) => t,
            None => {
                let Some(t) = host.create_element("title") else {
                    return Err(throw_type_error(&ctx, "could not create title"));
                };
                host.append_child(head, t)
                    .map_err(|e| throw_host_error(&ctx, e))?;
                t
            }
        };
        host.set_text_content(title_el, &text);
        Ok(())
    };
    def_accessor(ctx, document, "title", get_title, set_title)?;

    // currentScript (record 177): the classic script element
    // whose code is executing right now, null otherwise.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "currentScript",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            if host_of(&b).is_err() {
                return Ok(js_null(&ctx));
            }
            let this_key = dom_key_of_this(&ctx, &b, &this)?;
            if !is_main_document(&b, this_key) {
                return Ok(js_null(&ctx));
            }
            let key = b.borrow().current_script;
            wrap_or_null(&ctx, &b, key)
        },
    )?;

    // baseURI (record 106): the document's effective base URL —
    // the `<base href>` URL when one is present, else the
    // document URL. Read-only; a script that wants to move the
    // base edits the `<base>` element, and the next read sees it
    // (the production host computes it from the live DOM).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "baseURI",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(js(
                &ctx,
                host.borrow().effective_base_url().unwrap_or_default(),
            ))
        },
    )?;

    // getElementById.
    let b = Rc::clone(bindings);
    let by_id = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              id: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let this_key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            if is_main_document(&b, this_key) {
                return wrap_or_null(&ctx, &b, host.borrow().get_element_by_id(&id));
            }
            // Detached document (record 155): search its own tree.
            let key = find_by_id_in(&**host.borrow(), this_key, &id);
            wrap_or_null(&ctx, &b, key)
        },
    )
    .map_err(|e| format!("getElementById: {e}"))?;
    def_method(ctx, document, "getElementById", by_id)?;

    // querySelector / querySelectorAll, scoped at the document node.
    let b = Rc::clone(bindings);
    let qs = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            wrap_or_null(&ctx, &b, host.borrow().query_selector(scope, &selector))
        },
    )
    .map_err(|e| format!("document.querySelector: {e}"))?;
    def_method(ctx, document, "querySelector", qs)?;

    let b = Rc::clone(bindings);
    let qsa = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              selector: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let keys = host.borrow().query_selector_all(scope, &selector);
            let arr = Array::new(ctx.clone())?;
            for (i, k) in keys.into_iter().enumerate() {
                if let Ok(w) = wrap_node(&ctx, &b, k) {
                    arr.set(i, Value::from(w))?;
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("document.querySelectorAll: {e}"))?;
    def_method(ctx, document, "querySelectorAll", qsa)?;

    // getElementsByTagName / getElementsByClassName /
    // getElementsByName, scoped at the document node (fresh
    // snapshot arrays per access — M4, not live collections).
    let b = Rc::clone(bindings);
    let doc_by_tag = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              tag: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            // Record 129: a live `HTMLCollection`.
            make_collection(&ctx, &b, "tag", scope, &tag, "")
        },
    )
    .map_err(|e| format!("document.getElementsByTagName: {e}"))?;
    def_method(ctx, document, "getElementsByTagName", doc_by_tag)?;

    let b = Rc::clone(bindings);
    let doc_by_class = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              classes: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            if classes.split_ascii_whitespace().next().is_none() {
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            // Record 129: a live `HTMLCollection`.
            make_collection(&ctx, &b, "class", scope, &classes, "")
        },
    )
    .map_err(|e| format!("document.getElementsByClassName: {e}"))?;
    def_method(ctx, document, "getElementsByClassName", doc_by_class)?;

    let b = Rc::clone(bindings);
    let doc_by_name = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
            let selector = format!("[name=\"{escaped}\"]");
            elements_array(&ctx, &b, host.borrow().query_selector_all(scope, &selector))
        },
    )
    .map_err(|e| format!("document.getElementsByName: {e}"))?;
    def_method(ctx, document, "getElementsByName", doc_by_name)?;

    // document.images: the `<img>` elements in document order
    // (fresh snapshot; each wrapper carries the image prototype).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "images",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let scope = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            elements_array(&ctx, &b, host.borrow().query_selector_all(scope, "img"))
        },
    )?;

    // document.forms: the `<form>` elements in document order.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "forms",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(Value::from(Array::new(ctx.clone())?)),
            };
            elements_array(&ctx, &b, host.borrow().document_forms())
        },
    )?;

    // document.activeElement: the focused element, or `<body>`
    // when nothing is focused (null when there is no body yet).
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "activeElement",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let doc_key = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js_null(&ctx)),
            };
            // Record 160: focus inside a shadow tree reports the host.
            let key = {
                let h = host.borrow();
                h.active_element()
                    .map(|k| retarget_key(&host, k, Some(doc_key)))
                    .or_else(|| h.body())
            };
            match key {
                Some(key) => Ok(Value::from(wrap_node(&ctx, &b, key)?)),
                None => Ok(js_null(&ctx)),
            }
        },
    )?;

    // document.cookie (Stage 13 Rec 10c): non-HttpOnly cookies
    // for the document origin; writes go through the jar's
    // `store_set_cookie` semantics in the host.
    let b = Rc::clone(bindings);
    let get_cookie =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = match host_of(&b) {
                Ok(h) => h,
                Err(_) => return Ok(js(&ctx, "")),
            };
            Ok(js(
                &ctx,
                host.borrow().document_cookie().unwrap_or_default(),
            ))
        };
    let b = Rc::clone(bindings);
    let set_cookie = move |ctx: Ctx<'js>,
                           This(this): This<Object<'js>>,
                           value: Value<'js>|
          -> rquickjs::Result<()> {
        let _ = dom_key_of_this(&ctx, &b, &this)?;
        let text = to_dom_string(&ctx, &value)?;
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        host.borrow_mut().set_document_cookie(&text);
        Ok(())
    };
    def_accessor(ctx, document, "cookie", get_cookie, set_cookie)?;

    // document.implementation (record 155): a DOMImplementation
    // whose createHTMLDocument builds a real detached document
    // (Joel's log: `createHTMLDocument` missing broke page
    // scripts). Identity is per document, cached in the
    // registry's `implementations` Map by wrapper id.
    // `hasFeature` is the legacy always-true query. There is no
    // `createDocument` / `createDocumentType` yet — XML documents
    // are a separate round, and a half-built one would be a fake.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        document,
        "implementation",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let wid = wrapper_id_of(&ctx, &this).unwrap_or(0);
            let map = registry_map(&ctx, "implementations")?;
            let existing = map_get(&ctx, &map, wid)?;
            if let Some(obj) = existing.as_object() {
                return Ok(Value::from(obj.clone()));
            }
            let implementation = Object::new(ctx.clone())?;
            let b2 = Rc::clone(&b);
            let create_html = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      _this: This<Object<'js>>,
                      title: Opt<Value<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let title = match title.0 {
                        Some(v) if !v.is_undefined() => Some(to_dom_string(&ctx, &v)?),
                        _ => None,
                    };
                    let host = host_of(&b2).map_err(|e| throw_type_error(&ctx, &e))?;
                    let Some(key) = host.borrow_mut().create_html_document(title.as_deref()) else {
                        return Err(throw_type_error(&ctx, "could not create document"));
                    };
                    record_owner_tree(&b2, key);
                    wrap_node(&ctx, &b2, key).map(Value::from)
                },
            )
            .map_err(|e| throw_type_error(&ctx, &format!("createHTMLDocument: {e}")))?;
            implementation.set("createHTMLDocument", create_html)?;
            let has_feature = Function::new(
                ctx.clone(),
                move |_ctx: Ctx<'js>,
                      _this: This<Object<'js>>,
                      _feature: Opt<Value<'js>>,
                      _version: Opt<Value<'js>>|
                      -> rquickjs::Result<bool> { Ok(true) },
            )
            .map_err(|e| throw_type_error(&ctx, &format!("hasFeature: {e}")))?;
            implementation.set("hasFeature", has_feature)?;
            map_set(&ctx, &map, wid, Value::from(implementation.clone()))?;
            Ok(Value::from(implementation))
        },
    )?;

    // createElement / createTextNode.
    let b = Rc::clone(bindings);
    let create_el = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              tag: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let this_key = dom_key_of_this(&ctx, &b, &this)?;
            let tag = tag.to_ascii_lowercase();
            if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err(throw_dom(
                    &ctx,
                    "InvalidCharacterError",
                    "the tag name contains an invalid character",
                ));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_element(&tag) else {
                return Err(throw_type_error(&ctx, "could not create element"));
            };
            if !is_main_document(&b, this_key) {
                b.borrow_mut().owner_documents.insert(key, this_key);
            }
            // Record 156: a defined name upgrades at creation
            // (constructor runs, detached).
            ce_created(&ctx, &b, key);
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createElement: {e}"))?;
    def_method(ctx, document, "createElement", create_el)?;

    // createDocumentFragment (record 91): jQuery 1.9.1 calls it in
    // its support-detection IIFE at load; without it the init
    // throws "TypeError: not a function", `$` is never defined,
    // and every inline script using `$` throws — the microsoft.com
    // `$ is not defined` errors. The fragment wrapper is the
    // nodeType-11 "fragment" prototype (see `wrap_node`), so
    // `appendChild` / `cloneNode` / `lastChild` work on it like on
    // a template's `content`.
    let b = Rc::clone(bindings);
    let create_frag = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_document_fragment() else {
                return Err(throw_type_error(&ctx, "could not create document fragment"));
            };
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createDocumentFragment: {e}"))?;
    def_method(ctx, document, "createDocumentFragment", create_frag)?;

    // createEvent (record 126): the legacy
    // `document.createEvent(interface)` constructor. The event
    // constructors are pure JS (see `install_events`), so this
    // constructs one with an empty type — uninitialized until
    // `initEvent` / `initCustomEvent` / `initMouseEvent` runs.
    // Interfaces Pluto has no constructor for fall back to the
    // plain `Event` (the legacy `createEvent("UIEvents")` family
    // is all event-shaped); an unknown interface name throws
    // NotSupportedError, per spec.
    let b = Rc::clone(bindings);
    let create_ev = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              interface: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let ctor: &str = match interface.0.as_str() {
                "Event" | "Events" | "UIEvent" | "UIEvents" | "FocusEvent" | "WheelEvent"
                | "ProgressEvent" | "StorageEvent" | "PopStateEvent" | "HashChangeEvent"
                | "ErrorEvent" | "AnimationEvent" | "TransitionEvent" | "MessageEvent"
                | "CloseEvent" | "BeforeUnloadEvent" | "PageTransitionEvent" | "DragEvent"
                | "ClipboardEvent" | "CompositionEvent" | "TextEvent" | "TouchEvent"
                // Record 130: the legacy `HTMLEvents` /
                // `SVGEvents` aliases are `Event`, and the
                // device-motion/orientation interfaces have no
                // constructor in Pluto yet — `createEvent`
                // still returns an event-shaped object for them
                // (the WPT dispatch test only needs the
                // uninitialized-event error on dispatch).
                | "HTMLEvents" | "SVGEvents" | "DeviceMotionEvent"
                | "DeviceOrientationEvent" => "Event",
                "CustomEvent" => "CustomEvent",
                "MouseEvent" | "MouseEvents" | "PointerEvent" => "MouseEvent",
                "KeyboardEvent" | "KeyboardEvents" => "KeyboardEvent",
                "InputEvent" => "InputEvent",
                _ => {
                    return Err(throw_dom(
                        &ctx,
                        "NotSupportedError",
                        "createEvent: unknown event interface",
                    ));
                }
            };
            // The constructor name comes from the fixed match above,
            // never from raw page input, so this eval is safe.
            let event: Value<'js> = ctx
                .eval(format!("new {ctor}('')"))
                .map_err(|e| throw_type_error(&ctx, &format!("createEvent: {e}")))?;
            // Record 130: `createEvent` returns an UNINITIALIZED
            // event (DOM: `dispatchEvent` on it throws
            // `InvalidStateError` until an `init*` method runs).
            // The constructor sets the flag `true`, so clear it
            // here.
            if let Some(obj) = event.as_object() {
                obj.set("__pluto_initialized", false)?;
            }
            Ok(event)
        },
    )
    .map_err(|e| format!("createEvent: {e}"))?;
    def_method(ctx, document, "createEvent", create_ev)?;

    // createElementNS (Stage 15, M7 Phase 1, Rec 1): like
    // `createElement`, but the element is created in the given
    // namespace. `null` / `undefined` namespace means "no
    // namespace" (the HTML namespace here). The qualified name
    // is lowercased only for the HTML namespace — a foreign
    // `foreignObject` keeps its case — and may carry one `:` for
    // a `prefix:local` name.
    let b = Rc::clone(bindings);
    let create_el_ns = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              namespace: Value<'js>,
              tag: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let ns = if namespace.is_null() || namespace.is_undefined() {
                String::new()
            } else {
                to_dom_string(&ctx, &namespace)?
            };
            let mut tag = tag.to_string();
            if tag.is_empty()
                || !tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':')
                || tag.starts_with(':')
                || tag.ends_with(':')
            {
                return Err(throw_dom(
                    &ctx,
                    "InvalidCharacterError",
                    "the qualified name contains an invalid character",
                ));
            }
            if ns.is_empty() {
                tag = tag.to_ascii_lowercase();
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_element_ns(&ns, &tag) else {
                return Err(throw_type_error(&ctx, "could not create element"));
            };
            // Record 156: only the HTML namespace upgrades.
            if ns.is_empty() || ns == "http://www.w3.org/1999/xhtml" {
                ce_created(&ctx, &b, key);
            }
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createElementNS: {e}"))?;
    def_method(ctx, document, "createElementNS", create_el_ns)?;

    let b = Rc::clone(bindings);
    let create_text = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              data: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_text_node(&data) else {
                return Err(throw_type_error(&ctx, "could not create text node"));
            };
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createTextNode: {e}"))?;
    def_method(ctx, document, "createTextNode", create_text)?;

    // createComment(data) (Record 101): a detached comment node
    // (nodeType 8, nodeName "#comment"), via the host — same shape
    // as createTextNode.
    let b = Rc::clone(bindings);
    let create_comment = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              data: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host.borrow_mut().create_comment(&data) else {
                return Err(throw_type_error(&ctx, "could not create comment node"));
            };
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createComment: {e}"))?;
    def_method(ctx, document, "createComment", create_comment)?;

    // createProcessingInstruction(target, data) (record 129):
    // a detached PI node (nodeType 7, nodeName = target), via
    // the host — same shape as createComment. The target must
    // be a valid XML name and not "xml" (case-insensitive);
    // the data must not contain "?>".
    let b = Rc::clone(bindings);
    let create_pi = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              target: Coerced<String>,
              data: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            if !is_valid_xml_name(&target)
                || target.eq_ignore_ascii_case("xml")
                || data.contains("?>")
            {
                return Err(throw_dom(
                    &ctx,
                    "InvalidCharacterError",
                    "invalid processing instruction target or data",
                ));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(key) = host
                .borrow_mut()
                .create_processing_instruction(&target, &data)
            else {
                return Err(throw_type_error(
                    &ctx,
                    "could not create processing instruction",
                ));
            };
            wrap_node(&ctx, &b, key).map(Value::from)
        },
    )
    .map_err(|e| format!("createProcessingInstruction: {e}"))?;
    def_method(ctx, document, "createProcessingInstruction", create_pi)?;

    // createAttribute(name) (record 129): an `Attr` object
    // chained on `Attr.prototype` (which chains on
    // `Node.prototype`, so `attribute instanceof Node`).
    // Attrs are not host nodes — they carry no DomKey — so the
    // object is built directly and marked `__pluto_attr` for
    // the tree-surgery checks.
    let b = Rc::clone(bindings);
    let create_attr = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let name = name.to_ascii_lowercase();
            if !is_valid_xml_name(&name) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidCharacterError",
                    "the attribute name contains an invalid character",
                ));
            }
            let protos = registry_map(&ctx, "prototypes")?;
            let attr_proto: Object = protos.get("attr")?;
            let attr = Object::new_proto(ctx.clone(), Some(&attr_proto))?;
            attr.set("name", name)?;
            attr.set("value", "")?;
            attr.set("ownerElement", js_null(&ctx))?;
            attr.set("__pluto_attr", true)?;
            Ok(Value::from(attr))
        },
    )
    .map_err(|e| format!("createAttribute: {e}"))?;
    def_method(ctx, document, "createAttribute", create_attr)?;

    // getElementsByTagNameNS(namespace, localName) (record 129):
    // a fresh snapshot array per access, via the host's
    // `collection_items` walk (the selector matcher knows no
    // namespaces). The empty-name WPT file exercises the
    // namespace form with local `a` / `*`.
    let b = Rc::clone(bindings);
    let by_tag_ns = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              ns: Coerced<String>,
              local: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &this)?;
            // Record 129: a live `HTMLCollection`.
            make_collection(&ctx, &b, "tagNS", key, &local, &ns)
        },
    )
    .map_err(|e| format!("getElementsByTagNameNS: {e}"))?;
    def_method(ctx, document, "getElementsByTagNameNS", by_tag_ns)?;

    // elementFromPoint / elementsFromPoint (record 129):
    // hit-test the point in client (viewport) coordinates
    // against the layout actor. Non-finite coordinates, or a
    // point outside the viewport, return null / [] per spec.
    // The WPT hit-test pages do not scroll, so client
    // coordinates are used as page coordinates.
    let b = Rc::clone(bindings);
    let element_from_point = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              x: Coerced<f64>,
              y: Coerced<f64>|
              -> rquickjs::Result<Value<'js>> {
            let doc_key = dom_key_of_this(&ctx, &b, &this)?;
            if !x.is_finite() || !y.is_finite() {
                return Ok(js_null(&ctx));
            }
            let (vw, vh) = b.borrow().viewport.get();
            if *x < 0.0 || *y < 0.0 || *x > vw as f64 || *y > vh as f64 {
                return Ok(js_null(&ctx));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Drop the host borrow before wrapping: `wrap_node`
            // borrows the host cell itself (`node_type` /
            // `tag_name`), and holding this `RefMut` across it
            // panics "RefCell already mutably borrowed".
            let key = { host.borrow_mut().hit_test(*x as f32, *y as f32) }
                .map(|k| retarget_key(&host, k, Some(doc_key)));
            match key {
                Some(key) => wrap_node(&ctx, &b, key).map(Value::from),
                None => Ok(js_null(&ctx)),
            }
        },
    )
    .map_err(|e| format!("elementFromPoint: {e}"))?;
    def_method(ctx, document, "elementFromPoint", element_from_point)?;

    let b = Rc::clone(bindings);
    let elements_from_point = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              x: Coerced<f64>,
              y: Coerced<f64>|
              -> rquickjs::Result<Value<'js>> {
            let doc_key = dom_key_of_this(&ctx, &b, &this)?;
            if !x.is_finite() || !y.is_finite() {
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            let (vw, vh) = b.borrow().viewport.get();
            if *x < 0.0 || *y < 0.0 || *x > vw as f64 || *y > vh as f64 {
                return Ok(Value::from(Array::new(ctx.clone())?));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Drop the host borrow before wrapping (same hazard
            // as `elementFromPoint` above).
            let raw = { host.borrow_mut().hit_test_all(*x as f32, *y as f32) };
            let mut keys: Vec<DomKey> = Vec::new();
            for k in raw {
                let r = retarget_key(&host, k, Some(doc_key));
                if !keys.contains(&r) {
                    keys.push(r);
                }
            }
            elements_array(&ctx, &b, keys)
        },
    )
    .map_err(|e| format!("elementsFromPoint: {e}"))?;
    def_method(ctx, document, "elementsFromPoint", elements_from_point)?;

    // createRange() (record 108): a fresh range collapsed at
    // the document node.
    let b = Rc::clone(bindings);
    let create_range = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            range::create_range_object(&ctx, &b)
        },
    )
    .map_err(|e| format!("createRange: {e}"))?;
    def_method(ctx, document, "createRange", create_range)?;

    // getSelection() (record 108): the document selection
    // singleton — the same object `window.getSelection()`
    // returns.
    let b = Rc::clone(bindings);
    let get_selection = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            range::get_selection_object(&ctx, &b).map(Value::from)
        },
    )
    .map_err(|e| format!("document.getSelection: {e}"))?;
    def_method(ctx, document, "getSelection", get_selection)?;

    // write / writeln / open / close (the parser-side insertion-point
    // stack is the parser agent's job; the binding calls the host).
    let b = Rc::clone(bindings);
    let write = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let mut text = String::new();
            for arg in &args.0 {
                text.push_str(&to_dom_string(&ctx, arg)?);
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if !host.borrow_mut().document_write(&text) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "document.write is not available in this state",
                ));
            }
            Ok(())
        },
    )
    .map_err(|e| format!("document.write: {e}"))?;
    def_method(ctx, document, "write", write)?;

    let b = Rc::clone(bindings);
    let writeln = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let mut text = String::new();
            for arg in &args.0 {
                text.push_str(&to_dom_string(&ctx, arg)?);
            }
            text.push('\n');
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if !host.borrow_mut().document_write(&text) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "document.writeln is not available in this state",
                ));
            }
            Ok(())
        },
    )
    .map_err(|e| format!("document.writeln: {e}"))?;
    def_method(ctx, document, "writeln", writeln)?;

    let b = Rc::clone(bindings);
    let open = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            // Ignored from a parser-inserted script (host returns
            // false) — per spec, `open()` then simply does nothing.
            let _ = host.borrow_mut().document_open();
            document_wrapper(&ctx, &b).map(Value::from)
        },
    )
    .map_err(|e| format!("document.open: {e}"))?;
    def_method(ctx, document, "open", open)?;

    let b = Rc::clone(bindings);
    let close = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let _ = dom_key_of_this(&ctx, &b, &this)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let _ = host.borrow_mut().document_close();
            Ok(())
        },
    )
    .map_err(|e| format!("document.close: {e}"))?;
    def_method(ctx, document, "close", close)?;
    Ok(())
}

// ---------------------------------------------------------------- window

/// Install `window` / `self` (both are `globalThis`), the `document`
/// accessor, `window.onerror`, and the `window` EventTarget methods.
/// Install `structuredClone` + the posted-message dispatch helper
/// (record 102) as JS source. `structuredClone` deep-clones plain
/// data — objects, arrays, `Date`, `RegExp`, `Map`, `Set`,
/// `ArrayBuffer`, typed arrays, `Error`; cycles via a `Map` —
/// and throws `DataCloneError` for functions, symbols, DOM nodes
/// and host objects (`Blob` / `URL` need a Rust-side clone path
/// — not yet built), and rejects `transfer` outright (no
/// transferable support yet). QuickJS has no `DOMException`
/// global, so the errors are plain `Error`s with the right
/// `name`, like `throw_dom` builds. The dispatch helper reads
/// the cloned payload out of the registry's `postedMessages`
/// Map and fires it as a `message` event on the window.
pub fn install_clone_helpers<'js>(
    ctx: &Ctx<'js>,
    _bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    ctx.eval::<(), _>(
        r#"globalThis.__pluto_dom_error = function (name, message) {
  const e = new Error(message);
  e.name = name;
  return e;
};
globalThis.structuredClone = function structuredClone(value, options) {
  if (options && options.transfer && options.transfer.length) {
    throw globalThis.__pluto_dom_error('DataCloneError', 'Transfer is not supported');
  }
  const seen = new Map();
  function clone(v) {
    if (v === null || typeof v !== 'object') {
      if (typeof v === 'function' || typeof v === 'symbol') {
        throw globalThis.__pluto_dom_error('DataCloneError', 'Value cannot be cloned');
      }
      return v;
    }
    if (seen.has(v)) return seen.get(v);
    if (v instanceof Date) { const c = new Date(v.getTime()); seen.set(v, c); return c; }
    if (v instanceof RegExp) { const c = new RegExp(v.source, v.flags); seen.set(v, c); return c; }
    if (Array.isArray(v)) { const c = []; seen.set(v, c); for (let i = 0; i < v.length; i++) c[i] = clone(v[i]); return c; }
    if (v instanceof Map) { const c = new Map(); seen.set(v, c); for (const [k, val] of v) c.set(clone(k), clone(val)); return c; }
    if (v instanceof Set) { const c = new Set(); seen.set(v, c); for (const val of v) c.add(clone(val)); return c; }
    if (v instanceof ArrayBuffer) { const c = v.slice(0); seen.set(v, c); return c; }
    if (ArrayBuffer.isView(v)) { const c = new v.constructor(v); seen.set(v, c); return c; }
    if (v instanceof Error) { const c = new Error(v.message); c.name = v.name; if (v.stack) c.stack = v.stack; seen.set(v, c); return c; }
    if (v[Symbol.for('pluto.domkey')] !== undefined) {
      throw globalThis.__pluto_dom_error('DataCloneError', 'DOM nodes cannot be cloned');
    }
    if (v[Symbol.for('pluto.blob')] !== undefined || v[Symbol.for('pluto.url')] !== undefined) {
      throw globalThis.__pluto_dom_error('DataCloneError', 'Host objects cannot be cloned yet');
    }
    const c = {};
    seen.set(v, c);
    for (const k of Object.keys(v)) c[k] = clone(v[k]);
    return c;
  }
  return clone(value);
};
globalThis.__pluto_dispatch_posted = function (id, origin) {
  const reg = globalThis[Symbol.for('pluto.registry')];
  const data = reg.postedMessages.get(id);
  reg.postedMessages.delete(id);
  // Stage 1A: a real MessageEvent (instanceof MessageEvent,
  // ports: []), not a plain Event with fields stapled on.
  const ev = new MessageEvent('message', {
    data: data, origin: origin, source: globalThis, ports: [],
  });
  globalThis.dispatchEvent(ev);
};
globalThis.__pluto_dispatch_cross_tab = function (dataJson, origin, sourceTabId) {
  const data = JSON.parse(dataJson);
  const ev = new MessageEvent('message', {
    data: data, origin: origin,
    source: globalThis.__pluto_window_proxy(sourceTabId),
    ports: [],
  });
  globalThis.dispatchEvent(ev);
};
globalThis.__pluto_frame_proxies = {};
globalThis.__pluto_dispatch_frame_message = function (dataJson, origin, handle) {
  const key = String(handle);
  let source = globalThis.__pluto_frame_proxies[key];
  if (!source) {
    source = globalThis.__pluto_frame_proxy(key);
    if (source) globalThis.__pluto_frame_proxies[key] = source;
  }
  const ev = new MessageEvent('message', {
    data: JSON.parse(dataJson), origin: origin,
    source: source, ports: [],
  });
  globalThis.dispatchEvent(ev);
};
globalThis.__pluto_dispatch_parent_message = function (dataJson, origin) {
  const ev = new MessageEvent('message', {
    data: JSON.parse(dataJson), origin: origin,
    source: globalThis.__pluto_parent_proxy(false), ports: [],
  });
  globalThis.dispatchEvent(ev);
};"#,
    )
    .map_err(|e| format!("install structuredClone: {e}"))?;
    Ok(())
}

/// Parse the `postMessage` target argument (Stage 1A): the
/// legacy string form, the options-object form
/// (`{ targetOrigin, transfer }`, `WindowPostMessageOptions`),
/// or omitted/`undefined` — the latter two default
/// `targetOrigin` to `"/"` (same origin as the sender), per
/// spec. Returns `(target_origin, transfer)`; an explicit
/// third-argument transfer wins over the options' list.
/// `targetOrigin` is compared as a string against the
/// document origin (plus `"*"` / `"/"`): it is not URL-parsed,
/// so a trailing-slash origin drops silently instead of
/// delivering — a documented departure, kept for parity with
/// the tok-js prelude.
fn parse_post_message_args<'js>(
    ctx: &Ctx<'js>,
    arg: &Value<'js>,
    transfer: Option<Value<'js>>,
) -> rquickjs::Result<(String, Option<Value<'js>>)> {
    if arg.is_undefined() {
        return Ok(("/".to_string(), transfer));
    }
    if let Some(obj) = arg.as_object() {
        let target: Value = obj.get("targetOrigin")?;
        let target_origin = if target.is_undefined() {
            "/".to_string()
        } else {
            String::from_js(ctx, target)?
        };
        let transfer = match transfer {
            Some(t) => Some(t),
            None => {
                let t: Value = obj.get("transfer")?;
                if t.is_undefined() { None } else { Some(t) }
            }
        };
        return Ok((target_origin, transfer));
    }
    Ok((String::from_js(ctx, arg.clone())?, transfer))
}

/// The shared body of `window.postMessage` (record 102) and a
/// `WindowProxy.postMessage` addressed at this window (record
/// 107, the `_self` open case): clone the payload with
/// `structuredClone`, check `target_origin` against the document
/// origin (a mismatch drops the message silently, per spec), and
/// queue an async dispatch — the `message` event fires on the
/// window after the current task, never synchronously.
fn post_message_to_self<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    data: Value<'js>,
    target_origin: String,
    transfer: Option<Value<'js>>,
) -> rquickjs::Result<()> {
    if let Some(t) = transfer {
        // A non-empty transfer list is rejected — no
        // transferable support yet.
        let is_empty =
            t.is_null() || t.is_undefined() || t.as_array().map(|a| a.is_empty()).unwrap_or(true);
        if !is_empty {
            return Err(throw_dom(
                ctx,
                "DataCloneError",
                "Transfer is not supported",
            ));
        }
    }
    let host = host_of(bindings).map_err(|e| throw_type_error(ctx, &e))?;
    let doc_url = host.borrow().document_url().unwrap_or_default();
    let doc_origin = blob::origin_of(&doc_url).unwrap_or_else(|| "null".to_string());
    // "/" = same origin as the sender; addressed at self that
    // always matches (Stage 1A).
    if target_origin != "*" && target_origin != "/" && target_origin != doc_origin {
        return Ok(()); // silently dropped
    }
    // Clone via structuredClone (throws DataCloneError
    // for uncloneable values, same as the spec).
    let globals = ctx.globals();
    let clone_fn: Function = globals.get("structuredClone")?;
    let cloned: Value = clone_fn.call((data,))?;
    let id = {
        let mut s = bindings.borrow_mut();
        let id = s.next_posted_message_id;
        s.next_posted_message_id += 1;
        id
    };
    let map = registry_map(ctx, "postedMessages")?;
    map_set(ctx, &map, id, cloned)?;
    if let Some(loop_state) = bindings.borrow().loop_state.clone() {
        let origin = doc_origin;
        loop_state.borrow_mut().push_task(
            TaskSource::Networking,
            TaskKind::Host(Box::new(move |tab| {
                let _ = tab.eval_value(&format!("__pluto_dispatch_posted({id}, {origin:?})"));
            })),
        );
    }
    Ok(())
}

/// Clone `data` with `structuredClone` and serialise the clone
/// to JSON (record 107: the wire form of a cross-tab
/// `postMessage` payload). `undefined` has no JSON form — it
/// serialises as `null` (documented deviation; the value still
/// arrives, just null-typed). A value `JSON.stringify` cannot
/// render (e.g. `BigInt`, which `structuredClone` accepts)
/// throws `DataCloneError`.
fn clone_to_json<'js>(ctx: &Ctx<'js>, data: Value<'js>) -> rquickjs::Result<String> {
    let globals = ctx.globals();
    let clone_fn: Function = globals.get("structuredClone")?;
    let cloned: Value = clone_fn.call((data,))?;
    let json: Object = globals.get("JSON")?;
    let stringify: Function = json.get("stringify")?;
    let text: Value = stringify.call((cloned,))?;
    if text.is_undefined() || text.is_null() {
        return Ok("null".to_string());
    }
    String::from_js(ctx, text).map_err(|_| {
        throw_dom(
            ctx,
            "DataCloneError",
            "postMessage payload is not JSON-serialisable",
        )
    })
}

/// What a `WindowProxy` (record 107) addresses: a resolved tab
/// id, a pending `window.open` result (by its worker-local open
/// id), or this window itself (a `_self` open when the host does
/// not know its own tab id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyTarget {
    /// A resolved tab id.
    Tab(u64),
    /// A pending `window.open` result, addressed by its open id
    /// until the shell answers with the real tab id.
    Open(u64),
    /// This window itself.
    Own,
    /// Stage 4: a child frame behind this iframe element.
    Frame(DomKey),
    /// Stage 4: this frame's parent window.
    Parent,
    /// Stage 4: the top-level window.
    Top,
}

/// Build a `WindowProxy` object for `target` (record 107): the
/// value `window.open` returns, what `window.opener` reads, and
/// what a cross-tab `message` event's `source` carries. A plain
/// object with three members — `closed` (a live accessor),
/// `close()`, and `postMessage(data, targetOrigin)` — all routed
/// through the host, so the proxy works before the shell has
/// answered the open (the `Open` target queues until
/// `resolve_window_open`) and across tabs. Full cross-window
/// scripting (reading another tab's `location` / `document`) is
/// NOT implemented: the proxy is an opener handle, not a live
/// window — anything else read off it is `undefined`.
fn make_window_proxy<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    target: ProxyTarget,
) -> rquickjs::Result<Object<'js>> {
    let proxy = Object::new(ctx.clone())?;
    // `closed`: live — a resolved tab reads the host's closed
    // set; a pending open reads false until the shell answers.
    let b = Rc::clone(bindings);
    let get_closed = move |ctx: Ctx<'js>| -> rquickjs::Result<bool> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        let host = host.borrow();
        Ok(match target {
            ProxyTarget::Tab(id) => host.is_tab_closed(id),
            ProxyTarget::Open(open_id) => host.is_open_closed(open_id),
            ProxyTarget::Own => false,
            ProxyTarget::Frame(_) | ProxyTarget::Parent | ProxyTarget::Top => false,
        })
    };
    proxy.prop("closed", Accessor::from(get_closed).enumerable())?;
    // `close()`: ask the shell to close the tab (a no-op there
    // unless it was opened by script).
    let b = Rc::clone(bindings);
    let close = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<()> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        match target {
            ProxyTarget::Tab(id) => host.borrow_mut().request_window_close(Some(id)),
            ProxyTarget::Open(open_id) => host.borrow_mut().request_open_close(open_id),
            ProxyTarget::Own => host.borrow_mut().request_window_close(None),
            // A frame/parent/top proxy cannot be closed
            // from here (spec: close() is a no-op unless
            // script-opened).
            ProxyTarget::Frame(_) | ProxyTarget::Parent | ProxyTarget::Top => {}
        }
        Ok(())
    })?;
    proxy.set("close", close)?;
    // `postMessage(data, targetOrigin | options, transfer?)`:
    // structured-clone the payload, JSON-serialise it, and
    // route it to the other tab's window through the host.
    // `targetOrigin` is checked by the receiving worker
    // against its own document origin; `"/"` resolves here to
    // the sender's origin (its spec meaning), so the receiver
    // only ever sees `"*"`, an origin, or a mismatch to drop.
    // A non-empty transfer list throws `DataCloneError`, like
    // the self path — no transferables cross tabs yet.
    let b = Rc::clone(bindings);
    let post = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              data: Value<'js>,
              arg: Opt<Value<'js>>,
              transfer: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let arg = arg.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
            let (target_origin, transfer) = parse_post_message_args(&ctx, &arg, transfer.0)?;
            if let Some(t) = &transfer {
                let is_empty = t.is_null()
                    || t.is_undefined()
                    || t.as_array().map(|a| a.is_empty()).unwrap_or(true);
                if !is_empty {
                    return Err(throw_dom(
                        &ctx,
                        "DataCloneError",
                        "Transfer is not supported",
                    ));
                }
            }
            match target {
                ProxyTarget::Own => post_message_to_self(&ctx, &b, data, target_origin, None),
                ProxyTarget::Tab(id) => {
                    let data_json = clone_to_json(&ctx, data)?;
                    let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                    let source_origin = {
                        host.borrow().document_origin().unwrap_or_else(|| { let doc_url = host.borrow().document_url().unwrap_or_default(); blob::origin_of(&doc_url).unwrap_or_else(|| "null".to_string()) })
                    };
                    let target_origin = if target_origin == "/" {
                        source_origin.clone()
                    } else {
                        target_origin
                    };
                    host.borrow_mut().request_cross_tab_message(
                        id,
                        data_json,
                        target_origin,
                        source_origin,
                    );
                    Ok(())
                }
                ProxyTarget::Open(open_id) => {
                    let data_json = clone_to_json(&ctx, data)?;
                    let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                    let source_origin = {
                        host.borrow().document_origin().unwrap_or_else(|| { let doc_url = host.borrow().document_url().unwrap_or_default(); blob::origin_of(&doc_url).unwrap_or_else(|| "null".to_string()) })
                    };
                    let target_origin = if target_origin == "/" {
                        source_origin.clone()
                    } else {
                        target_origin
                    };
                    host.borrow_mut().request_open_message(
                        open_id,
                        data_json,
                        target_origin,
                        source_origin,
                    );
                    Ok(())
                }
                ProxyTarget::Frame(key) => {
                    let data_json = clone_to_json(&ctx, data)?;
                    let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                    let source_origin = {
                        host.borrow().document_origin().unwrap_or_else(|| { let doc_url = host.borrow().document_url().unwrap_or_default(); blob::origin_of(&doc_url).unwrap_or_else(|| "null".to_string()) })
                    };
                    let target_origin = if target_origin == "/" {
                        source_origin.clone()
                    } else {
                        target_origin
                    };
                    host.borrow_mut().request_frame_message(
                        key,
                        data_json,
                        target_origin,
                        source_origin,
                    );
                    Ok(())
                }
                ProxyTarget::Parent | ProxyTarget::Top => {
                    let data_json = clone_to_json(&ctx, data)?;
                    let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                    let source_origin = {
                        host.borrow().document_origin().unwrap_or_else(|| { let doc_url = host.borrow().document_url().unwrap_or_default(); blob::origin_of(&doc_url).unwrap_or_else(|| "null".to_string()) })
                    };
                    let target_origin = if target_origin == "/" {
                        source_origin.clone()
                    } else {
                        target_origin
                    };
                    host.borrow_mut().request_parent_message(
                        data_json,
                        target_origin,
                        source_origin,
                        target == ProxyTarget::Top,
                    );
                    Ok(())
                }
            }
        },
    )?;
    proxy.set("postMessage", post)?;
    if matches!(
        target,
        ProxyTarget::Frame(_) | ProxyTarget::Parent | ProxyTarget::Top
    ) {
        // Stage 4 cross-origin-allowed surface: length,
        // name, focus/blur, location (href read is
        // same-origin only; href write navigates).
        proxy.set("length", 0)?;
        let b = Rc::clone(bindings);
        let get_name = move |ctx: Ctx<'js>| -> rquickjs::Result<String> {
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(match target {
                ProxyTarget::Frame(key) => host
                    .borrow()
                    .frame_window_info(key)
                    .map(|info| info.name)
                    .unwrap_or_default(),
                _ => String::new(),
            })
        };
        proxy.prop("name", Accessor::from(get_name).enumerable())?;
        let noop = Function::new(ctx.clone(), |_: Ctx<'js>| {})?;
        proxy.set("focus", noop.clone())?;
        proxy.set("blur", noop)?;
        // location object: href accessor + assign/replace.
        let location = Object::new(ctx.clone())?;
        let b = Rc::clone(bindings);
        let get_href = move |ctx: Ctx<'js>| -> rquickjs::Result<String> {
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            match target {
                ProxyTarget::Frame(key) => match host.borrow().frame_window_info(key) {
                    Some(info) if info.same_origin => Ok(info.url),
                    _ => Err(throw_dom(
                        &ctx,
                        "SecurityError",
                        "Blocked a frame from accessing a cross-origin frame.",
                    )),
                },
                _ => Err(throw_dom(
                    &ctx,
                    "SecurityError",
                    "Blocked a frame from accessing a cross-origin frame.",
                )),
            }
        };
        let b = Rc::clone(bindings);
        let set_href = move |ctx: Ctx<'js>, value: Coerced<String>| -> rquickjs::Result<()> {
            let url = resolve_url(&b, &value.0);
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            match target {
                ProxyTarget::Frame(key) => {
                    host.borrow_mut().request_frame_navigate(key, url)
                }
                _ => host.borrow_mut().request_top_navigation(url),
            }
            Ok(())
        };
        location.prop(
            "href",
            Accessor::new(get_href, set_href).enumerable().configurable(),
        )?;
        let assign = Function::new(ctx.clone(), {
            let b = Rc::clone(bindings);
            move |ctx: Ctx<'js>, value: Coerced<String>| -> rquickjs::Result<()> {
                let url = resolve_url(&b, &value.0);
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                match target { ProxyTarget::Frame(key)=>host.borrow_mut().request_frame_navigate(key,url), _=>host.borrow_mut().request_top_navigation(url) }
                Ok(())
            }
        })?;
        location.set("assign", assign.clone())?;
        location.set("replace", assign)?;
        proxy.set("location", location)?;
        // Identity-ish navigation surface. Parent/top objects are cached in JS globals by install_window wrappers below.
        proxy.set("frames", proxy.clone())?;
        proxy.set("window", proxy.clone())?;
        proxy.set("self", proxy.clone())?;
        if matches!(target, ProxyTarget::Frame(_)) {
            proxy.set("parent", Value::from(ctx.globals()))?;
            let top = ctx.globals().get::<_, Value>("__pluto_top_proxy_cache").unwrap_or_else(|_| Value::from(ctx.globals()));
            proxy.set("top", if top.is_undefined() { Value::from(ctx.globals()) } else { top })?;
        }
        if let ProxyTarget::Frame(key) = target {
            // Stamp the handle so api178 can register this
            // proxy in the identity cache the message
            // dispatcher reads.
            use slotmap::Key as _;
            proxy.set(
                "__plutoFrameHandle",
                key.data().as_ffi().to_string(),
            )?;
        }
    }
    Ok(proxy)
}

/// Parse a `window.open` features string (record 107): a comma-
/// separated list of `name` / `name=value` features. Only
/// `noopener` and `noreferrer` are honoured — Pluto has no
/// popup windows, so size / position features are parsed and
/// ignored. Names are ASCII case-insensitive.
fn parse_window_features(features: &str) -> (bool, bool) {
    let mut noopener = false;
    let mut noreferrer = false;
    for part in features.split(',') {
        let name = part.split('=').next().unwrap_or("").trim();
        if name.eq_ignore_ascii_case("noopener") {
            noopener = true;
        }
        if name.eq_ignore_ascii_case("noreferrer") {
            noreferrer = true;
        }
    }
    (noopener, noreferrer)
}

/// Install `crypto` (`getRandomValues` / `randomUUID` /
/// `subtle`) on the global object. Shared by the page realm
/// (`install_window`) and worker realms (record 165).
pub fn install_crypto<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    // `crypto` (record 155: `getRandomValues` missing —
    // Joel's log). The entropy is the OS RNG (`/dev/urandom`,
    // read fresh per call by the Rust factory in the registry);
    // the JS half does the WebCrypto validation: integer typed
    // arrays only (`TypeMismatchError` otherwise, including
    // `DataView` and float arrays), 65,536-byte quota
    // (`QuotaExceededError`), fills the view's underlying bytes
    // in place and returns the same array. `randomUUID` is the
    // same entropy formatted as a v4 UUID. `crypto.subtle`
    // landed in record 164 — see `bindings::subtle`.
    let random_bytes = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, n: f64| -> rquickjs::Result<Value<'js>> {
            let n = n.clamp(0.0, 65_536.0) as usize;
            let mut buf = vec![0u8; n];
            crate::bindings::subtle::os_random_bytes(&mut buf)
                .map_err(|e| throw_type_error(&ctx, &format!("crypto: OS RNG unavailable: {e}")))?;
            let arr = rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), buf.as_slice())?;
            Ok(arr.into_value())
        },
    )
    .map_err(|e| format!("install crypto factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("randomBytes", random_bytes)
        .map_err(|e| format!("install crypto factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.crypto = { \
           getRandomValues(array) { \
             const tag = Object.prototype.toString.call(array); \
             const ok = ['[object Int8Array]','[object Uint8Array]','[object Uint8ClampedArray]', \
                         '[object Int16Array]','[object Uint16Array]','[object Int32Array]', \
                         '[object Uint32Array]','[object BigInt64Array]','[object BigUint64Array]']; \
             if (!ok.includes(tag)) \
               throw new DOMException('getRandomValues: argument must be an integer typed array', 'TypeMismatchError'); \
             if (array.byteLength > 65536) \
               throw new DOMException('getRandomValues: byte length exceeds 65536', 'QuotaExceededError'); \
             const bytes = globalThis[Symbol.for('pluto.registry')].randomBytes(array.byteLength); \
             new Uint8Array(array.buffer, array.byteOffset, array.byteLength).set(bytes); \
             return array; \
           }, \
           randomUUID() { \
             const b = globalThis[Symbol.for('pluto.registry')].randomBytes(16); \
             b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80; \
             const h = [...b].map((x) => x.toString(16).padStart(2, '0')).join(''); \
             return h.slice(0,8)+'-'+h.slice(8,12)+'-'+h.slice(12,16)+'-'+h.slice(16,20)+'-'+h.slice(20); \
           } \
         };",
    )
    .map_err(|e| format!("install crypto: {e}"))?;
    crate::bindings::subtle::install_subtle(ctx)?;
    ctx.eval::<(), _>(
        "(function () { \
           var c = globalThis.crypto; \
           if (globalThis.Crypto && Object.getPrototypeOf(c) === globalThis.Crypto.prototype) return; \
           var proto = {}; \
           Object.defineProperty(proto, Symbol.toStringTag, { value: 'Crypto', configurable: true }); \
           ['getRandomValues', 'randomUUID'].forEach(function (name) { \
             var orig = c[name]; \
             Object.defineProperty(proto, name, { \
               value: function () { \
                 if (this !== c) throw new TypeError('called on a non-Crypto object'); \
                 return orig.apply(c, arguments); \
               }, writable: true, enumerable: true, configurable: true }); \
             delete c[name]; \
           }); \
           var subtle = c.subtle; \
           Object.defineProperty(proto, 'subtle', { \
             get: function () { \
               if (this !== c) throw new TypeError('called on a non-Crypto object'); \
               return subtle; \
             }, enumerable: true, configurable: true }); \
           delete c.subtle; \
           Object.setPrototypeOf(c, proto); \
           function Crypto() { throw new TypeError('Illegal constructor'); } \
           Crypto.prototype = proto; \
           Object.defineProperty(proto, 'constructor', { value: Crypto, writable: true, configurable: true }); \
           globalThis.Crypto = Crypto; \
           if (subtle) { \
             var sproto = Object.getPrototypeOf(subtle); \
             if (!sproto || sproto === Object.prototype) { \
               sproto = {}; \
               Object.getOwnPropertyNames(subtle).forEach(function (name) { \
                 Object.defineProperty(sproto, name, Object.getOwnPropertyDescriptor(subtle, name)); \
                 delete subtle[name]; \
               }); \
               Object.setPrototypeOf(subtle, sproto); \
             } \
             Object.defineProperty(sproto, Symbol.toStringTag, { value: 'SubtleCrypto', configurable: true }); \
             function SubtleCrypto() { throw new TypeError('Illegal constructor'); } \
             SubtleCrypto.prototype = sproto; \
             Object.defineProperty(sproto, 'constructor', { value: SubtleCrypto, writable: true, configurable: true }); \
             globalThis.SubtleCrypto = SubtleCrypto; \
           } \
         })();",
    )
    .map_err(|e| format!("install Crypto globals: {e}"))?;
    Ok(())
}

pub fn install_window<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    // `window.window === window`, `window.self === window`.
    globals
        .set("window", Value::from(globals.clone()))
        .map_err(|e| format!("install window: {e}"))?;
    globals
        .set("self", Value::from(globals.clone()))
        .map_err(|e| format!("install self: {e}"))?;

    // `window.parent` / `window.top` (record 126; Stage 4
    // frames): at top level both are the window itself
    // (testharness.js walks `window.parent`); inside a
    // frame they are parent/top proxies. Read live from
    // the host — the frame context lands after install.
    for (name, target) in [
        ("parent", ProxyTarget::Parent),
        ("top", ProxyTarget::Top),
    ] {
        let b = Rc::clone(bindings);
        let get = move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if host.borrow().frame_tree_info().is_some() {
                let cache_name = if target == ProxyTarget::Top { "__pluto_top_proxy_cache" } else { "__pluto_parent_proxy_cache" };
                if let Ok(cached) = ctx.globals().get::<_, Value>(cache_name) {
                    if !cached.is_undefined() && !cached.is_null() { return Ok(cached); }
                }
                let proxy = make_window_proxy(&ctx, &b, target)?;
                let _ = ctx.globals().set(cache_name, proxy.clone());
                Ok(Value::from(proxy))
            } else {
                Ok(Value::from(ctx.globals()))
            }
        };
        globals
            .prop(name, Accessor::from(get).enumerable().configurable())
            .map_err(|e| format!("install {name}: {e}"))?;
    }

    // `CSS` namespace (record 126): `CSS.supports` and
    // `CSS.escape`. `supports` reuses the `@supports` evaluator
    // in pluto-css, so the JS API and the stylesheet conditional
    // agree; before this the global did not exist at all and any
    // page calling `CSS.supports(...)` died with a ReferenceError
    // (the WPT interpolation harness calls it in every test).
    let css = Object::new(ctx.clone()).map_err(|e| format!("install CSS: {e}"))?;
    let supports = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>,
              property: Coerced<String>,
              value: Opt<Coerced<String>>|
              -> rquickjs::Result<bool> {
            Ok(match value.0 {
                Some(v) => pluto_css::supports_declaration(&property.0, &v.0),
                None => pluto_css::supports_condition(&property.0),
            })
        },
    )
    .map_err(|e| format!("install CSS.supports: {e}"))?;
    css.set("supports", supports)
        .map_err(|e| format!("install CSS.supports: {e}"))?;
    let escape = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>, ident: Coerced<String>| -> rquickjs::Result<String> {
            Ok(css_escape(&ident.0))
        },
    )
    .map_err(|e| format!("install CSS.escape: {e}"))?;
    css.set("escape", escape)
        .map_err(|e| format!("install CSS.escape: {e}"))?;
    globals
        .set("CSS", css)
        .map_err(|e| format!("install CSS: {e}"))?;

    // `document`: an accessor that wraps the host's document node on
    // first access (the host is attached after realm creation).
    let b = Rc::clone(bindings);
    let get_document =
        move |ctx: Ctx<'js>, This(_this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            document_wrapper(&ctx, &b).map(Value::from)
        };
    globals
        .prop("document", Accessor::from(get_document).enumerable())
        .map_err(|e| format!("install document: {e}"))?;

    // `window.onerror`: a plain writable property, initially `null`.
    // The loop reads it when reporting a script error; the page sets
    // it to a function. (M4: no accessor indirection is needed —
    // assignment is the registration.)
    globals
        .prop(
            "onerror",
            // RT2: configurable so wintertc_family.js can
            // replace it with the handler-registry accessor
            // (tok-js prelude shape).
            Property::from(rquickjs::Null)
                .writable()
                .enumerable()
                .configurable(),
        )
        .map_err(|e| format!("install onerror: {e}"))?;

    // `window.onpopstate` / `window.onhashchange` / `window.onmessage`
    // (Stage 16 Phase 3, Recs 8/9; `onmessage` record 102) plus
    // `window.onload` (record 126: the `load` event needs its
    // handler property the same way) and `window.onstorage`
    // (record 126: the `storage` event already dispatches to the
    // window but had no handler property): registry-wired handler
    // properties, so assigning them registers a listener under the
    // same `"<target-id>:<type>"` key `addEventListener` uses and
    // the handler fires when the renderer dispatches the event.
    for name in ["popstate", "hashchange", "message", "load", "storage"] {
        install_event_handler_property(ctx, bindings, &globals, WINDOW_TARGET_ID, name)
            .map_err(|e| format!("install window.on{name}: {e}"))?;
    }

    // `window.scrollTo(options | x, y)` / `scrollBy` / `scroll`
    // (record 102): scroll the viewport, clamped to the
    // document's scrollable range.
    for (name, is_by) in [("scrollTo", false), ("scrollBy", true), ("scroll", false)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, arg0: Value<'js>, arg1: Opt<Value<'js>>| -> rquickjs::Result<()> {
                let (left, top) = parse_scroll_args(&ctx, &arg0, arg1.0.as_ref());
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let Some(doc) = host.borrow().document_element() else {
                    return Ok(());
                };
                let Some(m) = host.borrow_mut().box_metrics(doc) else {
                    return Ok(());
                };
                let new_x = left
                    .map(|v| if is_by { m.scroll_left + v } else { v })
                    .unwrap_or(m.scroll_left);
                let new_y = top
                    .map(|v| if is_by { m.scroll_top + v } else { v })
                    .unwrap_or(m.scroll_top);
                let x = new_x.clamp(0.0, (m.scroll_width - m.client_width).max(0.0));
                let y = new_y.clamp(0.0, (m.scroll_height - m.client_height).max(0.0));
                host.borrow_mut().request_viewport_scroll(x, y);
                Ok(())
            },
        )
        .map_err(|e| format!("window.{name}: {e}"))?;
        globals
            .set(name, f)
            .map_err(|e| format!("install window.{name}: {e}"))?;
    }

    // `window.postMessage(data, targetOrigin | options,
    // transfer?)` (record 102; options/`"/"` Stage 1A): clone
    // the payload with `structuredClone`, check the target
    // origin against the document origin (a mismatch drops
    // the message silently, per spec), and queue an async
    // dispatch — the `message` event fires on the window
    // after the current task, never synchronously.
    let b = Rc::clone(bindings);
    let post_message = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              data: Value<'js>,
              arg: Opt<Value<'js>>,
              transfer: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let arg = arg.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
            let (target_origin, transfer) = parse_post_message_args(&ctx, &arg, transfer.0)?;
            post_message_to_self(&ctx, &b, data, target_origin, transfer)
        },
    )
    .map_err(|e| format!("window.postMessage: {e}"))?;
    globals
        .set("postMessage", post_message)
        .map_err(|e| format!("install window.postMessage: {e}"))?;

    // `window.getSelection()` (record 108): the document
    // selection singleton (same object as
    // `document.getSelection()`).
    let b = Rc::clone(bindings);
    let get_selection = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            range::get_selection_object(&ctx, &b).map(Value::from)
        },
    )
    .map_err(|e| format!("install window.getSelection: {e}"))?;
    globals
        .set("getSelection", get_selection)
        .map_err(|e| format!("install window.getSelection: {e}"))?;

    // `window.open(url, target, features)` / `window.close()` /
    // `window.opener` / `window.name` (record 107).
    //
    // `open` records the request with the host — the tab thread
    // drains it and the shell opens the tab — and returns a
    // `WindowProxy` at once: a `_self` / `_parent` / `_top`
    // target navigates this tab instead (via
    // `request_navigation`) and the proxy addresses this tab;
    // anything else opens (or reuses, for a named target) a new
    // tab, addressed by its worker-local open id until the shell
    // answers with the real tab id. No URL opens `about:blank`.
    // The features string honours only `noopener` /
    // `noreferrer`; size / position features are parsed and
    // ignored (Pluto has no popup windows). There is no popup
    // blocker yet: an open from a non-user-gesture context
    // still opens (documented current behaviour).
    let b = Rc::clone(bindings);
    let open = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              url: Opt<Coerced<String>>,
              target: Opt<Coerced<String>>,
              features: Opt<Coerced<String>>|
              -> rquickjs::Result<Object<'js>> {
            let url = match url.0 {
                Some(u) => resolve_url(&b, &u),
                None => "about:blank".to_string(),
            };
            let target = target.0.map(|t| t.0).unwrap_or_default();
            let lower = target.to_ascii_lowercase();
            if matches!(lower.as_str(), "_self" | "_parent" | "_top") {
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                if lower != "_self" && host.borrow().frame_tree_info().is_some() {
                    // Stage 4: top-navigation ask from a
                    // frame — gated + relayed renderer-side.
                    host.borrow_mut().request_top_navigation(url);
                    return make_window_proxy(&ctx, &b, ProxyTarget::Top);
                }
                // Same browsing context: navigate this tab (no
                // new tab, no shell open request) and return a
                // proxy for this window.
                host.borrow_mut().request_navigation(&url, false);
                let proxy_target = match host.borrow().own_tab_id() {
                    Some(id) => ProxyTarget::Tab(id),
                    None => ProxyTarget::Own,
                };
                return make_window_proxy(&ctx, &b, proxy_target);
            }
            let (noopener, noreferrer) = features
                .0
                .map(|f| parse_window_features(&f.0))
                .unwrap_or((false, false));
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let open_id = host
                .borrow_mut()
                .request_window_open(&url, &target, noopener, noreferrer);
            make_window_proxy(&ctx, &b, ProxyTarget::Open(open_id))
        },
    )
    .map_err(|e| format!("window.open: {e}"))?;
    globals
        .set("open", open)
        .map_err(|e| format!("install window.open: {e}"))?;

    // `window.close()`: ask the shell to close this tab. The
    // shell only closes tabs opened by script — on a user-opened
    // tab this is a no-op there, never an error here.
    let b = Rc::clone(bindings);
    let close = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<()> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        host.borrow_mut().request_window_close(None);
        Ok(())
    })
    .map_err(|e| format!("window.close: {e}"))?;
    globals
        .set("close", close)
        .map_err(|e| format!("install window.close: {e}"))?;

    // `window.opener`: the `WindowProxy` for the tab that opened
    // this one, or `null` when there is none (a user-opened tab,
    // or `noopener` / `noreferrer` on the open). Read live from
    // the host on every access — the worker sets it from
    // `SetOpener` before the first script runs.
    let b = Rc::clone(bindings);
    let get_opener = move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        match host.borrow().opener_tab_id() {
            Some(id) => Ok(Value::from(make_window_proxy(
                &ctx,
                &b,
                ProxyTarget::Tab(id),
            )?)),
            None => Ok(js_null(&ctx)),
        }
    };
    globals
        .prop(
            "opener",
            Accessor::from(get_opener).enumerable().configurable(),
        )
        .map_err(|e| format!("install window.opener: {e}"))?;

    // `window.closed` (record 116): live — true once this
    // window is known-closed, i.e. the shell broadcast
    // `TabClosed` for this tab (which is what a
    // `window.close()` on a script-opened tab leads to:
    // the close is queued, the shell closes the tab and
    // broadcasts). Read from the host on every access, like
    // `opener` above — never cached at install time, or a
    // close after install would never show. Enumerable +
    // configurable, mirroring the `window.name` lesson
    // (record 107): a non-configurable accessor breaks
    // top-level `let closed` in page scripts.
    let b = Rc::clone(bindings);
    let get_closed = move |ctx: Ctx<'js>| -> rquickjs::Result<bool> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        Ok(host.borrow().is_window_closed())
    };
    globals
        .prop(
            "closed",
            Accessor::from(get_closed).enumerable().configurable(),
        )
        .map_err(|e| format!("install window.closed: {e}"))?;

    // `window.name`: this browsing context's name. Setting it
    // records the name with the host, so a later
    // `window.open(url, name)` from another tab can reuse this
    // tab as a named target.
    let b = Rc::clone(bindings);
    let get_name = move |ctx: Ctx<'js>| -> rquickjs::Result<String> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        Ok(host.borrow().window_name())
    };
    let b = Rc::clone(bindings);
    let set_name = move |ctx: Ctx<'js>, value: Coerced<String>| -> rquickjs::Result<()> {
        let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
        host.borrow_mut().set_window_name(&value.0);
        Ok(())
    };
    globals
        .prop(
            "name",
            Accessor::new(get_name, set_name)
                .enumerable()
                .configurable()
                .enumerable()
                .configurable(),
        )
        .map_err(|e| format!("install window.name: {e}"))?;

    // `__pluto_window_proxy(tabId)`: build a `WindowProxy` for
    // a resolved tab id (record 107). Not part of the web
    // platform — the cross-tab `message` dispatcher below calls
    // it to build the event's `source`. Hidden by convention
    // (double-underscore name, like `__pluto_dispatch_posted`).
    let b = Rc::clone(bindings);
    let window_proxy_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, tab_id: f64| -> rquickjs::Result<Object<'js>> {
            make_window_proxy(&ctx, &b, ProxyTarget::Tab(tab_id as u64))
        },
    )
    .map_err(|e| format!("install __pluto_window_proxy: {e}"))?;
    globals
        .set("__pluto_window_proxy", window_proxy_fn)
        .map_err(|e| format!("install __pluto_window_proxy: {e}"))?;

    // Stage 4 frame proxy factories (hidden by
    // convention): `__pluto_frame_window_for(el)` is
    // `el.contentWindow` (null when the element has no
    // live frame), `__pluto_frame_proxy(handle)` builds
    // the message-event source for a frame handle, and
    // `__pluto_parent_proxy(toTop)` the parent/top
    // source inside a frame.
    let b = Rc::clone(bindings);
    let frame_window_for = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, el: Object<'js>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &el)?;
            // No frame_window_info gate: a connected
            // iframe's contentWindow exists synchronously
            // (initial about:blank) before the child frame
            // spawns; messages posted pre-spawn queue in
            // the renderer. The api178 getter checks
            // isConnected before calling here.
            Ok(Value::from(make_window_proxy(
                &ctx,
                &b,
                ProxyTarget::Frame(key),
            )?))
        },
    )
    .map_err(|e| format!("install __pluto_frame_window_for: {e}"))?;
    globals
        .set("__pluto_frame_window_for", frame_window_for)
        .map_err(|e| format!("install __pluto_frame_window_for: {e}"))?;
    let b = Rc::clone(bindings);
    let frame_same_origin = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, el: Object<'js>| -> rquickjs::Result<Value<'js>> {
            let key = dom_key_of_this(&ctx, &b, &el)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(match host.borrow().frame_window_info(key) {
                // No live frame yet: initial about:blank,
                // same-origin by definition.
                None => Value::new_bool(ctx, true),
                Some(info) => Value::new_bool(ctx, info.same_origin),
            })
        },
    )
    .map_err(|e| format!("install __pluto_frame_same_origin: {e}"))?;
    globals
        .set("__pluto_frame_same_origin", frame_same_origin)
        .map_err(|e| format!("install __pluto_frame_same_origin: {e}"))?;
    let b = Rc::clone(bindings);
    let frame_proxy_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, handle: Coerced<String>| -> rquickjs::Result<Value<'js>> {
            let Some(key) = handle
                .0
                .parse::<u64>()
                .ok()
                .filter(|ffi| *ffi > 0)
                .map(|ffi| DomKey::from(slotmap::KeyData::from_ffi(ffi)))
            else {
                return Ok(js_null(&ctx));
            };
            Ok(Value::from(make_window_proxy(
                &ctx,
                &b,
                ProxyTarget::Frame(key),
            )?))
        },
    )
    .map_err(|e| format!("install __pluto_frame_proxy: {e}"))?;
    globals
        .set("__pluto_frame_proxy", frame_proxy_fn)
        .map_err(|e| format!("install __pluto_frame_proxy: {e}"))?;
    let b = Rc::clone(bindings);
    let parent_proxy_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, to_top: bool| -> rquickjs::Result<Object<'js>> {
            let cache_name = if to_top { "__pluto_top_proxy_cache" } else { "__pluto_parent_proxy_cache" };
            if let Ok(cached) = ctx.globals().get::<_, Object>(cache_name) { return Ok(cached); }
            let proxy = make_window_proxy(&ctx,&b,if to_top{ProxyTarget::Top}else{ProxyTarget::Parent})?;
            let _ = ctx.globals().set(cache_name, proxy.clone());
            Ok(proxy)
        },
    )
    .map_err(|e| format!("install __pluto_parent_proxy: {e}"))?;
    globals
        .set("__pluto_parent_proxy", parent_proxy_fn)
        .map_err(|e| format!("install __pluto_parent_proxy: {e}"))?;

    // `window.innerWidth` / `innerHeight` + `window.matchMedia`
    // (compat round 1: Apple's breakpoint code calls
    // `window.matchMedia("(max-width: …)").matches` and Pluto
    // had neither it nor any viewport size — the call threw
    // "not a function" and the footer init died). Both read the
    // tab's shared viewport cell, which the worker updates on
    // resize, so they track the live window size; `matches` is
    // evaluated fresh on every `matchMedia()` call against
    // `pluto_html::media_matches` (the same evaluator the
    // preload scanner uses for `<link media>`). The
    // `MediaQueryList` listener methods exist and accept a
    // listener but never fire in v1 — the worker has no path
    // back into the realm on resize — and `onchange` stays
    // `null`; pages that re-call `matchMedia` (Apple's
    // `getBreakpoint` does exactly that) always read the
    // current value.
    let b = Rc::clone(bindings);
    let get_inner_width =
        move |_ctx: Ctx<'js>| -> rquickjs::Result<f64> { Ok(b.borrow().viewport.get().0 as f64) };
    globals
        .prop("innerWidth", Accessor::from(get_inner_width).enumerable())
        .map_err(|e| format!("install innerWidth: {e}"))?;
    let b = Rc::clone(bindings);
    let get_inner_height =
        move |_ctx: Ctx<'js>| -> rquickjs::Result<f64> { Ok(b.borrow().viewport.get().1 as f64) };
    globals
        .prop("innerHeight", Accessor::from(get_inner_height).enumerable())
        .map_err(|e| format!("install innerHeight: {e}"))?;

    // `window.devicePixelRatio` (record 155: missing entirely —
    // Joel's log). Reads the tab's shared ratio cell: the worker
    // writes zoom x display scale there (the shell forwards its
    // window scale via `SetDisplayScale`), like Chrome's.
    let b = Rc::clone(bindings);
    let get_dpr = move |_ctx: Ctx<'js>| -> rquickjs::Result<f64> {
        Ok(b.borrow().device_pixel_ratio.get() as f64)
    };
    globals
        .prop("devicePixelRatio", Accessor::from(get_dpr).enumerable())
        .map_err(|e| format!("install devicePixelRatio: {e}"))?;

    install_crypto(ctx)?;
    let b = Rc::clone(bindings);
    let match_media = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, query: Coerced<String>| -> rquickjs::Result<Object<'js>> {
            let query = query.0;
            let (width, dpr) = {
                let bindings = b.borrow();
                (bindings.viewport.get().0, bindings.device_pixel_ratio.get())
            };
            let matches = pluto_html::media_matches_with_dpr(&query, width, dpr);
            let mql = Object::new(ctx.clone())?;
            mql.set("media", query.as_str())?;
            mql.set("matches", matches)?;
            // Listener methods: accepted, never fired in v1 (see
            // above). `onchange` is a plain writable property.
            let noop = Function::new(ctx.clone(), move |_ctx: Ctx<'js>| -> rquickjs::Result<()> {
                Ok(())
            })?;
            mql.set("addListener", Value::from(noop.clone()))?;
            mql.set("removeListener", Value::from(noop.clone()))?;
            mql.set("addEventListener", Value::from(noop.clone()))?;
            mql.set("removeEventListener", Value::from(noop))?;
            mql.prop("onchange", Property::from(rquickjs::Null).writable())?;
            Ok(mql)
        },
    )
    .map_err(|e| format!("install matchMedia: {e}"))?;
    globals
        .set("matchMedia", Value::from(match_media))
        .map_err(|e| format!("install matchMedia: {e}"))?;

    // `window.screen` (compat round 1: Apple's `head.built.js`
    // feature test reads `window.screen.width` and Pluto had no
    // `screen` at all — the read threw "cannot read property
    // 'width' of undefined" and the `tablet` test died). The
    // dimensions read the tab's shared viewport cell: Pluto has
    // no display-size channel, so the screen reports the window
    // size, not the physical display (documented deviation —
    // a non-maximised window understates the display). Depth
    // is 24-bit, the usual desktop value.
    let screen = Object::new(ctx.clone()).map_err(|e| format!("install screen: {e}"))?;
    for (name, idx) in [
        ("width", 0usize),
        ("height", 1usize),
        ("availWidth", 0usize),
        ("availHeight", 1usize),
    ] {
        let b = Rc::clone(bindings);
        let get_dim = move |_ctx: Ctx<'js>| -> rquickjs::Result<f64> {
            let v = b.borrow().viewport.get();
            Ok(if idx == 0 { v.0 } else { v.1 } as f64)
        };
        screen
            .prop(name, Accessor::from(get_dim).enumerable())
            .map_err(|e| format!("install screen.{name}: {e}"))?;
    }
    screen
        .set("colorDepth", 24.0)
        .map_err(|e| format!("install screen.colorDepth: {e}"))?;
    screen
        .set("pixelDepth", 24.0)
        .map_err(|e| format!("install screen.pixelDepth: {e}"))?;
    globals
        .set("screen", Value::from(screen))
        .map_err(|e| format!("install screen: {e}"))?;

    install_location(ctx, bindings).map_err(|e| format!("install location: {e}"))?;

    // `window.getComputedStyle` (M6 Phase 3, Rec 11): a read-only
    // snapshot object whose own properties are the host's cached
    // computed values (animatable properties the engine has
    // sampled — see `DomHost::computed_styles`), under both the
    // CSS name (`background-color`) and its camelCase alias
    // (`backgroundColor`), plus `getPropertyValue(name)`. The
    // pseudo-element argument is accepted and ignored (v1: no
    // pseudo-element styles). A non-element argument throws
    // `TypeError`, per WebIDL.
    let b = Rc::clone(bindings);
    let gcs = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              el: Value<'js>,
              _pseudo: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let key = node_arg(&ctx, &b, &el)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let pairs = host.borrow_mut().computed_styles(key);
            let obj = Object::new(ctx.clone())?;
            for (name, value) in &pairs {
                obj.set(name.as_str(), value.as_str())?;
                let camel = kebab_to_camel(name);
                if camel != *name {
                    obj.set(camel.as_str(), value.as_str())?;
                }
            }
            let b2 = Rc::clone(&b);
            let get_prop = Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      This(_this): This<Object<'js>>,
                      name: Coerced<String>|
                      -> rquickjs::Result<Value<'js>> {
                    let host = match host_of(&b2) {
                        Ok(h) => h,
                        Err(_) => return Ok(js(&ctx, "")),
                    };
                    Ok(
                        match host
                            .borrow_mut()
                            .computed_style(key, &name.to_ascii_lowercase())
                        {
                            Some(v) => js(&ctx, v),
                            None => js(&ctx, ""),
                        },
                    )
                },
            )?;
            obj.set("getPropertyValue", get_prop)?;
            Ok(Value::from(obj))
        },
    )
    .map_err(|e| format!("install getComputedStyle: {e}"))?;
    globals
        .set("getComputedStyle", gcs)
        .map_err(|e| format!("install getComputedStyle: {e}"))?;

    // `window` is an EventTarget: the same three methods live on the
    // global object (its prototype chain does not include
    // EventTarget.prototype — `globalThis` is the window).
    install_window_listeners(ctx, bindings)
        .map_err(|e| format!("install window listeners: {e}"))?;
    Ok(())
}

/// Install `window.location` (Stage 12 Rec 7): a plain object whose
/// getters read the host's document URL fresh on every access.
/// `assign` / `replace` / `reload` do not navigate in the realm —
/// they record the request with the host (`request_navigation`),
/// and the shell performs the navigation (the next document's
/// `document_url` is then what `location` reads). With no host
/// URL known, `location` reads as `about:blank`.
/// The host's document URL, parsed (or `about:blank` when unknown).
fn location_url(bindings: &Rc<RefCell<BindingState>>) -> Url {
    let raw = host_of(bindings)
        .ok()
        .and_then(|h| h.borrow().document_url())
        .unwrap_or_else(|| "about:blank".to_string());
    Url::parse(&raw).unwrap_or_else(|_| Url::parse("about:blank").unwrap())
}

fn install_location<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let location = Object::new(ctx.clone()).map_err(|e| format!("location object: {e}"))?;

    // The current URL, parsed (or `about:blank` when unknown).
    let current_url = |b: &Rc<RefCell<BindingState>>| -> Url { location_url(b) };

    // href (getter + setter: setting `href` navigates, like assign).
    let b = Rc::clone(bindings);
    let get_href =
        move |ctx: Ctx<'js>, This(_this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            Ok(js(&ctx, current_url(&b).to_string()))
        };
    let b = Rc::clone(bindings);
    let set_href = move |ctx: Ctx<'js>,
                         This(_this): This<Value<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        navigate_to(&ctx, &b, &to_dom_string(&ctx, &value)?, false);
        Ok(())
    };
    location
        .prop(
            "href",
            Accessor::new(get_href, set_href)
                .enumerable()
                .configurable(),
        )
        .map_err(|e| format!("location.href: {e}"))?;

    // Read-only parts.
    for (prop, part) in [
        ("protocol", 0u8),
        ("host", 1u8),
        ("hostname", 2u8),
        ("port", 3u8),
        ("pathname", 4u8),
        ("search", 5u8),
        ("hash", 6u8),
        ("origin", 7u8),
    ] {
        let b = Rc::clone(bindings);
        let get =
            move |ctx: Ctx<'js>, This(_this): This<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let url = current_url(&b);
                let value = match part {
                    0 => url.scheme().to_string() + ":",
                    1 => url
                        .host_str()
                        .map(|h| match url.port() {
                            Some(p) => format!("{h}:{p}"),
                            None => h.to_string(),
                        })
                        .unwrap_or_default(),
                    2 => url.host_str().unwrap_or_default().to_string(),
                    3 => url.port().map(|p| p.to_string()).unwrap_or_default(),
                    4 => url.path().to_string(),
                    5 => match url.query() {
                        Some(q) => format!("?{q}"),
                        None => String::new(),
                    },
                    6 => match url.fragment() {
                        Some(f) => format!("#{f}"),
                        None => String::new(),
                    },
                    _ => url.origin().ascii_serialization(),
                };
                Ok(js(&ctx, value))
            };
        if !matches!(part, 4..=6) {
            location
                .prop(prop, Accessor::from(get).enumerable().configurable())
                .map_err(|e| format!("location.{prop}: {e}"))?;
            continue;
        }
        // `pathname` / `search` / `hash` setters (Stage 16 Phase
        // 3, Rec 9). `search` / `pathname` change more than the
        // fragment, so they are ordinary navigations. `hash` only
        // ever changes the fragment: the request goes through
        // `request_navigation` and the renderer takes the
        // same-document path (in-place entry update, scroll to the
        // anchor, `hashchange`) when the URL differs only by
        // fragment; setting the fragment to its current value is
        // a no-op (and a setter that changes nothing — e.g. on a
        // cannot-be-a-base URL — records nothing).
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(_this): This<Value<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let v = to_dom_string(&ctx, &value)?;
            let mut url = location_url(&b);
            match part {
                4 => {
                    url.set_path(&v);
                }
                5 => {
                    if v.is_empty() {
                        url.set_query(None);
                    } else {
                        let q = v.strip_prefix('?').unwrap_or(&v);
                        url.set_query(Some(q));
                    }
                }
                6 => {
                    let new_fragment: Option<String> = if v.is_empty() {
                        None
                    } else {
                        Some(v.strip_prefix('#').unwrap_or(&v).to_string())
                    };
                    if url.fragment().map(|f| f.to_string()) == new_fragment {
                        return Ok(()); // Fragment unchanged: no-op.
                    }
                    url.set_fragment(new_fragment.as_deref());
                }
                _ => unreachable!(),
            }
            let new_href = url.to_string();
            if new_href == location_url(&b).to_string() {
                return Ok(()); // Nothing changed: no-op.
            }
            navigate_to(&ctx, &b, &new_href, false);
            Ok(())
        };
        location
            .prop(prop, Accessor::new(get, set).enumerable().configurable())
            .map_err(|e| format!("location.{prop}: {e}"))?;
    }

    // assign(url) / replace(url): resolve against the current URL,
    // then record the navigation with the host. An unparseable URL
    // is ignored (per spec, navigation to it does nothing).
    for (name, replace) in [("assign", false), ("replace", true)] {
        let b = Rc::clone(bindings);
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, input: Coerced<String>| -> rquickjs::Result<()> {
                navigate_to(&ctx, &b, &input, replace);
                Ok(())
            },
        )
        .map_err(|e| format!("location.{name}: {e}"))?;
        location
            .set(name, func)
            .map_err(|e| format!("location.{name}: {e}"))?;
    }

    // reload(): re-request the current URL. The host records it as
    // a navigation to the same URL; the shell treats a same-URL
    // request as a reload (no new history entry is implied here —
    // the history itself is M8).
    let b = Rc::clone(bindings);
    let reload = Function::new(ctx.clone(), move |_ctx: Ctx<'js>| -> rquickjs::Result<()> {
        let href = current_url(&b).to_string();
        if let Ok(host) = host_of(&b) {
            host.borrow_mut().request_navigation(&href, false);
        }
        Ok(())
    })
    .map_err(|e| format!("location.reload: {e}"))?;
    location
        .set("reload", reload)
        .map_err(|e| format!("location.reload: {e}"))?;

    // toString(): the href.
    let b = Rc::clone(bindings);
    let to_string = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            Ok(js(&ctx, current_url(&b).to_string()))
        },
    )
    .map_err(|e| format!("location.toString: {e}"))?;
    location
        .set("toString", to_string)
        .map_err(|e| format!("location.toString: {e}"))?;

    globals
        .set("location", location)
        .map_err(|e| format!("install location: {e}"))?;
    Ok(())
}

/// Resolve `input` against the current location URL and record the
/// navigation with the host. Silently ignored when the URL does
/// not parse. Record 106: `location` navigation resolves against
/// the document's effective base URL, like every other
/// resolution — `location.href` itself still reads the document
/// URL (see `location_url`).
fn navigate_to(ctx: &Ctx<'_>, bindings: &Rc<RefCell<BindingState>>, input: &str, replace: bool) {
    let base = host_of(bindings)
        .ok()
        .and_then(|h| h.borrow().effective_base_url())
        .unwrap_or_else(|| "about:blank".to_string());
    let resolved = Url::parse(input)
        .ok()
        .or_else(|| Url::parse(&base).ok()?.join(input).ok())
        .map(|u| u.to_string());
    if let (Some(url), Ok(host)) = (resolved, host_of(bindings)) {
        host.borrow_mut().request_navigation(&url, replace);
    }
    let _ = ctx;
}

/// Install `console` (`log` / `info` / `debug` / `warn` / `error` →
/// the host log, via `tracing`, plus a captured copy in
/// [`BindingState::console_lines`] for tests).
///
/// Stage 12 Rec 10 adds `trace`, `assert`, `count` / `countReset`,
/// `time` / `timeEnd` / `timeLog`, `dir`, `table`, and
/// `group` / `groupCollapsed` / `groupEnd` — same routing (tracing
/// and captured lines). `group` nesting indents every captured line
/// by two spaces per level (depth 0 indents nothing, so the
/// original five methods' output is unchanged outside a group).
pub fn install_console<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let globals = ctx.globals();
    let console = Object::new(ctx.clone()).map_err(|e| format!("console object: {e}"))?;
    for (name, level) in [
        ("log", "log"),
        ("info", "info"),
        ("debug", "debug"),
        ("warn", "warn"),
        ("error", "error"),
    ] {
        let b = Rc::clone(bindings);
        let level = level.to_string();
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
                let parts: Vec<String> =
                    args.0.iter().map(|v| format_console_arg(&ctx, v)).collect();
                let message = parts.join(" ");
                push_console_line(&b, &level, &message);
                Ok(())
            },
        )
        .map_err(|e| format!("console.{name}: {e}"))?;
        console
            .set(name, func)
            .map_err(|e| format!("console.{name}: {e}"))?;
    }

    // trace(...args): the message plus a stack capture.
    let b = Rc::clone(bindings);
    let trace = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<()> {
            let parts: Vec<String> = args.0.iter().map(|v| format_console_arg(&ctx, v)).collect();
            let message = parts.join(" ");
            let stack: String = ctx
                .eval::<String, _>("new Error().stack")
                .unwrap_or_default();
            let line = if stack.is_empty() {
                format!("Trace: {message}")
            } else {
                format!("Trace: {message}\n{stack}")
            };
            push_console_line(&b, "trace", &line);
            Ok(())
        },
    )
    .map_err(|e| format!("console.trace: {e}"))?;
    console
        .set("trace", trace)
        .map_err(|e| format!("console.trace: {e}"))?;

    // assert(condition, ...args): logs only when false.
    let b = Rc::clone(bindings);
    let assert_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              condition: Value<'js>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let ok = condition.as_bool().unwrap_or(false);
            if !ok {
                let parts: Vec<String> =
                    args.0.iter().map(|v| format_console_arg(&ctx, v)).collect();
                let detail = parts.join(" ");
                let line = if detail.is_empty() {
                    "Assertion failed".to_string()
                } else {
                    format!("Assertion failed: {detail}")
                };
                push_console_line(&b, "error", &line);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("console.assert: {e}"))?;
    console
        .set("assert", assert_fn)
        .map_err(|e| format!("console.assert: {e}"))?;

    // count(label?) / countReset(label?): per-label counters.
    let b = Rc::clone(bindings);
    let count = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, label: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let label = match label.0 {
                Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                _ => "default".to_string(),
            };
            let n = {
                let mut s = b.borrow_mut();
                let n = s.console_counts.get(&label).copied().unwrap_or(0) + 1;
                s.console_counts.insert(label.clone(), n);
                n
            };
            push_console_line(&b, "log", &format!("{label}: {n}"));
            Ok(())
        },
    )
    .map_err(|e| format!("console.count: {e}"))?;
    console
        .set("count", count)
        .map_err(|e| format!("console.count: {e}"))?;

    let b = Rc::clone(bindings);
    let count_reset = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, label: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let label = match label.0 {
                Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                _ => "default".to_string(),
            };
            b.borrow_mut().console_counts.remove(&label);
            push_console_line(&b, "log", &format!("{label}: 0"));
            Ok(())
        },
    )
    .map_err(|e| format!("console.countReset: {e}"))?;
    console
        .set("countReset", count_reset)
        .map_err(|e| format!("console.countReset: {e}"))?;

    // time(label?) / timeEnd(label?) / timeLog(label?, ...args):
    // per-label wall-clock timers in ms.
    let b = Rc::clone(bindings);
    let time = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, label: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let label = match label.0 {
                Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                _ => "default".to_string(),
            };
            b.borrow_mut().console_timers.insert(label, Instant::now());
            Ok(())
        },
    )
    .map_err(|e| format!("console.time: {e}"))?;
    console
        .set("time", time)
        .map_err(|e| format!("console.time: {e}"))?;

    let b = Rc::clone(bindings);
    let time_end = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, label: Opt<Value<'js>>| -> rquickjs::Result<()> {
            let label = match label.0 {
                Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                _ => "default".to_string(),
            };
            // Bind the removed timer first: the `borrow_mut()`
            // temporary would otherwise live through the `match`
            // arms and `push_console_line` would re-borrow.
            let start = b.borrow_mut().console_timers.remove(&label);
            match start {
                Some(start) => {
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    push_console_line(&b, "log", &format!("{label}: {ms:.3} ms"));
                }
                None => {
                    push_console_line(&b, "warn", &format!("Timer '{label}' does not exist"));
                }
            }
            Ok(())
        },
    )
    .map_err(|e| format!("console.timeEnd: {e}"))?;
    console
        .set("timeEnd", time_end)
        .map_err(|e| format!("console.timeEnd: {e}"))?;

    let b = Rc::clone(bindings);
    let time_log = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              label: Opt<Value<'js>>,
              args: Rest<Value<'js>>|
              -> rquickjs::Result<()> {
            let label = match label.0 {
                Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                _ => "default".to_string(),
            };
            // Same temporary-lifetime trap as `timeEnd`: bind first.
            let start = b.borrow().console_timers.get(&label).copied();
            match start {
                Some(start) => {
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    let extra: Vec<String> =
                        args.0.iter().map(|v| format_console_arg(&ctx, v)).collect();
                    let line = if extra.is_empty() {
                        format!("{label}: {ms:.3} ms")
                    } else {
                        format!("{label}: {ms:.3} ms {}", extra.join(" "))
                    };
                    push_console_line(&b, "log", &line);
                }
                None => {
                    push_console_line(&b, "warn", &format!("Timer '{label}' does not exist"));
                }
            }
            Ok(())
        },
    )
    .map_err(|e| format!("console.timeLog: {e}"))?;
    console
        .set("timeLog", time_log)
        .map_err(|e| format!("console.timeLog: {e}"))?;

    // dir(value): structured inspection via JSON (2-space indent),
    // falling back to `String(value)` when it is not stringifiable.
    let b = Rc::clone(bindings);
    let dir = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<()> {
            let rendered =
                stringify_pretty(&ctx, &value).unwrap_or_else(|| format_console_arg(&ctx, &value));
            push_console_line(&b, "log", &rendered);
            Ok(())
        },
    )
    .map_err(|e| format!("console.dir: {e}"))?;
    console
        .set("dir", dir)
        .map_err(|e| format!("console.dir: {e}"))?;

    // table(data): a text table of an array / object, one row per
    // entry, columns aligned.
    let b = Rc::clone(bindings);
    let table = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, data: Value<'js>| -> rquickjs::Result<()> {
            let rendered = render_table(&ctx, &data);
            push_console_line(&b, "log", &rendered);
            Ok(())
        },
    )
    .map_err(|e| format!("console.table: {e}"))?;
    console
        .set("table", table)
        .map_err(|e| format!("console.table: {e}"))?;

    // group(label?) / groupCollapsed(label?) / groupEnd(): indent
    // nesting for the captured lines.
    for (name, collapsed) in [("group", false), ("groupCollapsed", true)] {
        let b = Rc::clone(bindings);
        let group = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, label: Opt<Value<'js>>| -> rquickjs::Result<()> {
                let label = match label.0 {
                    Some(v) if !v.is_undefined() => to_dom_string(&ctx, &v)?,
                    _ => String::new(),
                };
                let shown = if collapsed {
                    format!("{label} (collapsed)")
                } else {
                    label
                };
                if !shown.is_empty() {
                    push_console_line(&b, "log", &shown);
                }
                b.borrow_mut().console_group_depth += 1;
                Ok(())
            },
        )
        .map_err(|e| format!("console.{name}: {e}"))?;
        console
            .set(name, group)
            .map_err(|e| format!("console.{name}: {e}"))?;
    }
    let b = Rc::clone(bindings);
    let group_end = Function::new(ctx.clone(), move |_ctx: Ctx<'js>| -> rquickjs::Result<()> {
        let mut s = b.borrow_mut();
        s.console_group_depth = s.console_group_depth.saturating_sub(1);
        Ok(())
    })
    .map_err(|e| format!("console.groupEnd: {e}"))?;
    console
        .set("groupEnd", group_end)
        .map_err(|e| format!("console.groupEnd: {e}"))?;

    globals
        .set("console", console)
        .map_err(|e| format!("install console: {e}"))?;
    Ok(())
}

/// Push one captured console line, indented by the current group
/// depth, and mirror it to `tracing` (target `pluto-js:console`).
fn push_console_line(state: &Rc<RefCell<BindingState>>, level: &str, message: &str) {
    let indent = "  ".repeat(state.borrow().console_group_depth);
    let line = format!("{indent}{message}");
    // See tok_host::pluto_console: no tracing subscriber
    // exists, so warn/error goes to stderr directly.
    if matches!(level, "warn" | "error") {
        eprintln!("[pluto console:{level}] {line}");
    }
    match level {
        "warn" => tracing::warn!(target: "pluto-js:console", "{line}"),
        "error" => tracing::error!(target: "pluto-js:console", "{line}"),
        "debug" => tracing::debug!(target: "pluto-js:console", "{line}"),
        _ => tracing::info!(target: "pluto-js:console", "{line}"),
    }
    state
        .borrow_mut()
        .console_lines
        .push((level.to_string(), line));
}

/// `JSON.stringify(value, null, 2)`, or `None` when the value does
/// not stringify (e.g. `undefined`, functions).
fn stringify_pretty<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<String> {
    let json: Object = ctx.globals().get("JSON").ok()?;
    let stringify: Function = json.get("stringify").ok()?;
    let out: Value = stringify.call((value.clone(), rquickjs::Null, 2)).ok()?;
    out.as_string()?.to_string().ok()
}

/// Render `data` as a text table: one column per key (arrays of
/// objects), `(index)` + `Values` for arrays of primitives, one
/// row per entry. Columns are padded to the widest cell.
fn render_table<'js>(ctx: &Ctx<'js>, data: &Value<'js>) -> String {
    // Collect (row label, cells) in order.
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(obj) = data.as_object()
        && let Some(arr) = obj.clone().into_array()
    {
        let len: usize = arr.len();
        let mut entries: Vec<Value> = Vec::new();
        for i in 0..len {
            if let Ok(v) = arr.get::<Value>(i) {
                entries.push(v);
            }
        }
        // Columns: the union of object keys, in first-seen order;
        // a primitive entry uses a single `Values` column.
        let mut has_values = false;
        for entry in &entries {
            if let Some(o) = entry.as_object()
                && o.clone().into_array().is_none()
            {
                for key in o.keys::<String>().flatten() {
                    if !columns.contains(&key) {
                        columns.push(key);
                    }
                }
            } else {
                has_values = true;
            }
        }
        if has_values && !columns.contains(&"Values".to_string()) {
            columns.push("Values".to_string());
        }
        for (i, entry) in entries.iter().enumerate() {
            let mut cells = vec![String::new(); columns.len()];
            if let Some(o) = entry.as_object()
                && o.clone().into_array().is_none()
            {
                for (j, col) in columns.iter().enumerate() {
                    if let Ok(v) = o.get::<_, Value>(col.clone()) {
                        cells[j] = format_console_arg(ctx, &v);
                    }
                }
            } else if let Some(j) = columns.iter().position(|c| c == "Values") {
                cells[j] = format_console_arg(ctx, entry);
            }
            rows.push((i.to_string(), cells));
        }
    } else if let Some(obj) = data.as_object() {
        columns = vec!["Value".to_string()];
        for key in obj.keys::<String>().flatten() {
            if let Ok(v) = obj.get::<_, Value>(key.clone()) {
                rows.push((key, vec![format_console_arg(ctx, &v)]));
            }
        }
    } else {
        return format_console_arg(ctx, data);
    }
    // Widths: the `(index)` column plus one per data column.
    let header = std::iter::once("(index)".to_string())
        .chain(columns.iter().cloned())
        .collect::<Vec<_>>();
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for (label, cells) in &rows {
        widths[0] = widths[0].max(label.chars().count());
        for (j, cell) in cells.iter().enumerate() {
            widths[j + 1] = widths[j + 1].max(cell.chars().count());
        }
    }
    let pad = |s: &str, w: usize| -> String {
        let mut out = s.to_string();
        while out.chars().count() < w {
            out.push(' ');
        }
        out
    };
    let mut lines = Vec::new();
    lines.push(
        header
            .iter()
            .enumerate()
            .map(|(j, h)| pad(h, widths[j]))
            .collect::<Vec<_>>()
            .join(" | "),
    );
    for (label, cells) in &rows {
        let mut parts = vec![pad(label, widths[0])];
        for (j, cell) in cells.iter().enumerate() {
            parts.push(pad(cell, widths[j + 1]));
        }
        lines.push(parts.join(" | "));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- URL

/// The id stored on a `URL` / `URLSearchParams` object.
fn url_id_of<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Option<u64> {
    let sym = Symbol::new_global(ctx.clone(), URL_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// Query pairs of a `UrlEntry`: from the URL's query, or from the
/// stored serialised query for a standalone `URLSearchParams`.
fn url_entry_params(entry: &UrlEntry) -> Vec<(String, String)> {
    if entry.is_url {
        Url::parse(&entry.text)
            .map(|u| u.query_pairs().into_owned().collect())
            .unwrap_or_default()
    } else {
        url::form_urlencoded::parse(entry.text.as_bytes())
            .into_owned()
            .collect()
    }
}

/// Serialise `params` back into `entry` (re-serialising the URL's
/// query, or storing the query string for a standalone params
/// object).
fn url_entry_set_params(entry: &mut UrlEntry, params: &[(String, String)]) {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    if entry.is_url {
        if let Ok(mut url) = Url::parse(&entry.text) {
            if query.is_empty() {
                url.set_query(None);
            } else {
                url.set_query(Some(&query));
            }
            entry.text = url.to_string();
        }
    } else {
        entry.text = query;
    }
}

/// Make a `URL` / `URLSearchParams` wrapper object for `id`, on
/// the named prototype.
fn make_url_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    proto_name: &str,
    id: u64,
) -> rquickjs::Result<Object<'js>> {
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get(proto_name)?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = Symbol::new_global(ctx.clone(), URL_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    let _ = bindings;
    Ok(obj)
}

/// Mutate the parsed URL behind `id` (a no-op when the entry is
/// missing or is not a URL object).
fn with_url(bindings: &Rc<RefCell<BindingState>>, id: u64, f: impl FnOnce(&mut Url)) {
    let mut s = bindings.borrow_mut();
    let Some(entry) = s.url_entries.get_mut(&id) else {
        return;
    };
    if !entry.is_url {
        return;
    }
    if let Ok(mut url) = Url::parse(&entry.text) {
        f(&mut url);
        entry.text = url.to_string();
    }
}

/// Read one component of the parsed URL behind `id`.
fn url_part(bindings: &Rc<RefCell<BindingState>>, id: u64, part: u8) -> String {
    let entry = bindings.borrow().url_entries.get(&id).cloned();
    let Some(entry) = entry else {
        return String::new();
    };
    if !entry.is_url {
        return String::new();
    }
    let Ok(url) = Url::parse(&entry.text) else {
        return String::new();
    };
    match part {
        // protocol
        0 => url.scheme().to_string() + ":",
        // host
        1 => url
            .host_str()
            .map(|h| match url.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
            .unwrap_or_default(),
        // hostname
        2 => url.host_str().unwrap_or_default().to_string(),
        // port
        3 => url.port().map(|p| p.to_string()).unwrap_or_default(),
        // pathname
        4 => url.path().to_string(),
        // search
        5 => match url.query() {
            Some(q) => format!("?{q}"),
            None => String::new(),
        },
        // hash
        6 => match url.fragment() {
            Some(f) => format!("#{f}"),
            None => String::new(),
        },
        // origin
        _ => url.origin().ascii_serialization(),
    }
}

/// Install `URL` and `URLSearchParams` (Stage 12 Rec 7), parsed
/// by the `url` crate (already a workspace dependency).
pub fn install_url<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;

    // --- URL.prototype ---
    let url_proto = Object::new(ctx.clone()).map_err(|e| format!("URL prototype: {e}"))?;
    // href (getter + setter: an invalid assignment is ignored).
    let b = Rc::clone(bindings);
    let get_href =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Ok(js(&ctx, ""));
            };
            Ok(js(
                &ctx,
                b.borrow()
                    .url_entries
                    .get(&id)
                    .map(|e| e.text.clone())
                    .unwrap_or_default(),
            ))
        };
    let b = Rc::clone(bindings);
    let set_href = move |ctx: Ctx<'js>,
                         This(this): This<Object<'js>>,
                         value: Value<'js>|
          -> rquickjs::Result<()> {
        let Some(id) = url_id_of(&ctx, &this) else {
            return Ok(());
        };
        let href = to_dom_string(&ctx, &value)?;
        if Url::parse(&href).is_ok()
            && let Some(entry) = b.borrow_mut().url_entries.get_mut(&id)
        {
            entry.text = href;
        }
        Ok(())
    };
    url_proto
        .prop(
            "href",
            Accessor::new(get_href, set_href)
                .enumerable()
                .configurable(),
        )
        .map_err(|e| format!("URL.href: {e}"))?;

    // Read-only parts + their setters (invalid values ignored).
    // `origin` is read-only.
    for (prop, part) in [
        ("protocol", 0u8),
        ("host", 1u8),
        ("hostname", 2u8),
        ("port", 3u8),
        ("pathname", 4u8),
        ("search", 5u8),
        ("hash", 6u8),
        ("origin", 7u8),
    ] {
        let b = Rc::clone(bindings);
        if part == 7 {
            let get = move |ctx: Ctx<'js>,
                            This(this): This<Object<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let Some(id) = url_id_of(&ctx, &this) else {
                    return Ok(js(&ctx, ""));
                };
                Ok(js(&ctx, url_part(&b, id, part)))
            };
            url_proto
                .prop(prop, Accessor::from(get).enumerable().configurable())
                .map_err(|e| format!("URL.{prop}: {e}"))?;
            continue;
        }
        let get =
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let Some(id) = url_id_of(&ctx, &this) else {
                    return Ok(js(&ctx, ""));
                };
                let b2 = Rc::clone(&b);
                Ok(js(&ctx, url_part(&b2, id, part)))
            };
        let b = Rc::clone(bindings);
        let set = move |ctx: Ctx<'js>,
                        This(this): This<Object<'js>>,
                        value: Value<'js>|
              -> rquickjs::Result<()> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Ok(());
            };
            let v = to_dom_string(&ctx, &value)?;
            with_url(&b, id, |url| match part {
                0 => {
                    let _ = url.set_scheme(v.trim_end_matches(':'));
                }
                1 | 2 => {
                    let _ = url.set_host(Some(&v));
                }
                3 => {
                    let _ = url.set_port(if v.is_empty() {
                        None
                    } else {
                        v.parse::<u16>().ok()
                    });
                }
                4 => url.set_path(&v),
                5 => url.set_query(if v.is_empty() {
                    None
                } else {
                    Some(v.strip_prefix('?').unwrap_or(&v))
                }),
                _ => url.set_fragment(if v.is_empty() {
                    None
                } else {
                    Some(v.strip_prefix('#').unwrap_or(&v))
                }),
            });
            Ok(())
        };
        url_proto
            .prop(prop, Accessor::new(get, set).enumerable().configurable())
            .map_err(|e| format!("URL.{prop}: {e}"))?;
    }

    // searchParams (cached per URL, `===`-stable).
    let b = Rc::clone(bindings);
    let get_params =
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(&ctx, "called on a non-URL object"));
            };
            let map = registry_map(&ctx, "urlSearchParams")?;
            let existing = map_get(&ctx, &map, id)?;
            if let Some(obj) = existing.as_object() {
                return Ok(obj.clone().into_value());
            }
            let obj = make_url_object(&ctx, &b, "urlSearchParams", id)?;
            map_set(&ctx, &map, id, Value::from(obj.clone()))?;
            Ok(Value::from(obj))
        };
    url_proto
        .prop(
            "searchParams",
            Accessor::from(get_params).enumerable().configurable(),
        )
        .map_err(|e| format!("URL.searchParams: {e}"))?;

    // toString().
    let b = Rc::clone(bindings);
    let to_string = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Ok(js(&ctx, ""));
            };
            Ok(js(
                &ctx,
                b.borrow()
                    .url_entries
                    .get(&id)
                    .map(|e| e.text.clone())
                    .unwrap_or_default(),
            ))
        },
    )
    .map_err(|e| format!("URL.toString: {e}"))?;
    url_proto
        .set("toString", to_string)
        .map_err(|e| format!("URL.toString: {e}"))?;
    protos
        .set("url", url_proto)
        .map_err(|e| format!("prototypes url: {e}"))?;

    install_search_params_prototype(ctx, bindings)?;

    // --- URL constructor ---
    let b = Rc::clone(bindings);
    let factory = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              input: Coerced<String>,
              base: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let base_url: Option<String> = match base.0 {
                Some(v) if !v.is_null() && !v.is_undefined() => {
                    if let Some(obj) = v.as_object()
                        && let Some(id) = url_id_of(&ctx, obj)
                    {
                        b.borrow().url_entries.get(&id).map(|e| e.text.clone())
                    } else {
                        Some(to_dom_string(&ctx, &v)?)
                    }
                }
                _ => None,
            };
            let parsed = match Url::parse(&input) {
                Ok(u) => Some(u),
                Err(_) => match base_url.as_deref() {
                    Some(base) => Url::parse(base).ok().and_then(|b| b.join(&input).ok()),
                    None => None,
                },
            };
            let Some(url) = parsed else {
                return Err(throw_type_error(&ctx, "Invalid URL"));
            };
            let id = {
                let mut s = b.borrow_mut();
                let id = s.next_url_id;
                s.next_url_id += 1;
                s.url_entries.insert(
                    id,
                    UrlEntry {
                        is_url: true,
                        text: url.to_string(),
                    },
                );
                id
            };
            make_url_object(&ctx, &b, "url", id).map(Value::from)
        },
    )
    .map_err(|e| format!("URL factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("urlFactory", factory)
        .map_err(|e| format!("install URL factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.URL = function URL(input, base) { \
           if (!(this instanceof URL)) throw new TypeError('URL constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].urlFactory(input, base); \
         };",
    )
    .map_err(|e| format!("install URL: {e}"))?;
    let globals = ctx.globals();
    let url_ctor: Object = globals.get("URL").map_err(|e| e.to_string())?;
    url_ctor
        .set(
            "prototype",
            protos.get::<_, Object>("url").map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("URL.prototype: {e}"))?;

    // `URL.createObjectURL` / `URL.revokeObjectURL` (record 102):
    // a `blob:` URL is `blob:<origin>/<serial>`; the mapping lives
    // in `BindingState.blob_urls`. No fetch support yet — the URL
    // is the bookkeeping; `fetch(blob:…)` is a follow-up.
    let b = Rc::clone(bindings);
    let create_object_url = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, blob: Value<'js>| -> rquickjs::Result<String> {
            // MediaSource (MSE record): the blob URL is the
            // attach handle `video.src` resolves back.
            if let Some(mse_id) = super::mse::media_source_id_of(&ctx, &blob) {
                let origin = host_of(&b)
                    .ok()
                    .and_then(|h| h.borrow().document_url())
                    .and_then(|u| blob::origin_of(&u))
                    .unwrap_or_else(|| "null".to_string());
                let serial = {
                    let mut s = b.borrow_mut();
                    let serial = s.next_blob_url_id;
                    s.next_blob_url_id += 1;
                    serial
                };
                let url = format!("blob:{origin}/{serial}");
                b.borrow_mut().mse_blob_urls.insert(url.clone(), mse_id);
                return Ok(url);
            }
            let Some(id) = blob::blob_id_of(&ctx, &blob) else {
                return Err(throw_type_error(&ctx, "createObjectURL requires a Blob"));
            };
            if !b.borrow().blobs.contains_key(&id) {
                return Err(throw_type_error(&ctx, "createObjectURL requires a Blob"));
            }
            let origin = host_of(&b)
                .ok()
                .and_then(|h| h.borrow().document_url())
                .and_then(|u| blob::origin_of(&u))
                .unwrap_or_else(|| "null".to_string());
            let serial = {
                let mut s = b.borrow_mut();
                let serial = s.next_blob_url_id;
                s.next_blob_url_id += 1;
                serial
            };
            let url = format!("blob:{origin}/{serial}");
            b.borrow_mut().blob_urls.insert(url.clone(), id);
            Ok(url)
        },
    )
    .map_err(|e| format!("URL.createObjectURL: {e}"))?;
    url_ctor
        .set("createObjectURL", create_object_url)
        .map_err(|e| format!("URL.createObjectURL: {e}"))?;
    let b = Rc::clone(bindings);
    let revoke_object_url = Function::new(
        ctx.clone(),
        move |_ctx: Ctx<'js>, url: Coerced<String>| -> rquickjs::Result<()> {
            let mut s = b.borrow_mut();
            s.blob_urls.remove(&url.0);
            s.mse_blob_urls.remove(&url.0);
            Ok(())
        },
    )
    .map_err(|e| format!("URL.revokeObjectURL: {e}"))?;
    url_ctor
        .set("revokeObjectURL", revoke_object_url)
        .map_err(|e| format!("URL.revokeObjectURL: {e}"))?;

    // --- URLSearchParams constructor ---
    let b = Rc::clone(bindings);
    let params_factory = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, init: Opt<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            let text = match init.0 {
                None => String::new(),
                Some(v) if v.is_null() || v.is_undefined() => String::new(),
                Some(v) => {
                    if let Some(obj) = v.as_object() {
                        if let Some(id) = url_id_of(&ctx, obj) {
                            // Another URLSearchParams (or a URL — its query).
                            let params = b
                                .borrow()
                                .url_entries
                                .get(&id)
                                .map(url_entry_params)
                                .unwrap_or_default();
                            url::form_urlencoded::Serializer::new(String::new())
                                .extend_pairs(&params)
                                .finish()
                        } else if let Some(arr) = obj.clone().into_array() {
                            let mut params = Vec::new();
                            let len: usize = arr.len();
                            for i in 0..len {
                                if let Ok(pair) = arr.get::<Value>(i)
                                    && let Some(pair_obj) = pair.as_object()
                                    && let Some(pair_arr) = pair_obj.clone().into_array()
                                    && pair_arr.len() >= 2
                                {
                                    let n: Value = pair_arr.get(0)?;
                                    let val: Value = pair_arr.get(1)?;
                                    params.push((
                                        to_dom_string(&ctx, &n)?,
                                        to_dom_string(&ctx, &val)?,
                                    ));
                                }
                            }
                            url::form_urlencoded::Serializer::new(String::new())
                                .extend_pairs(&params)
                                .finish()
                        } else {
                            // A record object: keys in enumeration order.
                            let mut params = Vec::new();
                            for key in obj.keys::<String>() {
                                let key = key?;
                                let val: Value = obj.get(key.clone())?;
                                if let Some(arr_obj) =
                                    val.as_object().and_then(|o| o.clone().into_array())
                                {
                                    let len: usize = arr_obj.len();
                                    for i in 0..len {
                                        let item: Value = arr_obj.get(i)?;
                                        params.push((key.clone(), to_dom_string(&ctx, &item)?));
                                    }
                                } else {
                                    params.push((key, to_dom_string(&ctx, &val)?));
                                }
                            }
                            url::form_urlencoded::Serializer::new(String::new())
                                .extend_pairs(&params)
                                .finish()
                        }
                    } else {
                        let s = to_dom_string(&ctx, &v)?;
                        s.strip_prefix('?').unwrap_or(&s).to_string()
                    }
                }
            };
            let id = {
                let mut s = b.borrow_mut();
                let id = s.next_url_id;
                s.next_url_id += 1;
                s.url_entries.insert(
                    id,
                    UrlEntry {
                        is_url: false,
                        text,
                    },
                );
                id
            };
            make_url_object(&ctx, &b, "urlSearchParams", id).map(Value::from)
        },
    )
    .map_err(|e| format!("URLSearchParams factory: {e}"))?;
    reg.set("urlSearchParamsFactory", params_factory)
        .map_err(|e| format!("install URLSearchParams factory: {e}"))?;
    ctx.eval::<(), _>(
        "globalThis.URLSearchParams = function URLSearchParams(init) { \
           if (!(this instanceof URLSearchParams)) throw new TypeError('URLSearchParams constructor requires new'); \
           return globalThis[Symbol.for('pluto.registry')].urlSearchParamsFactory(init); \
         };",
    )
    .map_err(|e| format!("install URLSearchParams: {e}"))?;
    let params_ctor: Object = globals.get("URLSearchParams").map_err(|e| e.to_string())?;
    params_ctor
        .set(
            "prototype",
            protos
                .get::<_, Object>("urlSearchParams")
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("URLSearchParams.prototype: {e}"))?;
    Ok(())
}

/// The `URLSearchParams` prototype: `get` / `getAll` / `set` /
/// `append` / `delete` / `has` / `toString` / iteration. Mutations
/// on a URL's `searchParams` re-serialise the URL's query (the
/// two share one `UrlEntry` id).
fn install_search_params_prototype<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> Result<(), String> {
    let protos = registry_map(ctx, "prototypes").map_err(|e| format!("prototypes map: {e}"))?;
    let proto = Object::new(ctx.clone()).map_err(|e| format!("URLSearchParams prototype: {e}"))?;

    let params_of = |b: &Rc<RefCell<BindingState>>, id: u64| -> Vec<(String, String)> {
        b.borrow()
            .url_entries
            .get(&id)
            .map(url_entry_params)
            .unwrap_or_default()
    };
    let set_params = |b: &Rc<RefCell<BindingState>>, id: u64, params: &[(String, String)]| {
        if let Some(entry) = b.borrow_mut().url_entries.get_mut(&id) {
            url_entry_set_params(entry, params);
        }
    };

    // get(name) -> string | null.
    let b = Rc::clone(bindings);
    let get = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            Ok(
                match params_of(&b, id)
                    .into_iter()
                    .find(|(n, _)| *n == name.as_str())
                {
                    Some((_, v)) => js(&ctx, v),
                    None => js_null(&ctx),
                },
            )
        },
    )
    .map_err(|e| format!("URLSearchParams.get: {e}"))?;
    proto
        .set("get", get)
        .map_err(|e| format!("URLSearchParams.get: {e}"))?;

    // getAll(name) -> [string].
    let b = Rc::clone(bindings);
    let get_all = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>|
              -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let arr = Array::new(ctx.clone())?;
            let mut i = 0;
            for (n, v) in params_of(&b, id) {
                if n == name.as_str() {
                    arr.set(i, js(&ctx, v))?;
                    i += 1;
                }
            }
            Ok(Value::from(arr))
        },
    )
    .map_err(|e| format!("URLSearchParams.getAll: {e}"))?;
    proto
        .set("getAll", get_all)
        .map_err(|e| format!("URLSearchParams.getAll: {e}"))?;

    // has(name, value?).
    let b = Rc::clone(bindings);
    let has = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Opt<Value<'js>>|
              -> rquickjs::Result<bool> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let want = match value.0 {
                Some(v) if !v.is_undefined() => Some(to_dom_string(&ctx, &v)?),
                _ => None,
            };
            Ok(params_of(&b, id)
                .iter()
                .any(|(n, v)| *n == name.as_str() && want.as_ref().is_none_or(|w| v == w)))
        },
    )
    .map_err(|e| format!("URLSearchParams.has: {e}"))?;
    proto
        .set("has", has)
        .map_err(|e| format!("URLSearchParams.has: {e}"))?;

    // set(name, value): drop all pairs with the name, append one.
    let b = Rc::clone(bindings);
    let set = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<()> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let mut params = params_of(&b, id);
            match params.iter().position(|(n, _)| *n == name.as_str()) {
                Some(first) => {
                    params[first].1 = value.to_string();
                    let mut i = first + 1;
                    while i < params.len() {
                        if params[i].0 == name.as_str() {
                            params.remove(i);
                        } else {
                            i += 1;
                        }
                    }
                }
                None => params.push((name.to_string(), value.to_string())),
            }
            set_params(&b, id, &params);
            Ok(())
        },
    )
    .map_err(|e| format!("URLSearchParams.set: {e}"))?;
    proto
        .set("set", set)
        .map_err(|e| format!("URLSearchParams.set: {e}"))?;

    // append(name, value).
    let b = Rc::clone(bindings);
    let append = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Coerced<String>|
              -> rquickjs::Result<()> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let mut params = params_of(&b, id);
            params.push((name.to_string(), value.to_string()));
            set_params(&b, id, &params);
            Ok(())
        },
    )
    .map_err(|e| format!("URLSearchParams.append: {e}"))?;
    proto
        .set("append", append)
        .map_err(|e| format!("URLSearchParams.append: {e}"))?;

    // delete(name, value?).
    let b = Rc::clone(bindings);
    let delete = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              name: Coerced<String>,
              value: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let want = match value.0 {
                Some(v) if !v.is_undefined() => Some(to_dom_string(&ctx, &v)?),
                _ => None,
            };
            let mut params = params_of(&b, id);
            params.retain(|(n, v)| *n != name.as_str() || want.as_ref().is_some_and(|w| v != w));
            set_params(&b, id, &params);
            Ok(())
        },
    )
    .map_err(|e| format!("URLSearchParams.delete: {e}"))?;
    proto
        .set("delete", delete)
        .map_err(|e| format!("URLSearchParams.delete: {e}"))?;

    // toString(): the serialised query (no leading `?`).
    let b = Rc::clone(bindings);
    let to_string = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let text = b
                .borrow()
                .url_entries
                .get(&id)
                .map(|e| {
                    if e.is_url {
                        Url::parse(&e.text)
                            .map(|u| u.query().unwrap_or_default().to_string())
                            .unwrap_or_default()
                    } else {
                        e.text.clone()
                    }
                })
                .unwrap_or_default();
            Ok(js(&ctx, text))
        },
    )
    .map_err(|e| format!("URLSearchParams.toString: {e}"))?;
    proto
        .set("toString", to_string)
        .map_err(|e| format!("URLSearchParams.toString: {e}"))?;

    // keys() / values() / entries(): arrays, in insertion order.
    for (name, which) in [("keys", 0u8), ("values", 1u8), ("entries", 2u8)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let Some(id) = url_id_of(&ctx, &this) else {
                    return Ok(Value::from(Array::new(ctx.clone())?));
                };
                let arr = Array::new(ctx.clone())?;
                for (i, (n, v)) in params_of(&b, id).into_iter().enumerate() {
                    let item = match which {
                        0 => js(&ctx, n),
                        1 => js(&ctx, v),
                        _ => {
                            let pair = Array::new(ctx.clone())?;
                            pair.set(0, js(&ctx, n))?;
                            pair.set(1, js(&ctx, v))?;
                            Value::from(pair)
                        }
                    };
                    arr.set(i, item)?;
                }
                Ok(Value::from(arr))
            },
        )
        .map_err(|e| format!("URLSearchParams.{name}: {e}"))?;
        proto
            .set(name, f)
            .map_err(|e| format!("URLSearchParams.{name}: {e}"))?;
    }

    // forEach(callback, thisArg?).
    let b = Rc::clone(bindings);
    let for_each = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              callback: Function<'js>,
              this_arg: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let Some(id) = url_id_of(&ctx, &this) else {
                return Err(throw_type_error(
                    &ctx,
                    "called on a non-URLSearchParams object",
                ));
            };
            let this_value = this_arg.0.unwrap_or_else(|| Value::from(this.clone()));
            for (n, v) in params_of(&b, id) {
                let _: Value = callback.call((
                    This(this_value.clone()),
                    js(&ctx, v),
                    js(&ctx, n),
                    Value::from(this.clone()),
                ))?;
            }
            Ok(())
        },
    )
    .map_err(|e| format!("URLSearchParams.forEach: {e}"))?;
    proto
        .set("forEach", for_each)
        .map_err(|e| format!("URLSearchParams.forEach: {e}"))?;

    protos
        .set("urlSearchParams", proto.clone())
        .map_err(|e| format!("prototypes urlSearchParams: {e}"))?;
    // `for (const [k, v] of params)`: the default iterator is `entries`.
    super::install_entries_iterator(ctx, &proto)
        .map_err(|e| format!("URLSearchParams iterator: {e}"))?;
    Ok(())
}

/// `throw_named` re-export for submodules that build exceptions.
pub fn throw_js(ctx: &Ctx<'_>, name: &str, msg: &str) -> rquickjs::Error {
    throw_named(ctx, name, msg)
}

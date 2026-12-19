//! `document.createRange()` / `window.getSelection()` (record 108).
//!
//! The DOM Range model and the Selection API, over the same
//! [`DomHost`] primitives the Node/Element bindings use
//! (`parent` / `children` / `node_type` / `character_data` /
//! `clone_node` / `insert_before` / `remove_child` /
//! `create_text_node` / `create_document_fragment`).
//!
//! Layout of the state (the Blob pattern — never a JS value held
//! in Rust):
//!
//! * A `Range`'s boundaries live in
//!   [`BindingState::ranges`], keyed by a registry id; the JS
//!   wrapper holds the id under `Symbol.for("pluto.range")` and
//!   is `===`-stable through the registry's `ranges` Map, so
//!   `sel.getRangeAt(0) === sel.getRangeAt(0)`.
//! * The document `Selection` is a singleton: its anchor/focus
//!   and range list live in [`BindingState::selection`], and
//!   `getSelection()` returns the one wrapper cached in the
//!   registry's `selection` Map.
//!
//! Boundaries are `(DomKey, u32)` with the offset in UTF-16 code
//! units, per spec — the host stores Rust `String`s, so every
//! text read/write converts through the `utf16_*` helpers here.
//! A range is always kept normalised (`start <= end`): `setStart`
//! past the end moves the end, and vice versa.
//!
//! Honest gaps (record 108 scope):
//!
//! * Ranges are **not live**: the spec adjusts a range's
//!   boundaries when the DOM mutates around them; Pluto's ranges
//!   keep the `(node, offset)` they were set to, and a boundary
//!   whose node was removed from the tree goes stale (methods
//!   touching it throw `TypeError` instead of silently tracking
//!   the removal).
//! * `getClientRects` / `getBoundingClientRect` report the
//!   union of the border boxes of the nodes in the range (the
//!   record-102 `geometry()` path), not per-line-box rects —
//!   Pluto's layout actor has no line-box query yet.
//! * The drag-select highlight (record 85) IS wired into this
//!   Selection since record 109 (resume): the layout actor maps
//!   the drag's anchor/focus points to `(text node, UTF-16
//!   offset)` boundaries (`LayoutTree::selection_boundaries`,
//!   reached through `DomHost::selection_boundaries`), the tab
//!   installs them on pointer-up
//!   (`TabJs::set_selection_from_points`), and
//!   `window.getSelection()` reads what the highlight paints.
//!   Live drags update the paint only — the JS selection syncs
//!   on release. Offsets are into the span's processed text, so
//!   a collapsed-whitespace run or a `text-transform` can drift
//!   the offset from the DOM text (see
//!   `LayoutTree::point_to_boundary`).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use rquickjs::function::{Opt, This};
use rquickjs::{Array, Ctx, Function, Object, Symbol, Value};

use super::dom::{ancestor_chain, def_getter, def_method, host_of, wrap_node};
use super::{
    BindingState, js, js_null, map_get, map_set, registry_map, throw_dom, throw_host_error,
    throw_type_error, wrapper_id_of,
};
use crate::host::{DomHost, DomKey};

/// Symbol key for the registry id on a `Range` JS object.
pub const RANGE_SYMBOL: &str = "pluto.range";
/// Symbol key on the singleton `Selection` JS object.
pub const SELECTION_SYMBOL: &str = "pluto.selection";

/// One range boundary: the container node and the offset into
/// it — a child index for elements / the document / a fragment,
/// a UTF-16 code-unit offset for text and comment nodes.
pub type Boundary = (DomKey, u32);

/// A live range's boundaries, always normalised (`start <= end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeData {
    pub start: Boundary,
    pub end: Boundary,
}

/// The document selection: anchor/focus plus the range list.
/// `primary` is the range kept in sync with (anchor, focus)
/// (normalised); `extra` holds further ranges from `addRange`.
#[derive(Clone, Debug, Default)]
pub struct SelectionData {
    pub anchor: Option<Boundary>,
    pub focus: Option<Boundary>,
    pub primary: Option<u64>,
    pub extra: Vec<u64>,
}

// ---------------------------------------------------------------- UTF-16

/// UTF-16 code-unit length of a Rust string.
fn utf16_len(s: &str) -> usize {
    s.chars().map(|c| c.len_utf16()).sum()
}

/// Byte index of UTF-16 offset `off` in `s` (clamped to the end).
fn utf16_to_byte(s: &str, off: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        if units >= off {
            return i;
        }
        units += c.len_utf16();
    }
    s.len()
}

/// The `s[start..end]` slice in UTF-16 offsets (clamped).
fn utf16_slice(s: &str, start: usize, end: usize) -> String {
    let end = end.min(utf16_len(s));
    let start = start.min(end);
    s[utf16_to_byte(s, start)..utf16_to_byte(s, end)].to_string()
}

// ---------------------------------------------------------------- host tree

fn node_type_of(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Option<u16> {
    host.borrow().node_type(key)
}

fn children_of(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Vec<DomKey> {
    host.borrow().children(key)
}

fn parent_of(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Option<DomKey> {
    host.borrow().parent(key)
}

fn char_data_of(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> String {
    host.borrow().character_data(key).unwrap_or_default()
}

fn is_char_data(node_type: u16) -> bool {
    node_type == 3 || node_type == 8
}

/// Node types a range boundary may sit on (DOM §4.2): not a
/// doctype, which can never be a boundary container.
fn is_boundary_node(node_type: u16) -> bool {
    matches!(node_type, 1 | 3 | 8 | 9 | 11)
}

/// The boundary length of a node: child count for containers,
/// UTF-16 length for character data. `None` for doctype / stale.
fn node_length(host: &Rc<RefCell<Box<dyn DomHost>>>, key: DomKey) -> Option<usize> {
    let t = node_type_of(host, key)?;
    if is_char_data(t) {
        Some(utf16_len(&char_data_of(host, key)))
    } else if matches!(t, 1 | 9 | 11) {
        Some(children_of(host, key).len())
    } else {
        None
    }
}

fn child_index(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    parent: DomKey,
    child: DomKey,
) -> Option<usize> {
    children_of(host, parent).iter().position(|k| *k == child)
}

/// `Err` is one of `"stale"` / `"type"` / `"size"`; the caller
/// maps it to `TypeError` / `InvalidNodeTypeError` /
/// `IndexSizeError`.
fn validate_boundary(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    key: DomKey,
    offset: u32,
) -> Result<(), &'static str> {
    let Some(t) = node_type_of(host, key) else {
        return Err("stale");
    };
    if !is_boundary_node(t) {
        return Err("type");
    }
    let len = node_length(host, key).unwrap_or(0);
    if (offset as usize) > len {
        return Err("size");
    }
    Ok(())
}

fn boundary_error(ctx: &Ctx<'_>, err: &'static str) -> rquickjs::Error {
    match err {
        "type" => throw_dom(
            ctx,
            "InvalidNodeTypeError",
            "the node cannot be a range boundary",
        ),
        "size" => throw_dom(ctx, "IndexSizeError", "the offset is outside the node"),
        _ => throw_type_error(ctx, "the node is no longer in the document"),
    }
}

/// `DomHostError` as a plain message (`DomHostError` has no
/// `Display`): the `Result<(), String>` tree helpers map their
/// host errors through this, and the binding turns the string
/// into a `TypeError`.
fn host_err(e: crate::host::DomHostError) -> String {
    use crate::host::DomHostError;
    match e {
        DomHostError::StaleKey => "the node is no longer in the document".to_string(),
        DomHostError::Hierarchy => {
            "the node cannot be inserted at the specified point in the hierarchy".to_string()
        }
        DomHostError::NotFound => "the node was not found".to_string(),
        DomHostError::InvalidState => "the document is in an invalid state".to_string(),
        DomHostError::NotSupported => "the operation is not supported".to_string(),
    }
}

/// Compare two boundaries in document order (`None` when the
/// nodes are in different trees). Same node: offset order. A
/// boundary on an ancestor is before a boundary inside it when
/// its offset is at or before the child on the path, after when
/// it is past that child; otherwise the child indices under the
/// deepest common ancestor decide.
fn compare_boundaries(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    a: Boundary,
    b: Boundary,
) -> Option<Ordering> {
    if a.0 == b.0 {
        return Some(a.1.cmp(&b.1));
    }
    let ca = ancestor_chain(host, a.0);
    let cb = ancestor_chain(host, b.0);
    if ca.last() != cb.last() {
        return None;
    }
    if cb.contains(&a.0) {
        let idx = cb.iter().position(|&k| k == a.0)?;
        let child = cb[idx - 1];
        let ci = child_index(host, a.0, child)?;
        return Some(if (a.1 as usize) <= ci {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    if ca.contains(&b.0) {
        let idx = ca.iter().position(|&k| k == b.0)?;
        let child = ca[idx - 1];
        let ci = child_index(host, b.0, child)?;
        return Some(if (b.1 as usize) <= ci {
            Ordering::Greater
        } else {
            Ordering::Less
        });
    }
    let mut common = None;
    for &x in ca.iter() {
        if cb.contains(&x) {
            common = Some(x);
            break;
        }
    }
    let anc = common?;
    let ia = ca.iter().position(|&k| k == anc)?;
    let ib = cb.iter().position(|&k| k == anc)?;
    let child_a = ca[ia - 1];
    let child_b = cb[ib - 1];
    let ci_a = child_index(host, anc, child_a)?;
    let ci_b = child_index(host, anc, child_b)?;
    Some(ci_a.cmp(&ci_b))
}

/// The deepest node that contains both `a` and `b` (`None` when
/// they are in different trees).
fn common_ancestor(host: &Rc<RefCell<Box<dyn DomHost>>>, a: DomKey, b: DomKey) -> Option<DomKey> {
    let ca = ancestor_chain(host, a);
    let cb = ancestor_chain(host, b);
    ca.iter().find(|x| cb.contains(x)).copied()
}

/// All text nodes under `root` in document order.
fn text_nodes_in_doc_order(host: &Rc<RefCell<Box<dyn DomHost>>>, root: DomKey) -> Vec<DomKey> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(k) = stack.pop() {
        if node_type_of(host, k) == Some(3) {
            out.push(k);
        }
        for c in children_of(host, k).into_iter().rev() {
            stack.push(c);
        }
    }
    out
}

/// The text nodes the range covers, with their selected UTF-16
/// slices: `(node, slice_start, slice_end)`. Assumes
/// `start <= end`.
fn text_nodes_in_range(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    start: Boundary,
    end: Boundary,
) -> Vec<(DomKey, u32, u32)> {
    let Some(doc) = host.borrow().document_node() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for t in text_nodes_in_doc_order(host, doc) {
        let len = node_length(host, t).unwrap_or(0) as u32;
        if compare_boundaries(host, (t, len), start) != Some(Ordering::Greater) {
            continue;
        }
        if compare_boundaries(host, (t, 0), end) != Some(Ordering::Less) {
            break;
        }
        let s = if t == start.0 { start.1 } else { 0 };
        let e = if t == end.0 { end.1 } else { len };
        if s < e {
            out.push((t, s, e));
        }
    }
    out
}

/// `Range.toString()`: the concatenated text of the range.
fn range_text(host: &Rc<RefCell<Box<dyn DomHost>>>, start: Boundary, end: Boundary) -> String {
    let mut out = String::new();
    for (t, s, e) in text_nodes_in_range(host, start, end) {
        out.push_str(&utf16_slice(&char_data_of(host, t), s as usize, e as usize));
    }
    out
}

// ---------------------------------------------------------------- contents

/// Clone the range's contents into a fresh fragment (the
/// `cloneContents` / `extractContents` walk): fully-contained
/// nodes clone deep, partially-contained elements clone shallow
/// and recurse, partially-contained text clones the slice.
/// Doctypes are skipped — the host has no doctype clone.
fn clone_into(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    node: DomKey,
    start: Boundary,
    end: Boundary,
    out: DomKey,
) -> Result<(), String> {
    for child in children_of(host, node) {
        let len = node_length(host, child).unwrap_or(0) as u32;
        if compare_boundaries(host, (child, len), start) != Some(Ordering::Greater) {
            continue;
        }
        if compare_boundaries(host, (child, 0), end) != Some(Ordering::Less) {
            break;
        }
        let t = node_type_of(host, child).unwrap_or(0);
        if t == 10 {
            continue;
        }
        if is_char_data(t) {
            let s = if child == start.0 { start.1 } else { 0 };
            let e = if child == end.0 { end.1 } else { len };
            if s < e {
                let slice = utf16_slice(&char_data_of(host, child), s as usize, e as usize);
                let tn = host
                    .borrow_mut()
                    .create_text_node(&slice)
                    .ok_or_else(|| "could not create a text node".to_string())?;
                host.borrow_mut().append_child(out, tn).map_err(host_err)?;
            }
        } else if compare_boundaries(host, (child, 0), start) != Some(Ordering::Less)
            && compare_boundaries(host, (child, len), end) != Some(Ordering::Greater)
        {
            let cloned = host
                .borrow_mut()
                .clone_node(child, true)
                .ok_or_else(|| "could not clone node".to_string())?;
            host.borrow_mut()
                .append_child(out, cloned)
                .map_err(host_err)?;
        } else {
            let shallow = host
                .borrow_mut()
                .clone_node(child, false)
                .ok_or_else(|| "could not clone node".to_string())?;
            clone_into(host, child, start, end, shallow)?;
            host.borrow_mut()
                .append_child(out, shallow)
                .map_err(host_err)?;
        }
    }
    Ok(())
}

fn clone_contents(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    start: Boundary,
    end: Boundary,
) -> Result<DomKey, String> {
    let frag = host
        .borrow_mut()
        .create_document_fragment()
        .ok_or_else(|| "could not create a fragment".to_string())?;
    if start == end {
        return Ok(frag);
    }
    if start.0 == end.0 && is_char_data(node_type_of(host, start.0).unwrap_or(0)) {
        let slice = utf16_slice(
            &char_data_of(host, start.0),
            start.1 as usize,
            end.1 as usize,
        );
        let tn = host
            .borrow_mut()
            .create_text_node(&slice)
            .ok_or_else(|| "could not create a text node".to_string())?;
        host.borrow_mut().append_child(frag, tn).map_err(host_err)?;
        return Ok(frag);
    }
    if let Some(ca) = common_ancestor(host, start.0, end.0) {
        clone_into(host, ca, start, end, frag)?;
    }
    Ok(frag)
}

/// Delete the range's contents in place (the `deleteContents`
/// walk): fully-contained nodes are removed, boundary text
/// nodes are truncated to the kept side.
fn delete_into(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    node: DomKey,
    start: Boundary,
    end: Boundary,
) -> Result<(), String> {
    for child in children_of(host, node) {
        let len = node_length(host, child).unwrap_or(0) as u32;
        if compare_boundaries(host, (child, len), start) != Some(Ordering::Greater) {
            continue;
        }
        if compare_boundaries(host, (child, 0), end) != Some(Ordering::Less) {
            break;
        }
        let t = node_type_of(host, child).unwrap_or(0);
        if is_char_data(t) {
            if child == start.0 {
                let data = char_data_of(host, child);
                let kept = utf16_slice(&data, 0, start.1 as usize);
                host.borrow_mut().set_character_data(child, &kept);
            } else if child == end.0 {
                let data = char_data_of(host, child);
                let kept = utf16_slice(&data, end.1 as usize, utf16_len(&data));
                host.borrow_mut().set_character_data(child, &kept);
            } else {
                host.borrow_mut()
                    .remove_child(node, child)
                    .map_err(host_err)?;
            }
        } else if compare_boundaries(host, (child, 0), start) != Some(Ordering::Less)
            && compare_boundaries(host, (child, len), end) != Some(Ordering::Greater)
        {
            host.borrow_mut()
                .remove_child(node, child)
                .map_err(host_err)?;
        } else {
            delete_into(host, child, start, end)?;
        }
    }
    Ok(())
}

fn delete_contents(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    start: Boundary,
    end: Boundary,
) -> Result<(), String> {
    if start == end {
        return Ok(());
    }
    if start.0 == end.0 && is_char_data(node_type_of(host, start.0).unwrap_or(0)) {
        let data = char_data_of(host, start.0);
        let kept = format!(
            "{}{}",
            utf16_slice(&data, 0, start.1 as usize),
            utf16_slice(&data, end.1 as usize, utf16_len(&data))
        );
        host.borrow_mut().set_character_data(start.0, &kept);
        return Ok(());
    }
    if let Some(ca) = common_ancestor(host, start.0, end.0) {
        delete_into(host, ca, start, end)?;
    }
    Ok(())
}

/// Split a text node at a UTF-16 offset; returns the tail node
/// (inserted right after the head).
fn split_text(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    text_key: DomKey,
    offset: u32,
) -> Result<DomKey, String> {
    let data = char_data_of(host, text_key);
    let head = utf16_slice(&data, 0, offset as usize);
    let tail = utf16_slice(&data, offset as usize, utf16_len(&data));
    let tail_key = host
        .borrow_mut()
        .create_text_node(&tail)
        .ok_or_else(|| "could not create a text node".to_string())?;
    host.borrow_mut().set_character_data(text_key, &head);
    let parent = parent_of(host, text_key).ok_or_else(|| "text node has no parent".to_string())?;
    let kids = children_of(host, parent);
    let pos = kids
        .iter()
        .position(|k| *k == text_key)
        .ok_or_else(|| "text node not among its parent's children".to_string())?;
    let next = kids.get(pos + 1).copied();
    host.borrow_mut()
        .insert_before(parent, tail_key, next)
        .map_err(host_err)?;
    Ok(tail_key)
}

/// Insert `node` at `boundary`: a text container splits first,
/// an element container inserts before the child at the offset.
/// A fragment inserts its children in order, all before the same
/// reference node. Returns the host error as a string.
fn insert_node_at(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    boundary: Boundary,
    node: DomKey,
) -> Result<(), String> {
    let (parent, reference) = if is_char_data(node_type_of(host, boundary.0).unwrap_or(0)) {
        let len = node_length(host, boundary.0).unwrap_or(0) as u32;
        // Only an interior offset splits the text: at 0 the node
        // goes before the text, at the end after it — browsers do
        // not litter an empty text node at either edge.
        if boundary.1 > 0 && boundary.1 < len {
            let tail = split_text(host, boundary.0, boundary.1)?;
            (parent_of(host, boundary.0).unwrap(), Some(tail))
        } else if boundary.1 == 0 {
            let parent =
                parent_of(host, boundary.0).ok_or_else(|| "text node has no parent".to_string())?;
            (parent, Some(boundary.0))
        } else {
            let parent =
                parent_of(host, boundary.0).ok_or_else(|| "text node has no parent".to_string())?;
            let kids = children_of(host, parent);
            let pos = kids
                .iter()
                .position(|k| *k == boundary.0)
                .ok_or_else(|| "text node not among its parent's children".to_string())?;
            (parent, kids.get(pos + 1).copied())
        }
    } else {
        let kids = children_of(host, boundary.0);
        (boundary.0, kids.get(boundary.1 as usize).copied())
    };
    if node_type_of(host, node) == Some(11) {
        for kid in children_of(host, node) {
            host.borrow_mut()
                .insert_before(parent, kid, reference)
                .map_err(host_err)?;
        }
        Ok(())
    } else {
        host.borrow_mut()
            .insert_before(parent, node, reference)
            .map_err(host_err)
    }
}

/// The first non-text node the range partially selects (an
/// ancestor of a boundary container that is not a common
/// ancestor): `surroundContents` throws on it.
fn partially_selected_non_text(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    start: Boundary,
    end: Boundary,
) -> Option<DomKey> {
    let ca_start = ancestor_chain(host, start.0);
    let ca_end = ancestor_chain(host, end.0);
    if let Some(a) = ca_start
        .iter()
        .skip(1)
        .find(|&&a| !ca_end.contains(&a) && node_type_of(host, a) != Some(3))
    {
        return Some(*a);
    }
    ca_end
        .iter()
        .skip(1)
        .find(|&&a| !ca_start.contains(&a) && node_type_of(host, a) != Some(3))
        .copied()
}

// ---------------------------------------------------------------- Range JS

/// Read the registry id off a `Range` JS object.
pub fn range_id_of<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<u64> {
    let obj = value.as_object()?;
    let sym = Symbol::new_global(ctx.clone(), RANGE_SYMBOL).ok()?;
    let value: Value = obj.get(sym.as_atom()).ok()?;
    value.as_number().map(|n| n as u64)
}

/// The wrapper for range `id`, cached in the registry's `ranges`
/// Map so the same Range reads `===` to itself.
fn range_object<'js>(ctx: &Ctx<'js>, id: u64) -> rquickjs::Result<Object<'js>> {
    let map = registry_map(ctx, "ranges")?;
    if let Some(obj) = map_get(ctx, &map, id)?.as_object() {
        return Ok(obj.clone());
    }
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get("range")?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = Symbol::new_global(ctx.clone(), RANGE_SYMBOL)?;
    obj.set(sym.as_atom(), id as f64)?;
    map_set(ctx, &map, id, Value::from(obj.clone()))?;
    Ok(obj)
}

/// Create a fresh range collapsed at the document node.
fn new_range(ctx: &Ctx<'_>, bindings: &Rc<RefCell<BindingState>>) -> rquickjs::Result<u64> {
    let host = host_of(bindings).map_err(|e| throw_type_error(ctx, &e))?;
    let doc = host
        .borrow()
        .document_node()
        .ok_or_else(|| throw_type_error(ctx, "host has no document node"))?;
    let mut s = bindings.borrow_mut();
    let id = s.next_range_id;
    s.next_range_id += 1;
    s.ranges.insert(
        id,
        RangeData {
            start: (doc, 0),
            end: (doc, 0),
        },
    );
    Ok(id)
}

/// `document.createRange()`: the entry point used by the
/// document method.
pub fn create_range_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<Value<'js>> {
    let id = new_range(ctx, bindings)?;
    range_object(ctx, id).map(Value::from)
}

fn range_id_of_this<'js>(ctx: &Ctx<'js>, this: &Object<'js>) -> rquickjs::Result<u64> {
    let sym = Symbol::new_global(ctx.clone(), RANGE_SYMBOL)?;
    let v: Value = this.get(sym.as_atom())?;
    v.as_number()
        .map(|n| n as u64)
        .ok_or_else(|| throw_type_error(ctx, "called on a non-Range object"))
}

fn range_data(bindings: &Rc<RefCell<BindingState>>, id: u64) -> Option<RangeData> {
    bindings.borrow().ranges.get(&id).copied()
}

fn set_range_data(bindings: &Rc<RefCell<BindingState>>, id: u64, data: RangeData) {
    bindings.borrow_mut().ranges.insert(id, data);
}

/// A JS value as a WebIDL `unsigned long` offset (NaN → 0,
/// negatives wrap mod 2³², fractions truncate).
fn to_offset(value: &Value<'_>) -> u32 {
    let Some(n) = value.as_number() else {
        return 0;
    };
    if n.is_nan() {
        0
    } else if n < 0.0 {
        (n as i64).rem_euclid(1 << 32) as u32
    } else {
        n as u32
    }
}

/// A JS value as a Node's `DomKey`, or a `TypeError`.
fn node_arg_range<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    value: &Value<'js>,
) -> rquickjs::Result<DomKey> {
    let Some(obj) = value.as_object() else {
        return Err(throw_type_error(ctx, "argument is not a Node"));
    };
    let Some(id) = wrapper_id_of(ctx, obj) else {
        return Err(throw_type_error(ctx, "argument is not a Node"));
    };
    bindings
        .borrow()
        .wrapper_keys
        .get(&id)
        .copied()
        .ok_or_else(|| throw_type_error(ctx, "argument is not a Node"))
}

/// Set one boundary of range `id`, normalising the other end
/// when the new boundary crosses it (DOM §4.2).
fn set_boundary(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    bindings: &Rc<RefCell<BindingState>>,
    id: u64,
    is_start: bool,
    key: DomKey,
    offset: u32,
) -> Result<(), &'static str> {
    validate_boundary(host, key, offset)?;
    let Some(mut data) = range_data(bindings, id) else {
        return Err("stale");
    };
    if is_start {
        data.start = (key, offset);
        if compare_boundaries(host, data.start, data.end) == Some(Ordering::Greater) {
            data.end = data.start;
        }
    } else {
        data.end = (key, offset);
        if compare_boundaries(host, data.end, data.start) == Some(Ordering::Less) {
            data.start = data.end;
        }
    }
    set_range_data(bindings, id, data);
    Ok(())
}

fn boundary_getter<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    this: &Object<'js>,
    is_start: bool,
    is_node: bool,
) -> rquickjs::Result<Value<'js>> {
    let id = range_id_of_this(ctx, this)?;
    let Some(data) = range_data(bindings, id) else {
        return Err(throw_type_error(ctx, "the range is no longer valid"));
    };
    let (key, offset) = if is_start { data.start } else { data.end };
    if is_node {
        let host = host_of(bindings).map_err(|e| throw_type_error(ctx, &e))?;
        if !host.borrow().validate(key) {
            return Err(throw_type_error(
                ctx,
                "the boundary node is no longer in the document",
            ));
        }
        wrap_node(ctx, bindings, key).map(Value::from)
    } else {
        Ok(js(ctx, offset))
    }
}

/// Install the `Range.prototype` methods (DOM §4.2).
pub fn install_range_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    proto: &Object<'js>,
) -> Result<(), String> {
    // Boundary getters: startContainer / startOffset /
    // endContainer / endOffset.
    for (name, is_start, is_node) in [
        ("startContainer", true, true),
        ("startOffset", true, false),
        ("endContainer", false, true),
        ("endOffset", false, false),
    ] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            proto,
            name,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                boundary_getter(&ctx, &b, &this, is_start, is_node)
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
    }

    // collapsed.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "collapsed",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
            let id = range_id_of_this(&ctx, &this)?;
            Ok(range_data(&b, id).map(|d| d.start == d.end).unwrap_or(true))
        },
    )
    .map_err(|e| format!("Range.collapsed: {e}"))?;

    // commonAncestorContainer.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "commonAncestorContainer",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let Some(ca) = common_ancestor(&host, data.start.0, data.end.0) else {
                return Ok(js_null(&ctx));
            };
            wrap_node(&ctx, &b, ca).map(Value::from)
        },
    )
    .map_err(|e| format!("Range.commonAncestorContainer: {e}"))?;

    // setStart / setEnd.
    for (name, is_start) in [("setStart", true), ("setEnd", false)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Object<'js>>,
                  node: Value<'js>,
                  offset: Value<'js>|
                  -> rquickjs::Result<()> {
                let id = range_id_of_this(&ctx, &this)?;
                let key = node_arg_range(&ctx, &b, &node)?;
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                set_boundary(&host, &b, id, is_start, key, to_offset(&offset))
                    .map_err(|e| boundary_error(&ctx, e))?;
                Ok(())
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    // setStartBefore / setStartAfter / setEndBefore / setEndAfter.
    for (name, is_start, is_after) in [
        ("setStartBefore", true, false),
        ("setStartAfter", true, true),
        ("setEndBefore", false, false),
        ("setEndAfter", false, true),
    ] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Object<'js>>,
                  node: Value<'js>|
                  -> rquickjs::Result<()> {
                let id = range_id_of_this(&ctx, &this)?;
                let key = node_arg_range(&ctx, &b, &node)?;
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let t = host.borrow().node_type(key);
                if t == Some(10) {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidNodeTypeError",
                        "a doctype cannot be a range boundary",
                    ));
                }
                let Some(parent) = parent_of(&host, key) else {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidNodeTypeError",
                        "the node has no parent",
                    ));
                };
                let Some(idx) = child_index(&host, parent, key) else {
                    return Err(throw_type_error(
                        &ctx,
                        "the node is not among its parent's children",
                    ));
                };
                let offset = if is_after { idx + 1 } else { idx } as u32;
                set_boundary(&host, &b, id, is_start, parent, offset)
                    .map_err(|e| boundary_error(&ctx, e))?;
                Ok(())
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    // selectNode / selectNodeContents.
    for (name, contents) in [("selectNode", false), ("selectNodeContents", true)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  This(this): This<Object<'js>>,
                  node: Value<'js>|
                  -> rquickjs::Result<()> {
                let id = range_id_of_this(&ctx, &this)?;
                let key = node_arg_range(&ctx, &b, &node)?;
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                if host.borrow().node_type(key) == Some(10) {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidNodeTypeError",
                        "a doctype cannot be selected",
                    ));
                }
                let (start, end) = if contents {
                    let len = node_length(&host, key).unwrap_or(0) as u32;
                    ((key, 0), (key, len))
                } else {
                    let Some(parent) = parent_of(&host, key) else {
                        return Err(throw_dom(
                            &ctx,
                            "InvalidNodeTypeError",
                            "the node has no parent",
                        ));
                    };
                    let Some(idx) = child_index(&host, parent, key) else {
                        return Err(throw_type_error(
                            &ctx,
                            "the node is not among its parent's children",
                        ));
                    };
                    ((parent, idx as u32), (parent, (idx + 1) as u32))
                };
                set_range_data(&b, id, RangeData { start, end });
                Ok(())
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    // collapse(toStart?).
    let b = Rc::clone(bindings);
    let collapse = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              to_start: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(mut data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            if to_start
                .0
                .as_ref()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                data.end = data.start;
            } else {
                data.start = data.end;
            }
            set_range_data(&b, id, data);
            Ok(())
        },
    )
    .map_err(|e| format!("Range.collapse: {e}"))?;
    def_method(ctx, proto, "collapse", collapse)?;

    // cloneRange().
    let b = Rc::clone(bindings);
    let clone_range = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let mut s = b.borrow_mut();
            let new_id = s.next_range_id;
            s.next_range_id += 1;
            s.ranges.insert(new_id, data);
            drop(s);
            range_object(&ctx, new_id).map(Value::from)
        },
    )
    .map_err(|e| format!("Range.cloneRange: {e}"))?;
    def_method(ctx, proto, "cloneRange", clone_range)?;

    // toString().
    let b = Rc::clone(bindings);
    let to_string = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(range_text(&host, data.start, data.end))
        },
    )
    .map_err(|e| format!("Range.toString: {e}"))?;
    def_method(ctx, proto, "toString", to_string)?;

    // cloneContents() / extractContents() / deleteContents().
    for (name, mode) in [
        ("cloneContents", 0u8),
        ("extractContents", 1u8),
        ("deleteContents", 2u8),
    ] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let id = range_id_of_this(&ctx, &this)?;
                let Some(data) = range_data(&b, id) else {
                    return Err(throw_type_error(&ctx, "the range is no longer valid"));
                };
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                if mode == 2 {
                    delete_contents(&host, data.start, data.end)
                        .map_err(|e| throw_type_error(&ctx, &e))?;
                    set_range_data(
                        &b,
                        id,
                        RangeData {
                            start: data.start,
                            end: data.start,
                        },
                    );
                    return Ok(js_null(&ctx));
                }
                let frag = clone_contents(&host, data.start, data.end)
                    .map_err(|e| throw_type_error(&ctx, &e))?;
                if mode == 1 {
                    delete_contents(&host, data.start, data.end)
                        .map_err(|e| throw_type_error(&ctx, &e))?;
                    set_range_data(
                        &b,
                        id,
                        RangeData {
                            start: data.start,
                            end: data.start,
                        },
                    );
                }
                wrap_node(&ctx, &b, frag).map(Value::from)
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    // insertNode(node).
    let b = Rc::clone(bindings);
    let insert_node = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>|
              -> rquickjs::Result<()> {
            let id = range_id_of_this(&ctx, &this)?;
            let key = node_arg_range(&ctx, &b, &node)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if host.borrow().node_type(key) == Some(9)
                || ancestor_chain(&host, data.start.0).contains(&key)
            {
                return Err(throw_dom(
                    &ctx,
                    "HierarchyRequestError",
                    "the node cannot be inserted at the range start",
                ));
            }
            insert_node_at(&host, data.start, key).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(())
        },
    )
    .map_err(|e| format!("Range.insertNode: {e}"))?;
    def_method(ctx, proto, "insertNode", insert_node)?;

    // createContextualFragment(html) (record 180): parse in
    // the range start's context; fragment scripts are NOT
    // already-started (host resets the flag), so they execute
    // on insertion, CSP-gated with inserter trust — unlike
    // innerHTML scripts. Fallback for hosts without the op:
    // scratch-element innerHTML (scripts inert there).
    let b = Rc::clone(bindings);
    let create_contextual = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>, html: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let html = html
                .as_string()
                .map(|s| s.to_string().unwrap_or_default())
                .unwrap_or_default();
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let parsed = host.borrow_mut().parse_contextual_fragment(data.start.0, &html);
            if let Some(frag) = parsed {
                return wrap_node(&ctx, &b, frag).map(Value::from);
            }
            let scratch = host
                .borrow_mut()
                .create_element("div")
                .ok_or_else(|| throw_type_error(&ctx, "cannot create fragment"))?;
            host.borrow_mut().set_inner_html(scratch, &html);
            let frag = host
                .borrow_mut()
                .create_document_fragment()
                .ok_or_else(|| throw_type_error(&ctx, "cannot create fragment"))?;
            let kids = host.borrow().children(scratch);
            for kid in kids {
                let _ = host.borrow_mut().append_child(frag, kid);
            }
            wrap_node(&ctx, &b, frag).map(Value::from)
        },
    )
    .map_err(|e| format!("Range.createContextualFragment: {e}"))?;
    def_method(ctx, proto, "createContextualFragment", create_contextual)?;

    // surroundContents(newNode).
    let b = Rc::clone(bindings);
    let surround = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>|
              -> rquickjs::Result<()> {
            let id = range_id_of_this(&ctx, &this)?;
            let key = node_arg_range(&ctx, &b, &node)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if host.borrow().node_type(key) != Some(1) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidNodeTypeError",
                    "surroundContents needs an element",
                ));
            }
            if partially_selected_non_text(&host, data.start, data.end).is_some() {
                return Err(throw_dom(
                    &ctx,
                    "BadBoundaryPointsError",
                    "the range partially selects a non-text node",
                ));
            }
            let frag = clone_contents(&host, data.start, data.end)
                .map_err(|e| throw_type_error(&ctx, &e))?;
            delete_contents(&host, data.start, data.end).map_err(|e| throw_type_error(&ctx, &e))?;
            set_range_data(
                &b,
                id,
                RangeData {
                    start: data.start,
                    end: data.start,
                },
            );
            insert_node_at(&host, data.start, key).map_err(|e| throw_type_error(&ctx, &e))?;
            for kid in children_of(&host, frag) {
                host.borrow_mut()
                    .append_child(key, kid)
                    .map_err(|e| throw_host_error(&ctx, e))?;
            }
            let Some(parent) = parent_of(&host, key) else {
                return Err(throw_dom(
                    &ctx,
                    "InvalidNodeTypeError",
                    "the node has no parent",
                ));
            };
            let Some(idx) = child_index(&host, parent, key) else {
                return Err(throw_type_error(
                    &ctx,
                    "the node is not among its parent's children",
                ));
            };
            set_range_data(
                &b,
                id,
                RangeData {
                    start: (parent, idx as u32),
                    end: (parent, (idx + 1) as u32),
                },
            );
            Ok(())
        },
    )
    .map_err(|e| format!("Range.surroundContents: {e}"))?;
    def_method(ctx, proto, "surroundContents", surround)?;

    // compareBoundaryPoints(how, sourceRange).
    let b = Rc::clone(bindings);
    let compare = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              how: Value<'js>,
              other: Value<'js>|
              -> rquickjs::Result<i32> {
            let id = range_id_of_this(&ctx, &this)?;
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let Some(other_id) = range_id_of(&ctx, &other) else {
                return Err(throw_type_error(&ctx, "argument is not a Range"));
            };
            let Some(other_data) = range_data(&b, other_id) else {
                return Err(throw_type_error(&ctx, "the other range is no longer valid"));
            };
            let how = to_offset(&how);
            if how > 3 {
                return Err(throw_dom(
                    &ctx,
                    "NotSupportedError",
                    "compareBoundaryPoints: invalid comparison type",
                ));
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let (a, c) = match how {
                0 => (data.start, other_data.start),
                1 => (data.start, other_data.end),
                2 => (data.end, other_data.end),
                _ => (data.end, other_data.start),
            };
            match compare_boundaries(&host, a, c) {
                Some(Ordering::Less) => Ok(-1),
                Some(Ordering::Equal) => Ok(0),
                Some(Ordering::Greater) => Ok(1),
                None => Err(throw_dom(
                    &ctx,
                    "InvalidStateError",
                    "the ranges are in different trees",
                )),
            }
        },
    )
    .map_err(|e| format!("Range.compareBoundaryPoints: {e}"))?;
    def_method(ctx, proto, "compareBoundaryPoints", compare)?;

    // getClientRects() / getBoundingClientRect(): border boxes of
    // the nodes in the range, via the record-102 geometry path.
    // (Line-box rects are not available from the layout actor yet;
    // see the module docs.)
    for (name, want_list) in [("getClientRects", true), ("getBoundingClientRect", false)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let id = range_id_of_this(&ctx, &this)?;
                let Some(data) = range_data(&b, id) else {
                    return Err(throw_type_error(&ctx, "the range is no longer valid"));
                };
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                let mut rects: Vec<(f64, f64, f64, f64)> = Vec::new();
                let push_rect =
                    |host: &Rc<RefCell<Box<dyn DomHost>>>,
                     key: DomKey,
                     rects: &mut Vec<(f64, f64, f64, f64)>| {
                        if let Some(g) = host.borrow_mut().geometry(key) {
                            let r = (g.x, g.y, g.width, g.height);
                            if !rects.contains(&r) {
                                rects.push(r);
                            }
                        }
                    };
                for (t, _, _) in text_nodes_in_range(&host, data.start, data.end) {
                    push_rect(&host, t, &mut rects);
                }
                if let Some(ca) = common_ancestor(&host, data.start.0, data.end.0) {
                    let mut stack = vec![ca];
                    while let Some(k) = stack.pop() {
                        let len = node_length(&host, k).unwrap_or(0) as u32;
                        let inside = compare_boundaries(&host, (k, 0), data.start)
                            != Some(Ordering::Less)
                            && compare_boundaries(&host, (k, len), data.end)
                                != Some(Ordering::Greater);
                        if inside && node_type_of(&host, k) == Some(1) {
                            push_rect(&host, k, &mut rects);
                        }
                        for c in children_of(&host, k) {
                            stack.push(c);
                        }
                    }
                }
                let make_rect =
                    |ctx: &Ctx<'js>, r: (f64, f64, f64, f64)| -> rquickjs::Result<Object<'js>> {
                        let out = Object::new(ctx.clone())?;
                        out.set("x", r.0)?;
                        out.set("y", r.1)?;
                        out.set("width", r.2)?;
                        out.set("height", r.3)?;
                        out.set("top", r.1)?;
                        out.set("left", r.0)?;
                        out.set("right", r.0 + r.2)?;
                        out.set("bottom", r.1 + r.3)?;
                        Ok(out)
                    };
                if want_list {
                    let arr = Array::new(ctx.clone())?;
                    for (i, r) in rects.iter().enumerate() {
                        arr.set(i, Value::from(make_rect(&ctx, *r)?))?;
                    }
                    Ok(Value::from(arr))
                } else {
                    let (x, y, w, h) = rects.iter().fold(
                        (f64::INFINITY, f64::INFINITY, 0.0f64, 0.0f64),
                        |(x, y, r, b), &(rx, ry, rw, rh)| {
                            (x.min(rx), y.min(ry), r.max(rx + rw), b.max(ry + rh))
                        },
                    );
                    let r = if rects.is_empty() {
                        (0.0, 0.0, 0.0, 0.0)
                    } else {
                        (x, y, w - x, h - y)
                    };
                    make_rect(&ctx, r).map(Value::from)
                }
            },
        )
        .map_err(|e| format!("Range.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    Ok(())
}

// ---------------------------------------------------------------- Selection

/// The singleton `Selection` wrapper, cached in the registry's
/// `selection` Map under key 0 so `getSelection()` is `===`
/// stable across calls.
pub fn get_selection_object<'js>(
    ctx: &Ctx<'js>,
    _bindings: &Rc<RefCell<BindingState>>,
) -> rquickjs::Result<Object<'js>> {
    let map = registry_map(ctx, "selection")?;
    if let Some(obj) = map_get(ctx, &map, 0)?.as_object() {
        return Ok(obj.clone());
    }
    let protos = registry_map(ctx, "prototypes")?;
    let proto: Object = protos.get("selection")?;
    let obj = Object::new_proto(ctx.clone(), Some(&proto))?;
    let sym = Symbol::new_global(ctx.clone(), SELECTION_SYMBOL)?;
    obj.set(sym.as_atom(), 0f64)?;
    map_set(ctx, &map, 0, Value::from(obj.clone()))?;
    Ok(obj)
}

/// The selection's ranges in order: the primary first, then
/// the extras from `addRange`.
fn selection_range_ids(bindings: &Rc<RefCell<BindingState>>) -> Vec<u64> {
    let s = bindings.borrow();
    let mut ids = Vec::new();
    if let Some(p) = s.selection.primary {
        ids.push(p);
    }
    ids.extend(s.selection.extra.iter().copied());
    ids
}

/// (Re)build the primary range from the anchor/focus: the
/// normalised (min, max) of the two boundaries. Creates the
/// primary range when there is none.
fn sync_primary(
    host: &Rc<RefCell<Box<dyn DomHost>>>,
    bindings: &Rc<RefCell<BindingState>>,
    anchor: Boundary,
    focus: Boundary,
) {
    let (start, end) = match compare_boundaries(host, anchor, focus) {
        Some(Ordering::Greater) => (focus, anchor),
        _ => (anchor, focus),
    };
    let mut s = bindings.borrow_mut();
    match s.selection.primary {
        Some(id) => {
            s.ranges.insert(id, RangeData { start, end });
        }
        None => {
            let id = s.next_range_id;
            s.next_range_id += 1;
            s.ranges.insert(id, RangeData { start, end });
            s.selection.primary = Some(id);
        }
    }
}

/// Recompute anchor/focus from the current primary range (or
/// clear them when there is no range).
fn sync_anchor_focus_from_primary(bindings: &Rc<RefCell<BindingState>>) {
    let (anchor, focus) = {
        let s = bindings.borrow();
        match s
            .selection
            .primary
            .and_then(|id| s.ranges.get(&id).copied())
        {
            Some(data) => (Some(data.start), Some(data.end)),
            None => (None, None),
        }
    };
    let mut s = bindings.borrow_mut();
    s.selection.anchor = anchor;
    s.selection.focus = focus;
}

/// Set the document selection from a drag's anchor/focus
/// boundaries (Record 109 resume): the Rust-side half of the
/// drag-select → Selection wiring. The points were resolved to
/// boundaries by the layout actor
/// (`LayoutTree::selection_boundaries`, reached through
/// `DomHost::selection_boundaries`); this validates them
/// against the live DOM — a boundary whose node was removed
/// since layout is rejected — and installs them exactly like
/// `Selection.setBaseAndExtent` does (anchor/focus kept as
/// given, primary range normalised, extras cleared). Returns
/// false when a boundary is invalid or there is no host, in
/// which case the selection is left untouched.
pub fn set_selection_from_boundaries(
    bindings: &Rc<RefCell<BindingState>>,
    anchor: Boundary,
    focus: Boundary,
) -> bool {
    let Ok(host) = host_of(bindings) else {
        return false;
    };
    if validate_boundary(&host, anchor.0, anchor.1).is_err()
        || validate_boundary(&host, focus.0, focus.1).is_err()
    {
        return false;
    }
    {
        let mut s = bindings.borrow_mut();
        s.selection.anchor = Some(anchor);
        s.selection.focus = Some(focus);
        s.selection.extra.clear();
    }
    sync_primary(&host, bindings, anchor, focus);
    true
}

/// Clear the document selection (Record 109 resume): a plain
/// click, or a press on empty page, drops the drag selection —
/// the paint selection and the JS selection clear together.
pub fn clear_selection(bindings: &Rc<RefCell<BindingState>>) {
    let mut s = bindings.borrow_mut();
    s.selection.primary = None;
    s.selection.extra.clear();
    s.selection.anchor = None;
    s.selection.focus = None;
}

/// Install the `Selection.prototype` methods (DOM §4.3).
pub fn install_selection_methods<'js>(
    ctx: &Ctx<'js>,
    bindings: &Rc<RefCell<BindingState>>,
    proto: &Object<'js>,
) -> Result<(), String> {
    // anchorNode / anchorOffset / focusNode / focusOffset.
    for (name, is_anchor, is_node) in [
        ("anchorNode", true, true),
        ("anchorOffset", true, false),
        ("focusNode", false, true),
        ("focusOffset", false, false),
    ] {
        let b = Rc::clone(bindings);
        def_getter(
            ctx,
            proto,
            name,
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<Value<'js>> {
                let _ = this;
                let s = b.borrow();
                let boundary = if is_anchor {
                    s.selection.anchor
                } else {
                    s.selection.focus
                };
                let Some((key, offset)) = boundary else {
                    return Ok(js_null(&ctx));
                };
                if is_node {
                    drop(s);
                    let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                    if !host.borrow().validate(key) {
                        return Err(throw_type_error(
                            &ctx,
                            "the boundary node is no longer in the document",
                        ));
                    }
                    wrap_node(&ctx, &b, key).map(Value::from)
                } else {
                    Ok(js(&ctx, offset))
                }
            },
        )
        .map_err(|e| format!("Selection.{name}: {e}"))?;
    }

    // isCollapsed.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "isCollapsed",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<bool> {
            let _ = (ctx, this);
            let s = b.borrow();
            Ok(match (s.selection.anchor, s.selection.focus) {
                (Some(a), Some(f)) => a == f,
                _ => true,
            })
        },
    )
    .map_err(|e| format!("Selection.isCollapsed: {e}"))?;

    // rangeCount.
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "rangeCount",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<u32> {
            let _ = (ctx, this);
            Ok(selection_range_ids(&b).len() as u32)
        },
    )
    .map_err(|e| format!("Selection.rangeCount: {e}"))?;

    // type: "None" | "Caret" | "Range".
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "type",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
            let _ = (ctx, this);
            let s = b.borrow();
            Ok(match (s.selection.anchor, s.selection.focus) {
                (None, _) | (_, None) => "None".to_string(),
                (Some(a), Some(f)) if a == f => "Caret".to_string(),
                _ => "Range".to_string(),
            })
        },
    )
    .map_err(|e| format!("Selection.type: {e}"))?;

    // direction: "forward" | "backward" | "directionless".
    let b = Rc::clone(bindings);
    def_getter(
        ctx,
        proto,
        "direction",
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
            let _ = this;
            let (anchor, focus) = {
                let s = b.borrow();
                (s.selection.anchor, s.selection.focus)
            };
            let Some((a, f)) = anchor.zip(focus) else {
                return Ok("directionless".to_string());
            };
            if a == f {
                return Ok("directionless".to_string());
            }
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            Ok(match compare_boundaries(&host, a, f) {
                Some(Ordering::Greater) => "backward".to_string(),
                _ => "forward".to_string(),
            })
        },
    )
    .map_err(|e| format!("Selection.direction: {e}"))?;

    // getRangeAt(index).
    let b = Rc::clone(bindings);
    let get_range_at = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              index: Value<'js>|
              -> rquickjs::Result<Value<'js>> {
            let _ = this;
            let ids = selection_range_ids(&b);
            let i = index.as_number().unwrap_or(0.0) as i64;
            if i < 0 || (i as usize) >= ids.len() {
                return Err(throw_dom(
                    &ctx,
                    "IndexSizeError",
                    "getRangeAt: index out of range",
                ));
            }
            range_object(&ctx, ids[i as usize]).map(Value::from)
        },
    )
    .map_err(|e| format!("Selection.getRangeAt: {e}"))?;
    def_method(ctx, proto, "getRangeAt", get_range_at)?;

    // addRange(range).
    let b = Rc::clone(bindings);
    let add_range = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              range: Value<'js>|
              -> rquickjs::Result<()> {
            let _ = this;
            let Some(id) = range_id_of(&ctx, &range) else {
                return Err(throw_type_error(&ctx, "argument is not a Range"));
            };
            let Some(data) = range_data(&b, id) else {
                return Err(throw_type_error(&ctx, "the range is no longer valid"));
            };
            let mut s = b.borrow_mut();
            if s.selection.primary.is_none() {
                s.selection.anchor = Some(data.start);
                s.selection.focus = Some(data.end);
                s.selection.primary = Some(id);
            } else if s.selection.primary != Some(id) && !s.selection.extra.contains(&id) {
                s.selection.extra.push(id);
            }
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.addRange: {e}"))?;
    def_method(ctx, proto, "addRange", add_range)?;

    // removeRange(range).
    let b = Rc::clone(bindings);
    let remove_range = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              range: Value<'js>|
              -> rquickjs::Result<()> {
            let _ = this;
            let Some(id) = range_id_of(&ctx, &range) else {
                return Err(throw_type_error(&ctx, "argument is not a Range"));
            };
            let mut s = b.borrow_mut();
            if s.selection.primary == Some(id) {
                s.selection.primary = if s.selection.extra.is_empty() {
                    None
                } else {
                    Some(s.selection.extra.remove(0))
                };
            } else {
                s.selection.extra.retain(|x| *x != id);
            }
            drop(s);
            sync_anchor_focus_from_primary(&b);
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.removeRange: {e}"))?;
    def_method(ctx, proto, "removeRange", remove_range)?;

    // removeAllRanges().
    let b = Rc::clone(bindings);
    let remove_all = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let _ = (ctx, this);
            let mut s = b.borrow_mut();
            s.selection.primary = None;
            s.selection.extra.clear();
            s.selection.anchor = None;
            s.selection.focus = None;
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.removeAllRanges: {e}"))?;
    def_method(ctx, proto, "removeAllRanges", remove_all)?;

    // collapse(node, offset?).
    let b = Rc::clone(bindings);
    let collapse = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>,
              offset: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let _ = this;
            let key = node_arg_range(&ctx, &b, &node)?;
            let off = offset.0.as_ref().map(|v| to_offset(v)).unwrap_or(0);
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            validate_boundary(&host, key, off).map_err(|e| boundary_error(&ctx, e))?;
            let boundary = (key, off);
            {
                let mut s = b.borrow_mut();
                s.selection.anchor = Some(boundary);
                s.selection.focus = Some(boundary);
                s.selection.extra.clear();
            }
            sync_primary(&host, &b, boundary, boundary);
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.collapse: {e}"))?;
    def_method(ctx, proto, "collapse", collapse)?;

    // collapseToStart() / collapseToEnd().
    for (name, to_start) in [("collapseToStart", true), ("collapseToEnd", false)] {
        let b = Rc::clone(bindings);
        let f = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
                let _ = this;
                let Some(id) = selection_range_ids(&b).first().copied() else {
                    return Err(throw_dom(
                        &ctx,
                        "InvalidStateError",
                        "the selection has no ranges",
                    ));
                };
                let Some(data) = range_data(&b, id) else {
                    return Err(throw_type_error(&ctx, "the range is no longer valid"));
                };
                let boundary = if to_start { data.start } else { data.end };
                {
                    let mut s = b.borrow_mut();
                    s.selection.anchor = Some(boundary);
                    s.selection.focus = Some(boundary);
                    s.selection.extra.clear();
                }
                let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
                sync_primary(&host, &b, boundary, boundary);
                Ok(())
            },
        )
        .map_err(|e| format!("Selection.{name}: {e}"))?;
        def_method(ctx, proto, name, f)?;
    }

    // extend(node, offset?).
    let b = Rc::clone(bindings);
    let extend = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>,
              offset: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let _ = this;
            if selection_range_ids(&b).is_empty() {
                return Ok(());
            }
            let key = node_arg_range(&ctx, &b, &node)?;
            let off = offset.0.as_ref().map(|v| to_offset(v)).unwrap_or(0);
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            validate_boundary(&host, key, off).map_err(|e| boundary_error(&ctx, e))?;
            let anchor = {
                let mut s = b.borrow_mut();
                s.selection.focus = Some((key, off));
                s.selection.anchor
            };
            if let Some(a) = anchor {
                sync_primary(&host, &b, a, (key, off));
            }
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.extend: {e}"))?;
    def_method(ctx, proto, "extend", extend)?;

    // selectAllChildren(node).
    let b = Rc::clone(bindings);
    let select_all = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>|
              -> rquickjs::Result<()> {
            let _ = this;
            let key = node_arg_range(&ctx, &b, &node)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            if host.borrow().node_type(key) == Some(10) {
                return Err(throw_dom(
                    &ctx,
                    "InvalidNodeTypeError",
                    "a doctype cannot be selected",
                ));
            }
            let len = node_length(&host, key).unwrap_or(0) as u32;
            let (start, end) = ((key, 0), (key, len));
            {
                let mut s = b.borrow_mut();
                s.selection.anchor = Some(start);
                s.selection.focus = Some(end);
                s.selection.extra.clear();
            }
            sync_primary(&host, &b, start, end);
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.selectAllChildren: {e}"))?;
    def_method(ctx, proto, "selectAllChildren", select_all)?;

    // setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset).
    let b = Rc::clone(bindings);
    let set_base = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              anchor_node: Value<'js>,
              anchor_offset: Value<'js>,
              focus_node: Value<'js>,
              focus_offset: Value<'js>|
              -> rquickjs::Result<()> {
            let _ = this;
            let anchor_key = node_arg_range(&ctx, &b, &anchor_node)?;
            let focus_key = node_arg_range(&ctx, &b, &focus_node)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let anchor = (anchor_key, to_offset(&anchor_offset));
            let focus = (focus_key, to_offset(&focus_offset));
            validate_boundary(&host, anchor.0, anchor.1).map_err(|e| boundary_error(&ctx, e))?;
            validate_boundary(&host, focus.0, focus.1).map_err(|e| boundary_error(&ctx, e))?;
            {
                let mut s = b.borrow_mut();
                s.selection.anchor = Some(anchor);
                s.selection.focus = Some(focus);
                s.selection.extra.clear();
            }
            sync_primary(&host, &b, anchor, focus);
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.setBaseAndExtent: {e}"))?;
    def_method(ctx, proto, "setBaseAndExtent", set_base)?;

    // deleteFromDocument().
    let b = Rc::clone(bindings);
    let delete_from_doc = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<()> {
            let _ = this;
            let ids = selection_range_ids(&b);
            let Some(first) = ids.first().copied().and_then(|id| range_data(&b, id)) else {
                return Ok(());
            };
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            for id in &ids {
                if let Some(data) = range_data(&b, *id) {
                    delete_contents(&host, data.start, data.end)
                        .map_err(|e| throw_type_error(&ctx, &e))?;
                }
            }
            let boundary = first.start;
            {
                let mut s = b.borrow_mut();
                s.selection.anchor = Some(boundary);
                s.selection.focus = Some(boundary);
                s.selection.extra.clear();
            }
            sync_primary(&host, &b, boundary, boundary);
            Ok(())
        },
    )
    .map_err(|e| format!("Selection.deleteFromDocument: {e}"))?;
    def_method(ctx, proto, "deleteFromDocument", delete_from_doc)?;

    // toString().
    let b = Rc::clone(bindings);
    let to_string = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, This(this): This<Object<'js>>| -> rquickjs::Result<String> {
            let _ = this;
            let ids = selection_range_ids(&b);
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let mut out = String::new();
            for id in ids {
                if let Some(data) = range_data(&b, id) {
                    out.push_str(&range_text(&host, data.start, data.end));
                }
            }
            Ok(out)
        },
    )
    .map_err(|e| format!("Selection.toString: {e}"))?;
    def_method(ctx, proto, "toString", to_string)?;

    // containsNode(node, allowPartial?).
    let b = Rc::clone(bindings);
    let contains_node = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              This(this): This<Object<'js>>,
              node: Value<'js>,
              allow_partial: Opt<Value<'js>>|
              -> rquickjs::Result<bool> {
            let _ = this;
            let key = node_arg_range(&ctx, &b, &node)?;
            let partial = allow_partial
                .0
                .as_ref()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let len = node_length(&host, key).unwrap_or(0) as u32;
            for id in selection_range_ids(&b) {
                let Some(data) = range_data(&b, id) else {
                    continue;
                };
                let (ns, ne) = ((key, 0), (key, len));
                let overlaps = compare_boundaries(&host, ns, data.end) == Some(Ordering::Less)
                    && compare_boundaries(&host, ne, data.start) == Some(Ordering::Greater);
                if !overlaps {
                    continue;
                }
                if partial {
                    return Ok(true);
                }
                let fully = compare_boundaries(&host, ns, data.start) != Some(Ordering::Less)
                    && compare_boundaries(&host, ne, data.end) != Some(Ordering::Greater);
                if fully {
                    return Ok(true);
                }
            }
            Ok(false)
        },
    )
    .map_err(|e| format!("Selection.containsNode: {e}"))?;
    def_method(ctx, proto, "containsNode", contains_node)?;

    Ok(())
}

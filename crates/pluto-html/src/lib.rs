//! Parsing & DOM (layer 3): WHATWG HTML tree construction over a
//! slotmap arena DOM.
//!
//! # Pluto's own parser — no Servo-origin parser code
//!
//! The tree-construction machine itself — insertion modes, open-element
//! stack, active formatting elements, adoption agency, foster
//! parenting, implied end tags, quirks flag, raw-text/RCDATA handling —
//! is Pluto's own code in [`builder`], driven by Pluto's own
//! tokenizer in [`tokenizer`]. The DOM is the slotmap [`Dom`]; the
//! builder drives it directly through its mutators. The streaming
//! driver lives in [`streaming`] (feed / pause-at-script /
//! encoding-restart) and the preload scanner in [`scanner`].
//!
//! The DOM lives in a slotmap arena. Nodes are addressed by [`NodeId`]
//! handles, never `Rc<RefCell<T>>`, so there are no reference cycles and
//! the JS layer can hold a `NodeId` across a re-layout without keeping
//! the node itself alive. `Dom` is `Send + Sync` (there is a
//! compile-time assertion for this in `pluto-layout`'s tests — do not
//! break it: no `Rc`/`RefCell` in `Dom`, no `!Send` fields).
//!
//! # Parser privilege
//!
//! Parsing never fires mutation observers. The public mutators below
//! record a [`MutationRecord`] and mark Double Dirty Bit flags —
//! except while a parse is in progress, when the builder suppresses
//! recording (see [`Dom::set_suppress_records`]). The tree surgery is
//! the same single code path either way; only the recording wrapper is
//! skipped, per spec ("DOM mutation events must not fire for changes
//! caused by the UA parsing the document").
//!
//! # Entities
//!
//! Named character references come from the vendored WHATWG
//! `entities.json` (see `crates/pluto-html/entities.json`), generated
//! into a table at build time by `build.rs` ([`entities`]). No count
//! is asserted — published sources disagree on the total. Numeric
//! references map surrogates, `0x00`, and values `> U+10FFFF` to
//! U+FFFD (with the spec's C1 replacements for `0x80..=0x9F`).

//! # Script execution seams (Stage 7)
//!
//! The parser never executes JavaScript, but it owns the state
//! the event loop drives — see [`scripts`]:
//!
//! * [`scripts::classify_script`] routes every `<script>` to
//!   parser-blocking, defer, async, or module;
//! * [`scripts::ScriptQueues`] holds the defer queue (document
//!   order, drained after the parse, before `DOMContentLoaded`)
//!   and the async queue (arrival order), with module-URL dedup;
//! * [`scripts::StylesheetGate`] is the pending-stylesheet gate
//!   a parser-blocking script waits on — fed by the browser via
//!   [`Parser::note_stylesheet_loaded`] /
//!   [`Parser::note_stylesheet_failed`];
//! * [`scripts::DocumentWriter`] is the `document.write` /
//!   `open` / `close` state machine; the parser performs the
//!   character insertion through [`Parser::document_write`].
//!
//! The streaming [`Parser`] is the live seam: `feed` pauses at
//! parser-blocking scripts (`DomEvent::ScriptPaused`), queues
//! defer/async/module scripts, and tracks the stylesheet gate;
//! [`Parser::finish`] returns the queues in [`ParsedStream`].
//! Fragment parses ([`parse_fragment`]) create inert scripts —
//! they exist in the fragment DOM but must never execute
//! (`ParseOutput::scripts_inert`).

pub mod builder;
pub mod entities;
pub mod observers;
pub mod scanner;
pub mod serialize;
pub use serialize::serialize_document;
pub mod scripts;
pub mod streaming;
pub mod tokenizer;

use std::collections::{HashMap, HashSet};

use builder::ParseOutput;
use slotmap::{SlotMap, new_key_type};

pub use builder::{
    DomEvent, NS_HTML, NS_MATHML, NS_SVG, NS_XLINK, NS_XML, NS_XMLNS, QName, SinkStats,
};
pub use observers::{
    MutationObserverOptions, MutationObserverRegistry, ObserverMutationRecord, ObserverRecordKind,
};
pub use scanner::{
    ConnectionHint, Destination, DiscoveredResource, HintKind, PictureSource, Priority,
    SrcsetCandidate, SrcsetDescriptor, effective_base_url, eval_sizes, media_matches, media_matches_with_dpr, parse_srcset,
    resolve_url, scan, scan_hints, scan_with_viewport, select_img_url, select_img_url_from_dom,
    select_srcset, source_type_supported,
};
pub use scripts::{
    AsyncQueue, CloseOutcome, DeferQueue, DocumentWriter, DynamicMarkupError, OpenOutcome,
    QueuedScript, ScriptKind, ScriptQueues, StylesheetGate, WriteOutcome, classify_script,
};
pub use streaming::{Parser, ParsedStream, ReferrerPolicy, ScriptPaused};

new_key_type! {
    /// Handle to a node in the [`Dom`] arena.
    pub struct NodeId;
}

/// Quirks mode of a document, decided by the DOCTYPE (or its absence)
/// during tree construction. Constrains selector matching (class/id
/// matching is ASCII-case-insensitive in quirks mode) and CSS box
/// behaviour later; almost nothing reads it yet in M2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuirksMode {
    /// Conforming DOCTYPE.
    #[default]
    NoQuirks,
    /// No DOCTYPE, or a non-conforming one.
    Quirks,
    /// Transitional DOCTYPEs (e.g. HTML 4.01 Transitional).
    LimitedQuirks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    /// A `<template>` element's `content` fragment (WHATWG HTML
    /// §4.12.3): the template's children live here, NOT under the
    /// `<template>` element in the main tree. It behaves like a
    /// `Document` for serialisation (children only, no wrapper)
    /// but reports DOM `nodeType` 11 and `#document-fragment`
    /// as its `nodeName`. Created by the tree builder
    /// (`builder::insert_template`) and by
    /// [`Dom::create_document_fragment`]; reached from the live
    /// `Dom` via [`Dom::template_content`].
    DocumentFragment,
    Element { tag: String },
    Text(String),
    Comment(String),
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

/// Double Dirty Bit flags on one node: `*_self` marks the node itself
/// dirty, `*_subtree` is the summary bit set on all ancestors of a
/// dirty node, so a traversal can skip entire clean subtrees. Style
/// and layout have separate pairs; the style/layout passes clear them
/// (see [`Dom::clear_dirty`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyFlags {
    pub style_self: bool,
    pub style_subtree: bool,
    pub layout_self: bool,
    pub layout_subtree: bool,
}

/// A node in the arena. Children are `NodeId`s; the parent link makes
/// upward walks (style matching, event bubbling) cheap. The node stays
/// small on purpose: auxiliary per-node data (computed style, selector
/// flags, …) belongs in a `SparseSecondaryMap` owned by the consumer,
/// not here.
///
/// `ns` is the element's namespace URI (Stage 15, M7 Phase 1, Rec 1):
/// `""` for the HTML namespace (the [`QName`] convention — HTML
/// elements carry an empty namespace), `"http://www.w3.org/2000/svg"`
/// for SVG, `"http://www.w3.org/1998/Math/MathML"` for MathML. The
/// parser sets it from tree construction (`builder::NS_SVG`, …);
/// `createElement` leaves it `""`, `createElementNS` sets it to the
/// namespace it was created with. Downstream (layout, paint, JS, the
/// preload scanner) must read this, never the tag spelling alone, to
/// tell `<svg><path>` from an unknown HTML `<path>`.
#[derive(Debug, Clone)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    /// Attributes in source order; duplicate names keep the first value
    /// (a *parse* rule — see [`Dom::set_attribute`], which replaces).
    pub attrs: Vec<(String, String)>,
    /// Namespace URI; `""` = HTML namespace.
    pub ns: String,
    pub dirty: DirtyFlags,
}

impl Node {
    /// Value of attribute `name`, or `None` if absent.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Element tag name, or `None` for document/text nodes.
    pub fn tag(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Element { tag } => Some(tag.as_str()),
            _ => None,
        }
    }

    /// Namespace URI of an element (`""` = HTML namespace), or
    /// `None` for document/text nodes.
    pub fn namespace(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Element { .. } => Some(self.ns.as_str()),
            _ => None,
        }
    }

    /// Text content, or `None` for document/element nodes.
    pub fn text(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Text(data) => Some(data.as_str()),
            _ => None,
        }
    }

    /// Comment text, or `None` for non-comment nodes.
    pub fn comment(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Comment(data) => Some(data.as_str()),
            _ => None,
        }
    }
}

/// What changed, for one mutation. Style invalidation needs the
/// *before* state (an element that no longer matches a rule after the
/// change may still have matched it before — invalidating on the
/// post-change match alone misses it), so attribute/structure changes
/// carry a snapshot of the affected node's old class/id/attributes.
#[derive(Debug, Clone)]
pub struct MutationRecord {
    pub node: NodeId,
    pub kind: MutationKind,
    pub before: Option<BeforeSnapshot>,
}

/// The pre-mutation state of the affected node.
#[derive(Debug, Clone, Default)]
pub struct BeforeSnapshot {
    pub class: Option<String>,
    pub id: Option<String>,
    pub attrs: Vec<(String, String)>,
}

impl BeforeSnapshot {
    fn capture(dom: &Dom, node: NodeId) -> BeforeSnapshot {
        match dom.get(node) {
            Some(n) => BeforeSnapshot {
                class: n.attr("class").map(|s| s.to_string()),
                id: n.attr("id").map(|s| s.to_string()),
                attrs: n.attrs.clone(),
            },
            None => BeforeSnapshot::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum MutationKind {
    ChildInserted { parent: NodeId },
    ChildRemoved { parent: NodeId },
    ChildReplaced { parent: NodeId },
    ChildrenReparented { from: NodeId, to: NodeId },
    AttributeChanged { name: String },
    AttributeRemoved { name: String },
    CharacterDataChanged,
}

/// The explicit dirty set (not just bits scanned by walking the
/// tree): the nodes with `style_self` / `layout_self` set. Keeping the
/// set alongside the bits is what lets a Spineless Traversal swap in
/// later without changing every call site.
#[derive(Debug, Clone, Default)]
pub struct DirtySet {
    pub style: HashSet<NodeId>,
    pub layout: HashSet<NodeId>,
}

impl DirtySet {
    pub fn is_empty(&self) -> bool {
        self.style.is_empty() && self.layout.is_empty()
    }

    pub fn clear(&mut self) {
        self.style.clear();
        self.layout.clear();
    }
}

/// Live state of one form control (Stage 13 Rec 1, M5 forms).
///
/// The DOM is the single source of truth for control state: the
/// parser seeds the *defaults* from attributes / RCDATA text /
/// the `selected` rule, typing and script mutate the *live*
/// value, and `reset()` restores the live value from the seeded
/// defaults (never by re-parsing). The dirty flags are the
/// value/attribute split: once the user (or script, via the
/// `.value` IDL setter) has typed a value, `setAttribute('value',
/// …)` changes only the default — the typed value survives.
/// `Dom` is `Send + Sync` (see the module docs): this struct
/// holds only plain owned data, so that invariant is untouched.
#[derive(Debug, Clone, Default)]
pub struct FormControlState {
    /// Live value (input / textarea / select's selected option).
    pub value: String,
    /// Value the control had at parse time (the `value` attribute,
    /// textarea RCDATA text, or the selected option's value).
    pub default_value: String,
    /// True once the live value was set by typing or the IDL
    /// `.value` setter — after that, attribute writes only move
    /// the default.
    pub value_dirty: bool,
    /// Live checkedness (checkbox / radio).
    pub checked: bool,
    /// Checkedness at parse time (presence of `checked`).
    pub default_checked: bool,
    /// True once checkedness was set by click or the IDL
    /// `.checked` setter.
    pub checked_dirty: bool,
    /// Index into the select's options in tree order, `-1` when
    /// the select has no options.
    pub selected_index: i64,
    /// Selected index at parse time (last `selected` wins, else
    /// the first option).
    pub default_selected_index: i64,
    /// Caret offset in chars within `value` (text controls).
    pub caret: usize,
    /// Selection range within `value`, `[selection_start,
    /// selection_end)`; collapsed at the caret when equal.
    pub selection_start: usize,
    pub selection_end: usize,
}

/// A selector's key (rightmost compound's most selective simple
/// selector) that [`Dom::seed_candidates`] can resolve from the
/// lookup indexes. Only id / class / type seed — attribute and
/// pseudo-class keys have no index and force a full walk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SeedKey {
    /// `#id`.
    Id(String),
    /// `.class`.
    Class(String),
    /// `tag`.
    Tag(String),
}

/// Shadow-root mode (record 160).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowMode {
    Open,
    Closed,
}

impl ShadowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ShadowMode::Open => "open",
            ShadowMode::Closed => "closed",
        }
    }
}

/// Slot assignment mode of a shadow root (record: Shadow DOM
/// completion). `Named` is the default `slot`-attribute matching;
/// `Manual` roots only project nodes handed to `slot.assign()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotAssignmentMode {
    #[default]
    Named,
    Manual,
}

impl SlotAssignmentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SlotAssignmentMode::Named => "named",
            SlotAssignmentMode::Manual => "manual",
        }
    }
}

/// The full `attachShadow` init (DOM `ShadowRootInit`), also the
/// declarative `shadowroot*` attribute set. Stored per root so
/// `delegatesFocus` / `clonable` / `serializable` /
/// `slotAssignment` read back truthfully instead of being
/// accepted-and-ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShadowRootOptions {
    pub mode: ShadowMode,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub slot_assignment: SlotAssignmentMode,
}

impl ShadowRootOptions {
    pub fn new(mode: ShadowMode) -> Self {
        Self {
            mode,
            delegates_focus: false,
            clonable: false,
            serializable: false,
            slot_assignment: SlotAssignmentMode::Named,
        }
    }
}

/// Why [`Dom::assign_slot`] refused: the slot is not in a
/// manual-assignment shadow tree (`NotSupportedError`), or a node
/// is not a child of the slot's host (`NotFoundError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignSlotError {
    NotSupported,
    NotFound,
}

/// Why [`Dom::attach_shadow`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachShadowError {
    AlreadyAttached,
    InvalidHost,
}

/// The arena-allocated DOM tree for one document.
#[derive(Debug, Clone, Default)]
pub struct Dom {
    arena: SlotMap<NodeId, Node>,
    root: Option<NodeId>,
    quirks_mode: QuirksMode,
    mutations: Vec<MutationRecord>,
    dirty: DirtySet,
    /// Mutation-observer registrations + queued records (Stage 8
    /// Rec 7). The JS half drains these; the `Dom` only matches
    /// mutations against registrations and queues records.
    observers: MutationObserverRegistry,
    /// Parser privilege: while true, mutators still maintain
    /// parent/child invariants but skip mutation records and dirty
    /// bits. Set by the builder for the duration of a parse and cleared
    /// when the builder finishes; JS-driven mutations always
    /// record. This flag is internal state, not a public toggle.
    suppress_records: bool,
    /// Live form-control state, keyed by node. Seeded lazily on
    /// first access from the node's attributes / children (Stage
    /// 13 Rec 1), so controls created by the parser, by
    /// `createElement`, or by cloning all share one seeding path.
    form_states: HashMap<NodeId, FormControlState>,
    /// `<template>` contents (WHATWG fix round 3): template
    /// element id → its `content` fragment node id. Populated by
    /// the tree builder at parse time (see
    /// [`builder::TreeBuilder::finish`]) and by the clone paths
    /// that copy a template, so `parse()` alone — no side map —
    /// exposes the contents. The fragment nodes themselves live
    /// in the arena, detached from the main tree (their parent
    /// is `None`), so layout/style walks from the document root
    /// never reach them: template contents are inert by
    /// construction.
    template_contents: HashMap<NodeId, NodeId>,
    /// Shadow roots (record 160): host element → shadow-root
    /// fragment, and the reverse map with the mode. Like template
    /// contents, a shadow root is a detached `DocumentFragment`
    /// in the same arena (parent `None`), so document walks,
    /// query indexes, and `childNodes` never leak into it; the
    /// composed-tree helpers below are the only paths across.
    shadow_roots: HashMap<NodeId, NodeId>,
    shadow_hosts: HashMap<NodeId, (NodeId, ShadowRootOptions)>,
    /// Manual slot assignments (slot -> assigned nodes, in
    /// `assign()` order); only for `slotAssignment: "manual"`
    /// roots. Stale entries (node no longer a host child) are
    /// filtered at read time.
    manual_assignments: HashMap<NodeId, Vec<NodeId>>,
    /// Hosts in attach order (deterministic iteration for style
    /// scopes and slotchange delivery).
    shadow_order: Vec<NodeId>,
    /// Last assigned-node list per `<slot>`; a change queues a
    /// `slotchange` event for the JS checkpoint.
    slot_signatures: HashMap<NodeId, Vec<NodeId>>,
    pending_slotchanges: Vec<NodeId>,
    /// Round 2 (record 87) lookup indexes: connected elements
    /// only (a detached node — `createElement` not yet appended,
    /// a removed subtree, template contents — is never indexed,
    /// per spec: `getElementById` / `querySelectorAll` search the
    /// document tree). Buckets are in *link* order, not document
    /// order — moves re-push at the end — so readers that need
    /// document order sort with [`Dom::sort_by_document_order`],
    /// unless [`Dom::index_order_dirty`] is false, in which case
    /// link order IS document order (see that field). Maintained
    /// in exactly two places: the link/detach core (subtree
    /// add/remove) and the id/class attribute mutators. `Dom` is
    /// `Send + Sync` (see the crate docs) — these are plain
    /// `HashMap`s, so that still holds.
    id_index: HashMap<String, Vec<NodeId>>,
    class_index: HashMap<String, Vec<NodeId>>,
    tag_index: HashMap<String, Vec<NodeId>>,
    /// Round 2 (record 87): false while every index bucket is in
    /// document order, so a single-bucket seed can skip the sort.
    /// Set (never cleared) by anything that can put a bucket out
    /// of document order: a move (detach of a connected node),
    /// an insert-before (`link_at` with a position), a JS-driven
    /// structural change (any append/insert/replace while the
    /// parser's record suppression is off), or an `id` / `class`
    /// change (the entry re-lands at the end of another bucket).
    /// Pure parsing keeps it false: appends land in document
    /// order (everything parsed so far precedes the insertion
    /// point), removals preserve order, and the moves the tree
    /// builder does (adoption agency, foster parenting) go through
    /// detach / insert-before, which set it.
    index_order_dirty: bool,
    /// Round 2 (record 87) revision: bumped by every public
    /// mutator that can change a query result (structure, any
    /// attribute, character data, quirks mode). Hosts cache
    /// `querySelector(All)` results against this revision
    /// ([`pluto_js::host::QueryCache`]) — any mutation invalidates
    /// the cache wholesale, cheap and airtight, with no
    /// per-selector dependency tracking. The cache lives in the
    /// host, not here: `Dom` must stay `Send + Sync` and `Clone`,
    /// and a cache would need interior mutability.
    revision: u64,
}

impl Dom {
    /// Create an empty document with a single `Document` root node.
    pub fn new() -> Self {
        let mut dom = Self::default();
        let root = dom.arena.insert(Node {
            kind: NodeKind::Document,
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        });
        dom.root = Some(root);
        dom
    }

    pub fn root(&self) -> Option<NodeId> {
        self.root
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.arena.get(id)
    }

    /// Every live node id in the arena, including detached nodes
    /// (a `new Image()` element, or a node removed from the tree
    /// but still wrapped in JS, has no parent and no path from
    /// the root — a tree walk never reaches it).
    pub fn all_node_ids(&self) -> Vec<NodeId> {
        self.arena.keys().collect()
    }

    /// Children of `id` in document order.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.arena
            .get(id)
            .map(|n| n.children.as_slice())
            .unwrap_or(&[])
    }

    /// Tag name of an element node, or `None`.
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.arena.get(id).and_then(Node::tag)
    }

    /// Namespace URI of an element node (`""` = HTML namespace),
    /// or `None` for non-elements. The parser fills this from tree
    /// construction; `createElement` leaves it `""`,
    /// `createElementNS` sets it (Stage 15, M7 Phase 1, Rec 1).
    pub fn namespace(&self, id: NodeId) -> Option<&str> {
        self.arena.get(id).and_then(Node::namespace)
    }

    /// True when `id` is an element in the SVG namespace.
    pub fn is_svg(&self, id: NodeId) -> bool {
        self.namespace(id)
            .is_some_and(|ns| ns == crate::builder::NS_SVG)
    }

    /// Text of a text node, or `None`.
    pub fn text(&self, id: NodeId) -> Option<&str> {
        self.arena.get(id).and_then(Node::text)
    }

    /// Attribute value on an element node, or `None`.
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.arena.get(id).and_then(|n| n.attr(name))
    }

    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        // Round 2 (record 87): quirks mode changes selector
        // case rules — invalidate cached queries.
        self.revision += 1;
        self.quirks_mode = mode;
    }

    /// The `content` fragment of a `<template>` element (WHATWG
    /// HTML §4.12.3), or `None` when `id` is not a template with
    /// contents. The fragment's children are the template's
    /// contents; the template element itself has none in the main
    /// tree.
    pub fn template_content(&self, template: NodeId) -> Option<NodeId> {
        self.template_contents.get(&template).copied()
    }

    /// Replace the whole `<template>`-contents map (the tree
    /// builder's path: it hands the map it built over at parse
    /// time, so `parse()` exposes contents without a side map).
    pub fn set_template_contents(&mut self, map: HashMap<NodeId, NodeId>) {
        self.template_contents = map;
    }

    /// Register one template's contents (the clone paths: a
    /// cloned template gets a cloned fragment).
    pub fn set_template_content(&mut self, template: NodeId, contents: NodeId) {
        self.template_contents.insert(template, contents);
    }

    // --- Shadow DOM (record 160) ---

    /// Attach a shadow root to `host`. Valid hosts per HTML:
    /// autonomous custom-element names (hyphenated) and the listed
    /// built-in elements. The root is a detached fragment; the
    /// host's light children stay where they are.
    pub fn attach_shadow(
        &mut self,
        host: NodeId,
        mode: ShadowMode,
    ) -> Result<NodeId, AttachShadowError> {
        self.attach_shadow_with_options(host, ShadowRootOptions::new(mode))
    }

    pub fn attach_shadow_with_options(
        &mut self,
        host: NodeId,
        options: ShadowRootOptions,
    ) -> Result<NodeId, AttachShadowError> {
        if self.shadow_roots.contains_key(&host) {
            return Err(AttachShadowError::AlreadyAttached);
        }
        let Some(tag) = self.tag(host) else {
            return Err(AttachShadowError::InvalidHost);
        };
        let valid = tag.contains('-')
            || matches!(
                tag,
                "article"
                    | "aside"
                    | "blockquote"
                    | "body"
                    | "div"
                    | "footer"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "header"
                    | "main"
                    | "nav"
                    | "p"
                    | "section"
                    | "span"
            );
        if !valid || self.namespace(host).is_some_and(|ns| !ns.is_empty()) {
            return Err(AttachShadowError::InvalidHost);
        }
        let root = self.create_document_fragment();
        self.shadow_roots.insert(host, root);
        self.shadow_hosts.insert(root, (host, options));
        self.shadow_order.push(host);
        self.revision += 1;
        self.mark_dirty(host);
        self.refresh_slotchanges();
        Ok(root)
    }

    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.shadow_roots.get(&host).copied()
    }

    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.shadow_hosts.get(&root).map(|(h, _)| *h)
    }

    pub fn shadow_mode(&self, root: NodeId) -> Option<ShadowMode> {
        self.shadow_hosts.get(&root).map(|(_, o)| o.mode)
    }

    /// The stored `ShadowRootInit` for shadow root `root`.
    pub fn shadow_options(&self, root: NodeId) -> Option<ShadowRootOptions> {
        self.shadow_hosts.get(&root).map(|(_, o)| *o)
    }

    pub fn is_shadow_root(&self, id: NodeId) -> bool {
        self.shadow_hosts.contains_key(&id)
    }

    pub fn has_shadow_roots(&self) -> bool {
        !self.shadow_roots.is_empty()
    }

    /// `(host, root, mode)` for every shadow root, attach order.
    pub fn shadow_roots(&self) -> Vec<(NodeId, NodeId, ShadowMode)> {
        self.shadow_order
            .iter()
            .filter_map(|&host| {
                let root = *self.shadow_roots.get(&host)?;
                let mode = self.shadow_hosts.get(&root)?.1.mode;
                Some((host, root, mode))
            })
            .collect()
    }

    /// The root of `id`'s own tree (document, shadow root, or a
    /// detached fragment/element) — parent pointers only.
    pub fn tree_root(&self, id: NodeId) -> NodeId {
        let mut cur = id;
        while let Some(parent) = self.get(cur).and_then(|n| n.parent) {
            cur = parent;
        }
        cur
    }

    /// The shadow root containing `id`, if its tree is a shadow
    /// tree.
    pub fn containing_shadow_root(&self, id: NodeId) -> Option<NodeId> {
        let root = self.tree_root(id);
        self.is_shadow_root(root).then_some(root)
    }

    /// Nodes assigned to `<slot>` `slot` (empty when `slot` is not
    /// a slot in a shadow tree, or when an earlier slot with the
    /// same name took the assignment). Light-DOM element/text
    /// children of the host whose `slot` attribute matches the
    /// slot's `name` (absent/empty name = the default slot).
    pub fn assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        if self.tag(slot) != Some("slot") {
            return Vec::new();
        }
        let Some(root) = self.containing_shadow_root(slot) else {
            return Vec::new();
        };
        let Some(host) = self.shadow_host(root) else {
            return Vec::new();
        };
        // Manual assignment: only what `slot.assign()` handed
        // this slot, still children of the host, in assign order.
        // The `slot`/`name` attributes play no part.
        if self
            .shadow_options(root)
            .is_some_and(|o| o.slot_assignment == SlotAssignmentMode::Manual)
        {
            return self
                .manual_assignments
                .get(&slot)
                .map(|nodes| {
                    nodes
                        .iter()
                        .copied()
                        .filter(|&n| {
                            self.get(n).and_then(|node| node.parent) == Some(host)
                                && (self.tag(n).is_some() || self.text(n).is_some())
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        let name = self.attr(slot, "name").unwrap_or("");
        // First slot in tree order with this name wins.
        let mut stack: Vec<NodeId> = self.children(root).to_vec();
        stack.reverse();
        let mut first: Option<NodeId> = None;
        while let Some(n) = stack.pop() {
            if self.tag(n) == Some("slot") && self.attr(n, "name").unwrap_or("") == name {
                first = Some(n);
                break;
            }
            let mut kids = self.children(n).to_vec();
            kids.reverse();
            stack.extend(kids);
        }
        if first != Some(slot) {
            return Vec::new();
        }
        self.children(host)
            .iter()
            .copied()
            .filter(|&child| {
                let is_text = self.text(child).is_some();
                let is_element = self.tag(child).is_some();
                if !is_text && !is_element {
                    return false;
                }
                let wanted = if is_element {
                    self.attr(child, "slot").unwrap_or("")
                } else {
                    ""
                };
                wanted == name
            })
            .collect()
    }

    /// `assignedNodes({flatten})`: assigned nodes, or fallback
    /// children when none; with `flatten`, slot elements in the
    /// result are replaced by their own flattened assigned nodes.
    pub fn assigned_nodes_flattened(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        // Record 179: a slot assigned (transitively) to itself
        // through nested shadow hosts must not recurse forever.
        fn inner(
            dom: &Dom,
            slot: NodeId,
            flatten: bool,
            seen: &mut Vec<NodeId>,
        ) -> Vec<NodeId> {
            if seen.contains(&slot) {
                return Vec::new();
            }
            seen.push(slot);
            let assigned = dom.assigned_nodes(slot);
            if !flatten {
                return assigned;
            }
            let base = if assigned.is_empty() {
                dom.children(slot).to_vec()
            } else {
                assigned
            };
            let mut out = Vec::new();
            for node in base {
                if dom.tag(node) == Some("slot")
                    && dom.containing_shadow_root(node).is_some()
                {
                    out.extend(inner(dom, node, true, seen));
                } else {
                    out.push(node);
                }
            }
            out
        }
        inner(self, slot, flatten, &mut Vec::new())
    }

    /// The slot `node` is assigned to, if its parent is a shadow
    /// host and a matching slot exists.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.get(node).and_then(|n| n.parent)?;
        let root = self.shadow_root(parent)?;
        let mut stack: Vec<NodeId> = self.children(root).to_vec();
        stack.reverse();
        while let Some(n) = stack.pop() {
            if self.tag(n) == Some("slot")
                && self.assigned_nodes(n).contains(&node)
            {
                return Some(n);
            }
            let mut kids = self.children(n).to_vec();
            kids.reverse();
            stack.extend(kids);
        }
        None
    }

    /// Children in the flattened (composed) tree: a host's shadow
    /// children, a slot's assigned (or fallback) nodes, otherwise
    /// the light children. Layout and event paths use this;
    /// `childNodes`/`children` keep using [`Dom::children`].
    pub fn composed_children(&self, id: NodeId) -> Vec<NodeId> {
        if let Some(root) = self.shadow_root(id) {
            return self.children(root).to_vec();
        }
        if self.tag(id) == Some("slot") && self.containing_shadow_root(id).is_some() {
            let assigned = self.assigned_nodes(id);
            return if assigned.is_empty() {
                self.children(id).to_vec()
            } else {
                assigned
            };
        }
        self.children(id).to_vec()
    }

    /// Parent in the flattened tree: an assigned node's slot, a
    /// shadow root's host, otherwise the light parent.
    pub fn composed_parent(&self, id: NodeId) -> Option<NodeId> {
        if let Some(host) = self.shadow_host(id) {
            return Some(host);
        }
        if let Some(slot) = self.assigned_slot(id) {
            return Some(slot);
        }
        self.get(id).and_then(|n| n.parent)
    }

    /// True when `id` is connected through shadow boundaries to
    /// the document root.
    pub fn is_composed_connected(&self, id: NodeId) -> bool {
        let mut cur = Some(id);
        while let Some(n) = cur {
            if Some(n) == self.root {
                return true;
            }
            cur = self.composed_parent(n);
        }
        false
    }

    /// Recompute every slot's assignment; queue `slotchange` for
    /// slots whose assigned list changed. Runs on mutations while
    /// shadow roots exist (O(shadow + light children) — a first
    /// slice; pages without shadow roots pay one emptiness check).
    fn refresh_slotchanges(&mut self) {
        if self.shadow_roots.is_empty() {
            return;
        }
        let mut slots: Vec<NodeId> = Vec::new();
        for (_, root, _) in self.shadow_roots() {
            let mut stack: Vec<NodeId> = self.children(root).to_vec();
            stack.reverse();
            while let Some(n) = stack.pop() {
                if self.tag(n) == Some("slot") {
                    slots.push(n);
                }
                let mut kids = self.children(n).to_vec();
                kids.reverse();
                stack.extend(kids);
            }
        }
        self.slot_signatures.retain(|slot, _| slots.contains(slot));
        for slot in slots {
            let assigned = self.assigned_nodes(slot);
            let changed = self
                .slot_signatures
                .get(&slot)
                .is_none_or(|old| *old != assigned);
            if changed {
                self.slot_signatures.insert(slot, assigned);
                if !self.pending_slotchanges.contains(&slot) {
                    self.pending_slotchanges.push(slot);
                }
            }
        }
    }

    /// Drain queued `slotchange` targets (JS checkpoint delivery).
    pub fn take_pending_slotchanges(&mut self) -> Vec<NodeId> {
        self.refresh_slotchanges();
        std::mem::take(&mut self.pending_slotchanges)
    }

    /// `HTMLSlotElement.assign(...nodes)` (manual assignment).
    /// Validates the whole list before mutating: a node whose
    /// parent is not the host refuses the call (`NotFound`), as
    /// does a slot outside a manual shadow tree
    /// (`NotSupported`). Assigned nodes are pulled out of any
    /// other slot of the same root; duplicates collapse.
    pub fn assign_slot(
        &mut self,
        slot: NodeId,
        nodes: &[NodeId],
    ) -> Result<(), AssignSlotError> {
        if self.tag(slot) != Some("slot") {
            return Err(AssignSlotError::NotSupported);
        }
        let Some(root) = self.containing_shadow_root(slot) else {
            return Err(AssignSlotError::NotSupported);
        };
        if !self
            .shadow_options(root)
            .is_some_and(|o| o.slot_assignment == SlotAssignmentMode::Manual)
        {
            return Err(AssignSlotError::NotSupported);
        }
        let Some(host) = self.shadow_host(root) else {
            return Err(AssignSlotError::NotSupported);
        };
        for &node in nodes {
            if self.get(node).and_then(|n| n.parent) != Some(host) {
                return Err(AssignSlotError::NotFound);
            }
        }
        // A node lives in at most one slot of the root.
        for (other, assigned) in self.manual_assignments.iter_mut() {
            if *other != slot {
                assigned.retain(|n| !nodes.contains(n));
            }
        }
        let mut deduped: Vec<NodeId> = Vec::new();
        for &node in nodes {
            if !deduped.contains(&node) {
                deduped.push(node);
            }
        }
        self.manual_assignments.insert(slot, deduped);
        self.revision += 1;
        self.mark_dirty(host);
        self.refresh_slotchanges();
        Ok(())
    }

    /// Declarative shadow DOM: `template` carries a
    /// `shadowrootmode` attribute and its parent is a valid host
    /// with no shadow root yet — attach the root (options from
    /// the `shadowroot*` attributes), move the template
    /// contents' children into it, and remove the template.
    /// Returns false (template left as an ordinary template)
    /// when the mode is missing/invalid, the parent is not a
    /// valid host, or a root is already attached. `contents` is
    /// the template's content fragment.
    pub fn attach_declarative_shadow(
        &mut self,
        template: NodeId,
        contents: NodeId,
    ) -> bool {
        if self.tag(template) != Some("template") {
            return false;
        }
        let mode = match self
            .attr(template, "shadowrootmode")
            .map(|m| m.to_ascii_lowercase())
            .as_deref()
        {
            Some("open") => ShadowMode::Open,
            Some("closed") => ShadowMode::Closed,
            _ => return false,
        };
        let Some(host) = self.get(template).and_then(|n| n.parent) else {
            return false;
        };
        if self.tag(host).is_none() {
            return false;
        }
        let options = ShadowRootOptions {
            mode,
            delegates_focus: self.attr(template, "shadowrootdelegatesfocus").is_some(),
            clonable: self.attr(template, "shadowrootclonable").is_some(),
            serializable: self.attr(template, "shadowrootserializable").is_some(),
            slot_assignment: if self
                .attr(template, "shadowrootslotassignment")
                .is_some_and(|v| v.eq_ignore_ascii_case("manual"))
            {
                SlotAssignmentMode::Manual
            } else {
                SlotAssignmentMode::Named
            },
        };
        let Ok(root) = self.attach_shadow_with_options(host, options) else {
            return false;
        };
        for child in self.children(contents).to_vec() {
            self.append_child(root, child);
        }
        self.template_contents.remove(&template);
        self.remove_from_parent(template);
        true
    }

    /// Finish-time declarative sweep: templates the end-tag hook
    /// never saw (implicitly closed, fragment EOF). Walks the
    /// document tree and every shadow tree — never template
    /// contents, which stay inert — until no template converts.
    pub fn apply_declarative_shadow_roots(&mut self) -> usize {
        let mut converted = 0;
        loop {
            let mut candidates: Vec<NodeId> = Vec::new();
            let mut stack: Vec<NodeId> = Vec::new();
            if let Some(root) = self.root {
                stack.push(root);
            }
            for (_, shadow_root, _) in self.shadow_roots() {
                stack.push(shadow_root);
            }
            while let Some(id) = stack.pop() {
                if self.tag(id) == Some("template")
                    && self.attr(id, "shadowrootmode").is_some()
                {
                    candidates.push(id);
                }
                // Light children only: template contents are
                // detached, so they are never reached here.
                let mut kids = self.children(id).to_vec();
                kids.reverse();
                stack.extend(kids);
            }
            let mut progressed = false;
            for template in candidates {
                if let Some(contents) = self.template_content(template)
                    && self.attach_declarative_shadow(template, contents)
                {
                    converted += 1;
                    progressed = true;
                }
            }
            if !progressed {
                return converted;
            }
        }
    }

    /// The element `host.focus()` delegates to when its shadow
    /// root has `delegatesFocus`: the first focusable element in
    /// composed-tree order inside the shadow tree (form controls,
    /// links with `href`, `tabindex` carriers; disabled controls
    /// and `tabindex="-1"`-only ordering are skipped for the
    /// sequential candidate, falling back to any focusable).
    /// Nested delegates-focus hosts delegate recursively.
    pub fn delegated_focus_target(&self, host: NodeId) -> Option<NodeId> {
        let root = self.shadow_root(host)?;
        if !self.shadow_options(root).is_some_and(|o| o.delegates_focus) {
            return None;
        }
        let mut fallback: Option<NodeId> = None;
        let mut stack: Vec<NodeId> = self.composed_children(host);
        stack.reverse();
        let mut guard = 0usize;
        while let Some(id) = stack.pop() {
            guard += 1;
            if guard > 100_000 {
                break;
            }
            if self.tag(id).is_some() {
                if self.shadow_root(id).is_some()
                    && let Some(inner) = self.delegated_focus_target(id)
                {
                    return Some(inner);
                }
                let tabindex = self
                    .attr(id, "tabindex")
                    .and_then(|v| v.trim().parse::<i32>().ok());
                let focusable = !self.is_control_disabled(id)
                    && (self.is_form_control(id)
                        || self.tag(id) == Some("button")
                        || (self.tag(id) == Some("a")
                            && self.attr(id, "href").is_some())
                        || tabindex.is_some());
                if focusable {
                    if tabindex.is_none_or(|t| t >= 0) {
                        return Some(id);
                    }
                    fallback.get_or_insert(id);
                }
            }
            let mut kids = self.composed_children(id);
            kids.reverse();
            stack.extend(kids);
        }
        fallback
    }

    /// The `Doctype` child of the document root, if the document had
    /// one. (The doctype node itself is also a plain child of the
    /// root, in document order.)
    pub fn doctype(&self) -> Option<NodeId> {
        let root = self.root?;
        self.children(root).iter().copied().find(|&c| {
            matches!(self.get(c).map(|n| &n.kind), Some(NodeKind::Doctype { .. }))
        })
    }

    /// Mutation records since the last [`Dom::take_mutations`] /
    /// [`Dom::clear_mutations`]. Empty while a parse is in progress
    /// (parser privilege — see module docs).
    pub fn mutations(&self) -> &[MutationRecord] {
        &self.mutations
    }

    pub fn take_mutations(&mut self) -> Vec<MutationRecord> {
        std::mem::take(&mut self.mutations)
    }

    pub fn clear_mutations(&mut self) {
        self.mutations.clear();
    }

    // --- MutationObserver state (Stage 8 Rec 7) ---

    /// Register `observer_id` on `target` (replaces an existing
    /// registration for the same observer + target). Returns false
    /// when `target` is not a live node.
    pub fn observe_mutation(
        &mut self,
        observer_id: u64,
        target: NodeId,
        options: MutationObserverOptions,
    ) -> bool {
        if self.arena.get(target).is_none() {
            return false;
        }
        self.observers.observe(observer_id, target, options);
        true
    }

    /// Drop `observer_id` entirely: registrations and any queued
    /// records are discarded (a later `observe()` starts fresh).
    pub fn disconnect_mutation_observer(&mut self, observer_id: u64) {
        self.observers.disconnect(observer_id);
    }

    /// Drain one observer's queued records (delivery, or
    /// `takeRecords()`).
    pub fn take_mutation_records(
        &mut self,
        observer_id: u64,
    ) -> Vec<ObserverMutationRecord> {
        self.observers.take_records(observer_id)
    }

    /// Observers with undelivered records, in first-record order.
    pub fn pending_mutation_observers(&self) -> Vec<u64> {
        self.observers.pending_observers()
    }

    /// Take the pending-observer list, clearing it.
    pub fn take_pending_mutation_observers(&mut self) -> Vec<u64> {
        self.observers.take_pending_observers()
    }

    /// True when `node` is `ancestor` or a descendant of it.
    pub fn is_descendant_or_self(&self, node: NodeId, ancestor: NodeId) -> bool {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if id == ancestor {
                return true;
            }
            cur = self.arena.get(id).and_then(|n| n.parent);
        }
        false
    }

    /// (previous, next) siblings of `id` in its current parent.
    fn sibling_pair(&self, id: NodeId) -> (Option<NodeId>, Option<NodeId>) {
        let Some(parent) = self.arena.get(id).and_then(|n| n.parent) else {
            return (None, None);
        };
        let kids = self.children(parent);
        let Some(pos) = kids.iter().position(|&c| c == id) else {
            return (None, None);
        };
        (
            if pos > 0 { Some(kids[pos - 1]) } else { None },
            kids.get(pos + 1).copied(),
        )
    }

    /// Match `record` against every registered observer and queue
    /// it for the ones whose options cover this mutation on this
    /// node (directly, or via `subtree` on an ancestor target).
    /// Skipped while a parse is in progress (parser privilege —
    /// parsing never fires observers). `old_value` is stripped
    /// unless the observer asked for it.
    fn notify_observers(&mut self, record: ObserverMutationRecord) {
        if self.suppress_records {
            return;
        }
        // Observer record: the spec queues ONE record per
        // interested observer, however many of its registrations
        // match (an ancestor-subtree registration plus a direct
        // one, or a transient copy of either). `oldValue` is kept
        // when any matching registration asked for it.
        let mut interested: Vec<(u64, bool)> = Vec::new();
        for (observer_id, target, options) in self.observers.registrations() {
            let in_scope = record.target == target
                || (options.subtree && self.is_descendant_or_self(record.target, target));
            if !in_scope {
                continue;
            }
            let wanted = match record.kind {
                ObserverRecordKind::ChildList => options.child_list,
                ObserverRecordKind::Attributes => {
                    if !options.wants_attributes() {
                        false
                    } else if let Some(filter) = &options.attribute_filter {
                        record
                            .attribute_name
                            .as_ref()
                            .is_some_and(|n| filter.iter().any(|f| f == n))
                    } else {
                        true
                    }
                }
                ObserverRecordKind::CharacterData => options.wants_character_data(),
            };
            if !wanted {
                continue;
            }
            let keep_old = match record.kind {
                ObserverRecordKind::Attributes => options.attribute_old_value,
                ObserverRecordKind::CharacterData => options.character_data_old_value,
                ObserverRecordKind::ChildList => false,
            };
            match interested.iter_mut().find(|(id, _)| *id == observer_id) {
                Some((_, kept)) => *kept = *kept || keep_old,
                None => interested.push((observer_id, keep_old)),
            }
        }
        for (observer_id, keep_old) in interested {
            let mut rec = record.clone();
            if !keep_old {
                rec.old_value = None;
            }
            self.observers.queue(observer_id, rec);
        }
    }

    /// Observer record: before `removed` leaves its parent, copy
    /// every subtree registration held on a strict ancestor of
    /// `removed` (permanent or itself transient) into a transient
    /// registration on `removed`, so mutations inside the detached
    /// subtree keep queueing until the microtask checkpoint (the
    /// DOM spec's transient registered observers). A registration
    /// on `removed` itself needs no copy — it travels with the
    /// node. Parser-privileged removals capture nothing.
    fn capture_transient_observers(&mut self, removed: NodeId) {
        if self.suppress_records {
            return;
        }
        for (observer_id, target, options) in self.observers.registrations() {
            if options.subtree
                && target != removed
                && self.is_descendant_or_self(removed, target)
            {
                self.observers.add_transient(observer_id, removed, options);
            }
        }
    }

    /// Detach `child` for an observer-visible removal: capture
    /// transient observers while the ancestor chain is intact,
    /// detach, then queue the `childList` removal record against
    /// the old parent. Returns the old parent (`None` — and no
    /// record — when `child` was already detached).
    fn detach_with_removal_record(&mut self, child: NodeId) -> Option<NodeId> {
        let (previous_sibling, next_sibling) = self.sibling_pair(child);
        self.capture_transient_observers(child);
        let parent = self.detach(child)?;
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            vec![],
            vec![child],
            previous_sibling,
            next_sibling,
        ));
        Some(parent)
    }

    pub fn dirty_set(&self) -> &DirtySet {
        &self.dirty
    }

    /// Clear every dirty flag on every node and empty the dirty set.
    /// Called by the style/layout passes after they have consumed the
    /// dirty nodes.
    pub fn clear_dirty(&mut self) {
        for (_, node) in self.arena.iter_mut() {
            node.dirty = DirtyFlags::default();
        }
        self.dirty.clear();
    }

    /// Mark one node dirty (style + layout, self + subtree summary
    /// bits) without recording a mutation. The integration wave uses
    /// this when a JS mutation runs while the parser's
    /// `suppress_records` privilege is on (parser-blocking scripts
    /// mutate during a parse, and `note_mutation` silently skips
    /// them then): the dirty bits must still be set, or a mutation
    /// made mid-parse would never reach the layout pass.
    pub fn mark_dirty(&mut self, id: NodeId) {
        if let Some(n) = self.arena.get_mut(id) {
            n.dirty.style_self = true;
            n.dirty.layout_self = true;
        }
        self.dirty.style.insert(id);
        self.dirty.layout.insert(id);
        // Record 160: dirty summary bits cross shadow boundaries
        // (a shadow-internal change dirties the host's subtree).
        let mut cur = self.composed_parent(id);
        while let Some(parent) = cur {
            if let Some(n) = self.arena.get_mut(parent) {
                n.dirty.style_subtree = true;
                n.dirty.layout_subtree = true;
            }
            cur = self.composed_parent(parent);
        }
    }

    pub(crate) fn set_suppress_records(&mut self, suppress: bool) {
        self.suppress_records = suppress;
    }

    // --- node creation (allocation only; no tree mutation, no record) ---

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        self.create_element_with_attrs(tag, Vec::new())
    }

    /// Like [`create_element`](Self::create_element), but the
    /// element is created in namespace `ns` — the
    /// `document.createElementNS(namespace, tag)` seam (Stage 15,
    /// M7 Phase 1, Rec 1). `""` is the HTML namespace, matching
    /// the parser's [`QName`] convention.
    pub fn create_element_ns(&mut self, ns: &str, tag: &str) -> NodeId {
        self.create_element_with_attrs_ns(tag, Vec::new(), ns)
    }

    pub fn create_element_with_attrs(
        &mut self,
        tag: &str,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        self.create_element_with_attrs_ns(tag, attrs, "")
    }

    /// Like [`create_element_with_attrs`](Self::create_element_with_attrs),
    /// with an explicit namespace (the builder's path: the parser
    /// records the namespace tree construction assigned).
    pub fn create_element_with_attrs_ns(
        &mut self,
        tag: &str,
        attrs: Vec<(String, String)>,
        ns: &str,
    ) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::Element {
                tag: tag.to_string(),
            },
            parent: None,
            children: Vec::new(),
            attrs,
            ns: ns.to_string(),
            dirty: DirtyFlags::default(),
        })
    }

    pub fn create_text(&mut self, data: &str) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::Text(data.to_string()),
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    pub fn create_comment(&mut self, data: &str) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::Comment(data.to_string()),
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    pub fn create_doctype(&mut self, name: &str, public_id: &str, system_id: &str) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::Doctype {
                name: name.to_string(),
                public_id: public_id.to_string(),
                system_id: system_id.to_string(),
            },
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    pub fn create_pi(&mut self, target: &str, data: &str) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::ProcessingInstruction {
                target: target.to_string(),
                data: data.to_string(),
            },
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    /// A bare `Document` node with no parent — used as a `<template>`
    /// contents holder. It is not the document root.
    pub fn create_document(&mut self) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::Document,
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    /// A bare `DocumentFragment` node with no parent — a
    /// `<template>` element's `content` holder (WHATWG HTML
    /// §4.12.3). Like [`create_document`](Self::create_document)
    /// it is detached from the main tree; unlike a `Document` it
    /// reports DOM `nodeType` 11.
    pub fn create_document_fragment(&mut self) -> NodeId {
        self.arena.insert(Node {
            kind: NodeKind::DocumentFragment,
            parent: None,
            children: Vec::new(),
            attrs: Vec::new(),
            ns: String::new(),
            dirty: DirtyFlags::default(),
        })
    }

    // --- Round 2 (record 87) lookup indexes --------

    /// Max seeded candidates for `querySelector(All)` before the
    /// caller falls back to a full subtree walk. Seeding wins when
    /// the key selector is selective; a broad key (`.item` on a
    /// page of 2000 items) costs a sort on top of the candidate
    /// scan, so past this cap the walk is cheaper.
    pub const SEED_CANDIDATE_CAP: usize = 512;

    /// Current revision (see the `revision` field docs). Any
    /// cached query stored at another revision is stale.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// True when `id` is in the document tree (walking up parents
    /// reaches the document root). Detached nodes — including
    /// template contents — are not connected.
    fn is_connected(&self, id: NodeId) -> bool {
        let mut cur = Some(id);
        while let Some(n) = cur {
            match self.arena.get(n) {
                Some(node) => match node.parent {
                    Some(p) => cur = Some(p),
                    None => return Some(n) == self.root,
                },
                None => return false,
            }
        }
        false
    }

    /// Add every element in `id`'s subtree (inclusive) to the
    /// indexes. Callers guarantee the subtree just became
    /// connected (linked under a connected parent).
    fn index_subtree_add(&mut self, id: NodeId) {
        // Phase 1 (immutable walk): collect per-element index data.
        let mut items: Vec<(NodeId, String, Option<String>, Vec<String>)> = Vec::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let Some(node) = self.arena.get(n) else {
                continue;
            };
            stack.extend(node.children.iter().copied());
            if let NodeKind::Element { tag } = &node.kind {
                let id_attr = node.attr("id").map(str::to_string);
                let classes: Vec<String> = node
                    .attr("class")
                    .map(|c| c.split_ascii_whitespace().map(str::to_string).collect())
                    .unwrap_or_default();
                items.push((n, tag.clone(), id_attr, classes));
            }
        }
        // Phase 2: insert (buckets are link order, not document
        // order — see the field docs).
        for (n, tag, id_attr, classes) in items {
            self.tag_index.entry(tag).or_default().push(n);
            if let Some(v) = id_attr {
                self.id_index.entry(v).or_default().push(n);
            }
            for c in classes {
                self.class_index.entry(c).or_default().push(n);
            }
        }
    }

    /// Remove every element in `id`'s subtree (inclusive) from the
    /// indexes. Callers guarantee the subtree just became
    /// disconnected (detached from a connected parent).
    fn index_subtree_remove(&mut self, id: NodeId) {
        // Phase 1: the doomed node set + the distinct bucket keys
        // the subtree touches.
        let mut doomed: HashSet<NodeId> = HashSet::new();
        let mut tags: HashSet<String> = HashSet::new();
        let mut ids: HashSet<String> = HashSet::new();
        let mut classes: HashSet<String> = HashSet::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let Some(node) = self.arena.get(n) else {
                continue;
            };
            stack.extend(node.children.iter().copied());
            doomed.insert(n);
            if let NodeKind::Element { tag } = &node.kind {
                tags.insert(tag.clone());
                if let Some(v) = node.attr("id") {
                    ids.insert(v.to_string());
                }
                if let Some(v) = node.attr("class") {
                    for c in v.split_ascii_whitespace() {
                        classes.insert(c.to_string());
                    }
                }
            }
        }
        // Phase 2: one retain pass per touched bucket (not one per
        // node — a wide bucket would make per-node removal
        // quadratic).
        for tag in tags {
            Self::index_bucket_remove(&mut self.tag_index, &tag, &doomed);
        }
        for id_key in ids {
            Self::index_bucket_remove(&mut self.id_index, &id_key, &doomed);
        }
        for class in classes {
            Self::index_bucket_remove(&mut self.class_index, &class, &doomed);
        }
    }

    /// Drop every `doomed` node from one bucket; drop the bucket
    /// itself when it empties.
    fn index_bucket_remove(
        index: &mut HashMap<String, Vec<NodeId>>,
        key: &str,
        doomed: &HashSet<NodeId>,
    ) {
        let mut empty = false;
        if let Some(bucket) = index.get_mut(key) {
            bucket.retain(|n| !doomed.contains(n));
            empty = bucket.is_empty();
        }
        if empty {
            index.remove(key);
        }
    }

    /// After an `id` / `class` attribute change on a node, move
    /// that node's entries between buckets. `old` / `new` are the
    /// values before / after (`None` = absent). No-op for other
    /// attributes and for disconnected nodes (their entries were
    /// never in the index; linking adds them with current values).
    fn index_update_attr(
        &mut self,
        id: NodeId,
        name: &str,
        old: Option<&str>,
        new: Option<&str>,
    ) {
        if !self.is_connected(id) {
            return;
        }
        if name == "id" {
            if let Some(o) = old {
                let doomed: HashSet<NodeId> = [id].into_iter().collect();
                Self::index_bucket_remove(&mut self.id_index, o, &doomed);
            }
            if let Some(v) = new {
                // Round 2 (record 87): the entry re-lands at the
                // end of its bucket, which is not its
                // document-order position — buckets may no longer
                // be in document order.
                self.index_order_dirty = true;
                self.id_index.entry(v.to_string()).or_default().push(id);
            }
        } else if name == "class" {
            if let Some(o) = old {
                for c in o.split_ascii_whitespace() {
                    let doomed: HashSet<NodeId> = [id].into_iter().collect();
                    Self::index_bucket_remove(&mut self.class_index, c, &doomed);
                }
            }
            if let Some(v) = new {
                // Round 2 (record 87): see the `id` arm above.
                self.index_order_dirty = true;
                for c in v.split_ascii_whitespace() {
                    self.class_index.entry(c.to_string()).or_default().push(id);
                }
            }
        }
    }

    /// First connected element with this `id`, in document order.
    /// Exact match (the same semantics as the old full-tree walk:
    /// no quirks-mode case folding). Duplicate ids are invalid
    /// HTML but occur in the wild — the document-order sort only
    /// runs when there is more than one candidate AND the bucket
    /// may be out of order (see `index_order_dirty`).
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        let bucket = self.id_index.get(id)?;
        if bucket.len() == 1 || !self.index_order_dirty {
            return bucket.first().copied();
        }
        let mut cands = bucket.clone();
        self.sort_by_document_order(&mut cands);
        cands.into_iter().next()
    }

    /// Every `(name, element)` pair the window named-access
    /// rules expose (record 176, HTML "named access on the
    /// `Window` object"): the `id` of every connected element,
    /// plus the `name` of every connected `embed` / `form` /
    /// `frame` / `iframe` / `img` / `object`. Empty names are
    /// excluded. Order is unspecified (index order); a name
    /// with several elements appears once per element and the
    /// caller groups them.
    pub fn named_elements(&self) -> Vec<(String, NodeId)> {
        let mut out: Vec<(String, NodeId)> = Vec::new();
        for (id, bucket) in &self.id_index {
            if id.is_empty() {
                continue;
            }
            for &node in bucket {
                out.push((id.clone(), node));
            }
        }
        for tag in ["embed", "form", "frame", "iframe", "img", "object"] {
            let Some(bucket) = self.tag_index.get(tag) else {
                continue;
            };
            for &node in bucket {
                if let Some(name) = self.attr(node, "name")
                    && !name.is_empty()
                {
                    out.push((name.to_string(), node));
                }
            }
        }
        out
    }

    /// Sort `nodes` into document order.
    ///
    /// Mark every ancestor of every candidate, then take one
    /// pre-order walk from the document root, descending only
    /// into marked subtrees and emitting candidates in encounter
    /// order — no per-candidate path allocations and no
    /// sibling-index map per parent (the earlier path version
    /// built a 2000-entry map for a wide parent, which cost more
    /// than the walk it was meant to beat). Nodes in no tree from
    /// the root (detached nodes) keep their input order at the
    /// end; duplicates keep their input multiplicity. If the
    /// input is malformed in a way the walk cannot reproduce
    /// (length mismatch), it is left untouched rather than
    /// corrupted.
    pub fn sort_by_document_order(&self, nodes: &mut [NodeId]) {
        if nodes.len() < 2 {
            return;
        }
        let mut marked: HashSet<NodeId> = HashSet::new();
        for &n in nodes.iter() {
            let mut cur = Some(n);
            while let Some(x) = cur {
                if !marked.insert(x) {
                    break;
                }
                cur = self.arena.get(x).and_then(|n| n.parent);
            }
        }
        let wanted: HashSet<NodeId> = nodes.iter().copied().collect();
        let mut out: Vec<NodeId> = Vec::with_capacity(nodes.len());
        if let Some(root) = self.root {
            let mut stack: Vec<NodeId> = vec![root];
            while let Some(n) = stack.pop() {
                if wanted.contains(&n) {
                    out.push(n);
                }
                if marked.contains(&n) {
                    for &c in self.children(n).iter().rev() {
                        stack.push(c);
                    }
                }
            }
        }
        if out.len() < nodes.len() {
            // Leftovers: nodes the walk never reached (detached,
            // or in a tree whose root is not the document root).
            // They keep input order; duplicates keep multiplicity.
            let mut emitted: HashMap<NodeId, usize> = HashMap::new();
            for &n in out.iter() {
                *emitted.entry(n).or_insert(0) += 1;
            }
            for &n in nodes.iter() {
                let seen = emitted.entry(n).or_insert(0);
                if *seen == 0 {
                    out.push(n);
                } else {
                    *seen -= 1;
                }
            }
        }
        if out.len() == nodes.len() {
            nodes.copy_from_slice(&out);
        }
    }

    /// Seeded candidates for `querySelector(All)`: the union of
    /// the index buckets for `keys` (one key per selector in the
    /// list — each key is the rightmost compound's most selective
    /// simple selector), restricted to `scope`'s subtree, in
    /// document order. Every element matching the full selector
    /// matches its key, so the union is a superset of the answer
    /// and the host's full matcher filters it — seeding can only
    /// skip work, never change the result.
    ///
    /// Returns `None` when seeding is not worthwhile: no keys
    /// (the caller falls back to a full walk), or the union is
    /// past [`Dom::SEED_CANDIDATE_CAP`] (a broad key's sort costs
    /// more than the walk saves). Lookup keys are exact plus
    /// ASCII-lowercase — a superset under any case rule (quirks
    /// mode folds class matching; HTML type selectors are
    /// ASCII-case-insensitive) — and the matcher filters.
    pub fn seed_candidates(&self, scope: NodeId, keys: &[SeedKey]) -> Option<Vec<NodeId>> {
        if keys.is_empty() {
            return None;
        }
        // A disconnected scope — a `<template>` element's
        // `content` fragment, or a detached subtree built by JS —
        // holds elements the indexes never see, so seeding could
        // miss matches and the caller must walk instead. A
        // connected scope's subtree is fully indexed: template
        // contents live outside the element tree (see
        // `template_contents`), so they are never inside it.
        // (Caught by `template_content_and_inner_html_round_trip`:
        // `t.content.querySelector('b')` seeded to an empty set
        // instead of finding the `<b>` inside the fragment.)
        if !self.is_connected(scope) {
            return None;
        }
        // Count first, without building the union: a broad key
        // must fall back before paying for a set it will discard.
        // Distinct lookup keys only — a node lives in exactly one
        // bucket per key, so the sum is exact.
        let mut lookups: Vec<&HashMap<String, Vec<NodeId>>> = Vec::new();
        let mut lookup_keys: Vec<String> = Vec::new();
        let mut seen: HashSet<(u8, String)> = HashSet::new();
        for key in keys {
            let (map, value): (&HashMap<String, Vec<NodeId>>, &str) = match key {
                SeedKey::Id(v) => (&self.id_index, v),
                SeedKey::Class(v) => (&self.class_index, v),
                SeedKey::Tag(v) => (&self.tag_index, v),
            };
            let kind: u8 = match key {
                SeedKey::Id(_) => 0,
                SeedKey::Class(_) => 1,
                SeedKey::Tag(_) => 2,
            };
            for variant in [value.to_string(), value.to_ascii_lowercase()] {
                if seen.insert((kind, variant.clone())) {
                    lookups.push(map);
                    lookup_keys.push(variant);
                }
            }
        }
        let total: usize = lookups
            .iter()
            .zip(lookup_keys.iter())
            .map(|(map, key)| map.get(key).map(|b| b.len()).unwrap_or(0))
            .sum();
        if total > Self::SEED_CANDIDATE_CAP {
            return None;
        }
        // Fast path: exactly one non-empty bucket, and it is still
        // in document order (`index_order_dirty` is false) — the
        // bucket itself is the answer in order, no set and no
        // sort. (Two buckets, even clean ones, interleave in
        // document order, so the union below still sorts.)
        if !self.index_order_dirty {
            let non_empty: Vec<&Vec<NodeId>> = lookups
                .iter()
                .zip(lookup_keys.iter())
                .filter_map(|(map, key)| map.get(key).filter(|b| !b.is_empty()))
                .collect();
            if let [bucket] = non_empty.as_slice() {
                return Some(
                    bucket
                        .iter()
                        .copied()
                        .filter(|&n| self.is_descendant_or_self(n, scope))
                        .collect(),
                );
            }
        }
        let mut set: HashSet<NodeId> = HashSet::with_capacity(total);
        for (map, key) in lookups.iter().zip(lookup_keys.iter()) {
            if let Some(bucket) = map.get(key) {
                set.extend(bucket.iter().copied());
            }
        }
        let mut out: Vec<NodeId> = set
            .into_iter()
            .filter(|&n| self.is_descendant_or_self(n, scope))
            .collect();
        self.sort_by_document_order(&mut out);
        Some(out)
    }

    // --- invariant-maintaining core (one path; all mutators go through it) ---

    /// Detach `child` from its current parent, if any. Returns the old
    /// parent. Round 2 (record 87): a connected subtree leaves the
    /// lookup indexes here — `link_at` re-adds it if it lands under
    /// a connected parent, so a move is remove + add.
    fn detach(&mut self, child: NodeId) -> Option<NodeId> {
        let parent = self.arena.get(child).and_then(|n| n.parent);
        if parent.is_some() && self.is_connected(child) {
            self.index_subtree_remove(child);
        }
        if let Some(parent) = parent {
            if let Some(p) = self.arena.get_mut(parent) {
                p.children.retain(|&c| c != child);
            }
            if let Some(c) = self.arena.get_mut(child) {
                c.parent = None;
            }
        }
        parent
    }

    /// Link `child` under `parent` at `pos` (`None` = append). Detaches
    /// from any previous parent first, so a node is never listed under
    /// two parents (adoption-agency moves depend on this). Round 2
    /// (record 87): a subtree landing under a connected parent
    /// joins the lookup indexes here.
    fn link_at(&mut self, parent: NodeId, child: NodeId, pos: Option<usize>) {
        // Round 2 (record 87): a moved node re-lands at the end of
        // its buckets, and an insert-before can land a fresh node
        // ahead of bucket members parsed earlier (foster
        // parenting) — either way buckets may no longer be in
        // document order.
        let was_connected = self.is_connected(child);
        self.detach(child);
        if pos.is_some() || was_connected {
            self.index_order_dirty = true;
        }
        if let Some(node) = self.arena.get_mut(child) {
            node.parent = Some(parent);
        }
        if let Some(node) = self.arena.get_mut(parent) {
            match pos {
                Some(p) if p <= node.children.len() => node.children.insert(p, child),
                _ => node.children.push(child),
            }
        }
        if self.is_connected(parent) {
            self.index_subtree_add(child);
        }
    }

    /// Record a mutation and mark Double Dirty Bit flags — unless
    /// recording is suppressed for a parse in progress. M2 marks both
    /// the style and the layout pair on every mutation (the M2
    /// invalidation rule is "full restyle on any mutation"); refining
    /// which pair a mutation kind touches is Stage 7 work.
    fn note_mutation(&mut self, node: NodeId, kind: MutationKind, before: Option<BeforeSnapshot>) {
        if self.suppress_records {
            return;
        }
        self.mutations.push(MutationRecord { node, kind, before });
        if let Some(n) = self.arena.get_mut(node) {
            n.dirty.style_self = true;
            n.dirty.layout_self = true;
        }
        self.dirty.style.insert(node);
        self.dirty.layout.insert(node);
        let mut cur = self.composed_parent(node);
        while let Some(id) = cur {
            if let Some(n) = self.arena.get_mut(id) {
                n.dirty.style_subtree = true;
                n.dirty.layout_subtree = true;
            }
            cur = self.composed_parent(id);
        }
        self.refresh_slotchanges();
    }

    // --- public mutators (the same path the parser and JS both use) ---

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        // Round 2 (record 87): any structural change invalidates
        // cached query results (see the `revision` field docs).
        self.revision += 1;
        if !self.suppress_records {
            // Round 2 (record 87): a JS-driven append can land a
            // fresh node ahead of bucket members that sort after
            // the parent in document order — buckets may no longer
            // be in document order. (During a parse, appends land
            // in document order, so no flag; insert-before and
            // moves are covered by `link_at`.)
            self.index_order_dirty = true;
        }
        let before = BeforeSnapshot::capture(self, child);
        // Observer record: appending a node that already has a
        // parent is a move — the spec's pre-insert steps remove it
        // first, queueing a removal record against the old parent
        // (and capturing transient observers) before the addition
        // record. `previousSibling` is read after the removal, so
        // re-appending the last child does not name itself.
        self.detach_with_removal_record(child);
        let previous_sibling = self.children(parent).last().copied();
        self.link_at(parent, child, None);
        self.note_mutation(child, MutationKind::ChildInserted { parent }, Some(before));
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            vec![child],
            vec![],
            previous_sibling,
            None,
        ));
    }

    /// Insert `child` as a child of `parent` immediately before
    /// `sibling`. If `sibling` is not a child of `parent`, appends.
    pub fn insert_before(&mut self, parent: NodeId, sibling: NodeId, child: NodeId) {
        self.revision += 1;
        let before = BeforeSnapshot::capture(self, child);
        // Observer record: inserting a node before itself targets
        // its next sibling (the spec's pre-insert adjustment), and
        // a parented child is removed first (move semantics, as in
        // `append_child`) — position and siblings are read after
        // that removal, so same-parent moves land correctly.
        let reference = if sibling == child {
            self.sibling_pair(child).1
        } else if self.children(parent).contains(&sibling) {
            Some(sibling)
        } else {
            None
        };
        self.detach_with_removal_record(child);
        let pos = reference.and_then(|r| {
            self.arena
                .get(parent)
                .and_then(|n| n.children.iter().position(|&c| c == r))
        });
        let previous_sibling = match pos {
            Some(p) if p > 0 => self.children(parent).get(p - 1).copied(),
            Some(_) => None,
            None => self.children(parent).last().copied(),
        };
        self.link_at(parent, child, pos);
        self.note_mutation(child, MutationKind::ChildInserted { parent }, Some(before));
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            vec![child],
            vec![],
            previous_sibling,
            reference,
        ));
    }

    /// Insert `nodes` under `parent` in order, before `before`
    /// (appended when `None` or not a child of `parent`), as ONE
    /// observer-visible insertion (observer record): a single
    /// `childList` record whose `addedNodes` is the whole run —
    /// the shape `DocumentFragment` insertion, `innerHTML`, and
    /// `insertAdjacentHTML` produce in the spec, instead of one
    /// record per node. Nodes that already have a parent are
    /// removed first, coalesced into one removal record per old
    /// parent (a fragment's children leave the fragment in one
    /// record). An empty run queues nothing.
    pub fn insert_nodes(&mut self, parent: NodeId, before: Option<NodeId>, nodes: &[NodeId]) {
        if nodes.is_empty() {
            return;
        }
        self.revision += 1;
        if !self.suppress_records {
            self.index_order_dirty = true;
        }
        // A reference that is itself being inserted (prepend of
        // the current first child) anchors on its next sibling
        // outside the run, read before anything detaches.
        let before = match before {
            Some(b) if nodes.contains(&b) => {
                let kids = self.children(parent);
                kids.iter()
                    .position(|&c| c == b)
                    .and_then(|pos| kids[pos + 1..].iter().copied().find(|c| !nodes.contains(c)))
            }
            other => other,
        };
        self.detach_nodes_with_removal_records(nodes);
        let reference = before.filter(|b| self.children(parent).contains(b));
        let pos = reference.and_then(|r| {
            self.arena
                .get(parent)
                .and_then(|n| n.children.iter().position(|&c| c == r))
        });
        let previous_sibling = match pos {
            Some(p) if p > 0 => self.children(parent).get(p - 1).copied(),
            Some(_) => None,
            None => self.children(parent).last().copied(),
        };
        for (i, &node) in nodes.iter().enumerate() {
            self.link_at(parent, node, pos.map(|p| p + i));
        }
        self.note_mutation(parent, MutationKind::ChildInserted { parent }, None);
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            nodes.to_vec(),
            vec![],
            previous_sibling,
            reference,
        ));
    }

    /// Replace every child of `parent` with `added`, as ONE
    /// observer-visible replacement (observer record): a single
    /// `childList` record carrying all of `removedNodes` and
    /// `addedNodes` — the spec's "replace all" shape behind the
    /// `textContent` and `innerHTML` setters. Removed children
    /// capture transient observers; `added` nodes that already
    /// have a parent are removed from it first (one coalesced
    /// removal record per old parent). The record queues even
    /// when both sides are empty, as "replace all" does.
    pub fn replace_all_children(&mut self, parent: NodeId, added: &[NodeId]) {
        self.revision += 1;
        if !self.suppress_records {
            self.index_order_dirty = true;
        }
        let removed: Vec<NodeId> = self
            .children(parent)
            .iter()
            .copied()
            .filter(|c| !added.contains(c))
            .collect();
        for &child in &removed {
            self.capture_transient_observers(child);
        }
        for &child in &removed {
            self.detach(child);
        }
        // `added` nodes still parented elsewhere (or re-kept
        // children of `parent` itself) leave their old parent
        // first; the ones already in place are re-linked in
        // order below.
        let stray: Vec<NodeId> = added
            .iter()
            .copied()
            .filter(|&n| self.arena.get(n).and_then(|node| node.parent).is_some())
            .collect();
        self.detach_nodes_with_removal_records(&stray);
        for &node in added {
            self.link_at(parent, node, None);
        }
        self.note_mutation(parent, MutationKind::ChildReplaced { parent }, None);
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            added.to_vec(),
            removed,
            None,
            None,
        ));
    }

    /// Detach every node in `nodes` that has a parent, queueing
    /// one coalesced removal record per old parent (observer
    /// record; see [`Dom::insert_nodes`]). Transient observers
    /// are captured for the whole run before anything detaches,
    /// while every ancestor chain is still intact.
    fn detach_nodes_with_removal_records(&mut self, nodes: &[NodeId]) {
        // (old parent, removed run, previous, next) in first-seen
        // parent order.
        let mut groups: Vec<(NodeId, Vec<NodeId>, Option<NodeId>, Option<NodeId>)> = Vec::new();
        for &node in nodes {
            let Some(parent) = self.arena.get(node).and_then(|n| n.parent) else {
                continue;
            };
            self.capture_transient_observers(node);
            let (previous_sibling, next_sibling) = self.sibling_pair(node);
            match groups.iter_mut().find(|(p, _, _, _)| *p == parent) {
                Some((_, run, _, next)) => {
                    run.push(node);
                    *next = next_sibling.filter(|n| !nodes.contains(n));
                }
                None => groups.push((
                    parent,
                    vec![node],
                    previous_sibling.filter(|p| !nodes.contains(p)),
                    next_sibling.filter(|n| !nodes.contains(n)),
                )),
            }
        }
        for &node in nodes {
            self.detach(node);
        }
        for (parent, run, previous_sibling, next_sibling) in groups {
            self.notify_observers(ObserverMutationRecord::child_list(
                parent,
                vec![],
                run,
                previous_sibling,
                next_sibling,
            ));
        }
    }

    /// Detach `child` from `parent`. (Lenient: detaches wherever the
    /// child currently lives; the removal record names the actual
    /// old parent, and an already-detached child queues nothing.)
    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) {
        self.revision += 1;
        let before = BeforeSnapshot::capture(self, child);
        if let Some(old_parent) = self.detach_with_removal_record(child) {
            self.note_mutation(
                child,
                MutationKind::ChildRemoved { parent: old_parent },
                Some(before),
            );
        }
        let _ = parent;
    }

    /// Detach `target` from whatever parent it has, if any.
    pub fn remove_from_parent(&mut self, target: NodeId) {
        self.revision += 1;
        let before = BeforeSnapshot::capture(self, target);
        if let Some(parent) = self.detach_with_removal_record(target) {
            self.note_mutation(target, MutationKind::ChildRemoved { parent }, Some(before));
        }
    }

    /// Replace `old` with `new` under `parent`, keeping `old`'s
    /// position among its siblings.
    pub fn replace_child(&mut self, parent: NodeId, old: NodeId, new: NodeId) {
        self.revision += 1;
        let before = BeforeSnapshot::capture(self, old);
        // Observer record: a `new` that already has a parent is
        // removed from it first (its own removal record), and
        // `old` captures transient observers before detaching.
        if new != old {
            self.detach_with_removal_record(new);
        }
        let pos = self
            .arena
            .get(parent)
            .and_then(|n| n.children.iter().position(|&c| c == old));
        let (previous_sibling, next_sibling) = self.sibling_pair(old);
        self.capture_transient_observers(old);
        self.detach(old);
        self.link_at(parent, new, pos);
        self.note_mutation(new, MutationKind::ChildReplaced { parent }, Some(before));
        self.notify_observers(ObserverMutationRecord::child_list(
            parent,
            vec![new],
            vec![old],
            previous_sibling,
            next_sibling,
        ));
    }

    /// Move all children of `node` to `new_parent`, in order. (The
    /// bulk move the adoption agency, foster parenting, and fragment
    /// re-parenting need.)
    pub fn reparent_children(&mut self, node: NodeId, new_parent: NodeId) {
        if node == new_parent {
            return;
        }
        self.revision += 1;
        let kids: Vec<NodeId> = self.children(node).to_vec();
        for kid in kids {
            let (previous_sibling, next_sibling) = self.sibling_pair(kid);
            let previous_in_new = self.children(new_parent).last().copied();
            self.capture_transient_observers(kid);
            self.link_at(new_parent, kid, None);
            self.notify_observers(ObserverMutationRecord::child_list(
                node,
                vec![],
                vec![kid],
                previous_sibling,
                next_sibling,
            ));
            self.notify_observers(ObserverMutationRecord::child_list(
                new_parent,
                vec![kid],
                vec![],
                previous_in_new,
                None,
            ));
        }
        self.note_mutation(
            new_parent,
            MutationKind::ChildrenReparented { from: node, to: new_parent },
            None,
        );
    }

    /// Set an attribute, replacing any existing value. (First-
    /// duplicate-wins is a *parse* rule, enforced by the tokenizer's
    /// attribute list; the DOM API replaces.)
    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: &str) {
        let before = BeforeSnapshot::capture(self, id);
        let old_value = self.attr(id, name).map(|v| v.to_string());
        // Record 177: writing the value already present is a
        // rendering no-op — MutationObserver still fires (the
        // spec queues a record either way), but style/layout
        // dirty bits, the query revision, and form-default
        // sync are skipped. Pages that re-assert the same
        // class/style on a timer otherwise force a full
        // relayout + identical display-list submit every tick
        // (microsoft.com / worldwideweb.com churn on-box).
        if old_value.as_deref() == Some(value) {
            self.notify_observers(ObserverMutationRecord::attribute(
                id,
                name,
                old_value,
            ));
            return;
        }
        if let Some(node) = self.arena.get_mut(id) {
            match node.attrs.iter_mut().find(|(n, _)| n == name) {
                Some((_, v)) => *v = value.to_string(),
                None => node.attrs.push((name.to_string(), value.to_string())),
            }
        }
        self.note_mutation(
            id,
            MutationKind::AttributeChanged { name: name.to_string() },
            Some(before),
        );
        self.notify_observers(ObserverMutationRecord::attribute(id, name, old_value.clone()));
        // Round 2 (record 87): an `id` / `class` write moves the
        // node's index entries, and any attribute write can change
        // a selector match — invalidate cached queries.
        self.revision += 1;
        self.index_update_attr(id, name, old_value.as_deref(), Some(value));
        // Stage 13 Rec 1: an attribute write moves the control's
        // seeded default (and the live value only while clean).
        self.sync_form_default_on_attribute(id, name, true);
    }

    pub fn remove_attribute(&mut self, id: NodeId, name: &str) {
        let before = BeforeSnapshot::capture(self, id);
        let old_value = self.attr(id, name).map(|v| v.to_string());
        let mut removed = false;
        if let Some(node) = self.arena.get_mut(id) {
            let before_len = node.attrs.len();
            node.attrs.retain(|(n, _)| n != name);
            removed = node.attrs.len() != before_len;
        }
        if removed {
            self.note_mutation(
                id,
                MutationKind::AttributeRemoved { name: name.to_string() },
                Some(before),
            );
            self.notify_observers(ObserverMutationRecord::attribute(id, name, old_value.clone()));
            // Round 2 (record 87): see `set_attribute`.
            self.revision += 1;
            self.index_update_attr(id, name, old_value.as_deref(), None);
            // Stage 13 Rec 1: removing the attribute clears the
            // seeded default (live value follows only while clean).
            self.sync_form_default_on_attribute(id, name, false);
        }
    }

    /// Add attributes that are not already present (by local name).
    /// Used by the tree builder when a second `<html>` / `<body>` tag
    /// carries new attributes.
    pub fn add_attrs_if_missing(&mut self, target: NodeId, attrs: Vec<(String, String)>) {
        let before = BeforeSnapshot::capture(self, target);
        let mut added: Vec<(String, String)> = Vec::new();
        if let Some(node) = self.arena.get_mut(target) {
            for (name, value) in attrs {
                if !node.attrs.iter().any(|(n, _)| *n == name) {
                    added.push((name.clone(), value.clone()));
                    node.attrs.push((name, value));
                }
            }
        }
        // Round 2 (record 87): newly added `id` / `class`
        // attributes join the indexes; any addition can change a
        // selector match.
        if !added.is_empty() {
            self.revision += 1;
            for (name, value) in &added {
                self.index_update_attr(target, name, None, Some(value));
            }
        }
        if let Some((name, _)) = added.first().cloned() {
            self.note_mutation(target, MutationKind::AttributeChanged { name }, Some(before));
        }
        for (name, _) in added {
            self.notify_observers(ObserverMutationRecord::attribute(target, &name, None));
        }
    }

    /// Replace a text node's data — or a comment node's data
    /// (`CharacterData.data` covers both; React's flight loader
    /// flips Suspense markers by writing to comment nodes).
    pub fn set_text(&mut self, id: NodeId, data: &str) {
        let before = BeforeSnapshot::capture(self, id);
        let old_value = self
            .arena
            .get(id)
            .and_then(|n| n.text().or_else(|| n.comment()))
            .map(|v| v.to_string());
        // Record 177: same-data write — observer record only,
        // no dirty bits (see `set_attribute`).
        if old_value.as_deref() == Some(data) {
            self.notify_observers(ObserverMutationRecord::character_data(id, old_value));
            return;
        }
        // Round 2 (record 87): character data can change `:empty`
        // matching — invalidate cached queries.
        self.revision += 1;
        if let Some(Node {
            kind: NodeKind::Text(contents) | NodeKind::Comment(contents),
            ..
        }) = self.arena.get_mut(id)
        {
            *contents = data.to_string();
        }
        self.note_mutation(id, MutationKind::CharacterDataChanged, Some(before));
        self.notify_observers(ObserverMutationRecord::character_data(id, old_value));
    }

    /// Append to an existing text node (adjacent-text merging: the
    /// builder hands the tree text in chunks).
    pub fn append_to_text(&mut self, id: NodeId, data: &str) {
        self.revision += 1;
        let before = BeforeSnapshot::capture(self, id);
        let old_value = self.text(id).map(|v| v.to_string());
        if let Some(Node { kind: NodeKind::Text(contents), .. }) = self.arena.get_mut(id) {
            contents.push_str(data);
        }
        self.note_mutation(id, MutationKind::CharacterDataChanged, Some(before));
        self.notify_observers(ObserverMutationRecord::character_data(id, old_value));
    }
    // ---- form-control state (Stage 13 Rec 1) ----

    /// Whether `id` is a form control carrying live state
    /// (`input`, `textarea`, `select`).
    pub fn is_form_control(&self, id: NodeId) -> bool {
        matches!(self.tag(id), Some("input" | "textarea" | "select"))
    }

    /// The `type` attribute of an `<input>`, lowercased, defaulting
    /// to `"text"` (missing or empty `type` is `text` per HTML).
    pub fn input_type(&self, id: NodeId) -> String {
        self.attr(id, "type")
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "text".to_string())
    }

    /// Whether the control is disabled: its own `disabled`
    /// attribute, or a `disabled` `<fieldset>` ancestor.
    pub fn is_control_disabled(&self, id: NodeId) -> bool {
        if self.attr(id, "disabled").is_some() {
            return true;
        }
        let mut cur = self.get(id).and_then(|n| n.parent);
        while let Some(n) = cur {
            if self.tag(n) == Some("fieldset") && self.attr(n, "disabled").is_some() {
                return true;
            }
            cur = self.get(n).and_then(|n| n.parent);
        }
        false
    }

    /// The concatenated descendant text of `id` (element text
    /// content, no markup) — the textarea RCDATA default and the
    /// `<option>` value fallback.
    pub fn descendant_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        let mut stack: Vec<NodeId> = self.children(id).to_vec();
        stack.reverse();
        while let Some(n) = stack.pop() {
            match self.get(n).map(|node| &node.kind) {
                Some(NodeKind::Text(t)) => out.push_str(t),
                Some(NodeKind::Element { .. }) => {
                    let mut kids = self.children(n).to_vec();
                    kids.reverse();
                    stack.extend(kids);
                }
                _ => {}
            }
        }
        out
    }

    /// An `<option>`'s value: its `value` attribute, else its
    /// text with whitespace stripped and collapsed (HTML §4.10.9).
    pub fn option_value(&self, id: NodeId) -> String {
        if let Some(v) = self.attr(id, "value") {
            return v.to_string();
        }
        self.descendant_text(id)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A `<select>`'s `<option>` descendants in tree order
    /// (including options inside `<optgroup>`).
    pub fn select_options(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.children(id).to_vec();
        stack.reverse();
        while let Some(n) = stack.pop() {
            match self.tag(n) {
                Some("option") => out.push(n),
                Some(_) => {
                    let mut kids = self.children(n).to_vec();
                    kids.reverse();
                    stack.extend(kids);
                }
                None => {}
            }
        }
        out
    }

    /// The seeded state for a control, computed purely from its
    /// attributes / children — the same rule the parser's
    /// last-`selected`-wins resolution uses (`builder.rs`), reused
    /// here so `reset()` restores from seeded defaults without
    /// re-parsing. `None` for non-controls / stale keys.
    fn compute_form_defaults(&self, id: NodeId) -> Option<FormControlState> {
        let tag = self.tag(id)?;
        match tag {
            "input" => {
                let ty = self.input_type(id);
                let default_value = match ty.as_str() {
                    "checkbox" | "radio" => {
                        self.attr(id, "value").unwrap_or("on").to_string()
                    }
                    _ => self.attr(id, "value").unwrap_or("").to_string(),
                };
                let default_checked = self.attr(id, "checked").is_some();
                let len = default_value.chars().count();
                Some(FormControlState {
                    value: default_value.clone(),
                    default_value,
                    value_dirty: false,
                    checked: default_checked,
                    default_checked,
                    checked_dirty: false,
                    selected_index: -1,
                    default_selected_index: -1,
                    caret: len,
                    selection_start: len,
                    selection_end: len,
                })
            }
            "textarea" => {
                let default_value = self.descendant_text(id);
                let len = default_value.chars().count();
                Some(FormControlState {
                    value: default_value.clone(),
                    default_value,
                    value_dirty: false,
                    checked: false,
                    default_checked: false,
                    checked_dirty: false,
                    selected_index: -1,
                    default_selected_index: -1,
                    caret: len,
                    selection_start: len,
                    selection_end: len,
                })
            }
            "select" => {
                let options = self.select_options(id);
                // Last `selected` wins, else the first option (the
                // builder's `update_selectedcontent` rule); no
                // options means -1.
                let default_selected_index = if options.is_empty() {
                    -1
                } else {
                    options
                        .iter()
                        .rposition(|&o| self.attr(o, "selected").is_some())
                        .map(|i| i as i64)
                        .unwrap_or(0)
                };
                let default_value = if default_selected_index >= 0 {
                    self.option_value(options[default_selected_index as usize])
                } else {
                    String::new()
                };
                Some(FormControlState {
                    value: default_value.clone(),
                    default_value,
                    value_dirty: false,
                    checked: false,
                    default_checked: false,
                    checked_dirty: false,
                    selected_index: default_selected_index,
                    default_selected_index,
                    caret: 0,
                    selection_start: 0,
                    selection_end: 0,
                })
            }
            _ => None,
        }
    }

    /// Live state for a control, seeding it from the defaults on
    /// first access. `None` for non-controls / stale keys.
    pub fn form_state_mut(&mut self, id: NodeId) -> Option<&mut FormControlState> {
        if !self.is_form_control(id) {
            return None;
        }
        if !self.form_states.contains_key(&id)
            && let Some(seed) = self.compute_form_defaults(id) {
                self.form_states.insert(id, seed);
            }
        self.form_states.get_mut(&id)
    }

    /// Live state for a control, if already seeded. Prefer the
    /// `form_*` accessors below, which fall back to the computed
    /// defaults without mutating.
    pub fn form_state(&self, id: NodeId) -> Option<&FormControlState> {
        self.form_states.get(&id)
    }

    /// Live value of a control (seeded default when never touched).
    pub fn form_value(&self, id: NodeId) -> Option<String> {
        if let Some(s) = self.form_states.get(&id) {
            return Some(s.value.clone());
        }
        self.compute_form_defaults(id).map(|s| s.value)
    }

    /// Default (parse-time) value of a control.
    pub fn form_default_value(&self, id: NodeId) -> Option<String> {
        if let Some(s) = self.form_states.get(&id) {
            return Some(s.default_value.clone());
        }
        self.compute_form_defaults(id).map(|s| s.default_value)
    }

    /// Whether the control's live value differs from its default
    /// by user/script action (the dirty-value flag).
    pub fn form_value_dirty(&self, id: NodeId) -> bool {
        self.form_states
            .get(&id)
            .map(|s| s.value_dirty)
            .unwrap_or(false)
    }

    /// Live checkedness of a checkbox / radio.
    pub fn form_checked(&self, id: NodeId) -> Option<bool> {
        if let Some(s) = self.form_states.get(&id) {
            return Some(s.checked);
        }
        self.compute_form_defaults(id).map(|s| s.checked)
    }

    /// Live selected index of a `<select>` (`-1` = no options).
    pub fn form_selected_index(&self, id: NodeId) -> Option<i64> {
        if let Some(s) = self.form_states.get(&id) {
            return Some(s.selected_index);
        }
        self.compute_form_defaults(id)
            .map(|s| s.selected_index)
    }

    /// Caret offset (chars) of a text control.
    pub fn form_caret(&self, id: NodeId) -> Option<usize> {
        if let Some(s) = self.form_states.get(&id) {
            return Some(s.caret);
        }
        self.compute_form_defaults(id).map(|s| s.caret)
    }

    /// Selection range `[start, end)` of a text control.
    pub fn form_selection(&self, id: NodeId) -> Option<(usize, usize)> {
        if let Some(s) = self.form_states.get(&id) {
            return Some((s.selection_start, s.selection_end));
        }
        self.compute_form_defaults(id)
            .map(|s| (s.selection_start, s.selection_end))
    }

    /// Set the live value (typing or the IDL `.value` setter):
    /// marks the value dirty and collapses the selection to the
    /// end of the new value.
    pub fn set_form_value(&mut self, id: NodeId, value: &str) -> bool {
        let Some(state) = self.form_state_mut(id) else {
            return false;
        };
        state.value = value.to_string();
        state.value_dirty = true;
        let len = value.chars().count();
        state.caret = len;
        state.selection_start = len;
        state.selection_end = len;
        true
    }

    /// Set the live checkedness (click or the IDL `.checked`
    /// setter): marks the checked flag dirty.
    pub fn set_form_checked(&mut self, id: NodeId, checked: bool) -> bool {
        let Some(state) = self.form_state_mut(id) else {
            return false;
        };
        state.checked = checked;
        state.checked_dirty = true;
        true
    }

    /// Set the selected index of a `<select>` (clamped to the
    /// option range; `-1` only when there are no options) and
    /// sync the live value to the selected option's value.
    pub fn set_form_selected_index(&mut self, id: NodeId, index: i64) -> bool {
        if self.tag(id) != Some("select") {
            return false;
        }
        let options = self.select_options(id);
        // `-1` deselects (the option's `selected = false` path);
        // any other negative index clamps to the first option.
        let clamped = if index < 0 || options.is_empty() {
            -1
        } else {
            index.clamp(0, options.len() as i64 - 1)
        };
        let value = if clamped >= 0 {
            self.option_value(options[clamped as usize])
        } else {
            String::new()
        };
        let Some(state) = self.form_state_mut(id) else {
            return false;
        };
        state.selected_index = clamped;
        state.value = value;
        true
    }

    /// Set the caret / selection of a text control (clamped to
    /// the value length, in chars).
    pub fn set_form_selection(&mut self, id: NodeId, start: usize, end: usize) -> bool {
        let len = self
            .form_value(id)
            .map(|v| v.chars().count())
            .unwrap_or(0);
        let Some(state) = self.form_state_mut(id) else {
            return false;
        };
        let (start, end) = (start.min(len), end.min(len));
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        state.selection_start = start;
        state.selection_end = end;
        state.caret = end;
        true
    }

    /// Insert `text` at the caret (replacing any selection) and
    /// return the new caret offset — the text-editing primitive
    /// the renderer drives from dispatched keys (Stage 13 Rec 4).
    /// Honours `maxlength` (the attribute caps the value length).
    pub fn insert_form_text(&mut self, id: NodeId, text: &str) -> Option<usize> {
        let max = self
            .attr(id, "maxlength")
            .and_then(|m| m.parse::<usize>().ok());
        let (value, start, end) = {
            let state = self.form_state_mut(id)?;
            (state.value.clone(), state.selection_start, state.selection_end)
        };
        let mut chars: Vec<char> = value.chars().collect();
        let (start, end) = (start.min(chars.len()), end.min(chars.len()));
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        chars.splice(start..end, text.chars());
        if let Some(max) = max {
            chars.truncate(max);
        }
        let new_value: String = chars.iter().collect();
        let caret = (start + text.chars().count()).min(new_value.chars().count());
        let state = self.form_state_mut(id)?;
        state.value = new_value;
        state.value_dirty = true;
        state.caret = caret;
        state.selection_start = caret;
        state.selection_end = caret;
        Some(caret)
    }

    /// Delete the selection, or the char before the caret
    /// (`backspace`) / after it (`delete`). Returns the new caret.
    pub fn delete_form_text(&mut self, id: NodeId, backspace: bool) -> Option<usize> {
        let (value, start, end) = {
            let state = self.form_state_mut(id)?;
            (
                state.value.clone(),
                state.selection_start,
                state.selection_end,
            )
        };
        let mut chars: Vec<char> = value.chars().collect();
        let caret = if start != end {
            let (s, e) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            chars.drain(s.min(chars.len())..e.min(chars.len()));
            s.min(chars.len())
        } else if backspace {
            if start == 0 {
                return Some(0);
            }
            chars.remove(start - 1);
            start - 1
        } else {
            if start >= chars.len() {
                return Some(chars.len());
            }
            chars.remove(start);
            start
        };
        let new_value: String = chars.iter().collect();
        let state = self.form_state_mut(id)?;
        state.value = new_value;
        state.value_dirty = true;
        state.caret = caret;
        state.selection_start = caret;
        state.selection_end = caret;
        Some(caret)
    }

    /// The form that owns `id`: the nearest `<form>` ancestor, or
    /// the `<form>` named by the control's `form` attribute (by
    /// `id`, document order). `None` for controls outside any form.
    pub fn form_owner(&self, id: NodeId) -> Option<NodeId> {
        if let Some(form_id) = self.attr(id, "form") {
            let form_id = form_id.to_string();
            if let Some(root) = self.root() {
                let mut stack = vec![root];
                while let Some(n) = stack.pop() {
                    if self.tag(n) == Some("form")
                        && self.attr(n, "id") == Some(form_id.as_str())
                    {
                        return Some(n);
                    }
                    stack.extend(self.children(n).iter().rev());
                }
            }
        }
        let mut cur = self.get(id).and_then(|n| n.parent);
        while let Some(n) = cur {
            if self.tag(n) == Some("form") {
                return Some(n);
            }
            cur = self.get(n).and_then(|n| n.parent);
        }
        None
    }

    /// All form controls owned by `form_id`, in document order.
    pub fn form_controls(&self, form_id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        // Pre-order walk of the form subtree.
        let mut order: Vec<NodeId> = Vec::new();
        let mut stack: Vec<NodeId> = vec![form_id];
        while let Some(n) = stack.pop() {
            order.push(n);
            let mut kids = self.children(n).to_vec();
            kids.reverse();
            stack.extend(kids);
        }
        for n in order {
            // `form.elements` includes buttons too (they carry no
            // live value state, but they are listed controls).
            let listed = self.is_form_control(n) || self.tag(n) == Some("button");
            if n != form_id && listed && self.form_owner(n) == Some(form_id) {
                out.push(n);
            }
        }
        // Controls outside the subtree whose `form` attribute names
        // this form: scan the whole document in order.
        if let Some(form_id_attr) = self.attr(form_id, "id").map(|s| s.to_string())
            && let Some(root) = self.root() {
                let mut all: Vec<NodeId> = Vec::new();
                let mut s = vec![root];
                while let Some(n) = s.pop() {
                    all.push(n);
                    let mut kids = self.children(n).to_vec();
                    kids.reverse();
                    s.extend(kids);
                }
                for n in all {
                    let listed = self.is_form_control(n) || self.tag(n) == Some("button");
                    if listed
                        && self.attr(n, "form") == Some(form_id_attr.as_str())
                        && !out.contains(&n)
                    {
                        out.push(n);
                    }
                }
            }
        out
    }

    /// Reset every control of a form to its seeded default and
    /// clear the dirty flags (Stage 13 Rec 1): `reset()` restores
    /// from the seeded defaults, never by re-parsing.
    pub fn reset_form(&mut self, form_id: NodeId) {
        for control in self.form_controls(form_id) {
            if let Some(seed) = self.compute_form_defaults(control) {
                self.form_states.insert(control, seed);
            }
        }
    }

    /// The submission entry list for a form (Stage 13 Rec 6):
    /// `(name, value)` for successful controls only — a control
    /// needs a non-empty `name`, must not be disabled, and
    /// unchecked checkboxes / radios are excluded; `type=submit`
    /// / `image` / `button` / `reset` / `file` never submit (the
    /// submitter itself contributes its name/value when it is a
    /// submit button with a name). Selects contribute the selected
    /// option's value.
    pub fn form_entries(
        &self,
        form_id: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for control in self.form_controls(form_id) {
            let Some(name) = self.attr(control, "name") else {
                continue;
            };
            if name.is_empty() || self.is_control_disabled(control) {
                continue;
            }
            match self.tag(control) {
                Some("input") => {
                    let ty = self.input_type(control);
                    match ty.as_str() {
                        "checkbox" | "radio" => {
                            if self.form_checked(control).unwrap_or(false) {
                                out.push((
                                    name.to_string(),
                                    self.form_value(control).unwrap_or_default(),
                                ));
                            }
                        }
                        "submit" | "image" | "button" | "reset" | "file" => {
                            if Some(control) == submitter
                                && (ty == "submit" || ty == "image")
                            {
                                out.push((
                                    name.to_string(),
                                    self.form_value(control).unwrap_or_default(),
                                ));
                            }
                        }
                        _ => {
                            out.push((
                                name.to_string(),
                                self.form_value(control).unwrap_or_default(),
                            ));
                        }
                    }
                }
                Some("textarea") => {
                    out.push((
                        name.to_string(),
                        self.form_value(control).unwrap_or_default(),
                    ));
                }
                Some("select") => {
                    if let Some(idx) = self.form_selected_index(control)
                        && idx >= 0 {
                            out.push((
                                name.to_string(),
                                self.form_value(control).unwrap_or_default(),
                            ));
                        }
                }
                Some("button")
                    if Some(control) == submitter => {
                        let ty = self
                            .attr(control, "type")
                            .map(|t| t.to_ascii_lowercase())
                            .unwrap_or_else(|| "submit".to_string());
                        if ty == "submit" {
                            out.push((
                                name.to_string(),
                                self.attr(control, "value").unwrap_or("").to_string(),
                            ));
                        }
                    }
                _ => {}
            }
        }
        out
    }

    /// Keep a control's seeded defaults in sync when a content
    /// attribute changes (Stage 13 Rec 1/5): `setAttribute('value',
    /// …)` moves the *default* and — only while the value is not
    /// dirty — the live value; `checked` / `selected` behave the
    /// same for their flags. Called from `set_attribute` /
    /// `remove_attribute` after the attribute write.
    fn sync_form_default_on_attribute(&mut self, id: NodeId, name: &str, present: bool) {
        if self.tag(id) == Some("option") {
            // A selected-attribute change re-resolves the owning
            // select's default + live index (last-selected-wins).
            if name == "selected" {
                let mut cur = self.get(id).and_then(|n| n.parent);
                while let Some(n) = cur {
                    if self.tag(n) == Some("select") {
                        let options = self.select_options(n);
                        let idx = if options.is_empty() {
                            -1
                        } else {
                            options
                                .iter()
                                .rposition(|&o| self.attr(o, "selected").is_some())
                                .map(|i| i as i64)
                                .unwrap_or(0)
                        };
                        let value = if idx >= 0 {
                            self.option_value(options[idx as usize])
                        } else {
                            String::new()
                        };
                        if let Some(state) = self.form_states.get_mut(&n) {
                            state.default_selected_index = idx;
                            state.selected_index = idx;
                            state.value = value;
                        } else if let Some(mut seed) = self.compute_form_defaults(n) {
                            seed.default_selected_index = idx;
                            seed.selected_index = idx;
                            seed.value = value.clone();
                            seed.default_value = value;
                            self.form_states.insert(n, seed);
                        }
                        break;
                    }
                    cur = self.get(n).and_then(|n| n.parent);
                }
            }
            return;
        }
        if !self.is_form_control(id) {
            return;
        }
        match (self.tag(id), name) {
            (Some("input"), "value") => {
                let new_default = if present {
                    self.attr(id, "value").unwrap_or("").to_string()
                } else {
                    String::new()
                };
                let _ = self.form_state_mut(id);
                if let Some(state) = self.form_states.get_mut(&id) {
                    state.default_value = new_default.clone();
                    if !state.value_dirty {
                        state.value = new_default;
                        let len = state.value.chars().count();
                        state.caret = len;
                        state.selection_start = len;
                        state.selection_end = len;
                    }
                }
            }
            (Some("input"), "checked") => {
                let _ = self.form_state_mut(id);
                if let Some(state) = self.form_states.get_mut(&id) {
                    state.default_checked = present;
                    if !state.checked_dirty {
                        state.checked = present;
                    }
                }
            }
            (Some("textarea"), "value") => {
                let new_default = if present {
                    self.attr(id, "value").unwrap_or("").to_string()
                } else {
                    self.descendant_text(id)
                };
                let _ = self.form_state_mut(id);
                if let Some(state) = self.form_states.get_mut(&id) {
                    state.default_value = new_default.clone();
                    if !state.value_dirty {
                        state.value = new_default;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Parse HTML text into a [`Dom`]. Lenient by design: this never
/// fails; malformed input is recovered per the WHATWG tree-construction
/// algorithm and parse errors are recorded in the builder stats (see
/// [`parse_detailed`]) rather than being fatal.
pub fn parse(html: &str) -> Dom {
    parse_detailed(html).dom
}

/// Like [`parse`], but also returns the side maps the `Dom` shape
/// itself cannot hold (qualified names, full namespaced attributes,
/// `<template>` contents), the quirks mode, parse-error stats, and the
/// [`DomEvent`]s observed during the parse.
pub fn parse_detailed(html: &str) -> ParseOutput {
    parse_detailed_with_opts(html, true)
}

/// Strip exactly one leading U+FEFF (byte-order mark) from a document's
/// input, per WHATWG HTML §13.2.3: a UTF-8 BOM at the very start of the
/// input stream is dropped before tokenizing. Without this the BOM
/// becomes a character token in "initial" mode — the doctype is dropped
/// and the document lands in quirks mode. Only ONE is stripped: a
/// second U+FEFF is content, not a BOM. Fragments never strip (see
/// `parse_fragment`): a BOM inside `document.write` / `innerHTML`
/// input is an ordinary character.
fn strip_leading_bom(html: &str) -> &str {
    html.strip_prefix('\u{FEFF}').unwrap_or(html)
}

/// Like [`parse_detailed`], with scripting on/off (controls
/// `<noscript>` parsing; the html5lib-tests corpus runs each test in
/// both modes unless restricted).
pub fn parse_detailed_with_opts(html: &str, scripting_enabled: bool) -> ParseOutput {
    builder::parse_document_with(strip_leading_bom(html), scripting_enabled)
}

/// Parse an HTML fragment in the context of an element named
/// `context_tag` (namespace `context_ns`: `"svg"`, `"math"`/MathML, or
/// `None` for HTML). Returns the document plus the context element,
/// with the fragment's top-level nodes under it — the `innerHTML`
/// seam (Stage 7).
///
/// Scripts the fragment creates are **inert**: they exist as
/// `<script>` elements in the fragment DOM, but they must never
/// execute and are never routed to any script queue
/// (`ParseOutput::scripts_inert` is true for fragment parses).
/// The bindings layer's `set_inner_html` relies on this — it may
/// move the fragment's nodes into the live document, but it must
/// not execute a fragment script.
pub fn parse_fragment(
    html: &str,
    context_tag: &str,
    context_ns: Option<&str>,
) -> (Dom, NodeId) {
    let (out, ctx) = parse_fragment_detailed(html, context_tag, context_ns, true);
    (out.dom, ctx)
}

/// Like [`parse_fragment`], with scripting control and full output.
pub fn parse_fragment_detailed(
    html: &str,
    context_tag: &str,
    context_ns: Option<&str>,
    scripting_enabled: bool,
) -> (ParseOutput, NodeId) {
    builder::parse_fragment_with(html, context_tag, context_ns, scripting_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First element descendant of `id` with the given tag, depth-first.
    fn find_tag(dom: &Dom, id: NodeId, tag: &str) -> Option<NodeId> {
        for &child in dom.children(id) {
            if dom.tag(child) == Some(tag) {
                return Some(child);
            }
            if let Some(found) = find_tag(dom, child, tag) {
                return Some(found);
            }
        }
        None
    }

    /// All element descendants with the given tag, depth-first.
    fn find_all_tags(dom: &Dom, id: NodeId, tag: &str, out: &mut Vec<NodeId>) {
        for &child in dom.children(id) {
            if dom.tag(child) == Some(tag) {
                out.push(child);
            }
            find_all_tags(dom, child, tag, out);
        }
    }

    /// Concatenated text of a node's subtree.
    fn text_content(dom: &Dom, id: NodeId) -> String {
        let mut s = String::new();
        if let Some(t) = dom.text(id) {
            s.push_str(t);
        }
        for &child in dom.children(id) {
            s.push_str(&text_content(dom, child));
        }
        s
    }


    // ---- Shadow DOM completion: declarative + manual ----

    #[test]
    fn declarative_shadow_root_attaches_and_template_is_removed() {
        let dom = parse(
            r#"<x-card id="c"><template shadowrootmode="open" shadowrootdelegatesfocus><p>inside</p><slot></slot></template><span>light</span></x-card><div id="d"><template shadowrootmode="closed"><b>hidden</b></template></div><input id="i"><template shadowrootmode="open"><p>orphan</p></template>"#,
        );
        let root = dom.root().unwrap();
        let card = find_tag(&dom, root, "x-card").unwrap();
        let shadow = dom.shadow_root(card).expect("declarative root");
        assert_eq!(dom.shadow_mode(shadow), Some(ShadowMode::Open));
        assert!(dom.shadow_options(shadow).unwrap().delegates_focus);
        assert_eq!(text_content(&dom, shadow), "inside");
        // Template gone from light DOM; light child stays.
        assert!(find_tag(&dom, card, "template").is_none());
        assert_eq!(text_content(&dom, card), "light");
        // Slot projects the light child.
        let slot = find_tag(&dom, shadow, "slot").unwrap();
        assert_eq!(dom.assigned_nodes(slot).len(), 1);
        // Closed declarative on a div.
        let div = find_tag(&dom, root, "div").unwrap();
        let closed = dom.shadow_root(div).expect("closed root");
        assert_eq!(dom.shadow_mode(closed), Some(ShadowMode::Closed));
        // Template whose parent (body) already... body is a valid
        // host, so the stray template attaches to body. (Spec:
        // any valid host parent works.)
        let body = find_tag(&dom, root, "body").unwrap();
        assert!(dom.shadow_root(body).is_some());
    }

    #[test]
    fn declarative_shadow_invalid_mode_and_second_root_stay_template() {
        let dom = parse(
            r#"<x-a><template shadowrootmode="ajar"><p>x</p></template></x-a><x-b><template shadowrootmode="open"><p>one</p></template><template shadowrootmode="open"><p>two</p></template></x-b>"#,
        );
        let root = dom.root().unwrap();
        let a = find_tag(&dom, root, "x-a").unwrap();
        assert!(dom.shadow_root(a).is_none());
        assert!(find_tag(&dom, a, "template").is_some());
        let b = find_tag(&dom, root, "x-b").unwrap();
        let shadow = dom.shadow_root(b).expect("first wins");
        assert_eq!(text_content(&dom, shadow), "one");
        assert!(find_tag(&dom, b, "template").is_some(), "second stays");
    }

    #[test]
    fn declarative_nested_shadow_roots() {
        let dom = parse(
            r#"<x-outer><template shadowrootmode="open"><x-inner><template shadowrootmode="open"><p>deep</p></template></x-inner></template></x-outer>"#,
        );
        let root = dom.root().unwrap();
        let outer = find_tag(&dom, root, "x-outer").unwrap();
        let outer_root = dom.shadow_root(outer).expect("outer root");
        let inner = find_tag(&dom, outer_root, "x-inner").unwrap();
        let inner_root = dom.shadow_root(inner).expect("inner root");
        assert_eq!(text_content(&dom, inner_root), "deep");
    }

    #[test]
    fn manual_slot_assignment_assign_and_errors() {
        let mut dom = parse(r#"<x-m><span id="a">A</span><span id="b">B</span></x-m><p id="outside">O</p>"#);
        let root = dom.root().unwrap();
        let host = find_tag(&dom, root, "x-m").unwrap();
        let shadow = dom
            .attach_shadow_with_options(
                host,
                ShadowRootOptions {
                    slot_assignment: SlotAssignmentMode::Manual,
                    ..ShadowRootOptions::new(ShadowMode::Open)
                },
            )
            .unwrap();
        let slot = dom.create_element("slot");
        dom.append_child(shadow, slot);
        let slot2 = dom.create_element("slot");
        dom.append_child(shadow, slot2);
        // Nothing assigned until assign() runs (slot attr ignored).
        assert!(dom.assigned_nodes(slot).is_empty());
        let a = find_tag(&dom, host, "span").unwrap();
        let spans: Vec<NodeId> = dom.children(host).to_vec();
        let b = spans[1];
        dom.assign_slot(slot, &[b, a]).unwrap();
        assert_eq!(dom.assigned_nodes(slot), vec![b, a]);
        assert_eq!(dom.assigned_slot(a), Some(slot));
        // Reassigning moves the node to the other slot.
        dom.assign_slot(slot2, &[a]).unwrap();
        assert_eq!(dom.assigned_nodes(slot), vec![b]);
        assert_eq!(dom.assigned_nodes(slot2), vec![a]);
        // Non-host-child refuses the whole call.
        let outside = find_tag(&dom, root, "p").unwrap();
        assert_eq!(
            dom.assign_slot(slot, &[outside]),
            Err(AssignSlotError::NotFound)
        );
        assert_eq!(dom.assigned_nodes(slot), vec![b]);
        // Removing a light child unassigns it.
        dom.remove_from_parent(b);
        assert!(dom.assigned_nodes(slot).is_empty());
    }

    #[test]
    fn assign_on_named_root_is_not_supported() {
        let mut dom = parse(r#"<x-n><span>A</span></x-n>"#);
        let root = dom.root().unwrap();
        let host = find_tag(&dom, root, "x-n").unwrap();
        let shadow = dom.attach_shadow(host, ShadowMode::Open).unwrap();
        let slot = dom.create_element("slot");
        dom.append_child(shadow, slot);
        let span = find_tag(&dom, host, "span").unwrap();
        assert_eq!(
            dom.assign_slot(slot, &[span]),
            Err(AssignSlotError::NotSupported)
        );
    }

    // ---- Stage 15 (M7 Phase 1, Rec 1): namespace threading ----

    #[test]
    fn parse_threads_svg_namespace_onto_arena_nodes() {
        let dom = parse(
            r#"<svg viewBox="0 0 10 10"><path d="M0 0h10"/><foreignObject><div>hi</div></foreignObject></svg>"#,
        );
        let root = dom.root().unwrap();
        let svg = find_tag(&dom, root, "svg").unwrap();
        assert_eq!(dom.namespace(svg), Some(NS_SVG));
        assert!(dom.is_svg(svg));
        let path = find_tag(&dom, root, "path").unwrap();
        assert_eq!(dom.namespace(path), Some(NS_SVG));
        // Inside <foreignObject> content is HTML again.
        let div = find_tag(&dom, root, "div").unwrap();
        assert_eq!(dom.namespace(div), Some(""));
        assert!(!dom.is_svg(div));
        // A plain HTML element is HTML-namespaced.
        let body = find_tag(&dom, root, "body").unwrap();
        assert_eq!(dom.namespace(body), Some(""));
    }

    #[test]
    fn parse_threads_mathml_namespace() {
        let dom = parse(r#"<math><mi>x</mi></math>"#);
        let root = dom.root().unwrap();
        let math = find_tag(&dom, root, "math").unwrap();
        assert_eq!(dom.namespace(math), Some(NS_MATHML));
        let mi = find_tag(&dom, root, "mi").unwrap();
        assert_eq!(dom.namespace(mi), Some(NS_MATHML));
    }

    #[test]
    fn create_element_ns_sets_namespace_and_create_element_does_not() {
        let mut dom = Dom::new();
        let svg = dom.create_element_ns(NS_SVG, "svg");
        assert_eq!(dom.namespace(svg), Some(NS_SVG));
        assert!(dom.is_svg(svg));
        let div = dom.create_element("div");
        assert_eq!(dom.namespace(div), Some(""));
        // Arbitrary namespaces round-trip (createElementNS accepts
        // any URI, not just the known three).
        let custom = dom.create_element_ns("https://example.com/ns", "x-thing");
        assert_eq!(dom.namespace(custom), Some("https://example.com/ns"));
    }

    #[test]
    fn form_state_seeded_from_attributes() {
        let dom = parse(
            r#"<form><input name="q" value="hello"><input type="checkbox" name="c" checked><textarea name="t">dflt</textarea></form>"#,
        );
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        let mut inputs = Vec::new();
        find_all_tags(&dom, form, "input", &mut inputs);
        assert_eq!(dom.form_value(inputs[0]).as_deref(), Some("hello"));
        assert_eq!(dom.form_default_value(inputs[0]).as_deref(), Some("hello"));
        assert!(!dom.form_value_dirty(inputs[0]));
        assert_eq!(dom.form_checked(inputs[1]), Some(true));
        let ta = find_tag(&dom, form, "textarea").unwrap();
        assert_eq!(dom.form_value(ta).as_deref(), Some("dflt"));
        assert_eq!(dom.form_owner(inputs[0]), Some(form));
    }

    #[test]
    fn dirty_value_survives_set_attribute_and_reset_restores() {
        let mut dom = parse(r#"<form><input name="q" value="orig"></form>"#);
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        let input = find_tag(&dom, form, "input").unwrap();
        assert!(dom.set_form_value(input, "typed"));
        assert!(dom.form_value_dirty(input));
        // setAttribute moves the default only — the typed value stands.
        dom.set_attribute(input, "value", "attr-change");
        assert_eq!(dom.form_value(input).as_deref(), Some("typed"));
        assert_eq!(dom.form_default_value(input).as_deref(), Some("attr-change"));
        // reset() restores from the (new) seeded default.
        dom.reset_form(form);
        assert_eq!(dom.form_value(input).as_deref(), Some("attr-change"));
        assert!(!dom.form_value_dirty(input));
    }

    #[test]
    fn clean_value_follows_set_attribute() {
        let mut dom = parse(r#"<form><input name="q" value="a"></form>"#);
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        let input = find_tag(&dom, form, "input").unwrap();
        dom.set_attribute(input, "value", "b");
        assert_eq!(dom.form_value(input).as_deref(), Some("b"));
        dom.remove_attribute(input, "value");
        assert_eq!(dom.form_value(input).as_deref(), Some(""));
    }

    #[test]
    fn select_last_selected_wins_and_entries_use_selected() {
        let mut dom = parse(
            r#"<form><select name="s"><option value="a">A</option><option value="b" selected>B</option><option value="c" selected>C</option></select></form>"#,
        );
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        let select = find_tag(&dom, form, "select").unwrap();
        assert_eq!(dom.form_selected_index(select), Some(2));
        assert_eq!(dom.form_value(select).as_deref(), Some("c"));
        assert_eq!(dom.form_entries(form, None), vec![("s".to_string(), "c".to_string())]);
        assert!(dom.set_form_selected_index(select, 0));
        assert_eq!(dom.form_value(select).as_deref(), Some("a"));
        dom.reset_form(form);
        assert_eq!(dom.form_selected_index(select), Some(2));
    }

    #[test]
    fn form_entries_successful_controls_only() {
        let dom = parse(
            r#"<form><input name="a" value="1"><input name="b" value="2" disabled><input name="c"><input type="checkbox" name="d" value="yes" checked><input type="checkbox" name="e" value="yes"><input type="submit" name="go" value="Go"></form>"#,
        );
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        // No submitter: the submit button contributes nothing.
        assert_eq!(
            dom.form_entries(form, None),
            vec![
                ("a".to_string(), "1".to_string()),
                ("c".to_string(), "".to_string()),
                ("d".to_string(), "yes".to_string()),
            ]
        );
        let mut submits = Vec::new();
        find_all_tags(&dom, form, "input", &mut submits);
        let submit = *submits.last().unwrap();
        let mut entries = dom.form_entries(form, Some(submit));
        assert_eq!(entries.pop(), Some(("go".to_string(), "Go".to_string())));
    }

    #[test]
    fn form_text_editing_insert_and_delete() {
        let mut dom = parse(r#"<form><input name="q" value="ab"></form>"#);
        let root = dom.root().unwrap();
        let form = find_tag(&dom, root, "form").unwrap();
        let input = find_tag(&dom, form, "input").unwrap();
        assert_eq!(dom.insert_form_text(input, "c"), Some(3));
        assert_eq!(dom.form_value(input).as_deref(), Some("abc"));
        assert_eq!(dom.delete_form_text(input, true), Some(2));
        assert_eq!(dom.form_value(input).as_deref(), Some("ab"));
        assert!(dom.set_form_selection(input, 1, 1));
        assert_eq!(dom.insert_form_text(input, "X"), Some(2));
        assert_eq!(dom.form_value(input).as_deref(), Some("aXb"));
    }

    fn assert_sync<T: Sync>() {}
    fn assert_send<T: Send>() {}

    #[test]
    fn dom_is_send_and_sync() {
        // The per-tab worker thread owns the parser while other
        // threads read the Dom: Dom must stay Sync (the assertion
        // also lives in pluto-layout's tests).
        assert_sync::<Dom>();
        assert_send::<Dom>();
        assert_sync::<NodeId>();
    }

    const EXAMPLE_COM: &str = r#"<!doctype html>
<html>
<head>
    <title>Example Domain</title>
    <meta charset="utf-8" />
    <meta http-equiv="Content-type" content="text/html; charset=utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <style type="text/css">
    body {
        background-color: #f0f0f2;
        margin: 0;
        padding: 0;
    }
    div {
        width: 600px;
        margin: 5em auto;
        padding: 2em;
        background-color: #fdfdff;
    }
    a:link, a:visited {
        color: #38488f;
    }
    </style>
</head>
<body>
<div>
    <h1>Example Domain</h1>
    <p>This domain is for use in illustrative examples in documents. You may use this
    domain in literature without prior coordination or asking for permission.</p>
    <p><a href="https://www.iana.org/domains/example">More information...</a></p>
</div>
</body>
</html>"#;

    #[test]
    fn parses_example_com_document() {
        let dom = parse(EXAMPLE_COM);
        let root = dom.root().unwrap();
        let html = find_tag(&dom, root, "html").expect("html element");
        let head = find_tag(&dom, html, "head").expect("head element");
        let body = find_tag(&dom, html, "body").expect("body element");
        assert_eq!(text_content(&dom, find_tag(&dom, head, "title").unwrap()), "Example Domain");
        let h1 = find_tag(&dom, body, "h1").expect("h1");
        assert_eq!(text_content(&dom, h1), "Example Domain");
        let link = find_tag(&dom, body, "a").expect("link");
        assert_eq!(
            dom.attr(link, "href"),
            Some("https://www.iana.org/domains/example")
        );
        assert_eq!(text_content(&dom, link), "More information...");
        // The <style> block is raw text, not parsed as elements.
        let style = find_tag(&dom, head, "style").expect("style");
        assert!(text_content(&dom, style).contains("background-color: #f0f0f2"));
        assert!(find_tag(&dom, style, "body").is_none());
        // <meta> is void: no children, and the title still follows it.
        let meta = find_tag(&dom, head, "meta").expect("meta");
        assert!(dom.children(meta).is_empty());
        // Conforming doctype -> standards mode, and the doctype node
        // itself is a child of the document.
        assert_eq!(dom.quirks_mode(), QuirksMode::NoQuirks);
        let dt = dom.doctype().expect("doctype node");
        assert!(matches!(
            dom.get(dt).map(|n| &n.kind),
            Some(NodeKind::Doctype { name, .. }) if name == "html"
        ));
    }

    #[test]
    fn void_elements_comments_and_whitespace() {
        let dom = parse("<br><img src=x><!-- a comment --><p>a</p>   <p>b</p>");
        let root = dom.root().unwrap();
        let mut ps = Vec::new();
        find_all_tags(&dom, root, "p", &mut ps);
        assert_eq!(ps.len(), 2);
        assert_eq!(text_content(&dom, ps[0]), "a");
        let br = find_tag(&dom, root, "br").expect("br");
        assert!(dom.children(br).is_empty());
        let img = find_tag(&dom, root, "img").expect("img");
        assert_eq!(dom.attr(img, "src"), Some("x"));
        // Comments are real nodes now (the old parser skipped them).
        let body = find_tag(&dom, root, "body").unwrap();
        assert!(
            dom.children(body)
                .iter()
                .any(|&c| dom.get(c).and_then(|n| n.comment()) == Some(" a comment ")),
            "comment node present under body"
        );
    }

    #[test]
    fn entities_decoded() {
        let dom = parse("<p>Fish &amp; Chips &lt;tag&gt; &#65;&#x42; &quot;q&quot; &copy;</p>");
        let root = dom.root().unwrap();
        let p = find_tag(&dom, root, "p").unwrap();
        assert_eq!(text_content(&dom, p), "Fish & Chips <tag> AB \"q\" ©");
    }

    #[test]
    fn numeric_entities_validated_to_replacement() {
        // Pluto's tokenizer (entities::numeric_char) maps
        // surrogates, NUL, and values > U+10FFFF to U+FFFD.
        let dom = parse("<p>&#xD800;&#x110000;&#0;&#65;</p>");
        let root = dom.root().unwrap();
        let p = find_tag(&dom, root, "p").unwrap();
        assert_eq!(text_content(&dom, p), "\u{fffd}\u{fffd}\u{fffd}A");
    }

    #[test]
    fn mismatched_close_ignored() {
        // SPEC TRUTH (updated from the old parser's expectation): tree
        // construction closes the <div> at `</div>`, so the second <p>
        // is a sibling of the div under <body> — not a child of the
        // document root.
        let dom = parse("<div><p>one</div><p>two</p>");
        let root = dom.root().unwrap();
        let body = find_tag(&dom, root, "body").unwrap();
        let div = find_tag(&dom, root, "div").unwrap();
        let mut ps_in_div = Vec::new();
        find_all_tags(&dom, div, "p", &mut ps_in_div);
        assert_eq!(ps_in_div.len(), 1);
        assert_eq!(text_content(&dom, ps_in_div[0]), "one");
        let mut all_ps = Vec::new();
        find_all_tags(&dom, root, "p", &mut all_ps);
        assert_eq!(all_ps.len(), 2);
        assert_eq!(text_content(&dom, all_ps[1]), "two");
        assert_eq!(
            dom.get(all_ps[1]).unwrap().parent,
            Some(body),
            "second <p> lands under <body>"
        );
    }

    #[test]
    fn attributes_parsed() {
        let dom = parse(r#"<a href='single' title="double" data-x=bare disabled>link</a>"#);
        let root = dom.root().unwrap();
        let a = find_tag(&dom, root, "a").unwrap();
        assert_eq!(dom.attr(a, "href"), Some("single"));
        assert_eq!(dom.attr(a, "title"), Some("double"));
        assert_eq!(dom.attr(a, "data-x"), Some("bare"));
        assert_eq!(dom.attr(a, "disabled"), Some(""));
        assert_eq!(dom.attr(a, "missing"), None);
    }

    #[test]
    fn stray_lt_is_text() {
        let dom = parse("<p>3 < 5</p>");
        let root = dom.root().unwrap();
        let p = find_tag(&dom, root, "p").unwrap();
        assert_eq!(text_content(&dom, p), "3 < 5");
    }

    #[test]
    fn unquoted_values_may_contain_slashes() {
        // Regression: the live example.com page carries
        // `<script src=/s.js>`. The old parser stopped unquoted values
        // at `/`, which failed the whole tag and rendered it as text.
        let dom = parse("<body><script src=/s.js></script><p>ok</p></body>");
        let root = dom.root().unwrap();
        let script = find_tag(&dom, root, "script").unwrap();
        assert_eq!(dom.attr(script, "src"), Some("/s.js"));
        // No stray text nodes from a failed tag parse.
        let body = find_tag(&dom, root, "body").unwrap();
        let texts: Vec<&str> = dom
            .children(body)
            .iter()
            .filter_map(|&c| dom.text(c))
            .collect();
        assert!(texts.is_empty(), "unexpected text nodes: {texts:?}");

        // A trailing slash right before `>` in an UNQUOTED value is
        // part of the value, per spec (the self-closing marker is only
        // recognised between attributes, not inside a value):
        // `<img src=/a/b.png/>` means src="/a/b.png/". The old
        // hand-written parser stripped it; the spec keeps it, which
        // is spec truth — the expectation changed deliberately.
        let dom = parse("<img src=/a/b.png/><img src=x/>");
        let root = dom.root().unwrap();
        let mut imgs = Vec::new();
        find_all_tags(&dom, root, "img", &mut imgs);
        assert_eq!(imgs.len(), 2);
        assert_eq!(dom.attr(imgs[0], "src"), Some("/a/b.png/"));
        assert_eq!(dom.attr(imgs[1], "src"), Some("x/"));
    }

    #[test]
    fn misnested_formatting_adoption_agency() {
        // <b><i></b></i> — AAA pops the stack; both stay in the tree,
        // <i> inside <b> (no furthest block here, so no clone).
        let dom = parse("<b><i></b></i>");
        let root = dom.root().unwrap();
        let body = find_tag(&dom, root, "body").unwrap();
        let mut bs = Vec::new();
        find_all_tags(&dom, body, "b", &mut bs);
        let mut is = Vec::new();
        find_all_tags(&dom, body, "i", &mut is);
        assert_eq!(bs.len(), 1);
        assert_eq!(is.len(), 1);
        assert_eq!(dom.get(is[0]).unwrap().parent, Some(bs[0]));
    }

    #[test]
    fn adoption_agency_clones_across_block() {
        // <a><p></a></p> — AAA with a furthest block (<p>): the <a>
        // is cloned inside the <p>; the original <a> stays empty.
        let dom = parse("<a><p></a></p>");
        let root = dom.root().unwrap();
        let body = find_tag(&dom, root, "body").unwrap();
        let kids = dom.children(body);
        assert_eq!(kids.len(), 2, "body has <a> then <p>");
        assert_eq!(dom.tag(kids[0]), Some("a"));
        assert_eq!(dom.tag(kids[1]), Some("p"));
        assert_eq!(dom.children(kids[1]).len(), 1);
        assert_eq!(dom.tag(dom.children(kids[1])[0]), Some("a"));
    }

    #[test]
    fn table_foster_parenting() {
        // <table>B<tr>C</tr>D</table> — text that cannot live in a
        // table is foster-parented BEFORE the table, merged into one
        // text node. (The Stage 6 report writes "ABCD" for this input,
        // but the input contains only B, C, D — "BCD" is correct.)
        let dom = parse("<table>B<tr>C</tr>D</table>");
        let root = dom.root().unwrap();
        let body = find_tag(&dom, root, "body").unwrap();
        let kids = dom.children(body);
        assert_eq!(text_content(&dom, kids[0]), "BCD");
        assert_eq!(dom.tag(kids[1]), Some("table"));
        let table = kids[1];
        assert_eq!(text_content(&dom, table), "");
    }

    #[test]
    fn implied_closes_and_self_closing_non_void() {
        let dom = parse("<p>one<p>two");
        let root = dom.root().unwrap();
        let body = find_tag(&dom, root, "body").unwrap();
        let mut ps = Vec::new();
        find_all_tags(&dom, body, "p", &mut ps);
        assert_eq!(ps.len(), 2);
        assert_eq!(text_content(&dom, ps[0]), "one");
        assert_eq!(text_content(&dom, ps[1]), "two");
        assert_eq!(
            dom.get(ps[0]).unwrap().parent,
            dom.get(ps[1]).unwrap().parent,
            "implied close makes siblings"
        );

        // <span/> is a parse error and the self-closing flag is
        // IGNORED: the span stays open, text lands inside it.
        let out = parse_detailed("<div><span/>text</div>");
        assert!(out.stats.parse_errors > 0, "self-closing non-void is a parse error");
        let span = find_tag(&out.dom, out.dom.root().unwrap(), "span").unwrap();
        assert_eq!(text_content(&out.dom, span), "text");
    }

    #[test]
    fn quirks_modes() {
        assert_eq!(parse("<!DOCTYPE html><p>x").quirks_mode(), QuirksMode::NoQuirks);
        assert_eq!(parse("<p>x").quirks_mode(), QuirksMode::Quirks);
        assert_eq!(
            parse("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\"><p>x")
                .quirks_mode(),
            QuirksMode::LimitedQuirks
        );
    }

    #[test]
    fn leading_bom_is_stripped_at_document_boundary() {
        // WHATWG HTML §13.2.3 (WHATWG audit bug #1): one leading
        // U+FEFF is the UTF-8 BOM and is dropped before tokenizing.
        // Before this fix the BOM became a body text node, the
        // doctype was dropped, and the document landed in quirks mode.
        let dom = parse("\u{FEFF}<!DOCTYPE html><p>x");
        assert_eq!(dom.quirks_mode(), QuirksMode::NoQuirks);
        assert!(dom.doctype().is_some(), "doctype must survive the BOM");
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        assert_eq!(text_content(&dom, body), "x", "no stray BOM text node");
        // No-BOM control parses identically.
        let control = parse("<!DOCTYPE html><p>x");
        assert_eq!(control.quirks_mode(), QuirksMode::NoQuirks);
        assert!(control.doctype().is_some());
        let control_body = find_tag(&control, control.root().unwrap(), "body").unwrap();
        assert_eq!(text_content(&control, control_body), "x");
        // Exactly one BOM is stripped: the second is content, so it
        // precedes the doctype, drops it, and lands in quirks mode.
        let double = parse("\u{FEFF}\u{FEFF}<!DOCTYPE html><p>x");
        assert_eq!(double.quirks_mode(), QuirksMode::Quirks);
        let double_body = find_tag(&double, double.root().unwrap(), "body").unwrap();
        assert!(
            text_content(&double, double_body).starts_with('\u{FEFF}'),
            "second BOM is content, not a BOM"
        );
    }

    #[test]
    fn fragment_parse_keeps_leading_bom() {
        // Fragments have no BOM semantics: a BOM in fragment input
        // (e.g. via document.write / innerHTML) is an ordinary
        // character and must NOT be stripped.
        let (dom, ctx) = parse_fragment("\u{FEFF}<p>x", "div", None);
        assert!(text_content(&dom, ctx).starts_with('\u{FEFF}'));
    }

    #[test]
    fn search_start_tag_closes_open_p() {
        // WHATWG HTML §13.2.6.4.7 (WHATWG audit bug #2): `<search>` is a
        // block-level start tag that closes an open `<p>`, like
        // `<section>` or `<article>`. Before this fix `<search>` nested
        // inside the `<p>` instead. (Corpus `search-element.dat` #0:
        // the later `<p>baz` is a child of `<search>`, not a sibling —
        // only the first `<p>` is closed by `<search>`.)
        let dom = parse("<!doctype html><p>foo<search>bar<p>baz");
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        let tags: Vec<&str> =
            dom.children(body).iter().filter_map(|&c| dom.tag(c)).collect();
        assert_eq!(tags, vec!["p", "search"], "search is a sibling of p");
        let kids: Vec<NodeId> = dom.children(body).to_vec();
        assert_eq!(text_content(&dom, kids[0]), "foo");
        assert_eq!(text_content(&dom, kids[1]), "barbaz");
        let search = find_tag(&dom, body, "search").unwrap();
        let p = find_tag(&dom, search, "p").unwrap();
        assert_eq!(text_content(&dom, p), "baz");
    }

    #[test]
    fn search_end_tag_closes_element() {
        // WHATWG HTML §13.2.6.4.7 (WHATWG audit bug #2): `</search>` is a
        // block end tag that generates implied end tags and pops until
        // the `<search>` is closed. Before this fix it fell through to
        // `generic_end_tag` and was ignored, so trailing text landed
        // inside the `<search>`.
        let dom = parse("<!doctype html><search><p>foo</search>bar");
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        let tags: Vec<&str> =
            dom.children(body).iter().filter_map(|&c| dom.tag(c)).collect();
        assert_eq!(tags, vec!["search"], "only the search element");
        let search = find_tag(&dom, body, "search").unwrap();
        assert_eq!(text_content(&dom, search), "foo", "bar is outside search");
        assert_eq!(text_content(&dom, body), "foobar");
        // The `<p>` inside was closed by the implied end tags.
        let p = find_tag(&dom, search, "p").unwrap();
        assert_eq!(text_content(&dom, p), "foo");
    }

    #[test]
    fn parse_never_fails_and_records_errors() {
        // Malformed input is recovered, never fatal; errors recorded.
        let out = parse_detailed("<div><span/>unclosed<p>&bogus; &#xZZ;");
        assert!(out.stats.parse_errors > 0);
        assert!(find_tag(&out.dom, out.dom.root().unwrap(), "div").is_some());
    }

    #[test]
    fn fragment_parsing_reparents_under_context() {
        let (dom, ctx) = parse_fragment("<p>one<p>two", "div", None);
        assert_eq!(dom.tag(ctx), Some("div"));
        let kids = dom.children(ctx);
        assert_eq!(kids.len(), 2);
        assert_eq!(dom.tag(kids[0]), Some("p"));
        assert_eq!(text_content(&dom, kids[0]), "one");
        assert_eq!(dom.tag(kids[1]), Some("p"));
        assert_eq!(text_content(&dom, kids[1]), "two");

        // Fragment in a table context: foster parenting still applies.
        let (dom, ctx) = parse_fragment("<tr><td>cell</td></tr>", "table", None);
        assert!(find_tag(&dom, ctx, "td").is_some());
    }

    #[test]
    fn fragment_scripts_are_inert() {
        // innerHTML scripts exist in the fragment DOM but must
        // never execute: no pause, no queue event, inert flag set.
        let (out, ctx) =
            parse_fragment_detailed("<script>alert(1)</script><p>after</p>", "div", None, true);
        assert!(out.scripts_inert, "fragment parse marks its scripts inert");
        let script = find_tag(&out.dom, ctx, "script").expect("script element exists");
        assert_eq!(text_content(&out.dom, script), "alert(1)");
        assert!(find_tag(&out.dom, ctx, "p").is_some());
        assert!(
            out.events.iter().all(|e| !matches!(
                e,
                DomEvent::ScriptPaused(_) | DomEvent::AsyncScriptQueued { .. }
            )),
            "fragment scripts surface no script events: {:?}",
            out.events
        );
        // A whole-document parse is not inert.
        let doc = parse_detailed("<p>x</p>");
        assert!(!doc.scripts_inert);
    }

    #[test]
    fn mutation_apis_record_and_mark_dirty() {
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let div = dom.create_element("div");
        dom.append_child(root, div);
        // One record for the insert; the node is style+layout dirty,
        // and the root carries the subtree summary bits.
        assert_eq!(dom.mutations().len(), 1);
        assert!(dom.get(div).unwrap().dirty.style_self);
        assert!(dom.get(div).unwrap().dirty.layout_self);
        assert!(dom.get(root).unwrap().dirty.style_subtree);
        assert!(dom.get(root).unwrap().dirty.layout_subtree);
        assert!(dom.dirty_set().style.contains(&div));
        assert!(dom.dirty_set().layout.contains(&div));

        // Attribute change: snapshot holds the BEFORE state.
        dom.set_attribute(div, "class", "red");
        dom.set_attribute(div, "class", "blue");
        let recs = dom.mutations();
        let last = recs.last().unwrap();
        assert!(matches!(last.kind, MutationKind::AttributeChanged { .. }));
        assert_eq!(last.before.as_ref().unwrap().class.as_deref(), Some("red"));

        // DOM API replaces (first-duplicate-wins is parse-only).
        assert_eq!(dom.attr(div, "class"), Some("blue"));

        // Text + structure mutations.
        let text = dom.create_text("hello");
        dom.append_child(div, text);
        dom.set_text(text, "bye");
        assert_eq!(dom.text(text), Some("bye"));
        let span = dom.create_element("span");
        dom.replace_child(div, text, span);
        assert_eq!(dom.children(div), &[span]);
        assert!(dom.get(text).unwrap().parent.is_none());
        dom.remove_child(div, span);
        assert!(dom.children(div).is_empty());

        // reparent_children moves in order.
        let a = dom.create_element("a");
        let b = dom.create_element("b");
        dom.append_child(div, a);
        dom.append_child(div, b);
        let section = dom.create_element("section");
        dom.append_child(root, section);
        dom.reparent_children(div, section);
        assert_eq!(dom.children(section), &[a, b]);
        assert!(dom.children(div).is_empty());

        // The clear pass resets bits and the set.
        dom.clear_dirty();
        assert!(dom.dirty_set().is_empty());
        assert!(!dom.get(div).unwrap().dirty.style_self);
        assert!(!dom.get(root).unwrap().dirty.style_subtree);
        // …and draining the log empties it.
        assert!(!dom.take_mutations().is_empty());
        assert!(dom.mutations().is_empty());
    }

    #[test]
    fn mutation_observer_records_in_order_and_respects_options() {
        // Stage 8 Rec 7 (DOM half): childList / attributes /
        // characterData records, in mutation order, with the
        // observer's options (subtree, attributeFilter, old values)
        // deciding what is queued.
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let div = dom.create_element("div");
        dom.append_child(root, div);
        let text = dom.create_text("hello");
        dom.append_child(div, text);
        dom.clear_mutations();

        // Observer 1: childList + attributes on `div`, subtree on.
        let opts = MutationObserverOptions {
            child_list: true,
            attributes: true,
            character_data: true,
            subtree: true,
            attribute_old_value: true,
            character_data_old_value: true,
            attribute_filter: None,
        };
        assert!(dom.observe_mutation(1, div, opts));
        // Observer 2: attributes only, filtered to `id`, no subtree.
        let opts2 = MutationObserverOptions {
            attribute_filter: Some(vec!["id".into()]),
            ..Default::default()
        };
        assert!(dom.observe_mutation(2, div, opts2));

        let span = dom.create_element("span");
        dom.append_child(div, span);
        dom.set_attribute(div, "class", "red");
        dom.set_attribute(div, "class", "blue");
        dom.set_attribute(div, "id", "x");
        dom.set_text(text, "bye");
        dom.remove_child(div, span);

        // Observer 1 sees everything, in order, with old values.
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 6, "records: {recs:?}");
        assert_eq!(recs[0].kind, ObserverRecordKind::ChildList);
        assert_eq!(recs[0].target, div);
        assert_eq!(recs[0].added_nodes, vec![span]);
        assert!(recs[0].removed_nodes.is_empty());
        assert_eq!(recs[1].kind, ObserverRecordKind::Attributes);
        assert_eq!(recs[1].attribute_name.as_deref(), Some("class"));
        assert_eq!(recs[1].old_value.as_deref(), None);
        assert_eq!(recs[2].old_value.as_deref(), Some("red"));
        assert_eq!(recs[3].attribute_name.as_deref(), Some("id"));
        assert_eq!(recs[4].kind, ObserverRecordKind::CharacterData);
        assert_eq!(recs[4].target, text);
        assert_eq!(recs[4].old_value.as_deref(), Some("hello"));
        assert_eq!(recs[5].kind, ObserverRecordKind::ChildList);
        assert_eq!(recs[5].removed_nodes, vec![span]);
        // The span followed the text node, so that is its previous
        // sibling at removal time.
        assert_eq!(recs[5].previous_sibling, Some(text));
        // takeRecords drains: a second take is empty.
        assert!(dom.take_mutation_records(1).is_empty());
        // Observer 2 saw only the `id` attribute change.
        let recs2 = dom.take_mutation_records(2);
        assert_eq!(recs2.len(), 1, "filtered records: {recs2:?}");
        assert_eq!(recs2[0].attribute_name.as_deref(), Some("id"));
        // `takeRecords` cleared the pending list for both.
        assert!(dom.pending_mutation_observers().is_empty());

        // Disconnect stops delivery: later mutations queue nothing.
        dom.disconnect_mutation_observer(1);
        let b = dom.create_element("b");
        dom.append_child(div, b);
        assert!(dom.take_mutation_records(1).is_empty());
        assert!(dom.pending_mutation_observers().is_empty());
        // A detached node is still a live arena node, so
        // observing it succeeds (it just never matches a mutation
        // while detached).
        assert!(dom.observe_mutation(3, span, MutationObserverOptions {
            child_list: true,
            ..Default::default()
        }));
    }

    #[test]
    fn mutation_observer_move_queues_removal_then_addition() {
        // Observer record: appending a parented node is a move —
        // removal record against the old parent, then addition.
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let a = dom.create_element("div");
        let b = dom.create_element("div");
        let kid = dom.create_element("span");
        dom.append_child(root, a);
        dom.append_child(root, b);
        dom.append_child(a, kid);
        let opts = MutationObserverOptions {
            child_list: true,
            subtree: true,
            ..Default::default()
        };
        assert!(dom.observe_mutation(1, root, opts));
        dom.append_child(b, kid);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 2, "records: {recs:?}");
        assert_eq!(recs[0].target, a);
        assert_eq!(recs[0].removed_nodes, vec![kid]);
        assert_eq!(recs[1].target, b);
        assert_eq!(recs[1].added_nodes, vec![kid]);
        // Re-appending the last child moves it: removal + addition,
        // and previousSibling does not name the node itself.
        dom.append_child(b, kid);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 2, "records: {recs:?}");
        assert_eq!(recs[1].previous_sibling, None);
    }

    #[test]
    fn mutation_observer_overlapping_registrations_queue_one_record() {
        // Observer record: one observer registered on an ancestor
        // (subtree, no oldValue) and directly on the target (with
        // oldValue) gets ONE record, with oldValue kept.
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let div = dom.create_element("div");
        dom.append_child(root, div);
        dom.set_attribute(div, "class", "a");
        assert!(dom.observe_mutation(1, root, MutationObserverOptions {
            attributes: true,
            subtree: true,
            ..Default::default()
        }));
        assert!(dom.observe_mutation(1, div, MutationObserverOptions {
            attribute_old_value: true,
            ..Default::default()
        }));
        dom.set_attribute(div, "class", "b");
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 1, "records: {recs:?}");
        assert_eq!(recs[0].old_value.as_deref(), Some("a"));
    }

    #[test]
    fn mutation_observer_transient_watches_removed_subtree_until_checkpoint() {
        // Observer record: a subtree observer on an ancestor keeps
        // seeing mutations inside a removed subtree until the
        // microtask checkpoint (take_pending_mutation_observers).
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let wrap = dom.create_element("div");
        let inner = dom.create_element("span");
        let text = dom.create_text("hi");
        dom.append_child(root, wrap);
        dom.append_child(wrap, inner);
        dom.append_child(inner, text);
        assert!(dom.observe_mutation(1, root, MutationObserverOptions {
            child_list: true,
            attributes: true,
            character_data: true,
            subtree: true,
            ..Default::default()
        }));
        dom.remove_child(root, wrap);
        // Mutations inside the detached subtree still queue.
        dom.set_attribute(inner, "class", "x");
        dom.set_text(text, "bye");
        let extra = dom.create_element("b");
        dom.append_child(inner, extra);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 4, "records: {recs:?}");
        assert_eq!(recs[0].removed_nodes, vec![wrap]);
        assert_eq!(recs[1].kind, ObserverRecordKind::Attributes);
        assert_eq!(recs[2].kind, ObserverRecordKind::CharacterData);
        assert_eq!(recs[3].added_nodes, vec![extra]);
        // takeRecords does not end the transient window…
        dom.set_attribute(inner, "class", "y");
        assert_eq!(dom.take_mutation_records(1).len(), 1);
        // …the checkpoint does.
        let _ = dom.take_pending_mutation_observers();
        dom.set_attribute(inner, "class", "z");
        assert!(dom.take_mutation_records(1).is_empty());
    }

    #[test]
    fn mutation_observer_bulk_insert_and_replace_all_coalesce() {
        // Observer record: insert_nodes / replace_all_children
        // queue one record for the whole run (fragment insertion,
        // textContent/innerHTML replace-all shape).
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let div = dom.create_element("div");
        let frag = dom.create_document_fragment();
        let a = dom.create_element("a");
        let b = dom.create_element("b");
        dom.append_child(root, div);
        dom.append_child(frag, a);
        dom.append_child(frag, b);
        assert!(dom.observe_mutation(1, root, MutationObserverOptions {
            child_list: true,
            subtree: true,
            ..Default::default()
        }));
        assert!(dom.observe_mutation(2, frag, MutationObserverOptions {
            child_list: true,
            ..Default::default()
        }));
        dom.insert_nodes(div, None, &[a, b]);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 1, "records: {recs:?}");
        assert_eq!(recs[0].target, div);
        assert_eq!(recs[0].added_nodes, vec![a, b]);
        // The fragment observer sees one removal of both children.
        let frag_recs = dom.take_mutation_records(2);
        assert_eq!(frag_recs.len(), 1, "records: {frag_recs:?}");
        assert_eq!(frag_recs[0].removed_nodes, vec![a, b]);
        assert!(dom.children(frag).is_empty());
        // Replace-all: one record, removed + added together.
        let text = dom.create_text("new");
        dom.replace_all_children(div, &[text]);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 1, "records: {recs:?}");
        assert_eq!(recs[0].removed_nodes, vec![a, b]);
        assert_eq!(recs[0].added_nodes, vec![text]);
        // Replace with nothing, then replace empty with empty:
        // replace-all queues a record either way.
        dom.replace_all_children(div, &[]);
        let recs = dom.take_mutation_records(1);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].removed_nodes, vec![text]);
        assert!(recs[0].added_nodes.is_empty());
        dom.replace_all_children(div, &[]);
        assert_eq!(dom.take_mutation_records(1).len(), 1);
        // Inserting a run before a reference that is in the run
        // (prepend of the current first child) keeps it first.
        dom.append_child(div, a);
        dom.append_child(div, b);
        let _ = dom.take_mutation_records(1);
        dom.insert_nodes(div, Some(a), &[a]);
        assert_eq!(dom.children(div), &[a, b]);
    }

    #[test]
    fn mutation_observer_old_value_only_options_observe() {
        // Observer record: {attributeOldValue:true} and
        // {characterDataOldValue:true} alone imply their types;
        // an empty attributeFilter observes but matches nothing.
        let mut dom = Dom::new();
        let root = dom.root().unwrap();
        let div = dom.create_element("div");
        let text = dom.create_text("hi");
        dom.append_child(root, div);
        dom.append_child(div, text);
        assert!(dom.observe_mutation(1, div, MutationObserverOptions {
            attribute_old_value: true,
            ..Default::default()
        }));
        assert!(dom.observe_mutation(2, text, MutationObserverOptions {
            character_data_old_value: true,
            ..Default::default()
        }));
        assert!(dom.observe_mutation(3, div, MutationObserverOptions {
            attribute_filter: Some(Vec::new()),
            ..Default::default()
        }));
        dom.set_attribute(div, "id", "x");
        dom.set_text(text, "bye");
        assert_eq!(dom.take_mutation_records(1).len(), 1);
        let recs = dom.take_mutation_records(2);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].old_value.as_deref(), Some("hi"));
        assert!(dom.take_mutation_records(3).is_empty());
    }

    #[test]
    fn parser_mutations_do_not_record() {
        // Parser privilege: a parse leaves no mutation log and no
        // dirty bits behind (the initial tree is the baseline).
        let dom = parse("<div class=x><p>one<p>two</div>");
        assert!(dom.mutations().is_empty());
        assert!(dom.dirty_set().is_empty());
        let root = dom.root().unwrap();
        assert!(!dom.get(root).unwrap().dirty.style_subtree);
    }

    // ---- WHATWG fix round 3: <template> contents in the live Dom ----

    #[test]
    fn template_content_exposed_via_parse() {
        // WHATWG HTML §4.12.3: a <template>'s children belong to
        // its `content` fragment — the element itself is empty in
        // the main tree. This drives `parse()`, NOT
        // `parse_detailed`: the old side map was unreachable from
        // the plain parse, so template contents were orphaned.
        let dom = parse("<!doctype html><template><p>x</p></template>");
        let root = dom.root().unwrap();
        let template = find_tag(&dom, root, "template").unwrap();
        // The element itself has no children in the main tree.
        assert!(dom.children(template).is_empty());
        // …but its content fragment holds the markup.
        let contents = dom.template_content(template).expect("content fragment");
        assert_eq!(dom.children(contents).len(), 1);
        let p = dom.children(contents)[0];
        assert_eq!(dom.tag(p), Some("p"));
        assert_eq!(text_content(&dom, p), "x");
        // The fragment is detached: no parent, never reached by a
        // walk from the document root (template contents are inert).
        assert!(dom.get(contents).unwrap().parent.is_none());
        // And it is a fragment, not a document.
        assert!(matches!(
            dom.get(contents).unwrap().kind,
            NodeKind::DocumentFragment
        ));
    }

    #[test]
    fn template_content_nested_and_multiple() {
        let dom = parse(
            "<!doctype html><body><template id=a><span>1</span><template id=b><em>2</em></template></template><template id=c>plain</template></body>",
        );
        let root = dom.root().unwrap();
        let mut templates = Vec::new();
        find_all_tags(&dom, root, "template", &mut templates);
        // Only the two top-level templates are reachable from the
        // main tree — the nested one lives in `a`'s content
        // fragment, not under `a` in the tree.
        assert_eq!(templates.len(), 2);
        for &t in &templates {
            assert!(dom.children(t).is_empty(), "template element has no children");
            assert!(dom.template_content(t).is_some());
        }
        let a = templates[0];
        let a_contents = dom.template_content(a).unwrap();
        // Outer contents: <span> + nested <template> (the nested
        // template's own contents live in ITS fragment).
        assert_eq!(dom.children(a_contents).len(), 2);
        let nested = dom.children(a_contents)[1];
        assert_eq!(dom.tag(nested), Some("template"));
        assert!(dom.children(nested).is_empty());
        let b_contents = dom.template_content(nested).unwrap();
        assert_eq!(text_content(&dom, b_contents), "2");
        let c = templates[1];
        assert_eq!(text_content(&dom, dom.template_content(c).unwrap()), "plain");
        // A non-template element has no content fragment.
        let body = find_tag(&dom, root, "body").unwrap();
        assert!(dom.template_content(body).is_none());
    }

    // ---- Round 2 (record 87): lookup indexes + query cache ----

    #[test]
    fn id_index_finds_connected_only() {
        let mut dom = parse("<div id=a><p id=b>hi</p></div><span id=c></span>");
        let a = dom.get_element_by_id("a").unwrap();
        assert_eq!(dom.tag(a), Some("div"));
        assert_eq!(dom.get_element_by_id("b").map(|n| dom.tag(n)), Some(Some("p")));
        assert!(dom.get_element_by_id("nope").is_none());
        // A detached element is invisible until appended.
        let fresh = dom.create_element_with_attrs("section", vec![("id".into(), "fresh".into())]);
        assert!(dom.get_element_by_id("fresh").is_none());
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        dom.append_child(body, fresh);
        assert_eq!(dom.get_element_by_id("fresh"), Some(fresh));
        // And invisible again once removed.
        dom.remove_from_parent(fresh);
        assert!(dom.get_element_by_id("fresh").is_none());
        // Moving a whole subtree keeps its ids findable.
        let p = dom.get_element_by_id("b").unwrap();
        let span = dom.get_element_by_id("c").unwrap();
        dom.append_child(span, p);
        assert_eq!(dom.get_element_by_id("b"), Some(p));
        assert_eq!(dom.get_element_by_id("a"), Some(a));
    }

    #[test]
    fn id_index_duplicate_returns_first_in_document_order() {
        let mut dom = parse("<div id=x>first</div><div id=x>second</div>");
        let first = dom.get_element_by_id("x").unwrap();
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        let kids = dom.children(body).to_vec();
        assert_eq!(first, kids[0]);
        // Move the second before the first: the answer follows the
        // document order, not the link order.
        dom.insert_before(body, kids[0], kids[1]);
        let now_first = dom.get_element_by_id("x").unwrap();
        assert_eq!(now_first, kids[1]);
        assert_ne!(now_first, first);
    }

    #[test]
    fn id_index_ignores_template_contents() {
        let dom = parse("<template id=t><div id=hidden></div></template><div id=shown></div>");
        assert!(dom.get_element_by_id("hidden").is_none());
        assert!(dom.get_element_by_id("shown").is_some());
        assert!(dom.get_element_by_id("t").is_some());
    }

    #[test]
    fn seed_candidates_refuses_disconnected_scope() {
        // Regression: `t.content.querySelector('b')` seeded to an
        // empty set (template contents are never indexed) instead
        // of falling back to the walk, so the `<b>` was missed.
        // The same holds for a detached subtree built by JS.
        let dom = parse("<template id=t><p class=in>Hello <b>world</b></p></template>");
        let t = dom.get_element_by_id("t").unwrap();
        let content = dom.template_content(t).unwrap();
        assert!(
            dom.seed_candidates(content, &[SeedKey::Tag("b".into())])
                .is_none(),
            "template content scope must fall back to the walk"
        );
        assert!(
            dom.seed_candidates(content, &[SeedKey::Class("in".into())])
                .is_none()
        );
        // The document scope still seeds.
        assert!(
            dom.seed_candidates(dom.root().unwrap(), &[SeedKey::Tag("template".into())])
                .is_some()
        );
    }

    #[test]
    fn attribute_writes_move_index_entries() {
        let mut dom = parse("<div id=old class=\"a b\">x</div>");
        let el = dom.get_element_by_id("old").unwrap();
        dom.set_attribute(el, "id", "new");
        assert!(dom.get_element_by_id("old").is_none());
        assert_eq!(dom.get_element_by_id("new"), Some(el));
        dom.set_attribute(el, "class", "c");
        let seeded = dom
            .seed_candidates(dom.root().unwrap(), &[SeedKey::Class("a".into())])
            .unwrap();
        assert!(!seeded.contains(&el), "stale class bucket after rewrite");
        let seeded = dom
            .seed_candidates(dom.root().unwrap(), &[SeedKey::Class("c".into())])
            .unwrap();
        assert!(seeded.contains(&el));
        dom.remove_attribute(el, "id");
        assert!(dom.get_element_by_id("new").is_none());
        // Attribute writes on a detached node do not leak in.
        let fresh = dom.create_element("div");
        dom.set_attribute(fresh, "id", "ghost");
        assert!(dom.get_element_by_id("ghost").is_none());
    }

    #[test]
    fn seed_candidates_scoped_and_ordered() {
        let dom = parse(
            "<main id=m><div class=item>1</div><section><div class=item>2</div></section></main><div class=item>3</div>",
        );
        let root = dom.root().unwrap();
        let main = dom.get_element_by_id("m").unwrap();
        let all = dom
            .seed_candidates(root, &[SeedKey::Class("item".into())])
            .unwrap();
        assert_eq!(all.len(), 3);
        // Document order: 1, 2, 3 (not link order).
        let texts: Vec<String> = all.iter().map(|&n| text_content(&dom, n)).collect();
        assert_eq!(texts, vec!["1", "2", "3"]);
        // Scoped to <main>: the third item is outside.
        let scoped = dom
            .seed_candidates(main, &[SeedKey::Class("item".into())])
            .unwrap();
        assert_eq!(scoped.len(), 2);
        // Seeding is a superset for case: `#M` (uppercase) still
        // finds the lowercase id via the lowercase variant.
        let by_id = dom
            .seed_candidates(root, &[SeedKey::Id("M".into())])
            .unwrap();
        assert!(by_id.contains(&main));
    }

    #[test]
    fn seed_candidates_cap_falls_back() {
        let mut html = String::from("<div>");
        for _ in 0..600 {
            html.push_str("<span class=x></span>");
        }
        html.push_str("</div>");
        let dom = parse(&html);
        // 600 candidates > SEED_CANDIDATE_CAP: no seeding, the
        // caller walks instead.
        assert!(
            dom.seed_candidates(dom.root().unwrap(), &[SeedKey::Class("x".into())])
                .is_none()
        );
        assert!(
            dom.seed_candidates(dom.root().unwrap(), &[SeedKey::Tag("span".into())])
                .is_none()
        );
    }

    #[test]
    fn revision_bumps_on_every_query_visible_mutation() {
        // The host-side query cache keys off this revision, so
        // every mutator that can change a selector match must bump
        // it — structure, attributes, character data, quirks mode.
        let mut dom = parse("<div id=a>text</div>");
        let el = dom.get_element_by_id("a").unwrap();
        let r0 = dom.revision();
        dom.set_attribute(el, "class", "on");
        assert!(dom.revision() > r0);
        let r1 = dom.revision();
        let text = dom.children(el)[0];
        dom.set_text(text, "other");
        assert!(dom.revision() > r1);
        let r2 = dom.revision();
        dom.remove_attribute(el, "class");
        assert!(dom.revision() > r2);
        let r3 = dom.revision();
        let fresh = dom.create_element("div");
        // Creating a detached node changes no query result.
        assert_eq!(dom.revision(), r3);
        dom.append_child(dom.root().unwrap(), fresh);
        assert!(dom.revision() > r3);
        let r4 = dom.revision();
        dom.set_quirks_mode(QuirksMode::Quirks);
        assert!(dom.revision() > r4);
    }

    #[test]
    fn sort_by_document_order_handles_moves() {
        let mut dom = parse("<div id=a></div><div id=b></div><div id=c></div>");
        let a = dom.get_element_by_id("a").unwrap();
        let b = dom.get_element_by_id("b").unwrap();
        let c = dom.get_element_by_id("c").unwrap();
        let mut nodes = vec![c, a, b];
        dom.sort_by_document_order(&mut nodes);
        assert_eq!(nodes, vec![a, b, c]);
        // Move `c` to the front: the sort follows.
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        dom.insert_before(body, a, c);
        let mut nodes = vec![b, c, a];
        dom.sort_by_document_order(&mut nodes);
        assert_eq!(nodes, vec![c, a, b]);
    }

    #[test]
    fn index_order_flag_clean_after_parse_dirty_after_mutation() {
        // A plain parse leaves every bucket in document order.
        let mut dom = parse("<div id=a class=x>1</div><div id=b class=x>2</div>");
        assert!(!dom.index_order_dirty);
        // A pure removal preserves order — the flag stays clean.
        let a = dom.get_element_by_id("a").unwrap();
        dom.remove_from_parent(a);
        assert!(!dom.index_order_dirty);
        // A JS-style append (suppress off) can land a node ahead
        // of bucket members that sort after its parent — dirty.
        let body = find_tag(&dom, dom.root().unwrap(), "body").unwrap();
        dom.append_child(body, a);
        assert!(dom.index_order_dirty);
        // And an id/class write re-lands an entry at a bucket end.
        let mut dom = parse("<div id=a>1</div>");
        assert!(!dom.index_order_dirty);
        let a = dom.get_element_by_id("a").unwrap();
        dom.set_attribute(a, "class", "x");
        assert!(dom.index_order_dirty);
    }

    #[test]
    fn seed_candidates_after_move_stays_in_document_order() {
        // The dirty-flag path (sort) and the clean path (bucket
        // order) must agree on document order. Move the third
        // item ahead of the first, then append the first into a
        // later container — both are JS-style moves.
        let mut dom = parse(
            "<main><div class=item>1</div><div class=item>2</div><div class=item>3</div></main><div id=late></div>",
        );
        let root = dom.root().unwrap();
        let main = find_tag(&dom, root, "main").unwrap();
        let late = dom.get_element_by_id("late").unwrap();
        let items: Vec<NodeId> = dom.children(main).to_vec();
        let (one, _two, three) = (items[0], items[1], items[2]);
        dom.insert_before(main, one, three);
        let seeded = dom
            .seed_candidates(root, &[SeedKey::Class("item".into())])
            .unwrap();
        let texts: Vec<String> = seeded.iter().map(|&n| text_content(&dom, n)).collect();
        assert_eq!(texts, vec!["3", "1", "2"]);
        dom.append_child(late, one);
        let seeded = dom
            .seed_candidates(root, &[SeedKey::Class("item".into())])
            .unwrap();
        let texts: Vec<String> = seeded.iter().map(|&n| text_content(&dom, n)).collect();
        assert_eq!(texts, vec!["3", "2", "1"]);
    }
}

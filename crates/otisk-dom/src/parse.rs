//! `html5ever` driver: turns an HTML5 byte stream into a [`Document`].
//!
//! # Why a custom `TreeSink`
//!
//! `html5ever` ships an `markup5ever_rcdom` companion crate that implements
//! `TreeSink` over `Rc<RefCell<Node>>`. We deliberately do *not* use it:
//!
//! * `Rc` is `!Send` + `!Sync` — the engine pipeline is one-shot but the
//!   rendered `Document` is potentially shared with thread-pool layout
//!   workers (Phase 2). An `Rc`-tree would force a deep clone.
//! * `RefCell` adds a runtime borrow check on every traversal step. The
//!   selector adapter (Issue 12) does ≥1 traversal per element per
//!   selector candidate; the cost compounds.
//! * Determinism: arena-with-indices serializes verbatim. Pointer-graphs
//!   serialize through whatever heap address `Rc` ended up at.
//!
//! So we implement `TreeSink` directly over a `RefCell<Vec<Node>>`. The
//! `RefCell` is necessary because the trait's methods all take `&self`
//! (the tree builder borrows the sink while iterating its own state), but
//! we only borrow the cell *inside* each method — never across an
//! external call — so there's no risk of a runtime borrow panic.
//!
//! # Determinism notes
//!
//! * `BTreeMap` (not `HashMap`) for attributes: stable iteration order.
//! * `Vec<LocalName>` (not `HashSet`) for classes: preserves source
//!   order; `has_class` does a linear scan but classes per element are
//!   typically ≤ 5 so this beats hashing.
//! * Sibling order matches html5ever's call order, which matches
//!   document order. We never reorder.

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::collections::BTreeMap;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{parse_document, ParseOpts};
use markup5ever::interface::tree_builder::{
    ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink,
};
use markup5ever::{local_name, ns, Attribute, LocalName, Namespace, QualName};

use super::tree::{Doctype, Document, Node, NodeId, NodeKind, ProcessingInstructionData};

/// Parse an HTML5 input into a [`Document`].
///
/// Per `SPECIFICATION.md` §2.2 we run html5ever with default options
/// (no quirks coercion on our side — `<!DOCTYPE html>` produces
/// `QuirksMode::NoQuirks`, which is what we want). Malformed input still
/// parses (html5ever has built-in error recovery that's hard to disable)
/// but the resulting tree shape may not match what a quirks-aware
/// browser would produce. The Phase 1 contract is: "well-formed in →
/// faithful tree out, garbage in → tree of *some* shape out, never
/// panic".
#[must_use]
pub fn parse_html(input: &str) -> Document {
    let source_len = input.len();
    let sink = Sink::new();
    // `Parser` implements `TendrilSink`, so we can hand it a `&str`
    // directly via `.one(...)`. No UTF-8 decoder step needed since our
    // caller already owns a `&str`.
    let parser = parse_document(sink, ParseOpts::default());
    let sink = parser.one(input);

    // Drain the builder out of the sink and freeze it into a Document.
    let DomBuilder { nodes, doctype } = sink.builder.into_inner();
    Document {
        nodes,
        root: NodeId(0),
        doctype,
        source_len,
    }
}

// -----------------------------------------------------------------------------
// internal types
// -----------------------------------------------------------------------------

/// Builder state owned by the [`Sink`].
///
/// Kept inside a `RefCell` so the `TreeSink` impl can mutate through
/// `&self`.
#[derive(Debug, Default)]
struct DomBuilder {
    nodes: Vec<Node>,
    doctype: Option<Doctype>,
}

impl DomBuilder {
    fn push(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(
            u32::try_from(self.nodes.len())
                .expect("DOM node count overflowed u32 (>4 G nodes — refuse to parse)"),
        );
        self.nodes.push(Node::new(kind));
        id
    }

    /// Detach `id` from whatever parent / sibling chain it currently has.
    /// Safe to call on a freshly-created node — every link is `None`.
    fn detach(&mut self, id: NodeId) {
        let (parent, prev, next) = {
            let n = &self.nodes[id.idx()];
            (n.parent, n.prev_sibling, n.next_sibling)
        };
        if let Some(prev) = prev {
            self.nodes[prev.idx()].next_sibling = next;
        } else if let Some(parent) = parent {
            // We were the first child.
            self.nodes[parent.idx()].first_child = next;
        }
        if let Some(next) = next {
            self.nodes[next.idx()].prev_sibling = prev;
        } else if let Some(parent) = parent {
            // We were the last child.
            self.nodes[parent.idx()].last_child = prev;
        }
        let n = &mut self.nodes[id.idx()];
        n.parent = None;
        n.prev_sibling = None;
        n.next_sibling = None;
    }

    /// Append `child` as the last child of `parent`. `child` must already
    /// be detached.
    fn append_child(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.nodes[child.idx()].parent.is_none());
        let last = self.nodes[parent.idx()].last_child;
        self.nodes[child.idx()].parent = Some(parent);
        if let Some(last) = last {
            self.nodes[last.idx()].next_sibling = Some(child);
            self.nodes[child.idx()].prev_sibling = Some(last);
        } else {
            self.nodes[parent.idx()].first_child = Some(child);
        }
        self.nodes[parent.idx()].last_child = Some(child);
    }

    /// Insert `new_node` immediately before `sibling` in `sibling`'s
    /// parent's child list. `new_node` must already be detached.
    fn insert_before(&mut self, sibling: NodeId, new_node: NodeId) {
        debug_assert!(self.nodes[new_node.idx()].parent.is_none());
        let parent = self.nodes[sibling.idx()].parent;
        let prev = self.nodes[sibling.idx()].prev_sibling;
        self.nodes[new_node.idx()].parent = parent;
        self.nodes[new_node.idx()].prev_sibling = prev;
        self.nodes[new_node.idx()].next_sibling = Some(sibling);
        self.nodes[sibling.idx()].prev_sibling = Some(new_node);
        if let Some(prev) = prev {
            self.nodes[prev.idx()].next_sibling = Some(new_node);
        } else if let Some(parent) = parent {
            self.nodes[parent.idx()].first_child = Some(new_node);
        }
    }
}

/// The `TreeSink` implementor. Holds a `RefCell` so we can mutate
/// through the `&self` calls the trait dictates.
struct Sink {
    builder: RefCell<DomBuilder>,
    /// Quirks mode reported by the tree builder. Per spec §2.2 we don't
    /// honour it for layout, but we record it so a future diagnostics
    /// channel (Issue 26) can surface it.
    #[allow(dead_code)]
    quirks: RefCell<QuirksMode>,
}

impl Sink {
    fn new() -> Self {
        let mut builder = DomBuilder::default();
        // Slot 0 is the document root. html5ever's `get_document` is
        // called many times during parse; cheap to look up at idx 0.
        builder.push(NodeKind::Document);
        Self {
            builder: RefCell::new(builder),
            quirks: RefCell::new(QuirksMode::NoQuirks),
        }
    }
}

/// `ElemName` impl that borrows the element's tag pieces out of the
/// arena through a `Ref<'_, Node>`. The trait wants `&Namespace` and
/// `&LocalName`; we keep the `Ref` alive by storing it in `self` and
/// project the references through pattern matching.
struct ElemNameRef<'a> {
    inner: Ref<'a, Node>,
}

impl std::fmt::Debug for ElemNameRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (ns_, ln) = match &self.inner.kind {
            NodeKind::Element {
                namespace,
                local_name,
                ..
            } => (namespace, local_name),
            _ => unreachable!("ElemNameRef built on non-element"),
        };
        // `&Atom` Deref's to `&str` but `Debug::fmt` wants `&dyn Debug` which
        // is `?Sized`-incompatible without a borrow level — go through
        // explicit `&str` references.
        let ns_str: &str = ns_;
        let ln_str: &str = ln;
        f.debug_struct("ElemNameRef")
            .field("ns", &ns_str)
            .field("local", &ln_str)
            .finish()
    }
}

impl ElemName for ElemNameRef<'_> {
    fn ns(&self) -> &Namespace {
        match &self.inner.kind {
            NodeKind::Element { namespace, .. } => namespace,
            _ => unreachable!("ns() on non-element"),
        }
    }
    fn local_name(&self) -> &LocalName {
        match &self.inner.kind {
            NodeKind::Element { local_name, .. } => local_name,
            _ => unreachable!("local_name() on non-element"),
        }
    }
}

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

/// Pull `id` and `class` out of the raw `Attribute` list and stuff the
/// rest into a `BTreeMap`. This runs once per element creation; the
/// selector adapter (Issue 12) then reads the lifted fields in O(1).
fn lift_attrs(
    raw: Vec<Attribute>,
) -> (
    BTreeMap<QualName, String>,
    Option<LocalName>,
    Vec<LocalName>,
) {
    let mut attrs = BTreeMap::new();
    let mut id_attr: Option<LocalName> = None;
    let mut classes: Vec<LocalName> = Vec::new();

    for attr in raw {
        // We only special-case the *unqualified* `id` / `class` (HTML
        // namespace, no prefix). Namespaced `xml:id` is rare but real
        // and gets stored verbatim in `attrs`.
        let is_plain = attr.name.prefix.is_none() && attr.name.ns == ns!();
        if is_plain && attr.name.local == local_name!("id") {
            id_attr = Some(LocalName::from(&*attr.value));
        } else if is_plain && attr.name.local == local_name!("class") {
            classes = attr
                .value
                .split_ascii_whitespace()
                .map(LocalName::from)
                .collect();
        } else {
            // Last write wins on duplicate keys, matching how html5ever's
            // own tokenizer prefers the first attribute — but it dedups
            // *before* calling us, so duplicates here would be a bug.
            attrs.insert(attr.name, attr.value.to_string());
        }
    }

    (attrs, id_attr, classes)
}

// -----------------------------------------------------------------------------
// TreeSink impl
// -----------------------------------------------------------------------------

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Self;
    type ElemName<'a>
        = ElemNameRef<'a>
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        self
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {
        // Phase 1 swallows parse errors. Issue 26 routes them into
        // the diagnostics channel.
    }

    fn get_document(&self) -> NodeId {
        NodeId(0)
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Self::ElemName<'a> {
        let idx = target.idx();
        let inner = Ref::map(self.builder.borrow(), |b| &b.nodes[idx]);
        // Sanity-check we got an element. Doing this in debug only
        // keeps the borrow scope tight.
        debug_assert!(
            matches!(inner.kind, NodeKind::Element { .. }),
            "elem_name called on non-element"
        );
        ElemNameRef { inner }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> NodeId {
        let (attrs, id_attr, classes) = lift_attrs(attrs);
        let kind = NodeKind::Element {
            local_name: name.local,
            namespace: name.ns,
            attrs,
            id: id_attr,
            classes,
        };
        self.builder.borrow_mut().push(kind)
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.builder
            .borrow_mut()
            .push(NodeKind::Comment(text.to_string()))
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.builder
            .borrow_mut()
            .push(NodeKind::ProcessingInstruction(ProcessingInstructionData {
                target: target.to_string(),
                data: data.to_string(),
            }))
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut b = self.builder.borrow_mut();
        match child {
            NodeOrText::AppendNode(id) => {
                b.detach(id);
                b.append_child(*parent, id);
            }
            NodeOrText::AppendText(text) => {
                // Merge with a trailing text-node sibling if present.
                let last = b.nodes[parent.idx()].last_child;
                if let Some(last_id) = last {
                    if let NodeKind::Text(ref mut s) = b.nodes[last_id.idx()].kind {
                        s.push_str(&text);
                        return;
                    }
                }
                let id = b.push(NodeKind::Text(text.to_string()));
                b.append_child(*parent, id);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.builder.borrow().nodes[element.idx()].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let dt = Doctype {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        };
        let mut b = self.builder.borrow_mut();
        b.doctype = Some(dt.clone());
        let id = b.push(NodeKind::Doctype {
            name: dt.name,
            public_id: dt.public_id,
            system_id: dt.system_id,
        });
        b.append_child(NodeId(0), id);
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        // We don't materialise template contents (Phase 1 doesn't render
        // `<template>` — out of scope per §3.1). Return the element
        // itself so the tree builder has *something* to attach to; the
        // box-tree pass will skip the subtree anyway.
        *target
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        *self.quirks.borrow_mut() = mode;
    }

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut b = self.builder.borrow_mut();
        match new_node {
            NodeOrText::AppendNode(id) => {
                b.detach(id);
                b.insert_before(*sibling, id);
            }
            NodeOrText::AppendText(text) => {
                // Try to merge with the existing previous sibling if it's text.
                let prev = b.nodes[sibling.idx()].prev_sibling;
                if let Some(prev_id) = prev {
                    if let NodeKind::Text(ref mut s) = b.nodes[prev_id.idx()].kind {
                        s.push_str(&text);
                        return;
                    }
                }
                let id = b.push(NodeKind::Text(text.to_string()));
                b.insert_before(*sibling, id);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut b = self.builder.borrow_mut();
        let kind = &mut b.nodes[target.idx()].kind;
        let NodeKind::Element {
            attrs: existing,
            id: el_id,
            classes,
            ..
        } = kind
        else {
            panic!("add_attrs_if_missing on non-element");
        };
        for attr in attrs {
            let is_plain = attr.name.prefix.is_none() && attr.name.ns == ns!();
            if is_plain && attr.name.local == local_name!("id") {
                if el_id.is_none() {
                    *el_id = Some(LocalName::from(&*attr.value));
                }
            } else if is_plain && attr.name.local == local_name!("class") {
                if classes.is_empty() {
                    *classes = attr
                        .value
                        .split_ascii_whitespace()
                        .map(LocalName::from)
                        .collect();
                }
            } else {
                existing
                    .entry(attr.name)
                    .or_insert_with(|| attr.value.to_string());
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.builder.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut b = self.builder.borrow_mut();
        let mut next = b.nodes[node.idx()].first_child;
        while let Some(child) = next {
            next = b.nodes[child.idx()].next_sibling;
            b.detach(child);
            b.append_child(*new_parent, child);
        }
    }
}

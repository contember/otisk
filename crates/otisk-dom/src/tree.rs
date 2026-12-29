//! Arena-backed DOM tree types.
//!
//! See `crate::dom`'s module-level docs for the why; this file just holds
//! the data definitions. Everything here is `pub(crate)`-or-tighter except
//! the small public surface (`Document`, `Node`, `NodeId`, `NodeKind`,
//! `Doctype`, `ProcessingInstructionData`) that downstream issues read.
//!
//! Determinism guarantees baked in:
//!
//! * `attrs` is a `BTreeMap`, not a `HashMap`. Same input → same iteration
//!   order across processes, OSes, and Rust versions.
//! * `classes` is a `Vec<LocalName>` preserving source order (matters for
//!   debug dumps, never for selector matching itself).
//! * Sibling and child links are inserted in document order; we never
//!   reorder, even when the html5ever tree builder calls
//!   `append_before_sibling` for adoption-agency recovery — we just splice
//!   in place.

use std::collections::BTreeMap;

use markup5ever::{LocalName, Namespace, QualName};

/// 32-bit handle into the [`Document`] arena.
///
/// We pick `u32` (not `usize`) for two reasons:
///
/// 1. No realistic print document has > 4 G nodes. The largest book-length
///    HTML inputs in the corpus we care about (Phase 1 deliverable —
///    `SPECIFICATION.md` §7 — is `<h1>Hello</h1><p>World</p>`; later
///    phases scale to multi-thousand-node trade catalogues) stay well
///    under 2^20 nodes.
/// 2. `Option<NodeId>` is niche-optimised: the runtime cost of a
///    `Some/None` test is the same as a `u32` compare, and the type is
///    8 bytes on 64-bit targets — half the size of `Option<usize>`.
///
/// `NodeId` is `Copy` so threading IDs through traversal closures is free.
/// IDs are *not* type-bound to a specific `Document`; passing the wrong ID
/// is a logic bug, not a type error. We accept this trade-off (same as
/// `scraper`, `kuchiki`, `taffy`) — the alternative (generational arenas
/// keyed by document) costs an extra branch on every traversal step and we
/// don't free or recycle nodes in this engine.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(pub u32);

impl NodeId {
    /// Reserve `u32::MAX` as a sentinel for "unset". Not used in the public
    /// API; we use `Option<NodeId>` instead. Kept as a private constant so
    /// future debug-print code can render it distinctly.
    #[allow(dead_code)]
    pub(crate) const SENTINEL: NodeId = NodeId(u32::MAX);

    /// The handle's `usize` index into [`Document::nodes`]. `NodeId(i)`
    /// addresses `doc.nodes()[i]`.
    #[inline]
    #[must_use]
    pub fn idx(self) -> usize {
        self.0 as usize
    }
}

/// Captured `<!DOCTYPE …>` line. Stored on the [`Document`], not as a
/// node, because in HTML5 the doctype is at most one and carries no
/// children. Keeping it off the arena saves one node slot and keeps the
/// "node 0 is `Document`, every other node has a parent" invariant clean.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Doctype {
    /// Root element name as declared (`html` for the standard HTML5
    /// doctype). Stored verbatim from html5ever — we don't lowercase
    /// because html5ever already does ASCII case-folding on doctype names.
    pub name: String,
    /// Public identifier; empty for the modern `<!DOCTYPE html>`.
    pub public_id: String,
    /// System identifier; empty for the modern `<!DOCTYPE html>`.
    pub system_id: String,
}

/// Payload of a processing-instruction node.
///
/// PIs almost never appear in HTML5 input — they only survive as a
/// recovery shape when a parser meets `<?foo bar?>` — but `TreeSink`
/// requires us to handle them, so we keep them faithfully rather than
/// dropping them on the floor. Selector matching ignores PIs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessingInstructionData {
    pub target: String,
    pub data: String,
}

/// What kind of node this is.
///
/// `Element` is by far the hot path — it owns four pieces of metadata
/// the selectors crate (Issue 12) reads on every match attempt:
///
/// * `local_name` and `namespace` for type / namespace selectors,
/// * `id` for `#foo` selectors,
/// * `classes` for `.foo` selectors,
/// * `attrs` for `[name=value]` selectors.
///
/// We pull `id` and `classes` out of `attrs` at parse time because
/// `Element::has_id` and `Element::has_class` (from the Servo `selectors`
/// crate) are called once per element per selector and we don't want a
/// per-call B-tree lookup or whitespace split.
#[derive(Clone, Debug)]
pub enum NodeKind {
    /// Root document node. There is exactly one and it sits at index 0.
    Document,

    /// `<!DOCTYPE …>`. Note: HTML5 puts at most one doctype before the
    /// root `<html>` element; html5ever calls
    /// `append_doctype_to_document` and we record it on the [`Document`]
    /// — *but* we also emit a `Doctype` node so traversal sees it. The
    /// fields below mirror [`Doctype`] for convenience.
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },

    /// An HTML element.
    Element {
        /// Tag name. html5ever already lowercases HTML tag names in the
        /// HTML namespace; we don't normalise again.
        local_name: LocalName,
        /// Namespace URI as an interned atom (`html`, `svg`, `mathml` or
        /// the empty namespace).
        namespace: Namespace,
        /// Attributes other than `id` / `class`. `BTreeMap` for stable
        /// iteration order — see module docs.
        attrs: BTreeMap<QualName, String>,
        /// `id` attribute, pulled out for O(1) selector access. `None`
        /// means the element had no `id` attribute (note: empty-string
        /// `id=""` is preserved as `Some(empty)` to match HTML semantics).
        id: Option<LocalName>,
        /// Whitespace-split tokens from the `class` attribute, in source
        /// order, lowercased? No: HTML class names are case-*sensitive*
        /// in CSS Level 3 quirks-aware mode, and we don't run quirks
        /// (§2.2). We store them verbatim. Selector matching with
        /// `CaseSensitivity::AsciiCaseInsensitive` is handled by the
        /// Issue 12 adapter.
        classes: Vec<LocalName>,
    },

    /// Text content, including whitespace. We don't collapse — that's
    /// the layout phase's job (Issue 17 / inline layout).
    Text(String),

    /// `<!-- … -->`. Comments don't participate in selector matching or
    /// layout but we keep them so `format_dom` round-trips faithfully.
    Comment(String),

    /// `<?target data?>`. See [`ProcessingInstructionData`].
    ProcessingInstruction(ProcessingInstructionData),
}

/// One arena slot. Holds the payload plus tree links. Sibling and child
/// pointers are `Option<NodeId>` so we don't waste a slot on a sentinel.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
}

impl Node {
    /// Create a detached node of the given kind (all parent/sibling/child
    /// links `None`). The `parse_html` driver uses this to populate the
    /// arena; it is also `pub` so consumers can build a [`Document`]
    /// programmatically via [`Document::from_nodes`] (e.g. in tests that
    /// need a tree shape html5ever's fix-up normalisation would alter).
    #[must_use]
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            parent: None,
            prev_sibling: None,
            next_sibling: None,
            first_child: None,
            last_child: None,
        }
    }
}

/// The parsed DOM.
///
/// Node 0 is always the synthetic [`NodeKind::Document`] root that the
/// html5ever tree builder requires. The `<html>` element (or whatever
/// the input promotes to root level) lives as a child of node 0.
#[derive(Clone, Debug)]
pub struct Document {
    /// Backing arena. Push-only — we never remove nodes after parse
    /// finishes. The tree builder may detach + re-append nodes during
    /// adoption-agency recovery; we leave the original slot in place but
    /// fix up its parent / sibling links.
    pub(crate) nodes: Vec<Node>,
    /// Root document handle. Always `NodeId(0)` for a freshly-parsed
    /// document; we still store it explicitly because future versions
    /// (e.g. fragment parsing) may not put the root at index 0.
    pub root: NodeId,
    /// Captured doctype, if any. Mirrors the `Doctype` node that also
    /// lives in the arena — having it here lets `Engine` peek at the
    /// declared HTML version without walking the tree.
    pub doctype: Option<Doctype>,
    /// Length of the input string in bytes. Useful for the diagnostic
    /// channel ("parsed N bytes into M nodes") and for fuzz-target
    /// invariants. Not load-bearing for correctness.
    pub source_len: usize,
}

impl Document {
    /// Look up a node by id.
    ///
    /// Panics if `id` is out of range — this is a logic bug, same as
    /// indexing past the end of a `Vec`.
    #[must_use]
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.idx()]
    }

    /// Number of nodes in the arena, including the synthetic root.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Assemble a [`Document`] from a pre-built arena. The normal entry
    /// point is [`crate::parse_html`]; this constructor exists for
    /// consumers that build the arena by hand (e.g. tests that need a tree
    /// shape html5ever's tree-builder normalisation would otherwise alter,
    /// like omitting an implicit `<head>`). The caller owns the integrity
    /// of the parent/sibling/child links; `root` is typically `NodeId(0)`.
    #[must_use]
    pub fn from_nodes(
        nodes: Vec<Node>,
        root: NodeId,
        doctype: Option<Doctype>,
        source_len: usize,
    ) -> Self {
        Self {
            nodes,
            root,
            doctype,
            source_len,
        }
    }

    /// Borrow the backing arena as a slice, in creation order. A node's
    /// index in this slice is its [`NodeId`] (`NodeId(i)` ↔ `nodes()[i]`),
    /// so `doc.nodes().iter().enumerate()` is the canonical
    /// document-order-with-ids walk. Read-only: the arena is push-only and
    /// frozen after `parse_html`. Exposed so consumers in other crates
    /// (the cascade's element pre-seed, the pipeline's `<body>` lookup)
    /// can iterate it without the arena `Vec` being a public field.
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// `true` iff the arena is empty. Currently impossible (we always
    /// create the root) but kept for parity with `Vec::is_empty` and to
    /// silence the corresponding clippy lint without `#[allow]`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Maximum nesting depth of the tree, with the root counted as depth
    /// 0. An empty/root-only document is depth 0; `<html><body><p>` is
    /// depth 3.
    ///
    /// Computed with an explicit work-stack (no recursion), so this is
    /// itself safe to call on a pathologically deep tree — the whole point
    /// is to let the pipeline reject such a tree *before* a recursive pass
    /// (cascade, box-tree build, layout) blows the call stack. O(n) time,
    /// O(depth) heap.
    #[must_use]
    pub fn max_depth(&self) -> usize {
        let mut max = 0usize;
        // (node, depth) frontier.
        let mut stack: Vec<(NodeId, usize)> = vec![(self.root, 0)];
        while let Some((id, depth)) = stack.pop() {
            if depth > max {
                max = depth;
            }
            for child in self.children(id) {
                stack.push((child, depth + 1));
            }
        }
        max
    }

    /// Iterator over children of `id`, in document order. Stops cleanly
    /// at the end of the sibling list.
    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut next = self.node(id).first_child;
        std::iter::from_fn(move || {
            let cur = next?;
            next = self.node(cur).next_sibling;
            Some(cur)
        })
    }
}

/// Render the arena to a stable, human-readable string. Used by the
/// determinism test and as a debugging aid. Format is intentionally
/// terse — one node per line, depth-indented by two spaces, payload in
/// `{}` for elements (sorted attr keys) and quoted for text.
#[must_use]
pub fn format_dom(doc: &Document) -> String {
    let mut out = String::with_capacity(doc.len() * 32);
    fmt_node(doc, doc.root, 0, &mut out);
    out
}

fn fmt_node(doc: &Document, id: NodeId, depth: usize, out: &mut String) {
    use std::fmt::Write as _;

    let node = doc.node(id);
    for _ in 0..depth {
        out.push_str("  ");
    }
    match &node.kind {
        NodeKind::Document => out.push_str("#document"),
        NodeKind::Doctype {
            name,
            public_id,
            system_id,
        } => {
            // We write the public/system ids in canonical order so the
            // dump is stable even for inputs that declare them in
            // different orders (html5ever normalises them, but be safe).
            let _ = write!(out, "<!DOCTYPE {name} {public_id:?} {system_id:?}>");
        }
        NodeKind::Element {
            local_name,
            namespace,
            attrs,
            id: el_id,
            classes,
        } => {
            let _ = write!(out, "<{local_name}");
            if !namespace.is_empty() && &**namespace != "http://www.w3.org/1999/xhtml" {
                let _ = write!(out, " xmlns={namespace:?}");
            }
            if let Some(el_id) = el_id {
                let _ = write!(out, " id={el_id:?}");
            }
            if !classes.is_empty() {
                let _ = write!(out, " class=");
                out.push('"');
                for (i, c) in classes.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(c);
                }
                out.push('"');
            }
            for (k, v) in attrs {
                // QualName Display uses prefix:local form; that's fine.
                if let Some(prefix) = &k.prefix {
                    let _ = write!(out, " {}:{}={:?}", prefix, k.local, v);
                } else {
                    let _ = write!(out, " {}={:?}", k.local, v);
                }
            }
            out.push('>');
        }
        NodeKind::Text(s) => {
            let _ = write!(out, "{s:?}");
        }
        NodeKind::Comment(s) => {
            let _ = write!(out, "<!--{s}-->");
        }
        NodeKind::ProcessingInstruction(pi) => {
            let _ = write!(out, "<?{} {}?>", pi.target, pi.data);
        }
    }
    out.push('\n');

    // Recurse into children. We use the explicit `children` iterator so
    // we go through the same code path the rest of the engine uses (and
    // catch corruption in the sibling chain).
    let kids: Vec<NodeId> = doc.children(id).collect();
    for kid in kids {
        fmt_node(doc, kid, depth + 1, out);
    }
}

//! Issue 329 — auto-generated table of contents (`otisk-toc`).
//!
//! A post-parse DOM normalization pass (the only writer; the tree is
//! read-only everywhere downstream per `crate::dom`'s contract). It lets
//! a document carry its chapter/section titles in **one** place — the
//! body headings — and have the table of contents built from them, so a
//! TOC entry's title and folio are never hand-duplicated.
//!
//! ## Authoring model
//!
//! * Mark each heading that should appear in the TOC with an `otisk-toc`
//!   attribute. Its value is the nesting **level** (`otisk-toc="1"` for a
//!   top-level chapter, `"2"` for a sub-section, …); a bare `otisk-toc`
//!   (no value) means level 1.
//! * Optionally override the TOC text with `otisk-toc-label="…"` (books
//!   often want a shorter TOC title than the on-page heading).
//! * Place an empty container with `otisk-toc-list`; this pass appends
//!   one generated entry per marked heading, in document order, **after**
//!   any existing children (so an `<h2>Obsah</h2>` you put inside the
//!   container survives).
//!
//! ## Generated structure
//!
//! For each marked heading the pass appends, inside every
//! `otisk-toc-list` container:
//!
//! ```text
//! <a class="otisk-toc-entry otisk-toc-level-N" href="#ID">
//!   <span class="otisk-toc-title">Heading text (or label)</span>
//!   <span class="otisk-toc-folio" otisk-toc-ref="ID"></span>
//! </a>
//! ```
//!
//! The whole entry is a real internal link (clickable, PDF outline-free).
//! The title is literal text pulled from the heading. The folio span is
//! empty; a UA-stylesheet rule fills it post-layout:
//!
//! ```css
//! .otisk-toc-folio::after { content: target-counter(attr(otisk-toc-ref), page); }
//! ```
//!
//! so the page number resolves through the Issue 329 `target-counter`
//! machinery without the author writing any CSS. Authors style
//! `.otisk-toc-entry`, `.otisk-toc-title`, `.otisk-toc-folio`, and the
//! per-level `.otisk-toc-level-N` classes freely.
//!
//! ## Escape hatch
//!
//! The pass only ever appends to `otisk-toc-list` containers. Bespoke
//! entries (parts, front-/back-matter) are hand-authored anywhere — the
//! title is typed inline and the folio resolves via
//! `target-counter(attr(href), page)` — and are left untouched.
//! (`target-text()` for pulling a target's title text is not yet
//! implemented; bespoke entries type their own title.)
//!
//! ## Determinism / parity
//!
//! Headings are collected by ascending arena index (document order);
//! auto-assigned ids are `otisk-toc-<seq>` with a deterministic counter.
//! A document with no `otisk-toc-list` container is a no-op (the pass
//! returns before touching the arena), so every existing fixture — and
//! the WASM-parity baselines — is byte-identical.

use markup5ever::{local_name, ns, LocalName, QualName};

use crate::tree::{Document, Node, NodeId, NodeKind};

const ATTR_TOC: &str = "otisk-toc";
const ATTR_TOC_LABEL: &str = "otisk-toc-label";
const ATTR_TOC_LIST: &str = "otisk-toc-list";
const ATTR_TOC_REF: &str = "otisk-toc-ref";
const CLASS_ENTRY: &str = "otisk-toc-entry";
const CLASS_TITLE: &str = "otisk-toc-title";
const CLASS_FOLIO: &str = "otisk-toc-folio";

/// One heading marked for the TOC.
struct Mark {
    /// The (existing or freshly-assigned) fragment id of the heading.
    id: String,
    /// Nesting level (1-based; `otisk-toc` with no value → 1).
    level: u32,
    /// The TOC entry text (label override, else collapsed heading text).
    title: String,
}

/// Run the `otisk-toc` auto-generation pass over `doc`.
///
/// No-op (returns before any mutation) unless the document contains at
/// least one `otisk-toc-list` container.
pub fn generate_toc(doc: &mut Document) {
    // Cheap gate: find the list containers first. No container → nothing
    // to fill → byte-identical to the pre-Issue-329 DOM.
    let lists: Vec<NodeId> = element_ids_with_attr(doc, ATTR_TOC_LIST);
    if lists.is_empty() {
        return;
    }

    // Collect marked headings in document order, assigning ids to any
    // that lack one. This mutates `el.id` but adds no nodes yet.
    let marks = collect_marks(doc);
    if marks.is_empty() {
        return;
    }

    // Append generated entries into every list container.
    for list in lists {
        for mark in &marks {
            let entry = build_entry(doc, mark);
            append_child(doc, list, entry);
        }
    }
}

/// Collect every element carrying `attr` (by local name, namespace-
/// agnostic — matching the `element_attr_value` convention), in
/// ascending arena index = document order.
fn element_ids_with_attr(doc: &Document, attr: &str) -> Vec<NodeId> {
    (0..doc.len())
        .map(|i| NodeId(i as u32))
        .filter(|id| attr_value(doc, *id, attr).is_some())
        .collect()
}

/// Collect marked headings, assigning a deterministic id to any heading
/// that has none.
fn collect_marks(doc: &mut Document) -> Vec<Mark> {
    let mut existing_ids = collect_existing_ids(doc);
    let mut seq = 0u32;
    let mut marks = Vec::new();

    let heading_ids: Vec<NodeId> = element_ids_with_attr(doc, ATTR_TOC);
    for node in heading_ids {
        let level = attr_value(doc, node, ATTR_TOC)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|l| *l >= 1)
            .unwrap_or(1);
        let title = match attr_value(doc, node, ATTR_TOC_LABEL) {
            Some(label) if !label.trim().is_empty() => collapse_ws(label),
            _ => collapse_ws(&text_content(doc, node)),
        };
        let id = match element_id(doc, node) {
            Some(id) => id,
            None => {
                // Assign a fresh, collision-free id and write it back.
                let id = loop {
                    let candidate = format!("otisk-toc-{seq}");
                    seq += 1;
                    if !existing_ids.contains(&candidate) {
                        break candidate;
                    }
                };
                existing_ids.insert(id.clone());
                set_element_id(doc, node, &id);
                id
            }
        };
        marks.push(Mark { id, level, title });
    }
    marks
}

/// Build the `<a class="otisk-toc-entry …" href="#id">` entry subtree
/// for one mark and return the anchor node id (still detached; the
/// caller appends it to a list container).
fn build_entry(doc: &mut Document, mark: &Mark) -> NodeId {
    let anchor = push_element(
        doc,
        local_name!("a"),
        vec![
            CLASS_ENTRY.to_owned(),
            format!("otisk-toc-level-{}", mark.level),
        ],
    );
    set_attr(doc, anchor, local_name!("href"), &format!("#{}", mark.id));

    // <span class="otisk-toc-title">title text</span>
    let title_span = push_element(doc, local_name!("span"), vec![CLASS_TITLE.to_owned()]);
    let title_text = push_node(doc, NodeKind::Text(mark.title.clone()));
    append_child(doc, title_span, title_text);
    append_child(doc, anchor, title_span);

    // <span class="otisk-toc-folio" otisk-toc-ref="id"></span> — the UA
    // rule's `::after target-counter(attr(otisk-toc-ref), page)` fills it.
    let folio_span = push_element(doc, local_name!("span"), vec![CLASS_FOLIO.to_owned()]);
    set_attr(doc, folio_span, LocalName::from(ATTR_TOC_REF), &mark.id);
    append_child(doc, anchor, folio_span);

    anchor
}

// ---- DOM read helpers ------------------------------------------------

/// Read an attribute value by local name (namespace-agnostic), mirroring
/// `box_tree::build::element_attr_value`. Returns `None` for non-elements
/// or a missing attribute (a value-less `otisk-toc` yields `Some("")`).
fn attr_value<'d>(doc: &'d Document, node: NodeId, name: &str) -> Option<&'d str> {
    let NodeKind::Element { attrs, .. } = &doc.node(node).kind else {
        return None;
    };
    attrs
        .iter()
        .find(|(k, _)| k.local.as_ref() == name)
        .map(|(_, v)| v.as_str())
}

/// The element's `id` attribute value, if any.
fn element_id(doc: &Document, node: NodeId) -> Option<String> {
    match &doc.node(node).kind {
        NodeKind::Element { id, .. } => id.as_ref().map(|a| a.to_string()),
        _ => None,
    }
}

/// All `id` values present in the document (for collision-free id
/// assignment).
fn collect_existing_ids(doc: &Document) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for i in 0..doc.len() {
        if let NodeKind::Element { id: Some(id), .. } = &doc.node(NodeId(i as u32)).kind {
            out.insert(id.to_string());
        }
    }
    out
}

/// Gather all descendant text of `node` into a single string (no
/// collapsing — that's [`collapse_ws`]'s job).
fn text_content(doc: &Document, node: NodeId) -> String {
    let mut out = String::new();
    gather_text(doc, node, &mut out);
    out
}

fn gather_text(doc: &Document, node: NodeId, out: &mut String) {
    match &doc.node(node).kind {
        NodeKind::Text(s) => out.push_str(s),
        _ => {
            let kids: Vec<NodeId> = doc.children(node).collect();
            for kid in kids {
                gather_text(doc, kid, out);
            }
        }
    }
}

/// Collapse runs of ASCII whitespace to a single space and trim, per the
/// CSS Text 3 §4.1.1 normal-white-space reduction used for TOC titles.
fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---- DOM mutation helpers --------------------------------------------
//
// These are the sole post-parse writers. They operate directly on the
// arena (`pub(crate)` access) and only ever push fresh nodes + append
// them, so the parser's invariants (push-only arena, document-order
// sibling links) are preserved.

fn push_node(doc: &mut Document, kind: NodeKind) -> NodeId {
    let id =
        NodeId(u32::try_from(doc.nodes.len()).expect("DOM node count overflowed u32 (>4 G nodes)"));
    doc.nodes.push(Node::new(kind));
    id
}

/// Push a fresh HTML-namespace element with the given local name and
/// class list. No `id`, no attrs (callers add them via [`set_attr`]).
fn push_element(doc: &mut Document, local: LocalName, classes: Vec<String>) -> NodeId {
    push_node(
        doc,
        NodeKind::Element {
            local_name: local,
            namespace: ns!(html),
            attrs: std::collections::BTreeMap::new(),
            id: None,
            classes: classes.into_iter().map(LocalName::from).collect(),
        },
    )
}

/// Set a plain (no-prefix, empty-namespace) attribute on an element.
fn set_attr(doc: &mut Document, node: NodeId, local: LocalName, value: &str) {
    if let NodeKind::Element { attrs, .. } = &mut doc.nodes[node.idx()].kind {
        attrs.insert(QualName::new(None, ns!(), local), value.to_owned());
    }
}

/// Set the lifted `id` field on an element.
fn set_element_id(doc: &mut Document, node: NodeId, value: &str) {
    if let NodeKind::Element { id, .. } = &mut doc.nodes[node.idx()].kind {
        *id = Some(LocalName::from(value));
    }
}

/// Append `child` (freshly created, detached) as the last child of
/// `parent`. Mirrors `dom::parse::DomBuilder::append_child`.
fn append_child(doc: &mut Document, parent: NodeId, child: NodeId) {
    debug_assert!(doc.nodes[child.idx()].parent.is_none());
    let last = doc.nodes[parent.idx()].last_child;
    doc.nodes[child.idx()].parent = Some(parent);
    if let Some(last) = last {
        doc.nodes[last.idx()].next_sibling = Some(child);
        doc.nodes[child.idx()].prev_sibling = Some(last);
    } else {
        doc.nodes[parent.idx()].first_child = Some(child);
    }
    doc.nodes[parent.idx()].last_child = Some(child);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_html;
    use crate::tree::format_dom;

    #[test]
    fn no_list_container_is_a_noop() {
        let mut doc = parse_html("<h1 otisk-toc>Chapter</h1>");
        let before = format_dom(&doc);
        generate_toc(&mut doc);
        assert_eq!(
            before,
            format_dom(&doc),
            "no otisk-toc-list → DOM untouched"
        );
    }

    #[test]
    fn generates_entry_per_marked_heading() {
        let html = r#"
            <nav otisk-toc-list></nav>
            <h1 id="ch1" otisk-toc>First</h1>
            <h1 otisk-toc="1">Second</h1>
        "#;
        let mut doc = parse_html(html);
        generate_toc(&mut doc);
        let dump = format_dom(&doc);
        // Two entries, each a link to its chapter.
        assert_eq!(dump.matches("class=\"otisk-toc-entry").count(), 2);
        assert!(dump.contains("href=\"#ch1\""));
        // The second heading had no id → one was assigned and reused as
        // the entry href + folio ref.
        assert!(dump.contains("href=\"#otisk-toc-0\""));
        assert!(dump.contains("First"));
        assert!(dump.contains("Second"));
        // Folio spans carry the target ref for the UA target-counter rule.
        assert_eq!(dump.matches("otisk-toc-ref=").count(), 2);
    }

    #[test]
    fn label_overrides_heading_text() {
        let html = r#"
            <nav otisk-toc-list></nav>
            <h1 id="c" otisk-toc otisk-toc-label="Short">Very Long On-Page Title</h1>
        "#;
        let mut doc = parse_html(html);
        generate_toc(&mut doc);
        let dump = format_dom(&doc);
        assert!(dump.contains("Short"));
        // The long title still appears once (the body heading), not twice.
        assert_eq!(dump.matches("Very Long On-Page Title").count(), 1);
    }

    #[test]
    fn level_becomes_a_class() {
        let html = r#"
            <nav otisk-toc-list></nav>
            <h1 id="a" otisk-toc="1">A</h1>
            <h2 id="b" otisk-toc="2">B</h2>
        "#;
        let mut doc = parse_html(html);
        generate_toc(&mut doc);
        let dump = format_dom(&doc);
        assert!(dump.contains("otisk-toc-level-1"));
        assert!(dump.contains("otisk-toc-level-2"));
    }

    #[test]
    fn existing_list_children_survive() {
        let html = r#"
            <nav otisk-toc-list><h2>Obsah</h2></nav>
            <h1 id="a" otisk-toc>A</h1>
        "#;
        let mut doc = parse_html(html);
        generate_toc(&mut doc);
        let dump = format_dom(&doc);
        assert!(dump.contains("Obsah"));
        assert!(dump.contains("class=\"otisk-toc-entry"));
    }
}

//! DOM-construction tests for Issue 11.
//!
//! Acceptance criteria from `.plans/.../11-html5ever-dom.md`:
//!
//! * Round-trip `<h1>Hello</h1><p>World</p>` (Phase 1 §7 deliverable).
//! * Attribute parsing (`class`, `id`, plus a plain attr).
//! * Whitespace preservation (html5ever passes text verbatim).
//! * Doctype capture.
//! * Determinism: same input → identical snapshot hash.
//! * Edge: malformed HTML doesn't panic.
//!
//! That's 6+ tests. We add a couple of extras (comments, simple
//! traversal) because they fall out naturally.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::{format_dom, parse_html, Document, NodeId, NodeKind};

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

fn snapshot_hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Walk to the first `<body>` element. Helper for tests that don't care
/// about the synthetic `<html>` and `<head>` html5ever inserts around
/// flow content.
fn body_of(doc: &Document) -> NodeId {
    fn walk(doc: &Document, id: NodeId) -> Option<NodeId> {
        if let NodeKind::Element { local_name, .. } = &doc.node(id).kind {
            if &**local_name == "body" {
                return Some(id);
            }
        }
        for child in doc.children(id).collect::<Vec<_>>() {
            if let Some(found) = walk(doc, child) {
                return Some(found);
            }
        }
        None
    }
    walk(doc, doc.root).expect("no <body> in parsed doc")
}

/// Return the lowercase tag name of an element node. Panics if `id` is
/// not an element — fine in tests.
fn tag(doc: &Document, id: NodeId) -> String {
    match &doc.node(id).kind {
        NodeKind::Element { local_name, .. } => local_name.to_string(),
        other => panic!("not an element: {other:?}"),
    }
}

/// Collect the concatenated text content of an element's direct
/// children.
fn direct_text(doc: &Document, id: NodeId) -> String {
    let mut out = String::new();
    for kid in doc.children(id).collect::<Vec<_>>() {
        if let NodeKind::Text(t) = &doc.node(kid).kind {
            out.push_str(t);
        }
    }
    out
}

// -----------------------------------------------------------------------------
// 1. Phase 1 deliverable: <h1>Hello</h1><p>World</p>
// -----------------------------------------------------------------------------

#[test]
fn parses_h1_and_p_round_trip() {
    let doc = parse_html("<h1>Hello</h1><p>World</p>");
    // html5ever wraps bare flow content in <html><head></head><body>…</body></html>,
    // so the body has two element children: h1, p.
    let body = body_of(&doc);
    let kids: Vec<NodeId> = doc.children(body).collect();
    assert_eq!(kids.len(), 2, "body has h1 and p");
    assert_eq!(tag(&doc, kids[0]), "h1");
    assert_eq!(tag(&doc, kids[1]), "p");
    assert_eq!(direct_text(&doc, kids[0]), "Hello");
    assert_eq!(direct_text(&doc, kids[1]), "World");

    // Parent/child invariants.
    assert_eq!(doc.node(kids[0]).parent, Some(body));
    assert_eq!(doc.node(kids[1]).parent, Some(body));
    assert_eq!(doc.node(kids[0]).next_sibling, Some(kids[1]));
    assert_eq!(doc.node(kids[1]).prev_sibling, Some(kids[0]));
    assert_eq!(doc.node(kids[0]).prev_sibling, None);
    assert_eq!(doc.node(kids[1]).next_sibling, None);

    // We didn't drop nodes: doc node + html + head + body + h1 + "Hello"
    // + p + "World" = at least 8.
    assert!(doc.len() >= 8, "expected ≥ 8 nodes, got {}", doc.len());
    assert_eq!(doc.source_len, "<h1>Hello</h1><p>World</p>".len());
}

// -----------------------------------------------------------------------------
// 2. Attribute parsing: id / class / plain attr
// -----------------------------------------------------------------------------

#[test]
fn extracts_id_classes_and_plain_attrs() {
    let doc = parse_html(r#"<div class="foo bar" id="x" data-print="cmyk">y</div>"#);
    let body = body_of(&doc);
    let div = doc.children(body).next().expect("a div");
    match &doc.node(div).kind {
        NodeKind::Element {
            local_name,
            id,
            classes,
            attrs,
            ..
        } => {
            assert_eq!(&**local_name, "div");
            assert_eq!(id.as_ref().map(|a| a.to_string()), Some("x".to_owned()));
            let class_strs: Vec<String> = classes.iter().map(ToString::to_string).collect();
            assert_eq!(class_strs, vec!["foo".to_owned(), "bar".to_owned()]);
            // The only remaining attr should be data-print=cmyk. id and
            // class have been lifted out.
            assert_eq!(attrs.len(), 1);
            let (k, v) = attrs.iter().next().expect("one attr");
            assert_eq!(&*k.local, "data-print");
            assert_eq!(v, "cmyk");
        }
        other => panic!("not an element: {other:?}"),
    }
}

// -----------------------------------------------------------------------------
// 3. Whitespace preserved
// -----------------------------------------------------------------------------

#[test]
fn preserves_whitespace_inside_elements() {
    // Note: html5ever drops whitespace *between* certain top-level
    // structural elements (e.g. between <html> and <head>), but inside
    // a flow container it preserves every byte. We test the latter.
    let doc = parse_html("<p>  Hello\n  world  </p>");
    let body = body_of(&doc);
    let p = doc.children(body).next().expect("the p");
    assert_eq!(direct_text(&doc, p), "  Hello\n  world  ");
}

// -----------------------------------------------------------------------------
// 4. Doctype
// -----------------------------------------------------------------------------

#[test]
fn captures_html5_doctype() {
    let doc = parse_html("<!DOCTYPE html><html><body>x</body></html>");
    let dt = doc.doctype.as_ref().expect("doctype recorded");
    assert_eq!(dt.name, "html");
    assert_eq!(dt.public_id, "");
    assert_eq!(dt.system_id, "");
    // It should also exist as a node attached to the document root.
    let has_doctype_node = doc.children(doc.root).any(|id| {
        matches!(
            &doc.node(id).kind,
            NodeKind::Doctype { name, .. } if name == "html"
        )
    });
    assert!(
        has_doctype_node,
        "doctype node missing from document children"
    );
}

// -----------------------------------------------------------------------------
// 5. Determinism via snapshot hash
// -----------------------------------------------------------------------------

#[test]
fn same_input_produces_same_snapshot_hash() {
    let html = "<h1>Hello</h1><p>World</p>";
    let snap1 = format_dom(&parse_html(html));
    let snap2 = format_dom(&parse_html(html));
    assert_eq!(snap1, snap2, "snapshots diverge:\nA={snap1}\nB={snap2}");
    let h1 = snapshot_hash(&snap1);
    let h2 = snapshot_hash(&snap2);
    assert_eq!(h1, h2);
    // Sanity: a *different* input must hash differently.
    let other = format_dom(&parse_html("<h1>Goodbye</h1><p>World</p>"));
    assert_ne!(snapshot_hash(&other), h1);
}

// -----------------------------------------------------------------------------
// 6. Malformed input doesn't panic
// -----------------------------------------------------------------------------

#[test]
fn malformed_html_does_not_panic() {
    // Unclosed <p>, stray `<`, mixed bad attributes — html5ever's error
    // recovery handles all of these. We just assert the call returns.
    let _doc = parse_html("<p>unclosed<<<>>>&garbage</span><div class=");
    // And a totally empty input.
    let empty = parse_html("");
    assert_eq!(empty.source_len, 0);
    // Document node still exists (slot 0).
    assert!(!empty.is_empty());
    assert!(matches!(empty.node(empty.root).kind, NodeKind::Document));
}

// -----------------------------------------------------------------------------
// 7. Sibling chain coherence on a slightly nested tree
// -----------------------------------------------------------------------------

#[test]
fn nested_tree_has_consistent_sibling_links() {
    let doc = parse_html("<ul><li>a</li><li>b</li><li>c</li></ul>");
    let body = body_of(&doc);
    let ul = doc.children(body).next().expect("ul present");
    assert_eq!(tag(&doc, ul), "ul");
    let lis: Vec<NodeId> = doc.children(ul).collect();
    assert_eq!(lis.len(), 3);
    for (i, &li) in lis.iter().enumerate() {
        assert_eq!(tag(&doc, li), "li");
        assert_eq!(doc.node(li).parent, Some(ul));
        let expected_prev = if i == 0 { None } else { Some(lis[i - 1]) };
        let expected_next = if i + 1 == lis.len() {
            None
        } else {
            Some(lis[i + 1])
        };
        assert_eq!(doc.node(li).prev_sibling, expected_prev);
        assert_eq!(doc.node(li).next_sibling, expected_next);
    }
}

// -----------------------------------------------------------------------------
// 8. Comments are preserved
// -----------------------------------------------------------------------------

#[test]
fn comments_are_preserved_inside_body() {
    let doc = parse_html("<body><!-- hi --><p>x</p></body>");
    let body = body_of(&doc);
    let kids: Vec<NodeId> = doc.children(body).collect();
    assert!(
        kids.iter()
            .any(|&id| matches!(&doc.node(id).kind, NodeKind::Comment(s) if s == " hi ")),
        "comment node missing among body's children"
    );
}

#[test]
fn max_depth_counts_nesting_from_root() {
    // Even empty input gets html5ever's synthetic <html><head><body>
    // wrapper, so the tree is shallow but never depth 0. Assert "shallow"
    // rather than pinning the exact synthetic-wrapper depth.
    assert!(parse_html("").max_depth() <= 4);
    assert!(parse_html("hi").max_depth() <= 4);

    // Deeply nested input must report a large depth, computed without
    // recursing — 6000 nested <div>s is far past the depth a recursive
    // walk would survive on a default thread stack, so this doubles as the
    // proof that the iterative `max_depth` is itself overflow-safe (the
    // whole reason it exists: the pipeline rejects such a tree via
    // MAX_DOM_DEPTH *before* a recursive pass descends it and aborts).
    // `max_depth` is O(n) and sub-millisecond here; the cost is html5ever's
    // parse (which is super-linear on pathological nesting — see the
    // MAX_DOM_DEPTH note in pipeline.rs), so we keep the depth modest.
    let deep = format!("{}{}", "<div>".repeat(6000), "</div>".repeat(6000));
    let depth = parse_html(&deep).max_depth();
    assert!(
        depth >= 6000,
        "expected deeply nested DOM to report depth >= 6000, got {depth}"
    );
}

#[test]
#[ignore = "diagnostic-only: prints the snapshot hash for the Phase 1 deliverable"]
fn print_phase1_deliverable_snapshot_hash() {
    let html = "<h1>Hello</h1><p>World</p>";
    let snap = format_dom(&parse_html(html));
    eprintln!("--- BEGIN SNAPSHOT ---\n{snap}--- END SNAPSHOT ---");
    let mut h = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&snap, &mut h);
    eprintln!("HASH: {:016x}", std::hash::Hasher::finish(&h));
}

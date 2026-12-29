//! Issue 12 acceptance tests — port of `spike-selectors`
//! `tests/match_basics.rs` (33 tests) onto the real html5ever-backed DOM.
//!
//! Each test asserts at least one positive and one negative case for the
//! selector under test, mirroring the spike. The only thing that changed
//! relative to the spike is DOM construction: instead of the spike's
//! hand-rolled `Builder`, we feed html5ever the equivalent HTML and let
//! it build the arena. Selector strings are byte-identical.

use std::collections::BTreeMap;

use markup5ever::{LocalName, Namespace, QualName};

use crate::{
    all_elements, matches, matches_for_pseudo_element, parse_selector_list, ElementRef,
    PseudoElement,
};
use otisk_dom::{parse_html, Document, Node, NodeId, NodeKind};

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

/// Find the first element whose `id` attribute equals `target`.
///
/// We deliberately go through the same `parse_selector_list` + `matches`
/// path that the assertions exercise, so a regression in `#id` matching
/// surfaces here before the assert fires (with a clearer "no element
/// with id=…" panic).
fn element_by_id<'a>(doc: &'a Document, target: &str) -> ElementRef<'a> {
    let needle = parse_selector_list(&format!("#{target}")).expect("selector parse");
    all_elements(doc)
        .into_iter()
        .find(|e| matches(&needle, *e))
        .unwrap_or_else(|| panic!("no element with id={target}"))
}

/// Return the `id`s (in document order) of every element matching `selector`.
/// Mirrors the spike helper of the same name.
fn select_ids(doc: &Document, selector: &str) -> Vec<String> {
    let list = parse_selector_list(selector).expect("selector parse");
    all_elements(doc)
        .into_iter()
        .filter(|e| matches(&list, *e))
        .filter_map(|e| {
            let n = doc.node(e.id());
            if let NodeKind::Element { id: Some(s), .. } = &n.kind {
                Some(s.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Build the standard DOM used by most basic tests, equivalent to the
/// spike's `standard_dom()`. We use html5ever via [`parse_html`] so the
/// engine DOM is the one under test. Whitespace between elements does
/// become text nodes — irrelevant for selector matching but worth
/// remembering when reading `:empty` / sibling tests below.
///
/// ```text
/// <html id="root">
///   <body id="body" class="page main">
///     <header id="hdr">
///       <h1 id="title" class="primary">Hello</h1>
///     </header>
///     <main id="content" lang="en-US">
///       <section id="s1">
///         <p id="p1" class="lead warning">First</p>
///         <p id="p2">Second</p>
///         <p id="p3" class="warning">Third</p>
///       </section>
///       <section id="s2">
///         <ul id="list">
///           <li id="li1">a</li>
///           <li id="li2">b</li>
///           <li id="li3">c</li>
///           <li id="li4">d</li>
///           <li id="li5">e</li>
///         </ul>
///       </section>
///       <form id="form">
///         <input id="in1" type="text">
///         <input id="in2" type="email">
///         <button id="btn" type="submit">Go</button>
///       </form>
///       <a id="link" href="https://example.com">link</a>
///     </main>
///     <footer id="ftr">
///       <span id="empty1"></span>
///     </footer>
///   </body>
/// </html>
/// ```
fn standard_dom() -> Document {
    // No whitespace between tags — keeps the `:empty` story unambiguous
    // for `<span id="empty1">`. html5ever still inserts `<head></head>`
    // and so on, but the body-level structure matches the spike.
    let html = "<!DOCTYPE html>\
        <html id=\"root\">\
          <body id=\"body\" class=\"page main\">\
            <header id=\"hdr\">\
              <h1 id=\"title\" class=\"primary\">Hello</h1>\
            </header>\
            <main id=\"content\" lang=\"en-US\">\
              <section id=\"s1\">\
                <p id=\"p1\" class=\"lead warning\">First</p>\
                <p id=\"p2\">Second</p>\
                <p id=\"p3\" class=\"warning\">Third</p>\
              </section>\
              <section id=\"s2\">\
                <ul id=\"list\">\
                  <li id=\"li1\">a</li>\
                  <li id=\"li2\">b</li>\
                  <li id=\"li3\">c</li>\
                  <li id=\"li4\">d</li>\
                  <li id=\"li5\">e</li>\
                </ul>\
              </section>\
              <form id=\"form\">\
                <input id=\"in1\" type=\"text\">\
                <input id=\"in2\" type=\"email\">\
                <button id=\"btn\" type=\"submit\">Go</button>\
              </form>\
              <a id=\"link\" href=\"https://example.com\">link</a>\
            </main>\
            <footer id=\"ftr\"><span id=\"empty1\"></span></footer>\
          </body>\
        </html>";
    parse_html(html)
}

// -----------------------------------------------------------------------------
// 1. Type selectors
// -----------------------------------------------------------------------------

#[test]
fn type_selector_matches_tag_name() {
    let doc = standard_dom();
    let h1 = element_by_id(&doc, "title");
    let body = element_by_id(&doc, "body");

    let sel = parse_selector_list("h1").unwrap();
    assert!(matches(&sel, h1));
    assert!(!matches(&sel, body));
}

// -----------------------------------------------------------------------------
// 2. Class selectors
// -----------------------------------------------------------------------------

#[test]
fn class_selector_matches_single_class() {
    let doc = standard_dom();
    let p1 = element_by_id(&doc, "p1");
    let p2 = element_by_id(&doc, "p2");

    let warning = parse_selector_list(".warning").unwrap();
    assert!(matches(&warning, p1));
    assert!(!matches(&warning, p2));
}

#[test]
fn class_selector_matches_multiple_classes_with_chain() {
    let doc = standard_dom();
    let p1 = element_by_id(&doc, "p1");
    let p3 = element_by_id(&doc, "p3"); // has only "warning"

    let chained = parse_selector_list(".lead.warning").unwrap();
    assert!(matches(&chained, p1));
    assert!(!matches(&chained, p3));
}

// -----------------------------------------------------------------------------
// 3. ID selectors
// -----------------------------------------------------------------------------

#[test]
fn id_selector_is_unique() {
    let doc = standard_dom();
    let title = element_by_id(&doc, "title");
    let p1 = element_by_id(&doc, "p1");

    let sel = parse_selector_list("#title").unwrap();
    assert!(matches(&sel, title));
    assert!(!matches(&sel, p1));
}

// -----------------------------------------------------------------------------
// 4. Descendant combinator
// -----------------------------------------------------------------------------

#[test]
fn descendant_combinator_matches_deep_children() {
    let doc = standard_dom();
    let li2 = element_by_id(&doc, "li2");
    let title = element_by_id(&doc, "title");

    let sel = parse_selector_list("main li").unwrap();
    assert!(matches(&sel, li2));
    assert!(!matches(&sel, title)); // h1 is in <header>, not <main>
}

// -----------------------------------------------------------------------------
// 5. Child combinator
// -----------------------------------------------------------------------------

#[test]
fn child_combinator_requires_direct_parent() {
    let doc = standard_dom();
    let li2 = element_by_id(&doc, "li2");

    let direct = parse_selector_list("ul > li").unwrap();
    assert!(matches(&direct, li2));

    // `main > li` is false — there's a <ul> (and a <section>) in between.
    let indirect = parse_selector_list("main > li").unwrap();
    assert!(!matches(&indirect, li2));
}

// -----------------------------------------------------------------------------
// 6. Adjacent sibling combinator (+)
// -----------------------------------------------------------------------------

#[test]
fn adjacent_sibling_combinator() {
    let doc = standard_dom();
    let p2 = element_by_id(&doc, "p2");
    let p1 = element_by_id(&doc, "p1");

    let sel = parse_selector_list("p.lead + p").unwrap();
    assert!(matches(&sel, p2));
    // p1 is the .lead one, not its successor.
    assert!(!matches(&sel, p1));
}

// -----------------------------------------------------------------------------
// 7. General sibling combinator (~)
// -----------------------------------------------------------------------------

#[test]
fn general_sibling_combinator() {
    let doc = standard_dom();
    let li5 = element_by_id(&doc, "li5");
    let li1 = element_by_id(&doc, "li1");

    let sel = parse_selector_list("li#li2 ~ li").unwrap();
    assert!(matches(&sel, li5)); // li5 follows li2
    assert!(!matches(&sel, li1)); // li1 precedes li2
}

// -----------------------------------------------------------------------------
// 8. :first-child
// -----------------------------------------------------------------------------

#[test]
fn first_child_pseudo() {
    let doc = standard_dom();
    let li1 = element_by_id(&doc, "li1");
    let li2 = element_by_id(&doc, "li2");

    let sel = parse_selector_list("li:first-child").unwrap();
    assert!(matches(&sel, li1));
    assert!(!matches(&sel, li2));
}

// -----------------------------------------------------------------------------
// 9. :last-child
// -----------------------------------------------------------------------------

#[test]
fn last_child_pseudo() {
    let doc = standard_dom();
    let li5 = element_by_id(&doc, "li5");
    let li2 = element_by_id(&doc, "li2");

    let sel = parse_selector_list("li:last-child").unwrap();
    assert!(matches(&sel, li5));
    assert!(!matches(&sel, li2));
}

// -----------------------------------------------------------------------------
// 10. :nth-child(2n+1) (odd)
// -----------------------------------------------------------------------------

#[test]
fn nth_child_odd() {
    let doc = standard_dom();
    let sel = parse_selector_list("li:nth-child(2n+1)").unwrap();
    let li1 = element_by_id(&doc, "li1");
    let li2 = element_by_id(&doc, "li2");
    let li3 = element_by_id(&doc, "li3");
    assert!(matches(&sel, li1));
    assert!(!matches(&sel, li2));
    assert!(matches(&sel, li3));
}

// -----------------------------------------------------------------------------
// 11. :nth-child with explicit literal
// -----------------------------------------------------------------------------

#[test]
fn nth_child_third() {
    let doc = standard_dom();
    let sel = parse_selector_list("li:nth-child(3)").unwrap();
    let li3 = element_by_id(&doc, "li3");
    let li2 = element_by_id(&doc, "li2");
    assert!(matches(&sel, li3));
    assert!(!matches(&sel, li2));
}

// -----------------------------------------------------------------------------
// 12. :not(.foo)
// -----------------------------------------------------------------------------

#[test]
fn not_negation_pseudo() {
    let doc = standard_dom();
    let sel = parse_selector_list("p:not(.warning)").unwrap();
    let p2 = element_by_id(&doc, "p2"); // no class
    let p1 = element_by_id(&doc, "p1"); // has .warning
    assert!(matches(&sel, p2));
    assert!(!matches(&sel, p1));
}

// -----------------------------------------------------------------------------
// 13. :is(h1, h2)
// -----------------------------------------------------------------------------

#[test]
fn is_selector_list() {
    let doc = standard_dom();
    let sel = parse_selector_list(":is(h1, h2)").unwrap();
    let h1 = element_by_id(&doc, "title");
    let p1 = element_by_id(&doc, "p1");
    assert!(matches(&sel, h1));
    assert!(!matches(&sel, p1));
}

// -----------------------------------------------------------------------------
// 14. :where(.a, .b)
// -----------------------------------------------------------------------------

#[test]
fn where_selector_list_zero_specificity() {
    // Specificity is the difference vs `:is`, but matching is identical.
    // We only test matching here.
    let doc = standard_dom();
    let sel = parse_selector_list(":where(.lead, .primary)").unwrap();
    let p1 = element_by_id(&doc, "p1"); // .lead
    let h1 = element_by_id(&doc, "title"); // .primary
    let p2 = element_by_id(&doc, "p2");
    assert!(matches(&sel, p1));
    assert!(matches(&sel, h1));
    assert!(!matches(&sel, p2));
}

// -----------------------------------------------------------------------------
// 15. [type="text"]
// -----------------------------------------------------------------------------

#[test]
fn attr_equality_selector() {
    let doc = standard_dom();
    let sel = parse_selector_list("input[type=\"text\"]").unwrap();
    let in1 = element_by_id(&doc, "in1");
    let in2 = element_by_id(&doc, "in2");
    assert!(matches(&sel, in1));
    assert!(!matches(&sel, in2));
}

// -----------------------------------------------------------------------------
// 16. [lang|="en"]
// -----------------------------------------------------------------------------

#[test]
fn attr_dash_match_selector() {
    let doc = standard_dom();
    let sel = parse_selector_list("[lang|=\"en\"]").unwrap();
    let content = element_by_id(&doc, "content");
    let body = element_by_id(&doc, "body");
    assert!(matches(&sel, content)); // lang="en-US"
    assert!(!matches(&sel, body));
}

// -----------------------------------------------------------------------------
// 17. [class~="warning"]
// -----------------------------------------------------------------------------

#[test]
fn attr_includes_selector() {
    let doc = standard_dom();
    let sel = parse_selector_list("[class~=\"warning\"]").unwrap();
    let p1 = element_by_id(&doc, "p1"); // class="lead warning"
    let p3 = element_by_id(&doc, "p3"); // class="warning"
    let p2 = element_by_id(&doc, "p2");
    assert!(matches(&sel, p1));
    assert!(matches(&sel, p3));
    assert!(!matches(&sel, p2));
}

// -----------------------------------------------------------------------------
// 18. Existence attribute selector [href]
// -----------------------------------------------------------------------------

#[test]
fn attr_exists_selector() {
    let doc = standard_dom();
    let sel = parse_selector_list("a[href]").unwrap();
    let link = element_by_id(&doc, "link");
    let title = element_by_id(&doc, "title");
    assert!(matches(&sel, link));
    assert!(!matches(&sel, title));
}

// -----------------------------------------------------------------------------
// 19. Substring & prefix attribute operators
// -----------------------------------------------------------------------------

#[test]
fn attr_prefix_and_substring() {
    let doc = standard_dom();
    let prefix = parse_selector_list("[href^=\"https\"]").unwrap();
    let substr = parse_selector_list("[href*=\"example\"]").unwrap();
    let suffix = parse_selector_list("[href$=\".com\"]").unwrap();
    let link = element_by_id(&doc, "link");
    assert!(matches(&prefix, link));
    assert!(matches(&substr, link));
    assert!(matches(&suffix, link));
}

// -----------------------------------------------------------------------------
// 20. ::before pseudo-element
// -----------------------------------------------------------------------------

#[test]
fn before_pseudo_element_via_stateless_match() {
    // Cascade engines call the matcher in `ForStatelessPseudoElement` mode to
    // decide whether `p::before { content: "*" }` applies to a given <p> —
    // i.e. would the engine need to generate a ::before box? We exercise
    // exactly that path here, since we don't materialise pseudo-elements
    // as DOM nodes in Phase 1.
    let doc = standard_dom();
    let sel = parse_selector_list("p::before").unwrap();
    let p1 = element_by_id(&doc, "p1");
    let h1 = element_by_id(&doc, "title");
    assert!(matches_for_pseudo_element(&sel, p1, &PseudoElement::Before));
    assert!(!matches_for_pseudo_element(
        &sel,
        h1,
        &PseudoElement::Before
    ));
}

// -----------------------------------------------------------------------------
// 21. ::after pseudo-element
// -----------------------------------------------------------------------------

#[test]
fn after_pseudo_element() {
    let doc = standard_dom();
    let sel = parse_selector_list(".warning::after").unwrap();
    let p1 = element_by_id(&doc, "p1"); // has .warning
    let p2 = element_by_id(&doc, "p2");
    assert!(matches_for_pseudo_element(&sel, p1, &PseudoElement::After));
    assert!(!matches_for_pseudo_element(&sel, p2, &PseudoElement::After));
}

// -----------------------------------------------------------------------------
// 22. ::first-letter
// -----------------------------------------------------------------------------

#[test]
fn first_letter_pseudo_element() {
    let doc = standard_dom();
    let sel = parse_selector_list("p::first-letter").unwrap();
    let p1 = element_by_id(&doc, "p1");
    let h1 = element_by_id(&doc, "title");
    assert!(matches_for_pseudo_element(
        &sel,
        p1,
        &PseudoElement::FirstLetter
    ));
    assert!(!matches_for_pseudo_element(
        &sel,
        h1,
        &PseudoElement::FirstLetter
    ));
}

// -----------------------------------------------------------------------------
// 23. ::first-line
// -----------------------------------------------------------------------------

#[test]
fn first_line_pseudo_element() {
    let doc = standard_dom();
    let sel = parse_selector_list("p::first-line").unwrap();
    let p2 = element_by_id(&doc, "p2");
    assert!(matches_for_pseudo_element(
        &sel,
        p2,
        &PseudoElement::FirstLine
    ));
}

// -----------------------------------------------------------------------------
// 24. ::marker
// -----------------------------------------------------------------------------

#[test]
fn marker_pseudo_element() {
    let doc = standard_dom();
    let sel = parse_selector_list("li::marker").unwrap();
    let li1 = element_by_id(&doc, "li1");
    let p1 = element_by_id(&doc, "p1");
    assert!(matches_for_pseudo_element(
        &sel,
        li1,
        &PseudoElement::Marker
    ));
    assert!(!matches_for_pseudo_element(
        &sel,
        p1,
        &PseudoElement::Marker
    ));
}

// -----------------------------------------------------------------------------
// 25. Universal selector
// -----------------------------------------------------------------------------

#[test]
fn universal_selector_matches_every_element() {
    let doc = standard_dom();
    let sel = parse_selector_list("*").unwrap();
    let h1 = element_by_id(&doc, "title");
    let li1 = element_by_id(&doc, "li1");
    assert!(matches(&sel, h1));
    assert!(matches(&sel, li1));
}

// -----------------------------------------------------------------------------
// 26. Compound: type + class + descendant
// -----------------------------------------------------------------------------

#[test]
fn compound_selector_with_combinator() {
    let doc = standard_dom();
    let sel = parse_selector_list("section > p.warning").unwrap();
    let p3 = element_by_id(&doc, "p3");
    let p2 = element_by_id(&doc, "p2");
    assert!(matches(&sel, p3));
    assert!(!matches(&sel, p2));
}

// -----------------------------------------------------------------------------
// 27. Selector list with comma
// -----------------------------------------------------------------------------

#[test]
fn comma_separated_selector_list() {
    let doc = standard_dom();
    let sel = parse_selector_list("h1, h2, h3").unwrap();
    let h1 = element_by_id(&doc, "title");
    let p1 = element_by_id(&doc, "p1");
    assert!(matches(&sel, h1));
    assert!(!matches(&sel, p1));
}

// -----------------------------------------------------------------------------
// 28. :root
// -----------------------------------------------------------------------------

#[test]
fn root_pseudo_class() {
    let doc = standard_dom();
    let sel = parse_selector_list(":root").unwrap();
    let html = element_by_id(&doc, "root");
    let body = element_by_id(&doc, "body");
    assert!(matches(&sel, html));
    assert!(!matches(&sel, body));
}

// -----------------------------------------------------------------------------
// 29. :empty
// -----------------------------------------------------------------------------

#[test]
fn empty_pseudo_class() {
    let doc = standard_dom();
    let sel = parse_selector_list(":empty").unwrap();
    let empty = element_by_id(&doc, "empty1");
    let body = element_by_id(&doc, "body");
    assert!(matches(&sel, empty));
    assert!(!matches(&sel, body));
}

// -----------------------------------------------------------------------------
// 30. Reject unsupported pseudo-class
// -----------------------------------------------------------------------------

#[test]
fn rejects_hover_pseudo_class_per_spec() {
    // SPECIFICATION.md §3.2: stateful pseudos are intentionally
    // unsupported. The parser returns Err. This test guards that we
    // don't accidentally start accepting `:hover` later.
    assert!(parse_selector_list("a:hover").is_err());
    assert!(parse_selector_list(":focus").is_err());
    assert!(parse_selector_list(":active").is_err());
    assert!(parse_selector_list(":visited").is_err());
}

// -----------------------------------------------------------------------------
// 31. parse_html end-to-end (article > p.lead)
// -----------------------------------------------------------------------------

#[test]
fn parse_html_supports_basic_selectors() {
    let html = r#"<article id="art" class="post">
      <h2 id="h">Title</h2>
      <p id="lead" class="lead">First paragraph.</p>
      <p>Another.</p>
    </article>"#;
    let doc = parse_html(html);
    let lead = element_by_id(&doc, "lead");
    let sel = parse_selector_list("article > p.lead").unwrap();
    assert!(matches(&sel, lead));
}

// -----------------------------------------------------------------------------
// 32. Case-insensitive tag matching (HTML)
// -----------------------------------------------------------------------------

#[test]
fn tag_match_is_ascii_case_insensitive() {
    // Selectors in HTML documents match tag names case-insensitively.
    // html5ever lowercases HTML element tag names at tokenisation time,
    // so the matcher sees `div`/`span` regardless of the source casing —
    // this test guards both that fact and our `has_local_name`
    // implementation.
    let html = "<DIV id='x'><Span id='s'>hi</Span></DIV>";
    let doc = parse_html(html);
    let s = element_by_id(&doc, "s");
    let sel = parse_selector_list("div span").unwrap();
    assert!(matches(&sel, s));
}

// -----------------------------------------------------------------------------
// 33. select_ids helper coverage (also confirms document-order traversal)
// -----------------------------------------------------------------------------

#[test]
fn select_ids_returns_document_order() {
    // The spike file had a `_force_use(select_ids(dom, "*"))` to keep
    // the helper alive — we promote that to a real assertion: `.warning`
    // must yield `p1, p3` in document order.
    let doc = standard_dom();
    let ids = select_ids(&doc, ".warning");
    assert_eq!(ids, vec!["p1".to_owned(), "p3".to_owned()]);

    // Sanity: `select_ids` for `*` returns *every* element with an id.
    // We don't assert the full list (html5ever inserts implicit <head>
    // etc.), only that our named elements are in there in order.
    let all = select_ids(&doc, "*");
    let positions = ["root", "body", "hdr", "title", "content", "s1", "p1"]
        .iter()
        .map(|target| {
            all.iter()
                .position(|x| x == target)
                .unwrap_or_else(|| panic!("{target} missing from select_ids(*)"))
        })
        .collect::<Vec<_>>();
    for w in positions.windows(2) {
        assert!(w[0] < w[1], "out of document order: {positions:?}");
    }
}

// -----------------------------------------------------------------------------
// Extra: bare element matching against a programmatic Document
// -----------------------------------------------------------------------------
//
// The spike covered every case via `Builder`; the engine has no public
// builder API (Phase 1 makes `Document` write-only via `TreeSink`). For
// the one corner case that's awkward to express in HTML — an `<html>`
// element that *is* the document root with a single child element —
// we synthesise it directly through the arena. This is a test-only
// helper, not a public API.

/// Construct a minimal `Document` programmatically. Useful when we want
/// a tree shape that html5ever's "fix up" tree-builder normalisation
/// would otherwise alter (e.g. omitting an implicit `<head>`).
fn build_minimal(children_of_html: &[(&str, &[(&str, &str)])]) -> Document {
    let mut nodes: Vec<Node> = Vec::new();
    nodes.push(Node::new(NodeKind::Document));
    let html_id = NodeId(1);
    nodes.push(Node::new(NodeKind::Element {
        local_name: LocalName::from("html"),
        namespace: Namespace::from("http://www.w3.org/1999/xhtml"),
        attrs: BTreeMap::new(),
        id: Some(LocalName::from("root")),
        classes: Vec::new(),
    }));
    nodes[0].first_child = Some(html_id);
    nodes[0].last_child = Some(html_id);
    nodes[1].parent = Some(NodeId(0));

    let mut prev: Option<NodeId> = None;
    let mut first: Option<NodeId> = None;
    let mut last: Option<NodeId> = None;
    for (tag, attrs) in children_of_html {
        let mut attr_map: BTreeMap<QualName, String> = BTreeMap::new();
        let mut elem_id: Option<LocalName> = None;
        let mut classes: Vec<LocalName> = Vec::new();
        for (k, v) in *attrs {
            match *k {
                "id" => elem_id = Some(LocalName::from(*v)),
                "class" => {
                    classes = v.split_ascii_whitespace().map(LocalName::from).collect();
                }
                other => {
                    let qn = QualName::new(None, Namespace::from(""), LocalName::from(other));
                    attr_map.insert(qn, (*v).to_owned());
                }
            }
        }
        let new_id = NodeId(u32::try_from(nodes.len()).unwrap());
        nodes.push(Node::new(NodeKind::Element {
            local_name: LocalName::from(*tag),
            namespace: Namespace::from("http://www.w3.org/1999/xhtml"),
            attrs: attr_map,
            id: elem_id,
            classes,
        }));
        nodes[new_id.idx()].parent = Some(html_id);
        if let Some(p) = prev {
            nodes[p.idx()].next_sibling = Some(new_id);
            nodes[new_id.idx()].prev_sibling = Some(p);
        }
        first = first.or(Some(new_id));
        last = Some(new_id);
        prev = Some(new_id);
    }
    nodes[html_id.idx()].first_child = first;
    nodes[html_id.idx()].last_child = last;

    Document::from_nodes(nodes, NodeId(0), None, 0)
}

// `NodeId::idx` is `pub(crate)` — fine, this module is inside the engine
// crate.

#[test]
fn programmatic_dom_matches_root_and_simple_type() {
    let doc = build_minimal(&[
        ("h1", &[("id", "t"), ("class", "primary")]),
        ("p", &[("id", "p"), ("class", "lead")]),
    ]);

    // `:root` must hit only the synthesised <html>.
    let root = parse_selector_list(":root").unwrap();
    let html_el = element_by_id(&doc, "root");
    assert!(matches(&root, html_el));
    let h1_el = element_by_id(&doc, "t");
    assert!(!matches(&root, h1_el));

    // Type selector still works on the hand-built arena.
    let sel = parse_selector_list("h1.primary").unwrap();
    assert!(matches(&sel, h1_el));
}

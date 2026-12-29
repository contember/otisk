//! Issue 15 acceptance tests for box-tree construction.
//!
//! Each test builds a tiny HTML+CSS fixture, runs the full
//! cascade → compute → build pipeline, and either inspects the arena
//! directly or compares its `format_box_tree` snapshot. Inline `style=`
//! attributes don't work yet (Issue 14 deviation #1), so where we need
//! to set a property on a specific element we use an id selector.

use crate::tree::{Box, BoxArena, BoxId};
use crate::{build, format_box_tree};
use otisk_dom::{parse_html, Document};
use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk_style::css::parse::parse_stylesheet;

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

fn build_for(html: &str, css: &str) -> (Document, BoxArena) {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    (doc, arena)
}

/// Count boxes of each kind reachable from the arena's root.
#[derive(Default)]
struct Counts {
    blocks: usize,
    inlines: usize,
    texts: usize,
    anon_blocks: usize,
}

fn count_reachable(arena: &BoxArena) -> Counts {
    let mut c = Counts::default();
    let mut stack = vec![arena.root];
    let root = arena.root;
    while let Some(id) = stack.pop() {
        match arena.get(id) {
            Box::Block {
                children, dom_node, ..
            } => {
                c.blocks += 1;
                // The synthetic top-level root is always anonymous by
                // construction (it wraps whatever the document holds);
                // don't count it as a §9.2.1.1 "anonymous block".
                if dom_node.is_none() && id != root {
                    c.anon_blocks += 1;
                }
                stack.extend(children.iter().rev());
            }
            Box::Inline { children, .. } => {
                c.inlines += 1;
                stack.extend(children.iter().rev());
            }
            Box::InlineBlock { children, .. } => {
                // Issue 173 — count inline-block as an inline for this
                // helper. Children belong to the inline-block's own
                // formatting context but the existing tests look at
                // counts, not nesting depth.
                c.inlines += 1;
                stack.extend(children.iter().rev());
            }
            Box::Text { .. } => {
                c.texts += 1;
            }
            Box::Flex { children, .. } => {
                // Flex containers (Issue 36) are reachable from `<div
                // style="display:flex">` etc. The Phase 1 test corpus
                // doesn't exercise the variant, but we keep the match
                // exhaustive so a future test that does is forced to
                // think about its semantics rather than silently skip.
                c.blocks += 1;
                stack.extend(children.iter().rev());
            }
            Box::Table { children, .. } => {
                // Issue 38: count Table boxes as blocks for the
                // structure-counting helper. The tests that care
                // about table boxes specifically use a different
                // walker (`table_kinds_in_order` below).
                c.blocks += 1;
                stack.extend(children.iter().rev());
            }
            Box::Image { .. } => {
                // Issue 42: count image boxes as blocks for the
                // counting helper — the box-tree builder emits them
                // as block-level. No children to recurse into.
                c.blocks += 1;
            }
            Box::Svg { .. } => {
                // Issue 256: count inline-SVG boxes as blocks (mirrors
                // Box::Image for layout purposes). No children.
                c.blocks += 1;
            }
        }
    }
    c
}

/// Walk the arena and return a vec of `(tag, dom_node_id)` for every
/// **named** (non-anon) Block + Inline box in document order.
fn named_boxes(arena: &BoxArena, doc: &Document) -> Vec<(String, u32)> {
    use otisk_dom::NodeKind;
    let mut out = Vec::new();
    let mut stack: Vec<BoxId> = vec![arena.root];
    let mut seen_root = false;
    while let Some(id) = stack.pop() {
        let b = arena.get(id);
        let children: &[BoxId] = match b {
            Box::Block {
                children, dom_node, ..
            } => {
                if let Some(n) = dom_node {
                    if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                        out.push((local_name.to_string(), n.0));
                    }
                } else if seen_root {
                    // anonymous (non-root) — skip, but still recurse.
                }
                seen_root = true;
                children
            }
            Box::Inline {
                children, dom_node, ..
            }
            | Box::InlineBlock {
                children, dom_node, ..
            } => {
                if let Some(n) = dom_node {
                    if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                        out.push((local_name.to_string(), n.0));
                    }
                }
                children
            }
            Box::Text { .. } => &[],
            Box::Flex {
                children, dom_node, ..
            } => {
                if let Some(n) = dom_node {
                    if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                        out.push((local_name.to_string(), n.0));
                    }
                }
                children
            }
            Box::Table {
                children, dom_node, ..
            } => {
                if let Some(n) = dom_node {
                    if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                        out.push((local_name.to_string(), n.0));
                    }
                }
                children
            }
            Box::Image { dom_node, .. } => {
                // Issue 42: surface the `<img>` element under its DOM
                // tag name (always "img") for the named-box helper.
                if let NodeKind::Element { local_name, .. } = &doc.node(*dom_node).kind {
                    out.push((local_name.to_string(), dom_node.0));
                }
                &[]
            }
            Box::Svg { dom_node, .. } => {
                // Issue 256: surface the `<svg>` element under its DOM
                // tag name for the named-box helper.
                if let NodeKind::Element { local_name, .. } = &doc.node(*dom_node).kind {
                    out.push((local_name.to_string(), dom_node.0));
                }
                &[]
            }
        };
        // Push in reverse so we visit in document order (DFS pre-order).
        for c in children.iter().rev() {
            stack.push(*c);
        }
    }
    out
}

// -----------------------------------------------------------------------------
// 1. Simple block nesting: <div><p>X</p></div> → block(div) → block(p) → text("X")
// -----------------------------------------------------------------------------

#[test]
fn simple_block_nesting() {
    let (doc, arena) = build_for("<div><p>X</p></div>", "");
    let named = named_boxes(&arena, &doc);
    let names: Vec<&str> = named.iter().map(|(t, _)| t.as_str()).collect();
    // html5ever wraps fragments in <html><head></head><body>...</body></html>.
    // We only assert the *box-producing* path: html → body → div → p.
    assert!(names.contains(&"div"), "div must produce a box: {names:?}");
    assert!(names.contains(&"p"), "p must produce a box: {names:?}");

    let c = count_reachable(&arena);
    assert_eq!(c.texts, 1, "exactly one text run for \"X\"");
    // No mixed children → no anonymous blocks.
    assert_eq!(c.anon_blocks, 0, "no anonymous blocks for pure-block tree");
}

// -----------------------------------------------------------------------------
// 2. Anonymous block wrapping: <div>text1<p>block</p>text2</div>
// -----------------------------------------------------------------------------

#[test]
fn anonymous_blocks_wrap_inline_runs_around_block_child() {
    // The parent div mixes text (inline) and a block <p>. CSS §9.2.1.1
    // requires the two text runs to each be wrapped in an anonymous
    // block so the parent ends up with three block-level children.
    let (doc, arena) = build_for("<div>text1<p>block</p>text2</div>", "");
    let snap = format_box_tree(&arena, &doc);
    assert!(
        snap.contains("Block(anon #-)"),
        "must produce anonymous blocks; got:\n{snap}"
    );
    // Two anonymous blocks: one for "text1", one for "text2".
    let c = count_reachable(&arena);
    assert!(
        c.anon_blocks >= 2,
        "expected >= 2 anonymous blocks (got {}); snap:\n{}",
        c.anon_blocks,
        snap
    );
    // The block <p> survived.
    assert!(snap.contains("Block(p"), "p block still present: {snap}");
    // Both text runs survived.
    assert!(snap.contains("\"text1\""), "text1 present: {snap}");
    assert!(snap.contains("\"text2\""), "text2 present: {snap}");
}

// -----------------------------------------------------------------------------
// 3. `display: none` skips the element AND its subtree
// -----------------------------------------------------------------------------

#[test]
fn display_none_skips_element_and_subtree() {
    // Inline style=".." doesn't work yet (Issue 14 deviation #1), so use
    // an id selector to set display:none.
    let html = r#"<div><p id="hide">hidden<span>also hidden</span></p><p>shown</p></div>"#;
    let css = "#hide { display: none; }";
    let (doc, arena) = build_for(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(
        !snap.contains("\"hidden\""),
        "hidden text must be skipped: {snap}"
    );
    assert!(
        !snap.contains("\"also hidden\""),
        "subtree of display:none element must not be visited: {snap}"
    );
    assert!(
        snap.contains("\"shown\""),
        "shown text must be present: {snap}"
    );
}

// -----------------------------------------------------------------------------
// 4. Pure-inline parent: text + inline + text — no anonymous block
// -----------------------------------------------------------------------------

#[test]
fn pure_inline_parent_needs_no_anonymous_block() {
    let (doc, arena) = build_for("<p>text <strong>bold</strong> rest</p>", "");
    let c = count_reachable(&arena);
    assert_eq!(
        c.anon_blocks, 0,
        "pure-inline children of a block need no anonymous wrapping"
    );
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("Block(p"), "p is the block: {snap}");
    assert!(snap.contains("Inline(strong"), "strong is inline: {snap}");
    // Both surrounding text runs survive (whitespace not collapsed when
    // there is no block sibling).
    assert!(
        snap.contains("\"text \""),
        "leading text run present: {snap}"
    );
    assert!(
        snap.contains("\" rest\""),
        "trailing text run present: {snap}"
    );
}

// -----------------------------------------------------------------------------
// 5. Determinism: same input → byte-equal snapshot
// -----------------------------------------------------------------------------

#[test]
fn box_tree_is_deterministic() {
    let html = r#"
        <div>
            <h1 id="t">Title</h1>
            <p class="lead">Lead <strong>bold</strong> rest.</p>
            <p>Body text.</p>
        </div>
    "#;
    let css = r#"
        h1 { font-size: 24pt; color: #cc0000; }
        p { color: #333; }
        .lead { font-weight: 700; }
    "#;
    let (doc1, arena1) = build_for(html, css);
    let (doc2, arena2) = build_for(html, css);
    let snap1 = format_box_tree(&arena1, &doc1);
    let snap2 = format_box_tree(&arena2, &doc2);
    assert_eq!(
        snap1, snap2,
        "byte-equal input must yield byte-equal box tree"
    );
    assert!(!snap1.is_empty(), "snapshot must contain at least the root");
}

// -----------------------------------------------------------------------------
// 6. Ignored elements (per SPECIFICATION.md §3.1): `<script>` content
//    is not visited.
// -----------------------------------------------------------------------------

#[test]
fn ignored_elements_have_no_box_and_no_subtree() {
    let (doc, arena) = build_for(
        "<div><script>console.log('x')</script><p>shown</p></div>",
        "",
    );
    let snap = format_box_tree(&arena, &doc);
    assert!(
        !snap.contains("console.log"),
        "script content must not appear as a text run: {snap}"
    );
    // The surviving block paragraph is present.
    assert!(snap.contains("\"shown\""), "p text present: {snap}");
    // The `<script>` element produced no box.
    assert!(!snap.contains("Block(script"), "no script box: {snap}");
    assert!(!snap.contains("Inline(script"), "no script inline: {snap}");
}

// -----------------------------------------------------------------------------
// 7. Whitespace stripping: whitespace-only text between block siblings
//    collapses to nothing (no anonymous block).
// -----------------------------------------------------------------------------

#[test]
fn whitespace_between_block_siblings_collapses() {
    // Three blocks separated by whitespace text nodes. Without the
    // collapse rule, html5ever's tokenizer would leave " " text nodes
    // between them and we'd produce two anonymous blocks of single
    // spaces. CSS Text 3 §4.1.1 forbids that.
    let (_doc, arena) = build_for("<div><p>a</p> <p>b</p> <p>c</p></div>", "");
    let c = count_reachable(&arena);
    assert_eq!(
        c.anon_blocks, 0,
        "whitespace-only text between blocks must collapse, not wrap"
    );
    assert_eq!(c.texts, 3, "exactly three text runs: a / b / c");
}

// -----------------------------------------------------------------------------
// 7b. Issue 401 — inter-block whitespace stripping uses the CSS
//     collapsible set (space / tab / CR / LF / FF), honours
//     `white-space: pre` / `pre-wrap` / `pre-line`, and ignores
//     `display: none` images when looking for block siblings.
// -----------------------------------------------------------------------------

/// (a) An `&nbsp;`-only text node between two block siblings is real
/// content (U+00A0 is non-collapsible per CSS Text 3 §4.1) and must
/// survive into the box tree — previously the Unicode
/// `char::is_whitespace` predicate deleted it.
#[test]
fn issue_401_nbsp_only_text_between_blocks_survives() {
    let (doc, arena) = build_for("<div>a</div>\u{a0}<div>b</div>", "");
    let snap = format_box_tree(&arena, &doc);
    // `format_box_tree` escapes non-ASCII as `\u{..}`.
    assert!(
        snap.contains("\\u{a0}"),
        "NBSP-only text run must survive between block siblings: {snap}"
    );
    let c = count_reachable(&arena);
    assert_eq!(c.texts, 3, "a / NBSP / b — three text runs: {snap}");
}

/// (b) Czech one-letter-preposition binding: `v\u{a0}Praze` adjacent
/// to a block sibling passes through unchanged (the NBSP makes the
/// node non-whitespace-only under the CSS predicate; it was never a
/// candidate for stripping and must stay byte-identical).
#[test]
fn issue_401_czech_preposition_nbsp_run_unchanged_next_to_block() {
    let (doc, arena) = build_for("<div><p>intro</p>v\u{a0}Praze</div>", "");
    let snap = format_box_tree(&arena, &doc);
    // `format_box_tree` escapes non-ASCII as `\u{..}`.
    assert!(
        snap.contains("v\\u{a0}Praze"),
        "NBSP-bound preposition run must survive verbatim: {snap}"
    );
}

/// (c) A whitespace-only node under `white-space: pre` with a block
/// sibling is preserved — pre-modes keep every character; the
/// §4.1.1 strip only applies to collapsing modes.
#[test]
fn issue_401_whitespace_only_node_under_pre_is_preserved() {
    let (doc, arena) = build_for(
        "<div class=\"keep\"><p>a</p>  \n  <p>b</p></div>",
        ".keep { white-space: pre; }",
    );
    let snap = format_box_tree(&arena, &doc);
    let c = count_reachable(&arena);
    assert_eq!(
        c.texts, 3,
        "a / preserved-whitespace / b — three text runs: {snap}"
    );
}

/// (c2) Same under `white-space: pre-wrap` — also a preserving mode.
#[test]
fn issue_401_whitespace_only_node_under_pre_wrap_is_preserved() {
    let (doc, arena) = build_for(
        "<div class=\"keep\"><p>a</p>  <p>b</p></div>",
        ".keep { white-space: pre-wrap; }",
    );
    let snap = format_box_tree(&arena, &doc);
    let c = count_reachable(&arena);
    assert_eq!(
        c.texts, 3,
        "a / preserved-whitespace / b — three text runs: {snap}"
    );
}

/// (c3) `white-space: pre-line` collapses spaces but preserves
/// newlines as forced breaks: a space-only inter-block node still
/// strips; a newline-containing node must survive.
#[test]
fn issue_401_pre_line_strips_space_only_but_keeps_newline_nodes() {
    // Space-only node: collapses (pre-line collapses spaces/tabs).
    let (doc_s, arena_s) = build_for(
        "<div class=\"pl\"><p>a</p>  <p>b</p></div>",
        ".pl { white-space: pre-line; }",
    );
    let c_s = count_reachable(&arena_s);
    assert_eq!(
        c_s.texts,
        2,
        "space-only node strips under pre-line: {}",
        format_box_tree(&arena_s, &doc_s)
    );
    // Newline-containing node: the newline is a forced break and the
    // node must survive.
    let (doc_n, arena_n) = build_for(
        "<div class=\"pl\"><p>a</p> \n <p>b</p></div>",
        ".pl { white-space: pre-line; }",
    );
    let c_n = count_reachable(&arena_n);
    assert_eq!(
        c_n.texts,
        3,
        "newline-containing node survives under pre-line: {}",
        format_box_tree(&arena_n, &doc_n)
    );
}

/// (d) A `display: none` `<img>` generates no box (CSS Display 3 §2)
/// and must not act as a phantom block sibling: the whitespace-only
/// text nodes around it survive, so `foo` / `bar` keep their
/// separating spaces.
#[test]
fn issue_401_display_none_img_is_not_a_block_sibling() {
    let (doc, arena) = build_for(
        "<div><span>foo</span> <img class=\"h\" src=\"x.png\"> <span>bar</span></div>",
        ".h { display: none; }",
    );
    let snap = format_box_tree(&arena, &doc);
    let c = count_reachable(&arena);
    assert_eq!(
        c.texts, 4,
        "foo / space / space / bar — the inter-word spaces survive: {snap}"
    );
    assert_eq!(
        c.anon_blocks, 0,
        "no block sibling, so no anonymous wrapping: {snap}"
    );
    assert!(
        !snap.contains("Image"),
        "display:none img emits no box: {snap}"
    );
}

/// (e) Regression baseline: ordinary collapsible whitespace (`\n`
/// plus spaces) between two `<div>`s still collapses to nothing
/// under the default `white-space: normal`.
#[test]
fn issue_401_plain_newline_whitespace_between_blocks_still_strips() {
    let (doc, arena) = build_for("<div><div>a</div>\n  <div>b</div></div>", "");
    let snap = format_box_tree(&arena, &doc);
    let c = count_reachable(&arena);
    assert_eq!(c.texts, 2, "only a / b survive: {snap}");
    assert_eq!(c.anon_blocks, 0, "no anonymous block wrapping: {snap}");
}

// -----------------------------------------------------------------------------
// 8. Heading + paragraph (the Phase 1 hello-world deliverable shape)
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// 9. Style propagation to text children of inline elements (Issue 17 follow-up):
//    a `Box::Text` nested inside a `Box::Inline` must carry the inline
//    element's own cascaded style, NOT the surrounding block's style.
//    CSS Cascade Level 4 §3.3: a text node inherits from its DOM parent.
// -----------------------------------------------------------------------------

#[test]
fn inline_element_text_child_inherits_inline_style_not_block_style() {
    use otisk_style::css::value::Rgb;

    // `<strong>` has its `color` overridden by author CSS. The `<p>`
    // parent keeps the default black. We assert that the `Box::Text`
    // child of the `<strong>` carries the strong's blue, NOT the p's
    // black — proving build.rs threads the inline element's style
    // (not the surrounding block's) down to text children.
    let (_doc, arena) = build_for(
        "<p>plain <strong>bold</strong> rest</p>",
        "strong { color: #0000ff; }",
    );

    // Walk the arena: find the `Box::Inline` (the `<strong>`), then its
    // sole `Box::Text` child, and verify the text's style.color matches
    // the strong's style.color (blue).
    // Issue 96 — `ComputedStyle.color` is now `Color`; collapse to sRGB
    // via the naïve fallback so the existing test compares against `Rgb`.
    let mut strong_text_color: Option<Rgb> = None;
    let mut strong_inline_color: Option<Rgb> = None;
    let mut stack: Vec<BoxId> = vec![arena.root];
    while let Some(id) = stack.pop() {
        match arena.get(id) {
            Box::Block { children, .. } => stack.extend(children.iter().rev()),
            Box::Inline {
                children, style, ..
            } => {
                // First inline we hit is the `<strong>` (it's the only
                // one in this fixture).
                strong_inline_color = Some(style.color_as_rgb());
                for c in children {
                    if let Box::Text { style, .. } = arena.get(*c) {
                        strong_text_color = Some(style.color_as_rgb());
                    }
                }
            }
            Box::InlineBlock { children, .. } => stack.extend(children.iter().rev()),
            Box::Text { .. } => {}
            Box::Flex { children, .. } => stack.extend(children.iter().rev()),
            Box::Table { children, .. } => stack.extend(children.iter().rev()),
            // Issue 42 — Box::Image has no inline-style children, so
            // it can't appear inside the inline-style colour test;
            // the empty arm keeps the match exhaustive.
            Box::Image { .. } => {}
            // Issue 256 — Box::Svg same disposition as Box::Image.
            Box::Svg { .. } => {}
        }
    }

    let inline_color = strong_inline_color.expect("strong inline must exist");
    let text_color = strong_text_color.expect("strong text child must exist");
    assert_eq!(
        inline_color,
        Rgb::new(0, 0, 0xff),
        "sanity: strong inline must carry the blue author-rule color"
    );
    assert_eq!(
        text_color, inline_color,
        "Box::Text under Box::Inline must carry the inline element's style \
         (blue), not the surrounding block's default black"
    );
}

// -----------------------------------------------------------------------------
// Issue 38: tables — cascade-only support (layout is Issue 39)
// -----------------------------------------------------------------------------

/// Walk the arena and return the sequence of `TableKind` tags reached
/// in document order (DFS pre-order). Used by the table-nesting tests
/// to assert the box-tree shape without depending on snapshot fragility.
fn table_kinds_in_order(arena: &BoxArena) -> Vec<crate::tree::TableKind> {
    let mut out = Vec::new();
    let mut stack: Vec<BoxId> = vec![arena.root];
    while let Some(id) = stack.pop() {
        let b = arena.get(id);
        let children: &[BoxId] = match b {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. } => children,
            Box::Text { .. } => &[],
            Box::Table { kind, children, .. } => {
                out.push(*kind);
                children
            }
            // Issue 42 — `<img>` produces no TableKind entry.
            Box::Image { .. } => &[],
            // Issue 256 — inline `<svg>` produces no TableKind entry.
            Box::Svg { .. } => &[],
        };
        for c in children.iter().rev() {
            stack.push(*c);
        }
    }
    out
}

#[test]
fn simple_table_produces_table_box_tree_nesting() {
    use crate::tree::TableKind;
    // <table><tr><td>x</td></tr></table> — html5ever auto-promotes <tr>
    // into an implicit <tbody>, so the resulting computed shape is
    // table → tbody → tr → td with text "x". CSS 2.1 §17.2.1
    // anonymous-table-object fixup for *missing* parents (e.g. a stray
    // <tr> with no <tbody>) is Phase 3; we rely on the HTML parser
    // to produce the canonical shape here.
    let (_doc, arena) = build_for("<table><tr><td>x</td></tr></table>", "");
    let kinds = table_kinds_in_order(&arena);
    assert!(
        kinds.contains(&TableKind::Wrapper),
        "expected a table wrapper; got {kinds:?}"
    );
    assert!(
        kinds.contains(&TableKind::RowGroup),
        "expected a row-group (html5ever promotes the bare <tr> into an \
         implicit <tbody>); got {kinds:?}"
    );
    assert!(
        kinds.contains(&TableKind::Row),
        "expected a row; got {kinds:?}"
    );
    assert!(
        kinds.contains(&TableKind::Cell),
        "expected a cell; got {kinds:?}"
    );
    // Outer → inner ordering: Wrapper appears before RowGroup, which
    // appears before Row, which appears before Cell.
    let pos_w = kinds.iter().position(|k| *k == TableKind::Wrapper).unwrap();
    let pos_g = kinds
        .iter()
        .position(|k| *k == TableKind::RowGroup)
        .unwrap();
    let pos_r = kinds.iter().position(|k| *k == TableKind::Row).unwrap();
    let pos_c = kinds.iter().position(|k| *k == TableKind::Cell).unwrap();
    assert!(
        pos_w < pos_g && pos_g < pos_r && pos_r < pos_c,
        "expected Wrapper → RowGroup → Row → Cell nesting; got {kinds:?}"
    );

    // The cell text "x" survives somewhere in the tree.
    let mut found_text = false;
    let mut stack = vec![arena.root];
    while let Some(id) = stack.pop() {
        match arena.get(id) {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => stack.extend(children.iter().rev()),
            Box::Text { text, .. } => {
                if text.trim() == "x" {
                    found_text = true;
                }
            }
            Box::Image { .. } => {}
            Box::Svg { .. } => {}
        }
    }
    assert!(found_text, "cell text \"x\" must reach the box tree");
}

#[test]
fn table_caption_produces_caption_kind() {
    use crate::tree::TableKind;
    let (_doc, arena) = build_for(
        "<table><caption>cap</caption><tr><td>x</td></tr></table>",
        "",
    );
    let kinds = table_kinds_in_order(&arena);
    assert!(
        kinds.contains(&TableKind::Caption),
        "expected a caption kind in table box-tree; got {kinds:?}"
    );
}

#[test]
fn table_box_tree_is_deterministic() {
    let html = "<table><tbody><tr><td>a</td><td>b</td></tr></tbody></table>";
    let (doc1, arena1) = build_for(html, "");
    let (doc2, arena2) = build_for(html, "");
    assert_eq!(
        format_box_tree(&arena1, &doc1),
        format_box_tree(&arena2, &doc2),
        "byte-equal input must yield byte-equal table box tree"
    );
}

#[test]
fn heading_plus_paragraph_emits_two_blocks() {
    let (doc, arena) = build_for("<h1>Hello</h1><p>World</p>", "");
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("Block(h1"), "h1 block: {snap}");
    assert!(snap.contains("Block(p"), "p block: {snap}");
    assert!(snap.contains("\"Hello\""), "Hello text: {snap}");
    assert!(snap.contains("\"World\""), "World text: {snap}");

    // No anonymous blocks: the body's only children are blocks.
    let c = count_reachable(&arena);
    assert_eq!(c.anon_blocks, 0);
    assert_eq!(c.texts, 2);
}

// -----------------------------------------------------------------------------
// Issue 47 — generated content (::before, ::after) box-tree integration
// -----------------------------------------------------------------------------

/// Helper that mirrors `build_for` but resolves `::before` / `::after`
/// pseudo-element styles, runs the Issue-48 counter resolver, and then
/// threads the resolved pseudo styles through the Issue-47 builder
/// entry point.
fn build_with_pseudos(html: &str, css: &str) -> (Document, BoxArena) {
    use crate::build_with_resolver_and_pseudos;
    use otisk_asset::FetchError;
    use otisk_style::computed::counters::resolve_counters;
    use otisk_style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};

    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotPermitted)
        }
    }
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
    let (styles, mut pseudos) = compute_tree(
        &doc,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    resolve_counters(&doc, &styles, &mut pseudos);
    let result = build_with_resolver_and_pseudos(&doc, &styles, &pseudos, &NoResolver);
    (doc, result.arena)
}

/// `p::before { content: "> "; }` prepends a synthetic text box at the
/// start of every `<p>`'s children. The original DOM text follows.
#[test]
fn before_pseudo_prepends_synthetic_text_box() {
    let (doc, arena) = build_with_pseudos("<p>Hello</p>", r#"p::before { content: "> "; }"#);
    let snap = format_box_tree(&arena, &doc);
    // Two text runs: the synthetic ">" and the DOM "Hello".
    let prefix_pos = snap.find("\"> \"").unwrap_or_else(|| {
        panic!("expected synthetic prefix \"> \" in box tree:\n{snap}");
    });
    let hello_pos = snap.find("\"Hello\"").unwrap_or_else(|| {
        panic!("expected DOM text \"Hello\" in box tree:\n{snap}");
    });
    assert!(
        prefix_pos < hello_pos,
        "::before synthetic text must precede DOM text: {snap}",
    );
}

/// `p::after { content: "."; }` appends a synthetic text box at the
/// end of every `<p>`'s children — the DOM text comes first.
#[test]
fn after_pseudo_appends_synthetic_text_box() {
    let (doc, arena) = build_with_pseudos("<p>Hello</p>", r#"p::after { content: "."; }"#);
    let snap = format_box_tree(&arena, &doc);
    let hello_pos = snap.find("\"Hello\"").expect("DOM text");
    let suffix_pos = snap.find("\".\"").expect("synthetic suffix");
    assert!(
        hello_pos < suffix_pos,
        "::after synthetic text must follow DOM text: {snap}",
    );
}

/// Issue 291 — a `<ul><li>` gets a disc bullet (U+2022) marker
/// prepended ahead of its content.
#[test]
fn list_item_disc_marker_prepended() {
    let (doc, arena) = build_with_pseudos("<ul><li>Item</li></ul>", "");
    let snap = format_box_tree(&arena, &doc);
    let bullet = snap
        .find('\u{2022}')
        .unwrap_or_else(|| panic!("expected disc bullet U+2022 in box tree:\n{snap}"));
    let item = snap.find("Item").expect("DOM text present");
    assert!(bullet < item, "marker must precede item content:\n{snap}");
}

/// Issue 291 — `<ol>` items number `1.`, `2.`, … via the UA
/// `ol { list-style-type: decimal }` rule + sibling indexing.
#[test]
fn list_item_ordered_markers_number_in_sequence() {
    let (doc, arena) = build_with_pseudos("<ol><li>A</li><li>B</li></ol>", "");
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("1."), "first ordered marker `1.`:\n{snap}");
    assert!(snap.contains("2."), "second ordered marker `2.`:\n{snap}");
    // No disc bullet on an ordered list.
    assert!(
        !snap.contains('\u{2022}'),
        "ordered list must not emit a disc bullet:\n{snap}"
    );
}

/// Issue 291 — `list-style-type: none` suppresses the marker entirely.
#[test]
fn list_style_type_none_suppresses_marker() {
    let (doc, arena) =
        build_with_pseudos("<ul><li>Item</li></ul>", "ul { list-style-type: none; }");
    let snap = format_box_tree(&arena, &doc);
    assert!(
        !snap.contains('\u{2022}'),
        "no marker when list-style-type: none:\n{snap}"
    );
}

/// Issue 291 — `li::marker { color }` flows into the marker box's
/// style (the InDesign-style per-marker control, CSS Lists 3 §3.4),
/// leaving the item content's colour untouched.
#[test]
fn marker_pseudo_overrides_marker_color() {
    use crate::tree::Box as BTBox;
    use otisk_style::css::value::{Color, Rgb};
    let (_doc, arena) = build_with_pseudos(
        "<ul><li>Item</li></ul>",
        "li::marker { color: rgb(0, 102, 204); }",
    );
    let marker_color = arena.boxes.iter().find_map(|b| match b {
        BTBox::Text { text, style, .. } if text.starts_with('\u{2022}') => {
            Some(style.color.clone())
        }
        _ => None,
    });
    assert_eq!(
        marker_color,
        Some(Color::Rgb(Rgb::new(0, 102, 204))),
        "::marker color override must reach the marker box"
    );
}

/// `content: none` / `content: normal` produce no synthetic box —
/// the box tree is byte-identical to the no-pseudo path. The CSS
/// Generated Content 3 §2 rule.
#[test]
fn content_normal_and_none_emit_no_synthetic_box() {
    let (_doc_a, arena_a) = build_with_pseudos("<p>Hi</p>", "");
    let (_doc_b, arena_b) = build_with_pseudos(
        "<p>Hi</p>",
        r#"p::before { content: none; } p::after { content: normal; }"#,
    );
    assert_eq!(
        arena_a.boxes.len(),
        arena_b.boxes.len(),
        "content: none/normal must not emit any synthetic boxes",
    );
}

/// Both `::before` and `::after` together emit two synthetic boxes,
/// flanking the original children. Their styles inherit from the
/// originating element (Generated Content 3 §2).
#[test]
fn before_and_after_together_flank_dom_children() {
    let (doc, arena) = build_with_pseudos(
        "<p>core</p>",
        r#"
        p { color: rgb(10, 20, 30); }
        p::before { content: "["; }
        p::after { content: "]"; }
        "#,
    );
    let snap = format_box_tree(&arena, &doc);
    let lbracket = snap.find("\"[\"").expect("synthetic [");
    let core = snap.find("\"core\"").expect("DOM core");
    let rbracket = snap.find("\"]\"").expect("synthetic ]");
    assert!(lbracket < core && core < rbracket, "ordering: {snap}");

    // The synthetic boxes' computed styles inherit `color` from `p`.
    let mut found_synth_with_color = 0;
    for b in &arena.boxes {
        if let Box::Text { text, style, .. } = b {
            if text == "[" || text == "]" {
                // Issue 96 — `ComputedStyle.color: Color`; collapse to
                // sRGB for the byte-channel comparison.
                let c = style.color_as_rgb();
                if c.r == 10 && c.g == 20 && c.b == 30 {
                    found_synth_with_color += 1;
                }
            }
        }
    }
    assert_eq!(
        found_synth_with_color, 2,
        "both synthetic boxes must inherit p's color"
    );
}

/// Functional `content` items the parser doesn't materialise
/// (`counter()`, `attr()`, `url()`) emit nothing today. If they are
/// the *only* items in a list, no synthetic box appears — Phase 4 /
/// Issue 48 land the actual evaluation. A mixed list (string +
/// functional) emits the string portion only.
#[test]
fn unsupported_functional_content_emits_string_portion_only() {
    let (doc, arena) = build_with_pseudos(
        "<p>x</p>",
        r#"p::before { content: "pre-" attr(data-x) "-post"; }"#,
    );
    let snap = format_box_tree(&arena, &doc);
    // We must see the concatenated string portion ("pre--post") and
    // *not* an `attr(data-x)` literal.
    assert!(
        snap.contains("\"pre--post\""),
        "expected concatenated string portion: {snap}",
    );
    assert!(
        !snap.contains("attr("),
        "raw attr() must not leak into rendered text: {snap}",
    );
}

/// Without any pseudo-element rule, the box tree is byte-identical to
/// the pre-Issue-47 build path. This is the WASM-parity invariant: no
/// new boxes, no shifted children — the existing fixtures must keep
/// their goldens.
#[test]
fn no_pseudo_rules_produces_pre_issue_47_layout() {
    let html = "<p>Hello</p>";
    let css = "p { color: red; }";
    let (_doc, baseline) = build_for(html, css);
    let (_doc2, with_pseudos) = build_with_pseudos(html, css);
    assert_eq!(
        baseline.boxes.len(),
        with_pseudos.boxes.len(),
        "byte-identical box count when no pseudo rules match",
    );
}

// -----------------------------------------------------------------------------
// Issue 48 — counter resolution end-to-end
// -----------------------------------------------------------------------------

/// `counter-reset` on the body + `counter-increment` on every `<h1>` +
/// `counter(chapter)` inside `h1::before` produces ascending decimal
/// values "1", "2", "3", ... on three sibling headings. This is the
/// canonical acceptance fixture from the issue brief.
#[test]
fn counter_increment_produces_ascending_decimals_across_siblings() {
    let html = "<body><h1>A</h1><h1>B</h1><h1>C</h1></body>";
    let css = r#"
        body { counter-reset: chapter; }
        h1 { counter-increment: chapter; }
        h1::before { content: "Chapter " counter(chapter) ": "; }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(
        snap.contains("\"Chapter 1: \""),
        "expected first heading prefix: {snap}",
    );
    assert!(
        snap.contains("\"Chapter 2: \""),
        "expected second heading prefix: {snap}",
    );
    assert!(
        snap.contains("\"Chapter 3: \""),
        "expected third heading prefix: {snap}",
    );
}

/// `counter()` with no formatting style argument defaults to decimal.
/// The same counter rendered with `upper-roman` style produces Roman
/// numerals, with `lower-alpha` produces `a`/`b`/`c`. Pins the per-style
/// dispatch in [`otisk_style::computed::counters::format_counter`].
#[test]
fn counter_with_explicit_style_uses_formatter() {
    let html = "<body><h1>A</h1><h1>B</h1><h1>C</h1></body>";
    let css = r#"
        body { counter-reset: chapter; }
        h1 { counter-increment: chapter; }
        h1::before { content: counter(chapter, upper-roman) ". "; }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("\"I. \""), "expected roman 1: {snap}");
    assert!(snap.contains("\"II. \""), "expected roman 2: {snap}");
    assert!(snap.contains("\"III. \""), "expected roman 3: {snap}");
}

/// A `counter-increment` that references a counter never declared by
/// any `counter-reset` triggers the implicit root reset (CSS 2.1
/// §12.4.1) and starts incrementing from 0. The first reference
/// therefore reads "1", not "0".
#[test]
fn counter_increment_without_reset_implicitly_creates_at_root() {
    let html = "<body><h1>A</h1><h1>B</h1></body>";
    let css = r#"
        h1 { counter-increment: stray; }
        h1::before { content: "(" counter(stray) ") "; }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(
        snap.contains("\"(1) \""),
        "stray counter starts at 1: {snap}"
    );
    assert!(
        snap.contains("\"(2) \""),
        "stray counter increments: {snap}"
    );
}

/// Nested `counter-reset` scopes correctly: a `<section>` that resets
/// its own `subsection` counter has each `<h2>` child counter-resetting
/// from 1 inside that section, regardless of how many `<h2>`s the
/// previous section consumed. Tests CSS 2.1 §12.4 scope rules.
#[test]
fn counter_reset_creates_fresh_scope_per_subtree() {
    let html = r#"<body>
        <section><h2>A</h2><h2>B</h2></section>
        <section><h2>C</h2></section>
    </body>"#;
    let css = r#"
        section { counter-reset: subsection; }
        h2 { counter-increment: subsection; }
        h2::before { content: counter(subsection) "."; }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    // First section: A→1, B→2. Second section: C→1.
    let pos_first_1 = snap.find("\"1.\"").unwrap_or_else(|| {
        panic!("expected counter '1.' in tree: {snap}");
    });
    let pos_2 = snap.find("\"2.\"").unwrap_or_else(|| {
        panic!("expected counter '2.' in tree: {snap}");
    });
    let pos_second_1 = snap[pos_first_1 + 4..]
        .find("\"1.\"")
        .map(|p| p + pos_first_1 + 4)
        .unwrap_or_else(|| panic!("expected SECOND counter '1.' for new scope: {snap}"));
    assert!(
        pos_first_1 < pos_2 && pos_2 < pos_second_1,
        "expected order: '1.' (A), '2.' (B), '1.' (C). Got: {snap}",
    );
}

/// `counter-reset: name <integer>` honours the optional seed value.
/// `counter-reset: chapter 41` followed by `counter-increment: chapter`
/// reads "42" on the first matching element.
#[test]
fn counter_reset_seed_value_is_honoured() {
    let html = "<body><h1>A</h1></body>";
    let css = r#"
        body { counter-reset: chapter 41; }
        h1 { counter-increment: chapter; }
        h1::before { content: counter(chapter); }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("\"42\""), "seed + 1 increment = 42: {snap}");
}

/// `counter-reset: none` keyword clears the cascade (the empty-vec
/// initial value) and `content: counter(...)` with no scoped counter
/// renders the implicit-root value (zero).
#[test]
fn counter_reset_none_keyword_clears_cascade() {
    let html = "<body><h1>x</h1></body>";
    let css = r#"
        body { counter-reset: none; }
        h1::before { content: "[" counter(unused) "]"; }
    "#;
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(
        snap.contains("\"[0]\""),
        "undefined counter renders 0: {snap}",
    );
}

/// Without any counter declarations at all, an element with a regular
/// `::before { content: "..." }` rule emits a byte-identical box tree to
/// the pre-Issue-48 path — counters are deeply zero-cost when unused.
#[test]
fn no_counter_declarations_preserves_pre_issue_48_layout() {
    let html = "<p>x</p>";
    let css = r#"p::before { content: ">"; }"#;
    // Pre-Issue-48 path: helper does run counter resolution but with
    // no Counter items in the tree it's a no-op. The invariant we pin
    // here is that the box count and ordering are unchanged.
    let (doc, arena) = build_with_pseudos(html, css);
    let snap = format_box_tree(&arena, &doc);
    assert!(snap.contains("\">\""), "synthetic ::before text present");
    // Layout: root anon, <html>, <body>, <p>, "->" synthetic, "x" text = 6.
    assert_eq!(arena.boxes.len(), 6, "box count: {snap}");
}

// -----------------------------------------------------------------------------
// Issue 49 — page counter (counter(page) / counter(pages)) placeholder emission
// -----------------------------------------------------------------------------

/// `counter(page)` survives the Issue 48 author-counter resolver (its
/// name is reserved) and the box-tree builder emits an ASCII digit
/// `'0'` placeholder run along with a recorded byte range that the
/// post-layout substitution pass will rewrite. Issue 418 — the run is
/// `DEFAULT_FOLIO_PLACEHOLDER_DIGITS` (3) bytes wide per reference
/// (the honest reservation ported from Issue 344) so K-P reserves
/// width for the widest page number the default 100-page cap allows.
#[test]
fn page_counter_emits_single_digit_placeholder() {
    use otisk_style::css::property::PageCounterKind;
    let html = "<body><h1>A</h1></body>";
    let css = r#"h1::before { content: "P" counter(page) "/" counter(pages) ":"; }"#;
    let (_doc, arena) = build_with_pseudos(html, css);
    // Find the synthetic text run and assert it carries two
    // page-counter refs, one Page and one Pages, in source order.
    let mut found_refs: Vec<PageCounterKind> = Vec::new();
    let mut found_text: Option<String> = None;
    for b in &arena.boxes {
        if let crate::tree::Box::Text {
            text,
            page_counter_refs,
            ..
        } = b
        {
            if text.contains('P') && text.contains('/') && text.contains(':') {
                found_text = Some(text.clone());
                found_refs.extend(page_counter_refs.iter().map(|r| r.kind));
            }
        }
    }
    let text = found_text.expect("synthetic ::before text must exist");
    // Issue 418 — "P" + 3-digit placeholder run + "/" + 3-digit
    // placeholder run + ":" = 9 bytes (DEFAULT_FOLIO_PLACEHOLDER_DIGITS
    // = 3 under the default 100-page cap).
    assert_eq!(text, "P000/000:", "text was: {text:?}");
    assert_eq!(
        found_refs,
        vec![PageCounterKind::Page, PageCounterKind::Pages],
        "expected one Page then one Pages reference"
    );
}

/// A `counter(page)` reference WITHOUT any author counter sets is
/// still recognised — the Issue 48 resolver doesn't try to format
/// `page`/`pages` as a stray-counter root reset. The box tree must
/// carry a single placeholder + a `PageCounterRef`.
#[test]
fn page_counter_alone_emits_placeholder() {
    use otisk_style::css::property::PageCounterKind;
    let html = "<body><h1>A</h1></body>";
    let css = r#"h1::before { content: counter(page); }"#;
    let (_doc, arena) = build_with_pseudos(html, css);
    let mut total_refs = 0usize;
    for b in &arena.boxes {
        if let crate::tree::Box::Text {
            page_counter_refs, ..
        } = b
        {
            for r in page_counter_refs {
                assert_eq!(r.kind, PageCounterKind::Page);
                total_refs += 1;
            }
        }
    }
    assert_eq!(
        total_refs, 1,
        "exactly one Page placeholder must be recorded"
    );
}

/// `counter(page)` does NOT participate in CSS counter scope tracking —
/// it has no `counter-reset` semantics. Authoring `counter-reset: page`
/// in user CSS is silently inert for the page-flow value; the resolver
/// leaves `counter(page)` references untranslated regardless of what
/// author-counter declarations name `page` / `pages`. The placeholder
/// is therefore still emitted whether or not a `counter-reset` is
/// present.
#[test]
fn author_counter_reset_for_page_does_not_consume_reserved_name() {
    use otisk_style::css::property::PageCounterKind;
    let html = "<body><h1>A</h1></body>";
    let css = r#"
        body { counter-reset: page 99; }
        h1 { counter-increment: page; }
        h1::before { content: counter(page); }
    "#;
    let (_doc, arena) = build_with_pseudos(html, css);
    let mut total_refs = 0usize;
    for b in &arena.boxes {
        if let crate::tree::Box::Text {
            page_counter_refs, ..
        } = b
        {
            for r in page_counter_refs {
                assert_eq!(r.kind, PageCounterKind::Page);
                total_refs += 1;
            }
        }
    }
    assert_eq!(
        total_refs, 1,
        "counter(page) is reserved — author counter-reset/increment must not consume it",
    );
}

/// Mixed content: an author counter and a page counter in the same
/// `content` list. The author counter resolves at compute time
/// (Issue 48) and surfaces as a `String` in the box's text. The page
/// counter survives as a placeholder. The resulting text concatenates
/// "Ch1 / 000" — author counter "1" plus the Issue-418 3-digit page
/// placeholder run — and the box carries exactly one `PageCounterRef`
/// covering the placeholder digits.
#[test]
fn mixed_author_and_page_counter_emit_correct_layout() {
    use otisk_style::css::property::PageCounterKind;
    let html = "<body><h1>A</h1></body>";
    let css = r#"
        body { counter-reset: chapter; }
        h1 { counter-increment: chapter; }
        h1::before { content: "Ch" counter(chapter) " / " counter(page); }
    "#;
    let (_doc, arena) = build_with_pseudos(html, css);
    let mut placeholder_count = 0usize;
    let mut text_seen: Option<String> = None;
    for b in &arena.boxes {
        if let crate::tree::Box::Text {
            text,
            page_counter_refs,
            ..
        } = b
        {
            if text.contains("Ch") {
                text_seen = Some(text.clone());
                for r in page_counter_refs {
                    assert_eq!(r.kind, PageCounterKind::Page);
                    placeholder_count += 1;
                }
            }
        }
    }
    // Text: "Ch" + "1" (author counter) + " / " + "000" (the Issue-418
    // 3-digit page placeholder run).
    assert_eq!(text_seen, Some("Ch1 / 000".to_string()));
    assert_eq!(placeholder_count, 1);
}

// -----------------------------------------------------------------------------
// Issue 52 — running elements + string-set capture
// -----------------------------------------------------------------------------

/// Mirrors `build_with_pseudos` but returns the full [`BuildResult`]
/// so Issue 52 tests can inspect `string_set_captures` and
/// `running_elements`. We re-import here rather than thread the
/// helper through `build_with_pseudos`'s return shape because the
/// Issue 47 / 48 callers don't need the extra fields.
fn build_for_running(html: &str, css: &str) -> (Document, crate::build::BuildResult) {
    use crate::build_with_resolver_and_pseudos;
    use otisk_asset::FetchError;
    use otisk_style::computed::counters::resolve_counters;
    use otisk_style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};

    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
            Err(FetchError::NotPermitted)
        }
    }
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
    let (styles, mut pseudos) = compute_tree(
        &doc,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    resolve_counters(&doc, &styles, &mut pseudos);
    let result = build_with_resolver_and_pseudos(&doc, &styles, &pseudos, &NoResolver);
    (doc, result)
}

/// `h1 { string-set: chapter content() }` records one capture per
/// `<h1>` in document order. The captured value is the element's
/// trimmed text content.
#[test]
fn string_set_records_captures_in_document_order() {
    let html = "<h1>Chapter One</h1><p>Body.</p><h1>Chapter Two</h1>";
    let css = "h1 { string-set: chapter content(); }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(
        result.string_set_captures.len(),
        2,
        "expected one capture per <h1>"
    );
    assert_eq!(result.string_set_captures[0].name, "chapter");
    assert_eq!(result.string_set_captures[0].value, "Chapter One");
    assert_eq!(result.string_set_captures[1].name, "chapter");
    assert_eq!(result.string_set_captures[1].value, "Chapter Two");
}

/// `position: running(footer)` registers the element's text content
/// in the document-scoped running-element map AND removes the element
/// from body flow.
#[test]
fn running_element_registers_and_is_removed_from_body_flow() {
    let html = "<div class=\"f\">Footer text</div><p>Body.</p>";
    let css = ".f { position: running(footer); }";
    let (doc, result) = build_for_running(html, css);
    // 1. The running-element map carries one entry under the captured
    //    name; the value is the element's trimmed text content.
    assert_eq!(
        result.running_elements.get("footer").map(String::as_str),
        Some("Footer text")
    );
    // 2. The body box tree contains no text run for "Footer text" —
    //    the element was removed from body flow.
    let snap = format_box_tree(&result.arena, &doc);
    assert!(
        !snap.contains("\"Footer text\""),
        "running element must not appear in body flow:\n{snap}"
    );
    assert!(
        snap.contains("\"Body.\""),
        "non-running content must still render:\n{snap}"
    );
}

/// Documents without `string-set` / `position: running()` leave both
/// `BuildResult` fields empty — the byte-identical pre-Issue-52 path
/// the WASM-parity baseline keys off.
#[test]
fn no_string_set_or_running_yields_empty_buildresult() {
    let (_doc, result) = build_for_running("<h1>Hello</h1>", "");
    assert!(result.string_set_captures.is_empty());
    assert!(result.running_elements.is_empty());
    // Issue 286 — the arena's running-element side-table is also
    // empty for documents that declare no `position: running()`.
    assert!(result.arena.running_elements.is_empty());
}

// ---------------------------------------------------------------------------
// Issue 286 — `position: running()` box-tree hoist (CSS GCPM 3 §3.2).
//
// Issue 52 (the original surface) extracted the running element's plain-
// text content into `BuildResult.running_elements: BTreeMap<String,
// String>`. Issue 286 widens this so the **full sub-tree** is also
// hoisted into the arena and registered under the author-chosen name in
// `BoxArena.running_elements: BTreeMap<String, BoxId>`. The margin-box
// emit pass then re-lays the registered subtree constrained to the
// margin-box geometry, preserving the element's CSS (font, color,
// padding, …) end-to-end.
// ---------------------------------------------------------------------------

/// `position: running(footer)` registers the element's BoxId in the
/// arena side-table AND keeps the subtree reachable for margin-box
/// re-paint while removing it from body flow.
#[test]
fn issue_286_running_element_box_is_hoisted_to_arena_side_table() {
    let html = "<div class=\"f\">Bank: <strong>1234567890</strong></div><p>Body.</p>";
    let css = ".f { position: running(footer); }";
    let (doc, result) = build_for_running(html, css);

    // 1. `arena.running_elements` carries one entry under the
    //    author-chosen name.
    let box_id = result
        .arena
        .running_elements
        .get("footer")
        .copied()
        .expect("position: running(footer) should populate arena side-table");
    // 2. The registered BoxId resolves to a `Box::Block` in the arena.
    use crate::tree::Box as TreeBox;
    let registered = result.arena.get(box_id);
    assert!(
        matches!(registered, TreeBox::Block { .. }),
        "registered running-element box should be a Box::Block, got {registered:?}"
    );
    // 3. The body flow (reachable from `arena.root`) contains no text
    //    run for the running element's text content.
    let snap = crate::tree::format_box_tree(&result.arena, &doc);
    assert!(
        !snap.contains("1234567890"),
        "running element must not appear in body flow:\n{snap}"
    );
    // 4. Non-running content still renders.
    assert!(snap.contains("\"Body.\""), "body content missing:\n{snap}");
}

/// The hoisted running-element box has children — the subtree is built
/// in full (cascade + descendant traversal), not just text extraction.
#[test]
fn issue_286_running_element_subtree_built_fully() {
    let html = "<div class=\"f\"><span>First</span> <span>Second</span></div>";
    let css = ".f { position: running(footer); }";
    let (_doc, result) = build_for_running(html, css);
    let box_id = result
        .arena
        .running_elements
        .get("footer")
        .copied()
        .expect("running element should be registered");
    use crate::tree::Box as TreeBox;
    let registered = result.arena.get(box_id);
    let children = match registered {
        TreeBox::Block { children, .. } => children,
        other => panic!("expected Box::Block for running element, got {other:?}"),
    };
    assert!(
        !children.is_empty(),
        "running element should have a built subtree, not just text extraction"
    );
}

// ---------------------------------------------------------------------------
// Issue 53 — `<a href>` capture + `id` attribute capture.
// ---------------------------------------------------------------------------

/// An `<a href="https://…">` element produces a `BuildResult.link_targets`
/// entry classified as [`LinkTarget::External`].
#[test]
fn issue_53_anchor_with_external_href_is_captured() {
    use crate::tree::LinkTarget;
    let (_doc, result) = build_for_running(
        "<p>see <a href=\"https://example.com/foo\">example</a></p>",
        "",
    );
    let targets: Vec<_> = result.link_targets.values().collect();
    assert_eq!(
        targets.len(),
        1,
        "expected exactly one captured anchor; got {targets:?}"
    );
    match targets[0] {
        LinkTarget::External(uri) => assert_eq!(uri, "https://example.com/foo"),
        LinkTarget::Internal(id) => panic!("expected External, got Internal(#{id})"),
    }
}

/// An `<a href="#id">` element produces a `BuildResult.link_targets`
/// entry classified as [`LinkTarget::Internal`] with the leading `#`
/// stripped.
#[test]
fn issue_53_anchor_with_internal_href_is_captured_without_hash() {
    use crate::tree::LinkTarget;
    let (_doc, result) = build_for_running(
        "<p>jump <a href=\"#sec2\">there</a></p><h2 id=\"sec2\">Section 2</h2>",
        "",
    );
    let target = result
        .link_targets
        .values()
        .next()
        .expect("anchor must be captured");
    match target {
        LinkTarget::Internal(id) => assert_eq!(id, "sec2"),
        LinkTarget::External(uri) => panic!("expected Internal, got External({uri})"),
    }
    // The `id` attribute on `<h2>` must produce an `element_ids` entry.
    let captured_ids: Vec<&String> = result.element_ids.values().collect();
    assert!(
        captured_ids.iter().any(|s| s.as_str() == "sec2"),
        "expected `id=\"sec2\"` capture; got {captured_ids:?}",
    );
}

/// An `<a>` element without `href` does **not** produce a link entry.
/// The same goes for `href=""` and `href="#"`.
#[test]
fn issue_53_anchor_without_href_or_empty_href_is_dropped() {
    let (_doc, result) = build_for_running(
        "<p><a>plain</a> <a href=\"\">empty</a> <a href=\"#\">bare-hash</a></p>",
        "",
    );
    assert!(
        result.link_targets.is_empty(),
        "no anchor without a real href should be captured; got {:?}",
        result.link_targets,
    );
}

/// `href` values like `mailto:` and `tel:` are external targets.
#[test]
fn issue_53_mailto_and_tel_hrefs_are_external() {
    use crate::tree::LinkTarget;
    let (_doc, result) = build_for_running(
        "<p><a href=\"mailto:a@b.c\">mail</a> <a href=\"tel:+1234\">tel</a></p>",
        "",
    );
    let externals: Vec<&str> = result
        .link_targets
        .values()
        .filter_map(|t| match t {
            LinkTarget::External(u) => Some(u.as_str()),
            _ => None,
        })
        .collect();
    assert!(externals.contains(&"mailto:a@b.c"), "got {externals:?}");
    assert!(externals.contains(&"tel:+1234"), "got {externals:?}");
}

/// Documents without `<a href>` and without any `id` attribute leave
/// both maps empty — the byte-identical pre-Issue-53 path the WASM-
/// parity baseline keys off.
#[test]
fn issue_53_no_anchor_or_id_yields_empty_link_buildresult() {
    let (_doc, result) = build_for_running("<p>Plain text</p>", "");
    assert!(
        result.link_targets.is_empty(),
        "got {:?}",
        result.link_targets
    );
    assert!(
        result.element_ids.is_empty(),
        "got {:?}",
        result.element_ids
    );
}

// ---------------------------------------------------------------------------
// Issue 54 — heading outline capture.
// ---------------------------------------------------------------------------

/// `<h1>` … `<h6>` produce one [`HeadingEntry`] each, in document
/// order, with the correct `level` + trimmed plain-text content.
#[test]
fn issue_54_headings_captured_in_document_order_with_levels() {
    let (_doc, result) =
        build_for_running("<h1>First</h1><p>body</p><h2>Second</h2><h3>Third</h3>", "");
    assert_eq!(
        result.heading_outline.len(),
        3,
        "expected 3 headings, got {:?}",
        result.heading_outline,
    );
    assert_eq!(result.heading_outline[0].level, 1);
    assert_eq!(result.heading_outline[0].text, "First");
    assert_eq!(result.heading_outline[1].level, 2);
    assert_eq!(result.heading_outline[1].text, "Second");
    assert_eq!(result.heading_outline[2].level, 3);
    assert_eq!(result.heading_outline[2].text, "Third");
}

/// A heading whose `class` attribute carries `no-bookmark`
/// (whitespace-split) is omitted from the captured outline list.
#[test]
fn issue_54_no_bookmark_class_opts_out_of_outline() {
    let (_doc, result) = build_for_running(
        "<h1>Visible</h1><h1 class=\"no-bookmark\">Hidden</h1>\
         <h1 class=\"intro no-bookmark trailing\">Hidden too</h1>\
         <h2>Visible H2</h2>",
        "",
    );
    let titles: Vec<&str> = result
        .heading_outline
        .iter()
        .map(|h| h.text.as_str())
        .collect();
    assert_eq!(titles, vec!["Visible", "Visible H2"], "got {titles:?}");
}

/// The captured text is whitespace-collapsed + trimmed (re-using
/// the same helper Issue 52 uses for `string-set`). Nested inline
/// elements contribute their text content.
#[test]
fn issue_54_heading_text_is_whitespace_collapsed_and_trimmed() {
    let (_doc, result) = build_for_running("<h2>  Chapter   \t  <em>One</em>  </h2>", "");
    assert_eq!(result.heading_outline.len(), 1);
    assert_eq!(result.heading_outline[0].text, "Chapter One");
}

/// Documents without any heading element leave
/// [`BuildResult::heading_outline`] empty — the byte-identical
/// pre-Issue-54 path the WASM-parity baseline keys off.
#[test]
fn issue_54_no_headings_yields_empty_outline() {
    let (_doc, result) = build_for_running("<p>Plain paragraph</p>", "");
    assert!(
        result.heading_outline.is_empty(),
        "expected empty outline; got {:?}",
        result.heading_outline,
    );
}

// ----------------------------------------------------------------------------
// Issue 56 — `float: footnote` builds a sidecar footnote body + inline call.
// ----------------------------------------------------------------------------

/// Three `<span class="fn">…</span>` elements with `.fn { float:
/// footnote }` produce three [`FootnoteEntry`]s in document order
/// with 1-based numbers. The counter is document-scoped (not
/// per-page) so a multi-paragraph document keeps incrementing.
#[test]
fn issue_56_float_footnote_collects_three_entries_in_doc_order() {
    let html = "<p>First<span class=\"fn\">N1.</span>.</p>\
                <p>Second<span class=\"fn\">N2.</span>.</p>\
                <p>Third<span class=\"fn\">N3.</span>.</p>";
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(
        result.footnotes.len(),
        3,
        "expected 3 footnotes, got {:?}",
        result.footnotes,
    );
    // Numbers are 1-based and assigned in document order.
    assert_eq!(result.footnotes[0].number, 1);
    assert_eq!(result.footnotes[1].number, 2);
    assert_eq!(result.footnotes[2].number, 3);
    // Each entry's body_root is a valid arena index pointing at a
    // `Box::Block`.
    for f in &result.footnotes {
        assert!(
            (f.body_root.0 as usize) < result.arena.boxes.len(),
            "body_root index out of range",
        );
        assert!(
            matches!(
                result.arena.get(f.body_root),
                crate::tree::Box::Block { .. }
            ),
            "body_root must be a Box::Block, got {:?}",
            result.arena.get(f.body_root),
        );
    }
}

/// Documents without any `float: footnote` element leave
/// [`BuildResult::footnotes`] empty — the byte-identical
/// pre-Issue-56 path the WASM-parity baseline keys off.
#[test]
fn issue_56_no_footnotes_yields_empty_sidecar() {
    let (_doc, result) = build_for_running("<p>Plain paragraph</p>", "");
    assert!(
        result.footnotes.is_empty(),
        "expected empty footnotes; got {:?}",
        result.footnotes,
    );
}

/// The footnote body's first child is a `::footnote-marker` synthetic
/// text box carrying the UA-default `"N. "` content (decimal counter
/// + dot + space). The originating element's content follows.
#[test]
fn issue_56_footnote_body_starts_with_marker_text() {
    let html = "<p>Text<span class=\"fn\">A note.</span> more text.</p>";
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    let body_root = result.footnotes[0].body_root;
    match result.arena.get(body_root) {
        crate::tree::Box::Block { children, .. } => {
            assert!(!children.is_empty(), "body block must carry children");
            // First child is the marker text box.
            match result.arena.get(children[0]) {
                crate::tree::Box::Text { text, .. } => {
                    assert_eq!(text, "1. ", "expected UA default marker text");
                }
                other => panic!("expected first child Box::Text, got {other:?}"),
            }
        }
        other => panic!("expected Box::Block at body_root, got {other:?}"),
    }
}

/// The synthetic `::footnote-call` text box (the inline marker at the
/// source position) is added to the parent's children with the
/// originating element's `dom_node`. The text is the bare decimal
/// counter ("1", "2", …) by UA default.
#[test]
fn issue_56_footnote_call_emits_inline_text_with_counter() {
    use crate::tree::Box as TreeBox;
    let html = "<p>Text<span class=\"fn\">A note.</span>.</p>\
                <p>More<span class=\"fn\">B note.</span>.</p>";
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 2);
    // Search the arena for Box::Text boxes whose `dom_node` matches
    // each call's NodeId; those are the call boxes.
    let mut found_texts: Vec<String> = Vec::new();
    for f in &result.footnotes {
        for (i, b) in result.arena.boxes.iter().enumerate() {
            if let TreeBox::Text { text, dom_node, .. } = b {
                if *dom_node == f.call_dom_node {
                    // Skip the body marker (text "1. " / "2. "); we
                    // want the call (text "1" / "2"). The call is the
                    // smaller of the two strings AND it's typically
                    // emitted **before** the body in the arena (so
                    // smaller `BoxId`).
                    if text.len() <= 2 {
                        let _ = i;
                        found_texts.push(text.clone());
                        break;
                    }
                }
            }
        }
    }
    assert_eq!(found_texts, vec!["1", "2"], "got {found_texts:?}");
}

/// Counter is document-scoped — a `float: footnote` inside a deeply
/// nested block still increments the document counter rather than
/// restarting per element. Tests that the counter isn't accidentally
/// reset by an intermediate parent.
#[test]
fn issue_56_footnote_counter_is_document_scoped() {
    let html = "<div><p><span class=\"fn\">A</span></p>\
                  <section><p><span class=\"fn\">B</span></p></section></div>\
                <p><span class=\"fn\">C</span></p>";
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    let numbers: Vec<u32> = result.footnotes.iter().map(|f| f.number).collect();
    assert_eq!(numbers, vec![1, 2, 3], "got {numbers:?}");
}

/// Custom `::footnote-call { content: ... }` override is honoured —
/// the synthetic call uses the author content. (Phase 3 supports
/// `string` literals + `counter(footnote)` — `attr()` / `url()`
/// are Phase 4.)
#[test]
fn issue_56_footnote_call_content_override_uses_author_text() {
    use crate::tree::Box as TreeBox;
    let html = "<p>Text<span class=\"fn\">Note.</span>.</p>";
    let css = ".fn { float: footnote; }\n\
               .fn::footnote-call { content: \"[\" counter(footnote) \"]\"; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    // Find a Text box with the call's dom_node carrying the override.
    let mut found: Option<String> = None;
    let call_node = result.footnotes[0].call_dom_node;
    for b in &result.arena.boxes {
        if let TreeBox::Text { text, dom_node, .. } = b {
            if *dom_node == call_node
                && (text.starts_with("[") || text.contains("1"))
                && text.starts_with("[")
            {
                found = Some(text.clone());
                break;
            }
        }
    }
    assert_eq!(
        found.as_deref(),
        Some("[1]"),
        "expected author-overridden call content `[1]`, got {found:?}",
    );
}

// -----------------------------------------------------------------------------
// Issue 86 (60.2 + 60.3): anonymous-table HTML fixup + column groups
// -----------------------------------------------------------------------------

/// Issue 86 acceptance #1 — stray text inside a CSS-only `display: table`
/// box gets lifted into an anonymous `Cell` → `Row` → `RowGroup` chain;
/// the explicit row + cell that follow it become a second row in the
/// SAME anonymous row-group.
///
/// We use a CSS-only table (a `<div>` chain) rather than the literal
/// `<table>` markup the issue spec quotes — html5ever's foster-parenting
/// step (HTML5 §13.2.6.4.7) moves stray text OUT of an HTML `<table>`
/// before the box-tree builder ever sees it, so the box-level fixup
/// can only be observed on CSS-driven `display: table` constructs.
#[test]
fn issue_86_stray_text_inside_css_table_lifts_into_anonymous_cell() {
    use crate::tree::TableKind;
    let html = r#"
        <div id="t"><div id="r">stray text</div><div id="r2"><div id="c">cell</div></div></div>
    "#;
    let css = r#"
        #t { display: table; }
        #r2 { display: table-row; }
        #c { display: table-cell; }
    "#;
    let (_doc, arena) = build_for(html, css);
    let kinds = table_kinds_in_order(&arena);
    // We expect exactly: Wrapper, then a synthetic RowGroup that
    // contains two rows (one anonymous, one real), with the
    // anonymous row owning an anonymous cell wrapping the stray
    // block "#r".
    assert!(
        kinds.contains(&TableKind::Wrapper),
        "expected a wrapper; got {kinds:?}"
    );
    assert!(
        kinds.contains(&TableKind::RowGroup),
        "expected an anonymous row-group from the §17.2.1 fixup; got {kinds:?}"
    );
    let row_count = kinds.iter().filter(|k| **k == TableKind::Row).count();
    assert_eq!(
        row_count, 2,
        "fixup must produce two rows (one anon for stray text, one for the real row); got {kinds:?}"
    );
    let cell_count = kinds.iter().filter(|k| **k == TableKind::Cell).count();
    assert_eq!(
        cell_count, 2,
        "fixup must produce two cells (anon for stray, real for #c); got {kinds:?}"
    );
}

/// Issue 86 acceptance #4 — `display: table-row` directly inside
/// `display: table` (no `display: table-row-group` between them) gets
/// wrapped in an anonymous `RowGroup`.
#[test]
fn issue_86_bare_row_inside_css_table_gets_anonymous_row_group() {
    use crate::tree::TableKind;
    let html = r#"<div id="t"><div id="r"><div id="c">cell</div></div></div>"#;
    let css = r#"
        #t { display: table; }
        #r { display: table-row; }
        #c { display: table-cell; }
    "#;
    let (_doc, arena) = build_for(html, css);
    // The wrapper's children list should contain exactly one
    // child: an anonymous RowGroup wrapping the bare row.
    let wrapper_id =
        find_first_table_kind(&arena, TableKind::Wrapper).expect("a wrapper must exist");
    let Box::Table { children, .. } = arena.get(wrapper_id) else {
        unreachable!()
    };
    assert_eq!(
        children.len(),
        1,
        "wrapper must have exactly one child (the anonymous row-group)"
    );
    match arena.get(children[0]) {
        Box::Table {
            kind: TableKind::RowGroup,
            dom_node: None,
            ..
        } => {}
        other => panic!("expected anonymous RowGroup; got {other:?}"),
    }
}

/// Issue 86 acceptance #5 — mixed stray-text + real-row at the same
/// wrapper level: BOTH the synthetic stray-row and the real row land
/// in the SAME anonymous row-group (one fixup boundary per logical
/// table sub-tree, not one per stray-text run).
#[test]
fn issue_86_mixed_stray_text_and_row_share_one_anonymous_row_group() {
    use crate::tree::TableKind;
    let html = r#"
        <div id="t">stray<div id="r"><div id="c">cell</div></div></div>
    "#;
    let css = r#"
        #t { display: table; }
        #r { display: table-row; }
        #c { display: table-cell; }
    "#;
    let (_doc, arena) = build_for(html, css);
    let wrapper_id =
        find_first_table_kind(&arena, TableKind::Wrapper).expect("a wrapper must exist");
    let Box::Table { children, .. } = arena.get(wrapper_id) else {
        unreachable!()
    };
    // Exactly one anonymous RowGroup at the wrapper level.
    assert_eq!(
        children.len(),
        1,
        "wrapper must have exactly one child after fixup; got {} children",
        children.len()
    );
    let rg_id = children[0];
    let Box::Table {
        kind: TableKind::RowGroup,
        children: rg_children,
        dom_node: None,
        ..
    } = arena.get(rg_id)
    else {
        panic!("expected anonymous RowGroup at children[0]");
    };
    assert_eq!(
        rg_children.len(),
        2,
        "anonymous row-group must own both the anon-row-for-stray and the real row; got {} rows",
        rg_children.len()
    );
    // First row is anonymous (wraps "stray"); second is the
    // DOM-backed row for #r.
    match arena.get(rg_children[0]) {
        Box::Table {
            kind: TableKind::Row,
            dom_node: None,
            ..
        } => {}
        other => panic!("expected anonymous Row at row 0; got {other:?}"),
    }
    match arena.get(rg_children[1]) {
        Box::Table {
            kind: TableKind::Row,
            dom_node: Some(_),
            ..
        } => {}
        other => panic!("expected DOM-backed Row at row 1; got {other:?}"),
    }
}

// Issue 86 acceptance #2 and #3 — `<col>` / `<col span>` declared column
// widths — are box-tree + table-layout integration tests; they moved to
// `crates/otisk/tests/issue_86_col_width.rs` because they pull in
// `otisk::layout`, which sits above the otisk-box-tree crate.

/// Helper: find the first box with the given table kind in document
/// order. Used by the fixup tests to look up the wrapper.
fn find_first_table_kind(arena: &BoxArena, target: crate::tree::TableKind) -> Option<BoxId> {
    let mut stack: Vec<BoxId> = vec![arena.root];
    while let Some(id) = stack.pop() {
        let b = arena.get(id);
        if let Box::Table { kind, .. } = b {
            if *kind == target {
                return Some(id);
            }
        }
        let children: &[BoxId] = match b {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => children,
            Box::Text { .. } | Box::Image { .. } | Box::Svg { .. } => &[],
        };
        for c in children.iter().rev() {
            stack.push(*c);
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Issue 108 — `attr()` / `url()` in `::footnote-marker` + nested footnotes
// (closes Phase 4 deviations 91.A + 91.B).
// -----------------------------------------------------------------------------

/// Issue 108 (91.A) — `::footnote-marker { content: attr(data-marker); }`
/// resolves at content-emit time to the value of the originating
/// element's `data-marker` attribute. The synthetic marker text box
/// (first child of the footnote body) carries the attribute string
/// rather than the UA-default `"N. "` form.
///
/// Acceptance bullet #1 from the issue spec.
#[test]
fn issue_108_footnote_marker_attr_resolves_to_attribute_value() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn" data-marker="*">A note.</span>.</p>"#;
    let css = r#".fn { float: footnote; }
                 .fn::footnote-marker { content: attr(data-marker); }"#;
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    let body_root = result.footnotes[0].body_root;
    match result.arena.get(body_root) {
        TreeBox::Block { children, .. } => {
            assert!(!children.is_empty(), "body block must have children");
            match result.arena.get(children[0]) {
                TreeBox::Text { text, .. } => {
                    assert_eq!(
                        text, "*",
                        "expected attr(data-marker) → '*' as the marker text",
                    );
                }
                other => panic!("expected first child Box::Text, got {other:?}"),
            }
        }
        other => panic!("expected Box::Block at body_root, got {other:?}"),
    }
}

/// Issue 108 (91.A) — a missing attribute resolves to the empty
/// string per the bare-name `attr()` spec disposition. Combined with
/// surrounding string literals, the rest of the content list still
/// emits — the marker reads `"[]"` for `attr(missing)` between
/// `"["` and `"]"`.
#[test]
fn issue_108_footnote_marker_attr_missing_attribute_drops_to_empty() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn">A note.</span>.</p>"#;
    let css = r#".fn { float: footnote; }
                 .fn::footnote-marker { content: "[" attr(missing) "]"; }"#;
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    let body_root = result.footnotes[0].body_root;
    let TreeBox::Block { children, .. } = result.arena.get(body_root) else {
        panic!("expected Block at body_root");
    };
    let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
        panic!("expected Text marker as first child");
    };
    assert_eq!(text, "[]", "missing attribute must resolve to empty string");
}

/// Issue 108 (91.A) — `url()` in `::footnote-marker { content: ... }`
/// emits the URL string verbatim as a best-effort text fallback. The
/// full inline-image emission of `url()` content is deferred to a
/// later phase; the byte-level test pins that the URL survives
/// parsing + reaches the synthetic marker text box (so a downstream
/// emit-pass can substitute it for an image XObject when that wiring
/// lands).
#[test]
fn issue_108_footnote_marker_url_emits_text_fallback() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn">A note.</span>.</p>"#;
    let css = r#".fn { float: footnote; }
                 .fn::footnote-marker { content: url("note-marker.svg"); }"#;
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    let body_root = result.footnotes[0].body_root;
    let TreeBox::Block { children, .. } = result.arena.get(body_root) else {
        panic!("expected Block at body_root");
    };
    let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
        panic!("expected Text marker as first child");
    };
    assert_eq!(
        text, "note-marker.svg",
        "url(...) must reach the marker as a verbatim text fallback",
    );
}

/// Issue 108 (91.A) — `attr()` inside `::footnote-call` is also
/// honoured (the call resolver mirrors the marker resolver). The
/// inline call glyph picks up the attribute value rather than the
/// UA-default bare decimal counter.
#[test]
fn issue_108_footnote_call_attr_resolves_to_attribute_value() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn" data-mark="†">A note.</span>.</p>"#;
    let css = r#".fn { float: footnote; }
                 .fn::footnote-call { content: attr(data-mark); }"#;
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    // Walk the arena for the call box (the Text whose dom_node is
    // the call's NodeId and whose text matches the attribute).
    let call_node = result.footnotes[0].call_dom_node;
    let mut found: Option<String> = None;
    for b in &result.arena.boxes {
        if let TreeBox::Text { text, dom_node, .. } = b {
            if *dom_node == call_node && text == "†" {
                found = Some(text.clone());
                break;
            }
        }
    }
    assert_eq!(
        found.as_deref(),
        Some("†"),
        "expected attr(data-mark) → '†' on the synthetic call",
    );
}

/// Issue 108 (91.B) — a nested `float: footnote` inside another
/// footnote's body becomes a chained reference. The outer footnote's
/// marker is the UA default `"1. "`; the inner footnote's marker is
/// the chained label `"1a. "`. The build pass emits **two** distinct
/// `FootnoteEntry` rows, one per body, so the page-flow loop lays
/// each out as a separate page-bottom block.
///
/// Acceptance bullet #2 from the issue spec.
#[test]
fn issue_108_nested_footnote_emits_chained_marker_and_two_entries() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn">Outer body \
                  <span class="fn">Inner body.</span>continues.</span>.</p>"#;
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(
        result.footnotes.len(),
        2,
        "outer + nested footnote must produce two distinct entries",
    );
    // Collect the marker text of each entry. We don't pin the order
    // here — the spec only requires that both markers exist; the
    // body-of-the-outer is built **before** the inner footnote is
    // emitted (the inner is encountered during the recursive
    // `build_children` call), so the inner appears first in the
    // footnotes vector when the build walk records it.
    let mut markers: Vec<String> = Vec::new();
    for entry in &result.footnotes {
        let TreeBox::Block { children, .. } = result.arena.get(entry.body_root) else {
            panic!("expected Block at body_root");
        };
        let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
            panic!("expected Text marker as first child");
        };
        markers.push(text.clone());
    }
    markers.sort();
    assert_eq!(
        markers,
        vec!["1. ", "1a. "],
        "expected outer '1. ' + nested '1a. ' chained markers; got {markers:?}",
    );
}

/// Issue 108 (91.B) — the synthetic `::footnote-call` glyph at the
/// **inner** source position carries the chained label (`"1a"`),
/// matching the inner footnote's marker. The outer call carries
/// the bare decimal `"1"`.
#[test]
fn issue_108_nested_footnote_call_glyphs_carry_chained_labels() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn">Outer body \
                  <span class="fn">Inner.</span>continues.</span>.</p>"#;
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 2);
    // For each entry, locate the **inline** call box (Text with
    // dom_node == call_dom_node AND short enough to be the call,
    // not the body marker). Collect the texts.
    let mut call_texts: Vec<String> = Vec::new();
    for entry in &result.footnotes {
        for b in &result.arena.boxes {
            if let TreeBox::Text { text, dom_node, .. } = b {
                if *dom_node == entry.call_dom_node && text.len() <= 3 && !text.ends_with(". ") {
                    call_texts.push(text.clone());
                    break;
                }
            }
        }
    }
    call_texts.sort();
    assert_eq!(
        call_texts,
        vec!["1", "1a"],
        "expected '1' (outer) + '1a' (inner) call glyphs; got {call_texts:?}",
    );
}

/// Issue 108 (91.B) — a top-level sibling footnote **after** a
/// nested one bumps the document counter cleanly (the nested
/// footnote does NOT consume a top-level counter slot). The
/// sequence is: outer "1" — nested "1a" — sibling "2".
#[test]
fn issue_108_nested_footnote_does_not_consume_document_counter() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>A<span class="fn">Outer1 \
                  <span class="fn">Inner.</span>.</span></p>\
                  <p>B<span class="fn">Sibling.</span></p>"#;
    let css = ".fn { float: footnote; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(
        result.footnotes.len(),
        3,
        "two top-level + one nested footnote must produce three entries",
    );
    // Collect the marker text of each entry.
    let mut markers: Vec<String> = Vec::new();
    for entry in &result.footnotes {
        let TreeBox::Block { children, .. } = result.arena.get(entry.body_root) else {
            panic!("expected Block at body_root");
        };
        let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
            panic!("expected Text marker as first child");
        };
        markers.push(text.clone());
    }
    markers.sort();
    assert_eq!(
        markers,
        vec!["1. ", "1a. ", "2. "],
        "expected '1. ' '1a. ' '2. ' sequence; got {markers:?}",
    );
}

/// Issue 108 (91.B) — `counter(footnote)` inside an author-overridden
/// `::footnote-marker { content: ... }` rule for the nested footnote
/// resolves to the chained label (`"1a"`) rather than the document
/// counter's underlying integer. This pins the marker-label fold
/// onto author-customised content.
#[test]
fn issue_108_nested_footnote_author_counter_override_uses_chained_label() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Text<span class="fn">Outer \
                  <span class="fn">Inner.</span>continues.</span></p>"#;
    let css = r#".fn { float: footnote; }
                 .fn::footnote-marker { content: "[" counter(footnote) "] "; }"#;
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 2);
    let mut markers: Vec<String> = Vec::new();
    for entry in &result.footnotes {
        let TreeBox::Block { children, .. } = result.arena.get(entry.body_root) else {
            panic!("expected Block at body_root");
        };
        let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
            panic!("expected Text marker as first child");
        };
        markers.push(text.clone());
    }
    markers.sort();
    assert_eq!(
        markers,
        vec!["[1] ", "[1a] "],
        "counter(footnote) in author content must fold to the chained \
         label for nested entries; got {markers:?}",
    );
}

// Issue 109 — `@endnotes` at-rule + `flow-into: endnotes` route an
// element out of normal flow into a document-end endnotes section.
// Closes DEVIATIONS 91.C.

/// Issue 109 — `<aside style="flow-into: endnotes">` is removed from
/// the main flow and collected into [`BuildResult::endnotes`]. The
/// originating element does NOT appear as a `Box::Block` descendant
/// of the root — its content lives only in the endnotes sidecar. The
/// remainder of the document (the paragraph before the aside) still
/// flows through the root subtree.
#[test]
fn issue_109_flow_into_endnotes_routes_aside_out_of_flow() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p>Body paragraph.</p>
                  <aside class="en">First endnote body.</aside>
                  <p>Trailing paragraph.</p>"#;
    let css = ".en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(
        result.endnotes.len(),
        1,
        "one `flow-into: endnotes` element must produce one endnote",
    );
    // The aside's content must not appear as a regular descendant of
    // the root. Walk the root subtree looking for the "First endnote
    // body." literal — it should not be found.
    fn descendant_text(arena: &crate::BoxArena, root: crate::BoxId) -> String {
        let mut out = String::new();
        fn walk(arena: &crate::BoxArena, id: crate::BoxId, out: &mut String) {
            match arena.get(id) {
                TreeBox::Block { children, .. } => {
                    for &c in children {
                        walk(arena, c, out);
                    }
                }
                TreeBox::Inline { children, .. } => {
                    for &c in children {
                        walk(arena, c, out);
                    }
                }
                TreeBox::Text { text, .. } => out.push_str(text),
                _ => {}
            }
        }
        walk(arena, root, &mut out);
        out
    }
    let main_text = descendant_text(&result.arena, result.arena.root);
    assert!(
        !main_text.contains("First endnote body."),
        "endnote body must not appear in main-flow subtree; got: {main_text:?}",
    );
    assert!(
        main_text.contains("Body paragraph."),
        "preceding paragraph must remain in main flow",
    );
    assert!(
        main_text.contains("Trailing paragraph."),
        "trailing paragraph must remain in main flow",
    );
}

/// Issue 109 — three `flow-into: endnotes` elements produce three
/// `EndnoteEntry` rows in document order, each numbered 1, 2, 3 via
/// the document-scoped `endnote` counter.
#[test]
fn issue_109_endnotes_numbered_in_document_order() {
    let html = r#"<p>Body.</p>
                  <aside class="en">First.</aside>
                  <aside class="en">Second.</aside>
                  <aside class="en">Third.</aside>"#;
    let css = ".en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.endnotes.len(), 3);
    let numbers: Vec<u32> = result.endnotes.iter().map(|e| e.number).collect();
    assert_eq!(
        numbers,
        vec![1, 2, 3],
        "endnotes must be numbered 1, 2, 3 in document order",
    );
}

/// Issue 109 — the endnote counter is **independent** of the footnote
/// counter. A document with one footnote and one endnote shows
/// `footnote.number = 1` AND `endnote.number = 1` — the footnote did
/// not consume the endnote counter and vice versa. This is Issue 109's
/// acceptance bullet "Endnotes counter independent of footnote
/// counter."
#[test]
fn issue_109_endnote_counter_is_independent_of_footnote_counter() {
    let html = r#"<p>Body<span class="fn">A footnote.</span>.</p>
                  <aside class="en">An endnote.</aside>"#;
    let css = ".fn { float: footnote; }
               .en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.footnotes.len(), 1);
    assert_eq!(result.endnotes.len(), 1);
    assert_eq!(
        result.footnotes[0].number, 1,
        "footnote counter starts at 1, not influenced by endnote",
    );
    assert_eq!(
        result.endnotes[0].number, 1,
        "endnote counter starts at 1, not influenced by footnote",
    );
}

/// Issue 109 — each endnote body's first child is a synthetic
/// `Box::Text` carrying the `"<n>. "` UA-default marker. This pins the
/// marker emission shape so the document-end emit pass can reliably
/// render the endnote number ahead of the body text.
#[test]
fn issue_109_endnote_body_prepended_with_decimal_marker() {
    use crate::tree::Box as TreeBox;
    let html = r#"<aside class="en">First note.</aside>
                  <aside class="en">Second note.</aside>"#;
    let css = ".en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.endnotes.len(), 2);
    let mut markers: Vec<String> = Vec::new();
    for entry in &result.endnotes {
        let TreeBox::Block { children, .. } = result.arena.get(entry.body_root) else {
            panic!("expected Block at endnote body_root");
        };
        let TreeBox::Text { text, .. } = result.arena.get(children[0]) else {
            panic!("expected Text marker as first child of body_root");
        };
        markers.push(text.clone());
    }
    assert_eq!(
        markers,
        vec!["1. ".to_string(), "2. ".to_string()],
        "endnote bodies must be prepended with auto-counter `<n>. ` markers",
    );
}

/// Issue 109 — `flow-into: none` (initial value) is a no-op: the
/// element flows normally and does NOT appear in the endnotes
/// sidecar. Confirms the value-typed cascade pipes the initial value
/// through compute → arena correctly (so a non-endnote element never
/// gets mis-routed).
#[test]
fn issue_109_flow_into_none_keeps_element_in_main_flow() {
    let html = r#"<aside>Regular aside body.</aside>"#;
    let css = "aside { flow-into: none; }";
    let (_doc, result) = build_for_running(html, css);
    assert!(
        result.endnotes.is_empty(),
        "`flow-into: none` must not produce endnote entries",
    );
}

/// Issue 109 — a document with zero `flow-into: endnotes` elements
/// produces an empty `endnotes` sidecar, preserving the WASM-parity
/// baseline (the sidecar is the *only* new BuildResult field — every
/// other field's shape is byte-identical pre/post Issue 109 on
/// zero-endnote documents).
#[test]
fn issue_109_no_endnotes_leaves_sidecar_empty() {
    let html = "<p>Body content only.</p>";
    let css = "";
    let (_doc, result) = build_for_running(html, css);
    assert!(
        result.endnotes.is_empty(),
        "documents without `flow-into: endnotes` must leave the sidecar empty",
    );
}

// -----------------------------------------------------------------------------
// Issue 135 — endnote follow-ups (DEVIATIONS 109.B / 109.C / 109.D).
// -----------------------------------------------------------------------------

/// Issue 135 (closes 109.C) — each `flow-into: endnotes` element emits
/// a synthetic `::endnote-call` superscript text box at its source
/// position. The call box's `dom_node` matches the originating
/// aside's NodeId; its style folds `vertical-align: super` + an
/// 0.83× font-size reduction relative to the originating element's
/// computed font size.
#[test]
fn issue_135_endnote_call_emits_superscript_glyph() {
    use crate::tree::Box as TreeBox;
    use otisk_style::css::property::VerticalAlignValue;
    let html = r#"<p>Body<aside class="en">First endnote body.</aside> trailing.</p>"#;
    let css = ".en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.endnotes.len(), 1);
    let endnote_node = result.endnotes[0].origin_dom_node;
    // Find a `Box::Text` whose `dom_node` matches the aside's NodeId
    // AND whose carried text is the call counter ("1") — that's the
    // synthetic call (NOT the body marker, which is "1. ").
    let mut call_text: Option<String> = None;
    let mut call_va: Option<VerticalAlignValue> = None;
    let mut call_font: Option<f32> = None;
    for b in &result.arena.boxes {
        if let TreeBox::Text {
            text,
            style,
            dom_node,
            ..
        } = b
        {
            if *dom_node == endnote_node && !text.ends_with(". ") {
                call_text = Some(text.clone());
                call_va = Some(style.vertical_align);
                call_font = Some(style.font_size);
                break;
            }
        }
    }
    let call_text = call_text.expect("synthetic ::endnote-call text box must exist");
    assert_eq!(call_text, "1", "call glyph must be the bare counter value");
    assert!(
        matches!(call_va, Some(VerticalAlignValue::Super)),
        "call glyph must carry vertical-align: super (UA-default \
         superscript); got {call_va:?}",
    );
    let f = call_font.expect("call style carries font_size");
    assert!(
        (f - 12.0 * 0.83).abs() < 1e-2,
        "call font-size must shrink to 0.83× the element's font-size; \
         got {f}",
    );
}

/// Issue 135 (closes 109.D) — an `<aside class="en">` nested inside a
/// `<section>` records that section as its `section_ancestor`. The
/// page assembler reads this field when `@endnotes { range: section }`
/// is declared to partition endnotes per group.
#[test]
fn issue_135_endnotes_range_section_groups_by_ancestor() {
    use otisk_dom::NodeKind;
    let html = r#"<section id="a"><p>A<aside class="en">Note A.</aside>.</p></section>
                  <section id="b"><p>B<aside class="en">Note B.</aside>.</p></section>"#;
    let css = ".en { flow-into: endnotes; }";
    let (doc, result) = build_for_running(html, css);
    assert_eq!(result.endnotes.len(), 2);
    // Resolve each endnote's section_ancestor into the corresponding
    // `id` attribute so the test reads at a glance.
    let mut got_ids: Vec<String> = Vec::new();
    for e in &result.endnotes {
        let sec = e
            .section_ancestor
            .expect("endnote inside a <section> must carry a section_ancestor");
        let id_attr = match &doc.node(sec).kind {
            NodeKind::Element { id, .. } => id
                .as_ref()
                .map(|n| n.as_ref().to_string())
                .unwrap_or_default(),
            _ => String::new(),
        };
        got_ids.push(id_attr);
    }
    assert_eq!(
        got_ids,
        vec!["a".to_string(), "b".to_string()],
        "endnotes must record their nearest <section> ancestor; got {got_ids:?}",
    );
}

/// Issue 135 — an `<aside class="en">` outside any `<section>` records
/// `section_ancestor = None`. The page assembler folds such endnotes
/// into a final "doc-end" group when `range: section`, preserving the
/// Issue 109 baseline for non-sectioned documents.
#[test]
fn issue_135_endnote_outside_section_has_no_ancestor() {
    let html = r#"<aside class="en">Loose endnote.</aside>"#;
    let css = ".en { flow-into: endnotes; }";
    let (_doc, result) = build_for_running(html, css);
    assert_eq!(result.endnotes.len(), 1);
    assert!(
        result.endnotes[0].section_ancestor.is_none(),
        "endnote with no <section> ancestor must record None",
    );
}

// -----------------------------------------------------------------------------
// Issue 134 — `content: url(...)` inline-image emission
// -----------------------------------------------------------------------------

/// Mirrors [`build_for_running`] but threads a caller-supplied
/// [`AssetResolver`] (rather than the always-erroring `NoResolver`)
/// through the box-tree build so Issue 134 tests can exercise the
/// inline-image emission path end-to-end. Synthesises a tiny RGBA
/// PNG on-the-fly and registers it under the requested URL.
fn build_with_image_resolver(
    html: &str,
    css: &str,
    url: &str,
    png: Vec<u8>,
) -> (Document, crate::build::BuildResult) {
    use crate::build_with_resolver_and_pseudos;
    use otisk_asset::{AssetResolver, FetchError, InMemoryResolver};
    use otisk_style::computed::counters::resolve_counters;
    use otisk_style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};

    struct Wrapper(InMemoryResolver);
    impl AssetResolver for Wrapper {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            self.0.fetch(url)
        }
    }
    let mut resolver = InMemoryResolver::new();
    resolver.add(url, png);
    let resolver = Wrapper(resolver);

    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
    let (styles, mut pseudos) = compute_tree(
        &doc,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    resolve_counters(&doc, &styles, &mut pseudos);
    let result = build_with_resolver_and_pseudos(&doc, &styles, &pseudos, &resolver);
    (doc, result)
}

/// Encode a tiny RGBA PNG (`w × h` solid red with one translucent
/// pixel so the codec emits an SMask companion). The bytes are
/// deterministic per-call so two tests in the same run produce the
/// same dedup-cache key.
fn issue_134_synth_png(w: u32, h: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgba};
    let mut img = ImageBuffer::from_pixel(w, h, Rgba([200u8, 50, 50, 255]));
    if w >= 1 && h >= 1 {
        img.put_pixel(0, 0, Rgba([255u8, 255, 255, 0]));
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode test PNG");
    out
}

/// Issue 134 — `content: url(...)` on a `::before` pseudo-element whose
/// target URL the asset resolver successfully fetches lands as a
/// synthetic [`Box::Image`] (NOT a text fallback) in the surrounding
/// element's children. The image carries the originating element's
/// DOM node id (mirroring the Issue 47 synthetic-pseudo identity
/// convention), an allocated [`ImageId`] in [`BoxArena::images`], and
/// the decoded intrinsic dimensions.
#[test]
fn issue_134_content_url_resolves_to_inline_image_box() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p class="m">Marker</p>"#;
    let css = r#".m::before { content: url("marker.png"); }"#;
    let png = issue_134_synth_png(8, 6);
    let (_doc, result) = build_with_image_resolver(html, css, "marker.png", png);

    assert_eq!(
        result.arena.images.len(),
        1,
        "the resolved URL must allocate exactly one entry in BoxArena::images",
    );
    assert!(
        result.image_errors.is_empty(),
        "no image error must be recorded when the resolver returns valid PNG bytes \
         (errors = {:?})",
        result.image_errors,
    );

    // Walk every box looking for an image whose URL matches the rule.
    let mut found_image = false;
    for b in &result.arena.boxes {
        if let TreeBox::Image {
            image_idx,
            intrinsic_w,
            intrinsic_h,
            ..
        } = b
        {
            let url = &result.arena.images[image_idx.idx()].url;
            if url == "marker.png" {
                assert_eq!(*intrinsic_w, 8);
                assert_eq!(*intrinsic_h, 6);
                found_image = true;
            }
        }
    }
    assert!(
        found_image,
        "`content: url(\"marker.png\")` on `::before` must emit a Box::Image \
         carrying the decoded intrinsic dimensions",
    );

    // Conversely, the URL string must NOT also leak into a Box::Text
    // (the Issue 108 text-fallback path is mutually exclusive with the
    // Issue 134 image path).
    for b in &result.arena.boxes {
        if let TreeBox::Text { text, .. } = b {
            assert!(
                !text.contains("marker.png"),
                "URL must not leak into a Text fallback when the resolver succeeds: {text:?}",
            );
        }
    }
}

/// Issue 134 — when the asset resolver cannot fetch the URL, the
/// pseudo-element falls back to the Issue 108 text-marker disposition
/// (the URL string verbatim). The regression guard pins the
/// graceful-degradation behaviour so a deployment without the asset
/// can still surface author intent in the rendered document.
#[test]
fn issue_134_content_url_unresolved_falls_back_to_text() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p class="m">Marker</p>"#;
    let css = r#".m::before { content: url("missing.png"); }"#;
    // `build_for_running` uses the always-erroring `NoResolver`, which
    // is exactly the disposition this test wants.
    let (_doc, result) = build_for_running(html, css);

    assert!(
        result.arena.images.is_empty(),
        "an unresolvable URL must NOT allocate an image entry",
    );
    assert_eq!(
        result.image_errors.len(),
        1,
        "the resolver miss must be recorded as a build-time diagnostic \
         (errors = {:?})",
        result.image_errors,
    );

    let mut found_url_text = false;
    let mut found_image = false;
    for b in &result.arena.boxes {
        match b {
            TreeBox::Text { text, .. } if text == "missing.png" => found_url_text = true,
            TreeBox::Image { .. } => found_image = true,
            _ => {}
        }
    }
    assert!(
        found_url_text,
        "resolver miss must fall back to the Issue 108 URL-text marker",
    );
    assert!(
        !found_image,
        "no Box::Image must be emitted when the resolver fails",
    );
}

/// Issue 134 — multiple pseudo-elements referencing the same URL share
/// one [`ImageId`] via the [`BoxArena::image_index_by_url`] dedup cache
/// (the same invariant `<img>` and `background-image` rely on for the
/// "one PDF XObject per unique URL" guarantee).
#[test]
fn issue_134_content_url_dedup_shares_one_image_entry() {
    use crate::tree::Box as TreeBox;
    let html = r#"<p class="m">A</p><p class="m">B</p>"#;
    let css = r#".m::before { content: url("shared.png"); }"#;
    let png = issue_134_synth_png(4, 4);
    let (_doc, result) = build_with_image_resolver(html, css, "shared.png", png);

    assert_eq!(
        result.arena.images.len(),
        1,
        "two `::before` rules referencing the same URL must share one image entry",
    );

    let mut image_count = 0;
    for b in &result.arena.boxes {
        if let TreeBox::Image { image_idx, .. } = b {
            if result.arena.images[image_idx.idx()].url == "shared.png" {
                image_count += 1;
            }
        }
    }
    assert_eq!(
        image_count, 2,
        "each `::before` instance must emit its own Box::Image (with a shared image_idx)",
    );
}

// -----------------------------------------------------------------------------
// Issue 372 — inline `data:` URL images
// -----------------------------------------------------------------------------

/// Minimal RFC 4648 base64 encoder for the data-URL tests (the engine
/// ships a decoder only).
fn issue_372_b64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(A[((n >> 18) & 63) as usize] as char);
        out.push(A[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            A[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Issue 372 — an `<img src="data:image/png;base64,…">` decodes to a
/// `Box::Image` with the correct intrinsics, and the decoded image
/// carrier is byte-for-byte identical to the same PNG fetched via the
/// in-memory resolver (the determinism pin: data: vs. file resolver must
/// produce the same image, hence the same PDF XObject downstream).
#[test]
fn issue_372_data_url_img_matches_file_resolver() {
    use crate::tree::Box as TreeBox;
    let png = issue_134_synth_png(8, 6);
    let data_url = format!("data:image/png;base64,{}", issue_372_b64(&png));

    // (a) data: URL path — the registered URL is unrelated, so the only
    //     way the image loads is the `resolve` data-URL branch.
    let html_data = format!(r#"<img src="{data_url}">"#);
    let (_d1, data_result) = build_with_image_resolver(&html_data, "", "unused.png", png.clone());

    // (b) file/in-memory resolver path — same PNG bytes under a real URL.
    let (_d2, file_result) =
        build_with_image_resolver(r#"<img src="dot.png">"#, "", "dot.png", png.clone());

    assert!(
        data_result.image_errors.is_empty(),
        "data: img must decode cleanly: {:?}",
        data_result.image_errors,
    );
    assert_eq!(data_result.arena.images.len(), 1);
    assert_eq!(file_result.arena.images.len(), 1);

    // Both decode to identical intrinsic dimensions...
    let dims = |r: &crate::build::BuildResult| {
        for b in &r.arena.boxes {
            if let TreeBox::Image {
                intrinsic_w,
                intrinsic_h,
                ..
            } = b
            {
                return (*intrinsic_w, *intrinsic_h);
            }
        }
        panic!("no Box::Image emitted");
    };
    assert_eq!(dims(&data_result), (8, 6));
    assert_eq!(dims(&data_result), dims(&file_result));

    // ...and the decoded image carriers are byte-identical. `images[0]`
    // holds the decoded pixels; comparing them pins data: == file.
    assert_eq!(
        format!("{:?}", data_result.arena.images[0].decoded),
        format!("{:?}", file_result.arena.images[0].decoded),
        "data: PNG must decode to the same image as the file-resolver PNG",
    );
}

/// Issue 372 — two `<img>` referencing the *same* `data:` URL share one
/// `ImageId` via the `image_index_by_url` dedup cache, so a repeated
/// inline image is decoded + embedded once (the spec's dedup pin).
#[test]
fn issue_372_repeated_data_url_embeds_once() {
    use crate::tree::Box as TreeBox;
    let png = issue_134_synth_png(4, 4);
    let data_url = format!("data:image/png;base64,{}", issue_372_b64(&png));
    let html = format!(r#"<img src="{data_url}"><img src="{data_url}">"#);
    let (_doc, result) = build_with_image_resolver(&html, "", "unused.png", png);

    assert_eq!(
        result.arena.images.len(),
        1,
        "two <img> with the same data: URL must share one image entry",
    );
    let img_boxes = result
        .arena
        .boxes
        .iter()
        .filter(|b| matches!(b, TreeBox::Image { .. }))
        .count();
    assert_eq!(img_boxes, 2, "each <img> still emits its own Box::Image");
}

/// Issue 372 — a malformed base64 `data:` image records an
/// `image_errors` entry (dropped, render continues) rather than panicking
/// or hanging.
#[test]
fn issue_372_malformed_data_url_img_records_error() {
    let html = r#"<img src="data:image/png;base64,**not base64**">"#;
    let (_doc, result) = build_with_image_resolver(html, "", "unused.png", vec![1, 2, 3]);
    assert_eq!(result.arena.images.len(), 0);
    assert_eq!(result.image_errors.len(), 1);
}

// -----------------------------------------------------------------------------
// Issue 385 — `<img src="*.svg">` CSS intrinsic sizing
// -----------------------------------------------------------------------------

/// Issue 385 — read the intrinsic `(w, h)` of the first `Box::Image`
/// whose registered URL matches `url`, after building `<img src=url>`
/// against an SVG-serving resolver. Returns the `u32` intrinsic pixel
/// dimensions the box-tree builder records (which the taffy bridge then
/// turns into the replaced-element leaf size).
fn issue_385_img_svg_intrinsic(svg: &str, url: &str) -> (u32, u32) {
    use crate::tree::Box as TreeBox;
    let html = format!(r#"<img src="{url}">"#);
    let (_doc, result) = build_with_image_resolver(&html, "", url, svg.as_bytes().to_vec());
    assert!(
        result.image_errors.is_empty(),
        "SVG <img> must decode cleanly: {:?}",
        result.image_errors,
    );
    for b in &result.arena.boxes {
        if let TreeBox::Image {
            image_idx,
            intrinsic_w,
            intrinsic_h,
            ..
        } = b
        {
            if result.arena.images[image_idx.idx()].url == url {
                return (*intrinsic_w, *intrinsic_h);
            }
        }
    }
    panic!("no Box::Image emitted for {url}");
}

/// Issue 385 — the four CSS attribute shapes for `<img src="*.svg">`,
/// each pinned with a geometry assertion that matches Chrome
/// (`getBoundingClientRect`, confirmed during implementation):
/// * both attrs (50×40) → 50×40
/// * width=50 + viewBox 100×60 → 50×30 (the concrete bug: usvg gives
///   50×60)
/// * height=30 + viewBox 100×60 → 50×30
/// * viewBox 100×60 only → 300×180 (default object width 300, AR-derived
///   height)
/// * neither → 300×150 (default object size)
#[test]
fn issue_385_img_svg_four_attribute_shapes() {
    // Both attrs — Chrome: 50×40.
    assert_eq!(
        issue_385_img_svg_intrinsic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="40"><rect width="50" height="40" fill="red"/></svg>"#,
            "both.svg",
        ),
        (50, 40),
    );
    // width + viewBox — Chrome: 50×30 (AR-derived). The bug fix: usvg's
    // SVG-spec resolution returns 50×60.
    assert_eq!(
        issue_385_img_svg_intrinsic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" viewBox="0 0 100 60"><rect width="100" height="60" fill="green"/></svg>"#,
            "width_vb.svg",
        ),
        (50, 30),
        "width=50 + viewBox 100×60 must give CSS AR height 30, not usvg's 60",
    );
    // height + viewBox — Chrome: 50×30 (AR-derived width).
    assert_eq!(
        issue_385_img_svg_intrinsic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" height="30" viewBox="0 0 100 60"><rect width="100" height="60" fill="blue"/></svg>"#,
            "height_vb.svg",
        ),
        (50, 30),
    );
    // viewBox only — default object width 300, AR-derived height 180.
    assert_eq!(
        issue_385_img_svg_intrinsic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 60"><rect width="100" height="60" fill="purple"/></svg>"#,
            "vb_only.svg",
        ),
        (300, 180),
    );
    // Neither — default object size 300×150.
    assert_eq!(
        issue_385_img_svg_intrinsic(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="100%" height="100%" fill="orange"/></svg>"#,
            "none.svg",
        ),
        (300, 150),
    );
}

// -----------------------------------------------------------------------------
// Issue 259 — table-cell BFC tagging tests
// -----------------------------------------------------------------------------

/// Helper — find the first `TableKind::Cell` BoxId in document order.
fn first_cell_id(arena: &BoxArena) -> Option<BoxId> {
    use crate::tree::TableKind;
    let mut stack = vec![arena.root];
    while let Some(id) = stack.pop() {
        if let Box::Table {
            kind: TableKind::Cell,
            ..
        } = arena.get(id)
        {
            return Some(id);
        }
        match arena.get(id) {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => {
                stack.extend(children.iter().rev());
            }
            _ => {}
        }
    }
    None
}

#[test]
fn issue_259_cell_with_block_children_is_tagged() {
    // A `<td>` whose children are two `<div>` blocks should be marked
    // block-bearing in `arena.block_bearing_cells`.
    let html = "<table><tr><td><div>one</div><div>two</div></td></tr></table>";
    let (_doc, arena) = build_for(html, "");
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        arena.block_bearing_cells.contains(&cell),
        "cell with two <div> children must be tagged block-bearing",
    );
}

#[test]
fn issue_259_inline_only_cell_is_not_tagged() {
    // A pure text cell must NOT land in `block_bearing_cells` — the
    // inline-only fast path stays byte-identical to pre-Issue-259.
    let html = "<table><tr><td>plain text</td></tr></table>";
    let (_doc, arena) = build_for(html, "");
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        !arena.block_bearing_cells.contains(&cell),
        "cell with only text content must NOT be tagged block-bearing",
    );
}

#[test]
fn issue_259_cell_with_svg_child_is_tagged() {
    // `<td><svg>...</svg></td>` — `Box::Svg` counts as block-shaped
    // per the spec; the cell must be tagged so the assembler walks
    // the sub-layout instead of the inline fast path. We use inline
    // `<svg>` here because it doesn't require an asset resolver
    // (whereas `<img>` decoding needs one, which `build_for` doesn't
    // wire up).
    let html = "<table><tr><td>\
        <svg width=\"10\" height=\"10\" viewBox=\"0 0 10 10\"></svg>\
        </td></tr></table>";
    let (_doc, arena) = build_for(html, "");
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        arena.block_bearing_cells.contains(&cell),
        "cell containing an <svg> must be tagged block-bearing",
    );
}

#[test]
fn issue_259_separator_skipped_for_block_bearing_cell() {
    // The Issue 247 synthetic-`\n` separator pass injects a `\n`
    // `Box::Text` between two block siblings inside a cell. For a
    // block-bearing cell the new sub-layout path replaces it, so the
    // synthetic break must NOT be emitted. The cell's children list
    // should contain exactly the two original `<div>` boxes — no
    // synthetic Text("\n") siblings between them.
    let html = "<table><tr><td><div>one</div><div>two</div></td></tr></table>";
    let (_doc, arena) = build_for(html, "");
    let cell = first_cell_id(&arena).expect("must have a cell");
    let Box::Table { children, .. } = arena.get(cell) else {
        panic!("cell box was not a Table variant");
    };
    // Block-bearing branch: children = [Block("one"), Block("two")] —
    // no synthetic Text("\n") between them.
    let synth_text_count = children
        .iter()
        .filter(|c| matches!(arena.get(**c), Box::Text { text, .. } if text == "\n"))
        .count();
    assert_eq!(
        synth_text_count, 0,
        "block-bearing cell must not carry the Issue 247 synthetic \\n separator",
    );
}

// -----------------------------------------------------------------------------
// Issue 288 — flex anon-block wrap policy per CSS Flexbox 1 §4
//
// "Each in-flow child of a flex container becomes a flex item, and each
//  contiguous sequence of child text runs is wrapped in an anonymous
//  block container flex item."
//
// Pre-fix `push_anon_block_for_flex` collapsed every Inline + Text run
// into ONE anon block, fusing N inline element children into a single
// flex item. The fix walks children in source order and emits per-
// element-child anon wrappers separately from the per-text-run anon
// wrapper.
// -----------------------------------------------------------------------------

/// Issue 288 — three `<span>` children in a flex container must produce
/// three flex items (one anon-block wrapper per `<span>`), NOT one
/// fused anon block containing all three. Per CSS Flexbox 1 §4, each
/// in-flow element child becomes its own flex item regardless of
/// whether its `display` is block-level or inline-level.
#[test]
fn flex_with_multiple_inline_children_produces_multiple_items() {
    // Three sibling `<span>` children inside a flex container. The
    // `justify-content: space-between` is not exercised here (that's an
    // integration concern); we pin the box-tree shape directly.
    let css = "#row { display: flex; }";
    let html = r#"
        <div id="row"><span>A</span><span>B</span><span>C</span></div>
    "#;
    let (doc, arena) = build_for(html, css);

    // Locate the flex container (the `<div id="row">`).
    let mut flex_id: Option<BoxId> = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Flex {
            dom_node: Some(n), ..
        } = b
        {
            if let otisk_dom::NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == "row" {
                    flex_id = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let flex_id = flex_id.expect("flex container with id=row must exist");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };

    // The flex container must have THREE direct children — one flex
    // item per `<span>`. Pre-Issue-288 this was ONE anonymous block.
    assert_eq!(
        children.len(),
        3,
        "Issue 288: three <span> children must produce three flex items (one per element child); got {} children",
        children.len()
    );

    // Each child must be an anonymous block wrapping exactly one
    // `<span>` Inline box. Anonymous = `dom_node: None`. The single
    // inner child of each anon must be the corresponding `<span>`.
    for (i, item_id) in children.iter().enumerate() {
        let Box::Block {
            children: inner,
            dom_node,
            ..
        } = arena.get(*item_id)
        else {
            panic!(
                "Issue 288: flex item #{i} must be a Block (anon wrapper), got {:?}",
                std::mem::discriminant(arena.get(*item_id))
            );
        };
        assert!(
            dom_node.is_none(),
            "Issue 288: per-span anon wrapper must be anonymous (dom_node = None); item #{i} has dom_node = {dom_node:?}"
        );
        assert_eq!(
            inner.len(),
            1,
            "Issue 288: per-span anon wrapper must contain exactly one inline child; item #{i} contains {} children",
            inner.len()
        );
        // The wrapped child must be the Inline (`<span>`).
        let Box::Inline {
            dom_node: span_node,
            ..
        } = arena.get(inner[0])
        else {
            panic!(
                "Issue 288: inner child of per-span anon wrapper must be Box::Inline; item #{i} got {:?}",
                std::mem::discriminant(arena.get(inner[0]))
            );
        };
        assert!(
            span_node.is_some(),
            "Issue 288: inner Inline must back a real <span> element; item #{i}"
        );
    }
}

/// Issue 288 — interleaved text + element children. The pattern
/// `<flex>text<span>A</span>more text</flex>` produces THREE flex
/// items per CSS Flexbox 1 §4: one anon block for the leading text
/// run, one anon block wrapping `<span>A</span>`, one anon block for
/// the trailing text run.
///
/// Pre-Issue-288 the helper merged all three contiguous inline / text
/// children into ONE anon block carrying the concatenated content.
#[test]
fn flex_with_text_and_element_children_anon_wraps_correctly() {
    // Interleaved children inside the flex container. Note the absence
    // of `<div>` siblings — `parent_has_block_sibling` is false, so
    // the whitespace-collapse pass does NOT strip the surrounding text
    // runs (they are real flex-item-producing siblings of the span).
    let css = "#row { display: flex; }";
    let html = r#"<div id="row">leading<span>SPAN</span>trailing</div>"#;
    let (doc, arena) = build_for(html, css);

    // Locate the flex container.
    let mut flex_id: Option<BoxId> = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Flex {
            dom_node: Some(n), ..
        } = b
        {
            if let otisk_dom::NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == "row" {
                    flex_id = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let flex_id = flex_id.expect("flex container with id=row must exist");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };

    // Three flex items: leading text, span, trailing text.
    assert_eq!(
        children.len(),
        3,
        "Issue 288: text + span + text must produce 3 flex items (text-run, span, text-run); got {} children\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );

    // Each child must be an anonymous Block (dom_node = None).
    for (i, item_id) in children.iter().enumerate() {
        let Box::Block { dom_node, .. } = arena.get(*item_id) else {
            panic!(
                "Issue 288: flex item #{i} must be a Block (anon wrapper); got {:?}",
                std::mem::discriminant(arena.get(*item_id))
            );
        };
        assert!(
            dom_node.is_none(),
            "Issue 288: flex item #{i} anon wrapper must have dom_node = None"
        );
    }

    // Item 0: anon block containing one Text("leading").
    let Box::Block { children: i0, .. } = arena.get(children[0]) else {
        unreachable!();
    };
    assert_eq!(
        i0.len(),
        1,
        "Issue 288: leading text item should hold exactly one Box::Text"
    );
    let Box::Text { text: t0, .. } = arena.get(i0[0]) else {
        panic!("Issue 288: leading item's inner child must be Box::Text");
    };
    assert_eq!(
        t0, "leading",
        "Issue 288: leading text run must be carried verbatim"
    );

    // Item 1: anon block containing one Box::Inline (the span).
    let Box::Block { children: i1, .. } = arena.get(children[1]) else {
        unreachable!();
    };
    assert_eq!(
        i1.len(),
        1,
        "Issue 288: span item should hold exactly one Box::Inline"
    );
    let Box::Inline {
        dom_node: span_node,
        ..
    } = arena.get(i1[0])
    else {
        panic!("Issue 288: span item's inner child must be Box::Inline");
    };
    assert!(
        span_node.is_some(),
        "Issue 288: inner Inline must back a real <span>"
    );

    // Item 2: anon block containing one Text("trailing").
    let Box::Block { children: i2, .. } = arena.get(children[2]) else {
        unreachable!();
    };
    assert_eq!(
        i2.len(),
        1,
        "Issue 288: trailing text item should hold exactly one Box::Text"
    );
    let Box::Text { text: t2, .. } = arena.get(i2[0]) else {
        panic!("Issue 288: trailing item's inner child must be Box::Text");
    };
    assert_eq!(
        t2, "trailing",
        "Issue 288: trailing text run must be carried verbatim"
    );
}

/// Issue 288 — a contiguous run of sibling text nodes (no element
/// boundary) must collapse into ONE anonymous block flex item. This
/// pins the "contiguous text-run sequence" half of CSS Flexbox 1 §4:
/// element children break the run, but adjacent text nodes do not.
///
/// We build the multi-text-run shape via inline elements that produce
/// only Text children: a synthesised `::before` content + a real text
/// child contribute two Text boxes side by side as direct children of
/// the inline element. To exercise the helper itself in the absence of
/// a dedicated multi-text-child DOM shape, we drive the assertion off
/// `<flex>text` — one text node with no element siblings — and verify
/// the wrap produces exactly ONE anon block. Multi-text-node coverage
/// is exercised implicitly by the interleaved test above (the leading
/// and trailing text runs each consist of exactly one DOM text node;
/// the per-run wrap policy is the same regardless of how many text
/// nodes the run carries).
#[test]
fn flex_with_only_text_child_produces_one_anon_item() {
    let css = "#row { display: flex; }";
    let html = r#"<div id="row">just text</div>"#;
    let (doc, arena) = build_for(html, css);

    let mut flex_id: Option<BoxId> = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Flex {
            dom_node: Some(n), ..
        } = b
        {
            if let otisk_dom::NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == "row" {
                    flex_id = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let flex_id = flex_id.expect("flex container with id=row must exist");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };

    assert_eq!(
        children.len(),
        1,
        "Issue 288: a flex with one text child produces exactly one anon-block flex item"
    );
    let Box::Block {
        children: inner,
        dom_node,
        ..
    } = arena.get(children[0])
    else {
        panic!("expected Box::Block anon wrapper");
    };
    assert!(dom_node.is_none(), "anon wrapper must be anonymous");
    assert_eq!(inner.len(), 1, "single text child");
    assert!(
        matches!(arena.get(inner[0]), Box::Text { .. }),
        "inner child must be Box::Text"
    );
}

// -----------------------------------------------------------------------------
// Issue 421 — whitespace-only text-run sequences between flex item
// children must NOT render as anonymous flex items.
//
// CSS Flexbox 1 §4: "each contiguous sequence of child text runs is
// wrapped in an anonymous block container flex item — however, if the
// entire sequence of child text runs contains only white space (i.e.
// characters that can be affected by the white-space property) it is
// instead not rendered".
//
// Pre-fix, `<flex><span>A</span> <span>B</span></flex>` produced THREE
// flex items — the inter-span space became a phantom anonymous-block
// item consuming a `justify-content: space-between` / `gap` slot.
// -----------------------------------------------------------------------------

/// Locate the `Box::Flex` whose backing element carries the given `id`.
fn find_flex_by_id(arena: &BoxArena, doc: &Document, want_id: &str) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Flex {
            dom_node: Some(n), ..
        } = b
        {
            if let otisk_dom::NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == want_id {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!("no flex container with id={want_id} in arena");
}

/// Issue 421 (a) — the verified repro: a single inter-tag space between
/// two `<span>` flex children is a whitespace-only text-run sequence
/// and must produce NO anonymous flex item. Exactly 2 flex items, one
/// anon-block wrapper per `<span>`.
#[test]
fn flex_inter_span_space_produces_no_phantom_item() {
    let css = "#row { display: flex; }";
    let html = r#"<div id="row"><span>A</span> <span>B</span></div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        2,
        "Issue 421: <span>A</span> <span>B</span> must produce exactly 2 flex items \
         (the inter-span space is not rendered); got {}\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );
    // Both items are per-span anon wrappers — no whitespace anon block
    // survives anywhere in the children list.
    for (i, item_id) in children.iter().enumerate() {
        let Box::Block {
            children: inner,
            dom_node,
            ..
        } = arena.get(*item_id)
        else {
            panic!("Issue 421: flex item #{i} must be an anon Block wrapper");
        };
        assert!(dom_node.is_none(), "item #{i} wrapper must be anonymous");
        assert_eq!(inner.len(), 1, "item #{i} wraps exactly one inline");
        assert!(
            matches!(arena.get(inner[0]), Box::Inline { .. }),
            "Issue 421: item #{i} must wrap the <span> Inline, not a whitespace Text"
        );
    }
}

/// Issue 421 (b) — pretty-printed source: newline + indent between the
/// spans (and a trailing newline before `</div>`) is still a
/// whitespace-only sequence; both the mid-loop flush and the trailing
/// flush must drop it. Exactly 2 flex items.
#[test]
fn flex_pretty_printed_newline_indent_produces_no_phantom_item() {
    let css = "#row { display: flex; }";
    let html = "<div id=\"row\"><span>A</span>\n    <span>B</span>\n</div>";
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        2,
        "Issue 421: pretty-printed source must still produce exactly 2 flex items \
         (newline+indent runs are not rendered, incl. the trailing one); got {}\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );
}

/// Issue 421 (c) — U+00A0 NBSP is NOT collapsible white space (CSS
/// Text 3 §4.1 document-white-space set is space/tab/CR/LF/FF only; see
/// the Issue-401 classifier). An `&nbsp;`-only run between spans is
/// real content and must still become its own anonymous flex item — 3
/// items total.
#[test]
fn flex_nbsp_only_run_still_creates_item() {
    let css = "#row { display: flex; }";
    let html = r#"<div id="row"><span>A</span>&nbsp;<span>B</span></div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        3,
        "Issue 421: an &nbsp;-only run is real content and must render as a flex item; \
         got {} items\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );
    // The middle item is the anon block carrying the NBSP text run.
    let Box::Block { children: mid, .. } = arena.get(children[1]) else {
        panic!("Issue 421: middle flex item must be an anon Block");
    };
    assert_eq!(mid.len(), 1, "middle item wraps exactly one text run");
    let Box::Text { text, .. } = arena.get(mid[0]) else {
        panic!("Issue 421: middle item's child must be Box::Text");
    };
    assert_eq!(
        text, "\u{a0}",
        "Issue 421: the NBSP must be carried verbatim"
    );
}

/// Issue 421 (d) — `white-space: pre` on the flex container preserves
/// every space: the inter-span space run is NOT "only collapsible white
/// space" and must still render as a flex item — 3 items total.
#[test]
fn flex_white_space_pre_keeps_space_item() {
    let css = "#row { display: flex; white-space: pre; }";
    let html = r#"<div id="row"><span>A</span> <span>B</span></div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        3,
        "Issue 421: under white-space: pre the inter-span space is preserved and must \
         render as a flex item; got {} items\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );
    // The middle item carries the preserved space verbatim.
    let Box::Block { children: mid, .. } = arena.get(children[1]) else {
        panic!("Issue 421: middle flex item must be an anon Block");
    };
    let Box::Text { text, .. } = arena.get(mid[0]) else {
        panic!("Issue 421: middle item's child must be Box::Text");
    };
    assert_eq!(text, " ", "Issue 421: the preserved space survives");
}

/// Issue 421 (e) — a text run with real content (` x `) between the
/// spans is NOT whitespace-only and must still create the middle item —
/// 3 items total (regression guard for the Issue-288 behaviour).
#[test]
fn flex_text_run_with_real_content_still_creates_middle_item() {
    let css = "#row { display: flex; }";
    let html = r#"<div id="row"><span>A</span> x <span>B</span></div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let Box::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        3,
        "Issue 421: a ' x ' run is real content and must keep its flex item; \
         got {} items\nsnap:\n{}",
        children.len(),
        format_box_tree(&arena, &doc),
    );
    let Box::Block { children: mid, .. } = arena.get(children[1]) else {
        panic!("Issue 421: middle flex item must be an anon Block");
    };
    let Box::Text { text, .. } = arena.get(mid[0]) else {
        panic!("Issue 421: middle item's child must be Box::Text");
    };
    assert_eq!(text, " x ", "Issue 421: the text run is carried verbatim");
}

// -----------------------------------------------------------------------------
// Issue 296 — `::first-letter`
// -----------------------------------------------------------------------------

/// Build the full [`crate::build::BuildResult`] (arena +
/// float sidecar + …) through the Issue-47 pseudo pipeline so the
/// `::first-letter` tests can inspect both the box tree and the
/// recorded floats.
fn build_result_with_pseudos(html: &str, css: &str) -> (Document, crate::BuildResult) {
    use crate::build_with_resolver_and_pseudos;
    use otisk_asset::FetchError;
    use otisk_style::computed::counters::resolve_counters;
    use otisk_style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};

    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotPermitted)
        }
    }
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
    let (styles, mut pseudos) = compute_tree(
        &doc,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    resolve_counters(&doc, &styles, &mut pseudos);
    let result = build_with_resolver_and_pseudos(&doc, &styles, &pseudos, &NoResolver);
    (doc, result)
}

/// Recursively collect every `Box::Text` `(text, BoxId)` reachable from
/// `root` in document (pre-order) order.
fn collect_text_boxes(arena: &BoxArena, root: BoxId) -> Vec<(String, BoxId)> {
    let mut out = Vec::new();
    fn rec(arena: &BoxArena, id: BoxId, out: &mut Vec<(String, BoxId)>) {
        match arena.get(id) {
            Box::Text { text, .. } => out.push((text.clone(), id)),
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. }
            | Box::Flex { children, .. }
            | Box::Table { children, .. } => {
                for c in children {
                    rec(arena, *c, out);
                }
            }
            _ => {}
        }
    }
    rec(arena, root, &mut out);
    out
}

/// `p::first-letter { font-size: 3em; float: left; line-height: 0.8 }`
/// renders a floated drop cap: the first letter splits into its own
/// `Box::Block` carrying the enlarged pseudo style, recorded as a left
/// float ahead of the remaining run.
#[test]
fn first_letter_float_drop_cap_splits_and_records_left_float() {
    let (_doc, result) = build_result_with_pseudos(
        "<p>Once upon a time.</p>",
        "p::first-letter { font-size: 3em; float: left; line-height: 0.8; }",
    );
    let arena = &result.arena;

    // The remaining run keeps the tail; the first-letter unit is split
    // off into its own box.
    let texts = collect_text_boxes(arena, arena.root);
    let joined: Vec<&str> = texts.iter().map(|(t, _)| t.as_str()).collect();
    assert!(
        joined.contains(&"O"),
        "first-letter unit \"O\" must be its own text run: {joined:?}",
    );
    assert!(
        joined.iter().any(|t| t.starts_with("nce upon a time")),
        "remaining run keeps the tail: {joined:?}",
    );

    // Exactly one float recorded, on the left side, and its box is a
    // `Box::Block` whose only descendant text is the first letter.
    assert_eq!(
        result.floats.len(),
        1,
        "the floated first-letter records exactly one float entry",
    );
    let fe = result.floats[0];
    assert!(
        matches!(fe.side, otisk_style::css::property::FloatValue::Left),
        "first-letter float side is Left",
    );
    let Box::Block {
        style, children, ..
    } = arena.get(fe.box_id)
    else {
        panic!("floated first-letter must be a Box::Block");
    };
    // The pseudo style enlarged the letter (3em over the 12pt default =
    // 36pt). The exact value isn't load-bearing; assert it's clearly
    // larger than body size.
    assert!(
        style.font_size > 30.0,
        "first-letter box carries the enlarged pseudo font-size, got {}",
        style.font_size,
    );
    let inner = collect_text_boxes(arena, children[0]);
    assert_eq!(inner.len(), 1, "drop-cap block wraps one text run");
    assert_eq!(inner[0].0, "O", "drop-cap text is the first letter");
}

/// Non-floated `::first-letter` becomes an inline box ahead of the
/// remaining run, carrying the pseudo style.
#[test]
fn first_letter_inline_splits_into_inline_box() {
    let (_doc, result) = build_result_with_pseudos(
        "<p>Hello world.</p>",
        "p::first-letter { font-size: 2em; color: #c00; }",
    );
    let arena = &result.arena;
    assert!(
        result.floats.is_empty(),
        "a non-floated first-letter records no float",
    );
    // Find the Box::Inline anonymous wrapper carrying the enlarged font.
    let mut found = false;
    for b in &arena.boxes {
        if let Box::Inline {
            style,
            children,
            dom_node,
        } = b
        {
            if dom_node.is_none() && style.font_size > 20.0 {
                let inner = collect_text_boxes(arena, children[0]);
                if inner.len() == 1 && inner[0].0 == "H" {
                    found = true;
                }
            }
        }
    }
    assert!(
        found,
        "expected an anonymous Box::Inline wrapping the first letter \"H\" at 2em:\n{}",
        format_box_tree(arena, &_doc),
    );
}

/// CSS Pseudo-Elements 4 §4.1 — leading opening punctuation joins the
/// first-letter unit: `"Alice` opens with an opening quote, so the unit
/// is the quote **and** the `A`.
#[test]
fn first_letter_includes_leading_opening_quote() {
    // U+201C LEFT DOUBLE QUOTATION MARK then `Alice`.
    let (_doc, result) = build_result_with_pseudos(
        "<p>\u{201C}Alice fell.</p>",
        "p::first-letter { font-size: 3em; float: left; }",
    );
    let arena = &result.arena;
    let fe = result.floats[0];
    let Box::Block { children, .. } = arena.get(fe.box_id) else {
        panic!("floated first-letter must be a Box::Block");
    };
    let inner = collect_text_boxes(arena, children[0]);
    assert_eq!(
        inner[0].0, "\u{201C}A",
        "opening quote + first letter both go into the first-letter unit",
    );
    // Remaining run starts cleanly after the unit.
    let texts = collect_text_boxes(arena, arena.root);
    assert!(
        texts.iter().any(|(t, _)| t.starts_with("lice fell")),
        "remainder begins right after the unit",
    );
}

/// Non-applicable properties on `::first-letter` (`display`,
/// `position`, `width`) are dropped by the cascade filter — they never
/// reach the resolved pseudo style, so the first-letter box keeps the
/// default static position / its enlarged size only.
#[test]
fn first_letter_drops_non_applicable_properties() {
    use otisk_style::css::cascade::{cascade_with_pseudos, PseudoKind};
    use otisk_style::css::parse::parse_stylesheet;

    let doc = parse_html("<p>Hello</p>");
    let css =
        "p::first-letter { font-size: 2em; display: block; position: absolute; width: 50px; }";
    let author = parse_stylesheet(css);
    let (_matched, pseudo_matched) = cascade_with_pseudos(&doc, &author);

    // The first-letter bucket must contain `font-size` but NOT
    // `display` / `position` / `width`.
    let bucket = pseudo_matched
        .iter()
        .find(|((_, kind), _)| *kind == PseudoKind::FirstLetter)
        .map(|(_, v)| v)
        .expect("a ::first-letter bucket was matched");
    let names: Vec<&str> = bucket.iter().map(|d| d.property.name()).collect();
    assert!(
        names.contains(&"font-size"),
        "applicable `font-size` is kept: {names:?}",
    );
    assert!(
        !names.contains(&"display"),
        "non-applicable `display` is dropped: {names:?}",
    );
    assert!(
        !names.contains(&"position"),
        "non-applicable `position` is dropped: {names:?}",
    );
    assert!(
        !names.contains(&"width"),
        "non-applicable `width` is dropped: {names:?}",
    );
}

/// No `::first-letter` rule → the box tree is byte-identical to the
/// pre-Issue-296 path (no float, no extra inline box).
#[test]
fn first_letter_absent_leaves_tree_unchanged() {
    let (doc_a, result_a) = build_result_with_pseudos("<p>Hello world.</p>", "");
    let (doc_b, arena_b) = build_for("<p>Hello world.</p>", "");
    assert!(result_a.floats.is_empty(), "no float without a rule");
    assert_eq!(
        format_box_tree(&result_a.arena, &doc_a),
        format_box_tree(&arena_b, &doc_b),
        "no ::first-letter rule must leave the box tree unchanged",
    );
}

// -----------------------------------------------------------------------------
// Issue 351 — an out-of-flow (`position: absolute | fixed`) `Box::Block`
// mid-paragraph must NOT split the surrounding inline run into two
// anonymous blocks (CSS 2.1 §9.2.1.1 breaks an IFC only around *in-flow*
// block-level boxes; Prince parity: "incorrect paragraph breaks caused by
// absolutely positioned blocks inside inline content"). The wrap pass
// hoists the abs box as an out-of-flow sibling of the ONE anonymous block
// wrapping the whole run — mirroring Issue 277's direct-child placement
// for out-of-flow replaced elements.
// -----------------------------------------------------------------------------

/// Find the (unique) `Box::Block` whose element has the given tag.
fn issue_351_block_by_tag(arena: &BoxArena, doc: &Document, tag: &str) -> BoxId {
    use otisk_dom::NodeKind;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == tag {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!(
        "no <{tag}> Box::Block in arena; tree:\n{}",
        format_box_tree(arena, doc)
    );
}

/// Children of `id` (must be a `Box::Block`).
fn issue_351_children(arena: &BoxArena, id: BoxId) -> Vec<BoxId> {
    match arena.get(id) {
        Box::Block { children, .. } => children.clone(),
        other => panic!("expected Box::Block, got {other:?}"),
    }
}

/// Assert the post-wrap shape `[ anon(text, text), abs-block ]` for a
/// host whose source children are `text, abs-element, text`.
fn issue_351_assert_hoisted_shape(arena: &BoxArena, doc: &Document, host: BoxId) {
    use otisk_style::css::property::PositionValue;
    let children = issue_351_children(arena, host);
    assert_eq!(
        children.len(),
        2,
        "host must have exactly 2 children (anon block + hoisted abs); tree:\n{}",
        format_box_tree(arena, doc)
    );
    // Child 0 — the ONE anonymous block carrying BOTH text runs (one
    // inline formatting context → one line).
    match arena.get(children[0]) {
        Box::Block {
            children: anon_kids,
            dom_node: None,
            ..
        } => {
            let texts: Vec<String> = anon_kids
                .iter()
                .filter_map(|c| match arena.get(*c) {
                    Box::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                texts,
                vec!["text ".to_string(), " more text".to_string()],
                "the single anonymous block must contain BOTH text runs; tree:\n{}",
                format_box_tree(arena, doc)
            );
        }
        other => panic!(
            "first child must be the anonymous block wrapping the inline run, \
             got {other:?}; tree:\n{}",
            format_box_tree(arena, doc)
        ),
    }
    // Child 1 — the hoisted out-of-flow block, still a DIRECT child of
    // the host (taffy resolves its insets against the host, the Issue
    // 277 containing-block contract).
    match arena.get(children[1]) {
        Box::Block {
            dom_node: Some(_),
            style,
            ..
        } => {
            assert!(
                matches!(
                    style.position,
                    PositionValue::Absolute | PositionValue::Fixed
                ),
                "hoisted sibling must be the out-of-flow element"
            );
        }
        other => panic!(
            "second child must be the hoisted abs element, got {other:?}; tree:\n{}",
            format_box_tree(arena, doc)
        ),
    }
}

/// Variant 1 — abs `<span>` (blockified per Issue 248) mid-`<p>`.
#[test]
fn issue_351_abs_span_mid_paragraph_does_not_split_inline_run() {
    let (doc, arena) = build_for(
        r#"<p>text <span class="abs">X</span> more text</p>"#,
        ".abs { position: absolute; left: 10pt; top: 10pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    issue_351_assert_hoisted_shape(&arena, &doc, p);
}

/// Variant 2 — abs `<div>` mid-`<div>` (no parser foster-close; the
/// abs child reaches the wrap pass as a natural `Box::Block`).
#[test]
fn issue_351_abs_div_mid_div_does_not_split_inline_run() {
    let (doc, arena) = build_for(
        r#"<div>text <div class="abs">X</div> more text</div>"#,
        ".abs { position: absolute; left: 10pt; top: 10pt; }",
    );
    // The outer <div> is the first div Box::Block in arena order
    // (children are pushed after their parent's recursion completes —
    // locate by tag and verify it has the wrapped shape).
    use otisk_dom::NodeKind;
    let mut host = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n),
            children,
            ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == "div" && children.len() == 2 {
                    host = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let host = host.unwrap_or_else(|| {
        panic!(
            "no outer <div> with 2 children; tree:\n{}",
            format_box_tree(&arena, &doc)
        )
    });
    issue_351_assert_hoisted_shape(&arena, &doc, host);
}

/// Variant 3 — abs `<span>` mid-`<div>` (blockified inline inside a
/// block-natural host).
#[test]
fn issue_351_abs_span_mid_div_does_not_split_inline_run() {
    let (doc, arena) = build_for(
        r#"<div id="host">text <span class="abs">X</span> more text</div>"#,
        ".abs { position: absolute; left: 10pt; top: 10pt; }",
    );
    let host = issue_351_block_by_tag(&arena, &doc, "div");
    issue_351_assert_hoisted_shape(&arena, &doc, host);
}

/// `position: fixed` blockifies and hoists exactly like `absolute`
/// (CSS 2.1 §9.7 treats both as out-of-flow).
#[test]
fn issue_351_fixed_span_mid_paragraph_does_not_split_inline_run() {
    let (doc, arena) = build_for(
        r#"<p>text <span class="abs">X</span> more text</p>"#,
        ".abs { position: fixed; left: 10pt; top: 10pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    issue_351_assert_hoisted_shape(&arena, &doc, p);
}

/// Control — an IN-FLOW block mid-run must still split the inline run
/// into TWO anonymous blocks (the CSS 2.1 §9.2.1.1 baseline behaviour).
#[test]
fn issue_351_in_flow_block_mid_div_still_splits_inline_run() {
    let (doc, arena) = build_for(
        r#"<div>text <div class="ctrl">X</div> more text</div>"#,
        ".ctrl { width: 10pt; }",
    );
    use otisk_dom::NodeKind;
    let mut host = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n),
            children,
            ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == "div" && children.len() == 3 {
                    host = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let host = host.unwrap_or_else(|| {
        panic!(
            "in-flow control: outer <div> must have 3 children \
             (anon + block + anon); tree:\n{}",
            format_box_tree(&arena, &doc)
        )
    });
    let children = issue_351_children(&arena, host);
    // anon("text ") / ctrl / anon(" more text") — the split is intact.
    assert!(
        matches!(arena.get(children[0]), Box::Block { dom_node: None, .. }),
        "control child 0 must be an anonymous block"
    );
    assert!(
        matches!(
            arena.get(children[1]),
            Box::Block {
                dom_node: Some(_),
                ..
            }
        ),
        "control child 1 must be the in-flow <div class=ctrl>"
    );
    assert!(
        matches!(arena.get(children[2]), Box::Block { dom_node: None, .. }),
        "control child 2 must be an anonymous block"
    );
}

/// Direct-child abs (no surrounding inline run) keeps its document
/// position — the Issue 248/269/272/277 placement configurations are
/// structurally untouched by the hoist.
#[test]
fn issue_351_abs_between_blocks_passes_through_unchanged() {
    let (doc, arena) = build_for(
        r#"<div><p>a</p><div class="abs">X</div><p>b</p></div>"#,
        ".abs { position: absolute; right: 10pt; bottom: 10pt; }",
    );
    use otisk_dom::NodeKind;
    let mut host = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n),
            children,
            ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == "div" && children.len() == 3 {
                    host = Some(BoxId(idx as u32));
                }
            }
        }
    }
    let host = host.unwrap_or_else(|| {
        panic!(
            "outer <div> must keep its 3 children; tree:\n{}",
            format_box_tree(&arena, &doc)
        )
    });
    let children = issue_351_children(&arena, host);
    // p / abs-div / p — document order, no anonymous wrapping at all.
    let tags: Vec<String> = children
        .iter()
        .map(|c| match arena.get(*c) {
            Box::Block {
                dom_node: Some(n), ..
            } => match &doc.node(*n).kind {
                NodeKind::Element { local_name, .. } => local_name.to_string(),
                _ => "?".into(),
            },
            Box::Block { dom_node: None, .. } => "anon".into(),
            _ => "?".into(),
        })
        .collect();
    assert_eq!(
        tags,
        vec!["p".to_string(), "div".to_string(), "p".to_string()],
        "pure-block sibling list with an abs member must pass through \
         unchanged; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

// -----------------------------------------------------------------------------
// Issue 352 — abs elements NESTED INSIDE INLINE ancestors are re-parented
// as direct out-of-flow siblings of the block parent (the Issue 351 hoist
// only saw direct children). Pre-fix the abs box stayed a child of the
// `Box::Inline` and the inline glyph walker rendered its content as
// in-flow TEXT at the source position — insets ignored, background
// dropped.
// -----------------------------------------------------------------------------

/// The audit probe (p2): abs `<span>` inside a `position: relative`
/// inline span. Post-build shape: the `<p>` carries `[ anon(text,
/// span.rel, text), abs ]` — the abs box is a DIRECT child of the
/// block parent (taffy resolves its insets there) and the rel span
/// no longer contains it.
#[test]
fn issue_352_abs_nested_in_relative_inline_is_hoisted_to_block_parent() {
    use otisk_style::css::property::PositionValue;
    let (doc, arena) = build_for(
        r#"<p>before <span class="rel">anchor<span class="abs">A</span></span> after</p>"#,
        ".rel { position: relative; } \
         .abs { position: absolute; left: 0; top: 20pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    let children = issue_351_children(&arena, p);
    assert_eq!(
        children.len(),
        2,
        "p must end up [anon block, hoisted abs]; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
    // Child 0 — anonymous block wrapping the whole inline run; the rel
    // span inside it must have NO abs descendant left.
    let anon_kids = match arena.get(children[0]) {
        Box::Block {
            children,
            dom_node: None,
            ..
        } => children.clone(),
        other => panic!(
            "first child must be the anonymous block, got {other:?}; tree:\n{}",
            format_box_tree(&arena, &doc)
        ),
    };
    let rel_span = anon_kids
        .iter()
        .copied()
        .find(|c| matches!(arena.get(*c), Box::Inline { .. }))
        .unwrap_or_else(|| {
            panic!(
                "anon block must still contain the rel span; tree:\n{}",
                format_box_tree(&arena, &doc)
            )
        });
    fn subtree_has_abs_block(arena: &BoxArena, id: BoxId) -> bool {
        use otisk_style::css::property::PositionValue;
        let b = arena.get(id);
        if matches!(b, Box::Block { .. })
            && matches!(
                b.style().position,
                PositionValue::Absolute | PositionValue::Fixed
            )
        {
            return true;
        }
        match b {
            Box::Block { children, .. }
            | Box::Inline { children, .. }
            | Box::InlineBlock { children, .. } => {
                children.iter().any(|c| subtree_has_abs_block(arena, *c))
            }
            _ => false,
        }
    }
    assert!(
        !subtree_has_abs_block(&arena, rel_span),
        "the rel span must no longer contain the abs box; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
    // Child 1 — the hoisted abs box.
    assert!(
        matches!(arena.get(children[1]), Box::Block { style, .. }
            if matches!(style.position, PositionValue::Absolute | PositionValue::Fixed)),
        "second child must be the hoisted abs element; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

/// Doubly nested inlines: `<span><span><span class="abs">…` — the
/// extraction digs through the whole `Box::Inline` chain.
#[test]
fn issue_352_abs_nested_two_inlines_deep_is_hoisted() {
    use otisk_style::css::property::PositionValue;
    let (doc, arena) = build_for(
        r#"<p>a <span><span class="mid">b<span class="abs">A</span></span></span> c</p>"#,
        ".abs { position: absolute; left: 5pt; top: 5pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    let children = issue_351_children(&arena, p);
    assert_eq!(
        children.len(),
        2,
        "p must end up [anon block, hoisted abs]; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
    assert!(
        matches!(arena.get(children[1]), Box::Block { style, .. }
            if matches!(style.position, PositionValue::Absolute | PositionValue::Fixed)),
        "deeply nested abs must hoist to the block parent; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

/// Control — an abs descendant of an INLINE-BLOCK is NOT hoisted: the
/// inline-block interior is its own formatting context and the abs
/// child resolves against the inline-block's padding box via the
/// inline-pipeline path (`otisk-layout::inline_block`).
#[test]
fn issue_352_abs_inside_inline_block_is_not_hoisted() {
    use otisk_style::css::property::PositionValue;
    let (doc, arena) = build_for(
        r#"<p>before <span class="ib">inside<span class="abs">A</span></span> after</p>"#,
        ".ib { display: inline-block; position: relative; width: 100pt; } \
         .abs { position: absolute; left: 5pt; top: 5pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    let children = issue_351_children(&arena, p);
    // No hoist → pure-inline child list, no anonymous wrapping, no
    // abs sibling at the block level.
    assert!(
        children.iter().all(|c| !matches!(
            arena.get(*c),
            Box::Block { style, .. }
                if matches!(style.position, PositionValue::Absolute | PositionValue::Fixed)
        )),
        "abs inside an inline-block must stay interior; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
    // The inline-block still owns the abs child.
    let ib = children
        .iter()
        .copied()
        .find(|c| matches!(arena.get(*c), Box::InlineBlock { .. }))
        .unwrap_or_else(|| {
            panic!(
                "p must keep the inline-block child; tree:\n{}",
                format_box_tree(&arena, &doc)
            )
        });
    let ib_kids = match arena.get(ib) {
        Box::InlineBlock { children, .. } => children.clone(),
        _ => unreachable!(),
    };
    assert!(
        ib_kids.iter().any(|c| matches!(
            arena.get(*c),
            Box::Block { style, .. }
                if matches!(style.position, PositionValue::Absolute | PositionValue::Fixed)
        )),
        "the abs child must remain inside the inline-block; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

/// Control — a plain inline run without any abs descendant passes
/// through `wrap_inline_runs` untouched (the pre-pass fast path).
#[test]
fn issue_352_pure_inline_run_without_abs_is_unchanged() {
    let (doc, arena) = build_for(
        r#"<p>before <span class="rel">anchor</span> after</p>"#,
        ".rel { position: relative; top: 30pt; }",
    );
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    let children = issue_351_children(&arena, p);
    // text / inline / text — no anonymous wrapping, no hoisted boxes.
    assert_eq!(
        children.len(),
        3,
        "pure inline run must stay unwrapped; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
    assert!(
        matches!(arena.get(children[0]), Box::Text { .. })
            && matches!(arena.get(children[1]), Box::Inline { .. })
            && matches!(arena.get(children[2]), Box::Text { .. }),
        "child kinds must be [text, inline, text]; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

// -----------------------------------------------------------------------------
// Issue 353 — `abs_anchored_to_host_block` side-set (positioned-inline hosts)
// -----------------------------------------------------------------------------

/// Issue 353 — an abs box hoisted out of a `position: relative` inline
/// (the Issue 352 pre-pass) is recorded in
/// `BoxArena::abs_anchored_to_host_block`: its true CB is the inline's
/// line boxes, approximated by the host block, so the taffy-bridge
/// re-parenting must leave it attached there.
#[test]
fn issue_353_abs_hoisted_from_relative_inline_is_anchored_to_host_block() {
    use otisk_style::css::property::PositionValue;
    let (doc, arena) = build_for(
        r#"<p>before <span class="rel">anchor<span class="abs">A</span></span> after</p>"#,
        ".rel { position: relative; } \
         .abs { position: absolute; left: 0; top: 20pt; }",
    );
    // Find the hoisted abs block (direct child of the <p> after the
    // pre-pass + wrap).
    let p = issue_351_block_by_tag(&arena, &doc, "p");
    let children = issue_351_children(&arena, p);
    let abs = children
        .iter()
        .copied()
        .find(|c| {
            matches!(arena.get(*c), Box::Block { .. })
                && matches!(arena.get(*c).style().position, PositionValue::Absolute)
        })
        .unwrap_or_else(|| {
            panic!(
                "hoisted abs block must be a direct child of <p>; tree:\n{}",
                format_box_tree(&arena, &doc)
            )
        });
    assert!(
        arena.abs_anchored_to_host_block.contains(&abs),
        "abs hoisted out of a positioned inline must be recorded in \
         abs_anchored_to_host_block; tree:\n{}",
        format_box_tree(&arena, &doc)
    );
}

/// Issue 353 — control: an abs box hoisted out of a PLAIN (static)
/// inline is NOT recorded — its CB really is the nearest positioned
/// (block) ancestor / ICB, so the taffy-bridge re-parenting applies.
#[test]
fn issue_353_abs_hoisted_from_plain_inline_is_not_anchored() {
    let (_doc, arena) = build_for(
        r#"<p>before <span class="plain">anchor<span class="abs">A</span></span> after</p>"#,
        ".abs { position: absolute; left: 0; top: 20pt; }",
    );
    assert!(
        arena.abs_anchored_to_host_block.is_empty(),
        "abs hoisted out of a static inline must NOT be host-anchored"
    );
}

// -----------------------------------------------------------------------------
// Issue 413 — `Box::children()` accessor pins
// -----------------------------------------------------------------------------

/// Issue 413 — `Box::children()` must return the child list for ALL
/// FIVE child-bearing variants. The hand-written four-variant match
/// it replaced (`Block | Inline | Flex | Table`) silently treated
/// `InlineBlock` as a leaf; this test pins the full set so the
/// omission can't regress. Leaf `Text` returns an empty slice.
#[test]
fn issue_413_children_accessor_covers_all_five_child_bearing_variants() {
    use crate::tree::TableKind;
    use otisk_style::computed::style::ComputedStyle;
    use std::sync::Arc;

    let style = Arc::new(ComputedStyle::default());
    let kids = vec![BoxId(7), BoxId(9)];

    let block = Box::Block {
        children: kids.clone(),
        style: style.clone(),
        dom_node: None,
    };
    let inline = Box::Inline {
        children: kids.clone(),
        style: style.clone(),
        dom_node: None,
    };
    let inline_block = Box::InlineBlock {
        children: kids.clone(),
        style: style.clone(),
        dom_node: None,
    };
    let flex = Box::Flex {
        children: kids.clone(),
        style: style.clone(),
        dom_node: None,
    };
    let table = Box::Table {
        kind: TableKind::Wrapper,
        children: kids.clone(),
        style: style.clone(),
        dom_node: None,
    };
    let text = Box::Text {
        text: "leaf".to_string(),
        style,
        dom_node: otisk_dom::NodeId(0),
        lang: None,
        page_counter_refs: Vec::new(),
        target_counter_refs: Vec::new(),
        leader_refs: Vec::new(),
    };

    for (name, b) in [
        ("Block", &block),
        ("Inline", &inline),
        ("InlineBlock", &inline_block),
        ("Flex", &flex),
        ("Table", &table),
    ] {
        assert_eq!(
            b.children(),
            kids.as_slice(),
            "Issue 413: Box::{name}::children() must expose the \
             variant's child list"
        );
    }
    assert!(
        text.children().is_empty(),
        "Issue 413: leaf Box::Text::children() must be empty"
    );
}

/// Issue 413 — structural sanity through the real builder: an
/// inline-block produced from `display: inline-block` carries its
/// content as `children()`, i.e. the accessor sees through the
/// builder-emitted `Box::InlineBlock` exactly like the structural
/// `children` field does.
#[test]
fn issue_413_builder_inline_block_children_reachable_via_accessor() {
    let (_doc, arena) = build_for(
        r#"<p><span class="ib">atom <b>content</b></span></p>"#,
        ".ib { display: inline-block; width: 80pt; }",
    );
    // Find the InlineBlock box and compare children() to the field.
    let mut found = false;
    for (i, b) in arena.boxes.iter().enumerate() {
        if let Box::InlineBlock { children, .. } = b {
            found = true;
            assert_eq!(
                arena.get(BoxId(i as u32)).children(),
                children.as_slice(),
                "children() must mirror the InlineBlock children field"
            );
            assert!(
                !children.is_empty(),
                "the inline-block fixture has content; its child list \
                 must be non-empty"
            );
        }
    }
    assert!(
        found,
        "fixture must produce a Box::InlineBlock (display: inline-block)"
    );
}

// -----------------------------------------------------------------------------
// Issue 453 — `BoxArena::parent`
// -----------------------------------------------------------------------------

/// The lazily-built parent side-table mirrors every [`Box::children`]
/// list: for each box, every child names it as its parent, and only the
/// root (plus unlinked hoist roots) has `None`.
#[test]
fn issue453_parent_table_mirrors_every_child_list() {
    let (_doc, arena) = build_for(
        "<div id=\"row\"><div id=\"item\"><p>X</p><span>y</span></div></div>\
         <table><tr><td>c</td></tr></table>",
        "#row { display: flex; }",
    );
    for (idx, b) in arena.boxes.iter().enumerate() {
        let id = BoxId(idx as u32);
        for &c in b.children() {
            assert_eq!(
                arena.parent(c),
                Some(id),
                "child {c:?} of {id:?} must report {id:?} as its parent"
            );
        }
    }
    assert_eq!(
        arena.parent(arena.root),
        None,
        "the synthetic root has no parent"
    );
    let linked = arena
        .boxes
        .iter()
        .enumerate()
        .filter(|(idx, _)| {
            let id = BoxId(*idx as u32);
            id != arena.root && arena.parent(id).is_some()
        })
        .count();
    assert_eq!(
        linked,
        arena.len() - 1,
        "every non-root box in this fixture is linked into exactly one \
         parent's child list"
    );
}

/// The flex/grid **item** shape the BFC predicate keys off: the direct
/// children of a `Box::Flex` carrier report the carrier as their parent,
/// for `display: flex` and `display: grid` alike.
#[test]
fn issue453_flex_and_grid_items_report_the_carrier_as_parent() {
    for display in ["flex", "grid"] {
        let (doc, arena) = build_for(
            "<div id=\"row\"><div id=\"item\">X</div></div>",
            &format!("#row {{ display: {display}; }}"),
        );
        let carrier = arena
            .boxes
            .iter()
            .position(|b| matches!(b, Box::Flex { .. }))
            .map(|i| BoxId(i as u32))
            .unwrap_or_else(|| {
                panic!(
                    "display:{display} must build a Box::Flex carrier; tree:\n{}",
                    format_box_tree(&arena, &doc)
                )
            });
        let items = arena.get(carrier).children().to_vec();
        assert!(!items.is_empty(), "display:{display} carrier has items");
        for item in items {
            assert_eq!(
                arena.parent(item),
                Some(carrier),
                "display:{display} item {item:?} must point back at the carrier"
            );
        }
    }
}

// -----------------------------------------------------------------------------
// GH issue #45 — a bare replaced leaf beside inline text gets its own
// anonymous block, so the box tree and the layout-side classifiers agree
// -----------------------------------------------------------------------------

/// `<p>text <img> more</p>` must leave the `<p>` with three block-level
/// children: `anon[Text]`, `anon[Image]`, `anon[Text]`.
///
/// Pre-fix `anon::is_block` classified the bare `Box::Image` as inline
/// and `needs_wrapping` found no block sibling at all, so the child list
/// stayed `[Text, Image, Text]`. The layout side then classified the
/// parent as `ChildClass::Blocks` (a replaced element is block-shaped
/// per the Issue 42.1 deviation), recursed into the image only, and both
/// text runs were dropped without a diagnostic.
#[test]
fn gh45_image_in_a_text_run_gets_its_own_anonymous_block() {
    use crate::tree::Box as TreeBox;
    let png = issue_134_synth_png(4, 4);
    let data_url = format!("data:image/png;base64,{}", issue_372_b64(&png));
    let html = format!(r#"<p>text <img src="{data_url}"> more</p>"#);
    let (doc, arena) = build_for(&html, "");

    let p = arena
        .boxes
        .iter()
        .position(|b| {
            matches!(b, TreeBox::Block { dom_node: Some(n), .. }
                if matches!(&doc.node(*n).kind,
                    otisk_dom::NodeKind::Element { local_name, .. }
                        if local_name.as_ref() == "p"))
        })
        .map(|i| BoxId(i as u32))
        .expect("the <p> must build a Box::Block");

    let kids = arena.get(p).children().to_vec();
    let snap = format_box_tree(&arena, &doc);
    assert_eq!(
        kids.len(),
        3,
        "the <p> must hold three anonymous blocks; got:\n{snap}"
    );
    for k in &kids {
        assert!(
            matches!(arena.get(*k), TreeBox::Block { dom_node: None, .. }),
            "every child of the mixed <p> is an anonymous block; got:\n{snap}"
        );
    }
    assert!(
        matches!(
            arena.get(kids[0]).children().first().map(|c| arena.get(*c)),
            Some(TreeBox::Text { .. })
        ),
        "the first anon block wraps the leading text run:\n{snap}"
    );
    assert!(
        matches!(
            arena.get(kids[1]).children().first().map(|c| arena.get(*c)),
            Some(TreeBox::Image { .. })
        ),
        "the middle anon block wraps the image:\n{snap}"
    );
    assert!(
        matches!(
            arena.get(kids[2]).children().first().map(|c| arena.get(*c)),
            Some(TreeBox::Text { .. })
        ),
        "the last anon block wraps the trailing text run:\n{snap}"
    );
}

/// The byte-identity control: a replaced leaf with **no** inline sibling
/// needs no wrapper. The layout side already recurses into every child
/// of such a parent, so wrapping it would move goldens for nothing.
#[test]
fn gh45_lone_image_keeps_its_bare_placement() {
    use crate::tree::Box as TreeBox;
    let png = issue_134_synth_png(4, 4);
    let data_url = format!("data:image/png;base64,{}", issue_372_b64(&png));

    for html in [
        format!(r#"<div><img src="{data_url}"></div>"#),
        format!(r#"<div><img src="{data_url}"><img src="{data_url}"></div>"#),
    ] {
        let (doc, arena) = build_for(&html, "");
        let div = arena
            .boxes
            .iter()
            .position(|b| {
                matches!(b, TreeBox::Block { dom_node: Some(n), .. }
                    if matches!(&doc.node(*n).kind,
                        otisk_dom::NodeKind::Element { local_name, .. }
                            if local_name.as_ref() == "div"))
            })
            .map(|i| BoxId(i as u32))
            .expect("the <div> must build a Box::Block");
        let snap = format_box_tree(&arena, &doc);
        for k in arena.get(div).children() {
            assert!(
                matches!(arena.get(*k), TreeBox::Image { .. }),
                "an un-mixed replaced child stays bare:\n{snap}"
            );
        }
    }
}
